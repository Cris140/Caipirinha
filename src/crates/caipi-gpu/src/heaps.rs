//! Host buffers cut from heaps of ours, for the buffers a frame makes and
//! lets go.
//!
//! A committed buffer is an allocation of the graphics kernel's on
//! Microsoft's runtime (`crate::made`): made and freed every frame by the
//! hundred, they keep the card at paging work. A placed buffer is a piece of
//! a heap that stays: making one maps nothing, and letting it go gives its
//! piece back for the next. vkd3d-proton cuts its buffers so by itself.
//!
//! A piece is whole multiples of 64 KiB, the alignment D3D12 places a
//! buffer on; it is given back when the host destroys the buffer, by a
//! private-data object of the buffer's that the host releases then (as
//! `crate::host`'s `Gone`). The layer lets a buffer go only once the
//! submissions that name it have finished (`crate::host::retire`, a list's
//! reset), so a piece is never taken again while the card may use it.
//!
//! What a piece holds when it is taken again is what the buffer before it
//! held: a committed buffer starts zeroed, a placed one does not. So only
//! buffers whose taker writes every byte it reads later are cut here: upload
//! memory the CPU fills, read-back buffers a copy fills, ray tracing's
//! structures, scratch, decoded inputs, instance arrays and compacted sizes
//! (zeroed by their maker), and a list's indirect arguments. Host copies of
//! title memory, which are read where nothing was written, stay committed
//! (the fed graphics heap's is placed over a heap of its own, new and
//! zeroed: `Host::uav_buffer_in_heap`). Upload memory in the card's memory
//! the CPU maps (`Kind::CardMapped`, the pieces' under
//! `CAIPI_PIECES_GPU_UPLOAD`) is cut as the PC's is.
//!
//! A piece may also be taken with no buffer in it ([`Tiles`]): the memory
//! that tiles of a reserved buffer are mapped to, ray tracing's structure
//! memory and positions' pool (`crate::sparse`), whose takers write every
//! byte before it is read too.
//!
//! **Heaps go back.** A piece is taken from the fullest heap that has room
//! for it, so that pieces gather in few heaps and the others empty. A heap
//! with every piece free is released, but for one spare of each kind kept
//! empty for the next buffers: made and let go every frame, they would
//! otherwise make and release a heap at the boundary, also while the card's
//! use is past the layer's target, where it stays on a small card. So
//! memory the reserved buffers give back is the card's again, but for one
//! heap. The 4 MiB chunks of streamed geometry's reserved buffers take their memory from heaps
//! of 4 MiB of their own ([`Kind::CardGeometry`], `CAIPI_GEOMETRY_TILE_HEAPS`), which keep up
//! to [`GEOMETRY_SPARES`] empty spares by the card's
//! pressure: one surviving chunk no longer keeps a 128 MiB heap on the card.
//! A heap's number stays its own while it lives (pieces name it); a released
//! one's number is taken by the next heap made. Releasing is safe once every
//! piece is free: a buffer's piece is given back when the host destroys the
//! buffer, and a [`Tiles`] only once no tile is mapped to it and no
//! submission may use it.
//!
//! `CAIPI_UPLOAD_HEAPS_MIN=<n>` (unset or 0: as above): at the first upload
//! piece, upload heaps are made until there are `n`, and none is released
//! while there are `n` or fewer. In the opening's scenes two upload heaps
//! were made at once and released five seconds later, each time with the
//! title held up most of a second (9/12). Every heap made or released is
//! said in the log with how long the driver took (the first 256, then debug).
//!
//! **Buffer objects' copies** ([`Kind::CardCopies`], `CAIPI_COPY_HEAPS`): made and let go by the
//! hundred while the title streams, each a committed buffer's trip through the kernel on the
//! translator every other one waits for (0.8 ms each). Their maker zeroes them
//! (`crate::shadow`). A shader that picks its buffers from the view heap by index is not
//! known to hold them, and a committed buffer's destruction waited for the card by itself, so
//! their pieces rest before they are taken again ([`RESTING`]): the heap stays, and with it the
//! bytes, until every submission running when the buffer went has finished, and
//! [`REST_SUBMISSIONS`] more, and [`REST_MS`] have passed.
//!
//! **The lock.** `POOLS` protects the table of heaps and their free pieces.
//! The driver call that makes a heap is made with no lock held; the heap is
//! installed under the lock afterwards, its number looked for again there
//! ([`take`]). A heap is released after the lock is let go ([`put_back`]).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// A heap's size, and the largest buffer cut from one (larger ones are
/// committed, as before).
const HEAP: u64 = 128 << 20;
const MOST: u64 = 32 << 20;
/// What a buffer is placed on (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;

