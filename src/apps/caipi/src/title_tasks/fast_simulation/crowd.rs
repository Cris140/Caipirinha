//! `people`, second part: who has not been seen for a while rests.
//!
//! Behind the levels a manager shares the updates out: each entity gets the
//! frames it still waits (`rate + 0x116`). The hook lets the title do so, and
//! then makes people who rest wait for longer: 0.2 to 0.8 seconds, by how far
//! they are. The title counts what they waited and makes up for it in their
//! next update, as it does for its own waits; so that it makes up for all of
//! it, the slowest rate of the manager is lowered. Who is seen again is
//! updated in that frame and the next.
//!
//! Who rests has been in none of the four views for more than [`HIDDEN`]
//! frames, waits for nobody (is in no group: `unwatched::alone`), is not kept
//! awake by the title, and is not the player. In `Hidden` they are also over
//! 60 metres from the player and from the camera, and do not fight.
//!
//! With the option off nothing is made to wait any more, and the title's own
//! share gives whoever still rests a turn within the period of their level.
//! The slowest rate stays lowered until all have had theirs ([`LEFT`]), or
//! they would lose the time they waited; then it is the title's again.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

use super::count::PEOPLE;
use super::levels::{self, FIGHT_UNSEEN, LEVELS_OF, List, Listed, Manager, Pass, fighting, items};
use super::*;

/// Frames unseen before anybody rests.
pub(super) const HIDDEN: u32 = 8;
/// Frames unseen after which who is seen again is updated at once.
const RETURNED: u32 = 4;
/// Bits of `rate + 0x119` by which the title keeps somebody awake, and of
/// `rate + 0x11a` by which it updates them in their turns.
pub(super) const FORCED: u8 = 0x50;
pub(super) const DUE: u8 = 0x8;
/// What a listed entity says if it is updated in this frame.
const NOW: u8 = 0xff;
/// People told apart; two of one number only never rest.
pub(super) const SLOTS: usize = 2048;

/// Within these metres people rest for so many seconds.
const NEAR: f32 = 25.0;
const MIDDLE: f32 = 60.0;
const FAR: f32 = 120.0;
const NEAR_SECONDS: f32 = 0.2;
const MIDDLE_SECONDS: f32 = 0.4;
const FAR_SECONDS: f32 = 0.8;
/// The slowest rate that still makes up for the longest rest.
const SLOWEST_HERTZ: f32 = 0.9 / FAR_SECONDS;
/// The longest rest, in frames, and how many frames ahead their turns are
/// spread over.
const LONGEST: u32 = 100;
const AHEAD: usize = 128;
/// Frames after which nobody rests any more: the title's longest period is 63.
const LEFT: u32 = 128;

const _: () = assert!(LONGEST < AHEAD as u32 && LONGEST < LEFT);

const SHARE_OF: usize = 0x0500_8010;
const DIRECTOR_OF: usize = 0x04d9_fa40;
type DirectorOf = unsafe extern "win64" fn(u32) -> *const u8;

/// Of each person by their number: it, and a frame.
struct Frames([AtomicU64; SLOTS]);

impl Frames {
    const fn new() -> Frames {
        Frames([const { AtomicU64::new(0) }; SLOTS])
    }

    fn put(&self, id: u32, frame: u32) {
        self.0[id as usize % SLOTS].store(u64::from(id) << 32 | u64::from(frame), Relaxed);
    }

    fn of(&self, id: u32) -> Option<u32> {
        let held = self.0[id as usize % SLOTS].load(Relaxed);
        ((held >> 32) as u32 == id).then_some(held as u32)
    }
}

/// When each was seen last, when they were last made to rest, and when their
/// rest ends.
static SEEN: Frames = Frames::new();
static RESTED: Frames = Frames::new();
static WAKE: Frames = Frames::new();
/// Who was seen again in the frame before.
static AGAIN: [AtomicU32; SLOTS] = [const { AtomicU32::new(0) }; SLOTS];
/// The last frame people were looked over in, and the first of those without
/// a gap up to it: what is held from before a gap says nothing.
static LOOKED: AtomicU32 = AtomicU32::new(0);
static SINCE: AtomicU32 = AtomicU32::new(0);
/// How many wake in each of the frames ahead.
static TURNS: [AtomicU32; AHEAD] = [const { AtomicU32::new(0) }; AHEAD];

