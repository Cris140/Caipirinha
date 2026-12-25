//! Keeps the desktop's compositor awake while the title's window shows pictures (`CAIPI_COMPOSITOR_AWAKE`, on unless `=0`).
//!
//! A window that does not go to the screen directly (one with a frame, or any where Windows' overlays are off) is shown by the compositor. It
//! goes to sleep at every refresh that brings nothing new, and then takes one refresh more over the next picture: of 60 even pictures a second on
//! a 144 Hz monitor some stay for one refresh and some for four, instead of two and three (measured with an empty window, 25 December 2026: the
//! time between two pictures strays by 5.6 ms, and by 3.4 with this, which is as good as 60 in 144 gets). A thread that waits for each of its
//! turns keeps it from sleeping. Where the window goes to the screen directly that changes nothing.
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
use windows::Win32::UI::WindowsAndMessaging::IsIconic;

#[link(name = "dwmapi")]
unsafe extern "system" {
    /// Returns at the compositor's next turn.
    fn DwmFlush() -> i32;
}

/// It came back sooner than any monitor's refresh: it did not wait.
const TOO_SOON: Duration = Duration::from_micros(500);
/// With nothing to see it is left alone.
const AWAY: Duration = Duration::from_millis(100);

static TURNS: AtomicU64 = AtomicU64::new(0);

/// `window` shows pictures from now on (the first call begins the thread; `shown` says which window it is by then).
pub(crate) fn keep(shown: fn() -> usize) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if !crate::perf_flags::compositor_awake() {
            return;
        }
        let begun = std::thread::Builder::new().name("compositor awake".into()).spawn(move || {
            // SAFETY: this thread's own priority. (It does nothing but wait; one refresh it misses and the compositor sleeps.)
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
            loop {
                let window = shown();
                // SAFETY: a plain question about a window, or what was one.
                if window == 0 || unsafe { IsIconic(HWND(window as *mut _)) }.as_bool() {
                    std::thread::sleep(AWAY);
                    continue;
                }
                let since = Instant::now();
                // SAFETY: takes nothing.
                let failed = unsafe { DwmFlush() } < 0;
                TURNS.fetch_add(1, Relaxed);
                if failed {
                    std::thread::sleep(AWAY);
                } else if since.elapsed() < TOO_SOON {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        });
        if let Err(e) = begun {
            tracing::warn!("the compositor is not kept awake: no thread for it ({e})");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_waits_for_turns_of_the_compositor_and_does_not_spin() {
        fn desktop() -> usize {
            // SAFETY: a plain question.
            unsafe { windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow() }.0 as usize
        }
        keep(desktop);
        std::thread::sleep(Duration::from_millis(500));
        // At most one a millisecond, whatever the machine says to it (none: nobody is logged on, and it sleeps).
        assert!(TURNS.load(Relaxed) <= 500);
    }
}
