//! `CAIPI_CRIT_CORE=1` (off): one physical core kept for the recording
//! worker that most often runs the frame's critical phase (the one that
//! ends the frame's phases last, `caipi_core::phase::learn_frame_fold`).
//!
//! Why: a Zen 3 hardware thread whose sibling is busy runs at about 60-70%
//! of what it would alone, and the recording threads' siblings are busy
//! most of the time. A frame cannot end before its critical phase, so that
//! phase alone on a core may end sooner, at the cost of one core fewer for
//! everything else.
//!
//! How, with CPU Sets (Windows 10 and later):
//! - At start the host's cores are read (`GetSystemCpuSetInformation`) and
//!   one with two hardware threads is picked: of the fastest class, the
//!   highest-numbered (core 0 takes most interrupts). Nothing changes yet.
//! - Once a frame (on the render thread, a few adds) the worker that ran the
//!   frame's critical phase is counted. Every [`WINDOW`] frames (about 15 s
//!   at 40 fps) the counts decide ([`Chooser`]):
//!   - no holder yet: the worker that ran it in a quarter of the frames or
//!     more becomes the holder;
//!   - a holder is replaced only when another ran it in an eighth of the
//!     frames more than the holder, two windows running; it is let go (no
//!     holder) when it ran it in less than an eighth, two windows running.
//!   So the core moves at most once in two windows (about 30 s), never per
//!   frame: no per-frame priority or placement calls (the lesson of
//!   `CAIPI_DEFER_INHERIT`'s sawtooth).
//! - With a holder: the process's default CPU sets leave out both hardware
//!   threads of the core (`SetProcessDefaultCpuSets`): every thread with no
//!   sets of its own (the title's, the layer's, the driver's, D3D12's, the
//!   thread pool's) stays off it. The holder selects the core's first
//!   hardware thread for itself (`SetThreadSelectedCpuSets`, made by the
//!   worker itself before its next phase, once per change); the second is
//!   left idle, so the holder has the core alone. A worker that stops being
//!   the holder clears its own sets before its next phase. With no holder
//!   the process's default goes back to every processor.
//!
//! Failure modes (and what they look like):
//! - The critical phase moves between workers (the queue gives a phase to
//!   whichever worker pops it first): no worker reaches a quarter, no
//!   holder, nothing changes; or a holder with a low share, a core lost for
//!   little. The window line says each worker's share: under ~40% for the
//!   holder, turn it off.
//! - One core fewer for the rest: the other phases, the translators and
//!   streaming share 7 cores; medium phases get longer and can become the
//!   critical ones (span up, more pop-in while driving).
//! - The holder waits (on a translator, on a lock) and its core idles: lost
//!   throughput, not lost frames.
//! - A host whose threads `CAIPI_CORES` binds with masks (hosts with two
//!   kinds of cores or caches; not the 5700X): a mask wins over CPU sets.
//! - Wine/Proton or an old Windows without CPU sets: the calls fail, a
//!   warning says so, and it stays off.
//! - Another program that takes CPU sets for itself (Game Mode, a
//!   benchmark's affinity tool) may leave the holder's processor to it.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

/// Frames per decision.
const WINDOW: u32 = 600;
/// Workers told apart (`caipi_core::phase::worker_index`); the last index is
/// shared by any more, so it never holds the core.
const WORKERS: usize = 16;
const NONE: u8 = u8::MAX;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn GetCurrentThread() -> isize;
    fn GetSystemCpuSetInformation(info: *mut u8, length: u32, returned: *mut u32, process: isize, flags: u32) -> i32;
    fn SetProcessDefaultCpuSets(process: isize, ids: *const u32, count: u32) -> i32;
    fn SetThreadSelectedCpuSets(thread: isize, ids: *const u32, count: u32) -> i32;
}

/// One CPU set (a hardware thread) of the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CpuSet {
    id: u32,
    group: u16,
    logical: u8,
    core: u8,
    class: u8,
    flags: u8,
}

/// The core kept: the hardware thread its holder selects, its sibling (left
/// idle), and every other hardware thread (the process's default meanwhile).
#[derive(Debug, PartialEq, Eq)]
struct Shield {
    keep: CpuSet,
    sibling: CpuSet,
    others: Vec<u32>,
}

