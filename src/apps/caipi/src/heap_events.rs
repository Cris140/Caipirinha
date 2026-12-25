//! The title's statements that a range of its graphics heap is written,
//! heard for the heap as a card buffer (`caipi_gpu::heapfeed`):
//! each detour turns its function's
//! arguments into byte ranges of title memory and tells the feed. The table
//! for the build is `caipi_game::hooks::HeapEvents`. What the feed does
//! with a range is its own.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};

use caipi_game::hooks::{Function, HeapEvents, ViewItems};
use caipi_gpu::pack::{Did, Done, Own, Part, did};
use caipi_hle::heapfeed::{self, Event};

/// The build's table and the image's base, set before the first detour is
/// placed.
static TABLE: OnceLock<(HeapEvents, usize)> = OnceLock::new();

/// The functions as they were, one per hook, by the indices below.
static ORIGINALS: [AtomicUsize; 18] = [const { AtomicUsize::new(0) }; 18];
const WRITEBACK: usize = 0;
const FLIP: usize = 1;
const ENQUEUE_LISTS: usize = 2;
const ENQUEUE_BATCH: usize = 3;
const KICK: usize = 4;
const KICK_ASYNC: usize = 5;
const END_PHASE_SUBMIT: usize = 6;
const MATERIAL_CREATE: usize = 7;
const MATERIAL_SET_PARAM: usize = 8;
const MATERIAL_SET_TEXTURE: usize = 9;
const MATERIAL_REBUILD_TEXTURES: usize = 10;
const MATERIAL_BIND: usize = 11;
const RECORD_REBUILD: usize = 12;
const DRAWPACKET_BUILD: usize = 13;
const DISCARD_BATCH: usize = 14;
const VIEW_FINISH: usize = 15;
const MATERIAL_COPY_PARAM: usize = 16;
#[cfg(feature = "diagnostics")]
const HIT_RECORD: usize = 17;

/// # Safety
/// Slot `row` of [`ORIGINALS`] holds the function as it was, of type `F`
/// (stored by the detour before the hook could be reached).
unsafe fn original<F: Copy>(row: usize) -> F {
    let at = ORIGINALS[row].load(Ordering::Acquire);
    // SAFETY: by the contract, a function pointer of type `F`.
    unsafe { std::mem::transmute_copy(&at) }
}

/// A field of a title structure.
///
/// # Safety
/// `address` is readable for a `T`.
unsafe fn load<T: Copy>(address: usize) -> T {
    // SAFETY: by the contract.
    unsafe { (address as *const T).read_unaligned() }
}

/// A title global, which other threads may store meanwhile (a single
/// aligned load).
///
/// # Safety
/// `address` is a global of the title's image, aligned for a `T`.
unsafe fn global<T: Copy>(address: usize) -> T {
    // SAFETY: by the contract.
    unsafe { (address as *const T).read_volatile() }
}

/// What the detours saw that the reading of the title's code says does not
/// happen, since the start, by the indices below: a walk of a page chain longer than the
/// pool has pages (stopped there); a page or a kept cursor outside the
/// transient pool or its page (not marked); a page's mark below its
/// cursor, so of an earlier lifetime of the page (ignored); the bytes by
/// which a context's cursor at the nested enqueue of a kick and of an end
/// of phase stood below its cursor at the outer entry less the trim; the
/// transient bytes allocated inside an async kick. And how often a
/// material's bind ended while a setter of material instances ran on
/// another thread, and of those how often the setter was of the bound
/// material, so that the bind waited for it ([`setters_done`]). And the
/// pages noted as wholly on the card ([`PageMark::all_up`]) that a context
/// still took memory from.
static SEEN: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const WALK_STOPPED: usize = 0;
const OUTSIDE: usize = 1;
const STALE_MARK: usize = 2;
const KICK_BELOW_TRIM: usize = 3;
const END_PHASE_BELOW_TRIM: usize = 4;
const ASYNC_KICK_ALLOCATED: usize = 5;
const BIND_WHILE_SETTING: usize = 6;
const BIND_WAITED: usize = 7;
const UP_STILL_USED: usize = 8;

fn seen(what: usize, n: u64) {
    SEEN[what].fetch_add(n, Ordering::Relaxed);
}

/// What became of the transient pool's pages at the enqueues while
/// [`SKIP_RETIRED`] is on or checks, since the start, by the indices below
/// (a `_BYTES` follows its count): the graphics queue's enqueues, and those
/// of them that keep a page that is known; the pages sent at their release;
/// the pages sent as retired at an enqueue whose kept page is known, so
/// noted, and at one where it is not. Only with [`Releases::Checked`]: of
/// the latter, those compared at their release, those changed by then, and
/// those a context still took memory from; of the pages sampled at their
/// release, the bytes, and those below the first that changed since the
/// page's release before ([`sample`]); the contexts that ended a phase
/// without an enqueue, those with a page, and the bytes left in it.
static PAGES: [AtomicU64; PAGE_COUNTS] = [const { AtomicU64::new(0) }; PAGE_COUNTS];
const PAGE_COUNTS: usize = 16;
const ENQUEUES: usize = 0;
const ENQUEUES_KEEPING: usize = 1;
const RELEASED: usize = 2;
const RELEASED_BYTES: usize = 3;
const RETIRED: usize = 4;
const RETIRED_BYTES: usize = 5;
const UNSURE: usize = 6;
const UNSURE_BYTES: usize = 7;
const UNSURE_COMPARED: usize = 8;
const UNSURE_CHANGED: usize = 9;
const UNSURE_USED: usize = 10;
const SAMPLED_BYTES: usize = 11;
const UNTOUCHED_BYTES: usize = 12;
const ENDED: usize = 13;
const ENDED_IN_PAGE: usize = 14;
const ENDED_LEFT_BYTES: usize = 15;

fn paged(what: usize, n: u64) {
    PAGES[what].fetch_add(n, Ordering::Relaxed);
}

/// The flips between two lines of [`SEEN`].
const FLIPS_PER_LINE: u64 = 300;
static FLIPS: AtomicU64 = AtomicU64::new(0);

/// A walk's bound where the title gives none (the entries of a batch, and
/// the pages before the pool is known): a guard against a wrong offset on a
/// title thread, far above what a batch holds.
const WALK_GUARD: usize = 1 << 16;

/// The transient pool as `transient_pool_init` made it, and what is known of
/// each of its pages.
struct Pool {
    base: usize,
    page: usize,
    marks: Box<[PageMark]>,
}

/// A page of the transient pool.
#[derive(Default)]
struct PageMark {
    /// The cursor its holder had at its last kick (0: none since its last
    /// release).
    cursor: AtomicUsize,
    /// Its lifetime: the releases it has had, above the low bit. The low
    /// bit: all of the page went up in this lifetime and nothing more is
    /// written to it ([`Self::all_up`]), so its release has nothing to send.
    /// One word, so that a note cannot land in another lifetime than the
    /// one it was made in.
    life: AtomicU64,
    /// With [`Releases::Checked`], the page's bytes as they went up, and
    /// whether the note was made without knowing the kept page of the
    /// enqueue ([`Note::sure`]).
    sum: AtomicU64,
    unsure: AtomicBool,
}

impl PageMark {
    fn lifetime(&self) -> u64 {
        self.life.load(Ordering::Acquire) >> 1
    }

