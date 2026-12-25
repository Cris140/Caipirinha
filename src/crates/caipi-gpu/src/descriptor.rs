//! Descriptor heaps: zeroed memory, with handles that are plain addresses
//! (CPU and GPU alike, as on the console).
//!
//! Descriptor sizes: views 32 bytes and samplers 16, the size of RDNA 2's
//! image and sampler descriptors, so a title that copies descriptors itself
//! moves whole ones. Render target and depth views are ours alone; 128 bytes
//! leaves room for whatever stride a title assumes.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::object::{self, DESCRIPTOR_HEAP, E_INVALIDARG, HRESULT, Iid, Object, Table, This, guid};
use crate::resource::{Memory, PAGEABLE_IIDS};

pub(crate) mod host;
#[cfg(test)]
mod read_tests;
pub(crate) mod stage;

/// Offline translation as on a host whose view heap ends in the null slot
/// `null_slot`: the translator gets the two clamps the game sets from its
/// heap (`host::probe_view_limit`), the heap's null slot and the end of the
/// title's slots.
pub fn translate_as_host(null_slot: u32) {
    caipi_shader::emit::set_view_heap_limit(null_slot);
    caipi_shader::emit::set_view_title_limit(host::title_end(null_slot.saturating_add(1)));
}

const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x8efb471d,
        0x616c,
        0x4f49,
        [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct HeapDesc {
    kind: u32,
    count: u32,
    flags: u32,
    nodes: u32,
}

/// Newer titles (the title) pass the description followed by
/// memory of their own for the descriptors: an address and its size in
/// bytes, or a null address to have the heap allocate (inferred from the
/// title's call sites; older titles pass the plain description).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Placement {
    address: u64,
    size: u64,
}

#[repr(C)]
pub(crate) struct Heap {
    object: Object,
    desc: HeapDesc,
    /// The first descriptor: in `memory`, or in the title's own memory.
    pub(crate) start: u64,
    memory: Option<Memory>,
    /// Shader-visible view and sampler heaps get a host heap with the same
    /// descriptor order when a draw first uses them (decision 0007, step
    /// 3); slots written before wait in `pending`.
    host: std::sync::OnceLock<Option<host::HostHeap>>,
    pending: std::sync::Mutex<Vec<u32>>,
}

pub(crate) fn heap<'a>(this: This) -> &'a Heap {
    // SAFETY: called from descriptor heap methods only.
    unsafe { &*this.cast::<Heap>() }
}

impl Heap {
    /// Whether this is a sampler heap.
    pub(crate) fn samplers(&self) -> bool {
        self.desc.kind == SAMPLERS
    }

    /// The host heap, made on first use from what the title wrote so far.
    /// Made late because a host view heap the size of the title's
    /// costs over 100 MB of commit, which its boot needs for its page pool.
    pub(crate) fn host(&self) -> Option<&host::HostHeap> {
        if let Some(h) = self.host.get() {
            return h.as_ref();
        }
        if self.desc.flags & SHADER_VISIBLE == 0 || !matches!(self.desc.kind, VIEWS_KIND | SAMPLERS)
        {
            return None;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        // A recorder can take the fast path as soon as the OnceLock is
        // initialized. Publish only after replaying the queued writes.
        self.host
            .get_or_init(|| {
                let step = u64::from(increment(self.desc.kind)?);
                let h = host::HostHeap::new(self.samplers(), self.desc.count)?;
                for i in pending.drain(..) {
                    h.mirror(i, self.start + u64::from(i) * step, false);
                }
                Some(h)
            })
            .as_ref()
    }

    /// The handle of descriptor `index` of this heap.
    #[inline]
    pub(crate) fn handle(&self, index: u32) -> Option<u64> {
        let shift = increment_shift(self.desc.kind)?;
        (index < self.desc.count).then(|| self.start + (u64::from(index) << shift))
    }

    /// The descriptor index of `handle` in this heap, if it lies in it.
    /// Every step is a power of two ([`increment_shift`]), so a shift, not a
    /// 64-bit divide.
    #[inline]
    pub(crate) fn index(&self, handle: u64) -> Option<u32> {
        let shift = increment_shift(self.desc.kind)?;
        let at = handle.checked_sub(self.start)?;
        let index = at >> shift;
        (index < u64::from(self.desc.count)).then_some(index as u32)
    }

    /// The handle past this heap's last descriptor (its start for a kind
    /// with no step, where [`Heap::index`] finds none). A handle at or past
    /// the start lies in the heap exactly when it is below this: for
    /// integers, floor((handle - start) / step) < count is
    /// handle - start < step * count. A run of handles from one that lies in
    /// the heap is so tested with no division.
    #[inline]
    pub(crate) fn end(&self) -> u64 {
        increment_shift(self.desc.kind).map_or(self.start, |shift| self.start + (u64::from(self.desc.count) << shift))
    }
}

const VIEWS_KIND: u32 = 0;
const SAMPLERS: u32 = 1;
const SHADER_VISIBLE: u32 = 1;

#[cfg(test)]
pub(crate) fn test_view_heap() -> Box<Heap> {
    Box::new(Heap { object: Object::new(&FUNCTIONS),
        desc: HeapDesc { kind: VIEWS_KIND, count: 32, flags: SHADER_VISIBLE, nodes: 0 },
        start: 0, memory: None, host: Default::default(), pending: Default::default() })
}

/// Shader-visible heaps by address range, for mirroring descriptor writes:
/// start, end, heap. Changed when a heap is made or dropped, and held by
/// [`release_dynamic`] over its use of one.
static SHADER_HEAPS: std::sync::RwLock<Vec<(u64, u64, usize)>> = std::sync::RwLock::new(Vec::new());

/// [`SHADER_HEAPS`] as of its last change, for [`shader_slot`]: every
/// recording thread asks at every descriptor the title writes, and a lock's
/// count, even one only read, is a line of memory they pass between them. A
/// list is published whole and stays for the run (a reader may be in it):
/// one for each heap made or dropped, a few a run. A reader in an older
/// list may find a heap dropped since, where the lock had the drop wait for
/// it: only for a descriptor the title writes into a heap it is releasing,
/// whose callers used the heap past the lock as well.
static SHADER_HEAPS_READ: std::sync::atomic::AtomicPtr<Vec<(u64, u64, usize)>> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// Changes [`SHADER_HEAPS`] by `f` and publishes it.
fn shader_heaps_change(f: impl FnOnce(&mut Vec<(u64, u64, usize)>)) {
    let mut heaps = SHADER_HEAPS.write().unwrap_or_else(|e| e.into_inner());
    f(&mut heaps);
    let read = Box::leak(Box::new(heaps.clone()));
    SHADER_HEAPS_READ.store(read, std::sync::atomic::Ordering::Release);
}

/// The shader-visible heap holding `handle`, and the descriptor's index.
fn shader_slot<'a>(handle: u64) -> Option<(&'a Heap, u32)> {
    // SAFETY: null, or a list published for the run.
    let heaps = unsafe { SHADER_HEAPS_READ.load(std::sync::atomic::Ordering::Acquire).as_ref() }?;
    let &(_, _, at) = heaps
        .iter()
        .find(|&&(start, end, _)| (start..end).contains(&handle))?;
    // SAFETY: a heap is in the list until it is dropped, and the title
    // writes no descriptor into a heap it is releasing ([`SHADER_HEAPS_READ`]).
    let heap = unsafe { &*(at as *const Heap) };
    Some((heap, heap.index(handle)?))
}

/// Makes the host descriptors for `count` contiguous slots starting at `dst`
/// (each `step` bytes), resolving the shader-visible heap and its host heap
/// once instead of once per slot.
fn mirror_range(dst: u64, count: u32, step: u64, by: host::By) {
    if count == 0 {
        return;
    }
    // SAFETY: null, or a list published for the run.
    let Some(heaps) =
        (unsafe { SHADER_HEAPS_READ.load(std::sync::atomic::Ordering::Acquire).as_ref() })
    else {
        return;
    };
    let last = dst.saturating_add(u64::from(count - 1).saturating_mul(step));
    let Some(&(_, end, at)) = heaps
        .iter()
        .find(|&&(start, end, _)| start <= last && dst < end)
    else {
        return;
    };
    // SAFETY: a heap is in the list until it is dropped, and the title
    // writes no descriptor into a heap it is releasing ([`SHADER_HEAPS_READ`]).
    let heap = unsafe { &*(at as *const Heap) };
    // A range that starts below the heap (no index for `dst`) and runs into
    // it is mirrored slot by slot, as main does.
    let Some(first_index) = heap.index(dst) else {
        for i in 0..u64::from(count) {
            mirror(dst + i * step, by);
        }
        return;
    };
    let expected_step = u64::from(increment(heap.desc.kind).unwrap_or(0));
    if expected_step != step
        || last >= end
        || u64::from(first_index) + u64::from(count) > u64::from(heap.desc.count)
    {
        for i in 0..u64::from(count) {
            mirror(dst + i * step, by);
        }
        return;
    }
    if let Some(host) = heap.host.get() {
        if let Some(host) = host {
            for i in 0..count {
                host.mirror_by(first_index + i, dst + u64::from(i) * step, by);
            }
        }
        return;
    }
    let mut pending = heap.pending.lock().unwrap_or_else(|e| e.into_inner());
    match heap.host.get() {
        None => pending.extend(first_index..first_index + count),
        Some(host) => {
            drop(pending);
            if let Some(host) = host {
                for i in 0..count {
                    host.mirror_by(first_index + i, dst + u64::from(i) * step, by);
                }
            }
        }
    }
}

/// Makes the host descriptor for what the title wrote at `handle`, if it
/// is in a shader-visible heap.
fn mirror(handle: u64, by: host::By) {
    let Some((heap, index)) = shader_slot(handle) else {
        return;
    };
    // The host heap is there (it is published once, after the writes that
    // waited were replayed, [`Heap::host`]): nothing waits, and the lock
    // over the waiting writes is not taken.
    if let Some(host) = heap.host.get() {
        if let Some(host) = host {
            host.mirror_by(index, handle, by);
        }
        return;
    }
    let mut pending = heap.pending.lock().unwrap_or_else(|e| e.into_inner());
    match heap.host.get() {
        None => pending.push(index),
        Some(host) => {
            drop(pending);
            if let Some(host) = host {
                host.mirror_by(index, handle, by);
            }
        }
    }
}

/// Makes the host slot for the record at `handle` now, inside a
/// submission's drain (`crate::texevents`: after the copy of what it shows
/// is submitted, or once a slot held on what it showed may show it, or its
/// hold ended), or, on the thread that does it, as `crate::slotfree` gives
/// a freed slot back to the title's pool
/// (`crate::texevents::slot_returning`: its record names no view, and the
/// slot is made null).
pub(crate) fn mirror_now(handle: u64) {
    mirror(handle, host::By::Drain);
}

/// The title is about to give the view slot at `handle` back to its pool
/// of single views (`desc_view_pool_free`), which has not run yet: what the
/// slot showed of the texture registry is over (`crate::texevents`
/// `slot_freed`), told before the free because the pool gives the slot to
/// the next view made on any thread.
pub fn view_slot_freeing(handle: u64) {
    crate::texevents::slot_freed(handle);
}

/// The title gave the view slot at `handle` back to its pool of single
/// views (`desc_view_pool_free`), with no device call, and the first word
/// of the slot's record, where our tag is, was cleared for it
/// (`crate::slotfree`, which holds the slot back from the pool and lets the
/// title's function store the free list's link there later). The record
/// names no view from there on ([`view`]), and this is the only word of
/// it. Counted; and unless the slot waits in `crate::slotfree` with
/// `CAIPI_HEAP_SLOT_GUARD` on, what keeps, from pass to pass, what a slot
/// holding a buffer view reads (`crate::draw`'s pass over the buffer views
/// shaders pick by index) is told the slot changed. A slot that waits keeps
/// its host descriptor and stride entry for the lists in flight, and is told
/// at [`view_slot_returning`].
pub fn view_slot_freed(handle: u64) {
    if let Some((heap, index)) = shader_slot(handle)
        && let Some(Some(host)) = heap.host.get()
    {
        let held = caipi_shader::emit::heap_slot_guard() && crate::slotfree::active();
        host.buffer_slot_freed(index, !held);
    }
}

/// `crate::slotfree` is about to give the view slot at `handle` back to
/// the title's pool: a host slot that still holds a host resource (and with
/// `CAIPI_HEAP_SLOT_GUARD` on, one that shows a view made from a record, or
/// is among the slots of buffer views, held while it waited) is made from
/// its record, which names no view (null), and lets the resource go.
/// The lists that could pick the slot by an index have run by then, which
/// is all the slot held the resource for, and no view is written in it
/// until the pool has it again. A slot that showed a texture of
/// `crate::texevents`' registry was made so just before
/// (`crate::texevents::slot_returning`); this is for every other: without
/// it a slot that showed a texture object held it until the pool handed the
/// slot out again. The title releases every render-size target at a change
/// of its settings and makes the new ones while the old slots still wait
/// here, so in other slots, and the old targets' memory stayed.
pub(crate) fn view_slot_returning(handle: u64) {
    if let Some((heap, index)) = shader_slot(handle)
        && let Some(Some(host)) = heap.host.get()
        && (host.keeps(index)
            || (caipi_shader::emit::heap_slot_guard() && (host.is_made(index) || host.is_buffer_slot(index))))
    {
        mirror_now(handle);
    }
}

/// Makes the host slot for the record at `handle` again, whatever it was
/// made from (`crate::rt`: a structure view whose top level was built
/// since; a submission's drain: a slot that shows a loaded handle whose
/// levels it sent), as `by` makes it.
pub(crate) fn remake(handle: u64, by: host::By) {
    let Some((heap, index)) = shader_slot(handle) else {
        return;
    };
    if let Some(Some(host)) = heap.host.get() {
        host.remake(index, handle, by);
    }
}

/// The title address of the top level that the structure view at `handle`
/// names, if a shader-visible heap holds one there.
pub(crate) fn structure_view_at(handle: u64) -> Option<u64> {
    shader_slot(handle)?;
    view(handle).as_ref().and_then(structure_address)
}

