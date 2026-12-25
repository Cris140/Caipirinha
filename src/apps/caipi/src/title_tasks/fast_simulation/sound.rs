//! `sound` (only in a run that starts with `Full`): the title's side of its
//! sound, 30 times a second.
//!
//! Once a frame the title starts a pass that moves its sounds and starts and
//! ends them; three signals in other passes tell it how far the frame is. The
//! hooks let the pass start in the frames that have its turn. As it goes by
//! the length of the frame, it gets a clock of its own: 77 reads of the
//! title's clocks inside it are aimed at [`Clock`], which holds the time since
//! the pass ran last. The state machine the pass shares with the rest of the
//! title is told what it missed.
//!
//! Those reads are changed before the title runs and stay so. In any mode but
//! `Full` the pass has its turn in every frame, and the clock then holds the
//! length of that frame, the bits of the title's own; only the count of the
//! frames (six reads, all of them for spreading work) starts elsewhere.
//!
//! The kernel's side, which mixes and plays, is not touched.

use std::sync::atomic::{AtomicBool, Ordering::AcqRel, Ordering::Acquire, Ordering::Release};

use caipi_loader::near_data;

use super::count::SOUND;
use super::*;

const GAME_MILLISECONDS: usize = 0x0abb_ef50;
const GAME_RATE: usize = 0x0abb_ef54;
const UNPAUSED_STEP: usize = 0x0a94_3794;
/// Not 0 while the picture is black.
const BLACKED: usize = 0x0745_3ed0;

const START_OF: usize = 0x0274_1fe0;
const DIRECT_OF: usize = 0x0242_fbf0;
const STATE_OF: usize = 0x053e_bea0;
const SIGNALS_OF: [usize; 3] = [0x0054_7b00, 0x0274_2050, 0x0067_ec50];
type Start = unsafe extern "win64" fn();
type Direct = unsafe extern "win64" fn(u32);
type State = unsafe extern "win64" fn(*mut f32);
type Signal = unsafe extern "win64" fn(*mut u8);

/// The time the pass goes by.
#[repr(C)]
#[derive(Default)]
struct Clock {
    step: AtomicU32,
    milliseconds: AtomicU32,
    rate: AtomicU32,
    unpaused: AtomicU32,
    turn: AtomicU32,
    /// Seconds before this frame the state machine was not told of.
    missed: AtomicU32,
}

const STEP: usize = std::mem::offset_of!(Clock, step);
const MILLISECONDS: usize = std::mem::offset_of!(Clock, milliseconds);
const RATE: usize = std::mem::offset_of!(Clock, rate);
const UNPAUSED: usize = std::mem::offset_of!(Clock, unpaused);
const COUNT: usize = std::mem::offset_of!(Clock, turn);

/// Where the clock is, within reach of the code that reads it.
static CLOCK: AtomicUsize = AtomicUsize::new(0);
/// Whether the pass runs in this frame.
static RUNNING: AtomicBool = AtomicBool::new(true);
/// The time of the frames since it ran: seconds, milliseconds, and seconds
/// that go on while the game is paused.
static OWED: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
/// Frames since it ran, and the last frame it was asked in.
static WAITED: AtomicU32 = AtomicU32::new(0);
static ASKED: AtomicU32 = AtomicU32::new(0);

fn clock() -> &'static Clock {
    // SAFETY: zeroed memory of ours, set before a hook is placed.
    unsafe { &*(CLOCK.load(Relaxed) as *const Clock) }
}

/// Whether the pass has its turn, having `waited` so many frames with this
/// one, in the frame `frame` (`moved`: another than last time).
fn turn(period: u32, waited: u32, frame: u32, moved: bool) -> bool {
    waited >= period || moved && frame.wrapping_add(1).is_multiple_of(period)
}

/// # Safety
/// As [`player`]'s.
unsafe fn due() -> bool {
    let step = step();
    // SAFETY: by contract.
    let (frame, blacked) = unsafe { (global::<u32>(FRAME), global::<u32>(BLACKED) != 0) };
    // SAFETY: by contract.
    let game: f32 = unsafe { global(GAME_STEP) };
    let waited = WAITED.load(Relaxed) + 1;
    let moved = ASKED.swap(frame, Relaxed) != frame;
    let due = mode() != Mode::Full
        || blacked
        || step <= 0.0
        || game <= 0.0
        || turn(u32::from(periods(step)[0]), waited, frame, moved);
    WAITED.store(if due { 0 } else { waited }, Relaxed);
    due
}