    /// Notes that all of the page is on the card, if this is still its
    /// lifetime `lifetime`. Whether it is noted.
    fn all_up(&self, lifetime: u64) -> bool {
        let life = lifetime << 1;
        self.life.compare_exchange(life, life | 1, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    /// A context takes memory from the page: it is not final. Whether it was
    /// noted as if it were.
    fn in_use(&self) -> bool {
        self.life.load(Ordering::Acquire) & 1 != 0 && self.life.fetch_and(!1, Ordering::AcqRel) & 1 != 0
    }

    /// The page goes back to the free list: its next lifetime begins, with
    /// no cursor and no note. The cursor it had, and whether all of it was
    /// noted as up.
    fn release(&self) -> (usize, bool) {
        let next = |life: u64| Some((life | 1).wrapping_add(1));
        let life = self.life.fetch_update(Ordering::AcqRel, Ordering::Acquire, next).unwrap_or_default();
        (self.cursor.swap(0, Ordering::AcqRel), life & 1 != 0)
    }
}

impl Pool {
    /// The mark of the page at `memory`, if it is a page of the pool.
    fn mark(&self, memory: usize) -> Option<&PageMark> {
        let offset = memory.wrapping_sub(self.base);
        if offset % self.page != 0 {
            return None;
        }
        self.marks.get(offset / self.page)
    }
}

/// The detours' own state: how far each frame heap's write-back job went
/// (per heap of `FrameHeapGlobals::written_back`, the base it wrote back
/// from and the end of its range; (0, 0) none since the last flip), and the
/// transient pages' marks. The job writes on its thread and the flip reads
/// on the update thread; a page's mark is set by its context's thread at a
/// kick and taken by the enqueuing or discarding thread at its release,
/// which follows the page's retirement. The enqueues and the discard are
/// the only releases of a page to the free list.
struct Marks {
    heaps: Mutex<[(usize, usize); 3]>,
    pool: OnceLock<Pool>,
}

static MARKS: Marks = Marks { heaps: Mutex::new([(0, 0); 3]), pool: OnceLock::new() };

impl Marks {
    /// The write-back job wrote heap `i` back from its base to `end`.
    fn job_wrote(&self, i: usize, base: usize, end: usize) {
        self.heaps.lock().unwrap_or_else(PoisonError::into_inner)[i] = (base, end);
    }

    /// Where the job's range of heap `i` ended, if it was of the buffer at
    /// `base`; forgotten either way (the flip moves the heap on).
    fn job_end(&self, i: usize, base: usize) -> Option<usize> {
        let (of, end) = std::mem::take(&mut self.heaps.lock().unwrap_or_else(PoisonError::into_inner)[i]);
        (of == base && base != 0).then_some(end)
    }

    /// The transient pool, once the title has made it.
    fn pool(&self, t: &HeapEvents, image: usize) -> Option<&Pool> {
        if let Some(pool) = self.pool.get() {
            return Some(pool);
        }
        let tp = &t.transient;
        // SAFETY: the title's globals, aligned, in its mapped image; written
        // once by `transient_pool_init` before any page is handed out.
        let (base, page, count) = unsafe {
            (
                global::<usize>(image + tp.pool_base),
                global::<u32>(image + tp.page_size) as usize,
                global::<u32>(image + tp.page_count) as usize,
            )
        };
        if base == 0 || page == 0 || count == 0 {
            return None;
        }
        let marks = (0..count).map(|_| PageMark::default()).collect();
        let _ = self.pool.set(Pool { base, page, marks });
        self.pool.get()
    }
}

/// `CAIPI_SKIP_TITLE_CLWB` (`1` or `0`; unset, with the pack's part `ways`):
/// the title's cache write-back loop is left out while the heap is fed
/// ([`written_back`]). Asked at every call.
static SKIP_CLWB: Own = Own::new("CAIPI_SKIP_TITLE_CLWB", Part::Ways);

/// What `xmem_cache_writeback_range(address, len)` returns: its first
/// instruction is `lea rax, [rdx + rcx - 1]` and nothing after it writes
/// `rax` (its loop is `and rcx, -64`, then `clwb [rcx]`, `add rcx, 64`,
/// `cmp rcx, rax`, `jbe`), so the address of the range's last byte.
const fn writeback_result(address: usize, len: usize) -> u64 {
    address.wrapping_add(len).wrapping_sub(1) as u64
}

/// In place of `xmem_cache_writeback_range(address, len)`: the range is
/// final; a range from the current base of a heap the job writes back is
/// the job's (no other writer starts there), and its end is that heap's
/// mark. Then the function, or with [`SKIP_CLWB`] only what it returns: all
/// it does is `clwb` each cache line of the range, which on the console
/// hands lines the CPU wrote to the GPU. Here the range is ordinary memory
/// whose bytes the feed has just taken; the instruction changes nothing a
/// later read returns, no fence waits for it, and the pass over the range
/// is all it costs and may put its lines out of the cache. With the feed
/// off, or before the table is set, the function runs as it was.
extern "system" fn written_back(address: usize, len: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { original(WRITEBACK) };
    if !heapfeed::on() {
        return original(address, len);
    }
    if let Some((t, image)) = TABLE.get() {
        if len > 0 {
            heapfeed::written(address, len, Event::WriteBack);
        }
        let f = &t.frame_heaps;
        for (i, &heap) in f.written_back.iter().enumerate() {
            // SAFETY: the title's global, eight bytes per heap.
            let base: usize = unsafe { global(image + f.base + size_of::<u64>() * heap) };
            if base != 0 && base == address {
                MARKS.job_wrote(i, base, address + len);
            }
        }
        // (Asked again: the feed can have been refused meanwhile.)
        if SKIP_CLWB.on() && heapfeed::on() {
            did(Did::WritebacksLeft, 1);
            did(Did::WritebackBytes, len as u64);
            return writeback_result(address, len);
        }
    }
    original(address, len)
}

/// In place of `frameheap_flip()`: before the function, the bottom-up
/// ranges of heaps 1 to 3 that the job did not write back (from its mark,
/// or from the base without one, to the bottom cursor), the buffers of
/// heaps 4 and 5 as the card's own, the transient pool, and the flip.
extern "system" fn flipping() -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn() -> u64 = unsafe { original(FLIP) };
    // The tick's frame is built: its number goes to the render thread.
    caipi_hle::reflex::frame_built();
    if !heapfeed::on() {
        return original();
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the table's globals of this image; the flip runs on the
        // update thread with the render thread idle, so each heap's base and
        // cursors are those of the ending frame.
        unsafe { flip_ranges(t, *image) };
        let flips = FLIPS.fetch_add(1, Ordering::Relaxed) + 1;
        if flips % FLIPS_PER_LINE == 0 {
            print_seen();
        }
        if flips % FLIPS_PER_SAVED_LINE == 0 {
            print_saved();
            print_pages();
        }
    }
    original()
}

/// The names of the frame heaps' buffers, by heap and buffer slot, for the
/// check's report.
#[cfg(feature = "diagnostics")]
const FRAME_HEAP_BUFFERS: [[&str; 3]; 6] = [
    ["frame heap 0, buffer 0", "frame heap 0, buffer 1", "frame heap 0, buffer 2"],
    ["frame heap 1, buffer 0", "frame heap 1, buffer 1", "frame heap 1, buffer 2"],
    ["frame heap 2, buffer 0", "frame heap 2, buffer 1", "frame heap 2, buffer 2"],
    ["frame heap 3, buffer 0", "frame heap 3, buffer 1", "frame heap 3, buffer 2"],
    ["frame heap 4, buffer 0", "frame heap 4, buffer 1", "frame heap 4, buffer 2"],
    ["frame heap 5, buffer 0", "frame heap 5, buffer 1", "frame heap 5, buffer 2"],
];

thread_local! {
    /// The card's own ranges of the frame heaps at a flip ([`flip_ranges`],
    /// on the update thread), kept from flip to flip instead of a new list
    /// each frame.
    static CARD_RANGES: RefCell<Vec<(usize, usize)>> = const { RefCell::new(Vec::new()) };
}

/// Adds a buffer of a frame heap to the card's own ranges, unless it is
/// null or empty.
fn push_card_range(cards: &mut Vec<(usize, usize)>, buffer: usize, size: usize) {
    if buffer != 0 && size != 0 {
        cards.push((buffer, buffer + size));
    }
}

/// # Safety
/// `t` is the table of the image at `image`, whose frame heaps and pool are
/// laid out.
unsafe fn flip_ranges(t: &HeapEvents, image: usize) {
    let f = &t.frame_heaps;
    for (i, &heap) in f.written_back.iter().enumerate() {
        // SAFETY: by the contract, eight bytes per heap each; the state's
        // low dword is the bottom cursor.
        let (base, state) = unsafe {
            (
                global::<usize>(image + f.base + size_of::<u64>() * heap),
                global::<u64>(image + f.state + size_of::<u64>() * heap),
            )
        };
        let start = MARKS.job_end(i, base).unwrap_or(base);
        let end = base + (state as u32) as usize;
        if base != 0 && end > start {
            heapfeed::written(start, end - start, Event::Flip);
        }
    }
    CARD_RANGES.with(|scratch| {
        let mut cards = scratch.borrow_mut();
        cards.clear();
        for &heap in &f.cards {
            // SAFETY: by the contract, a u32 per heap each and the heap's
            // buffer slots.
            unsafe {
                let count = (global::<u32>(image + f.counts + size_of::<u32>() * heap) as usize).min(f.buffer_slots);
                let size = global::<u32>(image + f.sizes + size_of::<u32>() * heap) as usize;
                for slot in 0..count {
                    let buffer: usize = global(image + f.buffers + f.buffer_stride * heap + size_of::<u64>() * slot);
                    push_card_range(&mut cards, buffer, size);
                }
            }
        }
        heapfeed::cards_own(&cards);
    });
    // The heap's parts by name, for the check's report: every buffer of
    // frame heaps 1 to 5 and the gpupool region. Only the diagnostics
    // build's check reads them ([`heapfeed::regions`] does nothing without
    // it), so the other builds do not gather them each frame.
    #[cfg(feature = "diagnostics")]
    {
        let mut parts = Vec::with_capacity(FRAME_HEAP_BUFFERS.len() * f.buffer_slots + 1);
        for (heap, names) in FRAME_HEAP_BUFFERS.iter().enumerate().skip(1) {
            // SAFETY: by the contract, as above.
            unsafe {
                let count = (global::<u32>(image + f.counts + size_of::<u32>() * heap) as usize).min(f.buffer_slots);
                let size = global::<u32>(image + f.sizes + size_of::<u32>() * heap) as usize;
                for (slot, &name) in names.iter().enumerate().take(count) {
                    let buffer: usize = global(image + f.buffers + f.buffer_stride * heap + size_of::<u64>() * slot);
                    if buffer != 0 && size != 0 {
                        parts.push(heapfeed::Region { name, from: buffer, to: buffer + size });
                    }
                }
            }
        }
        // SAFETY: by the contract: the gpupool region's address and size.
        let (pool, bytes) =
            unsafe { (global::<usize>(image + f.gpupool), global::<u64>(image + f.gpupool_size) as usize) };
        if pool != 0 && bytes != 0 {
            parts.push(heapfeed::Region { name: "the gpupool region", from: pool, to: pool + bytes });
        }
        heapfeed::regions(&parts);
    }
    let tp = &t.transient;
    // SAFETY: by the contract.
    let (pool, bytes) = unsafe { (global::<usize>(image + tp.pool_base), global::<u64>(image + tp.pool_size) as usize) };
    heapfeed::transient_pool((pool, pool + bytes));
    heapfeed::flipped();
}

/// The flips between two lines of what the pack's part `ways` did, in every
/// build: this file's ways and the others'.
const FLIPS_PER_SAVED_LINE: u64 = 4 * FLIPS_PER_LINE;

/// That line, if any of its ways did something since the last one.
fn print_saved() {
    static LAST: Mutex<Option<Done>> = Mutex::new(None);
    let now = Done::now();
    let last = LAST.lock().unwrap_or_else(PoisonError::into_inner).replace(now).unwrap_or_default();
    if let Some(done) = now.since(&last, FLIPS_PER_SAVED_LINE as f64) {
        let n = |i: usize| SEEN[i].load(Ordering::Relaxed);
        tracing::info!(
            "the pack's part ways, per frame over {FLIPS_PER_SAVED_LINE} flips: {done}; since the start (expected 0): \
             page walks stopped {}, pages noted as up and still used {}, an announced range lost {}",
            n(WALK_STOPPED),
            n(UP_STILL_USED),
            u8::from(heapfeed::lost()),
        );
    }
}

/// The line of [`PAGES`], if anything was counted since the last one.
fn print_pages() {
    static LAST: Mutex<[u64; PAGE_COUNTS]> = Mutex::new([0; PAGE_COUNTS]);
    let now: [u64; PAGE_COUNTS] = std::array::from_fn(|i| PAGES[i].load(Ordering::Relaxed));
    let last = std::mem::replace(&mut *LAST.lock().unwrap_or_else(PoisonError::into_inner), now);
    if now == last {
        return;
    }
    let n = |i: usize| now[i].wrapping_sub(last[i]);
    let per = |i: usize| n(i) as f64 / FLIPS_PER_SAVED_LINE as f64;
    let mb = |i: usize| per(i) / 1e6;
    tracing::info!(
        "transient pages, per frame over {FLIPS_PER_SAVED_LINE} flips: graphics enqueues {:.2} (keeping a known page \
         {:.2}); pages sent at their release {:.2} ({:.3} MB), as retired before it {:.3} ({:.3} MB; {} in all), as \
         retired with the kept page unknown {:.3} ({:.3} MB; in all {}, compared at the release {}, changed {}, still \
         used {}); of the released bytes sampled {:.0}% lay below the first changed since the page's release before; \
         contexts that ended a phase without an enqueue {:.2}, with a page {:.2}, bytes left in it {:.3} MB",
        per(ENQUEUES),
        per(ENQUEUES_KEEPING),
        per(RELEASED),
        mb(RELEASED_BYTES),
        per(RETIRED),
        mb(RETIRED_BYTES),
        n(RETIRED),
        per(UNSURE),
        mb(UNSURE_BYTES),
        n(UNSURE),
        n(UNSURE_COMPARED),
        n(UNSURE_CHANGED),
        n(UNSURE_USED),
        100.0 * n(UNTOUCHED_BYTES) as f64 / n(SAMPLED_BYTES).max(1) as f64,
        per(ENDED),
        per(ENDED_IN_PAGE),
        mb(ENDED_LEFT_BYTES),
    );
}

/// The line of what the detours saw ([`SEEN`]).
fn print_seen() {
    let n = |i: usize| SEEN[i].load(Ordering::Relaxed);
    tracing::debug!(
        "heap events: since the start: page walks stopped at the pool's length {}, pages or cursors outside the \
         pool {}, marks of a page's earlier lifetime {}; bytes below the trimmed cursor at the nested enqueue: \
         kicks {}, ends of phase {}; transient bytes allocated inside an async kick {}; material binds ended while a \
         material setter ran {}, waiting for a setter of the bound material {}",
        n(WALK_STOPPED),
        n(OUTSIDE),
        n(STALE_MARK),
        n(KICK_BELOW_TRIM),
        n(END_PHASE_BELOW_TRIM),
        n(ASYNC_KICK_ALLOCATED),
        n(BIND_WHILE_SETTING),
        n(BIND_WAITED),
    );
}

/// Each page on the freed chains of a batch's entries, the pages the title
/// releases with the batch: `each(pool, memory, page size)`. Whether the
/// walk saw all of them ([`walk_pages`]).
///
/// # Safety
/// `batch` is a submit batch the title passed to an enqueue or a discard,
/// alive for the call, laid out as the table says; `t` is the table of the
/// image at `image`.
unsafe fn walk_freed(t: &HeapEvents, image: usize, batch: usize, each: impl FnMut(Option<&Pool>, usize, usize)) -> bool {
    let tp = &t.transient;
    // SAFETY: by the contract.
    unsafe { walk_pages(t, image, batch, tp.entry_freed_at, tp.page_next_at, each) }
}

/// Each page on one chain of a batch's entries: the chain whose head is at
/// `head_at` of an entry and whose link is at `next_at` of a page record.
/// False if it did not go to the chains' ends.
///
/// # Safety
/// As [`walk_freed`]; the two offsets are those of one of an entry's page
/// chains.
unsafe fn walk_pages(
    t: &HeapEvents,
    image: usize,
    batch: usize,
    head_at: usize,
    next_at: usize,
    mut each: impl FnMut(Option<&Pool>, usize, usize),
) -> bool {
    let tp = &t.transient;
    let pool = MARKS.pool(t, image);
    // SAFETY: by the contract, the title's global.
    let page = pool.map_or_else(|| unsafe { global::<u32>(image + tp.page_size) } as usize, |p| p.page);
    if batch == 0 || page == 0 {
        return false;
    }
    // A page is on one chain at a time.
    let most = pool.map_or(WALK_GUARD, |p| p.marks.len());
    let (mut entries, mut pages) = (0, 0);
    // SAFETY: by the contract: the batch's entries and their freed page
    // chains, each ending at 0, every link read only when not 0.
    unsafe {
        let mut entry: usize = load(batch + tp.batch_entries_at);
        while entry != 0 {
            entries += 1;
            if entries > WALK_GUARD {
                seen(WALK_STOPPED, 1);
                return false;
            }
            let mut record: usize = load(entry + head_at);
            while record != 0 {
                pages += 1;
                if pages > most {
                    seen(WALK_STOPPED, 1);
                    return false;
                }
                each(pool, load(record + tp.page_memory_at), page);
                record = load(record + next_at);
            }
            entry = load(entry + tp.entry_next_at);
        }
    }
    true
}

/// The pages on the freed chains of a batch's entries are final: each goes
/// up whole, or below its mark if it was kicked (the bytes above went up
/// at the kicks), and its mark is forgotten.
///
/// # Safety
/// As [`walk_freed`].
unsafe fn release_freed(t: &HeapEvents, image: usize, batch: usize) {
    let way = releases();
    // SAFETY: by the contract.
    unsafe { walk_freed(t, image, batch, |pool, memory, page| release_page(pool, memory, page, way, heapfeed::written)) };
}

/// What a keep-enqueue's context holds at its nested enqueue: its kept
/// page's memory (0: none), and the page it kept at its keep-enqueue
/// before, if it has left that page since.
#[derive(Clone, Copy, Default)]
struct Held {
    kept: usize,
    left: Option<KeptPage>,
}

/// A page a context kept at a keep-enqueue: the cursor it had there, and
/// the lifetime the page was in ([`PageMark`]).
#[derive(Clone, Copy)]
struct KeptPage {
    memory: usize,
    cursor: usize,
    lifetime: u64,
}

/// Per context (its page state's address): the page it kept at its last
/// keep-enqueue of the graphics queue and its cursor there, which is that
/// page's mark until the page is released.
static LAST_KEPT: Mutex<BTreeMap<usize, KeptPage>> = Mutex::new(BTreeMap::new());

/// `CAIPI_TRANSIENT_SKIP_RETIRED` (`1` or `0`; unset, with the pack's part
/// `ways`): the bytes of a page that went up when its context had retired it do
/// not go up again at its release ([`Releases::Left`]). `check`: they do, and
/// are compared with what went up ([`Releases::Checked`]).
static SKIP_RETIRED: Own = Own::new("CAIPI_TRANSIENT_SKIP_RETIRED", Part::Ways);

/// What a release does with a page noted as wholly on the card
/// ([`PageMark::all_up`]).
///
/// Why such a page's bytes are on the card, all those its lists read:
///
/// 1. What a release is for. A page goes up at its release because the
///    bytes above its last kick's cursor are then known to be final. A page
///    its context has retired is final sooner: the context allocates from
///    another page and takes no more memory from this one, so at the
///    context's next enqueue every block in it is written, and that enqueue
///    sends all of it ([`enqueue_pages`]: whole, or below its mark when what
///    lies above went up at the kicks). The release sends the same bytes of
///    the same title memory to the same place.
/// 2. They have landed before any list that reads them. The sending is done
///    before the note is made ([`retire`]) and before the title's enqueue
///    goes on, and the feed has a submission wait for the writes begun
///    before it. The lists of later enqueues, up to those of the batch that
///    releases the page, find the bytes there since then.
/// 3. Nothing else lands there meanwhile. Only the CPU writes the pool, and
///    the feed copies title memory as it is: until the page's release no
///    other context holds it, and the title memory of a final page does not
///    change.
/// 4. The note is this lifetime's. It is made only if the page has not been
///    released since the lifetime it is of was read ([`PageMark::all_up`],
///    one compare and exchange on the word every release moves on), and
///    every release takes it away. The releases are the enqueues and the
///    discard, which are hooked; if one of their walks was cut short, a page
///    may have been released unseen, and from then on no release is left out
///    in the run ([`releases`]).
/// 5. A page is noted only when what makes it retired is known: the enqueue
///    is a keep-enqueue whose context's kept page was read, and the page is
///    another (without it, a page of the batch can be one still allocated
///    from), it is in the pool, and the batch's freed chains were walked to
///    their ends. A context that allocates from a noted page all the same
///    takes the note away at its next kick ([`kept`]), and as the reading was
///    then wrong, no release is left out from there on.
/// 6. What did not go up is not noted for ever: after any announced range
///    that the feed could not send, no release is left out
///    (`heapfeed::lost`).
///
/// What this takes from the reading of the title and does not prove: that a
/// block taken from a page is written before the first enqueue after the
/// page was retired, not later (the console's card reads at its own time, so
/// a block a list of that enqueue names must be; one kept for a later list
/// need not). The second copy carries such late bytes to the lists of the
/// batch that releases the page, and to no earlier one's.
/// [`Releases::Checked`] counts the pages where there are any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Releases {
    /// Its bytes go up again, as every page's.
    Again,
    /// Nothing goes up.
    Left,
    /// Its bytes go up again, and are compared with those that went up.
    Checked,
}

