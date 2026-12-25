//! `drivers`: how often what drives a vehicle decides.
//!
//! The title's pass over the drivers (0x1032af0) runs each that is due, in
//! every frame but for the few it slices itself. The hook lets the pass run,
//! and then takes the turn back from the drivers that wait: it puts the title's
//! mark that one is due (`driver + 0x60`) to 0, and four fields the pass
//! wrote back to what they were. The title adds up what a driver waited
//! (`driver + 0x68`) and gives it to the next run.
//!
//! `Full` is as in the code this is adapted from: past 15 metres from the
//! player (and the vehicle's own size) 30 times a second, and 15 where the
//! driver may be sliced and does not both show and move. `Hidden` does the same
//! only to vehicles out of the four views and over 65 metres from the player
//! and from the camera.

use super::count::DRIVERS as COUNT;
use super::vehicles::{DISTANCE, DRIVERS, REACH, unseen};
use super::*;

const EVERY: f32 = 15.0;
/// Metres within which a driver looked at decides more often.
const CLOSE: f32 = 25.0;
/// A speed that is none, for this.
const STOPPED: f32 = 0.25;
/// Milliseconds a driver counts as looked at.
const LOOKED: u32 = 500;
/// Drivers held in one frame at most.
const MOST: usize = 512;
/// Bits of a driver: at 0x10 to be updated in every frame, at 0x28 that it may
/// be sliced, and that the title slices it.
const FORCED: u32 = 0x8;
const SLICEABLE: u32 = 0x4;
const SLICED: u32 = 0x10;
/// The state of an entity that is being taken away.
const LEAVING: u32 = 0x7ffe;
/// What the pass writes of a driver it runs.
const KEPT: [usize; 4] = [0x6c, 0x74, 0x84, 0x88];
const NOW: usize = 0x0abb_ef40;

const PASS_OF: usize = 0x0103_2af0;
type Pass = unsafe extern "win64" fn();

static FRAMES: AtomicU32 = AtomicU32::new(0);

/// What a driver is like for the choice of its turns.
struct Driver {
    /// Metres from the player, squared, and those the vehicle itself reaches.
    apart: f32,
    reach: f32,
    looked: bool,
    moves: bool,
    sliceable: bool,
}

/// Every how many frames `driver` decides, `every` being those of 30 and 15
/// times a second.
fn period(driver: &Driver, every: [u8; 2]) -> u32 {
    let within = |metres: f32| driver.apart < (metres + driver.reach) * (metres + driver.reach);
    if within(EVERY) {
        1
    } else if driver.looked && within(CLOSE) {
        u32::from(every[0].div_ceil(2))
    } else {
        u32::from(every[usize::from(driver.sliceable && !(driver.looked && driver.moves))])
    }
}

/// Whether a driver waits in `frame` (its own place in the pool added to it),
/// having waited so many seconds of `step` a frame.
fn waits(frame: u32, period: u32, waited: f32, step: f32) -> bool {
    !frame.is_multiple_of(period) && waited < (period as f32 + 1.25) * step
}

/// Whether `Hidden` lets the driver of `entity` be held.
///
/// # Safety
/// Both are entities.
unsafe fn out_of_sight(entity: *const u8, player: *const u8) -> bool {
    // SAFETY: by contract.
    unsafe {
        let far = DISTANCE + REACH;
        unseen(Mode::Hidden, seen_by(entity)) && nearest_squared(entity, player) > far * far
    }
}

#[derive(Clone, Copy)]
struct Held {
    driver: *mut u8,
    kept: [u32; 4],
}