/// The title address of the top level a structure view (a shader view of
/// dimension 11, `D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE`)
/// names: description words 4 and 5.
pub(crate) fn structure_address(view: &View) -> Option<u64> {
    match view {
        View::Shader(_, Some(d)) if d[1] == 11 => Some(u64::from(d[4]) | u64::from(d[5]) << 32),
        _ => None,
    }
}

/// Makes the host slot behind `handle` null if it shows `texture`, a
/// texture whose memory the title released, at the end of the slot's
/// linger (`crate::texevents::lingered`), and the linger is still over
/// (`host::HostHeap::unmake_shown`). True if it did.
pub(crate) fn unmake_shown(handle: u64, texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource) -> bool {
    let Some((heap, index)) = shader_slot(handle) else {
        return false;
    };
    match heap.host.get() {
        Some(Some(host)) => host.unmake_shown(index, handle, texture),
        _ => false,
    }
}

/// Gives back dynamic slots of the host heap behind the title heap at
/// `heap`, if that heap still exists.
pub(crate) fn release_dynamic(heap: usize, first: u32, n: u32) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    if heaps.iter().any(|&(_, _, h)| h == heap)
        // SAFETY: registered heaps are live (removed when dropped).
        && let Some(Some(host)) = unsafe { &*(heap as *const Heap) }.host.get()
    {
        host.release(first, n);
    }
}

impl Drop for Heap {
    fn drop(&mut self) {
        let at = std::ptr::from_ref::<Heap>(self) as usize;
        shader_heaps_change(|heaps| heaps.retain(|&(_, _, h)| h != at));
        // Both caches are keyed by the HostHeap's address, which a later
        // Box<Heap> may reuse. Drop them before this heap's fields go.
        if let Some(Some(host)) = self.host.get() {
            crate::draw::forget_heap(host);
            crate::memory::forget_heap(host);
        }
    }
}

/// Log2 of [`increment`], by heap type: every step is a power of two (32,
/// 16, 128, 128), so [`Heap::index`] shifts where it divided.
#[inline]
fn increment_shift(kind: u32) -> Option<u32> {
    [5, 4, 7, 7].get(kind as usize).copied()
}

/// Bytes per descriptor, by heap type (views, samplers, render targets,
/// depth).
#[inline]
fn increment(kind: u32) -> Option<u32> {
    increment_shift(kind).map(|shift| 1u32 << shift)
}

/// Device method.
pub(crate) extern "system" fn increment_size(_: This, kind: u32) -> u32 {
    increment(kind).unwrap_or(0)
}

/// What our render target views hold: the resource and the view
/// description, turned into a host view when a command uses them.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct RtvRecord {
    tag: u32,
    described: u32,
    pub(crate) resource: This,
    desc: [u32; 6],
}
// SAFETY: plain words; `resource` is a title object's address, never
// followed through the record itself (a draw state keeps the records of
// the targets it set, and spare states are shared between threads).
unsafe impl Send for RtvRecord {}
const RTV_TAG: u32 = u32::from_le_bytes(*b"vRTV");
const _: () = assert!(size_of::<RtvRecord>() <= 112);

impl RtvRecord {
    /// The view description in the host's type (the same layout).
    pub(crate) fn desc(
        &self,
    ) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_RENDER_TARGET_VIEW_DESC> {
        const TEXTURE_2D: u32 = 4;
        self.host_desc(TEXTURE_2D)
    }

    /// The depth view description in the host's type (the same layout).
    pub(crate) fn depth_desc(
        &self,
    ) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VIEW_DESC> {
        const TEXTURE_2D: u32 = 3;
        self.host_desc(TEXTURE_2D)
    }

    /// The description words as a host type, the format as the host has it.
    /// Without one, a typeless host copy gets a 2D view (`dimension`) in
    /// the title's format, which the host needs spelled out.
    fn host_desc<T>(&self, dimension: u32) -> Option<T> {
        assert!(size_of::<T>() <= size_of::<[u32; 6]>());
        let mut words = if self.described != 0 {
            self.desc
        } else {
            [
                crate::resource::view_format(self.resource)?,
                dimension,
                0,
                0,
                0,
                0,
            ]
        };
        // A target or depth view: of a target, in its stand-in format.
        words[0] = crate::resource::target_format(crate::resource::pc_format(words[0]));
        // SAFETY: both host view descriptions are 24 bytes in this layout.
        Some(unsafe { (&raw const words).cast::<T>().read_unaligned() })
    }
}

/// Device method: records the view at `handle` (descriptor memory).
pub(crate) extern "system" fn create_rtv(
    _: This,
    resource: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    if handle == 0 {
        return;
    }
    // SAFETY: the title passes a description or null.
    let described = unsafe { desc.as_ref() };
    let record = RtvRecord {
        tag: RTV_TAG,
        described: u32::from(described.is_some()),
        resource,
        desc: described.copied().unwrap_or_default(),
    };
    // SAFETY: the handle is a descriptor slot, at least 112 bytes.
    unsafe { (handle as *mut RtvRecord).write_unaligned(record) };
}

/// Device method: a depth view, recorded as render target views are.
pub(crate) extern "system" fn create_dsv(
    this: This,
    resource: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    create_rtv(this, resource, desc, handle);
    if handle != 0 {
        // SAFETY: just written by `create_rtv`.
        unsafe { (handle as *mut u32).write_unaligned(DSV_TAG) };
    }
}
const DSV_TAG: u32 = u32::from_le_bytes(*b"vDSV");

/// A shader view or sampler as the title described it (descriptions in the
/// host's layout, kept as words), for the host to build its own from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum View {
    /// Constant buffer: GPU address and size.
    Constant(u64, u32),
    /// Shader resource: resource, description (none: the resource's own).
    Shader(usize, Option<[u32; 10]>),
    /// Unordered access: resource, counter resource, description.
    Unordered(usize, usize, Option<[u32; 10]>),
    Sampler([u32; 13]),
    /// The console's own sampler description: flags, filters per axis,
    /// addressing, LOD and anisotropy settings, border color, then
    /// console-only tuning words.
    ConsoleSampler([u32; 27]),
    /// A view of memory without a resource object: whether it is unordered
    /// access, the resource description, then the view's (the plain one
    /// followed by the memory address and console fields).
    Placed(bool, [u32; 14], [u32; 16]),
}

impl View {
    /// Whether the view reads buffer memory (constant buffers, buffer views
    /// of resources or of memory): such views get host slots only for
    /// draws. So does an unordered-access view of a texture the title
    /// placed, which gets no host view on any path (`host::make`).
    pub(crate) fn is_buffer(&self) -> bool {
        const BUFFER: u32 = 1;
        match self {
            // A shader view of a texture the title placed has its host
            // texture whenever its record is there: the registry's
            // (`crate::texevents`), or the texture of the object at its
            // memory (`host::placed_texture`), whose bytes come at that
            // object's statements or from the card. Its slot is made at
            // the write.
            View::Placed(unordered, resource, _) => *unordered || resource[0] == BUFFER,
            View::Constant(..) => true,
            View::Shader(r, _) | View::Unordered(r, _, _) => {
                crate::resource::buffer_bytes(*r as This).is_some()
            }
            View::Sampler(_) | View::ConsoleSampler(_) => false,
        }
    }
}

/// Every distinct view in use; a descriptor holds a tag, an index into it
/// and the entry's generation, which survive titles copying descriptors as
/// bytes. A view of a resource lives as long as the resource: when the
/// title releases it, its entries are freed for reuse under a new
/// generation, so descriptors (and host slots made from them) naming the
/// old one go stale instead of naming whatever is made at the same address
/// next.
///
/// Views without a resource object have nothing that releases them, and a
/// title copies descriptors as bytes, so nothing says when the last
/// descriptor naming an entry is gone: such entries were kept for the run.
/// The title writes some 14,000 constant buffer views a frame,
/// each at the address its constants have that frame: 2,450,139 entries
/// after four minutes of play, 1,047 MB with the index, and 11,000 more
/// every second. So the two kinds that carry an address are not
/// entries any more: their records name them whole ([`constant_words`],
/// [`placed_words`]), and the table holds only what is bounded: views of
/// resource objects (freed with the resource), samplers (as many as there
/// are sampler states), and the shapes of placed views (their descriptions
/// without the address: as many as the title has kinds of textures and
/// sizes of buffers, however often it moves them).
struct Views {
    /// Each entry's view and generation.
    list: Vec<(View, u32)>,
    index: std::collections::BTreeMap<View, u32>,
    /// Entries naming each resource.
    by_resource: std::collections::BTreeMap<usize, Vec<u32>>,
    free: Vec<u32>,
    /// Table entries of views with no resource, oldest first
    /// ([`Views::entry`]). A placed view that no longer fits in a record
    /// becomes one of these, and nothing else ever frees it.
    ownerless: std::collections::VecDeque<(u32, u32)>,
    /// One bit an entry: an entry of [`Views::ownerless`] asked for again
    /// since it was queued or last passed over (CLOCK second-chance).
    /// Atomic so `words_for` can mark hits under `VIEWS.read()`.
    asked_again: Vec<std::sync::atomic::AtomicU64>,
    /// How many shapes of views of placed memory there are
    /// ([`SHAPE_PAGES`]; the number of each: [`SHAPE_INDEX`]).
    shapes: usize,
}

static VIEWS: std::sync::RwLock<Views> = std::sync::RwLock::new(Views {
    list: Vec::new(),
    index: std::collections::BTreeMap::new(),
    by_resource: std::collections::BTreeMap::new(),
    free: Vec::new(),
    ownerless: std::collections::VecDeque::new(),
    asked_again: Vec::new(),
    shapes: 0,
});
const VIEW_TAG: u32 = u32::from_le_bytes(*b"vVIE");

/// A record is the tag and two words, `i` and `generation` (the host keeps
/// them as one 64-bit key per slot). The top two bits of `generation` say
/// what the other 62 bits are: 0, entry `i` of the table at that
/// generation; [`CONSTANT`], a constant buffer view, whole; [`PLACED`], a
/// view of placed memory: its address and the number of its shape; [`MIP`],
/// a view of a mip handle (`crate::mips`): the handle's generation and
/// index ([`crate::mips::RECORD_BITS`], in the place of the address) and
/// the number of its shape.
const KIND_SHIFT: u32 = 30;
/// Table generations stay below the kind bits (and above 0).
const GENERATIONS: u32 = (1 << KIND_SHIFT) - 1;
const CONSTANT: u32 = 1;
const PLACED: u32 = 2;
const MIP: u32 = 3;
/// Bits of a constant buffer view's address in its record: any address a
/// program can have. The 15 bits above them are its size.
const CONSTANT_ADDRESS_BITS: u32 = 47;
/// Bits of a placed view's address in its record: placed memory is title
/// memory, which lies below 1 TiB. The 22 bits above them number its shape.
const PLACED_ADDRESS_BITS: u32 = 40;
const SHAPES: usize = 1 << (62 - PLACED_ADDRESS_BITS);

/// A view of placed memory without its address: whether it is unordered
/// access, the resource description, and the view's words but the two that
/// hold the address (10 and 11).
type Shape = (bool, [u32; 14], [u32; 14]);

/// The shapes by number, in pages made as the numbers reach them. A shape
/// is written once, under [`VIEWS`]' lock, before any record names its
/// number, and stays: a record's shape is read with no lock ([`shape_at`]).
static SHAPE_PAGES: [std::sync::OnceLock<Box<[std::sync::OnceLock<Shape>]>>; SHAPES / SHAPE_PAGE] =
    [const { std::sync::OnceLock::new() }; SHAPES / SHAPE_PAGE];
const SHAPE_PAGE: usize = 1 << 10;

/// The shape numbered `n`.
fn shape_at(n: usize) -> Option<&'static Shape> {
    SHAPE_PAGES.get(n / SHAPE_PAGE)?.get()?.get(n % SHAPE_PAGE)?.get()
}

/// The shapes' numbers by their words' hash ([`shape_hash`]), read with no
/// lock: at the place a hash begins and the places after it, a shape's
/// number and one; 0 ends the search. A place is stored once, under
/// [`VIEWS`]' lock, after its shape is in its page. Twice as many places as
/// shapes, so a search ends. (The shapes are as many as the title has sizes
/// of buffers bound by address, hundreds of thousands in a session, and a
/// thread's own list holds few of them: what it does not hold is found
/// here, without the lock every recording thread would wait for.)
static SHAPE_INDEX: [std::sync::atomic::AtomicU32; SHAPES * 2] =
    [const { std::sync::atomic::AtomicU32::new(0) }; SHAPES * 2];

/// A shape's hash: its low bits place it in a thread's [`SHAPE_NUMBERS`],
/// its high bits in [`SHAPE_INDEX`].
///
/// Four words a step, by a multiplication whose halves are folded together
/// (as wyhash): the title's recording threads hash tens of thousands of
/// shapes a frame.
fn shape_hash(shape: &Shape) -> u64 {
    let fold = |a: u64, b: u64| {
        let wide = u128::from(a) * u128::from(b);
        wide as u64 ^ (wide >> 64) as u64
    };
    let two = |w: &[u32]| u64::from(w[0]) | u64::from(w[1]) << 32;
    let mut h = 0x9E37_79B9_7F4A_7C15 ^ u64::from(shape.0);
    for (a, b) in shape.1.chunks_exact(2).zip(shape.2.chunks_exact(2)) {
        h = fold(h ^ two(a), two(b) ^ 0xE703_7ED1_A0B4_28DB);
    }
    fold(h ^ 0x8EBC_6AF0_9C88_C6E3, 0x5899_65CC_7537_4CC3)
}

/// The number of `shape`, whose hash is `h`, from [`SHAPE_INDEX`]; the
/// place for its number if it has none.
fn shape_indexed(shape: &Shape, h: u64) -> Result<u32, usize> {
    const _: () = assert!((SHAPES * 2).is_power_of_two());
    let mut at = (h >> (64 - (SHAPES * 2).trailing_zeros())) as usize;
    loop {
        match SHAPE_INDEX[at].load(std::sync::atomic::Ordering::Acquire) {
            0 => return Err(at),
            n if shape_at(n as usize - 1) == Some(shape) => return Ok(n - 1),
            _ => at = (at + 1) % (SHAPES * 2),
        }
    }
}

/// Sets in a thread's 2-way LRU [`SHAPE_NUMBERS`] cache.
const SHAPE_NUMBERS_SETS: usize = 1 << 8;

