//! Profile flushing for an instrumented PGO build (`-Cprofile-generate` and
//! `--features pgo-gen`).
//!
//! LLVM's profile runtime normally flushes `.profraw` from CRT `atexit`
//! handlers, but the title ends via `TerminateProcess` (`lifecycle::end`),
//! which skips `atexit`. We therefore flush explicitly before `TerminateProcess`
//! and every 60 s on a background thread into `pgo-data\caipi-<cmd>-%p-%m.profraw`
//! beside the executable (unless `LLVM_PROFILE_FILE` is set).
//!
//! Without the `pgo-gen` feature, every function here compiles to a no-op.

/// Sets the `.profraw` output path and starts the 60 s periodic flusher.
pub fn start() {
    #[cfg(feature = "pgo-gen")]
    imp::start();
}

/// Flushes accumulated PGO counters to disk immediately and resets them.
pub fn write(why: &str) {
    #[cfg(feature = "pgo-gen")]
    imp::write(why);
    #[cfg(not(feature = "pgo-gen"))]
    let _ = why;
}

#[cfg(feature = "pgo-gen")]
mod imp {
    use std::ffi::{CString, c_char, c_int};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    unsafe extern "C" {
        fn __llvm_profile_write_file() -> c_int;
        fn __llvm_profile_set_filename(name: *const c_char);
        fn __llvm_profile_reset_counters();
    }

    static OURS: AtomicBool = AtomicBool::new(false);
    static WRITING: Mutex<()> = Mutex::new(());
    const EVERY: Duration = Duration::from_secs(30);

    pub(super) fn start() {
        static STARTED: std::sync::Once = std::sync::Once::new();
        STARTED.call_once(|| {
            if std::env::var_os("LLVM_PROFILE_FILE").is_none() {
                let dir = std::env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(|d| d.join("pgo-data")))
                    .unwrap_or_else(|| "pgo-data".into());
                let _ = std::fs::create_dir_all(&dir);
                let command: String = std::env::args()
                    .nth(1)
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .collect();
                let command = if command.is_empty() { "x".to_owned() } else { command };
                let name = dir.join(format!("caipi-{command}-%p-%m.profraw"));
                if let Ok(cname) = CString::new(name.to_string_lossy().into_owned()) {
                    let cname: &'static CString = Box::leak(Box::new(cname));
                    // SAFETY: NUL-terminated static string that lives for the entire process.
                    unsafe { __llvm_profile_set_filename(cname.as_ptr()) };
                    OURS.store(true, Ordering::SeqCst);
                }
                tracing::info!(
                    file = %name.display(),
                    "pgo: instrumented build; profile is written every 60 s and on exit"
                );
            } else {
                tracing::info!("pgo: instrumented build; profile goes to LLVM_PROFILE_FILE");
            }
            let _ = std::thread::Builder::new()
                .name("caipi-pgo".into())
                .spawn(|| {
                    loop {
                        std::thread::sleep(EVERY);
                        write("every 60 s");
                    }
                });
        });
    }

    pub(super) fn write(why: &str) {
        let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        let began = Instant::now();
        // SAFETY: LLVM compiler-rt profile writer, serialized by `WRITING`.
        let failed = unsafe { __llvm_profile_write_file() };
        let ms = began.elapsed().as_secs_f64() * 1e3;
        if failed != 0 {
            tracing::warn!(why, ms, "pgo: profile could not be written");
        } else {
            if OURS.load(Ordering::SeqCst) {
                // SAFETY: LLVM compiler-rt counter reset, serialized by `WRITING`.
                unsafe { __llvm_profile_reset_counters() };
            }
            tracing::info!(why, ms, "pgo: profile written");
        }
    }
}