static ON: AtomicBool = AtomicBool::new(false);
static PHASE_MODE: AtomicBool = AtomicBool::new(false);
static SHIELD: OnceLock<Shield> = OnceLock::new();
/// The holder's worker index, or [`NONE`].
static HOLDER: AtomicU8 = AtomicU8::new(NONE);
static CHOOSER: Mutex<Chooser> = Mutex::new(Chooser::new());

thread_local! {
    /// Whether this worker has selected the kept core.
    static HELD: Cell<bool> = const { Cell::new(false) };
}

/// Reads `CAIPI_CRIT_CORE` (a switch, off) once and picks the core; whether
/// it is on. One line either way when asked for.
pub fn init() -> bool {
    static DONE: OnceLock<bool> = OnceLock::new();
    *DONE.get_or_init(|| {
        let raw = std::env::var("CAIPI_CRIT_CORE").ok();
        let phase_asked = raw.as_deref().map(str::trim).is_some_and(|v| v.eq_ignore_ascii_case("phase"));
        if !phase_asked && !caipi_core::switch::on("CAIPI_CRIT_CORE") {
            return false;
        }
        match read_sets().and_then(|sets| pick(&sets)) {
            Ok(shield) => {
                if phase_asked {
                    // SAFETY: plain process settings; ids are the host's, live through the call.
                    let ok = unsafe {
                        SetProcessDefaultCpuSets(GetCurrentProcess(), shield.others.as_ptr(), shield.others.len() as u32)
                    };
                    if ok == 0 {
                        let error = std::io::Error::last_os_error();
                        tracing::warn!("crit core: phase mode default processors not set ({error}); off");
                        return false;
                    }
                    tracing::info!(
                        "crit core: phase mode on (CAIPI_CRIT_CORE=phase): core {} (processors {} and {}) reserved for phases 1 and 11 on entry/exit; sibling left idle",
                        shield.keep.core,
                        shield.keep.logical,
                        shield.sibling.logical
                    );
                    let _ = SHIELD.set(shield);
                    PHASE_MODE.store(true, Ordering::Release);
                    ON.store(true, Ordering::Release);
                    return true;
                }
                tracing::info!(
                    "crit core: on (CAIPI_CRIT_CORE): core {} (processors {} and {}) is kept for the worker that most often runs the critical phase, once one does in a quarter of {WINDOW} frames; the second processor left idle",
                    shield.keep.core,
                    shield.keep.logical,
                    shield.sibling.logical
                );
                let _ = SHIELD.set(shield);
                ON.store(true, Ordering::Release);
                true
            }
            Err(why) => {
                tracing::warn!("crit core: off (CAIPI_CRIT_CORE asked): {why}");
                false
            }
        }
    })
}

/// Whether it is on.
#[inline]
pub fn enabled() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Whether phase-aware pinning (`CAIPI_CRIT_CORE=phase`) is active.
#[inline]
pub fn phase_mode() -> bool {
    PHASE_MODE.load(Ordering::Relaxed)
}

/// RAII guard that pins the current recording thread to the reserved physical
/// core for the duration of a critical phase (Phase 1 lighting / Phase 11 water/SSR).
pub struct PhasePin(bool);

impl Drop for PhasePin {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: clears thread selected CPU sets back to process default.
            unsafe {
                let _ = SetThreadSelectedCpuSets(GetCurrentThread(), std::ptr::null(), 0);
            }
        }
    }
}

/// Pins the executing thread to the reserved core when `id` is Phase 1 or Phase 11.
#[inline]
pub fn enter_phase(id: u32) -> PhasePin {
    if !phase_mode() || !matches!(id, 1 | 11) {
        return PhasePin(false);
    }
    let Some(shield) = SHIELD.get() else {
        return PhasePin(false);
    };
    let keep = shield.keep.id;
    // SAFETY: plain Win32 CPU set selection for the current thread.
    let ok = unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), &keep, 1) };
    PhasePin(ok != 0)
}