/// A thread's 2-way LRU cache of shapes' numbers. What is looked at first is
/// apart from the shapes: a look reads the set's hashes and then the one
/// shape it compares, two lines of memory, and moves none.
struct ShapeNumbers {
    sets: Vec<ShapeSet>,
    ways: Vec<[KeptShape; 2]>,
}

#[derive(Clone, Copy, Default)]
struct ShapeSet {
    /// Each way's hash with [`SHAPE_KEPT`]; 0: it holds none.
    hashes: [u64; 2],
    /// The way asked for last: the other makes room.
    last: u8,
}

/// Set in every hash a [`ShapeSet`] keeps (the bit places no shape in a
/// set, and the shapes are compared).
const SHAPE_KEPT: u64 = 1 << 63;

#[derive(Clone, Copy)]
#[repr(align(64))]
struct KeptShape {
    shape: Shape,
    number: u32,
}

impl ShapeNumbers {
    fn get(&mut self, shape: &Shape, h: u64) -> Option<u32> {
        let at = h as usize & (SHAPE_NUMBERS_SETS - 1);
        let set = self.sets.get_mut(at)?;
        for way in 0..2 {
            if set.hashes[way] == h | SHAPE_KEPT {
                let kept = &self.ways[at][way];
                if kept.shape == *shape {
                    set.last = way as u8;
                    return Some(kept.number);
                }
            }
        }
        None
    }

    fn keep(&mut self, shape: Shape, h: u64, number: u32) {
        if self.sets.is_empty() {
            let none = KeptShape { shape: (false, [0; 14], [0; 14]), number: 0 };
            self.sets.resize(SHAPE_NUMBERS_SETS, ShapeSet::default());
            self.ways.resize(SHAPE_NUMBERS_SETS, [none; 2]);
        }
        let at = h as usize & (SHAPE_NUMBERS_SETS - 1);
        let set = &mut self.sets[at];
        let way = usize::from(set.last == 0);
        self.ways[at][way] = KeptShape { shape, number };
        set.hashes[way] = h | SHAPE_KEPT;
        set.last = way as u8;
    }
}

/// Shapes numbered, by where the number was had: the thread's own list,
/// [`SHAPE_INDEX`], under [`VIEWS`]' lock (diagnostics builds).
#[cfg(feature = "diagnostics")]
static SHAPES_NUMBERED: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The report's line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn shapes_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let [own, indexed, locked] = [0, 1, 2].map(|i| SHAPES_NUMBERED[i].swap(0, Relaxed) as f64 / frames);
    tracing::debug!(
        "  placed views' shapes numbered per frame: {own:.0} from the thread's own list, {indexed:.0} from the index, \
         {locked:.1} under the views' lock"
    );
}

thread_local! {
    /// 2-way LRU cache of placed-view shapes' numbers per thread: repeated
    /// creates of placed views mostly find it here, with no lock.
    static SHAPE_NUMBERS: std::cell::RefCell<ShapeNumbers> =
        const { std::cell::RefCell::new(ShapeNumbers { sets: Vec::new(), ways: Vec::new() }) };
}

/// The number of `shape` ([`Views::shape`]): from the thread's own 2-way LRU
/// cache where it is there, else from [`SHAPE_INDEX`], and under [`VIEWS`]'
/// lock only for a shape that has none yet.
fn shape_number(shape: Shape) -> Option<u32> {
    #[cfg(feature = "diagnostics")]
    let had = |by: usize| SHAPES_NUMBERED[by].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let h = shape_hash(&shape);
    let known = SHAPE_NUMBERS.with_borrow_mut(|kept| kept.get(&shape, h));
    if known.is_some() {
        #[cfg(feature = "diagnostics")]
        had(0);
        return known;
    }
    let n = match shape_indexed(&shape, h) {
        Ok(n) => {
            #[cfg(feature = "diagnostics")]
            had(1);
            n
        }
        Err(_) => {
            #[cfg(feature = "diagnostics")]
            had(2);
            VIEWS.write().unwrap_or_else(|e| e.into_inner()).shape(shape, h)?
        }
    };
    SHAPE_NUMBERS.with_borrow_mut(|kept| kept.keep(shape, h, n));
    Some(n)
}

/// Views named whole in their records since the start: constant buffer
/// views, views of placed memory (for the memory line of a diagnostics
/// build; the title's recording threads name tens of thousands a frame,
/// and a count all of them write is a line of memory they pass between
/// them).
#[cfg(feature = "diagnostics")]
static NAMED_WHOLE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The two record words of the 62 bits `payload` of kind `kind`.
fn kind_words(kind: u32, payload: u64) -> [u32; 2] {
    [payload as u32, kind << KIND_SHIFT | (payload >> 32) as u32]
}

/// The 62 bits two record words carry beside their kind.
fn payload(i: u32, generation: u32) -> u64 {
    u64::from(generation & GENERATIONS) << 32 | u64::from(i)
}

/// The record words that name the constant buffer view of `size` bytes at
/// `address` whole; `None` if they cannot: an address past 47 bits, or a
/// size of 16 KiB or more that is no multiple of 256 or reaches 4 MiB (the
/// size has 15 bits: bytes below 16 KiB, else units of 256 bytes). Such a
/// view is a table entry.
fn constant_words(address: u64, size: u32) -> Option<[u32; 2]> {
    if address >> CONSTANT_ADDRESS_BITS != 0 {
        return None;
    }
    let code = if size < 1 << 14 {
        u64::from(size)
    } else if size.is_multiple_of(256) && size >> 8 < 1 << 14 {
        1 << 14 | u64::from(size >> 8)
    } else {
        return None;
    };
    Some(kind_words(CONSTANT, code << CONSTANT_ADDRESS_BITS | address))
}

/// The constant buffer view [`constant_words`] named.
fn constant_of(i: u32, generation: u32) -> View {
    let payload = payload(i, generation);
    let size = constant_size((payload >> CONSTANT_ADDRESS_BITS) as u32);
    View::Constant(payload & ((1 << CONSTANT_ADDRESS_BITS) - 1), size)
}

/// The size in bytes the 15 bits `code` of a constant view's record say
/// ([`constant_words`]).
#[inline]
pub(crate) fn constant_size(code: u32) -> u32 {
    if code >> 14 == 0 { code } else { (code & 0x3fff) << 8 }
}

/// Zeroes struct padding and unused union tail words in a placed view
/// description so uninitialized stack bytes from the title do not create
/// distinct [`Shape`] entries for identical views.
fn normalize_placed_desc(unordered: bool, desc: &[u32; 16]) -> [u32; 16] {
    let mut out = [0u32; 16];
    let used = if unordered {
        match desc[1] {
            1 => 9,  // Buffer (words 0..9; word 9 is tail padding)
            2 => 3,  // Texture1D
            3 => 5,  // Texture1DArray
            4 => 4,  // Texture2D
            5 => 6,  // Texture2DArray
            8 => 5,  // Texture3D
            _ => 10, // Unknown dimension: keep all 10 view words
        }
    } else {
        match desc[1] {
            1 => 9,  // Buffer (word 3 padding, words 4..9 fields, word 9 tail padding)
            2 => 7,  // Texture1D
            3 => 9,  // Texture1DArray
            4 => 8,  // Texture2D
            5 => 10, // Texture2DArray
            6 => 4,  // Texture2DMS
            7 => 6,  // Texture2DMSArray
            8 => 7,  // Texture3D
            9 => 7,  // TextureCube
            10 => 9, // TextureCubeArray
            11 => 6, // RaytracingAccelerationStructure
            _ => 10, // Unknown dimension: keep all 10 view words
        }
    };
    out[..used].copy_from_slice(&desc[..used]);
    if !unordered {
        // Alignment padding between Shader4ComponentMapping (offset 8) and the 8-byte-aligned union (offset 16).
        out[3] = 0;
    }
    out[10] = desc[10];
    out[11] = desc[11];
    // Words 12..16 are console-only trailing fields never read by the host layer.
    out
}

/// A placed view's shape and its address.
fn shape_of(unordered: bool, resource: &[u32; 14], desc: &[u32; 16]) -> (Shape, u64) {
    let resource = crate::resource::placed_desc_key(resource);
    let desc = normalize_placed_desc(unordered, desc);
    shape_as_is(unordered, &resource, &desc)
}

/// [`shape_of`] of descriptions that are normalized already (doing it again
/// changes nothing in them).
fn shape_as_is(unordered: bool, resource: &[u32; 14], desc: &[u32; 16]) -> (Shape, u64) {
    let mut rest = [0u32; 14];
    rest[..10].copy_from_slice(&desc[..10]);
    rest[10..].copy_from_slice(&desc[12..]);
    (
        (unordered, *resource, rest),
        u64::from(desc[10]) | u64::from(desc[11]) << 32,
    )
}

/// The record words that name the view of placed memory at `address` with
/// shape number `shape`.
fn placed_words(shape: u32, address: u64) -> [u32; 2] {
    kind_words(PLACED, u64::from(shape) << PLACED_ADDRESS_BITS | address)
}

/// The view of placed memory [`placed_words`] named, or of a mip handle
/// [`mip_words`] named.
fn placed_of(i: u32, generation: u32) -> Option<View> {
    let payload = payload(i, generation);
    let bits = payload & ((1 << PLACED_ADDRESS_BITS) - 1);
    let address = if generation >> KIND_SHIFT == MIP { crate::mips::from_record(bits) } else { bits };
    let &(unordered, resource, rest) = shape_at((payload >> PLACED_ADDRESS_BITS) as usize)?;
    let mut desc = [0u32; 16];
    desc[..10].copy_from_slice(&rest[..10]);
    (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
    desc[12..].copy_from_slice(&rest[10..]);
    Some(View::Placed(unordered, resource, desc))
}

/// The record words that name the view of the mip handle `handle` with
/// shape number `shape`: the handle's [`crate::mips::RECORD_BITS`] bits
/// where a placed view has its address.
fn mip_words(shape: u32, handle: u64) -> [u32; 2] {
    const _: () = assert!(crate::mips::RECORD_BITS == PLACED_ADDRESS_BITS);
    kind_words(MIP, u64::from(shape) << PLACED_ADDRESS_BITS | crate::mips::to_record(handle))
}

/// How many table entries of views without a resource are kept
/// ([`Views::ownerless`]). Once the shapes of placed views are full (the
/// title makes far more of them than it has kinds of textures when their
/// padding is left as the stack held it: 4,194,304 after half an hour),
/// every placed view it writes becomes such an entry, some 15,000 a second.
/// Kept for the run they took 16.7 GB after 70 minutes and the frame time
/// doubled, which is the slowdown and the stuttering sound after long play.
/// A descriptor names the view it was written with for a frame or a few, so
/// the oldest of a million are long out of use. `CAIPI_OWNERLESS_VIEWS=<n>`
/// keeps `n` (0: all, as before).
fn ownerless_cap() -> usize {
    static CAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("CAIPI_OWNERLESS_VIEWS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(1 << 20)
    })
}

/// How full the views' table is, for [`fill_line`]: placed views' shapes
/// numbered, table entries of views without a resource kept, and placed
/// views since the last line that found the shapes full (each took
/// [`VIEWS`]' lock to become such an entry). Written under that lock, on
/// the paths that number a new shape or make a new entry only.
static FILL: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
/// Whether the shapes have been full, and the entries without a resource at
/// their cap, yet: each is told once.
static FILL_TOLD: [std::sync::atomic::AtomicBool; 2] = [const { std::sync::atomic::AtomicBool::new(false) }; 2];

/// Tells once that `FILL_TOLD[which]` has happened.
fn tell_once(which: usize, text: impl FnOnce() -> String) {
    use std::sync::atomic::Ordering::Relaxed;
    if !FILL_TOLD[which].load(Relaxed) && !FILL_TOLD[which].swap(true, Relaxed) {
        tracing::warn!("{}", text());
    }
}

/// Whether a line kept to one every `every` ms is due at `now`: the first
/// caller at or past `next` moves it on.
fn due(next: &std::sync::atomic::AtomicU64, now: u64, every: u64) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let at = next.load(Relaxed);
    now >= at && next.compare_exchange(at, now + every, Relaxed, Relaxed).is_ok()
}

/// The text of [`fill_line`].
fn fill_text(shapes: u64, ownerless: u64, cap: usize, full: u64) -> String {
    let cap = if cap == 0 { "no cap".to_owned() } else { format!("cap {cap}") };
    format!(
        "views' table: placed views' shapes {shapes} of {SHAPES} ({:.1}%); entries without a resource {ownerless} \
         ({cap}); placed views that found the shapes full since the last line: {full}",
        shapes as f64 * 100.0 / SHAPES as f64,
    )
}

/// One line every five minutes (all builds) on how full the views' table
/// is: a long session slows as the shapes of placed views fill and new
/// placed views then become entries under [`VIEWS`]' lock.
pub(crate) fn fill_line() {
    use std::sync::atomic::Ordering::Relaxed;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if !due(&NEXT, crate::host::now_ms(), 300_000) {
        return;
    }
    let text = fill_text(FILL[0].load(Relaxed), FILL[1].load(Relaxed), ownerless_cap(), FILL[2].swap(0, Relaxed));
    tracing::info!("{text}");
}

