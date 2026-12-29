//! Counts that many threads add to all the time, each on cache lines of its own.
//!
//! Eliminates cache-line bouncing across recording/worker threads on hot view/table counters.
//! `CAIPI_PC_RENDER_APART=0` falls back to one shared line for comparison.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};

/// Lines (power of two: more than there are threads writing views).
const LINES: usize = 32;

#[repr(align(64))]
#[derive(Default)]
struct Line(AtomicU64);

/// A sum since the start, with [`AtomicU64`]'s names for what is done with it.
#[derive(Default)]
pub(crate) struct Apart([Line; LINES]);

#[inline]
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("CAIPI_PC_RENDER_APART").is_ok_and(|v| v.trim() == "0"))
}

#[inline]
fn line() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    thread_local!(static MINE: usize = if on() { NEXT.fetch_add(1, Relaxed) % LINES } else { 0 });
    MINE.with(|&n| n)
}

impl Apart {
    #[inline]
    pub(crate) fn fetch_add(&self, n: u64, _: Ordering) {
        self.0[line()].0.fetch_add(n, Relaxed);
    }

    pub(crate) fn load(&self, _: Ordering) -> u64 {
        self.0.iter().fold(0, |sum, l| sum.wrapping_add(l.0.load(Relaxed)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_lost_whoever_counts() {
        let count = Apart::default();
        std::thread::scope(|s| {
            for n in 1..=2 * LINES as u64 {
                let count = &count;
                s.spawn(move || (0..1000).for_each(|_| count.fetch_add(n, Relaxed)));
            }
        });
        let lines = 2 * LINES as u64;
        assert_eq!(count.load(Relaxed), 1000 * lines * (lines + 1) / 2);
        assert_eq!((align_of::<Apart>(), size_of::<Apart>()), (64, 64 * LINES));
    }
}