/// Whether the person `id` has been hidden for more than [`HIDDEN`] frames
/// at `frame`, all of them watched by us.
pub(super) fn hidden_long(id: u32, frame: u32) -> bool {
    let past = |from: u32| frame.wrapping_sub(from);
    SEEN.of(id).is_some_and(|last| long(past(last), past(SINCE.load(Relaxed)), past(LOOKED.load(Relaxed))))
}

/// The same, by the frames since they were seen, since we watch, and since we
/// looked last.
fn long(unseen: u32, watched: u32, looked: u32) -> bool {
    unseen > HIDDEN && watched > HIDDEN && looked <= 1
}

/// Takes note that people are looked over at `frame`.
fn look(frame: u32) {
    let last = LOOKED.swap(frame, Relaxed);
    if frame.wrapping_sub(last) > 1 {
        SINCE.store(frame, Relaxed);
    }
    for past in 0..frame.wrapping_sub(last).min(AHEAD as u32) {
        TURNS[last.wrapping_add(past) as usize % AHEAD].store(0, Relaxed);
    }
}

/// The managers whose slowest rate is lowered: each by its address, with the
/// title's rate.
static LOWERED: [(AtomicUsize, AtomicU32); 4] = [const { (AtomicUsize::new(0), AtomicU32::new(0)) }; 4];

/// The title's own slowest rate, for the log; 0 while none is lowered.
pub(super) fn slowest() -> f32 {
    LOWERED.iter().find(|l| l.0.load(Relaxed) != 0).map_or(0.0, |l| f32::from_bits(l.1.load(Relaxed)))
}

/// Lowers the slowest rate of `manager` to what the longest rest needs, and
/// says whether it is so.
///
/// # Safety
/// It is one of the title's, in its own call.
unsafe fn lower(manager: *mut Manager) -> bool {
    // SAFETY: by contract.
    let hertz = unsafe { (*manager).slowest };
    if !(hertz > 0.0 && hertz <= 60.0) {
        return false;
    }
    if hertz <= SLOWEST_HERTZ {
        return true;
    }
    let address = manager as usize;
    let mine = |of: &&(AtomicUsize, AtomicU32)| of.0.load(Relaxed) == address;
    let free = |of: &&(AtomicUsize, AtomicU32)| of.0.load(Relaxed) == 0;
    let Some(slot) = LOWERED.iter().find(mine).or_else(|| LOWERED.iter().find(free)) else {
        // It could not be given back.
        return false;
    };
    slot.1.store(hertz.to_bits(), Relaxed);
    slot.0.store(address, Relaxed);
    // SAFETY: as above.
    unsafe { (*manager).slowest = SLOWEST_HERTZ };
    true
}

/// Gives `manager` its slowest rate back, unless the title set another since.
///
/// # Safety
/// As [`lower`]'s.
unsafe fn raise(manager: *mut Manager) {
    if let Some(slot) = LOWERED.iter().find(|l| l.0.load(Relaxed) == manager as usize) {
        // SAFETY: by contract.
        unsafe {
            if (*manager).slowest == SLOWEST_HERTZ {
                (*manager).slowest = f32::from_bits(slot.1.load(Relaxed));
            }
        }
        slot.0.store(0, Relaxed);
    }
}

/// How long somebody hidden, `apart` metres away (squared), rests; `None`:
/// not at all.
fn rest(mode: Mode, apart: f32, fights: bool) -> Option<f32> {
    let within = |metres: f32| apart <= metres * metres;
    match (mode, fights) {
        (Mode::Off, _) => None,
        (Mode::Hidden, true) => None,
        (Mode::Hidden, false) if within(MIDDLE) => None,
        (Mode::Full, true) if within(FIGHT_UNSEEN) => None,
        (Mode::Full, true) => Some(NEAR_SECONDS),
        (_, false) if within(NEAR) => None,
        (_, false) if within(MIDDLE) => Some(NEAR_SECONDS),
        (_, false) if within(FAR) => Some(MIDDLE_SECONDS),
        // Also a place that is no number.
        (_, false) => Some(FAR_SECONDS),
    }
}

/// Whether what is `apart` metres away (squared) is far enough for the passes
/// of [`unwatched`] to be left out.
pub(super) fn far(mode: Mode, apart: f32) -> bool {
    match mode {
        Mode::Off => false,
        Mode::Hidden => apart > MIDDLE * MIDDLE,
        Mode::Full => true,
    }
}