impl Views {
    /// The number of `shape`, a new one if it is not there yet; `None` when
    /// the shapes are full (the view is then a table entry).
    fn shape(&mut self, shape: Shape, h: u64) -> Option<u32> {
        // (Another thread may have numbered it since the caller looked.)
        let place = match shape_indexed(&shape, h) {
            Ok(n) => return Some(n),
            Err(place) => place,
        };
        if self.shapes >= SHAPES {
            FILL[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tell_once(0, || format!("views' table: placed views' shapes are full ({SHAPES}); new ones become entries"));
            return None;
        }
        let at = self.shapes;
        let page = SHAPE_PAGES[at / SHAPE_PAGE].get_or_init(|| (0..SHAPE_PAGE).map(|_| std::sync::OnceLock::new()).collect());
        let _ = page[at % SHAPE_PAGE].set(shape);
        self.shapes += 1;
        FILL[0].store(self.shapes as u64, std::sync::atomic::Ordering::Relaxed);
        SHAPE_INDEX[place].store(at as u32 + 1, std::sync::atomic::Ordering::Release);
        Some(at as u32)
    }

    /// The record words of `view` as a table entry: its entry (a new or a
    /// freed one if the view is not there yet) and that entry's generation.
    fn entry(&mut self, view: View) -> [u32; 2] {
        self.entry_kept(view, ownerless_cap())
    }

    /// [`entry`](Self::entry), keeping at most `cap` entries of views
    /// without a resource (0: all), with CLOCK second-chance eviction.
    fn entry_kept(&mut self, view: View, cap: usize) -> [u32; 2] {
        let ownerless = view.resources() == [0, 0] && matches!(view, View::Constant(..) | View::Placed(..));
        let fresh = !self.index.contains_key(&view);
        let words = self.entry_made(view);
        if !ownerless {
            return words;
        }
        let i = words[0] as usize;
        let word_idx = i / 64;
        let bit = 1u64 << (i % 64);
        if !fresh {
            if cap != 0 {
                if self.asked_again.len() <= word_idx {
                    self.asked_again.resize_with(word_idx + 1, || std::sync::atomic::AtomicU64::new(0));
                }
                *self.asked_again[word_idx].get_mut() |= bit;
            }
            return words;
        }
        if cap != 0 {
            if self.asked_again.len() <= word_idx {
                self.asked_again.resize_with(word_idx + 1, || std::sync::atomic::AtomicU64::new(0));
            }
            *self.asked_again[word_idx].get_mut() &= !bit;
        } else if let Some(slot) = self.asked_again.get_mut(word_idx) {
            *slot.get_mut() &= !bit;
        }
        // Room is made before the new entry is queued, so it is never the
        // one passed over to.
        while cap != 0 && self.ownerless.len() >= cap {
            tell_once(1, || format!("views' table: entries without a resource reached their cap ({cap})"));
            let (old_i, generation) = self.ownerless.pop_front().expect("as long as cap");
            let (w, b) = (old_i as usize / 64, 1u64 << (old_i % 64));
            let current = self.list.get(old_i as usize).is_some_and(|&(_, g)| g == generation);
            if current && self.asked_again.get_mut(w).is_some_and(|slot| *slot.get_mut() & b != 0) {
                *self.asked_again[w].get_mut() &= !b;
                self.ownerless.push_back((old_i, generation));
            } else {
                self.free_ownerless(old_i, generation);
            }
        }
        self.ownerless.push_back((words[0], words[1]));
        FILL[1].store(self.ownerless.len() as u64, std::sync::atomic::Ordering::Relaxed);
        words
    }

    /// Frees entry `i` if it still holds the view it had at `generation`
    /// (it may have been freed and made again for another view since).
    /// A slot still naming that generation reads as no view. The host
    /// descriptor stays until the title writes the slot again: these are
    /// the oldest of a million, and a placed view is rewritten within a
    /// frame, so telling the heap pass to remake them would null a slot
    /// the title has not replaced yet.
    fn free_ownerless(&mut self, i: u32, generation: u32) {
        let Some((view, current)) = self.list.get(i as usize).cloned() else {
            return;
        };
        if current != generation || self.index.get(&view) != Some(&i) {
            return;
        }
        self.index.remove(&view);
        self.list[i as usize].1 = ((generation + 1) & GENERATIONS).max(1);
        self.free.push(i);
    }

    fn entry_made(&mut self, view: View) -> [u32; 2] {
        let i = match self.index.get(&view) {
            Some(&i) => i,
            None => {
                let i = match self.free.pop() {
                    Some(i) => {
                        self.list[i as usize].0 = view.clone();
                        i
                    }
                    None => {
                        self.list.push((view.clone(), 1));
                        self.list.len() as u32 - 1
                    }
                };
                for r in view.resources().into_iter().filter(|&r| r != 0) {
                    self.by_resource.entry(r).or_default().push(i);
                }
                self.index.insert(view, i);
                i
            }
        };
        [i, self.list[i as usize].1]
    }
}

/// The two words that name `view` in a record: the view itself where its
/// kind allows ([`Views`]), else its table entry.
fn words_for(view: View) -> [u32; 2] {
    whole_words(&view, false).unwrap_or_else(|| table_words(view))
}

/// The words that name `view` whole, if its kind allows. `normalized`: a
/// placed view's descriptions are so already ([`shape_as_is`]).
fn whole_words(view: &View, normalized: bool) -> Option<[u32; 2]> {
    match view {
        View::Constant(address, size) => {
            if let Some(words) = constant_words(*address, *size) {
                #[cfg(feature = "diagnostics")]
                NAMED_WHOLE[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return Some(words);
            }
        }
        View::Placed(unordered, resource, desc) => {
            let (shape, address) =
                if normalized { shape_as_is(*unordered, resource, desc) } else { shape_of(*unordered, resource, desc) };
            if crate::mips::is_handle(address)
                && let Some(shape) = shape_number(shape)
            {
                return Some(mip_words(shape, address));
            }
            if address >> PLACED_ADDRESS_BITS == 0
                && let Some(shape) = shape_number(shape)
            {
                #[cfg(feature = "diagnostics")]
                NAMED_WHOLE[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return Some(placed_words(shape, address));
            }
        }
        _ => {}
    }
    None
}

/// The words that name `view`'s table entry, made if it has none.
fn table_words(view: View) -> [u32; 2] {
    {
        let views = VIEWS.read().unwrap_or_else(|e| e.into_inner());
        if let Some(&i) = views.index.get(&view) {
            if let Some(slot) = views.asked_again.get(i as usize / 64) {
                let bit = 1u64 << (i % 64);
                if slot.load(std::sync::atomic::Ordering::Relaxed) & bit == 0 {
                    slot.fetch_or(bit, std::sync::atomic::Ordering::Relaxed);
                }
            }
            return [i, views.list[i as usize].1];
        }
    }
    VIEWS.write().unwrap_or_else(|e| e.into_inner()).entry(view)
}

/// For the memory line: the distinct views kept ([`Views`]), those of them
/// free for reuse, and the bytes the table and its index hold for them (an
/// estimate: an entry of the table, and one of the index with its share of
/// a tree node; the shapes, and the pages of their index); then the entries that are constant
/// buffer views and views of placed memory (those that did not fit a
/// record), the shapes of
/// placed views kept, and the views named whole in their records since the
/// start: constant buffer views, views of placed memory.
#[cfg(feature = "diagnostics")]
pub(crate) fn views_kept() -> [u64; 8] {
    use std::sync::atomic::Ordering::Relaxed;
    let views = VIEWS.read().unwrap_or_else(|e| e.into_inner());
    let each = size_of::<(View, u32)>() as u64;
    let shape = size_of::<Shape>() as u64;
    let (mut constants, mut placed) = (0, 0);
    for (view, _) in &views.list {
        match view {
            View::Constant(..) => constants += 1,
            View::Placed(..) => placed += 1,
            _ => {}
        }
    }
    [
        views.list.len() as u64,
        views.free.len() as u64,
        views.list.capacity() as u64 * each
            + views.index.len() as u64 * each * 3 / 2
            + views.asked_again.capacity() as u64 * 8
            + views.shapes.next_multiple_of(SHAPE_PAGE) as u64 * shape
            // (The index: a page for each shape until all its pages are touched.)
            + (views.shapes as u64 * 4096).min(SHAPES as u64 * 8),
        constants,
        placed,
        views.shapes as u64,
        NAMED_WHOLE[0].load(Relaxed),
        NAMED_WHOLE[1].load(Relaxed),
    ]
}

impl View {
    /// The resource objects the view names.
    fn resources(&self) -> [usize; 2] {
        match *self {
            View::Shader(r, _) => [r, 0],
            View::Unordered(r, counter, _) => [r, counter],
            _ => [0, 0],
        }
    }

    /// The texture object the view is of, if that texture has no host copy
    /// yet (`crate::resource::host_waits`): a slot written with such a
    /// view is left null until the texture is first used.
    fn waiting_texture(&self) -> Option<usize> {
        match *self {
            View::Shader(r, _) | View::Unordered(r, _, _)
                if crate::resource::host_waits(r as This) =>
            {
                Some(r)
            }
            _ => None,
        }
    }
}

/// Title slots (their handles) written with a view of a texture object
/// that had no host copy then, by texture. A title texture gets its host
/// copy on first use (`resource.rs` `Hosted`), and the title
/// writes each texture's views into its view heap when it creates the
/// texture: making those host slots would make every host copy at once.
/// They are made when the texture is: translated shaders index the heap
/// directly, so a slot is not always made again by the draw that reads it.
/// A texture the title fills gets its copy for them when it has both a
/// statement of the title's and a slot here, whichever comes second: at the
/// view's write if the statement stands (`host::HostHeap::mirror_by`), at
/// the statement if slots wait (`crate::texevents` `feed`). With no
/// statement its slots stay null, which read the zeros its copy would hold.
static WAITING: std::sync::Mutex<std::collections::BTreeMap<usize, Vec<u64>>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Textures given their host copy since [`make_waiting`] last ran.
static MADE_LATE: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// Textures the title fills and has stated written whose view a slot made
/// inside a submission's drain was found to hold, with no host copy
/// ([`stated_late`]): the next submission makes their copies.
static STATED_LATE: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// A slot made inside a submission's drain holds a view of `resource`, a
/// texture the title fills and has stated written, which has no host copy.
/// Made there, the copy's fill (`crate::texevents` `object_made`) would be
/// sent with the next submission, behind the lists this one sends: the slot
/// waits ([`wait_for`]) and the next submission makes the copy, then the
/// slot, then sends the fill ([`make_waiting`], `Host::object_send`).
/// So does a slot whose write found no statement and whose texture was
/// stated written before the slot was waiting: that statement found no slot
/// (`host::HostHeap::mirror_by`).
pub(crate) fn stated_late(resource: usize) {
    STATED_LATE.lock().unwrap_or_else(|e| e.into_inner()).push(resource);
}

/// Whether slots wait for the host copy of texture `resource` ([`WAITING`]).
pub(crate) fn waits(resource: usize) -> bool {
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).get(&resource).is_some_and(|slots| !slots.is_empty())
}

/// Diagnostics, since the start: what the title's statements made.
/// Slots made at
/// the write of a shader view the title placed at an object's memory, and
/// those of them the host made no view for; host copies of textures the
/// title fills made at a view's write because the title had stated them
/// written, and such views found by a slot made inside a drain (left to
/// the next submission); host copies made at a statement because slots
/// waited for them.
#[cfg(feature = "diagnostics")]
pub(crate) static MAKINGS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];
#[cfg(feature = "diagnostics")]
pub(crate) const PLACED_AT_WRITE: usize = 0;
#[cfg(feature = "diagnostics")]
pub(crate) const PLACED_AT_WRITE_NULL: usize = 1;
#[cfg(feature = "diagnostics")]
pub(crate) const COPY_AT_WRITE: usize = 2;
#[cfg(feature = "diagnostics")]
pub(crate) const COPY_LEFT_BY_DRAIN: usize = 3;
#[cfg(feature = "diagnostics")]
pub(crate) const COPY_AT_STATEMENT: usize = 4;

/// The report's line of [`MAKINGS`] (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn makings_line() {
    let [placed, null, write, drain, statement] = MAKINGS.each_ref().map(|c| c.load(std::sync::atomic::Ordering::Relaxed));
    tracing::debug!(
        "texture views made at the title's statements since the start: {placed} slots made at the write of a view \
         placed at an object's memory ({null} of them null: the host made no view); host copies of textures the \
         title fills made because the title had stated them written: {write} at a view's write ({drain} more found \
         by a slot made inside a drain and left to the next submission), {statement} at the statement for slots \
         that waited"
    );
}

/// Title texture `resource` was given its host copy (called under that
/// texture's own lock: nothing else is locked here).
pub(crate) fn texture_made(resource: usize) {
    MADE_LATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(resource);
}

/// [`texture_made`] for a copy being made: `publish` (which makes the copy
/// visible) runs under [`MADE_LATE`]'s lock, so a submission whose lists saw
/// the copy drains its texture too ([`make_waiting`] takes the same lock).
pub(crate) fn publish_texture_made(resource: usize, publish: impl FnOnce()) {
    let mut made = MADE_LATE.lock().unwrap_or_else(|e| e.into_inner());
    publish();
    made.push(resource);
}

/// The slot at `handle` was written with a view of texture `resource`,
/// which has no host copy: it waits for one.
fn wait_for(resource: usize, handle: u64) {
    /// A texture with more slots waiting than this is in use for all we
    /// know (its views are being copied about): its host copy is made.
    const MOST: usize = 64;
    let many = {
        let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        let slots = waiting.entry(resource).or_default();
        if !slots.contains(&handle) {
            slots.push(handle);
        }
        slots.len() > MOST
    };
    if many {
        // Makes it, and notes it made.
        let _ = crate::resource::host_copy(resource as This);
    } else if !crate::resource::host_waits(resource as This) {
        // Made by another thread since the slot was looked at: that making
        // may have been taken by `make_waiting` before this slot was noted.
        texture_made(resource);
    }
}

/// Makes the host slots that waited for a texture's host copy, for the
/// textures made since the last call. Called before a submission runs, by
/// the thread that submits: a slot is read when a list runs.
pub(crate) fn make_waiting() {
    // The copies a drain left to this submission ([`stated_late`]), first:
    // each making notes its texture made, for the slots below.
    let stated = std::mem::take(&mut *STATED_LATE.lock().unwrap_or_else(|e| e.into_inner()));
    for resource in stated {
        crate::resource::host_copy_stated(resource as This);
    }
    let made = std::mem::take(&mut *MADE_LATE.lock().unwrap_or_else(|e| e.into_inner()));
    for resource in made {
        let handles = WAITING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&resource);
        for handle in handles.into_iter().flatten() {
            // Only if the slot still holds a view of that texture: the
            // title may have written it since (and a view of another
            // texture without a host copy must go on waiting).
            // (Looked up first: the handle is read only while its heap is
            // there.)
            let Some((heap, index)) = shader_slot(handle) else {
                continue;
            };
            let same = match view(handle) {
                Some(View::Shader(r, _) | View::Unordered(r, _, _)) => r == resource,
                _ => false,
            };
            if same && let Some(Some(host)) = heap.host.get() {
                host.mirror(index, handle, true);
            }
        }
    }
}

fn record(handle: u64, view: View) {
    if write_record(handle, view) {
        mirror(handle, host::By::Write);
    }
}

