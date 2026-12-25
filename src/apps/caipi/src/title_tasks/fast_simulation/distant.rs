//! `distant` (`Full` alone): the poses of far vehicles and the materials of
//! far models.
//!
//! Past 60 metres each is worked out 30 times a second, and past 120, 15
//! times; both are further away through a narrower camera. When each was
//! worked out last is kept in two tables by its address ([`Recent`]): two that
//! share a place are worked out in every frame, as is one just come.

use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
use std::ptr;

use super::count::{MATERIALS, POSES};
use super::*;

const AWAY: f32 = 60.0;
pub(super) const FAR_AWAY: f32 = 120.0;
const HERTZ: [f32; 2] = [30.0, 15.0];
/// The most frames anything waits.
const LONGEST: f32 = 6.0;
/// Bits of the views the title draws, by what they are for.
const DRAWN: [usize; 6] = [0x08fd_c4e0, 0x08fd_c4e8, 0x098e_6410, 0x098e_6418, 0x098e_6420, 0x098e_6428];

const POSE_OF: usize = 0x04ec_8c90;
const MATERIALS_OF: usize = 0x04e6_6d30;
const MATERIAL_OF: usize = 0x04e6_6e10;
type Pose = unsafe extern "win64" fn(*mut u8);
type Materials = unsafe extern "win64" fn(*const Span);
type Material = unsafe extern "win64" fn(*const u8, *const u8);

/// A stretch of the title's list of what is seen.
#[repr(C)]
struct Span {
    first: *const Seen,
    count: u32,
}

/// One seen entity.
#[derive(Clone, Copy)]
#[repr(C)]
struct Seen {
    entity: *const u8,
    distance: f32,
    flags: u32,
    fade: u64,
    views: u64,
}

const _: () = assert!(size_of::<Seen>() == 32);

impl Seen {
    fn entity(&self) -> Option<*const u8> {
        (self.flags & 1 != 0 && !self.entity.is_null()).then_some(self.entity)
    }

    fn shown(&self, views: u64) -> bool {
        self.fade >> 8 & views != 0
    }

    fn asked(&self) -> bool {
        self.views >> 48 & 1 != 0
    }
}

/// When things were done last, by their address: a tag of 24 bits and the
/// frame, of 8.
struct Recent<const N: usize>([AtomicU32; N]);

struct Slot<'a> {
    held: &'a AtomicU32,
    tag: u32,
    seed: u8,
}

impl Slot<'_> {
    fn turn(&self) -> Option<u8> {
        let held = self.held.load(Relaxed);
        ((held ^ self.tag) >> 8 == 0).then_some(held as u8)
    }
}

impl<const N: usize> Recent<N> {
    const fn new() -> Self {
        assert!(N.is_power_of_two() && N <= 1 << 16);
        Self([const { AtomicU32::new(0) }; N])
    }

    fn slot(&self, at: *const u8, salt: usize) -> Slot<'_> {
        let mixed = ((at.addr() ^ salt.rotate_left(24)) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mixed = (mixed ^ mixed >> 32).wrapping_mul(0xd6e8_feb8_6659_fd93);
        Slot {
            held: &self.0[at.addr() >> 7 & (N - 1)],
            tag: ((mixed >> 32) as u32 | 1 << 31) & !0xff,
            seed: (mixed >> 24) as u8,
        }
    }
}

static POSED: Recent<{ 1 << 11 }> = Recent::new();
static MODELS: Recent<{ 1 << 15 }> = Recent::new();

/// A frame, and from how far on what waits how many.
struct Turn {
    now: u8,
    beyond: [f32; 2],
    periods: [u8; 2],
}

impl Turn {
    fn new(now: u8, step: f32, angle: f32) -> Option<Turn> {
        if !(0.002..=0.1).contains(&step) || !(1.0..179.0).contains(&angle) {
            return None;
        }
        Some(Turn {
            now,
            beyond: [AWAY, FAR_AWAY].map(|apart| apart * zoom(angle)),
            periods: HERTZ.map(|hertz| (1.0 / (hertz * step)).round().clamp(1.0, LONGEST) as u8),
        })
    }

