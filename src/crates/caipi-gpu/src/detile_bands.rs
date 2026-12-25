//! A large detile in row bands on a few helper threads:
//! `CAIPI_DETILE_BANDS`, opt-in. A detile of
//! 16 MiB or more of macro-tiled rows is split into up to 4 bands
//! (`caipi_formats::texture::use_detile_bands`), the same bytes either way.
//!
//! Scoped threads started for every such detile would run at normal
//! priority whatever thread asked. Here up to 3 helpers are started once
//! and wait parked; each takes the priority of the thread whose bands it
//! runs, never above normal (`crate::helper_priority`), so a below-normal
//! loader does not have its rows copied ahead of the title's threads or
//! the list translators. The asking thread runs bands too and returns only
//! when every band has run: with every helper busy, it runs them all.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};

use crate::helper_priority;

/// A band with its lifetime erased, as [`Job`] keeps it.
type Band = dyn FnMut() + Send + 'static;

/// The most helper threads.
const MOST_HELPERS: usize = 3;

/// Bands waiting for a helper, the newest last.
static JOBS: Mutex<Vec<Arc<Job>>> = Mutex::new(Vec::new());
/// Wakes the helpers when a job comes.
static WAKE: Condvar = Condvar::new();
/// How many helpers were started (0 until [`install`]).
static HELPERS: OnceLock<usize> = OnceLock::new();

/// One detile's bands, shared with the helpers while it runs.
struct Job {
    /// The asking thread's bands, lifetime erased: they live until
    /// [`run`] has seen every claimed band done.
    bands: *mut &'static mut Band,
    count: usize,
    /// The next band to claim; `count` or more once all are claimed.
    next: AtomicUsize,
    /// Bands run (or panicked), with the first panic's payload.
    done: Mutex<(usize, Option<Box<dyn Any + Send>>)>,
    finished: Condvar,
    /// The asking thread's priority, at most normal.
    priority: i32,
}

// SAFETY: every band is `Send` and runs on exactly one thread, the one
// that claimed its index; the pointer is only read for claimed indices,
// while `run` keeps the bands alive.
unsafe impl Send for Job {}
// SAFETY: as above; the other fields are atomics and locks.
unsafe impl Sync for Job {}

impl Job {
    fn exhausted(&self) -> bool {
        self.next.load(Ordering::Acquire) >= self.count
    }

    /// Claims and runs bands until none is left.
    fn work(&self) {
        loop {
            let i = self.next.fetch_add(1, Ordering::AcqRel);
            if i >= self.count {
                return;
            }
            let _zone = caipi_tracy::zone!("detile: a band");
            // SAFETY: index `i` was claimed by this thread alone, below
            // `count`, and `run` does not return before it is done.
            let band = unsafe { &mut *self.bands.add(i) };
            let result = catch_unwind(AssertUnwindSafe(|| (*band)()));
            let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
            done.0 += 1;
            if let Err(payload) = result {
                done.1.get_or_insert(payload);
            }
            if done.0 == self.count {
                self.finished.notify_all();
            }
        }
    }

    /// Waits until every band is done; the first panic's payload, if any.
    fn wait(&self) -> Option<Box<dyn Any + Send>> {
        let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        while done.0 < self.count {
            done = self
                .finished
                .wait(done)
                .unwrap_or_else(PoisonError::into_inner);
        }
        done.1.take()
    }
}

/// Starts the helpers (one fewer than the logical processors, at most
/// [`MOST_HELPERS`]) and hands detiles' bands to [`run`]. Once; later
/// calls change nothing.
pub(crate) fn install() {
    let started = *HELPERS.get_or_init(|| {
        let wanted = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .saturating_sub(1)
            .min(MOST_HELPERS);
        (0..wanted)
            .filter(|i| {
                std::thread::Builder::new()
                    .name(format!("caipi-detile-band {i}"))
                    .spawn(help)
                    .is_ok()
            })
            .count()
    });
    caipi_formats::texture::use_detile_bands(run);
    tracing::info!(
        helpers = started,
        "detile: large detiles in row bands (CAIPI_DETILE_BANDS)"
    );
}

/// A helper: waits for a job, takes its priority, runs its bands.
fn help() {
    let mut at: Option<i32> = None;
    loop {
        let job = {
            let mut jobs = JOBS.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                jobs.retain(|job| !job.exhausted());
                if let Some(job) = jobs.first() {
                    break Arc::clone(job);
                }
                jobs = WAKE.wait(jobs).unwrap_or_else(PoisonError::into_inner);
            }
        };
        if at != Some(job.priority) {
            helper_priority::take(job.priority);
            at = Some(job.priority);
        }
        job.work();
    }
}