/// A heap's size for [`Kind::CardGeometry`]: one chunk of streamed geometry's reserved buffers
/// (`crate::pieces`' chunk) a heap, so that a chunk that stays mapped holds 4 MiB of the card
/// and not a 128 MiB heap of [`Kind::Card`] (on an RTX 3060 8 GB, the
/// card heaps' most 1,600 -> 384 MiB, 200 MiB given back, `CreateHeap` while driving 53-85 ->
/// 5-6 ms, hitches a minute -26%).
const GEOMETRY_TILE_HEAP: u64 = 4 << 20;

/// The empty [`Kind::CardGeometry`] heaps kept as spares when one empties: with the card's use
/// under the target, at or over it, and over the budget. At least one each.
const GEOMETRY_SPARES: [usize; 3] = [8, 4, 2];
/// A heap's size for [`Kind::CardCopies`], the largest buffer cut from one, and the empty ones
/// kept.
const COPY_HEAP: u64 = 32 << 20;
const COPY_MOST: u64 = 4 << 20;
const COPY_SPARES: usize = 2;

/// How long a piece of [`Kind::CardCopies`] rests once its buffer is gone: submissions finished
/// past the last one started then, and time.
const REST_SUBMISSIONS: u64 = 64;
const REST_MS: u64 = 500;

const _: () = assert!(GEOMETRY_SPARES[0] >= 1 && GEOMETRY_SPARES[1] >= 1 && GEOMETRY_SPARES[2] >= 1);

/// Where a buffer's memory is and how it is reached.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// Upload memory, mapped for writing.
    Upload = 1,
    /// Read-back memory.
    ReadBack = 2,
    /// System memory the CPU maps (write-back) and shaders read and write
    /// (`Host::shared_buffer`'s).
    Shared = 3,
    /// The card's memory the CPU maps (`D3D12_HEAP_TYPE_GPU_UPLOAD`,
    /// Resizable BAR), write-combined: upload memory the CPU writes and
    /// never reads (`Host::card_mapped_upload_buffer`'s). Asked only where
    /// the host has such heaps.
    CardMapped = 4,
    /// The card's memory for the [`Tiles`] of streamed geometry's 4 MiB chunks, in heaps of
    /// [`GEOMETRY_TILE_HEAP`] (`CAIPI_GEOMETRY_TILE_HEAPS`). Chosen by [`tiles`] only; callers
    /// ask for [`Kind::Card`].
    CardGeometry = 5,
    /// The card's memory the CPU maps, as [`Kind::CardMapped`], for the copies of buffer objects
    /// and taken buffers (`crate::shadow`'s `upload_mapped_for`), which shaders may write; their
    /// pieces rest before they are taken again (module comment).
    CardCopies = 6,
}

/// How many [`Kind`]s there are.
const KINDS: usize = 7;

/// The bytes of one heap of `kind`. On a small card (`crate::smallcard`, `CAIPI_SMALL_CARD_HEAPS`)
/// the card's heaps are 64 MiB, 32 MiB on a card under 7 GiB:
/// the last buffer of a heap holds less of the card, and the spare kept empty is smaller.
fn heap_size(kind: Kind) -> u64 {
    match kind {
        Kind::CardGeometry => GEOMETRY_TILE_HEAP,
        Kind::CardCopies => COPY_HEAP,
        Kind::Card => card_heap(small_heaps()),
        _ => HEAP,
    }
}

/// The card's heap by its class where small heaps are on.
fn card_heap(small: Option<crate::smallcard::Class>) -> u64 {
    match small {
        Some(crate::smallcard::Class::Tiny) => 32 << 20,
        Some(crate::smallcard::Class::Small) => 64 << 20,
        None => HEAP,
    }
}