/// The frame, of the last quarter of `frames` from `frame` on, in which the
/// fewest wake: how many frames ahead it is.
fn turn(frame: u32, frames: u32) -> u32 {
    let of = |wait: u32| &TURNS[frame.wrapping_add(wait) as usize % AHEAD];
    let wait = (frames - frames / 4..=frames)
        .min_by_key(|&wait| (of(wait).load(Relaxed), frames - wait))
        .unwrap_or(frames);
    of(wait).fetch_add(1, Relaxed);
    wait
}

/// The frames the person `id` still rests at `frame`: their rest of `seconds`
/// goes on, or a new one starts with their update now. `waited` seconds went
/// by since the last, and `title` frames are left by the title's own share.
fn left(id: u32, frame: u32, seconds: f32, step: f32, waited: f32, title: u8) -> u32 {
    let frames = (seconds / step).clamp(1.0, LONGEST as f32) as u32;
    let left = if waited + step > 1.0 / SLOWEST_HERTZ {
        0
    } else if let Some(wake) = WAKE.of(id) {
        wake.wrapping_sub(frame) as i32
    } else {
        i32::from(title)
    }
    .clamp(0, frames as i32) as u32;
    let wait = if left == 0 { turn(frame, frames) } else { left };
    WAKE.put(id, frame.wrapping_add(wait));
    left
}

/// Whether somebody seen now was hidden long enough before to be updated at
/// once: `last` seen and last made to rest (`rested`) so many frames ago.
fn returned(mode: Mode, last: Option<u32>, rested: Option<u32>) -> bool {
    match mode {
        Mode::Off => false,
        // Only who rested by our doing.
        Mode::Hidden => rested.is_some_and(|past| past <= RETURNED),
        Mode::Full => last.is_none_or(|past| past > RETURNED),
    }
}

/// Goes over the people of a manager after its own share.
///
/// # Safety
/// The title's own manager and list, in its call.
unsafe fn settle(mode: Mode, manager: *mut Manager, items: &[Listed]) {
    // SAFETY: by contract; what is read of an entity, its director and its
    // rate is what the title's share read just before.
    unsafe {
        let player = player();
        let frame: u32 = global(FRAME);
        let step = step().max(global::<f32>(REAL_STEP).clamp(0.002, 0.1));
        look(frame);
        let sleeping = lower(manager) && !player.is_null();
        for item in items {
            let entity = item.entity;
            if entity.is_null() || read::<u8>(entity, 0x30) != PED {
                continue;
            }
            let id: u32 = read(entity, 0x9c);
            if item.due == NOW {
                PEOPLE.ran();
            }
            let past = |from: u32| frame.wrapping_sub(from);
            let last = SEEN.of(id).map(past);
            let seen = u32::from(item.seen) & VIEWS != 0;
            if seen || last.is_none() {
                SEEN.put(id, frame);
            }
            let returned = seen && returned(mode, last, RESTED.of(id).map(past));
            let mark = if returned { id } else { 0 };
            let again = seen && AGAIN[id as usize % SLOTS].swap(mark, Relaxed) == id && id != 0;
            let resting = sleeping
                && !seen
                && entity != player
                && hidden_long(id, frame)
                && unwatched::alone(id, frame);
            if !(returned || again || resting) {
                continue;
            }
            let director = own::<DirectorOf>(DIRECTOR_OF)(id);
            if director.is_null() {
                continue;
            }
            let rate = rate_of(director);
            if rate.is_null() || read::<u8>(rate, 0x119) & FORCED != 0 {
                continue;
            }
            let title: u8 = read(rate, 0x116);
            let due = read::<u8>(rate, 0x11a) & DUE != 0;
            if !resting {
                if title != 0 && due {
                    rate.add(0x116).write(0);
                }
                continue;
            }
            let apart = nearest_squared(entity, player);
            let seconds = if far(mode, apart) { rest(mode, apart, fighting(entity) == Some(true)) } else { None };
            let Some(seconds) = seconds else { continue };
            let left = left(id, frame, seconds, step, read(rate, 0x10c), title);
            rate.add(0x116).write(left as u8);
            RESTED.put(id, frame);
            // The title would have updated them once in each period of their
            // level by now.
            let period = u32::from(read::<u8>(rate, 0x114)).max(1);
            if left != 0 && due && item.due != NOW && frame.wrapping_add(id).is_multiple_of(period) {
                PEOPLE.skipped(false);
            }
        }
    }
}

