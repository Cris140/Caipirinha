//! What the card reads from the PC's memory, and the copies moved out of it
//! (`CAIPI_SYSRAM_AUDIT`, `CAIPI_SYSRAM_TO_VRAM`).
//!
//! The layer's memory in the PC's memory that the card can reach (upload,
//! read-back and write-back custom heaps) is counted by `crate::hostmem` by
//! pool. Most of it the card reads once per write (upload memory a copy
//! reads) or only writes (read-backs). What it reads again and again, at
//! every draw that binds it, are the host copies of small title buffers
//! (`crate::shadow`'s mirrored copies under the least size of a copy in the
//! card's memory, 1 MiB by default): constant, vertex, index and view data,
//! each read over the bus by every draw that names it.
//!
//! `CAIPI_SYSRAM_TO_VRAM=1` makes such a copy in the card's memory the CPU
//! maps (`D3D12_HEAP_TYPE_GPU_UPLOAD`, Resizable BAR), as the windows of
//! title memory outside buffers already are: one buffer, the refresh writes
//! title memory's bytes into it over the bus (write-combined, sequential 64
//! KiB pages), and shaders read it in the card's memory. Nothing is staged
//! or sent. The image is the same: the same bytes in the same buffer shape,
//! only the heap differs.
//!
//! What it needs is that the CPU does not read the copy: write-combined
//! memory read by the CPU is a trip over the bus per load. The only paths
//! that read a copy are those for shader writes (the snapshot of a declared
//! range, the compare and merge after the submission). They work on a
//! mapped copy, slowly. So:
//! - a title buffer whose copy was ever declared written by shaders (by
//!   its start address, remembered for the run) gets its next copies in
//!   the PC's memory, as before;
//! - the bytes the CPU reads from these copies are counted; past
//!   [`READ_TRIP`] in one line's span (5 s) no further copy is moved for the
//!   rest of the run (said once), and the copies already moved stay correct;
//! - only while the card has room by the layer's budget
//!   (`crate::cardmem::may_place`, which a small card reaches first) and
//!   under `CAIPI_SYSRAM_SMALL_MB` (default 256) in all; where the host has
//!   no such memory (no Resizable BAR, `GPUUploadHeapSupported` false), the
//!   copies are made as before.
//!
//! Switch absent: nothing here is asked but one load of a cached flag where
//! a small copy is made or a range of one is declared written.
//!
//! `CAIPI_SYSRAM_AUDIT=1` (also on with `CAIPI_SYSRAM_TO_VRAM`): every 5 s an
//! info line with the layer's memory in the PC's memory by pool, the
//! layer's heaps there by kind, the host copies of title memory by
//! placement, the small copies asked for per frame by placement, and what
//! the switch moved.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// `CAIPI_SYSRAM_TO_VRAM=1` (or `on`).
pub(crate) fn to_vram() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_SYSRAM_TO_VRAM");
        tracing::info!(
            on,
            "perf: small title buffers' copies in card memory the CPU maps, not in the PC's memory (CAIPI_SYSRAM_TO_VRAM)"
        );
        on
    })
}

/// `CAIPI_SYSRAM_AUDIT=1` (or `on`), or [`to_vram`].
pub(crate) fn audit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| caipi_core::switch::on("CAIPI_SYSRAM_AUDIT") || to_vram())
}

/// `CAIPI_SYSRAM_SMALL_MB` (16-4096, default 256): the most MB of moved
/// copies alive.
fn small_most() -> u64 {
    static MB: OnceLock<u64> = OnceLock::new();
    crate::perf_flags::env_count(
        &MB,
        "CAIPI_SYSRAM_SMALL_MB",
        "the most MB of small title buffers' copies moved to card memory the CPU maps",
        256,
        16,
        4096,
    ) << 20
}

/// Bytes the CPU may read from moved copies in one line's span before no
/// more are moved: 8 MiB in 5 s (about 1.6 MB a second; read over the bus,
/// a few milliseconds of one thread a second at most).
const READ_TRIP: u64 = 8 << 20;

/// Moved copies: bytes alive, made, made as before (room, the cap, no such
/// memory, tripped), made as before because their buffer was written by
/// shaders before, declared written after the move, CPU bytes read from
/// them since the last line, CPU bytes read in all.
static MOVED: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
/// Moved copies asked for since the last line, once per copy and frame.
static ASKED: AtomicU64 = AtomicU64::new(0);
/// No more copies are moved ([`READ_TRIP`]).
static TRIPPED: AtomicBool = AtomicBool::new(false);
/// Start addresses of title buffers whose copies shaders were declared to
/// write (with the switch on).
static WRITTEN: Mutex<Option<HashSet<u64>>> = Mutex::new(None);
/// More remembered than this and the set starts again (a bound, not a size
/// expected).
const WRITTEN_MOST: usize = 1 << 16;