/// Writes `view`'s record at `handle` without making the host slot. False
/// for no slot.
fn write_record(handle: u64, view: View) -> bool {
    if handle == 0 {
        return false;
    }
    // A sampler's slot is 16 bytes; a view's 32, whose words past the
    // record carry nothing.
    let carried = (!matches!(view, View::Sampler(_) | View::ConsoleSampler(_))).then_some([0; 5]);
    let [i, generation] = words_for(view);
    write_words(handle, i, generation, carried);
    true
}

/// Writes the record words of view entry `i` of `generation` at `handle`
/// (not 0); in a view's slot (32 bytes) with the five words `carried`
/// after them ([`Record::carried`]).
fn write_words(handle: u64, i: u32, generation: u32, carried: Option<[u32; 5]>) {
    if let Some([a, b, c, d, e]) = carried
        && stored_whole(handle)
    {
        // SAFETY: the handle is a view's descriptor slot, 32 bytes, on 32.
        unsafe { store_record(handle, [VIEW_TAG, i, generation, a, b, c, d, e]) };
        return;
    }
    let _writing = writing(handle);
    match carried {
        Some([a, b, c, d, e]) => {
            // SAFETY: the handle is a view's descriptor slot, 32 bytes.
            unsafe { (handle as *mut [u32; 8]).write_unaligned([VIEW_TAG, i, generation, a, b, c, d, e]) };
        }
        // SAFETY: the handle is a descriptor slot, at least 16 bytes.
        None => unsafe { (handle as *mut [u32; 3]).write_unaligned([VIEW_TAG, i, generation]) },
    }
}

/// Whether the view record at `handle` is written as the title's own fill
/// writes one ([`store_record`]), and not counted in its stripe
/// (`CAIPI_CPU_PACK`, [`crate::pack::Part::Records`]).
#[inline]
fn stored_whole(handle: u64) -> bool {
    cfg!(target_arch = "x86_64") && handle.is_multiple_of(32) && crate::pack::on(crate::pack::Part::Records)
}

/// Stores a view's whole record at `handle` with no count in its stripe
/// ([`Stripe`]), whose two locked additions each waited for every store
/// before them. A reader needs no count for it:
/// - the tag, index and generation lie in the first 16 bytes, stored as one
///   and read as one ([`read_words`]);
/// - a reader of all 32 bytes may meet the halves of two records. The last
///   word checks all the others (`stage`'s `carried_words`; 0: the record
///   carries nothing), so such a mix carries nothing, and names by its
///   first half the view it is found as (as [`record_in_place`] says of the
///   title's fill).
///
/// # Safety
/// `handle` is a view's descriptor slot, 32 bytes, on a multiple of 32.
#[inline]
unsafe fn store_record(handle: u64, words: [u32; 8]) {
    // (The instructions are written out, as in [`load_16`]: a volatile access
    // may be split.)
    #[cfg(all(target_arch = "x86_64", target_feature = "avx"))]
    // SAFETY: by contract; one store of the 32 bytes.
    unsafe {
        let whole = std::mem::transmute::<[u32; 8], core::arch::x86_64::__m256i>(words);
        core::arch::asm!("vmovdqa ymmword ptr [{}], {}", in(reg) handle, in(ymm_reg) whole, options(nostack, preserves_flags))
    };
    #[cfg(all(target_arch = "x86_64", not(target_feature = "avx")))]
    // SAFETY: by contract; one store of each 16 bytes.
    unsafe {
        let [a, b] = std::mem::transmute::<[u32; 8], [core::arch::x86_64::__m128i; 2]>(words);
        core::arch::asm!(
            "movdqa xmmword ptr [{0}], {1}",
            "movdqa xmmword ptr [{0} + 16], {2}",
            in(reg) handle, in(xmm_reg) a, in(xmm_reg) b, options(nostack, preserves_flags)
        )
    };
    #[cfg(not(target_arch = "x86_64"))]
    // SAFETY: by contract. (Not asked for: [`stored_whole`].)
    unsafe {
        (handle as *mut [u32; 8]).write_volatile(words)
    };
}

/// A slot's record is read by threads other than the one that writes it:
/// the title writes records on its threads (view creation, descriptor
/// copies) while recording threads make host slots from them at binds and
/// the submitting thread at its drain ([`read_record`]). A record is
/// several words, and a read that met a write half done would take the
/// index of one record with the generation of another: a lookup that
/// misses, or names another view.
///
/// So every write of a record the layer makes is counted in a stripe of
/// record addresses ([`writing`]): the low bits of the stripe's word count
/// the writes under way, the bits above ([`STRIPE_DONE`]) the writes done.
/// A reader reads the stripe's word, the record, and the word again, and
/// keeps what it read only if no write was under way and none finished
/// meanwhile; else it reads again. The reader pays two loads and takes no
/// lock; writers in a stripe count with no lock either, and the stripes
/// are a line of memory each, so writers of slots apart do not share one
/// (slots in a row lie in stripes in a row).
///
/// Not counted either is a record stored whole ([`store_record`]). The
/// title's own stores into records are not counted: the pool's push
/// of a freed slot (`crate::slotfree`) stores one word, the free list's
/// link, over the tag, and the transient tables' fill
/// (`descriptor_table_fill`) copies each record as one 32-byte store. A
/// reader reads a record's first 16 bytes, which hold the tag, index and
/// generation, as one aligned 16-byte load ([`read_words`]), which the
/// processors with AVX the title needs carry out whole; against those
/// stores it reads the record before or after, never a mix.
#[repr(align(128))]
struct Stripe(std::sync::atomic::AtomicU64);
const STRIPES: usize = 4096;
static STRIPE: [Stripe; STRIPES] = [const { Stripe(std::sync::atomic::AtomicU64::new(0)) }; STRIPES];
#[cfg(not(test))]
static STRIPE_WAITERS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// A stripe's word: the writes under way below this, the writes done in
/// units of it.
const STRIPE_DONE: u64 = 1 << 16;

/// The stripe of the record at `handle`: by its 32-byte slot (hashed across 4096 stripes).
#[inline]
fn stripe(handle: u64) -> &'static std::sync::atomic::AtomicU64 {
    let idx = (((handle >> 5).wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 52) as usize & (STRIPES - 1);
    &STRIPE[idx].0
}

/// A write of the record at a handle under way ([`writing`]).
pub(crate) struct Writing(&'static std::sync::atomic::AtomicU64);

impl Drop for Writing {
    fn drop(&mut self) {
        // The record's words are stored before the write counts done.
        self.0.fetch_add(STRIPE_DONE - 1, std::sync::atomic::Ordering::Release);
        #[cfg(not(test))]
        if STRIPE_WAITERS.load(std::sync::atomic::Ordering::Acquire) > 0 {
            crate::fence::wake_address(std::ptr::from_ref(self.0).cast());
        }
    }
}

/// The layer is about to write the record at `handle` (its stores follow,
/// and end when the guard goes): readers of the stripe read again until it
/// is done ([`Stripe`]). Holds no lock; nothing is to be waited for while
/// a guard is held.
pub(crate) fn writing(handle: u64) -> Writing {
    use std::sync::atomic::{Ordering, fence};
    let stripe = stripe(handle);
    stripe.fetch_add(1, Ordering::Relaxed);
    // The count is seen before any of the record's words.
    fence(Ordering::Release);
    Writing(stripe)
}

/// Spin iterations in [`read_record`] before sleeping 1 ms.
///
/// 32 spins (~1 µs) caused command-list recording threads to hit 1 ms sleeps
/// on ordinary, unpreempted writes to other slots in the same stripe, producing
/// periodic 50–100 ms frame-time spikes on Windows.
/// 2048 spins (~tens of µs) lets normal writers finish without sleeping while
/// still backing off to 1 ms when a writer is genuinely preempted.
const READ_SPINS: u32 = 2048;

/// The 32-byte descriptor record at `handle`, read once and consistently
/// (via [`read_record`]): its words as four `u64`, for per-list view
/// deduplication (`crate::draw`'s `byte_views`), and the view they name, if
/// one is (and its resource is alive), as [`view`] finds it. Both come from
/// the same read, so a record the title rewrites meanwhile cannot give the
/// words of one view and the view of another. A view of a resource (a table
/// entry) has the entry's generation in the words, which [`forget`] changes
/// when the title releases the resource: a resource made later at the same
/// address has other words.
pub(crate) fn record_view(handle: u64) -> ([u64; 4], Option<View>) {
    let w = read_record::<8>(handle);
    let words = [
        u64::from(w[0]) | (u64::from(w[1]) << 32),
        u64::from(w[2]) | (u64::from(w[3]) << 32),
        u64::from(w[4]) | (u64::from(w[5]) << 32),
        u64::from(w[6]) | (u64::from(w[7]) << 32),
    ];
    (words, if handle == 0 { None } else { view_of(w) })
}

/// The first `N` words of the record at `handle` (3: tag, index,
/// generation; 8: a view's whole record), never parts of two writes
/// ([`Stripe`]).
pub(crate) fn read_record<const N: usize>(handle: u64) -> [u32; N] {
    #[cfg(test)]
    use read_tests::{read_words, sleep, spin_loop};
    #[cfg(not(test))]
    use std::{hint::spin_loop, thread::sleep};
    use std::sync::atomic::{Ordering, fence};
    let stripe = stripe(handle);
    let mut spins_left = READ_SPINS;
    #[cfg(feature = "diagnostics")]
    let mut again = false;
    loop {
        let before = stripe.load(Ordering::Acquire);
        if before.is_multiple_of(STRIPE_DONE) {
            let words = read_words::<N>(handle);
            // The words are read before the stripe is read again.
            fence(Ordering::Acquire);
            if stripe.load(Ordering::Relaxed) == before {
                #[cfg(feature = "diagnostics")]
                if again {
                    RECORDS[READS_RETRIED].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                return words;
            }
        }
        #[cfg(feature = "diagnostics")]
        {
            again = true;
        }
        // A preempted lower-priority writer needs a runnable CPU to finish.
        // Yielding only to other runnable peers can keep all cores busy.
        if spins_left > 0 {
            spins_left -= 1;
            spin_loop();
        } else {
            #[cfg(test)]
            sleep(std::time::Duration::from_millis(1));
            #[cfg(not(test))]
            {
                let _ = sleep;
                STRIPE_WAITERS.fetch_add(1, Ordering::AcqRel);
                let cur = stripe.load(Ordering::Acquire);
                if !cur.is_multiple_of(STRIPE_DONE) {
                    // SAFETY: `stripe` and `cur` are live, aligned 8-byte values.
                    unsafe {
                        crate::fence::wait_on_address(
                            std::ptr::from_ref(stripe).cast(),
                            std::ptr::from_ref(&cur).cast(),
                            std::mem::size_of::<u64>(),
                            1,
                        );
                    }
                }
                STRIPE_WAITERS.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }
}

/// The view's record at `handle` in a transient table, as `u64`s
/// ([`words_of`]): read where it lies, with no look at its stripe
/// ([`read_record`]). Only the title's fill writes those, one store a record,
/// before the table is bound, and no stripe counts it ([`Stripe`]). The tag,
/// index and generation come in one load; the words after them carry a check
/// of the whole record (`stage`'s `carried_words`), so that parts of two
/// records would carry nothing.
#[inline]
pub(crate) fn record_in_place(handle: u64) -> [u64; 4] {
    let words = read_words::<8>(handle);
    // SAFETY: 32 bytes of plain words either way.
    unsafe { std::mem::transmute::<[u32; 8], [u64; 4]>(words) }
}

/// The record words of [`record_in_place`]'s, for [`view_of`] and
/// [`staged_record_of`].
#[inline]
pub(crate) fn words_of(record: [u64; 4]) -> [u32; 8] {
    // SAFETY: 32 bytes of plain words either way.
    unsafe { std::mem::transmute::<[u64; 4], [u32; 8]>(record) }
}

/// The 16 bytes at `at`, by one load. Written out: of a volatile read of a
/// 16-byte value whose words are then taken apart the compiler made two loads
/// of 8 (rustc 1.100, optimized too), between which another thread's store of
/// the record was met (12/22).
///
/// # Safety
/// `at` is 16 readable bytes, on a multiple of 16.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn load_16(at: u64) -> [u32; 4] {
    let four: core::arch::x86_64::__m128i;
    // SAFETY: by contract; reads those bytes and nothing else.
    unsafe {
        #[cfg(target_feature = "avx")]
        core::arch::asm!("vmovdqa {}, xmmword ptr [{}]", out(xmm_reg) four, in(reg) at, options(nostack, readonly, preserves_flags));
        #[cfg(not(target_feature = "avx"))]
        core::arch::asm!("movdqa {}, xmmword ptr [{}]", out(xmm_reg) four, in(reg) at, options(nostack, readonly, preserves_flags));
        std::mem::transmute(four)
    }
}

/// The first `N` words at `handle`: at a 16-byte boundary (a slot of the
/// title's heaps) by 16-byte loads, each one access.
fn read_words<const N: usize>(handle: u64) -> [u32; N] {
    #[cfg(target_arch = "x86_64")]
    if handle.is_multiple_of(16) {
        let mut words = [0; N];
        for (k, part) in words.chunks_mut(4).enumerate() {
            // SAFETY: inside the slot (16 bytes at least, 32 for a view's
            // whole record), aligned.
            let four = unsafe { load_16(handle + 16 * k as u64) };
            part.copy_from_slice(&four[..part.len()]);
        }
        return words;
    }
    // SAFETY: the handle is a descriptor slot the title passes back.
    unsafe { (handle as *const [u32; N]).read_unaligned() }
}

/// Diagnostics, per frame: record reads that read again for a write of the
/// layer's under way in their stripe ([`read_record`]); records of texture
/// events written ([`event_record`]), and of them those that waited for a
/// making of their slot; ends of a linger refused at the null because the
/// slot was held, shown or made again since (`host::HostHeap::unmake_shown`);
/// slots made again whatever their record ([`remake`]), and of them those
/// kept on what they showed (`host::HostHeap::remake`).
#[cfg(feature = "diagnostics")]
pub(crate) static RECORDS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];
#[cfg(feature = "diagnostics")]
pub(crate) const READS_RETRIED: usize = 0;
#[cfg(feature = "diagnostics")]
pub(crate) const EVENT_WRITES: usize = 1;
#[cfg(feature = "diagnostics")]
pub(crate) const EVENT_WRITES_WAITED: usize = 2;
#[cfg(feature = "diagnostics")]
pub(crate) const LINGER_REFUSED: usize = 3;
#[cfg(feature = "diagnostics")]
pub(crate) const REMADE: usize = 4;
#[cfg(feature = "diagnostics")]
pub(crate) const REMADE_KEPT: usize = 5;

/// The report's line of [`RECORDS`] (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn records_line(frames: f64) {
    let [retried, events, waited, refused, remade, kept] =
        RECORDS.each_ref().map(|c| c.swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    tracing::debug!(
        "  view records per frame: {retried:.2} reads read again for a write under way; {events:.1} written by \
         texture events, {waited:.2} of them after a making of their slot; {refused:.2} ends of a linger refused at \
         the null (the slot held, shown or made again since); {remade:.1} slots made again whatever their record, \
         {kept:.2} of them kept on what they showed"
    );
}

/// Table entries whose view a release ended ([`forget`]): the last
/// [`ENDED_LOG`] of them as (count after it, entry), and in [`ENDED_COUNT`]
/// how many there were. For what keeps, from one frame to the next, what a
/// slot's view reads without a draw naming the slot (`crate::draw`'s pass
/// over the buffer views shaders pick by index): it hears of a release
/// here. A table's entry hears of it at once (`stage::forgot`).
static ENDED: std::sync::Mutex<std::collections::VecDeque<(u64, u32)>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
static ENDED_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Entries [`ENDED`] keeps:
/// after more releases than this between two asks, the asker is told that it does not have them all.
const ENDED_LOG: usize = 1 << 18;

/// How many table entries releases have ended so far. A record read after
/// this count names a view a later release ends only with a later count.
pub(crate) fn ended_count() -> u64 {
    ENDED_COUNT.load(std::sync::atomic::Ordering::SeqCst)
}

/// The table entries whose views releases ended with counts in
/// `(after, upto]`; `None` if the log no longer has them all.
pub(crate) fn ended_in(after: u64, upto: u64) -> Option<Vec<u32>> {
    if upto <= after {
        return Some(Vec::new());
    }
    let log = ENDED.lock().unwrap_or_else(|e| e.into_inner());
    if log.front().is_none_or(|e| e.0 > after + 1) {
        return None;
    }
    let lo = log.partition_point(|e| e.0 <= after);
    let hi = log.partition_point(|e| e.0 <= upto);
    Some(log.range(lo..hi).rev().map(|e| e.1).collect())
}

/// The table entry the record at `handle` names, if it names one: a view of
/// a resource object, which that resource's release ends ([`forget`]). A
/// view its record holds whole is of no resource object.
pub(crate) fn entry_at(handle: u64) -> Option<u32> {
    if handle == 0 {
        return None;
    }
    let [tag, i, generation] = read_record::<3>(handle);
    (tag == VIEW_TAG && generation >> KIND_SHIFT == 0).then_some(i)
}

/// The title released `resource`: the views naming it go stale.
pub(crate) fn forget(resource: usize) {
    WAITING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&resource);
    let mut views = VIEWS.write().unwrap_or_else(|e| e.into_inner());
    let Some(entries) = views.by_resource.remove(&resource) else {
        return;
    };
    // Under the views' lock, after the generation is changed: a record read
    // after a count names no view this release ended at or before it.
    let mut ended = ENDED.lock().unwrap_or_else(|e| e.into_inner());
    for i in entries {
        let (view, generation) = views.list[i as usize].clone();
        // Entries freed through a view's other resource may hold another
        // view by now.
        if views.index.get(&view) != Some(&i) || !view.resources().contains(&resource) {
            continue;
        }
        views.index.remove(&view);
        // (Below the bits that say a record is no table entry.)
        views.list[i as usize].1 = ((generation + 1) & GENERATIONS).max(1);
        // The view's other resource (a counter) keeps a stale entry, which
        // `forget` of that resource skips.
        views.free.push(i);
        if ended.len() == ENDED_LOG {
            ended.pop_front();
        }
        // (The count is given under the log's lock: the log's are in order.)
        ended.push_back((ENDED_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1, i));
        // Under the lock: a staged view made of the entry after this asks
        // for its generation and finds the new one.
        stage::forgot(i, generation);
    }
}

/// The view the record words `i` and `generation` name: the one they hold
/// whole, or the view of entry `i` if `generation` is still its own.
fn view_at(i: u32, generation: u32) -> Option<View> {
    match generation >> KIND_SHIFT {
        0 => {
            let views = VIEWS.read().unwrap_or_else(|e| e.into_inner());
            let (view, current) = views.list.get(i as usize)?;
            (*current == generation).then(|| view.clone())
        }
        CONSTANT => Some(constant_of(i, generation)),
        PLACED | MIP => placed_of(i, generation),
        _ => None,
    }
}

/// Diagnostics: what the record at a handle names ([`named`]).
#[cfg(feature = "diagnostics")]
pub(crate) enum Named {
    /// The handle is no slot of a shader-visible view heap.
    Outside,
    /// No record of ours: the record's first word (0 from the title's free
    /// of the slot until its pool has it back, `crate::slotfree`).
    None(u32),
    /// A record of a view that has ended (its resource was released).
    Ended,
    View(View),
}

/// Diagnostics: what the record at `handle` names, for a reader of slot
/// numbers the title wrote into data (`crate::tableslots`).
#[cfg(feature = "diagnostics")]
pub(crate) fn named(handle: u64) -> Named {
    if !shader_slot(handle).is_some_and(|(heap, _)| !heap.samplers()) {
        return Named::Outside;
    }
    let [tag, i, generation] = read_record::<3>(handle);
    if tag != VIEW_TAG {
        return Named::None(tag);
    }
    view_at(i, generation).map_or(Named::Ended, Named::View)
}

/// The view recorded at `handle`, if one is (and its resource is alive).
pub(crate) fn view(handle: u64) -> Option<View> {
    if handle == 0 {
        return None;
    }
    let [tag, i, generation] = read_record::<3>(handle);
    if tag != VIEW_TAG {
        return None;
    }
    view_at(i, generation)
}

/// For [`crate::told`]: the host heap of the view heap the table at `table`
/// lies in, if it has one and it holds the staged views, and how many
/// records there are from `table` to the heap's end. Makes nothing.
pub(crate) fn told_in<'a>(table: u64) -> Option<(&'a host::HostHeap, u32)> {
    let (heap, _) = shader_slot(table)?;
    if heap.samplers() {
        return None;
    }
    let host = heap.host.get()?.as_ref()?;
    let records = (heap.end() - table) / u64::from(increment(VIEWS_KIND)?);
    stage::region_in(&host.heap).then_some((host, records.min(u64::from(u32::MAX)) as u32))
}