/// The card's class where `CAIPI_SMALL_CARD_HEAPS` is on (`crate::smallcard::item_on`), asked
/// once the class is known; on a card taken as large with the switch on, as an 8 GB one.
fn small_heaps() -> Option<crate::smallcard::Class> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let class = crate::smallcard::class();
    let on = match ON.get() {
        Some(&on) => on,
        // Before the host is known the class is not: nothing kept, asked again.
        None if class.is_none() && crate::host::host_if_initialized().is_none() => return None,
        None => *ON.get_or_init(|| crate::smallcard::item_on("CAIPI_SMALL_CARD_HEAPS")),
    };
    on.then(|| class.unwrap_or(crate::smallcard::Class::Small))
}

/// The largest piece cut from a heap of `kind` of `size` bytes: [`MOST`], at most half a heap
/// of the card's smaller ones (a larger buffer is committed, as one past [`MOST`] is).
fn most(kind: Kind, size: u64) -> u64 {
    match kind {
        Kind::Card => MOST.min(size / 2),
        Kind::CardCopies => COPY_MOST,
        _ => MOST,
    }
}

impl Kind {
    /// Where its heaps lie, for `crate::hostmem`.
    fn place(self) -> crate::hostmem::Place {
        place_of(self as usize)
    }
}

/// [`Kind::place`] by the kind's number.
fn place_of(kind: usize) -> crate::hostmem::Place {
    const CARD: [usize; 4] =
        [Kind::Card as usize, Kind::CardMapped as usize, Kind::CardGeometry as usize, Kind::CardCopies as usize];
    if CARD.contains(&kind) {
        crate::hostmem::Place::Card
    } else {
        crate::hostmem::Place::Pc
    }
}

struct Heap {
    heap: ID3D12Heap,
    /// Free pieces: offset to length, none touching another.
    free: BTreeMap<u64, u64>,
    /// Their bytes.
    free_bytes: u64,
    /// The heap's bytes ([`heap_size`]).
    size: u64,
}

impl Heap {
    fn empty(&self) -> bool {
        self.free_bytes == self.size
    }
}

#[derive(Default)]
struct Pool {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap>>,
    /// Said once: no more heaps of this kind can be made.
    refused: bool,
}
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Pool {}

static POOLS: Mutex<[Pool; KINDS]> = Mutex::new([
    Pool { heaps: Vec::new(), refused: false },
    Pool { heaps: Vec::new(), refused: false },
    Pool { heaps: Vec::new(), refused: false },
    Pool { heaps: Vec::new(), refused: false },
    Pool { heaps: Vec::new(), refused: false },
    Pool { heaps: Vec::new(), refused: false },
    Pool { heaps: Vec::new(), refused: false },
]);

/// A piece of [`Kind::CardCopies`] whose buffer is gone, not yet free.
struct Resting {
    /// The last submission started when the buffer went.
    started: u64,
    since: std::time::Instant,
    heap: usize,
    at: u64,
    len: u64,
}

/// The resting pieces, oldest first. Never locked with `POOLS` held, nor held when it is taken.
static RESTING: Mutex<std::collections::VecDeque<Resting>> = Mutex::new(std::collections::VecDeque::new());

/// Whether a piece whose buffer went after submission `started` was started, `ms` ago, may be
/// taken again with the submissions up to `finished` finished.
fn rested(started: u64, ms: u64, finished: u64) -> bool {
    finished >= started + REST_SUBMISSIONS && ms >= REST_MS
}

/// Frees the pieces that have rested.
fn wake_rested() {
    let finished = crate::host::submissions().1;
    let mut free = Vec::new();
    {
        let mut resting = RESTING.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(r) = resting.front()
            && rested(r.started, r.since.elapsed().as_millis() as u64, finished)
        {
            free.extend(resting.pop_front());
        }
    }
    for r in free {
        give(Kind::CardCopies as usize, r.heap, r.at, r.len);
    }
}

/// Buffers placed, buffers given back, pieces lost (a buffer that took no
/// private data), heaps released.
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn pools() -> std::sync::MutexGuard<'static, [Pool; KINDS]> {
    POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