/// Whether `CAIPI_TRANSIENT_SKIP_RETIRED` is `check`, for the whole run.
fn checking() -> bool {
    static CHECK: OnceLock<bool> = OnceLock::new();
    *CHECK.get_or_init(|| std::env::var("CAIPI_TRANSIENT_SKIP_RETIRED").is_ok_and(|v| v.trim().eq_ignore_ascii_case("check")))
}

/// The way now: asked once an enqueue.
fn releases() -> Releases {
    if checking() {
        return Releases::Checked;
    }
    let as_read = [WALK_STOPPED, UP_STILL_USED].iter().all(|&i| SEEN[i].load(Ordering::Relaxed) == 0);
    if SKIP_RETIRED.on() && as_read && !heapfeed::lost() {
        Releases::Left
    } else {
        Releases::Again
    }
}

/// The bytes of the page at `memory` as one number ([`Releases::Checked`]).
///
/// # Safety
/// `[memory, memory + page)` is a page of the pool, readable.
unsafe fn page_sum(memory: usize, page: usize) -> u64 {
    (0..page / size_of::<u64>()).fold(0xCBF2_9CE4_8422_2325, |sum: u64, i| {
        // SAFETY: by the contract.
        let word: u64 = unsafe { load(memory + size_of::<u64>() * i) };
        (sum.rotate_left(5) ^ word).wrapping_mul(0x9E37_79B9_7F4A_7C15)
    })
}

/// One page in this many is sampled ([`sample`]), in blocks of this many
/// bytes.
const SAMPLE: usize = 16;
const SAMPLE_BLOCK: usize = 4096;

/// How much of a released page its lifetime did not touch, for
/// [`UNTOUCHED_BYTES`]: a page is filled from its end down and released
/// whole, so what lies below its context's last cursor goes up for nothing,
/// with the bytes of the lifetime before. `[memory, memory + bytes)` is what
/// the release sends.
///
/// # Safety
/// As [`page_sum`], for those bytes.
unsafe fn sample(memory: usize, bytes: usize) {
    static LAST: Mutex<BTreeMap<usize, Vec<u64>>> = Mutex::new(BTreeMap::new());
    // SAFETY: by the contract.
    let now: Vec<u64> =
        (0..bytes / SAMPLE_BLOCK).map(|i| unsafe { page_sum(memory + i * SAMPLE_BLOCK, SAMPLE_BLOCK) }).collect();
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(same) = same_from_the_bottom(last.entry(memory).or_default(), &now) {
        paged(SAMPLED_BYTES, bytes as u64);
        paged(UNTOUCHED_BYTES, (same * SAMPLE_BLOCK) as u64);
    }
}

/// The blocks of `now` that are as in `last`, counted from the first up to
/// the first that is not; `None` with nothing to hold them against. `last`
/// then has `now`'s, and above them its own.
fn same_from_the_bottom(last: &mut Vec<u64>, now: &[u64]) -> Option<usize> {
    let same = (!last.is_empty()).then(|| last.iter().zip(now).take_while(|(a, b)| a == b).count());
    if last.len() < now.len() {
        last.resize(now.len(), 0);
    }
    last[..now.len()].copy_from_slice(now);
    same
}

/// What a retired page is noted with: its mark, the lifetime it was retired
/// in, and whether the enqueue's kept page was known, so that the page is
/// surely another. A note that is not sure is only made to be checked.
#[derive(Clone, Copy)]
struct Note<'a> {
    mark: &'a PageMark,
    lifetime: u64,
    sure: bool,
}

/// The last bytes of a retired page, `[memory, memory + bytes)`, go up; with
/// `note` (if a release may leave it out, or is to check it) all of the page
/// is then noted as on the card.
fn retire(
    note: Option<Note<'_>>,
    (memory, bytes, page): (usize, usize, usize),
    way: Releases,
    write: impl FnOnce(usize, usize, Event),
) {
    if let Some(Note { mark, sure, .. }) = note
        && way == Releases::Checked
    {
        mark.unsure.store(!sure, Ordering::Relaxed);
        // Before the bytes are taken: what changes in between is told, not
        // passed over.
        // SAFETY: a page of the pool, committed for the run.
        mark.sum.store(unsafe { page_sum(memory, page) }, Ordering::Relaxed);
    }
    write(memory, bytes, Event::TransientRetired);
    if let Some(Note { mark, lifetime, .. }) = note {
        mark.all_up(lifetime);
    }
}