/// On the render thread, once a frame: the worker that ran the frame's
/// critical phase. Every [`WINDOW`] frames the holder may change.
pub fn frame(worker: u8) {
    if !enabled() || phase_mode() {
        return;
    }
    let mut chooser = CHOOSER.lock().unwrap_or_else(|e| e.into_inner());
    let before = chooser.holder;
    let Some(window) = chooser.frame(worker) else { return };
    let after = chooser.holder;
    drop(chooser);
    let shares: Vec<String> = window
        .counts
        .iter()
        .enumerate()
        .filter(|&(_, &n)| n > 0)
        .map(|(w, &n)| format!("w{w}={}%", n * 100 / WINDOW))
        .collect();
    let Some(shield) = SHIELD.get() else { return };
    if before == after {
        tracing::info!(
            "crit core: holder {}; the critical phase ran on {} over the last {WINDOW} frames",
            after.map_or("none".to_owned(), |w| format!("w{w}")),
            shares.join(" ")
        );
        return;
    }
    // SAFETY: plain process settings; the ids are the host's, live through the call.
    let ok = unsafe {
        match after {
            Some(_) if before.is_none() => SetProcessDefaultCpuSets(GetCurrentProcess(), shield.others.as_ptr(), shield.others.len() as u32),
            Some(_) => 1,
            None => SetProcessDefaultCpuSets(GetCurrentProcess(), std::ptr::null(), 0),
        }
    };
    if ok == 0 {
        let error = std::io::Error::last_os_error();
        tracing::warn!("crit core: the process's default processors not set ({error}); off for the run");
        ON.store(false, Ordering::Release);
        HOLDER.store(NONE, Ordering::Release);
        return;
    }
    HOLDER.store(after.unwrap_or(NONE), Ordering::Release);
    tracing::info!(
        "crit core: holder {} -> {} (the critical phase ran on {} over the last {WINDOW} frames); {}",
        before.map_or("none".to_owned(), |w| format!("w{w}")),
        after.map_or("none".to_owned(), |w| format!("w{w}")),
        shares.join(" "),
        if after.is_some() { "the other threads kept off the core" } else { "every processor open to all again" }
    );
}

/// On a recording worker before each phase: takes or gives back the kept
/// core when the holder changed (a relaxed load otherwise).
#[inline]
pub fn on_worker(worker: usize) {
    let want = usize::from(HOLDER.load(Ordering::Relaxed)) == worker;
    if HELD.with(Cell::get) == want {
        return;
    }
    HELD.with(|held| held.set(want));
    let Some(shield) = SHIELD.get() else { return };
    // SAFETY: the calling thread's pseudo-handle; one id of the host's, or none.
    let ok = unsafe {
        if want {
            SetThreadSelectedCpuSets(GetCurrentThread(), &shield.keep.id, 1)
        } else {
            SetThreadSelectedCpuSets(GetCurrentThread(), std::ptr::null(), 0)
        }
    };
    if ok == 0 {
        tracing::warn!("crit core: worker w{worker} could not {} the kept core ({})", if want { "take" } else { "give back" }, std::io::Error::last_os_error());
    }
}

/// The host's CPU sets.
fn read_sets() -> Result<Vec<CpuSet>, String> {
    let mut length = 0u32;
    // SAFETY: a size query (no buffer) for the current process.
    unsafe {
        GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut length, GetCurrentProcess(), 0);
    }
    if length == 0 {
        return Err(format!("the host does not describe its CPU sets ({})", std::io::Error::last_os_error()));
    }
    let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
    // SAFETY: a buffer of at least `length` bytes, 8-aligned.
    let ok = unsafe { GetSystemCpuSetInformation(buffer.as_mut_ptr().cast(), length, &mut length, GetCurrentProcess(), 0) };
    if ok == 0 {
        return Err(format!("the host's CPU sets not read ({})", std::io::Error::last_os_error()));
    }
    // SAFETY: the bytes the call wrote, inside the buffer.
    let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), (length as usize).min(buffer.len() * 8)) };
    Ok(parse_sets(bytes))
}

/// `SYSTEM_CPU_SET_INFORMATION` records: size and type, then (type 0) the
/// id, group, logical processor, core, cache, node, efficiency class and
/// flags.
fn parse_sets(bytes: &[u8]) -> Vec<CpuSet> {
    let u32_at = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let mut sets = Vec::new();
    let mut at = 0usize;
    while at + 8 <= bytes.len() {
        let size = u32_at(at) as usize;
        if size < 8 || at + size > bytes.len() {
            break;
        }
        if u32_at(at + 4) == 0 && size >= 20 {
            sets.push(CpuSet {
                id: u32_at(at + 8),
                group: u16::from_le_bytes([bytes[at + 12], bytes[at + 13]]),
                logical: bytes[at + 14],
                core: bytes[at + 15],
                class: bytes[at + 18],
                flags: bytes[at + 19],
            });
        }
        at += size;
    }
    sets
}