/// Whether the words are a view's record of the layer's.
#[inline]
pub(crate) fn is_record(words: [u32; 8]) -> bool {
    words[0] == VIEW_TAG
}

/// The constant buffer view a record's words name whole ([`constant_words`]):
/// its address, and its size as they have it ([`constant_size`]).
#[inline]
pub(crate) fn whole_constant(words: [u32; 8]) -> Option<(u64, u32)> {
    let [tag, i, generation, ..] = words;
    (tag == VIEW_TAG && generation >> KIND_SHIFT == CONSTANT).then(|| {
        let payload = payload(i, generation);
        (payload & ((1 << CONSTANT_ADDRESS_BITS) - 1), (payload >> CONSTANT_ADDRESS_BITS) as u32)
    })
}

/// Decodes a view from an already-read 32-byte record (`read_record::<8>`).
pub(crate) fn view_of(words: [u32; 8]) -> Option<View> {
    let [tag, i, generation, ..] = words;
    if tag != VIEW_TAG {
        return None;
    }
    view_at(i, generation)
}

/// The address in the record words `i` and `generation`, if they name a
/// view of placed memory whole ([`placed_words`]).
pub(crate) fn placed_address(i: u32, generation: u32) -> Option<u64> {
    (generation >> KIND_SHIFT == PLACED).then(|| payload(i, generation) & ((1 << PLACED_ADDRESS_BITS) - 1))
}

/// A view's record as [`write_words`] wrote it into its 32-byte slot: the
/// words `i` and `generation`, and the five after them. Those carry the
/// staging slot of the host view of a view of per-frame memory, made when
/// the title made the view, or the address and length of the bytes of the
/// fed heap such a view reads (no host view made), or the entry of a shader
/// view of a placed texture or a mip handle (`stage::carry`), for a bind to
/// name without a lookup; zero for any other view. The title's table fill copies a slot's
/// 32 bytes whole (`descriptor_table_fill`) and its device calls copy slots
/// whole ([`copy_simple`]); bytes 12 to 32 are the layer's alone.
#[derive(Clone, Copy)]
pub(crate) struct Record {
    pub(crate) i: u32,
    pub(crate) generation: u32,
    pub(crate) carried: [u32; 5],
}

/// The record at `handle` (a slot of a view heap), if it names a view that
/// is no constant buffer view (those name host memory of the draw's own):
/// what a staged view is found by (`stage`).
pub(crate) fn staged_record(handle: u64) -> Option<Record> {
    // (The handle is a view's descriptor slot the title passes back, 32
    // bytes.)
    staged_record_of(read_record::<8>(handle))
}

/// Decodes a staged [`Record`] from an already-read 32-byte record (`read_record::<8>`).
#[inline]
pub(crate) fn staged_record_of(words: [u32; 8]) -> Option<Record> {
    let [tag, i, generation, a, b, c, d, e] = words;
    (tag == VIEW_TAG && generation >> KIND_SHIFT != CONSTANT).then_some(Record { i, generation, carried: [a, b, c, d, e] })
}

/// A description of `N` words, if the title passes one.
fn words<const N: usize>(desc: *const [u32; N]) -> Option<[u32; N]> {
    // SAFETY: the title passes a description or null.
    (!desc.is_null()).then(|| unsafe { desc.read_unaligned() })
}

/// Device method.
pub(crate) extern "system" fn create_cbv(_: This, desc: *const [u32; 4], handle: u64) {
    let _zone = caipi_tracy::zone_fine!("views: the title creates a view");
    if let Some([lo, hi, size, _]) = words(desc) {
        let address = u64::from(lo) | u64::from(hi) << 32;
        record(handle, View::Constant(address, size));
    }
}

/// Device method.
pub(crate) extern "system" fn create_srv(
    _: This,
    resource: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    let _zone = caipi_tracy::zone_fine!("views: the title creates a view");
    record(handle, View::Shader(resource as usize, words(desc)));
}

/// Device method.
pub(crate) extern "system" fn create_uav(
    _: This,
    resource: This,
    counter: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    let _zone = caipi_tracy::zone_fine!("views: the title creates a view");
    let view = View::Unordered(resource as usize, counter as usize, words(desc));
    record(handle, view);
}

/// Device methods 0x230 and 0x238: shader resource and unordered access
/// views of memory the title placed itself, `(resource desc, view desc,
/// handle)`.
pub(crate) extern "system" fn create_placed_srv(
    _: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    let _zone = caipi_tracy::zone_fine!("views: the title creates a view");
    if let (Some(resource), Some(desc)) = (words(resource), words(desc)) {
        let resource = crate::resource::placed_desc_key(&resource);
        let desc = normalize_placed_desc(false, &desc);
        // A mip handle where the address was: the view of the handle's
        // texture (`crate::mips`; the title's view writers call it directly).
        if crate::mips::is_handle(u64::from(desc[10]) | u64::from(desc[11]) << 32) {
            crate::mips::view_of(&resource, &desc, handle, true);
            return;
        }
        let view = View::Placed(false, resource, desc);
        // A texture of `crate::texevents`: its levels go up now, and the
        // slot is made after their copy, at the next submission.
        if crate::texevents::takes(&view) {
            crate::texevents::placed(&view);
            if handle != 0 {
                event_record(handle, view);
            }
            return;
        }
        #[cfg(feature = "diagnostics")]
        crate::texevents::left(&view);
        placed_record(handle, &view);
    }
}

/// The record of `view`, a view of a mip handle (`crate::mips`), written at
/// the title slot `handle`, as a texture event's ([`event_record`]).
pub(crate) fn write_mip_view(handle: u64, view: View) {
    event_record(handle, view);
}

/// The record of a texture event's `view` (a placed texture of
/// `crate::texevents`, [`create_placed_srv`], or a view of a mip handle,
/// [`write_mip_view`]) written at the title slot `handle`, its slot made at
/// the next drain after the texture's copies.
///
/// The record is the slot's own (`crate::texevents::slot_writing`): a
/// making judges a record of the registry by whether it is the slot's own
/// or copied into it (`crate::texevents::hold`), and so the record it reads
/// and the slot's own record it compares with must be of one time. Every
/// making holds its host heap's lock over the slot's records
/// (`host::HostHeap::mirror_by`) from its read of the record to the end of
/// its judgement; the record and its note as the slot's own are written
/// under that lock ([`apart_from_makings`]), so a making reads both before
/// the write or both after it.
fn event_record(handle: u64, view: View) {
    let [i, generation] = whole_words(&view, false).unwrap_or_else(|| table_words(view.clone()));
    let carried = stage::carry(&view, i, generation);
    #[cfg(feature = "diagnostics")]
    RECORDS[EVENT_WRITES].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    apart_from_makings(handle, || {
        crate::texevents::slot_writing(handle, u64::from(generation) << 32 | u64::from(i));
        write_words(handle, i, generation, Some(carried));
    });
    crate::texevents::slot_written(handle);
}

/// Runs `f`, a write at `handle`, while no making of the slot's host slot
/// runs: under its host heap's lock over the slots' records
/// (`host::HostHeap::apart`), or, before the host heap is made, under the
/// lock its making replays the slots written by then under ([`Heap::host`]).
/// `f` may take the texture registry's lock (after those, as every making
/// does) and no lock of this module's.
fn apart_from_makings<R>(handle: u64, f: impl FnOnce() -> R) -> R {
    let Some((heap, index)) = shader_slot(handle) else {
        return f();
    };
    if let Some(host) = heap.host.get() {
        return match host {
            Some(host) => host.apart(index, f),
            None => f(),
        };
    }
    let pending = heap.pending.lock().unwrap_or_else(|e| e.into_inner());
    match heap.host.get() {
        Some(Some(host)) => {
            drop(pending);
            host.apart(index, f)
        }
        _ => f(),
    }
}