/// The pages a batch of the graphics queue names, at its enqueue. Its freed
/// pages are final ([`release_freed`]). So are the pages its context
/// retired and still holds: a context changes page when the current one is
/// full and drops only its own reference to the old one
/// (`transient_alloc_new_page`), while every constants block bound from it
/// keeps one until its slot is bound again or the context closes
/// (`gctx_release_slot_page_refs`, which no kick calls). Such a page is on
/// no freed chain and is not the kept page, and the lists a kick enqueues
/// read it: with the map on screen the post-processing chain's constants
/// lie at the top of a task's first page, the map's draws fill the pages
/// after it, and the kick that follows posts the chain's lists, whose
/// constants the card then read as the page's earlier lifetime had left
/// them (one run: in 174 of 299 map frames, the title's bytes right at
/// the bind and at the submission). The title names those pages at the
/// enqueue: every page first taken since the context's enqueue before is
/// on a chain of the batch's entries (`transient_page_take`), and the one
/// other page written since then is the page kept there, which the layer
/// knows by its mark. Each that is neither freed nor kept goes up, whole,
/// or below its mark: nothing but the CPU writes a page of the pool, and
/// below a retired page's last cursor lie bytes no list of this lifetime
/// reads. Its release later sends it again, or with
/// `CAIPI_TRANSIENT_SKIP_RETIRED` nothing ([`Releases`]).
///
/// # Safety
/// As [`walk_freed`].
unsafe fn enqueue_pages(t: &HeapEvents, image: usize, batch: usize, held: Held) {
    let tp = &t.transient;
    let mut freed = Vec::new();
    let way = releases();
    // SAFETY: by the contract.
    unsafe {
        let complete = walk_freed(t, image, batch, |pool, memory, page| {
            freed.push(memory);
            release_page(pool, memory, page, way, heapfeed::written);
        });
        // Whether a page met here can be noted as wholly up ([`Releases`]).
        let sure = held.kept != 0;
        let noted = complete
            && match way {
                Releases::Again => false,
                Releases::Left => sure,
                Releases::Checked => true,
            };
        let tell = |bytes: usize| {
            if way != Releases::Again {
                paged(if sure { RETIRED } else { UNSURE }, 1);
                paged(if sure { RETIRED_BYTES } else { UNSURE_BYTES }, bytes as u64);
            }
        };
        if way != Releases::Again {
            paged(ENQUEUES, 1);
            paged(ENQUEUES_KEEPING, u64::from(sure));
        }
        walk_pages(t, image, batch, tp.entry_taken_at, tp.page_next_taken_at, |pool, memory, page| {
            if memory != 0 && memory != held.kept && !freed.contains(&memory) {
                // It has been in one lifetime since it was taken: a page
                // released meanwhile would have been taken again, onto
                // another chain than this one.
                let mark = if noted { pool.and_then(|p| p.mark(memory)) } else { None };
                let note = mark.map(|mark| Note { mark, lifetime: mark.lifetime(), sure });
                tell(page);
                retire(note, (memory, page, page), way, heapfeed::written);
            }
        });
        // The page kept at the keep-enqueue before, left since and not
        // released with this batch (its mark is still that cursor).
        if let Some(KeptPage { memory, cursor, lifetime }) = held.left
            && cursor > memory
            && let Some(pool) = MARKS.pool(t, image)
            && let Some(mark) = pool.mark(memory)
            && mark.cursor.load(Ordering::Acquire) == cursor
        {
            let note = noted.then_some(Note { mark, lifetime, sure });
            tell(cursor - memory);
            retire(note, (memory, cursor - memory, pool.page), way, heapfeed::written);
        }
    }
}

/// One released page at `memory`, `page` bytes: it goes up by `write`, or
/// below its mark if it was kicked; one noted as wholly up as `way` says.
fn release_page(pool: Option<&Pool>, memory: usize, page: usize, way: Releases, write: impl FnOnce(usize, usize, Event)) {
    if memory == 0 {
        seen(OUTSIDE, 1);
        return;
    }
    let end = memory + page;
    let known = pool.and_then(|p| p.mark(memory));
    let (mark, up) = match known {
        Some(mark) => mark.release(),
        None => {
            seen(OUTSIDE, 1);
            (0, false)
        }
    };
    let top = match mark {
        0 => end,
        m if (memory..=end).contains(&m) => m,
        _ => {
            seen(STALE_MARK, 1);
            end
        }
    };
    if top <= memory {
        return;
    }
    if up && way == Releases::Left {
        did(Did::PagesLeft, 1);
        did(Did::PageBytes, (top - memory) as u64);
        return;
    }
    if up
        && way == Releases::Checked
        && let Some(mark) = known
    {
        // SAFETY: a page of the pool, committed for the run.
        let changed = unsafe { page_sum(memory, page) } != mark.sum.load(Ordering::Relaxed);
        if mark.unsure.load(Ordering::Relaxed) {
            paged(UNSURE_COMPARED, 1);
            paged(UNSURE_CHANGED, u64::from(changed));
        } else {
            did(Did::PagesCompared, 1);
        }
        if changed && !mark.unsure.load(Ordering::Relaxed) {
            did(Did::PagesChanged, 1);
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    "heap events: a retired transient page at {memory:#x} changed between its context's enqueue and its \
                     release, so its release copy is needed: CAIPI_TRANSIENT_SKIP_RETIRED is not safe (said once; counted)"
                );
            });
        }
    }
    if way != Releases::Again {
        paged(RELEASED, 1);
        paged(RELEASED_BYTES, (top - memory) as u64);
    }
    if way == Releases::Checked && known.is_some() && memory / page % SAMPLE == 0 {
        // SAFETY: a page of the pool, committed for the run.
        unsafe { sample(memory, top - memory) };
    }
    write(memory, top - memory, Event::TransientRelease);
}

/// A context's page state as it stands.
#[derive(Clone, Copy)]
struct PageState {
    /// The page record (0: no page), the page's memory and the cursor.
    record: usize,
    memory: usize,
    cursor: usize,
    /// The bytes left below the cursor.
    left: usize,
}

/// # Safety
/// `cmdbuf` is a context's page state, laid out as `t` says.
unsafe fn page_state(t: &HeapEvents, cmdbuf: usize) -> PageState {
    let tp = &t.transient;
    // SAFETY: by the contract; the record's memory read only when there is
    // a record.
    unsafe {
        let record: usize = load(cmdbuf + tp.page_at);
        PageState {
            record,
            memory: if record == 0 { 0 } else { load(record + tp.page_memory_at) },
            cursor: load(cmdbuf + tp.cursor_at),
            left: load::<u32>(cmdbuf + tp.left_at) as usize,
        }
    }
}

/// Where a cursor stands after the trim before a keep-enqueue.
fn trimmed(t: &HeapEvents, state: PageState) -> usize {
    state.cursor - (state.cursor % t.transient.trim).min(state.left)
}

/// The kept page of `cmdbuf` as it stands: from its cursor up to its mark,
/// or to its end without one, is final, and the mark moves to the cursor.
/// The state read, if the context has a page in the pool.
///
/// # Safety
/// As [`page_state`]; `t` is the table of the image at `image`.
unsafe fn kept(t: &HeapEvents, image: usize, cmdbuf: usize) -> Option<PageState> {
    // SAFETY: by the contract.
    let state = unsafe { page_state(t, cmdbuf) };
    if state.record == 0 {
        return None;
    }
    let pool = MARKS.pool(t, image)?;
    let end = state.memory + pool.page;
    if state.memory == 0 || !(state.memory..=end).contains(&state.cursor) {
        seen(OUTSIDE, 1);
        return None;
    }
    // A page outside the pool has no mark: its kicks and its release each
    // tell it whole.
    let previous = match pool.mark(state.memory) {
        Some(mark) => {
            if mark.in_use() {
                if mark.unsure.load(Ordering::Relaxed) {
                    paged(UNSURE_USED, 1);
                } else {
                    seen(UP_STILL_USED, 1);
                }
            }
            mark.cursor.swap(state.cursor, Ordering::AcqRel)
        }
        None => {
            seen(OUTSIDE, 1);
            0
        }
    };
    let top = match previous {
        0 => end,
        m if (state.cursor..=end).contains(&m) => m,
        _ => {
            seen(STALE_MARK, 1);
            end
        }
    };
    if top > state.cursor {
        heapfeed::written(state.cursor, top - state.cursor, Event::TransientKick);
    }
    Some(state)
}

/// A keep-enqueue of the graphics queue running on this thread: its
/// context's page state, that state at the outer function's entry, and the
/// count of [`SEEN`] for the cursor's fall beyond the trim.
#[derive(Clone, Copy)]
struct Keeping {
    cmdbuf: usize,
    entry: PageState,
    below_trim: usize,
}

thread_local! {
    /// The keep-enqueue this thread is in, until the nested enqueue takes
    /// it or the outer function returns.
    static KEEPING: Cell<Option<Keeping>> = const { Cell::new(None) };
}

/// The note of a keep-enqueue, cleared when the outer function returns.
struct KeepNote(Option<Keeping>);

impl KeepNote {
    fn new(keeping: Keeping) -> Self {
        KeepNote(KEEPING.replace(Some(keeping)))
    }
}

impl Drop for KeepNote {
    fn drop(&mut self) {
        KEEPING.set(self.0);
    }
}

/// The note for a keep-enqueue of `cmdbuf` at the outer function's entry.
///
/// # Safety
/// As [`page_state`].
unsafe fn keep_note(t: &HeapEvents, cmdbuf: usize, below_trim: usize) -> KeepNote {
    // SAFETY: by the contract.
    KeepNote::new(Keeping { cmdbuf, entry: unsafe { page_state(t, cmdbuf) }, below_trim })
}

/// At the nested enqueue of a keep-enqueue on this thread (after the list
/// close and the trim, before anything is posted): the kept page from the
/// cursor as it stands now, and how far the cursor fell beyond the trim
/// since the outer entry, on the same page. What the context holds, for
/// [`enqueue_pages`].
///
/// # Safety
/// As [`kept`]; the note's page state is the title's, alive while the
/// outer function runs.
unsafe fn kept_at_enqueue(t: &HeapEvents, image: usize, keeping: Keeping) -> Held {
    // SAFETY: by the contract.
    let now = unsafe { kept(t, image, keeping.cmdbuf) };
    let mut last = LAST_KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(now) = now else {
        last.remove(&keeping.cmdbuf);
        return Held::default();
    };
    // The context holds the page: this is the lifetime it keeps it in.
    let lifetime = MARKS.pool(t, image).and_then(|p| p.mark(now.memory)).map_or(0, PageMark::lifetime);
    let before = last.insert(keeping.cmdbuf, KeptPage { memory: now.memory, cursor: now.cursor, lifetime });
    drop(last);
    if now.record == keeping.entry.record {
        let expected = trimmed(t, keeping.entry);
        if now.cursor < expected {
            seen(keeping.below_trim, (expected - now.cursor) as u64);
        }
    }
    Held { kept: now.memory, left: before.filter(|b| b.memory != now.memory) }
}

/// In place of `frame_gpuqueue_enqueue_lists(batch, ...)`: a keep-enqueue
/// this thread is in reports its context's kept page; the batch's freed
/// pages are final, and the pages its context retired and still holds
/// ([`enqueue_pages`]); then the function.
extern "system" fn enqueueing_lists(batch: usize, b: usize, c: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(ENQUEUE_LISTS) };
    if !heapfeed::on() {
        return original(batch, b, c);
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the context of the keep-enqueue this call is nested in,
        // on this thread.
        let held = KEEPING.take().map_or_else(Held::default, |keeping| unsafe { kept_at_enqueue(t, *image, keeping) });
        // SAFETY: the batch the title passed, alive for this call.
        unsafe { enqueue_pages(t, *image, batch, held) };
    }
    original(batch, b, c)
}

