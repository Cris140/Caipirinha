//! Who goes first when every processor is busy. In the city (12/22, xperf on
//! an 8-core, 16-thread processor) a frame's critical path spends 13 to 15% of
//! its time in a thread of the title's that is ready and has no processor for
//! more than 50 us, while the threads that translate its lists hold 5.5 of
//! the 16 at the same priority, for lists whose submission is 14 to 18 ms
//! away. Two switches, both runtime-only, off unless set:
//!
//! - `CAIPI_LOCK_HURRY` ([`hurry`], [`helper`]): a thread below the title's job
//!   threads that takes one of the locks of ours the submitting thread, the
//!   recording threads and the translating threads all take runs at the top
//!   while it holds it. Below them it lost its processor with the lock in
//!   hand and they all waited for it to get one again, up to 8 ms (0.6% of
//!   the critical path standing still, 1.7% while the city loads). And the
//!   threads that land flights, which tell the title the card is done, run at
//!   the job threads' priority.
//! - `CAIPI_DEFER_CEDE` ([`starved`]): a translating thread, between two chunks
//!   and with no lock in its hands, gives its processor away for up to a
//!   millisecond when a job thread of the title's was woken and has none, if
//!   the list it translates is still being recorded and it is not far behind
//!   (`crate::list::thin`). Lowering its priority instead
//!   (`CAIPI_DEFER_PRIORITY=ababove`) took its processor away in the middle of
//!   anything, locks held, and made the pace of frames worse.
//!
//! `alternate` for either: on and off in turns of [`TURN`] (`CAIPI_LOCK_HURRY`)
//! and twice that (`CAIPI_DEFER_CEDE`), so that each state of one meets both of
//! the other; every turn said in the log with what its frames took. For one
//! run that stands still.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

const TURN: Duration = Duration::from_secs(10);

/// `THREAD_PRIORITY_NORMAL`, `_HIGHEST` (the title's job threads') and
/// `_TIME_CRITICAL`.
const NORMAL: i32 = 0;
const HIGHEST: i32 = 2;
pub(crate) const TOP: i32 = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Off,
    On,
    Alternate,
}

fn mode(raw: Option<&str>) -> Mode {
    match raw.map(str::trim) {
        Some(v) if v == "1" || v.eq_ignore_ascii_case("on") => Mode::On,
        Some(v) if v.eq_ignore_ascii_case("alternate") => Mode::Alternate,
        _ => Mode::Off,
    }
}

static HURRY: AtomicBool = AtomicBool::new(false);
static CEDE: AtomicBool = AtomicBool::new(false);
/// Set for the run: the switch is on or takes turns.
static HURRY_ASKED: AtomicBool = AtomicBool::new(false);
static CEDE_ASKED: AtomicBool = AtomicBool::new(false);
static MEASURED: AtomicBool = AtomicBool::new(false);

/// Reads the switches, before the translating threads begin.
pub(crate) fn start() {
    let read = |name| mode(std::env::var(name).ok().as_deref());
    let (hurry, cede) = (read("CAIPI_LOCK_HURRY"), read("CAIPI_DEFER_CEDE"));
    HURRY_ASKED.store(hurry != Mode::Off, Relaxed);
    CEDE_ASKED.store(cede != Mode::Off, Relaxed);
    HURRY.store(hurry != Mode::Off, Relaxed);
    CEDE.store(cede != Mode::Off, Relaxed);
    tracing::info!(
        ?hurry,
        ?cede,
        "priorities: low threads go first while they hold a lock the frame waits for (CAIPI_LOCK_HURRY), translating \
         threads give way to the title's job threads between chunks (CAIPI_DEFER_CEDE)"
    );
    if hurry == Mode::Alternate || cede == Mode::Alternate {
        MEASURED.store(true, Relaxed);
        let turns = move || turns(hurry == Mode::Alternate, cede == Mode::Alternate);
        if let Err(error) = std::thread::Builder::new().name("caipi-priority-turns".into()).spawn(turns) {
            MEASURED.store(false, Relaxed);
            tracing::warn!(%error, "priorities: no thread for the turns, left on");
        }
    }
}

/// Whether the turns are measured (`alternate`).
#[inline(always)]
pub(crate) fn measured() -> bool {
    MEASURED.load(Relaxed)
}

// ---------------------------------------------------------------------------
// `CAIPI_LOCK_HURRY`.

/// The calling thread's priority put back when it goes ([`hurry`]).
#[must_use]
pub(crate) struct Hurry(Option<i32>, std::marker::PhantomData<*const ()>);

impl Drop for Hurry {
    #[inline]
    fn drop(&mut self) {
        if let Some(was) = self.0 {
            set_priority(was);
            RAISED.set(false);
        }
    }
}

