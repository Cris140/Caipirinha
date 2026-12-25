//! Per-phase timing of the title's subrender phases (`CAIPI_PHASE_LOG=1`,
//! off by default), and the lighting split's command-stream parity verifier
//! (`CAIPI_LIGHTING_PARITY=<path>`, below).
//!
//! The phase log is fed from two places in `apps/caipi` `subrender`:
//! - the worker loop's call of `subrender_exec_task` (the hook the LPT
//!   scheduler uses): [`now_us`] before a phase runs, [`task_end`] after,
//!   with the phase's key ([`key_for`], or a lighting part's key);
//! - `run_phases` on the title's render thread: [`frame_begin`] before the
//!   title's function, [`frame_end`] after, each with the render thread's
//!   cycle count (`QueryThreadCycleTime`).
//!
//! A frame here is one `run_phases` call that ran at least one phase. A
//! frame's numbers are folded at the next [`frame_begin`], when every worker
//! of that frame has long finished its bookkeeping. Every [`REPORT_FRAMES`]
//! frames one INFO line for the frame and one for each of the top phases:
//!
//! ```text
//! PHASE_LOG (120fr): frame=23.41ms rp=21.02ms(max 29.10) join_wait=14.20ms(max 22.31) tail=0.04ms span=20.80ms(max 28.40) runs/fr=96.0 workers(ms/fr)=[14.1 13.2 12.9]
//! PHASE_LOG #1 phase=1A fn=+0x15b4aa0 avg=12.10ms max=15.30ms runs/fr=1.00 frames=120 crit=87/120
//! ```
//!
//! - `frame`: from one `run_phases` start to the next.
//! - `rp`: the render thread inside `run_phases`.
//! - `join_wait`: `rp` less the render thread's own CPU time in it (its
//!   cycle count over the TSC rate): the time it was off the CPU, waiting for
//!   the workers' phases (or preempted). Large: the frame waits for the
//!   phases; small: the render thread's own work (or what follows) is the
//!   limit.
//! - `tail`: from the last phase's end to `run_phases`' return.
//! - `span`: from the first phase's start to the last phase's end.
//! - `workers`: each worker thread's time in phases per frame (in the order
//!   the workers ran their first phase).
//! - per phase: `avg` and `max` of its time per frame (all its runs in the
//!   frame), `runs/fr`, the frames it ran in, and `crit`, the frames in which
//!   it was the last phase to finish. `phase` is the title's phase id, or
//!   `1A`/`1B`/`1C` for the lighting split's parts, or `other` (an id of
//!   [`KEY_OTHER`] or more).
//!
//! Off: one relaxed load of a cached bool at each hook. On: a clock read and
//! a few relaxed atomic adds per phase, no lock and no allocation; the render
//! thread takes an uncontended lock once a frame.
//!
//! The same timing also feeds, apart from the log, the learned phase times
//! ([`learn_init`], below) that the LPT scheduler's `measured` mode and
//! `CAIPI_CRIT_CORE` read.

use std::cell::Cell;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// The keys a phase is counted under: its id below [`KEY_OTHER`], then the
/// keys of their own.
pub const KEYS: usize = 256;
/// A phase id of this or more.
pub const KEY_OTHER: u16 = 250;
/// The lighting split's parts (part A is the title's phase 1 itself).
pub const KEY_LIGHT_A: u16 = 251;
pub const KEY_LIGHT_B: u16 = 252;
pub const KEY_LIGHT_C: u16 = 253;
/// Frames per report.
pub const REPORT_FRAMES: u32 = 120;
/// Phases per report, by time (and any other that was the critical one in a
/// tenth of the frames).
const TOP: usize = 14;
/// Worker threads told apart; more share the last.
const WORKERS: usize = 16;

static LOG_ON: AtomicBool = AtomicBool::new(false);
static T0: OnceLock<Instant> = OnceLock::new();

/// One key's phases in the frame being recorded.
struct Slot {
    sum_us: AtomicU64,
    end_us: AtomicU64,
    runs: AtomicU32,
    fn_rva: AtomicU32,
    /// The first start of a run of the key in the frame ([`now_us`]).
    start_us: AtomicU64,
    /// When the key was first seen queued in the frame ([`queued`]).
    queued_us: AtomicU64,
    /// The frame's batch it was first seen queued in (0 first).
    batch: AtomicU32,
    /// The phase object and what it waits on (`dep_sem`, 0: nothing), as
    /// last seen queued.
    obj: AtomicU64,
    dep: AtomicU64,
}

impl Slot {
    const fn new() -> Self {
        Self {
            sum_us: AtomicU64::new(0),
            end_us: AtomicU64::new(0),
            runs: AtomicU32::new(0),
            fn_rva: AtomicU32::new(0),
            start_us: AtomicU64::new(u64::MAX),
            queued_us: AtomicU64::new(u64::MAX),
            batch: AtomicU32::new(u32::MAX),
            obj: AtomicU64::new(0),
            dep: AtomicU64::new(0),
        }
    }
}