/// `CAIPI_UPLOAD_HEAPS_MIN` (module comment): upload heaps kept, at most 64.
fn upload_min() -> usize {
    static MIN: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("CAIPI_UPLOAD_HEAPS_MIN")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0)
            .min(64)
    })
}

/// The heaps of `kind` kept even when empty.
fn kept(kind: usize) -> usize {
    if kind == Kind::Upload as usize { upload_min() } else { 0 }
}

fn live(pool: &Pool) -> usize {
    pool.heaps.iter().filter(|h| h.is_some()).count()
}

/// Set at the first upload piece, once the heaps of `CAIPI_UPLOAD_HEAPS_MIN`
/// were made.
static PRIMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A heap made or released, said with the driver's time (the first 256 at
/// info, then at debug).
fn said(kind: usize, what: &str, ms: f64, live: usize) {
    static SAID: AtomicU32 = AtomicU32::new(0);
    // (Geometry's 4 MiB heaps come and go by the hundred: at debug, not to use up the others'
    // lines.)
    if kind != Kind::CardGeometry as usize && SAID.fetch_add(1, Ordering::Relaxed) < 256 {
        tracing::info!(kind, ms = format_args!("{ms:.1}"), live, "heaps: {what}");
    } else {
        tracing::debug!(kind, ms = format_args!("{ms:.1}"), live, "heaps: {what}");
    }
}

/// Makes one heap of `kind` (no lock held); `None` when the driver refuses
/// (said once, and no more are made of the kind).
fn make_heap(device: &ID3D12Device, kind: Kind, size: u64) -> Option<ID3D12Heap> {
    let _zone = caipi_tracy::zone!("heaps: make a heap");
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: size,
        Properties: match kind {
            Kind::Card | Kind::CardGeometry => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Kind::Upload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Kind::ReadBack => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            Kind::Shared => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
            Kind::CardMapped | Kind::CardCopies => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() },
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.ok().and(heap) else {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        if !pool.refused {
            pool.refused = true;
            tracing::warn!(kind = kind as usize, "no heap for placed buffers: buffers of this kind are committed from now on");
        }
        return None;
    };
    crate::made::at("heap of placed buffers", size);
    crate::hostmem::heap_of_pieces(kind.place(), size);
    // (`CAIPI_RESIDENCY_PRIORITY`: the card's buffers above streamed textures, the PC's below.)
    let priority = match kind.place() {
        crate::hostmem::Place::Card => crate::residency::Priority::Elevated,
        _ => crate::residency::Priority::Low,
    };
    crate::residency::set(device, &heap, priority);
    if kind == Kind::CardGeometry {
        crate::host::name(&heap, || "a heap of streamed geometry's chunks".into());
    } else {
        crate::host::name(&heap, || "a heap of placed buffers".into());
    }
    Some(heap)
}

/// Puts a made heap in a free number of its pool; the number and the
/// pool's live heaps.
fn install(kind: Kind, made: Heap) -> (usize, usize) {
    let mut pools = pools();
    let pool = &mut pools[kind as usize];
    let number = match pool.heaps.iter().position(Option::is_none) {
        Some(i) => {
            pool.heaps[i] = Some(made);
            i
        }
        None => {
            pool.heaps.push(Some(made));
            pool.heaps.len() - 1
        }
    };
    (number, live(pool))
}

/// Makes the upload heaps of `CAIPI_UPLOAD_HEAPS_MIN` the pool lacks, empty.
fn prime(device: &ID3D12Device) {
    let want = upload_min();
    let have = live(&pools()[Kind::Upload as usize]);
    for _ in have..want {
        let started = std::time::Instant::now();
        let Some(heap) = make_heap(device, Kind::Upload, HEAP) else { break };
        let ms = started.elapsed().as_secs_f64() * 1e3;
        let free = BTreeMap::from([(0, HEAP)]);
        let (_, live) = install(Kind::Upload, Heap { heap, free, free_bytes: HEAP, size: HEAP });
        said(Kind::Upload as usize, "upload heap made ahead (CAIPI_UPLOAD_HEAPS_MIN)", ms, live);
    }
}