/// The core to keep: one of two hardware threads, neither taken by another
/// program nor real-time, of the fastest class, the highest-numbered; at
/// least four cores in all.
fn pick(sets: &[CpuSet]) -> Result<Shield, String> {
    // Allocated, allocated to this process, real-time.
    const TAKEN: u8 = 0x2 | 0x4 | 0x8;
    let mut cores: Vec<(u16, u8)> = sets.iter().map(|s| (s.group, s.core)).collect();
    cores.sort_unstable();
    cores.dedup();
    if cores.len() < 4 {
        return Err(format!("{} cores; it needs four or more", cores.len()));
    }
    let best = cores
        .iter()
        .filter_map(|&(group, core)| {
            let mut members: Vec<&CpuSet> = sets.iter().filter(|s| s.group == group && s.core == core).collect();
            if members.len() != 2 || members.iter().any(|s| s.flags & TAKEN != 0) {
                return None;
            }
            members.sort_by_key(|s| s.logical);
            Some((members[0].class, std::cmp::Reverse(group), core, *members[0], *members[1]))
        })
        .max_by_key(|&(class, group, core, _, _)| (class, group, core));
    let Some((_, _, _, keep, sibling)) = best else {
        return Err("no free core with two hardware threads".to_owned());
    };
    let others = sets.iter().filter(|s| s.id != keep.id && s.id != sibling.id).map(|s| s.id).collect();
    Ok(Shield { keep, sibling, others })
}

/// A window's counts, as the decision saw them.
#[derive(Clone, Copy)]
struct Window {
    counts: [u32; WORKERS],
}

/// The holder's choice from the frames' critical workers (see the module
/// docs).
struct Chooser {
    counts: [u32; WORKERS],
    frames: u32,
    holder: Option<u8>,
    pending: Option<Option<u8>>,
    strikes: u8,
}

impl Chooser {
    const fn new() -> Self {
        Self { counts: [0; WORKERS], frames: 0, holder: None, pending: None, strikes: 0 }
    }

    /// Counts a frame whose critical phase ran on `worker`; at a window's
    /// end, decides ([`Self::holder`] may change) and gives the window.
    fn frame(&mut self, worker: u8) -> Option<Window> {
        if usize::from(worker) < WORKERS - 1 {
            self.counts[usize::from(worker)] += 1;
        }
        self.frames += 1;
        if self.frames < WINDOW {
            return None;
        }
        let window = Window { counts: self.counts };
        self.decide();
        self.counts = [0; WORKERS];
        self.frames = 0;
        Some(window)
    }