static SLOTS: [Slot; KEYS] = [const { Slot::new() }; KEYS];
/// Batches of phases the render thread has handed the workers this frame
/// ([`batch_next`]).
static BATCH: AtomicU32 = AtomicU32::new(0);
static FIRST_START: AtomicU64 = AtomicU64::new(u64::MAX);
static LAST_END: AtomicU64 = AtomicU64::new(0);
static WORKER_BUSY: [AtomicU64; WORKERS] = [const { AtomicU64::new(0) }; WORKERS];
static NEXT_WORKER: AtomicU32 = AtomicU32::new(0);
static WINDOW: Mutex<Option<Window>> = Mutex::new(None);

thread_local! {
    static WORKER: Cell<u8> = const { Cell::new(u8::MAX) };
}

/// Reads `CAIPI_PHASE_LOG` (a switch, `caipi_core::switch`) once; call before
/// the hooks that feed the log are placed. Whether it is on.
pub fn log_init() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !crate::switch::on("CAIPI_PHASE_LOG") {
            return false;
        }
        T0.get_or_init(Instant::now);
        *WINDOW.lock().unwrap_or_else(|e| e.into_inner()) = Some(Window::new(tsc(), now_us()));
        LOG_ON.store(true, Ordering::Release);
        tracing::info!("phase log: on (CAIPI_PHASE_LOG), a report every {REPORT_FRAMES} frames");
        true
    })
}

/// Whether the phase log is on.
#[inline]
pub fn log_on() -> bool {
    LOG_ON.load(Ordering::Relaxed)
}

/// Microseconds since [`log_init`].
#[inline]
pub fn now_us() -> u64 {
    T0.get().map_or(0, |t0| t0.elapsed().as_micros() as u64)
}

