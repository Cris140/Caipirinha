//! Host ray-tracing structures, the only ones the title's structures are made as.
//!
//! The title builds its structures through `XboxBvhBuilder.dll` ([`crate::bvh`] hooks the
//! calls). The DLL's prebuild, build, rehydrate and copy are not called: the prebuild is
//! answered with the host device's, and each other call is recorded on the host list of the
//! title's list as host D3D12 work in its place:
//!
//! - **prebuild** ([`prebuild`]): the host's sizes of the same inputs, translated as the build
//!   translates them ([`header`], [`describe`]: levels, counts, formats, flags, which buffers
//!   are present; no buffer is read, as D3D12's prebuild reads none). Every size the title has
//!   for a structure and its scratch comes from this call, so its arena, budget and caps count
//!   the host's bytes. Inputs the layer does not build by their description (procedural, a
//!   format or layout it does not take) are answered 0, the title's own word for no
//!   structure: it allocates and builds nothing for them;
//! - **build**: a bottom level from the call's geometry descriptions (vertex and index
//!   buffers from their host copies, each geometry's 3x4 transform as the title's bytes at the
//!   call ([`Job::transforms`]); the console's packed index format 53, as 16-bit indices, and
//!   its quantised vertex format 16 decoded by passes of ours first), a top level from its
//!   instance descriptions with every prebuilt bottom level's title address replaced by its
//!   host structure's (a pass of ours; an instance naming no host structure gets mask 0 and no
//!   structure, and is counted). An update needs the structure it updates; without one it is
//!   a full build, counted. Its scratch is the range of the title's scratch buffer the call
//!   names ([`title_scratch`]);
//! - **rehydrate**: a full build from the call's geometry descriptions (the build does not
//!   read the dehydrated bytes; diagnostics builds count their leaves' opaque bits), with
//!   scratch of the layer's own (the title gives a rehydrate none);
//! - **copy**: a clone of the source's host structure, or a compaction of it (below).
//!
//! **The title's structure memory is the layer's buffers.** Every block of it the title asks
//! for (`xmem_alloc_wc_256_or_break`: its arena's block, each top level's, the cube's and the
//! quad's) is a host buffer in the structures' state (reserved, below), and the title is
//! given its card address ([`block`]); the title's own allocator hands out ranges of the
//! arena's block as offsets from that address. So a structure the title allocates is named
//! by its card address: a build's or a copy's destination is used as it is, inside the block
//! it lies in, and an update is in place. A build or copy is refused, and counted, when the host's size is
//! larger than the range the title gave it (the arena's size entry for a range it handed out,
//! the block's size for a block) or when the address is in no such range ([`range_at`]). The
//! title's free (`xmem_free_bvh`, [`freed`]) of an arena range ends the layer's record of the
//! structure there and lets the arena have it back; of a block, releases the buffer once the
//! submissions in flight have run, and every record in it ends. The title's order (the fills
//! it waits before a free, its barriers) keeps a range from being written while a list that
//! reads what was there may run, as on the console.
//!
//! **Prebuilt structures** (a rehydrate's: the console builder's output inside a drawable's
//! streamed resource) are the one kind named by a title address, an address of streamed
//! memory. Each lies in a range on 256 bytes of a buffer of the layer's that several share
//! ([`Slab`], [`Lease`]); a rehydrate at a mapped address builds into the same range when it
//! is large enough, else into a new one. One ends when the streamed memory its address lies
//! in is taken back ([`released`]), as on the console, where it is bytes of that memory; its
//! range is free again once no top level built while it was alive can name it ([`Lease`]).
//! No buffer of the layer's that holds structures has a card range that meets streamed
//! memory's address range ([`structure_buffer`]), so a name is one kind or the other.
//!
//! The layer's record of a structure ([`Structure`], [`MAP`], by its name) says what it built
//! there: its level and flags (an update and a compaction need them), where the card writes
//! its compacted size, its copy of positions, and the buffer it lies in (held by the lists that
//! use it). Lifetime: a buffer is released only when the title frees it (a block) or its last
//! range goes (a slab), and no top level built from it and no list that used it (until that
//! list is reset) holds it. A top level holds the buffers its bottom levels lie in ([`Holds`]):
//! the arena's block and the slabs.
//!
//! Translated programs that query a structure view (`caipi_shader::emit::sites`) are bound
//! the host top level of the view's address ([`structure`]), or an empty top level of ours
//! when none was built there.
//!
//! The title's compacted-size asks are answered from the host structure's own post-build
//! information (emitted into a layer buffer at the build, copied into the title's destination
//! on the same list, which the layer puts back into title memory after the submission), and a
//! compaction copy compacts the host structure to the size in that layer buffer. Without host
//! ray tracing ([`ready`]: no hooks, or a device below tier 1.1) the calls make nothing, the
//! prebuild is the console library's own and the title's memory functions run as they were
//! ([`crate::bvh`]).
//!
//! Each host bottom level also has a copy of its triangles' positions in one pool buffer
//! ([`Range`]), written by a pass of ours ([`TRIANGLES`]) from the inputs its build reads, and
//! each host top level an array of one dword an instance: the pool offset of the copy of the
//! bottom level the instance names, or [`NONE`]. A replacement shader that declares them
//! (`shader_replace`, `positions` in its `.views`) reads both through root UAVs
//! ([`SLOT_POOL`], [`SLOT_INSTANCES`]).
//!
//! **Memory where it is used.** The blocks of the title's structure memory and the positions'
//! pool are named by addresses that must not change, and are used in a small part of their
//! size: each is a reserved buffer whose memory is mapped chunk by chunk where it is used
//! (`crate::sparse`), made whole where that cannot be. What names bytes of one holds the span
//! of those bytes for as long as it does, so a chunk is not unmapped under it: a structure's
//! record ([`Structure`]), the top levels built over it ([`Holds`]), every list that builds into
//! it, copies from or into it, or binds a top level (the list's holds, until its reset), and a
//! view-heap slot that shows a top level ([`Shown`]); a range of the pool, which its holders
//! hold ([`Range`]). A list recorded before a fill's builds and run behind them traces
//! structures it holds no span of ([`structure`] binds the record of the build before): such a
//! list is of the frame of that fill, and the title gives a structure's memory back two fills
//! after its last request at the earliest,
//! so by then it has been submitted, and an unmapping goes behind everything
//! submitted. A chunk mapped again holds anything: every taker writes its bytes before anything
//! reads them (a build, a structure copy, the passes that write a copy of positions or an
//! instance array).

mod join;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, PCSTR, s};

use crate::askwhy::{Ask, Who};
use crate::host::{HostList, host, transition};
use crate::sparse::{Class, Span, Sparse};
pub(crate) use join::Last as LastBuild;

/// The pool's size, `CAIPI_RT_POSITIONS_MB` (MiB, 1 to 4095: a pool offset is a dword),
/// default [`POOL_MB`]. The triangles alive are not known before a run counts them; the report
/// says the pool's most used.
fn pool_bytes() -> u64 {
    let mb = std::env::var("CAIPI_RT_POSITIONS_MB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&mb| (1..4096).contains(&mb))
        .unwrap_or(POOL_MB);
    mb << 20
}

/// [`pool_bytes`] by default. Not measured: the triangles alive (a copy is 36 bytes a
/// triangle). Host structures were 144.1 MB in one run and 229.4 MB in another.
const POOL_MB: u64 = 512;

/// The pool's chunk where it is a reserved buffer ([`Sparse`]): its ranges are taken first fit
/// ([`Runs`]), so what is in use lies low, and a chunk of several tiles is mapped in one go.
const POOL_CHUNK: u64 = 1 << 20;

/// A chunk of a block of the title's structure memory where it is a reserved buffer: one tile
/// (where the title's allocators put a structure in a block was not read).
const BLOCK_CHUNK: u64 = 64 << 10;

/// The root UAV `u<SLOT_POOL> space1` of a replacement that declares positions: the pool
/// ([`Range`]), read only.
pub(crate) const SLOT_POOL: u8 = 254;
/// The root UAV `u<SLOT_INSTANCES + k> space1`: the instance array of the top level bound at
/// `t<SLOT_RTAS + k>` (in the pool, read only), beside the structure view `k`.
pub(crate) const SLOT_INSTANCES: u8 = caipi_shader::emit::sites::SLOT_RTAS;

/// The structure view whose instance array root UAV `slot` is.
pub(crate) fn instances_view(slot: u8) -> Option<usize> {
    let k = slot.checked_sub(SLOT_INSTANCES)?;
    (k < caipi_shader::emit::sites::RTAS_VIEWS).then_some(usize::from(k))
}

/// Whether root UAV `slot` is one of the positions' ([`SLOT_POOL`], [`SLOT_INSTANCES`]).
pub(crate) fn is_positions_slot(slot: u8) -> bool {
    slot == SLOT_POOL || instances_view(slot).is_some()
}

/// An instance array's dword for an instance whose bottom level has no copy.
const NONE: u32 = u32::MAX;

/// What the host side needs, made once: the device's ray-tracing interface, our passes,
/// the empty top level and the counters' buffer.
struct Ready {
    device: ID3D12Device5,
    decode: Pass,
    positions: Pass,
    /// The empty top level (built and run before anything could bind it),
    /// and its cached GPU virtual address.
    empty: ID3D12Resource,
    empty_gpu: u64,
    /// The sites' counters (`caipi_shader::emit::sites::RT_COUNTS` dwords), then the
    /// instance misses: written by shaders, read here, plus its cached GPU address.
    counts: ID3D12Resource,
    counts_gpu: u64,
    #[cfg(feature = "diagnostics")]
    counts_data: usize,
    copies: Copies,
}

/// The positions' pool and passes.
struct Copies {
    /// The pool, held for the process's life (the passes and binds use `gpu`): a reserved
    /// buffer mapped where its ranges lie ([`Range`]), or one made whole.
    _pool: ID3D12Resource,
    gpu: u64,
    /// Our pass that writes a bottom level's copy ([`TRIANGLES`]).
    triangles: Pass,
    /// Our pass that copies a range of the pool to another ([`COPY`]).
    copy: Pass,
    /// [`INSTANCES`], which also writes the instance array.
    instances: Pass,
    /// [`INSTANCES_CULL`], made with `CAIPI_RT_INSTANCE_CULL` on only.
    instances_cull: Option<Pass>,
    /// The pool's bytes (what [`INSTANCES_CULL`] may read of it).
    len: u64,
}

// SAFETY: D3D12 objects are free-threaded; `counts_data` is a persistent mapping only read.
unsafe impl Send for Ready {}
// SAFETY: as above.
unsafe impl Sync for Ready {}

static READY: OnceLock<Option<Ready>> = OnceLock::new();

/// [`Ready`], made at the first ask (from a builder hook, the prebuild's or the structure
/// memory's detour: no lock of the layer is held there, and making it runs a list of ours);
/// `None` without the builder's hooks or below ray-tracing tier 1.1.
fn ready() -> Option<&'static Ready> {
    if !crate::bvh::hooked() {
        return None;
    }
    READY
        .get_or_init(|| {
            let r = make_ready();
            if r.is_none() {
                tracing::warn!(
                    "host ray tracing: off, the title's build, rehydrate and copy calls make no structures, and the \
                     dispatches of the programs translated with host queries are dropped"
                );
            }
            r
        })
        .as_ref()
}

/// [`Ready`] if it is made, without making it.
fn made() -> Option<&'static Ready> {
    READY.get().and_then(Option::as_ref)
}

fn make_ready() -> Option<Ready> {
    let _zone = caipi_tracy::zone!("ray tracing: set-up");
    let host = host()?;
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: a plain query into a struct of its size.
    let asked = unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS5,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    };
    let tier = if asked.is_ok() { options.RaytracingTier.0 } else { 0 };
    TIER.store(tier as u64, Ordering::Relaxed);
    tracing::info!(tier = format_args!("{}.{}", tier / 10, tier % 10), "host ray tracing: the device's ray-tracing tier");
    if tier < D3D12_RAYTRACING_TIER_1_1.0 {
        tracing::warn!("host ray tracing: needs tier 1.1 (inline ray queries, the tier-1.1 vertex formats)");
        return None;
    }
    let device = host.device.cast::<ID3D12Device5>().ok()?;
    let decode = pass(&host.device, "packed indices", DECODE, &DECODE_ROOT)?;
    let positions = pass(&host.device, "quantised positions", POSITIONS, &DECODE_ROOT)?;
    let size = pool_bytes();
    let Some(copies) = make_copies(&host.device, size) else {
        tracing::warn!(
            mb = size >> 20,
            "host ray tracing: the positions' pool or passes could not be made (its size: CAIPI_RT_POSITIONS_MB)"
        );
        return None;
    };
    tracing::info!(mb = size >> 20, "host ray tracing: on, the triangles' positions are copied into a pool");
    let (counts, data) = match counts_heap(cfg!(feature = "diagnostics"), counts_in_card()) {
        // Zeroed at creation (a committed buffer made without
        // `CREATE_NOT_ZEROED`); nothing on the CPU reads it.
        CountsHeap::Card => (host.uav_buffer(crate::hostmem::Pool::RayTracing, COUNTS_BYTES)?, std::ptr::null_mut()),
        CountsHeap::Shared => {
            let (counts, data) = host.shared_buffer(crate::hostmem::Pool::RayTracing, COUNTS_BYTES)?;
            // SAFETY: the mapping of a buffer of that many bytes.
            unsafe { std::ptr::write_bytes(data, 0, COUNTS_BYTES as usize) };
            (counts, data)
        }
    };
    #[cfg(not(feature = "diagnostics"))]
    let _ = data;
    crate::host::name(&counts, || "host ray tracing counts".into());
    let empty = make_empty(host, &device)?;
    // SAFETY: live buffers owned by `Ready` for the process lifetime.
    let empty_gpu = unsafe { empty.GetGPUVirtualAddress() };
    let counts_gpu = unsafe { counts.GetGPUVirtualAddress() };
    Some(Ready {
        device,
        decode,
        positions,
        empty,
        empty_gpu,
        counts,
        counts_gpu,
        #[cfg(feature = "diagnostics")]
        counts_data: data as usize,
        copies,
    })
}

/// The pool (in unordered access for good: it is written on some lists and read on others,
/// on both queues, and no list knows at its recording what state another left it in; a buffer
/// is promoted to it from the common state at its first use in a list) and its passes. The
/// pool is a reserved buffer ([`Sparse`], chunks of [`POOL_CHUNK`]): a run uses what its
/// triangles need of it, and its offsets stay where they are. Where one cannot be made it is
/// made whole.
fn make_copies(device: &ID3D12Device, size: u64) -> Option<Copies> {
    let source = format!("#define CORNER_LANES {}\n{TRIANGLES}", u32::from(corner_lanes()));
    let triangles = pass(device, "triangle positions", &source, &TRIANGLES_ROOT)?;
    let copy = pass(device, "copies of positions", COPY, &COPY_ROOT)?;
    let instances = pass(device, "instances with their copies", INSTANCES, &INSTANCES_ROOT)?;
    // (where it does not compile, `pass` says so and the plain pass runs: nothing is left out)
    let instances_cull = (crate::perf_flags::rt_instance_cull() > 0.0)
        .then(|| pass(device, "instances with their copies, small or far ones left out", INSTANCES_CULL, &INSTANCES_CULL_ROOT))
        .flatten();
    const WHAT: &str = "ray tracing positions' pool";
    let sparse = Sparse::new(size, POOL_CHUNK, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, Class::Positions);
    let pool = match &sparse {
        Some(s) => {
            crate::host::note_buffer(WHAT, s.resource(), size);
            s.resource().clone()
        }
        None => {
            crate::sparse::whole(Class::Positions);
            buffer(size, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, WHAT)?
        }
    };
    crate::host::name(&pool, || "host ray tracing: the positions' pool".into());
    // SAFETY: a live buffer.
    let gpu = unsafe { pool.GetGPUVirtualAddress() };
    *ranges() = Some(Pool::new(size, sparse));
    Some(Copies { _pool: pool, gpu, triangles, copy, instances, instances_cull, len: size })
}

/// The first dwords of the counts buffer: the sites' counters, the instance misses, then the
/// samples of the committed hits (`caipi_shader::emit::sites::SAMPLES_AT`).
const COUNT_DWORDS: u32 = caipi_shader::emit::sites::SAMPLES_AT + caipi_shader::emit::sites::SAMPLES;

/// The counts buffer has [`POSITION_COUNTS`] dwords from here: what a
/// replacement that reads positions counts (`shaders/replace/README.md`, "Ray tracing"): per
/// block b (0 to 3) at 3b lanes at the block's position test, lanes with positions, normals of
/// length 0; at 12 lanes at the facing test, lanes passing it. The replacement writes them at
/// byte 4 x this (34000), which its sources state (`RT_COUNTS_AT`); the dwords between
/// [`COUNT_DWORDS`] and it are unused.
pub(crate) const POSITION_COUNTS_AT: u32 = 34000 / 4;
const POSITION_COUNTS: u32 = 16;
const _: () = assert!(COUNT_DWORDS <= POSITION_COUNTS_AT);

/// Dwords of the counts buffer.
const COUNTS_DWORDS: u32 = POSITION_COUNTS_AT + POSITION_COUNTS;
/// Bytes of the counts buffer.
const COUNTS_BYTES: u64 = COUNTS_DWORDS as u64 * 4;

/// Where the counts buffer lies ([`counts_heap`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CountsHeap {
    /// Card memory (`DEFAULT`): bound only as the root UAV `u252`.
    Card,
    /// CPU-visible system memory (`CUSTOM`, write-back, L0), mapped for the report.
    Shared,
}

/// The counts buffer's heap. The replacement passes that read positions
/// (six full-screen ray-tracing passes, `shaders/replace/README.md`, "Ray tracing") and
/// [`INSTANCES`] `InterlockedAdd` on it every frame; in system memory each atomic crosses
/// PCIe (6d7fe7745ab9c6d8: 4.15 to 0.19 ms on a 5070 Ti, 9.79 to 0.33 ms on a 5080 Laptop).
/// Only a diagnostics build reads it on the CPU (the report, the samples), so it stays
/// shared there; elsewhere it goes to the card unless `CAIPI_RT_COUNTS_VRAM=0`.
fn counts_heap(diagnostics: bool, in_card: bool) -> CountsHeap {
    if !diagnostics && in_card { CountsHeap::Card } else { CountsHeap::Shared }
}

/// `CAIPI_RT_COUNTS_VRAM` (on unless `0`/`off`): [`counts_heap`].
fn counts_in_card() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "CAIPI_RT_COUNTS_VRAM", "ray-tracing counts buffer in card memory")
}

/// `CAIPI_RT_CORNER_LANES` (on unless `0`/`off`): [`TRIANGLES`] copies one triangle corner a
/// lane instead of one triangle a lane; the same bytes land at the same places.
fn corner_lanes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "CAIPI_RT_CORNER_LANES", "ray-tracing positions copied one corner a lane")
}

// ---- the pool ----

/// A range of the pool: a bottom level's copy of its triangles' positions, or a top level's
/// instance array. Its bytes go back to the pool when the last holder lets it go: the host
/// structure it belongs to, the top levels built while it was alive, and each list that wrote
/// or bound it (until that list is reset), as for a structure's buffer. Those are every list
/// that names its bytes (a pass that writes it, a copy from or into it, a bind of the top level
/// whose array it is or whose instances' copies it holds), so the range holds the span of its
/// bytes in a reserved pool ([`Span`]): they are mapped while it lives. A pass writes a copy or
/// an array before anything reads it, so a chunk mapped anew holds nothing that is read.
///
/// A copy: dword 0 the geometries G, dwords 1 to G the first triangle of each geometry, dword
/// G + 1 the triangles; from byte 4 (G + 2) 36 bytes a triangle, its three vertices' float3 in
/// the order of its indices, after the geometry's Transform3x4 (the bottom level's space). An
/// array: one dword an instance, in the top level's instance order: the pool offset of the
/// copy of the bottom level the instance names, or [`NONE`].
pub(crate) struct Range {
    at: u64,
    len: u64,
    /// A copy's triangles; 0 for an array.
    triangles: u64,
    array: bool,
    /// Its bytes' memory in a reserved pool ([`allocate`]); `None` in a whole one.
    span: Option<Span>,
}

impl Drop for Range {
    fn drop(&mut self) {
        if let Some(p) = ranges().as_mut() {
            p.give(self);
        }
    }
}

/// Free runs of a range of bytes, taken first fit: offset to length, none touching another. The
/// positions' pool ([`Pool`]) and each buffer of the prebuilt structures ([`Slab`]) are one.
struct Runs(BTreeMap<u64, u64>);

impl Runs {
    /// `len` bytes, all free.
    fn new(len: u64) -> Runs {
        Runs(BTreeMap::from([(0, len)]))
    }

    /// The first free run of `len` bytes.
    fn take(&mut self, len: u64) -> Option<u64> {
        let (&at, &free) = self.0.iter().find(|e| *e.1 >= len)?;
        self.0.remove(&at);
        if free > len {
            self.0.insert(at + len, free - len);
        }
        Some(at)
    }

    /// `len` bytes at `at` free again, joined with the free runs beside them.
    fn give(&mut self, at: u64, len: u64) {
        let (mut from, mut n) = (at, len);
        if let Some((&before, &l)) = self.0.range(..at).next_back()
            && before + l == at
        {
            self.0.remove(&before);
            from = before;
            n += l;
        }
        if let Some(l) = self.0.remove(&(at + len)) {
            n += l;
        }
        self.0.insert(from, n);
    }
}

/// The pool's ranges: free ones by offset, and what is in use (for the report).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
struct Pool {
    size: u64,
    /// The pool's buffer where it is reserved.
    sparse: Option<Arc<Sparse>>,
    free: Runs,
    used: u64,
    most: u64,
    copies: u64,
    copy_bytes: u64,
    triangles: u64,
    arrays: u64,
    array_bytes: u64,
}

impl Pool {
    fn new(size: u64, sparse: Option<Arc<Sparse>>) -> Pool {
        Pool {
            size,
            sparse,
            free: Runs::new(size),
            used: 0,
            most: 0,
            copies: 0,
            copy_bytes: 0,
            triangles: 0,
            arrays: 0,
            array_bytes: 0,
        }
    }

    /// The first free range of `len` bytes (a multiple of 16).
    fn take(&mut self, len: u64, triangles: u64, array: bool) -> Option<Range> {
        let at = self.free.take(len)?;
        self.used += len;
        self.most = self.most.max(self.used);
        if array {
            self.arrays += 1;
            self.array_bytes += len;
        } else {
            self.copies += 1;
            self.copy_bytes += len;
            self.triangles += triangles;
        }
        Some(Range { at, len, triangles, array, span: None })
    }

    /// `r`'s bytes free again, joined with the free ranges beside them.
    fn give(&mut self, r: &Range) {
        self.free.give(r.at, r.len);
        self.used -= r.len;
        if r.array {
            self.arrays -= 1;
            self.array_bytes -= r.len;
        } else {
            self.copies -= 1;
            self.copy_bytes -= r.len;
            self.triangles -= r.triangles;
        }
    }
}

static POOL: Mutex<Option<Pool>> = Mutex::new(None);

/// The pool's ranges (taken inside [`map`]'s lock where both are held, never the reverse; the
/// reserved pool's lock, `crate::sparse`, is taken after this one, never before).
fn ranges() -> std::sync::MutexGuard<'static, Option<Pool>> {
    POOL.lock().unwrap_or_else(|e| e.into_inner())
}

/// A range of `len` bytes (on 16), or `None` when the pool has no room. In a reserved pool the
/// range takes the span of its bytes now (memory for its chunks that have none): where no heap
/// memory can be had it is refused as with no room.
fn allocate(len: u64, triangles: u64, array: bool) -> Option<Arc<Range>> {
    let len = len.max(16).next_multiple_of(16);
    let (taken, sparse) = {
        let mut p = ranges();
        let p = p.as_mut()?;
        (p.take(len, triangles, array), p.sparse.clone())
    };
    // (a range refused here drops, outside the pool's lock, and gives its bytes back)
    let r = taken.and_then(|mut r| {
        if let Some(s) = &sparse {
            r.span = Some(s.span(r.at, r.len)?);
        }
        Some(Arc::new(r))
    });
    if r.is_none() {
        POS[if array { X_ARRAYS_REFUSED } else { X_REFUSED }].fetch_add(1, Ordering::Relaxed);
    }
    r
}

/// The triangles of a geometry as the host builds it (D3D12's primitive indices run below it).
fn triangles_of(d: &D3D12_RAYTRACING_GEOMETRY_DESC) -> u32 {
    // SAFETY: triangle descriptions (`geometry` makes only those).
    let t = unsafe { d.Anonymous.Triangles };
    if t.VertexCount == 0 || t.VertexBuffer.StartAddress == 0 {
        0
    } else if t.IndexFormat == DXGI_FORMAT_UNKNOWN {
        t.VertexCount / 3
    } else {
        t.IndexCount / 3
    }
}

/// The bytes of a copy of `geometries`, with their triangles.
fn copy_len(geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> (u64, u64) {
    let triangles: u64 = geometries.iter().map(|g| u64::from(triangles_of(g))).sum();
    (4 * (geometries.len() as u64 + 2) + 36 * triangles, triangles)
}

/// Positions' counts ([`POS`]): copies written (and of them in their own range again), their
/// triangles, copies refused (no room), copies of a copy, instance arrays written, arrays
/// refused (no room: the top level gets no host structure), and (diagnostics builds, counted
/// on the CPU from the instance descriptions the call read) instances whose bottom level has a
/// copy and instances whose bottom level has a host structure without one.
const X_WRITTEN: usize = 0;
const X_IN_PLACE: usize = 1;
const X_TRIANGLES: usize = 2;
const X_REFUSED: usize = 3;
const X_COPIED: usize = 4;
const X_ARRAYS: usize = 5;
const X_ARRAYS_REFUSED: usize = 6;
#[cfg(feature = "diagnostics")]
const X_WITH: usize = 7;
#[cfg(feature = "diagnostics")]
const X_WITHOUT: usize = 8;
/// Instance arrays made anew at another place for a top level that had one ([`instance_array`]).
const X_ARRAYS_MOVED: usize = 9;
static POS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

/// The empty top level, built on a list of ours and run now.
fn make_empty(host: &'static crate::host::Host, device: &ID3D12Device5) -> Option<ID3D12Resource> {
    let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        ..Default::default()
    };
    let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: plain inputs, no descriptions.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info) };
    let structure = buffer(
        info.ResultDataMaxSizeInBytes,
        D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        "ray tracing structure",
    )?;
    let scratch =
        buffer(info.ScratchDataSizeInBytes.max(256), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing scratch")?;
    crate::host::name(&structure, || "host ray tracing: the empty top level".into());
    let list = host.new_list().ok()?;
    let l4 = list.list.cast::<ID3D12GraphicsCommandList4>().ok()?;
    // SAFETY: an open list of ours and live buffers.
    unsafe {
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: structure.GetGPUVirtualAddress(),
            Inputs: inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
        };
        l4.BuildRaytracingAccelerationStructure(&desc, None);
    }
    list.keep(&scratch);
    list.close();
    host.execute(&[&list]);
    Some(structure)
}

/// A device-local buffer that shaders may write, starting in `state`; `what` it is for, as
/// `crate::host::note_buffer` logs it. Counted as ray tracing's (`crate::hostmem`): every
/// caller is.
#[track_caller]
fn buffer(size: u64, state: D3D12_RESOURCE_STATES, what: &'static str) -> Option<ID3D12Resource> {
    let host = host()?;
    // A piece of a heap of ours (`crate::heaps`): a build writes its
    // structure and uses its scratch as it likes, and the decoded inputs and
    // instance arrays are written before the build reads them.
    if let Some(made) = crate::heaps::buffer(
        &host.device,
        crate::heaps::Kind::Card,
        crate::hostmem::Pool::RayTracing,
        size.max(256).next_multiple_of(256),
        state,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    ) {
        crate::host::note_buffer(what, &made, size);
        return Some(made);
    }
    crate::made::at(what, size);
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(256).next_multiple_of(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a buffer.
    let r = unsafe {
        host.device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)
    };
    match r {
        Ok(()) => made.inspect(|b| {
            crate::hostmem::committed(crate::hostmem::Pool::RayTracing, &heap, b);
            crate::host::note_buffer(what, b, size);
        }),
        Err(e) => {
            C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
            tracing::warn!(error = %e, size, "host ray tracing: no buffer");
            None
        }
    }
}

// ---- counts ----

static TIER: AtomicU64 = AtomicU64::new(0);

const C_BUILDS: usize = 0;
const C_UPDATES: usize = 1;
const C_REHYDRATES: usize = 2;
const C_COPIES: usize = 3;
const C_UPDATE_WITHOUT: usize = 4;
const C_TOPS: usize = 5;
const C_FREED: usize = 6;
const C_FREED_OTHER: usize = 7;
const C_COPY_WITHOUT: usize = 8;
const C_NO_MEMORY: usize = 9;
const C_NO_LIST: usize = 10;
const C_IN_PLACE: usize = 11;
const C_DECODED: usize = 12;
/// Geometries of vertex format 16 decoded, and their vertices.
const C_POSITIONS: usize = 13;
const C_POSITION_VERTICES: usize = 14;
/// The title's build, rehydrate and copy calls.
const C_CALL_BUILDS: usize = 15;
const C_CALL_REHYDRATES: usize = 16;
const C_CALL_COPIES: usize = 17;
/// Copies in the compacting mode made as host compactions, and their bytes before
/// and after; such copies made as clones because the source was built without
/// ALLOW_COMPACTION, or because its compacted size was not read back yet; copies of a mode
/// other than clone and compact (made as clones).
const C_COMPACTED: usize = 18;
const C_COMPACTED_FROM: usize = 19;
const C_COMPACTED_TO: usize = 20;
const C_COMPACT_UNFLAGGED: usize = 21;
const C_COMPACT_UNREAD: usize = 22;
const C_COPY_OTHER_MODE: usize = 23;
/// The title's post-build asks for a compacted size, the ones given (copied into
/// its destination), the ones of a structure built without ALLOW_COMPACTION, the ones whose
/// destination has no copy the title reads back (none, the GPU's own memory, a buffer
/// object's upload); asks of another info type.
const C_POST_ASKED: usize = 24;
const C_POST_GIVEN: usize = 25;
const C_POST_UNFLAGGED: usize = 26;
const C_POST_NO_COPY: usize = 27;
const C_POST_OTHER_TYPE: usize = 28;
/// Compacted-size asks of a structure built with ALLOW_COMPACTION whose call's
/// post-build buffer could not be made.
const C_POST_NO_BUFFER: usize = 29;
/// Geometry transforms put in lists' upload memory at the title's call ([`place_transforms`]).
const C_TRANSFORMS: usize = 30;
/// The title's prebuilds answered with the host's sizes, of a bottom level and of a top level;
/// answered by the console library (no host ray tracing); given a stream description.
const C_PREBUILD_BOTTOM: usize = 31;
const C_PREBUILD_TOP: usize = 32;
const C_PREBUILD_CONSOLE: usize = 33;
const C_PREBUILD_STREAM: usize = 34;
/// Structures ended with the streamed memory their title address lies in ([`released`]), and
/// of them those that lay in no [`Slab`] (made by no rehydrate: none is expected there);
/// rehydrates at an address where a structure stands ([`rehydrated`]); instances of a top-level
/// build naming a structure ended with its memory (diagnostics builds, [`count_instances`]);
/// [`Slab`]s made and released.
const C_ENDED_WITH_MEMORY: usize = 35;
const C_ENDED_UNLEASED: usize = 36;
const C_REHYDRATE_OVER: usize = 37;
#[cfg(feature = "diagnostics")]
const C_NAMED_ENDED: usize = 38;
const C_SLABS_MADE: usize = 39;
const C_SLABS_RELEASED: usize = 40;
/// The title's structure memory ([`block`], [`freed`]): blocks made as host buffers,
/// released at the title's free, made by the title's own function (no buffer could be made);
/// builds and copies refused because the host's size is larger than the range the title gave
/// them, and because their address is in no range the title handed out of a block of ours;
/// frees of an address that is neither a range the arena handed out nor a block; buffers kept
/// aside for meeting streamed memory's range.
const C_BLOCKS_MADE: usize = 41;
const C_BLOCKS_RELEASED: usize = 42;
const C_BLOCKS_TITLE: usize = 43;
const C_LARGER: usize = 44;
const C_UNPLACED: usize = 45;
const C_FREED_NEITHER: usize = 46;
const C_ASIDE: usize = 47;
/// Builds refused for their scratch ([`title_scratch`]): the description names none, the
/// address is in no memory the card owns, the range is smaller than the host's need, the host
/// address is not on 256 bytes.
const C_SCRATCH_NONE: usize = 48;
const C_SCRATCH_NOT_OWNED: usize = 49;
const C_SCRATCH_SHORT: usize = 50;
const C_SCRATCH_UNALIGNED: usize = 51;
/// Updates of a structure whose update before left another compacted size than its full
/// build's ([`Structure::resized`]).
const C_UPDATE_RESIZED: usize = 52;
/// Refusals of a build by [`Refusal`], from here; then prebuilds answered 0, by [`Refusal`],
/// from [`C_PREBUILD_ZERO`].
const C_REFUSED: usize = 53;
/// Structure buffers made before streamed memory's range was reserved that meet it
/// ([`window_opened`]; a total, not a count since the last report).
static MET_AT_OPEN: AtomicU64 = AtomicU64::new(0);
const C_PREBUILD_ZERO: usize = C_REFUSED + Refusal::ALL.len();
static C: [AtomicU64; C_PREBUILD_ZERO + Refusal::ALL.len()] = [const { AtomicU64::new(0) }; C_PREBUILD_ZERO + Refusal::ALL.len()];

/// Build flags seen since the start, by kind: top levels, bottom levels built or updated,
/// rehydrates (OR of every job's flags), for [`profile_report`].
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
static SEEN_FLAGS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Per program of the site table (`caipi_shader::emit::sites::program`): its structure
/// views bound to a host top level, to the empty one, its dispatches dropped before the host
/// side was ready, and its dispatches bound with its walks.
const P_BOUND_HOST: usize = 0;
const P_BOUND_EMPTY: usize = 1;
const P_DROPPED: usize = 2;
const P_WALKS_BOUND: usize = 3;
static P: [[AtomicU64; 4]; caipi_shader::emit::sites::PROGRAMS] =
    [const { [const { AtomicU64::new(0) }; 4] }; caipi_shader::emit::sites::PROGRAMS];

/// The same counts (the first three) for each program outside the table whose structure
/// views its replacement declares (`shader_replace`, `<hash>.<stage>.views`), by hash, since
/// the last report.
#[cfg(feature = "diagnostics")]
static DECLARED: Mutex<Vec<(String, [u64; 3])>> = Mutex::new(Vec::new());

/// Counts `what` for the program with this hash (as logs name it): in [`P`] if it is in the
/// table, else (diagnostics builds) in [`DECLARED`]: a structure slot outside the table is
/// one a replacement declares.
fn count(hash: &str, what: usize) {
    if let Some(k) = u64::from_str_radix(hash, 16).ok().and_then(caipi_shader::emit::sites::program) {
        P[k][what].fetch_add(1, Ordering::Relaxed);
        return;
    }
    #[cfg(feature = "diagnostics")]
    if what < 3 {
        let mut d = DECLARED.lock().unwrap_or_else(|e| e.into_inner());
        match d.iter_mut().find(|e| e.0 == hash) {
            Some(e) => e.1[what] += 1,
            None => {
                let mut n = [0; 3];
                n[what] = 1;
                d.push((hash.to_owned(), n));
            }
        }
    }
}
/// Bytes of the layer's own scratch (a rehydrate call's builds) of one call, the most.
static SCRATCH_MOST: AtomicU64 = AtomicU64::new(0);

/// Why a structure gets no host structure. Those [`header`] and [`describe`] find (a format, a
/// stride, procedural, the layout, a description that cannot be read) are of the description
/// alone, and the prebuild answers 0 for them; the others only a build's buffers show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    VertexFormat,
    IndexFormat,
    /// A stride that is not a multiple of the vertex format's component (the description), or
    /// a buffer's host address that is not on its element's size (the build).
    Alignment,
    /// A vertex, index or instance buffer with no host copy.
    NoCopy,
    Procedural,
    /// Descriptions through an array of pointers.
    Layout,
    /// A description that cannot be read.
    Unreadable,
    /// Vertex format 16 whose header (the 32 bytes before the vertex buffer) is not readable
    /// title memory.
    Header,
}

impl Refusal {
    const ALL: [Refusal; 8] = [
        Refusal::VertexFormat,
        Refusal::IndexFormat,
        Refusal::Alignment,
        Refusal::NoCopy,
        Refusal::Procedural,
        Refusal::Layout,
        Refusal::Unreadable,
        Refusal::Header,
    ];

    #[cfg(feature = "diagnostics")]
    fn name(self) -> &'static str {
        match self {
            Refusal::VertexFormat => "vertex format",
            Refusal::IndexFormat => "index format",
            Refusal::Alignment => "alignment",
            Refusal::NoCopy => "no host copy",
            Refusal::Procedural => "procedural",
            Refusal::Layout => "array of pointers",
            Refusal::Unreadable => "unreadable",
            Refusal::Header => "format 16 header",
        }
    }

    fn index(self) -> usize {
        Refusal::ALL.iter().position(|r| *r == self).unwrap_or(0)
    }

    /// A build refused.
    fn count(self) {
        C[C_REFUSED + self.index()].fetch_add(1, Ordering::Relaxed);
    }

    /// A prebuild answered 0.
    fn zero(self) {
        C[C_PREBUILD_ZERO + self.index()].fetch_add(1, Ordering::Relaxed);
    }
}

// ---- the map ----

/// The layer's record of a host structure, by its name in [`MAP`].
struct Structure {
    /// The buffer it lies in: the [`Block`] of the title's structure memory its name lies in, or
    /// its [`Slab`]'s ([`lease`](Structure::lease)).
    resource: ID3D12Resource,
    /// Its card address: its name for one the title allocates, its range's for a prebuilt one.
    gpu: u64,
    /// The host's size of it.
    size: u64,
    /// Its range of a [`Slab`]: a prebuilt structure's (made by a rehydrate). `None`: one the
    /// title allocates.
    lease: Option<Arc<Lease>>,
    /// One the title allocates in a reserved [`Block`]: the span of its bytes ([`placed`]), held
    /// by the record, the top levels built over it ([`Holds`]) and every list and heap slot that
    /// names it. `None` in a slab or a block made whole.
    span: Option<Arc<Span>>,
    top: bool,
    /// Built with `ALLOW_UPDATE`.
    updatable: bool,
    /// Host build flags (without `PERFORM_UPDATE`) used when this structure was built,
    /// checked before permitting an in-place `PERFORM_UPDATE`.
    build_flags: u32,
    /// Stable signature of the geometry/instance layout used when this structure was built,
    /// checked before permitting an in-place `PERFORM_UPDATE`.
    geom_sig: u64,
    /// Cached `UpdateScratchDataSizeInBytes` from the full build so compatible
    /// in-place updates skip calling `GetRaytracingAccelerationStructurePrebuildInfo`.
    update_scratch: u64,
    /// Frame number when this structure last had a full (non-update) build,
    /// used by `CAIPI_RT_REUSE` to force a real rebuild every 240 frames.
    built_frame: u64,
    /// A top level: the bottom levels alive when it was built (what its instances may name).
    holds: Option<Arc<Holds>>,
    /// A bottom level's copy of its positions, a top level's instance
    /// array (none for a bottom level whose copy was refused, or with no triangles).
    range: Option<Arc<Range>>,
    /// A top level: the copies of the bottom levels alive when it was built.
    ranges: Option<Arc<Vec<Arc<Range>>>>,
    /// Built with `ALLOW_COMPACTION` (a clone keeps the flag; a compacted structure is not
    /// compacted again).
    compactable: bool,
    /// Where the card writes the compacted size of the full build it stands on (a [`PostBuild`]
    /// and its qword), kept through its updates: the size the title is given (only a full build
    /// asks) and sizes a compaction copy's destination from.
    compacted: Option<(Arc<PostBuild>, u32)>,
    /// An updated structure: where the card writes its newest update's compacted size.
    updated: Option<(Arc<PostBuild>, u32)>,
    /// A rehydrate's: the [`fingerprint`] of what its build read. `None` for any other (a
    /// build, an update or a copy at its name replaces the record, so a structure the title
    /// changed after its rehydrate has none).
    rehydrated: Option<[u8; 32]>,
    /// A top level built from instances: what its build read ([`TopKey`]), for the next build at
    /// its name ([`top_repeat`]). `None` for any other (anything else recorded at its name
    /// replaces the record).
    top_key: Option<TopKey>,
}

impl Structure {
    /// The qword of `slot` as the card wrote it; 0 until then (volatile: written behind the
    /// CPU's back).
    fn qword(slot: &(Arc<PostBuild>, u32)) -> u64 {
        // SAFETY: the mapping of a buffer of at least `slot + 1` qwords, alive while `post` is;
        // the card writes it whole.
        unsafe { std::ptr::read_volatile(slot.0.data.cast::<u64>().add(slot.1 as usize)) }
    }

    /// The size a compaction copy recorded now compacts it to, if the card has written it: not
    /// 0 and no more than the structure. The copy reads the structure as its newest update left
    /// it: that update's compacted size once the card has run the update, else its full
    /// build's. The title compacts two fills after the build and updates the structure every
    /// fill in between, so the copy is recorded before the card has run the last update; the
    /// build's size is written whenever the title has read it (its readback is that qword, put
    /// into title memory after the list that wrote it has run, [`size_copied`]). D3D12 keeps an
    /// update's bytes ("the memory requirement for the output acceleration structure is the
    /// same as in the input") and does not say an update keeps the compacted size; the title
    /// takes it to, sizing the copy's destination from the build's. An update's size, written,
    /// that is larger than that range refuses the copy, counted ([`placed`]); one the card
    /// writes after the copy's recording is not seen here, and the card's copy takes that size:
    /// whether updates change it at all is counted ([`Structure::resized`]).
    fn compacted_size(&self) -> Option<u64> {
        let n = [&self.updated, &self.compacted].into_iter().flatten().map(Self::qword).find(|&n| n != 0)?;
        (n <= self.size).then_some(n)
    }

    /// Its newest update's compacted size, written, is not its full build's.
    fn resized(&self) -> bool {
        let written = |slot: &Option<(Arc<PostBuild>, u32)>| slot.as_ref().map(Self::qword).filter(|&n| n != 0);
        matches!((written(&self.updated), written(&self.compacted)), (Some(update), Some(build)) if update != build)
    }
}

/// A layer buffer the host builds of one call write their compacted sizes into
/// (D3D12 post-build information), a qword a structure built with `ALLOW_COMPACTION`: mapped,
/// zero until the card has written it. Held by the structures whose sizes it has (read at a
/// compaction copy) and by the list that writes it.
struct PostBuild {
    resource: ID3D12Resource,
    data: *mut u8,
}

// SAFETY: D3D12 objects are free-threaded; `data` is a persistent mapping only read.
unsafe impl Send for PostBuild {}
// SAFETY: as above.
unsafe impl Sync for PostBuild {}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Structure {}

/// The host structures by name, in address order: a card address in a [`Block`] for one the
/// title allocates, a title address of streamed memory for a prebuilt one (the two never meet:
/// [`structure_buffer`]). A range of streamed memory taken back finds the prebuilt structures
/// named in it ([`released`]); a block released, the structures in it ([`freed`]).
static MAP: std::sync::RwLock<Option<BTreeMap<u64, Structure>>> = std::sync::RwLock::new(None);

/// The last answer of each post-build slot of the title's staging buffer (its
/// address): the layer buffer holding the compacted size and where in its mapping. The title
/// numbers the slots from 0 in every build call, so at most its per-call limit of them exist.
static SLOTS: Mutex<BTreeMap<u64, (Arc<PostBuild>, usize)>> = Mutex::new(BTreeMap::new());

/// The title copies `len` bytes from `from` to `to` on `l` (its `CopyBufferRegion`). True if
/// `from` is a post-build slot the host answered ([`give_sizes`]): the title's copy of a
/// compacted size into the entry's readback buffer, which its CPU reads through `Map`
/// (`tex_readback_first_qword_q`). The host's size is stored at `to` when this list has run, in
/// place of the copy (the slot's bytes in title memory are not the answer when the copy is
/// recorded).
pub(crate) fn size_copied(l: &HostList, to: usize, from: usize, len: u64) -> bool {
    if len != 8 {
        return false;
    }
    let Some((post, at)) = SLOTS.lock().unwrap_or_else(|e| e.into_inner()).get(&(from as u64)).cloned() else {
        return false;
    };
    l.defer_write(to as *mut u8, crate::queue::Written::Mapped(at), 8);
    l.hold(Box::new(post));
    C[C_POST_GIVEN].fetch_add(1, Ordering::Relaxed);
    true
}

fn map() -> std::sync::RwLockWriteGuard<'static, Option<BTreeMap<u64, Structure>>> {
    MAP.write().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn map_read() -> std::sync::RwLockReadGuard<'static, Option<BTreeMap<u64, Structure>>> {
    MAP.read().unwrap_or_else(|e| e.into_inner())
}

/// Changes of what a top level's instance pass reads of the bottom levels in [`MAP`] (their
/// name, card address, buffer and copy), counted under the map's lock: [`live`] makes its
/// table again only after one.
static BOTTOMS: AtomicU64 = AtomicU64::new(1);

/// Recordings that write a bottom level's bytes on the card (a build, an update, a rehydrate, a
/// copy), counted when recorded: a top level built since then may have other bounds of its
/// bottom levels ([`top_repeat`]).
static BOTTOM_WRITES: AtomicU64 = AtomicU64::new(1);

/// What a top level's build read, for `CAIPI_RT_TLAS_DEDUP` ([`top_repeat`]): the list it was
/// recorded on ([`HostList::refresh_key`]: its number and refresh epoch) and the list's steps
/// then ([`HostList::steps_len`]), the host copy of its instances (pointer) and their title
/// address, its instance count and title flags, the bottom levels' table it was built over (its
/// [`Holds`], pointer: the structure holds it), its instance array (pointer: held too), the count
/// of [`BOTTOM_WRITES`] then, and the buffer (pointer) and address it was built at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct TopKey {
    list: (u64, u64),
    steps: usize,
    copy: usize,
    at: u64,
    count: u32,
    flags: u32,
    holds: usize,
    array: usize,
    bottoms: u64,
    block: usize,
    gpu: u64,
}

/// The [`TopKey`] of top-level `job` built over `holds` into `array`, at `gpu` in `block`; `None`
/// for one with no instances or no copy of them, or an update.
#[allow(clippy::too_many_arguments)]
fn top_key(
    job: &Job,
    list: (u64, u64),
    steps: usize,
    holds: &Arc<Holds>,
    array: &Arc<Range>,
    bottoms: u64,
    block: &ID3D12Resource,
    gpu: u64,
) -> Option<TopKey> {
    if !job.top || job.count == 0 || job.flags & 0x20 != 0 {
        return None;
    }
    let (copy, at) = job.instance_copy.as_ref()?;
    Some(TopKey {
        list,
        steps,
        copy: Arc::as_ptr(copy) as usize,
        at: *at,
        count: job.count,
        flags: job.flags,
        holds: Arc::as_ptr(holds) as usize,
        array: Arc::as_ptr(array) as usize,
        bottoms,
        block: block.as_raw() as usize,
        gpu,
    })
}

/// A top-level build against the last one at its name ([`top_repeat`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Repeat {
    /// Other inputs, or no record of the last build.
    No,
    /// The same inputs named (instances at the same address of the same copy, count, flags, the
    /// same bottom levels' table and array, no bottom level written since, the same place), but
    /// not provably the same bytes: another recording, or something may have written them.
    Same,
    /// Provably the same build: as `Same`, on the same list with no reset, no title copy or
    /// host work that may write title memory between ([`HostList::refresh_key`]), no shader
    /// write of the instances' bytes declared since, and their copy one whose bytes come from
    /// title memory with no shader writes in flight. Its result is the structure standing.
    Identical,
}

/// Top-level builds per frame that [`top_repeat`] found `Same`, `Identical`, and skipped
/// (`CAIPI_RT_TLAS_DEDUP`).
static TOP_REPEATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The build `now` against `last`, the last build at its name ([`Repeat`]). `written_since`: whether
/// a shader write of the instances' bytes was declared on the list since a mark of its steps;
/// `quiet`: the instances' copy holds title memory's bytes (not memory the card owns) and no
/// submission in flight may write it. Within one recording, with no title copy or host work
/// between, the instances' bytes in the copy are those of the list's submission for both
/// builds (a list's refreshes are done when it is submitted); with the same table of bottom
/// levels and none of them written since, the build reads the same bytes and makes the same
/// structure, at the same place, which nothing else wrote since (anything recorded at the name
/// replaces the record of `last`).
fn top_repeat(last: Option<&TopKey>, now: &TopKey, written_since: impl FnOnce(usize) -> bool, quiet: bool) -> Repeat {
    let Some(last) = last else { return Repeat::No };
    let named = |k: &TopKey| (k.copy, k.at, k.count, k.flags, k.holds, k.array, k.bottoms, k.block, k.gpu);
    if named(last) != named(now) {
        return Repeat::No;
    }
    if last.list != now.list || !quiet || written_since(last.steps) {
        return Repeat::Same;
    }
    Repeat::Identical
}

/// What the instance pass reads of a bottom level, with the chunks of its span (what a top
/// level built over it holds of its memory); `None` for a top level.
#[allow(clippy::type_complexity)]
fn bottom(s: &Structure) -> Option<(u64, usize, usize, Option<(u64, u32, u32)>)> {
    use windows::core::Interface;
    (!s.top).then(|| {
        (
            s.gpu,
            s.resource.as_raw() as usize,
            s.range.as_ref().map_or(0, |r| Arc::as_ptr(r) as usize),
            s.span.as_ref().map(|p| p.chunks()),
        )
    })
}

/// Maps `s` at `at`.
fn put(m: &mut BTreeMap<u64, Structure>, at: u64, s: Structure) {
    let new = bottom(&s);
    let top = s.top;
    #[cfg(feature = "diagnostics")]
    with(&ENDED, |e| e.remove(&at));
    let old = m.insert(at, s);
    if new != old.as_ref().and_then(bottom) {
        BOTTOMS.fetch_add(1, Ordering::Relaxed);
    }
    if top || old.as_ref().is_some_and(|o| o.top) {
        // (a top level built from instances is kept again after this, [`record_jobs`]; a
        // bottom level's write is told by its caller, [`kept_rewritten`])
        kept_forget(at);
    }
    if let Some(old) = &old {
        retiring(old);
    }
}

/// Takes the structure mapped at `at` out.
fn gone(m: &mut BTreeMap<u64, Structure>, at: u64) -> Option<Structure> {
    let old = m.remove(&at);
    if old.as_ref().is_some_and(|s| !s.top) {
        BOTTOMS.fetch_add(1, Ordering::Relaxed);
        kept_rewritten(at);
    } else if old.is_some() {
        kept_forget(at);
    }
    if let Some(old) = &old {
        retiring(old);
    }
    old
}

/// What a structure taken out of the map, or replaced in it, holds: kept by the list a build
/// call planned at the call and recorded later was written down on ([`Rec`],
/// `CAIPI_RT_DEFER_RECORD`). That list's commands from before the call are translated after the
/// map changed, and bind what the map has then ([`structure`]); on the card they run before the
/// call's builds, and may trace the structure that stood before (its buffer, its range of a
/// slab, the bottom levels a top level holds), which this keeps until that list has run.
struct Retired {
    #[allow(dead_code)]
    resource: ID3D12Resource,
    #[allow(dead_code)]
    lease: Option<Arc<Lease>>,
    #[allow(dead_code)]
    span: Option<Arc<Span>>,
    #[allow(dead_code)]
    holds: Option<Arc<Holds>>,
    #[allow(dead_code)]
    range: Option<Arc<Range>>,
    #[allow(dead_code)]
    ranges: Option<Arc<Vec<Arc<Range>>>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Retired {}

thread_local! {
    /// While a build call is planned for a later recording ([`record`]): what the structures it
    /// takes out of the map or replaces hold ([`Retired`]).
    static RETIRING: std::cell::RefCell<Option<Vec<Retired>>> = const { std::cell::RefCell::new(None) };
}

/// Notes what `s`, out of the map now, holds, if a call planned here is recorded later.
fn retiring(s: &Structure) {
    RETIRING.with(|r| {
        if let Some(kept) = r.borrow_mut().as_mut() {
            kept.push(Retired {
                resource: s.resource.clone(),
                lease: s.lease.clone(),
                span: s.span.clone(),
                holds: s.holds.clone(),
                range: s.range.clone(),
                ranges: s.ranges.clone(),
            });
        }
    });
}

// ---- top levels kept between builds of their instances (`CAIPI_RT_TLAS_EVERY`) ----
//
// A top level the layer built from instances is kept ([`KEPT`]) with what its instances name.
// At the title's next build at its name, [`tlas_plan`] decides: the instances taken again (the
// instances pass and a full build, as without the switch), the standing structure updated in
// place over the host instances it was built from, or nothing recorded. Only when the title's
// instances name the same things at the same indices as the kept ones (InstanceID and mask,
// the hit-group contribution and flags, the bottom level), so whatever a program indexes by an
// instance's index, InstanceID or contribution is what it was, and only its transform lags.
// The title gives a bottom level's memory back only two fills after the last top level that
// names it (the module's notes): every build it asked for since the kept one named the kept
// one's bottom levels, so none of them was given back while the kept structure stands. A
// bottom level named that is written other than by an update, or ends, since (a full build,
// a rehydrate or a copy at its name, a free or a refusal) makes the next build a full one
// ([`kept_rewritten`]). D3D12: "A top-level acceleration structure must be rebuilt or updated
// before use whenever bottom-level acceleration structures it references are rebuilt or
// updated": with any bottom-level write recorded since, the kept structure is updated.
//
// Locks: [`KEPT`] is taken under the map's lock ([`put`], [`gone`]) and alone; the map is never
// taken while it is held.

/// The words of a top level's instances an index of it names things by, and what it was built
/// from, for [`tlas_plan`] (no D3D12 objects: the tests make it).
#[derive(Clone, Debug, PartialEq, Eq)]
struct KeptKey {
    /// Per instance, in order: dwords 12 to 15 of its title description (InstanceID and mask,
    /// contribution and flags, the bottom level's name).
    ids: Vec<[u32; 4]>,
    /// The bottom levels' names they give, sorted, each once.
    names: Vec<u64>,
    /// The title's flags and count of the build.
    flags: u32,
    count: u32,
    /// The frame of the build that took the instances.
    built: u64,
    /// [`BOTTOM_WRITES`] once its last build or update was planned.
    writes: u64,
    /// A bottom level named was written other than by an update, or ended, since.
    dirty: bool,
}

/// What an update of a kept top level reads and holds: the host instances its build's instances
/// pass wrote (never written again: a buffer of that build's own), and the bottom levels alive
/// then (what those instances may name, [`Holds`]) with their copies.
#[derive(Clone)]
struct KeptInstances {
    buffer: ID3D12Resource,
    holds: Arc<Holds>,
    ranges: Arc<Vec<Arc<Range>>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for KeptInstances {}
// SAFETY: as above.
unsafe impl Sync for KeptInstances {}

/// A kept top level: its [`KeptKey`], its [`KeptInstances`], and its record's instance array
/// (pointer): the record standing at its name is the one kept while its holds and array are
/// these.
struct Kept {
    key: KeptKey,
    instances: KeptInstances,
    array: usize,
}

/// The kept top levels by name.
static KEPT: Mutex<BTreeMap<u64, Kept>> = Mutex::new(BTreeMap::new());

fn kept() -> std::sync::MutexGuard<'static, BTreeMap<u64, Kept>> {
    KEPT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Top-level builds per frame by [`tlas_plan`]'s answer: not recorded, updated in place, built
/// in full for their frame or age, for other instances, for a bottom level rewritten or ended,
/// with nothing kept (first build, unreadable instances, another record at the name).
static KEPT_COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const K_SKIPPED: usize = 0;
const K_UPDATED: usize = 1;
const K_PHASE: usize = 2;
const K_CHANGED: usize = 3;
const K_DIRTY: usize = 4;
const K_NONE: usize = 5;

/// The record of a top level at `at` ends or is replaced: nothing kept stands for it.
fn kept_forget(at: u64) {
    if crate::perf_flags::rt_tlas_every() > 1 {
        kept().remove(&at);
    }
}

/// [`kept_rewritten`]'s names, the last [`KEPT_LOG_MOST`], with the count of all so far: a top
/// level taken out of [`KEPT`] while a call is planned, or kept anew by it, was not there to be
/// told (another thread, or this call's own builds after its plan); it is put back dirty if one
/// of its names is among those since ([`rewritten_since`]).
static KEPT_LOG: Mutex<(u64, std::collections::VecDeque<u64>)> = Mutex::new((0, std::collections::VecDeque::new()));
const KEPT_LOG_MOST: usize = 4096;

fn kept_log() -> std::sync::MutexGuard<'static, (u64, std::collections::VecDeque<u64>)> {
    KEPT_LOG.lock().unwrap_or_else(|e| e.into_inner())
}

/// [`KEPT_LOG`]'s count now.
fn kept_seq() -> u64 {
    kept_log().0
}

/// Whether a name of `names` (sorted) was rewritten since [`kept_seq`] was `seq`: true also when
/// more were than the log keeps.
fn rewritten_since(seq: u64, names: &[u64]) -> bool {
    let log = kept_log();
    let n = log.0.saturating_sub(seq);
    if n > log.1.len() as u64 {
        return true;
    }
    log.1.iter().rev().take(n as usize).any(|at| names.binary_search(at).is_ok())
}

/// The bottom level at `at` is written other than by an update, or ends: a kept top level that
/// names it is built in full next time.
fn kept_rewritten(at: u64) {
    if crate::perf_flags::rt_tlas_every() > 1 {
        {
            let mut log = kept_log();
            log.0 += 1;
            log.1.push_back(at);
            if log.1.len() > KEPT_LOG_MOST {
                log.1.pop_front();
            }
        }
        for k in kept().values_mut() {
            if k.key.names.binary_search(&at).is_ok() {
                k.key.dirty = true;
            }
        }
    }
}

/// [`tlas_plan`]'s answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TlasPlan {
    /// The instances taken again, a full build (the reason's count, [`KEPT_COUNTS`]).
    Build(usize),
    /// The standing structure updated in place over the kept host instances.
    Update,
    /// Nothing recorded: the standing structure is what a build would update it to.
    Skip,
}

/// What a top-level build at a kept name does (`CAIPI_RT_TLAS_EVERY=every`): `ids` the title's
/// instances' words now ([`KeptKey::ids`]), `flags` and `count` its own, `frame` now, `phase`
/// whether this is its frame to be built ([`tlas_phase`]), `writes` [`BOTTOM_WRITES`] now,
/// `rewritten` whether the call also writes a bottom level the kept one names.
#[allow(clippy::too_many_arguments)]
fn tlas_plan(
    kept: Option<&KeptKey>,
    ids: &[[u32; 4]],
    flags: u32,
    count: u32,
    frame: u64,
    every: u64,
    phase: bool,
    writes: u64,
    rewritten: bool,
) -> TlasPlan {
    let Some(k) = kept else { return TlasPlan::Build(K_NONE) };
    if k.count != count || k.flags != flags || k.ids.as_slice() != ids {
        return TlasPlan::Build(K_CHANGED);
    }
    if k.dirty || rewritten {
        return TlasPlan::Build(K_DIRTY);
    }
    let age = frame.saturating_sub(k.built);
    if age >= every || (age > 0 && phase) {
        return TlasPlan::Build(K_PHASE);
    }
    if writes == k.writes { TlasPlan::Skip } else { TlasPlan::Update }
}

/// Whether `frame` is the top level at `dest`'s frame to take its instances again: one in
/// `every`, the names spread over the frames.
fn tlas_phase(frame: u64, dest: u64, every: u64) -> bool {
    frame.wrapping_add((dest >> 8).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)).is_multiple_of(every.max(1))
}

/// The title's instance descriptions of top-level `job` (64 bytes each), read at the call into
/// `into`: the CPU writes them whole before the call (`gbuf_rtobj_create_instance_rings_q`'s
/// rings, `crate::wcheap`), which is what the build reads. False where they cannot be read.
fn read_instances(job: &Job, into: &mut Vec<[u32; 16]>) -> bool {
    let Some((_, at)) = &job.instance_copy else { return false };
    let n = job.count as usize;
    if n == 0 || n > 1 << 20 {
        return false;
    }
    into.clear();
    into.resize(n, [0; 16]);
    // SAFETY: plain data of `n * 64` bytes.
    let bytes = unsafe { std::slice::from_raw_parts_mut(into.as_mut_ptr().cast::<u8>(), n * 64) };
    crate::host::read_title(*at as *const u8, bytes)
}

/// [`KeptKey::ids`] and [`KeptKey::names`] of instance descriptions `descs`.
fn instance_ids(descs: &[[u32; 16]]) -> (Vec<[u32; 4]>, Vec<u64>) {
    let ids: Vec<[u32; 4]> = descs.iter().map(|d| [d[12], d[13], d[14], d[15]]).collect();
    let mut names: Vec<u64> =
        ids.iter().map(|w| u64::from(w[2]) | (u64::from(w[3]) << 32)).filter(|&n| n != 0).collect();
    names.sort_unstable();
    names.dedup();
    (ids, names)
}

// ---- small or far instances left out (`CAIPI_RT_INSTANCE_CULL`) ----

/// Instance passes per frame: with the cull, without it as the call also writes bottom levels
/// (their copies are written after the pass), without a camera; and of those with it, the eye
/// at the origin (the instances lie around it, not around the camera: a top level in the
/// camera's space).
static CULL_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const CU_CULLED: usize = 0;
const CU_BOTTOMS: usize = 1;
const CU_NO_CAMERA: usize = 2;
const CU_ORIGIN: usize = 3;

/// The camera's position for a top level's instance pass: the one the last upscaler dispatch
/// read (`crate::dlssfg`) if no more than 8 frames old, else the calling thread's viewport
/// record's; `None` without either.
fn camera_eye() -> Option<[f32; 3]> {
    let frame = crate::frame::current();
    crate::dlssfg::last_eye()
        .filter(|&(at, _)| frame.saturating_sub(at) <= 8)
        .map(|(_, eye)| eye)
        .or_else(crate::dlssfg::eye_here)
        .filter(|e| e.iter().all(|v| v.is_finite()))
}

/// The point distances are taken from, in the space of instances `descs`: the camera `camera`,
/// or the origin where the instances lie around the origin rather than around the camera (a
/// top level built in the camera's space). Up to 64 instances that name a bottom level, spread
/// over the array, are looked at: the origin where their mean distance from it is less than half
/// their mean distance from the camera.
fn eye_in_space(camera: [f32; 3], descs: &[[u32; 16]]) -> [f32; 3] {
    let named: Vec<&[u32; 16]> = descs.iter().filter(|d| d[14] != 0 || d[15] != 0).collect();
    if named.is_empty() {
        return camera;
    }
    let step = named.len().div_ceil(64);
    let (mut to_camera, mut to_origin, mut n) = (0.0f64, 0.0f64, 0u32);
    for d in named.iter().step_by(step) {
        let t = [d[3], d[7], d[11]].map(|w| f64::from(f32::from_bits(w)));
        if !t.iter().all(|v| v.is_finite()) {
            continue;
        }
        let c = [t[0] - f64::from(camera[0]), t[1] - f64::from(camera[1]), t[2] - f64::from(camera[2])];
        to_camera += (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt();
        to_origin += (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
        n += 1;
    }
    if n > 0 && to_origin < 0.5 * to_camera { [0.0; 3] } else { camera }
}

/// Appends bottom-level entries and their optional holds. The table and offsets have one
/// item per bottom level; the hold lists and ranges contain only present values.
fn live_parts<'a, I, B, L, S, R>(
    items: I,
    count: usize,
    buffer_key: impl Fn(&B) -> usize,
) -> (Vec<u64>, Vec<u32>, Vec<B>, Vec<L>, Vec<S>, Vec<R>)
where
    I: IntoIterator<
        Item = (
            bool,
            u64,
            u64,
            u32,
            &'a B,
            Option<&'a L>,
            Option<&'a S>,
            Option<&'a R>,
        ),
    >,
    B: Clone + 'a,
    L: Clone + 'a,
    S: Clone + 'a,
    R: Clone + 'a,
{
    let mut table = Vec::with_capacity(count * 2);
    let mut offsets = Vec::with_capacity(count);
    let mut seen_bufs: crate::host::FastSet<usize> = crate::host::FastSet::default();
    let mut buffers = Vec::with_capacity(32.min(count));
    let mut leases = Vec::with_capacity(count);
    let mut spans = Vec::with_capacity(count);
    let mut ranges = Vec::with_capacity(count);
    for (top, address, gpu, offset, buffer, lease, span, range) in items {
        if top {
            continue;
        }
        table.extend_from_slice(&[address, gpu]);
        offsets.push(offset);
        if seen_bufs.insert(buffer_key(buffer)) {
            buffers.push(buffer.clone());
        }
        if let Some(lease) = lease {
            leases.push(lease.clone());
        }
        if let Some(span) = span {
            spans.push(span.clone());
        }
        if let Some(range) = range {
            ranges.push(range.clone());
        }
    }
    (table, offsets, buffers, leases, spans, ranges)
}

/// The bottom levels alive, as a top level's instance pass reads them: the table of (name,
/// card address) in the order of the names (the two equal for a structure the title
/// allocates; the pass puts a prebuilt one's card address in place of its title address),
/// beside each entry the pool offset of its copy, what a top level built from the table holds
/// ([`Holds`]), and the copies' ranges.
struct Live {
    table: Vec<u64>,
    offsets: Vec<u32>,
    /// Persistent VRAM (`GPU_UPLOAD` ReBAR, with `UPLOAD` fallback) copy of
    /// `(resource, table_gpu, offsets_gpu)` written once per `BOTTOMS` change
    /// so every TLAS build avoids per-build CPU memcpy + PCIe binary search.
    gpu_table: Option<(ID3D12Resource, u64, u64)>,
    holds: Arc<Holds>,
    ranges: Arc<Vec<Arc<Range>>>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Live {}
// SAFETY: as above.
unsafe impl Sync for Live {}

/// [`Live`]s made, for the report.
static TABLES: AtomicU64 = AtomicU64::new(0);

/// The last [`Live`] made and the count of [`BOTTOMS`] it was made at.
static LIVE: Mutex<Option<(u64, Arc<Live>)>> = Mutex::new(None);

/// The bottom levels alive now ([`Live`]): the one made last while no bottom level changed
/// since, else made here (the map is locked for the reading of its entries only).
fn live() -> Arc<Live> {
    let mut kept = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let (at, table, offsets, buffers, leases, spans, ranges) = {
        let m = map_read();
        let at = BOTTOMS.load(Ordering::Relaxed);
        if let Some((made_at, live)) = kept.as_ref()
            && *made_at == at
        {
            return live.clone();
        }
        // Build the persistent arrays directly from the map, deduplicating slab
        // ID3D12Resources by raw COM pointer BEFORE cloning (avoids thousands of
        // redundant COM AddRef/Release per BLAS table rebuild).
        let count = m.as_ref().map_or(0, |m| m.values().filter(|s| !s.top).count());
        let items = m
            .as_ref()
            .into_iter()
            .flat_map(|m| m.iter())
            .map(|(&address, s)| {
                (
                    s.top,
                    address,
                    s.gpu,
                    s.range.as_ref().map_or(NONE, |r| r.at as u32),
                    &s.resource,
                    s.lease.as_ref(),
                    s.span.as_ref(),
                    s.range.as_ref(),
                )
            });
        let (table, offsets, buffers, leases, spans, ranges) =
            live_parts(items, count, |r| r.as_raw() as usize);
        (at, table, offsets, buffers, leases, spans, ranges)
    };
    let gpu_table = if crate::perf_flags::rt_vram_table()
        && let Some(h) = host()
    {
        let table_bytes = (table.len() as u64 * 8).max(16);
        let offsets_at = table_bytes.next_multiple_of(16);
        let offsets_bytes = (offsets.len() as u64 * 4).max(16);
        let total = offsets_at + offsets_bytes;
        h.card_mapped_upload_buffer(crate::hostmem::Pool::RayTracing, total)
            .or_else(|| h.upload_buffer(crate::hostmem::Pool::RayTracing, total))
            .map(|(buf, data)| {
                // SAFETY: `buf` is persistently mapped for `total` bytes and
                // immutable once published inside `Arc<Live>`.
                unsafe {
                    if !table.is_empty() {
                        std::ptr::copy_nonoverlapping(table.as_ptr().cast::<u8>(), data, table.len() * 8);
                    }
                    if !offsets.is_empty() {
                        std::ptr::copy_nonoverlapping(
                            offsets.as_ptr().cast::<u8>(),
                            data.add(offsets_at as usize),
                            offsets.len() * 4,
                        );
                    }
                    let base = buf.GetGPUVirtualAddress();
                    (buf, base, base + offsets_at)
                }
            })
    } else {
        None
    };
    let live = Arc::new(Live {
        table,
        offsets,
        gpu_table,
        ranges: Arc::new(ranges),
        holds: Arc::new(Holds { buffers, leases, spans }),
    });
    TABLES.fetch_add(1, Ordering::Relaxed);
    *kept = Some((at, live.clone()));
    live
}

/// What a top level holds of the bottom levels alive when it was built ([`Live`]): the buffers
/// they lie in, each once (the arena's [`Block`], the [`Slab`]s), the prebuilt ones'
/// ranges ([`Lease`]) and the spans of the others' bytes in a reserved block ([`Span`]), so
/// that no buffer a top level's instances may name is released, no slab range is another
/// structure's, and no chunk of a bottom level's memory is unmapped, while the top level stands
/// or a list that built or used it is not reset (a top-level build may read its bottom levels).
/// (A range of the arena is the title's to hand out again, by its own order.)
struct Holds {
    #[allow(dead_code)]
    buffers: Vec<ID3D12Resource>,
    #[allow(dead_code)]
    leases: Vec<Arc<Lease>>,
    #[allow(dead_code)]
    spans: Vec<Arc<Span>>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Holds {}
// SAFETY: as above.
unsafe impl Sync for Holds {}

/// What a top level holds, held by a list as one thing.
struct Held(#[allow(dead_code)] Arc<Holds>);
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Held {}

/// `list` keeps what a top level holds until it is reset: the set once, whatever its
/// length.
fn keep_holds(list: &HostList, holds: &Arc<Holds>) {
    if list.first(Arc::as_ptr(holds) as usize) {
        list.hold(Box::new(Held(holds.clone())));
    }
}

/// `list` keeps the span of a structure's bytes (if it has one) until it is reset: once.
fn keep_span(list: &HostList, span: &Option<Arc<Span>>) {
    if let Some(span) = span
        && list.first(Arc::as_ptr(span) as usize)
    {
        list.hold(Box::new(span.clone()));
    }
}

/// The record at `at` ends, as the title gives the memory there back (counted: a structure
/// was there, or none was).
fn end_at(at: u64) {
    let gone = map().as_mut().and_then(|m| gone(m, at));
    C[if gone.is_some() { C_FREED } else { C_FREED_OTHER }].fetch_add(1, Ordering::Relaxed);
    ended(at, gone);
}

/// The structure at `at`, taken out of the map, ends: the heap slots that show it stop, and the
/// diagnostics' records of it. Dropped here, with no lock of this module held: its buffer, and
/// its range of a [`Slab`], live on while a top level or a list holds them.
fn ended(at: u64, gone: Option<Structure>) {
    // The heap slots that show it keep it until the title writes them again.
    if let Some(old) = heap_slots().as_mut().and_then(|s| s.built.remove(&at)) {
        crate::host::retire(old);
    }
    #[cfg(feature = "diagnostics")]
    {
        with(&MADE, |m| m.remove(&at));
        with(&TOPS, |m| m.remove(&at));
    }
    drop(gone);
}

/// The streaming allocator takes back `[at, at + len)` of its arena (`crate::pager`, a block or
/// a small page's slots, beside `crate::pieces::released`): the structures named in it end, as
/// [`freed`] ends one. On the console a prebuilt structure is bytes of its resource's memory
/// and goes with it; the title frees none. A structure the title
/// allocates is named by a card address, which never lies in streamed memory's range
/// ([`structure_buffer`]), so only prebuilt ones are found here (any other is counted).
///
/// Called under the title's pager lock and the allocator's, from a title thread: this module's
/// locks are taken one at a time here ([`MAP`], then [`HEAP_SLOTS`], the diagnostics' maps, and
/// [`SLABS`] and the positions' pool as the structures drop), and no lock of this module is held
/// where the pager's are taken.
pub(crate) fn released(at: usize, len: usize) {
    if made().is_none() || len == 0 {
        return;
    }
    let (from, to) = (at as u64, at as u64 + len as u64);
    let ended_here: Vec<(u64, Structure)> = {
        let mut m = map();
        let Some(m) = m.as_mut() else { return };
        let names: Vec<u64> = m.range(from..to).map(|(&a, _)| a).collect();
        names.into_iter().filter_map(|a| gone(m, a).map(|s| (a, s))).collect()
    };
    for (name, s) in ended_here {
        C[C_ENDED_WITH_MEMORY].fetch_add(1, Ordering::Relaxed);
        if s.lease.is_none() {
            C[C_ENDED_UNLEASED].fetch_add(1, Ordering::Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        with(&ENDED, |e| e.insert(name, ()));
        ended(name, Some(s));
    }
}

/// The host GPU address of the top level a structure view names, for a translated query
/// (`draw.rs`): the host structure mapped at `title`, else our empty one; kept alive with
/// what it holds until `list` is reset. `None` before [`Ready`] is made: the dispatch is
/// dropped. Counted for the program `hash` (as logs name it), whose structure view `view`
/// (its slot: `sites::view_slot` for a program of the table, the `k` a replacement's
/// declaration gives otherwise) this is.
///
/// Beside it, from the same look-up, the address of that top level's instance array
/// ([`SLOT_INSTANCES`]): for the empty top level, or one with no instances, the pool's start
/// (a top level with no instances has no hit, so it is not read).
static DISABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Benchmark toggle from F10 / `CAIPI_DISABLE_RT`: when true, skips RT compute
/// dispatches, binds the empty TLAS on graphics ray queries, and skips BVH
/// builds so the user can measure FPS without Ray Tracing.
pub fn set_disabled(off: bool) {
    DISABLED.store(off, Ordering::Relaxed);
}

#[inline]
pub fn disabled() -> bool {
    DISABLED.load(Ordering::Relaxed)
}

pub(crate) fn structure(list: &HostList, title: Option<u64>, hash: &str, view: u32) -> Option<(u64, u64)> {
    #[cfg(feature = "diagnostics")]
    if let (Some(t), Some(k)) = (title, u64::from_str_radix(hash, 16).ok().and_then(caipi_shader::emit::sites::program)) {
        with(&BOUND_TOPS, |m| m.insert((k, view), t));
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = view;
    let ready = made();
    let Some(ready) = ready else {
        count(hash, P_DROPPED);
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                "host ray tracing: a program translated with ray queries is dispatched before the host side is ready \
                 (no builder call yet, the builder not hooked, or the tier refused): its dispatches are dropped until it is"
            );
        });
        return None;
    };
    let pool = ready.copies.gpu;
    if disabled() {
        list.keep(&ready.empty);
        count(hash, P_BOUND_EMPTY);
        return Some((ready.empty_gpu, pool));
    }
    if let Some(title) = title
        && let Some(s) = map_read().as_ref().and_then(|m| m.get(&title)).filter(|s| s.top)
    {
        list.keep(&s.resource);
        keep_span(list, &s.span);
        if let Some(holds) = &s.holds {
            keep_holds(list, holds);
        }
        if let Some(r) = &s.ranges {
            list.hold(Box::new(r.clone()));
        }
        let array = match &s.range {
            Some(r) => {
                list.hold(Box::new(r.clone()));
                pool + r.at
            }
            None => pool,
        };
        count(hash, P_BOUND_HOST);
        return Some((s.gpu, array));
    }
    list.keep(&ready.empty);
    count(hash, P_BOUND_EMPTY);
    Some((ready.empty_gpu, pool))
}

// ---- the prebuilt structures' buffers ----

/// The size of a [`Slab`]. Structures are ranges of it on 256 bytes, so a structure costs its
/// own bytes and not the 64 KiB a buffer of its own is placed on; one slab is one piece of a heap of
/// `crate::heaps` (made and released without the kernel's allocation). Not measured: the sizes
/// of the prebuilt structures alive (the report gives their bytes against the slabs').
const SLAB: u64 = 4 << 20;

/// The size of a [`Slab`] with `CAIPI_RT_SLAB_2MB` (off unless set): half of [`SLAB`], so a
/// slab left partly used holds at most half the bytes idle (meant for cards under 10 GB).
/// Structures over half of it
/// (1 MiB) then have a buffer of their own, placed on 64 KiB.
const SLAB_SMALL: u64 = 2 << 20;

/// [`SLAB`], or [`SLAB_SMALL`] with `CAIPI_RT_SLAB_2MB`.
fn slab_size() -> u64 {
    static SIZE: OnceLock<u64> = OnceLock::new();
    *SIZE.get_or_init(|| {
        let small = caipi_core::switch::on("CAIPI_RT_SLAB_2MB");
        if small {
            tracing::info!("host ray tracing: prebuilt structures in slabs of 2 MiB (CAIPI_RT_SLAB_2MB)");
        }
        if small { SLAB_SMALL } else { SLAB }
    })
}

/// A structure over this many bytes has a slab of its own, of its size: one over half a slab
/// would leave the rest of it to smaller ones only (as `crate::pieces` gives a piece over half
/// a large buffer a buffer of its own). Half of [`slab_size`].
fn slab_own() -> u64 {
    slab_size() / 2
}

/// A buffer of the layer's in the structures' state that prebuilt structures lie in, several to
/// it, each in a range on 256 bytes (D3D12's alignment of a structure's address) ([`Lease`]).
struct Slab {
    resource: ID3D12Resource,
    gpu: u64,
    len: u64,
    free: Runs,
    /// Bytes leased.
    used: u64,
}

/// The slabs by the order they were made in, which is the order a range is looked for in: the
/// oldest fill first, and the newest are the first to empty and go.
struct Slabs {
    by_id: BTreeMap<u64, Slab>,
    next: u64,
    /// Leases alive and their bytes, for the report.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    leases: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    leased: u64,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Slabs {}

static SLABS: Mutex<Slabs> = Mutex::new(Slabs { by_id: BTreeMap::new(), next: 0, leases: 0, leased: 0 });

fn slabs() -> std::sync::MutexGuard<'static, Slabs> {
    SLABS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A structure's range of a [`Slab`]: its bytes are free again when its last holder drops it.
/// The holders are the structure and every top level built while the structure was alive
/// ([`Holds`]), with the lists that built or bound such a top level until their reset. So a
/// range is another structure's only once no top level that could name the first stands or is
/// in a list not yet run: when the title takes a resource's memory back relative to the last
/// top level that named its structure was not read in the title, so the layer does not rest on
/// it (the positions' copies are held the same way, [`Range`]).
///
/// A slab whose last range is given back leaves [`SLABS`] and its buffer is let go once the
/// submissions in flight have run (`crate::host::retire`).
struct Lease {
    slab: u64,
    at: u64,
    len: u64,
    resource: ID3D12Resource,
    /// The range's card address.
    gpu: u64,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Lease {}

impl Lease {
    /// A range for a structure of `size` bytes: in the first slab with room, else in a new one;
    /// over [`slab_own`] bytes, a slab of its own. `None` when no buffer could be made (counted).
    fn take(size: u64) -> Option<Lease> {
        let len = size.max(1).next_multiple_of(256);
        let (slab, own) = (slab_size(), slab_own());
        let mut s = slabs();
        let found = if len > own {
            None
        } else {
            s.by_id.iter_mut().find_map(|(&id, b)| b.free.take(len).map(|at| (id, at)))
        };
        let (id, at) = match found {
            Some(f) => f,
            None => {
                let whole = if len > own { len } else { slab };
                let (resource, _) = structure_buffer(whole, "ray tracing prebuilt structures", false)?;
                crate::host::name(&resource, || "host ray tracing: prebuilt structures".into());
                // SAFETY: a live buffer.
                let gpu = unsafe { resource.GetGPUVirtualAddress() };
                let mut free = Runs::new(whole);
                let at = free.take(len)?;
                let id = s.next;
                s.next += 1;
                s.by_id.insert(id, Slab { resource, gpu, len: whole, free, used: 0 });
                C[C_SLABS_MADE].fetch_add(1, Ordering::Relaxed);
                (id, at)
            }
        };
        let b = s.by_id.get_mut(&id)?;
        b.used += len;
        let (resource, gpu) = (b.resource.clone(), b.gpu + at);
        s.leases += 1;
        s.leased += len;
        Some(Lease { slab: id, at, len, resource, gpu })
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let emptied = {
            let mut s = slabs();
            s.leases -= 1;
            s.leased -= self.len;
            match s.by_id.get_mut(&self.slab) {
                Some(b) => {
                    b.free.give(self.at, self.len);
                    b.used -= self.len;
                    if b.used == 0 { s.by_id.remove(&self.slab) } else { None }
                }
                None => None,
            }
        };
        if let Some(b) = emptied {
            C[C_SLABS_RELEASED].fetch_add(1, Ordering::Relaxed);
            crate::host::retire(b.resource);
        }
    }
}

/// The slabs now: (leases, their bytes, slabs, their bytes, slabs of one structure each).
#[cfg(feature = "diagnostics")]
fn slab_counts() -> (u64, u64, usize, u64, usize) {
    let s = slabs();
    let own = s.by_id.values().filter(|b| b.len != slab_size()).count();
    (s.leases, s.leased, s.by_id.len(), s.by_id.values().map(|b| b.len).sum(), own)
}

// ---- the title's structure memory ----
//
// Lock order: the title's arena lock (taken inside its size and owns entries, `crate::bvh`)
// is never taken while a lock of this module is held; [`BLOCKS`] is taken alone, or before
// [`MAP`]'s ([`range_at`] lets it go first; [`freed`] takes them one after the other); the
// slabs' lock ([`SLABS`]) is held while a structure buffer is made, which takes no other lock
// of this module. A structure dropped under [`MAP`]'s lock gives its range back ([`SLABS`], the
// positions' pool): those are taken after [`MAP`]'s there and never before it. [`HEAP_SLOTS`]'s
// is taken under [`MAP`]'s ([`Remake`], [`copied`]); [`MAP`]'s is never taken under it. The reserved
// buffers' lock (`crate::sparse`) comes after every lock of this module: a span is taken or
// dropped under any of them or none (a record, a range, what a top level holds or a heap slot
// shows dropped under its lock; [`placed`] takes one with [`BLOCKS`] let go), and that module
// takes none of this one's.

/// A block of structure memory the title asked for (`xmem_alloc_wc_256_or_break`): a host
/// buffer in the structures' state, named by its card address ([`BLOCKS`]). It is a reserved
/// buffer ([`Sparse`], chunks of [`BLOCK_CHUNK`]) mapped where structures lie ([`placed`]):
/// the title sizes the arena's block for all it may hold and a top level's for its capacity,
/// not its instance count, and a structure in it is named by its address there. Where a
/// reserved buffer cannot be made the block is made whole.
struct Block {
    resource: ID3D12Resource,
    /// The reserved buffer it is; `None` for a block made whole.
    sparse: Option<Arc<Sparse>>,
    /// The size the title asked for.
    len: u64,
    /// The buffer's bytes (the size on D3D12's or a heap piece's step, or on a reserved
    /// buffer's chunk).
    width: u64,
    /// The title's arena lies over it (seen when a build or copy was given a range of it).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    arena: bool,
}

/// The blocks alive by card address, and the addresses of blocks the title's own function made
/// where no buffer could be made (title memory: no structure is built there, and their free is
/// the title's).
struct Blocks {
    by_gpu: BTreeMap<u64, Block>,
    title: BTreeSet<u64>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Blocks {}

static BLOCKS: Mutex<Blocks> = Mutex::new(Blocks { by_gpu: BTreeMap::new(), title: BTreeSet::new() });

fn blocks() -> std::sync::MutexGuard<'static, Blocks> {
    BLOCKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Buffers made one after another that met streamed memory's range, at most, before the
/// making is given up (a block or slab then has no buffer).
const ASIDE_MOST: usize = 16;

/// A device-local buffer of `size` bytes in the structures' state (`what` it is for, as
/// [`buffer`] logs it) whose card range does not meet the address range of streamed memory
/// (`crate::pager::meets_window`): one that does is kept aside until another is made, then
/// released (never named by anything, it goes at once), so that the next is not the same
/// range again. A structure in such a buffer is named by its card address, a prebuilt one by
/// its address in streamed memory: so no name is both, and the title's window test on a top
/// level's view address (`xmem_bvh_tlas_srv_init_q`, which rebases an address inside window
/// A) is never true. With `reserved`, a reserved buffer ([`Sparse`], chunks of
/// [`BLOCK_CHUNK`]; its card range is its whole size, and one set aside costs no memory) where
/// one can be made, else a whole one. `None` when no buffer could be made, or every one tried
/// met the range.
fn structure_buffer(size: u64, what: &'static str, reserved: bool) -> Option<(ID3D12Resource, Option<Arc<Sparse>>)> {
    const STATE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE;
    let mut aside = Vec::new();
    loop {
        let sparse = if reserved { Sparse::new(size, BLOCK_CHUNK, STATE, Class::Structures) } else { None };
        let made = match sparse {
            Some(s) => {
                crate::host::note_buffer(what, s.resource(), size);
                (s.resource().clone(), Some(s))
            }
            None => {
                if reserved {
                    crate::sparse::whole(Class::Structures);
                }
                (buffer(size, STATE, what)?, None)
            }
        };
        // SAFETY: a live buffer.
        let (gpu, width) = unsafe { (made.0.GetGPUVirtualAddress(), made.0.GetDesc().Width) };
        if !crate::pager::meets_window(gpu, width) {
            return Some(made);
        }
        C[C_ASIDE].fetch_add(1, Ordering::Relaxed);
        if aside.len() >= ASIDE_MOST {
            tracing::warn!(
                tries = ASIDE_MOST + 1,
                size,
                "host ray tracing: every structure buffer made met streamed memory's address range; none is made"
            );
            return None;
        }
        aside.push(made);
    }
}

/// In place of `xmem_alloc_wc_256_or_break(size)`: a host buffer of `size` bytes in the
/// structures' state ([`structure_buffer`]), and its card address, the name the title uses for
/// the block from now on. The title's own function (`title`) makes it without host ray tracing
/// ([`ready`]), and where no buffer could be made: rather than a null the title breaks on,
/// title memory, in which every build is then refused as in no block of ours (counted, said
/// once), and whose free is the title's.
pub(crate) fn block(size: u64, title: impl FnOnce(u64) -> u64) -> u64 {
    if ready().is_none() {
        return title(size);
    }
    let Some((resource, sparse)) = structure_buffer(size, "ray tracing structure memory", true) else {
        C[C_BLOCKS_TITLE].fetch_add(1, Ordering::Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                size,
                "host ray tracing: no buffer for a block of the title's structure memory; the title's function makes it \
                 in title memory, and no structure is built in it"
            );
        });
        let at = title(size);
        if at != 0 {
            blocks().title.insert(at);
        }
        return at;
    };
    crate::host::name(&resource, || format!("host ray tracing: structure memory, {size} bytes"));
    // SAFETY: a live buffer.
    let (gpu, width) = unsafe { (resource.GetGPUVirtualAddress(), resource.GetDesc().Width) };
    blocks().by_gpu.insert(gpu, Block { resource, sparse, len: size, width, arena: false });
    C[C_BLOCKS_MADE].fetch_add(1, Ordering::Relaxed);
    tracing::trace!(at = format_args!("{gpu:#x}"), size, "host ray tracing: a block of the title's structure memory made");
    gpu
}

/// In place of `xmem_free_bvh(at)`: what the title gives back. True: the title's own function
/// runs after (it gives the address to the arena or the write-combined heap).
///
/// - A range the title's arena handed out (its owns entry, then its size entry not 0): the
///   record there ends, and the arena has the range back by the title's own free.
/// - A block of ours: the records in it end and its buffer is released once the submissions in
///   flight have run (`crate::host::retire`; a list or top level holding it keeps it until
///   then). The arena's block has the address of the first range the arena can hand out: the
///   arena's size entry tells them apart, 0 for its base when nothing is handed out there,
///   which is so whenever the title frees the block (at a re-creation after everything was
///   evicted, while the old arena is current; at the device's end, with the arena gone).
/// - A block the title's function made (no buffer): the title's.
/// - Anything else (no caller was found to pass one: a prebuilt entry's +0x20 is freed only
///   when the write-combined heap owns it, `xmem_bvh_deferred_free_list_flush_q`): counted,
///   its record (if any) ends, and the title's function does what it does with it.
///
/// Without host ray tracing nothing here was made, and the title's function runs.
pub(crate) fn freed(at: u64) -> bool {
    if at == 0 || made().is_none() {
        return true;
    }
    // The title's arena first: its entries take a lock of the title's.
    if crate::bvh::arena_handed_out(at).is_some_and(|n| n != 0) {
        end_at(at);
        arrays_end(at, 1);
        return true;
    }
    let (block, title) = {
        let mut b = blocks();
        match b.by_gpu.remove(&at) {
            Some(block) => (Some(block), false),
            None => (None, b.title.remove(&at)),
        }
    };
    if let Some(block) = block {
        let ended_here: Vec<(u64, Structure)> = {
            let mut m = map();
            m.as_mut().map_or_else(Vec::new, |m| {
                let names: Vec<u64> = m.range(at..at + block.len).map(|(&a, _)| a).collect();
                names.into_iter().filter_map(|a| gone(m, a).map(|s| (a, s))).collect()
            })
        };
        for (name, s) in ended_here {
            ended(name, Some(s));
        }
        arrays_end(at, block.len);
        C[C_BLOCKS_RELEASED].fetch_add(1, Ordering::Relaxed);
        // (a reserved block's memory goes once no span of it is left either)
        crate::host::retire((block.resource, block.sparse));
        return false;
    }
    if !title {
        C[C_FREED_NEITHER].fetch_add(1, Ordering::Relaxed);
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                "host ray tracing: the title frees structure memory at an address that is neither a range its arena \
                 handed out nor a block; the title's function frees it (the first 8 are said)"
            );
        }
        end_at(at);
        arrays_end(at, 1);
    }
    true
}

/// The block a structure the title allocated at `dest` lies in, and the size of the range the
/// title gave it: the arena's size entry for an address in the arena's block (0 for one it did
/// not hand out), the block's size for a block's own address, else 0; with the block's
/// reserved buffer and `dest`'s offset in it. `None`: in no block of ours. Calls the arena's
/// entries, which take a lock of the title's: with no lock of the layer held.
#[allow(clippy::type_complexity)]
fn range_at(dest: u64) -> Option<(ID3D12Resource, u64, Option<(Arc<Sparse>, u64)>)> {
    let arena_size = crate::bvh::arena_handed_out(dest);
    let in_arena = arena_size.is_some();
    let handed = arena_size.unwrap_or(0);
    let mut b = blocks();
    let (&base, block) = b.by_gpu.range_mut(..=dest).next_back()?;
    if dest >= base + block.len {
        return None;
    }
    let range = if in_arena {
        block.arena = true;
        handed
    } else if dest == base {
        block.len
    } else {
        0
    };
    Some((block.resource.clone(), range, block.sparse.clone().map(|s| (s, dest - base))))
}

/// Where a build or copy of the title's at `dest` goes: its block's buffer, when the host's
/// size `need` fits the range the title gave it ([`range_at`]), with the span of its `need`
/// bytes in a reserved block: taken here, so that they are mapped before the list that writes
/// them runs (a chunk is mapped before the first build into it: mapping a tile into an
/// acceleration structure invalidates its contents). Else refused, counted, and the record at
/// `dest` ends (the title's structure there is not built); refused too where no heap memory can
/// be had for the span (counted by `crate::sparse`). `what`: the kind of call, for the line.
/// With the block and the span, the range itself: a build is checked against it again where it
/// is recorded ([`build_room`], `CAIPI_RT_BUILD_BOUND`), with no lock of the title's taken there.
fn placed(dest: u64, need: u64, what: &'static str) -> Option<(ID3D12Resource, Option<Arc<Span>>, u64)> {
    let refuse = |why: Option<usize>| {
        if let Some(why) = why {
            C[why].fetch_add(1, Ordering::Relaxed);
        }
        map().as_mut().and_then(|m| gone(m, dest));
        None
    };
    match range_at(dest) {
        None | Some((_, 0, _)) => refuse(Some(C_UNPLACED)),
        Some((_, range, _)) if need > range => {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    at = format_args!("{dest:#x}"),
                    host = need,
                    range,
                    what,
                    "host ray tracing: a structure's host size is larger than the range the title gave it; refused \
                     (the first 8 are said)"
                );
            }
            refuse(Some(C_LARGER))
        }
        Some((block, range, None)) => Some((block, None, range)),
        Some((block, range, Some((sparse, at)))) => match sparse.span(at, need) {
            Some(span) => Some((block, Some(Arc::new(span)), range)),
            None => refuse(None),
        },
    }
}

/// Streamed memory's range `[base, base + len)` was reserved (`crate::pager::open`): a
/// structure buffer made before it, whose card range meets it, is counted and said (none is
/// expected: the title makes its structure memory after its pager's).
pub(crate) fn window_opened(base: u64, len: u64) {
    let meets = |gpu: u64, width: u64| gpu < base + len && base < gpu + width;
    let blocks = blocks().by_gpu.iter().filter(|(g, b)| meets(**g, b.width)).count();
    let slabs = slabs().by_id.values().filter(|b| meets(b.gpu, b.len)).count();
    let n = (blocks + slabs) as u64;
    if n > 0 {
        MET_AT_OPEN.fetch_add(n, Ordering::Relaxed);
        tracing::warn!(
            n,
            "host ray tracing: structure buffers made before streamed memory's range was reserved meet it"
        );
    }
}

/// The blocks alive: (the arena's: blocks, bytes; the others': blocks, bytes).
#[cfg(feature = "diagnostics")]
fn block_counts() -> (u64, u64, u64, u64) {
    let b = blocks();
    let (arena, other): (Vec<&Block>, Vec<&Block>) = b.by_gpu.values().partition(|b| b.arena);
    let bytes = |v: &[&Block]| v.iter().map(|b| b.width).sum::<u64>();
    (arena.len() as u64, bytes(&arena), other.len() as u64, bytes(&other))
}

// ---- heap slots ----
//
// Title view-heap slots that hold a structure view show, at the same host index, the host top
// level at that view's address: for programs that pick their structure from the heap by an
// index they read from memory. A top level's name is its card address and never changes, so
// a slot shows our empty top level until the first build or copy there has run ([`Remake`],
// once per top level), and that address from then on; a build or copy afterwards is in place
// and changes only what the slot keeps ([`shown_built`]). (Before the first build or copy the
// address holds no structure D3D12 may trace; the title's window test leaves the view's
// address as it is.)

/// A top level, as a heap slot shows it and keeps it: its buffer, the span of its bytes in a
/// reserved block, and the bottom levels it holds.
#[derive(Clone)]
struct Shown {
    resource: ID3D12Resource,
    gpu: u64,
    span: Option<Arc<Span>>,
    holds: Option<Arc<Holds>>,
}

/// The slots, by the title slot's handle: the title address of the top level its view names,
/// and what it shows (`None`: a null view, made before [`Ready`]).
#[derive(Default)]
struct Slots {
    by_handle: HashMap<u64, (u64, Option<Shown>)>,
    /// By title address, the newest top level whose build has finished: what a slot shows.
    built: HashMap<u64, Shown>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Slots {}

static HEAP_SLOTS: Mutex<Option<Slots>> = Mutex::new(None);

fn heap_slots() -> std::sync::MutexGuard<'static, Option<Slots>> {
    HEAP_SLOTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Counts: remakes retired (at a build's submission), remakes run (when it finished), slots made
/// while the host side was not ready, dispatches of programs that read heap structures, those
/// dispatched while no slot showed a structure.
const H_RETIRED: usize = 0;
const H_RUN: usize = 1;
const H_UNREADY: usize = 2;
const H_DISPATCHES: usize = 3;
const H_NONE_SHOWN: usize = 4;
static H: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Makes the host slot at `at` for the title slot `handle`, which holds a structure view of the
/// top level at `title`: a structure view of the newest top level built there, else of our empty
/// one. What the slot keeps; `None` before [`Ready`] is made (the slot is made null, and made
/// again at the first bind of a program that reads it).
pub(crate) fn show(handle: u64, title: u64, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<ID3D12Resource> {
    let mut s = heap_slots();
    let s = s.get_or_insert_with(Slots::default);
    let built = if disabled() { None } else { s.built.get(&title).cloned() };
    let shown = built.or_else(|| {
        made().map(|r| Shown {
            resource: r.empty.clone(),
            gpu: r.empty_gpu,
            span: None,
            holds: None,
        })
    });
    let Some(shown) = shown else {
        H[H_UNREADY].fetch_add(1, Ordering::Relaxed);
        s.by_handle.insert(handle, (title, None));
        return None;
    };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV { Location: shown.gpu },
        },
    };
    let host = host()?;
    // SAFETY: a slot of our heap; a structure view names no resource.
    unsafe { host.device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at) };
    crate::shows::wrote(at, None, "as a structure's view");
    let resource = shown.resource.clone();
    // What it showed before goes once the submissions running now have finished.
    if let Some((_, Some(old))) = s.by_handle.insert(handle, (title, Some(shown))) {
        crate::host::retire(old);
    }
    Some(resource)
}

/// The top level at `dest` was built (or copied) on `l` into `gpu` (its name), its bytes'
/// span `span`: if the slots of `dest` do not show it yet (its first build or copy), they show
/// it once `l`'s submission has finished ([`Remake`]), the empty top level until then; else
/// they keep what it holds now. (Its two parts are used apart now, [`shown_built_now`] and
/// [`show_when_run`]; kept as the name the comments give the pair.)
#[allow(dead_code)]
fn shown_built(
    l: &HostList,
    dest: u64,
    resource: &ID3D12Resource,
    gpu: u64,
    span: &Option<Arc<Span>>,
    holds: &Option<Arc<Holds>>,
) {
    if let Some(shown) = shown_built_now(dest, resource, gpu, span, holds) {
        show_when_run(l, dest, shown);
    }
}

/// [`shown_built`]'s part at the call: the slots that show `dest` built in place keep what it
/// holds now; else what they are to show once the list has run ([`show_when_run`]).
fn shown_built_now(
    dest: u64,
    resource: &ID3D12Resource,
    gpu: u64,
    span: &Option<Arc<Span>>,
    holds: &Option<Arc<Holds>>,
) -> Option<Shown> {
    {
        let mut s = heap_slots();
        if let Some(s) = s.as_mut()
            && s.built.get(&dest).is_some_and(|b| b.gpu == gpu)
        {
            // Built in place: the slots show this buffer already, and keep what it holds now
            // (the bottom levels of before go once the submissions running now have finished;
            // a list that binds the slots keeps them too, `heap_structures`).
            let shown = s.built.get_mut(&dest).into_iter().chain(
                s.by_handle.values_mut().filter(|(t, _)| *t == dest).filter_map(|(_, now)| now.as_mut()),
            );
            for now in shown.filter(|n| n.gpu == gpu) {
                if let Some(old) = std::mem::replace(&mut now.holds, holds.clone()) {
                    crate::host::retire(old);
                }
                if let Some(old) = std::mem::replace(&mut now.span, span.clone()) {
                    crate::host::retire(old);
                }
            }
            return None;
        }
    }
    Some(Shown { resource: resource.clone(), gpu, span: span.clone(), holds: holds.clone() })
}

/// The slots of `dest` show `shown` once `l`'s submission has finished ([`Remake`]).
fn show_when_run(l: &HostList, dest: u64, shown: Shown) {
    l.defer_host(move || {
        H[H_RETIRED].fetch_add(1, Ordering::Relaxed);
        crate::host::retire(Remake { dest, shown: Some(shown.clone()) });
    });
}

/// Dropped when the submission that builds a top level has finished: the slots of `dest` show it,
/// if the layer's record of it is still at `dest`. The title can free its memory ([`freed`],
/// which ends the record and what the slots show of it, [`ended`]) between that submission and
/// this drop (what tells the title a submission finished is written before what waited for it
/// is dropped): shown then, nothing would take it out of the slots, and it would hold its
/// buffer, its span and its bottom levels' buffers for as long as the process runs.
struct Remake {
    dest: u64,
    shown: Option<Shown>,
}

impl Drop for Remake {
    fn drop(&mut self) {
        let Some(shown) = self.shown.take() else { return };
        H[H_RUN].fetch_add(1, Ordering::Relaxed);
        let handles: Vec<u64> = {
            // The map's lock is held until the slots have it: the record cannot end in between
            // (read: [`freed`] ends a record under the write lock).
            let m = map_read();
            if !m.as_ref().and_then(|m| m.get(&self.dest)).is_some_and(|s| s.top && s.gpu == shown.gpu) {
                drop(m);
                return;
            }
            let mut s = heap_slots();
            let s = s.get_or_insert_with(Slots::default);
            let gpu = shown.gpu;
            if let Some(old) = s.built.insert(self.dest, shown) {
                crate::host::retire(old);
            }
            s.by_handle
                .iter()
                .filter(|(_, (title, now))| *title == self.dest && now.as_ref().is_none_or(|n| n.gpu != gpu))
                .map(|(&h, _)| h)
                .collect()
        };
        // Only a slot that still holds a view of this top level: one the title wrote with
        // another view since leaves the registry.
        let (now, stale): (Vec<u64>, Vec<u64>) =
            handles.into_iter().partition(|&h| crate::descriptor::structure_view_at(h) == Some(self.dest));
        if !stale.is_empty() {
            let mut s = heap_slots();
            if let Some(s) = s.as_mut() {
                for h in &stale {
                    if let Some((_, Some(old))) = s.by_handle.remove(h) {
                        crate::host::retire(old);
                    }
                }
            }
        }
        for handle in now {
            crate::descriptor::remake(handle, crate::descriptor::host::By::Write);
        }
    }
}

/// At a bind of a program that picks structures from the view heap (`shader_replace`, a
/// `.views` file's `heap` line) on `list`: the slots made before the host side was ready are
/// made, and the list keeps what every slot shows and the structure at its title address now
/// (an in-place rebuild changes what a top level holds). False before [`Ready`] is made: the
/// dispatch is dropped (counted for `hash`).
pub(crate) fn heap_structures(list: &HostList, hash: &str) -> bool {
    if made().is_none() {
        count(hash, P_DROPPED);
        return false;
    }
    // Ray tracing switched on or off (F10): every slot is made again, to show
    // the empty top level or the built one.
    static WAS_OFF: AtomicBool = AtomicBool::new(false);
    let off = disabled();
    if WAS_OFF.swap(off, Ordering::Relaxed) != off {
        let all: Vec<u64> = heap_slots().as_ref().map(|s| s.by_handle.keys().copied().collect()).unwrap_or_default();
        for handle in all {
            crate::descriptor::remake(handle, crate::descriptor::host::By::Write);
        }
    }
    H[H_DISPATCHES].fetch_add(1, Ordering::Relaxed);
    // A slot the title wrote with another view since is let go of here.
    let entries: Vec<(u64, u64)> = heap_slots()
        .as_ref()
        .map(|s| s.by_handle.iter().map(|(&h, &(t, _))| (h, t)).collect())
        .unwrap_or_default();
    let stale: Vec<u64> = entries
        .iter()
        .filter(|&&(h, t)| crate::descriptor::structure_view_at(h) != Some(t))
        .map(|&(h, _)| h)
        .collect();
    let unmade: Vec<u64> = {
        let mut s = heap_slots();
        let s = s.get_or_insert_with(Slots::default);
        for h in &stale {
            if let Some((_, Some(old))) = s.by_handle.remove(h) {
                crate::host::retire(old);
            }
        }
        s.by_handle.iter().filter(|(_, (_, now))| now.is_none()).map(|(&h, _)| h).collect()
    };
    for handle in unmade {
        crate::descriptor::remake(handle, crate::descriptor::host::By::Write);
    }
    let mut titles: Vec<u64> = Vec::new();
    let mut shown = 0usize;
    if let Some(s) = heap_slots().as_ref() {
        for (title, now) in s.by_handle.values() {
            if let Some(now) = now {
                shown += 1;
                list.keep(&now.resource);
                keep_span(list, &now.span);
                if let Some(holds) = &now.holds {
                    keep_holds(list, holds);
                }
            }
            if !titles.contains(title) {
                titles.push(*title);
            }
        }
    }
    if let Some(m) = map_read().as_ref().filter(|_| !off) {
        for title in &titles {
            if let Some(s) = m.get(title).filter(|s| s.top) {
                list.keep(&s.resource);
                keep_span(list, &s.span);
                if let Some(holds) = &s.holds {
                    keep_holds(list, holds);
                }
            }
        }
    }
    if shown == 0 {
        H[H_NONE_SHOWN].fetch_add(1, Ordering::Relaxed);
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                hash,
                "host ray tracing: a program that picks structures from the view heap is dispatched while no heap slot \
                 shows a structure: a slot its records name holds no structure view of the layer's"
            );
        });
    }
    true
}

/// The slots showing a host top level and the empty one, and the [`H`] counts.
#[cfg(feature = "diagnostics")]
fn heap_counts() -> [u64; 7] {
    let (mut host, mut empty) = (0u64, 0u64);
    let empty_gpu = made().map(|r| r.empty_gpu);
    if let Some(s) = heap_slots().as_ref() {
        for (_, now) in s.by_handle.values() {
            match now {
                Some(n) if Some(n.gpu) == empty_gpu => empty += 1,
                Some(_) => host += 1,
                None => {}
            }
        }
    }
    let h = |i: usize| H[i].load(Ordering::Relaxed);
    [host, empty, h(H_RETIRED), h(H_RUN), h(H_UNREADY), h(H_DISPATCHES), h(H_NONE_SHOWN)]
}

/// The pool's address ([`SLOT_POOL`]); `None` before [`Ready`] is made.
pub(crate) fn pool() -> Option<u64> {
    Some(made()?.copies.gpu)
}

/// The host address of the sites' counters (`caipi_shader::emit::sites::SLOT_RT_COUNTS`).
pub(crate) fn counters() -> Option<u64> {
    made().map(|r| r.counts_gpu)
}

/// A listed program bound with its walks (its translation without queries).
pub(crate) fn walks_bound(hash: &str) {
    count(hash, P_WALKS_BOUND);
    static SAID: OnceLock<std::sync::RwLock<crate::host::FastMap<String, ()>>> = OnceLock::new();
    let lock = SAID.get_or_init(|| std::sync::RwLock::new(crate::host::FastMap::default()));
    if lock.read().unwrap_or_else(|e| e.into_inner()).contains_key(hash) {
        return;
    }
    let mut said = lock.write().unwrap_or_else(|e| e.into_inner());
    if said.insert(hash.to_owned(), ()).is_none() {
        tracing::warn!(hash, "host ray tracing: a program with query sites runs with its walks (its translation says why)");
    }
}

/// A program that reads title memory by address and traces no host structure is bound for a
/// dispatch: one of the title's programs with a node test that is neither in the site table
/// nor replaced, whose walks read title memory where nothing
/// builds a structure. The first of each program is said once; diagnostics builds count the
/// dispatches by program for the report.
pub(crate) fn walks_unbuilt(hash: &str) {
    {
        static SAID: OnceLock<std::sync::RwLock<crate::host::FastMap<String, ()>>> = OnceLock::new();
        let lock = SAID.get_or_init(|| std::sync::RwLock::new(crate::host::FastMap::default()));
        if !lock.read().unwrap_or_else(|e| e.into_inner()).contains_key(hash) {
            let mut said = lock.write().unwrap_or_else(|e| e.into_inner());
            if said.insert(hash.to_owned(), ()).is_none() {
                tracing::warn!(
                    hash,
                    "host ray tracing: a program runs with its walks of the console's structures, which nothing builds"
                );
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let mut u = UNBUILT.lock().unwrap_or_else(|e| e.into_inner());
        match u.iter_mut().find(|e| e.0 == hash) {
            Some(e) => e.1 += 1,
            None => u.push((hash.to_owned(), 1)),
        }
    }
}

/// [`walks_unbuilt`]'s dispatches since the last report: program, count.
#[cfg(feature = "diagnostics")]
static UNBUILT: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

// ---- the hooks ----

use crate::bvh::read;

/// One structure of a call, as the host builds it.
struct Job {
    dest: u64,
    top: bool,
    flags: u32,
    count: u32,
    /// Bottom level: the geometry descriptions (host addresses).
    geometries: Vec<D3D12_RAYTRACING_GEOMETRY_DESC>,
    /// Bottom level: packed index buffers to decode (geometry, source, triangles, corner swap).
    decodes: Vec<(usize, (u64, u64), u32, bool)>,
    /// Bottom level: quantised positions (vertex format 16) to decode (geometry, source of the
    /// header and vertices, vertices, stride).
    positions: Vec<(usize, (u64, u64), u32, u32)>,
    /// Bottom level: each geometry's 3x4 transform (geometry, title address, its 48 bytes as
    /// read at the call), put in the list's upload memory where the build reads it
    /// ([`place_transforms`]). The title writes a transform only where it makes the record
    /// that holds it (`rt_MakeBvhRecord_Prebuild`, `rt_make_blob_bvh_record`,
    /// `rt_bvh_record_copy`), before it hands the record to the call, in memory of the
    /// coherent heap no object holds; nothing on the GPU but the builder reads it.
    transforms: Vec<(usize, u64, [u32; 12])>,
    /// Top level: the title's instance array (host address, its bias from 16 bytes).
    instances: Option<(u64, u32)>,
    /// Top level: the host copy its instances are read from, and their title address
    /// (`CAIPI_RT_TLAS_DEDUP`, [`top_repeat`]).
    instance_copy: Option<(Arc<crate::shadow::Shadow>, u64)>,
    /// Top level: its instance array's range ([`instance_array`]).
    array: Option<Arc<Range>>,
    /// The host's sizes of the structure, built in full ([`size_job`]).
    info: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
    /// A build's: the [`Block`] its destination lies in ([`placed`]). `None` for a rehydrate's
    /// (a prebuilt structure, in a [`Slab`]).
    block: Option<ID3D12Resource>,
    /// A build's in a reserved block: the span of its destination's bytes, and the bytes it was
    /// taken for ([`placed`]).
    span: Option<(Arc<Span>, u64)>,
    /// A build's: the range the title gave its destination, read at the call with the span
    /// ([`placed`]). 0 for a rehydrate's (it has no block).
    range: u64,
    /// A build's: its range of the title's scratch buffer, the host address and the bytes
    /// ([`title_scratch`]). `None` for a rehydrate's: the title gives a rehydrate no scratch,
    /// and the layer's own is used.
    scratch: Option<(u64, u64)>,
    /// Where the title asks for the structure's compacted size (its post-build
    /// descriptions' destinations).
    posts: Vec<u64>,
    /// An update sized from the mapped structure's sizes ([`built`]'s shortcut), not by
    /// [`size_job`]: too small for a full build, so [`record_jobs`] refuses it if the update
    /// can no longer be done in place (`CAIPI_RT_SIG_FIX`).
    fast_sized: bool,
    /// A rehydrate's, with [`reuse_rehydrates`] on: the [`fingerprint`] of what its build
    /// reads.
    fingerprint: Option<[u8; 32]>,
    /// Top level, `CAIPI_RT_TLAS_EVERY`: an update in place of the standing top level from the
    /// host instances it was built from ([`tlas_plan`]); no instances pass runs for it.
    kept: Option<KeptInstances>,
    /// Top level, `CAIPI_RT_INSTANCE_CULL`: the point distances are taken from (the camera, in
    /// the top level's space); `None`: no instance is left out.
    eye: Option<[f32; 3]>,
    /// Top level: the title's instance descriptions as read at the call, for the report.
    #[cfg(feature = "diagnostics")]
    described: Vec<[u32; 16]>,
    /// Bottom level: where each geometry's triangles are in title memory, for the report.
    #[cfg(feature = "diagnostics")]
    sources: Vec<Source>,
}

fn read_build_descs<'a>(
    base: u64,
    count: usize,
    inline: &'a mut [[u32; 20]; 32],
    heap: &'a mut Vec<[u32; 20]>,
) -> Option<&'a [[u32; 20]]> {
    const _: () = assert!(size_of::<[u32; 20]>() == 80);
    if count == 0 {
        return None;
    }
    let dst = if count <= inline.len() {
        &mut inline[..count]
    } else {
        heap.resize(count, [0u32; 20]);
        heap.as_mut_slice()
    };
    // SAFETY: `[u32; 20]` is plain POD data with size 80 bytes and no padding.
    let bytes = unsafe { std::slice::from_raw_parts_mut(dst.as_mut_ptr().cast::<u8>(), count * 80) };
    crate::host::read_rt_into(base, bytes).then_some(&*dst)
}

fn parse_build_desc_header(w: &[u32; 20]) -> (u64, Vec<u64>, Option<Job>) {
    let dest = u64::from(w[0]) | (u64::from(w[1]) << 32);
    if dest == 0 {
        return (0, Vec::new(), None);
    }
    let posts = post_asks_from([w[12], w[13], w[14], w[15]]);
    let built_job = job_with_header(dest, header_from_words([w[2], w[3], w[4], w[5], w[6], w[7]]).map(kept_top_flags));
    (dest, posts, built_job)
}

/// In place of the DLL's `BuildRaytracingAccelerationStructureBatched2X(list, count, descs)`:
/// the title's asks for compacted sizes (the descriptions' post-build information) are
/// answered from the host structures.
///
/// Each structure is built at its destination, in the block of the title's structure memory
/// it lies in, when its host size fits the range the title gave it ([`placed`], decided here,
/// where no lock of the layer is held: the arena's entries take a lock of the title's), with
/// the scratch the title gave it ([`title_scratch`]).
pub(crate) fn built(list: usize, count: u32, descs: *const u8) {
    if disabled() {
        // No structures are built, but the host side (its empty top level) is
        // made: the title's ray queries then trace nothing instead of being
        // dropped.
        let _ = ready();
        return;
    }
    let Some(ready) = ready() else { return };
    C[C_CALL_BUILDS].fetch_add(1, Ordering::Relaxed);
    let count = u64::from(count.min(4096));
    let descs_base = descs as u64;
    let mut inline_descs = [[0u32; 20]; 32];
    let mut heap_descs = Vec::new();
    let batch = read_build_descs(descs_base, count as usize, &mut inline_descs, &mut heap_descs);
    // Every description's scratch address (+0x28): each build's range ends where the next of
    // the call begins.
    let scratches: Vec<u64> = match batch {
        Some(b) => b.iter().map(|w| u64::from(w[10]) | (u64::from(w[11]) << 32)).collect(),
        None => (0..count).map(|i| read::<u64>(descs_base.saturating_add(i * 80 + 0x28)).unwrap_or(0)).collect(),
    };
    let mut sorted_scratches: Vec<u64> = scratches.iter().copied().filter(|&s| s != 0).collect();
    sorted_scratches.sort_unstable();
    sorted_scratches.dedup();
    let mut jobs = Vec::new();
    for i in 0..count {
        let (dest, posts, built_job) = match batch {
            Some(b) => parse_build_desc_header(&b[i as usize]),
            None => {
                let d = descs_base.saturating_add(i * 80);
                match read::<u64>(d).filter(|&a| a != 0) {
                    Some(dest) => (dest, post_asks(d), job(dest, d + 8)),
                    None => continue,
                }
            }
        };
        if dest == 0 {
            continue;
        }
        if let Some(mut job) = built_job {
            job.posts = posts;
            // Fast path: for compatible in-place updates, reuse cached `(size, update_scratch)`
            // instead of calling `GetRaytracingAccelerationStructurePrebuildInfo` every frame.
            let standing = (job.flags & 0x20 != 0)
                .then(|| {
                    let sig = if crate::perf_flags::rt_sig_fix() {
                        signature_as_recorded(&job)
                    } else {
                        geom_signature(job.top, job.count, &job.geometries)
                    };
                    map_read()
                        .as_ref()
                        .and_then(|m| m.get(&dest))
                        .filter(|s| update_compatible((s.top, s.updatable, s.build_flags, s.geom_sig), job.top, job.flags, sig))
                        .map(|s| (s.size, s.update_scratch))
                })
                .flatten();
            if let Some((size, update_scratch)) = standing.filter(|&(_, u)| u > 0) {
                job.fast_sized = true;
                job.info.ResultDataMaxSizeInBytes = size;
                job.info.UpdateScratchDataSizeInBytes = update_scratch;
                job.info.ScratchDataSizeInBytes = update_scratch;
            } else {
                size_job(ready, &mut job);
            }
            let (need, what) = match standing {
                Some((size, _)) => (size, "an update"),
                None if job.flags & 0x20 != 0 => (job.info.ResultDataMaxSizeInBytes, "an update with no structure, a full build"),
                None => (job.info.ResultDataMaxSizeInBytes, "a build"),
            };
            let Some((block, span, range)) = placed(dest, need, what) else { continue };
            let Some(scratch) = title_scratch(dest, scratches[i as usize], &sorted_scratches) else { continue };
            job.block = Some(block);
            job.span = span.map(|s| (s, need));
            job.range = range;
            job.scratch = Some(scratch);
            jobs.push(job);
        }
    }
    record(list, jobs, false);
}

/// The scratch the title gave the build of the structure at `dest`: its address `at` in the
/// title's scratch buffer (`rt_BuildBvhBatch_dup` hands each build of a batch the next range
/// of it, on 256 bytes, of the size its prebuild returned, the host's), as the host address
/// of the buffer's copy, and the bytes to the next build's range in the same call (`all`, the
/// call's scratch addresses) or to the buffer's end. The title's buffer is memory the card
/// owns (`gbuf_new_rw_transient`: the alias pool or the write-combined heap), whose copy is a
/// buffer in the card's memory with unordered access that nothing copies in or out
/// (`crate::shadow`, `owned_copy`), kept by the list it is used on; between batches that
/// reuse the buffer the title puts an unordered access barrier, as on the console. Refused,
/// counted (the record at `dest` ends), when the description names no scratch, the address
/// is in no memory the card owns, or its host address is not on 256 bytes.
fn title_scratch(dest: u64, at: u64, all: &[u64]) -> Option<(u64, u64)> {
    let refuse = |why: usize| {
        C[why].fetch_add(1, Ordering::Relaxed);
        map().as_mut().and_then(|m| gone(m, dest));
        None
    };
    if at == 0 {
        return refuse(C_SCRATCH_NONE);
    }
    let Some(copy) = crate::shadow::find(at, 1).filter(|c| c.owned()) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                "host ray tracing: a build's scratch is not in memory the card owns; refused"
            );
        });
        return refuse(C_SCRATCH_NOT_OWNED);
    };
    let left = copy.left(at);
    let idx = all.partition_point(|&s| s <= at);
    let range = all.get(idx).map_or(left, |&next| (next - at).min(left));
    let gpu = copy.gpu(at);
    // D3D12 wants a build's scratch on 256 bytes; the title's are (its cursor steps by 256 from
    // its buffer's start), so the host's are when the copy begins where the title's buffer does.
    if !gpu.is_multiple_of(256) {
        return refuse(C_SCRATCH_UNALIGNED);
    }
    COPIES.with(|c| c.borrow_mut().push((copy, at, range)));
    Some((gpu, range))
}

/// The compacted-size asks of the 80-byte build description at `d`: its post-build
/// descriptions (count at +0x30, pointer at +0x38; each D3D12's 16 bytes, the destination
/// then the info type). Asks of another type are counted and not answered (the first of each
/// type said once).
fn post_asks(d: u64) -> Vec<u64> {
    let Some(words) = read::<[u32; 4]>(d.saturating_add(0x30)) else { return Vec::new() };
    post_asks_from(words)
}

fn post_asks_from([n, _, lo, hi]: [u32; 4]) -> Vec<u64> {
    let at = u64::from(lo) | (u64::from(hi) << 32);
    let mut asks = Vec::new();
    for p in 0..u64::from(n.min(16)) {
        let Some([lo, hi, kind]) = read::<[u32; 3]>(at.saturating_add(p * 16)) else { continue };
        let dest = u64::from(lo) | (u64::from(hi) << 32);
        if dest == 0 {
            continue;
        }
        if kind == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE.0 as u32 {
            C[C_POST_ASKED].fetch_add(1, Ordering::Relaxed);
            asks.push(dest);
            continue;
        }
        C[C_POST_OTHER_TYPE].fetch_add(1, Ordering::Relaxed);
        static SAID: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if !said.contains(&kind) {
            said.push(kind);
            tracing::warn!(
                kind,
                dest = format_args!("{dest:#x}"),
                "host ray tracing: the title asks for post-build information of a type other \
                 than the compacted size; not answered"
            );
        }
    }
    asks
}

/// Rehydrates not built because the structure standing at their destination was built from
/// the same bytes ([`rehydrated`]), since the last report.
static REUSED: AtomicU64 = AtomicU64::new(0);

/// `CAIPI_RT_REUSE_REHYDRATES=1`: a rehydrate whose inputs match, byte for byte, those of the
/// structure a rehydrate left standing at the same destination is not built again. Off by
/// default.
fn reuse_rehydrates() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| caipi_core::switch::on("CAIPI_RT_REUSE_REHYDRATES"))
}

/// Whether a rehydrate at `dest` may stand on the structure there: not when a job of the same
/// call already goes to `dest` (the map is brought up to date only when the call's jobs are
/// recorded, so it still shows what stood before that job), and only when the structure
/// standing there is a rehydrate's of the same `fingerprint`.
fn may_reuse(queued: &[Job], dest: u64, fingerprint: Option<[u8; 32]>, standing: Option<[u8; 32]>) -> bool {
    fingerprint.is_some() && standing == fingerprint && !queued.iter().any(|j| j.dest == dest)
}

/// A digest of everything a bottom level's build reads: its level, flags and count, each
/// geometry's description (its index and vertex formats, counts and flags; not the host
/// addresses, which name copies), the transforms as read at the call, the packed indices and
/// quantised positions it decodes (with where it reads them: a copy made again misses, and is
/// built), and the title's bytes of every range its geometries' copies
/// hold (`read`: the title address and length of each, read with `read_bytes`). `None` when a
/// range cannot be read: the job is built.
fn fingerprint(job: &Job, read: &[(u64, u64)], mut read_bytes: impl FnMut(u64, &mut [u8]) -> bool) -> Option<[u8; 32]> {
    let mut h = blake3::Hasher::new();
    h.update(&[u8::from(job.top)]);
    h.update(&job.flags.to_le_bytes());
    h.update(&job.count.to_le_bytes());
    for g in &job.geometries {
        h.update(&g.Type.0.to_le_bytes());
        h.update(&g.Flags.0.to_le_bytes());
        if g.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
            // SAFETY: a triangle description.
            let t = unsafe { &g.Anonymous.Triangles };
            for v in [t.IndexFormat.0 as u32, t.VertexFormat.0 as u32, t.IndexCount, t.VertexCount] {
                h.update(&v.to_le_bytes());
            }
            h.update(&t.VertexBuffer.StrideInBytes.to_le_bytes());
        }
    }
    for (g, at, bytes) in &job.transforms {
        h.update(&(*g as u64).to_le_bytes());
        h.update(&at.to_le_bytes());
        for w in bytes {
            h.update(&w.to_le_bytes());
        }
    }
    for (g, (a, b), n, swap) in &job.decodes {
        for v in [*g as u64, *a, *b, u64::from(*n), u64::from(*swap)] {
            h.update(&v.to_le_bytes());
        }
    }
    for (g, (a, b), n, stride) in &job.positions {
        for v in [*g as u64, *a, *b, u64::from(*n), u64::from(*stride)] {
            h.update(&v.to_le_bytes());
        }
    }
    let mut bytes = Vec::new();
    for &(at, len) in read {
        h.update(&at.to_le_bytes());
        h.update(&len.to_le_bytes());
        bytes.resize(usize::try_from(len).ok()?, 0);
        if !read_bytes(at, &mut bytes) {
            return None;
        }
        h.update(&bytes);
    }
    Some(*h.finalize().as_bytes())
}

/// In place of the DLL's `RehydrateRaytracingAccelerationStructureBatched2X(list, count, descs,
/// cpu)`: full builds from the descriptions' inputs. Diagnostics builds also count the opaque
/// bits of the dehydrated leaves against the geometries' flags ([`leaf_flags`]).
pub(crate) fn rehydrated(list: usize, count: u32, descs: *const u8, cpu: *const u64) {
    if disabled() {
        // As in [`built`]: with ray tracing off nothing reads a structure (the
        // title's ray queries are given the empty top level), so the full
        // builds a rehydrate makes, and their positions' copies, are skipped.
        let _ = ready();
        return;
    }
    let Some(ready) = ready() else { return };
    C[C_CALL_REHYDRATES].fetch_add(1, Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = cpu;
    let mut jobs = Vec::new();
    // (the description's index, its address, its destination)
    let dests: Vec<(u64, u64, u64)> = (0..u64::from(count.min(4096)))
        .filter_map(|i| {
            let d = (descs as u64).saturating_add(i * 48);
            read::<u64>(d).filter(|&a| a != 0).map(|dest| (i, d, dest))
        })
        .collect();
    // A rehydrate where a structure stands: the title rehydrates a blob again while its
    // resource is loaded (or names one where its memory was not seen taken back).
    let over = map_read().as_ref().map_or(0, |m| dests.iter().filter(|e| m.contains_key(&e.2)).count());
    C[C_REHYDRATE_OVER].fetch_add(over as u64, Ordering::Relaxed);
    let reuse = reuse_rehydrates();
    for (i, d, dest) in dests {
        #[cfg(not(feature = "diagnostics"))]
        let _ = i;
        let before = COPIES.with(|c| c.borrow().len());
        if let Some(mut job) = job(dest, d + 8) {
            job.flags &= !0x20;
            // `CAIPI_RT_REHYDRATE_MINMEM=0` (the default): built without `MINIMIZE_MEMORY` (0x10),
            // which D3D12 says "may result in increased build times and/or raytracing times". The
            // structure is in a range of the layer's sized by the host's prebuild of these flags
            // ([`Lease`]), which the title never learns; one that takes updates keeps the flag, so
            // that an update's flags still match those it was built with.
            if job.flags & 0x1 == 0 && !crate::perf_flags::rt_rehydrate_minmem() {
                job.flags &= !0x10;
            }
            if reuse && !job.top {
                // The title rehydrates the same blob again where its structure stands: when
                // every byte the build would read is what the standing one was built from,
                // that structure is the build's result already, and nothing is built.
                let read = COPIES.with(|c| c.borrow()[before..].iter().map(|(_, at, len)| (*at, *len)).collect::<Vec<_>>());
                job.fingerprint = fingerprint(&job, &read, |at, bytes| crate::host::read_title(at as *const u8, bytes));
                let standing = map_read()
                    .as_ref()
                    .and_then(|m| m.get(&dest))
                    .filter(|s| s.lease.is_some() && !s.top)
                    .and_then(|s| s.rehydrated);
                if may_reuse(&jobs, dest, job.fingerprint, standing) {
                    REUSED.fetch_add(1, Ordering::Relaxed);
                    COPIES.with(|c| c.borrow_mut().truncate(before));
                    continue;
                }
            }
            size_job(ready, &mut job);
            #[cfg(feature = "diagnostics")]
            leaf_flags(&job, d, cpu as u64, i);
            jobs.push(job);
        }
    }
    record(list, jobs, true);
}

/// In place of the DLL's `CopyRaytracingAccelerationStructure(list, dest, source, mode)`: a
/// copy in the compacting mode (D3D12's, 1) of a source built with `ALLOW_COMPACTION` whose
/// compacted size the card has written compacts the host structure to that size; any other
/// copy is a clone, counted by why. The copy is made at its destination, in its block, when
/// its size fits the range the title gave it ([`placed`]).
pub(crate) fn copied(list: usize, dest: u64, source: u64, mode: u32) {
    let Some(ready) = ready() else { return };
    const COMPACT: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT.0 as u32;
    C[C_CALL_COPIES].fetch_add(1, Ordering::Relaxed);
    if mode != COMPACT && mode != D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE.0 as u32 {
        C[C_COPY_OTHER_MODE].fetch_add(1, Ordering::Relaxed);
        static SAID: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if !said.contains(&mode) {
            said.push(mode);
            tracing::warn!(
                mode,
                "host ray tracing: a structure copy of a mode other than clone and compact; made as a clone"
            );
        }
    }
    // The compacted size when this copy compacts, read once (the card writes it), and the
    // bytes the copy needs: the map is not held over the title's arena entries ([`placed`]).
    let sized = map_read().as_ref().and_then(|m| m.get(&source)).map(|from| {
        let compact = (mode == COMPACT)
            .then(|| {
                if !from.compactable {
                    C[C_COMPACT_UNFLAGGED].fetch_add(1, Ordering::Relaxed);
                    return None;
                }
                let n = from.compacted_size();
                if n.is_none() {
                    C[C_COMPACT_UNREAD].fetch_add(1, Ordering::Relaxed);
                }
                n
            })
            .flatten();
        (compact, compact.unwrap_or(from.size))
    });
    let Some((compact, size)) = sized else {
        C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
        map().as_mut().and_then(|m| gone(m, dest));
        return;
    };
    // At the destination, in its block, when it fits the range the title gave it.
    let Some((block, span, _)) = placed(dest, size, if compact.is_some() { "a compaction copy" } else { "a copy" }) else {
        return;
    };
    let this = list as crate::object::This;
    // `CAIPI_RT_DEFER_COPY`: planned now, at the call (the map, the positions, the slots), its
    // commands recorded by the thread that translates the list, in the list's order, as the
    // build calls of `CAIPI_RT_DEFER_RECORD` ([`Rec`]).
    let later = crate::perf_flags::rt_defer_copy() && {
        let (written, writable) = crate::list::writes_down(this);
        written && writable
    };
    if later {
        let planned = {
            let mut m = map();
            plan_copy(ready, m.get_or_insert_with(BTreeMap::new), dest, source, compact, size, block, span)
        };
        let Some(steps) = planned else { return };
        COPY_RECORDED[0].fetch_add(1, Ordering::Relaxed);
        let work: Box<dyn FnOnce(crate::object::This) + Send> = Box::new(move |back| {
            let _zone = caipi_tracy::zone!("ray tracing: host structure copy recorded (written down)");
            let done = crate::list::with_recording(back, move |l, state| {
                if steps.run(l) {
                    // Our position copy set the compute root signature and pipeline.
                    state.host_compute_lost();
                }
            });
            if done.is_none() {
                C[C_NO_LIST].fetch_add(1, Ordering::Relaxed);
                unrecorded(&[dest]);
            }
        });
        if let Err(work) = crate::list::write_external(this, work) {
            // (Checked writable above, on this thread, which alone records the list.)
            work(this);
        }
        return;
    }
    COPY_RECORDED[1].fetch_add(1, Ordering::Relaxed);
    let done = crate::list::with_recording(this, |l, state| {
        let planned = {
            let mut m = map();
            plan_copy(ready, m.get_or_insert_with(BTreeMap::new), dest, source, compact, size, block, span)
        };
        if let Some(steps) = planned
            && steps.run(l)
        {
            // Our position copy set the compute root signature and pipeline.
            state.host_compute_lost();
        }
    });
    if done.is_none() {
        C[C_NO_LIST].fetch_add(1, Ordering::Relaxed);
    }
}

/// A structure copy's commands ([`plan_copy`]): recorded on a host list, they say whether a pass
/// of ours (the position copy) set the compute state.
struct CopySteps(Box<dyn FnOnce(&HostList) -> bool>);

// SAFETY: made on the title's thread and moved once to the thread that runs it (or run on the
// title's thread); it owns D3D12 objects (free-threaded), the layer's shared records (`Arc`s of
// types shared between threads already) and plain data, as [`Later`] does.
unsafe impl Send for CopySteps {}

impl CopySteps {
    /// Records the commands on `l`; whether our position copy set the compute state.
    fn run(self, l: &HostList) -> bool {
        (self.0)(l)
    }
}

/// Copies since the last report by where their commands were recorded: later, by the thread
/// that translates the list (`CAIPI_RT_DEFER_COPY`), or at the call.
static COPY_RECORDED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// [`copied`]'s work on the map `m`, at the call: the copy's source read, its positions placed,
/// `dest` put in the map as the copy makes it and its slots told; its commands returned for a
/// host list ([`CopySteps`]). `None`: nothing to record (`dest` is gone from the map).
#[allow(clippy::too_many_arguments)]
fn plan_copy(
    ready: &'static Ready,
    m: &mut BTreeMap<u64, Structure>,
    dest: u64,
    source: u64,
    compact: Option<u64>,
    size: u64,
    block: ID3D12Resource,
    span: Option<Arc<Span>>,
) -> Option<CopySteps> {
    let Some(from) = m.get(&source) else {
        C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
        gone(m, dest);
        return None;
    };
    let (from_gpu, top, holds) = (from.gpu, from.top, from.holds.clone());
    let (build_flags, geom_sig) = (from.build_flags, from.geom_sig);
    // A compacted structure takes updates as its source did (D3D12 keeps in it what an
    // update needs while ALLOW_UPDATE is set, and an update's output needs its input's
    // bytes: the title updates it in place, in the range of the compacted size) and is not
    // compacted again; a clone keeps the source's flags and compacted size.
    let (updatable, compactable, compacted, updated) = match compact {
        Some(_) => (from.updatable, false, None, None),
        None => (from.updatable, from.compactable, from.compacted.clone(), from.updated.clone()),
    };
    if let Some(n) = compact {
        C[C_COMPACTED].fetch_add(1, Ordering::Relaxed);
        C[C_COMPACTED_FROM].fetch_add(from.size, Ordering::Relaxed);
        C[C_COMPACTED_TO].fetch_add(n, Ordering::Relaxed);
    }
    let (from_resource, from_span) = (from.resource.clone(), from.span.clone());
    let (from_range, ranges) = (from.range.clone(), from.ranges.clone());
    let (resource, gpu) = (block, dest);
    // The copy's positions: the destination's own range again where it holds them, else a
    // new one.
    let fits = |s: &Structure| s.range.as_ref().zip(from_range.as_ref()).is_some_and(|(d, f)| d.len >= f.len);
    let range = from_range.as_ref().and_then(|f| {
        let own = m.get(&dest).filter(|s| s.top == top && fits(s)).and_then(|s| s.range.clone());
        own.or_else(|| allocate(f.len, f.triangles, f.array))
    });
    if top && from_range.is_some() && range.is_none() {
        // No room for the instance array: no host structure.
        gone(m, dest);
        return None;
    }
    let how = if compact.is_some() {
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT
    } else {
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE
    };
    let copy_positions = from_range.is_some() && range.is_some();
    BOTTOM_WRITES.fetch_add(1, Ordering::Relaxed);
    if !top {
        kept_rewritten(dest);
    }
    if copy_positions {
        POS[X_COPIED].fetch_add(1, Ordering::Relaxed);
    }
    put(
        m,
        dest,
        Structure {
            resource: resource.clone(),
            gpu,
            size,
            lease: None,
            span: span.clone(),
            top,
            updatable,
            build_flags,
            geom_sig,
            update_scratch: 0,
            built_frame: crate::frame::current(),
            holds: holds.clone(),
            range: range.clone(),
            ranges,
            compactable,
            compacted,
            updated,
            rehydrated: None,
            top_key: None,
        },
    );
    // A top level copied here: the heap slots of `dest` show it as they show a built one
    // ([`shown_built`]), now that the copy is in the map; what they show once the list has run
    // goes with the commands.
    let shown = if top { shown_built_now(dest, &resource, gpu, &span, &holds) } else { None };
    C[C_COPIES].fetch_add(1, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    if top {
        with(&TOPS, |m| {
            if let Some(d) = m.get(&source).cloned() {
                m.insert(dest, d);
            }
        });
    } else {
        with(&MADE, |m| {
            let geometries = m.get(&source).map(|f| f.geometries.clone()).unwrap_or_default();
            m.insert(dest, Made { how: format!("copied from {source:#x}"), geometries });
        });
    }
    Some(CopySteps(Box::new(move |l: &HostList| {
        let _site = crate::audit::Scope::new(crate::audit::Site::Rt);
        let Ok(l4) = l.list.cast::<ID3D12GraphicsCommandList4>() else {
            map().as_mut().and_then(|m| gone(m, dest));
            return false;
        };
        let (pre_targets, pre_len) = pre_copy_uav_targets(
            &from_resource,
            &resource,
            copy_positions.then_some(&ready.copies._pool),
        );
        let pre_barriers = pre_targets.map(uav_barrier_for);
        // SAFETY: an open list; both structures (and the process-lifetime positions pool)
        // live while the list holds them.
        unsafe {
            l4.ResourceBarrier(&pre_barriers[..pre_len]);
            l4.CopyRaytracingAccelerationStructure(gpu, from_gpu, how);
        }
        let mut passes = false;
        if let (Some(f), Some(r)) = (&from_range, &range) {
            let copies = &ready.copies;
            copies.copy.bind(l);
            let quads = (f.len / 16) as u32;
            let groups = quads.div_ceil(64).clamp(1, MOST_GROUPS);
            // SAFETY: an open list; the pool lives as long as the process, both ranges while
            // the list holds them.
            unsafe {
                let constants = [f.at as u32, r.at as u32, quads, groups * 64];
                l.list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                l.list.SetComputeRootUnorderedAccessView(1, copies.gpu);
                l.list.Dispatch(groups, 1, 1);
            }
            l.hold(Box::new([f.clone(), r.clone()]));
            passes = true;
        }
        // SAFETY: an open list; targeted UAV barriers on the written AS (and positions pool if copied).
        unsafe {
            if copy_positions {
                l4.ResourceBarrier(&[uav_barrier_for(&resource), uav_barrier_for(&ready.copies._pool)]);
            } else {
                l4.ResourceBarrier(&[uav_barrier_for(&resource)]);
            }
        }
        l.keep(&from_resource);
        l.keep(&resource);
        keep_span(l, &from_span);
        keep_span(l, &span);
        if let Some(shown) = shown {
            show_when_run(l, dest, shown);
        }
        passes
    })))
}

/// The host form of the D3D12 inputs at `inputs` (type, flags, count, layout, pointer) for a
/// structure at `dest`; `None` (the structure loses any host structure it had) when refused.
fn job(dest: u64, inputs: u64) -> Option<Job> {
    job_with_header(dest, header(inputs))
}

fn job_with_header(dest: u64, parsed: Result<Header, Refusal>) -> Option<Job> {
    let refuse = |r: Refusal| -> Option<Job> {
        r.count();
        map().as_mut().and_then(|m| gone(m, dest));
        None
    };
    let Header { top, flags, count, descs: at } = match parsed {
        Ok(h) => h,
        Err(r) => return refuse(r),
    };
    let mut job = Job {
        dest,
        top,
        flags,
        count,
        geometries: Vec::new(),
        decodes: Vec::new(),
        positions: Vec::new(),
        transforms: Vec::new(),
        instances: None,
        instance_copy: None,
        array: None,
        info: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default(),
        block: None,
        span: None,
        range: 0,
        scratch: None,
        posts: Vec::new(),
        fast_sized: false,
        fingerprint: None,
        kept: None,
        eye: None,
        #[cfg(feature = "diagnostics")]
        described: Vec::new(),
        #[cfg(feature = "diagnostics")]
        sources: Vec::new(),
    };
    if count == 0 {
        return Some(job);
    }
    if top {
        // 64-byte instance descriptions in title memory.
        let len = u64::from(count) * 64;
        let Some(copy) = crate::shadow::find(at, len).filter(|c| c.left(at) >= len) else {
            return refuse(Refusal::NoCopy);
        };
        let gpu = copy.gpu(at);
        if gpu % 4 != 0 {
            return refuse(Refusal::Alignment);
        }
        job.instances = Some((gpu, (gpu & 15) as u32));
        job.instance_copy = Some((copy.clone(), at));
        #[cfg(feature = "diagnostics")]
        {
            let mut d = vec![[0u32; 16]; count.min(1 << 16) as usize];
            // SAFETY: plain data of that many bytes.
            let bytes = unsafe { std::slice::from_raw_parts_mut(d.as_mut_ptr().cast::<u8>(), d.len() * 64) };
            // Title memory holds the descriptions as the CPU wrote them, which is
            // what the build reads, also when the ring member is a buffer the GPU
            // owns (its shader writes come after the build): not a stale read.
            if crate::host::read_title(at as *const u8, bytes) {
                job.described = d;
            }
        }
        COPIES.with(|c| c.borrow_mut().push((copy, at, len)));
        return Some(job);
    }
    let mut copies = Vec::new();
    for i in 0..u64::from(count.min(MOST_GEOMETRIES)) {
        match geometry(at.saturating_add(i * 56), &mut copies) {
            Ok((g, decode, positions, transform, seen)) => {
                if let Some((source, triangles, swap)) = decode {
                    job.decodes.push((job.geometries.len(), source, triangles, swap));
                }
                if let Some((source, stride)) = positions {
                    // SAFETY: triangle descriptions (`geometry` makes only those).
                    let vertices = unsafe { g.Anonymous.Triangles.VertexCount };
                    job.positions.push((job.geometries.len(), source, vertices, stride));
                }
                if let Some((at, bytes)) = transform {
                    job.transforms.push((job.geometries.len(), at, bytes));
                }
                job.geometries.push(g);
                #[cfg(feature = "diagnostics")]
                job.sources.push(seen);
                #[cfg(not(feature = "diagnostics"))]
                let () = seen;
            }
            Err(r) => return refuse(r),
        }
    }
    COPIES.with(|c| c.borrow_mut().extend(copies));
    Some(job)
}

/// The host's sizes of `job` built in full (an update's scratch beside them), into
/// [`Job::info`]: the prebuild of the inputs the build will take, with the addresses the
/// build sets later (transforms, decoded indices and positions, the instances) present.
fn size_job(ready: &Ready, job: &mut Job) {
    let stand_in = ready.empty_gpu;
    // Patch stand-in GPU addresses in place and restore after the prebuild
    // call so we avoid cloning `job.geometries` on every single RT job.
    let saved_t: Vec<(usize, u64)> = job
        .transforms
        .iter()
        .map(|t| {
            // SAFETY: triangle geometry desc (`geometry` makes only those).
            let prev = unsafe { job.geometries[t.0].Anonymous.Triangles.Transform3x4 };
            job.geometries[t.0].Anonymous.Triangles.Transform3x4 = stand_in;
            (t.0, prev)
        })
        .collect();
    let saved_d: Vec<(usize, u64)> = job
        .decodes
        .iter()
        .map(|d| {
            // SAFETY: triangle geometry desc.
            let prev = unsafe { job.geometries[d.0].Anonymous.Triangles.IndexBuffer };
            job.geometries[d.0].Anonymous.Triangles.IndexBuffer = stand_in;
            (d.0, prev)
        })
        .collect();
    let saved_p: Vec<(usize, u64)> = job
        .positions
        .iter()
        .map(|p| {
            // SAFETY: triangle geometry desc.
            let prev = unsafe { job.geometries[p.0].Anonymous.Triangles.VertexBuffer.StartAddress };
            job.geometries[p.0].Anonymous.Triangles.VertexBuffer.StartAddress = stand_in;
            (p.0, prev)
        })
        .collect();
    let instances = if job.top && job.count > 0 { stand_in } else { 0 };
    let inputs = host_inputs(job.top, job.flags & !0x20, job.count, &job.geometries, instances);
    job.info = prebuild_info(&ready.device, &inputs);
    for (g, prev) in saved_p {
        job.geometries[g].Anonymous.Triangles.VertexBuffer.StartAddress = prev;
    }
    for (g, prev) in saved_d {
        job.geometries[g].Anonymous.Triangles.IndexBuffer = prev;
    }
    for (g, prev) in saved_t {
        job.geometries[g].Anonymous.Triangles.Transform3x4 = prev;
    }
}

thread_local! {
    /// Host copies the jobs being made read, with the title range: brought up to date on the
    /// list the jobs are recorded on.
    static COPIES: std::cell::RefCell<Vec<(Arc<crate::shadow::Shadow>, u64, u64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The component bytes of a vertex format the host builds from (tier 1.1), `None` for
/// others.
fn component(format: u32) -> Option<u64> {
    match format {
        6 | 16 | 24 => Some(4),
        10 | 34 | 13 | 37 | 11 | 35 => Some(2),
        28 | 31 | 49 | 51 => Some(1),
        _ => None,
    }
}

/// The bytes of one vertex of a format [`component`] takes.
fn vertex_bytes(format: u32) -> u64 {
    match format {
        6 => 12,
        16 | 10 | 13 | 11 => 8,
        34 | 37 | 35 | 24 | 28 | 31 => 4,
        _ => 2,
    }
}

/// What [`geometry`] says of the title's side of a geometry: its [`Source`] in diagnostics
/// builds, nothing in others.
#[cfg(feature = "diagnostics")]
type Seen = Source;
#[cfg(not(feature = "diagnostics"))]
type Seen = ();

/// Geometries of one bottom level the host builds and sizes at most (the rest of a longer
/// list are not built).
const MOST_GEOMETRIES: u32 = 1 << 16;

/// The 24-byte D3D12 inputs at `at` (type, flags, count, layout, pointer) as the host takes
/// them: the level, the D3D12 build flags (the title's bits above them dropped), the count, the
/// title address of the instance or geometry descriptions. A layout other than an array is
/// refused (with descriptions to read).
struct Header {
    top: bool,
    flags: u32,
    count: u32,
    descs: u64,
}

fn header(at: u64) -> Result<Header, Refusal> {
    let h = header_from_words(read::<[u32; 6]>(at).ok_or(Refusal::Unreadable)?)?;
    Ok(kept_top_flags(h))
}

/// Applies top-level build flag overrides (`CAIPI_RT_TLAS_EVERY` and `CAIPI_RT_FAST_BUILD=tlas`)
/// consistently across both prebuild sizing (`header`) and batched build execution
/// (`parse_build_desc_header`).
fn kept_top_flags(mut h: Header) -> Header {
    if h.top {
        if crate::perf_flags::rt_fast_build_tlas() {
            // Swap PREFER_FAST_TRACE (0x4) for PREFER_FAST_BUILD (0x8).
            h.flags = (h.flags & !0x4) | 0x8;
        }
        if crate::perf_flags::rt_tlas_every() > 1 {
            h.flags |= 0x1;
        }
    }
    h
}

fn header_from_words([kind, flags, count, layout, lo, hi]: [u32; 6]) -> Result<Header, Refusal> {
    let descs = u64::from(lo) | (u64::from(hi) << 32);
    if count > 0 && layout != 0 {
        return Err(Refusal::Layout);
    }
    Ok(Header { top: kind == 0, flags: flags & 0x3F, count, descs })
}

/// A geometry description as the host builds it, from its 56 bytes alone ([`describe`]), and
/// the title's side of it that the build reads buffers by.
struct Described {
    desc: D3D12_RAYTRACING_GEOMETRY_DESC,
    /// The title's index and vertex formats, the description's transform field (an address, or
    /// at a prebuild a marker: 0 none, else one), index and vertex counts, index and vertex
    /// buffers (title addresses), stride (the low 15 bits), corner swap (stride bit 15).
    index_format: u32,
    vertex_format: u32,
    transform: u64,
    indices: u32,
    vertices: u32,
    ib: u64,
    vb: u64,
    stride: u64,
    swap: bool,
    /// The packed index format with fewer than 3 indices: no triangle, and no buffer read.
    empty: bool,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
struct GeometryInput {
    kind: u32,
    flags: u32,
    transform: u64,
    index_format: u32,
    vertex_format: u32,
    indices: u32,
    vertices: u32,
    ib: u64,
    vb: u64,
    stride_word: u64,
}
const _: () = assert!(size_of::<GeometryInput>() == 56);
// SAFETY: all fields are unsigned integers, totaling exactly 56 bytes.
unsafe impl crate::bvh::ReadValue for GeometryInput {}

/// The geometry description (56 bytes: type, flags, transform, index format, vertex format,
/// index count, vertex count, index buffer, vertex buffer, stride) at `g` in host form, reading
/// no buffer: what the build takes ([`geometry`] sets its addresses) and the prebuild sizes
/// ([`prebuild`]), so that the title is told the sizes of what the host builds. The host's
/// formats: format 16 (quantised positions) decoded to R32G32B32_FLOAT with a stride of 12,
/// the packed index format 53 decoded to R16_UINT, three indices a triangle (what the title
/// tells its prebuilds: 57 and that count); with fewer than 3 indices it has no triangle, and is
/// a geometry with none: no index buffer (D3D12 takes an index format only with one), so no
/// vertices either (they would be triangles). D3D12's prebuild may look at whether an address is
/// null and at nothing behind it: each address the build will have (a transform where the
/// field is not 0, an index buffer where there is an index format, a vertex buffer where there
/// are vertices) is `stand_in` here, the others 0.
fn describe(g: u64, stand_in: u64) -> Result<Described, Refusal> {
    let Some(GeometryInput { kind, flags, transform, index_format, vertex_format, indices, vertices, ib, vb, stride_word }) =
        read::<GeometryInput>(g)
    else {
        // Procedural geometry only needs a readable type to be refused.
        return Err(match read::<u32>(g) {
            Some(kind) if kind != 0 => Refusal::Procedural,
            _ => Refusal::Unreadable,
        });
    };
    if kind != 0 {
        return Err(Refusal::Procedural);
    }
    // The console's stride is the low 15 bits; bit 15 swaps corners 0 and 2 of a packed
    // index buffer's triangles.
    let stride = stride_word & 0x7FFF;
    let swap = stride_word & 0x8000 != 0;
    let comp = component(vertex_format).ok_or(Refusal::VertexFormat)?;
    if vertices > 0 && stride % comp != 0 {
        return Err(Refusal::Alignment);
    }
    // What the build reads: the decoded positions of format 16, else the title's vertices.
    let (vertex_host, stride_host) =
        if vertex_format == 16 { (DXGI_FORMAT_R32G32B32_FLOAT, 12) } else { (DXGI_FORMAT(vertex_format as i32), stride) };
    let empty = index_format == 53 && indices < 3;
    let (index_host, count_host) = match index_format {
        0 => (DXGI_FORMAT_UNKNOWN, indices),
        57 | 42 => (DXGI_FORMAT(index_format as i32), indices),
        53 if empty => (DXGI_FORMAT_UNKNOWN, 0),
        53 => (DXGI_FORMAT_R16_UINT, indices / 3 * 3),
        _ => return Err(Refusal::IndexFormat),
    };
    let vertices_host = if empty { 0 } else { vertices };
    let present = |yes: bool| if yes { stand_in } else { 0 };
    let desc = D3D12_RAYTRACING_GEOMETRY_DESC {
        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
        Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(flags as i32 & 3),
        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                Transform3x4: present(transform != 0),
                IndexFormat: index_host,
                VertexFormat: vertex_host,
                IndexCount: count_host,
                VertexCount: vertices_host,
                IndexBuffer: present(index_host != DXGI_FORMAT_UNKNOWN),
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                    StartAddress: present(vertices_host > 0),
                    StrideInBytes: stride_host,
                },
            },
        },
    };
    Ok(Described { desc, index_format, vertex_format, transform, indices, vertices, ib, vb, stride, swap, empty })
}

/// D3D12 inputs of a structure: `count` instances at `instances` for a top level, `geometries`
/// for a bottom level. The prebuild and the build make theirs here.
fn host_inputs(
    top: bool,
    flags: u32,
    count: u32,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    instances: u64,
) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: if top {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL
        } else {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL
        },
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(flags as i32),
        NumDescs: if top { count } else { geometries.len() as u32 },
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: if top {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: instances }
        } else {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: geometries.as_ptr() }
        },
    }
}

/// `CAIPI_RT_PREBUILD_MEMO`: the host device's prebuilds ([`prebuild_info`]) by the hash of their
/// [`prebuild_key`], each with its whole key (a hash met by another key is asked of the device
/// and replaces it). Emptied when it holds [`PREBUILD_MEMO_MOST`].
#[allow(clippy::type_complexity)]
static PREBUILD_MEMO: Mutex<
    Option<crate::host::FastMap<u64, (Box<[u64]>, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO)>>,
> = Mutex::new(None);

/// The prebuilds [`PREBUILD_MEMO`] holds at most.
const PREBUILD_MEMO_MOST: usize = 4096;

/// [`PREBUILD_MEMO`]'s counts: answered from it, asked of the device (and kept), checked against
/// the device (`=check`), differing from the device (must be 0).
static PREBUILD_MEMO_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// With `CAIPI_RT_PREBUILD_MEMO=check`: the answers from the memo asked of the device again and
/// compared, the first this many.
const PREBUILD_MEMO_CHECKS: u64 = 1000;

/// What D3D12's prebuild of `inputs` can depend on, as words into `key`: every field of the
/// inputs and of their geometry descriptions but the GPU addresses, which the prebuild does not
/// read ("GPU virtual addresses in the input structure are not dereferenced"), of which whether
/// each is null is kept (it may look at that). A triangle geometry is 5 words, a box geometry
/// 4, each led by its type: one key is one set of inputs. `false` for inputs it does not take
/// apart (a layout of pointers, another geometry type): those are not memoised.
fn prebuild_key(inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS, key: &mut Vec<u64>) -> bool {
    key.clear();
    let set = |a: u64| u64::from(a != 0);
    if inputs.DescsLayout != D3D12_ELEMENTS_LAYOUT_ARRAY {
        return false;
    }
    key.push(u64::from(inputs.Type.0 as u32) | (u64::from(inputs.Flags.0 as u32) << 32));
    key.push(u64::from(inputs.NumDescs));
    if inputs.Type == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL {
        // SAFETY: a top level's member of the union.
        key.push(set(unsafe { inputs.Anonymous.InstanceDescs }));
        return true;
    }
    if inputs.Type != D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL {
        return false;
    }
    if inputs.NumDescs == 0 {
        return true;
    }
    // SAFETY: a bottom level's member of the union.
    let at = unsafe { inputs.Anonymous.pGeometryDescs };
    if at.is_null() {
        return false;
    }
    // SAFETY: an array layout: `NumDescs` descriptions there, alive through the prebuild.
    let geometries = unsafe { std::slice::from_raw_parts(at, inputs.NumDescs as usize) };
    for g in geometries {
        let head = u64::from(g.Type.0 as u32) | (u64::from(g.Flags.0 as u32) << 32);
        if g.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
            // SAFETY: a triangle geometry's member of the union.
            let t = unsafe { &g.Anonymous.Triangles };
            key.extend_from_slice(&[
                head,
                set(t.Transform3x4) | (set(t.IndexBuffer) << 1) | (set(t.VertexBuffer.StartAddress) << 2),
                u64::from(t.IndexFormat.0 as u32) | (u64::from(t.VertexFormat.0 as u32) << 32),
                u64::from(t.IndexCount) | (u64::from(t.VertexCount) << 32),
                t.VertexBuffer.StrideInBytes,
            ]);
        } else if g.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS {
            // SAFETY: a box geometry's member of the union.
            let b = unsafe { &g.Anonymous.AABBs };
            key.extend_from_slice(&[head, set(b.AABBs.StartAddress), b.AABBCount, b.AABBs.StrideInBytes]);
        } else {
            return false;
        }
    }
    true
}

/// The hash [`PREBUILD_MEMO`] files a [`prebuild_key`] under.
fn prebuild_hash(key: &[u64]) -> u64 {
    key.iter().fold(key.len() as u64, |h, &x| {
        let h = (h ^ x ^ (x >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^ (h >> 29)
    })
}

/// The host device's prebuild of `inputs`: with `CAIPI_RT_PREBUILD_MEMO` (on unless `=0`), from
/// [`PREBUILD_MEMO`] when inputs of the same [`prebuild_key`] were asked before. The answer is
/// the device's for equal keys (its prebuild reads nothing the key leaves out), so the memo
/// changes no size; `=check` asks the device again for the first [`PREBUILD_MEMO_CHECKS`]
/// answers and counts (and says once) any that differ, answering with the device's.
fn prebuild_info(
    device: &ID3D12Device5,
    inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
) -> D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO {
    let ask = || {
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: inputs whose descriptions live through the call; D3D12 reads no address.
        unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(inputs, &mut info) };
        info
    };
    let mode = crate::perf_flags::rt_prebuild_memo();
    if mode == 0 {
        return ask();
    }
    thread_local! {
        static KEY: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    KEY.with_borrow_mut(|key| {
        if !prebuild_key(inputs, key) {
            return ask();
        }
        let hash = prebuild_hash(key);
        let found = PREBUILD_MEMO
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|m| m.get(&hash))
            .filter(|(k, _)| **k == **key)
            .map(|(_, info)| *info);
        if let Some(info) = found {
            if mode == 2 && PREBUILD_MEMO_COUNTS[2].fetch_add(1, Ordering::Relaxed) < PREBUILD_MEMO_CHECKS {
                let real = ask();
                let sizes = |i: &D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO| {
                    [i.ResultDataMaxSizeInBytes, i.ScratchDataSizeInBytes, i.UpdateScratchDataSizeInBytes]
                };
                if sizes(&real) != sizes(&info) {
                    PREBUILD_MEMO_COUNTS[3].fetch_add(1, Ordering::Relaxed);
                    static SAID: std::sync::Once = std::sync::Once::new();
                    SAID.call_once(|| {
                        tracing::warn!(
                            memo = ?sizes(&info),
                            device = ?sizes(&real),
                            key = ?key,
                            "host ray tracing: a prebuild from the memo differs from the device's \
                             (CAIPI_RT_PREBUILD_MEMO=check); the device's answered"
                        );
                    });
                    return real;
                }
            }
            PREBUILD_MEMO_COUNTS[0].fetch_add(1, Ordering::Relaxed);
            return info;
        }
        let info = ask();
        PREBUILD_MEMO_COUNTS[1].fetch_add(1, Ordering::Relaxed);
        let mut m = PREBUILD_MEMO.lock().unwrap_or_else(|e| e.into_inner());
        let m = m.get_or_insert_with(Default::default);
        if m.len() >= PREBUILD_MEMO_MOST {
            m.clear();
        }
        m.insert(hash, (key.as_slice().into(), info));
        info
    })
}

/// In place of the DLL's `GetRaytracingAccelerationStructurePrebuildInfo(inputs, stream,
/// info)`: the sizes (result, scratch, update scratch) the title is told for a structure of the
/// 24-byte D3D12 inputs at `inputs` (descriptions as the build's, [`header`] and [`describe`]),
/// the host device's prebuild of them; 0 for inputs the layer does not build by their
/// description (counted by why), which the title takes as no structure. `None` without host
/// ray tracing ([`ready`]): the console library answers ([`crate::bvh`]). The stream
/// description (the console's, of a dehydrated structure) is null at every call the title
/// makes; one that is not is said once, counted and not read.
pub(crate) fn prebuild(inputs: u64, stream: u64) -> Option<[u64; 3]> {
    let Some(ready) = ready() else {
        C[C_PREBUILD_CONSOLE].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    if stream != 0 {
        C[C_PREBUILD_STREAM].fetch_add(1, Ordering::Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                stream = format_args!("{stream:#x}"),
                "host ray tracing: a prebuild with a stream description; answered with the host's sizes of its \
                 inputs, the description not read"
            );
        });
    }
    let stand_in = ready.empty_gpu;
    let sized = header(inputs).and_then(|h| {
        let mut geometries = Vec::new();
        if !h.top {
            for i in 0..u64::from(h.count.min(MOST_GEOMETRIES)) {
                geometries.push(describe(h.descs.saturating_add(i * 56), stand_in)?.desc);
            }
        }
        let instances = if h.top && h.count > 0 { stand_in } else { 0 };
        let inputs = host_inputs(h.top, h.flags, h.count, &geometries, instances);
        let info = prebuild_info(&ready.device, &inputs);
        Ok((h.top, h.top.then_some(h.count), info))
    });
    match sized {
        Ok((top, top_count, info)) => {
            C[if top { C_PREBUILD_TOP } else { C_PREBUILD_BOTTOM }].fetch_add(1, Ordering::Relaxed);
            if let Some(count) = top_count.filter(|_| info.ResultDataMaxSizeInBytes > 0) {
                let mut asked = top_asks();
                let most = asked.entry(info.ResultDataMaxSizeInBytes).or_insert(0);
                *most = (*most).max(count);
            }
            // A scratch of 0 is the title's word for no structure as much as a result of 0;
            // D3D12 may need none for a structure it builds: the title is told 256 bytes (the
            // scratch's alignment) for it.
            let result = info.ResultDataMaxSizeInBytes;
            let scratch = if result > 0 { info.ScratchDataSizeInBytes.max(256) } else { info.ScratchDataSizeInBytes };
            Some([result, scratch, info.UpdateScratchDataSizeInBytes])
        }
        Err(r) => {
            r.zero();
            Some([0; 3])
        }
    }
}

/// A geometry description (56 bytes) at `g` in host form ([`describe`], with the build's
/// addresses), the packed index buffer to decode for it: (host address and bias, triangles,
/// corner swap), the quantised positions to decode for it: (host address and bias of the
/// header, stride), its transform (title address, the 48 bytes there now; the description's
/// `Transform3x4` is set by [`place_transforms`]), and its title side.
#[allow(clippy::type_complexity)]
fn geometry(
    g: u64,
    copies: &mut Vec<(Arc<crate::shadow::Shadow>, u64, u64)>,
) -> Result<
    (
        D3D12_RAYTRACING_GEOMETRY_DESC,
        Option<((u64, u64), u32, bool)>,
        Option<((u64, u64), u32)>,
        Option<(u64, [u32; 12])>,
        Seen,
    ),
    Refusal,
> {
    let Described { mut desc, index_format, vertex_format, transform, indices, vertices, ib, vb, stride, swap, empty } =
        describe(g, 0)?;
    let comp = component(vertex_format).ok_or(Refusal::VertexFormat)?;
    let mut copy_of = |at: u64, len: u64| -> Result<u64, Refusal> {
        let c = crate::shadow::find(at, len).ok_or(Refusal::NoCopy)?;
        if c.left(at) < len {
            return Err(Refusal::NoCopy);
        }
        let gpu = c.gpu(at);
        copies.push((c, at, len));
        Ok(gpu)
    };
    // The title's bytes now: it wrote them before the call and does not again while the
    // record is in use ([`Job::transforms`]).
    let transform_bytes = if transform != 0 {
        Some((transform, read::<[u32; 12]>(transform).ok_or(Refusal::Unreadable)?))
    } else {
        None
    };
    // Vertex format 16, the console's quantised position ([`POSITIONS`]): its header, before
    // the vertex buffer, is read with the vertices from the same host copy.
    let quantised = vertex_format == 16;
    let mut positions = None;
    let vertex_gpu = if vertices > 0 && !empty {
        let len = u64::from(vertices - 1) * stride + vertex_bytes(vertex_format);
        let gpu = if quantised {
            let header = vb.checked_sub(HEADER).ok_or(Refusal::Header)?;
            // Readable title memory: a page that is not reads as zeros in a
            // copy. A piece's address is not memory: its system copy is
            // read (`crate::pieces`), and a header outside the vertex
            // buffer's piece is counted.
            crate::pieces::header(header, vb);
            read::<[u32; 8]>(crate::pieces::readable(header, HEADER, crate::pieces::Reader::Header)).ok_or(Refusal::Header)?;
            copy_of(header, HEADER + len)? + HEADER
        } else {
            copy_of(vb, len)?
        };
        if gpu % comp != 0 {
            return Err(Refusal::Alignment);
        }
        if quantised {
            let header = gpu - HEADER;
            // (the decoded buffer's address is set when it is made)
            positions = Some(((header & !15, header & 15), stride as u32));
            0
        } else {
            gpu
        }
    } else {
        0
    };
    let (index_gpu, decode) = match index_format {
        0 => (0, None),
        // (the packed format with no triangle: its geometry has none, [`describe`])
        _ if empty => (0, None),
        57 | 42 => {
            let size = if index_format == 57 { 2 } else { 4 };
            let gpu = copy_of(ib, u64::from(indices) * size)?;
            if gpu % size != 0 {
                return Err(Refusal::Alignment);
            }
            (gpu, None)
        }
        // 53 ([`describe`] takes no other)
        _ => {
            let len = crate::bvh::packed_indices(ib);
            if len == 0 {
                return Err(Refusal::Unreadable);
            }
            let gpu = copy_of(ib, len)?;
            if gpu % 4 != 0 {
                return Err(Refusal::Alignment);
            }
            // (the decoded buffer's address is set when it is made)
            (0, Some(((gpu & !15, gpu & 15), indices / 3, swap)))
        }
    };
    // SAFETY: triangle descriptions (`describe` makes only those).
    unsafe {
        let t = &mut desc.Anonymous.Triangles;
        t.Transform3x4 = 0;
        t.IndexBuffer = index_gpu;
        t.VertexBuffer.StartAddress = vertex_gpu;
    }
    #[cfg(feature = "diagnostics")]
    let seen = Source {
        vertices_at: vb,
        indices_at: ib,
        transform_at: transform,
        stride,
        vertex_format,
        index_format,
        swap,
        vertices,
        indices,
    };
    #[cfg(not(feature = "diagnostics"))]
    let seen = ();
    Ok((desc, decode, positions, transform_bytes, seen))
}

/// Puts the jobs' transforms ([`Job::transforms`]) in the list's upload memory ([`Rec::upload`]), 48 bytes each (on
/// 16 bytes, as D3D12 asks), and points their geometries' `Transform3x4` there. Without
/// upload memory the jobs that have transforms are taken out (counted: no buffer) and their
/// structures lose any host structure. In diagnostics builds the title's bytes are read again when the list is submitted, where the mirror read
/// them before, and compared ([`transforms_checked`]).
fn place_transforms(rec: &mut Rec, jobs: &mut Vec<Job>) {
    let n: usize = jobs.iter().map(|j| j.transforms.len()).sum();
    if n == 0 {
        return;
    }
    let Some((gpu, data)) = rec.upload(48 * n as u64) else {
        C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
        let mut m = map();
        jobs.retain(|j| {
            if j.transforms.is_empty() {
                return true;
            }
            m.as_mut().and_then(|m| gone(m, j.dest));
            false
        });
        return;
    };
    let mut at = 0u64;
    for job in jobs.iter_mut() {
        for &(g, _, bytes) in &job.transforms {
            // SAFETY: `data` maps `48 * n` bytes of upload memory the list holds until it is
            // reset; `at` stays below that.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<u8>(), data.add(at as usize), 48) };
            job.geometries[g].Anonymous.Triangles.Transform3x4 = gpu + at;
            at += 48;
        }
    }
    C[C_TRANSFORMS].fetch_add(n as u64, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    {
        let kept: Vec<(u64, [u32; 12])> =
            jobs.iter().flat_map(|j| j.transforms.iter().map(|&(_, at, bytes)| (at, bytes))).collect();
        rec.run(move |l| l.defer_host(move || transforms_checked(&kept)));
    }
}

/// The transforms' check (diagnostics builds), at the
/// submission of the list a call's builds were recorded on: the title's 48 bytes at each
/// transform's address against those read at the call ([`TRANSFORM_CHECK`]).
#[cfg(feature = "diagnostics")]
fn transforms_checked(kept: &[(u64, [u32; 12])]) {
    for &(at, bytes) in kept {
        let mut now = [0u32; 12];
        // SAFETY: plain data of 48 bytes.
        let to = unsafe { std::slice::from_raw_parts_mut(now.as_mut_ptr().cast::<u8>(), 48) };
        let i = if !crate::host::read_title(at as *const u8, to) {
            T_UNREADABLE
        } else if now != bytes {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    at = format_args!("{at:#x}"),
                    "host ray tracing: a geometry transform changed in title memory between the title's build call and \
                     the submission of its list, the build used the bytes at the call (the first 8 are said)"
                );
            }
            T_CHANGED
        } else {
            T_SAME
        };
        TRANSFORM_CHECK[i].fetch_add(1, Ordering::Relaxed);
    }
}

/// The transforms' check since the last report: the same at the submission, changed, not
/// readable.
#[cfg(feature = "diagnostics")]
static TRANSFORM_CHECK: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
#[cfg(feature = "diagnostics")]
const T_SAME: usize = 0;
#[cfg(feature = "diagnostics")]
const T_CHANGED: usize = 1;
#[cfg(feature = "diagnostics")]
const T_UNREADABLE: usize = 2;

// ---- where a call's commands go (`CAIPI_RT_DEFER_RECORD`) ----

/// Where the commands of a build call go: onto the host list `now`, as the call is made (on the
/// title's thread, the list translated up to the call: `list::with_recording`), or, with
/// `CAIPI_RT_DEFER_RECORD` on a list whose calls are written down, into `later`, in their order,
/// made by the thread that translates the list when it reaches the call
/// (`list::write_external`, [`Later`]). The rest of the call (the structure map, placement and
/// sizes, the buffers it makes, the title memory it reads) is done at the call either way, in
/// the same order: a step kept for later owns what it uses.
struct Rec<'a> {
    now: Option<&'a HostList>,
    later: Vec<Box<dyn FnOnce(&HostList)>>,
    /// The call's builds, after all of `later`: apart from it, so that calls
    /// can share their recording ([`join`]).
    builds: Option<Box<Builds>>,
}

impl<'a> Rec<'a> {
    fn now(l: &'a HostList) -> Self {
        Rec { now: Some(l), later: Vec::new(), builds: None }
    }

    fn later() -> Self {
        Rec { now: None, later: Vec::new(), builds: None }
    }

    /// Records `step` on the list now, or keeps it for later.
    fn run(&mut self, step: impl FnOnce(&HostList) + 'static) {
        match self.now {
            Some(l) => step(l),
            None => self.later.push(Box::new(step)),
        }
    }

    /// Records the call's builds, its last step, now, or keeps them for later.
    fn build(&mut self, builds: Builds) {
        match self.now {
            Some(l) => record_builds(l, vec![builds]),
            None => self.builds = Some(Box::new(builds)),
        }
    }

    /// `len` bytes of upload memory (on 256 bytes) that live until the list has run: the list's
    /// own, now; later, a buffer of ours, written now and kept by the list where the call's
    /// commands are recorded.
    fn upload(&mut self, len: u64) -> Option<(u64, *mut u8)> {
        if let Some(l) = self.now {
            return l.scratch(len);
        }
        let (buffer, data) = host()?.upload_buffer(crate::hostmem::Pool::RayTracing, len.max(16).next_multiple_of(256))?;
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        self.run(move |l| l.keep(&buffer));
        Some((gpu, data))
    }
}

/// A build call planned at the call and recorded later ([`Rec`]): its steps, what the
/// structures it took out of the map or replaced hold ([`Retired`]), the structures it mapped
/// as built, and whether a pass of ours is among the steps.
struct Later {
    steps: Vec<Box<dyn FnOnce(&HostList)>>,
    /// Its builds, recorded after its steps; none where the call left none.
    builds: Option<Box<Builds>>,
    /// The title's buffers its builds and passes read ([`join`]).
    reads: Vec<join::Bytes>,
    retired: Vec<Retired>,
    built: Vec<u64>,
    passes: bool,
}

// SAFETY: made on the title's thread and moved once to the thread that runs it; the steps own
// D3D12 objects (free-threaded), the layer's shared records (`Arc`s of types shared between
// threads already: host copies, ranges, spans, leases, the post-build buffers) and plain data.
unsafe impl Send for Later {}

impl Later {
    /// Records `calls` on the title's list `list` (a list of ours, where they were written
    /// down; or the title's list itself, at the call, should it no longer take a call written
    /// down): the steps of each, then the builds of all ([`record_builds`]; one call but where
    /// more were joined, [`join`]). Where it has no host list nothing is recorded, and the
    /// structures the calls mapped as built are taken out (counted).
    fn run_all(calls: Vec<Later>, list: crate::object::This) {
        let _zone = caipi_tracy::zone!("ray tracing: host structure builds recorded (written down)");
        let built: Vec<u64> = calls.iter().flat_map(|c| c.built.iter().copied()).collect();
        let done = crate::list::with_recording(list, |l, state| {
            let (mut builds, mut retired, mut passes) = (Vec::new(), Vec::new(), false);
            for call in calls {
                for step in call.steps {
                    step(l);
                }
                builds.extend(call.builds.map(|b| *b));
                retired.extend(call.retired);
                passes |= call.passes;
            }
            if !builds.is_empty() {
                record_builds(l, builds);
            }
            if !retired.is_empty() {
                l.hold(Box::new(retired));
            }
            if passes {
                // Our passes set the compute root signature and pipeline.
                state.host_compute_lost();
            }
        });
        if done.is_none() {
            C[C_NO_LIST].fetch_add(1, Ordering::Relaxed);
            unrecorded(&built);
        }
    }
}

impl join::Call for Later {
    fn uses(&self) -> join::Uses {
        let mut uses = join::Uses { reads: self.reads.clone(), ..Default::default() };
        if let Some(b) = &self.builds {
            b.uses(&mut uses);
        }
        uses
    }

    fn own_scratch(&mut self, builds: &[usize]) -> bool {
        self.builds.as_mut().is_some_and(|b| b.own_scratch(builds))
    }
}

/// The structures at `built`, mapped as built by a call planned for a later recording that
/// was never recorded: taken out of the map (counted), so that nothing binds or names a
/// structure no build wrote.
fn unrecorded(built: &[u64]) {
    DEFERRED[D_NO_LIST].fetch_add(1, Ordering::Relaxed);
    let mut m = map();
    if let Some(m) = m.as_mut() {
        for &dest in built {
            gone(m, dest);
        }
    }
}

/// Build calls since the last report by how they were recorded: later, by the thread that
/// translates the list ([`D_LATER`]); at the call, with the switch off or on a list whose calls
/// are not written down ([`D_NOT_WRITTEN`]), on a list written down but closed or not recording
/// ([`D_CLOSED`]), or building a top level the dedup may pass over ([`D_DEDUP`]:
/// `CAIPI_RT_TLAS_DEDUP` reads the list as translated to the call); and those recorded later
/// that found no host list (their structures taken out, [`D_NO_LIST`]).
static DEFERRED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const D_LATER: usize = 0;
const D_NOT_WRITTEN: usize = 1;
const D_CLOSED: usize = 2;
const D_DEDUP: usize = 3;
const D_NO_LIST: usize = 4;

/// How [`record`] records a call: later ([`Rec`]), or at the call, counted by why (one of
/// [`DEFERRED`]'s places).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recording {
    Later,
    Now(usize),
}

/// [`record`]'s choice for a call: `on` the switch (`CAIPI_RT_DEFER_RECORD`), `written` the list's
/// calls are written down, `writable` it records and is not closed, `dedup`
/// (`CAIPI_RT_TLAS_DEDUP`), whether it is a `rehydrate`, and whether it builds a top level with
/// instances (`tops`).
fn record_choice(on: bool, written: bool, writable: bool, dedup: bool, rehydrate: bool, tops: bool) -> Recording {
    if !on || !written {
        return Recording::Now(D_NOT_WRITTEN);
    }
    if !writable {
        return Recording::Now(D_CLOSED);
    }
    if dedup && !rehydrate && tops {
        return Recording::Now(D_DEDUP);
    }
    Recording::Later
}

/// Records `jobs` on the host list of the title's list `list`: the decodes and instance
/// passes, then the builds and the compacted sizes. With `CAIPI_RT_DEFER_RECORD` on a list whose
/// calls are written down, planned here and recorded later ([`Rec`], [`record_choice`]).
fn record(list: usize, jobs: Vec<Job>, rehydrate: bool) {
    let copies = COPIES.with(|c| std::mem::take(&mut *c.borrow_mut()));
    if jobs.is_empty() {
        return;
    }
    let Some(ready) = made() else { return };
    let this = list as crate::object::This;
    let how = if crate::perf_flags::rt_defer_record() {
        let (written, writable) = crate::list::writes_down(this);
        let tops = jobs.iter().any(|j| j.top && j.count > 0);
        let dedup = !rehydrate && tops && crate::perf_flags::rt_tlas_dedup();
        record_choice(true, written, writable, dedup, rehydrate, tops)
    } else {
        Recording::Now(D_NOT_WRITTEN)
    };
    let why = match how {
        Recording::Later => {
            DEFERRED[D_LATER].fetch_add(1, Ordering::Relaxed);
            // (what the call builds, and the title's buffers it reads, for [`join`]: its
            // scratch is among its copies too, and is written)
            let looked_at = join::looked_at();
            let levels = join::Levels::of(rehydrate, jobs.iter().map(|j| j.top));
            let reads: Vec<join::Bytes> = if looked_at && levels == join::Levels::Bottom {
                let scratch = |gpu: u64, len: u64| jobs.iter().any(|j| j.scratch == Some((gpu, len)));
                let read = copies.iter().map(|(copy, at, len)| (copy.gpu(*at), *len));
                read.filter(|&(gpu, len)| !scratch(gpu, len)).map(|(gpu, len)| (gpu, gpu.saturating_add(len))).collect()
            } else {
                Vec::new()
            };
            let mut rec = Rec::later();
            // The copies the jobs read: asked at the call's place, brought up to date when the
            // list is submitted (as at the call).
            rec.run(move |l| {
                for (copy, at, len) in &copies {
                    copy.refresh(l, *at, *len, Ask::sized(Who::RtRange, *len));
                }
            });
            RETIRING.with(|r| *r.borrow_mut() = Some(Vec::new()));
            let planned = record_jobs(ready, &mut rec, jobs, rehydrate);
            let retired = RETIRING.with(|r| r.borrow_mut().take()).unwrap_or_default();
            let later =
                Later { steps: rec.later, builds: rec.builds, reads, retired, built: planned.built, passes: planned.passes };
            if looked_at {
                if let Err(later) = join::write(this, levels, later) {
                    Later::run_all(vec![later], this);
                }
                return;
            }
            if let Err(work) = crate::list::write_external(this, Box::new(move |back| Later::run_all(vec![later], back))) {
                // (Checked writable above, on this thread, which alone records the list.)
                work(this);
            }
            return;
        }
        Recording::Now(why) => why,
    };
    DEFERRED[why].fetch_add(1, Ordering::Relaxed);
    let done = crate::list::with_recording(this, |l, state| {
        for (copy, at, len) in &copies {
            copy.refresh(l, *at, *len, Ask::sized(Who::RtRange, *len));
        }
        let passes = record_jobs(ready, &mut Rec::now(l), jobs, rehydrate).passes;
        if passes {
            // Our passes set the compute root signature and pipeline.
            state.host_compute_lost();
        }
    });
    if done.is_none() {
        C[C_NO_LIST].fetch_add(1, Ordering::Relaxed);
    }
}

/// What [`record_jobs`] did: whether a pass of ours is among its commands, and the structures
/// it mapped as built (their names), for a recording that never happens ([`unrecorded`]).
struct Planned {
    passes: bool,
    built: Vec<u64>,
}

/// [`record`]'s work: planned here, at the call, its commands recorded through `rec` (now, or
/// later in the same order).
fn record_jobs(ready: &'static Ready, rec: &mut Rec, mut jobs: Vec<Job>, rehydrate: bool) -> Planned {
    let _zone = caipi_tracy::zone!("ray tracing: host structure builds recorded");
    let _site = crate::audit::Scope::new(crate::audit::Site::Rt);
    let nothing = || Planned { passes: false, built: Vec::new() };
    // (later, the list of ours is cast where the builds are recorded)
    if let Some(l) = rec.now
        && l.list.cast::<ID3D12GraphicsCommandList4>().is_err()
    {
        return nothing();
    }
    place_transforms(rec, &mut jobs);
    let update_every = crate::perf_flags::rt_update_every();
    if update_every > 1 && !rehydrate {
        let frame = crate::frame::current();
        let tiered = crate::perf_flags::rt_tiered_refit();
        let guard = map_read();
        jobs.retain(|job| {
            if job.top || (job.flags & 0x20 == 0) || !job.posts.is_empty() {
                return true;
            }
            let cadence = if tiered {
                let tris = copy_len(&job.geometries).1;
                if tris < 512 {
                    update_every.saturating_mul(2).min(8)
                } else if tris >= 4096 {
                    update_every.min(2)
                } else {
                    update_every
                }
            } else {
                update_every
            };
            let phase = frame.wrapping_add((job.dest >> 8).wrapping_mul(0x9E37_79B9_7F4A_7C15));
            if phase.is_multiple_of(cadence) {
                return true;
            }
            let sig = geom_signature(false, job.count, &job.geometries);
            let compatible = guard
                .as_ref()
                .and_then(|m| m.get(&job.dest))
                .is_some_and(|s| update_compatible((s.top, s.updatable, s.build_flags, s.geom_sig), false, job.flags, sig));
            // Only skip when an existing compatible BLAS is already in place.
            !compatible
        });
    }
    if jobs.is_empty() {
        return nothing();
    }
    // A call that writes bottom levels: a top level built before it no longer stands for one
    // built after it, and its own top levels keep no record ([`top_repeat`]).
    let bottoms_written = jobs.iter().any(|j| !j.top);
    if bottoms_written {
        BOTTOM_WRITES.fetch_add(1, Ordering::Relaxed);
    }
    let bottoms = BOTTOM_WRITES.load(Ordering::Relaxed);
    // `CAIPI_RT_TLAS_EVERY` ([`tlas_plan`]) and `CAIPI_RT_INSTANCE_CULL` ([`eye_in_space`]): the
    // title's instances read at the call; the kept top levels this call updates (taken out of
    // [`KEPT`] until their record is put again) and the keys of those it builds in full.
    let every = if rehydrate { 1 } else { crate::perf_flags::rt_tlas_every() };
    let cull = !rehydrate && ready.copies.instances_cull.is_some();
    let mut kept_now: Vec<(u64, Kept)> = Vec::new();
    let mut kept_fresh: Vec<(u64, KeptKey)> = Vec::new();
    let seq = if every > 1 { kept_seq() } else { 0 };
    if (every > 1 || cull) && jobs.iter().any(|j| j.top && j.count > 0) {
        let frame = crate::frame::current();
        // (bottom levels this call writes, any way: a kept top level naming one is built in full)
        let written_here: Vec<u64> = jobs.iter().filter(|j| !j.top).map(|j| j.dest).collect();
        let camera = if cull { camera_eye() } else { None };
        let mut descs: Vec<[u32; 16]> = Vec::new();
        let mut skipped: Vec<usize> = Vec::new();
        for i in 0..jobs.len() {
            let job = &jobs[i];
            // (a full build of instances, asking no compacted size, the only one at its name in the call)
            if !job.top || job.count == 0 || job.flags & 0x20 != 0 || !job.posts.is_empty() {
                continue;
            }
            let dest = job.dest;
            if jobs.iter().filter(|j| j.dest == dest).count() > 1 || !read_instances(job, &mut descs) {
                KEPT_COUNTS[K_NONE].fetch_add(u64::from(every > 1), Ordering::Relaxed);
                continue;
            }
            if cull {
                let which = if bottoms_written {
                    CU_BOTTOMS
                } else if let Some(camera) = camera {
                    let eye = eye_in_space(camera, &descs);
                    if eye == [0.0; 3] && camera != [0.0; 3] {
                        CULL_COUNTS[CU_ORIGIN].fetch_add(1, Ordering::Relaxed);
                    }
                    jobs[i].eye = Some(eye);
                    CU_CULLED
                } else {
                    CU_NO_CAMERA
                };
                CULL_COUNTS[which].fetch_add(1, Ordering::Relaxed);
            }
            if every <= 1 {
                continue;
            }
            let job = &jobs[i];
            let (ids, names) = instance_ids(&descs);
            let plan = {
                let mut k = kept();
                let standing = k.get(&dest);
                let rewritten = standing.is_some_and(|s| written_here.iter().any(|d| s.key.names.binary_search(d).is_ok()));
                let phase = tlas_phase(frame, dest, every);
                let plan = tlas_plan(standing.map(|s| &s.key), &ids, job.flags, job.count, frame, every, phase, bottoms, rewritten);
                match plan {
                    TlasPlan::Update => k.remove(&dest).map(|s| (plan, Some(s))).unwrap_or((TlasPlan::Build(K_NONE), None)),
                    _ => (plan, None),
                }
            };
            // The record standing at the name must be the one kept: a top level with the kept holds
            // and array (anything else recorded there since forgot it, [`put`], [`gone`]).
            let (plan, taken) = match plan {
                (TlasPlan::Build(_), _) => plan,
                (p, taken) => {
                    let ours = |holds: usize, array: usize| {
                        map_read().as_ref().and_then(|m| m.get(&dest)).is_some_and(|s| {
                            s.top
                                && s.holds.as_ref().is_some_and(|h| Arc::as_ptr(h) as usize == holds)
                                && s.range.as_ref().is_some_and(|r| Arc::as_ptr(r) as usize == array)
                        })
                    };
                    // (the kept one's pointers read with [`KEPT`] alone held, then the map read)
                    let kept_at = match &taken {
                        Some(s) => Some((Arc::as_ptr(&s.instances.holds) as usize, s.array)),
                        None => {
                            let k = kept();
                            k.get(&dest).map(|s| (Arc::as_ptr(&s.instances.holds) as usize, s.array))
                        }
                    };
                    let mine = kept_at.is_some_and(|(h, a)| ours(h, a));
                    if mine { (p, taken) } else { (TlasPlan::Build(K_NONE), None) }
                }
            };
            match plan {
                TlasPlan::Build(why) => {
                    KEPT_COUNTS[why].fetch_add(1, Ordering::Relaxed);
                    kept_fresh.push((
                        dest,
                        KeptKey { ids, names, flags: job.flags, count: job.count, built: frame, writes: 0, dirty: false },
                    ));
                }
                TlasPlan::Skip => {
                    KEPT_COUNTS[K_SKIPPED].fetch_add(1, Ordering::Relaxed);
                    skipped.push(i);
                }
                TlasPlan::Update => {
                    KEPT_COUNTS[K_UPDATED].fetch_add(1, Ordering::Relaxed);
                    if let Some(s) = taken {
                        let job = &mut jobs[i];
                        job.flags |= 0x20;
                        job.instances = None;
                        job.eye = None;
                        job.kept = Some(s.instances.clone());
                        kept_now.push((dest, s));
                    }
                }
            }
        }
        // (skipped: the standing structure and its record stay as they are)
        if !skipped.is_empty() {
            let mut at = 0usize;
            jobs.retain(|_| {
                at += 1;
                !skipped.contains(&(at - 1))
            });
            if jobs.is_empty() {
                return nothing();
            }
        }
    }
    // (A call recorded later does not see the list as translated up to it: its top levels keep
    // no record and are not counted; with the dedup on, a call that builds one is recorded at
    // the call, [`record_choice`].)
    let keyed = !rehydrate && !bottoms_written && rec.now.is_some();
    // Top-level builds that repeat the last at their name ([`top_repeat`]): counted; with
    // `CAIPI_RT_TLAS_DEDUP` one provably identical is not recorded (the structure standing is its
    // result, and its record stays as it is).
    if let Some(l) = rec.now.filter(|_| keyed)
        && jobs.iter().any(|j| j.top && j.count > 0)
    {
        let dedup = crate::perf_flags::rt_tlas_dedup();
        let live = live();
        let list = l.refresh_key();
        jobs.retain(|job| {
            let array = arrays().get(&job.dest).filter(|r| r.len >= u64::from(job.count) * 4).cloned();
            let (Some(array), Some(block)) = (array, job.block.as_ref()) else { return true };
            let Some(now) = top_key(job, list, 0, &live.holds, &array, bottoms, block, job.dest) else {
                return true;
            };
            let Some((copy, at)) = &job.instance_copy else { return true };
            let last = map_read().as_ref().and_then(|m| m.get(&job.dest)).and_then(|s| s.top_key);
            let quiet = !copy.only_held() && !copy.writes_pending();
            let end = at.saturating_add(u64::from(job.count) * 64);
            match top_repeat(last.as_ref(), &now, |mark| l.gpu_written_since(mark, *at as usize, end as usize), quiet) {
                Repeat::No => true,
                Repeat::Same => {
                    TOP_REPEATS[0].fetch_add(1, Ordering::Relaxed);
                    true
                }
                Repeat::Identical => {
                    TOP_REPEATS[0].fetch_add(1, Ordering::Relaxed);
                    TOP_REPEATS[1].fetch_add(1, Ordering::Relaxed);
                    let skip = dedup && job.posts.is_empty();
                    if skip {
                        TOP_REPEATS[2].fetch_add(1, Ordering::Relaxed);
                    }
                    !skip
                }
            }
        });
        if jobs.is_empty() {
            return nothing();
        }
    }
    // Decoded indices ([`decoded_indices`]) and positions (12 bytes a vertex): one buffer for
    // the call.
    let decoded: u64 = jobs
        .iter()
        .flat_map(|j| {
            let indices = j.decodes.iter().map(|d| decoded_indices(d.2));
            indices.chain(j.positions.iter().map(|p| (u64::from(p.2) * 12).next_multiple_of(256)))
        })
        .sum();
    let mut passes = false;
    let mut written: Vec<ID3D12Resource> = Vec::new();
    if decoded > 0
        && let Some(out) = buffer(decoded, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing decoded inputs")
    {
        // SAFETY: a live buffer.
        let base = unsafe { out.GetGPUVirtualAddress() };
        let mut at = 0u64;
        // Each pass's (constants, source, destination, groups), recorded below in this order:
        // the decodes, then the positions.
        let mut decodes: Vec<([u32; 4], u64, u64, u32)> = Vec::new();
        for job in &mut jobs {
            for &(g, (source, bias), triangles, swap) in &job.decodes {
                let groups = triangles.div_ceil(2).div_ceil(64).clamp(1, MOST_GROUPS);
                decodes.push(([triangles, u32::from(swap), bias as u32, groups * 64], source, base + at, groups));
                job.geometries[g].Anonymous.Triangles.IndexBuffer = base + at;
                at += decoded_indices(triangles);
                C[C_DECODED].fetch_add(1, Ordering::Relaxed);
            }
        }
        let mut positions: Vec<([u32; 4], u64, u64, u32)> = Vec::new();
        for job in &mut jobs {
            for &(g, (source, bias), vertices, stride) in &job.positions {
                let groups = vertices.div_ceil(64).clamp(1, MOST_GROUPS);
                positions.push(([vertices, stride, bias as u32, groups * 64], source, base + at, groups));
                job.geometries[g].Anonymous.Triangles.VertexBuffer.StartAddress = base + at;
                at += (u64::from(vertices) * 12).next_multiple_of(256);
                C[C_POSITIONS].fetch_add(1, Ordering::Relaxed);
                C[C_POSITION_VERTICES].fetch_add(u64::from(vertices), Ordering::Relaxed);
            }
        }
        rec.run(move |l| {
            for (pass, dispatches) in [(&ready.decode, &decodes), (&ready.positions, &positions)] {
                if dispatches.is_empty() {
                    continue;
                }
                pass.bind(l);
                for (constants, source, to, groups) in dispatches {
                    // SAFETY: an open list, live buffers (the copies are held by the list, the
                    // decoded inputs' buffer by it with the call's other passes' outputs).
                    unsafe {
                        l.list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                        l.list.SetComputeRootShaderResourceView(1, *source);
                        l.list.SetComputeRootUnorderedAccessView(2, *to);
                        l.list.Dispatch(*groups, 1, 1);
                    }
                }
            }
        });
        passes = true;
        written.push(out);
    } else if decoded > 0 {
        // No buffer: the structures with packed indices or quantised positions get none.
        jobs.retain(|j| {
            if j.decodes.is_empty() && j.positions.is_empty() {
                return true;
            }
            map().as_mut().and_then(|m| gone(m, j.dest));
            false
        });
    }
    // Top levels: the instances with host addresses, and each instance's copy in the top
    // level's instance array.
    let mut tables: Vec<(usize, ID3D12Resource, Arc<Holds>, Arc<Vec<Arc<Range>>>)> = Vec::new();
    // `CAIPI_RT_MERGE_BARRIERS`: the pool's barrier before an instance pass is recorded once, before
    // the call's first, and again only before a pass whose array overlaps one written since
    // (`pool_since`): between the passes of one call nothing reads the pool, and the passes
    // write disjoint arrays.
    let merge = crate::perf_flags::rt_merge_barriers();
    let mut pool_since: Option<Vec<(u64, u64)>> = None;
    for (k, job) in jobs.iter_mut().enumerate() {
        // (an empty top level has its array too: a list recorded while it was empty binds it, and
        // may run after a build with instances)
        if job.top {
            job.array = instance_array(job);
        }
        let Some((source, bias)) = job.instances else { continue };
        let Some(array) = job.array.clone() else {
            // No room for its instance array: the top level gets no host structure.
            continue;
        };
        let Some(out) = buffer(u64::from(job.count) * 64, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing instances")
        else {
            continue;
        };
        let live = live();
        let (table, offsets, holds) = (&live.table, &live.offsets, live.holds.clone());
        let ranges = live.ranges.clone();
        let (table_gpu, offsets_gpu, table_buffer) = if let Some((buf, t_gpu, o_gpu)) = &live.gpu_table {
            (*t_gpu, *o_gpu, Some(buf.clone()))
        } else {
            // (upload memory written now, with the table as it is at the call)
            let bytes = (table.len() as u64 * 8).max(16);
            let Some((table_gpu, data)) = rec.upload(bytes) else { continue };
            // SAFETY: `bytes` of upload memory the list holds; the table fits.
            unsafe { std::ptr::copy_nonoverlapping(table.as_ptr().cast::<u8>(), data, table.len() * 8) };
            let bytes = (offsets.len() as u64 * 4).max(16);
            let Some((offsets_gpu, data)) = rec.upload(bytes) else { continue };
            // SAFETY: `bytes` of upload memory the list holds; the offsets fit.
            unsafe { std::ptr::copy_nonoverlapping(offsets.as_ptr().cast::<u8>(), data, offsets.len() * 4) };
            (table_gpu, offsets_gpu, None)
        };
        #[cfg(feature = "diagnostics")]
        count_instances(&job.described, table, offsets);
        let array_gpu = ready.copies.gpu + array.at;
        let groups = job.count.div_ceil(64).clamp(1, MOST_GROUPS);
        let constants = [job.count, (table.len() / 2) as u32, bias, groups * 64];
        // `CAIPI_RT_INSTANCE_CULL`: [`INSTANCES_CULL`] in its place, with the eye, the ratio, the
        // most triangles it reads a bottom level's bounds from and the pool's size after.
        let culling = job.eye.zip(ready.copies.instances_cull.as_ref()).map(|(eye, pass)| {
            let most = crate::perf_flags::rt_instance_cull_tris() as u32;
            let tail = [
                eye[0].to_bits(),
                eye[1].to_bits(),
                eye[2].to_bits(),
                crate::perf_flags::rt_instance_cull().to_bits(),
                most,
                ready.copies.len.min(u64::from(u32::MAX)) as u32,
                0,
                0,
            ];
            let mut all = [0u32; 12];
            all[..4].copy_from_slice(&constants);
            all[4..].copy_from_slice(&tail);
            (pass, all)
        });
        // The array may be written again in place: after any dispatch on this list that read it.
        let span = (array.at, array.at.saturating_add(array.len.max(1)));
        let pool_barrier = pool_barrier_needed(merge, &mut pool_since, span);
        let (pass_out, pass_array) = (out.clone(), array.clone());
        rec.run(move |l| {
            if let Some(buf) = &table_buffer {
                l.keep(buf);
            }
            match &culling {
                Some((pass, _)) => pass.bind(l),
                None => ready.copies.instances.bind(l),
            }
            l.hold(Box::new(pass_array));
            // SAFETY: an open list, live buffers.
            unsafe {
                match &culling {
                    Some((_, all)) => {
                        l.list.SetComputeRoot32BitConstants(0, 12, all.as_ptr().cast(), 0);
                        // (u3: the pool, read only, as the replacements read it)
                        l.list.SetComputeRootUnorderedAccessView(7, ready.copies.gpu);
                    }
                    None => l.list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0),
                }
                l.list.SetComputeRootShaderResourceView(1, source - u64::from(bias));
                l.list.SetComputeRootShaderResourceView(2, table_gpu);
                l.list.SetComputeRootShaderResourceView(3, offsets_gpu);
                l.list.SetComputeRootUnorderedAccessView(4, pass_out.GetGPUVirtualAddress());
                l.list.SetComputeRootUnorderedAccessView(
                    5,
                    ready.counts_gpu + u64::from(caipi_shader::emit::sites::RT_COUNTS) * 4,
                );
                l.list.SetComputeRootUnorderedAccessView(6, array_gpu);
                if pool_barrier {
                    l.list.ResourceBarrier(&[uav_barrier_for(&ready.copies._pool)]);
                }
                l.list.Dispatch(groups, 1, 1);
            }
            l.keep(&ready.counts);
        });
        POS[X_ARRAYS].fetch_add(1, Ordering::Relaxed);
        passes = true;
        tables.push((k, out.clone(), holds, ranges));
        written.push(out);
    }
    // `CAIPI_RT_TLAS_EVERY`: a kept top level updated in place reads the host instances its build
    // took and holds what that build held ([`tlas_plan`]); no pass of ours wrote them here, and
    // its instance array is the one that build wrote (the same range at its name).
    for (k, job) in jobs.iter().enumerate() {
        if let Some(kept) = &job.kept {
            tables.push((k, kept.buffer.clone(), kept.holds.clone(), kept.ranges.clone()));
        }
    }
    // The passes' barriers, with `CAIPI_RT_MERGE_BARRIERS` not yet recorded: put at the head of
    // the builds' (`before`), the same barriers in the same order in one call, since nothing is
    // recorded on the list between the two (the loop below only maps the structures); recorded
    // alone where the call ends before its builds.
    // (`pending`: the buffers whose barriers wait, made where they are recorded, [`passes_barriers`])
    let mut pending: Vec<ID3D12Resource> = Vec::new();
    if !written.is_empty() {
        if merge {
            pending = written.clone();
        }
        rec.run(move |l| {
            if !merge {
                // SAFETY: an open list, live buffers in unordered access.
                unsafe { l.list.ResourceBarrier(&passes_barriers(ready, &written)) };
            }
            for w in &written {
                l.keep(w);
            }
        });
    }
    let flush = |rec: &mut Rec, pending: Vec<ID3D12Resource>| {
        if !pending.is_empty() {
            rec.run(move |l| {
                // SAFETY: an open list, live buffers (kept above) in unordered access.
                unsafe { l.list.ResourceBarrier(&passes_barriers(ready, &pending)) };
            });
        }
    };
    // The builds.
    let mut descs = Vec::new();
    // Each build's scratch: the title's (a host address) or a range of the layer's buffer (an
    // offset in it, for a rehydrate).
    // Each built structure's scratch position (Ok(title_gpu) or Err(layer_offset)),
    // scratch byte size, and destination byte size, paired with `descs`.
    let mut scratch_at: Vec<(Result<u64, u64>, u64, u64)> = Vec::new();
    let mut scratch_len = 0u64;
    let rt_parallel = crate::perf_flags::rt_parallel();
    let mut seen_title_scratch: Vec<(u64, u64)> = Vec::new();
    let mut seen_dests: Vec<(u64, u64)> = Vec::new();
    // The bottom levels' copies to write (job, range).
    let mut writes: Vec<(usize, Arc<Range>)> = Vec::new();
    // A qword of the call's post-build buffer for each structure built with ALLOW_COMPACTION
    // (one taken by a structure skipped below stays unused).
    let post = {
        let compactable = jobs.iter().filter(|j| j.flags & ALLOW_COMPACTION != 0).count() as u64;
        (compactable > 0).then(|| post_build(compactable)).flatten()
    };
    let mut slots = 0u32;
    // The top levels built (dest, buffer, address, span, holds): the heap slots that show them
    // ([`shown_built`]), once the builds are recorded.
    #[allow(clippy::type_complexity)]
    let mut tops: Vec<(u64, ID3D12Resource, u64, Option<Arc<Span>>, Option<Arc<Holds>>)> = Vec::new();
    // What the call's builds are, for the name of its card zone.
    let (mut batch_has_top, mut batch_has_update, mut batch_has_full_blas) = (false, false, false);
    // The top levels put in the map (their jobs), kept again after the loop (`CAIPI_RT_TLAS_EVERY`).
    let mut tops_put: Vec<usize> = Vec::new();
    {
        for (k, job) in jobs.iter_mut().enumerate() {
            let instances = tables.iter().find(|t| t.0 == k);
            if job.top && job.count > 0 && job.array.is_none() {
                // No room for its instance array (counted).
                map().as_mut().and_then(|m| gone(m, job.dest));
                continue;
            }
            if job.top && job.count > 0 && instances.is_none() {
                Refusal::NoCopy.count();
                map().as_mut().and_then(|m| gone(m, job.dest));
                continue;
            }
            // The structure mapped there now (its level, whether it takes updates, its size,
            // buffer and address, its range of a slab, and the flags + geometry signature it was
            // built with): the map is not locked over the host's calls below.
            let mapped = map_read().as_ref().and_then(|m| m.get(&job.dest)).map(|s| {
                (
                    s.top,
                    s.updatable,
                    s.size,
                    s.resource.clone(),
                    s.gpu,
                    s.lease.clone(),
                    s.build_flags,
                    s.geom_sig,
                    s.built_frame,
                )
            });
            let mut flags = job.flags;
            let geom_sig = geom_signature(job.top, job.count, &job.geometries);
            let cur_frame = crate::frame::current();
            // `CAIPI_RT_REUSE=1`: promote same-shape full BLAS rebuilds to in-place
            // refits, forcing a real full rebuild every 240 frames.
            if !rehydrate
                && !job.top
                && (flags & 0x20 == 0)
                && job.posts.is_empty()
                && crate::perf_flags::rt_reuse()
                && mapped.as_ref().is_some_and(|s| {
                    update_compatible((s.0, s.1, s.6, s.7), false, flags, geom_sig)
                        && cur_frame.saturating_sub(s.8) < 240
                })
            {
                flags |= 0x20;
            }
            let update = flags & 0x20 != 0;
            if update
                && !mapped
                    .as_ref()
                    .is_some_and(|s| update_compatible((s.0, s.1, s.6, s.7), job.top, flags, geom_sig))
            {
                C[C_UPDATE_WITHOUT].fetch_add(1, Ordering::Relaxed);
                if job.fast_sized && crate::perf_flags::rt_sig_fix() {
                    // Sized for the update only ([`built`]'s shortcut): a full build would
                    // write past the title's range. Refused, as `placed` refuses one.
                    map().as_mut().and_then(|m| gone(m, job.dest));
                    continue;
                }
                flags &= !0x20;
            }
            // SAFETY: a live buffer.
            let instance_descs = instances.map_or(0, |t| unsafe { t.1.GetGPUVirtualAddress() });
            let inputs = host_inputs(job.top, flags, job.count, &job.geometries, instance_descs);
            let info = job.info;
            let updating = flags & 0x20 != 0;
            let compactable = flags & ALLOW_COMPACTION != 0;
            // (buffer, address, the structure's range of a slab) it is built into. One the
            // title allocated: at its destination, in its block ([`placed`]), the console's
            // structure the same bytes; an update is in place there. A rehydrate's (a prebuilt
            // structure, [`Lease`]): into the mapped one's range where that is one and large
            // enough (the console's rehydrate is in place too, at the same address), else into
            // a new range, and the mapped one's goes back when the new one replaces it.
            let placed = match &job.block {
                Some(block) => Some((block.clone(), job.dest, None)),
                None => match mapped.filter(|s| s.0 == job.top && s.2 >= info.ResultDataMaxSizeInBytes && s.5.is_some()) {
                    Some(s) => {
                        C[C_IN_PLACE].fetch_add(1, Ordering::Relaxed);
                        Some((s.3, s.4, s.5))
                    }
                    None => Lease::take(info.ResultDataMaxSizeInBytes)
                        .map(|l| (l.resource.clone(), l.gpu, Some(Arc::new(l)))),
                },
            };
            let mut m = map();
            let m = m.get_or_insert_with(BTreeMap::new);
            let Some((resource, gpu, lease)) = placed else {
                gone(m, job.dest);
                continue;
            };
            // The bytes a build writes must fit the range the title gave its destination, with or
            // without a span, and in a reserved block the span taken at the call as well
            // ([`build_writes`], [`build_room`]). An update the structure there no longer takes
            // is a full build here and may be larger than the range of a compacted structure: it
            // is refused as a structure larger than its range.
            // With whole structure memory (`CAIPI_RT_WHOLE`) there is no span, and such a full
            // build wrote into the structures after it, which the next top-level build read as
            // garbage (Xid 13/109). `CAIPI_RT_BUILD_BOUND=0`: the span alone, as before.
            {
                let writes = build_writes(updating, m.get(&job.dest).map(|s| s.size), info.ResultDataMaxSizeInBytes);
                let room = build_room(
                    job.span.as_ref().map(|s| s.1),
                    job.block.as_ref().filter(|_| crate::perf_flags::rt_build_bound()).map(|_| job.range),
                );
                if writes > room {
                    C[C_LARGER].fetch_add(1, Ordering::Relaxed);
                    if job.span.is_none() {
                        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                        if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
                            tracing::warn!(
                                at = format_args!("{:#x}", job.dest),
                                writes,
                                room,
                                update_asked = job.flags & 0x20 != 0,
                                updating,
                                "host ray tracing: a build larger than the range the title gave the structure; refused \
                                 (an update made a full build; CAIPI_RT_BUILD_BOUND; the first 16 are said)"
                            );
                        }
                    }
                    gone(m, job.dest);
                    continue;
                }
            }
            let need = if updating { info.UpdateScratchDataSizeInBytes } else { info.ScratchDataSizeInBytes };
            // (a range of a slab keeps its size; an update keeps the structure's)
            let size = match &lease {
                Some(l) => l.len,
                None if updating => m.get(&job.dest).map_or(info.ResultDataMaxSizeInBytes, |s| s.size),
                None => info.ResultDataMaxSizeInBytes,
            };
            let dest_range = (gpu, gpu.saturating_add(size.max(1)));
            let scratch_pos = match job.scratch {
                // (an update the layer makes a full build needs the full build's scratch, more
                // than the title gave it)
                Some((_, range)) if need > range => {
                    C[C_SCRATCH_SHORT].fetch_add(1, Ordering::Relaxed);
                    gone(m, job.dest);
                    continue;
                }
                Some((at, _)) => {
                    let s_range = (at, at.saturating_add(need.max(1)));
                    if rt_parallel
                        && !job.top
                        && seen_title_scratch.iter().any(|&r| ranges_overlap(s_range, r))
                        && !seen_dests.iter().any(|&r| ranges_overlap(dest_range, r))
                    {
                        let offset = scratch_len;
                        scratch_len += need.max(1).next_multiple_of(256);
                        Err(offset)
                    } else {
                        if rt_parallel {
                            seen_title_scratch.push(s_range);
                        }
                        Ok(at)
                    }
                }
                None => {
                    let offset = scratch_len;
                    scratch_len += need.max(1).next_multiple_of(256);
                    Err(offset)
                }
            };
            if rt_parallel {
                seen_dests.push(dest_range);
            }
            scratch_at.push((scratch_pos, need.max(1), size.max(1)));
            let span = job.span.as_ref().map(|s| s.0.clone());
            let holds = instances.map(|t| t.2.clone());
            let ranges = instances.map(|t| t.3.clone());
            {
                let (resource, span, lease, holds, ranges) =
                    (resource.clone(), span.clone(), lease.clone(), holds.clone(), ranges.clone());
                // (a kept top level's update reads the host instances of its build: `CAIPI_RT_TLAS_EVERY`)
                let kept_buffer = job.kept.as_ref().map(|k| k.buffer.clone());
                rec.run(move |l| {
                    if let Some(b) = &kept_buffer {
                        l.keep(b);
                    }
                    l.keep(&resource);
                    keep_span(l, &span);
                    // (a prebuilt structure's range: not handed out again before this list has
                    // run, should its memory be taken back first)
                    if let Some(lease) = lease {
                        l.hold(Box::new(lease));
                    }
                    if let Some(h) = &holds {
                        keep_holds(l, h);
                    }
                    if let Some(r) = ranges {
                        l.hold(Box::new(r));
                    }
                });
            }
            // A bottom level's copy: in its own range again where its structure is built in
            // place (an update always is) and the range is large enough, else in a new one. A
            // top level built before keeps the range it was built with, so a structure built
            // in place whose copy moved is read through its old copy until the next top-level
            // build: positions of before, bounded by that copy's own counts.
            let range = if job.top {
                job.array.clone()
            } else {
                let (len, triangles) = copy_len(&job.geometries);
                let own = m
                    .get(&job.dest)
                    .filter(|s| s.gpu == gpu)
                    .and_then(|s| s.range.clone())
                    .filter(|r| r.len >= len);
                let reused_own = own.is_some();
                let range = if triangles == 0 {
                    None
                } else if let Some(own) = own {
                    POS[X_IN_PLACE].fetch_add(1, Ordering::Relaxed);
                    Some(own)
                } else {
                    allocate(len, triangles, false)
                };
                if let Some(r) = &range
                    && !(updating && reused_own && crate::perf_flags::rt_skip_refit_pos())
                {
                    writes.push((k, r.clone()));
                }
                range
            };
            // Its compacted size's qword.
            let slot = post.as_ref().filter(|_| compactable).map(|p| {
                slots += 1;
                (p.clone(), slots - 1)
            });
            let at = slot.as_ref().map(|s| s.1);
            if job.top {
                tops.push((job.dest, resource.clone(), gpu, span.clone(), holds.clone()));
            }
            // (an update keeps the full build's qword of the structure it updates, and its own
            // is its newest update's, [`Structure::compacted_size`])
            if updating && m.get(&job.dest).is_some_and(Structure::resized) {
                C[C_UPDATE_RESIZED].fetch_add(1, Ordering::Relaxed);
            }
            let (compacted, updated) =
                if updating { (m.get(&job.dest).and_then(|s| s.compacted.clone()), slot) } else { (slot, None) };
            let prev_built_frame = if updating {
                m.get(&job.dest).map_or(cur_frame, |s| s.built_frame)
            } else {
                cur_frame
            };
            // What a top level's build reads, for the next at its name ([`top_repeat`]).
            let key = match (&holds, &range, rec.now) {
                (Some(h), Some(a), Some(l)) if keyed && !updating => {
                    top_key(job, l.refresh_key(), l.steps_len(), h, a, bottoms, &resource, gpu)
                }
                _ => None,
            };
            if !job.top && !updating {
                kept_rewritten(job.dest);
            }
            if job.top {
                tops_put.push(k);
            }
            put(
                m,
                job.dest,
                Structure {
                    resource,
                    gpu,
                    size,
                    lease,
                    span,
                    top: job.top,
                    updatable: flags & 0x1 != 0,
                    build_flags: flags & !0x20,
                    geom_sig,
                    update_scratch: info.UpdateScratchDataSizeInBytes,
                    built_frame: prev_built_frame,
                    holds,
                    range,
                    ranges,
                    compactable,
                    compacted,
                    updated,
                    rehydrated: job.fingerprint,
                    top_key: key,
                },
            );
            descs.push((
                D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: gpu,
                    Inputs: inputs,
                    SourceAccelerationStructureData: if updating { gpu } else { 0 },
                    ScratchAccelerationStructureData: 0,
                },
                k,
                at,
            ));
            let counter = match (rehydrate, job.top, updating) {
                (true, ..) => {
                    SEEN_FLAGS[2].fetch_or(u64::from(flags), Ordering::Relaxed);
                    C_REHYDRATES
                }
                (_, true, _) => {
                    batch_has_top = true;
                    SEEN_FLAGS[0].fetch_or(u64::from(flags), Ordering::Relaxed);
                    C_TOPS
                }
                (_, _, true) => {
                    batch_has_update = true;
                    SEEN_FLAGS[1].fetch_or(u64::from(flags), Ordering::Relaxed);
                    C_UPDATES
                }
                _ => {
                    batch_has_full_blas = true;
                    SEEN_FLAGS[1].fetch_or(u64::from(flags), Ordering::Relaxed);
                    C_BUILDS
                }
            };
            C[counter].fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            if job.top {
                let described = Arc::new(std::mem::take(&mut job.described));
                with(&TOPS, |m| {
                    let builds = m.entry(job.dest).or_default();
                    builds.push_front(described);
                    builds.truncate(KEPT_BUILDS);
                });
            } else {
                let how = match (rehydrate, updating, job.flags & 0x20 != 0) {
                    (true, ..) => "rehydrated",
                    (_, true, _) => "updated",
                    (_, false, true) => "built (an update without a structure)",
                    _ => "built",
                };
                let geometries = job
                    .geometries
                    .iter()
                    .enumerate()
                    .map(|(g, d)| {
                        // SAFETY: triangle descriptions (`geometry` makes only those).
                        let t = unsafe { d.Anonymous.Triangles };
                        Geometry {
                            vertex_format: t.VertexFormat.0 as u32,
                            stride: t.VertexBuffer.StrideInBytes,
                            vertices: t.VertexCount,
                            index_format: t.IndexFormat.0 as u32,
                            indices: t.IndexCount,
                            transform: t.Transform3x4 != 0,
                            packed: job.decodes.iter().any(|x| x.0 == g),
                            quantised: job.positions.iter().any(|x| x.0 == g),
                            opaque: d.Flags.0 & 1 != 0,
                            source: job.sources[g],
                        }
                    })
                    .collect();
                with(&MADE, |m| m.insert(job.dest, Made { how: how.to_owned(), geometries }));
            }
        }
    }
    // `CAIPI_RT_TLAS_EVERY`: the top levels put in the map kept again, an updated one as it was
    // kept, one built in full with the instances read at the call and the host instances its pass
    // wrote; dirty where a name of theirs was rewritten or ended while they were not in [`KEPT`].
    // (`bottoms`: [`BOTTOM_WRITES`] when the call was planned, its own writes counted.)
    if every > 1 {
        for &k in &tops_put {
            let job = &jobs[k];
            let array = job.array.as_ref().map_or(0, |a| Arc::as_ptr(a) as usize);
            let again = if job.kept.is_some() {
                kept_now.iter().position(|(d, _)| *d == job.dest).map(|i| kept_now.swap_remove(i).1).map(|mut s| {
                    s.key.writes = bottoms;
                    s.array = array;
                    s
                })
            } else {
                let fresh = kept_fresh.iter().position(|(d, _)| *d == job.dest).map(|i| kept_fresh.swap_remove(i).1);
                let pass = tables.iter().find(|t| t.0 == k);
                fresh.zip(pass).map(|(mut key, t)| {
                    key.writes = bottoms;
                    Kept { key, instances: KeptInstances { buffer: t.1.clone(), holds: t.2.clone(), ranges: t.3.clone() }, array }
                })
            };
            if let Some(mut s) = again {
                if rewritten_since(seq, &s.key.names) {
                    s.key.dirty = true;
                }
                kept().insert(job.dest, s);
            }
        }
    }
    if descs.is_empty() {
        flush(rec, pending);
        return Planned { passes, built: Vec::new() };
    }
    // The layer's scratch, for a rehydrate call's builds.
    SCRATCH_MOST.fetch_max(scratch_len, Ordering::Relaxed);
    let scratch = if scratch_len == 0 {
        None
    } else {
        let Some(scratch) = buffer(scratch_len, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing scratch") else {
            // The structures stay mapped but unbuilt this time: they are taken out.
            let mut m = map();
            for (_, k, _) in &descs {
                m.as_mut().and_then(|m| gone(m, jobs[*k].dest));
            }
            flush(rec, pending);
            return Planned { passes, built: Vec::new() };
        };
        Some(scratch)
    };
    // SAFETY: a live buffer.
    let base = scratch.as_ref().map_or(0, |s| unsafe { s.GetGPUVirtualAddress() });
    if !writes.is_empty() {
        passes = true;
    }
    // At the call, in the call's order: the heap slots that show the top levels built
    // ([`shown_built`]; what they show once the list has run, `shows`) and the compacted sizes'
    // answers ([`sizes_given`]).
    let shows: Vec<(u64, Shown)> = tops
        .iter()
        .filter_map(|(dest, resource, gpu, span, holds)| {
            shown_built_now(*dest, resource, *gpu, span, holds).map(|shown| (*dest, shown))
        })
        .collect();
    let gives = sizes_given(post.as_ref(), &jobs, &descs);
    let built: Vec<u64> = descs.iter().map(|(_, k, _)| jobs[*k].dest).collect();
    let unbuilt = built.clone();
    let kinds = Kinds { rehydrate, top: batch_has_top, update: batch_has_update, full: batch_has_full_blas };
    let scratch_at = scratch_at
        .into_iter()
        .map(|(at, need, size)| (at.unwrap_or_else(|offset| base + offset), need, size))
        .collect();
    rec.build(Builds {
        ready,
        jobs,
        descs,
        scratch_at,
        scratch: scratch.into_iter().collect(),
        writes,
        pending,
        post,
        shows,
        gives,
        merge,
        built: unbuilt,
        kinds,
    });
    Planned { passes, built }
}

/// What the builds of a recording are, for the name of their card zone (`CAIPI_CARD_TIMES`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Kinds {
    rehydrate: bool,
    top: bool,
    update: bool,
    full: bool,
}

impl Kinds {
    fn and(self, o: Kinds) -> Kinds {
        Kinds {
            rehydrate: self.rehydrate || o.rehydrate,
            top: self.top || o.top,
            update: self.update || o.update,
            full: self.full || o.full,
        }
    }

    fn zone(self) -> &'static str {
        match self {
            Kinds { rehydrate: true, .. } => "layer: rt builds (rehydrate)",
            Kinds { top: true, update: false, full: false, .. } => "layer: rt builds (TLAS)",
            Kinds { update: true, top: false, full: false, .. } => "layer: rt builds (BLAS update)",
            Kinds { full: true, top: false, update: false, .. } => "layer: rt builds (BLAS build)",
            _ => "layer: rt builds (mixed)",
        }
    }
}

/// The builds of a call, planned ([`record_jobs`]), and what goes with them on the list
/// ([`record_builds`]).
struct Builds {
    ready: &'static Ready,
    /// (held until the builds are recorded: `descs` points at their geometries)
    jobs: Vec<Job>,
    /// Each build's description, its job, and its qword of `post`.
    descs: Vec<(D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC, usize, Option<u32>)>,
    /// Each build's scratch (its address and bytes), and the bytes of its structure.
    scratch_at: Vec<(u64, u64, u64)>,
    /// The layer's buffers among the scratch.
    scratch: Vec<ID3D12Resource>,
    /// The copies of positions to write (job, range).
    writes: Vec<(usize, Arc<Range>)>,
    /// `CAIPI_RT_MERGE_BARRIERS`: the buffers whose passes' barriers wait for the builds'.
    pending: Vec<ID3D12Resource>,
    post: Option<Arc<PostBuild>>,
    /// The top levels built, as the view heap shows them once the list has run.
    shows: Vec<(u64, Shown)>,
    gives: Vec<Give>,
    merge: bool,
    /// The names of the structures built.
    built: Vec<u64>,
    kinds: Kinds,
}

impl Builds {
    /// Each build's scratch and structure, as the card's bytes.
    fn spans(&self) -> impl Iterator<Item = (join::Bytes, join::Bytes)> + '_ {
        self.descs.iter().zip(&self.scratch_at).map(|((desc, ..), &(at, need, size))| {
            let to = desc.DestAccelerationStructureData;
            ((at, at.saturating_add(need)), (to, to.saturating_add(size)))
        })
    }

    /// Adds what the builds write to `uses` (an update's source is its destination), and their
    /// inputs, which are the title's buffers ([`Later::reads`]) but where the call decoded them
    /// or placed them in memory of its own.
    fn uses(&self, uses: &mut join::Uses) {
        for (scratch, structure) in self.spans() {
            uses.scratch.push(scratch);
            uses.writes.push(structure);
        }
        for (desc, k, _) in &self.descs {
            let (source, to) = (desc.SourceAccelerationStructureData, desc.DestAccelerationStructureData);
            if source != 0 && source != to {
                uses.reads.push((source, source.saturating_add(1)));
            }
            self.jobs[*k].geometries.iter().for_each(|d| uses.reads.extend(inputs_of(d)));
        }
        for (_, range) in &self.writes {
            let at = self.ready.copies.gpu + range.at;
            uses.writes.push((at, at.saturating_add(range.len)));
        }
        for give in &self.gives {
            if let Give::Copied { copy, dest, .. } = give {
                let at = copy.gpu(*dest);
                uses.writes.push((at, at.saturating_add(8)));
            }
        }
    }

    /// Gives the builds at `which` scratch in a buffer of the layer's.
    fn own_scratch(&mut self, which: &[usize]) -> bool {
        let bytes = |k: &usize| self.scratch_at[*k].1.next_multiple_of(256);
        let Some(buffer) = buffer(which.iter().map(bytes).sum(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing scratch")
        else {
            return false;
        };
        // SAFETY: a live buffer.
        let mut at = unsafe { buffer.GetGPUVirtualAddress() };
        for &k in which {
            self.scratch_at[k].0 = at;
            at += self.scratch_at[k].1.next_multiple_of(256);
        }
        self.scratch.push(buffer);
        true
    }
}

/// The buffers a triangle geometry's build reads: its indices, vertices and transform.
fn inputs_of(d: &D3D12_RAYTRACING_GEOMETRY_DESC) -> impl Iterator<Item = join::Bytes> + use<> {
    // SAFETY: triangle descriptions (`geometry` makes only those).
    let t = unsafe { d.Anonymous.Triangles };
    let index = match t.IndexFormat {
        DXGI_FORMAT_R16_UINT => 2,
        DXGI_FORMAT_R32_UINT => 4,
        _ => 0,
    };
    let vertices = match u64::from(t.VertexCount) {
        0 => 0,
        n => (n - 1) * t.VertexBuffer.StrideInBytes + vertex_bytes(t.VertexFormat.0 as u32),
    };
    [
        (t.IndexBuffer, u64::from(t.IndexCount) * index),
        (t.VertexBuffer.StartAddress, vertices),
        (t.Transform3x4, 48),
    ]
    .into_iter()
    .filter(|&(at, len)| at != 0 && len != 0)
    .map(|(at, len)| (at, at.saturating_add(len)))
}

/// Barriers between two builds of one recording ([`join::Step::Between`]): before a build of a call
/// that has top levels, of one that has none.
static BETWEEN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Records the builds of `calls` on `l`, in the order of [`join::order`]: of one call, as it
/// came, or of several that share their barriers ([`join`]).
fn record_builds(l: &HostList, mut calls: Vec<Builds>) {
    let Ok(l4) = l.list.cast::<ID3D12GraphicsCommandList4>() else {
        // (a call recorded at the call had its list cast first: one recorded later only)
        calls.iter().for_each(|c| unrecorded(&c.built));
        return;
    };
    let order = join::order(&calls.iter().map(|c| (!c.writes.is_empty(), c.spans().collect())).collect::<Vec<_>>());
    let mut waited = false;
    for step in order {
        match step {
            join::Step::Before => {
                // One barrier for the builds and the copies of the positions: both read what
                // shaders wrote earlier on this list (skinned vertices), and a copy written
                // again in place may have been read by a dispatch before it.
                // (with `CAIPI_RT_MERGE_BARRIERS`, after the passes' barriers: `pending`)
                let mut before = Vec::new();
                for c in calls.iter().filter(|c| !c.pending.is_empty()) {
                    before.extend(passes_barriers(c.ready, &c.pending));
                }
                before.push(uav_barrier());
                before.extend(calls.iter().filter_map(|c| c.post.as_ref()).map(|p| {
                    transition(&p.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)
                }));
                // SAFETY: an open list; the post-build buffers are new, in the common state.
                unsafe { l4.ResourceBarrier(&before) };
                l.used_pipeline("[layer: host ray-tracing builds]");
            }
            // The copies of the positions, from what the builds read.
            join::Step::Copies(c) => write_copies(&calls[c].ready.copies, l, &calls[c].jobs, &calls[c].writes),
            join::Step::Builds => {
                crate::cardzones::own(l, calls.iter().map(|c| c.kinds).fold(Kinds::default(), Kinds::and).zone());
            }
            // When the title supplies overlapping scratch ranges (or two builds in one batch
            // target overlapping destinations), a UAV barrier, so back-to-back AS builds do not
            // race on shared scratch or BVH memory. Disjoint builds emit zero extra barriers.
            join::Step::Between => {
                waited = true;
                // SAFETY: an open list.
                unsafe { l4.ResourceBarrier(&[uav_barrier()]) }
            }
            join::Step::Build(c, k) => {
                let c = &mut calls[c];
                BETWEEN[usize::from(!c.kinds.top)].fetch_add(u64::from(std::mem::take(&mut waited)), Ordering::Relaxed);
                // (the post-build buffer's GPU address: a live buffer)
                // SAFETY: a live buffer.
                let post = c.post.as_ref().map_or(0, |p| unsafe { p.resource.GetGPUVirtualAddress() });
                let (desc, _, slot) = &mut c.descs[k];
                desc.ScratchAccelerationStructureData = c.scratch_at[k].0;
                let info = slot.map(|s| D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                    DestBuffer: post + 8 * u64::from(s),
                    InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
                });
                // SAFETY: an open list; the structures, scratch and inputs live while the list
                // holds them; the geometry descriptions live through the call.
                unsafe { l4.BuildRaytracingAccelerationStructure(desc, info.as_ref().map(std::slice::from_ref)) };
            }
            join::Step::After => {
                // With `CAIPI_RT_MERGE_BARRIERS` a post-build buffer's move to a copy's source,
                // which [`give_sizes`] records first, is in the same call: nothing is recorded
                // between the two (`shown_built` only defers host work).
                let mut after = vec![uav_barrier()];
                after.extend(calls.iter().filter(|c| c.merge).filter_map(|c| c.post.as_ref()).map(|p| {
                    transition(&p.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)
                }));
                // SAFETY: an open list.
                unsafe { l4.ResourceBarrier(&after) };
            }
            join::Step::Sizes(c) => {
                let c = &mut calls[c];
                for (dest, shown) in c.shows.drain(..) {
                    show_when_run(l, dest, shown);
                }
                give_sizes(l, c.post.as_ref(), &c.gives, c.merge);
                c.scratch.iter().for_each(|scratch| l.keep(scratch));
            }
        }
    }
}

/// The barriers after a call's passes ([`record_jobs`]): the counts' and the pool's unordered
/// access, and each buffer the passes wrote (`written`) moved to a shader resource.
fn passes_barriers(ready: &Ready, written: &[ID3D12Resource]) -> Vec<D3D12_RESOURCE_BARRIER> {
    let mut barriers = Vec::with_capacity(written.len() + 2);
    barriers.push(uav_barrier_for(&ready.counts));
    barriers.push(uav_barrier_for(&ready.copies._pool));
    barriers.extend(written.iter().map(|w| {
        transition(w, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)
    }));
    barriers
}

/// D3D12's (and the title's build descriptions') `ALLOW_COMPACTION` build flag.
const ALLOW_COMPACTION: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;

/// A [`PostBuild`] of `qwords` qwords, zeroed; `None` (counted: no buffer) when it cannot be
/// made, and then the call's structures have no compacted size.
fn post_build(qwords: u64) -> Option<Arc<PostBuild>> {
    let (resource, data) = host()?.shared_scratch(crate::hostmem::Pool::RayTracing, qwords * 8).or_else(|| {
        C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
        None
    })?;
    crate::host::name(&resource, || "host ray tracing: compacted sizes".into());
    // SAFETY: the mapping of a buffer of that many bytes.
    unsafe { std::ptr::write_bytes(data, 0, qwords as usize * 8) };
    Some(Arc::new(PostBuild { resource, data }))
}

/// After the builds of [`record_jobs`] on `l` (their post-build information
/// written into `post`, in unordered access), each title ask for a compacted size of a
/// structure built here is answered: the qword copied from `post` into the host copy of the
/// title's destination, declared written, so that the layer puts it back into title memory
/// after the submission, where the title reads it (`gbuf_readback_size_qword_then_alloc_q`,
/// two BVH frames later). As a title copy into that memory is (`list.rs` `copy_owned`): a
/// buffer object there leaves its class first; a destination whose copy is the GPU's own
/// memory, or that has no copy, is not answered (counted). Where each answer goes was decided
/// at the call ([`sizes_given`], `gives`); here it is recorded.
fn give_sizes(l: &HostList, post: Option<&Arc<PostBuild>>, gives: &[Give], moved: bool) {
    let _site = crate::audit::Scope::new(crate::audit::Site::Rt);
    if let Some(post) = post {
        // (`moved`: recorded with `record_jobs`'s last barrier already)
        if !moved {
            // SAFETY: an open list; the preceding AS builds were already flushed
            // by `l4.ResourceBarrier(&[uav_barrier()])` in `record_jobs`, so only
            // the `post.resource` transition to COPY_SOURCE is needed here.
            unsafe {
                l.list.ResourceBarrier(&[transition(
                    &post.resource,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
            }
        }
        l.keep(&post.resource);
    }
    let mut copied_any = false;
    for give in gives {
        match give {
            Give::Mapped { dest, from } => l.defer_write(*dest as *mut u8, crate::queue::Written::Mapped(*from), 8),
            Give::Copied { copy, dest, slot } => {
                let Some(post) = post else { continue };
                let dest = *dest;
                copy.refresh(l, dest, 8, Ask::sized(Who::RtRange, 8));
                copy.gpu_writes(l, dest, 8);
                // SAFETY: an open list; both buffers live while the list holds them (the copy
                // is kept by its refresh).
                unsafe {
                    l.list.CopyBufferRegion(&copy.buffer, copy.offset(dest), &post.resource, 8 * u64::from(*slot), 8)
                };
                copied_any = true;
            }
        }
    }
    // `record_jobs` already emitted a UAV barrier right after the builds; only
    // emit a second one when a `CopyBufferRegion` wrote into a host copy.
    if copied_any {
        // SAFETY: an open list.
        unsafe { l.list.ResourceBarrier(&[uav_barrier()]) };
    }
}

/// How [`give_sizes`] answers a title ask for a compacted size ([`sizes_given`]).
enum Give {
    /// Into title memory the GPU owns at `dest`, from the post-build buffer's mapping at
    /// `from`, once the list has run.
    Mapped { dest: u64, from: usize },
    /// Into `copy`, the host copy of the title's `dest`, from the post-build buffer's qword
    /// `slot`, on the list.
    Copied { copy: Arc<crate::shadow::Shadow>, dest: u64, slot: u32 },
}

/// [`give_sizes`]' part at the call, in the call's order: for each ask of the structures built
/// (`descs`, in `jobs`), where its answer goes, decided as the title's memory is now (and the
/// slot of the title's staging buffer remembers the answer, [`size_copied`]); counted.
fn sizes_given(
    post: Option<&Arc<PostBuild>>,
    jobs: &[Job],
    descs: &[(D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC, usize, Option<u32>)],
) -> Vec<Give> {
    let mut gives = Vec::new();
    for (_, k, slot) in descs {
        let job = &jobs[*k];
        if job.posts.is_empty() {
            continue;
        }
        let (Some(post), Some(slot)) = (post, slot) else {
            // Built without ALLOW_COMPACTION, or the call's post-build buffer could not be
            // made.
            let why = if job.flags & ALLOW_COMPACTION == 0 { C_POST_UNFLAGGED } else { C_POST_NO_BUFFER };
            C[why].fetch_add(job.posts.len() as u64, Ordering::Relaxed);
            continue;
        };
        for &dest in &job.posts {
            // At a piece's address (`crate::pieces`): not memory; refused.
            if crate::pieces::holds(dest, 8) {
                crate::pieces::refused(crate::pieces::Refused::PostBuild, dest, 8);
                continue;
            }
            crate::bufobj::destination(dest as usize, 8);
            // The destination is a slot of the title's staging buffer, memory the GPU owns
            // (the write-combined heap): the size is stored there when the list has run, and
            // the slot remembers its answer for the title's own copy of it into the entry's
            // readback buffer ([`size_copied`]), which is what its CPU reads.
            if crate::regions::owned(dest as usize, 8) {
                let from = post.data as usize + 8 * *slot as usize;
                gives.push(Give::Mapped { dest, from });
                SLOTS.lock().unwrap_or_else(|e| e.into_inner()).insert(dest, (post.clone(), from));
                continue;
            }
            let Some(copy) = crate::shadow::find(dest, 8).filter(|c| c.left(dest) >= 8 && !c.owned() && !c.uploaded())
            else {
                C[C_POST_NO_COPY].fetch_add(1, Ordering::Relaxed);
                continue;
            };
            gives.push(Give::Copied { copy, dest, slot: *slot });
            C[C_POST_GIVEN].fetch_add(1, Ordering::Relaxed);
        }
    }
    gives
}

/// Thread groups a pass of ours dispatches at most in x; its threads step by the threads
/// dispatched (D3D12's limit is 65535).
const MOST_GROUPS: u32 = 65535;

/// The instance counts the title asked top-level sizes for ([`prebuild`]): the host's size to
/// the largest count answered with it. The title sizes a top level's memory once, by a
/// prebuild of its capacity (`xmem_bvh_tlas_prebuild`), and builds any count up to that there.
static TOP_ASKS: Mutex<BTreeMap<u64, u32>> = Mutex::new(BTreeMap::new());

fn top_asks() -> std::sync::MutexGuard<'static, BTreeMap<u64, u32>> {
    TOP_ASKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The top levels' instance arrays by the structure's name, from its first build until the
/// title gives the memory at that name back ([`arrays_end`]). Taken with no other lock of this
/// module held but the pool's inside it.
static ARRAYS: Mutex<BTreeMap<u64, Arc<Range>>> = Mutex::new(BTreeMap::new());

fn arrays() -> std::sync::MutexGuard<'static, BTreeMap<u64, Arc<Range>>> {
    ARRAYS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title gives `len` bytes of structure memory at `at` back: the instance arrays of the
/// top levels named there go (a list or record that holds one keeps it until it is reset or
/// replaced).
fn arrays_end(at: u64, len: u64) {
    let ended: Vec<Arc<Range>> = {
        let mut a = arrays();
        let names: Vec<u64> = a.range(at..at + len.max(1)).map(|(&n, _)| n).collect();
        names.into_iter().filter_map(|n| a.remove(&n)).collect()
    };
    drop(ended);
}

/// The range of top-level `job`'s instance array: one for the structure's name, at one place
/// from its first build on. The structure is built in place at its name, so a list recorded
/// before a build and run after it traces the new structure: the array it bound when it was
/// recorded ([`structure`]) must be the one that build writes, in the same list order. So the
/// array is made for every count the title can build there: the largest count it asked a
/// top-level size for that fits the range it gave the structure ([`TOP_ASKS`]: its capacity),
/// and no less than this build's. A build of more instances than the array holds gets a new
/// one at another place (counted: must be 0; a list recorded before then reads the old one,
/// which is short of the new structure's instances). `None` when the pool has no room
/// (counted): the top level gets no host structure.
fn instance_array(job: &Job) -> Option<Arc<Range>> {
    let len = u64::from(job.count) * 4;
    if let Some(r) = arrays().get(&job.dest).filter(|r| r.len >= len) {
        return Some(r.clone());
    }
    // (the title's arena entries take a lock of its own: with none of ours held)
    let given = range_at(job.dest).map_or(0, |r| r.1);
    let most = top_asks().range(..=given).map(|(_, &count)| count).max().unwrap_or(0);
    let made = allocate(u64::from(most.max(job.count)) * 4, 0, true);
    match &made {
        Some(r) => {
            if arrays().insert(job.dest, r.clone()).is_some() {
                POS[X_ARRAYS_MOVED].fetch_add(1, Ordering::Relaxed);
            }
        }
        None => {
            map().as_mut().and_then(|m| gone(m, job.dest));
        }
    }
    made
}

/// Records [`TRIANGLES`] for each bottom level of `writes` (its job in `jobs`, its range):
/// one dispatch a geometry, from the geometry descriptions as the build takes them (the
/// decoded indices and positions in place of the console's formats).
fn write_copies(copies: &Copies, l: &HostList, jobs: &[Job], writes: &[(usize, Arc<Range>)]) {
    l.used_pipeline("[layer: position copies]");
    crate::cardzones::own(l, "layer: position copies for the builds");
    copies.triangles.bind(l);
    let align = |a: u64| (a & !15, (a & 15) as u32);
    for (k, range) in writes {
        let job = &jobs[*k];
        let geometries = job.geometries.len() as u32;
        let mut first = 0u32;
        for (g, d) in job.geometries.iter().enumerate() {
            let triangles = triangles_of(d);
            // SAFETY: triangle descriptions (`geometry` makes only those).
            let t = unsafe { d.Anonymous.Triangles };
            let index_size = match t.IndexFormat {
                DXGI_FORMAT_R16_UINT => 2,
                DXGI_FORMAT_R32_UINT => 4,
                _ => 0,
            };
            // (a view nothing reads, where a geometry has no such buffer: the vertices', or the
            // pool's)
            let any = if t.VertexBuffer.StartAddress != 0 { t.VertexBuffer.StartAddress } else { copies.gpu };
            let (vb, vbias) = align(any);
            let (ib, ibias) = align(if index_size != 0 && t.IndexBuffer != 0 { t.IndexBuffer } else { any });
            let (tf, tbias) = align(if t.Transform3x4 != 0 { t.Transform3x4 } else { any });
            // One lane a corner, or a triangle ([`TRIANGLES`], [`corner_lanes`]).
            let lanes = if corner_lanes() { triangles.saturating_mul(3) } else { triangles };
            let groups = lanes.div_ceil(64).clamp(1, MOST_GROUPS);
            let constants = [
                triangles,
                first,
                g as u32,
                geometries,
                t.VertexFormat.0 as u32,
                t.VertexBuffer.StrideInBytes as u32,
                t.VertexCount,
                vbias,
                index_size,
                ibias,
                u32::from(t.Transform3x4 != 0),
                tbias,
                groups * 64,
                0,
                0,
                0,
            ];
            // SAFETY: an open list; the inputs live while the list holds them (their copies, the
            // call's decode buffer), the pool as long as the process.
            unsafe {
                l.list.SetComputeRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
                l.list.SetComputeRootShaderResourceView(1, vb);
                l.list.SetComputeRootShaderResourceView(2, ib);
                l.list.SetComputeRootShaderResourceView(3, tf);
                l.list.SetComputeRootUnorderedAccessView(4, copies.gpu + range.at);
                l.list.Dispatch(groups, 1, 1);
            }
            first += triangles;
        }
        l.hold(Box::new(range.clone()));
        POS[X_WRITTEN].fetch_add(1, Ordering::Relaxed);
        POS[X_TRIANGLES].fetch_add(u64::from(first), Ordering::Relaxed);
    }
}

/// Counts (diagnostics) the instances of a top-level build (`described`, as the call read them)
/// whose bottom level has a copy, and those whose bottom level has a host structure without
/// one, by the instance pass's table of (title, host) pairs and the copies' offsets beside it;
/// and those that name no host structure at an address whose structure ended with its memory
/// ([`ENDED`]).
#[cfg(feature = "diagnostics")]
fn count_instances(described: &[[u32; 16]], table: &[u64], offsets: &[u32]) {
    let (mut with, mut without) = (0u64, 0u64);
    let mut unnamed: Vec<u64> = Vec::new();
    for d in described {
        let bottom = u64::from(d[14]) | u64::from(d[15]) << 32;
        if bottom == 0 {
            continue;
        }
        // (the table's title addresses are sorted, as the pass searches them)
        let (mut lo, mut hi) = (0, offsets.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if table[2 * mid] < bottom {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo < offsets.len() && table[2 * lo] == bottom {
            if offsets[lo] != NONE {
                with += 1;
            } else {
                without += 1;
            }
        } else {
            unnamed.push(bottom);
        }
    }
    POS[X_WITH].fetch_add(with, Ordering::Relaxed);
    POS[X_WITHOUT].fetch_add(without, Ordering::Relaxed);
    if !unnamed.is_empty() {
        let n = self::with(&ENDED, |e| unnamed.iter().filter(|a| e.contains_key(a)).count());
        C[C_NAMED_ENDED].fetch_add(n as u64, Ordering::Relaxed);
    }
}

#[inline]
fn ranges_overlap((a0, a1): (u64, u64), (b0, b1): (u64, u64)) -> bool {
    a0 < b1 && b0 < a1
}

/// Returns `true` when the next acceleration-structure build in a batch overlaps any scratch or
/// destination interval written since the previous UAV barrier, resetting the active sets to this
/// build so callers emit a `uav_barrier()` before recording it.
fn batch_needs_barrier(
    active_scratch: &mut Vec<(u64, u64)>,
    active_dest: &mut Vec<(u64, u64)>,
    scratch: (u64, u64),
    dest: (u64, u64),
) -> bool {
    let overlaps = active_scratch.iter().any(|&r| ranges_overlap(scratch, r))
        || active_dest.iter().any(|&r| ranges_overlap(dest, r));
    if overlaps {
        active_scratch.clear();
        active_dest.clear();
    }
    active_scratch.push(scratch);
    active_dest.push(dest);
    overlaps
}

/// Whether the instance pass that writes the pool's bytes `span` (its array) needs the pool's
/// unordered access barrier before it. Without `merge` (`CAIPI_RT_MERGE_BARRIERS`) every pass does.
/// With it, the first pass of a call does (`since` `None`: what the list did before the call may
/// have read the array), and a later pass only when its array overlaps one written since the
/// last barrier: between the passes of a call nothing else reads or writes the pool. `since`
/// holds the arrays written since that barrier.
fn pool_barrier_needed(merge: bool, since: &mut Option<Vec<(u64, u64)>>, span: (u64, u64)) -> bool {
    let needed = !merge || since.as_ref().is_none_or(|s| s.iter().any(|&r| ranges_overlap(span, r)));
    let s = since.get_or_insert_with(Vec::new);
    if needed {
        s.clear();
    }
    s.push(span);
    needed
}

/// Checks whether an existing structure `(top, updatable, build_flags, geom_sig)` can legally be
/// updated in place with `PERFORM_UPDATE` (`flags` and `geom_sig`).
///
/// D3D12 and Vulkan (`VK_BUILD_ACCELERATION_STRUCTURE_MODE_UPDATE_KHR`, including
/// `VUID-vkCmdBuildAccelerationStructuresKHR-primitiveCount-03769`) require the non-update build
/// flags, level, geometry count/types/flags/formats/counts, transform presence, and primitive or
/// instance counts to match the original build.
#[inline]
fn update_compatible(existing: (bool, bool, u32, u64), top: bool, flags: u32, geom_sig: u64) -> bool {
    existing.0 == top && existing.1 && existing.2 == (flags & !0x20) && existing.3 == geom_sig
}

/// The bytes a build writes at its destination: an update, the standing structure's size
/// (`standing`; a full build's when none is mapped there); a full build, `full`.
#[inline]
fn build_writes(updating: bool, standing: Option<u64>, full: u64) -> u64 {
    if updating { standing.unwrap_or(full) } else { full }
}

/// The most bytes a build may write at its destination: the span taken for it in a reserved
/// block (`span`) and the range the title gave the destination (`range`, a build into a block
/// with `CAIPI_RT_BUILD_BOUND` on), whichever is smaller. Neither (a rehydrate's): not limited
/// here, its lease's size is.
#[inline]
fn build_room(span: Option<u64>, range: Option<u64>) -> u64 {
    span.unwrap_or(u64::MAX).min(range.unwrap_or(u64::MAX))
}

/// [`geom_signature`] of a job as [`record_jobs`] takes it, after [`place_transforms`] has
/// pointed each transformed geometry's `Transform3x4` at upload memory: [`geometry`] leaves
/// it 0, so a signature taken in [`built`] from the job as parsed never matched the mapped
/// structure's for a bottom level with transforms (`CAIPI_RT_SIG_FIX`).
fn signature_as_recorded(job: &Job) -> u64 {
    if job.top || job.transforms.is_empty() {
        return geom_signature(job.top, job.count, &job.geometries);
    }
    let mut g = job.geometries.clone();
    for &(i, _, _) in &job.transforms {
        if let Some(d) = g.get_mut(i) {
            if d.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
                // SAFETY: `d.Type` is `D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES`; only whether
                // the address is 0 is hashed.
                unsafe { d.Anonymous.Triangles.Transform3x4 = 1 };
            }
        }
    }
    geom_signature(false, job.count, &g)
}

/// Stable signature of an RT structure's geometry/instance layout for validating in-place
/// `PERFORM_UPDATE` compatibility.
fn geom_signature(top: bool, count: u32, geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    top.hash(&mut h);
    count.hash(&mut h);
    if !top {
        geometries.len().hash(&mut h);
        for d in geometries {
            d.Type.0.hash(&mut h);
            d.Flags.0.hash(&mut h);
            if d.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
                // SAFETY: `d.Type` is `D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES`.
                let t = unsafe { d.Anonymous.Triangles };
                t.VertexFormat.0.hash(&mut h);
                t.VertexCount.hash(&mut h);
                t.IndexFormat.0.hash(&mut h);
                t.IndexCount.hash(&mut h);
                (t.Transform3x4 != 0).hash(&mut h);
            } else if d.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS {
                // SAFETY: `d.Type` is `D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS`.
                let a = unsafe { d.Anonymous.AABBs };
                a.AABBCount.hash(&mut h);
            }
        }
    }
    h.finish()
}

fn uav_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
    }
}

fn uav_barrier_for(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: borrowed pointer; barrier does not release it (same as host::transition).
                pResource: unsafe { std::mem::transmute_copy(resource) },
            }),
        },
    }
}

/// Deduplicated resources that need a UAV barrier ahead of
/// `CopyRaytracingAccelerationStructure` and its accompanying positions-pool
/// copy dispatch in [`copied`]: always `from`, `dest` when distinct from `from`
/// (ordering against prior reads/writes to a reused destination buffer on the
/// same list), and `pool` when the positions copy dispatch runs (RAW/WAR on
/// `ready.copies._pool`).
fn pre_copy_uav_targets<T: Copy + Eq>(from: T, dest: T, pool: Option<T>) -> ([T; 3], usize) {
    let mut out = [from; 3];
    let mut len = 1;
    if dest != from {
        out[len] = dest;
        len += 1;
    }
    if let Some(p) = pool
        && !out[..len].contains(&p)
    {
        out[len] = p;
        len += 1;
    }
    (out, len)
}

// ---- our passes ----

/// A compute pass of ours.
struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

impl Pass {
    fn bind(&self, l: &HostList) {
        // SAFETY: an open list; the objects live as long as the process.
        unsafe {
            l.list.SetComputeRootSignature(&self.root);
            l.list.SetPipelineState(&self.pso);
        }
    }
}

/// Root parameters: `constants` constants at b0, then root SRVs and UAVs from register 0 each.
struct RootShape {
    constants: u32,
    srvs: u32,
    uavs: u32,
}

const DECODE_ROOT: RootShape = RootShape { constants: 4, srvs: 1, uavs: 1 };
/// [`INSTANCES`]: the copies' offsets beside the table (t2), the instance array (u2).
const INSTANCES_ROOT: RootShape = RootShape { constants: 4, srvs: 3, uavs: 3 };
/// [`INSTANCES_CULL`]: [`INSTANCES_ROOT`] with the cull's constants after its own, and the pool
/// (u3, root parameter 7).
const INSTANCES_CULL_ROOT: RootShape = RootShape { constants: 12, srvs: 3, uavs: 4 };
const TRIANGLES_ROOT: RootShape = RootShape { constants: 16, srvs: 3, uavs: 1 };
const COPY_ROOT: RootShape = RootShape { constants: 4, srvs: 0, uavs: 1 };

/// One of our passes, `source` compiled for a root signature of `shape`.
fn pass(device: &ID3D12Device, what: &str, source: &str, shape: &RootShape) -> Option<Pass> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            s!("main"),
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if compiled.is_err() {
        let text = errors.map(|e| {
            // SAFETY: the blob's own bytes.
            let b = unsafe { std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize()) };
            String::from_utf8_lossy(b).into_owned()
        });
        tracing::warn!(what, errors = text.unwrap_or_default(), "host ray tracing: a pass of ours does not compile");
        return None;
    }
    let code = code?;
    let mut params = vec![crate::host::root_param_constants(0, shape.constants)];
    params.extend((0..shape.srvs).map(|r| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, r)));
    params.extend((0..shape.uavs).map(|r| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, r)));
    let root = crate::host::root_signature_from_params(device, &params).ok()?;
    // SAFETY: the blob's own bytes; the root signature outlives the call.
    let pso = unsafe {
        let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
            ..Default::default()
        })
    };
    match pso {
        Ok(pso) => Some(Pass { root, pso }),
        Err(e) => {
            tracing::warn!(what, error = %e, "host ray tracing: a pass of ours has no pipeline");
            None
        }
    }
}

/// The bytes [`DECODE`] writes for `triangles` triangles, on 256 bytes: 12 a pair.
fn decoded_indices(triangles: u32) -> u64 {
    (u64::from(triangles.div_ceil(2)) * 12).next_multiple_of(256)
}

/// The console's packed index buffer (DXGI format 53) as 16-bit
/// indices (R16_UINT, what the title's prebuilds are told; an index is one of the buffer's
/// 16-bit values), in triangle order, one pair of triangles a thread: the pair's six indices are
/// three whole dwords at 12 bytes a pair, so no two threads write one dword (a store to a
/// `RWByteAddressBuffer` is of dwords). The last pair of an odd count has a second triangle of
/// 0 0 0, past the build's index count. At `bias` bytes into t0: a 12-byte header (dword 0 bits
/// 16:0 the block records, dword 1 the triangle dwords), the 16-byte block records, a dword per
/// triangle (corners in bits 6:0, 13:7, 20:14, block in 31:21), then the 16-bit indices; a
/// block's base in indices is its record's dword 0 bit 14 << 16 | dword 1 bits 15:0. A triangle
/// past the triangle dwords is 0 0 0. `swap`: corners 0 and 2 change places (the geometry's
/// stride bit 15). The threads step by `threads`.
const DECODE: &str = r"
cbuffer C : register(b0) { uint triangles; uint swap; uint bias; uint threads; };
ByteAddressBuffer ib : register(t0);
RWByteAddressBuffer outb : register(u0);
uint u16at(uint o) {
    uint a = bias + o;
    uint w = ib.Load(a & ~3u);
    return (w >> ((a & 2u) * 8u)) & 0xFFFFu;
}
uint3 corners(uint t, uint first, uint words) {
    if (t >= triangles || t >= words) return uint3(0u, 0u, 0u);
    uint tri = ib.Load(bias + first + 4u * t);
    uint2 rec = ib.Load2(bias + 12u + 16u * (tri >> 21));
    uint base = (((rec.x >> 14) & 1u) << 16) | (rec.y & 0xFFFFu);
    uint at = first + 4u * words;
    uint c0 = tri & 0x7Fu;
    uint c1 = (tri >> 7) & 0x7Fu;
    uint c2 = (tri >> 14) & 0x7Fu;
    if (swap != 0u) { uint c = c0; c0 = c2; c2 = c; }
    return uint3(u16at(at + 2u * (base + c0)), u16at(at + 2u * (base + c1)), u16at(at + 2u * (base + c2)));
}
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (2u * id.x >= triangles) return;
    uint blocks = ib.Load(bias) & 0x1FFFFu;
    uint words = ib.Load(bias + 4u);
    uint first = 12u + 16u * blocks;
    for (uint p = id.x; 2u * p < triangles; p += threads) {
        uint3 a = corners(2u * p, first, words);
        uint3 b = corners(2u * p + 1u, first, words);
        outb.Store3(12u * p, uint3(a.x | (a.y << 16), a.z | (b.x << 16), b.y | (b.z << 16)));
    }
}
";

/// Bytes of vertex format 16's header before the vertex buffer ([`POSITIONS`]).
const HEADER: u64 = 32;

/// [`POSITIONS`] on the CPU, for the report: one vertex (dwords `d0`, `d1`) with its geometry's
/// header (8 dwords).
#[cfg(feature = "diagnostics")]
fn quantised(header: &[u32; 8], d0: u32, d1: u32) -> [f64; 3] {
    let q = [d0 >> 8, ((d1 & 0xFFFF) << 8) | (d0 & 0xFF), d1 >> 16];
    let p: [f32; 3] = std::array::from_fn(|i| q[i] as f32 * f32::from_bits(header[4 + i]) + f32::from_bits(header[i]));
    let p = p.map(f64::from);
    match header[3] {
        0 => [p[2], p[1], p[0]],
        1 => [p[1], p[2], p[0]],
        _ => p,
    }
}

/// The console's vertex format 16, a quantised position of 8 bytes, as the console's builder
/// decodes it (`LeafRehydration` block 404), written as R32G32B32_FLOAT
/// for every vertex of a geometry, one vertex a thread. [`HEADER`] bytes before the vertex
/// buffer (at `bias` bytes into t0): the offset (3 floats) and a mode dword, then the scale (3
/// floats) at -16. A vertex is two dwords d0, d1 at the stride's step: a = d0 bits 31:8, b = d1
/// bits 15:0 << 8 | d0 bits 7:0, c = d1 bits 31:16, as unsigned integers;
/// p = (a, b, c) * scale + offset per component. The mode orders p's components as x, y, z:
/// 0 (p2, p1, p0), 1 (p1, p2, p0), any other (p0, p1, p2). The threads step by `threads`.
const POSITIONS: &str = r"
cbuffer C : register(b0) { uint vertices; uint stride; uint bias; uint threads; };
ByteAddressBuffer vb : register(t0);
RWByteAddressBuffer outb : register(u0);
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= vertices) return;
    uint4 head = vb.Load4(bias);
    float3 offset = asfloat(head.xyz);
    float3 scale = asfloat(vb.Load3(bias + 16u));
    for (uint v = id.x; v < vertices; v += threads) {
        uint2 d = vb.Load2(bias + 32u + stride * v);
        float3 q = float3(float(d.x >> 8), float(((d.y & 0xFFFFu) << 8) | (d.x & 0xFFu)), float(d.y >> 16));
        float3 p = q * scale + offset;
        float3 o = head.w == 0u ? p.zyx : (head.w == 1u ? p.yzx : p);
        outb.Store3(12u * v, asuint(o));
    }
}
";

/// The title's instance descriptions (64 bytes, the bottom level's title address at +56) with
/// that address replaced by its host structure's, found in the table of (title, host) pairs
/// sorted by title address, and with the flags byte (+55) cut to the four D3D12 instance flags
/// (the title's `rt_instance_flags_to_d3d12` can set 0xC0 there, which is no D3D12 flag). An instance whose structure is not there gets mask 0 and no
/// structure (it stays in its place, so instance indices do not move), and is counted.
///
/// Beside the table, a dword an entry (t2), the pool
/// offset of the entry's copy or [`NONE`]; instance i's goes to dword i of the instance array
/// (u2), [`NONE`] for an instance that names no bottom level or one with no host structure.
/// The threads step by `threads`.
const INSTANCES: &str = r"
cbuffer C : register(b0) { uint count; uint entries; uint bias; uint threads; };
ByteAddressBuffer src : register(t0);
ByteAddressBuffer table : register(t1);
RWByteAddressBuffer outb : register(u0);
RWByteAddressBuffer misses : register(u1);
ByteAddressBuffer copies : register(t2);
RWByteAddressBuffer arrayb : register(u2);
bool before(uint2 a, uint2 b) { return a.y < b.y || (a.y == b.y && a.x < b.x); }
void instance(uint i) {
    uint at = bias + 64u * i;
    uint4 d0 = src.Load4(at);
    uint4 d1 = src.Load4(at + 16u);
    uint4 d2 = src.Load4(at + 32u);
    uint4 d3 = src.Load4(at + 48u);
    // Of the flags byte only the four D3D12 instance flags: the title's can hold 0xC0.
    d3.y &= 0x0FFFFFFFu;
    uint2 blas = d3.zw;
    uint copy = 4294967295u;
    if (blas.x != 0u || blas.y != 0u) {
        uint lo = 0u;
        uint hi = entries;
        while (lo < hi) {
            uint mid = (lo + hi) / 2u;
            if (before(table.Load2(16u * mid), blas)) lo = mid + 1u; else hi = mid;
        }
        bool found = false;
        if (lo < entries) {
            uint2 k = table.Load2(16u * lo);
            found = k.x == blas.x && k.y == blas.y;
        }
        if (found) {
            d3.zw = table.Load2(16u * lo + 8u);
            copy = copies.Load(4u * lo);
        } else {
            d3.x &= 0x00FFFFFFu;
            d3.zw = uint2(0u, 0u);
            uint was;
            misses.InterlockedAdd(0, 1u, was);
        }
    }
    outb.Store4(64u * i, d0);
    outb.Store4(64u * i + 16u, d1);
    outb.Store4(64u * i + 32u, d2);
    outb.Store4(64u * i + 48u, d3);
    arrayb.Store(4u * i, copy);
}
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    for (uint i = id.x; i < count; i += threads) instance(i);
}
";

/// [`INSTANCES`] with `CAIPI_RT_INSTANCE_CULL`: an instance that names a bottom level with a
/// copy whose bounds are read and found small for its distance is made inactive (mask 0, no
/// bottom level, [`NONE`] in the array): D3D12 discards it at the build and still counts it in
/// `InstanceIndex()`, so no index moves. Its bounds: the box of the copy's positions (the bottom
/// level's space), read only for a copy of at most `most` triangles and of at most 64 geometries
/// that lies whole in the pool's `pool_len` bytes (u3, read only); its radius in the world is the
/// box's half diagonal times the transform's largest column length, its distance that of the
/// box's centre placed by the transform from `eye`. It is left out when the radius is below
/// `ratio` times the distance. A copy not read (larger, outside the pool, a position not
/// finite) leaves the instance as it is.
const INSTANCES_CULL: &str = r"
cbuffer C : register(b0) {
    uint count; uint entries; uint bias; uint threads;
    float3 eye; float ratio;
    uint most; uint pool_len; uint unused0; uint unused1;
};
ByteAddressBuffer src : register(t0);
ByteAddressBuffer table : register(t1);
RWByteAddressBuffer outb : register(u0);
RWByteAddressBuffer misses : register(u1);
ByteAddressBuffer copies : register(t2);
RWByteAddressBuffer arrayb : register(u2);
RWByteAddressBuffer pool : register(u3);
bool before(uint2 a, uint2 b) { return a.y < b.y || (a.y == b.y && a.x < b.x); }
bool small_far(uint copy, uint4 d0, uint4 d1, uint4 d2) {
    if (copy >= pool_len) return false;
    uint room = pool_len - copy;
    if (room < 8u) return false;
    uint g = pool.Load(copy);
    if (g == 0u || g > 64u) return false;
    uint head = 4u * (g + 2u);
    if (room < head) return false;
    uint tris = pool.Load(copy + 4u * (g + 1u));
    if (tris == 0u || tris > most) return false;
    if (room - head < 36u * tris) return false;
    float3 lo = float3(3.0e38, 3.0e38, 3.0e38);
    float3 hi = -lo;
    uint at = copy + head;
    [loop]
    for (uint v = 0u; v < 3u * tris; v++) {
        float3 p = asfloat(pool.Load3(at + 12u * v));
        if (!all(isfinite(p))) return false;
        lo = min(lo, p);
        hi = max(hi, p);
    }
    float4 r0 = asfloat(d0);
    float4 r1 = asfloat(d1);
    float4 r2 = asfloat(d2);
    float3 c = 0.5 * (lo + hi);
    float3 w = float3(dot(r0.xyz, c) + r0.w, dot(r1.xyz, c) + r1.w, dot(r2.xyz, c) + r2.w);
    float s0 = length(float3(r0.x, r1.x, r2.x));
    float s1 = length(float3(r0.y, r1.y, r2.y));
    float s2 = length(float3(r0.z, r1.z, r2.z));
    float radius = 0.5 * length(hi - lo) * max(s0, max(s1, s2));
    float d = length(w - eye);
    if (!isfinite(radius) || !isfinite(d)) return false;
    return radius < ratio * d;
}
void instance(uint i) {
    uint at = bias + 64u * i;
    uint4 d0 = src.Load4(at);
    uint4 d1 = src.Load4(at + 16u);
    uint4 d2 = src.Load4(at + 32u);
    uint4 d3 = src.Load4(at + 48u);
    // Of the flags byte only the four D3D12 instance flags: the title's can hold 0xC0.
    d3.y &= 0x0FFFFFFFu;
    uint2 blas = d3.zw;
    uint copy = 4294967295u;
    if (blas.x != 0u || blas.y != 0u) {
        uint lo = 0u;
        uint hi = entries;
        while (lo < hi) {
            uint mid = (lo + hi) / 2u;
            if (before(table.Load2(16u * mid), blas)) lo = mid + 1u; else hi = mid;
        }
        bool found = false;
        if (lo < entries) {
            uint2 k = table.Load2(16u * lo);
            found = k.x == blas.x && k.y == blas.y;
        }
        if (found) {
            d3.zw = table.Load2(16u * lo + 8u);
            copy = copies.Load(4u * lo);
            if (copy != 4294967295u && small_far(copy, d0, d1, d2)) {
                d3.x &= 0x00FFFFFFu;
                d3.zw = uint2(0u, 0u);
                copy = 4294967295u;
            }
        } else {
            d3.x &= 0x00FFFFFFu;
            d3.zw = uint2(0u, 0u);
            uint was;
            misses.InterlockedAdd(0, 1u, was);
        }
    }
    outb.Store4(64u * i, d0);
    outb.Store4(64u * i + 16u, d1);
    outb.Store4(64u * i + 32u, d2);
    outb.Store4(64u * i + 48u, d3);
    arrayb.Store(4u * i, copy);
}
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    for (uint i = id.x; i < count; i += threads) instance(i);
}
";

/// A bottom level's copy of its triangles' positions ([`Range`]), one geometry a dispatch,
/// from the inputs its build reads: vertices at `vbias` bytes into t0 (stride, count, the DXGI
/// format the build takes: the decoded format 16 is R32G32B32_FLOAT), indices at `ibias` into
/// t1 (2 or 4 bytes; 0: none, the vertices in threes), the Transform3x4 at `tbias` into t2
/// (when `transform`), into u0 from the range's start. A vertex is decoded as D3D12 reads it:
/// UNORM n / (2^b - 1), SNORM max(n / (2^(b-1) - 1), -1), a two-component format's z 0, a
/// fourth component not read. An index past the vertices reads the last vertex (a root view
/// has no bounds). Thread 0 writes the geometry's dword of the header (and the first
/// geometry's the count, the last's the total); the threads step by `threads`. With
/// `CORNER_LANES` 1 ([`corner_lanes`]) a lane copies one triangle corner:
/// adjacent lanes read adjacent indices and write adjacent 12-byte positions, the
/// same bytes at the same places as one lane a triangle (`CORNER_LANES` 0).
const TRIANGLES: &str = r"
cbuffer C : register(b0) {
    uint triangles; uint first; uint geometry; uint geometries;
    uint format; uint stride; uint vertices; uint vbias;
    uint index_size; uint ibias; uint transform; uint tbias;
    uint threads; uint unused0; uint unused1; uint unused2;
};
ByteAddressBuffer vb : register(t0);
ByteAddressBuffer ib : register(t1);
ByteAddressBuffer tf : register(t2);
RWByteAddressBuffer outb : register(u0);
uint3 load_u16x3(uint a) {
    uint2 w = vb.Load2(a & ~3u);
    if ((a & 2u) == 0u) return uint3(w.x & 0xFFFFu, w.x >> 16u, w.y & 0xFFFFu);
    return uint3(w.x >> 16u, w.y & 0xFFFFu, w.y >> 16u);
}
uint2 load_u16x2(uint a) {
    if ((a & 2u) == 0u) {
        uint w = vb.Load(a);
        return uint2(w & 0xFFFFu, w >> 16u);
    }
    uint2 w = vb.Load2(a & ~3u);
    return uint2(w.x >> 16u, w.y & 0xFFFFu);
}
uint3 load_u8x3(uint a) {
    uint shift = (a & 3u) * 8u;
    if (shift == 0u) {
        uint w = vb.Load(a);
        return uint3(w & 0xFFu, (w >> 8u) & 0xFFu, (w >> 16u) & 0xFFu);
    }
    uint2 w = vb.Load2(a & ~3u);
    uint lo = (w.x >> shift) | (w.y << (32u - shift));
    return uint3(lo & 0xFFu, (lo >> 8u) & 0xFFu, (lo >> 16u) & 0xFFu);
}
uint2 load_u8x2(uint a) {
    uint shift = (a & 3u) * 8u;
    if (shift <= 16u) {
        uint w = vb.Load(a & ~3u) >> shift;
        return uint2(w & 0xFFu, (w >> 8u) & 0xFFu);
    }
    uint2 w = vb.Load2(a & ~3u);
    return uint2(w.x >> 24u, w.y & 0xFFu);
}
float unorm16(uint h) { return float(h) / 65535.0; }
float snorm16(uint h) { return max(float(asint(h << 16u) >> 16) / 32767.0, -1.0); }
float unorm8(uint b) { return float(b) / 255.0; }
float snorm8(uint b) { return max(float(asint(b << 24u) >> 24) / 127.0, -1.0); }
float3 vertex(uint v) {
    uint a = vbias + stride * min(v, vertices - 1u);
    if (format == 6u) return asfloat(vb.Load3(a));
    if (format == 10u) return f16tof32(load_u16x3(a));
    if (format == 34u) return float3(f16tof32(load_u16x2(a)), 0.0);
    if (format == 13u) { uint3 h = load_u16x3(a); return float3(snorm16(h.x), snorm16(h.y), snorm16(h.z)); }
    if (format == 37u) { uint2 h = load_u16x2(a); return float3(snorm16(h.x), snorm16(h.y), 0.0); }
    if (format == 11u) { uint3 h = load_u16x3(a); return float3(unorm16(h.x), unorm16(h.y), unorm16(h.z)); }
    if (format == 35u) { uint2 h = load_u16x2(a); return float3(unorm16(h.x), unorm16(h.y), 0.0); }
    if (format == 24u) {
        uint w = vb.Load(a);
        return float3(float(w & 0x3FFu), float((w >> 10) & 0x3FFu), float((w >> 20) & 0x3FFu)) / 1023.0;
    }
    if (format == 28u) { uint3 b = load_u8x3(a); return float3(unorm8(b.x), unorm8(b.y), unorm8(b.z)); }
    if (format == 31u) { uint3 b = load_u8x3(a); return float3(snorm8(b.x), snorm8(b.y), snorm8(b.z)); }
    if (format == 49u) { uint2 b = load_u8x2(a); return float3(unorm8(b.x), unorm8(b.y), 0.0); }
    if (format == 51u) { uint2 b = load_u8x2(a); return float3(snorm8(b.x), snorm8(b.y), 0.0); }
    return float3(0.0, 0.0, 0.0);
}
uint index_of(uint k) {
    if (index_size == 0u) return k;
    if (index_size == 2u) {
        uint a = ibias + 2u * k;
        return (ib.Load(a & ~3u) >> ((a & 2u) * 8u)) & 0xFFFFu;
    }
    return ib.Load(ibias + 4u * k);
}
float3 placed(float3 p, float4 r0, float4 r1, float4 r2) {
    if (transform == 0u) return p;
    return float3(dot(r0.xyz, p) + r0.w, dot(r1.xyz, p) + r1.w, dot(r2.xyz, p) + r2.w);
}
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x == 0u) {
        if (geometry == 0u) outb.Store(0u, geometries);
        outb.Store(4u + 4u * geometry, first);
        if (geometry + 1u == geometries) outb.Store(8u + 4u * geometry, first + triangles);
    }
    float4 r0 = float4(0.0, 0.0, 0.0, 0.0);
    float4 r1 = float4(0.0, 0.0, 0.0, 0.0);
    float4 r2 = float4(0.0, 0.0, 0.0, 0.0);
    uint lanes = CORNER_LANES ? triangles * 3u : triangles;
    if (transform != 0u && id.x < lanes) {
        r0 = asfloat(tf.Load4(tbias));
        r1 = asfloat(tf.Load4(tbias + 16u));
        r2 = asfloat(tf.Load4(tbias + 32u));
    }
    uint area = 4u * (geometries + 2u);
#if CORNER_LANES
    for (uint corner = id.x; corner < triangles * 3u; corner += threads) {
        float3 p = placed(vertex(index_of(corner)), r0, r1, r2);
        outb.Store3(area + 36u * first + 12u * corner, asuint(p));
    }
#else
    for (uint t = id.x; t < triangles; t += threads) {
        float3 p0 = placed(vertex(index_of(3u * t)), r0, r1, r2);
        float3 p1 = placed(vertex(index_of(3u * t + 1u)), r0, r1, r2);
        float3 p2 = placed(vertex(index_of(3u * t + 2u)), r0, r1, r2);
        uint at = area + 36u * (first + t);
        outb.Store3(at, asuint(p0));
        outb.Store3(at + 12u, asuint(p1));
        outb.Store3(at + 24u, asuint(p2));
    }
#endif
}
";

/// A range of the pool copied to another: `quads` 16-byte units from byte `source` to byte
/// `dest` of u0, the threads stepping by `threads`.
const COPY: &str = r"
cbuffer C : register(b0) { uint source; uint dest; uint quads; uint threads; };
RWByteAddressBuffer pool : register(u0);
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    for (uint q = id.x; q < quads; q += threads) {
        pool.Store4(dest + 16u * q, pool.Load4(source + 16u * q));
    }
}
";

// ---- what the report says of the structures the committed hits' samples name ----

/// A bottom level's geometry as the host built it.
#[cfg(feature = "diagnostics")]
#[derive(Clone)]
struct Geometry {
    vertex_format: u32,
    stride: u64,
    vertices: u32,
    /// The host's (a packed buffer: R16 after the decode).
    index_format: u32,
    indices: u32,
    transform: bool,
    /// From the title's packed format 53, decoded.
    packed: bool,
    /// From the title's quantised vertex format 16, decoded.
    quantised: bool,
    opaque: bool,
    source: Source,
}

/// Where a geometry's triangles are in title memory, as its build named them: what the report
/// needs to read one triangle again.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Source {
    vertices_at: u64,
    indices_at: u64,
    /// 0: none.
    transform_at: u64,
    /// The low 15 bits, as the build masks it (bit 15 is `swap`).
    stride: u64,
    vertex_format: u32,
    /// The title's: 0 none, 57 R16, 42 R32, 53 packed.
    index_format: u32,
    /// Packed indices: corners 0 and 2 change places.
    swap: bool,
    vertices: u32,
    indices: u32,
}

/// How a bottom level's host structure was last made, and its geometries.
#[cfg(feature = "diagnostics")]
struct Made {
    how: String,
    geometries: Vec<Geometry>,
}

#[cfg(feature = "diagnostics")]
static MADE: Mutex<Option<HashMap<u64, Made>>> = Mutex::new(None);
/// Title addresses whose structure ended with its memory ([`released`]) and where none was
/// made since ([`put`]): an instance that names one ([`count_instances`]) is the title naming a
/// prebuilt structure after its resource's memory was taken back.
#[cfg(feature = "diagnostics")]
static ENDED: Mutex<Option<HashMap<u64, ()>>> = Mutex::new(None);
/// Top levels by title address: the instance descriptions as each of their last
/// [`KEPT_BUILDS`] builds read them, the last first. A top level is built every frame from
/// another instance list, so a sample's instance is looked for by its ID among these. The
/// samples are the first lanes after the report before cleared them, so their build is a
/// whole report interval back: about 65 frames in one run (a report every 5 s at 13 frames a
/// second), one build of a top level a frame.
#[cfg(feature = "diagnostics")]
static TOPS: Mutex<Option<HashMap<u64, std::collections::VecDeque<Arc<Vec<[u32; 16]>>>>>> = Mutex::new(None);
#[cfg(feature = "diagnostics")]
const KEPT_BUILDS: usize = 192;
/// The top level last bound to each (program, structure view).
#[cfg(feature = "diagnostics")]
static BOUND_TOPS: Mutex<Option<HashMap<(usize, u32), u64>>> = Mutex::new(None);

/// Opaque bits of rehydrated leaves, by [`leaf_flags`]:
/// structures read, their leaves, leaves whose opaque bit is set, leaves opaque whose geometry
/// is not, leaves not opaque whose geometry is, leaves naming a geometry past the call's,
/// structures not readable, structures whose leaf arrays lie in a buffer the card owns.
#[cfg(feature = "diagnostics")]
const L_STRUCTURES: usize = 0;
#[cfg(feature = "diagnostics")]
const L_LEAVES: usize = 1;
#[cfg(feature = "diagnostics")]
const L_OPAQUE: usize = 2;
#[cfg(feature = "diagnostics")]
const L_LEAF_ONLY: usize = 3;
#[cfg(feature = "diagnostics")]
const L_GEOMETRY_ONLY: usize = 4;
#[cfg(feature = "diagnostics")]
const L_NO_GEOMETRY: usize = 5;
#[cfg(feature = "diagnostics")]
const L_UNREADABLE: usize = 6;
#[cfg(feature = "diagnostics")]
const L_TAKEN: usize = 7;
/// [`L_STRUCTURES`].. since the last report (the report takes them) and since the start.
#[cfg(feature = "diagnostics")]
static LEAVES: [[AtomicU64; 8]; 2] = [const { [const { AtomicU64::new(0) }; 8] }; 2];
/// One line for each of the first [`MISMATCHED_KEPT`] structures with a leaf whose opaque bit
/// differs from its geometry's flag, and how many of them the report has said.
#[cfg(feature = "diagnostics")]
static MISMATCHED: Mutex<(Vec<String>, usize)> = Mutex::new((Vec::new(), 0));
#[cfg(feature = "diagnostics")]
const MISMATCHED_KEPT: usize = 8;
/// A leaf count above this is taken as a header misread.
#[cfg(feature = "diagnostics")]
const MOST_LEAVES: u32 = 1 << 22;

/// Counts the opaque bits of the leaves of the dehydrated source of the rehydrate description
/// at `desc` (the `i`th of its call; `cpu` the call's array of header CPU addresses, or 0)
/// against `job`'s geometries' flags as the host build takes them (`D3D12_RAYTRACING_GEOMETRY_
/// FLAG_OPAQUE`, [`geometry`]). The console's `LeafRehydration` stores each leaf's flags byte
/// as its node's flags, and its bit 0 is the node's opaque bit.
/// Where the DLL's Rehydrate takes them: the header at
/// `cpu[i]`, else at the source (desc +0x20); its +0xC the leaf count, its +0x34 the offset of
/// the leaf arrays from the source. Leaves in groups of 2048: group g's arrays at source +
/// [+0x34] + g * 0x20000, for n leaves: the geometry index (24 bits) of leaf l at 3l, its
/// flags byte at 3n + l. Read with [`peek`]'s reader: the report's reads, not the layer's.
#[cfg(feature = "diagnostics")]
fn leaf_flags(job: &Job, desc: u64, cpu: u64, i: u64) {
    let add = |k: usize, v: u64| {
        for c in &LEAVES {
            c[k].fetch_add(v, Ordering::Relaxed);
        }
    };
    let taken = |at: u64, len: usize| crate::regions::touches_taken(at as usize, len);
    let geometry_opaque: Vec<bool> = job.geometries.iter().map(|g| g.Flags.0 & 1 != 0).collect();
    let source = peek::<u64>(desc + 0x20).unwrap_or(0);
    let header = if cpu != 0 { peek::<u64>(cpu + 8 * i).unwrap_or(0) } else { source };
    if header != 0 && taken(header, 0x38) {
        add(L_TAKEN, 1);
        return;
    }
    let Some(h) = peek::<[u32; 14]>(header) else {
        add(L_UNREADABLE, 1);
        return;
    };
    let (leaves, base) = (h[3], h[13]);
    if source == 0 || leaves > MOST_LEAVES {
        add(L_UNREADABLE, 1);
        return;
    }
    let mut bytes = Vec::new();
    let (mut opaque, mut leaf_only, mut geometry_only, mut none) = (0u64, 0u64, 0u64, 0u64);
    for g in 0..leaves.div_ceil(2048) {
        let n = (leaves - g * 2048).min(2048) as usize;
        let at = source + u64::from(base) + u64::from(g) * 0x20000;
        if taken(at, 4 * n) {
            add(L_TAKEN, 1);
            return;
        }
        bytes.resize(4 * n, 0);
        if !crate::host::read_title(at as *const u8, &mut bytes) {
            add(L_UNREADABLE, 1);
            return;
        }
        for l in 0..n {
            let geometry = u32::from_le_bytes([bytes[3 * l], bytes[3 * l + 1], bytes[3 * l + 2], 0]);
            let leaf = bytes[3 * n + l] & 1 != 0;
            opaque += u64::from(leaf);
            match geometry_opaque.get(geometry as usize) {
                None => none += 1,
                Some(&g) if g != leaf => {
                    if leaf {
                        leaf_only += 1;
                    } else {
                        geometry_only += 1;
                    }
                }
                Some(_) => {}
            }
        }
    }
    add(L_STRUCTURES, 1);
    add(L_LEAVES, u64::from(leaves));
    add(L_OPAQUE, opaque);
    add(L_LEAF_ONLY, leaf_only);
    add(L_GEOMETRY_ONLY, geometry_only);
    add(L_NO_GEOMETRY, none);
    if leaf_only + geometry_only > 0 {
        let mut m = MISMATCHED.lock().unwrap_or_else(|e| e.into_inner());
        if m.0.len() < MISMATCHED_KEPT {
            m.0.push(format!(
                "    structure {:#x}: {} geometries ({} opaque), {leaves} leaves ({opaque} opaque), {} differ from their \
                 geometry's flag: {leaf_only} leaf opaque and geometry not, {geometry_only} geometry opaque and leaf \
                 not; {none} name no geometry",
                job.dest,
                geometry_opaque.len(),
                geometry_opaque.iter().filter(|&&o| o).count(),
                leaf_only + geometry_only,
            ));
        }
    }
}

/// `f` on one of the maps above (taken after [`map`]'s lock where both are held).
#[cfg(feature = "diagnostics")]
fn with<K, V, R>(m: &Mutex<Option<HashMap<K, V>>>, f: impl FnOnce(&mut HashMap<K, V>) -> R) -> R {
    f(m.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new))
}

/// The samples of the committed hits of site `n` (ordinal, a site with a candidate body; `k`
/// its view's place in program `program`, `label` its name in the report) as report lines,
/// from the counts buffer's mapping `counts` (whose sample count it clears). Under each hit:
/// the instance it names, found by its ID among the kept top-level builds ([`find`]), and its
/// triangle checked against title memory ([`check`]); then what the layer knows of each
/// instance found.
#[cfg(feature = "diagnostics")]
fn samples(counts: *mut u32, program: usize, hash: u64, n: usize, k: usize, label: &str) -> Vec<String> {
    use caipi_shader::emit::sites::{SAMPLE_DWORDS, SAMPLE_SITES, SAMPLES_AT, SAMPLES_KEPT, SITE_SAMPLES};
    if n as u32 >= SAMPLE_SITES {
        return Vec::new();
    }
    let area = (SAMPLES_AT + n as u32 * SITE_SAMPLES) as usize;
    // SAFETY: the mapping holds COUNT_DWORDS dwords, the site's area among them.
    let dword = |i: usize| unsafe { counts.add(i).read_volatile() };
    let f = |w: u32| f32::from_bits(w);
    let bound = with(&BOUND_TOPS, |m| m.get(&(program, k as u32)).copied());
    let mut lines = Vec::new();
    // The instances found, with the geometry the sample names.
    let mut named: Vec<(Found, u32)> = Vec::new();
    let first = area + 1;
    let seen = dword(area);
    let records = seen.min(SAMPLES_KEPT) as usize;
    if seen > 0 {
        lines.push(format!("    {hash:016x} {label}, committed hit: {seen} lanes, the first {records}:"));
    }
    for r in 0..records {
        let w: Vec<u32> = (0..SAMPLE_DWORDS as usize).map(|i| dword(first + r * SAMPLE_DWORDS as usize + i)).collect();
        lines.push(format!(
            "      origin ({}, {}, {}) direction ({}, {}, {}) t min {} t max {}; query: t {} instance index {} ID {} \
             geometry {} primitive {} {} face",
            f(w[0]),
            f(w[1]),
            f(w[2]),
            f(w[3]),
            f(w[4]),
            f(w[5]),
            f(w[6]),
            f(w[7]),
            f(w[8]),
            w[9],
            w[10],
            w[11],
            w[12],
            if w[13] != 0 { "front" } else { "back" }
        ));
        let (index, id, geometry) = (w[9], w[10], w[11]);
        let Some(found) = find(bound, index, id) else {
            lines.push(format!("        instance index {index} ID {id}: no kept build of a top level has that ID at that index"));
            continue;
        };
        lines.push(format!("        instance index {index} ID {id}: {}; {}", found.at(), check(&found, &w)));
        if !named.iter().any(|(n, g)| n.top == found.top && n.back == found.back && n.index == index && *g == geometry) {
            named.push((found, geometry));
        }
    }
    // (a count of 0 again: the next lanes are kept)
    // SAFETY: as above.
    unsafe { counts.add(area).write_volatile(0) };
    if named.is_empty() {
        return lines;
    }
    lines.push(match bound {
        Some(top) => format!("      top level last bound to this view: {top:#x}"),
        None => "      (no top level bound to this site's view is known)".to_owned(),
    });
    for (found, geometry) in named {
        let d = found.d;
        let bottom = u64::from(d[14]) | u64::from(d[15]) << 32;
        let rows: Vec<String> = (0..3)
            .map(|r| format!("({}, {}, {}, {})", f(d[4 * r]), f(d[4 * r + 1]), f(d[4 * r + 2]), f(d[4 * r + 3])))
            .collect();
        lines.push(format!(
            "      instance {} ({}): transform {}; ID {} mask {:#x} contribution {} flags {:#x}; bottom level {bottom:#x}",
            found.index,
            found.at(),
            rows.join(" "),
            d[12] & 0xFF_FFFF,
            d[12] >> 24,
            d[13] & 0xFF_FFFF,
            d[13] >> 24,
        ));
        let Some(m) = with(&MADE, |m| m.get(&bottom).map(|m| (m.how.clone(), m.geometries.clone()))) else {
            lines.push("        bottom level: no host structure is known at that address".to_owned());
            continue;
        };
        let m = Made { how: m.0, geometries: m.1 };
        let g = match m.geometries.get(geometry as usize) {
            Some(g) => format!(
                "geometry {geometry}: vertex format {}{} stride {} vertices {}, index format {}{} indices {}, {}, {}; in \
                 title memory: vertices at {:#x}, indices at {:#x} (format {}{}), transform {}",
                g.vertex_format,
                if g.quantised { " (decoded from the quantised format 16)" } else { "" },
                g.stride,
                g.vertices,
                g.index_format,
                if g.packed { " (decoded from the packed format)" } else { "" },
                g.indices,
                if g.transform { "a Transform3x4" } else { "no transform" },
                if g.opaque { "opaque" } else { "not opaque" },
                g.source.vertices_at,
                g.source.indices_at,
                g.source.index_format,
                if g.source.swap { ", corners 0 and 2 swapped" } else { "" },
                if g.source.transform_at != 0 { format!("at {:#x}", g.source.transform_at) } else { "none".to_owned() },
            ),
            None => format!("geometry {geometry}: not among them"),
        };
        lines.push(format!("        bottom level: {}, {} geometries; {g}", m.how, m.geometries.len()));
    }
    lines
}

/// A sample's instance as a kept top-level build describes it.
#[cfg(feature = "diagnostics")]
struct Found {
    top: u64,
    /// Builds before the top level's last (0: the last).
    back: usize,
    /// Of the top level's kept builds, those with the sample's ID at that index.
    with_id: usize,
    /// Those all describe the instance alike, so which of them the sample saw does not matter.
    alike: bool,
    kept: usize,
    index: u32,
    /// The top level is the one last bound to the sample's view.
    bound: bool,
    /// The instance's description as that build read it.
    d: [u32; 16],
}

#[cfg(feature = "diagnostics")]
impl Found {
    /// Which build it is, for the report.
    fn at(&self) -> String {
        format!(
            "{} of top level {:#x}{} ({} of its {} kept builds have that ID there{})",
            if self.back == 0 { "the last build".to_owned() } else { format!("{} builds before the last", self.back) },
            self.top,
            if self.bound { "" } else { ", not the one last bound to this view" },
            self.with_id,
            self.kept,
            if self.with_id < 2 {
                ""
            } else if self.alike {
                ", all with the same description"
            } else {
                ", not all with the same description"
            },
        )
    }
}

/// The latest kept build with instance ID `id` at instance index `index`: among the builds of
/// the top level last bound to the view (`bound`) first, then among the other top levels'.
#[cfg(feature = "diagnostics")]
fn find(bound: Option<u64>, index: u32, id: u32) -> Option<Found> {
    with(&TOPS, |m| {
        let mut others: Vec<u64> = m.keys().copied().filter(|&t| Some(t) != bound).collect();
        others.sort_unstable();
        bound.into_iter().chain(others).find_map(|top| {
            let builds = m.get(&top)?;
            let at = |b: &Arc<Vec<[u32; 16]>>| b.get(index as usize).filter(|d| d[12] & 0xFF_FFFF == id).copied();
            let (back, d) = builds.iter().enumerate().find_map(|(i, b)| at(b).map(|d| (i, d)))?;
            Some(Found {
                top,
                back,
                with_id: builds.iter().filter(|b| at(*b).is_some()).count(),
                alike: builds.iter().filter_map(at).all(|other| other == d),
                kept: builds.len(),
                index,
                bound: Some(top) == bound,
                d,
            })
        })
    })
}

/// A query hit's triangle (sample record `w`) read from title memory, placed by its geometry's
/// Transform3x4 and by the found instance's transform, and the sample's ray intersected with
/// it on the CPU in double precision, beside the query's t and face. Title memory now is not
/// necessarily what the build read (a structure may have been rebuilt since, or its buffers
/// reused); the bottom level's geometries are those of its last build.
#[cfg(feature = "diagnostics")]
fn check(found: &Found, w: &[u32]) -> String {
    let f = |i: usize| f64::from(f32::from_bits(w[i]));
    let (geometry, primitive) = (w[11], w[12]);
    let bottom = u64::from(found.d[14]) | u64::from(found.d[15]) << 32;
    let source = with(&MADE, |m| m.get(&bottom).map(|m| m.geometries.get(geometry as usize).map(|g| g.source)));
    let source = match source {
        None => return format!("triangle: no host structure is known at the bottom level's address {bottom:#x}"),
        Some(None) => return format!("triangle: geometry {geometry} is not among the bottom level's"),
        Some(Some(s)) => s,
    };
    let (indices, v) = match triangle(&source, primitive) {
        Ok(t) => t,
        Err(e) => return format!("triangle (geometry {geometry} primitive {primitive}): {e}"),
    };
    let instance: [f64; 12] = std::array::from_fn(|i| f64::from(f32::from_bits(found.d[i])));
    let world = v.map(|p| apply(&instance, p));
    let (o, d, t_min, t_max) = ([f(0), f(1), f(2)], [f(3), f(4), f(5)], f(6), f(7));
    let cpu = match intersect(o, d, world) {
        None => "no intersection".to_owned(),
        Some((t, b1, b2, clockwise)) => {
            // D3D12 decides the face in object space: an instance transform that mirrors does
            // not turn it round; the instance flag TRIANGLE_FRONT_COUNTERCLOCKWISE (0x2) does.
            let front = clockwise ^ (det3(&instance) < 0.0) ^ (found.d[13] >> 24 & 2 != 0);
            format!(
                "t {t:.6}{} (barycentrics {b1:.4}, {b2:.4}) {} face",
                if t < t_min || t > t_max { ", outside t min..t max" } else { "" },
                if front { "front" } else { "back" }
            )
        }
    };
    let p = |p: [f64; 3]| format!("({:.4}, {:.4}, {:.4})", p[0], p[1], p[2]);
    format!(
        "triangle (geometry {geometry} primitive {primitive}, indices {} {} {}; world-space vertices from title memory \
         as it holds them now) {} {} {}; CPU: {cpu}; query: t {} {} face",
        indices[0],
        indices[1],
        indices[2],
        p(world[0]),
        p(world[1]),
        p(world[2]),
        f32::from_bits(w[8]),
        if w[13] != 0 { "front" } else { "back" },
    )
}

/// Reads a `T` of title memory for the report, with no count of a read inside a buffer the
/// card owns: the count is of the layer's reads, and this one is the report's.
#[cfg(feature = "diagnostics")]
fn peek<T: Copy + Default>(at: u64) -> Option<T> {
    if at == 0 {
        return None;
    }
    let mut v = T::default();
    // SAFETY: `v` is plain data of that many bytes.
    let bytes = unsafe { std::slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    crate::host::read_title(at as *const u8, bytes).then_some(v)
}

/// Triangle `p` of a geometry from title memory: its three indices and its vertices in the
/// bottom level's space (the geometry's Transform3x4 applied), or what failed.
#[cfg(feature = "diagnostics")]
fn triangle(s: &Source, p: u32) -> Result<([u32; 3], [[f64; 3]; 3]), String> {
    let triangles = if s.index_format == 0 { s.vertices / 3 } else { s.indices / 3 };
    if p >= triangles {
        return Err(format!("primitive {p} is past the geometry's {triangles} triangles"));
    }
    let unreadable = |at: u64| format!("indices at {at:#x} not readable");
    let i: [u32; 3] = match s.index_format {
        0 => [3 * p, 3 * p + 1, 3 * p + 2],
        57 => {
            let at = s.indices_at + 6 * u64::from(p);
            peek::<[u16; 3]>(at).ok_or_else(|| unreadable(at))?.map(u32::from)
        }
        42 => {
            let at = s.indices_at + 12 * u64::from(p);
            peek::<[u32; 3]>(at).ok_or_else(|| unreadable(at))?
        }
        53 => packed(s, p)?,
        other => return Err(format!("index format {other} not decoded")),
    };
    if component(s.vertex_format).is_none() {
        return Err(format!("vertex format {} not decoded", s.vertex_format));
    }
    // Format 16: its header, before the vertices ([`POSITIONS`]).
    let header = if s.vertex_format == 16 {
        let at = s.vertices_at.saturating_sub(HEADER);
        Some(peek::<[u32; 8]>(at).ok_or_else(|| format!("the format 16 header at {at:#x} not readable"))?)
    } else {
        None
    };
    let mut v = [[0.0; 3]; 3];
    for (c, &x) in i.iter().enumerate() {
        if x >= s.vertices {
            return Err(format!("indices {i:?}: {x} is past the geometry's {} vertices", s.vertices));
        }
        let at = s.vertices_at + s.stride * u64::from(x);
        let mut b = [0u8; 12];
        if at == 0 || !crate::host::read_title(at as *const u8, &mut b[..vertex_bytes(s.vertex_format) as usize]) {
            return Err(format!("indices {i:?}: vertex {x} at {at:#x} not readable"));
        }
        v[c] = match &header {
            Some(h) => {
                let d = |k: usize| u32::from_le_bytes([b[4 * k], b[4 * k + 1], b[4 * k + 2], b[4 * k + 3]]);
                quantised(h, d(0), d(1))
            }
            None => position(s.vertex_format, &b)
                .ok_or_else(|| format!("vertex format {} not decoded", s.vertex_format))?,
        };
    }
    if s.transform_at != 0 {
        let t = peek::<[f32; 12]>(s.transform_at)
            .ok_or_else(|| format!("the Transform3x4 at {:#x} not readable", s.transform_at))?;
        let m = t.map(f64::from);
        v = v.map(|x| apply(&m, x));
    }
    Ok((i, v))
}

/// Triangle `p` of a packed index buffer (format 53) from title memory, decoded as [`DECODE`]
/// decodes it, with the corner swap.
#[cfg(feature = "diagnostics")]
fn packed(s: &Source, p: u32) -> Result<[u32; 3], String> {
    let ib = s.indices_at;
    let unreadable = |at: u64| format!("packed indices: {at:#x} not readable");
    let [head, words] = peek::<[u32; 2]>(ib).ok_or_else(|| unreadable(ib))?;
    if p >= words {
        return Err(format!(
            "primitive {p} is past the packed buffer's {words} triangle dwords (decoded as 0 0 0, an inactive triangle)"
        ));
    }
    let first = ib + 12 + 16 * u64::from(head & 0x1_FFFF);
    let tri_at = first + 4 * u64::from(p);
    let tri = peek::<u32>(tri_at).ok_or_else(|| unreadable(tri_at))?;
    let record_at = ib + 12 + 16 * u64::from(tri >> 21);
    let record = peek::<[u32; 2]>(record_at).ok_or_else(|| unreadable(record_at))?;
    let base = u64::from((((record[0] >> 14) & 1) << 16) | (record[1] & 0xFFFF));
    let at = first + 4 * u64::from(words);
    let mut c = [tri & 0x7F, (tri >> 7) & 0x7F, (tri >> 14) & 0x7F];
    if s.swap {
        c.swap(0, 2);
    }
    let mut i = [0u32; 3];
    for (k, corner) in c.into_iter().enumerate() {
        let a = at + 2 * (base + u64::from(corner));
        i[k] = u32::from(peek::<u16>(a).ok_or_else(|| unreadable(a))?);
    }
    Ok(i)
}

/// A vertex position of a format [`component`] takes but 16 ([`quantised`]), from its bytes: x,
/// y, z, with D3D12's third component 0 for a two-component format (a fourth is not read).
#[cfg(feature = "diagnostics")]
fn position(format: u32, b: &[u8; 12]) -> Option<[f64; 3]> {
    let u16at = |i: usize| u16::from_le_bytes([b[2 * i], b[2 * i + 1]]);
    let float = |i: usize| f64::from(f32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]));
    let float16 = |i: usize| half(u16at(i));
    let unorm16 = |i: usize| f64::from(u16at(i)) / 65535.0;
    let snorm16 = |i: usize| (f64::from(u16at(i) as i16) / 32767.0).max(-1.0);
    let unorm8 = |i: usize| f64::from(b[i]) / 255.0;
    let snorm8 = |i: usize| (f64::from(b[i] as i8) / 127.0).max(-1.0);
    let (n, c): (usize, &dyn Fn(usize) -> f64) = match format {
        6 => (3, &float),
        10 => (3, &float16),
        34 => (2, &float16),
        13 => (3, &snorm16),
        37 => (2, &snorm16),
        11 => (3, &unorm16),
        35 => (2, &unorm16),
        28 => (3, &unorm8),
        49 => (2, &unorm8),
        31 => (3, &snorm8),
        51 => (2, &snorm8),
        24 => {
            let w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            return Some([0, 10, 20].map(|s| f64::from((w >> s) & 0x3FF) / 1023.0));
        }
        _ => return None,
    };
    Some(std::array::from_fn(|i| if i < n { c(i) } else { 0.0 }))
}

/// An IEEE half.
#[cfg(feature = "diagnostics")]
fn half(h: u16) -> f64 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((h >> 10) & 0x1F);
    let mantissa = f64::from(h & 0x3FF);
    sign * match exponent {
        0 => mantissa * 2f64.powi(-24),
        31 if mantissa == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        e => (1.0 + mantissa / 1024.0) * 2f64.powi(e - 15),
    }
}

/// A 3x4 row-major affine transform applied to `p`.
#[cfg(feature = "diagnostics")]
fn apply(m: &[f64; 12], p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| m[4 * r] * p[0] + m[4 * r + 1] * p[1] + m[4 * r + 2] * p[2] + m[4 * r + 3])
}

/// The determinant of a 3x4 transform's 3x3 part.
#[cfg(feature = "diagnostics")]
fn det3(m: &[f64; 12]) -> f64 {
    dot([m[0], m[1], m[2]], cross([m[4], m[5], m[6]], [m[8], m[9], m[10]]))
}

#[cfg(feature = "diagnostics")]
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[cfg(feature = "diagnostics")]
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[cfg(feature = "diagnostics")]
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// The ray `o + t d` against triangle `v` (Moller-Trumbore): t, the barycentrics of vertices
/// 1 and 2, and whether the corners run clockwise seen along the ray (D3D12's front face, in
/// its left-handed space, before the instance's flags); `None` where the ray's line passes
/// outside the triangle or along its plane.
#[cfg(feature = "diagnostics")]
fn intersect(o: [f64; 3], d: [f64; 3], v: [[f64; 3]; 3]) -> Option<(f64, f64, f64, bool)> {
    let (e1, e2) = (sub(v[1], v[0]), sub(v[2], v[0]));
    let p = cross(d, e2);
    let det = dot(e1, p);
    if det == 0.0 {
        return None;
    }
    let s = sub(o, v[0]);
    let b1 = dot(s, p) / det;
    let q = cross(s, e1);
    let b2 = dot(d, q) / det;
    if !(0.0..=1.0).contains(&b1) || b2 < 0.0 || b1 + b2 > 1.0 {
        return None;
    }
    // det = -d . (e1 x e2): positive when the corners run clockwise seen along d.
    Some((dot(e2, q) / det, b1, b2, det > 0.0))
}

// ---- the report ----

/// The positions' line of the report: the pool, the copies and arrays in
/// it, what was written, and what a replacement that reads positions counted
/// ([`POSITION_COUNTS_AT`], `delta` the counts buffer's dwords since the last report).
#[cfg(feature = "diagnostics")]
fn positions_report(frames: f64, delta: &[u32]) {
    let x: Vec<u64> = POS.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
    let per = |i: usize| x[i] as f64 / frames;
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let Some((size, used, most, copies, copy_bytes, triangles, arrays, array_bytes)) = ranges()
        .as_ref()
        .map(|p| (p.size, p.used, p.most, p.copies, p.copy_bytes, p.triangles, p.arrays, p.array_bytes))
    else {
        return;
    };
    let d = |i: u32| delta.get((POSITION_COUNTS_AT + i) as usize).copied().unwrap_or(0);
    let blocks: Vec<String> = ["site 1", "sites 2 and 5", "site 3", "sites 4 and 6"]
        .iter()
        .enumerate()
        .map(|(b, name)| {
            let b = 3 * b as u32;
            format!(
                "{name}: lanes {:.0}, with positions {:.0}, normals of length 0 {:.0}",
                f64::from(d(b)) / frames,
                f64::from(d(b + 1)) / frames,
                f64::from(d(b + 2)) / frames
            )
        })
        .collect();
    tracing::debug!(
        "  host ray tracing, vertex positions: pool {:.0} MB, {:.1} MB in use, at most {:.1} \
         MB; copies alive {copies} ({:.1} MB, {triangles} triangles), instance arrays alive {arrays} ({:.2} MB); per \
         frame: copies written {:.2} (in their own range again {:.2}) with {:.0} triangles, copies of a copy {:.2}, \
         copies refused (no room) {:.2}, instance arrays written {:.2}, arrays refused (no room: no host top level) \
         {:.2}, arrays made anew at another place for a top level that had one {:.2} (must be 0); instances whose bottom level has a copy {:.1}, whose bottom level has a host structure without one \
         {:.1}; read by replacements, lanes per frame: {}; at the facing test {:.0}, passing it {:.0}",
        mb(size),
        mb(used),
        mb(most),
        mb(copy_bytes),
        mb(array_bytes),
        per(X_WRITTEN),
        per(X_IN_PLACE),
        per(X_TRIANGLES),
        per(X_COPIED),
        per(X_REFUSED),
        per(X_ARRAYS),
        per(X_ARRAYS_REFUSED),
        per(X_ARRAYS_MOVED),
        per(X_WITH),
        per(X_WITHOUT),
        blocks.join("; "),
        f64::from(d(12)) / frames,
        f64::from(d(13)) / frames,
    );
}

/// Counter values at the last report: the sites' cells, instance misses.
#[cfg(feature = "diagnostics")]
static LAST: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// The title's failed allocations of structure memory at the last report.
#[cfg(feature = "diagnostics")]
static FAILURES_SEEN: AtomicU64 = AtomicU64::new(0);

/// The report's lines (diagnostics): what the hooks built, refused and bound, and the counts
/// of the sites with a candidate body.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    let c: Vec<u64> = C.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
    let pc: Vec<Vec<u64>> = P.iter().map(|p| p.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect()).collect();
    let declared = std::mem::take(&mut *DECLARED.lock().unwrap_or_else(|e| e.into_inner()));
    let per = |i: usize| c[i] as f64 / frames;
    let tier = TIER.load(Ordering::Relaxed);
    let reused = REUSED.swap(0, Ordering::Relaxed);
    if reuse_rehydrates() {
        tracing::debug!(
            "  host ray tracing, CAIPI_RT_REUSE_REHYDRATES: rehydrates not built again (the structure standing at their \
             destination was built from the same bytes) per frame {:.2}",
            reused as f64 / frames
        );
    }
    let Some(ready) = made() else {
        tracing::debug!(
            "  host ray tracing: not running (builder hooked {}, tier {}.{}); prebuilds answered by the console \
             library per frame {:.2}",
            crate::bvh::hooked(),
            tier / 10,
            tier % 10,
            per(C_PREBUILD_CONSOLE),
        );
        return;
    };
    let (alive, bytes, tops) = map_read().as_ref().map_or((0, 0, 0), |m| {
        (m.len(), m.values().map(|s| s.size).sum::<u64>(), m.values().filter(|s| s.top).count())
    });
    let refused: Vec<String> = Refusal::ALL
        .iter()
        .enumerate()
        .filter(|(i, _)| c[C_REFUSED + i] > 0)
        .map(|(i, r)| format!("{} {:.2}", r.name(), per(C_REFUSED + i)))
        .collect();
    // SAFETY: the counts buffer's mapping, COUNTS_DWORDS dwords; shaders add to it while it
    // is read (a count may be one behind).
    let now: Vec<u32> = unsafe {
        std::slice::from_raw_parts(ready.counts_data as *const u32, COUNTS_DWORDS as usize).to_vec()
    };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.len() != now.len() {
        *last = vec![0; now.len()];
    }
    let delta: Vec<u32> = now.iter().zip(last.iter()).map(|(n, l)| n.wrapping_sub(*l)).collect();
    *last = now;
    let misses = delta[caipi_shader::emit::sites::RT_COUNTS as usize];
    let leaves: Vec<u64> = LEAVES[0].iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
    let all: Vec<u64> = LEAVES[1].iter().map(|v| v.load(Ordering::Relaxed)).collect();
    let lp = |k: usize| format!("{:.1} ({})", leaves[k] as f64 / frames, all[k]);
    tracing::debug!(
        "  host ray tracing (tier {}.{}), per frame: builds {:.2}, updates {:.2}, top-level builds \
         {:.2} (the table of the bottom levels made again {:.2} times; repeating the last at their destination: \
         the same inputs {:.2}, provably identical {:.2}, not built again (CAIPI_RT_TLAS_DEDUP) {:.2}), rehydrates {:.2}, copies {:.2}, rehydrates in the range of the structure they replace {:.2}, packed index buffers decoded {:.2}, quantised \
         (format 16) geometries decoded {:.2} with {:.0} vertices; updates without a structure (full builds) {:.2}, \
         copies without a source {:.2}; refused: {}; instances naming no host structure {:.1}; structures alive \
         {alive} ({tops} top levels), {:.1} MB; the layer's scratch (rehydrates) at most {:.1} MB a call; frees {:.2} of a structure, {:.2} \
         of other memory; no buffer {:.2}, not one of our lists {:.2}; rehydrated leaves' opaque bit against \
         their geometry's flag, per frame (since the start): structures read {}, leaves {}, opaque {}, differing \
         {} of which leaf opaque and geometry not {} and geometry opaque and leaf not {}, naming no geometry {}; \
         structures not read: unreadable {}, in a buffer the card owns {}",
        tier / 10,
        tier % 10,
        per(C_BUILDS),
        per(C_UPDATES),
        per(C_TOPS),
        TABLES.swap(0, Ordering::Relaxed) as f64 / frames,
        TOP_REPEATS[0].swap(0, Ordering::Relaxed) as f64 / frames,
        TOP_REPEATS[1].swap(0, Ordering::Relaxed) as f64 / frames,
        TOP_REPEATS[2].swap(0, Ordering::Relaxed) as f64 / frames,
        per(C_REHYDRATES),
        per(C_COPIES),
        per(C_IN_PLACE),
        per(C_DECODED),
        per(C_POSITIONS),
        per(C_POSITION_VERTICES),
        per(C_UPDATE_WITHOUT),
        per(C_COPY_WITHOUT),
        if refused.is_empty() { "none".to_owned() } else { refused.join(", ") },
        f64::from(misses) / frames,
        bytes as f64 / (1 << 20) as f64,
        SCRATCH_MOST.load(Ordering::Relaxed) as f64 / (1 << 20) as f64,
        per(C_FREED),
        per(C_FREED_OTHER),
        per(C_NO_MEMORY),
        per(C_NO_LIST),
        lp(L_STRUCTURES),
        lp(L_LEAVES),
        lp(L_OPAQUE),
        format!(
            "{:.1} ({})",
            (leaves[L_LEAF_ONLY] + leaves[L_GEOMETRY_ONLY]) as f64 / frames,
            all[L_LEAF_ONLY] + all[L_GEOMETRY_ONLY]
        ),
        lp(L_LEAF_ONLY),
        lp(L_GEOMETRY_ONLY),
        lp(L_NO_GEOMETRY),
        lp(L_UNREADABLE),
        lp(L_TAKEN),
    );
    {
        let d: Vec<f64> = DEFERRED.iter().map(|v| v.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::debug!(
            "  host ray tracing, build calls by where they were recorded (CAIPI_RT_DEFER_RECORD), per frame: later, by the \
             thread that translates the list {:.2}; at the call {:.2} (the switch off or a list not written down {:.2}, a \
             list closed or not recording {:.2}, a top level the dedup may pass over {:.2}); written down and run with no \
             host list, their structures taken out {:.2} (must be 0)",
            d[D_LATER],
            d[D_NOT_WRITTEN] + d[D_CLOSED] + d[D_DEDUP],
            d[D_NOT_WRITTEN],
            d[D_CLOSED],
            d[D_DEDUP],
            d[D_NO_LIST],
        );
    }
    {
        let (leases, leased, slabs, slab_bytes, own) = slab_counts();
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        tracing::debug!(
            "  host ray tracing, prebuilt structures (rehydrated, ended with their memory): ranges held {leases} ({:.1} MB) \
             in {slabs} buffers of the layer's ({:.1} MB; of them {own} of one structure); per frame: buffers made \
             {:.2}, released {:.2}; structures ended with their memory {:.2} (of them in no such buffer {:.2}); \
             rehydrates at an address where a structure stands {:.2}; instances of top-level builds naming a \
             structure ended with its memory {:.2} (must be 0)",
            mb(leased),
            mb(slab_bytes),
            per(C_SLABS_MADE),
            per(C_SLABS_RELEASED),
            per(C_ENDED_WITH_MEMORY),
            per(C_ENDED_UNLEASED),
            per(C_REHYDRATE_OVER),
            per(C_NAMED_ENDED),
        );
    }
    {
        let t: [u64; 3] = std::array::from_fn(|i| TRANSFORM_CHECK[i].swap(0, Ordering::Relaxed));
        let check = format!(
            "checked at the list's submission: the same as at the call {:.1}, changed since the call {:.1} (must be \
             0), not readable {:.1}",
            t[T_SAME] as f64 / frames,
            t[T_CHANGED] as f64 / frames,
            t[T_UNREADABLE] as f64 / frames
        );
        tracing::debug!(
            "  host ray tracing, geometry transforms per frame: {:.1} put in the lists' upload memory as the title's \
             bytes at its build and rehydrate calls ({:.1} KB); {check}",
            per(C_TRANSFORMS),
            per(C_TRANSFORMS) * 48.0 / 1024.0,
        );
    }
    let [host_slots, empty_slots, retired, run, unready, dispatches, none_shown] = heap_counts();
    tracing::debug!(
        "  host ray tracing: structures in view-heap slots (since the start): slots showing a host top level \
         {host_slots}, the empty one {empty_slots}; made while the host side was not ready {unready}; remakes after \
         a build retired {retired}, run {run}; dispatches of programs that pick structures from the heap \
         {dispatches}, with no slot showing one {none_shown}"
    );
    {
        let mut unbuilt = std::mem::take(&mut *UNBUILT.lock().unwrap_or_else(|e| e.into_inner()));
        unbuilt.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let walks = {
            let text: Vec<String> = unbuilt.iter().map(|u| format!("{} {:.2}", u.0, u.1 as f64 / frames)).collect();
            if text.is_empty() { "none".to_owned() } else { text.join(", ") }
        };
        let mb = |i: usize| c[i] as f64 / (1 << 20) as f64;
        tracing::debug!(
            "  host ray tracing, the title's calls per frame: builds {:.2}, rehydrates {:.2}, copies {:.2}; \
             compaction copies {:.2} \
             ({:.2} MB compacted to {:.2} MB over these frames), compaction copies made as clones: source without \
             ALLOW_COMPACTION {:.2}, its compacted size not read back yet {:.2}; updates of a structure whose update \
             before left another compacted size than its build's {:.2} (taken to be 0); copies of another mode {:.2}; the \
             title's asks for a compacted size {:.2}, given (copied into its readback) {:.2}, not given: structure \
             without ALLOW_COMPACTION {:.2}, no post-build buffer {:.2}, destination with no copy the title reads \
             {:.2}, the rest (no host structure built) {:.2}; asks of another type {:.2}; dispatches of programs \
             that walk the console's structures, which nothing builds: {}",
            per(C_CALL_BUILDS),
            per(C_CALL_REHYDRATES),
            per(C_CALL_COPIES),
            per(C_COMPACTED),
            mb(C_COMPACTED_FROM),
            mb(C_COMPACTED_TO),
            per(C_COMPACT_UNFLAGGED),
            per(C_COMPACT_UNREAD),
            per(C_UPDATE_RESIZED),
            per(C_COPY_OTHER_MODE),
            per(C_POST_ASKED),
            per(C_POST_GIVEN),
            per(C_POST_UNFLAGGED),
            per(C_POST_NO_BUFFER),
            per(C_POST_NO_COPY),
            c[C_POST_ASKED]
                .saturating_sub(c[C_POST_GIVEN] + c[C_POST_UNFLAGGED] + c[C_POST_NO_BUFFER] + c[C_POST_NO_COPY])
                as f64
                / frames,
            per(C_POST_OTHER_TYPE),
            walks,
        );
    }
    {
        let zero: Vec<String> = Refusal::ALL
            .iter()
            .enumerate()
            .filter(|(i, _)| c[C_PREBUILD_ZERO + i] > 0)
            .map(|(i, r)| format!("{} {:.2}", r.name(), per(C_PREBUILD_ZERO + i)))
            .collect();
        tracing::debug!(
            "  host ray tracing, the title's prebuilds per frame: answered with the host's sizes, bottom levels \
             {:.2}, top levels {:.2}; answered 0 (the title allocates and builds nothing): {}; by the console \
             library {:.2}; with a stream description {:.2}; the device's prebuilds (the title's and the builds'), \
             CAIPI_RT_PREBUILD_MEMO: from the memo {:.2}, asked of the device {:.2}, checked {} and differing {} \
             since the start (must be 0)",
            per(C_PREBUILD_BOTTOM),
            per(C_PREBUILD_TOP),
            if zero.is_empty() { "none".to_owned() } else { zero.join(", ") },
            per(C_PREBUILD_CONSOLE),
            per(C_PREBUILD_STREAM),
            PREBUILD_MEMO_COUNTS[0].swap(0, Ordering::Relaxed) as f64 / frames,
            PREBUILD_MEMO_COUNTS[1].swap(0, Ordering::Relaxed) as f64 / frames,
            PREBUILD_MEMO_COUNTS[2].load(Ordering::Relaxed).min(PREBUILD_MEMO_CHECKS),
            PREBUILD_MEMO_COUNTS[3].load(Ordering::Relaxed),
        );
    }
    {
        let (arena, arena_bytes, other, other_bytes) = block_counts();
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        let failed = crate::bvh::alloc_failures();
        let failed_delta = failed.map(|n| n.saturating_sub(FAILURES_SEEN.swap(n, Ordering::Relaxed)));
        tracing::debug!(
            "  host ray tracing, the title's structure memory (host buffers named by their card address): blocks \
             alive, the arena's {arena} ({:.1} MB), the others' (top levels, cube, quad) {other} ({:.1} MB); per \
             frame: blocks made {:.2}, released {:.2}, made by the title's function for want of a buffer {:.2}; \
             builds and copies refused: the host's size larger than the range the title gave {:.2} (must be 0), at an \
             address in no range the title handed out {:.2}; frees of an address neither a range of the arena nor \
             a block {:.2}; structure buffers kept aside for meeting streamed memory's range {:.2}, met it when it \
             was reserved {} (must be 0); the title's failed allocations {}; builds refused for their scratch in \
             the title's buffer: none named {:.2}, not memory the card owns {:.2}, smaller than the host's need \
             {:.2}, a host address not on 256 bytes {:.2} (all must be 0)",
            mb(arena_bytes),
            mb(other_bytes),
            per(C_BLOCKS_MADE),
            per(C_BLOCKS_RELEASED),
            per(C_BLOCKS_TITLE),
            per(C_LARGER),
            per(C_UNPLACED),
            per(C_FREED_NEITHER),
            per(C_ASIDE),
            MET_AT_OPEN.load(Ordering::Relaxed),
            match (failed, failed_delta) {
                (Some(n), Some(d)) => format!("{:.2} per frame ({n} since the start)", d as f64 / frames),
                _ => "not known for this build".to_owned(),
            },
            per(C_SCRATCH_NONE),
            per(C_SCRATCH_NOT_OWNED),
            per(C_SCRATCH_SHORT),
            per(C_SCRATCH_UNALIGNED),
        );
    }
    for (class, what) in [(Class::Positions, "the positions' pool"), (Class::Structures, "blocks of the title's structure memory")] {
        let n = crate::sparse::counts(class);
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        tracing::debug!(
            "  host ray tracing, {what} as reserved buffers mapped where they are used (tiled resources tier {}): \
             reserved buffers alive {} ({:.1} MB reserved, {:.1} MB with memory, {} chunks mapped); per frame: \
             chunks mapped {:.2}, unmapped {:.2}; since the start: spans refused for want of heap memory {} (must \
             be 0), buffers made whole in place of reserved ones {}",
            n.tier,
            n.buffers,
            mb(n.reserved),
            mb(n.held),
            n.mapped,
            n.maps as f64 / frames,
            n.unmaps as f64 / frames,
            n.refused,
            n.whole,
        );
    }
    positions_report(frames, &delta);
    {
        let mut m = MISMATCHED.lock().unwrap_or_else(|e| e.into_inner());
        let said = m.1;
        if m.0.len() > said {
            tracing::debug!(
                "  host ray tracing, rehydrated structures whose leaves' opaque bit differs from their geometry's \
                 flag (the first {MISMATCHED_KEPT}):\n{}",
                m.0[said..].join("\n")
            );
            m.1 = m.0.len();
        }
    }
    // Per program: its bindings, then each site's agreement.
    let mut programs = Vec::new();
    let mut examples: Vec<String> = Vec::new();
    for (k, n) in pc.iter().enumerate() {
        let Some(hash) = caipi_shader::emit::sites::program_hash(k) else { break };
        let mut sites = Vec::new();
        for s in 0..caipi_shader::emit::sites::sites_listed() {
            let Some((h, site, of, entry)) = caipi_shader::emit::sites::counter_site(s) else { break };
            if h != hash {
                continue;
            }
            // Numbered from 1, as the design numbers them, with the entry offset.
            let label = format!("site {} of {of} (E {entry:#x})", site + 1);
            let cell = |i: usize| delta.get(4 * s + i).copied().unwrap_or(0);
            // (a site without a candidate body counts nothing)
            if !caipi_shader::emit::sites::has_body(s) {
                continue;
            }
            // The structure slot the site's view is bound at (`structure` keys by it).
            let view = caipi_shader::emit::sites::view_slot(s as u32).unwrap_or(0) as usize;
            // (lanes traced, candidates, commits, committed hits)
            let lanes = cell(0);
            if lanes == 0 {
                continue;
            }
            let per = |i: usize| f64::from(cell(i)) / f64::from(lanes);
            sites.push(format!(
                "{label} (candidate body): {lanes} lanes traced, {} candidates ({:.2} per lane), {} commits ({:.2} per lane), committed hits {:.2}%",
                cell(1),
                per(1),
                cell(2),
                per(2),
                100.0 * per(3)
            ));
            examples.extend(samples(ready.counts_data as *mut u32, k, hash, s, view, &label));
        }
        if n.iter().all(|&v| v == 0) && sites.is_empty() {
            continue;
        }
        let per = |i: usize| n[i] as f64 / frames;
        programs.push(format!(
            "{hash:016x}: structure views bound to a host top level {:.2}, to the empty one {:.2}, dispatches \
             dropped before the host side was ready {:.2}, bound with its walks {:.2}; sites with a candidate \
             body (lanes over these frames): {}",
            per(P_BOUND_HOST),
            per(P_BOUND_EMPTY),
            per(P_DROPPED),
            per(P_WALKS_BOUND),
            if sites.is_empty() { "none".to_owned() } else { sites.join("; ") }
        ));
    }
    for (hash, n) in &declared {
        let per = |i: usize| n[i] as f64 / frames;
        programs.push(format!(
            "{hash}: (a replacement with declared structure views) structure views bound to a host top level \
             {:.2}, to the empty one {:.2}, dispatches dropped before the host side was ready {:.2}",
            per(P_BOUND_HOST),
            per(P_BOUND_EMPTY),
            per(P_DROPPED),
        ));
    }
    tracing::debug!(
        "  host ray tracing, query programs per frame: {}",
        if programs.is_empty() { "none".to_owned() } else { programs.join(" | ") }
    );
    if !examples.is_empty() {
        tracing::debug!("  host ray tracing, committed hits' samples (lanes since the last report):\n{}", examples.join("\n"));
    }
}

#[cfg(test)]
mod live_parts_tests {
    use super::live_parts;

    #[test]
    fn live_parts_keeps_entry_arrays_aligned_and_filters_optional_holds() {
        let buffers = [1u8, 2, 3, 4];
        let leases = [10u8];
        let spans = [20u8];
        let ranges = [30u8, 40];
        let items = [
            (
                true,
                0x01,
                0x101,
                99,
                &buffers[0],
                Some(&leases[0]),
                Some(&spans[0]),
                Some(&ranges[0]),
            ),
            (false, 0x10, 0x110, 1, &buffers[1], None, None, None),
            (
                false,
                0x20,
                0x220,
                2,
                &buffers[2],
                Some(&leases[0]),
                None,
                Some(&ranges[0]),
            ),
            (
                false,
                0x30,
                0x330,
                3,
                &buffers[3],
                None,
                Some(&spans[0]),
                Some(&ranges[1]),
            ),
        ];
        let (table, offsets, buffers, leases, spans, ranges) = live_parts(items, 3, |&b| usize::from(b));
        assert_eq!(table, [0x10, 0x110, 0x20, 0x220, 0x30, 0x330]);
        assert_eq!(offsets, [1, 2, 3]);
        assert_eq!(buffers, [2, 3, 4]);
        assert_eq!(leases, [10]);
        assert_eq!(spans, [20]);
        assert_eq!(ranges, [30, 40]);
    }

    #[test]
    fn triangles_shader_hoists_transform_loads_and_compiles() {
        use super::{D3DCompile, ID3DBlob, PCSTR, TRIANGLES, s};

        // Both loops (a lane a corner, a lane a triangle) come after the loads.
        let loop_pos = TRIANGLES.find("#if CORNER_LANES").expect("loops present");
        let (before_loop, in_loop) = TRIANGLES.split_at(loop_pos);
        assert!(in_loop.contains("for (uint t = id.x;") && in_loop.contains("for (uint corner = id.x;"));
        assert!(before_loop.contains("if (transform != 0u && id.x < lanes)"));
        assert_eq!(before_loop.matches("tf.Load4(").count(), 3);
        assert_eq!(in_loop.matches("tf.Load4(").count(), 0);

        // Compile the built-in cs_5_1 shader via D3DCompile to verify syntax and
        // register bindings without needing a GPU device.
        for corner_lanes in [0, 1] {
        let source = format!("#define CORNER_LANES {corner_lanes}\n{TRIANGLES}");
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: the source string and entry/target literals live for the call.
        let res = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                PCSTR::null(),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        assert!(res.is_ok(), "TRIANGLES shader (CORNER_LANES {corner_lanes}) failed to compile: {res:?}");
        let blob = code.expect("compiled DXBC blob");
        // SAFETY: valid COM blob returned by D3DCompile.
        assert!(unsafe { blob.GetBufferSize() } > 0);
        }
    }
}

#[cfg(test)]
mod counts_heap_tests {
    use super::{COUNT_DWORDS, COUNTS_BYTES, CountsHeap, POSITION_COUNTS, POSITION_COUNTS_AT, counts_heap};

    #[test]
    fn counts_go_to_the_card_only_outside_diagnostics_and_when_asked() {
        assert_eq!(counts_heap(false, true), CountsHeap::Card);
        assert_eq!(counts_heap(false, false), CountsHeap::Shared);
        // A diagnostics build reads them on the CPU: always shared.
        assert_eq!(counts_heap(true, true), CountsHeap::Shared);
        assert_eq!(counts_heap(true, false), CountsHeap::Shared);
    }

    #[test]
    fn the_buffer_covers_the_sites_and_the_replacements_counters() {
        assert!(COUNTS_BYTES >= u64::from(COUNT_DWORDS) * 4);
        assert_eq!(POSITION_COUNTS_AT * 4, 34000);
        assert_eq!(COUNTS_BYTES, 34000 + u64::from(POSITION_COUNTS) * 4);
    }

    #[test]
    fn batch_needs_barrier_only_on_scratch_or_dest_overlap() {
        use super::batch_needs_barrier;

        let mut scratch = Vec::new();
        let mut dest = Vec::new();

        // Disjoint scratch and destination ranges emit zero barriers.
        assert!(!batch_needs_barrier(&mut scratch, &mut dest, (0x1000, 0x2000), (0x10000, 0x11000)));
        assert!(!batch_needs_barrier(&mut scratch, &mut dest, (0x2000, 0x3000), (0x11000, 0x12000)));
        assert_eq!(scratch.len(), 2);
        assert_eq!(dest.len(), 2);

        // Overlapping title-supplied scratch range triggers a barrier and resets active sets.
        assert!(batch_needs_barrier(&mut scratch, &mut dest, (0x1800, 0x2800), (0x12000, 0x13000)));
        assert_eq!(scratch, vec![(0x1800, 0x2800)]);
        assert_eq!(dest, vec![(0x12000, 0x13000)]);

        // Previous ranges before the barrier no longer collide.
        assert!(!batch_needs_barrier(&mut scratch, &mut dest, (0x1000, 0x1800), (0x10000, 0x11000)));

        // Overlapping destination range (e.g. build + update on same AS) triggers a barrier.
        assert!(batch_needs_barrier(&mut scratch, &mut dest, (0x4000, 0x5000), (0x12800, 0x13800)));
        assert_eq!(scratch, vec![(0x4000, 0x5000)]);
        assert_eq!(dest, vec![(0x12800, 0x13800)]);
    }

    #[test]
    fn the_pool_barrier_comes_once_a_call_and_before_an_overlapping_array() {
        use super::pool_barrier_needed;

        // Off: before every pass.
        let mut since = None;
        assert!(pool_barrier_needed(false, &mut since, (0, 64)));
        assert!(pool_barrier_needed(false, &mut since, (64, 128)));
        // On: before the call's first pass, not before a disjoint one.
        let mut since = None;
        assert!(pool_barrier_needed(true, &mut since, (0, 64)));
        assert!(!pool_barrier_needed(true, &mut since, (64, 128)));
        assert!(!pool_barrier_needed(true, &mut since, (256, 512)));
        // An array written again (the same structure twice in a call): a barrier, and the
        // arrays written before it no longer count.
        assert!(pool_barrier_needed(true, &mut since, (100, 120)));
        assert!(!pool_barrier_needed(true, &mut since, (0, 64)));
        assert!(pool_barrier_needed(true, &mut since, (32, 40)));
    }

    /// The size check `record_jobs` makes before a build is recorded:
    /// `update_compatible` decides whether the update stays an update, `build_writes` the bytes
    /// it writes, `build_room` the bytes it may write. With no span (`CAIPI_RT_WHOLE`, whole
    /// buffers) the title's range alone must still bound it.
    #[test]
    fn a_build_never_writes_past_the_range_the_title_gave_it() {
        use super::{build_room, build_writes, geom_signature, update_compatible};

        // (existing structure, flags asked, geometry signature, standing size, full build size,
        // span bytes, the title's range) -> recorded or refused, as `record_jobs` decides it.
        let decide = |existing: (bool, bool, u32, u64),
                      flags: u32,
                      sig: u64,
                      standing: u64,
                      full: u64,
                      span: Option<u64>,
                      range: Option<u64>| {
            let updating = flags & 0x20 != 0 && update_compatible(existing, false, flags, sig);
            build_writes(updating, Some(standing), full) <= build_room(span, range)
        };
        let sig = geom_signature(false, 3, &[]);
        let other = geom_signature(false, 4, &[]);
        let existing = (false, true, 0x05, sig);
        const KIB4: u64 = 4096;
        const KIB8: u64 = 8192;

        // No span, 4 KiB of range, a 4 KiB standing structure, an 8 KiB full build: an update in
        // place fits exactly.
        assert!(decide(existing, 0x25, sig, KIB4, KIB8, None, Some(KIB4)));
        // The geometry changed: the update is a full build, 8 KiB into 4 KiB of range: refused.
        assert!(!decide(existing, 0x25, other, KIB4, KIB8, None, Some(KIB4)));
        // A smaller span wins over the title's range.
        assert_eq!(build_room(Some(2048), Some(KIB4)), 2048);
        assert!(!decide(existing, 0x25, sig, KIB4, KIB8, Some(2048), Some(KIB4)));
        // No block and no span (a rehydrate's), or the switch off with no span: not limited.
        assert_eq!(build_room(None, None), u64::MAX);
        assert!(decide(existing, 0x05, sig, KIB4, KIB8, None, None));
        // The switch off keeps the span-only check of before.
        assert!(!decide(existing, 0x25, other, KIB4, KIB8, Some(KIB4), None));

        // The reported case: a 64,896-byte rebuild of a structure the title compacted into
        // 42,112 bytes. Refused with no span, and with a 65,536-byte span that would let it in.
        const COMPACTED: u64 = 42_112;
        const REBUILD: u64 = 64_896;
        assert!(!decide(existing, 0x25, other, COMPACTED, REBUILD, None, Some(COMPACTED)));
        assert!(!decide(existing, 0x25, other, COMPACTED, REBUILD, Some(65_536), Some(COMPACTED)));
        // Control: the compatible update writes the compacted size, an exact fit.
        assert!(decide(existing, 0x25, sig, COMPACTED, REBUILD, None, Some(COMPACTED)));
        assert!(decide(existing, 0x25, sig, COMPACTED, REBUILD, Some(65_536), Some(COMPACTED)));
        // An update with nothing standing there is a full build's size.
        assert_eq!(build_writes(true, None, REBUILD), REBUILD);
    }

    /// A build into a block with no span: the room is the title's range, and a range the
    /// title's arena no longer has (0) admits no build.
    #[test]
    fn the_title_range_bounds_a_full_build_with_no_span() {
        use super::{build_room, build_writes};

        const COMPACTED: u64 = 42_112;
        const REBUILD: u64 = 64_896;
        assert_eq!(build_room(None, Some(COMPACTED)), COMPACTED);
        assert!(build_writes(false, Some(COMPACTED), REBUILD) > build_room(None, Some(COMPACTED)));
        assert!(build_writes(true, Some(COMPACTED), REBUILD) <= build_room(None, Some(COMPACTED)));
        assert!(build_writes(false, None, REBUILD) > build_room(None, Some(0)));
    }

    #[test]
    fn update_compatible_rejects_flag_and_geometry_mismatches() {
        use super::{
            D3D12_RAYTRACING_GEOMETRY_DESC, D3D12_RAYTRACING_GEOMETRY_DESC_0,
            D3D12_RAYTRACING_GEOMETRY_FLAG_NONE, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC, D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32B32_FLOAT,
            geom_signature, update_compatible,
        };

        let make_tri = |vcount, icount, ifmt, transform, flags| D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: flags,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: transform,
                    IndexFormat: ifmt,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: icount,
                    VertexCount: vcount,
                    IndexBuffer: 0,
                    VertexBuffer: Default::default(),
                },
            },
        };

        let base_geom = [make_tri(100, 300, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)];
        let sig_base = geom_signature(false, 1, &base_geom);
        let existing = (false, true, 0x05, sig_base); // ALLOW_UPDATE | PREFER_FAST_TRACE

        // Exact match with PERFORM_UPDATE (0x20) set is allowed.
        assert!(update_compatible(existing, false, 0x25, sig_base));
        // Moving vertex/index addresses (not hashed) with identical topology stays compatible.
        assert!(update_compatible(existing, false, 0x25, geom_signature(false, 1, &base_geom)));
        // Mismatched non-update build flags (e.g. PREFER_FAST_BUILD vs PREFER_FAST_TRACE) rejected.
        assert!(!update_compatible(existing, false, 0x29, sig_base));
        // Mismatched level or non-updatable structure rejected.
        assert!(!update_compatible(existing, true, 0x25, sig_base));
        assert!(!update_compatible((false, false, 0x05, sig_base), false, 0x25, sig_base));
        // Any topology/format/flag/transform-presence change invalidates the signature.
        let diff_vcount = [make_tri(101, 300, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)];
        let diff_icount = [make_tri(100, 303, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)];
        let diff_ifmt = [make_tri(100, 300, DXGI_FORMAT_R32_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)];
        let diff_xform = [make_tri(100, 300, DXGI_FORMAT_R16_UINT, 0x1000, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)];
        let diff_gflag = [make_tri(100, 300, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_NONE)];
        for alt in [&diff_vcount, &diff_icount, &diff_ifmt, &diff_xform, &diff_gflag] {
            let sig = geom_signature(false, 1, alt);
            assert!(!update_compatible(existing, false, 0x25, sig));
        }
        // TLAS instance count mismatch also rejected (VUID-vkCmdBuildAccelerationStructuresKHR-primitiveCount-03769).
        let tlas_sig_10 = geom_signature(true, 10, &[]);
        let tlas_sig_11 = geom_signature(true, 11, &[]);
        assert!(update_compatible((true, true, 0x01, tlas_sig_10), true, 0x21, tlas_sig_10));
        assert!(!update_compatible((true, true, 0x01, tlas_sig_10), true, 0x21, tlas_sig_11));
    }

    #[test]
    fn pre_copy_uav_targets_includes_dest_and_positions_pool_without_duplicates() {
        use super::pre_copy_uav_targets;

        // Distinct AS buffers + positions copy: barriers all three in one batch.
        let (targets, len) = pre_copy_uav_targets(1u32, 2, Some(3));
        assert_eq!(&targets[..len], &[1, 2, 3]);

        // Distinct AS buffers without positions copy: barriers source and destination.
        let (targets, len) = pre_copy_uav_targets(1u32, 2, None);
        assert_eq!(&targets[..len], &[1, 2]);

        // Suballocated source and destination in the same buffer + positions copy: deduplicates AS buffer.
        let (targets, len) = pre_copy_uav_targets(1u32, 1, Some(3));
        assert_eq!(&targets[..len], &[1, 3]);

        // Same AS buffer and no positions copy: single barrier.
        let (targets, len) = pre_copy_uav_targets(1u32, 1, None);
        assert_eq!(&targets[..len], &[1]);
    }
}

#[cfg(test)]
mod reuse_tests {
    use super::*;

    fn job() -> Job {
        Job {
            dest: 0x1000,
            top: false,
            flags: 0x1,
            count: 1,
            geometries: Vec::new(),
            decodes: Vec::new(),
            positions: Vec::new(),
            transforms: vec![(0, 0x2000, [7; 12])],
            instances: None,
            instance_copy: None,
            array: None,
            info: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default(),
            block: None,
            span: None,
            range: 0,
            scratch: None,
            posts: Vec::new(),
            fast_sized: false,
            fingerprint: None,
            kept: None,
            eye: None,
            #[cfg(feature = "diagnostics")]
            described: Vec::new(),
            #[cfg(feature = "diagnostics")]
            sources: Vec::new(),
        }
    }

    /// `CAIPI_RT_SIG_FIX`: the shortcut in `built` signs a job with a transform as
    /// `record_jobs` does once `place_transforms` has set its address.
    #[test]
    fn a_transformed_geometry_signs_as_recorded() {
        let mut j = job();
        let mut d = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            ..Default::default()
        };
        j.geometries = vec![d];
        let early = signature_as_recorded(&j);
        assert_ne!(early, geom_signature(false, j.count, &j.geometries));
        // SAFETY: a triangles description.
        unsafe { d.Anonymous.Triangles.Transform3x4 = 0x1234_0000 };
        j.geometries = vec![d];
        assert_eq!(early, geom_signature(false, j.count, &j.geometries));
    }

    /// Title memory of the test: `fill` at every byte.
    fn memory(fill: u8) -> impl FnMut(u64, &mut [u8]) -> bool {
        move |_, bytes| {
            bytes.fill(fill);
            true
        }
    }

    #[test]
    fn the_same_bytes_give_the_same_fingerprint() {
        let read = [(0x3000, 64), (0x4000, 12)];
        assert_eq!(fingerprint(&job(), &read, memory(1)), fingerprint(&job(), &read, memory(1)));
        assert!(fingerprint(&job(), &read, memory(1)).is_some());
    }

    #[test]
    fn changed_vertices_give_another_fingerprint() {
        let read = [(0x3000, 64)];
        assert_ne!(fingerprint(&job(), &read, memory(1)), fingerprint(&job(), &read, memory(2)));
    }

    #[test]
    fn another_range_or_transform_or_flag_gives_another_fingerprint() {
        let base = fingerprint(&job(), &[(0x3000, 64)], memory(1));
        assert_ne!(base, fingerprint(&job(), &[(0x3040, 64)], memory(1)));
        assert_ne!(base, fingerprint(&job(), &[(0x3000, 63)], memory(1)));
        let mut moved = job();
        moved.transforms[0].2[0] = 8;
        assert_ne!(base, fingerprint(&moved, &[(0x3000, 64)], memory(1)));
        let mut flags = job();
        flags.flags = 0x2;
        assert_ne!(base, fingerprint(&flags, &[(0x3000, 64)], memory(1)));
    }

    #[test]
    fn an_unreadable_range_gives_none_and_the_job_is_built() {
        assert_eq!(fingerprint(&job(), &[(0x3000, 64)], |_, _| false), None);
    }

    #[test]
    fn a_rehydrate_stands_on_a_structure_of_the_same_fingerprint() {
        let (a, b) = (Some([1; 32]), Some([2; 32]));
        assert!(may_reuse(&[], 0x1000, a, a));
        assert!(!may_reuse(&[], 0x1000, a, b));
        assert!(!may_reuse(&[], 0x1000, a, None));
        assert!(!may_reuse(&[], 0x1000, None, None));
    }

    #[test]
    fn a_second_rehydrate_to_the_same_destination_in_one_call_is_built() {
        // The call's first job to 0x1000 (other bytes) is queued; the map still shows the
        // structure of the bytes the second job asks for, which the first will replace.
        let a = Some([1; 32]);
        let mut first = job();
        first.dest = 0x1000;
        assert!(!may_reuse(&[first], 0x1000, a, a));
        let mut elsewhere = job();
        elsewhere.dest = 0x2000;
        assert!(may_reuse(&[elsewhere], 0x1000, a, a));
    }
}

/// For release builds (the full [`report`] is a diagnostics build's): the structures built per
/// frame since the last line, by kind, the build flags seen so far, and the rehydrates not built
/// again (`CAIPI_RT_REUSE_REHYDRATES`). One info line with the frame-rate line, every 5 s
/// (no `CAIPI_CARD_TIMES` gate: the counts cost nothing).
#[cfg(not(feature = "diagnostics"))]
pub(crate) fn profile_report(frames: f64) {
    if frames <= 0.0 {
        return;
    }
    let take = |i: usize| C[i].swap(0, Ordering::Relaxed) as f64 / frames;
    let tops = take(C_TOPS);
    let updates = take(C_UPDATES);
    let builds = take(C_BUILDS);
    let rehydrates = take(C_REHYDRATES);
    let in_place = take(C_IN_PLACE);
    let update_without = take(C_UPDATE_WITHOUT);
    let larger = take(C_LARGER);
    let scratch_short = take(C_SCRATCH_SHORT);
    let reused = REUSED.swap(0, Ordering::Relaxed) as f64 / frames;
    // (build calls by where they were recorded, `CAIPI_RT_DEFER_RECORD`)
    let d: Vec<f64> = DEFERRED.iter().map(|v| v.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    // (structure copies by where they were recorded, `CAIPI_RT_DEFER_COPY`)
    let between: Vec<f64> = BETWEEN.iter().map(|v| v.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    let copies: Vec<f64> = COPY_RECORDED.iter().map(|v| v.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if tops + updates + builds + rehydrates + reused == 0.0 {
        return;
    }
    let every = crate::perf_flags::rt_tlas_every();
    if every > 1 {
        let k: Vec<f64> = KEPT_COUNTS.iter().map(|v| v.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        let held = kept().len();
        tracing::info!(
            "host ray tracing, CAIPI_RT_TLAS_EVERY={every}: top-level builds per frame not recorded {:.2}, updated in \
             place over the kept instances {:.2}, built in full for their frame or age {:.2}, for other instances \
             {:.2}, for a bottom level they name rewritten or ended {:.2}, with nothing kept {:.2}; top levels kept {held}",
            k[K_SKIPPED],
            k[K_UPDATED],
            k[K_PHASE],
            k[K_CHANGED],
            k[K_DIRTY],
            k[K_NONE],
        );
    }
    let ratio = crate::perf_flags::rt_instance_cull();
    if ratio > 0.0 {
        let c: Vec<f64> = CULL_COUNTS.iter().map(|v| v.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::info!(
            "host ray tracing, CAIPI_RT_INSTANCE_CULL={ratio}: instance passes per frame culling {:.2} (eye at the \
             origin {:.2}), not culling as the call writes bottom levels {:.2}, without a camera {:.2}; the pass made: {}",
            c[CU_CULLED],
            c[CU_ORIGIN],
            c[CU_BOTTOMS],
            c[CU_NO_CAMERA],
            made().is_some_and(|r| r.copies.instances_cull.is_some()),
        );
    }
    tracing::info!(
        "host ray tracing, per frame: top levels {tops:.2}, bottom-level updates {updates:.2}, bottom-level builds \
         {builds:.2}, rehydrates {rehydrates:.2}, rehydrates not built again {reused:.2} (in place {in_place:.2}, \
         updates without a structure {update_without:.2}, larger {larger:.2}, scratch short {scratch_short:.2}); \
         flags seen: top {:#x}, bottom {:#x}, rehydrate {:#x}; build calls recorded later {:.2}, at the call {:.2} \
         (list not written down or switch off {:.2}, list closed {:.2}, dedup {:.2}), unrecorded {:.2}; structure copies \
         recorded later {:.2}, at the call {:.2}; builds that wait for the one before: in calls with top levels {:.2}, \
         in others {:.2}",
        SEEN_FLAGS[0].load(Ordering::Relaxed),
        SEEN_FLAGS[1].load(Ordering::Relaxed),
        SEEN_FLAGS[2].load(Ordering::Relaxed),
        d[D_LATER],
        d[D_NOT_WRITTEN] + d[D_CLOSED] + d[D_DEDUP],
        d[D_NOT_WRITTEN],
        d[D_CLOSED],
        d[D_DEDUP],
        d[D_NO_LIST],
        copies[0],
        copies[1],
        between[0],
        between[1],
    );
}

#[cfg(test)]
mod input_read_tests {
    use super::*;

    #[test]
    fn header_and_geometry_decode_packed_title_layout() {
        let words = [1u32, 0x7f, 17, 0, 0x9876_5432, 0xfedc_ba09];
        let h = header(words.as_ptr() as u64).unwrap();
        assert!(!h.top);
        assert_eq!((h.flags, h.count, h.descs), (0x3f, 17, 0xfedc_ba09_9876_5432));
        let words = [0u32, 3, 1, 2, 53, 16, 9, 6, 3, 4, 5, 6, 0x8030, 0];
        let g = describe(words.as_ptr() as u64, 256).unwrap();
        assert_eq!((g.index_format, g.vertex_format, g.indices, g.vertices), (53, 16, 9, 6));
        assert_eq!((g.transform, g.ib, g.vb), ((2 << 32) + 1, (4 << 32) + 3, (6 << 32) + 5));
        assert!(g.swap);
        assert_eq!(g.stride, 48);
        let tri = unsafe { g.desc.Anonymous.Triangles };
        assert_eq!((tri.Transform3x4, tri.IndexBuffer, tri.VertexBuffer.StartAddress), (256, 256, 256));
    }

    #[test]
    fn truncated_procedural_descriptor_still_reports_its_kind() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), 8192, MEM_RESERVE, PAGE_READWRITE);
            assert!(!base.is_null());
            assert_eq!(VirtualAlloc(base, 4096, MEM_COMMIT, PAGE_READWRITE), base);
            let last = base.cast::<u8>().add(4092).cast::<u32>();
            last.write(1);
            assert_eq!(describe(last as u64, 0).err(), Some(Refusal::Procedural));
            last.write(0);
            assert_eq!(describe(last as u64, 0).err(), Some(Refusal::Unreadable));
            assert_ne!(VirtualFree(base, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn malformed_rt_inputs_keep_their_refusals() {
        for at in [0, u64::MAX] {
            assert_eq!(read::<u64>(at), None);
            assert_eq!(header(at).err(), Some(Refusal::Unreadable));
            assert_eq!(describe(at, 0).err(), Some(Refusal::Unreadable));
            assert!(post_asks(at).is_empty());
        }
        let words = [0u32, 0, 1, 1, 0, 0];
        assert_eq!(header(words.as_ptr() as u64).err(), Some(Refusal::Layout));
        let mut desc = [0u64; 8];
        desc[6] = 2;
        desc[7] = u64::MAX;
        assert!(post_asks(desc.as_ptr() as u64).is_empty());
        let kind = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE.0 as u32;
        let post = [0x7654_3210, 0xfedc_ba98, kind, 0];
        desc[6] = 1;
        desc[7] = post.as_ptr() as u64;
        assert_eq!(post_asks(desc.as_ptr() as u64), [0xfedc_ba98_7654_3210]);
    }

    #[test]
    fn batch_build_desc_parsing_matches_individual_reads_and_falls_back_on_tail_fault() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

        let kind = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE.0 as u32;
        let post = [0x1122_3344, 0x5566_7788, kind, 0];

        // 40-desc batch (> 32 inline threshold -> exercises both inline and heap batch paths).
        let mut descs = [[0u32; 20]; 40];
        for (i, d) in descs.iter_mut().enumerate() {
            let i = i as u32;
            // +0x00 dest (leave index 7 == 0 to verify zero-dest short-circuit)
            d[0] = if i == 7 { 0 } else { 0x1000_0000 + i * 0x100 };
            d[1] = if i == 7 { 0 } else { 0x1 };
            // +0x08 header: top-level with count=0 and build flags=0x25 (0x65 masked with 0x3f)
            d[2] = if i.is_multiple_of(2) { 0 } else { 1 };
            d[3] = 0x65;
            d[4] = 0; // count == 0 so job_with_header returns Some(Job) without shadow lookup
            d[5] = if i == 9 { 1 } else { 0 }; // layout=1 (harmless when count==0)
            d[6] = 0xaaaa_0000 + i;
            d[7] = 0x2;
            // +0x28 scratch
            d[10] = 0x2000_0000 + i * 0x200;
            d[11] = 0x3;
            // +0x30 post_asks
            d[12] = if i == 7 || i.is_multiple_of(3) { 1 } else { 0 };
            d[14] = post.as_ptr() as u32;
            d[15] = (post.as_ptr() as u64 >> 32) as u32;
        }

        let base = descs.as_ptr() as u64;
        let mut inline = [[0u32; 20]; 32];
        let mut heap = Vec::new();
        assert!(read_build_descs(base, 0, &mut inline, &mut heap).is_none());
        for count in [1usize, 10, 40] {
            let slice = read_build_descs(base, count, &mut inline, &mut heap).unwrap();
            assert_eq!(slice.len(), count);
            for (i, w) in slice.iter().enumerate() {
                let d = base + (i as u64) * 80;
                let expected_dest = read::<u64>(d).unwrap_or(0);
                let expected_scratch = read::<u64>(d + 0x28).unwrap_or(0);
                let expected_posts = if expected_dest == 0 { Vec::new() } else { post_asks(d) };
                let expected_job = (expected_dest != 0).then(|| job(expected_dest, d + 8)).flatten();
                let (dest, posts, got_job) = parse_build_desc_header(w);
                if i == 7 {
                    assert!(dest == 0 && posts.is_empty() && got_job.is_none());
                }
                let scratch = u64::from(w[10]) | (u64::from(w[11]) << 32);
                assert_eq!((dest, scratch, posts), (expected_dest, expected_scratch, expected_posts));
                assert_eq!(
                    got_job.as_ref().map(|j| (j.dest, j.top, j.flags, j.count)),
                    expected_job.as_ref().map(|j| (j.dest, j.top, j.flags, j.count)),
                );
            }
        }

        // Partial tail past committed page: read_build_descs rejects batch cleanly so per-field fallback works.
        unsafe {
            let mem = VirtualAlloc(std::ptr::null(), 8192, MEM_RESERVE, PAGE_READWRITE);
            assert!(!mem.is_null());
            assert_eq!(VirtualAlloc(mem, 4096, MEM_COMMIT, PAGE_READWRITE), mem);
            let at = mem.cast::<u8>().add(4096 - 64);
            std::ptr::copy_nonoverlapping(descs[0].as_ptr().cast::<u8>(), at, 64);
            assert!(read_build_descs(at as u64, 1, &mut inline, &mut heap).is_none());
            assert_eq!(read::<u64>(at as u64), Some(u64::from(descs[0][0]) | (u64::from(descs[0][1]) << 32)));
            assert_ne!(VirtualFree(mem, 0, MEM_RELEASE), 0);
        }
    }
}

/// A WARP device for this module's tests (no card needed), made once,
/// and a lock a test holds while it uses it: tests that made, used and dropped their own
/// devices at the same time crashed the test process now and then on a loaded machine.
/// `None` where WARP cannot be made.
#[cfg(test)]
mod warp {
    use std::sync::{Mutex, MutexGuard, OnceLock};

    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};

    pub(super) fn device() -> Option<(MutexGuard<'static, ()>, &'static ID3D12Device)> {
        static DEVICE: OnceLock<Option<ID3D12Device>> = OnceLock::new();
        static ONE: Mutex<()> = Mutex::new(());
        let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let device = DEVICE.get_or_init(|| {
            // SAFETY: plain creations.
            unsafe {
                let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
                let adapter: IDXGIAdapter = factory.EnumWarpAdapter().ok()?;
                let mut device: Option<ID3D12Device> = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
                device
            }
        });
        Some((one, device.as_ref()?))
    }

    /// A buffer of `bytes` on a heap of `kind`, starting in `state` (shaders may write it on the
    /// default heap).
    pub(super) fn buffer(
        device: &ID3D12Device,
        kind: D3D12_HEAP_TYPE,
        bytes: u64,
        state: D3D12_RESOURCE_STATES,
    ) -> ID3D12Resource {
        let flags =
            if kind == D3D12_HEAP_TYPE_DEFAULT { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: a plain creation.
        unsafe {
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: bytes.max(256).next_multiple_of(256),
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: flags,
                    ..Default::default()
                },
                state,
                None,
                &mut made,
            )
        }
        .expect("a buffer");
        made.expect("a buffer")
    }
}

/// The remake of a top level freed before it runs.
#[cfg(test)]
mod remake_tests {
    use super::*;

    /// The layer's record of a top level the title allocated at `dest`, its card address.
    fn top_level(resource: &ID3D12Resource, dest: u64) -> Structure {
        Structure {
            resource: resource.clone(),
            gpu: dest,
            size: 256,
            lease: None,
            span: None,
            top: true,
            updatable: false,
            build_flags: 0,
            geom_sig: 0,
            update_scratch: 0,
            built_frame: 0,
            holds: None,
            range: None,
            ranges: None,
            compactable: false,
            compacted: None,
            updated: None,
            rehydrated: None,
            top_key: None,
        }
    }

    /// The slots of `dest` show a top level built there.
    fn shown(dest: u64) -> bool {
        heap_slots().as_ref().is_some_and(|s| s.built.contains_key(&dest))
    }

    /// The title frees a top level's memory ([`freed`], which ends its record) after the list
    /// that first built it was submitted and before that submission is seen to have finished,
    /// when its [`Remake`] is dropped: the slots do not take it, and what it holds goes with
    /// its record. A top level whose record is alive is shown.
    #[test]
    #[ignore = "needs a D3D12 WARP device"]
    fn a_top_level_freed_before_its_remake_runs_is_not_shown() {
        let Some((_one, device)) = super::warp::device() else {
            eprintln!("no WARP device here: not run");
            return;
        };
        let buffer = super::warp::buffer(device, D3D12_HEAP_TYPE_UPLOAD, 256, D3D12_RESOURCE_STATE_GENERIC_READ);
        // Title addresses no other test names.
        let (freed_at, alive_at) = (0x7e57_0000_0000_u64, 0x7e57_0001_0000_u64);
        let holds = Arc::new(Holds { buffers: vec![buffer.clone()], leases: Vec::new(), spans: Vec::new() });
        let remake = |dest: u64| Remake {
            dest,
            shown: Some(Shown { resource: buffer.clone(), gpu: dest, span: None, holds: Some(holds.clone()) }),
        };
        for dest in [freed_at, alive_at] {
            put(map().get_or_insert_with(BTreeMap::new), dest, top_level(&buffer, dest));
        }
        let (freed, alive) = (remake(freed_at), remake(alive_at));
        end_at(freed_at);
        drop(freed);
        drop(alive);
        assert!(!shown(freed_at), "a top level whose record ended is shown, and held, for as long as the process runs");
        assert!(shown(alive_at), "a top level whose record is alive is shown once its build has run");
        end_at(alive_at);
        assert!(!shown(alive_at));
        assert_eq!(Arc::strong_count(&holds), 1, "what the top levels held is let go");
    }
}

/// Each pass run in fewer threads than its items, as a dispatch held
/// to [`MOST_GROUPS`] is for more than `MOST_GROUPS * 64`, writes every item.
#[cfg(test)]
mod dispatch_tests {
    use super::*;

    /// Runs `source`, a pass of ours of root `shape`, in one thread group (64 threads) with
    /// `constants`, a root view of each of `srvs` (those bytes) and of each of `uavs` (zeroed
    /// buffers of those bytes); the bytes of `uavs` after.
    fn run(
        device: &ID3D12Device,
        source: &str,
        shape: &RootShape,
        constants: &[u32],
        srvs: &[&[u8]],
        uavs: &[u64],
    ) -> Vec<Vec<u8>> {
        let uavs: Vec<(u64, Option<&[u8]>)> = uavs.iter().map(|&n| (n, None)).collect();
        run_with(device, source, shape, constants, srvs, &uavs)
    }

    /// [`run`], each of `uavs` of its bytes and holding the given ones first (zeroed without).
    fn run_with(
        device: &ID3D12Device,
        source: &str,
        shape: &RootShape,
        constants: &[u32],
        srvs: &[&[u8]],
        uavs: &[(u64, Option<&[u8]>)],
    ) -> Vec<Vec<u8>> {
        use super::warp::buffer;
        let upload = |bytes: &[u8]| {
            let b = buffer(device, D3D12_HEAP_TYPE_UPLOAD, bytes.len() as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut data = std::ptr::null_mut();
            // SAFETY: upload memory of at least `bytes.len()` bytes, mapped while written.
            unsafe {
                b.Map(0, None, Some(&mut data)).expect("mapped");
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast::<u8>(), bytes.len());
                b.Unmap(0, None);
            }
            b
        };
        let starts: Vec<Option<(ID3D12Resource, u64)>> =
            uavs.iter().map(|(_, b)| b.map(|b| (upload(b), b.len() as u64))).collect();
        let uavs: Vec<u64> = uavs.iter().map(|(n, _)| *n).collect();
        let uavs = uavs.as_slice();
        let pass = pass(device, "a test", source, shape).expect("the pass");
        let inputs: Vec<ID3D12Resource> = srvs
            .iter()
            .map(|bytes| {
                let b = buffer(device, D3D12_HEAP_TYPE_UPLOAD, bytes.len() as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
                let mut data = std::ptr::null_mut();
                // SAFETY: upload memory of at least `bytes.len()` bytes, mapped while written.
                unsafe {
                    b.Map(0, None, Some(&mut data)).expect("mapped");
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast::<u8>(), bytes.len());
                    b.Unmap(0, None);
                }
                b
            })
            .collect();
        let outputs: Vec<ID3D12Resource> =
            uavs.iter().map(|&n| buffer(device, D3D12_HEAP_TYPE_DEFAULT, n, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)).collect();
        let backs: Vec<ID3D12Resource> =
            uavs.iter().map(|&n| buffer(device, D3D12_HEAP_TYPE_READBACK, n, D3D12_RESOURCE_STATE_COPY_DEST)).collect();
        // SAFETY: plain creations; a list of live buffers, run to its end before they go.
        unsafe {
            let kind = D3D12_COMMAND_LIST_TYPE_COMPUTE;
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() }).expect("a queue");
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(kind).expect("an allocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, kind, &allocator, &pass.pso).expect("a list");
            for (b, start) in outputs.iter().zip(&starts) {
                if let Some((from, len)) = start {
                    list.ResourceBarrier(&[transition(b, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    list.CopyBufferRegion(b, 0, from, 0, *len);
                    list.ResourceBarrier(&[transition(b, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
                }
            }
            list.SetComputeRootSignature(&pass.root);
            list.SetComputeRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            for (i, b) in inputs.iter().enumerate() {
                list.SetComputeRootShaderResourceView(1 + i as u32, b.GetGPUVirtualAddress());
            }
            for (i, b) in outputs.iter().enumerate() {
                list.SetComputeRootUnorderedAccessView(1 + shape.srvs + i as u32, b.GetGPUVirtualAddress());
            }
            list.Dispatch(1, 1, 1);
            let barriers: Vec<D3D12_RESOURCE_BARRIER> = outputs
                .iter()
                .map(|b| transition(b, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE))
                .collect();
            list.ResourceBarrier(&barriers);
            for (b, back) in outputs.iter().zip(&backs) {
                list.CopyResource(back, b);
            }
            list.Close().expect("closed");
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().expect("a list"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            queue.Signal(&fence, 1).expect("signalled");
            while fence.GetCompletedValue() < 1 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            device.GetDeviceRemovedReason().expect("the device stays");
        }
        backs
            .iter()
            .zip(uavs)
            .map(|(back, &n)| {
                let mut data = std::ptr::null_mut();
                // SAFETY: readback memory of at least `n` bytes the finished list wrote.
                unsafe {
                    back.Map(0, None, Some(&mut data)).expect("mapped");
                    let bytes = std::slice::from_raw_parts(data.cast::<u8>(), n as usize).to_vec();
                    back.Unmap(0, None);
                    bytes
                }
            })
            .collect()
    }

    fn bytes_of(dwords: &[u32]) -> Vec<u8> {
        dwords.iter().flat_map(|d| d.to_le_bytes()).collect()
    }

    fn dwords_of(bytes: &[u8]) -> Vec<u32> {
        bytes.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    }

    /// [`DECODE`] run in fewer threads than pairs of triangles: every pair is written.
    #[test]
    #[ignore = "needs a D3D12 WARP device"]
    fn decode_steps_by_the_threads_dispatched() {
        let Some((_one, device)) = super::warp::device() else {
            eprintln!("no WARP device here: not run");
            return;
        };
        let triangles = 300u32;
        let corners = |t: u32| [t % 128, (3 * t + 1) % 128, (7 * t + 2) % 128];
        // The header (one block record, a triangle dword a triangle), the block's record (base
        // 0), the triangle dwords (block 0), then 128 16-bit indices, index k 1000 + k.
        let mut ib = vec![1, triangles, 0, 0, 0, 0, 0];
        ib.extend((0..triangles).map(|t| {
            let [a, b, c] = corners(t);
            a | b << 7 | c << 14
        }));
        ib.extend((0..64).map(|k| (1000 + 2 * k) | (1001 + 2 * k) << 16));
        let out = run(device, DECODE, &DECODE_ROOT, &[triangles, 0, 0, 64], &[&bytes_of(&ib)], &[decoded_indices(triangles)]);
        let out = dwords_of(&out[0]);
        for p in 0..triangles / 2 {
            let [a, b] = [corners(2 * p), corners(2 * p + 1)].map(|c| c.map(|k| 1000 + k));
            let at = 3 * p as usize;
            assert_eq!(out[at..at + 3], [a[0] | a[1] << 16, a[2] | b[0] << 16, b[1] | b[2] << 16], "pair {p}");
        }
    }

    /// [`POSITIONS`] run in fewer threads than vertices: every vertex is written.
    #[test]
    #[ignore = "needs a D3D12 WARP device"]
    fn positions_step_by_the_threads_dispatched() {
        let Some((_one, device)) = super::warp::device() else {
            eprintln!("no WARP device here: not run");
            return;
        };
        let vertices = 200u32;
        // The header: offset (1, 2, 3), mode 2 (the components in their order), scale (0.5, 1,
        // 2); then vertex v at a stride of 8: a = v, b = 3, c = 5.
        let mut vb = [1.0f32, 2.0, 3.0].map(f32::to_bits).to_vec();
        vb.push(2);
        vb.extend([0.5f32, 1.0, 2.0].map(f32::to_bits));
        vb.push(0);
        vb.extend((0..vertices).flat_map(|v| [v << 8 | 3, 5 << 16]));
        let out = run(device, POSITIONS, &DECODE_ROOT, &[vertices, 8, 0, 64], &[&bytes_of(&vb)], &[u64::from(vertices) * 12]);
        let out = dwords_of(&out[0]);
        for v in 0..vertices {
            let at = 3 * v as usize;
            assert_eq!(out[at..at + 3], [v as f32 * 0.5 + 1.0, 5.0, 13.0].map(f32::to_bits), "vertex {v}");
        }
    }

    /// [`INSTANCES`] run in fewer threads than instances: every instance and its dword of the
    /// instance array are written.
    #[test]
    #[ignore = "needs a D3D12 WARP device"]
    fn instances_step_by_the_threads_dispatched() {
        let Some((_one, device)) = super::warp::device() else {
            eprintln!("no WARP device here: not run");
            return;
        };
        let count = 200u32;
        // Instances that name no bottom level (+56 is 0), their other dwords all different.
        let src: Vec<u32> =
            (0..count).flat_map(|i| (0..16).map(move |k| if k >= 14 { 0 } else { 16 * i + k + 1 })).collect();
        let empty = [0u8; 16];
        let out = run(
            device,
            INSTANCES,
            &INSTANCES_ROOT,
            &[count, 0, 0, 64],
            &[&bytes_of(&src), &empty, &empty],
            &[u64::from(count) * 64, 16, u64::from(count) * 4],
        );
        let (descs, array) = (dwords_of(&out[0]), dwords_of(&out[2]));
        for i in 0..count as usize {
            let mut want = src[16 * i..16 * i + 16].to_vec();
            want[13] &= 0x0FFF_FFFF;
            assert_eq!(descs[16 * i..16 * i + 16], want[..], "instance {i}");
            assert_eq!(array[i], NONE, "instance {i}'s copy");
        }
    }

    /// A copy of one geometry of `triangles` (each three float3), as [`TRIANGLES`] writes one.
    fn copy_of(triangles: &[[[f32; 3]; 3]]) -> Vec<u32> {
        let mut c = vec![1, 0, triangles.len() as u32];
        c.extend(triangles.iter().flatten().flatten().map(|v| v.to_bits()));
        c
    }

    /// [`INSTANCES_CULL`]: an instance whose bottom level's box is small for its distance from the
    /// eye is made inactive (mask 0, no bottom level, no copy); one near, one large, one scaled
    /// up, one of a bottom level with more triangles than it reads, and one naming no host
    /// structure are as [`INSTANCES`] makes them.
    #[test]
    #[ignore = "needs a D3D12 WARP device"]
    fn the_cull_leaves_out_small_far_instances_only() {
        let Some((_one, device)) = super::warp::device() else {
            eprintln!("no WARP device here: not run");
            return;
        };
        // The pool: a small triangle's copy at 0, a large one's at 256, two small ones at 512.
        let small = [[0.0, 0.0, 0.0], [0.1, 0.0, 0.0], [0.0, 0.1, 0.0]];
        let large = [[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [0.0, 100.0, 0.0]];
        let mut pool = vec![0u32; 256];
        for (at, copy) in [(0usize, copy_of(&[small])), (64, copy_of(&[large])), (128, copy_of(&[small, small]))] {
            pool[at..at + copy.len()].copy_from_slice(&copy);
        }
        // The bottom levels 0x1000, 0x2000, 0x3000 (their card addresses 0x10_0000 more), in the
        // table's order, and their copies.
        let table: Vec<u32> = [0x1000u32, 0x2000, 0x3000].iter().flat_map(|&n| [n, 0, n + 0x10_0000, 0]).collect();
        let copies = [0u32, 256, 512];
        // (bottom level, x of the translation, scale)
        let instances = [(0x1000u32, 100.0f32, 1.0f32), (0x1000, 1.0, 1.0), (0x2000, 100.0, 1.0), (0x3000, 100.0, 1.0), (0x1000, 100.0, 1000.0), (0x4000, 100.0, 1.0)];
        let src: Vec<u32> = instances
            .iter()
            .enumerate()
            .flat_map(|(i, &(blas, x, s))| {
                let rows = [s, 0.0, 0.0, x, 0.0, s, 0.0, 0.0, 0.0, 0.0, s, 0.0].map(f32::to_bits);
                rows.into_iter().chain([i as u32 | 0xFF00_0000, 7, blas, 0])
            })
            .collect();
        let count = instances.len() as u32;
        let constants = [count, 3, 0, 64, 0, 0, 0, 0.004f32.to_bits(), 1, 1024, 0, 0];
        let pool_bytes = bytes_of(&pool);
        let out = run_with(
            device,
            INSTANCES_CULL,
            &INSTANCES_CULL_ROOT,
            &constants,
            &[&bytes_of(&src), &bytes_of(&table), &bytes_of(&copies)],
            &[(u64::from(count) * 64, None), (16, None), (u64::from(count) * 4, None), (1024, Some(&pool_bytes))],
        );
        let (descs, array) = (dwords_of(&out[0]), dwords_of(&out[2]));
        let d3 = |i: usize| descs[16 * i + 12..16 * i + 16].to_vec();
        // Left out: no mask, no bottom level, no copy; its transform and InstanceID kept.
        assert_eq!(d3(0), [0, 7, 0, 0], "the small far one");
        assert_eq!(descs[..12], src[..12], "its transform");
        assert_eq!(array[0], NONE);
        for (i, copy) in [(1usize, 0u32), (2, 256), (3, 512), (4, 0)] {
            let blas = instances[i].0;
            assert_eq!(d3(i), [i as u32 | 0xFF00_0000, 7, blas + 0x10_0000, 0], "instance {i}");
            assert_eq!(array[i], copy, "instance {i}'s copy");
        }
        // Naming no host structure: as the plain pass makes it, counted.
        assert_eq!(d3(5), [5, 7, 0, 0]);
        assert_eq!(array[5], NONE);
        assert_eq!(dwords_of(&out[1])[0], 1, "the misses");
    }
}

/// Geometry with no triangle.
#[cfg(test)]
mod empty_geometry_tests {
    use super::*;

    /// A geometry description (56 bytes, [`describe`]) as the title writes one: triangles, no
    /// flags, no transform, vertex format 6 (R32G32B32_FLOAT) at a stride of 12.
    fn description(index_format: u32, indices: u32, vertices: u32, ib: u64, vb: u64) -> [u64; 7] {
        let formats = u64::from(index_format) | 6 << 32;
        [0, 0, formats, u64::from(indices) | u64::from(vertices) << 32, ib, vb, 12]
    }

    /// The packed index format 53 with fewer than 3 indices has no triangle: the host's
    /// geometry has none, with no index buffer and no vertices, in the prebuild's description
    /// and the build's, and the build reads neither buffer. Here neither has a host copy and
    /// the packed one is not readable, which must not refuse the bottom level.
    #[test]
    fn packed_indices_short_of_a_triangle_are_an_empty_geometry() {
        let positions = [0f32; 9];
        for indices in 0..3 {
            let d = description(53, indices, 3, 0, positions.as_ptr() as u64);
            let at = d.as_ptr() as u64;
            let prebuild = describe(at, 0x1000).expect("described");
            let mut copies = Vec::new();
            let (built, decode, quantised, _, _) = geometry(at, &mut copies).expect("not refused");
            assert!(decode.is_none() && quantised.is_none(), "{indices} indices: a decode");
            assert!(copies.is_empty(), "{indices} indices: a buffer read");
            for desc in [prebuild.desc, built] {
                // SAFETY: triangle descriptions (`describe` makes only those).
                let t = unsafe { desc.Anonymous.Triangles };
                assert_eq!(t.IndexFormat, DXGI_FORMAT_UNKNOWN, "{indices} indices");
                assert_eq!((t.IndexCount, t.IndexBuffer), (0, 0), "{indices} indices");
                assert_eq!(t.VertexCount, 0, "{indices} indices");
                assert_eq!(t.VertexBuffer.StartAddress, 0, "{indices} indices");
                assert_eq!(triangles_of(&desc), 0);
            }
        }
        // Three are a triangle: decoded from the packed buffer, which the build reads.
        let d = description(53, 3, 0, 0, 0);
        let at = d.as_ptr() as u64;
        let prebuild = describe(at, 0x1000).expect("described");
        // SAFETY: triangle descriptions (`describe` makes only those).
        let t = unsafe { prebuild.desc.Anonymous.Triangles };
        assert_eq!(t.IndexFormat, DXGI_FORMAT_R16_UINT);
        assert_eq!((t.IndexCount, t.IndexBuffer), (3, 0x1000));
        assert_eq!(geometry(at, &mut Vec::new()).err(), Some(Refusal::Unreadable));
    }
}

#[cfg(test)]
mod prebuild_memo_tests {
    use super::*;

    fn triangles(transform: u64, ib: u64, vb: u64, indices: u32, vertices: u32) -> D3D12_RAYTRACING_GEOMETRY_DESC {
        D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: transform,
                    IndexFormat: DXGI_FORMAT_R16_UINT,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: indices,
                    VertexCount: vertices,
                    IndexBuffer: ib,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: vb, StrideInBytes: 12 },
                },
            },
        }
    }

    fn key_of(top: bool, flags: u32, count: u32, geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC], instances: u64) -> Option<Vec<u64>> {
        let mut key = Vec::new();
        prebuild_key(&host_inputs(top, flags, count, geometries, instances), &mut key).then_some(key)
    }

    #[test]
    fn addresses_count_only_by_whether_they_are_null() {
        let a = [triangles(0x1000, 0x2000, 0x3000, 30, 12), triangles(0, 0x4000, 0x5000, 6, 4)];
        let b = [triangles(0x9990, 0x8880, 0x7770, 30, 12), triangles(0, 0x6660, 0x5550, 6, 4)];
        assert_eq!(key_of(false, 0x4, 2, &a, 0), key_of(false, 0x4, 2, &b, 0));
        assert_eq!(key_of(true, 0x4, 100, &[], 0x1234_0000), key_of(true, 0x4, 100, &[], 0x5678_0040));
        // A transform, index or vertex buffer present or not is another key.
        let c = [triangles(0, 0x2000, 0x3000, 30, 12), triangles(0, 0x4000, 0x5000, 6, 4)];
        let d = [triangles(0x1000, 0, 0x3000, 30, 12), triangles(0, 0x4000, 0x5000, 6, 4)];
        let e = [triangles(0x1000, 0x2000, 0, 30, 12), triangles(0, 0x4000, 0x5000, 6, 4)];
        for other in [&c, &d, &e] {
            assert_ne!(key_of(false, 0x4, 2, &a, 0), key_of(false, 0x4, 2, other, 0));
        }
        assert_ne!(key_of(true, 0x4, 100, &[], 0), key_of(true, 0x4, 100, &[], 0x1000));
    }

    #[test]
    fn every_other_field_makes_another_key() {
        let base = [triangles(0, 0x2000, 0x3000, 30, 12)];
        let k = key_of(false, 0x4, 1, &base, 0);
        assert!(k.is_some());
        assert_ne!(k, key_of(false, 0x14, 1, &base, 0), "flags");
        assert_ne!(k, key_of(true, 0x4, 1, &base, 0), "level");
        assert_ne!(k, key_of(false, 0x4, 1, &[triangles(0, 0x2000, 0x3000, 33, 12)], 0), "indices");
        assert_ne!(k, key_of(false, 0x4, 1, &[triangles(0, 0x2000, 0x3000, 30, 13)], 0), "vertices");
        let mut g = base;
        g[0].Flags = D3D12_RAYTRACING_GEOMETRY_FLAG_NONE;
        assert_ne!(k, key_of(false, 0x4, 1, &g, 0), "geometry flags");
        let mut g = base;
        g[0].Anonymous.Triangles.IndexFormat = DXGI_FORMAT_R32_UINT;
        assert_ne!(k, key_of(false, 0x4, 1, &g, 0), "index format");
        let mut g = base;
        g[0].Anonymous.Triangles.VertexFormat = DXGI_FORMAT_R16G16B16A16_SNORM;
        assert_ne!(k, key_of(false, 0x4, 1, &g, 0), "vertex format");
        let mut g = base;
        g[0].Anonymous.Triangles.VertexBuffer.StrideInBytes = 16;
        assert_ne!(k, key_of(false, 0x4, 1, &g, 0), "stride");
        assert_ne!(k, key_of(false, 0x4, 2, &[base[0], base[0]], 0), "geometries");
        assert_ne!(key_of(true, 0x4, 100, &[], 0x1000), key_of(true, 0x4, 101, &[], 0x1000), "instances");
    }

    #[test]
    fn a_box_geometry_is_not_read_as_triangles() {
        let boxes = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                AABBs: D3D12_RAYTRACING_GEOMETRY_AABBS_DESC {
                    AABBCount: 7,
                    AABBs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: 0x1000, StrideInBytes: 24 },
                },
            },
        };
        let k = key_of(false, 0x4, 1, &[boxes], 0).expect("boxes are memoised");
        assert_eq!(k.len(), 2 + 4);
        assert_eq!(key_of(false, 0x4, 1, &[triangles(0, 0, 0x1000, 0, 3)], 0).map(|k| k.len()), Some(2 + 5));
        let mut more = boxes;
        more.Anonymous.AABBs.AABBCount = 8;
        assert_ne!(Some(k), key_of(false, 0x4, 1, &[more], 0));
    }

    #[test]
    fn a_layout_of_pointers_is_not_memoised() {
        let g = [triangles(0, 0x2000, 0x3000, 30, 12)];
        let mut inputs = host_inputs(false, 0x4, 1, &g, 0);
        inputs.DescsLayout = D3D12_ELEMENTS_LAYOUT_ARRAY_OF_POINTERS;
        assert!(!prebuild_key(&inputs, &mut Vec::new()));
    }

    #[test]
    fn the_hash_takes_every_word() {
        assert_ne!(prebuild_hash(&[1, 2, 3]), prebuild_hash(&[1, 2, 4]));
        assert_ne!(prebuild_hash(&[1, 2]), prebuild_hash(&[1, 2, 0]));
    }
}

#[cfg(test)]
mod tlas_dedup_tests {
    use super::*;

    fn key() -> TopKey {
        TopKey {
            list: (7, 3),
            steps: 40,
            copy: 0x1000,
            at: 0x2_0000,
            count: 500,
            flags: 0x4,
            holds: 0x3000,
            array: 0x4000,
            bottoms: 99,
            block: 0x5000,
            gpu: 0x6_0000,
        }
    }

    #[test]
    fn no_record_is_no_repeat() {
        assert_eq!(top_repeat(None, &key(), |_| false, true), Repeat::No);
    }

    #[test]
    fn the_same_build_on_the_same_recording_is_identical() {
        let last = key();
        // The steps differ: the mark of the last build is what is asked.
        let now = TopKey { steps: 75, ..key() };
        let mut asked = None;
        let repeat = top_repeat(
            Some(&last),
            &now,
            |mark| {
                asked = Some(mark);
                false
            },
            true,
        );
        assert_eq!(repeat, Repeat::Identical);
        assert_eq!(asked, Some(40));
    }

    #[test]
    fn other_inputs_are_no_repeat() {
        let last = key();
        let others = [
            TopKey { copy: 0x1100, ..key() },
            TopKey { at: 0x2_0040, ..key() },
            TopKey { count: 501, ..key() },
            TopKey { flags: 0x5, ..key() },
            TopKey { holds: 0x3100, ..key() },
            TopKey { array: 0x4100, ..key() },
            TopKey { bottoms: 100, ..key() },
            TopKey { block: 0x5100, ..key() },
            TopKey { gpu: 0x6_0100, ..key() },
        ];
        for now in &others {
            assert_eq!(top_repeat(Some(&last), now, |_| false, true), Repeat::No, "{now:?}");
        }
    }

    #[test]
    fn what_may_have_written_the_bytes_leaves_it_only_the_same() {
        let last = key();
        // Another list, or the same after a reset: another number.
        assert_eq!(top_repeat(Some(&last), &TopKey { list: (8, 3), ..key() }, |_| false, true), Repeat::Same);
        // A title copy or host work between: another refresh epoch.
        assert_eq!(top_repeat(Some(&last), &TopKey { list: (7, 4), ..key() }, |_| false, true), Repeat::Same);
        // A shader write of the instances declared since.
        assert_eq!(top_repeat(Some(&last), &key(), |_| true, true), Repeat::Same);
        // Memory the card owns, or shader writes of the copy in flight.
        assert_eq!(top_repeat(Some(&last), &key(), |_| false, false), Repeat::Same);
    }
}

#[cfg(test)]
mod defer_record_tests {
    use super::*;

    /// `CAIPI_RT_DEFER_RECORD`: a call is recorded later only with the switch on, on a list whose
    /// calls are written down and that can take one now; a top level the dedup may pass over is
    /// recorded at the call (the dedup reads the list as translated up to it), a rehydrate never
    /// is for that reason.
    #[test]
    fn a_call_is_recorded_later_only_where_it_can_be() {
        use Recording::{Later, Now};
        assert_eq!(record_choice(false, true, true, false, false, false), Now(D_NOT_WRITTEN));
        assert_eq!(record_choice(true, false, false, false, false, false), Now(D_NOT_WRITTEN));
        assert_eq!(record_choice(true, true, false, false, false, false), Now(D_CLOSED));
        assert_eq!(record_choice(true, true, true, false, false, false), Later);
        assert_eq!(record_choice(true, true, true, false, false, true), Later);
        assert_eq!(record_choice(true, true, true, true, false, true), Now(D_DEDUP));
        assert_eq!(record_choice(true, true, true, true, false, false), Later);
        assert_eq!(record_choice(true, true, true, true, true, true), Later);
    }

    /// Recorded later, a step is kept, not run, in its order, and owns what it uses until it
    /// runs or is let go.
    #[test]
    fn steps_for_later_are_kept_in_order_and_own_what_they_use() {
        struct Owned(Arc<Mutex<Vec<u32>>>, u32);
        impl Drop for Owned {
            fn drop(&mut self) {
                self.0.lock().unwrap().push(self.1);
            }
        }
        let dropped = Arc::new(Mutex::new(Vec::new()));
        let mut rec = Rec::later();
        for k in 0..3 {
            let owned = Owned(dropped.clone(), k);
            rec.run(move |_| {
                let _ = &owned;
                panic!("not run while kept");
            });
        }
        assert_eq!(rec.later.len(), 3);
        assert!(dropped.lock().unwrap().is_empty(), "held by the steps");
        let later = Later {
            steps: rec.later,
            builds: None,
            reads: Vec::new(),
            retired: Vec::new(),
            built: vec![0x1000],
            passes: false,
        };
        drop(later);
        assert_eq!(*dropped.lock().unwrap(), [0, 1, 2]);
    }
}

/// `CAIPI_RT_TLAS_EVERY` and `CAIPI_RT_INSTANCE_CULL`: the plan, the phase, the instances' words,
/// the eye's space, the log of rewritten names, and the culling pass's source.
#[cfg(test)]
mod tlas_every_tests {
    use super::*;

    fn key(ids: Vec<[u32; 4]>, built: u64, writes: u64) -> KeptKey {
        let names = instance_ids(&ids.iter().map(|w| {
            let mut d = [0u32; 16];
            d[12..16].copy_from_slice(w);
            d
        }).collect::<Vec<_>>()).1;
        KeptKey { count: ids.len() as u32, ids, names, flags: 0x5, built, writes, dirty: false }
    }

    const A: [u32; 4] = [1 | 0xFF00_0000, 0, 0x1000, 0];
    const B: [u32; 4] = [2 | 0xFF00_0000, 4, 0x2000, 0];

    #[test]
    fn nothing_kept_builds() {
        assert_eq!(tlas_plan(None, &[A], 0x5, 1, 10, 3, false, 1, false), TlasPlan::Build(K_NONE));
    }

    #[test]
    fn the_same_instances_are_kept_until_their_frame() {
        let k = key(vec![A, B], 10, 7);
        // No bottom level written since: nothing recorded; one written: an update.
        assert_eq!(tlas_plan(Some(&k), &[A, B], 0x5, 2, 11, 3, false, 7, false), TlasPlan::Skip);
        assert_eq!(tlas_plan(Some(&k), &[A, B], 0x5, 2, 11, 3, false, 8, false), TlasPlan::Update);
        // A second build in the frame of the kept one is kept too, even on its phase.
        assert_eq!(tlas_plan(Some(&k), &[A, B], 0x5, 2, 10, 3, true, 8, false), TlasPlan::Update);
        // Its frame, or `every` frames old: built in full.
        assert_eq!(tlas_plan(Some(&k), &[A, B], 0x5, 2, 12, 3, true, 8, false), TlasPlan::Build(K_PHASE));
        assert_eq!(tlas_plan(Some(&k), &[A, B], 0x5, 2, 13, 3, false, 8, false), TlasPlan::Build(K_PHASE));
    }

    #[test]
    fn other_instances_or_a_rewritten_bottom_level_build() {
        let k = key(vec![A, B], 10, 7);
        // Another order (indices name other instances), another bottom level, InstanceID,
        // contribution, mask, count or flags.
        assert_eq!(tlas_plan(Some(&k), &[B, A], 0x5, 2, 11, 3, false, 7, false), TlasPlan::Build(K_CHANGED));
        let other = [A, [B[0], B[1], 0x3000, 0]];
        assert_eq!(tlas_plan(Some(&k), &other, 0x5, 2, 11, 3, false, 7, false), TlasPlan::Build(K_CHANGED));
        let id = [A, [B[0] + 1, B[1], B[2], B[3]]];
        assert_eq!(tlas_plan(Some(&k), &id, 0x5, 2, 11, 3, false, 7, false), TlasPlan::Build(K_CHANGED));
        let mask = [A, [B[0] & 0x00FF_FFFF, B[1], B[2], B[3]]];
        assert_eq!(tlas_plan(Some(&k), &mask, 0x5, 2, 11, 3, false, 7, false), TlasPlan::Build(K_CHANGED));
        let contribution = [A, [B[0], B[1] + 1, B[2], B[3]]];
        assert_eq!(tlas_plan(Some(&k), &contribution, 0x5, 2, 11, 3, false, 7, false), TlasPlan::Build(K_CHANGED));
        assert_eq!(tlas_plan(Some(&k), &[A], 0x5, 1, 11, 3, false, 7, false), TlasPlan::Build(K_CHANGED));
        assert_eq!(tlas_plan(Some(&k), &[A, B], 0x4, 2, 11, 3, false, 7, false), TlasPlan::Build(K_CHANGED));
        // A bottom level named rewritten or ended since, or written by the same call.
        let mut dirty = k.clone();
        dirty.dirty = true;
        assert_eq!(tlas_plan(Some(&dirty), &[A, B], 0x5, 2, 11, 3, false, 7, false), TlasPlan::Build(K_DIRTY));
        assert_eq!(tlas_plan(Some(&k), &[A, B], 0x5, 2, 11, 3, false, 7, true), TlasPlan::Build(K_DIRTY));
    }

    #[test]
    fn each_name_has_one_frame_in_every() {
        for every in 2..=4u64 {
            for dest in [0x1000u64, 0x7_2340_0000, 0xFFFF_FF00] {
                let hits = (100..100 + every).filter(|&f| tlas_phase(f, dest, every)).count();
                assert_eq!(hits, 1, "every {every}, {dest:#x}");
            }
        }
    }

    #[test]
    fn the_words_and_names_of_instances() {
        let mut d = vec![[0u32; 16]; 4];
        d[0][12..16].copy_from_slice(&[1, 2, 0x2000, 1]);
        d[1][12..16].copy_from_slice(&[3, 4, 0x1000, 0]);
        d[2][12..16].copy_from_slice(&[5, 6, 0x2000, 1]);
        d[3][12..16].copy_from_slice(&[7, 8, 0, 0]);
        let (ids, names) = instance_ids(&d);
        assert_eq!(ids, [[1, 2, 0x2000, 1], [3, 4, 0x1000, 0], [5, 6, 0x2000, 1], [7, 8, 0, 0]]);
        // Sorted, once each, none for an instance naming nothing.
        assert_eq!(names, [0x1000, 0x1_0000_2000]);
    }

    fn at(t: [f32; 3]) -> [u32; 16] {
        let mut d = [0u32; 16];
        d[3] = t[0].to_bits();
        d[7] = t[1].to_bits();
        d[11] = t[2].to_bits();
        d[14] = 0x1000;
        d
    }

    #[test]
    fn the_eye_is_the_camera_or_the_origin_of_a_camera_space() {
        let camera = [5000.0, -3000.0, 40.0];
        // Instances around the camera: the world's space.
        let world: Vec<[u32; 16]> = (0..100).map(|i| at([5000.0 + i as f32, -3000.0, 40.0 - i as f32])).collect();
        assert_eq!(eye_in_space(camera, &world), camera);
        // Around the origin, the camera far from it: the camera's space.
        let relative: Vec<[u32; 16]> = (0..100).map(|i| at([i as f32 - 50.0, 3.0, 10.0])).collect();
        assert_eq!(eye_in_space(camera, &relative), [0.0; 3]);
        // Nothing named, or no finite translation: the camera.
        assert_eq!(eye_in_space(camera, &[[0u32; 16]]), camera);
        assert_eq!(eye_in_space(camera, &[at([f32::NAN, 0.0, 0.0])]), camera);
    }

    #[test]
    fn the_log_tells_a_name_rewritten_since() {
        let seq = kept_seq();
        {
            let mut log = kept_log();
            log.0 += 2;
            log.1.push_back(0x5000);
            log.1.push_back(0x6000);
        }
        assert!(rewritten_since(seq, &[0x1000, 0x6000]));
        assert!(!rewritten_since(seq, &[0x1000, 0x7000]));
        assert!(!rewritten_since(seq + 2, &[0x5000, 0x6000]));
        // More since than the log keeps: rewritten.
        assert!(rewritten_since(seq.saturating_sub(KEPT_LOG_MOST as u64 + 10), &[0x9999]) || seq < 10);
    }

    /// The culling pass compiles as our passes are compiled (FXC, `cs_5_1`).
    #[test]
    fn the_cull_pass_compiles() {
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: the source and names live through the call; out pointers ours.
        let compiled = unsafe {
            D3DCompile(
                INSTANCES_CULL.as_ptr().cast(),
                INSTANCES_CULL.len(),
                PCSTR::null(),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        let text = errors.map(|e| {
            // SAFETY: the blob's own bytes.
            let b = unsafe { std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize()) };
            String::from_utf8_lossy(b).into_owned()
        });
        assert!(compiled.is_ok() && code.is_some(), "{}", text.unwrap_or_default());
    }
}