/// Stands for the title's share of the updates.
unsafe extern "win64" fn share(manager: *mut Manager, list: *const List) {
    // SAFETY: the title's own call, of its function at `SHARE_OF`, with a
    // manager and its list.
    unsafe {
        let mode = mode();
        let items = items(list);
        own::<Pass>(SHARE_OF)(manager, list);
        if mode != Mode::Off {
            settle(mode, manager, items);
        } else if LOWERED.iter().any(|l| l.0.load(Relaxed) == manager as usize)
            && global::<u32>(FRAME).wrapping_sub(LOOKED.load(Relaxed)) > LEFT
        {
            raise(manager);
        }
    }
}

pub(super) const CODE: &[Code] = &[
    Code(0x0500_7760, 0x0500_7875, "426c465d876f13ef0887d91b1f7c25ff33ccb1b4cbf487217aae6f3025e46059"),
    Code(0x0500_7880, 0x0500_7aa7, "91e9bc05a7a0227079a806c9378a5479f66f7ed594044ecb27ac77c3edc79947"),
    Code(LEVELS_OF, 0x0014_16b7, "4508f7f6c587e329ae8a1595bd988568cd7efb83abb06690c1e9672ae68469da"),
    Code(0x054a_67a0, 0x054a_6db9, "618892912bbcbf85aa1b49469af80ee91d92c6493592b4841e67550a0e9de1cb"),
    Code(0x04da_6540, 0x04da_658b, "bc7112e28a700645c1f575a9e0a076650def43900f16fad7897e014ae489f2f2"),
    Code(SHARE_OF, 0x0500_85d6, "c2ea445ec77e39ffe1fe5dfb83bfc721b3942d25b0054e2e5423c5cc0110f390"),
];