/// Runs every band, on the calling thread and the parked helpers; returns
/// when all have run. A band's panic is raised again here, after all.
fn run(bands: &mut [&mut (dyn FnMut() + Send)]) {
    let count = bands.len();
    let helpers = HELPERS.get().copied().unwrap_or(0);
    if count < 2 || helpers == 0 {
        for band in bands {
            (*band)();
        }
        return;
    }
    let job = Arc::new(Job {
        bands: bands.as_mut_ptr().cast(),
        count,
        next: AtomicUsize::new(0),
        done: Mutex::new((0, None)),
        finished: Condvar::new(),
        priority: helper_priority::of_caller(),
    });
    JOBS.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(Arc::clone(&job));
    WAKE.notify_all();
    job.work();
    let panicked = job.wait();
    JOBS.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|other| !Arc::ptr_eq(other, &job));
    if let Some(payload) = panicked {
        resume_unwind(payload);
    }
}

#[cfg(test)]
mod tests {
    use super::{install, run};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};

    #[test]
    fn every_band_runs_once_before_run_returns() {
        install();
        for count in [1, 2, 4, 9] {
            let ran: Vec<AtomicUsize> = (0..count).map(|_| AtomicUsize::new(0)).collect();
            let mut out = vec![0u8; count * 64];
            {
                let ran = &ran;
                let mut bands: Vec<Box<dyn FnMut() + Send + '_>> = out
                    .chunks_mut(64)
                    .enumerate()
                    .map(|(i, rows)| {
                        Box::new(move || {
                            ran[i].fetch_add(1, Ordering::SeqCst);
                            rows.fill(i as u8 + 1);
                        }) as Box<dyn FnMut() + Send + '_>
                    })
                    .collect();
                let mut refs: Vec<&mut (dyn FnMut() + Send)> =
                    bands.iter_mut().map(|b| &mut **b as _).collect();
                run(&mut refs);
            }
            assert!(ran.iter().all(|n| n.load(Ordering::SeqCst) == 1));
            for (i, rows) in out.chunks(64).enumerate() {
                assert!(rows.iter().all(|&b| b == i as u8 + 1));
            }
        }
    }

    #[test]
    fn bands_run_at_once_on_several_threads() {
        install();
        if super::HELPERS.get().copied().unwrap_or(0) == 0 {
            return;
        }
        // Two bands that each wait for the other: only two threads at
        // once get past the barrier.
        let barrier = Arc::new(Barrier::new(2));
        let (a, b) = (Arc::clone(&barrier), Arc::clone(&barrier));
        let mut first = move || {
            a.wait();
        };
        let mut second = move || {
            b.wait();
        };
        let mut refs: Vec<&mut (dyn FnMut() + Send)> = vec![&mut first, &mut second];
        run(&mut refs);
    }

    #[test]
    fn a_band_that_panics_panics_its_caller_after_the_others_ran() {
        install();
        let ran = AtomicUsize::new(0);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut bad = || panic!("a band broke");
            let mut good = || {
                ran.fetch_add(1, Ordering::SeqCst);
            };
            let mut more = || {
                ran.fetch_add(1, Ordering::SeqCst);
            };
            let mut refs: Vec<&mut (dyn FnMut() + Send)> = vec![&mut bad, &mut good, &mut more];
            run(&mut refs);
        }));
        let payload = result.expect_err("the band's panic reaches the caller");
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"a band broke"));
        assert_eq!(ran.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_helper_runs_at_its_callers_lower_priority() {
        install();
        if super::HELPERS.get().copied().unwrap_or(0) == 0 {
            return;
        }
        std::thread::spawn(|| {
            crate::helper_priority::take(-1);
            let barrier = Barrier::new(2);
            let seen = AtomicUsize::new(usize::MAX);
            let main = std::thread::current().id();
            let mut first = || {
                barrier.wait();
                if std::thread::current().id() != main {
                    seen.store(
                        (crate::helper_priority::of_caller() + 100) as usize,
                        Ordering::SeqCst,
                    );
                }
            };
            let mut second = || {
                barrier.wait();
                if std::thread::current().id() != main {
                    seen.store(
                        (crate::helper_priority::of_caller() + 100) as usize,
                        Ordering::SeqCst,
                    );
                }
            };
            let mut refs: Vec<&mut (dyn FnMut() + Send)> = vec![&mut first, &mut second];
            run(&mut refs);
            assert_eq!(
                seen.load(Ordering::SeqCst),
                99,
                "the helper ran below normal"
            );
        })
        .join()
        .unwrap();
    }
}