pub(crate) extern "system" fn create_placed_uav(
    _: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    let _zone = caipi_tracy::zone_fine!("views: the title creates a view");
    if let (Some(resource), Some(desc)) = (words(resource), words(desc)) {
        let resource = crate::resource::placed_desc_key(&resource);
        let desc = normalize_placed_desc(true, &desc);
        placed_record(handle, &View::Placed(true, resource, desc));
    }
}

/// [`record`] of a view of placed memory, its descriptions normalized
/// ([`normalize_placed_desc`], `crate::resource::placed_desc_key`): a view of per-frame memory has
/// its host view made now, by the calling thread, and its record carries
/// the slot, or it reads bytes of the fed heap and its record carries their
/// place ([`Record::carried`], `stage::carry`).
fn placed_record(handle: u64, view: &View) {
    if handle == 0 {
        return;
    }
    let [i, generation] = whole_words(view, true).unwrap_or_else(|| table_words(view.clone()));
    let carried = stage::carry(view, i, generation);
    write_words(handle, i, generation, Some(carried));
    // With the padding normalized ([`normalize_placed_desc`]) a view of a
    // texture placed where one of the same shape was gets the record that
    // view had, so the slot would be taken for unchanged and keep the old
    // texture's copy, which the old texture's release then makes null (black
    // squares until something makes the slot again, seen at load-in). The
    // title's create always makes the slot, as every create did when the
    // padding made each record new.
    if let Some((heap, index)) = shader_slot(handle)
        && let Some(Some(host)) = heap.host.get()
    {
        host.remake(index, handle, host::By::Write);
        return;
    }
    mirror(handle, host::By::Write);
}

/// Device method.
pub(crate) extern "system" fn create_sampler(_: This, desc: *const [u32; 13], handle: u64) {
    if let Some(desc) = words(desc) {
        record(handle, View::Sampler(desc));
    }
}

/// Device method 0x1e8.
pub(crate) extern "system" fn create_sampler_x(_: This, desc: *const [u32; 27], handle: u64) {
    if let Some(desc) = words(desc) {
        record(handle, View::ConsoleSampler(desc));
    }
}

/// Device method: `count` descriptors of `kind` from `src` to `dst`.
pub(crate) extern "system" fn copy_simple(_: This, count: u32, dst: u64, src: u64, kind: u32) {
    let _zone = caipi_tracy::zone_fine!("views: the title copies views");
    let step = u64::from(increment(kind).unwrap_or(0));
    if dst == 0 || src == 0 {
        return;
    }
    let len = u64::from(count) * step;
    // Inside a rewrite of a global block's table, each persistent table met
    // is counted as under it before its words change.
    if kind == VIEWS_KIND {
        crate::tablefill::rewrite_writing(dst, len);
    }
    // Slot by slot, each write counted in its stripe ([`writing`]); from
    // the last slot back where the destination overlaps the source past
    // its start, as a copy of the whole range would.
    let back = dst > src && dst < src + len;
    let whole = kind == VIEWS_KIND && src.is_multiple_of(32) && stored_whole(dst);
    for k in 0..u64::from(count) {
        let at = (if back { u64::from(count) - 1 - k } else { k }) * step;
        // A view's record on 32 bytes at both ends: read by two loads of 16
        // bytes, each a half of one record, and stored whole. (Not compared
        // with what is there first: that would wait for a line the
        // translating threads hold, where a store waits for nothing, and
        // what follows the copy is owed whether the bytes change or not.)
        if whole {
            // SAFETY: as below, on 32 bytes.
            unsafe { store_record(dst + at, read_words::<8>(src + at)) };
            continue;
        }
        let _writing = writing(dst + at);
        // SAFETY: both ranges are descriptor slots the title owns.
        unsafe { std::ptr::copy((src + at) as *const u8, (dst + at) as *mut u8, step as usize) };
    }
    mirror_range(dst, count, step, host::By::Write);
    // The only writes into the title's persistent tables.
    if kind == VIEWS_KIND {
        crate::tablefill::written(dst, len);
    }
}

/// Device method: ranges of descriptors (start and count each) gathered
/// from the sources and scattered to the destinations, in order.
#[allow(clippy::too_many_arguments)] // the method's own arguments
pub(crate) extern "system" fn copy(
    _: This,
    dst_ranges: u32,
    dst_starts: *const u64,
    dst_sizes: *const u32,
    src_ranges: u32,
    src_starts: *const u64,
    src_sizes: *const u32,
    kind: u32,
) {
    let _zone = caipi_tracy::zone_fine!("views: the title copies views");
    let Some(step) = increment(kind) else {
        return;
    };
    if dst_starts.is_null() || src_starts.is_null() {
        return;
    }
    // Each range as (start, count), read in place as it is reached (no
    // lists built per call); a null size array means one
    // descriptor per range.
    let range = |i: usize, starts: *const u64, sizes: *const u32| -> (u64, u32) {
        // SAFETY: the title passes that many starts and sizes (or null
        // sizes); callers keep `i` below the count it gave.
        unsafe { (*starts.add(i), if sizes.is_null() { 1 } else { *sizes.add(i) }) }
    };
    let mut next_dst = 0usize;
    let (mut to, mut room) = (0u64, 0u32);
    for i in 0..src_ranges as usize {
        let (mut from, mut left) = range(i, src_starts, src_sizes);
        while left > 0 {
            while room == 0 {
                if next_dst >= dst_ranges as usize {
                    return;
                }
                (to, room) = range(next_dst, dst_starts, dst_sizes);
                next_dst += 1;
            }
            let n = left.min(room);
            copy_simple(std::ptr::null(), n, to, from, kind);
            let bytes = u64::from(n) * u64::from(step);
            (to, from, room, left) = (to + bytes, from + bytes, room - n, left - n);
        }
    }
}

/// The view recorded at `handle`, if one is.
pub(crate) fn rtv_record(handle: u64) -> Option<RtvRecord> {
    tagged_record(handle, RTV_TAG)
}

/// The depth view recorded at `handle`, if one is.
pub(crate) fn dsv_record(handle: u64) -> Option<RtvRecord> {
    tagged_record(handle, DSV_TAG)
}

fn tagged_record(handle: u64, tag: u32) -> Option<RtvRecord> {
    if handle == 0 {
        return None;
    }
    // SAFETY: the handle is a descriptor slot the title passes back.
    let record = unsafe { (handle as *const RtvRecord).read_unaligned() };
    (record.tag == tag).then_some(record)
}

/// Device method.
pub(crate) extern "system" fn create_heap(
    _: This,
    desc_ptr: *const HeapDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc_ptr.as_ref() }) else {
        return E_INVALIDARG;
    };
    let Some(size) = increment(desc.kind).map(|i| u64::from(i) * u64::from(desc.count.max(1)))
    else {
        return E_INVALIDARG;
    };
    // SAFETY: read only as a hint: a title that passes the plain
    // description has its own stack or data after it.
    let placement = unsafe { desc_ptr.add(1).cast::<Placement>().read_unaligned() };
    // shortcut: a placement is recognised by its size matching the count,
    // since the plain and extended descriptions share the slot and the
    // interface version; find the flag that tells them apart if a title
    // trips over this.
    let placed = placement.address != 0 && placement.size == size;
    tracing::debug!(?desc, placed, "descriptor heap: created");
    let (start, memory) = if placed {
        (placement.address, None)
    } else {
        match Memory::zeroed(size, 64) {
            Ok(memory) => (memory.address(), Some(memory)),
            Err(hr) => return hr,
        }
    };
    let visible = desc.flags & SHADER_VISIBLE != 0 && matches!(desc.kind, VIEWS_KIND | SAMPLERS);
    let heap = Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc,
        start,
        memory,
        host: std::sync::OnceLock::new(),
        pending: Default::default(),
    });
    if visible {
        let at = std::ptr::from_ref::<Heap>(&heap) as usize;
        shader_heaps_change(|heaps| heaps.push((start, start + size, at)));
    }
    object::hand_out(DESCRIPTOR_HEAP, heap, iid, &HEAP_IIDS, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &HEAP_IIDS).then_some(this);
    object::answer(DESCRIPTOR_HEAP, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}
extern "system" fn desc(this: This, out: *mut HeapDesc) {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a description.
        unsafe { out.write(heap(this).desc) };
    }
}
/// The same address for the CPU and the GPU start.
extern "system" fn start(this: This) -> u64 {
    heap(this).start
}