/// Adds this frame to the time owed.
fn owe(step: f32, milliseconds: u32, unpaused: f32) {
    let add = |owed: &AtomicU32, more: f32| {
        let held = owed.load(Relaxed);
        // The very bits, where there is nothing to add to.
        let sum = if held == 0 { more } else { f32::from_bits(held) + more };
        owed.store(sum.to_bits(), Relaxed);
    };
    add(&OWED[0], step);
    OWED[1].fetch_add(milliseconds, Relaxed);
    add(&OWED[2], unpaused);
}

/// Sets the clock to the time owed, `now` being this frame's and `rate` the
/// title's updates a second.
fn pay(clock: &Clock, now: f32, rate: f32) {
    let [step, milliseconds, unpaused] = std::array::from_fn(|i| OWED[i].swap(0, Relaxed));
    let whole = f32::from_bits(step);
    let rate = if whole > 0.0 && whole != now { 1.0 / whole } else { rate };
    clock.step.store(step, Relaxed);
    clock.milliseconds.store(milliseconds, Relaxed);
    clock.rate.store(rate.to_bits(), Relaxed);
    clock.unpaused.store(unpaused, Relaxed);
    clock.turn.fetch_add(1, Relaxed);
    clock.missed.store((whole - now).max(0.0).to_bits(), Release);
}

/// Adds this frame to the time owed, by the title's clocks.
///
/// # Safety
/// As [`player`]'s.
unsafe fn owe_frame() {
    // SAFETY: by contract.
    unsafe { owe(global(GAME_STEP), global(GAME_MILLISECONDS), global(UNPAUSED_STEP)) }
}

/// Stands for the start of the pass, once a frame.
unsafe extern "win64" fn start() {
    // SAFETY: the title's own call, of its function at `START_OF`.
    unsafe {
        owe_frame();
        let runs = due();
        RUNNING.store(runs, Release);
        if runs {
            if mode() == Mode::Full {
                SOUND.ran();
            }
            pay(clock(), global(GAME_STEP), global(GAME_RATE));
            own::<Start>(START_OF)();
        } else {
            SOUND.skipped(false);
        }
    }
}

/// Stands for the pass where the title runs it at once.
unsafe extern "win64" fn direct(whole: u32) {
    // SAFETY: the title's own call, of its function at `DIRECT_OF`.
    unsafe {
        owe_frame();
        pay(clock(), global(GAME_STEP), global(GAME_RATE));
        own::<Direct>(DIRECT_OF)(whole);
    }
}

/// Stands for the signal `S` to the pass.
unsafe extern "win64" fn signal<const S: usize>(pass: *mut u8) {
    if RUNNING.load(Acquire) {
        // SAFETY: the title's own call, of its function.
        unsafe { own::<Signal>(SIGNALS_OF[S])(pass) };
    }
}

/// Stands for the update of the state machine, which counts two times.
unsafe extern "win64" fn state(machine: *mut f32) {
    let missed = f32::from_bits(clock().missed.swap(0, AcqRel));
    // SAFETY: the title's own call, of its function at `STATE_OF`.
    unsafe {
        if missed > 0.0 {
            for time in [machine.add(2), machine.add(3)] {
                time.write_unaligned(time.read_unaligned() + missed);
            }
        }
        own::<State>(STATE_OF)(machine);
    }
}

