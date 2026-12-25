//! Which of the engine's threads go before which.
//!
//! A frame is done when two things are: the recording threads have written its lists, which the render thread cut into jobs, and the simulation, whose
//! work the engine's thirteen workers do for the most part, has the next one ready. Then the render thread and the simulation meet, and hand over. On the
//! console each of these threads has its own processor, and which goes first does not matter. On a PC it does (a Ryzen 7 5700X in the city, 14 of its 16
//! logical processors busy): what comes last there has to go before the rest.
//!
//! Which comes last changed as the recording got shorter, and it changes with the place. As long as it was the recording, it helped to have the render
//! thread and the recording threads stand above the workers all the time (`1`): 0.5 ms a frame. (During a job a recording thread does so anyway:
//! [`super::order::raise`]. Between two it holds the lock of the ring the others wait for.) In a heavy place it is the simulation now: the render thread
//! stood 3.6 to 5.7 ms of every frame for it, and it lost as much waiting for processors, four to five of which the recording held.
//!
//! So `3` goes by what the frame waited for ([`super::order`]): the render thread stands above the workers, and so does a recording thread between its
//! jobs and during one the end of the recording hangs on. During any other it stands where the engine has it, below the workers, and Windows does not push
//! it up when it wakes, as long as the simulation is the later of the two.
//!
//! `2` is as `1`, but the workers are not pushed when they wake either, so that they stay below the recording. The simulation lost more by that than the
//! recording won (0.5 ms a frame).
//!
//! `CAIPI_PC_RANKS` says which (`3` unless something is said); `0` leaves the threads as the engine has them, and so does a processor with twelve logical
//! ones or fewer. Several with commas between them take turns ([`ByTurns`]).
use std::cell::Cell;
use std::sync::OnceLock;

use windows::Win32::System::Threading::{
    GetCurrentThread, GetThreadPriority, SetThreadPriority, SetThreadPriorityBoost, THREAD_PRIORITY, THREAD_PRIORITY_TIME_CRITICAL,
};

use crate::render::by_turns::ByTurns;

fn turns() -> &'static ByTurns {
    static TURNS: OnceLock<ByTurns> = OnceLock::new();
    TURNS.get_or_init(|| {
        // (With few processors the recording could keep the workers from all of them.)
        let many = std::thread::available_parallelism().map_or(1, |n| n.get()) > 12;
        let says = std::env::var("CAIPI_PC_RANKS").ok();
        ByTurns::says(Some(if many { says.as_deref().filter(|says| !says.trim().is_empty()).unwrap_or("3") } else { "0" }))
    })
}

/// The way in which the workers are not pushed.
const PUSH: u32 = 2;
/// The way in which the recording gives way to the simulation when that is the later of the two.
const YIELD: u32 = 3;

#[cfg(test)]
thread_local! {
    /// For tests: the way on this thread, whatever the switch says.
    pub(super) static WAY: Cell<Option<u32>> = const { Cell::new(None) };
}

fn way() -> u32 {
    #[cfg(test)]
    if let Some(way) = WAY.get() {
        return way;
    }
    turns().number()
}

/// Whether a job may be recorded as [`Part::Behind`] now.
pub(super) fn yields() -> bool {
    way() == YIELD
}

/// What a thread is to the frame.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Part {
    /// Takes the engine's jobs.
    Worker,
    /// The render thread, or one that records.
    Chain,
    /// One that records something nobody waits for yet.
    Behind,
}

impl Part {
    /// Its rank, for one that the engine gave `own`.
    fn rank(self, own: THREAD_PRIORITY) -> THREAD_PRIORITY {
        match self {
            Part::Worker | Part::Behind => own,
            Part::Chain => THREAD_PRIORITY(own.0.max(THREAD_PRIORITY_TIME_CRITICAL.0)),
        }
    }

    /// Whether it goes up for a moment when it wakes, as Windows does it.
    fn pushed(self, way: u32) -> bool {
        match self {
            Part::Worker => way != PUSH,
            Part::Chain => true,
            Part::Behind => way == 0,
        }
    }
}

