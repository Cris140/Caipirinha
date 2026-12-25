#![allow(dead_code)] // the job workers' and global tables' counts are not wired up (yet)
//! The title's own synchronisation as the spin fixes change it: what each
//! change counts, and one log line every
//! 5 s with what was counted in them.
//!
//! The line, when anything was counted (`per_s` values are per second):
//! `title sync per 5 s: tables locked=… waited=… wait_us=… | lock contended=…
//! spins=… slow_waits=… | queue pop retries=… | frame heap retries=…
//! fallbacks=… | job wakes=… woken=… events=… scans=… extra=… | workers
//! spin_hits=… parks=… timeouts=… linked_hits=… (per_s: table waits=… lock
//! slow waits=… workers woken=… parks=…)`.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

/// A switch that is on unless set to `0`, `off`, `false` or `no`.
pub(crate) fn default_on(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Counters, each on its own cache line: threads of the title add to them
/// on their slow paths only.
#[repr(align(64))]
struct Line(AtomicU64);

impl Line {
    const fn new() -> Self {
        Self(AtomicU64::new(0))
    }
    #[inline]
    fn add(&self, n: u64) {
        if n != 0 {
            self.0.fetch_add(n, Relaxed);
        }
    }
    fn get(&self) -> u64 {
        self.0.load(Relaxed)
    }
}

/// Indices in [`Counts::snapshot`].
pub(crate) const TABLE_LOCKED: usize = 0;
pub(crate) const TABLE_WAITED: usize = 1;
pub(crate) const TABLE_WAIT_US: usize = 2;
pub(crate) const LOCK_CONTENDED: usize = 3;
pub(crate) const LOCK_SPINS: usize = 4;
pub(crate) const LOCK_SLOW_WAITS: usize = 5;
pub(crate) const QUEUE_RETRIES: usize = 6;
pub(crate) const HEAP_RETRIES: usize = 7;
pub(crate) const HEAP_FALLBACKS: usize = 8;
pub(crate) const JOB_WAKES: usize = 9;
pub(crate) const JOB_WOKEN: usize = 10;
pub(crate) const JOB_EVENTS: usize = 11;
pub(crate) const JOB_FALLBACK: usize = 12;
pub(crate) const JOB_EXTRA: usize = 13;
pub(crate) const JOB_SPIN_HITS: usize = 14;
pub(crate) const JOB_PARKS: usize = 15;
pub(crate) const JOB_TIMEOUTS: usize = 16;
pub(crate) const JOB_LINKED_HITS: usize = 17;
const N: usize = 18;

/// What the changes count.
pub(crate) struct Counts {
    lines: [Line; N],
}

pub(crate) static COUNTS: Counts = Counts { lines: [const { Line::new() }; N] };

impl Counts {
    /// Global tables (`CAIPI_LOCK_SHARD`): a frame's first bind that took a lock.
    #[inline]
    pub(crate) fn table_locked(&self) {
        self.lines[TABLE_LOCKED].add(1);
    }
    /// ... and one that waited for another thread, and how long.
    #[inline]
    pub(crate) fn table_waited(&self, waited: Duration) {
        self.lines[TABLE_WAITED].add(1);
        self.lines[TABLE_WAIT_US].add(waited.as_micros() as u64);
    }
    /// The title's lock (`CAIPI_TTAS_SPINFIX`): an acquisition that found
    /// it held, the spins it made, and whether it went to the title's wait.
    #[inline]
    pub(crate) fn lock_contended(&self, spins: u32, slow_wait: bool) {
        self.lines[LOCK_CONTENDED].add(1);
        self.lines[LOCK_SPINS].add(spins as u64);
        self.lines[LOCK_SLOW_WAITS].add(slow_wait as u64);
    }
    /// The job queue's pop: retries after another thread took the slot.
    #[inline]
    pub(crate) fn queue_retried(&self, retries: u64) {
        self.lines[QUEUE_RETRIES].add(retries);
    }
    /// The frame heap: retries of the bump after another thread's ...
    #[inline]
    pub(crate) fn heap_retried(&self, retries: u64) {
        self.lines[HEAP_RETRIES].add(retries);
    }
    /// ... and allocations left to the title's own (full, or an alignment
    /// the fast path does not know).
    #[inline]
    pub(crate) fn heap_fell_back(&self) {
        self.lines[HEAP_FALLBACKS].add(1);
    }
    /// The job workers' wake (`CAIPI_JOB_FUTEX`), counted only when it woke
    /// someone (a system call follows anyway): the workers claimed, those
    /// told by their event (the rest by their address), whether it was the
    /// title's every-slot scan (a pool past 64 or `CAIPI_SYSDEP_EXACT_WAKE=0`),
    /// and the workers woken for queued work past the ask
    /// (`CAIPI_SYSDEP_QUEUE_WAKE`).
    #[inline]
    pub(crate) fn job_woke(&self, woken: u32, events: u64, fallback: bool, extra: u32) {
        if woken == 0 {
            return;
        }
        self.lines[JOB_WAKES].add(1);
        self.lines[JOB_WOKEN].add(woken as u64);
        self.lines[JOB_EVENTS].add(events);
        self.lines[JOB_FALLBACK].add(fallback as u64);
        self.lines[JOB_EXTRA].add(extra as u64);
    }
    /// A job worker about to sleep: woken during its spin ...
    #[inline]
    pub(crate) fn job_spin_hit(&self) {
        self.lines[JOB_SPIN_HITS].add(1);
    }
    /// ... or slept (on its event or its address), and woke by its 50 ms
    /// limit with no claim ...
    #[inline]
    pub(crate) fn job_parked(&self, timed_out: bool) {
        self.lines[JOB_PARKS].add(1);
        self.lines[JOB_TIMEOUTS].add(timed_out as u64);
    }
    /// ... or stayed awake for a job queued in the linked pool.
    #[inline]
    pub(crate) fn job_linked_hit(&self) {
        self.lines[JOB_LINKED_HITS].add(1);
    }

    pub(crate) fn snapshot(&self) -> [u64; N] {
        std::array::from_fn(|i| self.lines[i].get())
    }
}

/// The line for the counts in one window of `secs` seconds.
fn line(d: &[u64; N], secs: u64) -> String {
    let per_s = |n: u64| n / secs.max(1);
    format!(
        "title sync per 5 s: tables locked={} waited={} wait_us={} | lock contended={} spins={} slow_waits={} | \
         queue pop retries={} | frame heap retries={} fallbacks={} | job wakes={} woken={} events={} scans={} \
         extra={} | workers spin_hits={} parks={} timeouts={} linked_hits={} (per_s: table waits={} lock slow \
         waits={} workers woken={} parks={})",
        d[TABLE_LOCKED],
        d[TABLE_WAITED],
        d[TABLE_WAIT_US],
        d[LOCK_CONTENDED],
        d[LOCK_SPINS],
        d[LOCK_SLOW_WAITS],
        d[QUEUE_RETRIES],
        d[HEAP_RETRIES],
        d[HEAP_FALLBACKS],
        d[JOB_WAKES],
        d[JOB_WOKEN],
        d[JOB_EVENTS],
        d[JOB_FALLBACK],
        d[JOB_EXTRA],
        d[JOB_SPIN_HITS],
        d[JOB_PARKS],
        d[JOB_TIMEOUTS],
        d[JOB_LINKED_HITS],
        per_s(d[TABLE_WAITED]),
        per_s(d[LOCK_SLOW_WAITS]),
        per_s(d[JOB_WOKEN]),
        per_s(d[JOB_PARKS]),
    )
}

/// Starts the 5 s line, once. A window where nothing was counted says
/// nothing.
pub(crate) fn start_report() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let spawned = std::thread::Builder::new().name("caipi-title-sync".into()).spawn(|| {
            let mut before = COUNTS.snapshot();
            loop {
                std::thread::sleep(Duration::from_secs(5));
                let now = COUNTS.snapshot();
                let d: [u64; N] = std::array::from_fn(|i| now[i].wrapping_sub(before[i]));
                before = now;
                if d.iter().any(|&n| n != 0) {
                    tracing::info!("{}", line(&d, 5));
                }
            }
        });
        if let Err(e) = spawned {
            tracing::warn!("title sync: no 5 s line ({e})");
        }
    });
}

/// Tests that time a wait or load every processor take this, one at a
/// time: a stress test's threads would starve another's timed wait.
#[cfg(test)]
pub(crate) fn timed_test() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_on_switches_turn_off_only_with_an_off_word() {
        for raw in [None, Some(""), Some("1"), Some("on"), Some("typo")] {
            assert!(default_on(raw), "{raw:?}");
        }
        for raw in ["0", " OFF ", "false", "no"] {
            assert!(!default_on(Some(raw)), "{raw}");
        }
    }

    #[test]
    fn the_line_says_each_count_of_the_window() {
        assert_eq!(
            line(&[120, 10, 2500, 40, 9000, 3, 7, 2, 1, 900, 1000, 950, 0, 4, 300, 700, 20, 6], 5),
            "title sync per 5 s: tables locked=120 waited=10 wait_us=2500 | lock contended=40 spins=9000 slow_waits=3 | \
             queue pop retries=7 | frame heap retries=2 fallbacks=1 | job wakes=900 woken=1000 events=950 scans=0 \
             extra=4 | workers spin_hits=300 parks=700 timeouts=20 linked_hits=6 (per_s: table waits=2 lock slow \
             waits=0 workers woken=200 parks=140)"
        );
    }
}