/// Reads of one of the title's clocks: which, the field that stands for it,
/// and where the 32-bit displacement of each is, the last of its instruction.
type Reads = (usize, usize, &'static [u32]);

const READS: [Reads; 6] = [
    (
        GAME_STEP,
        STEP,
        &[
            0x21_9c01, 0x31_d5f4, 0x35_8efc, 0x35_ae8a, 0x36_22de, 0x5d_b73c, 0x60_5e25, 0x60_61bc,
            0x60_6356, 0x60_6804, 0x63_6943, 0x63_6995, 0x63_69e7, 0x63_6a39, 0x63_6ac5, 0x63_6af9,
            0x63_6b31, 0x63_6b69, 0x6b_a2ee, 0x9a_de5a, 0xac_6206, 0xac_62b5, 0xac_6447, 0xb4_3acd,
            0xbf_10a5, 0xd8_7ed1, 0xe4_460e, 0xe4_4673, 0xe4_47b6, 0xf2_5dda, 0x105_030e,
            0x105_0475, 0x115_896f, 0x11d_3e5e, 0x243_4d81, 0x243_54b0, 0x243_54f5, 0x243_7336,
            0x243_7574, 0x43e_0085, 0x43e_034a, 0x487_7378, 0x4f1_a564, 0x4f1_a62d, 0x4f1_a71c,
            0x51d_4694, 0x524_bd33, 0x524_bd7a, 0x527_bb33, 0x52c_bb7f, 0x55a_bfb9, 0x55a_bfe8,
            0x55a_c02d,
        ],
    ),
    (
        GAME_MILLISECONDS,
        MILLISECONDS,
        &[
            0x35_bc6d, 0x4c_b588, 0x6b_a0f4, 0xac_6040, 0xad_936d, 0xad_940d, 0xad_94ae, 0xad_94db,
            0x11d_3fef, 0x52c_bbb1, 0x546_ae39, 0x54c_28c0,
        ],
    ),
    (GAME_RATE, RATE, &[0x63_5d1c, 0xb4_2a61, 0x212_1e86, 0x506_ace4]),
    (UNPAUSED_STEP, UNPAUSED, &[0xad_85b5]),
    (TURN, COUNT, &[0x31_8345, 0xc9_d225, 0x486_f4e5, 0x51d_4889]),
    (FRAME, COUNT, &[0x540_4812, 0x540_4d41]),
];
/// One more read of [`FRAME`], with four bytes behind its displacement.
const HALF_MINUTE: u32 = 0x484_ee86;

/// Aims every read at `clock`; an error if one does not read what it should,
/// or cannot reach.
///
/// # Safety
/// `base` is where the title's image is mapped.
unsafe fn own_clock(base: usize, clock: usize) -> Result<Vec<Change>, String> {
    let aim = |read: u32, after: usize, from: usize, field: usize| {
        let at = base + read as usize;
        let end = (at + 4 + after) as i64;
        let to = |address: usize| i32::try_from(address as i64 - end).map(|to| to.to_le_bytes().to_vec());
        match (to(base + from), to(clock + field)) {
            // `patch_all` compares what stands there with `old`.
            (Ok(old), Ok(new)) => Ok(Change { at, old, new }),
            _ => Err(format!("the read at {read:#x} cannot reach the clock")),
        }
    };
    let mut reads = Vec::new();
    for (from, field, all) in READS {
        for &read in all {
            reads.push(aim(read, 0, from, field)?);
        }
    }
    reads.push(aim(HALF_MINUTE, 4, FRAME, COUNT)?);
    Ok(reads)
}

pub(super) const CODE: &[Code] = &[
    Code(0x006e_3ba0, 0x006e_3be5, "3e88149c85a432fbc8502ac45d8898474478d048441d83455a1e107824fb29f0"),
    Code(START_OF, 0x0274_2007, "2286b0773bf046cc9c48c7400df54994f1a9e4c16c44e35506ab7a9f1c263143"),
    Code(0x0274_2010, 0x0274_2036, "4cf4408479dcbf1068ff160fed4b4c1b9a9457665377ce97f7bf0f5cc20b93d0"),
    Code(0x0047_bac0, 0x0047_baec, "4cb17cc004adb9590e5b9b4a8a1599ba4affff910ef4795992e5d1571a9e1a81"),
    Code(0x0054_7b00, 0x0054_7b15, "d168197ca1cb38dbff9f9baefd865dc656f8e7edc436d67b407a94a9c5d3f92b"),
    Code(0x0067_ec50, 0x0067_ec7a, "77a3b919e67859f7f7e125b4039c44004d18b16588467d2c93b425f3142a2a7f"),
    Code(0x0274_2050, 0x0274_2066, "5bfca02b5fdb3be3c7195b7a06cfedd86f767e8e216ad4b0ca863efb7dbbac15"),
];

/// Places the hooks and the clock, all or none.
///
/// # Safety
/// As [`redirect`]'s.
pub(super) unsafe fn place(base: usize) -> Result<(), String> {
    let calls = [
        Call { at: 0x021d_0444, to: START_OF, with: start as *const () as usize },
        Call { at: 0x01d2_9081, to: DIRECT_OF, with: direct as *const () as usize },
        Call { at: 0x00b4_3ddc, to: STATE_OF, with: state as *const () as usize },
        Call { at: 0x0054_7aeb, to: SIGNALS_OF[0], with: signal::<0> as *const () as usize },
        Call { at: 0x03d7_70eb, to: SIGNALS_OF[1], with: signal::<1> as *const () as usize },
        Call { at: 0x0067_ec3b, to: SIGNALS_OF[2], with: signal::<2> as *const () as usize },
    ];
    // SAFETY: by contract.
    unsafe {
        // In reach of all of them from the middle of the code that reads it.
        let clock = near_data(base + 0x0243_4d81, size_of::<Clock>()).map_err(|e| e.to_string())?;
        CLOCK.store(clock, Relaxed);
        let mut changes = redirected(base, &calls)?;
        changes.extend(own_clock(base, clock)?);
        patch_all(&changes).map_err(|e| e.to_string())
    }
}

/// Which field of the clock each read is meant for, and which it reads.
#[cfg(test)]
pub(super) fn aimed(base: usize) -> Vec<(usize, usize)> {
    let of = |read: u32, after: usize, field: usize| {
        let at = base + read as usize;
        // SAFETY: the displacement of an instruction in the image.
        let to = unsafe { (at as *const i32).read_unaligned() } as isize;
        (field, (at + 4 + after).wrapping_add_signed(to).wrapping_sub(CLOCK.load(Relaxed)))
    };
    let all = READS.iter().flat_map(|(_, field, reads)| reads.iter().map(|read| of(*read, 0, *field)));
    all.chain([of(HALF_MINUTE, 4, COUNT)]).collect()
}

/// The clock's step, milliseconds, rate and unpaused step.
#[cfg(test)]
pub(super) fn times() -> [u32; 4] {
    let clock = clock();
    [&clock.step, &clock.milliseconds, &clock.rate, &clock.unpaused].map(|time| time.load(Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_are_seventy_seven_reads_and_no_two_overlap() {
        let mut all: Vec<u32> = READS.iter().flat_map(|(_, _, reads)| reads.iter().copied()).collect();
        all.push(HALF_MINUTE);
        assert_eq!(all.len(), 77);
        all.sort_unstable();
        assert!(all.windows(2).all(|w| w[1] - w[0] >= 4));
    }

    #[test]
    fn the_pass_has_its_turn_in_time() {
        for period in 1..=5 {
            let mut waited = 0;
            let mut ran = 0;
            for frame in 100..160 {
                waited += 1;
                if turn(period, waited, frame, true) {
                    ran += 1;
                    waited = 0;
                }
                assert!(waited < period);
            }
            assert!((60 / period..=60 / period + 1).contains(&ran), "{period}: {ran}");
        }
        assert!(turn(1, 1, 7, false));
        assert!(!turn(2, 1, 7, false), "the same frame again is no turn");
        assert!(turn(2, 2, 7, false), "but it has waited for one");
    }

    /// One test for all that goes by the statics.
    #[test]
    fn no_time_is_lost_and_a_pass_in_every_frame_has_the_titles_clock() {
        let _alone = super::super::tests::alone();
        let clock = Clock::default();
        let of = |a: &AtomicU32| f32::from_bits(a.load(Relaxed));
        // In every frame: the very bits, the rate too.
        for step in [0.016_666_668f32, 0.017_1, 0.0, 1e-9] {
            let rate = 59.123;
            owe(step, 17, step * 2.0);
            pay(&clock, step, rate);
            assert_eq!(of(&clock.step).to_bits(), step.to_bits());
            assert_eq!(of(&clock.unpaused).to_bits(), (step * 2.0).to_bits());
            assert_eq!(of(&clock.rate), rate);
            assert_eq!(clock.milliseconds.load(Relaxed), 17);
            assert_eq!(of(&clock.missed), 0.0);
        }
        // In one of three: the sum, and what the state machine missed.
        for step in [0.01, 0.02, 0.03] {
            owe(step, 10, step);
        }
        pay(&clock, 0.03, 33.0);
        assert!((of(&clock.step) - 0.06).abs() < 1e-6);
        assert!((of(&clock.rate) - 1.0 / 0.06).abs() < 1e-3);
        assert!((of(&clock.missed) - 0.03).abs() < 1e-6);
        assert_eq!(clock.milliseconds.load(Relaxed), 30);
        assert_eq!(clock.turn.load(Relaxed), 5);
        // Paused: no time, and the title's own rate.
        owe(0.0, 0, 0.02);
        pay(&clock, 0.0, 0.0);
        assert_eq!((of(&clock.step), of(&clock.rate), of(&clock.unpaused)), (0.0, 0.0, 0.02));
    }
}
