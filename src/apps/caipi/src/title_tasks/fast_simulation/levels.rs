//! `people`, first part: how often the title's managers of what it animates
//! mean to update each entity.
//!
//! In every frame a manager lists its entities, gives each a score (its
//! distance squared, as if seen from the usual camera), puts it in one of
//! four levels by it, and shares the updates out over the frames of the
//! level's period. The hook stands where the levels are chosen. `Full` has
//! them start at 16, 40 and 100 metres, with 20, 12 and 7.5 updates a second,
//! but keeps the player, whom he aims at, who is close and who fights in the
//! first; what is hidden counts as further away. The manager's own rates,
//! distances and growth are put back behind each call.
//!
//! The other modes leave the levels alone, as they hold for what is seen too;
//! the hook then only takes the length of the frame.

use std::sync::atomic::AtomicU8;

use super::count::LEVELS;
use super::*;

/// Updates a second of the levels after the first, and where each starts, in
/// metres.
const HERTZ: [f32; 3] = [20.0, 12.0, 7.5];
const REACH: [f32; 4] = [0.0, 16.0, 40.0, 100.0];
/// Hidden people start at this many metres of their own to be past the first
/// level at [`REACH`]'s second.
const UNSEEN: f32 = 40.0;
/// Closer than this and seen: always the first level.
const NEAR: f32 = 14.0;
/// Who fights stays in the first level up to here, seen, and in the third at
/// most up to there, hidden.
const FIGHT_SEEN: f32 = 100.0;
pub(super) const FIGHT_UNSEEN: f32 = 50.0;
/// The bits of a listed entity that say it is seen, for this.
const SEEN: u8 = 0xfb;

pub(super) const LEVELS_OF: usize = 0x0014_12a0;
const PED_OF: usize = 0x04da_6540;

#[repr(C)]
pub(super) struct Manager {
    _head: [u8; 0x2c],
    nominal_step: f32,
    _scales: [u8; 0x38],
    /// The least updates a second: no more time than one of them is made up
    /// for at once.
    pub(super) slowest: f32,
    _waits: [u8; 0x28],
    rates: [f32; 4],
    _budget: [u8; 0x48],
    growth: f32,
    _shrink: [u8; 0x10],
    distances: [f32; 4],
}

#[repr(C)]
pub(super) struct List {
    pub(super) capacity: u32,
    pub(super) count: u32,
    pub(super) items: *mut Listed,
}

#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct Listed {
    pub(super) entity: *const u8,
    pub(super) cost: f32,
    _reserved: u32,
    pub(super) score: f32,
    /// The frames it still waits, or 0xff if none.
    pub(super) due: u8,
    pub(super) seen: u8,
    _tail: [u8; 2],
}

const _: () = {
    assert!(std::mem::offset_of!(Manager, nominal_step) == 0x2c);
    assert!(std::mem::offset_of!(Manager, slowest) == 0x68);
    assert!(std::mem::offset_of!(Manager, rates) == 0x94);
    assert!(std::mem::offset_of!(Manager, growth) == 0xec);
    assert!(std::mem::offset_of!(Manager, distances) == 0x100);
    assert!(std::mem::offset_of!(List, items) == 8);
    assert!(std::mem::offset_of!(Listed, score) == 0x10);
    assert!(std::mem::offset_of!(Listed, seen) == 0x15);
    assert!(size_of::<Listed>() == 0x18);
};

pub(super) type Pass = unsafe extern "win64" fn(*mut Manager, *const List);
type PedOf = unsafe extern "win64" fn(u32) -> *const u8;

static HELD: [AtomicU8; 3] = [const { AtomicU8::new(1) }; 3];

/// What `list` holds.
///
/// # Safety
/// It is a manager's list, which nothing else changes for as long.
pub(super) unsafe fn items<'a>(list: *const List) -> &'a mut [Listed] {
    // SAFETY: by contract.
    unsafe {
        match (*list).count as usize {
            0 => &mut [],
            count => std::slice::from_raw_parts_mut((*list).items, count),
        }
    }
}

/// Whether `entity` fights now or did a moment ago; `None` if it is nobody.
///
/// # Safety
/// It is an entity.
pub(super) unsafe fn fighting(entity: *const u8) -> Option<bool> {
    // SAFETY: by contract; the title's own pointers from a person to their
    // mind, null where there is none.
    unsafe {
        if read::<u8>(entity, 0x30) != PED {
            return None;
        }
        let ped = own::<PedOf>(PED_OF)(read(entity, 0x9c));
        if ped.is_null() {
            return None;
        }
        let mind: *const u8 = read(ped, 0x1078);
        if mind.is_null() {
            return Some(false);
        }
        let until: u32 = read(mind, 0x180);
        Some(
            until.wrapping_sub(global(0x0a95_5174)) as i32 > 0
                || read::<u32>(mind, 0x1a0).wrapping_add(read(mind, 0x1ac)) != 0,
        )
    }
}