/// IUnknown 3, object 4, device child 1, heap 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<DESCRIPTOR_HEAP, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = desc as *const (); // 0x40
    f[9] = start as *const (); // 0x48 CPU
    f[10] = start as *const (); // 0x50 GPU
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::{SHAPE_NUMBERS_SETS, SHAPES, Shape, due, fill_text, normalize_placed_desc, shape_hash, shape_of};

    /// A word that looks random, for the tests below.
    fn next(seed: &mut u64) -> u32 {
        *seed = seed.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
        (*seed >> 33) as u32
    }

    /// Descriptions normalized as the title's create does give the shape
    /// the raw ones give, whatever lies in their padding.
    #[test]
    fn a_shape_of_normalized_words_is_the_shape() {
        let mut seed = 1;
        for i in 0..4_000u32 {
            let resource: [u32; 14] = std::array::from_fn(|_| next(&mut seed));
            let mut desc: [u32; 16] = std::array::from_fn(|_| next(&mut seed));
            desc[1] = i % 13;
            for unordered in [false, true] {
                let clean = (crate::resource::placed_desc_key(&resource), normalize_placed_desc(unordered, &desc));
                assert_eq!(super::shape_as_is(unordered, &clean.0, &clean.1), shape_of(unordered, &resource, &desc));
            }
        }
    }

    /// A thread's list of shapes says a number only for the shape it was
    /// kept for, and has the last two of a set.
    #[test]
    fn a_thread_s_shapes_keep_the_last_two_of_a_set() {
        let mut kept = super::ShapeNumbers { sets: Vec::new(), ways: Vec::new() };
        let shape = |n: u32| -> Shape { (n % 2 == 1, [n; 14], [0; 14]) };
        // The same set for all, and the same hash for 3 and 4.
        let h = |n: u32| if n == 4 { 3 << 20 } else { u64::from(n) << 20 };
        assert_eq!(kept.get(&shape(1), h(1)), None);
        kept.keep(shape(1), h(1), 11);
        kept.keep(shape(2), h(2), 12);
        assert_eq!((kept.get(&shape(2), h(2)), kept.get(&shape(1), h(1))), (Some(12), Some(11)));
        // 1 was asked for last: 2 makes room.
        kept.keep(shape(3), h(3), 13);
        assert_eq!((kept.get(&shape(1), h(1)), kept.get(&shape(2), h(2))), (Some(11), None));
        assert_eq!((kept.get(&shape(3), h(3)), kept.get(&shape(4), h(4))), (Some(13), None));
        kept.keep(shape(4), h(4), 14);
        assert_eq!((kept.get(&shape(4), h(4)), kept.get(&shape(3), h(3))), (Some(14), Some(13)));
        // An empty way answers nobody, not even for the shape of zeros.
        assert_eq!(kept.get(&shape(0), 5), None);
    }

    /// A record stored whole is the record a counted write leaves, and a
    /// reader beside a thread that stores two in turn finds one of them, or
    /// a mix that carries nothing.
    #[test]
    fn a_record_stored_whole_is_read_as_one() {
        use super::{Record, VIEW_TAG, read_record, stage, staged_record_of, store_record};
        #[repr(align(32))]
        struct Slot([u32; 8]);
        let mut slot = Slot([0; 8]);
        let handle = &raw mut slot.0 as u64;
        let record = |i: u32, at: u64| {
            let r = Record { i, generation: 2 << 30 | 7, carried: [0; 5] };
            let [a, b, c, d, e] = stage::bytes_words(&r, at, i);
            [VIEW_TAG, r.i, r.generation, a, b, c, d, e]
        };
        let two = [record(0x100, 0x1_2345_6780), record(0x200, 0x9_8765_4320)];
        for words in two {
            // SAFETY: the slot above, on 32 bytes.
            unsafe { store_record(handle, words) };
            assert_eq!(read_record::<8>(handle), words);
        }
        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    for words in two {
                        // SAFETY: as above.
                        unsafe { store_record(handle, words) };
                    }
                }
            });
            // (Said once the other thread is told to stop: a failure here
            // would leave it storing, and this scope waiting for it.)
            let wrong = (0..2_000_000).find_map(|_| {
                let words = read_record::<8>(handle);
                if !two.iter().any(|t| t[..4] == words[..4]) {
                    return Some(("a mix in the first half", words));
                }
                let carried = stage::carried_bytes(&staged_record_of(words)?);
                (!two.contains(&words) && carried.is_some()).then_some(("a mix carries", words))
            });
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            assert!(wrong.is_none(), "{wrong:x?}");
        });
    }

    #[test]
    fn a_shape_s_hash_tells_its_words_apart() {
        let shape = |i: u32| -> Shape {
            // As the title's are: the same words but a size, here and there.
            let mut s = (false, [1, 0, i * 16, 0, 1, 1, 0, 1, 0, 1, 0, 0, 0, 0], [0, 1, 5768, 0, 0, i * 4, 0, 1, 0, 0, 0, 0, 0, 0]);
            s.0 = i % 2 == 1;
            s
        };
        let mut hashes: Vec<u64> = (0..20_000).map(|i| shape_hash(&shape(i))).collect();
        // The bits that place it, in a thread's sets and in the index.
        let (mut sets, mut places) = (vec![0u32; SHAPE_NUMBERS_SETS], vec![0u32; 1 << 8]);
        for h in &hashes {
            sets[*h as usize % SHAPE_NUMBERS_SETS] += 1;
            places[(h >> 56) as usize] += 1;
        }
        for count in sets.iter().chain(&places) {
            assert!((30..140).contains(count), "of 78 on the average: {count}");
        }
        hashes.sort_unstable();
        hashes.dedup();
        assert_eq!(hashes.len(), 20_000);
        // Each word, and which one it is, counts.
        let base = shape_hash(&shape(0));
        let mut one = Vec::new();
        for word in 0..28 {
            let mut s = shape(0);
            if word < 14 { s.1[word] ^= 0x100 } else { s.2[word - 14] ^= 0x100 };
            one.push(shape_hash(&s));
        }
        one.push(base);
        one.sort_unstable();
        one.dedup();
        assert_eq!(one.len(), 29);
    }

    #[test]
    fn fill_line_is_due_once_per_interval() {
        let next = std::sync::atomic::AtomicU64::new(0);
        assert!(due(&next, 10, 300_000));
        assert!(!due(&next, 10, 300_000));
        assert!(!due(&next, 300_009, 300_000));
        assert!(due(&next, 300_010, 300_000));
        assert!(!due(&next, 300_011, 300_000));
    }

    #[test]
    fn fill_text_names_counts_and_cap() {
        let full = fill_text(SHAPES as u64, 1 << 20, 1 << 20, 42);
        assert!(full.contains(&format!("shapes {SHAPES} of {SHAPES} (100.0%)")), "{full}");
        assert!(full.contains("entries without a resource 1048576 (cap 1048576)"), "{full}");
        assert!(full.ends_with("since the last line: 42"), "{full}");
        let empty = fill_text(0, 0, 0, 0);
        assert!(empty.contains("(0.0%)") && empty.contains("(no cap)"), "{empty}");
    }

    /// The copy is published under `MADE_LATE`'s lock, and its texture is
    /// in the list once that lock is let go.
    #[test]
    fn publish_texture_made_publishes_under_the_drains_lock() {
        use super::{MADE_LATE, publish_texture_made};
        let resource = 0x2266_0001_usize;
        let mut ran = false;
        publish_texture_made(resource, || {
            assert!(MADE_LATE.try_lock().is_err(), "publish ran outside MADE_LATE's lock");
            ran = true;
        });
        assert!(ran);
        let mut made = MADE_LATE.lock().unwrap();
        assert!(made.contains(&resource));
        made.retain(|&r| r != resource);
    }

    #[test]
    fn normalize_placed_desc_preserves_tex1d_array_srv_min_lod_clamp() {
        let mut a = [0xDEAD_BEEF; 16];
        a[0] = 28; // DXGI_FORMAT_R8G8B8A8_UNORM
        a[1] = 3; // D3D12_SRV_DIMENSION_TEXTURE1DARRAY
        a[2] = 0x1688; // Shader4ComponentMapping
        a[3] = 0xCAFE_BABE; // alignment padding (must be zeroed)
        a[4] = 0; // MostDetailedMip
        a[5] = 4; // MipLevels
        a[6] = 1; // FirstArraySlice
        a[7] = 2; // ArraySize
        a[8] = 2.0f32.to_bits(); // ResourceMinLODClamp (must survive)
        a[9] = 0xBAAD_F00D; // union tail padding (must be zeroed)
        a[10] = 0x1111_2222; // placed address lo
        a[11] = 0x0000_0001; // placed address hi
        // a[12..16] stay 0xDEAD_BEEF (console trailing fields, must be zeroed)

        let norm_a = normalize_placed_desc(false, &a);
        assert_eq!(norm_a[3], 0, "SRV alignment padding word 3 must be zeroed");
        assert_eq!(
            norm_a[8],
            2.0f32.to_bits(),
            "Texture1DArray SRV ResourceMinLODClamp (word 8) must be preserved"
        );
        assert_eq!(norm_a[9], 0, "SRV union tail word 9 must be zeroed");
        assert_eq!(norm_a[10], a[10]);
        assert_eq!(norm_a[11], a[11]);
        assert_eq!(&norm_a[12..], &[0, 0, 0, 0], "console trailing words 12..16 must be zeroed");

        let mut b = a;
        b[8] = 3.0f32.to_bits();
        let resource = [0u32; 14];
        assert_ne!(
            shape_of(false, &resource, &a).0,
            shape_of(false, &resource, &b).0,
            "Texture1DArray SRVs with different ResourceMinLODClamp must produce distinct Shape keys"
        );

        let mut a_dirty = a;
        a_dirty[3] = 0x1234_5678;
        a_dirty[9] = 0x8765_4321;
        a_dirty[12] = 0xAAAA_BBBB;
        assert_eq!(
            shape_of(false, &resource, &a).0,
            shape_of(false, &resource, &a_dirty).0,
            "identical Texture1DArray SRVs with different padding/tail garbage must produce the same Shape key"
        );

        // UAV Texture1DArray uses 5 words (0..5); words 5..10 remain zeroed.
        let mut uav = [0xDEAD_BEEF; 16];
        uav[0] = 28;
        uav[1] = 3; // D3D12_UAV_DIMENSION_TEXTURE1DARRAY
        uav[2] = 0; // MipSlice
        uav[3] = 1; // FirstArraySlice
        uav[4] = 2; // ArraySize
        uav[10] = 0x3333_4444;
        uav[11] = 0x0000_0002;
        let norm_uav = normalize_placed_desc(true, &uav);
        assert_eq!(&norm_uav[..5], &uav[..5]);
        assert_eq!(&norm_uav[5..10], &[0; 5]);
        assert_eq!(norm_uav[10], uav[10]);
        assert_eq!(norm_uav[11], uav[11]);
        assert_eq!(&norm_uav[12..], &[0; 4]);
    }

    #[test]
    fn copy_scatter_gather_handles_zero_sized_null_sizes_and_split_ranges() {
        use super::{VIEWS_KIND, copy, increment};

        let step = increment(VIEWS_KIND).unwrap() as usize;
        assert_eq!(step, 32);

        // Source has 5 distinct 32-byte slots; destination has 5 slots split across
        // [0, 2, 0, 3] ranges while source is split across [1, 0, 4].
        let mut src_buf = vec![0u8; 5 * step];
        for i in 0..5 {
            src_buf[i * step..(i + 1) * step].fill((0xA0 + i) as u8);
        }
        let mut dst_buf = vec![0u8; 5 * step];
        let src_base = src_buf.as_ptr() as u64;
        let dst_base = dst_buf.as_mut_ptr() as u64;

        let src_starts = [src_base, src_base + step as u64, src_base + step as u64];
        let src_sizes = [1u32, 0, 4];
        let dst_starts = [dst_base, dst_base, dst_base + 2 * step as u64, dst_base + 2 * step as u64];
        let dst_sizes = [0u32, 2, 0, 3];

        copy(
            std::ptr::null(),
            dst_starts.len() as u32,
            dst_starts.as_ptr(),
            dst_sizes.as_ptr(),
            src_starts.len() as u32,
            src_starts.as_ptr(),
            src_sizes.as_ptr(),
            VIEWS_KIND,
        );
        assert_eq!(dst_buf, src_buf);

        // Null size arrays mean 1 descriptor per range.
        let mut dst_one = vec![0u8; 2 * step];
        let s1 = [src_base + 4 * step as u64, src_base];
        let d1 = [dst_one.as_mut_ptr() as u64, dst_one.as_mut_ptr() as u64 + step as u64];
        copy(
            std::ptr::null(),
            2,
            d1.as_ptr(),
            std::ptr::null(),
            2,
            s1.as_ptr(),
            std::ptr::null(),
            VIEWS_KIND,
        );
        assert_eq!(&dst_one[..step], &src_buf[4 * step..5 * step]);
        assert_eq!(&dst_one[step..], &src_buf[..step]);
    }

    /// `Heap::handle/index/end` shift by `increment_shift`: the same answers
    /// as multiplying and dividing by `increment` for every heap type.
    #[test]
    fn heap_index_by_shift_equals_the_divide_for_every_kind() {
        use super::{increment, increment_shift, test_view_heap};
        for (kind, step) in [(0u32, 32u64), (1, 16), (2, 128), (3, 128)] {
            assert_eq!(increment(kind).map(u64::from), Some(step));
            assert_eq!(1u64 << increment_shift(kind).unwrap(), step);
            let mut heap = test_view_heap();
            heap.desc.kind = kind;
            heap.desc.count = 1000;
            heap.start = 0x7FF6_1234_5000;
            let count = u64::from(heap.desc.count);
            assert_eq!(heap.end(), heap.start + step * count);
            assert_eq!(heap.handle(heap.desc.count), None);
            assert_eq!(heap.index(heap.start - 1), None);
            assert_eq!(heap.index(heap.end()), None);
            for at in (0..step * count + 3 * step).step_by(7).chain([step * count - 1]) {
                let divided = at / step;
                let want = (divided < count).then_some(divided as u32);
                assert_eq!(heap.index(heap.start + at), want, "kind {kind} at {at}");
            }
            for i in [0u32, 1, 17, 999] {
                assert_eq!(heap.handle(i), Some(heap.start + u64::from(i) * step));
            }
        }
        let mut other = test_view_heap();
        other.desc.kind = 4;
        assert_eq!((other.end(), other.handle(0), other.index(other.start)), (other.start, None, None));
        assert_eq!(increment(4), None);
    }

    #[test]
    fn mirror_range_queues_what_per_slot_mirror_would() {
        use super::{VIEWS_KIND, copy_simple, shader_heaps_change, test_view_heap};
        let step = 32u64;
        let mut buf = vec![0u8; 64 * 32];
        let src = vec![0u8; 64 * 32];
        let base = buf.as_mut_ptr() as u64;
        let mut heap = test_view_heap(); // 32 slots, shader-visible, no host heap
        heap.start = base + 16 * step;
        let at = std::ptr::from_ref::<super::Heap>(&heap) as usize;
        shader_heaps_change(|h| h.push((heap.start, heap.end(), at)));
        let s = src.as_ptr() as u64;
        copy_simple(std::ptr::null(), 8, base + 10 * step, s, VIEWS_KIND); // starts below the heap
        copy_simple(std::ptr::null(), 3, base + 20 * step, s, VIEWS_KIND); // inside
        copy_simple(std::ptr::null(), 4, base + 46 * step, s, VIEWS_KIND); // runs past the end
        let pending = heap.pending.lock().unwrap().clone();
        shader_heaps_change(|h| h.retain(|&(_, _, h)| h != at));
        assert_eq!(pending, [0, 1, 4, 5, 6, 30, 31]);
    }

    #[test]
    fn words_for_racing_on_one_new_view_makes_one_entry() {
        use super::{VIEWS, View, words_for};
        use std::sync::{Arc, Barrier};
        let mut raw = [0u32; 13];
        raw[0] = 0x2267_0001;
        let v = View::Sampler(raw);
        let b = Arc::new(Barrier::new(8));
        let hs: Vec<_> = (0..8)
            .map(|_| {
                let (b, v) = (b.clone(), v.clone());
                std::thread::spawn(move || {
                    b.wait();
                    words_for(v)
                })
            })
            .collect();
        let words: Vec<[u32; 2]> = hs.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(words.iter().all(|w| *w == words[0]));
        let views = VIEWS.read().unwrap();
        assert_eq!(views.list.iter().filter(|(x, _)| *x == v).count(), 1);
        assert_eq!(views.index.get(&v), Some(&words[0][0]));
    }

    fn clock_views() -> super::Views {
        super::Views {
            list: Vec::new(),
            index: std::collections::BTreeMap::new(),
            by_resource: std::collections::BTreeMap::new(),
            free: Vec::new(),
            ownerless: std::collections::VecDeque::new(),
            asked_again: Vec::new(),
            shapes: 0,
        }
    }

    fn clock_ownerless(n: u64) -> super::View {
        super::View::Constant(0x1_0000 + n * 256, 256)
    }

    fn clock_kept(views: &super::Views, n: u64) -> bool {
        views.index.contains_key(&clock_ownerless(n))
    }

    #[test]
    fn unlimited_hits_do_not_allocate_second_chance_bits() {
        let mut v = clock_views();
        for n in 0..130 {
            let words = v.entry_kept(clock_ownerless(n), 0);
            assert_eq!(v.entry_kept(clock_ownerless(n), 0), words);
        }
        assert_eq!(v.ownerless.len(), 130);
        assert_eq!(v.asked_again.capacity(), 0);
    }

    #[test]
    fn past_the_cap_the_oldest_view_not_asked_for_again_goes() {
        let mut v = clock_views();
        for n in 0..4 {
            v.entry_kept(clock_ownerless(n), 4);
        }
        v.entry_kept(clock_ownerless(0), 4);
        v.entry_kept(clock_ownerless(4), 4);
        assert!(clock_kept(&v, 0));
        assert!(!clock_kept(&v, 1));
        assert!((2..5).all(|n| clock_kept(&v, n)));
        assert_eq!(v.ownerless.len(), 4);
    }

    #[test]
    fn a_second_chance_is_used_up_when_not_asked_for_again() {
        let mut v = clock_views();
        for n in 0..4 {
            v.entry_kept(clock_ownerless(n), 4);
        }
        v.entry_kept(clock_ownerless(0), 4);
        for n in 4..8 {
            v.entry_kept(clock_ownerless(n), 4);
        }
        assert!(!clock_kept(&v, 0));
        assert!((4..8).all(|n| clock_kept(&v, n)));
        assert_eq!(v.ownerless.len(), 4);
    }

    #[test]
    fn every_view_asked_for_again_still_keeps_the_cap() {
        let mut v = clock_views();
        for n in 0..4 {
            v.entry_kept(clock_ownerless(n), 4);
        }
        for n in 0..4 {
            v.entry_kept(clock_ownerless(n), 4);
        }
        v.entry_kept(clock_ownerless(4), 4);
        assert_eq!(v.ownerless.len(), 4);
        assert_eq!((0..5).filter(|&n| clock_kept(&v, n)).count(), 4);
        assert!(!clock_kept(&v, 0) && clock_kept(&v, 4));
    }

    #[test]
    fn a_freed_entry_made_again_for_another_view_starts_without_a_chance() {
        let mut v = clock_views();
        for n in 0..2 {
            v.entry_kept(clock_ownerless(n), 2);
        }
        v.entry_kept(clock_ownerless(1), 2);
        v.entry_kept(clock_ownerless(2), 2);
        assert!(!clock_kept(&v, 0));
        let [i, _] = v.entry_kept(clock_ownerless(3), 2);
        assert!(clock_kept(&v, 1) && !clock_kept(&v, 2) && clock_kept(&v, 3));
        assert_eq!(v.list[i as usize].0, clock_ownerless(3));
    }
}