/// A piece of `len` bytes of a heap of `kind`: the heap, its number and the
/// offset. Taken from the fullest heap with a free piece that long (module
/// comment, "Heaps go back"), first fit within it; a heap is made when none
/// has room.
///
/// `POOLS` protects the table only: the heap is made with no lock held, so
/// that a creation (a driver call of 128 MiB) never holds up the buffers the
/// host gives back ([`put_back`]) or another take that finds room. The made
/// heap is then installed under the lock, in a free number looked for again
/// (one may have been released meanwhile), with its first piece cut from it.
/// A heap is in `POOLS` only once installed, so nothing cuts from it or
/// releases it before. Two takes short of room at once make a heap each; one
/// that empties goes by the rule for empty heaps, as any other.
#[track_caller]
fn take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    if kind == Kind::Upload && upload_min() > 0 && !PRIMED.swap(true, Ordering::AcqRel) {
        prime(device);
    }
    if kind == Kind::CardCopies {
        wake_rested();
    }
    {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        let fullest = pool
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (&at, &n) = h.free.iter().find(|&(_, &n)| n >= len)?;
                Some((h.free_bytes, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, at, n)) = fullest
            && let Some(h) = pool.heaps[i].as_mut()
        {
            h.free.remove(&at);
            if n > len {
                h.free.insert(at + len, n - len);
            }
            h.free_bytes -= len;
            return Some((h.heap.clone(), i, at));
        }
        if pool.refused {
            return None;
        }
    }
    let started = std::time::Instant::now();
    let size = heap_size(kind);
    if len > size {
        return None;
    }
    let heap = make_heap(device, kind, size)?;
    let ms = started.elapsed().as_secs_f64() * 1e3;
    let mut free = BTreeMap::new();
    if size > len {
        free.insert(len, size - len);
    }
    let (number, live) = install(kind, Heap { heap: heap.clone(), free, free_bytes: size - len, size });
    said(kind as usize, "heap made (none had room)", ms, live);
    Some((heap, number, 0))
}

/// Gives a placed buffer's piece back ([`put_back`]), counted.
fn give(kind: usize, heap: usize, at: u64, len: u64) {
    put_back(kind, heap, at, len);
    COUNT[1].fetch_add(1, Ordering::Relaxed);
}