/// The calling thread at the top until what is returned goes, if it runs
/// below the title's job threads. Made before the lock it is for, so that it
/// goes after it.
#[inline]
pub(crate) fn hurry() -> Hurry {
    let was = if HURRY.load(Relaxed) { raise_if_low() } else { None };
    Hurry(was, std::marker::PhantomData)
}

thread_local! {
    /// This thread runs at the top for a [`Hurry`] of its own.
    static RAISED: Cell<bool> = const { Cell::new(false) };
}

fn raise_if_low() -> Option<i32> {
    /// Calls after which a thread found high is looked at again.
    const LOOK_AGAIN: u32 = 4096;
    thread_local! {
        /// Calls for which this thread is still taken to be high.
        static HIGH: Cell<u32> = const { Cell::new(0) };
    }
    let left = HIGH.get();
    if left != 0 {
        HIGH.set(left - 1);
        return None;
    }
    // (A lock taken under another: not a thread that is high by itself.)
    if RAISED.get() {
        return None;
    }
    let was = priority();
    // (Unreadable reads as i32::MAX: left alone.)
    if was >= HIGHEST {
        HIGH.set(LOOK_AGAIN);
        return None;
    }
    if !set_priority(TOP) {
        return None;
    }
    HURRIED.fetch_add(1, Relaxed);
    RAISED.set(true);
    Some(was)
}

/// A lock's guard, and its holder's [`Hurry`]: the guard goes first.
pub(crate) struct Held<G> {
    guard: G,
    hurry: Hurry,
}

/// What `lock` returns, taken and held in a [`hurry`].
#[inline]
pub(crate) fn held<G>(lock: impl FnOnce() -> G) -> Held<G> {
    let hurry = hurry();
    Held { guard: lock(), hurry }
}

impl<G: std::ops::Deref> std::ops::Deref for Held<G> {
    type Target = G::Target;
    #[inline]
    fn deref(&self) -> &G::Target {
        &self.guard
    }
}

impl<G: std::ops::DerefMut> std::ops::DerefMut for Held<G> {
    #[inline]
    fn deref_mut(&mut self) -> &mut G::Target {
        &mut self.guard
    }
}

impl<'a, T> Held<MutexGuard<'a, T>> {
    /// [`Condvar::wait_timeout`] with this guard.
    pub(crate) fn wait_timeout(self, on: &Condvar, most: Duration) -> Self {
        let Held { guard, hurry } = self;
        let guard = on.wait_timeout(guard, most).unwrap_or_else(|e| e.into_inner()).0;
        Held { guard, hurry }
    }
}

/// Called by the threads that land flights each time round: at the title's
/// job threads' priority, or at the one they were made with.
pub(crate) fn helper() {
    thread_local! {
        static SET: Cell<i32> = const { Cell::new(NORMAL) };
    }
    if !HURRY_ASKED.load(Relaxed) {
        return;
    }
    let want = if HURRY.load(Relaxed) { HIGHEST } else { NORMAL };
    if SET.get() != want && set_priority(want) {
        SET.set(want);
    }
}

fn priority() -> i32 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
        // SAFETY: the pseudo-handle of this thread.
        unsafe { GetThreadPriority(GetCurrentThread()) }
    }
    #[cfg(not(windows))]
    i32::MAX
}

fn set_priority(priority: i32) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
        // SAFETY: the pseudo-handle of this thread.
        unsafe { SetThreadPriority(GetCurrentThread(), priority) != 0 }
    }
    #[cfg(not(windows))]
    {
        let _ = priority;
        false
    }
}

// ---------------------------------------------------------------------------
// `CAIPI_DEFER_CEDE`.

/// Whether translating threads give way now.
#[inline(always)]
pub(crate) fn ceding() -> bool {
    CEDE.load(Relaxed)
}

/// Whether they do at some time of the run.
#[inline(always)]
pub(crate) fn cede_asked() -> bool {
    CEDE_ASKED.load(Relaxed)
}

/// Pools of job threads kept account of, and threads of each.
const POOLS: usize = 4;
const WORKERS: usize = 64;

#[repr(align(64))]
struct Pool([AtomicU64; WORKERS]);

/// When each job thread was woken, in the processor's ticks, until it runs
/// (0: it is not waiting for a processor).
static WOKEN: [Pool; POOLS] = [const { Pool([const { AtomicU64::new(0) }; WORKERS]) }; POOLS];
/// The wake of each that a translating thread gave its processor for.
static CEDED_FOR: [Pool; POOLS] = [const { Pool([const { AtomicU64::new(0) }; WORKERS]) }; POOLS];
/// Threads of each pool seen (the highest place and one).
static SIZES: [AtomicU32; POOLS] = [const { AtomicU32::new(0) }; POOLS];

/// Ticks since its wake for which a job thread counts as without a
/// processor: from ~30 us (one that finds a processor free runs within 5)
/// to ~30 ms (an account left behind by a race), at 3 to 4 GHz.
const STARVED: std::ops::Range<u64> = 100_000..100_000_000;