/// In place of `frame_gpuqueue_enqueue_batch(queue, batch, ...)`: the
/// batch's freed pages are final; then the function.
extern "system" fn enqueueing_batch(queue: usize, batch: usize, c: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(ENQUEUE_BATCH) };
    if !heapfeed::on() {
        return original(queue, batch, c);
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the batch the title passed, alive for this call.
        unsafe { release_freed(t, *image, batch) };
    }
    original(queue, batch, c)
}

/// In place of `frame_gpuqueue_discard_batch_items_q(queue, batch)`: the
/// pages on the batch's freed chains go back to the free list unexecuted;
/// nothing goes up (no list reads them), and their marks are forgotten so
/// that none outlives the release. Then the function.
extern "system" fn discarding(queue: usize, batch: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { original(DISCARD_BATCH) };
    if !heapfeed::on() {
        return original(queue, batch);
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the batch the title passed, alive for this call.
        unsafe {
            walk_freed(t, *image, batch, |pool, memory, _| {
                if let Some(mark) = pool.and_then(|p| p.mark(memory)) {
                    mark.release();
                }
            })
        };
    }
    original(queue, batch)
}

/// In place of `gctx_kick_q(cmdbuf, &token, ctx)`: the kick is noted on
/// this thread for the nested `frame_gpuqueue_enqueue_lists`, which
/// reports the kept page after the close and the trim; then the function.
extern "system" fn kicking(cmdbuf: usize, token: usize, ctx: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(KICK) };
    if !heapfeed::on() {
        return original(cmdbuf, token, ctx);
    }
    // SAFETY: the context's page state the title passed, alive for this
    // call.
    let _note = TABLE.get().map(|(t, _)| unsafe { keep_note(t, cmdbuf, KICK_BELOW_TRIM) });
    original(cmdbuf, token, ctx)
}

/// Counts a context that ends its phase without an enqueue, and what its
/// page has left ([`PAGES`]): whether the last cursor of the pages that a
/// later enqueue releases can be read here.
///
/// # Safety
/// As [`page_state`]; `t` is the table of the image at `image`.
unsafe fn ended(t: &HeapEvents, image: usize, cmdbuf: usize) {
    let tp = &t.transient;
    // SAFETY: by the contract. The record is not followed: nothing is known
    // of such a context's.
    let (cursor, left) = unsafe { (load::<usize>(cmdbuf + tp.cursor_at), load::<u32>(cmdbuf + tp.left_at) as usize) };
    paged(ENDED, 1);
    if let Some(pool) = MARKS.pool(t, image)
        && left <= pool.page
        && (pool.base..=pool.base + pool.page * pool.marks.len()).contains(&cursor)
    {
        paged(ENDED_IN_PAGE, 1);
        paged(ENDED_LEFT_BYTES, left as u64);
    }
}

/// In place of `gctx_end_phase_submit(ctx)`: when the context's flag says
/// it enqueues, as [`kicking`] for its page state; then the function.
extern "system" fn phase_submitting(ctx: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(END_PHASE_SUBMIT) };
    if !heapfeed::on() {
        return original(ctx);
    }
    let _note = TABLE.get().and_then(|(t, image)| {
        let tp = &t.transient;
        // SAFETY: the context the title passed, alive for this call: its
        // flag byte and its page state.
        unsafe {
            let enqueues = load::<u8>(ctx + tp.submit_flag_at) == tp.submit_flag;
            if !enqueues && checking() {
                ended(t, *image, ctx + tp.context_cmdbuf_at);
            }
            enqueues.then(|| keep_note(t, ctx + tp.context_cmdbuf_at, END_PHASE_BELOW_TRIM))
        }
    });
    original(ctx)
}

/// In place of `cctx_kick_async_q(cmdbuf, &token, cctx)`: the kept page
/// from its cursor at entry is final (the batch may be enqueued on another
/// thread before the function returns); then the function, and if the
/// cursor fell beyond the trim meanwhile on the same page, those bytes too,
/// counted, with the mark lowered to the cursor.
extern "system" fn kicking_async(cmdbuf: usize, token: usize, cctx: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(KICK_ASYNC) };
    if !heapfeed::on() {
        return original(cmdbuf, token, cctx);
    }
    let Some((t, image)) = TABLE.get() else {
        return original(cmdbuf, token, cctx);
    };
    // SAFETY: the context's page state the title passed, alive for this
    // call and after it (its context's).
    let entry = unsafe { kept(t, *image, cmdbuf) };
    let result = original(cmdbuf, token, cctx);
    if let Some(entry) = entry {
        // SAFETY: as above.
        let now = unsafe { page_state(t, cmdbuf) };
        let expected = trimmed(t, entry);
        if now.record == entry.record && now.cursor < expected {
            heapfeed::written(now.cursor, entry.cursor - now.cursor, Event::TransientKick);
            if let Some(mark) = MARKS.pool(t, *image).and_then(|p| p.mark(entry.memory)) {
                mark.cursor.store(now.cursor, Ordering::Release);
            }
            seen(ASYNC_KICK_ALLOCATED, (expected - now.cursor) as u64);
        }
    }
    result
}

/// A material's instances as its structures hold them now.
struct Instances {
    /// S, the handles H (0: none), the blocks n and the table's slots t.
    shader: usize,
    handles: usize,
    blocks: usize,
    slots: usize,
}

/// # Safety
/// `material` is 0 or a material the title passed, alive for the call, laid
/// out as `t` says.
unsafe fn instances(t: &HeapEvents, material: usize) -> Option<Instances> {
    let m = &t.materials;
    if material == 0 {
        return None;
    }
    // SAFETY: by the contract: P at +0, S at P+0, each read only when not 0.
    unsafe {
        let p: usize = load(material);
        if p == 0 {
            return None;
        }
        let shader: usize = load(p);
        if shader == 0 {
            return None;
        }
        Some(Instances {
            shader,
            handles: load(material + m.handles_at),
            blocks: usize::from(load::<u8>(shader + m.block_count_at)),
            slots: usize::from(load::<u8>(p + m.table_slots_at)),
        })
    }
}

/// Handle `i` of the instances (its pointer at +0).
fn handle(t: &HeapEvents, of: &Instances, i: usize) -> usize {
    of.handles + t.materials.handle * i
}

/// # Safety
/// `of` was read by [`instances`] with handles; handle `i` exists.
unsafe fn stamp(t: &HeapEvents, of: &Instances, i: usize) -> u64 {
    // SAFETY: by the contract.
    unsafe { load(handle(t, of, i) + t.materials.stamp_at) }
}

/// Block `k`'s instance is final.
///
/// # Safety
/// `of` was read by [`instances`] with handles.
unsafe fn block_written(t: &HeapEvents, of: &Instances, k: usize) {
    if k >= of.blocks {
        return;
    }
    // SAFETY: by the contract: handle k of n, and the shader's sizes (u16
    // each), read only when not 0.
    unsafe {
        let sizes: usize = load(of.shader + t.materials.block_sizes_at);
        if sizes == 0 {
            return;
        }
        let size = usize::from(load::<u16>(sizes + size_of::<u16>() * k));
        let ptr: usize = load(handle(t, of, k));
        if ptr != 0 && size != 0 {
            heapfeed::written(ptr, size, Event::Material);
        }
    }
}

/// The texture-index table's instance is final.
///
/// # Safety
/// `of` was read by [`instances`] with handles.
unsafe fn table_written(t: &HeapEvents, of: &Instances) {
    if of.slots == 0 {
        return;
    }
    // SAFETY: by the contract: with slots, the handles are n + 1 and the
    // table's is H[n].
    let ptr: usize = unsafe { load(handle(t, of, of.blocks)) };
    if ptr != 0 {
        heapfeed::written(ptr, t.materials.table_slot * of.slots, Event::Material);
    }
}

/// The setters of a material's instances in flight, which can be inside
/// their function while another thread binds that material
/// (`gbuf_material_set_cb_param_q`, `gbuf_material_set_texture_index_q`,
/// `gbuf_material_rebuild_texture_indices_q`), by the material each was
/// passed, one entry per setter. A setter that replaces a stamped instance
/// stores the new handle before it fills the new instance
/// (set_texture_index: handle @0x144F66A7D, copy of the old table
/// @0x144F66A8E, the slot @0x144F66A2D; rebuild: handle @0x14249A909, the
/// table @0x14249A929; set_cb_param: handle @0x144F969E6, the block
/// @0x144F96A0A), and one that finds the instance unstamped writes it in
/// place; neither holds anything against a bind. A bind in between binds
/// and stamps the handle as it then stands, and the bytes the bind's detour
/// took are of an instance still being written. The card reads them when
/// the list that bound them executes, which can come before the setter's
/// own announcement at its return; on the console the card reads memory at
/// that moment, long after the setter is done. So a bind whose material has
/// a setter in flight ends only when that setter's announcement is queued
/// ([`setters_done`]): what was queued for the bind is then complete, the
/// setter's copy taken after the bind's and applied after it. The setters
/// take only the pool's free-list lock (`xmem_matcb_pool_free_deferred`,
/// held by it and the deferred-free tick for a few stores, never across a
/// wait) and the current thread's allocator, and their detours the feed's
/// lock (never held across a wait); none of them waits for a recording
/// thread, and none calls a bind, so a waiting bind cannot hold up what it
/// waits for. The other two writers of the pool are not among them: every
/// caller found of the instances' creation
/// (`gbuf_material_cb_instances_create_q`) and of the copy of a parameter
/// (`gbuf_material_copy_param_q`, which takes texture slot references
/// before it runs the texture-index setter, itself counted) passes a
/// material placed, cloned or made in the same call.
struct Setters {
    materials: Mutex<Vec<usize>>,
    done: Condvar,
}

static SETTERS: Setters = Setters { materials: Mutex::new(Vec::new()), done: Condvar::new() };

/// How many entries [`SETTERS`] holds: read by every bind with no lock, so
/// that binds take the lock only while some setter is in flight.
static SETTING: AtomicUsize = AtomicUsize::new(0);

/// A setter of the material's instances in flight on this thread, from
/// before its function to after its announcement.
struct Setting(usize);

impl Setting {
    /// Entered before the title's function: the count's increment is a
    /// locked instruction, so it is visible before any store or load of
    /// the function (the handle's store, the stamp's test).
    fn new(material: usize) -> Self {
        let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
        materials.push(material);
        SETTING.fetch_add(1, Ordering::SeqCst);
        Setting(material)
    }
}

impl Drop for Setting {
    /// Left after the setter's announcement is queued.
    fn drop(&mut self) {
        let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = materials.iter().position(|&m| m == self.0) {
            materials.swap_remove(i);
        }
        SETTING.fetch_sub(1, Ordering::SeqCst);
        drop(materials);
        SETTERS.done.notify_all();
    }
}

/// At the end of a bind of `material`, with a setter in flight somewhere:
/// waits until no setter of `material` is (its announcement is queued).
fn setters_done(material: usize) {
    seen(BIND_WHILE_SETTING, 1);
    let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
    if !materials.contains(&material) {
        return;
    }
    seen(BIND_WAITED, 1);
    while materials.contains(&material) {
        materials = SETTERS.done.wait(materials).unwrap_or_else(PoisonError::into_inner);
    }
}