/// Places `people`: the levels, the share, and the passes of [`unwatched`],
/// all or none.
///
/// # Safety
/// As [`redirect`]'s.
pub(super) unsafe fn place(base: usize) -> Result<(), String> {
    let mut calls = vec![
        Call { at: 0x0500_77b1, to: LEVELS_OF, with: levels::levels as *const () as usize },
        Call { at: 0x0500_77bc, to: SHARE_OF, with: share as *const () as usize },
    ];
    calls.extend(unwatched::calls());
    // SAFETY: by contract.
    unsafe { redirect(base, &calls) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(metres: f32) -> f32 {
        metres * metres
    }

    #[test]
    fn hidden_leaves_who_is_near_or_fights_alone() {
        let of = |metres: f32, fights| rest(Mode::Hidden, square(metres), fights);
        for metres in [0.0, 24.9, 30.0, 59.9, 60.0] {
            assert_eq!(of(metres, false), None, "{metres}");
        }
        assert_eq!(of(60.1, false), Some(MIDDLE_SECONDS));
        assert_eq!(of(120.1, false), Some(FAR_SECONDS));
        for metres in [0.0, 61.0, 500.0] {
            assert_eq!(of(metres, true), None, "{metres}");
        }
        assert!(!far(Mode::Hidden, square(60.0)) && far(Mode::Hidden, square(60.1)));
        assert!(!far(Mode::Hidden, f32::NAN));
    }

    #[test]
    fn full_rests_as_the_table_says() {
        let of = |metres: f32, fights| rest(Mode::Full, square(metres), fights);
        assert_eq!(of(25.0, false), None);
        assert_eq!(of(25.1, false), Some(NEAR_SECONDS));
        assert_eq!(of(60.1, false), Some(MIDDLE_SECONDS));
        assert_eq!(of(121.0, false), Some(FAR_SECONDS));
        assert_eq!(of(50.0, true), None);
        assert_eq!(of(50.1, true), Some(NEAR_SECONDS));
    }

    #[test]
    fn off_rests_nobody() {
        for metres in [0.0, 70.0, 900.0] {
            assert_eq!(rest(Mode::Off, square(metres), false), None);
            assert!(!far(Mode::Off, square(metres)));
            assert!(!returned(Mode::Off, None, Some(0)));
        }
    }

    #[test]
    fn hidden_is_more_than_eight_frames_all_of_them_watched() {
        assert!(!long(8, 100, 0));
        assert!(long(9, 100, 0));
        assert!(!long(1000, 8, 0), "the option was just turned on");
        assert!(long(1000, 9, 1));
        assert!(!long(1000, 1000, 2), "nobody was looked over in the last frame");
    }

    #[test]
    fn who_comes_back_is_updated_at_once() {
        assert!(returned(Mode::Full, Some(5), None) && returned(Mode::Full, None, None));
        assert!(!returned(Mode::Full, Some(4), None));
        assert!(returned(Mode::Hidden, Some(100), Some(1)));
        assert!(!returned(Mode::Hidden, Some(100), None));
        assert!(!returned(Mode::Hidden, Some(100), Some(50)));
    }

    /// One test for all that goes by the statics.
    #[test]
    fn a_rest_ends_in_its_time_and_the_turns_are_spread() {
        let _alone = super::super::tests::alone();
        let step = 0.02;
        look(1000);
        // Forty people start to rest in one frame, for 0.8 s: 40 frames.
        let ids: Vec<u32> = (1..=40).map(|i| 3 << 17 | i).collect();
        for &id in &ids {
            assert_eq!(left(id, 1000, FAR_SECONDS, step, 0.0, 0), 0, "updated now");
        }
        let mut woke = std::collections::BTreeMap::new();
        for frame in 1001..=1040 {
            look(frame);
            for &id in &ids {
                if woke.contains_key(&id) {
                    continue;
                }
                let waited = (frame - 1000) as f32 * step;
                let left = left(id, frame, FAR_SECONDS, step, waited, 0);
                assert!(left <= 40);
                if left == 0 {
                    woke.insert(id, frame);
                }
            }
        }
        assert_eq!(woke.len(), ids.len(), "all woke");
        assert!(woke.values().all(|f| (1030..=1040).contains(f)));
        let most = (1030..=1040).map(|f| woke.values().filter(|w| **w == f).count()).max().unwrap();
        assert!(most <= 4, "{most} in one frame");
        // Who waited for longer than can be made up for wakes at once.
        assert_eq!(left(ids[0], 1041, FAR_SECONDS, step, 0.88, 7), 0);
        // Who starts to rest between two updates keeps the title's turn.
        assert_eq!(left(3 << 17 | 99, 1041, FAR_SECONDS, step, 0.1, 5), 5);
        // A long frame, and a rest shorter than one.
        assert_eq!(left(3 << 17 | 98, 1041, NEAR_SECONDS, 0.5, 0.0, 9), 1);

        // Hidden: told only from the ninth frame we watch.
        let id = 3 << 17 | 50;
        for frame in 5000..5020 {
            look(frame);
            if SEEN.of(id).is_none() {
                SEEN.put(id, frame);
            }
            assert_eq!(hidden_long(id, frame), frame > 5008, "{frame}");
        }
        look(5100);
        assert!(!hidden_long(id, 5100), "watched again since a moment ago");
        // Two people of one number: the last one put.
        SEEN.put(id + SLOTS as u32, 5100);
        assert_eq!(SEEN.of(id), None);
    }

    #[test]
    fn the_slowest_rate_goes_back_to_what_it_was() {
        let _alone = super::super::tests::alone();
        // SAFETY: managers of the test's own.
        unsafe {
            let mut managers: [Manager; 6] = std::mem::zeroed();
            for (m, hertz) in managers.iter_mut().zip([5.0, 1.0, 3.0, 4.0, 2.0, 7.0]) {
                m.slowest = hertz;
            }
            assert!(lower(&mut managers[0]) && managers[0].slowest == SLOWEST_HERTZ);
            assert!(lower(&mut managers[0]), "again, in the next frame");
            assert_eq!(slowest(), 5.0);
            assert!(lower(&mut managers[1]) && managers[1].slowest == 1.0, "slow enough as it is");
            assert!(lower(&mut managers[2]) && lower(&mut managers[3]) && lower(&mut managers[4]));
            assert!(!lower(&mut managers[5]) && managers[5].slowest == 7.0, "one too many is left alone");
            // The title sets one again meanwhile: that is what goes back.
            managers[2].slowest = 9.0;
            assert!(lower(&mut managers[2]));
            managers[3].slowest = 6.0;
            for m in &mut managers {
                raise(m);
            }
            assert_eq!(managers.map(|m| m.slowest), [5.0, 1.0, 9.0, 6.0, 2.0, 7.0]);
            assert_eq!(slowest(), 0.0);
            let mut odd: Manager = std::mem::zeroed();
            for hertz in [0.0, -1.0, 61.0, f32::NAN] {
                odd.slowest = hertz;
                assert!(!lower(&mut odd));
            }
        }
    }
}