#[inline]
fn ticks() -> u64 {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: reads the time-stamp counter.
    unsafe {
        std::arch::x86_64::_rdtsc()
    }
    #[cfg(not(target_arch = "x86_64"))]
    0
}

/// Whether [`worker_woken`] and [`worker_runs`] are to be called.
#[inline(always)]
pub fn workers_told() -> bool {
    CEDE_ASKED.load(Relaxed)
}

/// Job thread `worker` of pool `pool` is about to be woken.
#[inline]
pub fn worker_woken(pool: usize, worker: usize) {
    if pool < POOLS && worker < WORKERS {
        if SIZES[pool].load(Relaxed) <= worker as u32 {
            SIZES[pool].fetch_max(worker as u32 + 1, Relaxed);
        }
        WOKEN[pool].0[worker].store(ticks().max(1), Relaxed);
    }
}

/// It runs (called by itself).
#[inline]
pub fn worker_runs(pool: usize, worker: usize) {
    if pool < POOLS && worker < WORKERS {
        let at = &WOKEN[pool].0[worker];
        if at.load(Relaxed) != 0 {
            at.store(0, Relaxed);
        }
    }
}

/// Whether a job thread is woken and has no processor, and no other
/// translating thread gave it one yet: the caller is to.
#[inline]
pub(crate) fn starved() -> bool {
    ceding() && starved_at(ticks())
}