/// The instances of the material at `material`, as its writer left them.
fn material_written(material: usize, blocks: bool, table: bool) {
    let Some((t, _)) = TABLE.get() else {
        return;
    };
    // SAFETY: the material the title passed to the writer, alive at its
    // return; the handles read only when not 0.
    unsafe {
        let Some(of) = instances(t, material).filter(|of| of.handles != 0) else {
            return;
        };
        if blocks {
            for k in 0..of.blocks {
                block_written(t, &of, k);
            }
        }
        if table {
            table_written(t, &of);
        }
    }
}

/// In place of `gbuf_material_cb_instances_create_q(material)`: the
/// function, then every block and the table.
extern "system" fn material_created(material: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(MATERIAL_CREATE) };
    if !heapfeed::on() {
        return original(material);
    }
    let result = original(material);
    material_written(material, true, true);
    result
}

/// In place of `gbuf_material_set_cb_param_q(material, param, source,
/// size)`: the function, then the parameter's block (its handle read after
/// the function, which may have replaced it); parameter 0 writes nothing.
/// A setter in flight ([`Setting`]) from before the function to after the
/// block.
extern "system" fn material_param_set(material: usize, param: usize, source: usize, size: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { original(MATERIAL_SET_PARAM) };
    if !heapfeed::on() {
        return original(material, param, source, size);
    }
    let _setting = Setting::new(material);
    let result = original(material, param, source, size);
    // A byte, in the low byte of its register.
    let param = param & 0xff;
    if param != 0
        && let Some((t, _)) = TABLE.get()
    {
        let m = &t.materials;
        // SAFETY: the material the title passed, alive at the return: its
        // shader's parameter table (read only when not 0) and the block it
        // names.
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let params: usize = load(of.shader + m.params_at);
                if params != 0 {
                    let k = load::<u16>(params + m.param_stride * (param - 1) + m.param_block_at);
                    block_written(t, &of, usize::from(k));
                }
            }
        }
    }
    result
}

/// In place of `gbuf_material_copy_param_q(material, param, source, source
/// param)`: the function, then, for a constant parameter, its block, which
/// the function wrote whole in place whatever the instance's stamp.
extern "system" fn material_param_copied(material: usize, param: usize, source: usize, source_param: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { original(MATERIAL_COPY_PARAM) };
    if !heapfeed::on() {
        return original(material, param, source, source_param);
    }
    let result = original(material, param, source, source_param);
    // A byte, in the low byte of its register.
    let param = param & 0xff;
    if param != 0
        && let Some((t, _)) = TABLE.get()
    {
        let m = &t.materials;
        // SAFETY: the material the title passed, alive at the return: its
        // shader's parameter table (read only when not 0), the parameter's
        // kind and the block it names.
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let params: usize = load(of.shader + m.params_at);
                if params != 0 {
                    let record = params + m.param_stride * (param - 1);
                    if load::<u8>(record + m.param_kind_at) == m.param_constant {
                        block_written(t, &of, usize::from(load::<u16>(record + m.param_block_at)));
                    }
                }
            }
        }
    }
    result
}

/// In place of `gbuf_material_set_texture_index_q(material, slot)`: the
/// function, then the table; its value passed back. A setter in flight
/// ([`Setting`]) from before the function to after the table.
extern "system" fn material_texture_set(material: usize, slot: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { original(MATERIAL_SET_TEXTURE) };
    if !heapfeed::on() {
        return original(material, slot);
    }
    let setting = Setting::new(material);
    let result = original(material, slot);
    material_written(material, false, true);
    drop(setting);
    result
}

/// In place of `gbuf_material_rebuild_texture_indices_q(material)`: the
/// function, then the table. A setter in flight ([`Setting`]) from before
/// the function to after the table.
extern "system" fn material_textures_rebuilt(material: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(MATERIAL_REBUILD_TEXTURES) };
    if !heapfeed::on() {
        return original(material);
    }
    let setting = Setting::new(material);
    let result = original(material);
    material_written(material, false, true);
    drop(setting);
    result
}

/// In place of `gbuf_material_bind_instances_q(material, ctx, descriptor)`:
/// each handle the descriptor names whose stamp is 0 (bound for the first
/// time since it was written; a later writer of a stamped handle replaces
/// it) is final; then the function, which reads the handles again, binds
/// and stamps them all; then, while a setter of the material is in flight,
/// the wait for its announcement ([`setters_done`]). The function's stamps
/// and the load of [`SETTING`] are kept in order by a full fence: a setter
/// that the load does not see had not entered when the stamps were stored,
/// so its stamp test finds them and it writes a new instance this bind did
/// not name; one that published a handle this bind read had entered before
/// (the title's stores and loads keep their order on x86-64, and the entry
/// is a locked instruction). Once per draw: a load per named handle when
/// there is nothing to copy, the fence, and a load of the count.
extern "system" fn material_binding(material: usize, ctx: usize, descriptor: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(MATERIAL_BIND) };
    if !heapfeed::on() || descriptor == 0 {
        return original(material, ctx, descriptor);
    }
    if let Some((t, _)) = TABLE.get() {
        let m = &t.materials;
        // SAFETY: the material and the descriptor the title passed, alive
        // for this call: the descriptor's bytes as the table lays them out,
        // the handles it names (which the function stamps).
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let root: u8 = load(descriptor + m.bind_root_at);
                let view: u8 = load(descriptor + m.bind_view_at);
                if (root != m.no_root_constant || view != 0) && of.slots != 0 {
                    #[cfg(feature = "diagnostics")]
                    table_looked(caipi_hle::tableslots::BIND, material, &of);
                    if stamp(t, &of, of.blocks) == 0 {
                        table_written(t, &of);
                    }
                }
                let textures = usize::from(load::<u8>(descriptor + m.bind_textures_at));
                let blocks_at = descriptor + m.bind_textures_at + 1 + textures;
                let named = usize::from(load::<u8>(blocks_at));
                for j in 0..named {
                    let k = usize::from(load::<u8>(blocks_at + 1 + j));
                    if k < of.blocks && stamp(t, &of, k) == 0 {
                        block_written(t, &of, k);
                    }
                }
            }
        }
    }
    let result = original(material, ctx, descriptor);
    fence(Ordering::SeqCst);
    if SETTING.load(Ordering::Relaxed) != 0 {
        setters_done(material);
    }
    result
}

/// Diagnostics: the title names the texture-index table of `material` for
/// the card at `place`; its slots as they stand are counted by what each
/// names (`caipi_gpu` `tableslots`).
///
/// # Safety
/// `of` was read by [`instances`] of `material` with handles.
#[cfg(feature = "diagnostics")]
unsafe fn table_looked(place: usize, material: usize, of: &Instances) {
    let Some((t, image)) = TABLE.get() else {
        return;
    };
    if of.slots == 0 {
        return;
    }
    // SAFETY: by the contract: with slots the table's handle is H[n], and
    // its instance holds that many slots; the title's global.
    unsafe {
        let ptr: usize = load(handle(t, of, of.blocks));
        if ptr == 0 {
            return;
        }
        let base: u64 = global(image + t.materials.view_index_base);
        let mut slots = [0u32; 256];
        for (i, slot) in slots[..of.slots].iter_mut().enumerate() {
            *slot = load(ptr + t.materials.table_slot * i);
        }
        caipi_hle::tableslots::table(place, material, ptr, base, &slots[..of.slots]);
    }
}

/// Diagnostics, in place of the hit records' builder `sub_144EE0570`: the
/// function, then the material's table when the record names it.
#[cfg(feature = "diagnostics")]
extern "system" fn hit_record_built(geometry: usize, record: usize, a3: usize, a4: usize, a5: usize, a6: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize, usize, usize, usize) -> u64 = unsafe { original(HIT_RECORD) };
    let result = original(geometry, record, a3, a4, a5, a6);
    if let Some((t, _)) = TABLE.get()
        && geometry != 0
        && record != 0
    {
        // SAFETY: the geometry and the record the title passed, alive for
        // this call; the material at the geometry's +0, as the function
        // read it.
        unsafe {
            if load::<u32>(record + t.hit_table_at) != 0 {
                let material: usize = load(geometry);
                if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                    table_looked(caipi_hle::tableslots::HIT, material, &of);
                }
            }
        }
    }
    result
}

/// In place of `gpupool_record48_rebuild_q(set)`: whether it writes a
/// record is read at entry; then the function, and the record it wrote, by
/// the index it returns (passed back).
extern "system" fn record_rebuilt(set: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(RECORD_REBUILD) };
    if !heapfeed::on() {
        return original(set);
    }
    let Some((t, image)) = TABLE.get() else {
        return original(set);
    };
    let r = &t.record_pool;
    // SAFETY: the set the title passed, alive for this call.
    let writes = set != 0 && unsafe { load::<i64>(set + r.rebuild_at) } < 0;
    let result = original(set);
    if writes {
        // SAFETY: the title's global, the pool's descriptor (read only when
        // not 0): its records' base and stride.
        unsafe {
            let pool: usize = global(image + r.pool);
            if pool != 0 {
                let records: usize = load(pool + r.records_at);
                let stride = load::<u32>(pool + r.stride_at) as usize;
                let index = (result & r.index_mask) as usize;
                if records != 0 {
                    heapfeed::written(records + index * stride, r.record, Event::RecordPool);
                }
            }
        }
    }
    result
}

/// In place of `drawpacket_build(item, model, a, b, e)` (the fifth on the
/// stack, passed on there): the function, then the item's 92-byte draw
/// record, which it writes on every path after its write-backs.
extern "system" fn drawpacket_built(item: usize, model: usize, a: u64, b: u64, e: u64) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, u64, u64, u64) -> u64 = unsafe { original(DRAWPACKET_BUILD) };
    if !heapfeed::on() {
        return original(item, model, a, b, e);
    }
    let result = original(item, model, a, b, e);
    if item != 0
        && let Some((t, _)) = TABLE.get()
    {
        // SAFETY: the item the title passed; its caller uses it after the
        // call, so it is alive at the return.
        let record: usize = unsafe { load(item + t.draw_record_at) };
        if record != 0 {
            heapfeed::written(record, t.draw_record, Event::WriteBack);
        }
    }
    result
}

/// The drawpacket item of `entity` for `view` with sub-item 0, as the
/// title's `pass_entity_view_item_find(entity, view, 0)` finds it; 0 if it
/// has none.
///
/// # Safety
/// `entity` is an entity the title's list for the view names, alive while
/// the view's finish job runs, laid out as `t` says.
unsafe fn view_item(t: &HeapEvents, entity: usize, view: u32) -> usize {
    let v = &t.view_items;
    // SAFETY: by the contract: the entity's count of items and their
    // addresses, each item's key read only when the address is not 0.
    unsafe {
        let count = (load::<u32>(entity + v.item_count_at) as usize).min(v.items_most);
        for i in 0..count {
            let item: usize = load(entity + v.items_at + size_of::<u64>() * i);
            if item == 0 {
                continue;
            }
            let key: u32 = load(item + v.item_key_at);
            if key >> v.view_shift == view && (key >> v.sub_shift) & v.sub_mask == 0 {
                return item;
            }
        }
    }
    0
}