/// Whom the player aims at, and whom they are locked on.
///
/// # Safety
/// `player` is their entity.
unsafe fn aimed_at(player: *const u8) -> [*const u8; 2] {
    // SAFETY: by contract.
    unsafe {
        let ped = own::<PedOf>(PED_OF)(read(player, 0x9c));
        let aim: *const u8 = if ped.is_null() { std::ptr::null() } else { read(ped, 0x10b0) };
        if aim.is_null() { [std::ptr::null(); 2] } else { [read(aim, 0x4e0), read(aim, 0xf70)] }
    }
}

/// The score of an entity: what it is `apart` from the player, squared, and
/// whether it is `seen` and `fights` (asked only where it matters).
fn kept_close(score: f32, seen: bool, apart: f32, fights: impl Fn() -> bool) -> f32 {
    let often = REACH[2] * REACH[2] * 0.99;
    let near = apart < NEAR * NEAR;
    let may_fight = apart < FIGHT_SEEN * FIGHT_SEEN;
    if seen && (near || may_fight && fights()) {
        0.0
    } else if !seen && score > often && apart < FIGHT_UNSEEN * FIGHT_UNSEEN && fights() {
        often
    } else {
        score
    }
}

/// Gives the entities the scores our levels are chosen by.
///
/// # Safety
/// They are a manager's list.
unsafe fn keep_close(items: &mut [Listed]) {
    // SAFETY: by contract.
    unsafe {
        let player = player();
        if player.is_null() {
            return;
        }
        let targets = aimed_at(player);
        let unseen = (REACH[1] / UNSEEN) * (REACH[1] / UNSEEN);
        let first = REACH[1] * REACH[1];
        for item in items {
            if item.entity.is_null() {
                continue;
            }
            let seen = item.seen & SEEN != 0;
            if !seen {
                item.score *= unseen;
            }
            if item.score >= first {
                item.score = if item.entity == player || targets.contains(&item.entity) {
                    0.0
                } else {
                    let apart = distance_squared(item.entity, player);
                    kept_close(item.score, seen, apart, || fighting(item.entity) == Some(true))
                };
            }
            if item.score >= first {
                LEVELS.skipped(seen);
            } else {
                LEVELS.ran();
            }
        }
    }
}

/// Stands for the title's choice of the levels.
pub(super) unsafe extern "win64" fn levels(manager: *mut Manager, list: *const List) {
    // SAFETY: the title's own call, of its function at `LEVELS_OF`, with a
    // manager and its list.
    unsafe {
        let title = own::<Pass>(LEVELS_OF);
        match mode() {
            Mode::Off => {
                forget_step();
                title(manager, list);
            }
            Mode::Hidden => {
                advance(global(REAL_STEP));
                title(manager, list);
            }
            Mode::Full => {
                let step = advance(global(REAL_STEP));
                keep_close(items(list));
                let was = ((*manager).rates, (*manager).distances, (*manager).growth);
                for (i, period) in steady(&HELD, HERTZ, step).into_iter().enumerate() {
                    // Half a frame off, so that the title's rounding finds it.
                    (*manager).rates[i + 1] = 1.0 / ((f32::from(period) + 0.5) * (*manager).nominal_step);
                }
                (*manager).distances = REACH;
                (*manager).growth = 1.0;
                title(manager, list);
                ((*manager).rates, (*manager).distances, (*manager).growth) = was;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_is_close_or_fights_keeps_the_first_level() {
        let square = |m: f32| m * m;
        let score = square(60.0);
        let of = |seen, apart, fights| kept_close(score, seen, square(apart), || fights);
        assert_eq!(of(true, 13.0, false), 0.0);
        assert_eq!(of(true, 60.0, false), score);
        assert_eq!(of(true, 60.0, true), 0.0);
        assert_eq!(of(true, 101.0, true), score);
        assert_eq!(of(false, 13.0, false), score);
        assert!(of(false, 49.0, true) < square(40.0));
        assert_eq!(of(false, 51.0, true), score);
    }

    #[test]
    fn who_does_not_need_it_is_not_asked_about() {
        assert_eq!(kept_close(1.0, true, 1.0, || unreachable!()), 0.0);
        assert_eq!(kept_close(1.0, false, 1.0, || unreachable!()), 1.0);
    }
}