fn starved_at(now: u64) -> bool {
    for ((woken, ceded), size) in WOKEN.iter().zip(&CEDED_FOR).zip(&SIZES) {
        let size = (size.load(Relaxed) as usize).min(WORKERS);
        for (at, ceded) in woken.0[..size].iter().zip(&ceded.0[..size]) {
            let at = at.load(Relaxed);
            if at == 0 || !STARVED.contains(&now.wrapping_sub(at)) {
                continue;
            }
            let before = ceded.load(Relaxed);
            if before != at && ceded.compare_exchange(before, at, Relaxed, Relaxed).is_ok() {
                return true;
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// The turns.

/// Since the start: raises for a lock; processors given away, and for how
/// long; chunks translated; and the time submissions waited for translation.
static HURRIED: AtomicU64 = AtomicU64::new(0);
static CEDED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static CHUNKS: AtomicU64 = AtomicU64::new(0);
static SUBMISSIONS_NS: AtomicU64 = AtomicU64::new(0);
/// The times between presents of the turn, in microseconds.
static TIMES: Mutex<Vec<u32>> = Mutex::new(Vec::new());

pub(crate) fn ceded(time: Duration) {
    CEDED[0].fetch_add(1, Relaxed);
    CEDED[1].fetch_add(time.as_nanos() as u64, Relaxed);
}

#[inline]
pub(crate) fn chunk() {
    if measured() {
        CHUNKS.fetch_add(1, Relaxed);
    }
}

pub(crate) fn submission_waited(ns: u64) {
    SUBMISSIONS_NS.fetch_add(ns, Relaxed);
}

/// A frame was presented `us` after the one before.
pub(crate) fn presented(us: u32) {
    if measured() {
        TIMES.lock().unwrap_or_else(|e| e.into_inner()).push(us);
    }
}

/// Of the times between presents: the median, the 95th and 99th percentiles,
/// and of the change from one to the next the mean and the 95th percentile;
/// in milliseconds.
pub(crate) fn pace(times: &[u32]) -> [f64; 5] {
    if times.len() < 2 {
        return [0.0; 5];
    }
    let mut steps: Vec<u32> = times.windows(2).map(|w| w[0].abs_diff(w[1])).collect();
    let mean = steps.iter().map(|&s| f64::from(s)).sum::<f64>() / steps.len() as f64 / 1e3;
    let mut times = times.to_vec();
    times.sort_unstable();
    steps.sort_unstable();
    let at = |v: &[u32], share: f64| f64::from(v[((v.len() - 1) as f64 * share).round() as usize]) / 1e3;
    [at(&times, 0.5), at(&times, 0.95), at(&times, 0.99), mean, at(&steps, 0.95)]
}

/// The state of turn `n`: `hurry` changes every turn, `cede` every other one.
fn turn(n: u64) -> (bool, bool) {
    (n & 1 == 0, n & 2 == 0)
}

fn turns(hurry: bool, cede: bool) {
    let counts = || {
        [&HURRIED, &CEDED[0], &CEDED[1], &CHUNKS, &SUBMISSIONS_NS].map(|c| c.load(Relaxed))
    };
    let mut n = 0u64;
    let (mut from, mut had) = (crate::lean::Mark::now(), counts());
    loop {
        std::thread::sleep(TURN);
        let (to, has) = (crate::lean::Mark::now(), counts());
        let was = (HURRY.load(Relaxed), CEDE.load(Relaxed));
        let times = std::mem::take(&mut *TIMES.lock().unwrap_or_else(|e| e.into_inner()));
        n += 1;
        let next = turn(n);
        if hurry {
            HURRY.store(next.0, Relaxed);
        }
        if cede {
            CEDE.store(next.1, Relaxed);
        }
        let on = |on| if on { "on" } else { "off" };
        let frames = to.frame.wrapping_sub(from.frame).max(1) as f64;
        let [hurried, times_ceded, ns_ceded, chunks, submissions] =
            std::array::from_fn(|i| has[i].wrapping_sub(had[i]) as f64 / frames);
        let [median, p95, p99, change, change95] = pace(&times);
        tracing::info!(
            "priority turns: hurry {} cede {} over: {frames:.0} frames, {:.2} ms a frame, {:.0} draws a frame; between \
             presents median {median:.1} ms, 95th {p95:.1}, 99th {p99:.1}, change mean {change:.2}, 95th {change95:.1}; \
             process {:.1} ms of processor a frame; translating threads {:.2} Mcycles a frame, {chunks:.0} chunks; \
             submissions waited {:.3} ms a frame; ceded {times_ceded:.2} times a frame, {:.3} ms; locks hurried \
             {hurried:.1} a frame",
            on(was.0),
            on(was.1),
            (to.at - from.at).as_secs_f64() * 1e3 / frames,
            to.draws.wrapping_sub(from.draws) as f64 / frames,
            to.process_us.wrapping_sub(from.process_us) as f64 / 1e3 / frames,
            to.cycles.wrapping_sub(from.cycles) as f64 / frames / 1e6,
            submissions / 1e6,
            ns_ceded / 1e6,
        );
        (from, had) = (to, has);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switches_are_off_unless_asked() {
        assert_eq!(mode(None), Mode::Off);
        assert_eq!(mode(Some("0")), Mode::Off);
        assert_eq!(mode(Some("yes")), Mode::Off);
        assert_eq!(mode(Some(" 1 ")), Mode::On);
        assert_eq!(mode(Some("ON")), Mode::On);
        assert_eq!(mode(Some("Alternate")), Mode::Alternate);
    }

    #[test]
    fn four_turns_meet_every_pair() {
        let mut seen: Vec<_> = (0..4).map(turn).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), 4);
        assert_eq!(turn(0), (true, true), "as the switches begin");
    }

    #[test]
    fn a_woken_worker_without_a_processor_is_given_one_once() {
        // (The last pool: the only test that writes it.)
        let (pool, worker) = (POOLS - 1, 3);
        let now = ticks();
        worker_woken(pool, worker);
        assert!(!starved_at(now), "woken just now");
        let at = WOKEN[pool].0[worker].load(Relaxed);
        assert!(starved_at(at + STARVED.start));
        assert!(!starved_at(at + STARVED.start + 1), "given one already");
        WOKEN[pool].0[worker].store(at + 7, Relaxed);
        assert!(!starved_at(at + 7 + STARVED.end), "left behind long ago");
        worker_runs(pool, worker);
        assert!(!starved_at(at + 7 + STARVED.start), "it runs");
        // Past the last pool or worker: passed over.
        worker_woken(POOLS, 0);
        worker_woken(0, WORKERS);
        worker_runs(POOLS, WORKERS);
    }

    #[test]
    fn the_pace_of_even_frames_does_not_change() {
        assert_eq!(pace(&[]), [0.0; 5]);
        assert_eq!(pace(&[20_000; 9]), [20.0, 20.0, 20.0, 0.0, 0.0]);
        assert_eq!(pace(&[10_000, 30_000, 10_000])[3], 20.0);
    }

    #[cfg(windows)]
    #[test]
    fn a_low_thread_is_raised_only_while_it_holds_the_lock() {
        static LOCK: Mutex<u32> = Mutex::new(0);
        std::thread::spawn(|| {
            // (Whatever the switch: straight to what it does.)
            let taken = || Hurry(raise_if_low(), std::marker::PhantomData);
            assert_eq!(priority(), NORMAL);
            {
                let _outer = taken();
                assert_eq!(priority(), TOP);
                {
                    let _inner = taken();
                    assert_eq!(priority(), TOP);
                }
                assert_eq!(priority(), TOP, "an inner one leaves the outer's raise");
            }
            assert_eq!(priority(), NORMAL);
            {
                let _again = taken();
                assert_eq!(priority(), TOP, "the inner one did not make it out to be high by itself");
            }
            assert_eq!(priority(), NORMAL);
            let mut g = held(|| LOCK.lock().unwrap());
            *g += 1;
            assert_eq!(*g, 1);
            drop(g);
            assert!(LOCK.try_lock().is_ok());
        })
        .join()
        .unwrap();
    }
}