/// A piece free again: joined with the free pieces beside it. A heap it
/// leaves empty is released unless it is its kind's spare (module comment,
/// "Heaps go back") or its pool has no more than `CAIPI_UPLOAD_HEAPS_MIN`. A
/// [`Kind::CardGeometry`] heap is kept while there are fewer other empty ones than its spares
/// by the card's pressure ([`geometry_spares`], read before the lock).
fn put_back(kind: usize, heap: usize, mut at: u64, mut len: u64) {
    let spares = if kind == Kind::CardGeometry as usize {
        geometry_spares(crate::cardmem::held_figures())
    } else if kind == Kind::CardCopies as usize {
        COPY_SPARES
    } else {
        1
    };
    let released = {
        let mut pools = pools();
        let pool = &mut pools[kind];
        let Some(Some(h)) = pool.heaps.get_mut(heap) else { return };
        h.free_bytes += len;
        if let Some((&before, &n)) = h.free.range(..at).next_back()
            && before + n == at
        {
            h.free.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = h.free.get(&(at + len)) {
            h.free.remove(&(at + len));
            len += n;
        }
        h.free.insert(at, len);
        let others_empty = || {
            let others = pool.heaps.iter().enumerate().filter(|&(i, h)| i != heap && h.as_ref().is_some_and(Heap::empty));
            release_on_put_back(spares, others.map(|(i, _)| i))
        };
        if pool.heaps[heap].as_ref().is_some_and(Heap::empty) && others_empty() && live(pool) > kept(kind) {
            pool.heaps[heap].take().map(|h| (h, live(pool)))
        } else {
            None
        }
    };
    // Dropped outside the lock: the host's release of the heap.
    if let Some((h, live)) = released {
        crate::hostmem::heap_of_pieces_gone(place_of(kind), h.size);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
        let _zone = caipi_tracy::zone!("heaps: release a heap");
        let started = std::time::Instant::now();
        drop(h);
        said(kind, "heap released (empty, another empty one kept)", started.elapsed().as_secs_f64() * 1e3, live);
    }
}

/// How many empty spares [`Kind::CardGeometry`] keeps when a heap of it empties, by the card's
/// figures ([`GEOMETRY_SPARES`]: the use under the target, at or over it, over the budget); the
/// most with none.
fn geometry_spares(card: Option<crate::cardmem::Figures>) -> usize {
    match card.filter(|f| f.budget != 0) {
        Some(f) if f.used > f.budget => GEOMETRY_SPARES[2],
        Some(f) if f.used >= f.target() => GEOMETRY_SPARES[1],
        _ => GEOMETRY_SPARES[0],
    }
}

/// Whether a heap left empty is released, its kind keeping `spares` (at least 1) and `others`
/// the other empty heaps of its pool: with `spares` of them or more. With 1, as for every kind
/// but [`Kind::CardGeometry`]: when another is empty.
fn release_on_put_back(spares: usize, mut others: impl Iterator<Item = usize>) -> bool {
    others.nth(spares.max(1) - 1).is_some()
}

/// The piece a placed buffer lies in, given back when the host destroys the
/// buffer: private data of the buffer, a minimal COM object (its first
/// field the table of `IUnknown`'s three methods). Its bytes are counted in
/// `pool` (`crate::hostmem`) while it is taken.
#[repr(C)]
struct Piece {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: crate::hostmem::Pool,
    kind: Kind,
    heap: usize,
    at: u64,
    len: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Piece::query, add_ref: Piece::add_ref, release: Piece::release };

/// The key of a [`Piece`] in a buffer's private data.
const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

impl Piece {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Piece`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Piece::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        unsafe { &*this.cast::<Piece>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        let left = unsafe { &*this.cast::<Piece>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `buffer`.
            let piece = unsafe { Box::from_raw(this.cast::<Piece>()) };
            crate::hostmem::piece_back(piece.pool, piece.kind.place(), piece.len);
            if piece.kind == Kind::CardCopies {
                RESTING.lock().unwrap_or_else(|e| e.into_inner()).push_back(Resting {
                    started: crate::host::submissions().0,
                    since: std::time::Instant::now(),
                    heap: piece.heap,
                    at: piece.at,
                    len: piece.len,
                });
            } else {
                give(piece.kind as usize, piece.heap, piece.at, piece.len);
            }
        }
        left
    }
}

/// A buffer of `size` bytes of `kind` for `pool`, placed in a heap of ours,
/// starting in `state` with `flags`; `None` where it is too large for one
/// or no heap can be made (the caller makes a committed one, as before).
/// Its bytes are not zeroed.
#[track_caller]
pub(crate) fn buffer(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    let len = size.max(1).next_multiple_of(STEP);
    if len > most(kind, heap_size(kind)) {
        return None;
    }
    let (heap, number, at) = take(device, kind, len)?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a heap of ours and a piece of it nothing else lies in.
    let placed = unsafe { device.CreatePlacedResource(&heap, at, &desc, state, None, &mut made) };
    let Some(buffer) = placed.as_ref().ok().and(made) else {
        give(kind as usize, number, at, len);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?placed.err(),
                size,
                kind = kind as usize,
                "a buffer could not be placed in a heap of ours: committed instead (said once)"
            );
        });
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        kind,
        heap: number,
        at,
        len,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    // SAFETY: a plain call on a live buffer; the host takes a reference of
    // its own, and releases it when it destroys the buffer.
    if unsafe { buffer.SetPrivateDataInterface(&KEY, &unknown) }.is_err() {
        // The piece is given back when `unknown` goes, right here: keep it
        // out of the heap instead, so that nothing else is placed in it
        // while this buffer lives.
        std::mem::forget(unknown);
        COUNT[2].fetch_add(1, Ordering::Relaxed);
    }
    // Counted while taken; a lost piece stays counted, as it stays taken.
    crate::hostmem::piece(pool, kind.place(), len);
    COUNT[0].fetch_add(1, Ordering::Relaxed);
    Some(buffer)
}

/// A piece of a heap of ours with no buffer placed in it: memory that tiles of a reserved
/// resource are mapped to (`crate::sparse`). Counted in its pool (`crate::hostmem`) while it is
/// held, and given back when it is dropped: its holder drops it only once no tile is mapped to
/// it and no submission that may use it is running, so a piece is never another buffer's while
/// the card may reach it through a mapping.
/// A piece that was one buffer's is another's only in a later submission: D3D12 needs no
/// aliasing barrier there ("the synchronization definition of ExecuteCommandLists is equivalent
/// to an aliasing barrier", `CreatePlacedResource`), and a buffer needs no initialization.
pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    kind: Kind,
    pool: crate::hostmem::Pool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Tiles {
    /// The heap it lies in.
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    /// Its offset in the heap, in bytes (on 64 KiB, a tile's size).
    pub(crate) fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.kind as usize, self.number, self.at, self.len);
    }
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it; `None` where it is larger or no heap
/// has room and none can be made.
///
/// A chunk of streamed geometry's ([`crate::hostmem::Pool::Geometry`], [`GEOMETRY_TILE_HEAP`]
/// bytes) asked of [`Kind::Card`] is taken from a heap of [`Kind::CardGeometry`]
/// (`CAIPI_GEOMETRY_TILE_HEAPS`, [`tiles_kind`]); where none can be had there, from
/// [`Kind::Card`] as before.
pub(crate) fn tiles(device: &ID3D12Device, kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > most(kind, heap_size(kind)) {
        return None;
    }
    let chosen = tiles_kind(kind, pool, len, crate::perf_flags::geometry_tile_heaps);
    let (kind, (heap, number, at)) = match take(device, chosen, len) {
        Some(taken) => (chosen, taken),
        None if chosen != kind => (kind, take(device, kind, len)?),
        None => return None,
    };
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles { heap, number, at, len, kind, pool })
}

/// The kind a [`tiles`] piece asked of `kind` for `pool` of `len` bytes is taken from: a chunk
/// of streamed geometry's asked of the card, [`Kind::CardGeometry`] where `on` says
/// (`CAIPI_GEOMETRY_TILE_HEAPS`, asked only for such a chunk); anything else, `kind`.
fn tiles_kind(kind: Kind, pool: crate::hostmem::Pool, len: u64, on: impl FnOnce() -> bool) -> Kind {
    if kind == Kind::Card && pool == crate::hostmem::Pool::Geometry && len == GEOMETRY_TILE_HEAP && on() {
        Kind::CardGeometry
    } else {
        kind
    }
}

/// For the line of `crate::made`: buffers placed and given back since the
/// start, pieces lost, heaps held, heaps released since the start.
pub(crate) fn counts() -> [u64; 5] {
    let heaps = pools().iter().map(|p| p.heaps.iter().flatten().count() as u64).sum();
    [
        COUNT[0].load(Ordering::Relaxed),
        COUNT[1].load(Ordering::Relaxed),
        COUNT[2].load(Ordering::Relaxed),
        heaps,
        COUNT[3].load(Ordering::Relaxed),
    ]
}

/// For `crate::sysram`'s line: by kind, its name, the heaps alive, their
/// bytes and the bytes of their pieces taken. Under the table's lock (once
/// a line).
pub(crate) fn by_kind() -> [(&'static str, u64, u64, u64); KINDS] {
    const NAMES: [&str; KINDS] = [
        "card",
        "upload (PC)",
        "read-back (PC)",
        "shared write-back (PC)",
        "card mapped by the CPU",
        "card, geometry chunks",
        "card, buffer objects' copies",
    ];
    let pools = pools();
    std::array::from_fn(|k| {
        let (mut heaps, mut bytes, mut used) = (0, 0, 0);
        for h in pools[k].heaps.iter().flatten() {
            heaps += 1;
            bytes += h.size;
            used += h.size - h.free_bytes;
        }
        (NAMES[k], heaps, bytes, used)
    })
}

#[cfg(test)]
mod copy_heap_tests {
    use super::*;

    /// A copy's piece is taken again only past both the submissions and the time.
    #[test]
    fn a_copys_piece_rests() {
        assert!(!rested(100, REST_MS, 100));
        assert!(!rested(100, REST_MS, 100 + REST_SUBMISSIONS - 1));
        assert!(!rested(100, REST_MS - 1, 100 + REST_SUBMISSIONS));
        assert!(rested(100, REST_MS, 100 + REST_SUBMISSIONS));
    }

    #[test]
    fn copies_are_the_cards_and_small() {
        assert!(place_of(Kind::CardCopies as usize) == crate::hostmem::Place::Card);
        assert_eq!(heap_size(Kind::CardCopies), COPY_HEAP);
        assert_eq!(most(Kind::CardCopies, COPY_HEAP), COPY_MOST);
        // The last kind: the tables by kind hold them all.
        assert_eq!(Kind::CardCopies as usize, KINDS - 1);
    }
}

#[cfg(test)]
mod geometry_heap_tests {
    use super::*;

    /// Only streamed geometry's 4 MiB chunks asked of the card go to the 4 MiB
    /// heaps, and only with the switch on; the switch is not asked for anything else.
    #[test]
    fn only_geometry_chunks_go_to_the_geometry_heaps() {
        use crate::hostmem::Pool;
        const CHUNK: u64 = 4 << 20;
        assert!(tiles_kind(Kind::Card, Pool::Geometry, CHUNK, || true) == Kind::CardGeometry);
        assert!(tiles_kind(Kind::Card, Pool::Geometry, CHUNK, || false) == Kind::Card);
        let never = || -> bool { panic!("the switch is asked only for a geometry chunk") };
        assert!(tiles_kind(Kind::Card, Pool::RayTracing, CHUNK, never) == Kind::Card);
        assert!(tiles_kind(Kind::Card, Pool::Geometry, 2 << 20, never) == Kind::Card);
        assert!(tiles_kind(Kind::Upload, Pool::Geometry, CHUNK, never) == Kind::Upload);
        assert_eq!(heap_size(Kind::CardGeometry), CHUNK);
        assert_eq!(card_heap(None), HEAP);
        assert_eq!(card_heap(Some(crate::smallcard::Class::Small)), 64 << 20);
        assert_eq!(card_heap(Some(crate::smallcard::Class::Tiny)), 32 << 20);
        assert_eq!(most(Kind::Card, HEAP), MOST);
        assert_eq!(most(Kind::Card, 32 << 20), 16 << 20);
        assert_eq!(most(Kind::Upload, 32 << 20), MOST);
        assert!(matches!(Kind::CardGeometry.place(), crate::hostmem::Place::Card));
    }

    /// The spares kept by the card's pressure: 8 under the target, 4 at it, 2 over the budget,
    /// 8 with no figures.
    #[test]
    fn geometry_spares_follow_the_cards_pressure() {
        let gib = |n: u64| n << 30;
        let figures = |used| Some(crate::cardmem::Figures { budget: gib(7), system: gib(7), used });
        assert_eq!(geometry_spares(None), 8);
        assert_eq!(geometry_spares(Some(crate::cardmem::Figures { budget: 0, system: 0, used: 0 })), 8);
        assert_eq!(geometry_spares(figures(gib(4))), 8);
        let target = figures(0).unwrap().target();
        assert_eq!(geometry_spares(figures(target)), 4);
        assert_eq!(geometry_spares(figures(gib(7) + 1)), 2);
    }

    /// A heap left empty goes when its kind already keeps its spares; with 1 spare, as before:
    /// when another empty heap is there.
    #[test]
    fn an_empty_heap_goes_once_the_spares_are_kept() {
        assert!(!release_on_put_back(1, [].into_iter()));
        assert!(release_on_put_back(1, [3].into_iter()));
        assert!(!release_on_put_back(8, [1, 2, 3].into_iter()));
        assert!(release_on_put_back(8, 0..8));
        assert!(!release_on_put_back(8, 0..7));
        assert!(release_on_put_back(2, [4, 9].into_iter()));
        // (A spare count of 0 is taken as 1.)
        assert!(release_on_put_back(0, [5].into_iter()));
    }
}
