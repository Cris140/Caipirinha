//! `CAIPI_TRANSLATOR_LEAN` (on unless `0`/`off`): the translating threads'
//! binds wait less for memory. In the city (12/22, xperf) the seven threads
//! that translate the title's lists take 3.5 processors, 2.1 of them in our
//! own code, most of that waiting for lines of memory other threads wrote:
//!
//! - a transient table's records are read where they lie
//!   (`crate::descriptor::record_in_place`): only the title's fill writes
//!   them, which no stripe of `crate::descriptor::writing` counts, so the
//!   512 KB of stripes had nothing to say of them;
//! - what the coming entries of a table name is asked for while the entries
//!   before are looked at (`crate::descriptor::stage::ask`), and a pipeline's
//!   plans before the host's own `SetPipelineState`;
//! - a list's memo keeps the answer for a streamed buffer by its slot, and
//!   asks for no span where there never is one (`crate::draw`'s `Memo`).
//!
//! The same descriptors, copies and calls either way.
//!
//! `alternate`: on and off in turns of [`TURN`], each measured with no
//! recording: what the translating threads' processors spent in it
//! (`QueryThreadCycleTime`), a frame and a draw. For one run that stands
//! still.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

static ON: AtomicBool = AtomicBool::new(true);
static MEASURED: AtomicBool = AtomicBool::new(false);

/// The turns of `alternate`. Half of `CAIPI_DEFER_INHERIT=alternate`'s: with
/// both, each state of one meets both of the other.
const TURN: Duration = Duration::from_secs(10);

/// Whether binds go the lean way now.
#[inline(always)]
pub(crate) fn on() -> bool {
    ON.load(Relaxed)
}

/// Whether the turns are measured (`alternate`).
#[inline(always)]
pub(crate) fn measured() -> bool {
    MEASURED.load(Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    On,
    Off,
    Alternate,
}

fn mode(raw: Option<&str>) -> Mode {
    match raw.map(str::trim) {
        Some(v) if v == "0" || v.eq_ignore_ascii_case("off") => Mode::Off,
        Some(v) if v.eq_ignore_ascii_case("alternate") => Mode::Alternate,
        _ => Mode::On,
    }
}

/// Reads the switch, before the translating threads begin.
pub(crate) fn start() {
    let mode = mode(std::env::var("CAIPI_TRANSLATOR_LEAN").ok().as_deref());
    ON.store(mode != Mode::Off, Relaxed);
    MEASURED.store(mode == Mode::Alternate, Relaxed);
    tracing::info!(?mode, "deferred lists: translating threads wait less for memory (CAIPI_TRANSLATOR_LEAN)");
    if mode == Mode::Alternate
        && let Err(error) = std::thread::Builder::new().name("caipi-lean-turns".into()).spawn(turns)
    {
        MEASURED.store(false, Relaxed);
        tracing::warn!(%error, "translator lean: no thread for the turns, left on");
    }
}

/// Handles of the translating threads (0: none), for [`cycles`].
static THREADS: [AtomicUsize; 64] = [const { AtomicUsize::new(0) }; 64];

/// The calling thread is translating thread `i`.
pub(crate) fn register(i: usize) {
    if !measured() && !crate::urgency::measured() && !crate::pack::measured() {
        return;
    }
    let Some(at) = THREADS.get(i) else { return };
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE};
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, GetCurrentThread, THREAD_QUERY_LIMITED_INFORMATION,
        };
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: a real handle of this thread for this process, kept for the
        // process's life (the thread never ends).
        let made = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                GetCurrentThread(),
                GetCurrentProcess(),
                &mut handle,
                THREAD_QUERY_LIMITED_INFORMATION,
                0,
                0,
            )
        } != 0;
        if made {
            at.store(handle as usize, Relaxed);
        }
    }
    #[cfg(not(windows))]
    let _ = at;
}

/// The processor cycles the translating threads have run so far.
fn cycles() -> u64 {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
        }
        THREADS
            .iter()
            .map(|t| t.load(Relaxed))
            .filter(|&t| t != 0)
            .map(|t| {
                let mut n = 0;
                // SAFETY: a thread handle of ours with the right to ask, and a
                // valid out pointer.
                if unsafe { QueryThreadCycleTime(t as *mut _, &mut n) } != 0 { n } else { 0 }
            })
            .sum()
    }
    #[cfg(not(windows))]
    0
}

/// The process's processor time so far, in microseconds.
fn process_us() -> u64 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: our own process and four valid out pointers.
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) };
        [user, kernel].map(|t| (u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)) / 10).iter().sum()
    }
    #[cfg(not(windows))]
    0
}

/// What a turn is measured by.
#[derive(Clone, Copy)]
pub(crate) struct Mark {
    pub(crate) at: Instant,
    pub(crate) frame: u64,
    pub(crate) draws: u64,
    pub(crate) cycles: u64,
    pub(crate) process_us: u64,
}

impl Mark {
    pub(crate) fn now() -> Self {
        Mark {
            at: Instant::now(),
            frame: crate::frame::current(),
            draws: crate::draw::drawn(),
            cycles: cycles(),
            process_us: process_us(),
        }
    }
}

fn turns() {
    let mut from = Mark::now();
    loop {
        std::thread::sleep(TURN);
        let to = Mark::now();
        let was = on();
        let tables = crate::tablefill::turn();
        ON.store(!was, Relaxed);
        let seconds = (to.at - from.at).as_secs_f64();
        let frames = to.frame.wrapping_sub(from.frame).max(1) as f64;
        let draws = to.draws.wrapping_sub(from.draws).max(1) as f64;
        let cycles = to.cycles.wrapping_sub(from.cycles) as f64;
        tracing::info!(
            "translator lean: turn {} over: {frames:.0} frames, {:.2} ms a frame, {:.0} draws a frame; translating threads \
             {:.2} Mcycles a frame, {:.2} kcycles a draw; process {:.1} ms of processor a frame; tables a frame: {}",
            if was { "on" } else { "off" },
            seconds * 1e3 / frames,
            draws / frames,
            cycles / frames / 1e6,
            cycles / draws / 1e3,
            to.process_us.wrapping_sub(from.process_us) as f64 / 1e3 / frames,
            tables.text(frames),
        );
        from = to;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_on_unless_turned_off() {
        assert_eq!(mode(None), Mode::On);
        assert_eq!(mode(Some("1")), Mode::On);
        assert_eq!(mode(Some(" 0 ")), Mode::Off);
        assert_eq!(mode(Some("OFF")), Mode::Off);
        assert_eq!(mode(Some("alternate ")), Mode::Alternate);
    }
}