/// Runs the title's pass, and holds the drivers that wait.
///
/// # Safety
/// In the title's own call of the pass.
unsafe fn hold(mode: Mode) {
    let frame = FRAMES.fetch_add(1, Relaxed);
    let mut held = [Held { driver: std::ptr::null_mut(), kept: [0; 4] }; MOST];
    let mut count = 0;
    // SAFETY: by contract: the pool's drivers, as the pass finds them.
    unsafe {
        let player = player();
        let now: u32 = global(NOW);
        let step = step();
        if !player.is_null() && step > 0.0 {
            let every = periods(step);
            let step = scaled(step);
            each(DRIVERS, |slot, driver| {
                let entity = entity_of(driver).cast_const();
                if entity.is_null()
                    || read::<u32>(entity, 0xa4) & 0xfffe == LEAVING
                    || read::<u8>(driver, 0x63) != 0
                    || read::<u32>(driver, 0x28) & SLICED != 0
                    || read::<u32>(driver, 0x10) & FORCED != 0
                    || count == MOST
                {
                    return;
                }
                if mode == Mode::Hidden && !out_of_sight(entity, player) {
                    return COUNT.ran();
                }
                let like = Driver {
                    apart: distance_squared(entity, player),
                    reach: read::<f32>(driver, 0x4c).clamp(0.0, REACH),
                    looked: read::<u8>(driver, 0x62) != 0 || now.wrapping_sub(read(driver, 0x8c)) < LOOKED,
                    moves: read::<f32>(driver, 0x64) >= STOPPED,
                    sliceable: read::<u32>(driver, 0x28) & SLICEABLE != 0,
                };
                if !waits(frame.wrapping_add(slot), period(&like, every), read(driver, 0x68), step) {
                    return COUNT.ran();
                }
                COUNT.skipped(seen_by(entity) != 0);
                held[count] = Held { driver, kept: KEPT.map(|offset| read(driver, offset)) };
                count += 1;
            });
        }
        own::<Pass>(PASS_OF)();
        for held in &held[..count] {
            held.driver.add(0x60).write(0);
            for (offset, value) in KEPT.into_iter().zip(held.kept) {
                held.driver.add(offset).cast::<u32>().write_unaligned(value);
            }
        }
    }
}

/// Stands for the title's pass over the drivers.
unsafe extern "win64" fn choose() {
    // SAFETY: the title's own call, of its function at `PASS_OF`.
    unsafe {
        match mode() {
            Mode::Off => own::<Pass>(PASS_OF)(),
            mode => hold(mode),
        }
    }
}

pub(super) const CODE: &[Code] = &[
    // It holds the call `vehicles` changes.
    Code(PASS_OF, 0x0103_2b03, "49139f588122c974ea2e30610924be2eddc4bc8a4b7e97ec6b9928b0d50ca035"),
    Code(0x0103_2b10, 0x0103_3245, "72c3218feb0a63736e4b2cf6a6cf618062c4679a5afade03222a3158b3783e9e"),
    Code(0x02e2_a700, 0x02e2_aa04, "ae99f5a0d8ff01bc376210b5eabc078e4902a55f8c05a9ecb95c5f7d4ac1b55a"),
    Code(0x055c_5ef0, 0x055c_5f1e, "75fdd6784e99c87a54d6d4169dce7ca6234814a0f11f73ff868dab777f5d54e6"),
    Code(0x055c_5f20, 0x055c_5f2f, "721f61815ce6b97abee1bcf0654797a1feec16ac721f95b778c61d3a4214e91b"),
];

/// # Safety
/// As [`redirect`]'s.
pub(super) unsafe fn place(base: usize) -> Result<(), String> {
    let calls = [Call { at: 0x02e2_7be4, to: PASS_OF, with: choose as *const () as usize }];
    // SAFETY: by contract.
    unsafe { redirect(base, &calls) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY_FRAMES: [u8; 2] = [2, 4];

    fn driver(metres: f32, reach: f32) -> Driver {
        Driver { apart: metres * metres, reach, looked: false, moves: true, sliceable: true }
    }

    #[test]
    fn who_is_close_decides_in_every_frame() {
        assert_eq!(period(&driver(14.9, 0.0), EVERY_FRAMES), 1);
        assert_eq!(period(&driver(17.0, 3.0), EVERY_FRAMES), 1, "a long one");
        assert_eq!(period(&driver(15.1, 0.0), EVERY_FRAMES), 4);
        assert_eq!(period(&Driver { sliceable: false, ..driver(400.0, 0.0) }, EVERY_FRAMES), 2);
        let looked = Driver { looked: true, ..driver(24.0, 0.0) };
        assert_eq!(period(&looked, EVERY_FRAMES), 1);
        assert_eq!(period(&Driver { apart: 26.0 * 26.0, ..looked }, EVERY_FRAMES), 2);
        assert_eq!(period(&Driver { looked: true, moves: false, ..driver(26.0, 0.0) }, EVERY_FRAMES), 4);
    }

    #[test]
    fn nobody_waits_past_their_turn() {
        let step = 0.02;
        for period in 1..=8 {
            let runs = (0..64).filter(|f| !waits(*f, period, 0.0, step)).count() as u32;
            assert_eq!(runs, 64u32.div_ceil(period));
        }
        assert!(!waits(1, 1, 0.0, step), "period 1 never waits");
        assert!(waits(1, 4, 5.2 * step, step));
        assert!(!waits(1, 4, 5.3 * step, step), "waited for longer already");
        assert!(!waits(1, 4, f32::NAN, step));
    }
}