    fn decide(&mut self) {
        let frames = self.frames;
        let (best, n) = self
            .counts
            .iter()
            .enumerate()
            .map(|(w, &n)| (w as u8, n))
            .max_by_key(|&(w, n)| (n, Some(w) == self.holder, std::cmp::Reverse(w)))
            .unwrap_or((0, 0));
        let strong = n * 4 >= frames;
        let Some(holder) = self.holder else {
            if strong {
                self.holder = Some(best);
            }
            return;
        };
        let held = self.counts[usize::from(holder)];
        let want = if best != holder && strong && n >= held + frames / 8 {
            Some(Some(best))
        } else if held * 8 < frames {
            Some(if strong && best != holder { Some(best) } else { None })
        } else {
            None
        };
        match want {
            None => {
                self.pending = None;
                self.strikes = 0;
            }
            Some(next) => {
                if self.pending == Some(next) {
                    self.strikes += 1;
                } else {
                    self.pending = Some(next);
                    self.strikes = 1;
                }
                if self.strikes >= 2 {
                    self.holder = next;
                    self.pending = None;
                    self.strikes = 0;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window in which worker w ran the critical phase in n of the
    /// frames for each (w, n), the rest spread over workers 8 to 14.
    fn window(c: &mut Chooser, share: &[(u8, u32)]) -> Option<u8> {
        let used: u32 = share.iter().map(|&(_, n)| n).sum();
        assert!(used < WINDOW);
        for &(w, n) in share {
            for _ in 0..n {
                assert!(c.frame(w).is_none());
            }
        }
        let left = WINDOW - used;
        for i in 0..left {
            let end = c.frame(8 + (i % 7) as u8);
            assert_eq!(end.is_some(), i + 1 == left);
        }
        c.holder
    }

    #[test]
    fn a_holder_needs_a_quarter_and_moves_only_after_two_windows() {
        let mut c = Chooser::new();
        // Spread out: no holder.
        assert_eq!(window(&mut c, &[(0, 80), (1, 80), (2, 80), (3, 80), (4, 80), (5, 80), (6, 80)]), None);
        // Worker 3 in a third of the frames: it holds at once.
        assert_eq!(window(&mut c, &[(3, 200), (1, 100)]), Some(3));
        // Worker 1 ahead by more than an eighth once: kept.
        assert_eq!(window(&mut c, &[(1, 300), (3, 150)]), Some(3));
        // An even window clears the pending move (a tie keeps the holder).
        assert_eq!(window(&mut c, &[(3, 200), (1, 200)]), Some(3));
        assert_eq!(window(&mut c, &[(1, 300), (3, 150)]), Some(3));
        // Ahead twice running: it moves.
        assert_eq!(window(&mut c, &[(1, 300), (3, 150)]), Some(1));
    }

    #[test]
    fn a_holder_is_replaced_or_let_go_after_two_windows() {
        let mut c = Chooser::new();
        assert_eq!(window(&mut c, &[(2, 300)]), Some(2));
        assert_eq!(window(&mut c, &[(2, 20), (5, 300)]), Some(2));
        assert_eq!(window(&mut c, &[(2, 20), (5, 300)]), Some(5));
        // Spread out with the holder rare: no holder after two windows.
        let mut d = Chooser::new();
        assert_eq!(window(&mut d, &[(4, 400)]), Some(4));
        let rare = [(0, 100), (1, 100), (2, 100), (3, 100), (4, 50), (5, 100), (6, 40)];
        assert_eq!(window(&mut d, &rare), Some(4));
        assert_eq!(window(&mut d, &rare), None);
    }

    #[test]
    fn the_shared_last_index_never_holds() {
        let mut c = Chooser::new();
        for _ in 0..WINDOW {
            c.frame(15);
        }
        assert_eq!(c.holder, None);
    }

    fn set(id: u32, logical: u8, core: u8) -> CpuSet {
        CpuSet { id, group: 0, logical, core, class: 0, flags: 0 }
    }

    #[test]
    fn the_last_free_core_with_two_threads_is_kept() {
        // Eight cores of two threads: ids 256.., core index = first logical.
        let mut sets: Vec<CpuSet> = (0..16).map(|i| set(256 + i, i as u8, (i & !1) as u8)).collect();
        let shield = pick(&sets).unwrap();
        assert_eq!((shield.keep.logical, shield.sibling.logical), (14, 15));
        assert_eq!(shield.others.len(), 14);
        assert!(!shield.others.contains(&(256 + 14)) && !shield.others.contains(&(256 + 15)));
        // The last core taken by another program: the one before it.
        sets[15].flags = 0x2;
        let shield = pick(&sets).unwrap();
        assert_eq!((shield.keep.logical, shield.sibling.logical), (12, 13));
        // No SMT: none.
        let single: Vec<CpuSet> = (0..8).map(|i| set(256 + i, i as u8, i as u8)).collect();
        assert!(pick(&single).is_err());
        assert!(pick(&sets[..6]).is_err());
    }

    #[test]
    fn records_parse_by_their_size() {
        let mut bytes = Vec::new();
        for (id, logical, core) in [(256u32, 0u8, 0u8), (257, 1, 0)] {
            let mut r = [0u8; 32];
            r[0..4].copy_from_slice(&32u32.to_le_bytes());
            r[8..12].copy_from_slice(&id.to_le_bytes());
            r[14] = logical;
            r[15] = core;
            r[18] = 1;
            bytes.extend_from_slice(&r);
        }
        let sets = parse_sets(&bytes);
        assert_eq!(sets.len(), 2);
        assert_eq!(sets[1], CpuSet { id: 257, group: 0, logical: 1, core: 0, class: 1, flags: 0 });
        // A cut record ends the list.
        assert_eq!(parse_sets(&bytes[..40]).len(), 1);
    }
}