/// The key of `object` in the frame's instance map as the finish job forms
/// it, with the pool index `pool` (the object's own, or another for the
/// test below); `None` when the pool has no descriptor (the job would fault
/// there, it does not turn).
///
/// # Safety
/// `object` is 0 or an object the view's list names, laid out as `v` says,
/// in an image at `image`.
unsafe fn instance_key(v: &ViewItems, image: usize, object: usize, pool: usize) -> Option<u32> {
    if object == 0 {
        return Some(0x1FFFF);
    }
    // SAFETY: by the contract: the pools' table is the title's, each
    // descriptor's fields read only when it is not 0.
    unsafe {
        let descriptor: usize = global(image + v.pools + size_of::<u64>() * (pool & 0x1F));
        if descriptor == 0 {
            return None;
        }
        let base: usize = load(descriptor);
        let stride = load::<u32>(descriptor + v.pool_stride_at) as usize;
        let generations: usize = load(descriptor + v.pool_generations_at);
        if stride == 0 || generations == 0 || object < base {
            return None;
        }
        let index = ((object - base) / stride) as u32 & 0x1FFFF;
        let generation: u32 = load(generations + size_of::<u32>() * index as usize);
        Some(index | (pool as u32 & 0x1F) << 17 | (generation << 5) & 0xFFC0_0000)
    }
}

/// Whether the frame's instance map holds `key`, probed as its inserter
/// probes it (a group with an empty control byte ends the search).
///
/// # Safety
/// The map's globals are the title's, as `v` says, in an image at `image`.
unsafe fn map_holds(v: &ViewItems, image: usize, key: u32) -> bool {
    // SAFETY: by the contract: the map's count and groups, each group read
    // only inside the count.
    unsafe {
        let groups_n = global::<u32>(image + v.map);
        let groups: usize = global(image + v.map + size_of::<u64>());
        if groups_n == 0 || groups == 0 || !groups_n.is_power_of_two() {
            return false;
        }
        let mut h = key ^ key >> 16;
        h = h.wrapping_mul(0x85EB_CA6B);
        h ^= h >> 13;
        h = h.wrapping_mul(0xC2B2_AE35);
        h ^= h >> 16;
        let tag = (h & 0x7F) as u8;
        let mut group = (h >> 7) & (groups_n - 1);
        for _ in 0..groups_n {
            let at = groups + v.map_group * group as usize;
            let mut empty = false;
            for i in 0..16 {
                let control: u8 = load(at + i);
                if control == tag && load::<u32>(at + 16 + 8 * i) == key {
                    return true;
                }
                empty |= control == 0x80;
            }
            if empty {
                return false;
            }
            group = (group + 1) & (groups_n - 1);
        }
        false
    }
}

/// How often the finish job was spared an object its map does not hold.
static UNHELD: AtomicU64 = AtomicU64::new(0);

/// Calls the finish job `original` for `vis`, but first asks the frame's
/// instance map for every object of the view's list as the job will: the
/// job's own probe has no end, so one object the map does not hold keeps it
/// turning and the frame never begins (the stall reporter's "no frame
/// begun", then the title's watchdog). Such entries are left out of the
/// list the job reads (a list of our own, the title's put back at the
/// return), so their objects are not drawn in this view this frame, and
/// each case is told with what the map and the object say. Costs a hash
/// probe per entry; the list is untouched when every object is held.
///
/// # Safety
/// `vis` is the view the title passed to its finish job, at the job's entry.
unsafe fn without_unheld(vis: usize, original: extern "system" fn(usize) -> u64) -> u64 {
    let Some(&(ref t, image)) = TABLE.get() else {
        return original(vis);
    };
    let v = &t.view_items;
    if vis == 0 || v.map == 0 {
        return original(vis);
    }
    // SAFETY: the view the title passed and its list, which only its job
    // reads while it runs; each entry, object and entity as the job reads
    // them; the list's globals written back before the return.
    unsafe {
        let view = load::<i32>(vis + v.view_at);
        if view < 0 {
            return original(vis);
        }
        let list = image + v.lists + v.list_stride * view as usize;
        let count = global::<u32>(list + v.count_at) as usize;
        let entries: usize = global(list + v.entries_at);
        if entries == 0 || count == 0 || count > WALK_GUARD {
            return original(vis);
        }
        let unheld = |i: usize| -> Option<(usize, u32, usize)> {
            let entry = entries + v.entry * i;
            let entity: usize = load(entry + v.entry_entity_at);
            if entity != 0 && load::<u8>(entity + v.skip_at) & v.skip_bit != 0 {
                return None;
            }
            let object: usize = load(entry + v.entry_object_at);
            let pool = if object == 0 { 0 } else { load::<u8>(object + v.pool_at) as usize };
            let key = instance_key(v, image, object, pool)?;
            (!map_holds(v, image, key)).then_some((object, key, pool))
        };
        let Some(first) = (0..count).find(|&i| unheld(i).is_some()) else {
            return original(vis);
        };
        // Eight-byte words, as aligned as the title's entries.
        let words = v.entry / size_of::<u64>();
        let mut kept: Vec<u64> = Vec::with_capacity(count * words);
        let mut left = 0;
        for i in 0..count {
            let entry = entries + v.entry * i;
            if i >= first
                && let Some((object, key, pool)) = unheld(i)
            {
                left += 1;
                let n = UNHELD.fetch_add(1, Ordering::Relaxed);
                if n < 32 || n.is_power_of_two() {
                    let entity: usize = load(entry + v.entry_entity_at);
                    // The test of the bulk inserter, which takes the pool's
                    // index from a 4-bit field: does the map hold the object
                    // under the index's low four bits?
                    let low = instance_key(v, image, object, pool & 0xF).is_some_and(|k| map_holds(v, image, k));
                    tracing::warn!(
                        "view finish: the frame's instance map does not hold the object of entry {i} of view \
                         {view}'s {count} (object {object:#x}, pool {pool}, key {key:#010x}, entity \
                         {entity:#x}, has an item: {}); held under pool {}: {low}; map {} groups, {} entries; \
                         left out so the finish job does not turn for ever (case {})",
                        view_item(t, entity, view as u32) != 0,
                        pool & 0xF,
                        global::<u32>(image + v.map),
                        global::<u32>(image + v.map + 4),
                        n + 1,
                    );
                }
                continue;
            }
            kept.extend_from_slice(std::slice::from_raw_parts(entry as *const u64, words));
        }
        let entries_at = (list + v.entries_at) as *mut usize;
        let count_at = (list + v.count_at) as *mut u32;
        entries_at.write_volatile(kept.as_ptr() as usize);
        count_at.write_volatile((count - left) as u32);
        let result = original(vis);
        entries_at.write_volatile(entries);
        count_at.write_volatile(count as u32);
        result
    }
}

/// In place of `frameheap_view_finish_fill_items(vis)`: the function, then
/// the per-LOD instance lists of the items it filled, final now: the items
/// of the view's CPU-path entities, each list whole (as many entries as the
/// item's draw record says; the function fills a part).
extern "system" fn view_finished(vis: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(VIEW_FINISH) };
    // SAFETY: the view the title passed, at the entry of its finish job.
    let result = unsafe { without_unheld(vis, original) };
    if !heapfeed::on() {
        return result;
    }
    let Some((t, image)) = TABLE.get() else {
        return result;
    };
    if vis == 0 {
        return result;
    }
    let v = &t.view_items;
    // SAFETY: the view the title passed, alive at the return (its finish
    // job goes on with it); the view's list of CPU-path instances, which the
    // function has just walked and no other thread changes while the view's
    // job runs; each entity and item as the function read them.
    unsafe {
        let view = load::<i32>(vis + v.view_at);
        if view < 0 {
            return result;
        }
        let list = image + v.lists + v.list_stride * view as usize;
        let count = global::<u32>(list + v.count_at) as usize;
        let entries: usize = global(list + v.entries_at);
        if entries == 0 {
            return result;
        }
        // Consecutive entries of one entity are the rule: its item is told
        // once.
        let (mut last, mut told) = (0, 0);
        for i in 0..count.min(WALK_GUARD) {
            let entity: usize = load(entries + v.entry * i + v.entry_entity_at);
            if entity == 0 || entity == last || load::<u8>(entity + v.skip_at) & v.skip_bit != 0 {
                continue;
            }
            last = entity;
            let item = view_item(t, entity, view as u32);
            if item == 0 || item == told {
                continue;
            }
            told = item;
            let record: usize = load(item + t.draw_record_at);
            if record == 0 {
                continue;
            }
            let bytes = load::<u32>(record + v.record_count_at) as usize * v.list_entry;
            for lod in 0..v.lods {
                let lod_list: usize = load(item + v.lod_lists_at + size_of::<u64>() * lod);
                if lod_list != 0 && bytes != 0 {
                    heapfeed::written(lod_list, bytes, Event::InstanceLists);
                }
            }
        }
        if count > WALK_GUARD {
            seen(WALK_STOPPED, 1);
        }
    }
    result
}

/// Detours the title's statements that a range of its graphics heap is
/// written, in the image at `base`, if it is a build we have them for, and
/// tells the feed when all are in (`caipi_gpu::heapfeed::hooked`):
/// without all of them the heap is not fed (its buffers have host copies
/// of their own). Call before the title runs.
pub fn heap_events(blake3_hex: &str, base: usize) {
    let Some(events) = caipi_game::hooks::hooks(blake3_hex).and_then(|h| h.heap_events) else {
        tracing::warn!("hook: none for this build (heap events); the graphics heap is not fed");
        return;
    };
    let _ = TABLE.set((events, base));
    let e = &events;
    // The enqueues and the discard first, which take what the kicks note
    // and mark; the flip before the write-back, whose marks it takes. Until
    // the feed is told the hooks are in, each placed hook only calls the
    // function.
    let detours: [(&str, &Function, usize, usize); 17] = [
        ("frame_gpuqueue_enqueue_lists", &e.enqueue_lists, enqueueing_lists as *const () as usize, ENQUEUE_LISTS),
        ("frame_gpuqueue_enqueue_batch", &e.enqueue_batch, enqueueing_batch as *const () as usize, ENQUEUE_BATCH),
        (
            "frame_gpuqueue_discard_batch_items_q",
            &e.discard_batch,
            discarding as *const () as usize,
            DISCARD_BATCH,
        ),
        ("gctx_kick_q", &e.kick, kicking as *const () as usize, KICK),
        ("gctx_end_phase_submit", &e.end_phase_submit, phase_submitting as *const () as usize, END_PHASE_SUBMIT),
        ("cctx_kick_async_q", &e.kick_async, kicking_async as *const () as usize, KICK_ASYNC),
        ("frameheap_flip", &e.flip, flipping as *const () as usize, FLIP),
        ("xmem_cache_writeback_range", &e.writeback, written_back as *const () as usize, WRITEBACK),
        ("gbuf_material_cb_instances_create_q", &e.material_create, material_created as *const () as usize, MATERIAL_CREATE),
        ("gbuf_material_set_cb_param_q", &e.material_set_param, material_param_set as *const () as usize, MATERIAL_SET_PARAM),
        (
            "gbuf_material_copy_param_q",
            &e.material_copy_param,
            material_param_copied as *const () as usize,
            MATERIAL_COPY_PARAM,
        ),
        (
            "gbuf_material_set_texture_index_q",
            &e.material_set_texture,
            material_texture_set as *const () as usize,
            MATERIAL_SET_TEXTURE,
        ),
        (
            "gbuf_material_rebuild_texture_indices_q",
            &e.material_rebuild_textures,
            material_textures_rebuilt as *const () as usize,
            MATERIAL_REBUILD_TEXTURES,
        ),
        ("gbuf_material_bind_instances_q", &e.material_bind, material_binding as *const () as usize, MATERIAL_BIND),
        ("gpupool_record48_rebuild_q", &e.record_rebuild, record_rebuilt as *const () as usize, RECORD_REBUILD),
        ("drawpacket_build", &e.drawpacket_build, drawpacket_built as *const () as usize, DRAWPACKET_BUILD),
        ("frameheap_view_finish_fill_items", &e.view_finish, view_finished as *const () as usize, VIEW_FINISH),
    ];
    for (name, f, hook, row) in detours {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { caipi_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &ORIGINALS[row]) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (heap events)", f.rva),
            Err(e) => {
                tracing::warn!(
                    "hook: {name} at title+{:#x} not placed: {e}; the hooks after it are not placed and the \
                     graphics heap is not fed (heap events)",
                    f.rva
                );
                return;
            }
        }
    }
    // Diagnostics: the hit records' builder, for the slots their material
    // tables name (`caipi_gpu` `tableslots`). Nothing rests on it.
    #[cfg(feature = "diagnostics")]
    {
        let f = &e.hit_record;
        // SAFETY: as above.
        match unsafe {
            caipi_loader::detour(base + f.rva, f.entry, f.rip_relative, hit_record_built as *const () as usize, &ORIGINALS[HIT_RECORD])
        } {
            Ok(()) => tracing::debug!("hook: the hit records' builder at title+{:#x} (material tables' slots)", f.rva),
            Err(e) => tracing::debug!("hook: the hit records' builder at title+{:#x} not placed: {e}", f.rva),
        }
    }
    heapfeed::hooked();
    tracing::debug!("hook: heap events: all 17 hooks in; the title's statements that a range of the graphics heap is written are heard");
}