#[inline]
fn tsc() -> u64 {
    // SAFETY: `rdtsc` has no preconditions on x86-64.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// The key of the title's phase `id`.
#[inline]
pub fn key_for(id: u32) -> u16 {
    if id < u32::from(KEY_OTHER) { id as u16 } else { KEY_OTHER }
}

fn key_name(key: usize) -> String {
    match key as u16 {
        KEY_LIGHT_A => "1A".to_owned(),
        KEY_LIGHT_B => "1B".to_owned(),
        KEY_LIGHT_C => "1C".to_owned(),
        KEY_OTHER => "other".to_owned(),
        _ => key.to_string(),
    }
}

/// The calling worker's index (in the order the workers first ran a phase;
/// more than [`WORKERS`] share the last).
#[inline]
pub fn worker_index() -> usize {
    WORKER.with(|w| {
        let mut i = w.get();
        if i == u8::MAX {
            i = NEXT_WORKER.fetch_add(1, Ordering::Relaxed).min(WORKERS as u32 - 1) as u8;
            w.set(i);
        }
        usize::from(i)
    })
}

/// A phase of key `key` (whose function is at title + `fn_rva`) that ran
/// from `start_us` to `end` ([`now_us`]) has ended, on the calling worker.
#[inline]
pub fn task_end(key: u16, fn_rva: u32, start_us: u64, end: u64) {
    if !log_on() {
        return;
    }
    let took = end.saturating_sub(start_us);
    let slot = &SLOTS[usize::from(key).min(KEYS - 1)];
    slot.sum_us.fetch_add(took, Ordering::Relaxed);
    slot.end_us.fetch_max(end, Ordering::Relaxed);
    slot.runs.fetch_add(1, Ordering::Relaxed);
    if slot.fn_rva.load(Ordering::Relaxed) != fn_rva {
        slot.fn_rva.store(fn_rva, Ordering::Relaxed);
    }
    slot.start_us.fetch_min(start_us, Ordering::Relaxed);
    FIRST_START.fetch_min(start_us, Ordering::Relaxed);
    LAST_END.fetch_max(end, Ordering::Relaxed);
    WORKER_BUSY[worker_index()].fetch_add(took, Ordering::Relaxed);
}

/// The render thread hands the workers a batch of phases: the batch's number
/// in the frame (0 first), for [`queued`].
#[inline]
pub fn batch_next() -> u32 {
    BATCH.fetch_add(1, Ordering::Relaxed)
}

/// A phase of key `key` is seen queued for the workers, in the frame's batch
/// `batch` ([`batch_next`]): the log's `queued` and `batch` take the first.
/// `obj` is the phase object, `dep` what it waits on (its `dep_sem`, 0 for
/// nothing): the log names the last of each, to match a waiting phase with
/// the one it waits on.
#[inline]
pub fn queued(key: u16, batch: u32, obj: usize, dep: usize) {
    if !log_on() {
        return;
    }
    let slot = &SLOTS[usize::from(key).min(KEYS - 1)];
    slot.queued_us.fetch_min(now_us(), Ordering::Relaxed);
    slot.batch.fetch_min(batch, Ordering::Relaxed);
    slot.obj.store(obj as u64, Ordering::Relaxed);
    slot.dep.store(dep as u64, Ordering::Relaxed);
}

/// The render thread enters `run_phases`; `cycles` is its cycle count. Folds
/// the frame before, and logs a report when one is due.
pub fn frame_begin(cycles: u64) {
    if !log_on() {
        return;
    }
    let now = now_us();
    let lines = {
        let mut guard = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        let Some(w) = guard.as_mut() else { return };
        let lines = if w.open { fold(w, now) } else { None };
        BATCH.store(0, Ordering::Relaxed);
        w.open = false;
        w.entered = true;
        w.enter_us = now;
        w.enter_cycles = cycles;
        lines
    };
    for line in lines.into_iter().flatten() {
        tracing::info!("{line}");
    }
}

/// The render thread leaves `run_phases`; `cycles` is its cycle count.
pub fn frame_end(cycles: u64) {
    if !log_on() {
        return;
    }
    let now = now_us();
    let mut guard = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(w) = guard.as_mut() {
        w.exit_us = now;
        w.exit_cycles = cycles;
        w.open = w.entered;
    }
}

/// Takes the frame's counts from the slots into `w` (the next frame's
/// `run_phases` begins at `next_enter_us`); the report's lines when one is due.
fn fold(w: &mut Window, next_enter_us: u64) -> Option<Vec<String>> {
    let mut crit: Option<(usize, u64)> = None;
    for (key, slot) in SLOTS.iter().enumerate() {
        let runs = slot.runs.swap(0, Ordering::Relaxed);
        if runs == 0 {
            continue;
        }
        let sum = slot.sum_us.swap(0, Ordering::Relaxed);
        let end = slot.end_us.swap(0, Ordering::Relaxed);
        let start = slot.start_us.swap(u64::MAX, Ordering::Relaxed);
        let queued = slot.queued_us.swap(u64::MAX, Ordering::Relaxed);
        let batch = slot.batch.swap(u32::MAX, Ordering::Relaxed);
        let obj = slot.obj.swap(0, Ordering::Relaxed);
        let dep = slot.dep.swap(0, Ordering::Relaxed);
        w.add_phase(key, sum, runs, slot.fn_rva.load(Ordering::Relaxed));
        // From `run_phases`' start (the frame being folded's).
        let enter = w.enter_us;
        let k = &mut w.keys[key.min(KEYS - 1)];
        if start != u64::MAX {
            k.start_sum += start.saturating_sub(enter);
            k.start_frames += 1;
        }
        k.end_sum += end.saturating_sub(enter);
        if queued != u64::MAX && batch != u32::MAX {
            k.queued_sum += queued.saturating_sub(enter);
            k.batch_sum += u64::from(batch) + 1;
            k.queued_frames += 1;
            k.obj = obj;
            k.dep = dep;
            if dep != 0 {
                k.dep_frames += 1;
            }
        }
        if crit.is_none_or(|(_, e)| end > e) {
            crit = Some((key, end));
        }
    }
    let first = FIRST_START.swap(u64::MAX, Ordering::Relaxed);
    let last = LAST_END.swap(0, Ordering::Relaxed);
    for (i, busy) in WORKER_BUSY.iter().enumerate() {
        w.worker_busy[i] += busy.swap(0, Ordering::Relaxed);
    }
    w.batches_sum += u64::from(BATCH.swap(0, Ordering::Relaxed));
    let (crit, _) = crit?;
    w.calibrate(tsc(), next_enter_us);
    let rp_us = w.exit_us.saturating_sub(w.enter_us);
    let wait_us = w.ticks_per_us.map(|rate| {
        let cpu_us = (w.exit_cycles.saturating_sub(w.enter_cycles) as f64 / rate) as u64;
        rp_us.saturating_sub(cpu_us)
    });
    let times = FrameTimes {
        interval_us: next_enter_us.saturating_sub(w.enter_us),
        rp_us,
        wait_us,
        tail_us: w.exit_us.saturating_sub(last),
        span_us: last.saturating_sub(first),
    };
    if !w.close_frame(crit, &times) {
        return None;
    }
    let lines = w.report();
    w.reset();
    Some(lines)
}

/// A key's counts over the report's frames.
#[derive(Clone, Copy, Default)]
struct KeyWin {
    sum_us: u64,
    max_us: u64,
    runs: u64,
    frames: u32,
    crit: u32,
    fn_rva: u32,
    /// Its first start, from `run_phases`' start, summed over the frames.
    start_sum: u64,
    start_frames: u32,
    /// When first seen queued, from `run_phases`' start, and in which batch
    /// (1 first), summed over the frames it was seen queued in.
    queued_sum: u64,
    batch_sum: u64,
    queued_frames: u32,
    /// Its last end, from `run_phases`' start, summed over its frames.
    end_sum: u64,
    /// The frames it was seen queued waiting on another, and the last
    /// object and `dep_sem` seen.
    dep_frames: u32,
    obj: u64,
    dep: u64,
}

/// One frame's render-thread times.
struct FrameTimes {
    interval_us: u64,
    rp_us: u64,
    wait_us: Option<u64>,
    tail_us: u64,
    span_us: u64,
}

/// The report being gathered, and the render thread's frame in progress.
struct Window {
    keys: Vec<KeyWin>,
    frames: u32,
    interval_sum: u64,
    rp_sum: u64,
    rp_max: u64,
    wait_sum: u64,
    wait_max: u64,
    wait_frames: u32,
    tail_sum: u64,
    span_sum: u64,
    span_max: u64,
    runs_sum: u64,
    batches_sum: u64,
    worker_busy: [u64; WORKERS],
    // The frame in progress.
    entered: bool,
    open: bool,
    enter_us: u64,
    enter_cycles: u64,
    exit_us: u64,
    exit_cycles: u64,
    // TSC ticks per microsecond, from [`log_init`] on.
    cal_tsc: u64,
    cal_us: u64,
    ticks_per_us: Option<f64>,
}

impl Window {
    fn new(cal_tsc: u64, cal_us: u64) -> Self {
        Self {
            keys: vec![KeyWin::default(); KEYS],
            frames: 0,
            interval_sum: 0,
            rp_sum: 0,
            rp_max: 0,
            wait_sum: 0,
            wait_max: 0,
            wait_frames: 0,
            tail_sum: 0,
            span_sum: 0,
            span_max: 0,
            runs_sum: 0,
            batches_sum: 0,
            worker_busy: [0; WORKERS],
            entered: false,
            open: false,
            enter_us: 0,
            enter_cycles: 0,
            exit_us: 0,
            exit_cycles: 0,
            cal_tsc,
            cal_us,
            ticks_per_us: None,
        }
    }

    /// The TSC rate, once a fifth of a second has passed since [`log_init`].
    fn calibrate(&mut self, tsc_now: u64, us_now: u64) {
        let us = us_now.saturating_sub(self.cal_us);
        if us >= 200_000 {
            self.ticks_per_us = Some(tsc_now.saturating_sub(self.cal_tsc) as f64 / us as f64).filter(|&r| r > 0.0);
        }
    }

    fn add_phase(&mut self, key: usize, sum_us: u64, runs: u32, fn_rva: u32) {
        let k = &mut self.keys[key.min(KEYS - 1)];
        k.sum_us += sum_us;
        k.max_us = k.max_us.max(sum_us);
        k.runs += u64::from(runs);
        k.frames += 1;
        k.fn_rva = fn_rva;
        self.runs_sum += u64::from(runs);
    }

    /// Closes a frame whose last phase to end was `crit`'s; whether a report
    /// is due.
    fn close_frame(&mut self, crit: usize, t: &FrameTimes) -> bool {
        self.keys[crit.min(KEYS - 1)].crit += 1;
        self.frames += 1;
        self.interval_sum += t.interval_us;
        self.rp_sum += t.rp_us;
        self.rp_max = self.rp_max.max(t.rp_us);
        if let Some(wait) = t.wait_us {
            self.wait_sum += wait;
            self.wait_max = self.wait_max.max(wait);
            self.wait_frames += 1;
        }
        self.tail_sum += t.tail_us;
        self.span_sum += t.span_us;
        self.span_max = self.span_max.max(t.span_us);
        self.frames >= REPORT_FRAMES
    }

    /// The keys to report: the [`TOP`] by time, then any other that was the
    /// critical phase in a tenth of the frames.
    fn top_keys(&self) -> Vec<usize> {
        let mut by_time: Vec<usize> = (0..KEYS).filter(|&k| self.keys[k].frames > 0).collect();
        by_time.sort_by(|&a, &b| self.keys[b].sum_us.cmp(&self.keys[a].sum_us).then(a.cmp(&b)));
        let mut top: Vec<usize> = by_time.iter().copied().take(TOP).collect();
        top.extend(by_time.iter().skip(TOP).filter(|&&k| self.keys[k].crit * 10 >= self.frames));
        top
    }

    fn report(&self) -> Vec<String> {
        let n = f64::from(self.frames.max(1));
        let ms = |us: u64| us as f64 / 1000.0;
        let wait = if self.wait_frames > 0 {
            format!(
                "{:.2}ms(max {:.2})",
                self.wait_sum as f64 / f64::from(self.wait_frames) / 1000.0,
                ms(self.wait_max)
            )
        } else {
            "n/a".to_owned()
        };
        let workers: Vec<String> = self
            .worker_busy
            .iter()
            .filter(|&&busy| busy > 0)
            .map(|&busy| format!("{:.1}", busy as f64 / n / 1000.0))
            .collect();
        let mut lines = vec![format!(
            "PHASE_LOG ({}fr): frame={:.2}ms rp={:.2}ms(max {:.2}) join_wait={wait} tail={:.2}ms span={:.2}ms(max {:.2}) runs/fr={:.1} batches/fr={:.1} workers(ms/fr)=[{}]",
            self.frames,
            self.interval_sum as f64 / n / 1000.0,
            self.rp_sum as f64 / n / 1000.0,
            ms(self.rp_max),
            self.tail_sum as f64 / n / 1000.0,
            self.span_sum as f64 / n / 1000.0,
            ms(self.span_max),
            self.runs_sum as f64 / n,
            self.batches_sum as f64 / n,
            workers.join(" "),
        )];
        for (rank, key) in self.top_keys().into_iter().enumerate() {
            let k = &self.keys[key];
            // When it starts and when it is queued, from `run_phases`' start,
            // and in which batch: a phase queued late, or left waiting for a
            // free worker, shows here.
            let start = if k.start_frames > 0 {
                format!(
                    " start=+{:.2}ms end=+{:.2}ms",
                    k.start_sum as f64 / f64::from(k.start_frames) / 1000.0,
                    k.end_sum as f64 / f64::from(k.frames.max(1)) / 1000.0
                )
            } else {
                String::new()
            };
            let queued = if k.queued_frames > 0 {
                let q = f64::from(k.queued_frames);
                format!(
                    " queued=+{:.2}ms batch={:.1} waits={}/{} obj={:#x} dep={:#x}",
                    k.queued_sum as f64 / q / 1000.0,
                    k.batch_sum as f64 / q,
                    k.dep_frames,
                    k.queued_frames,
                    k.obj,
                    k.dep
                )
            } else {
                String::new()
            };
            lines.push(format!(
                "PHASE_LOG #{} phase={} fn=+{:#x} avg={:.2}ms max={:.2}ms runs/fr={:.2} frames={} crit={}/{}{start}{queued}",
                rank + 1,
                key_name(key),
                k.fn_rva,
                k.sum_us as f64 / n / 1000.0,
                ms(k.max_us),
                k.runs as f64 / n,
                k.frames,
                k.crit,
                self.frames,
            ));
        }
        lines
    }

    /// Clears the report's counts, keeping the frame in progress and the rate.
    fn reset(&mut self) {
        let mut fresh = Window::new(self.cal_tsc, self.cal_us);
        fresh.entered = self.entered;
        fresh.open = self.open;
        fresh.enter_us = self.enter_us;
        fresh.enter_cycles = self.enter_cycles;
        fresh.exit_us = self.exit_us;
        fresh.exit_cycles = self.exit_cycles;
        fresh.ticks_per_us = self.ticks_per_us;
        *self = fresh;
    }
}

// ============================================================================
// Learned phase times (the LPT scheduler's `measured` mode, `CAIPI_CRIT_CORE`)
// ============================================================================
//
// Fed from the same place as the log (the worker loop's hook, one clock read
// before and one after a phase), with or without the log:
// - each run of a key moves that key's average run time ([`LEARN_RUN`], an
//   EWMA of 1/16 per run, a sample capped at 100 ms so a loading stall does
//   not stick), by a relaxed load and store: two workers running the same
//   key at once may lose one sample, nothing else;
// - each run keeps the latest end of its key in the frame, and which worker
//   ran it;
// - once a frame, on the render thread, [`learn_frame_fold`] takes the key
//   that ended last (the frame's critical phase) and moves each key that ran
//   towards 1 (critical) or 0 (not) ([`LEARN_CRIT`], an EWMA of 1/32 per
//   frame).
// No lock, no allocation; the reorder reads one relaxed load per queued
// phase ([`learned_weight`]).

/// The cap on one run's sample.
const LEARN_CAP_US: u64 = 100_000;
/// Frames between the learned times' report lines.
const LEARN_REPORT_FRAMES: u32 = 2_400;
/// A critical share of 1.
const CRIT_ONE: i64 = 65_536;

static LEARN_ON: AtomicBool = AtomicBool::new(false);
/// Per key: one run's average time in 1/16 us (0: never run).
static LEARN_RUN: [AtomicU32; KEYS] = [const { AtomicU32::new(0) }; KEYS];
/// Per key: the latest end ([`now_us`]) of a run in the frame (0: none).
static LEARN_END: [AtomicU64; KEYS] = [const { AtomicU64::new(0) }; KEYS];
/// Per key: the worker of the run that ended latest in the frame.
static LEARN_WORKER: [AtomicU8; KEYS] = [const { AtomicU8::new(0) }; KEYS];
/// Per key: how often it is the frame's critical phase, in 1/65536.
static LEARN_CRIT: [AtomicU32; KEYS] = [const { AtomicU32::new(0) }; KEYS];
/// Per key: seen waiting on another phase (not movable by the reorder).
static LEARN_DEP: [AtomicBool; KEYS] = [const { AtomicBool::new(false) }; KEYS];
static LEARN_FRAMES: AtomicU32 = AtomicU32::new(0);

/// Starts the learned phase times (idempotent); `why` names the switch that
/// asked, for the one startup line.
pub fn learn_init(why: &str) {
    T0.get_or_init(Instant::now);
    if !LEARN_ON.swap(true, Ordering::AcqRel) {
        tracing::info!(
            "phase times: learned per phase from the worker hook for {why} (an average of each run, how often it ends a frame's phases last; a line every {LEARN_REPORT_FRAMES} frames)"
        );
    }
}

/// Whether the learned phase times are fed.
#[inline]
pub fn learning() -> bool {
    LEARN_ON.load(Ordering::Relaxed)
}

/// One EWMA step of a run's average (1/16 us) towards `took_us`.
#[inline]
fn run_step(old: u32, took_us: u64) -> u32 {
    let sample = (took_us.min(LEARN_CAP_US) as u32) * 16;
    if old == 0 { sample.max(1) } else { old - old / 16 + sample / 16 }
}

/// One EWMA step of a critical share (1/65536, fine enough that a step of
/// 1/32 does not stall near 0 or 1) towards 1 or 0.
#[inline]
fn crit_step(old: u32, was: bool) -> u32 {
    let target: i64 = if was { CRIT_ONE } else { 0 };
    (i64::from(old) + (target - i64::from(old)) / 32).clamp(0, CRIT_ONE) as u32
}

/// A run of key `key` from `start_us` to `end_us` ([`now_us`]), on the
/// calling worker.
#[inline]
pub fn learn_run(key: u16, start_us: u64, end_us: u64) {
    if !learning() {
        return;
    }
    let k = usize::from(key).min(KEYS - 1);
    let run = &LEARN_RUN[k];
    run.store(run_step(run.load(Ordering::Relaxed), end_us.saturating_sub(start_us)), Ordering::Relaxed);
    let end = end_us.max(1);
    if LEARN_END[k].fetch_max(end, Ordering::Relaxed) <= end {
        LEARN_WORKER[k].store(worker_index() as u8, Ordering::Relaxed);
    }
}

/// Key `key` was seen queued waiting on another phase (for the report only).
#[inline]
pub fn learn_dependent(key: u16) {
    let flag = &LEARN_DEP[usize::from(key).min(KEYS - 1)];
    if !flag.load(Ordering::Relaxed) {
        flag.store(true, Ordering::Relaxed);
    }
}

/// Key `key`'s weight for the reorder, in us: its average run, raised by
/// its critical share (a phase that ends the frame half the time weighs
/// half again). 0 for a key never run.
#[inline]
pub fn learned_weight(key: u16) -> u32 {
    let k = usize::from(key).min(KEYS - 1);
    weight_of(LEARN_RUN[k].load(Ordering::Relaxed), LEARN_CRIT[k].load(Ordering::Relaxed))
}

#[inline]
fn weight_of(run: u32, crit: u32) -> u32 {
    let us = u64::from(run / 16);
    (us + us * u64::from(crit) / CRIT_ONE as u64).min(u64::from(u32::MAX)) as u32
}

/// On the render thread, as `run_phases` begins: folds the frame before
/// (whose workers have long finished their bookkeeping). Its critical key
/// and the worker that ran it, if any phase ran.
pub fn learn_frame_fold() -> Option<(u16, u8)> {
    if !learning() {
        return None;
    }
    let mut ends = [0u64; KEYS];
    let mut crit: Option<(usize, u64)> = None;
    for (k, end) in LEARN_END.iter().enumerate() {
        let e = end.swap(0, Ordering::Relaxed);
        ends[k] = e;
        if e != 0 && crit.is_none_or(|(_, last)| e > last) {
            crit = Some((k, e));
        }
    }
    let (crit, _) = crit?;
    for (k, &e) in ends.iter().enumerate() {
        if e != 0 {
            let c = &LEARN_CRIT[k];
            c.store(crit_step(c.load(Ordering::Relaxed), k == crit), Ordering::Relaxed);
        }
    }
    let frames = LEARN_FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    if frames % LEARN_REPORT_FRAMES == 0 {
        tracing::info!("{}", learn_report());
    }
    Some((crit as u16, LEARN_WORKER[crit].load(Ordering::Relaxed)))
}

/// The report line: the ten heaviest keys by weight.
fn learn_report() -> String {
    let mut keys: Vec<usize> = (0..KEYS).filter(|&k| LEARN_RUN[k].load(Ordering::Relaxed) != 0).collect();
    keys.sort_by_key(|&k| std::cmp::Reverse(learned_weight(k as u16)));
    let items: Vec<String> = keys
        .iter()
        .take(10)
        .map(|&k| {
            format!(
                "{}={:.2}ms/run crit={}%{}",
                key_name(k),
                f64::from(LEARN_RUN[k].load(Ordering::Relaxed)) / 16_000.0,
                u64::from(LEARN_CRIT[k].load(Ordering::Relaxed)) * 100 / CRIT_ONE as u64,
                if LEARN_DEP[k].load(Ordering::Relaxed) { " (waits on a phase)" } else { "" }
            )
        })
        .collect();
    format!("phase times (learned, heaviest first): {}", items.join(", "))
}

// ============================================================================
// Lighting Split Command-Stream Parity Verifier (`CAIPI_LIGHTING_PARITY=<path>`)
// ============================================================================

#[derive(Clone, Copy)]
pub struct ParityDraw {
    pub role: u8,
    pub marker: u8,
    pub compute: bool,
    pub rt_count: u8,
    pub has_dsv: bool,
    pub shader_hash: u64,
    pub vp_w: u32,
    pub vp_h: u32,
    pub root_mask: u64,
    pub null_roots: u32,
    pub const_hash: u64,
}

static PARITY_ENABLED: AtomicBool = AtomicBool::new(false);
static PARITY_INIT: OnceLock<()> = OnceLock::new();
static PARITY_PATH: OnceLock<String> = OnceLock::new();
static PARITY_CAPTURED_FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PARITY_BUF: Mutex<[Vec<ParityDraw>; 3]> = Mutex::new([Vec::new(), Vec::new(), Vec::new()]);

thread_local! {
    static TLS_PARITY_ROLE: std::cell::Cell<(u8, u8)> = const { std::cell::Cell::new((0, 0)) };
}

pub fn parity_init() {
    PARITY_INIT.get_or_init(|| {
        if let Ok(path) = std::env::var("CAIPI_LIGHTING_PARITY") {
            let p = path.trim();
            if !p.is_empty() {
                let _ = PARITY_PATH.set(p.to_owned());
                PARITY_ENABLED.store(true, Ordering::Release);
            }
        }
    });
}

#[inline]
pub fn parity_active() -> bool {
    PARITY_ENABLED.load(Ordering::Relaxed)
}

#[inline]
pub fn parity_role() -> u8 {
    if parity_active() {
        TLS_PARITY_ROLE.with(|c| c.get().0)
    } else {
        0
    }
}

#[inline]
pub fn parity_set_role(role: u8, marker: u8) {
    if parity_active() {
        TLS_PARITY_ROLE.with(|c| c.set((role, marker)));
    }
}

#[inline]
pub fn parity_set_marker(marker: u8) {
    if parity_active() {
        TLS_PARITY_ROLE.with(|c| {
            let (r, _) = c.get();
            if r != 0 {
                c.set((r, marker));
            }
        });
    }
}

pub fn parity_record(mut d: ParityDraw) {
    let (role, marker) = TLS_PARITY_ROLE.with(|c| c.get());
    if role == 0 {
        return;
    }
    d.role = role;
    d.marker = marker;
    let slot = usize::from(role.saturating_sub(1)).min(2);
    if let Ok(mut buf) = PARITY_BUF.lock() {
        buf[slot].push(d);
    }
}

pub fn parity_finish_frame() {
    if !parity_active() {
        return;
    }
    let (a, b, c) = {
        let mut buf = PARITY_BUF.lock().unwrap_or_else(|e| e.into_inner());
        (
            std::mem::take(&mut buf[0]),
            std::mem::take(&mut buf[1]),
            std::mem::take(&mut buf[2]),
        )
    };
    let total = a.len() + b.len() + c.len();
    if total < 200 {
        return;
    }
    let n = PARITY_CAPTURED_FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    if n < 160 || n > 162 {
        if n > 162 {
            PARITY_ENABLED.store(false, Ordering::Release);
        }
        return;
    }
    if let Some(path) = PARITY_PATH.get() {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(
                f,
                "=== FRAME {n} total={total} partA={} partB={} partC={} ===",
                a.len(),
                b.len(),
                c.len()
            );
            for (i, d) in a.iter().chain(b.iter()).chain(c.iter()).enumerate() {
                let _ = writeln!(
                    f,
                    "{i:04} role={} m={:#04x} cmp={} rt={} dsv={} vp={}x{} sh={:016x} rmask={:016x} null={} ch={:016x}",
                    d.role,
                    d.marker,
                    u8::from(d.compute),
                    d.rt_count,
                    u8::from(d.has_dsv),
                    d.vp_w,
                    d.vp_h,
                    d.shader_hash,
                    d.root_mask,
                    d.null_roots,
                    d.const_hash,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn times(rp_us: u64, wait_us: Option<u64>, span_us: u64) -> FrameTimes {
        FrameTimes { interval_us: 20_000, rp_us, wait_us, tail_us: 50, span_us }
    }

    #[test]
    fn a_report_ranks_phases_by_time_and_counts_the_critical_one() {
        let mut w = Window::new(0, 0);
        // Frame 1: phase 1 (part A) longest and last; phase 64 twice.
        w.add_phase(usize::from(KEY_LIGHT_A), 12_000, 1, 0x15b_4aa0);
        w.add_phase(64, 4_000, 2, 0x100);
        w.add_phase(78, 6_000, 1, 0x93_cd10);
        assert!(!w.close_frame(usize::from(KEY_LIGHT_A), &times(21_000, Some(14_000), 19_000)));
        // Frame 2: phase 78 last.
        w.add_phase(usize::from(KEY_LIGHT_A), 10_000, 1, 0x15b_4aa0);
        w.add_phase(78, 9_000, 1, 0x93_cd10);
        assert!(!w.close_frame(78, &times(23_000, None, 21_000)));

        assert_eq!(w.top_keys(), vec![usize::from(KEY_LIGHT_A), 78, 64]);
        let lines = w.report();
        assert_eq!(lines.len(), 4);
        assert!(lines[0].starts_with("PHASE_LOG (2fr): frame=20.00ms rp=22.00ms(max 23.00) join_wait=14.00ms(max 14.00)"), "{}", lines[0]);
        assert!(lines[0].contains("span=20.00ms(max 21.00)"), "{}", lines[0]);
        assert!(lines[0].contains("runs/fr=3.0"), "{}", lines[0]);
        assert_eq!(lines[1], "PHASE_LOG #1 phase=1A fn=+0x15b4aa0 avg=11.00ms max=12.00ms runs/fr=1.00 frames=2 crit=1/2");
        assert_eq!(lines[2], "PHASE_LOG #2 phase=78 fn=+0x93cd10 avg=7.50ms max=9.00ms runs/fr=1.00 frames=2 crit=1/2");
        assert_eq!(lines[3], "PHASE_LOG #3 phase=64 fn=+0x100 avg=2.00ms max=4.00ms runs/fr=1.00 frames=1 crit=0/2");
    }

    #[test]
    fn a_report_says_when_a_phase_starts_and_is_queued_and_in_which_batch() {
        let mut w = Window::new(0, 0);
        for (start, queued, batch) in [(9_000, 8_000, 2), (11_000, 10_000, 3)] {
            w.add_phase(11, 7_000, 1, 0x125_8ad0);
            let k = &mut w.keys[11];
            k.start_sum += start;
            k.start_frames += 1;
            k.queued_sum += queued;
            k.batch_sum += batch;
            k.queued_frames += 1;
            k.end_sum += start + 7_000;
            k.dep_frames += 1;
            k.obj = 0x1000;
            k.dep = 0x2000;
            // Seen running, never seen queued (no deferred wake).
            w.add_phase(1, 16_000, 1, 0x15b_4aa0);
            w.keys[1].start_sum += 100;
            w.keys[1].start_frames += 1;
            w.keys[1].end_sum += 16_100;
            w.batches_sum += 3;
            w.close_frame(11, &times(20_000, None, 18_000));
        }
        let lines = w.report();
        assert!(lines[0].contains("batches/fr=3.0"), "{}", lines[0]);
        assert_eq!(lines[1], "PHASE_LOG #1 phase=1 fn=+0x15b4aa0 avg=16.00ms max=16.00ms runs/fr=1.00 frames=2 crit=0/2 start=+0.10ms end=+16.10ms");
        assert_eq!(
            lines[2],
            "PHASE_LOG #2 phase=11 fn=+0x1258ad0 avg=7.00ms max=7.00ms runs/fr=1.00 frames=2 crit=2/2 start=+10.00ms end=+17.00ms queued=+9.00ms batch=2.5 waits=2/2 obj=0x1000 dep=0x2000"
        );
    }

    #[test]
    fn a_critical_phase_outside_the_top_is_reported_and_a_report_comes_every_120_frames() {
        let mut w = Window::new(0, 0);
        for frame in 0..REPORT_FRAMES {
            for key in 10..12 + TOP {
                w.add_phase(key, 1_000 * key as u64, 1, 0);
            }
            w.add_phase(5, 100, 1, 0);
            let due = w.close_frame(5, &times(10_000, None, 9_000));
            assert_eq!(due, frame + 1 == REPORT_FRAMES);
        }
        let top = w.top_keys();
        assert_eq!(top.len(), TOP + 1);
        assert_eq!(top[0], 11 + TOP);
        assert_eq!(top[TOP], 5);
        assert!(w.report()[0].contains("join_wait=n/a"));
        w.reset();
        assert_eq!(w.frames, 0);
        assert!(w.top_keys().is_empty());
    }

    #[test]
    fn phase_ids_map_to_their_keys() {
        assert_eq!(key_for(1), 1);
        assert_eq!(key_for(249), 249);
        assert_eq!(key_for(250), KEY_OTHER);
        assert_eq!(key_for(u32::MAX), KEY_OTHER);
        assert_eq!(key_name(usize::from(KEY_LIGHT_B)), "1B");
        assert_eq!(key_name(64), "64");
    }

    #[test]
    fn a_run_average_follows_its_runs_and_caps_a_stall() {
        let mut v = run_step(0, 6_000);
        assert_eq!(v, 6_000 * 16);
        for _ in 0..200 {
            v = run_step(v, 10_000);
        }
        assert!((v / 16).abs_diff(10_000) < 50, "{}", v / 16);
        // A 1.5 s loading stall counts as 100 ms, and is forgotten.
        v = run_step(v, 1_500_000);
        assert!(v / 16 < 16_000, "{}", v / 16);
        assert!(run_step(0, 0) > 0);
    }

    #[test]
    fn a_critical_share_rises_and_falls() {
        let mut c = 0;
        for _ in 0..300 {
            c = crit_step(c, true);
        }
        assert!(c > 65_000, "{c}");
        for _ in 0..300 {
            c = crit_step(c, false);
        }
        assert!(c < 600, "{c}");
    }

    #[test]
    fn a_weight_is_the_run_raised_by_the_critical_share() {
        assert_eq!(weight_of(16 * 6_000, 0), 6_000);
        assert_eq!(weight_of(16 * 6_000, 32_768), 9_000);
        assert_eq!(weight_of(16 * 6_000, 65_536), 12_000);
        assert_eq!(weight_of(0, 65_536), 0);
    }

    #[test]
    fn a_fold_names_the_last_phase_to_end_and_its_worker() {
        learn_init("a test");
        assert!(learning());
        learn_run(201, 100, 9_000);
        learn_run(202, 100, 12_000);
        learn_run(202, 12_000, 13_000);
        learn_run(203, 5_000, 12_500);
        let worker = worker_index() as u8;
        assert_eq!(learn_frame_fold(), Some((202, worker)));
        assert_eq!(LEARN_RUN[202].load(Ordering::Relaxed) / 16, (11_900 * 16 - 11_900 + 1_000) / 16);
        assert!(learned_weight(202) > learned_weight(201));
        assert_eq!(LEARN_CRIT[202].load(Ordering::Relaxed), 2_048);
        assert_eq!(LEARN_CRIT[201].load(Ordering::Relaxed), 0);
        // Nothing ran since: no frame.
        assert_eq!(learn_frame_fold(), None);
        learn_dependent(203);
        assert!(learn_report().contains("203="));
    }

    #[test]
    fn the_rate_waits_for_a_fifth_of_a_second() {
        let mut w = Window::new(1_000, 0);
        w.calibrate(1_000 + 3_400 * 100_000, 100_000);
        assert!(w.ticks_per_us.is_none());
        w.calibrate(1_000 + 3_400 * 250_000, 250_000);
        assert_eq!(w.ticks_per_us, Some(3_400.0));
    }
}