fn written_before(start: u64) -> bool {
    WRITTEN.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.contains(&start))
}

/// A small copy of the title buffer at `start` (`mapped`: a moved one) was
/// declared written by shaders. Called once per copy (`crate::shadow`'s
/// `Shadow::writing`, its first declaration), with the switch on.
pub(crate) fn written(start: u64, mapped: bool) {
    if mapped {
        MOVED[4].fetch_add(1, Ordering::Relaxed);
    }
    let mut set = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    let set = set.get_or_insert_with(HashSet::new);
    if set.len() >= WRITTEN_MOST {
        set.clear();
    }
    set.insert(start);
}

/// `bytes` read by the CPU from a moved copy.
pub(crate) fn read(bytes: usize) {
    MOVED[5].fetch_add(bytes as u64, Ordering::Relaxed);
}

/// A moved copy asked for in a frame it was not yet asked for in.
pub(crate) fn asked() {
    ASKED.fetch_add(1, Ordering::Relaxed);
}

/// A moved copy of `size` bytes let go.
pub(crate) fn gone(size: u64) {
    MOVED[0].fetch_sub(size, Ordering::Relaxed);
}

/// A buffer of `size` bytes (on 64 KiB, under the least size of a copy in
/// the card's memory) in card memory the CPU maps, shaders may write, for
/// the copy of the title buffer at `start`, where it is to be there (the
/// module's notes). `None`: the copy is made as before.
pub(crate) fn small_for(start: u64, size: u64) -> Option<(windows::Win32::Graphics::Direct3D12::ID3D12Resource, *mut u8)> {
    if !to_vram() {
        return None;
    }
    if TRIPPED.load(Ordering::Relaxed) {
        MOVED[2].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    if written_before(start) {
        MOVED[3].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let host = crate::host::host()?;
    if MOVED[0].fetch_add(size, Ordering::Relaxed) + size > small_most() || !crate::cardmem::may_place(size) {
        MOVED[0].fetch_sub(size, Ordering::Relaxed);
        MOVED[2].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    match host.card_mapped_buffer_as(crate::hostmem::Pool::Copies, size, true).filter(|(_, data)| !data.is_null()) {
        Some(made) => {
            MOVED[1].fetch_add(1, Ordering::Relaxed);
            Some(made)
        }
        None => {
            MOVED[0].fetch_sub(size, Ordering::Relaxed);
            MOVED[2].fetch_add(1, Ordering::Relaxed);
            None
        }
    }
}

/// The host copies of title memory by placement, for the line: count and
/// bytes (on 64 KiB) of each of [`PLACES`].
pub(crate) struct Placements {
    pub(crate) by: [[u64; 2]; PLACES.len()],
}

/// The placements counted (as `crate::shadow::Shadow::placement` names them, with the
/// PC's title buffer copies cut at the least size of a copy in the card's
/// memory). The card reads the first three over the bus.
pub(crate) const PLACES: [&str; 10] = [
    "small title buffers in the PC's memory",
    "big title buffers in the PC's memory",
    "windows in the PC's memory",
    "small title buffers moved (CAIPI_SYSRAM_TO_VRAM)",
    "windows in card memory the CPU maps",
    "title buffers on the card (CPU side in the PC's memory)",
    "buffer objects",
    "memory the GPU owns",
    "the fed heap",
    "pieces",
];

/// Index into [`PLACES`] of a copy of `placement` (`Shadow::placement`), a
/// window or not, of `size` bytes, with `least` the least size of a copy in
/// the card's memory.
pub(crate) fn place_index(placement: &str, window: bool, size: u64, least: u64) -> usize {
    match placement {
        "pcb" if size < least => 0,
        "pcb" => 1,
        "pcw" => 2,
        "mapped" if !window => 3,
        "mapped" => 4,
        "card" => 5,
        "uploaded" => 6,
        "owned" => 7,
        "fed" => 8,
        _ => 9,
    }
}

/// When the line was last written, in milliseconds (`crate::host::now_ms`).
static LAST: AtomicU64 = AtomicU64::new(0);

/// Every 5 s, from the frame line's 5 s block (`crate::host`): the line,
/// with `small_asked` the small copies asked for per frame in the card's
/// memory and in the PC's only (`crate::shadow::SMALL`, as that block
/// took them) and `frames` the frames since the last line.
pub(crate) fn line(small_asked: [f64; 2], frames: f64) {
    if !audit() {
        return;
    }
    let read_now = MOVED[5].swap(0, Ordering::Relaxed);
    MOVED[6].fetch_add(read_now, Ordering::Relaxed);
    if to_vram() && read_now > READ_TRIP && !TRIPPED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            kb = read_now >> 10,
            "CAIPI_SYSRAM_TO_VRAM: the CPU read the moved copies over the bus past its limit (shader writes declared in \
             them); no more copies are moved this run, those moved stay"
        );
    }
    let now = crate::host::now_ms();
    let last = LAST.swap(now, Ordering::Relaxed);
    let secs = if last == 0 { 0.0 } else { (now.saturating_sub(last)) as f64 / 1e3 };
    let frames = frames.max(1.0);
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let account = crate::hostmem::now();
    let pc = account
        .largest(crate::hostmem::Place::Pc)
        .iter()
        .map(|&(p, b)| format!("{} {:.0}", p.name(), mb(b)))
        .collect::<Vec<_>>()
        .join(", ");
    let heaps = crate::heaps::by_kind()
        .iter()
        .filter(|k| k.1 > 0)
        .map(|&(name, heaps, bytes, used)| format!("{name} {heaps} heaps {:.0} MB ({:.0} MB in use)", mb(bytes), mb(used)))
        .collect::<Vec<_>>()
        .join(", ");
    let places = crate::shadow::placements();
    let copies = PLACES
        .iter()
        .zip(places.by.iter())
        .filter(|(_, c)| c[0] > 0)
        .map(|(name, c)| format!("{name} {} ({:.0} MB)", c[0], mb(c[1])))
        .collect::<Vec<_>>()
        .join(", ");
    let asked = ASKED.swap(0, Ordering::Relaxed) as f64 / frames;
    tracing::info!(
        "system memory the card reads (CAIPI_SYSRAM_AUDIT){}: the layer's in the PC's memory {:.0} MB: {}; free in its \
         heaps there {:.0} MB; the layer's heaps by kind: {}; host copies of title memory: {}; small title buffers' \
         copies asked for per frame: {:.0} on the card, {:.0} in the PC's memory, {:.0} moved; moved by \
         CAIPI_SYSRAM_TO_VRAM: {:.1} MB alive, {} made, {} made as before (room, cap, no such memory or stopped), {} \
         as before for shader writes seen, {} declared written after the move, CPU read from them {:.2} MB in the \
         last {:.1} s ({:.2} MB in all){}",
        if to_vram() { ", CAIPI_SYSRAM_TO_VRAM on" } else { "" },
        mb(account.total(crate::hostmem::Place::Pc)),
        pc,
        mb(account.free[crate::hostmem::Place::Pc as usize]),
        heaps,
        copies,
        small_asked[0],
        small_asked[1],
        asked,
        mb(MOVED[0].load(Ordering::Relaxed)),
        MOVED[1].load(Ordering::Relaxed),
        MOVED[2].load(Ordering::Relaxed),
        MOVED[3].load(Ordering::Relaxed),
        MOVED[4].load(Ordering::Relaxed),
        mb(read_now),
        secs,
        mb(MOVED[6].load(Ordering::Relaxed)),
        if TRIPPED.load(Ordering::Relaxed) { "; stopped: no more copies are moved" } else { "" },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each placement lands in its own slot, and the PC's title buffer
    /// copies are cut at the least size.
    #[test]
    fn placements_are_sorted_into_their_slots() {
        const LEAST: u64 = 1 << 20;
        assert_eq!(place_index("pcb", false, 64 << 10, LEAST), 0);
        assert_eq!(place_index("pcb", false, LEAST, LEAST), 1);
        assert_eq!(place_index("pcw", true, 4 << 20, LEAST), 2);
        assert_eq!(place_index("mapped", false, 64 << 10, LEAST), 3);
        assert_eq!(place_index("mapped", true, 4 << 20, LEAST), 4);
        assert_eq!(place_index("card", false, 4 << 20, LEAST), 5);
        assert_eq!(place_index("uploaded", false, 64 << 10, LEAST), 6);
        assert_eq!(place_index("owned", false, 64 << 10, LEAST), 7);
        assert_eq!(place_index("fed", false, 64 << 10, LEAST), 8);
        assert_eq!(place_index("pieces", false, 64 << 10, LEAST), 9);
    }

    /// A start remembered as written stays so.
    #[test]
    fn a_written_start_is_remembered() {
        assert!(!written_before(0x1234_0000));
        written(0x1234_0000, false);
        assert!(written_before(0x1234_0000));
        assert!(!written_before(0x1235_0000));
    }
}