/// The calling thread is this part: it has that rank from now on, or its own again.
pub(super) fn stands(part: Part) {
    stand(part, way());
}

#[inline]
fn stand(part: Part, way: u32) {
    thread_local! {
        /// The way this thread stands now, as what, and what the engine gave it (while the way is not 0).
        static NOW: Cell<(u32, Part, THREAD_PRIORITY)> = const { Cell::new((0, Part::Worker, THREAD_PRIORITY(0))) };
    }
    let (now, was, own) = NOW.get();
    // (One of the recording's may take a job of the engine's while it waits. It stays what it is.)
    let part = if part == Part::Worker { was } else { part };
    if now == way && (was == part || way == 0) {
        return;
    }
    // SAFETY: the calling thread's own.
    unsafe {
        let me = GetCurrentThread();
        let own = if now == 0 { THREAD_PRIORITY(GetThreadPriority(me)) } else { own };
        let _ = SetThreadPriority(me, if way == 0 { own } else { part.rank(own) });
        let pushed = part.pushed(way);
        if was.pushed(now) != pushed {
            let _ = SetThreadPriorityBoost(me, !pushed);
        }
        NOW.set((way, part, own));
    }
}

/// For the log; the next turn begins.
pub(super) fn line() -> u32 {
    turns().next_number()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::{GetThreadPriorityBoost, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL};
    use windows::core::BOOL;

    fn now() -> (THREAD_PRIORITY, bool) {
        // SAFETY: the calling thread's own.
        unsafe {
            let mut never = BOOL(0);
            GetThreadPriorityBoost(GetCurrentThread(), &mut never).unwrap();
            (THREAD_PRIORITY(GetThreadPriority(GetCurrentThread())), !never.as_bool())
        }
    }

    fn with(own: THREAD_PRIORITY, f: impl FnOnce() + Send + 'static) {
        let thread = std::thread::spawn(move || {
            unsafe { SetThreadPriority(GetCurrentThread(), own).unwrap() };
            f();
        });
        thread.join().unwrap();
    }

    #[test]
    fn a_thread_gets_its_rank_and_its_own_back() {
        const TOP: THREAD_PRIORITY = THREAD_PRIORITY_TIME_CRITICAL;
        for own in [THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_HIGHEST] {
            for (part, ways) in [
                (Part::Worker, [(own, true), (own, true), (own, false), (own, true)]),
                (Part::Chain, [(own, true), (TOP, true), (TOP, true), (TOP, true)]),
                (Part::Behind, [(own, true), (own, false), (own, false), (own, false)]),
            ] {
                with(own, move || {
                    // (Every way comes after every other.)
                    for way in [0, 1, 1, 0, 2, 2, 0, 3, 3, 0, 1, 2, 1, 3, 2, 3, 1, 0] {
                        stand(part, way);
                        assert_eq!(now(), ways[way as usize], "{part:?} {own:?}: way {way}");
                    }
                });
            }
        }
    }

    #[test]
    fn a_recording_thread_goes_down_for_a_job_and_up_again() {
        with(THREAD_PRIORITY_NORMAL, || {
            for _ in 0..3 {
                stand(Part::Chain, YIELD);
                assert_eq!(now(), (THREAD_PRIORITY_TIME_CRITICAL, true));
                stand(Part::Behind, YIELD);
                assert_eq!(now(), (THREAD_PRIORITY_NORMAL, false));
            }
            // It takes one of the engine's jobs in between.
            stand(Part::Worker, YIELD);
            assert_eq!(now(), (THREAD_PRIORITY_NORMAL, false));
            stand(Part::Chain, YIELD);
            stand(Part::Worker, YIELD);
            assert_eq!(now(), (THREAD_PRIORITY_TIME_CRITICAL, true));
            // The turn ends in the middle of a job.
            stand(Part::Chain, 0);
            assert_eq!(now(), (THREAD_PRIORITY_NORMAL, true));
            stand(Part::Behind, 0);
            assert_eq!(now(), (THREAD_PRIORITY_NORMAL, true));
        });
    }
}
