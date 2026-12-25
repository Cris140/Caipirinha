//! Threads that do a part of another thread's work (a folder scan, hashing,
//! a detile's row bands) never run above that thread: they take its
//! priority, and never more than normal. So a below-normal worker that
//! hands work out cannot have it done at normal priority ahead of the
//! title's threads or the list translators.

/// `THREAD_PRIORITY_NORMAL`.
pub(crate) const NORMAL: i32 = 0;

/// The calling thread's priority, at most [`NORMAL`]; [`NORMAL`] if it
/// cannot be read.
pub(crate) fn of_caller() -> i32 {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
        // SAFETY: the pseudo-handle of this thread.
        let now = unsafe { GetThreadPriority(GetCurrentThread()) };
        // `THREAD_PRIORITY_ERROR_RETURN` is i32::MAX.
        capped(now)
    }
    #[cfg(not(windows))]
    NORMAL
}

/// `priority` as a helper may take it: never above [`NORMAL`].
fn capped(priority: i32) -> i32 {
    priority.min(NORMAL)
}

/// Puts the calling (helper) thread at `priority`, capped at [`NORMAL`].
pub(crate) fn take(priority: i32) {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY};
        // SAFETY: the pseudo-handle of this thread.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(capped(priority))) };
    }
    #[cfg(not(windows))]
    let _ = priority;
}

#[cfg(test)]
mod tests {
    use super::{NORMAL, capped, of_caller, take};

    #[test]
    fn a_helper_never_runs_above_normal() {
        // THREAD_PRIORITY_HIGHEST, TIME_CRITICAL, ERROR_RETURN.
        for above in [2, 15, i32::MAX] {
            assert_eq!(capped(above), NORMAL);
        }
        // BELOW_NORMAL, LOWEST, IDLE.
        for below in [-1, -2, -15] {
            assert_eq!(capped(below), below);
        }
    }

    #[test]
    fn a_helper_takes_its_callers_lower_priority() {
        std::thread::spawn(|| {
            take(-1);
            assert_eq!(of_caller(), -1);
            let caller = of_caller();
            std::thread::spawn(move || {
                take(caller);
                assert_eq!(of_caller(), -1);
            })
            .join()
            .unwrap();
            take(2);
            assert_eq!(of_caller(), NORMAL);
        })
        .join()
        .unwrap();
    }
}