    /// # Safety
    /// As [`player`]'s.
    unsafe fn begin() -> Option<Turn> {
        // SAFETY: by contract.
        unsafe { Turn::new(global::<u32>(TURN) as u8, global(REAL_STEP), angle()) }
    }

    fn period(&self, apart: f32) -> u8 {
        if apart > self.beyond[1] {
            self.periods[1]
        } else if apart > self.beyond[0] {
            self.periods[0]
        } else {
            1
        }
    }

    fn waits(&self, slot: &Slot<'_>, apart: f32) -> bool {
        let period = self.period(apart);
        period > 1 && slot.turn().is_some_and(|turn| self.now.wrapping_sub(turn) < period)
    }

    /// Takes note that it was done now, though it was `listed` further away
    /// than it is `apart`; one not known yet as if it had been a few frames
    /// ago, so that those come together do not stay so.
    fn ran(&self, slot: &Slot<'_>, listed: f32, apart: f32) {
        let [longest, period] = [listed, apart].map(|apart| self.period(apart));
        if longest == 1 {
            return;
        }
        if period == 1 {
            if slot.turn().is_some() {
                slot.held.store(0, Relaxed);
            }
            return;
        }
        let known = slot.turn().is_some_and(|turn| self.now.wrapping_sub(turn) < 2 * longest);
        let early = longest.saturating_sub(period) + if known { 0 } else { slot.seed % period };
        slot.held.store(slot.tag | u32::from(self.now.wrapping_sub(early)), Relaxed);
    }
}

/// # Safety
/// It is an entity.
unsafe fn from_camera(entity: *const u8) -> f32 {
    // SAFETY: by contract.
    unsafe { distance_squared(entity, camera()) }.sqrt()
}

/// Stands for the pose of a vehicle's part.
unsafe extern "win64" fn pose(part: *mut u8) {
    // SAFETY: the title's own call, of its function at `POSE_OF`.
    unsafe {
        if mode() == Mode::Full {
            let entity = entity_of(part).cast_const();
            if !entity.is_null()
                && let Some(turn) = Turn::begin()
            {
                let slot = POSED.slot(part, read(entity, 0x28));
                let apart = from_camera(entity);
                if turn.waits(&slot, apart) {
                    return POSES.skipped(seen_by(entity) != 0);
                }
                turn.ran(&slot, apart, apart);
            }
            POSES.ran();
        }
        own::<Pose>(POSE_OF)(part);
    }
}

/// Works out the materials of what is due of `seen`, as the title's loop
/// does of all: at most 64, so that what is read next is asked for ahead.
///
/// # Safety
/// They are of the title's list.
unsafe fn update(turn: &Turn, seen: &[Seen], views: u64) {
    let mut due = [(ptr::null::<u8>(), 0.0f32, false); 64];
    let mut count = 0;
    for seen in seen.iter().filter(|seen| seen.shown(views)) {
        let Some(entity) = seen.entity() else { continue };
        let asked = seen.asked();
        if turn.waits(&MODELS.slot(entity, usize::from(asked)), seen.distance) {
            // It is in the list of what is seen.
            MATERIALS.skipped(true);
            continue;
        }
        // SAFETY: a hint.
        unsafe {
            _mm_prefetch::<_MM_HINT_T0>(entity.cast());
            _mm_prefetch::<_MM_HINT_T0>(entity.wrapping_add(0x40).cast());
        }
        due[count] = (entity, seen.distance, asked);
        count += 1;
    }
    // SAFETY: by contract: what the title's own loop reads and calls.
    unsafe {
        let title = own::<Material>(MATERIAL_OF);
        for &(entity, listed, asked) in &due[..count] {
            let slot = MODELS.slot(entity, usize::from(asked));
            let model: *const u8 = read(entity, 0x28);
            if model.is_null() || !asked && read::<u8>(entity, 0x33) & 1 == 0 {
                turn.ran(&slot, listed, listed);
                continue;
            }
            turn.ran(&slot, listed, from_camera(entity));
            MATERIALS.ran();
            title(model.add(0x18), entity);
        }
    }
}