/// With the native renderer (`crate::native`), which has the graphics heap in
/// memory the card reads itself: nothing is fed, and of the hooks above only
/// two are placed, for what else they do. The flip tells Reflex that a frame
/// is built (`flipping`), and a view's finish leaves out what would keep it
/// looking for ever (`without_unheld`). The others stand where the renderer's
/// own do.
pub fn without_the_feed(blake3_hex: &str, base: usize) {
    let Some(events) = caipi_game::hooks::hooks(blake3_hex).and_then(|h| h.heap_events) else {
        tracing::warn!("hook: none for this build (heap events)");
        return;
    };
    let _ = TABLE.set((events, base));
    let hooks = [
        ("frameheap_flip", &events.flip, flipping as *const () as usize, FLIP),
        ("frameheap_view_finish_fill_items", &events.view_finish, view_finished as *const () as usize, VIEW_FINISH),
    ];
    for (name, f, hook, row) in hooks {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { caipi_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &ORIGINALS[row]) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (native renderer)", f.rva),
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: usize = 256;

    /// A pool of four pages of real memory (the check reads it).
    fn pool() -> (Vec<u64>, Pool) {
        let bytes = vec![0u64; 4 * PAGE / 8];
        let marks = (0..4).map(|_| PageMark::default()).collect();
        let pool = Pool { base: bytes.as_ptr() as usize, page: PAGE, marks };
        (bytes, pool)
    }

    /// What a release of the page at `memory` sends.
    fn released(pool: &Pool, memory: usize, way: Releases) -> Vec<(usize, usize, Event)> {
        let mut sent = Vec::new();
        release_page(Some(pool), memory, PAGE, way, |at, len, event| sent.push((at, len, event)));
        sent
    }

    /// The note of a page retired now, at an enqueue whose kept page is
    /// known.
    fn sure(mark: &PageMark) -> Option<Note<'_>> {
        Some(Note { mark, lifetime: mark.lifetime(), sure: true })
    }

    /// The generation rule: a note holds in the lifetime it was made for
    /// and in no other, though the page is at the same cursor again.
    #[test]
    fn a_note_that_a_page_is_up_ends_with_the_pages_lifetime() {
        let mark = PageMark::default();
        let first = mark.lifetime();
        assert!(mark.all_up(first));
        assert_eq!(mark.release(), (0, true));
        // The next lifetime begins without it, and the old one's comes late.
        assert_eq!(mark.lifetime(), first + 1);
        assert!(!mark.all_up(first));
        assert_eq!(mark.release(), (0, false));

        // Kept at a cursor, released, taken again and kept at the same one:
        // the cursor cannot tell the two lifetimes apart, the number does.
        mark.cursor.store(0x40, Ordering::Relaxed);
        let kept = mark.lifetime();
        mark.release();
        mark.cursor.store(0x40, Ordering::Relaxed);
        assert!(!mark.all_up(kept));
        assert_eq!(mark.release(), (0x40, false));

        // A context that still takes memory from the page takes it away.
        assert!(mark.all_up(mark.lifetime()));
        assert!(mark.in_use());
        assert!(!mark.in_use());
        assert_eq!(mark.release(), (0, false));
    }

    #[test]
    fn a_retired_page_goes_up_once_and_its_next_lifetime_again() {
        let (_bytes, pool) = pool();
        let memory = pool.base + PAGE;
        let mark = pool.mark(memory).unwrap();
        let whole = |event| vec![(memory, PAGE, event)];
        let mut sent = Vec::new();
        retire(sure(mark), (memory, PAGE, PAGE), Releases::Left, |at, len, event| sent.push((at, len, event)));
        assert_eq!(sent, whole(Event::TransientRetired));
        assert!(released(&pool, memory, Releases::Left).is_empty());
        // Taken again and released with no enqueue between: all of it.
        assert_eq!(released(&pool, memory, Releases::Left), whole(Event::TransientRelease));
        // Noted while the way was on, released with it off (the pack's
        // turns), and checked: up again. Neither leaves the note behind.
        for way in [Releases::Again, Releases::Checked] {
            retire(sure(mark), (memory, PAGE, PAGE), way, |_, _, _| {});
            assert_eq!(released(&pool, memory, way), whole(Event::TransientRelease));
            assert_eq!(released(&pool, memory, Releases::Left), whole(Event::TransientRelease));
        }
        // Retired where a release may not leave it out: up again.
        retire(None, (memory, PAGE, PAGE), Releases::Left, |_, _, _| {});
        assert_eq!(released(&pool, memory, Releases::Left), whole(Event::TransientRelease));
    }

    /// A page kept at a kick and left since: below its cursor goes up at
    /// the next enqueue, what is above went up at the kick.
    #[test]
    fn a_page_left_after_a_kick_goes_up_below_its_cursor_once() {
        let (_bytes, pool) = pool();
        let memory = pool.base;
        let cursor = memory + 0x40;
        let mark = pool.mark(memory).unwrap();
        for (way, again) in [(Releases::Left, false), (Releases::Again, true)] {
            mark.cursor.store(cursor, Ordering::Relaxed);
            let mut sent = Vec::new();
            retire(sure(mark), (memory, 0x40, PAGE), way, |at, len, event| sent.push((at, len, event)));
            assert_eq!(sent, [(memory, 0x40, Event::TransientRetired)]);
            let sent = released(&pool, memory, way);
            assert_eq!(sent, if again { vec![(memory, 0x40, Event::TransientRelease)] } else { vec![] });
        }
    }

    /// Released by another thread while its bytes go up: the note would be
    /// the next lifetime's, and is not made.
    #[test]
    fn a_page_released_while_it_goes_up_is_not_noted() {
        let (_bytes, pool) = pool();
        let memory = pool.base + 2 * PAGE;
        let mark = pool.mark(memory).unwrap();
        retire(sure(mark), (memory, PAGE, PAGE), Releases::Left, |_, _, _| {
            mark.release();
        });
        assert_eq!(released(&pool, memory, Releases::Left), [(memory, PAGE, Event::TransientRelease)]);
    }

    /// A page noted only to be checked goes up at its release, is told
    /// apart from the sure ones, and the next sure note is sure again.
    #[test]
    fn a_page_noted_without_the_kept_page_is_only_checked() {
        let (_bytes, pool) = pool();
        let memory = pool.base + 3 * PAGE;
        let mark = pool.mark(memory).unwrap();
        for is_sure in [false, true] {
            let note = Note { mark, lifetime: mark.lifetime(), sure: is_sure };
            retire(Some(note), (memory, PAGE, PAGE), Releases::Checked, |_, _, _| {});
            assert_eq!(mark.unsure.load(Ordering::Relaxed), !is_sure);
            assert_eq!(released(&pool, memory, Releases::Checked), [(memory, PAGE, Event::TransientRelease)]);
        }
    }

    #[test]
    fn the_untouched_bottom_of_a_page_ends_at_its_first_changed_block() {
        let mut last = Vec::new();
        assert_eq!(same_from_the_bottom(&mut last, &[1, 2, 3, 4]), None);
        assert_eq!(same_from_the_bottom(&mut last, &[1, 2, 9, 4]), Some(2));
        // Kicked: only the bytes below the mark are sent and held against.
        assert_eq!(same_from_the_bottom(&mut last, &[1, 2]), Some(2));
        assert_eq!(last, [1, 2, 9, 4]);
        assert_eq!(same_from_the_bottom(&mut last, &[1, 2, 9, 4]), Some(4));
        assert_eq!(same_from_the_bottom(&mut last, &[7, 2, 9, 4]), Some(0));
    }

    #[test]
    fn a_page_changed_after_it_went_up_has_another_sum() {
        let mut bytes = vec![7u64; PAGE / 8];
        // SAFETY (both): the test's memory, `PAGE` bytes.
        let before = unsafe { page_sum(bytes.as_ptr() as usize, PAGE) };
        assert_eq!(before, unsafe { page_sum(bytes.as_ptr() as usize, PAGE) });
        bytes[PAGE / 8 - 1] = 8;
        assert_ne!(before, unsafe { page_sum(bytes.as_ptr() as usize, PAGE) });
    }

    #[test]
    fn the_write_back_left_out_returns_the_ranges_last_byte() {
        assert_eq!(writeback_result(0x1000, 0x40), 0x103F);
        assert_eq!(writeback_result(0x1000, 0), 0xFFF);
        assert_eq!(writeback_result(0, 0), u64::MAX);
    }

    /// Buffers and sizes, two of them null or empty.
    const INPUTS: [(usize, usize); 5] = [(0x1000, 0x100), (0, 0x200), (0x2000, 0), (0x3000, 0x80), (0x4000, 0x40)];

    #[test]
    fn card_ranges_leave_out_null_buffers_and_keep_their_room() {
        CARD_RANGES.with(|scratch| {
            let mut cards = scratch.borrow_mut();
            for _ in 0..2 {
                cards.clear();
                for (buffer, size) in INPUTS {
                    push_card_range(&mut cards, buffer, size);
                }
                assert_eq!(cards.as_slice(), &[(0x1000, 0x1100), (0x3000, 0x3080), (0x4000, 0x4040)]);
            }
            let room = cards.capacity();
            for _ in 0..10_000 {
                cards.clear();
                for (buffer, size) in INPUTS {
                    push_card_range(&mut cards, buffer, size);
                }
            }
            assert_eq!(cards.capacity(), room, "flips do not grow the kept list");
        });
    }
}
