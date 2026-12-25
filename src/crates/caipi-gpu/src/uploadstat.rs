//! `CAIPI_UPLOAD_STAT` (a measurement, off): what goes up when the title
//! closes a write lock on a buffer. The lock says no range, so the whole
//! buffer goes (`crate::shadow` `write_up`); this counts, by the title's
//! caller and the buffer's length, how much of it is what went up the time before, and how much lies behind
//! the last changed byte. Said every [`EVERY`], a frame's worth.
//!
//! It keeps the bytes of each buffer as they last went up ([`MOST`] in all)
//! and compares them under the upload's lock, so frames are longer with it:
//! the counts are the result, not the frame time.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(20);
const MOST: usize = 768 << 20;
/// What is compared at a time: a cache line.
const LINE: usize = 64;

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("CAIPI_UPLOAD_STAT").is_ok_and(|v| v.trim() == "1"))
}

/// What one caller's buffers of one length (or all) sent.
#[derive(Default, Clone, Copy)]
struct Tally {
    closes: u64,
    bytes: u64,
    /// Closes that changed nothing, and lines equal to those sent before.
    same_closes: u64,
    same_bytes: u64,
    /// The bytes up to the end of the last changed line.
    needed: u64,
}

impl Tally {
    fn add(&mut self, len: usize, same: usize, needed: usize) {
        self.closes += 1;
        self.bytes += len as u64;
        self.same_closes += u64::from(same == len);
        self.same_bytes += same as u64;
        self.needed += needed as u64;
    }
}

struct State {
    began: Instant,
    frame: u64,
    held: usize,
    last: HashMap<(usize, usize), Vec<u8>>,
    by_caller: HashMap<(usize, usize), Tally>,
    all: Tally,
}

/// Our executable's image: its first byte and the one past its last.
pub(crate) fn ours() -> (usize, usize) {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    static OURS: OnceLock<(usize, usize)> = OnceLock::new();
    *OURS.get_or_init(|| {
        // SAFETY: our own executable's image, whose headers stay mapped.
        unsafe {
            let base = GetModuleHandleW(std::ptr::null()) as usize;
            let headers = base + ((base + 0x3C) as *const u32).read_unaligned() as usize;
            (base, base + ((headers + 0x50) as *const u32).read_unaligned() as usize)
        }
    })
}

/// The nearest frame of the stack outside our executable: the title's, behind
/// the function of its own that a detour of ours took.
pub(crate) fn caller() -> usize {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    let ours = ours();
    let mut frames = [std::ptr::null_mut(); 24];
    // SAFETY: room for the frames asked for.
    let n = unsafe { RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) };
    frames[..usize::from(n)].iter().map(|f| *f as usize).find(|f| !(ours.0..ours.1).contains(f)).unwrap_or(0)
}

/// The bytes equal in both, by lines, and where the last line that differs ends.
fn compare(before: &[u8], now: &[u8]) -> (usize, usize) {
    let (mut same, mut end) = (0, 0);
    for (i, (a, b)) in before.chunks(LINE).zip(now.chunks(LINE)).enumerate() {
        if a == b {
            same += b.len();
        } else {
            end = i * LINE + b.len();
        }
    }
    (same, end)
}

/// The title closed a write lock and the buffer of `len` bytes at `start`
/// goes up.
pub(crate) fn closed(start: u64, len: u64) {
    if !on() {
        return;
    }
    static STATE: Mutex<Option<State>> = Mutex::new(None);
    let (start, len) = (start as usize, len as usize);
    let caller = caller();
    let mut now = vec![0u8; len];
    if !crate::host::read_title(start as *const u8, &mut now) {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let s = state.get_or_insert_with(|| State {
        began: Instant::now(),
        frame: crate::frame::current(),
        held: 0,
        last: HashMap::new(),
        by_caller: HashMap::new(),
        all: Tally::default(),
    });
    let (same, needed) = match s.last.get_mut(&(start, len)) {
        Some(before) => {
            let found = compare(before, &now);
            *before = now;
            found
        }
        None => {
            if s.held + len <= MOST {
                s.held += len;
                s.last.insert((start, len), now);
            }
            (0, len)
        }
    };
    s.all.add(len, same, needed);
    s.by_caller.entry((caller, len)).or_default().add(len, same, needed);
    if s.began.elapsed() < EVERY {
        return;
    }
    let frames = crate::frame::current().saturating_sub(s.frame).max(1) as f64;
    let say = |t: &Tally| {
        format!(
            "{:.1} closes, {:.0} KB, {:.0} % of it as before, {:.0} % of the closes changed nothing, {:.0} KB up to the last change",
            t.closes as f64 / frames,
            t.bytes as f64 / frames / 1024.0,
            100.0 * t.same_bytes as f64 / t.bytes.max(1) as f64,
            100.0 * t.same_closes as f64 / t.closes.max(1) as f64,
            t.needed as f64 / frames / 1024.0
        )
    };
    let mut top: Vec<_> = s.by_caller.iter().collect();
    top.sort_by_key(|(_, t)| std::cmp::Reverse(t.bytes));
    let top: Vec<String> = top.iter().take(24).map(|((caller, len), t)| format!("{caller:#x} of {len} bytes: {}", say(t))).collect();
    tracing::info!("write locks closed (CAIPI_UPLOAD_STAT), a frame over {frames:.0} frames: {} | {}", say(&s.all), top.join(" | "));
    s.began = Instant::now();
    s.frame = crate::frame::current();
    s.all = Tally::default();
    s.by_caller.clear();
}

#[cfg(test)]
mod tests {
    use super::compare;

    #[test]
    fn lines_are_compared_and_the_last_change_found() {
        let before = vec![1u8; 200];
        let mut now = before.clone();
        assert_eq!(compare(&before, &now), (200, 0));
        now[70] = 2;
        assert_eq!(compare(&before, &now), (136, 128));
        now[199] = 2;
        assert_eq!(compare(&before, &now), (128, 200));
    }
}