/// Stands for the materials of a stretch of what is seen.
unsafe extern "win64" fn materials(span: *const Span) {
    // SAFETY: the title's own call, of its function at `MATERIALS_OF`.
    unsafe {
        if mode() == Mode::Full
            && (*span).count != 0
            && let Some(turn) = Turn::begin()
        {
            let views = DRAWN.iter().fold(0, |views, rva| views | global::<u64>(*rva));
            let all = std::slice::from_raw_parts((*span).first, (*span).count as usize);
            for seen in all.chunks(64) {
                update(&turn, seen, views);
            }
            return;
        }
        own::<Materials>(MATERIALS_OF)(span);
    }
}

pub(super) const CODE: &[Code] = &[
    Code(0x04ec_8bd0, 0x04ec_8c35, "751b1726fe9d4a527a44c98a33255a21e217c51c00d36bd5f5acd27a2ae426cf"),
    Code(POSE_OF, 0x04ec_8f30, "1c0e9ccdb477ad4e066d36b10b97b1b522f242aa1d540d9d4dd94eb892c6e6a1"),
    Code(MATERIALS_OF, MATERIAL_OF, "d10333e755f7481f3fc1099619024450273d06be67031e595871ba72de2f087c"),
    Code(MATERIAL_OF, 0x04e6_6e8e, "04b6e59982e9ad2bf81bff494524717cfb14987a8b0683d98e60065c21bf68df"),
];

/// # Safety
/// As [`redirect`]'s.
pub(super) unsafe fn place(base: usize) -> Result<(), String> {
    let calls = [
        Call { at: 0x04ec_8c0c, to: POSE_OF, with: pose as *const () as usize },
        Call { at: 0x03d7_7295, to: MATERIALS_OF, with: materials as *const () as usize },
    ];
    // SAFETY: by contract.
    unsafe { redirect(base, &calls) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_far_is_done_in_its_turns_and_what_is_near_in_all() {
        let recent: Recent<16> = Recent::new();
        let at = 0x7000_1280 as *const u8;
        let slot = recent.slot(at, 1);
        for (apart, runs) in [(59.0, 60), (61.0, 20), (121.0, 10)] {
            slot.held.store(0, Relaxed);
            let mut done = 0;
            let mut last = 0;
            for frame in 0..60u8 {
                let turn = Turn::new(frame, 1.0 / 90.0, 50.0).unwrap();
                assert_eq!(turn.periods, [3, 6]);
                if !turn.waits(&slot, apart) {
                    assert!(frame - last <= 6);
                    last = frame;
                    done += 1;
                    turn.ran(&slot, apart, apart);
                }
            }
            assert!((runs..=runs + 1).contains(&done), "{apart}: {done}");
        }
        assert!(Turn::new(0, 0.0, 50.0).is_none() && Turn::new(0, 0.02, f32::NAN).is_none());
        // Closer through a scope, and never in frames as long as a turn.
        assert_eq!(Turn::new(0, 0.01, 10.0).unwrap().period(299.0), 1);
        assert_eq!(Turn::new(0, 0.06, 50.0).unwrap().period(500.0), 1);
    }

    #[test]
    fn two_in_one_place_are_both_done() {
        let recent: Recent<16> = Recent::new();
        let (a, b) = (0x7000_1280 as *const u8, (0x7000_1280 + 16 * 128) as *const u8);
        let turn = Turn::new(9, 0.01, 50.0).unwrap();
        let (a, b) = (recent.slot(a, 0), recent.slot(b, 0));
        assert!(ptr::eq(a.held, b.held));
        turn.ran(&a, 200.0, 200.0);
        assert!(!turn.waits(&b, 200.0));
        turn.ran(&b, 200.0, 200.0);
        assert!(!turn.waits(&a, 200.0));
    }
}
