//! Draws on the host GPU (decision 0007, step 3). A list keeps the state
//! the title sets for its draws (pipeline, descriptor heaps, root
//! arguments, vertex and index buffers, targets); each draw then brings the
//! host list up to date: the host pipeline and our root signature, the
//! user data the translated shaders read, the host copies of the buffers
//! and descriptors they read, and the states of the textures involved.
//! State the host keeps across draws (viewports, scissors, blend factor,
//! stencil reference, topology, targets) is set on the host list as the
//! title sets it.

use std::sync::atomic::{AtomicU64, Ordering};

use caipi_shader::{ResourceType, RootType, UsedResource};

use crate::askwhy::{Ask, Who};
use crate::descriptor::View;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;
use crate::tablefill::Described;

/// A root argument as the title set it.
#[derive(Debug, Clone, Default)]
enum Root {
    #[default]
    None,
    /// A descriptor table's first descriptor (an address in a heap).
    Table(u64),
    Constants(Vec<u32>),
    /// A root view's GPU address, and the size the engine's setter stored
    /// for it right before the bind (`crate::rootsize`; 0: none).
    View(u64, u64),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct VertexView {
    address: u64,
    size: u32,
    stride: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct IndexView {
    address: u64,
    size: u32,
    format: u32,
}

/// What a depth view does with its texture ([`depth_state`]): writes it
/// or only tests it, as the legacy state of each
/// (`crate::host::HostList::uses`).
const DEPTH_WRITE: u32 = 0x10;
const DEPTH_READ: u32 = 0x20;

thread_local! {
    /// While a stage's tables are walked (`State::bind`): whether that
    /// stage's shader can store to buffers (`Translated::stores`).
    static STORES: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// The grid of pixels last read after a draw on this thread
    /// (`State::cells_after`): the host list, the target and the grid's
    /// first slot. The next draw there takes it as its "before".
    #[cfg(feature = "diagnostics")]
    static CELLS_READ: std::cell::Cell<(usize, usize, u64)> = const { std::cell::Cell::new((0, 0, 0)) };
    /// While a draw or dispatch is prepared (`State::bind`): the title
    /// textures its views move to unordered access, and those it reads
    /// through a view in another format that is a view of the texture
    /// itself (`crate::formatviews`).
    static CAST_USE: std::cell::RefCell<CastUse> = const {
        std::cell::RefCell::new(CastUse {
            written: Vec::new(),
            #[cfg(feature = "diagnostics")]
            read: Vec::new(),
            #[cfg(feature = "diagnostics")]
            both: false,
        })
    };
}

/// The pixel shaders of the title's decoration bake (the title:
/// `PS_BakeDecorations_*`), by the first 16 hex digits of their hash as the
/// frame listings print it. They draw into a 256x256 corner of 2048x2048
/// targets and name no texture in a table.
pub(crate) const BAKE_PIXEL_SHADERS: [&str; 12] = [
    // PS_BakeDecorations_*
    "c0a7fe77b1862e10",
    "0d1575a396dfe513",
    "b7cfd8dda91ebb6b",
    "280967ad158cee0b",
    // PS_DecorationBlend_* (one-time character decoration passes)
    "fcee612943c008e0",
    "d126bcae5d5d8d26",
    // One-time env BRDF / area light / hair phase LUT integration:
    // dropped once, these targets stay zeroed (black skin, crushed interiors).
    "a467d848ace5810d",
    "8992ac65c3b6b5eb",
    "f9b6e2728e0628b0",
    "1b86ffadd1d70850",
    "8919e24c5ce2816a",
    "2a0d503ba0532798",
];

// A buffer range a shader names through an unordered access view is given
// to shaders as written (snapshot before the submission, compare and write
// back after) only if that shader's code can store to buffers. The title
// binds buffers its shaders only read through such views, and every range
// declared costs a snapshot and a compare of its bytes: 3.97 GB a frame in
// 31 submissions, 0.49 s of snapshots and 0.28 s of comparing.

/// What the quad sample mask does to a draw ([`State::quad_class`]).
#[derive(Clone, Copy)]
enum Quad {
    /// Every pixel of the quad as the pipeline's own sample mask has it: drawn
    /// with the pipeline.
    Whole,
    /// Bit `(x & 1) | (y & 1) << 1` set: the pixel at window position (x, y)
    /// has a sample enabled; and whether a pixel has some of its samples but
    /// not all (drawn as if all were: the variant kills whole pixels).
    Pixels(u32, bool),
}

/// Diagnostics: the quad sample mask's counts ([`quad_report`]).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
enum QuadN {
    /// Per frame: masks set, of them not all enabled, of those put back by a
    /// pipeline set before a draw used them, and of those a draw used (of
    /// several set before one draw, the last).
    Set,
    SetOther,
    ResetUnused,
    UsedSets,
    /// Per frame: draws with a mask other than their pipeline's, by the
    /// pixels of the quad it enables (none: drawn for what their first stage
    /// stores), then 1 to 4.
    Pixels0,
    Pixels1,
    Pixels2,
    Pixels3,
    Pixels4,
    /// Per frame: of those, drawn with the variant, drawn whole, and with a
    /// pixel of only some of its samples; draws not recorded (no pixel).
    Variant,
    Whole,
    Partial,
    Skipped,
    /// Since the start: pixel programs' variants translated, of programs the
    /// console depth-tests before they run, of those storing through views;
    /// variant pipelines made, of them given a pixel stage.
    Translated,
    TranslatedFirst,
    TranslatedFirstStores,
    Made,
    MadeStage,
}

#[cfg(feature = "diagnostics")]
static QUAD: [AtomicU64; 18] = [const { AtomicU64::new(0) }; 18];

#[cfg(feature = "diagnostics")]
fn quad_count(n: impl Into<usize>, by: u64) {
    QUAD[n.into()].fetch_add(by, Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
impl From<QuadN> for usize {
    fn from(n: QuadN) -> usize {
        n as usize
    }
}

/// Diagnostics: a pixel program's quad mask variant was translated; whether the
/// console depth-tests the program before it runs, and whether it stores.
#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_translated(first: bool, stores: bool) {
    quad_count(QuadN::Translated, 1);
    if first {
        quad_count(QuadN::TranslatedFirst, 1);
        if stores {
            quad_count(QuadN::TranslatedFirstStores, 1);
        }
    }
}

/// Diagnostics: a quad mask variant pipeline was made; whether it was given a
/// pixel stage.
#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_made(stage: bool) {
    quad_count(QuadN::Made, 1);
    if stage {
        quad_count(QuadN::MadeStage, 1);
    }
}

/// Diagnostics: each distinct quad sample mask value, the first time it is set
/// (at most 1,024 of them).
#[cfg(feature = "diagnostics")]
fn quad_value_seen(mask: u64) {
    static SEEN: std::sync::Mutex<Option<crate::host::FastSet<u64>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    if seen.len() < 1024 && seen.insert(mask) {
        let fields = [0, 1, 2, 3].map(|i| format!("{:#06x}", (mask >> (16 * i)) & 0xffff));
        tracing::debug!(
            frame = crate::frame::current(),
            "quad sample mask: first set: {mask:#018x} (by pixel of the quad, x even y even, x odd y even, x even y \
             odd, x odd y odd: {})",
            fields.join(" ")
        );
    }
}

/// The quad sample mask lines (diagnostics), per frame and since the start.
#[cfg(feature = "diagnostics")]
fn quad_report(frames: f64) {
    use QuadN::*;
    let take = |n: QuadN| QUAD[n as usize].swap(0, Ordering::Relaxed) as f64 / frames;
    let [set, other, reset, used] = [Set, SetOther, ResetUnused, UsedSets].map(take);
    let [p0, p1, p2, p3, p4] = [Pixels0, Pixels1, Pixels2, Pixels3, Pixels4].map(take);
    let [variant, whole, partial, skipped] = [Variant, Whole, Partial, Skipped].map(take);
    let total = |n: QuadN| QUAD[n as usize].load(Ordering::Relaxed);
    tracing::debug!(
        "  quad sample mask, per frame: {set:.1} set ({other:.1} not all enabled, {used:.1} of those used by a draw, \
         {reset:.1} put back by a pipeline set before any draw used them); draws with a mask other than their \
         pipeline's: {:.1} by the pixels of the quad enabled: 1 {p1:.1}, 2 {p2:.1}, 3 {p3:.1}, 4 (fewer samples) \
         {p4:.1}, none {p0:.1} (drawn for their stores); {variant:.1} drawn with the variant, {whole:.1} drawn whole \
         (its variant not made yet, or none), {partial:.1} with a pixel of only some of its samples enabled (drawn as \
         all of them); {skipped:.1} draws not recorded (no pixel enabled); since the start: {} pixel programs' \
         variants translated ({} of programs the console depth-tests before they run, {} of those storing through \
         views, which the variant runs for pixels the depth test rejects), {} variant pipelines made ({} given a pixel \
         stage)",
        p0 + p1 + p2 + p3 + p4,
        total(Translated),
        total(TranslatedFirst),
        total(TranslatedFirstStores),
        total(Made),
        total(MadeStage),
    );
}

/// The indirect lines (diagnostics): root views inside list blocks, per
/// frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_report(frames: f64) {
    split_report(frames);
    quad_report(frames);
    let views = UPLOAD_VIEWS[0].swap(0, Ordering::Relaxed);
    let bytes = UPLOAD_VIEWS[1].swap(0, Ordering::Relaxed);
    if views > 0 {
        tracing::debug!(
            "  root views inside a block their list handed out (the list's allocation method): {:.1} a frame, {:.3} MB \
             a frame of blocks shown from the list's upload memory, no copy of title memory",
            views as f64 / frames,
            bytes as f64 / 1e6 / frames,
        );
    }
}

/// Diagnostics: an unordered access view a command binds, as
/// [`State::note_views`] tells them apart: title memory `[start, end)`, or a
/// texture by the title's resource (a placed one by its memory's address).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewKey {
    Range(u64, u64),
    Texture(usize),
}

#[cfg(feature = "diagnostics")]
impl ViewKey {
    /// Whether the two name memory in common.
    fn meets(&self, other: &ViewKey) -> bool {
        match (self, other) {
            (ViewKey::Range(a, b), ViewKey::Range(c, d)) => a < d && c < b,
            (ViewKey::Texture(a), ViewKey::Texture(b)) => a == b,
            _ => false,
        }
    }
}

/// Diagnostics: a view bound in a host list: the title's barrier calls
/// ordering execute-indirect recorded into the list before its last bind,
/// and the barrier calls of any kind before its last bind by a command
/// that may store, if one did (`crate::barriers::epochs`).
#[cfg(feature = "diagnostics")]
struct Bound {
    key: ViewKey,
    ordering: u64,
    stored: Option<u64>,
}

/// Diagnostics: the unordered access views bound in one host list (its
/// number, [`HostList::id`]), whether an indirect execution of the title's
/// record was recorded into it, and the keys of the command in hand.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Views {
    list: u64,
    bound: Vec<Bound>,
    indirect: bool,
    keys: Vec<ViewKey>,
}

#[cfg(feature = "diagnostics")]
impl crate::host::Reuse for Views {
    fn reuse(&mut self) {
        self.list = 0;
        self.bound.reuse();
        self.indirect = false;
        self.keys.reuse();
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires D3D12; two real shader-visible heaps, no title"]
fn every_rebound_stride_table_lives_until_the_list_is_released() {
    let list = crate::host::host().unwrap().new_list().unwrap();
    let heaps = [crate::descriptor::test_view_heap(), crate::descriptor::test_view_heap()];
    let mut state = Box::<State>::default();
    for heap in &heaps {
        state.set_heaps(&[std::ptr::from_ref(heap.as_ref()).cast()]);
        let host = heap.host().unwrap();
        assert_eq!(state.heap_buffers(&list), host.strides_gpu());
    }
    for heap in &heaps {
        assert!(list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
    list.close();
    list.release();
    for heap in &heaps {
        assert!(!list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
    let host_pointers: Vec<usize> = heaps
        .iter()
        .map(|heap| std::ptr::from_ref(heap.host().unwrap()) as usize)
        .collect();
    {
        let mut guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = guard.get_or_insert_with(Default::default);
        for &at in &host_pointers {
            picks.entry(at).or_insert_with(Picks::default);
        }
    }
    drop(heaps);
    let guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
    for &at in &host_pointers {
        assert!(
            !guard.as_ref().is_some_and(|picks| picks.contains_key(&at)),
            "a destroyed heap's picks must go"
        );
    }
}

/// What one title list has set, and what its host list was last given.
#[derive(Default)]
pub(crate) struct State {
    hud_radar_group: u8,
    pipeline: usize,
    /// View heap, sampler heap.
    heaps: [usize; 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    vertex: [VertexView; 32],
    index: IndexView,
    /// Bound render target and depth resources, for their host states.
    targets: Vec<usize>,
    depth: usize,
    /// The bound targets as one number, for the zones of the card's time
    /// (`crate::cardzones::mark`): another set, another zone.
    targets_key: u64,
    /// What the bound depth view needs of its texture ([`depth_state`]):
    /// `DEPTH_WRITE` or `DEPTH_READ`.
    depth_state: u32,
    /// The host list's last uses of its textures (`HostList::uses_key`)
    /// and the depth view's use when the targets were last noted as used:
    /// while both are the same they are not noted again
    /// ([`State::targets_used`]). Dropped whenever the targets are set.
    targets_noted: Option<((u64, u64), u32)>,
    /// The title's primitive topology (the host's may differ).
    topology: u32,
    /// What the title set that goes straight onto the host list, kept for
    /// the host list that continues this one after a cut ([`State::replay`]):
    /// whether a topology was set, the render target and depth handles, the
    /// viewports, the scissors, the blend factor and the stencil reference.
    topology_set: bool,
    target_handles: Vec<u64>,
    depth_handle: u64,
    targets_set: bool,
    /// The views those handles named when the title set the targets: what
    /// the host list is given when the targets are set on it again
    /// ([`State::set_again`]), whatever the title wrote into the
    /// descriptors since.
    target_views: Vec<crate::descriptor::RtvRecord>,
    depth_view: Option<crate::descriptor::RtvRecord>,
    viewports: Vec<D3D12_VIEWPORT>,
    scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    /// The title's shading rate, packed as `crate::vrs` keeps it (0: 1x1,
    /// as a list starts). Set only with `CAIPI_VRS` on.
    shading_rate: u32,
    /// The rate + Tier 2 key the host list was last given for the title's draws
    /// ([`State::draw_shading_rate`]); [`unknown_shading_rate`]: not known
    /// (the list was reset or continued, or work not of the title's was
    /// recorded).
    host_shading_rate: u64,
    /// The host list may shade coarser than 1x1: a title's draw was given a
    /// rate other than 1x1 on it and nothing of ours set 1x1 since
    /// ([`State::own_pass`]).
    host_coarse: bool,
    /// The quad sample mask the title set since it last set a pipeline
    /// ([`State::set_quad_mask`]); none: the pipeline's own sample mask on all
    /// four pixels of the quad. A host list that continues this one after a
    /// cut needs nothing of it: every draw picks its pipeline and sets the
    /// mask's dword ([`State::quad_pipeline`]).
    quad_mask: Option<u64>,
    /// What the mask does to a draw with the host pipeline at this address
    /// ([`State::quad_class`]), until the title sets a mask or a pipeline.
    quad_classed: Option<(usize, Quad)>,
    /// The pixels of the quad the draw being bound enables, for its pixel
    /// stage's dword (`caipi_shader::emit::USER_QUAD_MASK`).
    quad_bits: u32,
    /// Diagnostics: a quad sample mask not all enabled was set and no draw has
    /// used it yet.
    #[cfg(feature = "diagnostics")]
    quad_unused: bool,
    /// Diagnostics: the unordered access views bound in the host list
    /// ([`State::note_views`]).
    #[cfg(feature = "diagnostics")]
    views: Views,
    /// What the host list has: pipeline, root signature, heaps.
    host_pipeline: usize,
    /// Graphics, compute.
    host_roots: [usize; 2],
    /// The root arguments the host list has under those root signatures.
    sent: Sent,
    host_heaps: [usize; 2],
    /// The host list ([`HostList::id`]) and the view heap's table (its GPU
    /// address) that [`State::heap_buffers`] and [`State::view_shifts`] last
    /// asked the list about: a bind of the same takes no lock of the list's.
    /// Cached `(list_id, heaps, gpu)` for `heap_buffers` ([0]) and `view_shifts` ([1]).
    heap_tables: [(u64, [usize; 2], u64); 2],
    /// The dynamic slots the list holds: title heap, first, count; given
    /// back when the list has run, is reset or released.
    dynamic: Vec<(usize, u32, u32)>,
    /// The host resources of the views made at single slots of the list's
    /// own that its tables' lists name (views not staged, unsigned twins):
    /// held until the list has run.
    held: Vec<HeldResource>,
    /// The state's place in the order of lists
    /// (`crate::descriptor::stage::Live`): live from its first bind of
    /// tables through lists until the list has run or is reset, so the
    /// staged slots its lists name stay what they show meanwhile, with
    /// nothing held for them.
    live: crate::descriptor::stage::Live,
    /// The recording's own place in that order, where it is an earlier one
    /// than `live`'s ([`State::adopt`]): both end together.
    early: crate::descriptor::stage::Live,
    /// The host list ([`HostList::id`]) that was last made to hold the fed
    /// heap's copy for the entries of tables' lists told
    /// ([`State::hold_fed`]).
    fed_held: u64,
    /// The staged slots the host list's tables named and made readable
    /// ([`Seen`]).
    seen: Seen,
    /// Root UAVs bound as one-view tables in this list: (title heap, title
    /// address; 0 for none, 0) → dynamic slot, and the host copy the slot
    /// shows: later draws of the list bring that one up to date, whatever
    /// copy the address would find by then (`shadow.rs` `tails`).
    root_uav_slots: crate::host::FastMap<(usize, u64, u64), RootSlot>,
    /// Graphics, compute: by root parameter, the view table the title bound
    /// there last, what describes it, and the list of a transient one
    /// ([`SlotTable`]).
    table_slots: [Vec<SlotTable>; 2],
    /// The lists of the title's persistent tables, by the table's index in
    /// its array (`crate::tablefill`): a persistent table is bound again
    /// at whatever slot with no fill, and its list stands while nothing
    /// wrote into it.
    persistent: crate::host::FastMap<u32, Box<Built>>,
    /// Recycled [`Built`] allocations for [`State::persistent`], capped so
    /// idle lists do not retain per-table scratch buffers indefinitely.
    built_pool: Vec<Box<Built>>,
    /// What stands in a list's place while [`State::stand`] has it: a list
    /// is taken out and put back by its pointer, at every bind of a table.
    lent: Option<Box<Built>>,
    /// Per-list state of the sun/lamp shadow chains for DLSS Ray Reconstruction
    /// (`crate::raw_shadows`); untouched until RR has upscaled a frame.
    raw_chains: crate::raw_shadows::Chains,
    /// Single dynamic slots the list took and has not used yet, and the
    /// title heap they are of.
    singles: (usize, Vec<u32>),
    /// The raw view of each scratch chunk that holds lists, by the title
    /// heap and the chunk's buffer: its dynamic slot; under chunk 0, the
    /// slot that reads zeros for null constant views
    /// ([`State::null_constants`]).
    list_views: crate::host::FastMap<(usize, usize), u32>,
    /// Per-list cache of single-slot SRV/UAV views created by [`State::view_entry`]
    /// for fed-heap `bytes` entries, keyed by `(heap_key, record words, kind)`
    /// (`crate::descriptor::record_view`): the slot only, made once
    /// (`CAIPI_BYTE_VIEWS_CACHE`); the view is made readable at every use.
    /// Only views of texture objects ([`byte_view_lasts`]), whose record words
    /// carry their table entry's generation, and with `CAIPI_CPU_PACK` views of
    /// bytes of the fed heap ([`fed_bytes_of`]). Emptied with the list's slots.
    byte_views: crate::host::FastMap<(usize, [u64; 4], u8), u32>,
    /// Staged slots of views of placed memory by their records' words
    /// ([`ByWords`]).
    by_words: ByWords,
    /// Single slots that show constants outside the fed heap
    /// ([`ConstantViews`]). Emptied with the list's slots.
    constant_views: ConstantViews,
    /// 1-entry MRU for `list_views`: `(heap_key, chunk, view_slot)`.
    last_list_view: (usize, usize, u32),
    /// Cached `stage::region_in(&host.heap)` result for `self.heaps[0]`:
    /// `(heap_key, staged_here)`.
    last_staged_heap: (usize, bool),
    /// The list ran and its dynamic slots were given back.
    tables_gone: bool,
    /// The blocks the list handed out to the title (`list.rs`,
    /// `allocate_upload`) since its reset.
    upload_blocks: Vec<UploadBlock>,
    /// The host lists the recording was continued on (cuts at waits).
    part: u64,
    /// Vectors a bind fills and empties again ([`Scratch`]).
    scratch: Scratch,
    /// Host copies the list's draws found by address ([`Memo`]).
    memo: Memo,
    /// Where the host list's root SRVs of table constant views read ([`DirectMemo`]).
    direct: DirectMemo,
    /// What the host list's vertex buffers and its index buffer were recorded
    /// from ([`InputKey`]); none: the next draw that reads them records them.
    input_vertex: Option<InputKey>,
    input_index: Option<InputKey>,
    /// The host copies those recordings named (whether the index buffer's,
    /// the copy, the address and bytes asked): a draw that records nothing
    /// again still notes its use of each ([`crate::shadow::Shadow::used_by`]).
    input_copies: Vec<(bool, std::sync::Arc<crate::shadow::Shadow>, u64, u64)>,
}

/// The staged slot of each view of placed memory the state's tables found by
/// its record's words alone (`crate::descriptor::stage::by_words`; with
/// `CAIPI_CPU_PACK`, [`State::stand_told`]): such a record carries no slot a
/// table filled from it could be told, and is looked for in maps under a lock
/// at every table that holds it. A slot found stands while the state is live
/// as it was then and no slot has moved ([`Built`], for the words of a list
/// that stands).
#[derive(Default)]
struct ByWords {
    live: u64,
    moved: u64,
    slots: crate::host::FastMap<u64, u32>,
}

impl ByWords {
    /// The slots that stand for a state live with serial `live` under the
    /// count `moved` of slots moved.
    fn under(&mut self, live: u64, moved: u64) -> &mut crate::host::FastMap<u64, u32> {
        if (self.live, self.moved) != (live, moved) {
            (self.live, self.moved) = (live, moved);
            self.slots.clear();
        }
        &mut self.slots
    }
}

/// The single slots of the list's own that show constants outside the fed
/// heap, by the view's address and size (`CAIPI_CPU_PACK`, part `views2`; a view
/// of the same constants in another table was given a slot, a view and a fill
/// of its own). Where [`table_constants`] finds such constants stands for a
/// host list between two empties of its refreshes, as [`DirectMemo`] keeps it
/// for root views, and so does the slot made of it, in its view heap: the
/// fills of a list are all done at its close or its submission, in order only
/// with the title's copies and the deferred work that empty its refreshes, so
/// two of one source between two of those copy the same bytes. A copy taken
/// where the list stands ([`Constants::Copied`]) is not kept.
#[derive(Default)]
struct ConstantViews {
    heap: usize,
    list: ConstantsAt,
    /// The slot, and whether its bytes are on the card (else in the list's
    /// scratch memory, filled at its submission).
    slots: crate::host::FastMap<(u64, u32), (u32, bool)>,
}

/// Where a host list's refreshes stand ([`HostList::refresh_key`]) and the count
/// of changes of the host copies: a copy made again under one address between two
/// binds of a list is another place ([`table_constants`] finds it by the count).
type ConstantsAt = ((u64, u64), u64);

impl ConstantViews {
    /// The slots that stand in view heap `heap` for a host list at `list`.
    fn under(&mut self, heap: usize, list: ConstantsAt) -> &mut crate::host::FastMap<(u64, u32), (u32, bool)> {
        if (self.heap, self.list) != (heap, list) {
            (self.heap, self.list) = (heap, list);
            self.slots.clear();
        }
        &mut self.slots
    }
}

/// What a recording of the vertex buffers or the index buffer on a host list
/// rests on, beside the title's own set calls (which empty the note): the
/// list and its refreshes ([`HostList::refresh_key`]: another host list has
/// nothing set, and after the list's refreshes were emptied each copy is
/// asked again), the count of changes and the frame the host copies were
/// found at (as [`Memo`] keeps its answers), and the pipeline's vertex slots
/// (0 for the index buffer).
type InputKey = ((u64, u64), u64, u64, u32);

/// The host resource of a view made at a single slot of a list's own
/// ([`State::held`]).
struct HeldResource(#[allow(dead_code)] ID3D12Resource);
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for HeldResource {}

/// The repeat check found a skipped push of `what` (at `at`, under the
/// note `note`) missing: counted, the first 16 said.
#[cfg(feature = "diagnostics")]
fn repeat_differs(what: &str, at: u64, note: u64) {
    use crate::descriptor::host::drawstat;
    drawstat::add(drawstat::REPEAT_DIFFERENT, 1);
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            note,
            "bind path check: {what} was skipped as a repeat but its list does not have it (the first 16 are said)"
        );
    }
}

/// Who asks the bind path for a host copy by address, for the counts
/// (`drawstat::FINDS` + this, but for the last).
#[derive(Clone, Copy)]
enum Asker {
    Vertex,
    Index,
    RootCbv,
    ViewBias,
    Constants,
    Indirect,
    /// A buffer view of a table, resolved by `buffer_copy` (one or two
    /// finds).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    TableView,
    /// Counted apart (`drawstat::FIND_ROOT_SRV`).
    RootSrv,
}

impl Asker {
    #[cfg(feature = "diagnostics")]
    fn words(self) -> &'static str {
        match self {
            Asker::Vertex => "a vertex buffer",
            Asker::Index => "an index buffer",
            Asker::RootCbv => "a root constant view",
            Asker::RootSrv => "a root shader resource view",
            Asker::ViewBias => "a root view's bias",
            Asker::Constants => "a table's constant view",
            Asker::Indirect => "indirect arguments or count",
            Asker::TableView => "a table's buffer view",
        }
    }
}

/// Slots of a [`Memo`].
const MEMO_SLOTS: usize = 64;

/// Spans a [`Memo`] keeps ([`memo_spans`]): 24 spans avoid thrashing on dense
/// city frames (8,000-9,500 draws) while staying L1-resident.
const MEMO_SPANS: usize = 24;

/// `CAIPI_MEMO_SPANS=1` (or `on`; off by default): a [`Memo`] also keeps,
/// for a copy that is a title buffer's own, the span of asks that find it
/// (`crate::shadow::span_of`), its last 8 such, and answers an ask anywhere
/// in one with no hash and no look into the table of title buffers: a
/// list's vertex, index, constant and indirect reads at other offsets of a
/// buffer it read. The same copies, standing and emptied as the memo's
/// other answers (the changes told). A CPU micro-optimisation for list
/// translation (unmeasured). Read once.
fn memo_spans() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_MEMO_SPANS");
        tracing::info!(on, "draw: the draw states' memos answer by buffer span (CAIPI_MEMO_SPANS)");
        on
    })
}

/// The host copies `crate::shadow::find` gave a list's draws, by (address,
/// length), one per slot by a hash of the two (a later answer takes the
/// slot), and with [`memo_spans`] by a buffer's span ahead of the slots;
/// bytes of the fed heap are answered ahead of it ([`Memo::find`]). An answer stands while no change was told
/// (`crate::descriptor::stage::seq`: every change of what `find` answers
/// for an address is told, `crate::shadow`), in the frame it was given in.
/// Emptied when the count moves or the frame changes (at the next ask), and
/// when the list's tables are done or its state cleared: it holds copies no
/// longer than the list's own refreshes do, and never keeps a window of
/// memory outside buffers from being let go once its list has run
/// (`crate::shadow::let_go_idle` lets one go only when nothing else holds
/// it).
#[derive(Default)]
struct Memo {
    /// With [`memo_spans`]: answers by span, `(from, until, end, copy)`,
    /// the last used first: an ask `[address, address + len)` with `from <=
    /// address < until` and `address + len <= end` (a `len` of 0 as 1)
    /// finds `copy`. Asked ahead of the slots.
    spans: Vec<(u64, u64, u64, std::sync::Arc<crate::shadow::Shadow>)>,
    slots: Vec<Option<(u64, u64, std::sync::Arc<crate::shadow::Shadow>)>>,
    /// Slots that hold an answer.
    filled: usize,
    /// The count of changes and the frame the answers were given at.
    seq: u64,
    frame: u64,
}

impl Memo {
    fn clear(&mut self) {
        self.spans.clear();
        if self.filled > 0 {
            self.slots.iter_mut().for_each(|s| *s = None);
            self.filled = 0;
        }
    }

    /// The copy `crate::shadow::find(address, len)` gives now: kept, or
    /// found and kept.
    #[track_caller]
    fn find_ref(&mut self, address: u64, len: u64, asker: Asker) -> Option<&std::sync::Arc<crate::shadow::Shadow>> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(not(feature = "diagnostics"))]
        let _ = asker;
        if let Some(fed) = crate::heapfeed::copy_holding(address, len) {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_FED, 1);
                let stamp = crate::descriptor::stage::seq();
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the fed heap",
                    address,
                    len,
                    stamp,
                    None,
                    Some((fed, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            return Some(fed);
        }
        // Buffer copies only: with `CAIPI_BUFFER_SEQ_ISOLATE` a texture's
        // change keeps the memo (`crate::shadow::find` reads no texture).
        let seq = crate::descriptor::stage::buffer_seq();
        let frame = crate::frame::current();
        if seq != self.seq || frame != self.frame {
            self.clear();
            self.seq = seq;
            self.frame = frame;
        }
        if !self.spans.is_empty()
            && let Some(end) = address.checked_add(len.max(1))
            && let Some(at) =
                self.spans.iter().position(|&(from, until, last, _)| from <= address && address < until && end <= last)
        {
            self.spans[..=at].rotate_right(1);
            let shadow = &self.spans[0].3;
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_MEMO, 1);
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the draw state's memo",
                    address,
                    len,
                    self.seq,
                    None,
                    Some((shadow, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            shadow.used_again();
            return Some(shadow);
        }
        if self.slots.is_empty() {
            self.slots.resize_with(MEMO_SLOTS, || None);
        }
        let h = (address ^ address >> 17 ^ len.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let i = (h >> 58) as usize % MEMO_SLOTS;
        let hit = self.slots[i].as_ref().is_some_and(|(a, l, _)| *a == address && *l == len);
        if hit {
            let shadow = &self.slots[i].as_ref().unwrap().2;
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_MEMO, 1);
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the draw state's memo",
                    address,
                    len,
                    self.seq,
                    None,
                    Some((shadow, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            shadow.used_again();
            return Some(shadow);
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(
            match asker {
                Asker::RootSrv => drawstat::FIND_ROOT_SRV,
                asker => drawstat::FINDS + asker as usize,
            },
            1,
        );
        let found = crate::shadow::find(address, len)?;
        let span = if !memo_spans() {
            None
        } else if !crate::lean::on() {
            crate::shadow::span_of(address, len, &found)
        } else if let Some((from, until)) = crate::pieces::slot_span(address) {
            // A streamed buffer's: one answer for every ask that begins in
            // its slot, whatever its length, until a change of it is told.
            Some((from, until, u64::MAX))
        } else if found.uploaded() {
            // (A buffer object's copy has no span: not looked for.)
            None
        } else {
            crate::shadow::span_of(address, len, &found)
        };
        if let Some((from, until, last)) = span {
            if self.spans.len() == MEMO_SPANS {
                self.spans.pop();
            }
            self.spans.insert(0, (from, until, last, found));
            return self.spans.first().map(|s| &s.3);
        }
        if self.slots[i].is_none() {
            self.filled += 1;
        }
        self.slots[i] = Some((address, len, found));
        self.slots[i].as_ref().map(|(_, _, s)| s)
    }

    fn find(&mut self, address: u64, len: u64, asker: Asker) -> Option<std::sync::Arc<crate::shadow::Shadow>> {
        self.find_ref(address, len, asker).cloned()
    }

    /// The copy [`Memo::find`] gives for the `len` bytes at `address` that an
    /// indirect call recorded into `list` reads. With `held`, a copy the list
    /// need only hold (`crate::shadow::Shadow::only_held`) is held by it here
    /// and used by that hold: the title's indirect draws share a few argument
    /// buffers, and a count of its own for each call is a line all
    /// translating threads write. Any other copy is counted, and the caller
    /// asks for its refresh.
    #[track_caller]
    fn find_indirect<'l>(&mut self, list: &'l HostList, address: u64, len: u64, held: bool) -> Option<IndirectCopy<'l>> {
        let shadow = self.find_ref(address, len, Asker::Indirect)?;
        if !held || !shadow.only_held() {
            return Some(IndirectCopy::Counted(shadow.clone()));
        }
        // (Before anything else is asked of this memo, which may let the
        // copy go.)
        shadow.refresh(list, address, len, Ask::sized(Who::Indirect, len));
        // SAFETY: the refresh of such a copy is `HostList::hold_copy`: a
        // count of it in the list's `copies_held` from here to the list's
        // reset or release, which come only once the list has run and never
        // while a command is recorded into it. The copy does not move.
        Some(IndirectCopy::Held(unsafe { &*std::sync::Arc::as_ptr(shadow) }))
    }
}

/// A host copy an indirect call reads ([`Memo::find_indirect`]).
enum IndirectCopy<'l> {
    /// With a count of its own.
    Counted(std::sync::Arc<crate::shadow::Shadow>),
    /// By the list's hold of it, asked for already.
    Held(&'l crate::shadow::Shadow),
}

impl IndirectCopy<'_> {
    /// [`crate::shadow::Shadow::refresh`], if it was not asked for when the
    /// copy was found.
    fn refresh(&self, list: &HostList, address: u64, len: u64) {
        if let IndirectCopy::Counted(shadow) = self {
            shadow.refresh(list, address, len, Ask::sized(Who::Indirect, len));
        }
    }
}

impl std::ops::Deref for IndirectCopy<'_> {
    type Target = crate::shadow::Shadow;

    fn deref(&self) -> &crate::shadow::Shadow {
        match self {
            IndirectCopy::Counted(shadow) => shadow,
            IndirectCopy::Held(shadow) => shadow,
        }
    }
}

/// Diagnostics builds: every kept answer
/// used is compared with the one found now; differences counted, the first
/// few said.
#[cfg(feature = "diagnostics")]
mod resolved_check {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use crate::descriptor::host::drawstat;
    use crate::shadow::Shadow;

    /// A kept answer (`kept`: copy, address, bytes) against the one found
    /// now (`fresh`), for `asker`, kept by `cache` with the count of
    /// changes at `stamp`: a memo's (`range` none: any change since empties
    /// it), or a staged view's, the count up to which no change told met
    /// its `range`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn compare(
        asker: &str,
        cache: &str,
        address: u64,
        len: u64,
        stamp: u64,
        range: Option<(u64, u64)>,
        kept: Option<(&Arc<Shadow>, u64, u64)>,
        fresh: Option<(&Arc<Shadow>, u64, u64)>,
    ) {
        drawstat::add(drawstat::CHECK_COMPARED, 1);
        let same = match (kept, fresh) {
            (Some(k), Some(f)) => Arc::ptr_eq(k.0, f.0) && k.1 == f.1 && k.2 == f.2,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        // A change told since the stamp that could account for it: the
        // kept answer may be one a change on another thread replaced
        // meanwhile. None: a change of the answer was not told (the
        // premise of the kept answers).
        let now = crate::descriptor::stage::seq();
        let told = match range {
            Some(range) => crate::descriptor::stage::met_since(stamp, range),
            None => now != stamp,
        };
        drawstat::add(if told { drawstat::CHECK_DIFFERENT_TOLD } else { drawstat::CHECK_DIFFERENT }, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            let copy = |c: Option<(&Arc<Shadow>, u64, u64)>| match c {
                Some((s, a, l)) => {
                    let (start, bytes) = s.span();
                    format!("copy {} of {start:#x}+{bytes:#x} ({}), read {a:#x}+{l:#x}", s.id(), s.placement())
                }
                None => "none".into(),
            };
            tracing::warn!(
                address = format_args!("{address:#x}"),
                len,
                stamp,
                now,
                told,
                "bind path check: {cache} kept for {asker} another host copy than a find gives now: kept {}, found {} \
                 (the first 16 are said)",
                copy(kept),
                copy(fresh),
            );
        }
    }
}

/// The temporaries of a bind, kept with the list's state so that a bind
/// allocates none (a run's profile: heap allocation 6% of the recording
/// threads' samples). Each is emptied where it is filled; what one holds
/// between binds is never read.
#[derive(Default)]
struct Scratch {
    /// A stage's user-data dwords ([`State::bind`]).
    values: Vec<u32>,
    /// The tables' user-data dwords of a stage that reads its tables
    /// through lists, by root parameter ([`State::table_lists`]).
    made: Vec<(u8, u32)>,
    /// [`State::memory_ready`]: the root views' addresses and the root
    /// constants.
    addresses: Vec<u64>,
    constants: Vec<u32>,
    /// [`State::set_targets`]: the host's render target views.
    rtvs: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    /// [`State::table_lists`]: the words of the stage's own lists, where
    /// the stage reads each table's list, and the entries one table
    /// selects.
    words: Vec<u32>,
    starts: Vec<Placed>,
    selected: Vec<u32>,
}

impl Scratch {
    fn clear(&mut self) {
        use crate::host::Reuse;
        let Scratch { values, made, addresses, constants, rtvs, words, starts, selected } = self;
        values.reuse();
        made.reuse();
        addresses.reuse();
        constants.reuse();
        rtvs.reuse();
        words.reuse();
        starts.reuse();
        selected.reuse();
    }
}

/// Memory the list handed out for the CPU to write and the GPU to read at
/// the same address, the list's until its reset: ours, from our heap, not
/// title memory. A root view bound inside it shows the block's bytes as
/// they are when the list is submitted, in the host list's upload memory;
/// no copy of title memory is made for it.
struct UploadBlock {
    start: u64,
    len: u64,
    /// The block's bytes in the host list's upload memory: the buffer, the
    /// offset there and the host GPU address. Made at the first bind, and
    /// again after a cut (the part before keeps its own memory).
    copy: Option<(ID3D12Resource, u64, u64)>,
}

/// Root views bound inside a list's upload block, and their bytes, since
/// the last report.
#[cfg(feature = "diagnostics")]
static UPLOAD_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// [`State::host_shading_rate`] where the host list's rate is not known:
/// `u64::MAX` with `CAIPI_VRS` (the title's next draw gives its rate); 0
/// without, the title's rate there, so no draw asks (`crate::vrs`).
fn unknown_shading_rate() -> u64 {
    if crate::vrs::asked() { u64::MAX } else { 0 }
}

impl Drop for State {
    fn drop(&mut self) {
        for &(heap, first, n) in &self.dynamic {
            crate::descriptor::release_dynamic(heap, first, n);
        }
    }
}

impl State {
    /// `live`, begun as the title recorded what this state is about to
    /// translate ([`crate::told`]): the state is live from then on, with the
    /// slots told since. Where the state is live already since before it, its
    /// own serial holds them; since after it, both are kept to the end.
    pub(crate) fn adopt(&mut self, live: crate::descriptor::stage::Live) {
        match self.live.serial() {
            0 => self.live = live,
            own if own < live.serial() => {}
            // (One recording has one, and the state one recording.)
            _ => self.early = live,
        }
    }

    /// The staged slots its lists named may be given back: the list has run,
    /// or never will.
    pub(crate) fn live_no_more(&mut self) {
        self.live.end();
        self.early.end();
    }

    /// The host list holds the fed heap's copy, as an ask for the refresh of
    /// any bytes of it makes it (`crate::shadow::Shadow::owned_use`): once a
    /// host list, for the entries of lists told, which name bytes of it.
    fn hold_fed(&mut self, list: &HostList) {
        let id = list.id();
        if self.fed_held != id
            && let Some(copy) = crate::heapfeed::copy()
        {
            list.hold_copy(copy);
            self.fed_held = id;
        }
    }

    /// The list's submission has run (submissions are waited for): the
    /// dynamic slots its lists and root views took, and what those slots
    /// show, are given back, not kept until the title resets the list.
    /// shortcut: a list the title runs a second time without a reset then
    /// reads slots others may have taken (logged once).
    pub(crate) fn tables_done(&mut self) {
        self.memo.clear();
        self.input_vertex = None;
        self.input_index = None;
        self.input_copies.clear();
        // The staged slots its lists named may be given back.
        self.live_no_more();
        if self.tables_gone && self.dynamic.is_empty() {
            return;
        }
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("descriptor tables: a list ran again after they were given back"));
        }
        for (heap, first, n) in self.dynamic.drain(..) {
            crate::descriptor::release_dynamic(heap, first, n);
        }
        self.held.clear();
        self.root_uav_slots.clear();
        // The lists name the slots given back: built again at their next
        // bind (the tables stay described).
        self.table_slots.iter_mut().flatten().for_each(SlotTable::reuse);
        for (_, mut b) in self.persistent.drain() {
            b.reuse();
            if self.built_pool.len() < BUILT_POOL_MOST {
                self.built_pool.push(b);
            }
        }
        crate::host::Reuse::reuse(&mut self.persistent);
        self.singles.1.clear();
        self.list_views.clear();
        self.byte_views.clear();
        self.constant_views.slots.clear();
        self.last_list_view = (0, 0, 0);
        self.tables_gone = true;
    }
}

/// A table slot index. `tablefill::INDEX` is the complete index field in
/// an entry, so the byte-slot lists need no wider integer.
type TableSlot = u16;
const _: () = assert!(crate::tablefill::INDEX <= TableSlot::MAX as u32);

/// A view table's list of host view slots ([`State::table_lists`]): a word
/// per slot of the table, the slot its entry's record names
/// ([`State::list_entry`]) for an entry its layout names and the null slot
/// for one it does not (the title does not write such a slot: it holds the
/// page's earlier bytes). Built once at the first draw or dispatch
/// that reads the table, from its description (`crate::tablefill`): a
/// transient table is not written after its fill, so a later bind finds
/// the list where it lies and reads nothing of the table.
///
/// The list stands in the part of the title's list it was built in
/// ([`State::replay`]), in the host list it was built for (its words lie in
/// that list's scratch memory and name the slots it holds), while the state
/// is live as it was then ([`State::live`]: the staged slots it names stay
/// what they show), for the view heap it names slots
/// of, and for a persistent table while nothing wrote into the table
/// (`crate::tablefill::writes`); otherwise it is built again.
///
/// The list's words are the table's: every stage that reads the table reads
/// them (or its own copy of them with some entries replaced,
/// [`State::stage_lists`]). Making an entry's memory readable is the
/// reading stage's work, done for the entries that stage names or selects
/// and no others (a table holds views its stages do not all read, and a
/// view with no steady answer is made readable at every use); an entry
/// named by its bytes' place has the list's read of the fed heap noted at
/// the build, whoever reads it ([`bytes_word`]). So each entry keeps whether that work is
/// owed ([`OWED`]): not done yet, or done with no steady answer (`readable`:
/// unordered access through a copy whose writes do not stay, a view the
/// title placed, a depth texture, unordered access to a texture), and how
/// long the work done stands ([`Lasts`], at [`LASTS_SHIFT`]). A bind does
/// it for the owed entries its stage reads, through the entry's view with
/// nothing taken ([`State::read_entry`]), and reads nothing else; with no
/// entry owed (`owed`), it reads no entry at all. Which those are it finds
/// without a look at the table's other entries: the owed entries are bits
/// by slot (`owing`), and so are the entries a stage names
/// (`TablePlan::named_bits`).
///
/// What undoes that work is an event of the host list, told by the counts
/// the state keeps: the list's bits of buffer views or of texture views
/// emptied ([`Seen`]), after which the work of the entries that lasts
/// until then ([`Lasts::Counts`]) is owed again; a write lock on a buffer
/// object opened, after which the work of the entries of buffer objects'
/// copies is ([`Lasts::Opening`]); and a staged view's slot that may have
/// moved (`stage::moved`), after which the entries are taken again by the
/// function that built them. An entry whose copy's card buffer is the
/// layer's ([`Lasts::List`]) owes nothing more while the list stands: the
/// host list holds the copy, which is all it needs of it.
///
/// A transient table is filled anew for nearly every draw, and most of a
/// fill's records are those of the fill before at the same root slot (the
/// title's flush fills a table whole when one of its slots was bound). So
/// where the list of the fill before would stand but for the new fill, the
/// new list is built from it ([`State::stand`]): an entry whose record's
/// 32 bytes are the ones its word was found from keeps its word, its owed
/// work and how long that lasts, exactly as in a list that stands. The
/// others are found as a build finds them; so is a constant view whose
/// place holds bytes taken when it was made (a copy on the card, scratch
/// memory): only constants the card reads in place are carried, since a
/// fill is at another point of the list than the fill before. A single
/// slot of the list's own is taken again for the same record, as at a walk
/// again. A list no word of which changed keeps its place too.
#[derive(Default)]
struct Built {
    /// It holds a list.
    made: bool,
    /// Where it stands: the part of the title's list, the host list
    /// ([`HostList::id`]), the state's serial in the order of lists
    /// ([`State::live`]), the view heap (`heap_key`), the persistent
    /// table's writes (else 0).
    part: u64,
    list: u64,
    live: u64,
    heap: usize,
    writes: u64,
    /// The counts its entries' words and work stand under.
    counts: Counts,
    /// The table's size in slots.
    count: u32,
    /// The entries its layout names, each its index in the table, its class
    /// (`crate::tablefill::CLASS_SHIFT`), how long its work done stands
    /// ([`Lasts`], at [`LASTS_SHIFT`]), whether its work is owed again at
    /// its next use ([`OWED`]) and what its word is ([`Own`], at
    /// [`OWN_SHIFT`]).
    entries: Vec<u32>,
    /// How many of `entries` are [`OWED`], and which, a bit by the entry's
    /// slot of the table.
    owed: u32,
    /// Bitmask of [`Lasts`] kinds present in `entries` (`1`: `Counts`, `2`: `Opening`).
    /// Lets the standing-table fast path skip `stand()` when an unrelated count moved.
    lasts_mask: u8,
    owing: Vec<u64>,
    /// By slot of the table, its entry's place in `entries` plus one (0: the
    /// layout names none there).
    at: Vec<u16>,
    /// The list: a word per slot, at least one.
    words: Vec<u32>,
    /// The slots whose word names bytes of the fed heap by their place
    /// ([`bytes_word`]): a stage whose program takes one as a slot alone
    /// reads a view of them at it, in a list of its own
    /// ([`State::stage_lists`]).
    bytes: Vec<TableSlot>,
    /// Where its words lie: the scratch chunk (its buffer, as a number) and
    /// the byte offset there.
    chunk: usize,
    offset: u64,
    /// A transient table's, for a build from the list of the fill before
    /// at this root slot ([`State::stand`]): whether a list stood here when
    /// the fill now bound was bound ([`State::set_table`]), the layout the
    /// list was built from, and by entry the 32 bytes of the record its
    /// word was found from (none past the heap's end).
    prior: bool,
    layout: u64,
    records: Vec<Option<[u64; 4]>>,
    /// The entries and the bytes' slots of the list before, while a build
    /// reads them (kept for their room).
    before: Vec<u32>,
    before_bytes: Vec<TableSlot>,
    /// During the bind that built the list from the list before: the
    /// entries the build found anew, a bit by the entry's slot of the table
    /// (their work was done by the build; the carried ones' is owed work).
    found: Vec<u64>,
    /// The table's list as the thread that filled it told it
    /// ([`crate::told`]; empty: not told), and the serial the state was live
    /// under when it came ([`State::live`]): its slots stand while the state
    /// is live so.
    told: Vec<u64>,
    told_live: u64,
}

/// The counts a list's entries were walked under ([`Built`]):
/// `stage::moved`, and [`Seen`]'s of the bits of buffer views, of texture
/// views and of buffer objects' views emptied.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Counts {
    moved: u64,
    buffers: u64,
    textures: u64,
    objects: u64,
}

impl Counts {
    #[inline]
    fn dirty_mask(self, now: Counts) -> u8 {
        let mut mask = 0u8;
        if (self.buffers, self.textures) != (now.buffers, now.textures) {
            mask |= 1;
        }
        if self.objects != now.objects {
            mask |= 2;
        }
        mask
    }
}

/// The entries of a table a stage reads: those it names (`TablePlan::named`,
/// by entry, and as bits) and those a bind selects beside them (by a root
/// constant, or moved halves through), in order.
#[derive(Clone, Copy)]
struct Reads<'a> {
    named: &'a [Option<ResourceType>],
    bits: &'a [u64],
    picks: &'a [u32],
    /// The entries the pipeline's stages bound after this one name in the
    /// same table, as bits ([`later_names`]): where a list is built, what they
    /// ask of the host list is asked with the building stage's, if the view's
    /// slot says what that is ([`State::meet`]).
    later: &'a [u64],
    /// Whether this bind asks the views' slots (`CAIPI_CPU_PACK`,
    /// `crate::pack::Part::Views`; read once for the bind).
    views: bool,
    /// And what they say more (`crate::pack::Part::Views2`; read with it).
    more: bool,
}

/// How a bind meets views by their slots ([`State::meet`]).
#[derive(Clone, Copy)]
struct Meets {
    /// The frame their use is noted at (`crate::descriptor::stage::use_now`).
    now: u64,
    /// [`Reads::more`].
    more: bool,
}

/// A told table's most entries (`crate::told`), as words of bits.
const LATER_WORDS: usize = 16;

/// The entries that `tables`, the root parameter and named entries of each
/// table of the stages bound after one, name in the table of root parameter
/// `slot`.
fn later_names<'a>(slot: u8, tables: impl Iterator<Item = (u8, &'a [u64])>) -> [u64; LATER_WORDS] {
    let mut names = [0; LATER_WORDS];
    for (_, bits) in tables.filter(|t| t.0 == slot) {
        for (all, bits) in names.iter_mut().zip(bits) {
            *all |= bits;
        }
    }
    names
}

/// Whether lists ask the views' slots what a use of them needs
/// ([`State::meet`]): with `CAIPI_CPU_PACK`, but in the diagnostics builds,
/// whose counts and checks are of the way through the views.
fn views_by_slot() -> bool {
    !cfg!(feature = "diagnostics") && crate::pack::on(crate::pack::Part::Views)
}

/// The same of the part `views2`, on its own.
fn more_by_slot() -> bool {
    !cfg!(feature = "diagnostics") && crate::pack::on(crate::pack::Part::Views2)
}

/// What a list's meeting of a staged view by its slot came to
/// ([`State::meet`]).
#[derive(Clone, Copy)]
enum Meeting {
    /// Nothing is left to do for it, for so long.
    Ready(Lasts),
    /// Its work is owed at its next read: not asked for by this bind, or
    /// done and to be done again at every read.
    Owed,
    /// The slot does not say what the view asks: found from the view.
    Asked,
}

/// The records of a table asked for ahead of the one read ([`State::stand`]).
const RECORDS_AHEAD: usize = 16;
/// The records whose staged view's entry is asked for ahead of the one read,
/// and those whose view itself is (`crate::lean`): each step needs what the
/// step before asked for.
const STAGED_AHEAD: usize = 7;
const KEPT_AHEAD: usize = 3;

/// Asks for the cache line at `address`: a hint, that reads nothing the
/// program sees and faults on no address.
#[inline(always)]
fn prefetch(address: u64) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: a prefetch of any address is defined, mapped or not.
    unsafe {
        std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(address as *const i8);
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = address;
}

/// Asks for the lines `[at, at + bytes)` lies in, the first `most` of them.
#[inline(always)]
fn prefetch_all<T>(at: *const T, bytes: usize, most: usize) {
    for line in 0..bytes.div_ceil(64).min(most) {
        prefetch(at as u64 + line as u64 * 64);
    }
}

/// The stages of a pipeline about to be bound, asked for ([`prefetch`]): the
/// title goes through hundreds of pipelines a list, and each bind of another
/// waited for one line after the other of what it reads of its stages.
fn ask_stages(p: &HostPipeline) {
    prefetch_all(p.stages.as_ptr(), std::mem::size_of_val(&p.stages[..]), 24);
}

/// What the stages' vectors hold, asked for, ahead of the host's own
/// `SetPipelineState` (some microseconds): the root parameters, the user
/// data, the tables' plans and then the entries those name.
fn ask_plans(p: &HostPipeline) {
    fn vec<T>(v: &[T], most: usize) {
        prefetch_all(v.as_ptr(), std::mem::size_of_val(v), most);
    }
    for stage in &p.stages {
        vec(&stage.root_srvs, 2);
        vec(&stage.root_cbvs, 1);
        vec(&stage.root_uavs, 1);
        vec(&stage.plan.user_data, 4);
        vec(&stage.plan.direct, 2);
        vec(&stage.plan.tables, 16);
    }
    for table in p.stages.iter().flat_map(|s| &s.plan.tables) {
        vec(&table.named, 2);
        vec(&table.named_bits, 1);
        vec(&table.slot_bits, 1);
    }
}

impl Reads<'_> {
    fn names(&self, k: u32) -> bool {
        self.named.get(k as usize).is_some_and(Option::is_some)
    }

    fn has(&self, k: u32) -> bool {
        self.names(k) || self.picks.binary_search(&k).is_ok()
    }

    /// Whether a stage bound after this one names it.
    fn later(&self, k: u32) -> bool {
        self.later.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0)
    }
}

/// The view table a root parameter has, as the title last bound it there:
/// its address, what describes it, and its list if it is a transient table
/// (a persistent table's is the state's, [`State::persistent`]).
///
/// `used`: the slot was set or its list built since its list was last
/// emptied ([`SlotTable::reuse`]): the empty at a list's end skips the
/// slots no bind of the list touched, whose lists, behind boxes of their
/// own, are empty already.
#[derive(Default)]
struct SlotTable {
    table: u64,
    described: Described,
    used: bool,
    built: Box<Built>,
}

/// Max capacity kept per vector inside a [`Built`] across list resets.
const BUILT_KEEP_BYTES: usize = 4 << 10;
/// Max recycled [`Built`] boxes kept per idle [`State`].
const BUILT_POOL_MOST: usize = 8;

fn reuse_built_vec<T>(v: &mut Vec<T>) {
    if v.capacity().saturating_mul(std::mem::size_of::<T>()) > BUILT_KEEP_BYTES {
        *v = Vec::new();
    } else {
        v.clear();
    }
}

impl Built {
    /// Empties the built list and drops oversized per-vector capacities so
    /// idle command lists do not retain megabytes of descriptor-table scratch.
    fn reuse(&mut self) {
        self.made = false;
        self.prior = false;
        self.owed = 0;
        self.lasts_mask = 0;
        reuse_built_vec(&mut self.entries);
        reuse_built_vec(&mut self.owing);
        reuse_built_vec(&mut self.at);
        reuse_built_vec(&mut self.words);
        reuse_built_vec(&mut self.bytes);
        reuse_built_vec(&mut self.records);
        reuse_built_vec(&mut self.before);
        reuse_built_vec(&mut self.before_bytes);
        reuse_built_vec(&mut self.found);
        reuse_built_vec(&mut self.told);
        self.told_live = 0;
    }

    /// The list told for the table last set here, if there is one that stands
    /// for a state live with serial `live`.
    #[inline]
    fn told_under(&self, live: u64) -> Option<&[u64]> {
        (live != 0 && self.told_live == live && !self.told.is_empty()).then_some(&self.told[..])
    }
}

impl SlotTable {
    /// Its list emptied ([`Built::reuse`]); nothing to do where it was not
    /// used since it was last emptied.
    fn reuse(&mut self) {
        if std::mem::take(&mut self.used) {
            self.built.reuse();
        }
    }

    fn forget(&mut self) {
        self.table = 0;
        self.described = Described::None;
        self.built.reuse();
    }
}

/// What an entry's word in a list is, for a walk again of the list
/// ([`State::list_entry`]): a staged view's slot or the null slot, found
/// again at every walk; or the list's own, which stands: a single slot
/// with a view of the entry's record made in it, a single slot with the
/// null view made for a view staging refused, the place of a constant
/// view's constants or of a view's bytes ([`bytes_word`]).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Own {
    None = 0,
    View = 1,
    Refused = 2,
    Place = 3,
}

const OWN_SHIFT: u32 = 30;
/// In an entry of [`Built::entries`]: making its memory readable is owed at
/// its next read by a stage ([`Built`]).
const OWED: u32 = 1 << 29;
/// In an entry of [`Built::entries`]: where its [`Lasts`] is (two bits).
const LASTS_SHIFT: u32 = 27;

/// How long the work of making an entry's memory readable stands in its
/// list ([`Built`], [`Seen`]): until the list's bits of the view's kind are
/// emptied (a mirrored copy, a texture); until a write
/// lock on a buffer object opens (a buffer object's copy, whose read under
/// an open lock the list must note, `crate::bufobj::opened`); while the
/// list stands (a copy whose card buffer is the layer's, held by the list;
/// a constant view's place; the null slot).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Lasts {
    Counts = 0,
    Opening = 1,
    List = 2,
}

impl Lasts {
    #[inline]
    fn of(entry: u32) -> Lasts {
        match entry >> LASTS_SHIFT & 3 {
            1 => Lasts::Opening,
            2 => Lasts::List,
            _ => Lasts::Counts,
        }
    }

    #[inline]
    fn bit(self) -> u8 {
        match self {
            Lasts::Counts => 1,
            Lasts::Opening => 2,
            Lasts::List => 0,
        }
    }
}

impl Own {
    fn of(entry: u32) -> Own {
        match entry >> OWN_SHIFT {
            1 => Own::View,
            2 => Own::Refused,
            3 => Own::Place,
            _ => Own::None,
        }
    }
}

/// An entry of a list ([`State::list_entry`]): its word, whether its
/// memory's work is owed again at its next use, how long the work done
/// stands, and what the word is.
struct Entry {
    word: u32,
    owed: bool,
    lasts: Lasts,
    own: Own,
}

/// Where a table's list is, for [`State::built_mut`]: in the root slot,
/// or the state's for a persistent table.
#[derive(Clone, Copy)]
enum At {
    Slot(u8),
    Persistent(u32),
}

/// Where a stage's bind reads a table's list ([`State::table_lists`]): the
/// root parameter, the list's words (the table's, or the stage's own: the
/// table's with unsigned twins in place, or longer than the table), and
/// where they lie.
struct Placed {
    slot: u8,
    source: Source,
    len: usize,
    chunk: usize,
    offset: u64,
}

#[derive(Clone, Copy)]
enum Source {
    Table(At),
    /// From this word of `Scratch::words` on.
    Own(usize),
}

/// The staged slots (`crate::descriptor::stage::numbered`) a draw state's
/// tables named in its host list, a bit each: named (the state's lists
/// named the slot since it was made live, [`State::live`]), and made
/// readable with nothing left to do at a later use in the list
/// ([`Steady`]). A slot named is the same view, of the same copy, while the
/// state stays live, so the bits are emptied when it is made live again (a
/// new serial); the made-readable bits also at another host list (a
/// reset, a cut). Within the list: the bits of a copy whose card buffer is
/// the layer's (`owned_read`, `owned_write`) stand, as the list holds the
/// copy; those of a buffer object's copy (`object_read`) are emptied when
/// a write lock on an object has opened since (`crate::bufobj::opened`,
/// looked at before a bind's first entry); those of the other buffer
/// views when the list's refreshes are emptied (a title copy,
/// `HostList::refresh_key`); the textures' when a texture of the list goes
/// from another use to one that writes it (`HostList::texture_writes`).
#[derive(Default)]
struct Seen {
    /// The state's serial in the order of lists the bits stand under.
    live: u64,
    list: u64,
    refresh: u64,
    textures: u64,
    /// `crate::bufobj::opened` as last looked at.
    opened: u64,
    named: Bits,
    /// Buffer views ready for a read, for unordered access; texture views
    /// ready for a read.
    read: Bits,
    write: Bits,
    texture: Bits,
    /// Buffer views of a copy whose card buffer is the layer's, held by the
    /// list: ready for a read, for any use (the fed heap's, whose shader
    /// writes stay in it).
    owned_read: Bits,
    owned_write: Bits,
    /// Buffer views of a buffer object's copy ready for a read.
    object_read: Bits,
    /// How often the buffer views' bits (`read`, `write`), the texture
    /// views' (`texture`) and the buffer objects' (`object_read`) were
    /// emptied, each with `named` too: while one stands, every bit of its
    /// kind set since stays set ([`Counts`]).
    buffers_emptied: u64,
    textures_emptied: u64,
    objects_emptied: u64,
}

/// What a later use of a view made readable needs in the same list
/// (`readable`'s answer): nothing until the list's refreshes are emptied, for
/// a read ([`Steady::Read`]) or any use ([`Steady::Any`]: a view of
/// nothing); nothing while the
/// list stands, for a read or (`writes`: the fed heap's) any use
/// ([`Steady::Held`]: a copy whose card buffer is the layer's, which the
/// list holds); nothing until a write lock on a buffer object opens, for a
/// read ([`Steady::Object`]); nothing until a texture of the list is
/// written, for a read ([`Steady::Texture`]).
#[derive(Clone, Copy)]
enum Steady {
    Read,
    Any,
    Held { writes: bool },
    Object,
    Texture,
}

impl Steady {
    fn lasts(self) -> Lasts {
        match self {
            Steady::Read | Steady::Any | Steady::Texture => Lasts::Counts,
            Steady::Held { .. } => Lasts::List,
            Steady::Object => Lasts::Opening,
        }
    }
}

impl Seen {
    fn clear(&mut self) {
        (self.live, self.list, self.refresh, self.textures) = (0, 0, 0, 0);
        self.named.clear();
        self.empty_list_bits();
    }

    /// Every made-readable bit, at another host list or serial.
    fn empty_list_bits(&mut self) {
        self.read.clear();
        self.write.clear();
        self.texture.clear();
        self.owned_read.clear();
        self.owned_write.clear();
        self.object_read.clear();
        self.buffers_emptied += 1;
        self.textures_emptied += 1;
        self.objects_emptied += 1;
    }

    /// Before a bind of `list`'s tables, the state live with serial `live`.
    fn begin(&mut self, list: &HostList, live: u64) {
        if self.live != live {
            self.clear();
            self.live = live;
        }
        let id = list.id();
        if self.list != id {
            self.list = id;
            self.empty_list_bits();
            self.refresh = list.refresh_key().1;
            self.textures = list.texture_writes();
        }
    }

    /// Whether slot `n`'s view was made readable for a use of `kind` in
    /// `list`, with nothing left to do now, and how long that stands;
    /// `texture`: it views a texture.
    fn ready(&mut self, list: &HostList, n: usize, kind: ResourceType, texture: bool) -> Option<Lasts> {
        if texture {
            (kind == ResourceType::Srv && {
                self.textures_now(list);
                self.texture.test(n)
            })
            .then_some(Lasts::Counts)
        } else if kind == ResourceType::Uav {
            if self.owned_write.test(n) {
                return Some(Lasts::List);
            }
            self.refreshes_now(list);
            self.write.test(n).then_some(Lasts::Counts)
        } else {
            if self.owned_read.test(n) {
                return Some(Lasts::List);
            }
            if self.object_read.test(n) {
                return Some(Lasts::Opening);
            }
            self.refreshes_now(list);
            self.read.test(n).then_some(Lasts::Counts)
        }
    }

    /// Slot `n`'s view was made readable in `list`, `steady` so.
    fn made_ready(&mut self, list: &HostList, n: usize, steady: Steady) {
        match steady {
            Steady::Held { writes } => {
                self.owned_read.set(n);
                if writes {
                    self.owned_write.set(n);
                }
            }
            Steady::Object => self.object_read.set(n),
            Steady::Read | Steady::Any => {
                self.refreshes_now(list);
                self.read.set(n);
                if matches!(steady, Steady::Any) {
                    // (A view of nothing is a texture view to `quick` too.)
                    self.textures_now(list);
                    self.write.set(n);
                    self.texture.set(n);
                }
            }
            Steady::Texture => {
                self.textures_now(list);
                self.texture.set(n);
            }
        }
    }

    fn refreshes_now(&mut self, list: &HostList) {
        let epoch = list.refresh_key().1;
        if epoch != self.refresh {
            self.refresh = epoch;
            self.read.clear();
            self.write.clear();
            self.buffers_emptied += 1;
        }
    }

    fn textures_now(&mut self, list: &HostList) {
        let writes = list.texture_writes();
        if writes != self.textures {
            self.textures = writes;
            self.texture.clear();
            self.textures_emptied += 1;
        }
    }

    /// Before a bind's first entry (and only then: an ask of a buffer
    /// object's copy at that bind saw every lock this count includes).
    fn objects_now(&mut self) {
        let opened = crate::bufobj::opened();
        if opened != self.opened {
            self.opened = opened;
            self.object_read.clear();
            self.objects_emptied += 1;
        }
    }
}

/// A staged entry of a list, for the report's counts (diagnostics builds):
/// its slot answered by the kept views' table, by the slot its record
/// carried, by the fallback (the binding thread's views of per-frame
/// memory, the views of placed memory kept by address), made now; the
/// list's first sight of the slot, a later one.
#[derive(Clone, Copy)]
enum Sight {
    Table,
    Carried,
    Fallback,
    Made,
    First,
    Repeat,
}

#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
fn count_view(sight: Sight) {
    #[cfg(feature = "diagnostics")]
    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SIGHTS + sight as usize, 1);
}

/// Bits by number, grown as set; emptied by the words set since.
#[derive(Default)]
struct Bits {
    words: Vec<u64>,
    set: Vec<u32>,
}

impl Bits {
    fn test(&self, n: usize) -> bool {
        self.words.get(n / 64).is_some_and(|w| w & 1 << (n % 64) != 0)
    }

    fn set(&mut self, n: usize) {
        let at = n / 64;
        if at >= self.words.len() {
            self.words.resize(at + 1, 0);
        }
        if self.words[at] == 0 {
            self.set.push(at as u32);
        }
        self.words[at] |= 1 << (n % 64);
    }

    fn clear(&mut self) {
        for at in self.set.drain(..) {
            self.words[at as usize] = 0;
        }
    }
}

/// Single dynamic slots a list takes at a time (`State::single`).
const SINGLES_AT_ONCE: u32 = 16;

/// The most entries a table's list has: a selected entry past it (an index
/// from a root constant) is not written.
const LIST_MOST: u32 = 1 << 14;

/// Reads again of a persistent table that rewrites of the global tables
/// met, at most, before a draw keeps what it read (`State::stage_lists`).
/// A rewrite is one block's table, once a frame: a reading met by many in
/// a row is not expected.
const TABLE_REREADS: u32 = 16;

/// How many of the entries of `table`, a handle that lies in `heap`
/// ([`crate::descriptor::Heap::index`]), lie in the heap: the first so
/// many. Entry k, at `table` + 32·k, is at or past the heap's start as
/// `table` is, so it lies in the heap exactly when it is below the heap's
/// end ([`crate::descriptor::Heap::end`]): when k < ceil((end − table) / 32).
/// Found once for a table, so that no entry's test divides; past these, an
/// entry has no record (`State::list_entry` names the null slot).
fn entries_in(heap: &crate::descriptor::Heap, table: u64) -> u32 {
    u32::try_from(heap.end().saturating_sub(table).div_ceil(32)).unwrap_or(u32::MAX)
}

/// A table's constant view of `size` bytes at `address` inside a piece
/// (`crate::pieces`), not on 256 bytes of its buffer: where no program was
/// declared to write the piece, its bytes are its system copy's, read into
/// the list's scratch memory now, and the view reads them there. A piece's
/// system copy is final while the piece lives (a placed buffer's from its
/// place to its release; a vertex copy is not filled again after a bind).
/// None where a program was declared to write it (the card's bytes are not
/// the system copy's) or with no scratch memory: the copy on the card is
/// kept.
fn piece_constants(list: &HostList, address: u64, size: u32) -> Option<Constants> {
    let Some(from) = crate::pieces::readable_unwritten(address, u64::from(size), crate::pieces::Reader::Constants) else {
        crate::host::CARD_CONSTANTS[10].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    let Some((buffer, offset, _, to)) = list.scratch_view(u64::from(size)) else {
        crate::host::CARD_CONSTANTS[11].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    // SAFETY: `size` bytes of the list's scratch memory, which it holds
    // until its reset.
    let into = unsafe { std::slice::from_raw_parts_mut(to, size as usize) };
    if !crate::host::read_title(from as *const u8, into) {
        return None;
    }
    Some(Constants::Copied(buffer.to_owned(), offset))
}

/// `CAIPI_CASCADE_HOLD`: the size of the sun's cascade struct's view, learned
/// at the cascade shadow dispatch (`Draw::learn_cascade_struct`); 0 before.
static CASCADE_STRUCT_SIZE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The plan (`crate::halfrate::frames`) each cascade's held values were last noted at.
static CASCADE_NOTED_AT: [AtomicU64; 4] = [const { AtomicU64::new(u64::MAX) }; 4];
/// By cascade: its scale and offset (three words each) plus camera eye position
/// on the last frame it was drawn (for camera-translation ΔC reprojection).
static CASCADE_HELD: std::sync::Mutex<[Option<([u32; 6], Option<[f32; 3]>)>; 4]> = std::sync::Mutex::new([None; 4]);
static CASCADE_PATCHED: AtomicU64 = AtomicU64::new(0);

fn cascade_hold_sign() -> f32 {
    static SIGN: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *SIGN.get_or_init(|| match std::env::var("CAIPI_CASCADE_HOLD_SIGN").ok().as_deref().map(str::trim) {
        Some("-1" | "neg" | "minus") => -1.0,
        Some("0" | "off") => 0.0,
        _ => 1.0,
    })
}

/// `CAIPI_CASCADE_HOLD` (with `CAIPI_CASCADE_ALTERNATE`): whether the sun's
/// cascade struct is held for the cascades left out of a frame.
pub(crate) fn cascade_hold_on() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let on = caipi_core::switch::on("CAIPI_CASCADE_HOLD");
        if on {
            tracing::info!(
                "CAIPI_CASCADE_HOLD: on a frame a cascade at half rate is left out of, the sun's cascade struct is read with that cascade's scale and offset of the frame it was drawn in"
            );
        }
        on
    });
    *ON
}

/// Whether `w` (the struct's first 64 words) is the sun's cascade struct:
/// three orthonormal light axes at words 0, 4 and 8, and 4.0 (the cascade
/// count) at word 15.
fn is_cascade_struct(w: &[u32]) -> bool {
    if w.len() < 64 || w[15] != 0x4080_0000 {
        return false;
    }
    let f = |i: usize| f32::from_bits(w[i]);
    let axis = |a: usize| [f(a), f(a + 1), f(a + 2)];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let (x, y, z) = (axis(0), axis(4), axis(8));
    [(x, x, 1.0), (y, y, 1.0), (z, z, 1.0), (x, y, 0.0), (x, z, 0.0), (y, z, 0.0)]
        .iter()
        .all(|&(a, b, want)| (dot(a, b) - want).abs() < 1e-3)
}

/// `CAIPI_CASCADE_HOLD`'s camera: the eye the title's render thread had at
/// the frame's plan (`crate::halfrate::frame_eye`, read with frame
/// generation off too), else the upscaler's (frame generation on).
fn cascade_eye() -> Option<[f32; 3]> {
    crate::halfrate::frame_eye()
        .or_else(|| crate::dlssfg::last_eye().map(|(_, e)| e))
        .filter(|e| e.iter().all(|v| v.is_finite()))
}

/// How far the light space moved with the camera: `M · delta`, `M` the
/// sun's light matrix of the cascade struct `w` as its readers apply it.
/// The console's shaders take the light-space position's component `k`
/// as `Σ_j w[4j + k] · d_j` (`191ecaed66eea3b1`, the three `fmad` chains
/// from words 0..10 of the struct at table 1 +0xe0): the words at 0, 4, 8
/// are the matrix's first column, not its first row.
fn light_space_delta(w: &[u32], delta: [f32; 3]) -> [f32; 3] {
    let f = |i: usize| f32::from_bits(w[i]);
    std::array::from_fn(|k| f(k) * delta[0] + f(4 + k) * delta[1] + f(8 + k) * delta[2])
}

/// The sun's cascade struct (`size` bytes at `address`) for a draw of
/// `list`: on a frame a cascade at half rate is drawn, its scale (word 36 +
/// 4i) and offset (word 52 + 4i) noted; on a frame it is left out of, a copy
/// in the list's scratch with the noted ones, so the map drawn on the frame
/// before is read where it was drawn (the light axes turn only with the sun).
fn cascade_hold(list: &HostList, address: u64, size: u32) -> Option<Constants> {
    let want = CASCADE_STRUCT_SIZE.load(Ordering::Relaxed);
    if want == 0 || size != want {
        return None;
    }
    let (half, skipped) = crate::halfrate::cascades_now()?;
    let frame = crate::halfrate::frames();
    let words = |bytes: &[u8]| -> [u32; 68] {
        let mut out = [0u32; 68];
        for (o, c) in out.iter_mut().zip(bytes.chunks_exact(4)) {
            *o = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        }
        out
    };
    // Record every half-rate cascade that IS drawn on this frame (even when
    // another staggered cascade is skipped on the same frame).
    let drawn = half & !skipped;
    let mut need_note = 0u8;
    if drawn != 0 {
        for c in 0..4 {
            if drawn & (1 << c) != 0 && CASCADE_NOTED_AT[c].load(Ordering::Relaxed) != frame {
                need_note |= 1 << c;
            }
        }
    }
    if skipped == 0 {
        if need_note == 0 {
            return None;
        }
        if size < 272 {
            return None;
        }
        let mut head = [0u8; 272];
        if !crate::host::read_title(address as *const u8, &mut head) {
            return None;
        }
        let w = words(&head);
        if !is_cascade_struct(&w) {
            return None;
        }
        let eye = cascade_eye();
        let mut held = CASCADE_HELD.lock().unwrap_or_else(|e| e.into_inner());
        for c in 0..4 {
            if need_note & (1 << c) != 0 {
                let (s, o) = (36 + 4 * c, 52 + 4 * c);
                held[c] = Some(([w[s], w[s + 1], w[s + 2], w[o], w[o + 1], w[o + 2]], eye));
                CASCADE_NOTED_AT[c].store(frame, Ordering::Relaxed);
            }
        }
        return None;
    }
    if size < 272 {
        return None;
    }
    // Once per list and frame: the list's copy is read by its later draws
    // (its scratch is the list's until its reset, which changes its key).
    thread_local! {
        static MADE: std::cell::RefCell<Option<((u64, u64), u64, u64, ID3D12Resource, u64)>> = const { std::cell::RefCell::new(None) };
    }
    let key = list.refresh_key();
    if need_note == 0
        && let Some(at) = MADE.with_borrow(|m| {
            m.as_ref()
                .filter(|(k, f, a, _, _)| *k == key && *f == frame && *a == address)
                .map(|(_, _, _, b, o)| Constants::Copied(b.clone(), *o))
        })
    {
        return Some(at);
    }
    let (buffer, offset, _, to) = list.scratch_view(u64::from(size))?;
    // SAFETY: `size` bytes of the list's scratch memory, which it holds
    // until its reset.
    let into = unsafe { std::slice::from_raw_parts_mut(to, size as usize) };
    if !crate::host::read_title(address as *const u8, into) {
        return None;
    }
    let head_w = words(&into[..272]);
    if !is_cascade_struct(&head_w) {
        return None;
    }
    let eye_now = cascade_eye();
    let held = {
        let mut guard = CASCADE_HELD.lock().unwrap_or_else(|e| e.into_inner());
        if need_note != 0 {
            for c in 0..4 {
                if need_note & (1 << c) != 0 {
                    let (s, o) = (36 + 4 * c, 52 + 4 * c);
                    guard[c] = Some(([head_w[s], head_w[s + 1], head_w[s + 2], head_w[o], head_w[o + 1], head_w[o + 2]], eye_now));
                    CASCADE_NOTED_AT[c].store(frame, Ordering::Relaxed);
                }
            }
        }
        *guard
    };
    let sign = cascade_hold_sign();
    let mut put = |word: usize, value: u32| into[word * 4..word * 4 + 4].copy_from_slice(&value.to_le_bytes());
    for c in 0..4 {
        if skipped & (1 << c) != 0
            && let Some((h, eye_drawn)) = held[c]
        {
            let (s, o) = (36 + 4 * c, 52 + 4 * c);
            let delta = match (eye_now, eye_drawn) {
                (Some(en), Some(ed)) if sign != 0.0 => {
                    let d = [en[0] - ed[0], en[1] - ed[1], en[2] - ed[2]];
                    let dist2 = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
                    // Guard against camera cuts / teleports (> 50 m in one frame).
                    if dist2 < 2500.0 { d } else { [0.0; 3] }
                }
                _ => [0.0; 3],
            };
            let moved = light_space_delta(&head_w, delta);
            for k in 0..3 {
                put(s + k, h[k]);
                let scale_k = f32::from_bits(h[k]);
                let off_k = f32::from_bits(h[3 + k]);
                let adj = off_k + sign * scale_k * moved[k];
                put(o + k, adj.to_bits());
            }
        }
    }
    MADE.with_borrow_mut(|m| *m = Some((key, frame, address, buffer.to_owned(), offset)));
    let n = CASCADE_PATCHED.fetch_add(1, Ordering::Relaxed);
    if n < 3 || n.is_power_of_two() {
        tracing::info!("CAIPI_CASCADE_HOLD: cascade struct held ({} so far; cascades left out {skipped:#06b}, {size} bytes)", n + 1);
    }
    Some(Constants::Copied(buffer.to_owned(), offset))
}

/// Where a draw reads the constants of a table's constant view
/// ([`table_constants`]).
enum Constants {
    /// In the heap view (`HostHeap::heap_view`), at this offset in units of
    /// 16 bytes: the card reads the fed heap's bytes where they are.
    InHeap(u32),
    /// At this byte of a buffer of the host's, on 256 bytes with room for
    /// the view: a raw view is made of them at a slot of the list's own.
    /// `true`: the bytes are on the card (a host copy), which title memory
    /// may not have yet; `false`: filled on the CPU.
    At(ID3D12Resource, u64, bool),
    /// A point-in-list snapshot (`HostList::card_constants_at` or
    /// [`piece_constants`]): a later point of the list may write the memory
    /// and read other bytes, so [`DirectMemo`] never caches it.
    Copied(ID3D12Resource, u64),
}

/// Where a table's constant view of `size` bytes at `address` reads its
/// constants for a draw of `list`: in the heap view of `host`, the title's
/// graphics heap fed in the card's memory; the copy on the card where
/// flights write them; the host copy of memory the GPU owns (inside a
/// piece, off 256 bytes: the list's scratch memory, filled now from the
/// piece's system copy); else the list's scratch memory, filled
/// when it is submitted (none without scratch memory).
fn table_constants(
    list: &HostList,
    host: &crate::descriptor::host::HostHeap,
    memo: &mut Memo,
    address: u64,
    size: u32,
) -> Option<Constants> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    // The sun's cascade struct on a frame a cascade is left out of
    // (`CAIPI_CASCADE_HOLD`; off, one load).
    if cascade_hold_on()
        && let Some(at) = cascade_hold(list, address, size)
    {
        return Some(at);
    }
    // Fed in the card's memory (`crate::heapfeed`): read where it is, at its
    // offset in the heap view. Its bytes are complete before the list is
    // closed (announced before, and the list's submission goes behind their
    // copies). The ask for its refresh moves no bytes: the submission reads
    // it as the list's read of that memory.
    if crate::heapfeed::holds(address, u64::from(size))
        && let Some(shadow) = memo.find_ref(address, u64::from(size), Asker::Constants)
        && shadow.fed()
    {
        if let Some(units) = host.heap_view(address, size) {
            shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            count_constants_in_place();
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OFF_256, u64::from(!address.is_multiple_of(256)));
            return Some(Constants::InHeap(units));
        }
        // No heap view: on 256 bytes with the view's room, bound in the card
        // buffer where it is, as a root view is; else filled from title
        // memory below.
        if shadow.room(address) >= u64::from(size).next_multiple_of(256)
            && let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(256))
        {
            shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            return Some(Constants::At(shadow.buffer.clone(), offset, true));
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::CONSTANTS_NOT_VIEWED, 1);
    }
    // Memory whose bytes are in a buffer on the card (what flights' shaders
    // write, or memory the GPU owns): read there. On 256 bytes with the
    // view's room they are read where they are, as the console reads them
    // and as a root view is (`root_view`): the title's barriers order the
    // read behind the write. Elsewhere the bytes are copied on the card
    // into the list's constants buffer, a copy between two transitions
    // behind a wait for every earlier store; or, inside a piece no program
    // writes, read on the CPU from its system copy.
    let on_card = |shadow: &std::sync::Arc<crate::shadow::Shadow>, which: usize| {
        shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
        let gpu = shadow.gpu(address);
        let reason = if !gpu.is_multiple_of(256) {
            if address.is_multiple_of(256) {
                crate::host::CARD_CONSTANTS[7].fetch_add(1, Ordering::Relaxed);
            }
            // Inside a piece: its system copy's bytes, read on the CPU with
            // no copy on the card where no program writes the piece
            // ([`piece_constants`]).
            if shadow.pieces_buffer() {
                crate::host::CARD_CONSTANTS[8].fetch_add(1, Ordering::Relaxed);
                if let Some(at) = piece_constants(list, address, size) {
                    crate::host::CARD_CONSTANTS[9].fetch_add(1, Ordering::Relaxed);
                    return Some(at);
                }
            }
            crate::host::CARD_CONSTANTS[which + 1].fetch_add(1, Ordering::Relaxed);
            "not on 256 bytes of the host buffer"
        } else if shadow.room(address) < u64::from(size).next_multiple_of(256) {
            crate::host::CARD_CONSTANTS[which + 2].fetch_add(1, Ordering::Relaxed);
            "no room for the view in the host buffer"
        } else if let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(256)) {
            crate::host::CARD_CONSTANTS[which].fetch_add(1, Ordering::Relaxed);
            return Some(Constants::At(shadow.buffer.clone(), offset, true));
        } else {
            "not on 256 bytes of the host buffer's own bytes"
        };
        // The first copies in each 64 KiB of title memory, named: what the
        // title keeps there says what would let the view be bound.
        static NAMED_FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !NAMED_FULL.load(Ordering::Relaxed) {
            static NAMED: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
            let (start, len) = shadow.span();
            let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
            if named.len() < 32 {
                if !named.contains(&(address >> 16)) {
                    named.push(address >> 16);
                    tracing::debug!(
                        "constant view: copied on the card ({reason}): title {address:#x}, {size} bytes, {:#x} bytes into \
                         the copy of {start:#x}+{len:#x}",
                        address - start,
                    );
                }
                if named.len() >= 32 {
                    NAMED_FULL.store(true, Ordering::Relaxed);
                }
            } else {
                NAMED_FULL.store(true, Ordering::Relaxed);
            }
        }
        list.card_constants_at(shadow, address, u64::from(size)).map(|(buffer, at)| Constants::Copied(buffer, at))
    };
    if crate::host::late()
        && crate::host::flights_write(address as usize, address as usize + size as usize)
        && let Some(shadow) = memo.find_ref(address, u64::from(size), Asker::Constants)
        && !shadow.writes_stay()
        && crate::host::flights_write_only(&shadow, address as usize, address as usize + size as usize)
        && let Some(at) = on_card(&shadow, 0)
    {
        return Some(at);
    }
    if (crate::regions::owned(address as usize, size as usize) || crate::pieces::holds(address, u64::from(size)))
        && let Some(shadow) = memo.find_ref(address, u64::from(size), Asker::Constants)
        && shadow.owned()
        && let Some(at) = on_card(&shadow, 3)
    {
        return Some(at);
    }
    if crate::regions::touches_owned(address as usize, size as usize) {
        crate::regions::refused(crate::regions::Refused::Constants, address as usize, size as usize);
    }
    let (buffer, offset, _, to) = list.scratch_view(u64::from(size))?;
    list.defer_fill(to, address as *const u8, size as usize, crate::host::StepFrom::FillTable);
    #[cfg(feature = "diagnostics")]
    drawstat::add(drawstat::CONSTANTS_FILLED, 1);
    Some(Constants::At(buffer.to_owned(), offset, false))
}

/// Diagnostics: the hash of the program of `pipeline` translated as `t`.
#[cfg(feature = "diagnostics")]
fn program_of(pipeline: usize, t: &crate::pipeline::Translated) -> String {
    crate::pipeline::host_pipeline(pipeline as This)
        .and_then(|p| p.stages.iter().find(|s| std::ptr::eq(s.translated(), t)))
        .map_or_else(|| "?".to_owned(), |s| s.shader.hash.to_string())
}

/// Draws recorded on the host GPU since the last frame line.
static DRAWN: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static DRAWN_TLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static DISPATCHED_TLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static CONST_IN_PLACE_TLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[inline]
fn count_drawn() {
    DRAWN_TLS.with(|c| {
        let n = c.get() + 1;
        if n >= 64 {
            DRAWN.fetch_add(n, Ordering::Relaxed);
            c.set(0);
        } else {
            c.set(n);
        }
    });
}

#[inline]
fn count_dispatched() {
    DISPATCHED_TLS.with(|c| {
        let n = c.get() + 1;
        if n >= 64 {
            DISPATCHED.fetch_add(n, Ordering::Relaxed);
            c.set(0);
        } else {
            c.set(n);
        }
    });
}

#[inline]
fn count_constants_in_place() {
    CONST_IN_PLACE_TLS.with(|c| {
        let n = c.get() + 1;
        if n >= 64 {
            crate::host::CONSTANTS_IN_PLACE.fetch_add(n, Ordering::Relaxed);
            c.set(0);
        } else {
            c.set(n);
        }
    });
}

/// `n` more title draws run on the host, within one host execution
/// (`CAIPI_EI_MERGE`, `crate::list` `execute_indirect_run`): counted as the
/// draws they are.
pub(crate) fn drawn_within(n: u32) {
    for _ in 0..n {
        count_drawn();
    }
}

/// Draws run on the host so far.
pub(crate) fn drawn() -> u64 {
    DRAWN.load(Ordering::Relaxed)
}

/// The draws traced since the last present (diagnostics builds, with
/// debug logging for this module): logged when the frame comes out black.
#[cfg(feature = "diagnostics")]
static FRAME: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The draws traced since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn take_frame() -> Vec<String> {
    std::mem::take(&mut *FRAME.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Draws, mesh dispatches and dispatches recorded but not run on the host
/// (no host pipeline) since the last call.
pub(crate) fn take_dropped() -> u64 {
    DROPPED.swap(0, Ordering::Relaxed)
}

/// Draws and dispatches dropped since the last [`take_dropped`].
pub(crate) fn dropped_now() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}
/// A root SRV's dynamic slot in a list, and the host copy it shows.
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>);

/// Buffer views of the heap whose slot showed another host buffer than
/// the copy the pass brought up to date for them, since the start
/// (diagnostics; for the memory line). It stays 0 while the pass and the
/// slots agree.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
/// Draws that recorded their vertex buffers or index buffer on the host
/// list, and draws that found both as recorded ([`State::input_buffers`]).
#[cfg(feature = "diagnostics")]
static INPUT_SETS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The diagnostics report's line of [`INPUT_SETS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn input_report(frames: f64) {
    let n = |k: usize| INPUT_SETS[k].swap(0, Ordering::Relaxed) as f64 / frames;
    tracing::debug!(
        "vertex and index buffers per frame: draws that recorded them on their host list {:.0}, draws that found them as \
         recorded {:.0}",
        n(0),
        n(1)
    );
}
/// Passes over the view heap's buffer views for shaders that pick them by
/// index ([`State::heap_buffers`]), and the microseconds they took.
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
/// Buffer views the pass looked at, and the host copies it refreshed.
pub(crate) static HEAP_PASS_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Of the views looked at, by what named them: the slot was written; a
/// release ended its view; the host copies of its memory changed; a pass
/// over every slot (a heap's first, or after more releases or changes than
/// their logs keep); in a diagnostics build, the sweep's share
/// (`SWEEP_PASSES`).
pub(crate) static HEAP_PASS_WHY: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// What the sweep's looks found that none of the events had named
/// ([`Picks::unheard`]): a view that had ended; a view whose memory has no
/// copy any more; a copy where there was none; another copy; another range
/// of the same copy. While these stay 0 the events name every slot whose
/// answer changes, and the sweep finds nothing.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SWEEP_FOUND: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Passes in which the sweep comes round to every buffer view of the heap
/// once.
#[cfg(feature = "diagnostics")]
const SWEEP_PASSES: usize = 16;

/// Says every 2,048 passes what one took on average: slots looked at, those
/// found as they were, parts of the held copies made again, microseconds.
fn heap_pass_said(pass: [u64; 4], copies: usize) {
    const EVERY: u64 = 2048;
    static SUM: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    static PASSES: AtomicU64 = AtomicU64::new(0);
    for (sum, n) in SUM.iter().zip(pass) {
        sum.fetch_add(n, Ordering::Relaxed);
    }
    if PASSES.fetch_add(1, Ordering::Relaxed) % EVERY == EVERY - 1 {
        let [slots, same, remade, micros] = [0, 1, 2, 3].map(|i| SUM[i].swap(0, Ordering::Relaxed) as f64 / EVERY as f64);
        tracing::info!(
            "buffer views picked by index, a pass (average of {EVERY}): {slots:.0} slots looked at, {same:.0} of them as \
             they were; {copies} host copies held, {remade:.1} of {HELD_CHUNKS} parts made again; {:.2} ms",
            micros / 1e3
        );
    }
}

/// What the pass over the buffer views shaders pick by index
/// ([`State::heap_buffers`]) keeps of a title slot from pass to pass.
struct Picked {
    /// The host copy the slot's view reads and the range `[from, to)` it
    /// reads there; none while its memory has no copy.
    copy: Option<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)>,
    /// The title memory whose host copies decide `copy`
    /// (`descriptor::host::buffer_copy_watched`).
    watch: (u64, u64),
    /// The view table's entry the slot's record names, if it names one.
    entry: Option<u32>,
}

/// Active watches of up to 4 MiB are indexed into 1 MiB buckets.
const WATCH_BUCKET_SHIFT: u32 = 20;
const WATCH_LARGE: u64 = 4 << WATCH_BUCKET_SHIFT;

/// The pass's slots of one host heap, with what names the ones to look at
/// again: a release by the entry of the view it ends, a change of host
/// copies by the memory it is told for.
struct Picks {
    passes: u64,
    /// The counts of copy changes (`descriptor::stage::seq`) and of ended
    /// views (`descriptor::ended_count`) the last pass began at.
    seq: u64,
    ended: u64,
    /// Where the sweep's next share begins.
    #[cfg(feature = "diagnostics")]
    cursor: u32,
    slots: crate::host::FastMap<u32, Picked>,
    /// (entry, slot) of the slots whose record names a table entry.
    by_entry: std::collections::BTreeSet<(u32, u32)>,
    /// The slots of each watched range.
    by_watch: crate::host::FastMap<(u64, u64), std::collections::BTreeSet<u32>>,
    /// Active watches of up to [`WATCH_LARGE`], indexed by each 1 MiB bucket they meet.
    by_bucket: std::collections::BTreeMap<u64, crate::host::FastSet<(u64, u64)>>,
    /// Watches too large to index by bucket.
    large_watches: crate::host::FastSet<(u64, u64)>,
    /// Per host copy that slots' views read (by the copy's address): what
    /// they read of it ([`Span`]). Kept as slots are taken and put: a pass
    /// refreshes each copy over the span its views cover, and working the
    /// spans out from every slot at every pass was most of the pass (some
    /// 80,000 slots for 6,400 copies, each hashed into a map made anew).
    /// In [`HELD_CHUNKS`] parts by [`held_chunk`].
    spans: Box<[crate::host::FastMap<usize, Span>; HELD_CHUNKS]>,
    /// The slots whose view reads a copy.
    views: u32,
    /// The copies of `spans` as the pass hands them to its list, made again only
    /// where they changed: `dirty` has a bit for each part of `spans` that did.
    published: std::sync::Arc<HeldCopies>,
    dirty: u64,
}

/// The parts [`Picks`] keeps its host copies in: while the title streams, a few
/// copies come and go every frame, and only their parts are gone through again.
const HELD_CHUNKS: usize = 64;

/// The part a host copy (by its address) is in.
fn held_chunk(copy: usize) -> usize {
    ((copy as u64 >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 58) as usize
}

/// The host copies a pass over the view heap's buffer views found, for the list
/// that runs it ([`State::heap_buffers`]). The list holds all of it at once
/// ([`HostList::hold_copies`]): held one by one, some 6,000 copies were a map
/// entry and a reference each, taken at the pass and let go at the list's reset.
pub(crate) struct HeldCopies {
    chunks: [std::sync::Arc<HeldChunk>; HELD_CHUNKS],
    keys: std::sync::Arc<HeldKeys>,
    copies: usize,
}

/// One part of [`HeldCopies`].
struct HeldChunk {
    /// Copies a list only has to hold (`Shadow::only_held`).
    _held: Box<[std::sync::Arc<crate::shadow::Shadow>]>,
    /// The buffer objects of those copies: a use while a write lock on one is
    /// open is noted, as `Shadow::owned_use` does.
    objects: Box<[std::sync::Arc<crate::bufobj::Object>]>,
    /// The others, with the span to bring up to date.
    rest: Box<[(std::sync::Arc<crate::shadow::Shadow>, u64, u64)]>,
    /// The addresses of `_held`'s copies, in order.
    keys: std::sync::Arc<[usize]>,
}

/// The addresses of the copies [`HeldCopies`] holds: a submission's plan names
/// them by address (`crate::host`'s `Touch`) and keeps none alive.
pub(crate) struct HeldKeys([std::sync::Arc<[usize]>; HELD_CHUNKS]);

impl HeldKeys {
    pub(crate) fn contains(&self, copy: usize) -> bool {
        self.0[held_chunk(copy)].binary_search(&copy).is_ok()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().flat_map(|part| part.iter().copied())
    }
}

impl HeldChunk {
    fn of(spans: &crate::host::FastMap<usize, Span>) -> HeldChunk {
        // (A diagnostics build notes each ask of a copy: one by one there.)
        let together = !cfg!(feature = "diagnostics") && crate::perf_flags::heap_hold();
        let (mut held, mut objects, mut rest) = (Vec::with_capacity(spans.len()), Vec::new(), Vec::new());
        for span in spans.values() {
            let (Some(&from), Some(&to)) = (span.from.keys().next(), span.to.keys().next_back()) else { continue };
            if together && span.shadow.only_held() {
                objects.extend(span.shadow.object().cloned());
                held.push(span.shadow.clone());
            } else {
                rest.push((span.shadow.clone(), from, to));
            }
        }
        let mut keys: Vec<usize> = held.iter().map(|copy| std::sync::Arc::as_ptr(copy) as usize).collect();
        keys.sort_unstable();
        HeldChunk { _held: held.into(), objects: objects.into(), rest: rest.into(), keys: keys.into() }
    }
}

impl HeldCopies {
    fn of(chunks: [std::sync::Arc<HeldChunk>; HELD_CHUNKS]) -> HeldCopies {
        let copies = chunks.iter().map(|c| c._held.len() + c.rest.len()).sum();
        let keys = std::sync::Arc::new(HeldKeys(std::array::from_fn(|k| chunks[k].keys.clone())));
        HeldCopies { chunks, keys, copies }
    }

    pub(crate) fn keys(&self) -> &std::sync::Arc<HeldKeys> {
        &self.keys
    }
}

impl Default for Picks {
    fn default() -> Self {
        Self {
            passes: 0,
            seq: 0,
            ended: 0,
            #[cfg(feature = "diagnostics")]
            cursor: 0,
            slots: Default::default(),
            by_entry: Default::default(),
            by_watch: Default::default(),
            by_bucket: Default::default(),
            large_watches: Default::default(),
            spans: Box::new(std::array::from_fn(|_| Default::default())),
            views: 0,
            published: {
                let none = std::sync::Arc::new(HeldChunk::of(&Default::default()));
                std::sync::Arc::new(HeldCopies::of(std::array::from_fn(|_| none.clone())))
            },
            dirty: 0,
        }
    }
}

/// The views of [`Picks`]' slots that read one host copy: where they begin
/// and end in title memory, each with the number of views there. The span
/// they cover is from the lowest beginning to the highest end.
struct Span {
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    from: std::collections::BTreeMap<u64, u32>,
    to: std::collections::BTreeMap<u64, u32>,
}

/// Per host view heap: what each slot's buffer view reads, kept from pass to
/// pass ([`Picks`]). A heap's entry is dropped with the heap
/// ([`forget_heap`]). Without that, entries for destroyed heaps outlive them
/// for the run, and a recycled `HostHeap` address would reuse stale passes,
/// slots, spans and copies — the stale state is the worse half of the bug.
static HEAP_PICKS: std::sync::Mutex<Option<std::collections::HashMap<usize, Picks>>> =
    std::sync::Mutex::new(None);

/// Drops the per-heap buffer-view cache when a title descriptor heap's
/// `HostHeap` is destroyed (`crate::descriptor::Heap::drop`).
pub(crate) fn forget_heap(host: &crate::descriptor::host::HostHeap) {
    forget_heap_at(std::ptr::from_ref(host) as usize);
}

/// [`forget_heap`] by the address `heap_buffers` keys `Picks` by.
fn forget_heap_at(host_ptr: usize) {
    // Take the entry out under the lock and drop it after: a large view
    // heap's `Picks` holds tens of thousands of entries and `Arc<Shadow>`s,
    // and every recording thread passes through this mutex.
    let gone = HEAP_PICKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|kept| kept.remove(&host_ptr));
    drop(gone);
}

impl Picks {
    fn index_watch(&mut self, watch: (u64, u64)) {
        let (start, end) = watch;
        if end <= start {
            return;
        }
        if end - start > WATCH_LARGE {
            self.large_watches.insert(watch);
        } else {
            for bucket in (start >> WATCH_BUCKET_SHIFT)..=((end - 1) >> WATCH_BUCKET_SHIFT) {
                self.by_bucket.entry(bucket).or_default().insert(watch);
            }
        }
    }

    fn unindex_watch(&mut self, watch: (u64, u64)) {
        let (start, end) = watch;
        if end <= start {
            return;
        }
        if end - start > WATCH_LARGE {
            self.large_watches.remove(&watch);
        } else {
            for bucket in (start >> WATCH_BUCKET_SHIFT)..=((end - 1) >> WATCH_BUCKET_SHIFT) {
                if let std::collections::btree_map::Entry::Occupied(mut entry) = self.by_bucket.entry(bucket) {
                    entry.get_mut().remove(&watch);
                    if entry.get().is_empty() {
                        entry.remove();
                    }
                }
            }
        }
    }

    /// Appends the slots whose watches overlap the sorted, disjoint `changes`,
    /// visiting each affected bucket once without a `seen_watches` hash set.
    fn slots_meeting(&self, changes: &[(u64, u64)], out: &mut Vec<u32>) {
        for &watch in &self.large_watches {
            if meets(changes, watch) {
                out.extend(self.by_watch[&watch].iter().copied());
            }
        }
        if let &[(start, end)] = changes
            && start < end
            && start >> WATCH_BUCKET_SHIFT == (end - 1) >> WATCH_BUCKET_SHIFT
        {
            if let Some(watches) = self.by_bucket.get(&(start >> WATCH_BUCKET_SHIFT)) {
                for &watch in watches {
                    if watch.0 < end && watch.1 > start {
                        out.extend(self.by_watch[&watch].iter().copied());
                    }
                }
            }
            return;
        }
        let mut previous_end: u64 = 0;
        for (i, &(start, end)) in changes.iter().enumerate() {
            if end <= start {
                continue;
            }
            // Each bucket sees all its changes on the first visit, even if the
            // last change in it continues into another bucket.
            let first = (start >> WATCH_BUCKET_SHIFT).max(previous_end.div_ceil(1 << WATCH_BUCKET_SHIFT));
            let last = (end - 1) >> WATCH_BUCKET_SHIFT;
            let prior = previous_end;
            previous_end = end;
            if first > last {
                continue;
            }
            for (&bucket, watches) in self.by_bucket.range(first..=last) {
                let rest = &changes[i + 1..];
                let count = if bucket == last {
                    rest.iter().take_while(|&&(at, _)| at >> WATCH_BUCKET_SHIFT == bucket).count()
                } else {
                    0
                };
                // A watch reaching this bucket has already matched if it began
                // before the preceding change ended, or before this bucket
                // when the current change crosses the boundary.
                let base = bucket << WATCH_BUCKET_SHIFT;
                let lower = if start < base { base } else { prior };
                let through = changes[i + count].1;
                for &watch in watches {
                    if watch.0 < through
                        && watch.1 > start
                        && watch.0 >= lower
                        && (watch.0 < end || meets(&rest[..count], watch))
                    {
                        out.extend(self.by_watch[&watch].iter().copied());
                    }
                }
            }
        }
    }

    /// The copies now, and what was handed out before if that is another: to
    /// be let go with `HEAP_PICKS` unlocked, as it may be the last to hold a copy.
    fn published(&mut self) -> (std::sync::Arc<HeldCopies>, Option<std::sync::Arc<HeldCopies>>) {
        let mut before = None;
        if self.dirty != 0 {
            let chunks = std::array::from_fn(|k| {
                if self.dirty & (1 << k) != 0 {
                    std::sync::Arc::new(HeldChunk::of(&self.spans[k]))
                } else {
                    self.published.chunks[k].clone()
                }
            });
            before = Some(std::mem::replace(&mut self.published, std::sync::Arc::new(HeldCopies::of(chunks))));
            self.dirty = 0;
        }
        (std::sync::Arc::clone(&self.published), before)
    }

    /// Whether what is kept of `slot` is what a look at it found, `now`.
    fn same(&self, slot: u32, now: Option<&Picked>) -> bool {
        match (self.slots.get(&slot), now) {
            (None, None) => true,
            (Some(was), Some(now)) => {
                was.entry == now.entry
                    && was.watch == now.watch
                    && match (&was.copy, &now.copy) {
                        (None, None) => true,
                        (Some(a), Some(b)) => std::sync::Arc::ptr_eq(&a.0, &b.0) && (a.1, a.2) == (b.1, b.2),
                        _ => false,
                    }
            }
            _ => false,
        }
    }

    fn take(&mut self, slot: u32) -> Option<Picked> {
        let was = self.slots.remove(&slot)?;
        if let Some(entry) = was.entry {
            self.by_entry.remove(&(entry, slot));
        }
        if let Some((shadow, from, to)) = &was.copy {
            let key = std::sync::Arc::as_ptr(shadow) as usize;
            let part = held_chunk(key);
            if let Some(span) = self.spans[part].get_mut(&key) {
                let old_min = span.from.keys().next().copied();
                let old_max = span.to.keys().next_back().copied();
                for (ends, at) in [(&mut span.from, from), (&mut span.to, to)] {
                    if let Some(n) = ends.get_mut(at) {
                        *n -= 1;
                        if *n == 0 {
                            ends.remove(at);
                        }
                    }
                }
                if span.from.is_empty() {
                    self.spans[part].remove(&key);
                    self.dirty |= 1 << part;
                } else if span.from.keys().next().copied() != old_min || span.to.keys().next_back().copied() != old_max {
                    self.dirty |= 1 << part;
                }
                self.views -= 1;
            }
        }
        if let Some(at) = self.by_watch.get_mut(&was.watch) {
            at.remove(&slot);
            if at.is_empty() {
                self.by_watch.remove(&was.watch);
                self.unindex_watch(was.watch);
            }
        }
        Some(was)
    }

    fn put(&mut self, slot: u32, picked: Picked) {
        if let Some(entry) = picked.entry {
            self.by_entry.insert((entry, slot));
        }
        if let Some((shadow, from, to)) = &picked.copy {
            let key = std::sync::Arc::as_ptr(shadow) as usize;
            let mut is_new = false;
            let part = held_chunk(key);
            let span = self.spans[part].entry(key).or_insert_with(|| {
                is_new = true;
                Span {
                    shadow: shadow.clone(),
                    from: Default::default(),
                    to: Default::default(),
                }
            });
            let old_min = span.from.keys().next().copied();
            let old_max = span.to.keys().next_back().copied();
            *span.from.entry(*from).or_default() += 1;
            *span.to.entry(*to).or_default() += 1;
            if is_new || old_min.is_none_or(|m| *from < m) || old_max.is_none_or(|m| *to > m) {
                self.dirty |= 1 << part;
            }
            self.views += 1;
        }
        let watch = picked.watch;
        let entry = self.by_watch.entry(watch);
        let new_watch = matches!(entry, std::collections::hash_map::Entry::Vacant(_));
        entry.or_default().insert(slot);
        if new_watch {
            self.index_watch(watch);
        }
        self.slots.insert(slot, picked);
    }

    /// What a look at a slot no event named found changed, as an index of
    /// [`HEAP_SWEEP_FOUND`]: `before` and `now` what was kept of the slot
    /// and what is, `alive` whether its record names a view now.
    #[cfg(feature = "diagnostics")]
    fn unheard(before: Option<&Picked>, alive: bool, now: Option<&Picked>) -> Option<usize> {
        let had = before.and_then(|p| p.copy.as_ref());
        let has = now.and_then(|p| p.copy.as_ref());
        match (had, has) {
            (_, None) if before.is_some() && !alive => Some(0),
            (Some(_), None) => Some(1),
            (None, Some(_)) => Some(2),
            (Some(a), Some(b)) if !std::sync::Arc::ptr_eq(&a.0, &b.0) => Some(3),
            (Some(a), Some(b)) if (a.1, a.2) != (b.1, b.2) => Some(4),
            _ => None,
        }
    }
}

/// `ranges` in order, those that meet joined.
fn joined(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match out.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

/// Whether one of the ranges of [`joined`] meets `[start, end)`.
fn meets(joined: &[(u64, u64)], (start, end): (u64, u64)) -> bool {
    // The first that ends past `start`: they are apart, so in order by
    // their ends too.
    let k = joined.partition_point(|r| r.1 <= start);
    joined.get(k).is_some_and(|r| r.0 < end)
}
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Marks the last traced draw as not run on the host.
#[cfg(feature = "diagnostics")]
fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

/// Dispatches run on the host so far.
static DISPATCHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn dispatched() -> u64 {
    DISPATCHED.load(Ordering::Relaxed)
}

/// The host address of a root constant buffer view: its buffer's host
/// copy, or for a constant buffer not 256-byte aligned there (the console
/// needs 16) a copy in upload memory.
/// shortcut: a root view has no size; constant buffers are taken as 64 KiB
/// (cut at their buffer's end).
///
/// `size`: what the engine's setter stored for the view (0: nothing).
fn root_view(list: &HostList, memo: &mut Memo, address: u64, size: u64) -> Option<u64> {
    // A root view at a null address: a buffer of zeros, what a null view
    // reads, and no copy of the memory from 0 on.
    if crate::shadow::in_null_page(address) {
        return crate::shadow::zeros();
    }
    let shadow = memo.find_ref(address, 1, Asker::RootCbv)?;
    let len = shadow.left(address).min(1 << 16);
    let gpu = shadow.gpu(address);
    // Who asks: with the engine's size, it is what the reader may read.
    let ask = if size != 0 { Ask::sized(Who::RootCbv, size) } else { Ask::sizeless(Who::RootCbv) };
    if gpu % 256 == 0 {
        shadow.refresh(list, address, len, ask);
        return Some(gpu);
    }
    // Memory the GPU owns: from its host copy, on the card where the list
    // stands.
    if shadow.owned() {
        shadow.refresh(list, address, len, ask);
        if let Some(gpu) = list.card_constants(&shadow, address, len) {
            crate::host::CARD_CONSTANTS[6].fetch_add(1, Ordering::Relaxed);
            return Some(gpu);
        }
        crate::regions::refused(crate::regions::Refused::Constants, address as usize, len as usize);
    }
    let (gpu, to) = list.scratch(len)?;
    list.defer_fill(to, address as *const u8, len as usize, crate::host::StepFrom::FillRoot);
    Some(gpu)
}

/// The user-data dword `USER_VIEW_BIAS` of the root view at `slot` of
/// `roots`: the bytes it begins past 16 in the host copy `find` gives for
/// its address (`State::root_uav`, `State::root_srv`), or in a block
/// of `blocks` the list handed out (on 16 bytes in title memory and in the
/// list's upload memory alike).
/// shortcut: found again here, not taken from the list's slot.
fn view_bias(
    roots: &[Root],
    blocks: &[UploadBlock],
    slot: u8,
    find_offset: impl FnOnce(u64) -> Option<u64>,
) -> u32 {
    let Some(&Root::View(address, _)) = roots.get(usize::from(slot)) else {
        return 0;
    };
    if blocks.iter().any(|b| b.start <= address && address - b.start < b.len) {
        return (address & 15) as u32;
    }
    find_offset(address).map_or(0, |off| (off & 15) as u32)
}

/// Brings a root shader resource view at `address` in `shadow` up to date
/// for a draw: with a `size` from the engine's setter (`crate::rootsize`)
/// that many bytes, copied whole at submission with nothing asked of the
/// guards (`Shadow::refresh_exact`); without one `len` bytes from there,
/// as root views always were. Counted either way (diagnostics).
fn refresh_root_srv(list: &HostList, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: u64, size: u64, len: u64) {
    let left = shadow.left(address);
    if size != 0 {
        let len = size.min(left);
        #[cfg(feature = "diagnostics")]
        {
            crate::rootsize::used(false, address, size, len, left);
            crate::finals::view_bound(address as usize, len as usize);
        }
        shadow.refresh_exact(list, address, len, Ask::sized(Who::RootSrvSized, size));
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::rootsize::used(false, address, size, len, left);
    shadow.refresh(list, address, len, Ask::sizeless(Who::RootSrv));
}

/// Binds host address `gpu` as the root SRV at `param`, or with none the
/// buffer of zeros (`crate::shadow::zeros`): what a null view reads. False
/// if there is nothing to bind.
fn root_srv_at(sent: &mut Sent, list: &HostList, gpu: Option<u64>, param: u32, compute: bool) -> bool {
    let Some(gpu) = gpu.or_else(crate::shadow::zeros) else {
        return false;
    };
    // SAFETY: an open list; the address is in a buffer the list holds, or
    // in the buffer of zeros, which lives as long as the process.
    unsafe { sent.set(list, compute, param, Arg::Srv, gpu) };
    true
}

/// A kind of root argument a bind sends a host list ([`Sent`]).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Arg {
    Srv = 1,
    Cbv,
    Uav,
    Table,
    Constants,
}

/// One root parameter's argument as the host list has it.
#[derive(Default)]
struct Had {
    /// 0 while not known, else the [`Arg`].
    kind: u8,
    /// A view's address or a table's handle.
    value: u64,
    /// A block of constants.
    words: Vec<u32>,
}

const USER_DATA_STACK_DWORDS: usize = 64;

/// Backing storage for `State::bind`'s `user_data` dwords: stack-allocated up
/// to `USER_DATA_STACK_DWORDS`, falling back to `Scratch::values` above that
/// threshold to avoid heap traffic on the common path.
enum UserDataValues {
    Stack { buf: [u32; USER_DATA_STACK_DWORDS], len: usize },
    Heap(Vec<u32>),
}

impl UserDataValues {
    #[inline]
    fn take(dwords: usize, scratch: &mut Vec<u32>) -> Self {
        if dwords <= USER_DATA_STACK_DWORDS {
            Self::Stack { buf: [0; USER_DATA_STACK_DWORDS], len: dwords }
        } else {
            let mut v = std::mem::take(scratch);
            v.clear();
            v.resize(dwords, 0);
            Self::Heap(v)
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [u32] {
        match self {
            Self::Stack { buf, len } => &mut buf[..*len],
            Self::Heap(v) => v.as_mut_slice(),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[u32] {
        match self {
            Self::Stack { buf, len } => &buf[..*len],
            Self::Heap(v) => v.as_slice(),
        }
    }

    #[inline]
    fn put_back(self, scratch: &mut Vec<u32>) {
        if let Self::Heap(v) = self {
            *scratch = v;
        }
    }
}

/// The root arguments the host list has, by bind point (graphics, compute)
/// and root parameter, as the binds sent them under the root signature set
/// there ([`State::host_roots`]): a bind sends an argument only if it is
/// another than the list has. A list keeps its root arguments from draw to
/// draw while the root signature stays, and vkd3d-proton does not compare
/// them: every set marks its parameter dirty, and the next draw sends the
/// driver what is dirty (the constants, the tables' offsets, the root
/// descriptors), equal or not.
///
/// Known from the root signature's set on ([`Sent::begin`]). Whatever else
/// sets root arguments on the list, a pass of the layer's, sets its own
/// root signature for them, after which the next bind sets the pipeline's
/// again (`State::host_compute_lost`, `State::set_again`). A dword written
/// alone into a block of constants leaves the block not known
/// ([`Sent::forget`]).
#[derive(Default)]
struct Sent {
    had: [Vec<Had>; 2],
    /// Root arguments sent, a running count (`CAIPI_EI_CENSUS`,
    /// `crate::eimerge::bound`).
    sends: u32,
}

impl Sent {
    /// A root signature was set at the bind point: none of its arguments is
    /// known.
    fn begin(&mut self, compute: bool) {
        self.had[usize::from(compute)].iter_mut().for_each(|h| h.kind = 0);
    }

    fn forget(&mut self, compute: bool, param: u32) {
        if let Some(h) = self.had[usize::from(compute)].get_mut(param as usize) {
            h.kind = 0;
        }
    }

    #[inline]
    fn at(&mut self, compute: bool, param: u32) -> &mut Had {
        let had = &mut self.had[usize::from(compute)];
        if had.len() <= param as usize {
            had.resize_with(param as usize + 1, Had::default);
        }
        &mut had[param as usize]
    }

    /// Sets the view at address `value`, or the table at handle `value`, at
    /// root parameter `param`, unless the list has it there.
    ///
    /// # Safety
    /// An open list with the root signature of `param` set; the address is
    /// in memory that lives until the list has run, the handle in the bound
    /// heap.
    #[inline]
    unsafe fn set(&mut self, list: &HostList, compute: bool, param: u32, kind: Arg, value: u64) {
        use crate::tablefill::{N, add};
        let table = kind == Arg::Table;
        let had = self.at(compute, param);
        if (had.kind, had.value) == (kind as u8, value) {
            add(if table { N::RootTablesSame } else { N::RootViewsSame }, 1);
            return;
        }
        (had.kind, had.value) = (kind as u8, value);
        self.sends = self.sends.wrapping_add(1);
        add(if table { N::RootTables } else { N::RootViews }, 1);
        let l = &list.list;
        // SAFETY: the caller's.
        unsafe {
            match (kind, compute) {
                (Arg::Srv, false) => l.SetGraphicsRootShaderResourceView(param, value),
                (Arg::Srv, true) => l.SetComputeRootShaderResourceView(param, value),
                (Arg::Cbv, false) => l.SetGraphicsRootConstantBufferView(param, value),
                (Arg::Cbv, true) => l.SetComputeRootConstantBufferView(param, value),
                (Arg::Uav, false) => l.SetGraphicsRootUnorderedAccessView(param, value),
                (Arg::Uav, true) => l.SetComputeRootUnorderedAccessView(param, value),
                (Arg::Table, false) => l.SetGraphicsRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Table, true) => l.SetComputeRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Constants, _) => unreachable!("constants are set whole (Sent::constants)"),
            }
        }
    }

    /// Sets the constants `values`, the whole of root parameter `param`,
    /// unless the list has them there.
    ///
    /// # Safety
    /// An open list with the root signature of `param` set; `values` covers
    /// the parameter.
    #[inline]
    unsafe fn constants(&mut self, list: &HostList, compute: bool, param: u32, values: &[u32]) {
        use crate::tablefill::{N, add};
        let had = self.at(compute, param);
        let mut offset = 0usize;
        let mut count = values.len();
        if had.kind == Arg::Constants as u8 && had.words.len() == values.len() {
            if let Some(first) = had.words.iter().zip(values).position(|(a, b)| a != b) {
                if crate::perf_flags::min_constants() {
                    let last = had.words[first..].iter().zip(&values[first..]).rposition(|(a, b)| a != b).map_or(first, |r| first + r);
                    had.words[first..=last].copy_from_slice(&values[first..=last]);
                    offset = first;
                    count = last - first + 1;
                } else {
                    had.words[first..].copy_from_slice(&values[first..]);
                }
            } else {
                add(N::RootConstantsSame, 1);
                return;
            }
        } else {
            had.kind = Arg::Constants as u8;
            had.words.clear();
            had.words.extend_from_slice(values);
        }
        add(N::RootConstants, 1);
        self.sends = self.sends.wrapping_add(1);
        let l = &list.list;
        // SAFETY: the caller's; `[offset..offset + count]` lies within `values`.
        unsafe {
            if compute {
                l.SetComputeRoot32BitConstants(param, count as u32, values[offset..].as_ptr().cast(), offset as u32);
            } else {
                l.SetGraphicsRoot32BitConstants(param, count as u32, values[offset..].as_ptr().cast(), offset as u32);
            }
        }
    }
}

#[cfg(test)]
mod names_the_same_tests {
    use super::{OWED, names_the_same, sized_for};
    use crate::tablefill::{CBV, CLASS_SHIFT, SRV, UAV};

    fn entry(k: u32, class: u32) -> u32 {
        k | class << CLASS_SHIFT
    }

    #[test]
    fn the_same_entries_with_a_record_each_carry() {
        let now = [entry(0, SRV), entry(1, SRV), entry(4, UAV), entry(7, CBV)];
        // (The list before keeps its entries' other bits: they are not the shape.)
        let before =
            [entry(0, SRV) | OWED, entry(1, SRV), entry(4, UAV) | 1 << 30, entry(7, CBV)];
        assert!(names_the_same(&now, &before, 4));
        assert!(names_the_same(&[], &[], 0));
    }

    #[test]
    fn another_index_class_or_length_does_not_carry() {
        let now = [entry(0, SRV), entry(1, SRV)];
        assert!(!names_the_same(&now, &[entry(0, SRV), entry(2, SRV)], 2));
        assert!(!names_the_same(&now, &[entry(0, SRV), entry(1, UAV)], 2));
        assert!(!names_the_same(&now, &[entry(0, SRV)], 2));
    }

    /// Seven entries and seven before them, with six records,
    /// was built from the list before and wrote a seventh record.
    #[test]
    fn a_list_before_short_of_records_does_not_carry() {
        let now: Vec<u32> = (0..7).map(|k| entry(k, SRV)).collect();
        assert!(!names_the_same(&now, &now, 6));
        assert!(!names_the_same(&now, &now, 8));
        assert!(names_the_same(&now, &now, 7));
    }

    /// The words and the places are read and written by an entry's index
    /// in the same build: a list before whose sizes are not a whole build's
    /// for the table does not carry either.
    #[test]
    fn words_or_places_of_another_size_do_not_carry() {
        assert!(sized_for(7, 7, 7));
        assert!(sized_for(0, 1, 1));
        assert!(!sized_for(7, 6, 6));
        assert!(!sized_for(7, 8, 8));
        assert!(!sized_for(7, 7, 6));
        assert!(!sized_for(0, 0, 0));
    }
}

use caipi_shader::emit::{DirectPlan, DirectSource, direct_plan};

/// The title bytes (address, size) a root SRV of a table's constant entry reads
/// that holds `view`, for a shader reading `end` bytes: a constant view's, or a
/// buffer view's from its first element, as a list's raw read of its slot read
/// them (`list_entry`), no more than `end`. None for a view of another kind.
fn direct_bytes(view: &View, end: u32) -> Option<(u64, u32)> {
    match *view {
        View::Constant(address, size) => Some((address, size)),
        _ => crate::descriptor::host::buffer_range(view).map(|(address, len)| (address, len.min(u64::from(end)) as u32)),
    }
}

/// Where a host list's root SRVs of table constant views read
/// ([`State::direct_constants`]), by (address, size, end): resolved once per
/// list refresh epoch (`HostList::refresh_key`, as `Seen` is); forgotten at
/// another list, the list's reset (its fresh id) or its refreshes emptied (a
/// title copy, deferred work). A copy on the card is never kept
/// ([`Constants::Copied`]).
///
/// A two-way set-associative cache of [`DIRECT_SLOTS`] answers, each tagged with
/// the generation it was found in: its memory is fixed (no growth with the views a
/// long list names, none kept past one), a lookup is one hash and two compares, and
/// forgetting them all is one increment. An answer found again since it was put is
/// hot: a new key takes a cold way of its set, and with both hot it clears them
/// (a second chance, as CLOCK gives) and is not kept, so views read once per object
/// do not push out those every draw reads. An answer pushed out is found again, as a
/// miss is.
#[derive(Default)]
struct DirectMemo {
    list: (u64, u64),
    /// Bumped at every forgetting; 0 is never an answer's.
    generation: u64,
    slots: Vec<DirectSlot>,
}

/// One answer of [`DirectMemo`]: its generation, whether it was found again since it
/// was put and its kind (`generation << 2 | hot << 1 | table`: a one-view table's
/// handle, or a root SRV's address), key and answer ([`DirectSlot::NONE`] for none).
#[derive(Clone, Copy, Default)]
struct DirectSlot {
    tag: u64,
    key: (u64, u32, u32),
    answer: u64,
}

impl DirectSlot {
    /// No answer (the buffer of zeros): no GPU address or handle is this.
    const NONE: u64 = u64::MAX;
}

/// [`DirectMemo`]'s answers: 1024 of 32 bytes, 32 KiB a draw state.
const DIRECT_SLOTS: usize = 1024;

impl DirectMemo {
    /// What `list` (its refresh key) resolved `key` to, if it did.
    fn get(&mut self, list: (u64, u64), key: (u64, u32, u32)) -> Option<Option<u64>> {
        self.lookup(list, key, false)
    }

    fn put(&mut self, key: (u64, u32, u32), gpu: Option<u64>) {
        self.store(key, false, gpu);
    }

    /// [`Self::get`] of `key`'s answer of this kind.
    fn lookup(&mut self, list: (u64, u64), key: (u64, u32, u32), table: bool) -> Option<Option<u64>> {
        if self.list != list || self.generation == 0 {
            self.list = list;
            self.forget();
        }
        let set = Self::set(key, table);
        let want = self.generation << 2 | u64::from(table);
        let ways = self.slots.get_mut(set..set + 2)?;
        let s = ways.iter_mut().find(|s| s.tag & !2 == want && s.key == key)?;
        s.tag |= 2;
        Some((s.answer != DirectSlot::NONE).then_some(s.answer))
    }

    /// [`Self::put`] of an answer of this kind: in a way of its set that is not this
    /// generation's or is cold; with both hot, neither is (and it is not kept).
    fn store(&mut self, key: (u64, u32, u32), table: bool, answer: Option<u64>) {
        if self.slots.is_empty() {
            self.slots.resize(DIRECT_SLOTS, DirectSlot::default());
        }
        if self.generation == 0 {
            self.forget();
        }
        let set = Self::set(key, table);
        let generation = self.generation;
        let ways = &mut self.slots[set..set + 2];
        let stale = |s: &DirectSlot| s.tag >> 2 != generation;
        let cold = |s: &DirectSlot| stale(s) || s.tag & 2 == 0;
        // Newest in way 0: a cold way 0 is kept by moving it into way 1 when that is
        // cold too, so of two cold answers the older goes first.
        if cold(&ways[1]) {
            ways[1] = ways[0];
        } else if !cold(&ways[0]) {
            // Both hot: neither is pushed out by a key seen once; both lose their mark.
            ways.iter_mut().for_each(|s| s.tag &= !2);
            return;
        }
        ways[0] = DirectSlot { tag: generation << 2 | u64::from(table), key, answer: answer.unwrap_or(DirectSlot::NONE) };
    }

    /// Forgets every answer.
    fn forget(&mut self) {
        self.generation += 1;
    }

    /// The first slot of `key`'s set of two: its words mixed (splitmix64's finalizer),
    /// the top bits, so keys at a stride (views 256 bytes apart) spread as random ones do.
    fn set((address, size, end): (u64, u32, u32), table: bool) -> usize {
        let mut h = address.wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ (u64::from(size) << 32 | u64::from(end)).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
            ^ u64::from(table);
        h ^= h >> 30;
        h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= h >> 27;
        h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
        h ^= h >> 31;
        ((h >> (64 - (DIRECT_SLOTS / 2).trailing_zeros())) as usize) * 2
    }
}

const _: () = assert!(DIRECT_SLOTS.is_power_of_two() && std::mem::size_of::<DirectSlot>() == 32);

/// A root SRV of a table's constant view reads in place what the view's raw
/// view in a list read (`raw_at`): its size rounded up to 256 bytes, within
/// the buffer; past those, zeros.
#[test]
fn direct_constants_read_in_place_what_a_list_read() {
    use DirectPlan::{InPlace, Padded};
    use DirectSource::*;
    // 16 bytes of view, a shader reading 256: within the list's 256-byte rounding.
    for source in [Card, Copied, Cpu] {
        assert_eq!(direct_plan(source, 1 << 20, 16, 256), InPlace, "{source:?}");
    }
    // Reading 512: past 256 the list read zeros, so the view is copied with zeros after
    // its 16 bytes; on the card for bytes on the card.
    assert_eq!(direct_plan(Copied, 1 << 20, 16, 512), Padded { copy: 16, on_card: true });
    assert_eq!(direct_plan(Card, 1 << 20, 16, 512), Padded { copy: 16, on_card: true });
    assert_eq!(direct_plan(Cpu, 1 << 20, 16, 512), Padded { copy: 16, on_card: false });
    // The heap view reads on to the buffer's end; past it, a copy.
    assert_eq!(direct_plan(Heap, 4096, 16, 4096), InPlace);
    assert_eq!(direct_plan(Heap, 100, 16, 512), Padded { copy: 16, on_card: true });
}

/// [`direct_plan`] against what a list read, byte by byte: for every view size and
/// every end a shader reads (1..=64 KiB each), each source and the buffer room around
/// them, every byte read holds what the list's raw view read there (the view's bytes,
/// fresh; past its 256-byte rounding zeros; never past the buffer), and the view is
/// copied only where reading in place would not. Planted bugs show the check fails.
#[cfg(test)]
mod direct_plan_tests {
    use super::{DirectPlan, DirectSource, direct_plan};
    use DirectSource::{Card, Copied, Cpu, Heap};

    /// What byte `x` of a root SRV's read holds.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Val {
        /// The view's own byte, as fresh as the list's.
        Src,
        /// The buffer's byte past the view's size.
        Buf,
        Zero,
        /// The view's byte from title memory where the card holds it (or the reverse).
        Stale,
        /// Past the buffer: a root SRV has no bounds there.
        Oob,
    }

    type Planner = fn(DirectSource, u64, u32, u32) -> DirectPlan;

    const SOURCES: [DirectSource; 4] = [Heap, Card, Copied, Cpu];

    fn read(source: DirectSource, room: u64, size: u64, plan: DirectPlan, x: u64) -> Val {
        match plan {
            DirectPlan::InPlace if x >= room => Val::Oob,
            DirectPlan::InPlace if x < size => Val::Src,
            DirectPlan::InPlace => Val::Buf,
            DirectPlan::Padded { copy, on_card } if x < copy => {
                if on_card != (source == Cpu) {
                    if x < size { Val::Src } else { Val::Buf }
                } else {
                    Val::Stale
                }
            }
            DirectPlan::Padded { .. } => Val::Zero,
        }
    }

    /// What the list's raw view (or the heap view) read at `x`: the view's bytes, then
    /// what lies after them up to the view's reach (or zeros, which a copy writes), then zeros.
    fn allowed(source: DirectSource, room: u64, size: u64, x: u64, v: Val) -> bool {
        let reach = if source == Heap { room } else { size.next_multiple_of(256) };
        if x < size {
            v == Val::Src
        } else if x < reach {
            matches!(v, Val::Buf | Val::Zero)
        } else {
            v == Val::Zero
        }
    }

    /// The rooms (buffer bytes from the view's first) worth trying for `size` and `end`:
    /// each side of every place the reads can change at. A view in a list's buffer has
    /// at least its 256-byte rounding there (`table_constants`, `card_constants_at`).
    fn rooms(source: DirectSource, size: u64, end: u64) -> impl Iterator<Item = u64> {
        let least = if source == Heap { size } else { size.next_multiple_of(256) };
        [least, least + 1, least + 256, end - 1, end, end + 1, 1 << 20].into_iter().filter(move |&r| r >= least)
    }

    /// Whether `planner` is right at (`source`, `room`, `size`, `end`), with no text for a
    /// counterexample ([`check`] says it): billions of them for a planted bug.
    fn holds(planner: Planner, source: DirectSource, room: u64, size: u32, end: u32) -> bool {
        check_with(planner, source, room, size, end, false).is_none()
    }

    /// A counterexample to `planner` at (`source`, `room`, `size`, `end`), if any.
    fn check(planner: Planner, source: DirectSource, room: u64, size: u32, end: u32) -> Option<String> {
        check_with(planner, source, room, size, end, true)
    }

    /// [`check`], saying why only with `say` (else an empty text). The reads hold one
    /// kind of value between the places checked, so those are all of them.
    fn check_with(planner: Planner, source: DirectSource, room: u64, size: u32, end: u32, say: bool) -> Option<String> {
        let plan = planner(source, room, size, end);
        let (s, e) = (u64::from(size), u64::from(end));
        let copy = match plan {
            DirectPlan::Padded { copy, .. } => {
                if e - copy.min(e) > 1 << 16 {
                    return Some(if say { format!("{plan:?}: {} bytes of zeros, past the zero buffer", e - copy) } else { String::new() });
                }
                copy
            }
            DirectPlan::InPlace => 0,
        };
        let rs = s.next_multiple_of(256);
        let places = [0, s - 1, s, rs - 1, rs, room.saturating_sub(1), room, copy.saturating_sub(1), copy, e - 1];
        let wrong = |p: DirectPlan| places.iter().copied().filter(|&x| x < e).find(|&x| !allowed(source, room, s, x, read(source, room, s, p, x)));
        if let Some(x) = wrong(plan) {
            if !say {
                return Some(String::new());
            }
            return Some(format!(
                "{source:?} room {room} size {size} end {end}: {plan:?} reads {:?} at byte {x}",
                read(source, room, s, plan, x)
            ));
        }
        if plan != DirectPlan::InPlace && wrong(DirectPlan::InPlace).is_none() {
            if !say {
                return Some(String::new());
            }
            return Some(format!("{source:?} room {room} size {size} end {end}: {plan:?} where in place reads what a list read"));
        }
        None
    }

    /// Checks `planner` for every size in `sizes` against every end in `ends` (all
    /// sources, the rooms of [`rooms`]) on every core: the cases checked, the
    /// counterexamples and the first one.
    fn sweep(planner: Planner, sizes: &[u32], ends: &[u32]) -> (u64, u64, Option<String>) {
        let threads = std::thread::available_parallelism().map_or(8, |n| n.get());
        let chunk = sizes.len().div_ceil(threads).max(1);
        std::thread::scope(|scope| {
            let runs: Vec<_> = sizes
                .chunks(chunk)
                .map(|part| {
                    scope.spawn(move || {
                        let (mut cases, mut wrong, mut first) = (0u64, 0u64, None);
                        for &size in part {
                            for &end in ends {
                                for source in SOURCES {
                                    for room in rooms(source, u64::from(size), u64::from(end)) {
                                        cases += 1;
                                        if !holds(planner, source, room, size, end) {
                                            wrong += 1;
                                            if first.is_none() {
                                                first = check(planner, source, room, size, end);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        (cases, wrong, first)
                    })
                })
                .collect();
            runs.into_iter().map(|r| r.join().expect("sweep thread")).fold((0, 0, None), |(c, w, f), (c2, w2, f2)| (c + c2, w + w2, f.or(f2)))
        })
    }

    /// The bugs a check must catch, each a planner one change away from [`direct_plan`].
    fn planted() -> [(&'static str, Planner); 6] {
        fn reach(source: DirectSource, room: u64, size: u64) -> u64 {
            if source == Heap { room } else { room.min(size.next_multiple_of(256)) }
        }
        fn padded(source: DirectSource, size: u32, end: u32) -> DirectPlan {
            DirectPlan::Padded { copy: u64::from(size.min(end)), on_card: source != Cpu }
        }
        [
            // Bytes on the card read on to the buffer's end, and read past it,
            // filled from title memory.
            ("card read to the end", |source, room, size, end| {
                let reach = if source == Cpu { room.min(u64::from(size).next_multiple_of(256)) } else { room };
                if u64::from(end) <= reach {
                    DirectPlan::InPlace
                } else {
                    DirectPlan::Padded { copy: u64::from(size.min(end)), on_card: false }
                }
            }),
            ("strict <", |source, room, size, end| {
                if u64::from(end) < reach(source, room, u64::from(size)) { DirectPlan::InPlace } else { padded(source, size, end) }
            }),
            ("no 256 rounding", |source, room, size, end| {
                let reach = if source == Heap { room } else { room.min(u64::from(size)) };
                if u64::from(end) <= reach { DirectPlan::InPlace } else { padded(source, size, end) }
            }),
            ("copies to the end", |source, room, size, end| {
                if u64::from(end) <= reach(source, room, u64::from(size)) {
                    DirectPlan::InPlace
                } else {
                    DirectPlan::Padded { copy: u64::from(end), on_card: source != Cpu }
                }
            }),
            ("heap past its buffer", |source, room, size, end| {
                if source == Heap || u64::from(end) <= reach(source, room, u64::from(size)) {
                    DirectPlan::InPlace
                } else {
                    padded(source, size, end)
                }
            }),
            ("cpu bytes copied on the card", |source, room, size, end| match direct_plan(source, room, size, end) {
                DirectPlan::Padded { copy, .. } => DirectPlan::Padded { copy, on_card: true },
                p => p,
            }),
        ]
    }

    /// Sizes and ends around every place the reads change at: 1..=1024, each side of
    /// every 256 bytes, and the top of the 64 KiB a shader reads.
    fn edges() -> Vec<u32> {
        let mut v: Vec<u32> = (1..=1024).collect();
        v.extend((1..=256).flat_map(|k| [256 * k - 1, 256 * k, 256 * k + 1]));
        v.retain(|&x| (1..=1 << 16).contains(&x));
        v.sort_unstable();
        v.dedup();
        v
    }

    #[test]
    fn direct_plan_reads_what_a_list_read_at_the_edges() {
        let edges = edges();
        let (cases, wrong, first) = sweep(direct_plan, &edges, &edges);
        assert_eq!(wrong, 0, "{wrong} of {cases}: {first:?}");
        for (name, planner) in planted() {
            let (_, wrong, _) = sweep(planner, &edges, &edges);
            assert!(wrong > 0, "planted bug not caught: {name}");
        }
    }

    /// Every size and every end, 1..=64 KiB each (2^32 pairs, all sources and rooms):
    /// `cargo test --release -p caipi-gpu direct_plan_reads_what_a_list_read_everywhere -- --ignored --nocapture`.
    #[test]
    #[ignore = "exhaustive: minutes in release"]
    fn direct_plan_reads_what_a_list_read_everywhere() {
        let all: Vec<u32> = (1..=1 << 16).collect();
        let t = std::time::Instant::now();
        let (cases, wrong, first) = sweep(direct_plan, &all, &all);
        println!("direct_plan: {cases} cases, {wrong} wrong, {:.0?}", t.elapsed());
        assert_eq!(wrong, 0, "{first:?}");
        for (name, planner) in planted() {
            let (cases, wrong, first) = sweep(planner, &all, &all);
            println!("planted {name:>28}: {wrong} of {cases} wrong, first {first:?}");
            assert!(wrong > 0, "planted bug not caught: {name}");
        }
    }
}

/// A root SRV of a table's constant entry reads a constant view's bytes, or a
/// buffer view's from its first element as a list's raw read of its slot did,
/// no more than the shader reads; nothing for a view of another kind.
#[test]
fn direct_constants_read_a_buffer_view_at_a_constant_entry_raw() {
    assert_eq!(direct_bytes(&View::Constant(0x2000, 512), 48), Some((0x2000, 512)));
    // A raw view of title memory at 0x10000, from element 4 (16 bytes in), 64 elements.
    let mut desc = [0u32; 16];
    desc[1] = D3D12_SRV_DIMENSION_BUFFER.0 as u32;
    (desc[4], desc[6], desc[8]) = (4, 64, D3D12_BUFFER_SRV_FLAG_RAW.0 as u32);
    desc[10] = 0x10000;
    let mut resource = [0u32; 14];
    resource[0] = 1;
    let view = View::Placed(false, resource, desc);
    assert_eq!(direct_bytes(&view, 48), Some((0x10010, 48)));
    assert_eq!(direct_bytes(&view, 1024), Some((0x10010, 256)));
    assert_eq!(direct_bytes(&View::Sampler([0; 13]), 48), None);
}

/// A root SRV of a table's constant view is resolved once per host list
/// refresh epoch (`HostList::refresh_key`), and again for another list, after
/// the list's reset (a fresh id), or once its refreshes were emptied (a title
/// copy, deferred work: bytes it read may have moved).
#[test]
fn direct_constants_resolve_once_per_host_list() {
    let mut memo = DirectMemo::default();
    let key = (0x2000, 512, 48);
    assert_eq!(memo.get((7, 0), key), None);
    memo.put(key, Some(0xA000));
    assert_eq!(memo.get((7, 0), key), Some(Some(0xA000)));
    assert_eq!(memo.get((7, 0), (0x2000, 512, 64)), None);
    memo.put((0x3000, 16, 16), None);
    assert_eq!(memo.get((7, 0), (0x3000, 16, 16)), Some(None));
    assert_eq!(memo.get((8, 0), key), None);
    assert_eq!(memo.get((7, 0), key), None);
    // The same list at a new refresh epoch resolves again.
    memo.put(key, Some(0xA000));
    assert_eq!(memo.get((7, 1), key), None);
    memo.put(key, Some(0xB000));
    assert_eq!(memo.get((7, 1), key), Some(Some(0xB000)));
    // Forgotten at a draw state's clear.
    memo.forget();
    assert_eq!(memo.get((7, 1), key), None);
}

/// [`DirectMemo`] keeps its memory however many views a list names (a long list of a
/// million distinct views here); an answer it gives is always the one put for its key
/// in this generation, never another key's (a later key may push it out); and its sets
/// spread keys at a stride as random ones (two-way, oldest out: about 1 - 2/e² of the last N kept).
#[test]
fn direct_memo_memory_is_fixed_and_answers_only_its_own_keys() {
    let view = |k: u64| (0x1_0000 + 256 * k, 16 + (k % 7) as u32 * 16, 48);
    let list = (9, 0);
    let mut memo = DirectMemo::default();
    for k in 0..1_000_000u64 {
        assert_eq!(memo.get(list, view(k)), None, "{k}: a key never put");
        memo.put(view(k), Some(k));
        if let Some(answer) = memo.get(list, view(k)) {
            assert_eq!(answer, Some(k), "{k}: another key's answer");
        }
        assert_eq!((memo.slots.len(), memo.slots.capacity()), (DIRECT_SLOTS, DIRECT_SLOTS));
    }
    // Put only (none found again, so none hot): the last N keys in N slots.
    let mut memo = DirectMemo::default();
    let _ = memo.get(list, view(0));
    for k in 0..1_000_000u64 {
        memo.put(view(k), Some(k));
    }
    let n = DIRECT_SLOTS as u64;
    let kept = (1_000_000 - n..1_000_000).filter(|&k| memo.get(list, view(k)) == Some(Some(k))).count();
    assert!(kept * 100 >= DIRECT_SLOTS * 70, "{kept} of {DIRECT_SLOTS} kept: the sets do not spread strided keys");
    assert_eq!(std::mem::size_of::<DirectSlot>() * DIRECT_SLOTS, 32 << 10);
}

/// Lookup cost, hits and memory of [`DirectMemo`] against the `FastMap` it replaced, in
/// two patterns: every view of a long list in turn 16 times (the worst for a cache of
/// fixed size); and draws of a scene, each reading 4 views every draw shares (64 of
/// them) and 12 of its object's own, which the next draw (its other stage) reads again:
/// `cargo test --release -p caipi-gpu direct_memo_against_a_map -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn direct_memo_against_a_map() {
    fn run(name: &str, keys: &[(u64, u32, u32)], shared: impl Fn(usize) -> bool) {
        let t = std::time::Instant::now();
        let mut memo = DirectMemo::default();
        let (mut hits, mut shared_hits, mut shared_n) = (0u64, 0u64, 0u64);
        for (i, &key) in keys.iter().enumerate() {
            let hit = memo.get((1, 0), key).is_some();
            if !hit {
                memo.put(key, Some(key.0));
            }
            hits += u64::from(hit);
            if shared(i) {
                shared_n += 1;
                shared_hits += u64::from(hit);
            }
        }
        let direct = t.elapsed();
        let t = std::time::Instant::now();
        let mut map: crate::host::FastMap<(u64, u32, u32), Option<u64>> = Default::default();
        let mut map_hits = 0u64;
        for &key in keys {
            match map.get(&key) {
                Some(_) => map_hits += 1,
                None => {
                    map.insert(key, Some(key.0));
                }
            }
        }
        let mapped = t.elapsed();
        let n = keys.len() as f64;
        println!(
            "{name:<34} cache {:>4.1} ns, {:>5.1}% hits ({:>5.1}% of shared), {} KiB | map {:>4.1} ns, {:>5.1}% hits, {:>6} KiB kept",
            direct.as_nanos() as f64 / n,
            100.0 * hits as f64 / n,
            if shared_n > 0 { 100.0 * shared_hits as f64 / shared_n as f64 } else { 0.0 },
            memo.slots.capacity() * std::mem::size_of::<DirectSlot>() >> 10,
            mapped.as_nanos() as f64 / n,
            100.0 * map_hits as f64 / n,
            map.capacity() * (std::mem::size_of::<((u64, u32, u32), Option<u64>)>() + 1) >> 10,
        );
    }
    let view = |k: u64| (0x1_0000 + 256 * k, 64, 48);
    for views in [256u64, 4096, 65_536, 1 << 20] {
        let keys: Vec<_> = (0..16).flat_map(|_| (0..views).map(view)).collect();
        run(&format!("{views} views in turn x16"), &keys, |_| false);
    }
    for draws in [1_000u64, 10_000, 100_000] {
        let mut keys = Vec::new();
        for d in 0..draws {
            for j in 0..4 {
                keys.push(view((d * 7 + j * 13) % 64));
            }
            // The object's own 12, read by this draw and the next.
            let object = d / 2;
            for j in 0..12 {
                keys.push(view(1_000 + object * 12 + j));
            }
        }
        run(&format!("{draws} draws, 4 shared + 12 own"), &keys, |i| i % 16 < 4);
    }
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// The scratch (or vertex-range) size `rects * factor * stride`, refusing
/// overflow instead of wrapping: a wrapped size would hand the GPU a tiny
/// buffer for a huge draw.
fn rects_scratch_len(rects: u64, factor: u64, stride: u64) -> Option<u64> {
    rects.checked_mul(factor)?.checked_mul(stride)
}

/// Whether a list can be built from the list before it ([`State::stand`]):
/// the layout, read now, names the same entries in the same order (each
/// its index and class), and the list before holds a record for each. The
/// last is the list's own invariant, and a list that breaks it is built
/// whole: a build from it would read and write records it does not have.
fn names_the_same(entries: &[u32], before: &[u32], records: usize) -> bool {
    const SHAPE: u32 = crate::tablefill::INDEX | 3 << crate::tablefill::CLASS_SHIFT;
    entries.len() == before.len()
        && records == entries.len()
        && entries.iter().zip(before).all(|(e, old)| (e ^ old) & SHAPE == 0)
}

/// Whether the words of the list before, and the places of their entries,
/// are sized as a whole build sizes them for a table of `count` slots (a
/// word and a place for each slot, one of each for an empty table). A build
/// from the list before reads and writes both by an entry's index, so a
/// list whose sizes are others is built whole, as one short of records is.
fn sized_for(count: u32, words: usize, at: usize) -> bool {
    words == count.max(1) as usize && at == words
}

/// Whether the vertex range `[first, first + count)` fits a buffer of `size`
/// bytes at `stride` bytes per vertex. The sum is taken in u64: added in u32,
/// `first + count` wraps, and a wrapped range would hand the GPU a tiny
/// vertex span for a huge draw.
fn vertices_fit(first: u32, count: u32, stride: u64, size: u64) -> bool {
    let last = u64::from(first) + u64::from(count);
    match last.checked_mul(stride) {
        Some(len) => len <= size,
        None => false,
    }
}

fn set(roots: &mut Vec<Root>, slot: u32, root: Root) {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    roots[slot] = root;
}

impl State {
    pub(crate) fn reset(&mut self, pipeline: This) {
        self.clear();
        self.pipeline = pipeline as usize;
    }

    /// What dropping it and taking `State::default()` did, keeping the
    /// containers' capacity (`crate::host::Reuse`): the dynamic slots given
    /// back first, as [`Drop`] does, then each field in the order of its
    /// declaration, the order they were dropped in (what the slots showed,
    /// `held`, the state's place in the order of lists and the root slots'
    /// copies, goes after the slots).
    pub(crate) fn clear(&mut self) {
        use crate::host::Reuse;
        let State {
            hud_radar_group,
            pipeline,
            heaps,
            graphics,
            compute,
            vertex,
            index,
            targets,
            depth,
            targets_key,
            depth_state,
            targets_noted,
            topology,
            topology_set,
            target_handles,
            depth_handle,
            targets_set,
            target_views,
            depth_view,
            viewports,
            scissors,
            blend,
            stencil,
            depth_bounds,
            shading_rate,
            host_shading_rate,
            host_coarse,
            quad_mask,
            quad_classed,
            quad_bits,
            #[cfg(feature = "diagnostics")]
            quad_unused,
            #[cfg(feature = "diagnostics")]
            views,
            host_pipeline,
            host_roots,
            sent: _,
            host_heaps,
            heap_tables,
            dynamic,
            held,
            live,
            early,
            fed_held,
            seen,
            root_uav_slots,
            table_slots,
            persistent,
            built_pool,
            lent,
            raw_chains,
            singles,
            list_views,
            byte_views,
            by_words,
            constant_views,
            last_list_view,
            last_staged_heap,
            tables_gone,
            upload_blocks,
            part,
            scratch,
            memo,
            direct,
            input_vertex,
            input_index,
            input_copies,
        } = self;
        for &(heap, first, n) in dynamic.iter() {
            crate::descriptor::release_dynamic(heap, first, n);
        }
        *hud_radar_group = 0;
        *pipeline = 0;
        *heaps = [0; 2];
        graphics.reuse();
        compute.reuse();
        *vertex = [VertexView::default(); 32];
        *index = IndexView::default();
        targets.reuse();
        *depth = 0;
        *targets_key = 0;
        *depth_state = 0;
        *targets_noted = None;
        *topology = 0;
        *topology_set = false;
        target_handles.reuse();
        *depth_handle = 0;
        *targets_set = false;
        target_views.reuse();
        *depth_view = None;
        viewports.reuse();
        scissors.reuse();
        *blend = None;
        *stencil = None;
        *depth_bounds = None;
        *shading_rate = 0;
        *host_shading_rate = unknown_shading_rate();
        *host_coarse = false;
        *quad_mask = None;
        *quad_classed = None;
        *quad_bits = 0;
        #[cfg(feature = "diagnostics")]
        {
            *quad_unused = false;
        }
        #[cfg(feature = "diagnostics")]
        views.reuse();
        *host_pipeline = 0;
        *host_roots = [0; 2];
        *host_heaps = [0; 2];
        *heap_tables = [(0, [0; 2], 0); 2];
        dynamic.reuse();
        held.reuse();
        live.end();
        early.end();
        *fed_held = 0;
        seen.clear();
        root_uav_slots.reuse();
        // (Kept with bounded vectors' room: a list reset forgets them.)
        table_slots.iter_mut().flatten().for_each(SlotTable::forget);
        for (_, mut b) in persistent.drain() {
            b.reuse();
            if built_pool.len() < BUILT_POOL_MOST {
                built_pool.push(b);
            }
        }
        persistent.reuse();
        if let Some(b) = lent.as_mut() {
            b.reuse();
        }
        *raw_chains = Default::default();
        singles.0 = 0;
        singles.1.reuse();
        list_views.reuse();
        byte_views.reuse();
        by_words.slots.reuse();
        constant_views.slots.reuse();
        *last_list_view = (0, 0, 0);
        *last_staged_heap = (0, false);
        *tables_gone = false;
        upload_blocks.reuse();
        *part = 0;
        scratch.clear();
        memo.clear();
        direct.forget();
        *input_vertex = None;
        *input_index = None;
        input_copies.reuse();
    }

    /// The list handed `[at, at + len)` out to the title (`list.rs`,
    /// `allocate_upload`).
    pub(crate) fn upload_block(&mut self, at: u64, len: u64) {
        if len > 0 {
            self.upload_blocks.push(UploadBlock { start: at, len, copy: None });
        }
    }

    /// Whether `address` lies in a block the list handed out.
    fn in_upload_block(&self, address: u64) -> bool {
        self.upload_blocks.iter().any(|b| b.start <= address && address - b.start < b.len)
    }

    /// For a root view at `address` inside a block the list handed out:
    /// the buffer of `list`'s upload memory that holds the block's bytes,
    /// the offset of `address` there, its host GPU address and the bytes
    /// of the block from there on. The bytes are filled when the list is
    /// submitted, once per block and host list.
    fn upload_view(&mut self, list: &HostList, address: u64) -> Option<(ID3D12Resource, u64, u64, u64)> {
        let block = self.upload_blocks.iter_mut().find(|b| b.start <= address && address - b.start < b.len)?;
        if block.copy.is_none() {
            let (buffer, offset, gpu, to) = list.scratch_view(block.len)?;
            list.defer_fill(to, block.start as *const u8, block.len as usize, crate::host::StepFrom::FillUpload);
            block.copy = Some((buffer.to_owned(), offset, gpu));
        }
        let (buffer, offset, gpu) = block.copy.as_ref()?;
        let into = address - block.start;
        #[cfg(feature = "diagnostics")]
        {
            UPLOAD_VIEWS[0].fetch_add(1, Ordering::Relaxed);
            UPLOAD_VIEWS[1].fetch_add(block.len - into, Ordering::Relaxed);
        }
        Some((buffer.clone(), offset + into, gpu + into, block.len - into))
    }

    /// The title's topology; console-only ones become host lists (see
    /// [`crate::primitive`]).
    pub(crate) fn set_topology(&mut self, list: &HostList, topology: u32) {
        if self.cache_topology(topology) || !same_state_skipped() {
            emit_topology(list, topology);
        }
    }

    /// Kept for [`State::set_again`]; false if the host list holds it
    /// already.
    fn cache_topology(&mut self, topology: u32) -> bool {
        if self.topology_set && self.topology == topology {
            return false;
        }
        self.topology = topology;
        self.topology_set = true;
        true
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        self.pipeline = pipeline as usize;
        // A pipeline set puts its own sample mask back on the four pixels of
        // the quad.
        #[cfg(feature = "diagnostics")]
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::ResetUnused, 1);
        }
        self.quad_mask = None;
        self.quad_classed = None;
    }

    /// The title's quad sample mask (slot 142, vt+0x470): sixteen bits of
    /// sample enables for each pixel of a 2 x 2 quad, from the low bits up the
    /// pixels at (x even, y even), (x odd, y even), (x even, y odd) and (x odd,
    /// y odd) of the window. In place of the pipeline's sample mask until the
    /// next pipeline set. (The order of the four is inferred from the
    /// hardware's layout of these masks, not read in code.)
    pub(crate) fn set_quad_mask(&mut self, mask: u64) {
        self.quad_mask = Some(mask);
        self.quad_classed = None;
        crate::dither::quad_seen(mask);
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Set, 1);
            if mask != u64::MAX {
                quad_count(QuadN::SetOther, 1);
                self.quad_unused = true;
            }
            quad_value_seen(mask);
        }
    }

    /// The title's shading rate, packed (`crate::vrs::title_rate`; slot 124,
    /// vt+0x3f0 on newer lists): for its draws from here on, given to the
    /// host list by the next one ([`State::draw_shading_rate`]).
    pub(crate) fn set_shading_rate(&mut self, word: u32) {
        self.shading_rate = word;
    }

    /// At a title's draw, its pipeline bound: the host list shades at the
    /// title's rate (plus `CAIPI_VRS_FORCE` / `CAIPI_VRS_TIER2`), given if it
    /// holds another.
    fn draw_shading_rate(&mut self, list: &HostList, p: &HostPipeline) {
        if !crate::vrs::on() {
            return;
        }
        let (want_word, want_t2) = crate::vrs::classify_draw(p.vrs_flags, self.targets.len(), self.shading_rate);
        let t2_dims = if want_t2 != 0 {
            crate::vrs::tile_dims_for(self.viewports.first()).map(|(tw, th)| (tw, th, want_t2))
        } else {
            None
        };
        let packed_key: u64 = u64::from(want_word)
            | match t2_dims {
                Some((tw, th, kind)) => {
                    (u64::from(kind) << 32) | (u64::from(tw & 0xFFF) << 36) | (u64::from(th & 0xFFF) << 48)
                }
                None => 0,
            };
        if self.host_shading_rate != packed_key {
            let t2_on = crate::vrs::apply_draw(list, want_word, t2_dims);
            self.host_shading_rate = if t2_on { packed_key } else { u64::from(want_word) };
            self.host_coarse = want_word != 0 || t2_on;
        }
    }

    /// Before work of ours recorded into the title's list (the upscalers,
    /// the passes around them): the host list shades at 1x1 again if a
    /// title's draw left it coarser. Only a list that drew can be.
    pub(crate) fn own_pass(&mut self, list: &HostList) {
        if self.host_coarse {
            crate::vrs::reset(list);
            self.host_shading_rate = 0;
            self.host_coarse = false;
        }
    }

    /// What the quad sample mask does to a draw with `p`.
    fn quad_class(&mut self, p: &HostPipeline) -> Quad {
        let Some(mask) = self.quad_mask else {
            return Quad::Whole;
        };
        // The mask and the pipeline's samples and sample mask say it all: kept
        // until the title sets either.
        let key = std::ptr::from_ref(p) as usize;
        if let Some((k, class)) = self.quad_classed
            && k == key
        {
            return class;
        }
        let class = Self::quad_class_of(mask, p);
        self.quad_classed = Some((key, class));
        class
    }

    fn quad_class_of(mask: u64, p: &HostPipeline) -> Quad {
        // Only the target's samples count: bit 0 alone for one sample.
        let all = if p.samples >= 16 { 0xffff } else { (1u32 << p.samples) - 1 };
        let fields = [0, 1, 2, 3].map(|i| (mask >> (16 * i)) as u32 & all);
        if fields.iter().all(|&f| f == p.sample_mask & all) {
            return Quad::Whole;
        }
        let pixels = fields.iter().enumerate().fold(0, |b, (i, &f)| b | u32::from(f != 0) << i);
        let partial = fields.iter().any(|&f| f != 0 && f != all);
        // TEST (`crate::dither::quad_mode`): the title's quad dither drawn whole, cut at half, or fixed.
        match crate::dither::quad_mode() {
            1 if pixels != 0 => return Quad::Whole,
            2 => return if pixels.count_ones() >= 2 { Quad::Whole } else { Quad::Pixels(0, false) },
            3 => {
                let fixed = [0, 0b0001, 0b1001, 0b0111, 0b1111][pixels.count_ones() as usize];
                return if fixed == 0b1111 { Quad::Whole } else { Quad::Pixels(fixed, partial) };
            }
            _ => {}
        }
        Quad::Pixels(pixels, partial)
    }

    /// A draw with the bound pipeline whose quad sample mask enables no pixel
    /// and whose first stage stores nothing: it is not recorded (no pixel of
    /// it exists, and its vertices leave nothing behind). Nor is a draw of
    /// a pass left out of this frame (`crate::halfrate`).
    fn masked_out(&mut self) -> bool {
        if crate::halfrate::on()
            && crate::halfrate::draw(
                &self.target_views,
                self.depth_view.as_ref().filter(|_| self.depth_state != DEPTH_READ),
                &self.viewports,
            )
        {
            return true;
        }
        if self.quad_mask.is_none() {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let out = matches!(self.quad_class(p), Quad::Pixels(0, _))
            && !p.stages.first().is_some_and(|s| s.translated().stores || s.translated().stores_images);
        #[cfg(feature = "diagnostics")]
        if out {
            quad_count(QuadN::Skipped, 1);
            self.quad_used();
        }
        out
    }

    /// The host pipeline a draw with `p`, the bound pipeline's, runs with:
    /// its quad mask variant (`crate::pipeline::quad_pipeline`) when the quad
    /// sample mask leaves out pixels of the quad, with their bits for its
    /// pixel stage; `p` itself otherwise, and while the variant is being made
    /// or when it cannot be (drawn whole, as without the mask).
    fn quad_pipeline<'p>(&mut self, p: &'p HostPipeline) -> &'p HostPipeline {
        #[cfg(feature = "diagnostics")]
        if self.quad_mask.is_some() {
            self.quad_used();
        }
        let Quad::Pixels(pixels, _partial) = self.quad_class(p) else {
            return p;
        };
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Pixels0 as usize + pixels.count_ones() as usize, 1);
            if _partial {
                quad_count(QuadN::Partial, 1);
            }
        }
        match crate::pipeline::quad_pipeline(self.pipeline as This) {
            // (the same geometry stage, or none, as the draw was checked for)
            Some(v) if v.rects == p.rects && v.mesh == p.mesh => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Variant, 1);
                self.quad_bits = pixels;
                v
            }
            _ => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Whole, 1);
                p
            }
        }
    }

    /// Diagnostics: a draw used the quad sample mask set last.
    #[cfg(feature = "diagnostics")]
    fn quad_used(&mut self) {
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::UsedSets, 1);
        }
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        self.heaps = [0; 2];
        self.heap_tables = Default::default();
        for &h in heaps {
            if !h.is_null() {
                let samplers = crate::descriptor::heap(h).samplers();
                self.heaps[usize::from(samplers)] = h as usize;
            }
        }
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    /// The title binds the view table at `handle` at root parameter `slot`:
    /// the slot takes what describes it (`crate::tablefill`). A table the
    /// thread has just filled is a new table with that fill's layout,
    /// whatever the slot had. With no fill before it, the address the slot
    /// had last is the table it had (the title binds a table again with no
    /// fill only within the list it filled it in) and nothing changes;
    /// another address is a persistent table's or nothing described it,
    /// and a slot nothing described asks again at its next bind (the
    /// persistent tables are read once the title has made them).
    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        self.set_table_noted(compute, slot, handle, crate::tablefill::noted(handle), &[]);
    }

    /// [`Self::set_table`] with the fill noted taken already
    /// (`crate::tablefill::noted`, on the thread that filled it: a list
    /// written down is translated on another, `crate::list::thin`), and the
    /// table's list if that thread told it ([`crate::told`]; else empty).
    pub(crate) fn set_table_noted(&mut self, compute: bool, slot: u32, handle: u64, noted: Option<u64>, told: &[u64]) {
        let live = self.live.serial();
        let slots = &mut self.table_slots[usize::from(compute)];
        let s = slot as usize;
        if slots.len() <= s {
            slots.resize_with(s + 1, SlotTable::default);
        }
        let at = &mut slots[s];
        at.used = true;
        if let Some(layout) = noted {
            // (Whether the list of the fill before stands: a build from it.)
            at.built.prior = at.built.made;
            (at.table, at.described, at.built.made) = (handle, Described::Transient(layout), false);
            at.built.told.clear();
            at.built.told.extend_from_slice(told);
            at.built.told_live = live;
            // (`CAIPI_CPU_PACK`) What the draw behind this reads first of each
            // entry, asked for now: by then it is here.
            if more_by_slot() {
                for &t in told.get(1..).unwrap_or_default() {
                    match crate::told::form(t) {
                        crate::told::Form::Staged => {
                            crate::descriptor::stage::numbered(crate::told::word(t)).into_iter().for_each(crate::descriptor::stage::ask_met);
                        }
                        crate::told::Form::Late => prefetch(handle + u64::from(crate::told::slot(t)) * 32),
                        _ => {}
                    }
                }
            }
        } else if at.table != handle || at.described == Described::None {
            (at.table, at.described, at.built.made) = (handle, crate::tablefill::unfilled(handle), false);
            at.built.told.clear();
        }
        set(self.roots(compute), slot, Root::Table(handle));
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64, size: u64) {
        set(self.roots(compute), slot, Root::View(address, size));
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        let roots = self.roots(compute);
        let s = slot as usize;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            set(roots, slot, Root::Constants(Vec::new()));
        }
        if let Root::Constants(c) = &mut roots[s] {
            let end = offset as usize + values.len();
            if c.len() < end {
                c.resize(end, 0);
            }
            c[offset as usize..end].copy_from_slice(values);
        }
    }

    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        if crate::perf_flags::vb_ib_dedup() && self.input_vertex.is_some() {
            let start = start as usize;
            let same = views.iter().enumerate().all(|(i, v)| {
                self.vertex.get(start + i).is_some_and(|cur| {
                    cur.address == v.address && cur.size == v.size && cur.stride == v.stride
                })
            });
            if same {
                return;
            }
        }
        self.input_vertex = None;
        for (i, v) in views.iter().enumerate() {
            if let Some(slot) = self.vertex.get_mut(start as usize + i) {
                *slot = *v;
            }
        }
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        let mut changed = false;
        let zero = VertexView::default();
        for slot in self.vertex.iter_mut().skip(start as usize).take(count as usize) {
            if slot.address != zero.address || slot.size != zero.size || slot.stride != zero.stride {
                *slot = zero;
                changed = true;
            }
        }
        if changed {
            self.input_vertex = None;
        }
    }

    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        let next = view.copied().unwrap_or_default();
        if crate::perf_flags::vb_ib_dedup()
            && self.input_index.is_some()
            && self.index.address == next.address
            && self.index.size == next.size
            && self.index.format == next.format
        {
            return;
        }
        self.input_index = None;
        self.index = next;
    }

    /// Render targets and depth, set on the host list at once.
    pub(crate) fn set_targets(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        if crate::host::host().is_none() {
            return;
        }
        if crate::perf_flags::rtv_dedup()
            && self.targets_set
            && !list.has_pass_state_left()
            && self.depth_handle == depth
            && self.target_handles.as_slice() == handles
        {
            let mut same = crate::descriptor::dsv_record(depth) == self.depth_view;
            if same && handles.len() == self.target_views.len() {
                for (&h, prev) in handles.iter().zip(&self.target_views) {
                    if crate::descriptor::rtv_record(h).as_ref() != Some(prev) {
                        same = false;
                        break;
                    }
                }
            } else {
                same = false;
            }
            if same {
                return;
            }
        }
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.target_views.clear();
        for &h in handles {
            match crate::descriptor::rtv_record(h) {
                Some(record) => self.target_views.push(record),
                None => once!(
                    handle = format_args!("{h:#x}"),
                    "render target: no recorded view"
                ),
            }
        }
        self.depth_view = crate::descriptor::dsv_record(depth);
        if self.depth_view.is_some_and(|record| crate::resource::depth_and_unordered(record.resource)) {
            crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
        }
        self.targets_viewed(list);
    }

    /// The targets the title set last, set on `list`: host views of the
    /// views its handles named then.
    fn targets_viewed(&mut self, list: &HostList) {
        let Some(host) = crate::host::host() else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        self.targets_noted = None;
        self.targets.clear();
        let mut rtvs = std::mem::take(&mut self.scratch.rtvs);
        rtvs.clear();
        for record in &self.target_views {
            let Some(texture) = crate::resource::host_resource(record.resource) else {
                // A typed null view (or a target without a host copy) still
                // takes its slot: left out, the next live target would move
                // into it and the pixel shader's outputs reach the wrong
                // targets.
                // shortcut: a view without a description or a format has no
                // null view to stand for it and is left out, as before.
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    rtvs.push(host.rtv(rtvs.len() as u32, None, Some(&desc)));
                }
                continue;
            };
            self.targets.push(record.resource as usize);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            rtvs.push(host.rtv(rtvs.len() as u32, Some(texture), record.desc().as_ref()));
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        let dsv = self.depth_view.and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            self.depth = record.resource as usize;
            self.depth_state = depth_state(texture, record.depth_desc().as_ref());
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some(host.dsv(texture, record.depth_desc().as_ref()))
        });
        // Ray Reconstruction's watch for the G-buffer pass (`crate::rr`; off, one atomic load).
        if crate::rr::watching() {
            self.note_gbuffer(rtvs.len() == self.target_handles.len());
        }
        self.targets_key = self.targets.iter().fold(self.depth as u64, |key, &t| key.rotate_left(17) ^ t as u64) << 2 | 2;
        // SAFETY: an open list; the views were just made.
        unsafe {
            list.list.OMSetRenderTargets(
                rtvs.len() as u32,
                (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                false,
                dsv.as_ref().map(std::ptr::from_ref),
            )
        };
        self.scratch.rtvs = rtvs;
    }

    /// The targets just set, for Ray Reconstruction's G-buffer watch
    /// (`crate::rr::gbuffer`): each slot's title texture and view format
    /// ((0, 0) for a null view or one without a host copy), the depth's.
    /// `complete`: every handle the title named became a host view (else
    /// the host's slots moved, and the binding is not the G-buffer's).
    fn note_gbuffer(&self, complete: bool) {
        if !crate::rr::gbuffer::active(self.target_handles.len(), self.depth_view.is_some()) {
            return;
        }
        let mut slots = [(0usize, 0u32); crate::rr::gbuffer::MOST_TARGETS];
        let count = self.target_views.len().min(slots.len());
        for (slot, record) in slots.iter_mut().zip(&self.target_views) {
            if crate::resource::host_resource(record.resource).is_some() {
                *slot = (record.resource as usize, record.desc().map_or(0, |d| d.Format.0 as u32));
            }
        }
        let depth_format = self.depth_view.and_then(|record| record.depth_desc()).map_or(0, |d| d.Format.0 as u32);
        crate::rr::gbuffer::bound(&slots[..count], self.depth, depth_format, complete);
    }

    /// The bound targets for a zone's name (`crate::cardzones`): the size
    /// of the first one's texture (the depth texture's with none), and how
    /// many there are.
    fn targets_name(&self) -> std::borrow::Cow<'static, str> {
        let first = self.targets.first().copied().or((self.depth != 0).then_some(self.depth));
        let Some(texture) = first.and_then(|t| crate::resource::host_resource(t as crate::object::This)) else {
            return "draws, no target".into();
        };
        // SAFETY: a live host texture.
        let desc = unsafe { texture.GetDesc() };
        let depth = if self.depth != 0 { " and depth" } else { "" };
        match self.targets.len() {
            0 => format!("draws {}x{}, depth only", desc.Width, desc.Height).into(),
            1 => format!("draws {}x{}, 1 target{depth}", desc.Width, desc.Height).into(),
            n => format!("draws {}x{}, {n} targets{depth}", desc.Width, desc.Height).into(),
        }
    }

    /// Viewports, scissors, the blend factor and the stencil reference: set
    /// on the host list at once, and kept for [`State::replay`]. With
    /// `CAIPI_SAME_STATE_SKIP` on, a call that sets what the host list holds
    /// already is not passed on: every pass of ours that sets these
    /// on a title's host list either puts the title's back at once (the HUD
    /// and front-end viewports of `draw`/`indexed`) or has the list set
    /// again from what is kept here ([`State::set_again`]: a cut, the depth
    /// plane's pass, NGX, FSR, sharpening); the rest of ours there are
    /// dispatches, which use none of them.
    pub(crate) fn set_viewports(&mut self, list: &HostList, viewports: &[D3D12_VIEWPORT]) {
        if self.cache_viewports(viewports) || !same_state_skipped() {
            crate::draw::viewports(list, viewports);
        }
    }

    fn cache_viewports(&mut self, viewports: &[D3D12_VIEWPORT]) -> bool {
        if !self.viewports.is_empty() && viewports_eq(&self.viewports, viewports) {
            return false;
        }
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
        true
    }

    pub(crate) fn set_scissors(&mut self, list: &HostList, rects: &[RECT]) {
        if self.cache_scissors(rects) || !same_state_skipped() {
            crate::draw::scissors(list, rects);
        }
    }

    fn cache_scissors(&mut self, rects: &[RECT]) -> bool {
        if !self.scissors.is_empty() && rects_eq(&self.scissors, rects) {
            return false;
        }
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
        true
    }

    pub(crate) fn set_blend_factor(&mut self, list: &HostList, factor: Option<&[f32; 4]>) {
        if self.cache_blend_factor(factor) || !same_state_skipped() {
            crate::draw::blend_factor(list, factor);
        }
    }

    fn cache_blend_factor(&mut self, factor: Option<&[f32; 4]>) -> bool {
        if let (Some(kept), Some(next)) = (self.blend, factor)
            && f32_array_eq(&kept, next)
        {
            return false;
        }
        self.blend = factor.copied();
        true
    }

    pub(crate) fn set_stencil_ref(&mut self, list: &HostList, reference: u32) {
        if self.cache_stencil_ref(reference) || !same_state_skipped() {
            crate::draw::stencil_ref(list, reference);
        }
    }

    fn cache_stencil_ref(&mut self, reference: u32) -> bool {
        if self.stencil == Some(reference) {
            return false;
        }
        self.stencil = Some(reference);
        true
    }

    pub(crate) fn set_depth_bounds(&mut self, list: &HostList, min: f32, max: f32) {
        if self.cache_depth_bounds(min, max) || !same_state_skipped() {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    fn cache_depth_bounds(&mut self, min: f32, max: f32) -> bool {
        if let Some(kept) = self.depth_bounds
            && f32_array_eq(&kept, &[min, max])
        {
            return false;
        }
        self.depth_bounds = Some([min, max]);
        true
    }

    /// Work of the layer's recorded on the host list set its own compute root signature and
    /// pipeline (`crate::rt`): the next dispatch sets the title's again.
    pub(crate) fn host_compute_lost(&mut self) {
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
    }

    /// Ray tracing off: after a dispatch of the title's, the stand-in for
    /// the indirect light (`crate::ambient`). Its passes set their own heap,
    /// root signature and pipeline: the next bind sets the title's again.
    fn ambient_after(&mut self, list: &HostList, role: Option<crate::ambient::Role>, t: &crate::pipeline::Translated) {
        let Some(role) = role else { return };
        if !crate::ambient::on() {
            return;
        }
        if self.ambient(list, role, t) {
            self.host_heaps = [0; 2];
            self.host_roots = [0; 2];
            self.host_pipeline = 0;
        }
    }

    /// [`State::ambient_after`]: whether it recorded anything.
    fn ambient(&self, list: &HostList, role: crate::ambient::Role, t: &crate::pipeline::Translated) -> bool {
        use crate::ambient::{AIR, DEPTH, LIGHT, RADIANCE, REFLECTIONS, Role, Views};
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
            DXGI_FORMAT_R24G8_TYPELESS, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
        };
        let title_view = |(slot, offset): (u8, u32)| {
            let Some(&Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return None;
            };
            let view = crate::descriptor::view(table + u64::from(offset) * 4)?;
            Some(crate::descriptor::host::placed_texture(&view).unwrap_or(view))
        };
        // The host texture of the view of that kind at that place of the
        // program's tables.
        let entry = |kind: ResourceType, at: (u8, u32)| {
            t.used.iter().find(|u| u.kind == kind && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == at)?;
            let resource = match (kind, title_view(at)?) {
                (ResourceType::Srv, crate::descriptor::View::Shader(r, _))
                | (ResourceType::Uav, crate::descriptor::View::Unordered(r, ..)) => r,
                _ => return None,
            };
            let host = crate::resource::host_resource(resource as This)?.clone();
            // SAFETY: a live resource.
            let desc = unsafe { host.GetDesc() };
            Some((host, desc))
        };
        let stencil_at = |at: (u8, u32)| {
            matches!(title_view(at), Some(crate::descriptor::View::Shader(_, Some(d))) if stencil_plane(&d))
        };
        let image = match role {
            Role::Resolve => entry(ResourceType::Uav, LIGHT),
            Role::Radiance => entry(ResourceType::Uav, RADIANCE),
            Role::Air => entry(ResourceType::Uav, AIR),
            // The first of the places that holds a 2D R9G9B9E5 image.
            Role::Reflect => REFLECTIONS.iter().find_map(|&at| {
                entry(ResourceType::Uav, at)
                    .filter(|(_, d)| d.Format.0 == 42 && d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D)
            }),
        };
        let Some((image, of)) = image else {
            once!(?role, "no stand-in for the indirect light: other tables (no image where it was)");
            return false;
        };
        // (R32_UINT holding R9G9B9E5; R11G11B10_FLOAT.)
        let format = if matches!(role, Role::Resolve | Role::Reflect) { 42 } else { 26 };
        let volume = of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        if of.Format.0 != format || volume != (role == Role::Air) {
            once!(?role, format = of.Format.0, "no stand-in for the indirect light: another image");
            return false;
        }
        let depth = match role {
            Role::Resolve => {
                let depth_like = |d: &D3D12_RESOURCE_DESC| {
                    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                        && (d.Width, d.Height) == (of.Width, of.Height)
                        && matches!(
                            d.Format,
                            DXGI_FORMAT_R32_TYPELESS
                                | DXGI_FORMAT_D32_FLOAT
                                | DXGI_FORMAT_R32G8X24_TYPELESS
                                | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                                | DXGI_FORMAT_R24G8_TYPELESS
                                | DXGI_FORMAT_D24_UNORM_S8_UINT
                        )
                };
                // The usual place, unless it names a stencil plane; else the
                // first depth view of the tables of the image's size.
                let usual = if stencil_at(DEPTH) { None } else { entry(ResourceType::Srv, DEPTH) };
                let scanned = || {
                    t.used
                        .iter()
                        .filter(|u| u.kind == ResourceType::Srv && u.root == RootType::Table)
                        .filter(|u| !stencil_at((u.slot, u.table_offset_dwords)))
                        .filter_map(|u| entry(ResourceType::Srv, (u.slot, u.table_offset_dwords)))
                        .find(|(_, d)| depth_like(d))
                };
                let Some(depth) = usual.filter(|(_, d)| depth_like(d)).or_else(scanned) else {
                    once!(?role, "no stand-in for the indirect light: other tables (no depth view)");
                    return false;
                };
                Some(depth)
            }
            Role::Radiance | Role::Air | Role::Reflect => None,
        };
        crate::ambient::after(list, role, &Views { image, image_desc: of, depth })
    }

    /// `list` is a new host list that continues the title's list (it was
    /// cut at a wait for a memory value, `crate::list::cut`): a new host
    /// list has nothing set, so what the title set so far is set again.
    /// The pipeline, the root signatures and the heaps are set by the next
    /// draw or dispatch (`bind`, which is told here that the host list has
    /// none); root arguments, vertex and index buffers are set by every
    /// draw anyway. The dynamic descriptor slots and the lists that name
    /// them stay: the parts before the cut have not run yet, and they are
    /// given back when the title's list has run or is reset.
    pub(crate) fn replay(&mut self, list: &HostList) {
        crate::cardzones::own(list, crate::cardzones::START);
        self.part += 1;
        for block in &mut self.upload_blocks {
            block.copy = None;
        }
        // (A new host list shades at 1x1.)
        self.host_coarse = false;
        self.set_again(list);
    }

    /// Something not of ours recorded into `list` and left it in a state of
    /// its own (NGX, `crate::dlss`): as for a new list ([`Self::replay`]),
    /// the next draw or dispatch sets the heaps, root signatures and
    /// pipeline, and the fixed-function state the title set is set again.
    pub(crate) fn after_foreign(&mut self, list: &HostList) {
        self.set_again(list);
    }

    /// The host list has none of the state the title set: the pipeline, root
    /// signatures and heaps are set by the next bind, the rest here.
    fn set_again(&mut self, list: &HostList) {
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [0; 2];
        self.input_vertex = None;
        self.input_index = None;
        // The title's shading rate, by its next draw.
        self.host_shading_rate = unknown_shading_rate();
        // Straight onto the list, past the checks of what it holds: it holds
        // none of these.
        if self.topology_set {
            emit_topology(list, self.topology);
        }
        if self.targets_set {
            self.targets_viewed(list);
        } else {
            // The title set none: none of ours stays set (the depth target
            // of the pass that draws a twin into its depth plane).
            // SAFETY: an open list.
            unsafe { list.list.OMSetRenderTargets(0, None, false, None) };
        }
        if !self.viewports.is_empty() {
            crate::draw::viewports(list, &self.viewports);
        }
        if !self.scissors.is_empty() {
            crate::draw::scissors(list, &self.scissors);
        }
        if let Some(factor) = self.blend {
            crate::draw::blend_factor(list, Some(&factor));
        }
        if let Some(reference) = self.stencil {
            crate::draw::stencil_ref(list, reference);
        }
        if let Some([min, max]) = self.depth_bounds {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// The user-data value of a root argument, as translated shaders read
    /// it: a table's byte offset in its heap, a constant's value.
    fn user_value(&self, compute: bool, slot: u8, root: RootType, dword: u32) -> u32 {
        match (self.roots_ref(compute).get(usize::from(slot)), root) {
            (Some(Root::Table(handle)), RootType::Table) => match self.heap_of(*handle) {
                Some(heap) => (handle - heap.start) as u32,
                None => {
                    once!(
                        handle = format_args!("{handle:#x}"),
                        "descriptor table: outside the bound heaps, read as 0"
                    );
                    0
                }
            },
            (Some(Root::Constants(c)), RootType::Constants) => {
                c.get(dword as usize).copied().unwrap_or(0)
            }
            // The host's own ([`Self::host_word`]): no root argument.
            (_, RootType::Other(_)) => 0,
            _ => {
                once!(
                    slot,
                    ?root,
                    "root argument: a shader reads one the title did not set, it reads 0"
                );
                0
            }
        }
    }

    /// The title address of the ray-tracing structure the view at dword `dword` of the
    /// descriptor table of root parameter `slot` names (`crate::bvh::structure_view`).
    fn structure_view_address(&self, compute: bool, slot: u8, dword: u32) -> Option<u64> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return None;
        };
        let mut reading = self.table_slots[usize::from(compute)].get(usize::from(slot)).and_then(|s| match s.described {
            Described::Persistent(i) if s.table == table => crate::list::table_reading(i),
            _ => None,
        });
        // Read again while a rewrite of the global tables met the reading.
        let mut times = 0u32;
        loop {
            let view = crate::descriptor::view(table + u64::from(dword) * 4);
            match reading.as_mut() {
                Some(r) if times < TABLE_REREADS && r.torn() => {
                    times += 1;
                    crate::list::table_reread(times);
                    r.renew();
                }
                _ => return view.as_ref().and_then(crate::bvh::structure_view),
            }
        }
    }

    /// A user-data dword the host computes for a translated shader
    /// (`caipi_shader::emit::USER_MEMORY_BASE`, `USER_VIEW_ADDRESS`).
    fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
    ) -> u32 {
        use caipi_shader::emit::{
            USER_GROUP_BASE, USER_MEMORY_BASE, USER_QUAD_MASK, USER_VIEW_ADDRESS, USER_VIEW_BIAS,
            USER_ZERO,
        };
        // Set between the parts of a large dispatch (`group_base`).
        if kind == USER_GROUP_BASE {
            return 0;
        }
        // Added to the row of every other user-data read (`USER_ZERO`).
        if kind == USER_ZERO {
            return 0;
        }
        // The pixels of the quad the draw enables ([`State::quad_pipeline`]).
        if kind == USER_QUAD_MASK {
            return self.quad_bits;
        }
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        if kind == USER_VIEW_BIAS {
            // ([`view_bias`]; a bind takes it with the list's memo,
            // `State::bind`.)
            return view_bias(self.roots_ref(compute), &self.upload_blocks, slot, |a| {
                crate::descriptor::host::find_in_list(a, 1).map(|s| s.offset(a))
            });
        }
        if kind.wrapping_sub(caipi_shader::emit::sites::USER_RTAS) < u32::from(caipi_shader::emit::sites::RTAS_VIEWS) {
            // The host structure view a ray query traces (`bind` binds it); the shader
            // does not read the dword.
            return 0;
        }
        // (`CAIPI_RECORD_READ`: a twin's alone.)
        if kind == crate::recordread::USER_RECORDS {
            let table = match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::Table(table)) => table,
                _ => 0,
            };
            return crate::recordread::table_offset(table, dword, self.heaps[0]);
        }
        if kind == crate::tally::USER_TALLY {
            return crate::tally::slot(self.heaps[0]);
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, "host value: a shader reads one this build does not know, it reads 0");
            return 0;
        }
        // The title address of the buffer view at that dword of the table,
        // or of the ray-tracing structure a view names (the passes that walk
        // structures read the view's address dwords as numbers).
        let view = match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        let address = view
            .as_ref()
            .and_then(|view| {
                crate::descriptor::host::buffer_range(view)
                    .map(|range| range.0)
                    .or_else(|| crate::bvh::structure_view(view))
            })
            .unwrap_or(0);
        if address == 0 {
            once!(slot, dword, view = ?view, "buffer view address: a shader takes it of a view that is not there, it reads 0");
        }
        if kind == USER_VIEW_ADDRESS {
            address as u32
        } else {
            (address >> 32) as u32
        }
    }

    /// For a shader that reads title memory by address
    /// ([`crate::memory`]): its directory, fault notes and view slots,
    /// with the pages of the root views the list has set made ready.
    fn memory_ready(
        &mut self,
        list: &HostList,
        compute: bool,
        writes: bool,
    ) -> Option<crate::memory::Ready> {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        let mut addresses = std::mem::take(&mut self.scratch.addresses);
        let mut constants = std::mem::take(&mut self.scratch.constants);
        addresses.clear();
        constants.clear();
        for root in self.roots_ref(compute) {
            match root {
                Root::View(address, _) => addresses.push(*address),
                Root::Constants(values) => constants.extend_from_slice(values),
                _ => {}
            }
        }
        let ready = crate::memory::ready(list, heap, &addresses, &constants, writes);
        self.scratch.addresses = addresses;
        self.scratch.constants = constants;
        ready
    }

    /// Where `p` is the title's hair resolve, the tables of the hair's
    /// colours it is about to read (`crate::hairtables`). Elsewhere one
    /// load.
    fn note_hair_tables(&self, p: &HostPipeline) {
        if !p.hair_resolve {
            return;
        }
        if let Some(&Root::Table(first)) = self.compute.first() {
            crate::hairtables::note(
                crate::hairtables::VIEWS_AT
                    .map(|at| self.heap_of(first + at).and_then(|_| crate::descriptor::view(first + at))),
            );
        }
    }

    /// The bound heap holding `handle`.
    fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }

    /// Brings the host list up to date for a draw; false if the draw cannot
    /// run on the host.
    fn prepare(&mut self, list: &HostList, indexed: bool) -> bool {
        self.prepare_for(list, indexed, false)
    }

    /// As [`State::prepare`], for draws (`mesh` false) or mesh dispatches.
    fn prepare_for(&mut self, list: &HostList, indexed: bool, mesh: bool) -> bool {
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        if p.compute || p.mesh != mesh {
            once!(mesh, "draw: a draw or mesh dispatch with another kind of pipeline is dropped");
            return false;
        }
        self.prepare_with(list, p, indexed)
    }

    /// [`State::prepare_for`] when the caller has already resolved `p` and
    /// validated its kind (avoids repeating `is_skipped` and `host_pipeline`
    /// lookups on the indirect path).
    fn prepare_with(&mut self, list: &HostList, p: &HostPipeline, indexed: bool) -> bool {
        if crate::inspector::has_skips() && crate::inspector::should_skip(p) {
            return false;
        }
        if p.rects != crate::pipeline::host::RectMode::None && self.topology != RECTANGLES {
            // Its geometry stage or zero-GS expansion expects rectangle topology.
            once!("rectangle pipeline: drawn with another topology");
        }
        let p = self.quad_pipeline(p);
        if !self.bind(list, p, false) {
            return false;
        }
        if !self.input_buffers(list, p.slots, indexed) {
            return false;
        }
        self.targets_used(list);
        self.draw_shading_rate(list, p);
        #[cfg(feature = "diagnostics")]
        {
            use std::hash::{Hash, Hasher};
            let mut key = std::collections::hash_map::DefaultHasher::new();
            (&self.target_handles, self.depth_handle).hash(&mut key);
            crate::barriers::drawn(list, key.finish());
        }
        true
    }

    /// The vertex buffers the pipeline's input layout reads (`slots`) and,
    /// for an indexed draw, the index buffer, on the host list, each brought
    /// up to date when the list is submitted. Recorded where the title set
    /// them anew or what a recording rests on moved ([`InputKey`]); a draw
    /// that finds both as recorded notes its use of the copies and records
    /// nothing. False if the index buffer has no host copy (the draw is
    /// dropped).
    fn input_buffers(&mut self, list: &HostList, slots: u32, indexed: bool) -> bool {
        let l = &list.list;
        // Before the finds: a change they do not see moves the count after.
        let at = (list.refresh_key(), crate::descriptor::stage::buffer_seq(), crate::frame::current());
        let vertex_key = (at.0, at.1, at.2, slots);
        let index_key = (at.0, at.1, at.2, 0);
        let vertex_stands = self.input_vertex == Some(vertex_key);
        let index_stands = !indexed || self.input_index == Some(index_key);
        // What stands: its copies' use noted. In release builds, non-uploaded
        // copies already had `used_again()` stamped for this frame on the draw
        // that recorded them and have no open write lock to track.
        for (index, shadow, address, len) in &self.input_copies {
            let (stands, who) = if *index { (indexed && index_stands, Who::Index) } else { (vertex_stands, Who::Vertex) };
            if stands && (cfg!(feature = "diagnostics") || shadow.has_uploaded()) {
                shadow.used_by(list, *address, *len, Ask::sized(who, *len));
            }
        }
        #[cfg(feature = "diagnostics")]
        INPUT_SETS[usize::from(vertex_stands && index_stands)].fetch_add(1, Ordering::Relaxed);
        if !vertex_stands {
            self.input_vertex = None;
            self.input_copies.retain(|c| c.0);
            let mut whole = true;
            if slots != 0 {
                let count = 32 - slots.leading_zeros() as usize;
                let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
                let mut rem = slots;
                while rem != 0 {
                    let slot = rem.trailing_zeros() as usize;
                    rem &= rem - 1;
                    let v = self.vertex[slot];
                    if v.address == 0 || v.size == 0 {
                        continue;
                    }
                    let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Vertex) else {
                        whole = false;
                        continue;
                    };
                    shadow.refresh(list, v.address, u64::from(v.size), Ask::sized(Who::Vertex, u64::from(v.size)));
                    views[slot] = D3D12_VERTEX_BUFFER_VIEW {
                        BufferLocation: shadow.gpu(v.address),
                        SizeInBytes: v.size,
                        StrideInBytes: v.stride,
                    };
                    self.input_copies.push((false, shadow, v.address, u64::from(v.size)));
                }
                // SAFETY: an open list; the views name live host buffers.
                unsafe {
                    l.IASetVertexBuffers(0, Some(&views[..count]));
                }
            }
            if whole {
                self.input_vertex = Some(vertex_key);
            }
        }
        if !index_stands {
            self.input_index = None;
            self.input_copies.retain(|c| !c.0);
            let v = self.index;
            let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Index) else {
                return false;
            };
            shadow.refresh(list, v.address, u64::from(v.size), Ask::sized(Who::Index, u64::from(v.size)));
            let view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: v.size,
                Format: DXGI_FORMAT(v.format as i32),
            };
            // SAFETY: an open list; the view names a live host buffer.
            unsafe { l.IASetIndexBuffer(Some(&view)) };
            self.input_copies.push((true, shadow, v.address, u64::from(v.size)));
            self.input_index = Some(index_key);
        }
        true
    }

    /// The render targets and the depth texture noted as the draw uses
    /// them (`HostList::uses`: the title's barriers have them in the
    /// layouts it needs), unless the list's last uses are as the last note
    /// of these targets left them.
    fn targets_used(&mut self, list: &HostList) {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        const RENDER_TARGET: u32 = 0x4;
        let depth_state = if self.depth == 0 { 0 } else { self.depth_state };
        if self.targets_noted == Some((list.uses_key(), depth_state)) {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::TARGETS_SKIPPED, 1);
                self.check_targets(list, RENDER_TARGET, depth_state);
            }
            return;
        }
        for &t in &self.targets {
            crate::list::uses(list, t as This, RENDER_TARGET);
        }
        if self.depth != 0 {
            crate::list::uses(list, self.depth as This, depth_state);
        }
        self.targets_noted = Some((list.uses_key(), depth_state));
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::TARGETS_NOTED, 1);
    }

    /// Diagnostics builds, at skipped notes: each target and the
    /// depth texture looked up in the list's last uses; one whose last use
    /// is another than the draw's counted, the first 16 said.
    #[cfg(feature = "diagnostics")]
    fn check_targets(&self, list: &HostList, target_state: u32, depth_state: u32) {
        use crate::descriptor::host::drawstat;
        let wanted = self
            .targets
            .iter()
            .map(|&t| (t, target_state))
            .chain((self.depth != 0).then_some((self.depth, depth_state)));
        for (t, state) in wanted {
            let Some(copy) = crate::resource::host_copy_made(t as This) else { continue };
            drawstat::add(drawstat::TARGETS_COMPARED, 1);
            let want = crate::host::use_class(crate::host::legal_for(copy.flags(), state));
            let found = list.last_use(&copy);
            if found == Some(want) {
                continue;
            }
            drawstat::add(drawstat::TARGETS_DIFFERENT, 1);
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
                tracing::warn!(
                    texture = format_args!("{t:#x}"),
                    wanted = format_args!("{want:#x}"),
                    found = ?found,
                    key = ?list.uses_key(),
                    "bind path check: a draw skipped the note of its targets with a target last used otherwise (the \
                     first 16 are said)"
                );
            }
        }
    }

    /// A descriptor a shader reads through a table: its host slot made if
    /// it changed, constant data copied, textures made readable.
    /// What draws and dispatches share: heaps, our root signature, the
    /// pipeline, and per stage the user data, root views and the
    /// descriptors its tables hold.
    /// False if the draw or dispatch must not run: a root SRV it reads
    /// could not be given a view.
    pub(crate) fn bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        let _zone = caipi_tracy::zone_fine!("draw: bind (pipeline, roots, tables)");
        // (`CAIPI_RECORD_READ`; off, one load.)
        let p = crate::recordread::pick(p, self.heaps[0]);
        // (`CAIPI_DRIVER_BACKGROUND=mix`; off, one load.)
        let p = if compute { crate::fresh::pick(p) } else { p };
        // Scope thread-local weak shadow lookups (`descriptor::host::find_in_list`)
        // to this list while binding this draw/dispatch (zero TLS traffic when off).
        let _memo = crate::descriptor::host::copy_memo()
            .then(|| crate::descriptor::host::memo_scope(std::ptr::from_ref(list) as usize));
        // The pass that gave a depth plane what shaders wrote to its twin
        // (`HostList::twin_out`) left the list with state of its own.
        if list.pass_state_left() {
            self.set_again(list);
        }
        if compute || crate::cardzones::draws_by_pipeline() {
            crate::cardzones::mark(list, p.pso.as_raw() as u64, || crate::cardzones::pipeline(p));
        } else {
            crate::cardzones::mark(list, self.targets_key | 2, || self.targets_name());
        }
        let l = &list.list;
        // Another pipeline than the last bind's: its stages are asked for
        // while the heaps and roots are looked at.
        let lean = crate::lean::on();
        if lean && self.host_pipeline != p.pso.as_raw() as usize {
            ask_stages(p);
        }
        CAST_USE.with_borrow_mut(CastUse::clear);
        #[cfg(feature = "diagnostics")]
        self.watch_picks(p, compute);
        // Heaps first: a root signature with directly indexed heaps must be
        // set after them.
        if self.host_heaps != self.heaps {
            let mut heaps: [Option<ID3D12DescriptorHeap>; 2] = [None, None];
            let mut n = 0usize;
            for &h in &self.heaps {
                if h != 0
                    && let Some(host_heap) = crate::descriptor::heap(h as This).host()
                {
                    list.keep(&host_heap.heap);
                    if n < heaps.len() {
                        heaps[n] = Some(host_heap.heap.clone());
                        n += 1;
                    }
                }
            }
            // SAFETY: an open list and shader-visible heaps.
            unsafe { l.SetDescriptorHeaps(&heaps[..n]) };
            self.host_heaps = self.heaps;
            self.host_roots = [0; 2];
        }
        let root = p.root.as_raw() as usize;
        if self.host_roots[usize::from(compute)] != root {
            // SAFETY: an open list and a live root signature.
            unsafe {
                if compute {
                    l.SetComputeRootSignature(&p.root);
                } else {
                    l.SetGraphicsRootSignature(&p.root);
                }
            }
            self.host_roots[usize::from(compute)] = root;
            self.sent.begin(compute);
        }
        // Shadow chain going raw for DLSS Ray Reconstruction (`crate::raw_shadows`):
        // one relaxed atomic load when RR is off.
        let raw_shadow = if compute && crate::raw_shadows::armed() {
            self.raw_chains.bind_pipeline(p)
        } else {
            crate::raw_shadows::Bound::default()
        };
        let bind_pso = raw_shadow.pso.as_ref().map_or(&p.pso, |m| &m.pso);
        // By host object: a title pipeline released and another made at its
        // address is another host pipeline (the list keeps the old one).
        if self.host_pipeline != bind_pso.as_raw() as usize {
            if lean {
                ask_plans(p);
            }
            crate::audit::program(p);
            // SAFETY: an open list and a live pipeline. A PSO's first bind is
            // not run on two threads at once (`FirstBind`).
            if raw_shadow.pso.is_some() {
                unsafe { l.SetPipelineState(bind_pso) };
            } else {
                p.first_bind.run(bind_pso.as_raw() as usize, || unsafe { l.SetPipelineState(bind_pso) });
            }
            self.host_pipeline = bind_pso.as_raw() as usize;
            // The title may release the pipeline before it submits the list.
            // `keep_two` acquires `deferred` once for both COM holds and
            // returns true on the list's first sight of `bind_pso`, avoiding
            // redundant `pipelines` mutex locks on repeat binds.
            if list.keep_two(bind_pso, &p.root) {
                list.used_pipeline(&p.name);
            }
        }
        // Hoist per-draw invariant view-heap and live-serial setup once across
        // all stages (VS/MS + PS) instead of repeating it 2-3x per draw.
        // Persistent-table rewrite locking (`table_reading`) is deferred to the
        // slow path inside `stage_lists`, `direct_constants` and `structure_view_address`
        // so standing-table fast-path binds take no RwLock at all.
        let list_ctx = if p.has_lists {
            match self.heaps[0] {
                0 => None,
                h => {
                    let heap = crate::descriptor::heap(h as This);
                    heap.host().map(|host| {
                        let heap_key = std::ptr::from_ref(heap) as usize;
                        let staged_here = if self.last_staged_heap.0 == heap_key {
                            self.last_staged_heap.1
                        } else {
                            let here = crate::descriptor::stage::region_in(&host.heap);
                            self.last_staged_heap = (heap_key, here);
                            here
                        };
                        let live = self.live.begin();
                        self.seen.begin(list, live);
                        (heap, host, heap_key, staged_here, list.id(), self.live.serial())
                    })
                }
            }
        } else {
            None
        };
        for (nth, stage) in p.stages.iter().enumerate() {
            let plan = &stage.plan;
            let (stores, stores_by_address, user_data) = if lean {
                (plan.stores, plan.stores_by_address, &plan.user_data)
            } else {
                let t = stage.translated();
                (t.stores, t.stores_by_address, &t.host.user_data)
            };
            // Diagnostics, with the fed heap's check: what the stage's roots
            // and tables ask of the fed heap is this program's.
            #[cfg(feature = "diagnostics")]
            let _fed = crate::heapfeed::Binding::stage(stage.shader.stage, &stage.shader.hash);
            #[cfg(feature = "diagnostics")]
            if plan.memory || plan.structures {
                crate::bvh::walker_bound(&stage.shader.hash);
            }
            if stage.walks_listed
                && (cfg!(feature = "diagnostics") || !stage.walks_warned.load(Ordering::Relaxed))
            {
                stage.walks_warned.store(true, Ordering::Relaxed);
                crate::rt::walks_bound(&stage.shader.hash);
            }
            // Structures it picks from the view heap: kept for the list, or the dispatch is
            // dropped before the host side is ready.
            if stage.heap_structures && !crate::rt::heap_structures(list, &stage.shader.hash) {
                return false;
            }
            // A program that reads title memory by address and traces no host structure walks
            // the console's structures, which nothing builds.
            if plan.memory
                && !plan.structures
                && (cfg!(feature = "diagnostics") || !stage.unbuilt_warned.load(Ordering::Relaxed))
            {
                stage.unbuilt_warned.store(true, Ordering::Relaxed);
                crate::rt::walks_unbuilt(&stage.shader.hash);
            }
            STORES.set(stores);
            #[cfg(feature = "diagnostics")]
            crate::nullviews::begin();
            // A stage that reads a view descriptor through a table reads
            // its view tables through lists (`t<SLOT_TABLES>`).
            let mut made = std::mem::take(&mut self.scratch.made);
            made.clear();
            let list_view = if plan.lists {
                match self.table_lists(list, (stage, &p.stages[nth + 1..]), compute, list_ctx, &mut made) {
                    Some(view) => Some(view),
                    None => {
                        made.clear();
                        made.push((0, u32::MAX));
                        None
                    }
                }
            } else {
                #[cfg(feature = "diagnostics")]
                if !plan.table_used.is_empty() {
                    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_NONE, 1);
                }
                self.sampler_tables(list, &plan.table_used, compute);
                None
            };
            #[cfg(feature = "diagnostics")]
            crate::nullviews::end(stage.shader.stage, &stage.shader.hash);
            STORES.set(true);
            if made.iter().any(|m| m.1 == u32::MAX) {
                once!(
                    "draw: dropped, its tables' lists could not be made (a table nothing described, no scratch memory or \
                     no free slot)"
                );
                return false;
            }
            // What the shader stores through root views and raw addresses is
            // copied back into title memory afterwards.
            let writes = stores;
            // Title memory by address: what the shader finds it by.
            let memory = if plan.memory {
                // A shader that stores only through its views declares no copy of title memory
                // by address written (every one was, each list: GBs a frame compared on the
                // CPU).
                let writes = writes && stores_by_address;
                let Some(ready) = self.memory_ready(list, compute, writes) else {
                    once!("draw: dropped, its shader reads title memory by address and no view heap holds its views");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            if let Some((param, dwords)) = stage.user_data {
                let mut values_buf = UserDataValues::take(dwords as usize, &mut self.scratch.values);
                let values = values_buf.as_mut_slice();
                for u in user_data {
                    if u.root == RootType::Other(caipi_shader::emit::USER_VIEW_BIAS) {
                        let roots = if compute { &self.compute } else { &self.graphics };
                        values[u.index as usize] = view_bias(roots, &self.upload_blocks, u.slot, |a| {
                            self.memo.find_ref(a, 1, Asker::ViewBias).map(|s| s.offset(a))
                        });
                        continue;
                    }
                    if let RootType::Other(kind) = u.root {
                        values[u.index as usize] =
                            self.host_word(compute, kind, u.slot, u.dword, memory.as_ref());
                        continue;
                    }
                    let listed = if u.root == RootType::Table {
                        made.iter().find(|m| m.0 == u.slot)
                    } else {
                        None
                    };
                    values[u.index as usize] = match listed {
                        Some(&(_, offset)) => offset,
                        None => self.user_value(compute, u.slot, u.root, u.dword),
                    };
                }
                if raw_shadow.leaf && !values.is_empty() {
                    // `ud[0].x` is unused by all three raw sun traces (`ffd9788b`,
                    // `693d1d78`, `7ec122fc`); carries leaf alpha-test mode.
                    values[0] = u32::from(crate::raw_shadows::sun_leaf_shadows());
                }
                // SAFETY: an open list; `values_buf` covers the parameter.
                unsafe { self.sent.constants(list, compute, param, values_buf.as_slice()) };
                values_buf.put_back(&mut self.scratch.values);
            }
            self.scratch.made = made;
            // The instance arrays of the top levels bound to the structure views (`crate::rt`).
            let mut arrays = [None; caipi_shader::emit::sites::RTAS_VIEWS as usize];
            for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                for &(slot, param) in views {
                    if srv && slot == caipi_shader::emit::SLOT_MEMORY {
                        // Ours: the directory of title memory by address.
                        if let Some(m) = &memory {
                            // SAFETY: an open list; the directory lives as
                            // long as the process and the list holds it.
                            unsafe { self.sent.set(list, compute, param, Arg::Srv, m.directory) };
                        }
                        continue;
                    }
                    if srv && caipi_shader::emit::sites::is_rtas_slot(slot) {
                        // Ours: the host top level of the structure view the shader's
                        // query traces (`crate::rt`).
                        let k = u32::from(slot - caipi_shader::emit::sites::SLOT_RTAS);
                        let title = plan.structure_user[k as usize]
                            .and_then(|(slot, dword)| self.structure_view_address(compute, slot, dword));
                        let Some((gpu, array)) = crate::rt::structure(list, title, &stage.shader.hash, k) else {
                            return false;
                        };
                        // (its instance array, from the same look-up, for `u<SLOT_INSTANCES + k>`)
                        arrays[k as usize] = Some(array);
                        // SAFETY: an open list; the structure lives while the list holds it.
                        unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
                        continue;
                    }
                    if srv && slot == caipi_shader::emit::SLOT_TABLES {
                        // Ours: the stage's table lists, a one-view table of
                        // the scratch chunk that holds them.
                        if let Some(handle) = list_view {
                            // SAFETY: an open list; the slot is in the bound
                            // view heap and the list holds the chunk.
                            unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
                        }
                        continue;
                    }
                    if srv && caipi_shader::emit::is_direct_constant_slot(slot) {
                        // Ours: the constants of a table's constant view the shader reads at
                        // fixed offsets (`caipi_shader::emit::DirectConstant`); none, the buffer
                        // of zeros, for the null view or no view.
                        let gpu = plan
                            .direct
                            .iter()
                            .find(|d| d.root_slot == slot)
                            .and_then(|&d| self.direct_constants(list, compute, d));
                        if !root_srv_at(&mut self.sent, list, gpu, param, compute) {
                            return false;
                        }
                        continue;
                    }
                    if srv && slot == caipi_shader::emit::SLOT_STRIDES {
                        // Ours, not the title's: the shader picks buffers
                        // from the view heap by an index it computes.
                        match self.heap_buffers(list) {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                            None => once!("view heap: a shader picks buffers from one that is not set"),
                        }
                        continue;
                    }
                    if srv && slot == caipi_shader::emit::SLOT_SHIFTS {
                        // Ours, not the title's: the bytes each raw buffer
                        // view of the bound view heap begins before the
                        // title's view, which the shader adds to its offsets.
                        match self.view_shifts(list) {
                            // SAFETY: an open list; the list holds the table.
                            Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                            None => once!("view heap: a shader reads buffers through one that is not set"),
                        }
                        continue;
                    }
                    let Some(&Root::View(address, size)) = self.roots_ref(compute).get(usize::from(slot))
                    else {
                        once!(slot, "root view: a shader reads one the title did not set");
                        // A root view left unset is undefined: zeros.
                        if srv && !root_srv_at(&mut self.sent, list, None, param, compute) {
                            return false;
                        }
                        continue;
                    };
                    if srv {
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::clear();
                        // The shader adds the bytes a raw view begins early by.
                        let gpu = self.root_srv(list, address, size, plan.biased(slot));
                        if !root_srv_at(&mut self.sent, list, gpu, param, compute) {
                            return false;
                        }
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
                        continue;
                    }
                    // A constant buffer view inside a block the list handed
                    // out: the block's bytes (on 256 bytes of it only).
                    let block = (!self.upload_blocks.is_empty())
                        .then(|| self.upload_view(list, address))
                        .flatten()
                        .map(|(_, _, gpu, _)| gpu)
                        .filter(|gpu| gpu % 256 == 0);
                    let Some(gpu) = block.or_else(|| root_view(list, &mut self.memo, address, size)) else {
                        continue;
                    };
                    // SAFETY: an open list; the address is in live memory.
                    unsafe { self.sent.set(list, compute, param, Arg::Cbv, gpu) };
                }
            }
            for &(slot, param) in &stage.root_uavs {
                if crate::rt::is_positions_slot(slot) {
                    // Ours: the positions' pool, or the instance array of the top level bound
                    // to structure view k (`crate::rt`; a replacement that declares positions).
                    let gpu = match crate::rt::instances_view(slot) {
                        Some(k) => arrays[k],
                        None => crate::rt::pool(),
                    };
                    let Some(gpu) = gpu else {
                        once!(slot, "dispatch: dropped, its shader reads positions the host side does not have (or its structure view is not bound)");
                        return false;
                    };
                    // SAFETY: an open list; the pool lives as long as the process, the array
                    // while the list holds it.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    continue;
                }
                if slot == caipi_shader::emit::sites::SLOT_RT_COUNTS {
                    // Ours: comparison mode's counters (`crate::rt`).
                    let Some(gpu) = crate::rt::counters() else { return false };
                    // SAFETY: an open list; the buffer lives as long as the process.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    continue;
                }
                if slot == caipi_shader::emit::SLOT_FAULTS {
                    // Ours: where shaders note the pages they found empty.
                    if let Some(m) = &memory {
                        // SAFETY: an open list; the buffer lives as long as
                        // the process and the list holds it.
                        unsafe { self.sent.set(list, compute, param, Arg::Uav, m.faults) };
                    }
                    continue;
                }
                let address = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::View(address, _)) => Some(address),
                    _ => {
                        once!(slot, "root view: a shader writes through one the title did not set");
                        None
                    }
                };
                #[cfg(feature = "diagnostics")]
                crate::nullviews::clear();
                if !self.root_uav(list, address, param, compute, writes) {
                    return false;
                }
                #[cfg(feature = "diagnostics")]
                crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
            }
        }
        #[cfg(feature = "diagnostics")]
        if CAST_USE.with_borrow(|c| c.both) {
            crate::formatviews::both_ways(&p.name);
        }
        true
    }

    /// Binds a root UAV: a raw unordered access view of the title buffer's
    /// host copy from `address` on, as a one-view table (a null view
    /// without an address, without a host copy shaders can write, or at an
    /// address not on 16 bytes). With `writes`, what the shader stored is copied
    /// back into title memory when the list has run. False if the draw
    /// must be dropped.
    /// shortcut: a root view has no size: the view, the refresh and the
    /// copy back cover all that is left of the title's buffer.
    fn root_uav(&mut self, list: &HostList, address: Option<u64>, param: u32, compute: bool, writes: bool) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        let find = |a: u64| {
            let s = crate::descriptor::host::find_in_list(a, 1)?;
            let flags = s.host_shape().1;
            if flags.0 & UNORDERED == 0 {
                once!("root UAV: of a buffer whose host copy shaders cannot write");
                return None;
            }
            Some(s)
        };
        let ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            let len = s.left(a);
            #[cfg(feature = "diagnostics")]
            crate::rootsize::used(true, a, 0, len, s.left(a));
            s.refresh(list, a, len, Ask::sizeless(Who::RootUav));
            if writes {
                s.gpu_writes(list, a, len);
            }
        };
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("draw: dropped, a root UAV without a bound view heap");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0), 0);
        let (index, shadow) = match self.root_uav_slots.get(&key) {
            Some((index, shadow)) => (*index, address.zip(shadow.clone())),
            None => {
                let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
                let Some(index) = host.dynamic(1) else {
                    return false;
                };
                #[cfg(feature = "diagnostics")]
                crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SLOTS_ROOT_UAVS, 1);
                self.dynamic.push((key.0, index, 1));
                if let Some((a, s)) = &shadow {
                    let offset = s.offset(*a);
                    // Raw views start on 16 bytes: from the 16 bytes
                    // below, and the shader adds the rest to its offsets
                    // (`caipi_shader::emit::USER_VIEW_BIAS`).
                    let bias = offset & 15;
                    let len = s.left(*a);
                    host.raw_uav_at(index, &s.buffer, offset - bias, len + bias);
                }
                if shadow.is_none() {
                    host.null_raw_uav_at(index);
                    #[cfg(feature = "diagnostics")]
                    if let Some(a) = address {
                        use crate::descriptor::host::buffer_null as w;
                        crate::nullviews::path(crate::nullviews::PATH_ROOT);
                        crate::nullviews::made_null(if crate::shadow::find(a, 1).is_some() { w::NOT_WRITABLE } else { w::NO_COPY });
                    }
                }
                self.root_uav_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                (index, shadow)
            }
        };
        if let Some((a, s)) = &shadow {
            ready(*a, s);
        }
        let handle = host.gpu_handle(index);
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
        true
    }

    /// Where root SRV `d` of a stage reads its table's constant entry
    /// (`caipi_shader::emit::DirectConstant`): the bytes a table's list would
    /// read there ([`direct_bytes`], [`table_constants`]), `d.end` bytes
    /// readable, found once per host list refresh epoch ([`DirectMemo`]); none (the buffer of
    /// zeros) for no view, the null view, a view of no buffer, or no memory for
    /// the bytes (said once).
    fn direct_constants(&mut self, list: &HostList, compute: bool, d: caipi_shader::emit::DirectConstant) -> Option<u64> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(d.table_param)) else {
            return None;
        };
        // The entry as a table's list finds it (`stage_lists`, `list_entry`): in the bound
        // view heap, before its end.
        let heap = match self.heaps[0] {
            0 => return None,
            h => crate::descriptor::heap(h as This),
        };
        let host = heap.host()?;
        heap.index(table)?;
        // As the thread that filled the table told it ([`crate::told`]): the
        // null constant view, or bytes of the fed heap, whose address on the
        // card follows from the word ([`State::direct_place`]).
        if let Some(told) = self.table_slots[usize::from(compute)]
            .get(usize::from(d.table_param))
            .filter(|s| s.table == table)
            .and_then(|s| s.built.told_under(self.live.serial()))
            .and_then(|told| crate::told::find(told, d.entry))
        {
            use crate::told::{self, Form};
            match told::form(told) {
                Form::Null | Form::NullConstants => return None,
                Form::Constants => {
                    if let Some((gpu, bytes)) = crate::heapfeed::card_place() {
                        let at = u64::from(told::word(told) & !caipi_shader::emit::CONSTANTS_IN_HEAP) * 16;
                        let room = bytes.saturating_sub(at);
                        if direct_plan(DirectSource::Heap, room, told::size(told), d.end) == DirectPlan::InPlace {
                            self.hold_fed(list);
                            return Some(gpu + at);
                        }
                    }
                }
                _ => {}
            }
        }
        if d.entry >= entries_in(heap, table) {
            return None;
        }
        let described = self.table_slots[usize::from(compute)]
            .get(usize::from(d.table_param))
            .filter(|s| s.table == table)
            .map_or(Described::None, |s| s.described);
        let mut reading = match described {
            Described::Persistent(i) => crate::list::table_reading(i),
            _ => None,
        };
        let in_place = crate::lean::on() && matches!(described, Described::Transient(_));
        // The entry's record, read again while a rewrite of the global tables
        // met the reading; what the view names is read past it, as before.
        let mut times = 0u32;
        let view = loop {
            let handle = table + u64::from(d.entry) * 32;
            let view = if in_place {
                crate::descriptor::view_of(crate::descriptor::words_of(crate::descriptor::record_in_place(handle)))
            } else {
                crate::descriptor::view(handle)
            };
            match reading.as_mut() {
                Some(r) if times < TABLE_REREADS && r.torn() => {
                    times += 1;
                    crate::list::table_reread(times);
                    r.renew();
                }
                _ => break view,
            }
        };
        // (With `CAIPI_REWRITE_LOCK=1` the lock is held to the end, as before.)
        let _reading = reading;
        let view = view?;
        // Diagnostics: another view's record at an entry read as constants (`list_entry`).
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::CONSTANTS_OTHER_RECORD, u64::from(!matches!(view, View::Constant(..))));
        let Some((address, size)) = direct_bytes(&view, d.end) else {
            once!("table constant view: its root SRV's entry holds a view of no buffer, it reads zeros");
            return None;
        };
        if address == 0 || size == 0 {
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_NULL, 1);
            return None;
        }
        let key = (address, size, d.end);
        if let Some(gpu) = self.direct.get(list.refresh_key(), key) {
            return gpu;
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::DIRECT_BOUND, 1);
        let at = table_constants(list, host, &mut self.memo, address, size);
        // A point-in-list snapshot (card copy or piece system copy, or a copy on the card
        // `direct_place` made) is of the bytes where the list stands: the list's shaders or
        // copies may write them before another bind.
        let mut keep = !matches!(at, Some(Constants::Copied(..)));
        let gpu = at.and_then(|at| self.direct_place(list, d, at, address, size)).map(|(gpu, snapshot)| {
            keep &= !snapshot;
            gpu
        });
        if gpu.is_none() {
            once!("table constant view: no memory for its root SRV's bytes, it reads zeros");
        }
        if keep {
            self.direct.put(key, gpu);
        }
        gpu
    }

    /// [`Self::direct_constants`]'s place of `size` bytes at `address`, read at `at`
    /// ([`direct_plan`]), and whether it is a copy on the card of the bytes where the
    /// list stands (not to be kept for another bind).
    fn direct_place(
        &mut self,
        list: &HostList,
        d: caipi_shader::emit::DirectConstant,
        at: Constants,
        address: u64,
        size: u32,
    ) -> Option<(u64, bool)> {
        // The host buffer's bytes and its address on the card.
        // SAFETY: a live buffer.
        let of = |buffer: &ID3D12Resource| unsafe { (buffer.GetDesc().Width, buffer.GetGPUVirtualAddress()) };
        let ((width, gpu), offset, source) = match at {
            Constants::InHeap(units) => {
                #[cfg(feature = "diagnostics")]
                {
                    list.heap_constants(address, size, self.pipeline);
                    // As a list's heap view entry is (`crate::constcheck::read_past`).
                    let pipeline = self.pipeline;
                    crate::constcheck::read_past((pipeline, d.table_param, d.entry * 8), address, size, d.end, 0, || {
                        crate::pipeline::host_pipeline(pipeline as This)
                            .and_then(|p| p.stages.iter().find(|s| s.plan.direct.contains(&d)).map(|s| s.shader.hash.to_string()))
                            .unwrap_or_else(|| "?".to_owned())
                    });
                }
                // (The heap view is a raw view of the card buffer from its start.)
                // With `CAIPI_CPU_PACK` asked for with no lock of the feed's and
                // no COM count, both shared by all translating threads.
                let kept = if crate::pack::on(crate::pack::Part::Draws) { crate::heapfeed::card_place() } else { None };
                let place = match kept {
                    Some((gpu, bytes)) => (bytes, gpu),
                    None => of(&crate::heapfeed::card_buffer()?.0),
                };
                (place, u64::from(units) * 16, DirectSource::Heap)
            }
            Constants::At(buffer, offset, true) => (of(&buffer), offset, DirectSource::Card),
            Constants::At(buffer, offset, false) => (of(&buffer), offset, DirectSource::Cpu),
            Constants::Copied(buffer, offset) => (of(&buffer), offset, DirectSource::Copied),
        };
        let end = u64::from(d.end);
        match direct_plan(source, width.saturating_sub(offset), size, d.end) {
            DirectPlan::InPlace => Some((gpu + offset, false)),
            // Read past what a list read: the view's bytes, then zeros up to `end`.
            DirectPlan::Padded { copy, on_card: false } => {
                once!("table constant view: its root SRV is read past what a list read, it is filled with zeros after");
                #[cfg(feature = "diagnostics")]
                crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::DIRECT_PADDED_FILLED, 1);
                let (gpu, to) = list.scratch(end)?;
                // SAFETY: `end` bytes of the list's scratch memory, which it holds until its reset.
                unsafe { std::ptr::write_bytes(to, 0, end as usize) };
                list.defer_fill(to, address as *const u8, copy as usize, crate::host::StepFrom::FillTable);
                Some((gpu, false))
            }
            // Bytes on the card, which title memory may not have yet: copied on the card.
            DirectPlan::Padded { copy, on_card: true } => {
                once!("table constant view: its root SRV is read past what a list read, it is copied on the card");
                #[cfg(feature = "diagnostics")]
                crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::DIRECT_PADDED_CARD, 1);
                let shadow = self.memo.find(address, u64::from(size), Asker::Constants)?;
                list.card_constants_padded(&shadow, address, copy, end).map(|gpu| (gpu, true))
            }
        }
    }

    /// The host address a root SRV at `address` is bound at
    /// ([`root_srv_at`]): of its bytes in a block the list handed out
    /// (`UploadBlock`: the block's bytes in this host list's upload memory,
    /// no copy of title memory, nothing to bring up to date), or in the
    /// title buffer's host copy, brought up to date and held by the list
    /// ([`refresh_root_srv`]); from the 16 bytes below for a shader that
    /// adds the rest (`caipi_shader::emit::USER_VIEW_BIAS`). None, for
    /// zeros: a null address, no host copy, or an address not on 16 bytes
    /// of a shader that adds nothing (its every read would be shifted).
    ///
    /// A root descriptor, not a view: the title binds a root SRV at every
    /// draw by its address alone, and a descriptor is that address in the
    /// host copy, with no slot taken and no view made for a bind. Nothing
    /// bounds the shader's reads; the copy reaches to its buffer's end.
    /// shortcut: a root view has no size; without the engine's
    /// (`crate::rootsize`) all that is left of its buffer is brought up to
    /// date. (Root views were taken as 1 MiB: 1,452 of the 2,021 mesh vertex
    /// streams of a cutscene frame reach further, and what lay past the
    /// first megabyte was never brought up to date - meshes without bodies,
    /// exploded triangles.)
    fn root_srv(&mut self, list: &HostList, address: u64, size: u64, biased: bool) -> Option<u64> {
        #[cfg(feature = "diagnostics")]
        let null = |why: u8| {
            crate::nullviews::path(crate::nullviews::PATH_ROOT);
            crate::nullviews::made_null(why);
        };
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::buffer_null;
        if crate::shadow::in_null_page(address) {
            return None;
        }
        let (gpu, offset) = if self.in_upload_block(address) {
            let Some((_, offset, gpu, _)) = self.upload_view(list, address) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return None;
            };
            (gpu, offset)
        } else {
            let Some(s) = self.memo.find_ref(address, 1, Asker::RootSrv) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return None;
            };
            refresh_root_srv(list, s, address, size, s.left(address));
            (s.gpu(address), s.offset(address))
        };
        match (biased, offset & 15) {
            (true, bias) => Some(gpu - bias),
            (false, 0) => Some(gpu),
            (false, _) => {
                once!(address = format_args!("{address:#x}"), "root SRV: not on 16 bytes, it reads zeros");
                #[cfg(feature = "diagnostics")]
                null(buffer_null::ROOT_OFF_16);
                None
            }
        }
    }

    /// `CAIPI_FAST_HEAP_TABLES=0` disables the early `(list.id(), heaps)` cache
    /// check in `heap_buffers` and `view_shifts` (default: on).
    #[inline]
    fn fast_heap_tables() -> bool {
        crate::perf_flags::fast_heap_tables()
    }

    /// For a shader that reads buffers through descriptors from tables or
    /// the view heap: the GPU address of the bound view heap's table of raw
    /// view shifts by host slot (`caipi_shader::emit::SLOT_SHIFTS`), held
    /// by `list`.
    fn view_shifts(&mut self, list: &HostList) -> Option<u64> {
        let id = list.id();
        if Self::fast_heap_tables()
            && self.heap_tables[1].0 == id
            && self.heap_tables[1].1 == self.heaps
            && self.heap_tables[1].2 != 0
        {
            return Some(self.heap_tables[1].2);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.shifts_gpu()?;
        let asked = (id, self.heaps, gpu);
        if self.heap_tables[1] == asked {
            return Some(gpu);
        }
        self.heap_tables[1] = asked;
        // The list may outlive the title's heap object, which owns the table.
        if let Some(buffer) = host.shifts_buffer()
            && list.first_use(buffer.as_raw() as usize)
        {
            list.keep(buffer);
        }
        Some(gpu)
    }

    /// For a shader that picks buffers from the view heap by an index it
    /// computes (SM 6.6 dynamic resources): the GPU address of the heap's
    /// table of element strides, with every buffer view of the heap given
    /// its host slot and its memory brought up to date when `list` is
    /// submitted. Tables tell us which views a draw reads; nothing tells
    /// us which of the heap's a computed index names, so all of them are
    /// made ready, once per list.
    /// shortcut: the buffers are read, not written: what such a shader
    /// writes through a picked unordered access view stays in the host
    /// copy. A list refreshes them where it first runs such a shader;
    /// title writes recorded later in the same list are not seen.
    fn heap_buffers(&mut self, list: &HostList) -> Option<u64> {
        let _zone = caipi_tracy::zone_fine!("draw: heap buffer views pass");
        let id = list.id();
        if Self::fast_heap_tables()
            && self.heap_tables[0].0 == id
            && self.heap_tables[0].1 == self.heaps
            && self.heap_tables[0].2 != 0
        {
            return Some(self.heap_tables[0].2);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        let asked = (id, self.heaps, gpu);
        if self.heap_tables[0] == asked {
            return Some(gpu);
        }
        self.heap_tables[0] = asked;
        // The sweep is once per list, but every bound table must live until
        // execution, including a second heap bound after the first sweep.
        if let Some(buffer) = host.strides_buffer() {
            list.keep(buffer);
        }
        // One key per list, as textures have: no title resource is there.
        const ONCE: usize = usize::MAX - 0x5e;
        if !list.first_use(ONCE) {
            return Some(gpu);
        }
        // The pass itself once per frame: per list it ran up to 51 times a
        // frame over 81,000 views and 4,100 host copies, 18 s of every
        // frame.
        // shortcut: what the title writes into such buffers between lists
        // of one frame is seen a frame late.
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        let frame = crate::frame::current();
        let prev = FRAME.load(Ordering::Relaxed);
        // Lighting-split worker lists defer the once-a-frame heap buffer pass
        // to another list once the previous frame's pass has run.
        if DEFER_HEAP_PASS.with(|d| d.get()) && prev != u64::MAX && prev >= frame.saturating_sub(1) {
            return Some(gpu);
        }
        if prev == frame || FRAME.swap(frame, Ordering::Relaxed) == frame {
            return Some(gpu);
        }
        let started = std::time::Instant::now();
        // Diagnostics: the pass is a phase of its own (`crate::vmcalls`).
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::HeapPass);
        // Per host heap: what each slot's buffer view reads, kept from pass
        // to pass ([`Picks`]; to look at all 83,000 slots takes 0.1 s at
        // best). A pass looks again at the slots something named since the
        // last one: the title wrote the slot (`HostHeap::buffer_changes`),
        // a release ended its view (`descriptor::ended_in`), or the host
        // copies of its memory changed (`descriptor::stage::changes_in`).
        // At a heap's first pass, and after more releases or changes than
        // their logs keep, it looks at all of them.
        let mut kept = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = kept
            .get_or_insert_with(Default::default)
            .entry(std::ptr::from_ref(host) as usize)
            .or_default();
        // The counts before anything is resolved: what this pass finds
        // shows every change and release up to them, and a later one names
        // its slots at the next pass.
        let seq = crate::descriptor::stage::seq();
        let ended = crate::descriptor::ended_count();
        let changes = crate::descriptor::stage::changes_in(picks.seq, seq);
        let entries = crate::descriptor::ended_in(picks.ended, ended);
        let mut slots = host.buffer_changes();
        let mut why = [0u64; 5];
        let all = match (picks.passes, changes, entries) {
            (1.., Some(changes), Some(entries)) => {
                let written = slots.len();
                for entry in entries {
                    slots.extend(picks.by_entry.range((entry, 0)..=(entry, u32::MAX)).map(|&(_, slot)| slot));
                }
                let released = slots.len();
                if !changes.is_empty() {
                    let changes = joined(changes);
                    picks.slots_meeting(&changes, &mut slots);
                }
                why[0] = written as u64;
                why[1] = (released - written) as u64;
                why[2] = (slots.len() - released) as u64;
                false
            }
            _ => {
                slots.extend(host.buffer_slots());
                slots.extend(picks.slots.keys().copied());
                true
            }
        };
        slots.sort_unstable();
        slots.dedup();
        if all {
            why[3] = slots.len() as u64;
        }
        picks.seq = seq;
        picks.ended = ended;
        picks.passes += 1;
        // In a diagnostics build, the sweep: a share of the heap's buffer
        // slots at every pass, named or not, so that each is looked at once
        // in `SWEEP_PASSES` passes. It checks the events above: a slot it
        // finds changed that none of them named is counted and said
        // (`HEAP_SWEEP_FOUND`), and brought up to date as a named one is.
        // (One run: none found in 45 reports, 16,000 slots swept a frame.)
        // Without it a slot is looked at when an event names it, and at no
        // other time.
        #[cfg(feature = "diagnostics")]
        let named = slots.len();
        #[cfg(feature = "diagnostics")]
        if !all {
            let share = host.buffer_slot_count().div_ceil(SWEEP_PASSES);
            let swept = host.buffer_slots_from(picks.cursor, share);
            picks.cursor = match swept.last() {
                Some(&last) if swept.len() == share => last.saturating_add(1),
                _ => 0,
            };
            for slot in swept {
                if slots[..named].binary_search(&slot).is_err() {
                    slots.push(slot);
                }
            }
            why[4] = (slots.len() - named) as u64;
        }
        for (count, n) in HEAP_PASS_WHY.iter().zip(why) {
            count.fetch_add(n, Ordering::Relaxed);
        }
        // Whether the device was there before the pass: a view that removes
        // it is named below.
        static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let mut alive = !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none();
        // How often the device is asked after (some 2 us each).
        const ALIVE_EVERY: usize = 256;
        let mut same = 0u64;
        for (n, &index) in slots.iter().enumerate() {
            #[cfg(feature = "diagnostics")]
            let _before = picks.take(index);
            // For a slot of the sweep's share: whether the title wrote it
            // since the pass began, and the counts now. Taken before the
            // look, which may make a copy itself.
            #[cfg(feature = "diagnostics")]
            let swept = (n >= named)
                .then(|| (host.buffer_changed(index), crate::descriptor::stage::seq(), crate::descriptor::ended_count()));
            let handle = heap.handle(index);
            let view = handle.and_then(|handle| host.mirror(index, handle, true));
            let now = match (&view, handle) {
                (Some(view), Some(handle)) => {
                    // Every so many views while the device lives.
                    if alive
                        && n % ALIVE_EVERY == ALIVE_EVERY - 1
                        && let Some(why) = crate::descriptor::host::device_removed()
                    {
                        alive = false;
                        GONE.store(true, Ordering::Relaxed);
                        let last: Vec<String> = slots[n + 1 - ALIVE_EVERY..=n]
                            .iter()
                            .filter_map(|&i| crate::descriptor::view(heap.handle(i)?).map(|v| format!("{i}: {v:?}")))
                            .map(|s| s.chars().take(200).collect())
                            .collect();
                        tracing::error!(why, slot = index, "host device: removed while buffer views of the heap were made; one of: {last:#?}");
                        crate::host::log_removal_context();
                    }
                    // The copy the slot shows (`buffer_copy`), not the one
                    // the view's range alone would find.
                    crate::descriptor::host::buffer_copy_watched(view).map(|(found, watch)| {
                        let copy = found.map(|((shadow, address, len), _)| {
                            #[cfg(feature = "diagnostics")]
                            if host.shows(index, &shadow.buffer) == Some(false) {
                                HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
                            }
                            (shadow.shared(), address, address + len)
                        });
                        Picked { copy, watch, entry: crate::descriptor::entry_at(handle) }
                    })
                }
                _ => None,
            };
            #[cfg(feature = "diagnostics")]
            if let Some((written, seq_then, ended_then)) = swept
                && let before = &_before
                && let Some(what) = Picks::unheard(before.as_ref(), view.is_some(), now.as_ref())
                && !written
            {
                // Named since the pass began, for the next pass: by a
                // change of the copies of its memory, or by a release that
                // ended its view. (A log that lost some counts as naming.)
                let watches = [before.as_ref().map(|p| p.watch), now.as_ref().map(|p| p.watch)];
                let changed = crate::descriptor::stage::changes_in(seq, seq_then).is_none_or(|told| {
                    let told = joined(told);
                    watches.iter().flatten().any(|watch| meets(&told, *watch))
                });
                let released = crate::descriptor::ended_in(ended, ended_then).is_none_or(|gone| {
                    before.as_ref().and_then(|p| p.entry).is_some_and(|entry| gone.contains(&entry))
                });
                if !changed && !released {
                    HEAP_SWEEP_FOUND[what].fetch_add(1, Ordering::Relaxed);
                    static SAID: AtomicU64 = AtomicU64::new(0);
                    if SAID.fetch_add(1, Ordering::Relaxed) < 32 {
                        const WHAT: [&str; 5] = [
                            "its view had ended",
                            "its memory has no copy any more",
                            "its memory has a copy where it had none",
                            "its memory has another copy",
                            "its view reads another range of the same copy",
                        ];
                        let text: String =
                            view.as_ref().map(|v| format!("{v:?}")).unwrap_or_default().chars().take(200).collect();
                        tracing::warn!(
                            slot = index,
                            found = WHAT[what],
                            watched = ?before.as_ref().map(|p| format!("{:#x}..{:#x}", p.watch.0, p.watch.1)),
                            entry = ?before.as_ref().and_then(|p| p.entry),
                            view = %text,
                            "buffer views picked by index: the sweep found a slot changed that no event had named (the \
                             first 32 are said)"
                        );
                    }
                }
            }
            // As it was (the title writes many slots anew with the view they
            // had): nothing kept of it to change.
            #[cfg(not(feature = "diagnostics"))]
            {
                if picks.same(index, now.as_ref()) {
                    same += 1;
                    continue;
                }
                picks.take(index);
            }
            if let Some(now) = now {
                picks.put(index, now);
            }
        }
        // Per host copy, the span its picked views cover ([`Picks`]' own).
        let views = picks.views;
        let remade = picks.dirty.count_ones();
        let (held, before) = picks.published();
        drop(kept);
        drop(before);
        // The copies a list only holds, all at once; of their buffer objects,
        // those with a write lock open noted, as each one's ask would.
        list.hold_copies(&held);
        for object in held.chunks.iter().flat_map(|part| part.objects.iter()) {
            if object.lock_open() {
                list.note_open_use(object);
            }
        }
        // Memory that is not write-watched is copied whole by every refresh.
        // It was once refreshed only every 120 frames (unmapped pages read
        // one by one cost 14 GB a frame in one run, before they were
        // remembered): streamed geometry then drew from stale buffers, and
        // the garbage ended runs (the card stopped answering 14-90 frames
        // into the opening cutscene; with every frame it ran on). The pass
        // costs some 30 ms a frame this way.
        static WHOLE: std::sync::Mutex<Option<crate::host::FastMap<usize, u64>>> = std::sync::Mutex::new(None);
        let mut whole = WHOLE.lock().unwrap_or_else(|e| e.into_inner());
        let whole = whole.get_or_insert_with(Default::default);
        for (shadow, from, to) in held.chunks.iter().flat_map(|part| part.rest.iter()) {
            if shadow.unwatched() {
                // By the copy's number: a copy made where one let go was
                // (`shadow::let_go_idle`) has never been refreshed.
                let key = shadow.id() as usize;
                // At most one whole refresh of it a frame.
                const EVERY: u64 = 1;
                match whole.get(&key) {
                    Some(&last) if frame < last + EVERY => continue,
                    _ => {
                        whole.insert(key, frame);
                    }
                }
            }
            shadow.refresh(list, *from, to - from, Ask::sized(Who::HeapViews, to - from));
        }
        HEAP_PASS_VIEWS[0].fetch_add(slots.len() as u64, Ordering::Relaxed);
        HEAP_PASS_VIEWS[1].fetch_add(held.copies as u64, Ordering::Relaxed);
        HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed);
        let micros = started.elapsed().as_micros() as u64;
        HEAP_BUFFER_MICROS.fetch_add(micros, Ordering::Relaxed);
        heap_pass_said([slots.len() as u64, same, u64::from(remade), micros], held.copies);
        static LOGGED: AtomicU64 = AtomicU64::new(0);
        // The first pass and every growth of the set by half.
        let seen = LOGGED.load(Ordering::Relaxed);
        if u64::from(views) > seen + seen / 2 {
            LOGGED.store(u64::from(views), Ordering::Relaxed);
            tracing::debug!(
                slots = slots.len(),
                views,
                copies = held.copies,
                ms = started.elapsed().as_millis(),
                "buffer views picked by index: those of the heap made ready"
            );
        }
        Some(gpu)
    }

    /// For the frame listing, after a dropped dispatch's line: its group
    /// counts and the compute root arguments it was recorded with (root
    /// constants as hex dwords, root views with the title buffer they
    /// point into). A program that does not translate has no bindings to
    /// list; these say which memory it would have read and written.
    #[cfg(feature = "diagnostics")]
    fn list_dropped_roots(&self, groups: [u32; 3]) {
        crate::capture::op(0, || {
            use std::fmt::Write;
            let [x, y, z] = groups;
            let mut text = format!("  its roots ({x}x{y}x{z}):");
            for (slot, root) in self.compute.iter().enumerate() {
                match root {
                    Root::None => {}
                    Root::Table(a) => {
                        let _ = write!(text, " {slot}=table {a:#x}");
                    }
                    Root::Constants(v) => {
                        let _ = write!(text, " {slot}=constants {:x?}", &v[..v.len().min(48)]);
                    }
                    Root::View(a, size) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
                        if *size != 0 {
                            let _ = write!(text, " of {size} bytes");
                        }
                        match crate::shadow::extent(*a) {
                            Some((start, len)) => {
                                let _ = write!(text, " in buffer {start:#x}+{len:#x}");
                            }
                            None => text.push_str(" in no buffer"),
                        }
                    }
                }
            }
            text
        });
    }

    /// Diagnostics: a draw, dispatch or indirect execution was recorded
    /// into `list` (`compute`: with the compute roots). Its unordered access
    /// views ([`State::view_keys`]) are compared with those bound earlier in
    /// the host list (`crate::barriers` counts):
    /// - `indirect`, an indirect execution of the title's record: `None`
    ///   when clamped, else the record's range. As
    ///   [`crate::barriers::Execution`] has it: the record in a view bound
    ///   earlier in the list, and
    ///   whether a title barrier ordering execute-indirect stands after the
    ///   last such bind; or bound nowhere earlier in it.
    /// - Whether a command that may store bound one of the views earlier in
    ///   the list with no barrier call since: on the host nothing orders the
    ///   two (texture transitions the layer records at binds are not
    ///   counted as barrier calls: an upper bound).
    #[cfg(feature = "diagnostics")]
    fn note_views(&mut self, list: &HostList, compute: bool, indirect: Option<Option<(u64, u64)>>) {
        let (calls, ordering) = crate::barriers::epochs(list);
        let id = list.id();
        let mut views = std::mem::take(&mut self.views);
        if views.list != id {
            views.bound.clear();
            views.indirect = false;
            views.list = id;
        }
        views.keys.clear();
        let stores = self.view_keys(compute, &mut views.keys);
        if let Some(record) = indirect {
            use crate::barriers::Execution;
            let first = !std::mem::replace(&mut views.indirect, true);
            let e = match record {
                None => Execution::Clamped,
                Some((at, len)) => {
                    let r = ViewKey::Range(at, at.saturating_add(len.max(1)));
                    match views.bound.iter().filter(|b| b.key.meets(&r)).map(|b| b.ordering).max() {
                        Some(last) => Execution::Bound(last < ordering),
                        None => Execution::Elsewhere,
                    }
                }
            };
            crate::barriers::execution(e, first);
        }
        if views.keys.iter().any(|k| views.bound.iter().any(|b| b.stored == Some(calls) && b.key.meets(k))) {
            crate::barriers::unordered(indirect.is_some());
        }
        let Views { bound, keys, .. } = &mut views;
        for k in keys.iter() {
            match bound.iter_mut().find(|b| b.key == *k) {
                Some(b) => {
                    b.ordering = ordering;
                    if stores {
                        b.stored = Some(calls);
                    }
                }
                None => bound.push(Bound { key: *k, ordering, stored: stores.then_some(calls) }),
            }
        }
        self.views = views;
    }

    /// Frame generation on the title's own TAA2 (`taafg`): before the
    /// resolve dispatch, hands the textures it reads to `taafg`, which picks
    /// depth and motion vectors among them.
    pub(crate) fn fg_taa(&self, key: This, list: &HostList) {
        if !crate::taafg::armed() || !crate::pipeline::is_taa_resolve(self.pipeline as This) {
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return;
        };
        let roots = self.roots_ref(true);
        let (mut textures, mut placed) = (Vec::new(), 0usize);
        for stage in &p.stages {
            for u in stage.translated().used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Srv) {
                let Some(&Root::Table(table)) = roots.get(usize::from(u.slot)) else {
                    continue;
                };
                match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                    Some(View::Shader(r, _)) => textures.push(r as This),
                    Some(View::Placed(false, ..)) => placed += 1,
                    _ => {}
                }
            }
        }
        crate::taafg::before_dispatch(key, list, &textures, placed);
    }

    /// Diagnostics: the unordered access views the bound pipeline's stages
    /// name, into `keys`: root views by the title's address and the size
    /// its setter stored (4 bytes when none), the first view of each table
    /// entry the program reads as unordered access (buffers by the range
    /// they view, textures by resource); the layer's own slots and the views
    /// a program picks from the heap by index are not seen. Whether a stage
    /// may store.
    #[cfg(feature = "diagnostics")]
    fn view_keys(&self, compute: bool, keys: &mut Vec<ViewKey>) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let roots = self.roots_ref(compute);
        let mut stores = false;
        for stage in &p.stages {
            let t = stage.translated();
            stores |= t.stores || t.stores_images;
            for &(slot, _) in &stage.root_uavs {
                if slot >= caipi_shader::emit::sites::SLOT_RTAS {
                    continue;
                }
                if let Some(&Root::View(address, size)) = roots.get(usize::from(slot)) {
                    keys.push(ViewKey::Range(address, address.saturating_add(size.max(4))));
                }
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Uav) {
                let Some(&Root::Table(table)) = roots.get(usize::from(u.slot)) else {
                    continue;
                };
                let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) else {
                    continue;
                };
                let key = match (crate::descriptor::host::buffer_range(&view), &view) {
                    (Some((at, len)), _) => ViewKey::Range(at, at.saturating_add(len.max(1))),
                    (None, View::Unordered(r, _, desc)) => match crate::resource::buffer_bytes(*r as This) {
                        Some((base, size)) if desc.is_none() => {
                            ViewKey::Range(base as u64, (base as u64).saturating_add(size.max(1)))
                        }
                        _ => ViewKey::Texture(*r),
                    },
                    (None, View::Placed(true, _, desc)) => {
                        ViewKey::Texture((u64::from(desc[10]) | u64::from(desc[11]) << 32) as usize)
                    }
                    _ => continue,
                };
                keys.push(key);
            }
        }
        stores
    }

    /// Runs a dispatch on the host. `threads`: x, y and z count threads
    /// (`DispatchX` with the hardware's `USE_THREAD_DIMENSIONS`), else
    /// thread groups.
    pub(crate) fn dispatch(&mut self, list: &HostList, x: u32, y: u32, z: u32, threads: bool) {
        if crate::pipeline::is_skipped(self.pipeline as This) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return;
        }
        // A dispatch of a pass left out of this frame (`crate::halfrate`).
        if crate::halfrate::on() && crate::halfrate::dispatch(self.pipeline as This, |out| self.written(out)) {
            return;
        }
        // The console's structure builder never runs (`crate::bvh`): reached only with its
        // calls not hooked.
        if crate::pipeline::is_builder(self.pipeline as This) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            once!("ray-tracing structure builder: a stage of the console's is dispatched (its calls are not hooked), not run");
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_why_of(
                self.pipeline as This,
                "a stage of the console's ray-tracing structure builder, which never runs".to_owned(),
            );
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            once!(
                pipeline = format_args!("{:#x}", self.pipeline),
                "dispatch: dropped, no host pipeline"
            );
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                self.list_dropped_roots([x, y, z]);
            }
            return;
        };
        if !p.compute {
            once!("dispatch: dropped, with a graphics pipeline");
            return;
        }
        if crate::inspector::has_skips() && crate::inspector::should_skip(p) {
            return;
        }
        // Raw shadows skip redundant blur/dilate passes before binding (`crate::raw_shadows`).
        if crate::raw_shadows::armed() && self.raw_chains.skip_pipeline(p) {
            return;
        }
        self.note_hair_tables(p);
        // Copies into depth textures' twins that wait for this command: recorded now but for
        // what the title's depth copy overwrites whole (`crate::twinsync`; off, one load).
        if list.twin_copies.waits() {
            let groups = if threads { groups_of(p, [x, y, z]) } else { [x, y, z] };
            crate::twinsync::before_dispatch(list, p, self.depth_copy_over(p, groups));
        }
        crate::twinsync::dispatched(list, p);
        if !self.bind(list, p, true) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            return;
        }
        crate::twinsync::overwritten(list);
        // Ray Reconstruction's camera (`crate::rr`; off, one atomic load).
        if crate::rr::watching() {
            self.observe_rr_dispatch(p);
        }
        let asked = [x, y, z];
        let [x, y, z] = if threads { groups_of(p, asked) } else { asked };
        // What its constants repeat (`crate::bakestat`; off, one load).
        if crate::bakestat::on() {
            self.note_bake(p, [x, y, z]);
        }
        // The card's time by program (`CAIPI_CARD_TIMES`; off, one load).
        crate::cardzones::sized(list, [x, y, z], p.stages.first().and_then(|s| s.translated().threads));
        #[cfg(feature = "diagnostics")]
        if threads {
            let all = |n: [u32; 3]| n.iter().map(|n| u64::from(*n)).product();
            crate::list::note_dispatch_x(all(asked), all([x, y, z]));
        }
        // A title barrier held for the list's next command: left out before
        // a listed program, else recorded now (`crate::relax`; off, one load).
        crate::relax::before_dispatch(list, p, None);
        // Intel Arc: the exposure histograms' sums wait for their clear;
        // elsewhere one load.
        if let Some(stage) = p.stages.first() {
            crate::barriers::exposure_wait(list, &stage.shader.hash);
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("dispatch {x}x{y}x{z}"), true));
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("dispatch"));
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, true, || format!("dispatch {x}x{y}x{z}"));
        // The barrier census (`CAIPI_BARRIER_AUDIT=2`; off, one load).
        self.census(list, true, false, &[]);
        if crate::inspector::capturing_draws() {
            crate::inspector::record_call("dispatch", p, x, y, z, 0, false, 0, String::new(), String::new());
        }
        match group_base(p) {
            Some((param, dword)) if x > crate::indirect::PART => {
                // More than the host runs in one dimension: in parts.
                // SAFETY: an open list with everything set; the parameter
                // and dword are the pipeline's.
                unsafe {
                    let mut base = 0;
                    while base < x {
                        list.list.SetComputeRoot32BitConstant(param, base, dword);
                        list.list.Dispatch((x - base).min(crate::indirect::PART), y, z);
                        base += crate::indirect::PART;
                    }
                    list.list.SetComputeRoot32BitConstant(param, 0, dword);
                }
                self.sent.forget(true, param);
            }
            // SAFETY: an open list with everything set.
            _ => unsafe { list.list.Dispatch(x, y, z) },
        }
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, true, None);
        crate::switches::compute(&list.list7);
        count_dispatched();
        if let Some(stage) = p.stages.first() {
            self.ambient_after(list, stage.shader.ambient_role(), stage.translated());
        }
    }

    /// With the pass recorder on (`crate::passrec`), before an execution of
    /// the bound pipeline (`what`: the command as recorded): what it reads
    /// is recorded, and what [`crate::passrec::after`] copies of what it
    /// writes.
    #[cfg(feature = "diagnostics")]
    fn record_before(&self, list: &HostList, compute: bool, what: impl FnOnce() -> String) -> Option<crate::passrec::Token> {
        if !crate::passrec::on() {
            return None;
        }
        let p = crate::pipeline::host_pipeline(self.pipeline as This)?;
        let (targets, depth): (&[usize], _) =
            if compute { (&[], None) } else { (&self.targets, Some((self.depth, self.depth_state != DEPTH_READ))) };
        crate::passrec::before(list, p, what, || self.record_views(p, compute), targets, depth)
    }

    /// The views the tables of `p`'s stages name, as the title's records
    /// have them now: each table's entries the stage names and those it
    /// picks by a root constant (a range of several views is named by its
    /// first; a view the program reaches by a heap index it computes is not
    /// here).
    #[cfg(feature = "diagnostics")]
    fn record_views(&self, p: &HostPipeline, compute: bool) -> Vec<crate::passrec::Named> {
        let roots = self.roots_ref(compute);
        let mut out = Vec::new();
        for stage in &p.stages {
            for table_plan in &stage.plan.tables {
                let Some(&Root::Table(table)) = roots.get(usize::from(table_plan.slot)) else {
                    continue;
                };
                let mut entries: Vec<u32> = table_plan
                    .named
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| n.is_some())
                    .map(|(k, _)| k as u32)
                    .collect();
                for index in &table_plan.indexed {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    entries.push(index.byte_offset.wrapping_add(constant << index.shift) / 32);
                }
                entries.sort_unstable();
                entries.dedup();
                for k in entries.into_iter().filter(|&k| k < LIST_MOST) {
                    if let Some(view) = crate::descriptor::view(table + u64::from(k) * 32) {
                        out.push(crate::passrec::Named { stage: stage.shader.stage, slot: table_plan.slot, entry: k, view });
                    }
                }
            }
        }
        out
    }

    /// Before a draw in a frame whose targets are dumped: the grid of
    /// pixels of its first target (`capture::probe_cells`), read now or as
    /// the draw before it on this list left it. With the draw's line in the
    /// frame's operations, for [`State::cells_after`].
    #[cfg(feature = "diagnostics")]
    fn cells_before(&self, list: &HostList) -> Option<(u64, usize, u64)> {
        let target = *self.targets.first()?;
        let texture = crate::resource::host_made(target as This)?;
        let (on, of, slot) = CELLS_READ.with(std::cell::Cell::get);
        let before = if on == std::ptr::from_ref(list) as usize && of == target {
            slot
        } else {
            crate::capture::probe_cells(&list.list, texture)?
        };
        Some((crate::capture::last_op(), target, before))
    }

    /// After the draw [`State::cells_before`] was called for: reads the
    /// grid again and notes the two for the frame's `frame-<n>-cells.txt`.
    #[cfg(feature = "diagnostics")]
    fn cells_after(&self, list: &HostList, before: Option<(u64, usize, u64)>) {
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        let Some((op, target, before)) = before else { return };
        let Some(texture) = crate::resource::host_made(target as This) else { return };
        let Some(after) = crate::capture::probe_cells(&list.list, texture) else { return };
        crate::capture::cells_of_draw(op, target, before, after);
        CELLS_READ.with(|c| c.set((std::ptr::from_ref(list) as usize, target, after)));
    }

    /// With `CAIPI_DUMP_DRAW_BYTES`, in a frame whose targets are dumped,
    /// after the draw's line in the frame's operations and before the draw:
    /// for each stage whose hash the switch names, the views its program
    /// reads, with where the host holds each one's bytes, to
    /// `capture::draw_bytes` (`frame-<n>-bytes.txt`).
    ///
    /// `arguments`: an indirect execution's record, read with the first
    /// named stage. Of a dispatch only that is read.
    #[cfg(feature = "diagnostics")]
    fn draw_bytes(&self, list: &HostList, arguments: Option<crate::capture::ByteView>) {
        let Some(wanted) = crate::capture::bytes_wanted() else { return };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else { return };
        let mut arguments = arguments;
        // (The draw's line: the dump's own wait adds one.)
        let op = crate::capture::last_op();
        for stage in &p.stages {
            let hash = stage.shader.hash.to_ascii_lowercase();
            let mut entries = wanted.iter().filter(|w| hash.starts_with(w.hash.as_str())).peekable();
            if entries.peek().is_none() {
                continue;
            }
            let follows: Vec<&crate::capture::Follow> = entries.flat_map(|w| &w.follows).collect();
            let (notes, mut views) = if p.compute {
                (vec!["a dispatch: only its arguments are read".to_owned()], Vec::new())
            } else {
                self.bytes_of(stage, &follows)
            };
            if let Some(arguments) = arguments.take() {
                views.insert(0, arguments);
            }
            crate::capture::draw_bytes(list, op, stage.shader.hash.clone(), notes, views);
        }
    }

    /// [`State::draw_bytes`] for one stage of a draw: lines for what is not
    /// read, and the views to read (each with its name in the op record,
    /// its title address, and the host buffer and offset holding its bytes
    /// as the bind found them, or why none is read). Then, per follow, the
    /// source's word and the target's bytes at the offset it gives, or the
    /// bytes of the view its heap pick names.
    #[cfg(feature = "diagnostics")]
    fn bytes_of(
        &self,
        stage: &crate::pipeline::host::Stage,
        follows: &[&crate::capture::Follow],
    ) -> (Vec<String>, Vec<crate::capture::ByteView>) {
        use crate::capture::ByteView;
        // The host buffer, the offset in it, what it is, and the bytes of
        // it from there that hold the view's memory; or why none is read.
        type Host = Result<(ID3D12Resource, u64, String, u64), String>;
        let t = stage.translated();
        let mut notes = Vec::new();
        if t.host.root_srvs.contains(&caipi_shader::emit::SLOT_MEMORY) {
            notes.push("reads title memory by address too: those reads are not listed".to_owned());
        }
        if t.host.root_srvs.contains(&caipi_shader::emit::SLOT_STRIDES) {
            notes.push("picks buffers from the view heap by index too: only those user data names are listed".to_owned());
        }
        // A host copy at a title address: its buffer and the address's
        // offset there.
        let copy_at = |s: &crate::shadow::Shadow, address: u64| -> (ID3D12Resource, u64, String, u64) {
            let what = format!("copy {} {}", s.id(), s.placement());
            (s.buffer.clone(), s.offset(address), what, s.left(address))
        };
        // A buffer view's host bytes: the copy the slot's making finds.
        let buffer_view = |view: &View| -> Option<(u64, u64, Host)> {
            let (address, len) = crate::descriptor::host::buffer_range(view)?;
            let host = match crate::descriptor::host::buffer_copy(view) {
                Some((s, a, _)) => Ok(copy_at(&s, a)),
                None if len == 0 => Err("an empty view".to_owned()),
                None => Err("no host copy".to_owned()),
            };
            Some((address, len, host))
        };
        // (name, title address, view bytes if known, host)
        let mut base: Vec<(String, u64, Option<u64>, Host)> = Vec::new();
        for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav")] {
            for &(slot, _) in views {
                if slot >= caipi_shader::emit::sites::SLOT_RTAS || caipi_shader::emit::is_direct_constant_slot(slot) {
                    continue;
                }
                let name = format!("root{slot} {what}");
                let Some(&Root::View(address, size)) = self.roots_ref(false).get(usize::from(slot)) else {
                    notes.push(format!("{name}: not set"));
                    continue;
                };
                if crate::shadow::in_null_page(address) {
                    notes.push(format!("{name} {address:#x}: a null address (a buffer of zeros)"));
                    continue;
                }
                let block = self
                    .upload_blocks
                    .iter()
                    .find(|b| b.start <= address && address - b.start < b.len);
                let host: Host = match block {
                    // A view inside a block the list handed out: the
                    // block's bytes in the list's upload memory.
                    Some(UploadBlock { start, len, copy: Some((buffer, offset, gpu)) })
                        if what != "uav" && (what == "srv" || (gpu + address - start) % 256 == 0) =>
                    {
                        let into = address - start;
                        Ok((buffer.clone(), offset + into, "list upload block".to_owned(), len - into))
                    }
                    Some(UploadBlock { copy: None, .. }) if what != "uav" => {
                        Err("in a list upload block not yet copied".to_owned())
                    }
                    _ => match crate::shadow::find(address, 1) {
                        None => Err("no host copy".to_owned()),
                        // A root constant view not on 256 bytes of a copy
                        // the GPU does not own: filled in scratch (`root_view`).
                        Some(s) if what == "cbv" && s.gpu(address) % 256 != 0 && !s.owned() => Err(
                            "constants not on 256 bytes of their copy: filled from title memory into list scratch at \
                             submission"
                                .to_owned(),
                        ),
                        Some(s) => Ok(copy_at(&s, address)),
                    },
                };
                base.push((name, address, (size != 0).then_some(size), host));
            }
        }
        for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let kind = format!("{:?}", u.kind).to_ascii_lowercase();
            let name = format!("s{}+{} {kind}", u.slot, u.table_offset_dwords);
            let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                notes.push(format!("{name}: table not set"));
                continue;
            };
            match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                None => notes.push(format!("{name}: no view in the title's slot")),
                Some(View::Constant(address, size)) => {
                    let len = u64::from(size);
                    let on_card = crate::shadow::find(address, len).filter(|s| {
                        let (a, end) = (address as usize, (address + len) as usize);
                        (crate::host::late()
                            && crate::host::flights_write(a, end)
                            && !s.writes_stay()
                            && crate::host::flights_write_only(s, a, end))
                            || ((crate::regions::owned(a, size as usize) || crate::pieces::holds(address, len))
                                && s.owned())
                    });
                    let host = match on_card {
                        // Copied on the card from its host copy, on the list.
                        Some(s) => Ok(copy_at(&s, address)),
                        None => Err("constants: filled from title memory into list scratch at submission".to_owned()),
                    };
                    base.push((name, address, Some(len), host));
                }
                Some(view) => {
                    if let Some((address, len, host)) = buffer_view(&view) {
                        base.push((name, address, Some(len), host));
                    }
                }
            }
        }
        // User data that names a slot of the view heap holding a buffer
        // view (as the op record reads them).
        let heap = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This));
        for u in &t.host.user_data {
            if let RootType::Other(_) = u.root {
                continue;
            }
            let v = self.user_value(false, u.slot, u.root, u.dword);
            let index = if u.root == RootType::Table { v / 32 } else { v };
            let Some(view) = heap.and_then(|h| h.handle(index)).and_then(crate::descriptor::view) else {
                continue;
            };
            if let Some((address, len, host)) = buffer_view(&view) {
                base.push((format!("u{} heap slot {index}", u.index), address, Some(len), host));
            }
        }
        // The host side of the bytes `by` past a view's first.
        let shift = |host: &Host, by: u64| -> Host {
            match host.clone()? {
                (_, _, what, left) if by >= left => Err(format!("{what}: {by:#x} is past the bytes it holds ({left:#x})")),
                (buffer, offset, what, left) => Ok((buffer, offset + by, what, left - by)),
            }
        };
        let mut views: Vec<ByteView> = base
            .iter()
            .map(|(name, address, len, host)| ByteView {
                label: name.clone(),
                address: *address,
                // A view of unknown length: its first 128 bytes.
                len: len.unwrap_or(128).min(crate::capture::BYTES_SLOT),
                note: len.map(|l| format!("view {l:#x}")).unwrap_or_default(),
                host: host.clone(),
            })
            .collect();
        let named = |n: &str| base.iter().find(|b| b.0.split(' ').next() == Some(n));
        // `len` bytes of a view from byte `by`, in pieces of what one read
        // holds.
        let pieces = |views: &mut Vec<ByteView>, label: &str, note: String, address: u64, host: &Host, by: u64, len: u64| {
            const PIECE: u64 = 128;
            for at in (0..len).step_by(PIECE as usize) {
                views.push(ByteView {
                    label: if at == 0 { label.to_owned() } else { format!("{label} +{at:#x}") },
                    address: address.wrapping_add(by + at),
                    len: (len - at).min(PIECE),
                    note: if at == 0 { note.clone() } else { String::new() },
                    host: shift(host, by + at),
                });
            }
        };
        for f in follows {
            if let Some(pick) = &f.pick {
                let spec = format!("heap@{}", f.source);
                let Some(u) = t
                    .host
                    .user_data
                    .iter()
                    .find(|u| u.index == pick.user && !matches!(u.root, RootType::Other(_)))
                else {
                    notes.push(format!("{spec}: the program has no such user data"));
                    continue;
                };
                let v = u64::from(self.user_value(false, u.slot, u.root, u.dword));
                let slot = v & pick.slot_mask;
                let picked = heap
                    .and_then(|h| h.handle(slot as u32))
                    .and_then(crate::descriptor::view)
                    .and_then(|view| buffer_view(&view));
                let Some((address, len, host)) = picked else {
                    notes.push(format!("{spec}: value {v:#x}, heap slot {slot} holds no buffer view"));
                    continue;
                };
                let by = ((v >> pick.shift) & pick.element_mask).wrapping_mul(f.scale);
                let note = format!(
                    "value {v:#x}: heap slot {slot}, view {address:#x} of {len:#x} bytes, from byte {by:#x}{}",
                    if by >= len { ", past its end" } else { "" }
                );
                pieces(&mut views, &spec, note, address, &host, by, f.len);
                continue;
            }
            let mut spec = format!("{}@{}.{}", f.target, f.source, f.word);
            if f.shift != 0 {
                spec.push_str(&format!(">>{}", f.shift));
            }
            if f.mask != u64::from(u32::MAX) {
                spec.push_str(&format!("&{}", f.mask));
            }
            spec.push_str(&format!("*{}", f.scale));
            if f.count != 1 {
                spec.push_str(&format!("^{}/{}", f.count, f.stride));
            }
            let Some(source) = named(&f.source) else {
                notes.push(format!("{spec}: the program reads no such view"));
                continue;
            };
            // `None`: the heap slot the value names (`slot@`).
            let target = if f.target == "slot" {
                None
            } else {
                let Some(target) = named(&f.target) else {
                    notes.push(format!("{spec}: the program reads no such view"));
                    continue;
                };
                Some(target)
            };
            // Per heap slot named, the elements that name it.
            let mut slots: std::collections::BTreeMap<u64, Vec<u64>> = std::collections::BTreeMap::new();
            let (mut spent, mut unreadable) = (0u64, 0u64);
            for e in 0..f.count {
                let at = e * f.stride + f.word * 4;
                let past = source.2.is_some_and(|l| at + 4 > l);
                if past && f.count > 1 {
                    notes.push(format!("{spec}: element {e} on is past the source view's end"));
                    break;
                }
                if f.count == 1 && target.is_some() {
                    views.push(ByteView {
                        label: format!("{} word {}", f.source, f.word),
                        address: source.1 + at,
                        len: 4,
                        note: if past { "past the view's end".to_owned() } else { String::new() },
                        host: shift(&source.3, at),
                    });
                }
                let mut word = [0u8; 4];
                if !crate::host::read_title((source.1 + at) as *const u8, &mut word) {
                    unreadable += 1;
                    continue;
                }
                let word = u64::from(u32::from_le_bytes(word));
                let by = ((word >> f.shift) & f.mask).wrapping_mul(f.scale);
                let Some(target) = target else {
                    slots.entry(by).or_default().push(e);
                    continue;
                };
                if spent + f.len > crate::capture::FOLLOW_MOST {
                    notes.push(format!("{spec}: elements from {e} on not read (more than the bytes one follow reads)"));
                    break;
                }
                spent += f.len;
                let note = format!(
                    "word {word:#x} -> {by:#x} into the view{}",
                    if target.2.is_some_and(|l| by >= l) { ", past its end" } else { "" }
                );
                let label = if f.count == 1 {
                    format!("{}@{}.{}", f.target, f.source, f.word)
                } else {
                    format!("{}@{}.{}[{e}]", f.target, f.source, f.word)
                };
                pieces(&mut views, &label, note, target.1, &target.3, by, f.len);
            }
            if unreadable > 0 {
                notes.push(format!("{spec}: the source's word is unreadable in {unreadable} element(s)"));
            }
            let view_heap = self
                .heaps
                .iter()
                .filter(|&&h| h != 0)
                .map(|&h| crate::descriptor::heap(h as This))
                .find(|h| !h.samplers());
            for (index, elements) in &slots {
                let mut named_by: Vec<String> = elements.iter().take(8).map(u64::to_string).collect();
                if elements.len() > 8 {
                    named_by.push(format!("and {} more", elements.len() - 8));
                }
                let what = match (u32::try_from(*index), view_heap) {
                    (Err(_), _) => "past any heap".to_owned(),
                    (_, None) => "no view heap set".to_owned(),
                    (Ok(index), Some(h)) => match h.host() {
                        Some(host) => host.describe_pick(index, h.handle(index)),
                        None => "the view heap has no host heap".to_owned(),
                    },
                };
                notes.push(format!(
                    "{spec}: heap slot {index} (named by {} element(s): {}): {what}",
                    elements.len(),
                    named_by.join(" ")
                ));
            }
        }
        (notes, views)
    }

    /// What a draw or dispatch runs, for the device-removed report of a
    /// build without diagnostics (`HostList::note_program`): its kind and
    /// the pipeline, whose name is its programs'.
    #[cfg(not(feature = "diagnostics"))]
    fn program_text(&self, kind: &str) -> String {
        match crate::pipeline::host_pipeline(self.pipeline as This) {
            Some(p) => format!("{kind} {}", p.name),
            None => kind.to_owned(),
        }
    }

    /// What a draw or dispatch runs, for the device-removed report
    /// (diagnostics): the pipeline, then per stage the user data it gets
    /// (with the view at that heap index, if one is), the host addresses
    /// of its root views and the views its tables name.
    #[cfg(feature = "diagnostics")]
    fn op_text(&self, kind: String, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return kind;
        };
        let mut text = format!("{kind} {}", p.name);
        // What it draws into (a dispatch writes through its views below).
        if !compute {
            let described = |t: usize| {
                crate::resource::host_made(t as This).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{t:#x} {}x{} f{}", d.Width, d.Height, d.Format.0)
                })
            };
            let targets: Vec<String> = self.targets.iter().filter_map(|&t| described(t)).collect();
            let _ = write!(text, " targets {targets:?} depth {:?} state [{}]", described(self.depth), p.state);
            // The title's scissor and viewport at this draw (the first of
            // each): the title draws what it sees through a
            // portal (a window, from inside a room) under the portal's
            // rectangle, and the listing did not say which draws those are.
            if let Some(r) = self.scissors.first() {
                let _ = write!(text, " scissor [{} {} {} {}]", r.left, r.top, r.right, r.bottom);
            }
            if let Some(v) = self.viewports.first() {
                let _ = write!(
                    text,
                    " viewport [{} {} {} {} depth {}..{}]",
                    v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth
                );
            }
        }
        let views = (self.heaps[0] != 0)
            .then(|| crate::descriptor::heap(self.heaps[0] as This).host())
            .flatten();
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}:", stage.shader.hash);
            for u in &t.host.user_data {
                let v = match u.root {
                    RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                    _ => self.user_value(compute, u.slot, u.root, u.dword),
                };
                let _ = write!(text, " u{}={v:#x}", u.index);
                let index = if u.root == RootType::Table { v / 32 } else { v };
                if let Some(slot) = views.and_then(|h| h.describe_slot(index)) {
                    let _ = write!(text, " [heap {index}: {slot}]");
                }
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot)) {
                    let host = crate::shadow::find(*address, 1)
                        .map(|s| (s.gpu(*address), s.left(*address)));
                    let _ = write!(text, " root{slot}={address:#x} host {host:#x?}");
                }
            }
        }
        let _ = write!(text, " tables {:?}", self.reads(compute));
        let _ = write!(text, " {{mem {}}}", self.placements(&kind, compute).join(","));
        // The timing run's slowest programs: everything they bind, said in
        // the report (`crate::copystat::where_wanted`).
        if crate::host::timing_run()
            && let Some(key) = crate::copystat::where_wanted(&text)
        {
            crate::copystat::where_note(key, self.where_text(&kind, compute));
        }
        text
    }

    /// `CAIPI_WATCH_PICKS` (`crate::pickwatch`): for a stage of `p` that
    /// is the watched program, the slots it picks by the indices in its
    /// table, each with what the host heap holds there now, and the four
    /// floats of its constants.
    #[cfg(feature = "diagnostics")]
    fn watch_picks(&self, p: &HostPipeline, compute: bool) {
        use crate::pickwatch;
        let Some(w) = pickwatch::wanted() else { return };
        if self.heaps[0] == 0 {
            return;
        }
        let heap = crate::descriptor::heap(self.heaps[0] as This);
        let Some(host) = heap.host() else { return };
        // The view the listing names `s<slot>+<dword>`.
        let named = |(slot, dword): pickwatch::Named| match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        for stage in &p.stages {
            let program = stage.shader.hash.to_string();
            if !program.starts_with(&w.hash) {
                continue;
            }
            let t = stage.translated();
            let Some(u) = t.host.user_data.iter().find(|u| u.index == w.user) else { continue };
            let offset = match u.root {
                RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                _ => self.user_value(compute, u.slot, u.root, u.dword),
            };
            let Some(View::Placed(_, _, desc)) = named(w.heap_view) else { continue };
            let table = (u64::from(desc[10]) | u64::from(desc[11]) << 32) + u64::from(offset);
            for &at in &w.offsets {
                let Some(slot) = pickwatch::peek::<u32>(table + u64::from(at)) else { continue };
                let handle = heap.handle(slot);
                if pickwatch::pick_changed(table, at, slot, host.pick_key(slot, handle)) {
                    pickwatch::say_pick(&program, table, at, slot, &host.describe_pick(slot, handle));
                }
            }
            // The floats' view: constants, or a buffer view (the glass reads
            // them from the first record of a buffer view of its draw).
            let floats_at = w.constants.and_then(|(view, byte)| {
                let address = match named(view)? {
                    View::Constant(address, _) => address,
                    view => crate::descriptor::host::buffer_range(&view)?.0,
                };
                Some(address + u64::from(byte))
            });
            if let Some(at) = floats_at
                && let Some(values) = pickwatch::peek::<[f32; 4]>(at)
            {
                pickwatch::floats(&program, table, values);
            }
        }
    }

    /// The heap of the element stride table of the bound view heap
    /// ([`caipi_shader::emit::SLOT_STRIDES`]; diagnostics).
    #[cfg(feature = "diagnostics")]
    fn strides_heap(&self) -> Option<String> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        Some(crate::host::heap_kind(heap.host()?.strides_buffer()?))
    }

    /// Everything a command binds, for the timing run's report on the
    /// slowest programs (diagnostics): the command (group counts of a
    /// dispatch; an indirect one's arguments are the card's, written
    /// before it runs, and are not read here), then per stage its root
    /// views and the views its tables name, each with the title range, the
    /// host copy's range and placement ([`crate::shadow::Shadow::placement`])
    /// and the heap its buffer was made in, whether the program may write
    /// it, textures with their size and heap; our directory of title memory
    /// by address with what it numbers, our fault notes and stride table;
    /// a draw's vertex and index buffers.
    #[cfg(feature = "diagnostics")]
    fn where_text(&self, kind: &str, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return format!("{kind}: no host pipeline");
        };
        let copy = |s: &crate::shadow::Shadow| {
            let (start, len) = s.span();
            format!(
                "copy {start:#x}+{len:#x} {} {}{}",
                s.placement(),
                crate::host::heap_kind(&s.buffer),
                if s.writes_pending() { " (shader writes pending)" } else { "" }
            )
        };
        let texture = |r: This| {
            crate::resource::host_made(r).map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!(
                    "texture dim {} {}x{}x{} mips {} f{} {}",
                    d.Dimension.0,
                    d.Width,
                    d.Height,
                    d.DepthOrArraySize,
                    d.MipLevels,
                    d.Format.0,
                    crate::host::heap_kind(t)
                )
            })
        };
        let mut text = format!("{kind} {}", p.name);
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}: stores {} stores-by-address {}", stage.shader.hash, t.stores, t.stores_by_address);
            if t.host.root_srvs.contains(&caipi_shader::emit::SLOT_MEMORY) {
                let _ = write!(text, "; reads title memory by address: {}", crate::memory::where_text());
            }
            if t.host.root_srvs.contains(&caipi_shader::emit::SLOT_STRIDES) {
                let _ = write!(
                    text,
                    "; picks buffers from the view heap by index (any buffer view of the heap; not listed), stride table {}",
                    self.strides_heap().unwrap_or_else(|| "none".into())
                );
            }
            for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav (written)")] {
                for &(slot, _) in views {
                    if slot >= caipi_shader::emit::sites::SLOT_RTAS || caipi_shader::emit::is_direct_constant_slot(slot) {
                        continue;
                    }
                    match self.roots_ref(compute).get(usize::from(slot)) {
                        Some(&Root::View(address, size)) => {
                            let host = crate::shadow::find(address, 1).map(|s| copy(&s)).unwrap_or_else(|| "no copy".into());
                            let _ = write!(text, "; root {slot} {what} {address:#x} size {size:#x}: {host}");
                        }
                        _ => {
                            let _ = write!(text, "; root {slot} {what} not set");
                        }
                    }
                }
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    let _ = write!(text, "; table {}+{} {:?} not set", u.slot, u.table_offset_dwords, u.kind);
                    continue;
                };
                let view = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4);
                let what = match &view {
                    None => "no view".to_owned(),
                    Some(View::Constant(address, size)) => format!("constants {address:#x} size {size:#x} (scratch: up)"),
                    Some(v) => match crate::descriptor::host::buffer_copy(v) {
                        Some((s, address, len)) => format!("buffer {address:#x} size {len:#x}: {}", copy(&s)),
                        None => match v {
                            View::Shader(r, _) | View::Unordered(r, ..) => {
                                texture(*r as This).unwrap_or_else(|| describe(Some(v)))
                            }
                            _ => describe(Some(v)),
                        },
                    },
                };
                let written = matches!(view, Some(View::Unordered(..)) | Some(View::Placed(true, ..)));
                let _ = write!(
                    text,
                    "; table {}+{} {:?}{}: {what}",
                    u.slot,
                    u.table_offset_dwords,
                    u.kind,
                    if written { " (written)" } else { "" }
                );
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0 && v.address != 0 {
                    let host = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                        .map(|s| copy(&s))
                        .unwrap_or_else(|| "no copy".into());
                    let _ = write!(text, "; vertex {slot} {:#x} size {:#x}: {host}", v.address, v.size);
                }
            }
            if kind.starts_with("indexed") {
                let host = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
                    .map(|s| copy(&s))
                    .unwrap_or_else(|| "no copy".into());
                let _ = write!(text, "; index {:#x} size {:#x}: {host}", self.index.address, self.index.size);
            }
            for &t in &self.targets {
                if let Some(d) = texture(t as This) {
                    let _ = write!(text, "; target {d}");
                }
            }
            if let Some(d) = texture(self.depth as This) {
                let _ = write!(text, "; depth {d}");
            }
        }
        text
    }

    /// Where the buffer memory a command reads lives (diagnostics, for the
    /// timing run's sums by placement, `crate::copystat`): for its root
    /// views, vertex and index buffers and the buffer views of its tables,
    /// each host copy's [`crate::shadow::Shadow::placement`], and "up" for
    /// constant buffer views of tables (filled in scratch memory, or on the
    /// card behind flights). Views picked by index from the heap are not
    /// looked at.
    #[cfg(feature = "diagnostics")]
    fn placements(&self, kind: &str, compute: bool) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        let mut add = |what: &'static str| {
            if !out.contains(&what) {
                out.push(what);
            }
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return Vec::new();
        };
        for stage in &p.stages {
            // Our own buffers of a program that reads title memory by
            // address or picks buffers from the heap by index.
            let host = &stage.translated().host;
            if host.root_srvs.contains(&caipi_shader::emit::SLOT_MEMORY) {
                match crate::memory::directory_in_pc() {
                    Some(true) => add("dir-pc"),
                    Some(false) => add("dir-card"),
                    None => {}
                }
            }
            if host.root_uavs.contains(&caipi_shader::emit::SLOT_FAULTS) {
                add("faults-pc");
            }
            if host.root_srvs.contains(&caipi_shader::emit::SLOT_STRIDES)
                && self.strides_heap().is_some_and(|h| h.contains("PC memory"))
            {
                add("strides-pc");
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot))
                    && let Some(s) = crate::shadow::find(*address, 1)
                {
                    add(s.placement());
                }
            }
            for u in stage.translated().used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    continue;
                };
                match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                    Some(View::Constant(..)) => add("up"),
                    Some(view) => {
                        if let Some((s, _, _)) = crate::descriptor::host::buffer_copy(&view) {
                            add(s.placement());
                        }
                    }
                    None => {}
                }
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0
                    && v.address != 0
                    && let Some(s) = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                {
                    add(s.placement());
                }
            }
            if kind.starts_with("indexed")
                && let Some(s) = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
            {
                add(s.placement());
            }
        }
        out
    }

    /// Runs a mesh dispatch of `x` groups on the host (the title's mesh
    /// programs are one-dimensional).
    pub(crate) fn dispatch_mesh(&mut self, list: &HostList, x: u32) {
        // A title barrier held for the list's next command (`crate::relax`).
        crate::relax::flush(list);
        if self.masked_out() {
            return;
        }
        // More than 65,535 groups in a dimension is undefined on the host
        // (D3D12's limit); cut to that, said once.
        let x = if x > 65_535 {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(groups = x, "a mesh dispatch over 65,535 groups is cut to 65,535"));
            65_535
        } else {
            x
        };
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", x, 0);
        let ran = self.prepare_for(list, false, true);
        if ran {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("mesh {x}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("mesh"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded = self.record_before(list, false, || format!("mesh {x}"));
            self.census(list, false, false, &[]);
            if crate::inspector::capturing_draws() {
                self.inspector_record("mesh", x, 1, 1);
            }
            // SAFETY: an open `ID3D12GraphicsCommandList7` (which inherits
            // `ID3D12GraphicsCommandList6::DispatchMesh`) with everything set.
            unsafe { list.list7.DispatchMesh(x, 1, 1) };
            crate::switches::graphics(&list.list7);
            crate::cardzones::sized(list, [x, 1, 1], None);
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            count_drawn();
        }
        self.queried(list, ran);
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }

    /// `count` words at `byte_offset` of the constants or buffer that the
    /// table of root slot `slot` names at its entry `table_offset_dwords`
    /// (for Ray Reconstruction's camera); none where they
    /// are not all there.
    fn probe_view_words(&self, compute: bool, slot: u8, table_offset_dwords: u32, byte_offset: u64, count: usize) -> Vec<u32> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return Vec::new();
        };
        let Some(view) = crate::descriptor::view(table + u64::from(table_offset_dwords) * 4) else {
            return Vec::new();
        };
        let want = (count * 4) as u64;
        let addr = match view {
            View::Constant(addr, size) => {
                if byte_offset + want > u64::from(size) {
                    return Vec::new();
                }
                addr
            }
            View::Placed(_, resource, desc) => {
                const BUFFER: u32 = 1;
                let size = u64::from(resource[4]) | (u64::from(resource[5]) << 32);
                if resource[0] != BUFFER || byte_offset + want > size {
                    return Vec::new();
                }
                u64::from(desc[10]) | (u64::from(desc[11]) << 32)
            }
            _ => match crate::descriptor::host::buffer_range(&view) {
                Some((addr, size)) if byte_offset + want <= size => addr,
                _ => return Vec::new(),
            },
        };
        let mut bytes = vec![0u8; count * 4];
        if !addr.checked_add(byte_offset).is_some_and(|at| crate::host::read_into(at as *const u8, &mut bytes)) {
            return Vec::new();
        }
        bytes.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    }

    /// Whether `p`, bound with what the title set, is its depth copy, and then what a dispatch
    /// of `groups` of it stores whatever was there (`crate::twinsync`): none where its view or
    /// its constants do not read.
    fn depth_copy_over(&self, p: &HostPipeline, groups: [u32; 3]) -> Option<Option<crate::twinsync::Over>> {
        let stage = p.stages.first().filter(|s| s.shader.hash == crate::twinsync::DEPTH_COPY)?;
        // Its one entry of a kind.
        let one = |kind: ResourceType| {
            let mut of = stage.translated().used.iter().filter(|u| u.kind == kind && u.root == RootType::Table);
            of.next().filter(|_| of.next().is_none())
        };
        let over = || {
            let (to, constants) = (one(ResourceType::Uav)?, one(ResourceType::Cbv)?);
            let &Root::Table(table) = self.roots_ref(true).get(usize::from(to.slot))? else { return None };
            let view = crate::descriptor::view(table + u64::from(to.table_offset_dwords) * 4)?;
            let View::Unordered(resource, _, Some(desc)) = view else { return None };
            // Scale x and y, the source's slice, this one's.
            let words = self.probe_view_words(true, constants.slot, constants.table_offset_dwords, 0, 4);
            crate::twinsync::Over::of(resource, &desc, *words.get(3)?, groups)
        };
        Some(over())
    }

    /// Tells `crate::bakestat` the constants the bound compute pipeline is asked with, and what
    /// it writes.
    #[cold]
    fn note_bake(&self, p: &HostPipeline, groups: [u32; 3]) {
        let Some(stage) = p.stages.first() else { return };
        let Ok(hash) = u64::from_str_radix(&stage.shader.hash, 16) else { return };
        let mut asked = crate::bakestat::Asked::default();
        asked.blocks.push((u32::MAX, groups.iter().flat_map(|n| n.to_le_bytes()).collect()));
        let read = |addr: u64, size: u64| {
            let mut bytes = vec![0u8; (size as usize).min(crate::bakestat::BLOCK) & !3];
            crate::host::read_into(addr as *const u8, &mut bytes).then_some(bytes)
        };
        // The root constants and views, whole: which of them the program reads is not asked.
        for (slot, root) in self.roots_ref(true).iter().enumerate() {
            let at = (slot as u32) << 16;
            match root {
                Root::Constants(words) => asked.blocks.push((at, words.iter().flat_map(|w| w.to_le_bytes()).collect())),
                &Root::View(address, size) => {
                    let named = stage.translated().used.iter().find(|u| u.root == RootType::Descriptor && usize::from(u.slot) == slot);
                    match named.map(|u| u.kind) {
                        Some(ResourceType::Cbv) => match read(address, if size == 0 { 256 } else { size }) {
                            Some(bytes) => asked.blocks.push((at, bytes)),
                            None => asked.unknown = true,
                        },
                        Some(ResourceType::Uav) => asked.writes.push(address),
                        Some(_) => asked.reads += 1,
                        None => {}
                    }
                }
                _ => {}
            }
        }
        for u in stage.translated().used.iter().filter(|u| u.root == RootType::Table) {
            let table = match self.roots_ref(true).get(usize::from(u.slot)) {
                Some(&Root::Table(table)) => table,
                _ => continue,
            };
            let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) else {
                asked.unknown |= u.kind != ResourceType::Sampler;
                continue;
            };
            match (u.kind, view) {
                (ResourceType::Cbv, View::Constant(addr, size)) => match read(addr, u64::from(size)) {
                    Some(bytes) => asked.blocks.push((u32::from(u.slot) << 16 | u.table_offset_dwords, bytes)),
                    None => asked.unknown = true,
                },
                (ResourceType::Cbv, _) => asked.unknown = true,
                (ResourceType::Uav, View::Unordered(r, _, desc)) => {
                    asked.writes.push(r as u64);
                    asked.writes.extend(desc.iter().flatten().map(|w| u64::from(*w)));
                }
                (ResourceType::Uav, View::Placed(_, _, desc)) => {
                    asked.writes.push(u64::from(desc[10]) | (u64::from(desc[11]) << 32));
                }
                (ResourceType::Uav, _) => asked.unknown = true,
                (ResourceType::Srv, _) => asked.reads += 1,
                _ => {}
            }
        }
        // A program that picks its views by a heap index reads what is not named here.
        asked.unknown |= stage.translated().used.iter().any(|u| matches!(u.root, RootType::ResourceHeap));
        crate::bakestat::note(hash, asked);
    }

    /// The title resources the bound compute pipeline's tables name for
    /// unordered access, into `out` (`crate::halfrate`: a pass's outputs).
    fn written(&self, out: &mut Vec<usize>) {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return;
        };
        let Some(stage) = p.stages.first() else {
            return;
        };
        let tracing = crate::halfrate::tracing_on();
        if tracing {
            crate::halfrate::views_begin();
        }
        for u in &stage.translated().used {
            if u.kind == ResourceType::Uav
                && u.root == RootType::Table
                && let Some(r) = self.resolve_table_resource(true, u.slot, u.table_offset_dwords)
            {
                out.push(r);
            }
            // (`CAIPI_HALF_RATE_TRACE`: the views too, read ones as well.)
            if tracing
                && u.root == RootType::Table
                && matches!(u.kind, ResourceType::Uav | ResourceType::Srv)
                && let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(u.slot))
                && let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4)
            {
                let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
                match view {
                    View::Unordered(r, _, desc) => crate::halfrate::note_view(r, true, desc),
                    View::Shader(r, desc) => crate::halfrate::note_view(r, false, desc),
                    _ => {}
                }
            }
        }
    }

    /// The barrier census (`crate::audit::census`, `CAIPI_BARRIER_AUDIT=2`;
    /// off, one load): what the bound pipeline's command about to be
    /// recorded on `list` reads and writes of title memory, declared to the
    /// census. Its root views and the table entries its stages name or pick
    /// (constants and shader views read, unordered access written by a stage
    /// that may store), a draw's targets, depth, vertex buffers and (with
    /// `indexed`) index buffer, and `indirect`'s ranges (arguments, count)
    /// read; what a stage reads by address, by a heap index or as
    /// structures is marked unknown. Coarse on the safe side: a texture is
    /// its whole memory, a root view of no size all that is left of its
    /// buffer.
    fn census(&self, list: &HostList, compute: bool, indexed: bool, indirect: &[(u64, u64)]) {
        use crate::audit::census::{self as c, Access};
        use caipi_shader::emit::{self as emit, sites};
        if !c::declaring() {
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return;
        };
        let mut a = Access::default();
        let roots = self.roots_ref(compute);
        for stage in &p.stages {
            let t = stage.translated();
            let plan = &stage.plan;
            let stores = t.stores || t.stores_images;
            if plan.memory {
                a.unknown |= c::READS_MEMORY;
                if t.stores_by_address {
                    a.unknown |= c::WRITES_MEMORY;
                }
            }
            if plan.structures || stage.heap_structures || stage.walks_listed {
                a.unknown |= c::READS_BUFFERS;
            }
            if stage.root_srvs.iter().any(|&(slot, _)| slot == emit::SLOT_STRIDES) {
                a.unknown |= c::READS_BUFFERS;
                if t.stores {
                    a.unknown |= c::WRITES_BUFFERS;
                }
            }
            // The title's root views (not the layer's slots).
            let reads = stage.root_cbvs.iter().map(|&(slot, _)| (slot, false)).chain(
                stage
                    .root_srvs
                    .iter()
                    .filter(|&&(slot, _)| {
                        slot != emit::SLOT_MEMORY
                            && !sites::is_rtas_slot(slot)
                            && slot != emit::SLOT_TABLES
                            && !emit::is_direct_constant_slot(slot)
                            && slot != emit::SLOT_STRIDES
                            && slot != emit::SLOT_SHIFTS
                    })
                    .map(|&(slot, _)| (slot, false)),
            );
            let writes = stage
                .root_uavs
                .iter()
                .filter(|&&(slot, _)| {
                    !crate::rt::is_positions_slot(slot) && slot != sites::SLOT_RT_COUNTS && slot != emit::SLOT_FAULTS
                })
                .map(|&(slot, _)| (slot, stores));
            for (slot, write) in reads.chain(writes) {
                let Some(&Root::View(address, size)) = roots.get(usize::from(slot)) else {
                    continue;
                };
                if address == 0 {
                    continue;
                }
                if size != 0 {
                    a.touch(write, address, address.saturating_add(size), false, false);
                } else {
                    a.unsized_views += 1;
                    match crate::shadow::find(address, 1) {
                        Some(s) => a.touch(write, address, address.saturating_add(s.left(address).max(4)), false, true),
                        None => {
                            a.unresolved += 1;
                            a.unknown |= if write { c::WRITES_BUFFERS } else { c::READS_BUFFERS };
                        }
                    }
                }
            }
            // The table entries the stage names, picks by a root constant or
            // moves halves through.
            for tp in &plan.tables {
                let Some(&Root::Table(table)) = roots.get(usize::from(tp.slot)) else {
                    continue;
                };
                let mut entries: Vec<u32> =
                    tp.named.iter().enumerate().filter(|(_, kind)| kind.is_some()).map(|(k, _)| k as u32).collect();
                for index in &tp.indexed {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    entries.push(index.byte_offset.wrapping_add(constant << index.shift) / 32);
                }
                entries.extend_from_slice(&tp.halves);
                entries.sort_unstable();
                entries.dedup();
                for k in entries {
                    if let Some(view) = crate::descriptor::view(table + u64::from(k) * 32) {
                        census_view(&mut a, &view, stores);
                    }
                }
            }
            // Table constant views read through root views of their own.
            for d in &plan.direct {
                if let Some(&Root::Table(table)) = roots.get(usize::from(d.table_param))
                    && let Some(view) = crate::descriptor::view(table + u64::from(d.entry) * 32)
                {
                    census_view(&mut a, &view, false);
                }
            }
        }
        if !compute {
            for &target in &self.targets {
                a.resource(true, target as This);
            }
            if self.depth != 0 {
                a.resource(self.depth_state != DEPTH_READ, self.depth as This);
            }
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0 && v.address != 0 && v.size != 0 {
                    a.touch(false, v.address, v.address.saturating_add(u64::from(v.size)), false, false);
                }
            }
            if indexed && self.index.address != 0 && self.index.size != 0 {
                a.touch(false, self.index.address, self.index.address.saturating_add(u64::from(self.index.size)), false, false);
            }
        }
        for &(at, end) in indirect {
            if at != 0 {
                a.touch(false, at, end, false, false);
            }
        }
        c::declare(list.list.as_raw(), a);
    }

    /// The title texture that the table of root slot `slot` names at its
    /// entry `offset_dwords`, through a shader or unordered access view.
    fn resolve_table_resource(&self, compute: bool, slot: u8, offset_dwords: u32) -> Option<usize> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return None;
        };
        let view = crate::descriptor::view(table + u64::from(offset_dwords) * 4)?;
        let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
        match view {
            View::Shader(r, _) | View::Unordered(r, ..) => Some(r),
            _ => None,
        }
    }

    /// A compute dispatch with Ray Reconstruction's hooks on
    /// (`crate::rr::watching`): the camera from the opaque temporal
    /// resolve's constants, and (`CAIPI_RR_HIT=1`) the reflection filter's
    /// table entry taken as the hit distance.
    /// `CAIPI_CASCADE_PROBE` (diagnostic, off): every half second, at the
    /// sun's cascade shadow dispatch (be6c/922e), the cascade struct (table 1
    /// +0xe0: light axes at +0/+16/+32, scales at +144, offsets at +208) and
    /// the camera (table 1 +0x120, +48) into the log, to learn whether the
    /// light axes turn with the camera.
    fn probe_cascade_struct(&self, p: &HostPipeline) {
        let Some(hash) = p.stages.iter().map(|s| s.shader.hash.as_str()).find(|h| {
            matches!(*h, "be6ce5d849d51127" | "922e1d0ee1e19a85" | "191ecaed66eea3b1")
        }) else {
            return;
        };
        static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        {
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(500)) {
                return;
            }
            *last = Some(std::time::Instant::now());
        }
        let s = self.probe_view_words(true, 1, 56, 0, 144);
        let cam = self.probe_view_words(true, 1, 72, 0, 16);
        let f = |w: &[u32], i: usize| w.get(i).map_or(f32::NAN, |&x| f32::from_bits(x));
        if s.is_empty() {
            tracing::info!("cascade probe: struct not readable");
            return;
        }
        let row = |o: usize| format!("{:.5} {:.5} {:.5}", f(&s, o), f(&s, o + 1), f(&s, o + 2));
        tracing::info!(
            "cascade probe {hash}: M=[{} | {} | {}] on={} scale0={} scale2={} off0={} off2={} cam={:.3} {:.3} {:.3} camview0={:.5} {:.5} {:.5}",
            row(0), row(4), row(8), s[15], row(36), row(44), row(52), row(60),
            f(&cam, 12), f(&cam, 13), f(&cam, 14), f(&cam, 0), f(&cam, 1), f(&cam, 2)
        );
        let r4 = |o: usize| format!("{:.5} {:.5} {:.5} {:.3}", f(&s, o), f(&s, o + 1), f(&s, o + 2), f(&s, o + 3));
        tracing::info!("cascade probe cloud: [{} | {} | {}]", r4(132), r4(136), r4(140));
    }

    /// `CAIPI_CASCADE_HOLD`: at the sun's cascade shadow dispatch, the size of
    /// the view of its cascade struct (table 1, +0xe0).
    fn learn_cascade_struct(&self, p: &HostPipeline) {
        if !p.stages.iter().any(|s| matches!(s.shader.hash.as_str(), "be6ce5d849d51127" | "922e1d0ee1e19a85" | "191ecaed66eea3b1")) {
            return;
        }
        let Some(&Root::Table(table)) = self.roots_ref(true).get(1) else {
            return;
        };
        if let Some(View::Constant(address, size)) = crate::descriptor::view(table + 56 * 4)
            && size >= 576
            && address != 0
        {
            let mut head = [0u8; 256];
            if crate::host::read_title(address as *const u8, &mut head) {
                let w: Vec<u32> = head.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
                if is_cascade_struct(&w) && CASCADE_STRUCT_SIZE.compare_exchange(0, size, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
                    tracing::info!("CAIPI_CASCADE_HOLD: the sun's cascade struct is a view of {size} bytes");
                }
            }
        }
    }

    fn observe_rr_dispatch(&self, p: &HostPipeline) {
        if !crate::rr::ready() {
            return;
        }
        if p.stages.iter().any(|s| s.shader.hash == "71883e40620a567a") {
            let words = self.probe_view_words(true, 1, 152, 0, 120);
            if !words.is_empty() {
                crate::rr::note_view(&words);
            }
        }
        if crate::rr::wants_hit_distance()
            && p.stages.iter().any(|s| s.shader.hash == "63381c3250b287fa")
            && let Some(resource) = self.resolve_table_resource(true, 1, 56)
        {
            crate::rr::note_hit_distance(resource);
        }
    }

    /// Right after an indirect dispatch, with `CAIPI_RR_WATER=1` and Ray
    /// Reconstruction on: after the title's water ray prepass (without or
    /// with screen-space hits; the title makes no other dispatch of it) the
    /// two textures it read go to the guides (`crate::rr::water`).
    /// `compute`: the title's list is one of its compute queue.
    pub(crate) fn keep_rr_water(&mut self, list: &HostList, compute: bool) {
        let prepass = crate::pipeline::host_pipeline(self.pipeline as This)
            .and_then(|p| p.stages.first())
            .is_some_and(|s| matches!(s.shader.hash.as_str(), "049459e0c78e0d50" | "11276d0c8bbe180a"));
        if !prepass {
            return;
        }
        let Some(bound) = self.rr_water_bound() else {
            crate::rr::water::left_out("its ray prepass has other tables");
            return;
        };
        if crate::rr::water::keep(list, bound, compute) {
            // The pass set its own: the next bind sets the title's again.
            self.host_heaps = [0; 2];
            self.host_roots = [0; 2];
            self.host_pipeline = 0;
        }
    }

    /// The two textures the water ray prepass reads, each by its first mip
    /// and plane. Views of memory are none of these.
    fn rr_water_bound(&self) -> Option<crate::rr::water::Bound> {
        const TEXTURE_2D: u32 = 4;
        let Some(&Root::Table(table)) = self.roots_ref(true).get(1) else {
            return None;
        };
        let read = |dword: u64| match crate::descriptor::view(table + dword * 4)? {
            View::Shader(r, None) => Some(r),
            View::Shader(r, Some(d)) if d[1] == TEXTURE_2D && d[4] == 0 && d[6] == 0 => Some(r),
            _ => None,
        };
        Some(crate::rr::water::Bound { surface: read(72)?, depth: read(24)? })
    }

    /// The host slot of the title's slot that the table entry `u` names,
    /// made from the title's record, and the memory of its view made
    /// readable for the draw.
    fn table_entry(&self, list: &HostList, u: &UsedResource, compute: bool) {
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return;
        };
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(handle) else {
            return;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        if let Some(view) = host.mirror(index, handle, true) {
            // Why the slot reads nothing: as made now, or as made before.
            #[cfg(feature = "diagnostics")]
            {
                let now = crate::nullviews::last();
                let why = if now != 0 { now } else { host.null_why(index) };
                crate::nullviews::note(why, u.slot, u.table_offset_dwords, &view);
            }
            readable(list, u.kind, &view, None);
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::is_texture_view(&view) {
                crate::texlevels::bind(std::ptr::from_ref(list) as usize, handle);
            }
        }
    }

    /// Whether the table entry `u` names lies at or past the host heap's
    /// count: the title's slot there has no host slot of its own.
    fn past_host(&self, u: &UsedResource, compute: bool) -> bool {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return false;
        };
        let end = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(table) else {
            return false;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(end)) else {
            return false;
        };
        index >= host.count()
    }

    /// For a stage that reads no table through lists: the host slots of
    /// the entries `used` names in sampler tables, made from the title's
    /// records. (The translator reads every view descriptor of a table
    /// through the stage's lists; such a stage reads samplers alone through
    /// its tables.)
    fn sampler_tables(&self, list: &HostList, used: &[UsedResource], compute: bool) {
        #[cfg(feature = "diagnostics")]
        let _whole = {
            use crate::descriptor::host::drawstat;
            drawstat::span(drawstat::TABLES, drawstat::TABLES_T)
        };
        // (The plan's entries read through tables.)
        for u in used {
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                continue;
            };
            if self.heap_of(table).is_some_and(|h| h.samplers()) && !self.past_host(u, compute) {
                self.table_entry(list, u, compute);
            }
        }
    }

    /// The view tables `stage` reads, as lists of host view slots
    /// in the host list's scratch memory ([`Built`]). Returns the handle of
    /// the raw view of the scratch chunk that holds them (`t<SLOT_TABLES>`)
    /// and puts into `made`, by root parameter, each table's user-data
    /// dword: its list's byte offset in the chunk times 8. None if the stage
    /// cannot run (no view heap, a table nothing described, no scratch
    /// memory, no single slot); `made` is then as it was. The stage's tables
    /// are as its host pipeline laid them out (`plan`). With it, the stages
    /// of the pipeline bound after it ([`Reads::later`]).
    fn table_lists(
        &mut self,
        list: &HostList,
        stage: (&crate::pipeline::host::Stage, &[crate::pipeline::host::Stage]),
        compute: bool,
        list_ctx: Option<(&crate::descriptor::Heap, &crate::descriptor::host::HostHeap, usize, bool, u64, u64)>,
        made: &mut Vec<(u8, u32)>,
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(feature = "diagnostics")]
        let _whole = (drawstat::span(drawstat::TABLES, drawstat::TABLES_T), drawstat::span(drawstat::LIST_BINDS, drawstat::LIST_T));
        let mut words = std::mem::take(&mut self.scratch.words);
        let mut starts = std::mem::take(&mut self.scratch.starts);
        let mut selected = std::mem::take(&mut self.scratch.selected);
        words.clear();
        starts.clear();
        let lists = (&mut words, &mut starts, &mut selected);
        let handle = self.stage_lists(list, stage, compute, list_ctx, made, lists);
        self.scratch.words = words;
        self.scratch.starts = starts;
        self.scratch.selected = selected;
        #[cfg(feature = "diagnostics")]
        if handle.is_none() {
            drawstat::add(drawstat::LIST_DROPPED, 1);
        }
        handle
    }

    /// [`State::table_lists`], with the bind's vectors: the words of the
    /// stage's own lists, where it reads each table's list, the entries a
    /// table selects.
    ///
    /// A table's list is built at the first bind that reads it and found at
    /// later ones ([`State::stand`]). The stage reads it as it is, unless it
    /// is shown the unsigned twin of a view at an entry (`crate::halves`),
    /// reads an entry named by its bytes' place that its program does not
    /// take so ([`bytes_word`]), or names or selects an entry at or past the
    /// table's size: then it reads a list of its own, made at this bind, the
    /// table's with the twins and those entries' views in place and the null
    /// slot past the table's end.
    ///
    /// The stage reads its lists through one raw view of a scratch chunk: a
    /// list that lies in another chunk than the bind's is copied into it,
    /// its words only, and lies there from then on.
    #[allow(clippy::too_many_arguments)]
    fn stage_lists(
        &mut self,
        list: &HostList,
        (stage, later): (&crate::pipeline::host::Stage, &[crate::pipeline::host::Stage]),
        compute: bool,
        list_ctx: Option<(&crate::descriptor::Heap, &crate::descriptor::host::HostHeap, usize, bool, u64, u64)>,
        made: &mut Vec<(u8, u32)>,
        (words, starts, selected): (&mut Vec<u32>, &mut Vec<Placed>, &mut Vec<u32>),
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let plan = &stage.plan;
        #[cfg(feature = "diagnostics")]
        let t = stage.translated();
        let Some((heap, host, heap_key, staged_here, list_id, live_serial)) = list_ctx else {
            if self.heaps[0] == 0 {
                once!("draw: dropped, a stage reads its tables through lists without a bound view heap");
            }
            return None;
        };
        // The counts the lists stand under, before any record's slot is
        // loaded: a count that moves after this is found moved at the next
        // bind.
        let now = {
            let moved = crate::descriptor::stage::moved();
            self.seen.refreshes_now(list);
            self.seen.textures_now(list);
            self.seen.objects_now();
            Counts {
                moved,
                buffers: self.seen.buffers_emptied,
                textures: self.seen.textures_emptied,
                objects: self.seen.objects_emptied,
            }
        };
        if plan.half_views {
            crate::halves::add(crate::halves::N::Binds, 1);
        }
        let views = staged_here && views_by_slot();
        let more = views && more_by_slot();
        for table_plan in &plan.tables {
            let slot = table_plan.slot;
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                continue;
            };
            // A table of another heap (samplers): as without lists, its
            // entries' host slots made from the title's records. (The view
            // heap is the bound heap `heap_of` asks first, and the other
            // is a sampler heap: the table is of the view heap exactly
            // when it lies in it.)
            let Some(first) = heap.index(table) else {
                for u in &table_plan.used {
                    if !self.past_host(u, compute) {
                        self.table_entry(list, u, compute);
                    }
                }
                continue;
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::LIST_TABLES, 1);
            let described = self.table_slots[usize::from(compute)]
                .get(usize::from(slot))
                .filter(|s| s.table == table)
                .map_or(Described::None, |s| s.described);
            let at = match described {
                Described::None => {
                    once!(
                        slot,
                        table = format_args!("{table:#x}"),
                        "descriptor table: a draw or dispatch reads one nothing described (not the table of its \
                         thread's last fill, not a persistent table), it is dropped"
                    );
                    crate::tablefill::add(crate::tablefill::N::Dropped, 1);
                    return None;
                }
                Described::Transient(_) => At::Slot(slot),
                Described::Persistent(i) => At::Persistent(i),
            };
            // The entries the stage reads beside those it names: those it
            // selects by a root constant, those it moves halves through (a
            // range of several views names only its first).
            let picks: &[u32] = if table_plan.indexed.is_empty() && table_plan.halves.last().is_none_or(|&k| k < LIST_MOST) {
                &table_plan.halves
            } else {
                selected.clear();
                selected.extend(table_plan.indexed.iter().map(|index| {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    // The shader adds i32 byte offsets and shifts by 5.
                    index.byte_offset.wrapping_add(constant << index.shift) / 32
                }));
                selected.extend_from_slice(&table_plan.halves);
                selected.sort_unstable();
                selected.dedup();
                if selected.last().is_some_and(|&k| k >= LIST_MOST) {
                    once!(slot, "table entry: one selected past the most a list holds is not written");
                    selected.retain(|&k| k < LIST_MOST);
                }
                &selected[..]
            };
            let reach = (table_plan.named.len() as u32).max(picks.last().map_or(0, |&k| k + 1));
            // Zero-copy standing-table fast path: reuses an up-to-date standing
            // table without acquiring `thin::reading` RwLock, without `lent` /
            // 2x `built_mut` / 2x `mem::replace`, and without calling `stand()`.
            // Falls through whenever `built.bytes` overlaps a slot this stage
            // reads as a view so `view_entry()` + `readable()` still run.
            let writes = match described {
                Described::Persistent(i) => crate::tablefill::writes(i),
                _ => 0,
            };
            let part = self.part;
            if let Some(built) = self.built_mut_opt(compute, at)
                && built.made
                && built.part == part
                && built.list == list_id
                && built.live == live_serial
                && built.heap == heap_key
                && built.writes == writes
                && built.counts.moved == now.moved
                && table_plan.half_dwords.is_empty()
                && reach as usize <= built.words.len()
                && (built.bytes.is_empty()
                    || (!table_plan.every_slot
                        && !built.bytes.iter().any(|&k| {
                            let idx = k as usize / 64;
                            let bit = 1u64 << (k % 64);
                            table_plan.slot_bits.get(idx).is_some_and(|w| w & bit != 0)
                                && (table_plan.named_bits.get(idx).is_some_and(|w| w & bit != 0)
                                    || picks.binary_search(&u32::from(k)).is_ok())
                        })))
                && (built.counts == now || built.lasts_mask & built.counts.dirty_mask(now) == 0)
                && (built.owed == 0
                    || (built.found.is_empty()
                        && (0..built.owing.len().min(table_plan.named_bits.len()))
                            .all(|i| built.owing[i] & table_plan.named_bits[i] == 0)
                        && picks.iter().all(|&k| !built.owes(k))))
            {
                if built.counts != now {
                    if (built.counts.buffers, built.counts.textures) != (now.buffers, now.textures) {
                        crate::tablefill::add(crate::tablefill::N::Emptied, 1);
                    }
                    if built.counts.objects != now.objects {
                        crate::tablefill::add(crate::tablefill::N::Opened, 1);
                    }
                    built.counts = now;
                }
                crate::tablefill::add(crate::tablefill::N::Found, 1);
                if built.owed == 0 {
                    built.found.clear();
                    crate::tablefill::add(crate::tablefill::N::Skipped, 1);
                }
                starts.push(Placed {
                    slot,
                    source: Source::Table(at),
                    len: built.words.len(),
                    chunk: built.chunk,
                    offset: built.offset,
                });
                #[cfg(feature = "diagnostics")]
                {
                    let len = built.words.len();
                    for &(dword, end, computed) in &table_plan.constant_reads {
                        let k = (dword / 8) as usize;
                        let word = if k < len { Some(built.words[k]) } else { None };
                        if word.is_some_and(|w| w & caipi_shader::emit::CONSTANTS_IN_HEAP != 0)
                            && let Some(View::Constant(address, size)) = crate::descriptor::view(table + k as u64 * 32)
                        {
                            let place = (std::ptr::from_ref(t) as usize, slot, dword);
                            crate::constcheck::read_past(place, address, size, end, computed, || program_of(self.pipeline, t));
                        }
                    }
                }
                continue;
            }
            // A draw reads title table memory (`stand()` / `half_twins()` /
            // `view_entry()`) only when it falls through to here. A persistent
            // table's reading begins with no rewrite of a global table under way;
            // if one met it, what this table put in `words` and `starts` goes, its
            // list is built again from the table as rewritten, and it is read
            // again (`crate::list::table_reading`, `CAIPI_REWRITE_LOCK`).
            let mut reading = match described {
                Described::Persistent(i) => crate::list::table_reading(i),
                _ => None,
            };
            let (words_at, starts_at) = (words.len(), starts.len());
            let mut times = 0u32;
            // (Only a list told is built for the later stages too.)
            let names = if views && !later.is_empty() && matches!(described, Described::Transient(_)) {
                let tables = later.iter().filter(|s| s.plan.lists).flat_map(|s| &s.plan.tables);
                later_names(slot, tables.map(|t| (t.slot, &t.named_bits[..])))
            } else {
                [0; LATER_WORDS]
            };
            'read: loop {
                let reads = Reads { named: &table_plan.named, bits: &table_plan.named_bits, picks, later: &names, views, more };
                let lent = self.lent.take().unwrap_or_default();
                let mut built = std::mem::replace(self.built_mut(compute, at), lent);
                let stood = self.stand(list, host, heap, heap_key, staged_here, (table, first, described), now, reads, &mut built);
                self.lent = Some(std::mem::replace(self.built_mut(compute, at), built));
                stood?;
                // The entries at which the shader is shown the unsigned twin of
                // a 16-bit float or signed view (`crate::halves`).
                let twins = if table_plan.half_dwords.is_empty() {
                    Vec::new()
                } else {
                    half_twins(heap, &self.live, table, &table_plan.half_dwords)
                };
                let built = self.built_ref(compute, at);
                let len = built.words.len();
                // The entries named by their bytes' place that the stage reads
                // and whose word its program takes as a slot alone
                // (`slot_views`): each with the class the layout names it as.
                thread_local! {
                    static VIEWED_SCRATCH: std::cell::RefCell<Vec<(u32, ResourceType)>> =
                        const { std::cell::RefCell::new(Vec::new()) };
                }
                let need_viewed = !built.bytes.is_empty() && (table_plan.every_slot || !table_plan.slot_bits.is_empty());
                let mut viewed = if need_viewed {
                    let mut v = VIEWED_SCRATCH.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
                    v.clear();
                    v.extend(
                        built
                            .bytes
                            .iter()
                            .filter(|&&k| {
                                let slot = table_plan.slot_bits.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
                                (table_plan.every_slot || slot) && reads.has(u32::from(k))
                            })
                            .filter_map(|&k| {
                                Some((
                                    u32::from(k),
                                    entry_kind(*built.entries.get(usize::from(*built.at.get(k as usize)?).checked_sub(1)?)?),
                                ))
                            }),
                    );
                    Some(v)
                } else {
                    None
                };
                let viewed_slice = viewed.as_deref().unwrap_or(&[]);
                if twins.is_empty() && viewed_slice.is_empty() && reach as usize <= len {
                    starts.push(Placed { slot, source: Source::Table(at), len, chunk: built.chunk, offset: built.offset });
                } else {
                    if reach > built.count {
                        once!(
                            slot,
                            reach,
                            count = built.count,
                            "table entry: a stage names or selects one at or past the table's size, it reads the null \
                             slot"
                        );
                    }
                    let start = words.len();
                    words.extend_from_slice(&built.words);
                    words.resize(start + len.max(reach as usize), host.title_null());
                    // Each twin made readable as the kind the layout names its
                    // entry as. A place the layout does not name has no twin:
                    // the title wrote no record there, and it reads the null
                    // slot as in the table's list.
                    let kinds: Vec<Option<ResourceType>> = twins
                        .iter()
                        .map(|(k, ..)| built.entries.iter().find(|&&e| e & crate::tablefill::INDEX == *k).map(|&e| entry_kind(e)))
                        .collect();
                    if !twins.is_empty() {
                        crate::halves::add(crate::halves::N::Fresh, 1);
                    }
                    for ((k, view, twin), kind) in twins.iter().zip(kinds) {
                        let Some(kind) = kind else {
                            continue;
                        };
                        let word = self.twin_entry(list, host, heap_key, view, twin, kind)?;
                        if let Some(w) = words.get_mut(start + *k as usize) {
                            *w = word;
                        }
                    }
                    if table_plan.every_slot {
                        crate::tablefill::add(crate::tablefill::N::ByteViewsEvery, viewed_slice.len() as u64);
                    }
                    for &(k, kind) in viewed_slice {
                        let word = self.view_entry(list, host, heap_key, table + u64::from(k) * 32, kind)?;
                        if let Some(w) = words.get_mut(start + k as usize) {
                            *w = word;
                        }
                    }
                    starts.push(Placed { slot, source: Source::Own(start), len: words.len() - start, chunk: 0, offset: 0 });
                }
                if let Some(viewed) = viewed.take() {
                    VIEWED_SCRATCH.with(|cell| {
                        let mut slot = cell.borrow_mut();
                        if viewed.capacity() > slot.capacity() {
                            *slot = viewed;
                        }
                    });
                }
                if let Some(r) = reading.as_mut()
                    && r.torn()
                {
                    if times < TABLE_REREADS {
                        times += 1;
                        crate::list::table_reread(times);
                        words.truncate(words_at);
                        starts.truncate(starts_at);
                        if let Some(built) = self.built_mut_opt(compute, at) {
                            built.made = false;
                        }
                        r.renew();
                        continue 'read;
                    }
                    once!(
                        slot,
                        "descriptor table: rewrites of the global tables met a draw's reading of one each time it was read \
                         again, it keeps the last"
                    );
                }
                break;
            }
            drop(reading);
            // Diagnostics: the constant views in the heap view this stage
            // reads past their size (`crate::constcheck::read_past`).
            #[cfg(feature = "diagnostics")]
            if let Some(placed) = starts.last() {
                for &(dword, end, computed) in &table_plan.constant_reads {
                    let k = (dword / 8) as usize;
                    let word = match placed.source {
                        Source::Table(at) => self.built_ref(compute, at).words.get(k).copied(),
                        Source::Own(start) => words[start..start + placed.len].get(k).copied(),
                    };
                    if word.is_some_and(|w| w & caipi_shader::emit::CONSTANTS_IN_HEAP != 0)
                        && let Some(View::Constant(address, size)) = crate::descriptor::view(table + k as u64 * 32)
                    {
                        let place = (std::ptr::from_ref(t) as usize, slot, dword);
                        crate::constcheck::read_past(place, address, size, end, computed, || program_of(self.pipeline, t));
                    }
                }
            }
        }
        // A stage that reads no view table here still reads its view.
        let lone = starts.is_empty();
        if lone {
            words.push(host.title_null());
            starts.push(Placed { slot: 0, source: Source::Own(0), len: 1, chunk: 0, offset: 0 });
        }
        // The stage's own lists, together.
        if !words.is_empty() {
            let (chunk, offset) = self.put(list, heap_key, host, words)?;
            for p in starts.iter_mut() {
                if let Source::Own(start) = p.source {
                    (p.chunk, p.offset) = (chunk, offset + start as u64 * 4);
                }
            }
        }
        // One chunk: that of the stage's own lists, written just now, else
        // that of the first table's list. Lists elsewhere are copied into
        // room taken for them together; if that room is in another chunk
        // (the list's scratch memory has gone on to its next), that chunk
        // is the bind's and the rest follow: three rounds at most, the
        // lists in the first chunk, then those in the second.
        let mut target = starts.iter().find(|p| matches!(p.source, Source::Own(_))).unwrap_or(&starts[0]).chunk;
        for _ in 0..3 {
            let away: usize = starts.iter().filter(|p| p.chunk != target).map(|p| p.len).sum();
            if away == 0 {
                break;
            }
            let (chunk, offset, to) = self.place(list, heap_key, host, away)?;
            let mut at = 0;
            for p in starts.iter_mut().filter(|p| p.chunk != target) {
                {
                    let from: &[u32] = match p.source {
                        Source::Table(table) => &self.built_ref(compute, table).words,
                        Source::Own(start) => &words[start..start + p.len],
                    };
                    // SAFETY: room for `away` words at `to`, of the list's
                    // scratch memory, which nothing else writes; `at` and
                    // the list's length are within it.
                    unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), to.add(at), p.len) };
                }
                (p.chunk, p.offset) = (chunk, offset + at as u64 * 4);
                if let Source::Table(table) = p.source {
                    let built = self.built_mut(compute, table);
                    (built.chunk, built.offset) = (p.chunk, p.offset);
                    crate::tablefill::add(crate::tablefill::N::Copied, 1);
                }
                at += p.len;
            }
            target = chunk;
        }
        // Diagnostics: the lists' slots that show a destroyed object
        // (`crate::shows`).
        #[cfg(feature = "diagnostics")]
        if crate::shows::stale_any() {
            for p in starts.iter() {
                let list_words: &[u32] = match p.source {
                    Source::Table(table) => &self.built_ref(compute, table).words,
                    Source::Own(start) => &words[start..start + p.len],
                };
                crate::shows::listed(list_words, |slot| host.cpu(slot).ptr, || program_of(self.pipeline, t));
            }
        }
        let view = if self.last_list_view.0 == heap_key
            && self.last_list_view.1 == target
            && starts.iter().all(|p| p.chunk == target)
        {
            self.last_list_view.2
        } else {
            match self.list_views.get(&(heap_key, target)) {
                Some(&view) if starts.iter().all(|p| p.chunk == target) => {
                    self.last_list_view = (heap_key, target, view);
                    view
                }
                _ => {
                    once!("draw: dropped, a stage's table lists could not be put in one scratch chunk");
                    return None;
                }
            }
        };
        if !lone {
            made.extend(starts.iter().map(|p| (p.slot, (p.offset * 8) as u32)));
        }
        Some(host.gpu_handle(view))
    }

    /// Makes `built` the list of the view table at `table`, descriptor
    /// `first` of `heap`, as `described` lays it out, for a bind by a stage
    /// that reads the entries `reads`, under the counts `now` ([`Built`]).
    /// Where the list does not stand it is built: every entry's slot taken,
    /// the memory of those the stage reads made readable, but for the
    /// entries carried from the list of the fill before ([`Built`]), whose
    /// owed work is then done as a standing list's (and theirs alone: the
    /// build did the work of the entries it found). Where it
    /// stands, a staged slot that may have moved has every entry taken
    /// again, and a count moved leaves owed the work of the entries whose
    /// work lasted until it ([`Lasts`]); then, if any entry is owed, the
    /// work owed by the entries the stage reads is done, and nothing else
    /// is read. None (and the list not made) if the description gives no
    /// layout, an entry needs a single slot and none is free, or there is no
    /// scratch memory.
    #[allow(clippy::too_many_arguments)]
    fn stand(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap: &crate::descriptor::Heap,
        heap_key: usize,
        staged_here: bool,
        (table, first, described): (u64, u32, Described),
        now: Counts,
        reads: Reads<'_>,
        built: &mut Built,
    ) -> Option<()> {
        use crate::tablefill::{self, N};
        let writes = match described {
            Described::Persistent(i) => tablefill::writes(i),
            _ => 0,
        };
        let stands = built.made
            && built.part == self.part
            && built.list == list.id()
            && built.live == self.live.serial()
            && built.heap == heap_key
            && built.writes == writes;
        // Built from what the thread that filled the table told of it.
        if !stands
            && staged_here
            && matches!(described, Described::Transient(_))
            && built.told_under(self.live.serial()).is_some()
        {
            let told = std::mem::take(&mut built.told);
            let place = self.stand_told(list, host, heap_key, (table, first), &told, now.moved, reads, built);
            built.told = told;
            (built.chunk, built.offset) = place?;
            (built.part, built.list, built.live, built.heap, built.writes) =
                (self.part, list.id(), self.live.serial(), heap_key, writes);
            // (No layout: the next fill's list is not built from this one,
            // which kept no records.)
            (built.counts, built.layout, built.made) = (now, 0, true);
            return Some(());
        }
        // The entries with a record: those in the heap ([`entries_in`]).
        let in_heap = entries_in(heap, table);
        let title = |k: u32| (k < in_heap).then_some(first + k);
        let handle = |k: u32| table + u64::from(k) * 32;
        // A transient table's records are read where they lie, once a build
        // (`crate::lean`).
        let lean = crate::lean::on();
        let in_place = lean && matches!(described, Described::Transient(_));
        if !stands {
            // Built from the list of the fill before at this root slot
            // ([`Built`]), where that list would stand now but for the new
            // fill: it stood when this fill was bound, in the same part of
            // the title's list, host list, live serial and view heap, with
            // no staged slot moved since its words were taken, and the
            // layout is the same one and, read now, names the same entries.
            let layout = match described {
                Described::Transient(layout) => layout,
                _ => 0,
            };
            let from_before = std::mem::take(&mut built.prior)
                && layout != 0
                && built.layout == layout
                && built.part == self.part
                && built.list == list.id()
                && built.live == self.live.serial()
                && built.heap == heap_key
                && built.counts.moved == now.moved;
            built.made = false;
            std::mem::swap(&mut built.entries, &mut built.before);
            std::mem::swap(&mut built.bytes, &mut built.before_bytes);
            built.entries.clear();
            built.bytes.clear();
            let count = tablefill::entries(described, &mut built.entries)?;
            if from_before
                && built.entries.len() == built.before.len()
                && (built.records.len() != built.entries.len()
                    || !sized_for(count, built.words.len(), built.at.len()))
            {
                // (Such a build wrote a record past the end.)
                once!(
                    entries = built.entries.len(),
                    records = built.records.len(),
                    words = built.words.len(),
                    at = built.at.len(),
                    count,
                    "descriptor tables: the list before is short of a record, a word or a place for some entry; built whole (said once)"
                );
            }
            let from_before = from_before
                && count == built.count
                && names_the_same(&built.entries, &built.before, built.records.len())
                && sized_for(count, built.words.len(), built.at.len());
            if !from_before {
                built.words.clear();
                built.words.resize(count.max(1) as usize, host.title_null());
                built.at.clear();
                built.at.resize(built.words.len(), 0);
                built.records.clear();
                built.records.resize(built.entries.len(), None);
            }
            // What lasted until a count that moved is owed again by a
            // carried entry, as by a standing list's below.
            let emptied = (built.counts.buffers, built.counts.textures) != (now.buffers, now.textures);
            let opened = built.counts.objects != now.objects;
            // Whether a word is another than the list before had there (the
            // draws recorded before read that list where it lies).
            let mut changed = !from_before;
            let (mut carried, mut next_bytes) = (0u64, 0);
            built.found.clear();
            if from_before {
                built.found.resize(built.words.len().div_ceil(64), 0);
            }
            // The records were just written by the title's thread, on another
            // core: each read below waits for its line to come over. Asked for
            // ahead, the waits overlap.
            let ask = |e: u32| {
                let k = e & tablefill::INDEX;
                if k < in_heap {
                    prefetch(handle(k));
                }
            };
            built.entries.iter().take(RECORDS_AHEAD).for_each(|&e| ask(e));
            // What the records name, once they are there: not of those the
            // list carries, whose views are not read.
            let coming = |built: &Built, i: usize| {
                let k = built.entries.get(i)? & tablefill::INDEX;
                let record = (k < in_heap).then(|| crate::descriptor::record_in_place(handle(k)))?;
                (!from_before || built.records[i] != Some(record)).then(|| crate::descriptor::words_of(record))
            };
            if in_place {
                (0..STAGED_AHEAD).filter_map(|i| coming(built, i)).for_each(crate::descriptor::stage::ask);
            }
            let mut read_here = 0u64;
            for i in 0..built.entries.len() {
                if let Some(&e) = built.entries.get(i + RECORDS_AHEAD) {
                    ask(e);
                }
                if in_place {
                    if let Some(words) = coming(built, i + STAGED_AHEAD) {
                        crate::descriptor::stage::ask(words);
                    }
                    if let Some(words) = coming(built, i + KEPT_AHEAD) {
                        crate::descriptor::stage::ask_kept(words, |n| self.seen.named.test(n));
                    }
                }
                let e = built.entries[i];
                let k = e & tablefill::INDEX;
                let slot = k as TableSlot;
                // SAFETY: an entry of the table in the view heap, 32 bytes.
                // Fast unprotected read for the carry check (80-95% hit rate);
                // seqlock `read_record::<8>` runs only for non-carried entries below,
                // avoiding stripe spin/sleep stalls on unchanged descriptors.
                let record = title(k).map(|_| {
                    if in_place {
                        crate::descriptor::record_in_place(handle(k))
                    } else {
                        unsafe { (handle(k) as *const [u64; 4]).read_unaligned() }
                    }
                });
                // The entry of the list before, if its word was found from
                // this very record; and whether its word names bytes by
                // their place (the slots of those are in the entries' order).
                let before = (from_before && record.is_some() && built.records[i] == record).then(|| built.before[i]);
                let was_bytes = from_before && built.before_bytes.get(next_bytes) == Some(&slot);
                next_bytes += usize::from(was_bytes);
                // Carried: a staged view's slot or the null slot, bytes'
                // place, the place of constants the card reads in place.
                let carries = |old: u32| match Own::of(old) {
                    Own::None => true,
                    Own::Place => was_bytes || built.words[k as usize] & caipi_shader::emit::CONSTANTS_IN_HEAP != 0,
                    Own::View | Own::Refused => false,
                };
                let kept = match before {
                    Some(old) if carries(old) => {
                        #[cfg(feature = "diagnostics")]
                        self.carry_checked(list, title(k), host, heap_key, staged_here, handle(k), old, built.words[k as usize], was_bytes);
                        built.entries[i] = match Lasts::of(old) {
                            Lasts::Counts if emptied => old | OWED,
                            Lasts::Opening if opened => old | OWED,
                            _ => old,
                        };
                        if was_bytes {
                            built.bytes.push(slot);
                        }
                        carried += 1;
                        continue;
                    }
                    // A single slot of the list's own with a view of the
                    // record: taken again for the same record, as at a walk
                    // again. (A constant view's bytes are taken anew.)
                    Some(old) if Own::of(old) != Own::Place => Some((Own::of(old), built.words[k as usize])),
                    _ => None,
                };
                if from_before {
                    built.found[k as usize / 64] |= 1 << (k % 64);
                }
                // Single seqlock-protected 32-byte read reused by both bytes_word_of and list_entry_of.
                // (A transient table's: `record` itself.)
                let raw_words = if in_place {
                    record.map(crate::descriptor::words_of)
                } else {
                    title(k).map(|_| crate::descriptor::read_record::<8>(handle(k)))
                };
                read_here += u64::from(reads.has(k));
                let staged = raw_words.and_then(crate::descriptor::staged_record_of);
                let entry = match staged.as_ref().and_then(|r| bytes_word_of(list, host, r)) {
                    Some(word) => {
                        built.bytes.push(slot);
                        Entry { word, owed: false, lasts: Lasts::List, own: Own::Place }
                    }
                    None => {
                        self.list_entry_of(list, title(k), host, heap_key, staged_here, raw_words, staged, entry_kind(e), reads.has(k), kept)?
                    }
                };
                changed |= entry.word != built.words[k as usize];
                built.words[k as usize] = entry.word;
                built.at[k as usize] = i as u16 + 1;
                built.records[i] = record;
                built.entries[i] = walked(e, &entry);
            }
            built.owe();
            if changed {
                (built.chunk, built.offset) = self.put(list, heap_key, host, &built.words)?;
            }
            (built.part, built.list, built.live, built.heap, built.writes) =
                (self.part, list.id(), self.live.serial(), heap_key, writes);
            (built.counts, built.count, built.layout, built.made) = (now, count, layout, true);
            tablefill::add(if matches!(described, Described::Persistent(_)) { N::BuiltPersistent } else { N::BuiltTransient }, 1);
            tablefill::add(N::Entries, built.entries.len() as u64);
            tablefill::add(N::Bytes, built.bytes.len() as u64);
            tablefill::add(N::EntriesRead, read_here);
            if !from_before {
                return Some(());
            }
            tablefill::add(N::Carries, 1);
            tablefill::add(N::Carried, carried);
            tablefill::add(N::CarriesInPlace, u64::from(!changed));
            // (The work owed by the carried entries this stage reads: below,
            // as a standing list's; not that of the entries found anew,
            // whose work this build did.)
        }
        if built.counts.moved != now.moved {
            // Taken again by the function that built it: a word that changed
            // (a staged view's slot moved) is written with the rest anew, as
            // the draws recorded before read the list where it lies.
            tablefill::add(N::Retaken, 1);
            let mut changed = false;
            for e in &mut built.entries {
                let k = *e & tablefill::INDEX;
                // (Bytes named by their place lie there for the run.)
                if built.bytes.contains(&(k as TableSlot)) {
                    continue;
                }
                let word = &mut built.words[k as usize];
                let kept = match Own::of(*e) {
                    Own::None => None,
                    own => Some((own, *word)),
                };
                let entry =
                    self.list_entry(list, title(k), host, heap_key, staged_here, handle(k), entry_kind(*e), reads.has(k), kept);
                let Some(entry) = entry else {
                    built.made = false;
                    return None;
                };
                changed |= entry.word != *word;
                *word = entry.word;
                *e = walked(*e, &entry);
            }
            built.owe();
            if changed {
                let Some(place) = self.put(list, heap_key, host, &built.words) else {
                    built.made = false;
                    return None;
                };
                (built.chunk, built.offset) = place;
            }
            built.counts = now;
            return Some(());
        }
        if built.counts != now {
            // What lasted until a count that moved is owed again: bits
            // emptied, a write lock on a buffer object opened.
            let emptied = (built.counts.buffers, built.counts.textures) != (now.buffers, now.textures);
            let opened = built.counts.objects != now.objects;
            if emptied {
                tablefill::add(N::Emptied, 1);
            }
            if opened {
                tablefill::add(N::Opened, 1);
            }
            for e in &mut built.entries {
                match Lasts::of(*e) {
                    Lasts::Counts if emptied => *e |= OWED,
                    Lasts::Opening if opened => *e |= OWED,
                    _ => {}
                }
            }
            built.owe();
            built.counts = now;
        }
        // Nothing owed by any entry: nothing to read.
        if built.owed == 0 {
            built.found.clear();
            if stands {
                tablefill::add(N::Found, 1);
                tablefill::add(N::Skipped, 1);
            }
            return Some(());
        }
        // The work owed by the entries this stage reads: those it names,
        // then those the bind selects beside them.
        // A transient table's records are those its list was built from.
        let recorded = |built: &Built, i: usize| built.records.get(i).copied().flatten().map(crate::descriptor::words_of);
        // (`CAIPI_CPU_PACK`) The staged slot an entry's word names: what its
        // view asks of the list is said beside the slot, and the word is what
        // the record names (the counts are `now`'s), so neither is looked at.
        let slotted = |built: &Built, k: usize| {
            let own = reads.views.then(|| Own::of(built.entries[usize::from(built.at[k]) - 1]));
            (own == Some(Own::None)).then(|| crate::descriptor::stage::numbered(built.words[k])).flatten()
        };
        if in_place || reads.views {
            for at in 0..built.owing.len().min(reads.bits.len()) {
                let mut both = built.owing[at] & reads.bits[at] & !built.found.get(at).copied().unwrap_or(0);
                while both != 0 {
                    let k = at * 64 + both.trailing_zeros() as usize;
                    if let Some(n) = slotted(built, k) {
                        crate::descriptor::stage::ask_met(n);
                    } else if in_place {
                        match recorded(built, usize::from(built.at[k]) - 1) {
                            Some(words) => crate::descriptor::stage::ask(words),
                            // (A list told kept no records: [`State::stand_told`].)
                            None if built.records.is_empty() && (k as u32) < in_heap => prefetch(handle(k as u32)),
                            None => {}
                        }
                    }
                    both &= both - 1;
                }
            }
        }
        let mut worked = 0;
        let mut tally = tablefill::Met::default();
        let meets = Meets { now: crate::descriptor::stage::use_now(), more: reads.more };
        let mut clock = crate::told::Clock::start(crate::told::Place::Later);
        // The entry of this bind whose answer is compared, if one is.
        let compared = (reads.views && crate::told::check_later()).then(|| 1 + crate::told::sample(table, meets.now, u64::from(built.owed)));
        let mut work = |state: &mut Self, built: &mut Built, k: u32| {
            let i = usize::from(built.at[k as usize]) - 1;
            let e = built.entries[i];
            worked += 1;
            let met = slotted(built, k as usize).map(|n| {
                let met = state.meet(list, n, entry_kind(e), || (true, false), meets, &mut tally);
                if compared.is_some_and(|nth| nth == worked || crate::told::check()) {
                    state.met_checked(list, handle(k), built.words[k as usize], entry_kind(e), met, &mut tally);
                }
                met
            });
            // A list told kept no records: a staged view the list has made
            // ready since is so by its bits (its slot has not moved: the
            // counts are `now`'s), else its record is read where it lies.
            let told = in_place && built.records.is_empty();
            let asked = matches!(met, None | Some(Meeting::Asked));
            let ready = built.told.get(i + 1).copied().filter(|_| asked && told && Own::of(e) == Own::None).and_then(|t| {
                let word = crate::told::word(t);
                let staged = crate::told::form(t) == crate::told::Form::Staged && word == built.words[k as usize];
                let n = crate::descriptor::stage::numbered(word).filter(|&n| staged && state.seen.named.test(n))?;
                state.seen.ready(list, n, entry_kind(e), crate::told::texture(t))
            });
            let record = if !in_place || !asked {
                None
            } else if told && ready.is_none() && k < in_heap {
                Some(crate::descriptor::words_of(crate::descriptor::record_in_place(handle(k))))
            } else {
                recorded(built, i)
            };
            let done = match met {
                Some(Meeting::Ready(lasts)) => Some(lasts),
                Some(Meeting::Owed) => None,
                _ => ready.or_else(|| state.read_entry(list, title(k), built.words[k as usize], handle(k), record, entry_kind(e))),
            };
            if let Some(lasts) = done {
                built.entries[i] = e & !(OWED | 3 << LASTS_SHIFT) | (lasts as u32) << LASTS_SHIFT;
                built.owed -= 1;
                built.owing[k as usize / 64] &= !(1 << (k % 64));
                built.lasts_mask |= lasts.bit();
            }
            clock.lap_as(crate::told::Form::Staged);
        };
        for at in 0..built.owing.len().min(reads.bits.len()) {
            let mut both = built.owing[at] & reads.bits[at] & !built.found.get(at).copied().unwrap_or(0);
            while both != 0 {
                work(self, built, at as u32 * 64 + both.trailing_zeros());
                both &= both - 1;
            }
        }
        for &k in reads.picks {
            if !reads.names(k) && built.owes(k) && !built.found.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0) {
                work(self, built, k);
            }
        }
        built.found.clear();
        if reads.views && worked != 0 {
            tablefill::met(&tally);
        }
        if !stands {
            // (A list just built: not a bind of a standing list.)
        } else if worked == 0 {
            tablefill::add(N::Found, 1);
        } else {
            tablefill::add(N::Worked, 1);
            tablefill::add(N::WorkedEntries, worked);
        }
        Some(())
    }

    /// The list of the table at `table` (descriptor `first` of its heap) made
    /// in `built` from `told` ([`crate::told`]), for a bind by a stage that
    /// reads the entries `reads`: where its words lie. Each entry is what
    /// [`State::stand`]'s build finds for its record, without a look at the
    /// record: a staged view the host list named already with nothing left to
    /// make readable for this stage by the list's bits alone, bytes of the fed
    /// heap by their place. Any other is found from its record, as there: a
    /// view the list meets for the first time, one the stage reads that has
    /// work owed, one that was not told. Where a slot has moved since the
    /// fill (`moved`: the count the list is to stand under), a staged view's
    /// is looked up again: its record may name another by now. None if an
    /// entry needs a single slot and none is free, or there is no scratch
    /// memory.
    ///
    /// With `CAIPI_CPU_PACK` ([`Reads::views`]) a staged view the list has not
    /// met, or that has work owed, is not found from its record either: the
    /// slot told shows it while the state is live, and what it asks of the
    /// list is said beside the slot ([`State::meet`]). In the city most ask
    /// nothing (12/22: streamed textures), and each was looked for again at
    /// every table that held it.
    #[allow(clippy::too_many_arguments)]
    fn stand_told(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        (table, first): (u64, u32),
        told: &[u64],
        moved: u64,
        reads: Reads<'_>,
        built: &mut Built,
    ) -> Option<(usize, u64)> {
        use crate::descriptor::stage;
        use crate::tablefill::{self, N};
        use crate::told::{self, Form};
        built.made = false;
        built.prior = false;
        let count = told::count(told[0]);
        let same = told::moved(told[0]) == moved as u32;
        let told = &told[1..];
        let handle = |k: u32| table + u64::from(k) * 32;
        // The records that will be read, for the views the list has not met,
        // asked for ahead of the walk: they lie with another core.
        let (views, more) = (reads.views, reads.more);
        for &t in told {
            let met = match told::form(t) {
                // (What it asks was asked for at the table's bind: what the
                // view shows is, now, [`State::set_table_noted`].)
                Form::Staged if same && views => {
                    stage::numbered(told::word(t)).map(|n| if more { stage::ask_shown(n) } else { stage::ask_met(n) }).is_some()
                }
                Form::Staged => same && stage::numbered(told::word(t)).is_some_and(|n| self.seen.named.test(n)),
                form => form != Form::Late,
            };
            if !met {
                prefetch(handle(told::slot(t)));
            }
        }
        let check = told::check_now();
        if check {
            told::checked(table, told, host);
        }
        // The entry whose answer by its slot is compared, if one is.
        let mut tally = tablefill::Met::default();
        let meets = Meets { now: stage::use_now(), more };
        let compared = (check && views).then(|| told::sample(table, meets.now, told.len() as u64) as usize);
        let null = host.title_null();
        let len = count.max(1) as usize;
        built.count = count;
        built.words.clear();
        built.words.resize(len, null);
        built.at.clear();
        built.at.resize(len, 0);
        built.entries.clear();
        built.bytes.clear();
        built.records.clear();
        built.found.clear();
        built.owing.clear();
        built.owing.resize(len.div_ceil(64), 0);
        (built.owed, built.lasts_mask) = (0, 0);
        let (mut fed, mut late) = (false, 0u64);
        let mut clock = told::Clock::start(told::Place::Listed);
        for (i, &t) in told.iter().enumerate() {
            let (k, word) = (told::slot(t), told::word(t));
            let e = k | told::class(t) << tablefill::CLASS_SHIFT;
            let place = |word| Entry { word, owed: false, lasts: Lasts::List, own: Own::Place };
            if views
                && !more
                && let Some(&t) = told.get(i + KEPT_AHEAD)
                && told::form(t) == Form::Staged
                && let Some(n) = stage::numbered(told::word(t))
            {
                stage::ask_shown(n);
            }
            let wants = || (reads.has(k), reads.later(k));
            let known = match told::form(t) {
                Form::Null => Some(Entry { word: null, owed: false, lasts: Lasts::List, own: Own::None }),
                Form::NullConstants => Some(place(self.null_constants(heap_key, host)?)),
                Form::Constants => {
                    fed = true;
                    Some(place(word))
                }
                Form::Bytes => {
                    fed = true;
                    built.bytes.push(k as TableSlot);
                    Some(place(word))
                }
                Form::Staged if !(same || told::stands(handle(k), word)) => None,
                Form::Staged if views => stage::numbered(word).and_then(|n| {
                    let met = self.meet(list, n, entry_kind(e), wants, meets, &mut tally);
                    if compared.is_some_and(|at| at == i || told::check()) && (reads.has(k) || matches!(met, Meeting::Ready(_))) {
                        self.met_checked(list, handle(k), word, entry_kind(e), met, &mut tally);
                    }
                    met.entry(word)
                }),
                Form::Staged => stage::numbered(word).filter(|&n| self.seen.named.test(n)).and_then(|n| {
                    let ready = self.seen.ready(list, n, entry_kind(e), told::texture(t));
                    (ready.is_some() || !reads.has(k)).then(|| Entry {
                        word,
                        owed: ready.is_none(),
                        lasts: ready.unwrap_or(Lasts::Counts),
                        own: Own::None,
                    })
                }),
                Form::Late => None,
            };
            let entry = match known {
                Some(entry) => entry,
                None => {
                    late += 1;
                    let words = crate::descriptor::words_of(crate::descriptor::record_in_place(handle(k)));
                    let staged = crate::descriptor::staged_record_of(words);
                    match staged.as_ref().and_then(|r| bytes_word_of(list, host, r)) {
                        Some(word) => {
                            built.bytes.push(k as TableSlot);
                            place(word)
                        }
                        None => {
                            if views && told::form(t) == Form::Late {
                                tally.add(late_kind(words, staged.as_ref()));
                            }
                            // The slot the list has for a view its record
                            // names by its words alone.
                            let by_words = staged.as_ref().filter(|_| views).and_then(stage::by_words);
                            let live = self.live.serial();
                            let again = by_words
                                .and_then(|key| self.by_words.under(live, moved).get(&key).copied())
                                .and_then(|word| {
                                    tally.add(tablefill::M::LateAgain);
                                    let met = self.meet(list, stage::numbered(word)?, entry_kind(e), wants, meets, &mut tally);
                                    if compared.is_some_and(|at| at == i || told::check()) && (reads.has(k) || matches!(met, Meeting::Ready(_))) {
                                        self.met_checked(list, handle(k), word, entry_kind(e), met, &mut tally);
                                    }
                                    met.entry(word)
                                });
                            match again {
                                Some(entry) => entry,
                                None => {
                                    let mut entry = self.list_entry_of(
                                        list,
                                        Some(first + k),
                                        host,
                                        heap_key,
                                        true,
                                        Some(words),
                                        staged,
                                        entry_kind(e),
                                        reads.has(k),
                                        None,
                                    )?;
                                    if views
                                        && entry.own == Own::None
                                        && let Some(n) = stage::numbered(entry.word)
                                    {
                                        if let Some(key) = by_words {
                                            self.by_words.under(live, moved).insert(key, entry.word);
                                        }
                                        // (Nothing owed where the view asks
                                        // nothing, or asks what a later stage's
                                        // read of it needs.)
                                        if entry.owed
                                            && let Meeting::Ready(lasts) =
                                                self.meet(list, n, entry_kind(e), || (false, reads.later(k)), meets, &mut tally)
                                        {
                                            (entry.owed, entry.lasts) = (false, lasts);
                                            if compared.is_some_and(|at| at == i || told::check()) {
                                                self.met_checked(list, handle(k), entry.word, entry_kind(e), Meeting::Ready(lasts), &mut tally);
                                            }
                                        }
                                    }
                                    entry
                                }
                            }
                        }
                    }
                }
            };
            built.words[k as usize] = entry.word;
            built.at[k as usize] = i as u16 + 1;
            built.lasts_mask |= entry.lasts.bit();
            if entry.owed {
                built.owing[k as usize / 64] |= 1 << (k % 64);
                built.owed += 1;
            }
            built.entries.push(walked(e, &entry));
            clock.lap(t);
        }
        if fed {
            self.hold_fed(list);
        }
        tablefill::add(N::BuiltTransient, 1);
        tablefill::add(N::Told, 1);
        tablefill::add(N::ToldMoved, u64::from(!same));
        tablefill::add(N::Entries, built.entries.len() as u64);
        tablefill::add(N::Bytes, built.bytes.len() as u64);
        tablefill::add(N::EntriesRead, late);
        if views {
            tablefill::met(&tally);
        }
        self.put(list, heap_key, host, &built.words)
    }

    /// What the list has to do for the view in staging slot `n`, which one of
    /// its tables names in an entry of class `kind`, done as `readable` and
    /// [`Seen`] do it but from what is said beside the slot
    /// (`crate::descriptor::stage::Needs`): no record, entry or view is read.
    /// The state is live since before the slot was found or told, so the slot
    /// shows what was said of it, and what it lends is there, until the
    /// state's lists end. `wants`: whether the binding stage reads the entry,
    /// and whether a stage bound after it does; for the latter only what the
    /// slot says in full is done, the rest is left owed to that stage. With the
    /// part `views2` ([`Meets::more`]) a view whose use its slot does not say is
    /// lent by it, and `readable` finds the use from the view as it does from
    /// one looked up by the record: the same one, the slot being the one the
    /// record names still.
    fn meet(
        &mut self,
        list: &HostList,
        n: usize,
        kind: ResourceType,
        wants: impl FnOnce() -> (bool, bool),
        meets: Meets,
        tally: &mut crate::tablefill::Met,
    ) -> Meeting {
        use crate::descriptor::stage::{self, Needs};
        use crate::tablefill::M;
        const SHADER_READ: u32 = 0x40 | 0x80;
        let needs = stage::meet(n, meets.now, meets.more);
        if matches!(needs, Needs::Nothing) {
            tally.add(M::Nothing);
            return Meeting::Ready(Lasts::List);
        }
        let (mine, later) = wants();
        let wanted = mine || later;
        // (A write through any copy but the fed heap's is declared at every
        // use, by whether the binding stage stores: `readable`.)
        let read = kind != ResourceType::Uav;
        // (Only what nothing but the host list's state is asked for: the
        // copy's range is for the diagnostics.)
        let hold = |copy: stage::Lent<crate::shadow::Shadow>| {
            copy.with(|copy| copy.owned_use(list, copy.span().0, 0, Ask::sized(Who::TableSrv, 0)));
        };
        let (what, lasts) = match needs {
            Needs::Fed if wanted || self.fed_held == list.id() => {
                self.hold_fed(list);
                (M::Fed, Lasts::List)
            }
            Needs::HeldAny(copy) if wanted || self.seen.owned_write.test(n) => {
                if !self.seen.owned_write.test(n) {
                    hold(copy);
                    self.seen.made_ready(list, n, Steady::Held { writes: true });
                }
                if kind == ResourceType::Uav {
                    tally.add(M::HeldWritten);
                }
                (M::Held, Lasts::List)
            }
            Needs::Held(copy) if read && (wanted || self.seen.owned_read.test(n)) => {
                if !self.seen.owned_read.test(n) {
                    hold(copy);
                    self.seen.made_ready(list, n, Steady::Held { writes: false });
                }
                (M::Held, Lasts::List)
            }
            Needs::Object(copy) if read && (wanted || self.seen.object_read.test(n)) => {
                if !self.seen.object_read.test(n) {
                    hold(copy);
                    self.seen.made_ready(list, n, Steady::Object);
                }
                (M::Object, Lasts::Opening)
            }
            Needs::Texture(copy) if kind == ResourceType::Srv && (wanted || self.seen.ready(list, n, kind, true).is_some()) => {
                if self.seen.ready(list, n, kind, true).is_none() {
                    // (The title's texture is asked for a write's note only.)
                    copy.with(|copy| list.uses(std::ptr::null_mut(), copy, SHADER_READ));
                    self.seen.made_ready(list, n, Steady::Texture);
                }
                (M::Texture, Lasts::Counts)
            }
            Needs::TextureEach(copy) if kind == ResourceType::Srv && mine => {
                copy.with(|copy| list.uses(std::ptr::null_mut(), copy, SHADER_READ));
                self.seen.named.set(n);
                tally.add(M::TextureEach);
                return Meeting::Owed;
            }
            Needs::View(view) if mine => {
                tally.add(M::Lent);
                let taken = stage::Taken::lent(view);
                self.seen.named.set(n);
                if let Some(lasts) = self.seen.ready(list, n, kind, taken.is_texture()) {
                    return Meeting::Ready(lasts);
                }
                return match readable(list, kind, taken.view(), Some(&taken)) {
                    Some(steady) => {
                        self.seen.made_ready(list, n, steady);
                        Meeting::Ready(steady.lasts())
                    }
                    None => Meeting::Owed,
                };
            }
            _ if mine => {
                tally.add(M::Asked);
                return Meeting::Asked;
            }
            _ => {
                self.seen.named.set(n);
                tally.add(M::Left);
                return Meeting::Owed;
            }
        };
        tally.add(what);
        if !mine && later {
            tally.add(M::Ahead);
        }
        Meeting::Ready(lasts)
    }

    /// `CAIPI_CPU_PACK`, one table in 64 while the pack is measured, every one
    /// with `CAIPI_CPU_PACK_CHECK`: what [`State::meet`] came to for the entry
    /// whose record is at `handle` and whose word is `word`, beside the way
    /// through the view: that way (`readable`) must find nothing left to note,
    /// to hold or to do in the list ([`HostList::uses_key`],
    /// [`HostList::notes_key`]: what it leaves there is seen as it is left, so
    /// that it makes good what it finds missing hides nothing), and give the
    /// same answer. A view that answers no more is counted apart, and so is a
    /// buffer object's where a write lock opened since the bind began; a
    /// difference is a fault, and the first are said.
    #[cold]
    fn met_checked(
        &mut self,
        list: &HostList,
        handle: u64,
        word: u32,
        kind: ResourceType,
        met: Meeting,
        tally: &mut crate::tablefill::Met,
    ) {
        use crate::descriptor::stage;
        use crate::tablefill::M;
        if matches!(met, Meeting::Asked) {
            return;
        }
        let taken = crate::descriptor::staged_record(handle).and_then(|r| stage::find(&r, &self.live));
        let Some(taken) = taken else {
            tally.add(M::Gone);
            return;
        };
        if taken.index() != word {
            tally.add(M::Elsewhere);
            return;
        }
        let (uses, (steps, notes)) = (list.uses_key(), list.notes_key());
        let steady = readable(list, kind, taken.view(), Some(&taken));
        let (uses_after, (steps_after, notes_after)) = (list.uses_key(), list.notes_key());
        // (A lock opened since: that use of the object noted it, rightly.)
        if matches!(met, Meeting::Ready(Lasts::Opening)) && crate::bufobj::opened() != self.seen.opened {
            tally.add(M::Gone);
            return;
        }
        tally.add(M::Compared);
        // (A write through a copy that is put back is a step at every use.)
        let held = notes == notes_after && (steps == steps_after || matches!(met, Meeting::Owed));
        let lent = !stage::numbered(word).is_some_and(|n| stage::lends_another(n, &taken));
        let noted = uses == uses_after && lent;
        let same = match (met, steady) {
            // (A texture of the registry's gives no steady answer that way: it
            // was asked again at every read, for nothing. Nor does a write
            // through a copy of which the list needs its hold alone.)
            (Meeting::Ready(Lasts::List), None) => {
                crate::texevents::takes(taken.view())
                    || kind == ResourceType::Uav && taken.answer().is_some_and(|((copy, ..), ..)| copy.writes_only_held())
            }
            (Meeting::Ready(Lasts::List), Some(Steady::Any | Steady::Held { .. }))
            | (Meeting::Ready(Lasts::Opening), Some(Steady::Object))
            | (Meeting::Ready(Lasts::Counts), Some(Steady::Texture | Steady::Read))
            | (Meeting::Owed, None) => true,
            _ => false,
        };
        if held && noted && same {
            return;
        }
        tally.add(M::Different);
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                handle = format_args!("{handle:#x}"),
                word = format_args!("{word:#x}"),
                kind = ?kind,
                ready = matches!(met, Meeting::Ready(_)),
                held,
                noted,
                lent,
                steady = steady.is_some(),
                "views met by their slots: the way through the view finds more to do than the slot said, or another \
                 answer (CAIPI_CPU_PACK, part views; the first 8 are said)"
            );
        }
    }

    /// Diagnostics builds: the word a build finds
    /// for the record at `handle`, against `word`, which the list carries
    /// for it from the list before as entry `old`. Found as a build finds it
    /// for a stage that does not read the entry (a view not staged yet is
    /// made, nothing is made readable). The first differences are said.
    #[cfg(feature = "diagnostics")]
    #[allow(clippy::too_many_arguments)]
    fn carry_checked(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        old: u32,
        word: u32,
        was_bytes: bool,
    ) {
        use crate::tablefill::{self, N};
        let found = if was_bytes {
            bytes_word(list, host, handle)
        } else {
            self.list_entry(list, title, host, heap_key, staged_here, handle, entry_kind(old), false, None)
                .filter(|e| e.own == Own::of(old))
                .map(|e| e.word)
        };
        tablefill::add(N::CarryCompared, 1);
        if found == Some(word) {
            return;
        }
        // A slot of a set of views of per-frame memory that ended (a new
        // frame began, or the set was full): a build makes the view again
        // in the thread's new set, and the list's word shows the same view
        // until the list ends (`stage::moved`), as a standing list's does.
        let record = crate::descriptor::staged_record(handle);
        if !was_bytes && Own::of(old) == Own::None && crate::descriptor::stage::of_ended_set(word) {
            tablefill::add(N::CarrySetEnded, 1);
            return;
        }
        tablefill::add(N::CarryDifferent, 1);
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                handle = format_args!("{handle:#x}"),
                word = format_args!("{word:#x}"),
                found = ?found.map(|w| format!("{w:#x}")),
                was_bytes,
                own = Own::of(old) as u32,
                record = ?record.map(|r| format!("i {:#x} generation {:#x} carried {:x?}", r.i, r.generation, r.carried)),
                quick = ?record.as_ref().and_then(crate::descriptor::stage::quick).map(|q| format!("{:#x} carried {}", q.index, q.carried)),
                "table lists: a list carries for a record another word than a build finds (the first 8 are said)"
            );
        }
    }

    /// The memory of a list's entry made readable for a stage that reads
    /// it, at a bind after the one that took its slot: `word` is the list's
    /// word for the record at `handle`, an entry its layout names as `kind`,
    /// and stands ([`Built`]). Whether nothing is owed at its next read, and
    /// for how long: the list's bits say its staged slot is ready
    /// ([`Seen`]), or `readable` gave a steady answer. The view is the one
    /// the record names, found with nothing taken or made: a staged view at
    /// the slot the record gives with one load (`stage::quick`), else the
    /// record's own view. `title`: as for [`State::list_entry`]. `record`:
    /// the record's words, where they are known (else read at `handle`).
    #[allow(clippy::too_many_arguments)]
    fn read_entry(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        word: u32,
        handle: u64,
        record: Option<[u32; 8]>,
        kind: ResourceType,
    ) -> Option<Lasts> {
        use crate::descriptor::stage;
        if title.is_none() {
            return Some(Lasts::List);
        }
        if let Some(r) = record.map_or_else(|| crate::descriptor::staged_record(handle), crate::descriptor::staged_record_of)
            && let Some(q) = stage::quick(&r)
            && q.index == word
            && let Some(n) = stage::numbered(word)
        {
            if self.seen.named.test(n)
                && let Some(lasts) = self.seen.ready(list, n, kind, q.texture)
            {
                #[cfg(feature = "diagnostics")]
                self.repeat_checked(list, &r, !q.texture);
                count_view(Sight::Repeat);
                return Some(lasts);
            }
            if let Some(taken) = stage::find_hint(&r, &self.live, Some(q.hint))
                && taken.index() == word
            {
                return match readable(list, kind, taken.view(), Some(&taken)) {
                    Some(steady) if self.seen.named.test(n) => {
                        self.seen.made_ready(list, n, steady);
                        Some(steady.lasts())
                    }
                    _ => None,
                };
            }
        }
        match record.map_or_else(|| crate::descriptor::view(handle), crate::descriptor::view_of) {
            Some(View::Constant(..)) | None => Some(Lasts::List),
            Some(view) => readable(list, kind, &view, None).map(Steady::lasts),
        }
    }

    /// Non-allocating mutable lookup of an existing [`Built`] for the standing fast path.
    #[inline]
    fn built_mut_opt(&mut self, compute: bool, at: At) -> Option<&mut Built> {
        match at {
            At::Slot(slot) => self.table_slots[usize::from(compute)]
                .get_mut(usize::from(slot))
                .map(|s| {
                    s.used = true;
                    s.built.as_mut()
                }),
            At::Persistent(i) => self.persistent.get_mut(&i).map(Box::as_mut),
        }
    }

    /// The list at `at` (a root slot's of graphics or of compute, or a
    /// persistent table's), made empty where there is none yet.
    fn built_mut(&mut self, compute: bool, at: At) -> &mut Box<Built> {
        match at {
            At::Slot(slot) => {
                let at = &mut self.table_slots[usize::from(compute)][usize::from(slot)];
                at.used = true;
                &mut at.built
            }
            At::Persistent(i) => {
                let pool = &mut self.built_pool;
                self.persistent.entry(i).or_insert_with(|| pool.pop().unwrap_or_default())
            }
        }
    }

    /// The list at `at`, which [`State::built_mut`] has made.
    fn built_ref(&self, compute: bool, at: At) -> &Built {
        match at {
            At::Slot(slot) => &self.table_slots[usize::from(compute)][usize::from(slot)].built,
            At::Persistent(i) => &self.persistent[&i],
        }
    }

    /// Room for `n` words of lists in `list`'s scratch memory: the chunk
    /// they lie in (its buffer, as a number), their byte offset there and
    /// their CPU address. The chunk's raw view, what a stage reads its
    /// lists through (`t<SLOT_TABLES>`), is made at a single slot of the
    /// list's own when a list first lies in the chunk. None without scratch
    /// memory or a free slot.
    fn place(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        n: usize,
    ) -> Option<(usize, u64, *mut u32)> {
        // (The chunk's buffer is lent for this call, not counted: the list
        // holds the chunk until its reset, `HostList::scratch_view`.)
        let Some((buffer, offset, to)) = list.scratch_words(n) else {
            once!("draw: dropped, no scratch memory for a stage's table lists");
            return None;
        };
        let chunk = buffer.as_raw() as usize;
        if (self.last_list_view.0 != heap_key || self.last_list_view.1 != chunk)
            && !self.list_views.contains_key(&(heap_key, chunk))
        {
            let view = self.single(heap_key, host)?;
            // SAFETY: a live buffer.
            let width = unsafe { buffer.GetDesc() }.Width;
            host.raw_at(view, &buffer, 0, width);
            self.list_views.insert((heap_key, chunk), view);
            self.last_list_view = (heap_key, chunk, view);
        }
        Some((chunk, offset, to))
    }

    /// `words` written into `list`'s scratch memory ([`State::place`]):
    /// their chunk and byte offset.
    fn put(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        words: &[u32],
    ) -> Option<(usize, u64)> {
        let (chunk, offset, to) = self.place(list, heap_key, host, words.len())?;
        // SAFETY: room for these words of the list's scratch memory, which
        // nothing else writes.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len()) };
        Some((chunk, offset))
    }

    /// The word a table's list holds for the record at `handle`, an entry
    /// its layout names as `kind`: the host view slot of its staged view; a
    /// single slot of the list's own for a view not staged here; the null
    /// slot for no view. For a constant view, where its constants lie: their
    /// offset in the heap view, or a single slot of the list's own made a
    /// raw view of them ([`table_constants`]). `read`: the binding stage
    /// reads the entry, and the view's memory is made readable for `kind`.
    /// The entry says whether that work is owed at its next read by a
    /// stage: unless the list's bits say its staged slot is ready
    /// ([`Seen`]), or `readable` gave a steady answer for a view at a slot
    /// of the list's own; and how long the work done stands ([`Lasts`]). A
    /// constant view's place owes nothing while the list stands: its bytes
    /// were asked for when it was made. None if a single slot is needed and
    /// none is free. `title`: the index of the record's descriptor in its
    /// heap, none past the heap's end (the caller's [`entries_in`]).
    ///
    /// `kept`: at a walk again of a list, the entry's word as built when it
    /// is the list's own ([`Own`]): taken again where the record still asks
    /// for that kind of word, with its view's memory made readable again and
    /// nothing made.
    ///
    /// A staged slot the list named already whose view the list made
    /// readable with nothing left to do ([`Seen`]) is named with no more
    /// work: its record's slot is found with one load
    /// (`crate::descriptor::stage::quick`). Otherwise the view is taken
    /// (found, or made now; nothing is held for it, [`State::live`]) and
    /// made readable.
    #[allow(clippy::too_many_arguments)]
    fn list_entry(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        kind: ResourceType,
        read: bool,
        kept: Option<(Own, u32)>,
    ) -> Option<Entry> {
        let raw_words = title.map(|_| crate::descriptor::read_record::<8>(handle));
        let record = raw_words.and_then(crate::descriptor::staged_record_of);
        self.list_entry_of(list, title, host, heap_key, staged_here, raw_words, record, kind, read, kept)
    }

    #[allow(clippy::too_many_arguments)]
    fn list_entry_of(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        raw_words: Option<[u32; 8]>,
        record: Option<crate::descriptor::Record>,
        kind: ResourceType,
        read: bool,
        kept: Option<(Own, u32)>,
    ) -> Option<Entry> {
        use crate::descriptor::stage::{self, Found, Got};
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let count = |_what: usize| {
            #[cfg(feature = "diagnostics")]
            drawstat::add(_what, 1);
        };
        #[cfg(feature = "diagnostics")]
        let (staged_kind, constant_kind, single_kind, null_kind, elsewhere_kind) =
            (drawstat::LIST_STAGED, drawstat::LIST_CONSTANT, drawstat::LIST_SINGLE, drawstat::LIST_NULL, drawstat::LIST_ELSEWHERE);
        #[cfg(feature = "diagnostics")]
        let constant_made_kind = drawstat::CONSTANTS_MADE;
        #[cfg(not(feature = "diagnostics"))]
        let (staged_kind, constant_kind, single_kind, null_kind, elsewhere_kind, constant_made_kind) = (0, 0, 0, 0, 0, 0);
        // The word kept for the entry, if it was of this kind.
        let kept_as = |own: Own| kept.and_then(|(was, word)| (was == own).then_some(word));
        // Diagnostics: an entry the layout names as constants whose record
        // is another view's (the stage reads that view's slot as a raw view
        // of constants).
        let as_constants = || {
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OTHER_RECORD, u64::from(kind == ResourceType::Cbv));
        };
        if title.is_none() {
            count(null_kind);
            return Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None });
        }
        // Named by the list already, with nothing left to make readable (or
        // nothing to make readable now: the stage does not read it).
        let mut quick_hint = None;
        if staged_here
            && let Some(r) = &record
            && let Some(q) = stage::quick(r)
        {
            quick_hint = Some(q.hint);
            if let Some(n) = stage::numbered(q.index)
                && self.seen.named.test(n)
            {
                let ready = self.seen.ready(list, n, kind, q.texture);
                if ready.is_some() || !read {
                    #[cfg(feature = "diagnostics")]
                    self.repeat_checked(list, r, read && !q.texture);
                    count_view(if q.carried { Sight::Carried } else { Sight::Table });
                    count_view(Sight::Repeat);
                    count(staged_kind);
                    as_constants();
                    let lasts = ready.unwrap_or(Lasts::Counts);
                    return Some(Entry { word: q.index, owed: ready.is_none(), lasts, own: Own::None });
                }
            }
        }
        // What follows a view's slot: its memory made readable if the stage
        // reads the entry.
        let after = |view: &View, staged: Option<&stage::Taken>| {
            if read { readable(list, kind, view, staged) } else { None }
        };
        // A buffer view the stage reads left null: counted by why for the
        // stage's program (`crate::nullviews`).
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        let null_read = |_view: &View| {
            #[cfg(feature = "diagnostics")]
            if read {
                crate::nullviews::note(crate::nullviews::buffer_why(crate::nullviews::last()), 0, 0, _view);
            }
        };
        let view = match record {
            Some(r) if staged_here => match stage::take_hint(&r, &self.live, quick_hint) {
                Got::Staged(taken) => {
                    // What its making noted (a structured view read raw).
                    #[cfg(feature = "diagnostics")]
                    let why = taken.why();
                    #[cfg(not(feature = "diagnostics"))]
                    let why = 0;
                    #[cfg(feature = "diagnostics")]
                    if read {
                        crate::nullviews::note(crate::nullviews::buffer_why(why), 0, 0, taken.view());
                    }
                    let index = taken.index();
                    let n = stage::numbered(index);
                    count_view(match (taken.made, taken.found) {
                        (true, _) => Sight::Made,
                        (false, Found::Table) => Sight::Table,
                        (false, Found::Carried) => Sight::Carried,
                        (false, Found::Fallback) => Sight::Fallback,
                    });
                    match n {
                        Some(n) if self.seen.named.test(n) => count_view(Sight::Repeat),
                        _ => {
                            count_view(Sight::First);
                            if let Some(n) = n {
                                self.seen.named.set(n);
                            }
                        }
                    }
                    let texture = taken.is_texture();
                    debug_assert_eq!(texture, crate::descriptor::host::is_texture_view(taken.view()));
                    // (A view whose making noted something is made
                    // readable at every use: the note is counted so.)
                    if !n.is_some_and(|n| self.seen.ready(list, n, kind, texture).is_some())
                        && let Some(steady) = after(taken.view(), Some(&taken))
                        && let Some(n) = n
                        && why == 0
                    {
                        self.seen.made_ready(list, n, steady);
                    }
                    // Owed at its next read unless the list's bits say the
                    // slot is ready for the kind.
                    let ready = n.and_then(|n| self.seen.ready(list, n, kind, texture));
                    count(staged_kind);
                    as_constants();
                    let lasts = ready.unwrap_or(Lasts::Counts);
                    return Some(Entry { word: index, owed: ready.is_none(), lasts, own: Own::None });
                }
                Got::Direct(view) | Got::Other(view) => Some(view),
                Got::Refused(view) => {
                    null_read(&view);
                    let index = match kept_as(Own::Refused) {
                        Some(index) => index,
                        None => {
                            let index = self.single(heap_key, host)?;
                            host.make_null_for(index, &view);
                            index
                        }
                    };
                    let steady = after(&view, None);
                    count(single_kind);
                    as_constants();
                    return Some(Entry { word: index, owed: steady.is_none(), lasts: lasts_of(steady), own: Own::Refused });
                }
                Got::Gone => None,
            },
            _ => {
                let view = raw_words.and_then(crate::descriptor::view_of);
                if record.is_some() && view.as_ref().is_some_and(|v| !matches!(v, View::Constant(..))) {
                    count(elsewhere_kind);
                }
                view
            }
        };
        let constants = |word: u32| Some(Entry { word, owed: false, lasts: Lasts::List, own: Own::Place });
        // A constant view's place, kept: its bytes were asked for when it was
        // made.
        if matches!(view, Some(View::Constant(..)))
            && let Some(word) = kept_as(Own::Place)
        {
            count(constant_kind);
            return constants(word);
        }
        match view {
            // The null constant view (no address, or no bytes): the
            // console's view of no bytes reads zeros, so does the raw view
            // the shader reads it through. (A raw view of its scratch would
            // hold no fewer than four bytes, which no fill writes.)
            Some(View::Constant(address, size)) if address == 0 || size == 0 => {
                let index = self.null_constants(heap_key, host)?;
                count(constant_kind);
                #[cfg(feature = "diagnostics")]
                drawstat::add(drawstat::CONSTANTS_NULL, 1);
                constants(index)
            }
            // A constant view: where its constants lie, for the shader's
            // raw loads (`caipi_shader::emit::SLOT_TABLES`).
            Some(View::Constant(address, size)) => {
                // (`CAIPI_CPU_PACK`) The slot the list made for a view of these
                // constants before ([`ConstantViews`]).
                let keeps = (more_by_slot() && !cascade_hold_on()).then(|| (list.refresh_key(), crate::descriptor::stage::buffer_seq()));
                if let Some(at) = keeps
                    && let Some(&(index, on_card)) = self.constant_views.under(heap_key, at).get(&(address, size))
                {
                    crate::tablefill::add(crate::tablefill::N::ConstantsAgain, 1);
                    if crate::told::check_constants() {
                        self.constants_checked(list, host, address, size, on_card);
                    }
                    return constants(index);
                }
                let at = table_constants(list, host, &mut self.memo, address, size);
                let stays = match &at {
                    Some(Constants::At(_, _, on_card)) => keeps.map(|at| (at, *on_card)),
                    _ => None,
                };
                match at {
                    Some(Constants::InHeap(units)) => {
                        count(constant_kind);
                        // Diagnostics: the bytes kept for the compare once the
                        // list has run (`crate::constcheck`); and an entry the
                        // layout names as another kind of view, which reads the
                        // null slot for this dword.
                        #[cfg(feature = "diagnostics")]
                        {
                            list.heap_constants(address, size, self.pipeline);
                            drawstat::add(drawstat::CONSTANTS_OTHER_KIND, u64::from(kind != ResourceType::Cbv));
                        }
                        constants(caipi_shader::emit::CONSTANTS_IN_HEAP | units)
                    }
                    Some(Constants::At(buffer, offset, _) | Constants::Copied(buffer, offset)) => {
                        let index = self.single(heap_key, host)?;
                        // (With the room a constant buffer view of them had:
                        // each source holds them on 256 bytes.)
                        host.raw_at(index, &buffer, offset, u64::from(size).next_multiple_of(256));
                        if let Some((at, on_card)) = stays {
                            self.constant_views.under(heap_key, at).insert((address, size), (index, on_card));
                        }
                        count(constant_kind);
                        count(constant_made_kind);
                        constants(index)
                    }
                    None => {
                        count(null_kind);
                        Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None })
                    }
                }
            }
            Some(view) => {
                let index = match kept_as(Own::View) {
                    Some(index) => index,
                    None => {
                        let index = self.single(heap_key, host)?;
                        if let Some(resource) = host.make_held(index, &view) {
                            self.held.push(HeldResource(resource));
                        }
                        index
                    }
                };
                null_read(&view);
                let steady = after(&view, None);
                count(single_kind);
                as_constants();
                Some(Entry { word: index, owed: steady.is_none(), lasts: lasts_of(steady), own: Own::View })
            }
            None => {
                once!("table entry: one its layout names holds no view, it is given the null slot");
                count(null_kind);
                Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None })
            }
        }
    }

    /// `CAIPI_CPU_PACK`, one in 64 while the pack is measured, every one with
    /// `CAIPI_CPU_PACK_CHECK`: constants named by a slot the list had made
    /// ([`ConstantViews`]) are looked for again, and must be found in the same
    /// kind of place, with nothing left to do in the list but the fill of a
    /// second copy. (That fill reads what the first one's reads, both at the
    /// list's end; it is made for the comparison and read by nobody.)
    #[cold]
    fn constants_checked(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        address: u64,
        size: u32,
        on_card: bool,
    ) {
        use crate::tablefill::{M, Met, met};
        let (uses, (_, notes)) = (list.uses_key(), list.notes_key());
        let now = table_constants(list, host, &mut self.memo, address, size);
        let left = (uses, notes) != (list.uses_key(), list.notes_key().1);
        let mut tally = Met::default();
        tally.add(M::Compared);
        if left || !matches!(now, Some(Constants::At(_, _, card)) if card == on_card) {
            tally.add(M::Different);
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    address = format_args!("{address:#x}"),
                    size,
                    on_card,
                    left,
                    "constants named by a slot the list had made are found elsewhere now, or left something to do \
                     (CAIPI_CPU_PACK, part views2; the first 8 are said)"
                );
            }
        }
        met(&tally);
    }

    /// A list's entry for the view whose record is at `handle`, made in a
    /// single slot of the stage's own list, for a stage whose program takes
    /// as a slot alone an entry named by its bytes' place ([`bytes_word`],
    /// `slot_views`); the view's
    /// memory made readable as `kind`, the layout's class of the entry. The
    /// null slot where the record names no view; None if no single slot is
    /// free.
    fn view_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        handle: u64,
        kind: ResourceType,
    ) -> Option<u32> {
        if !crate::perf_flags::byte_views_cache() {
            let Some(view) = crate::descriptor::view(handle) else {
                return Some(host.title_null());
            };
            let index = self.single(heap_key, host)?;
            if let Some(resource) = host.make_held(index, &view) {
                self.held.push(HeldResource(resource));
            }
            readable(list, kind, &view, None);
            crate::tablefill::add(crate::tablefill::N::ByteViews, 1);
            return Some(index);
        }
        // The record is read at every use: a view whose resource was
        // released since is the null slot, as without the cache.
        let (words, view) = crate::descriptor::record_view(handle);
        let Some(view) = view else {
            return Some(host.title_null());
        };
        let kind_tag = match kind {
            ResourceType::Srv => 0u8,
            ResourceType::Uav => 1,
            ResourceType::Cbv => 2,
            _ => 3,
        };
        let key = (heap_key, words, kind_tag);
        // The bytes of the fed heap the record names (`CAIPI_CPU_PACK`, read
        // once for the entry); without the pack none, and no view of placed
        // memory is looked for among those kept.
        let fed = if crate::pack::on(crate::pack::Part::ByteViews) { fed_bytes_of(&view, words) } else { None };
        let kept = if fed.is_none() && matches!(view, View::Placed(..)) { None } else { self.byte_views.get(&key) };
        let index = match kept {
            Some(&index) => {
                crate::tablefill::add(crate::tablefill::N::ByteViewsReused, 1);
                index
            }
            None => {
                let index = self.single(heap_key, host)?;
                let made = host.make_held(index, &view);
                // Only a slot made of a texture object's host copy is kept
                // ([`byte_view_lasts`]), or of the fed heap's one card buffer,
                // and only one the host made: a null slot (no host copy yet, a
                // view the host refused) is made again at the next bind.
                let lasts = made.as_ref().is_some_and(|made| match fed {
                    Some((copy, ..)) => made.as_raw() == copy.buffer.as_raw(),
                    None => byte_view_lasts(&view),
                });
                if let Some(resource) = made {
                    self.held.push(HeldResource(resource));
                }
                if lasts {
                    self.byte_views.insert(key, index);
                }
                crate::tablefill::add(crate::tablefill::N::ByteViews, 1);
                index
            }
        };
        // At every use, the slot reused or not: the use's note, an alias's
        // copy at this place of the list, the layer's texture state, the
        // declaration of shader writes (`readable` and the uses it names
        // say these are asked at every use).
        match fed {
            // What `readable` comes to for a shader's read of such bytes: the
            // list's hold of the fed heap's copy, here without looking for it.
            Some((copy, at, len)) if kind == ResourceType::Srv => {
                copy.refresh(list, at, len, Ask::sized(Who::TableSrv, len));
            }
            _ => {
                readable(list, kind, &view, None);
            }
        }
        Some(index)
    }

    /// A list's entry for `view`, at a place the shader moves halves
    /// through, shown as `twin`, its unsigned twin (`crate::halves`): a
    /// single slot of the stage's own list; the view's memory made readable
    /// as `kind`, the layout's class of the entry. None if no single slot is
    /// free.
    fn twin_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        view: &View,
        twin: &View,
        kind: ResourceType,
    ) -> Option<u32> {
        let index = self.single(heap_key, host)?;
        if let Some(resource) = host.make_held(index, twin) {
            self.held.push(HeldResource(resource));
        }
        readable(list, kind, view, None);
        crate::halves::add(crate::halves::N::Twins, 1);
        Some(index)
    }

    /// Diagnostics builds, at an entry of
    /// record `r` named with no more work as a staged slot: (`refreshed`: a
    /// buffer view made readable) the list has its refresh, or holds its
    /// copy whose card buffer is the layer's; of a buffer object's copy, if
    /// no write lock on an object opened since the bind's count ([`Seen`])
    /// and one on this object is open, the list noted its use under the open
    /// lock (the lock was open at the ask the slot's bit stands on).
    #[cfg(feature = "diagnostics")]
    fn repeat_checked(&self, list: &HostList, r: &crate::descriptor::Record, refreshed: bool) {
        use crate::descriptor::host::drawstat;
        drawstat::add(drawstat::REPEAT_COMPARED, 1);
        let Some(taken) = crate::descriptor::stage::find(r, &self.live) else {
            return;
        };
        let Some(((shadow, address, len), _, _)) = taken.answer().filter(|_| refreshed) else {
            return;
        };
        if !shadow.refresh_asked(list, address, len) {
            repeat_differs("a staged buffer view's refresh or its copy's hold", address, list.refresh_key().1);
        }
        if let Some(object) = shadow.object()
            && object.in_class()
            && self.seen.opened == crate::bufobj::opened()
            && object.lock_open()
            && !list.noted_open_use(object)
        {
            repeat_differs("a buffer object's use under an open write lock", address, self.seen.opened);
        }
    }

    /// The slot of the list's own, in the view heap `heap_key`, that reads
    /// zeros as a raw view: what a table's null constant view is read
    /// through. Made at the list's first such entry, held with its other
    /// dynamic slots; kept in `list_views` under no chunk.
    fn null_constants(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        if let Some(&index) = self.list_views.get(&(heap_key, 0)) {
            return Some(index);
        }
        let index = self.single(heap_key, host)?;
        host.null_raw_at(index);
        self.list_views.insert((heap_key, 0), index);
        Some(index)
    }

    /// A single dynamic slot of the view heap `heap_key`
    /// for this list, taken [`SINGLES_AT_ONCE`] at a time and held with the
    /// list's other dynamic slots until its submission has run.
    fn single(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        if self.singles.0 != heap_key {
            self.singles = (heap_key, Vec::new());
        }
        if let Some(index) = self.singles.1.pop() {
            return Some(index);
        }
        let (first, n) = match host.dynamic(SINGLES_AT_ONCE) {
            Some(first) => (first, SINGLES_AT_ONCE),
            None => (host.dynamic(1)?, 1),
        };
        self.dynamic.push((heap_key, first, n));
        #[cfg(feature = "diagnostics")]
        crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_SINGLES, u64::from(n));
        self.singles.1.extend((first + 1..first + n).rev());
        Some(first)
    }

    /// The first draws, at debug level: what they bind and read
    /// (diagnostics builds).
    #[cfg(feature = "diagnostics")]
    fn trace(&self, kind: &str, count: u32, first: u32) {
        static TRACED: AtomicU64 = AtomicU64::new(0);
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let listed = crate::capture::listed(crate::queue::presented() + 1);
        let logged = listed || TRACED.fetch_add(1, Ordering::Relaxed) < 64;
        let targets: Vec<String> = self
            .targets
            .iter()
            .filter_map(|&t| crate::resource::host_made(t as This))
            .map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!("{}x{} f{}", d.Width, d.Height, d.Format.0)
            })
            .collect();
        let v = self.vertex[0];
        let line = format!(
            "{kind} {count} from {first} topology {} pipeline {:#x} targets {targets:?} vb {:#x}+{} stride {} reads {:?}",
            self.topology,
            self.pipeline,
            v.address,
            v.size,
            v.stride,
            self.reads(false)
        );
        if logged {
            tracing::debug!("draw {line}");
        }
        let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
        if frame.len() < 256 {
            frame.push(line);
        }
    }

    /// What a draw's shaders read, one line per used resource (diagnostics
    /// builds).
    #[cfg(feature = "diagnostics")]
    fn reads(&self, compute: bool) -> Vec<String> {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return vec!["no host pipeline".into()];
        };
        let mut out = Vec::new();
        for stage in &p.stages {
            let t = stage.translated();
            for u in &t.used {
                let what = match (u.root, self.roots_ref(compute).get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let handle = table + u64::from(u.table_offset_dwords) * 4;
                        describe(crate::descriptor::view(handle).as_ref())
                    }
                    (root, _) => format!("{root:?}"),
                };
                out.push(format!(
                    "{} {:?} s{}+{}: {what}",
                    stage.shader.hash, u.kind, u.slot, u.table_offset_dwords
                ));
            }
        }
        out
    }

    /// With frame generation (`crate::hudless`), before a draw into one
    /// colour target without depth: if the target is one the title
    /// presents, the draw is told there, where the colour without the
    /// interface is copied in front of the title's interface composite.
    /// `triangle`: one triangle, one instance (the composite's shape).
    /// Only copies and barriers are recorded; the target is moved back to
    /// a render target by the draw's own preparation.
    fn before_shown_target(&self, list: &HostList, triangle: bool) {
        if self.depth != 0 {
            return;
        }
        let &[target] = self.targets.as_slice() else {
            return;
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return;
        };
        if p.compute || p.mesh {
            return;
        }
        crate::hudless::before_target_draw(list, target as This, p, triangle);
    }

    pub(crate) fn draw(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        // A title barrier held for the list's next command (`crate::relax`).
        crate::relax::flush(list);
        if self.masked_out() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        if crate::hudless::wanted() {
            self.before_shown_target(list, vertices == 3 && instances == 1);
        }
        let ready = self.prepare(list, false);
        // Zero-GS rectangle pipelines expand counts `3 -> 6` directly into a
        // triangle list without VB expansion; GS rectangle pipelines draw the
        // title's 3 vertices as they are; others fall back to CPU VB expansion.
        let rect_mode = self.rect_mode();
        let cpu_rects = ready
            && self.topology == RECTANGLES
            && rect_mode == crate::pipeline::host::RectMode::None;
        let expand_rects = self.topology == RECTANGLES
            && rect_mode == crate::pipeline::host::RectMode::ExpandTriangles;
        let ran = ready && (!cpu_rects || self.rectangles(list, vertices, first));
        if cpu_rects {
            // (the expansion set vertex buffers of its own on the host list)
            self.input_vertex = None;
        }
        if ran {
            let (count, from) = if cpu_rects {
                (crate::indirect::expand_rect_vertices(vertices), 0)
            } else if expand_rects {
                (
                    crate::indirect::expand_rect_vertices(vertices),
                    crate::indirect::expand_rect_vertices(first),
                )
            } else {
                (vertices, first)
            };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("draw"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded =
                self.record_before(list, false, || format!("draw {count}x{instances} from {from} instance {first_instance}"));
            let hud = self.hud_viewport();
            let frontend = hud.or_else(|| if count == 3 && instances == 1 { self.native_frontend_viewport() } else { None });
            if let Some(viewport) = hud { self.set_hud_scissors(list, viewport); }
            if let Some(viewport) = frontend {
                viewports(list, &[viewport]);
            }
            self.census(list, false, false, &[]);
            if crate::inspector::capturing_draws() {
                self.inspector_record("draw", count, instances, from);
            }
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawInstanced(count, instances, from, first_instance)
            };
            crate::switches::graphics(&list.list7);
            if hud.is_some() { scissors(list, &self.scissors); }
            if frontend.is_some() {
                viewports(list, &self.viewports);
            }
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            count_drawn();
        }
        self.queried(list, ran);
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// A title draw on `list`, recorded on the host if `ran`: the title's
    /// occlusion queries open there note it (`crate::query::drawn`), with
    /// the host pipeline's depth, stencil and blend state and the targets
    /// it drew into (diagnostics).
    pub(crate) fn queried(&self, list: &HostList, ran: bool) {
        if !list.queries().open() {
            return;
        }
        crate::query::drawn(list, ran, || match crate::pipeline::host_pipeline(self.pipeline as This) {
            Some(p) if ran => format!(
                "{}; {} colour targets, depth target {}",
                if p.state.is_empty() { "no state" } else { &p.state },
                self.targets.len(),
                self.depth != 0
            ),
            _ => "not drawn".to_owned(),
        });
    }

    /// How the bound pipeline handles console `RECTANGLES` (`HostPipeline::rects`).
    fn rect_mode(&self) -> crate::pipeline::host::RectMode {
        crate::pipeline::host_pipeline(self.pipeline as This)
            .map_or(crate::pipeline::host::RectMode::None, |p| p.rects)
    }

    /// Draw the legacy frontend projection on its authored canvas.
    fn set_hud_scissors(&self, list: &HostList, viewport: D3D12_VIEWPORT) {
        let rects: Vec<RECT> = self.scissors.iter().map(|r| RECT {
            left: (viewport.TopLeftX + r.left as f32 * viewport.Width / 3840.0).floor() as i32,
            right: (viewport.TopLeftX + r.right as f32 * viewport.Width / 3840.0).ceil() as i32,
            top: (viewport.TopLeftY + r.top as f32 * viewport.Height / 2160.0).floor() as i32,
            bottom: (viewport.TopLeftY + r.bottom as f32 * viewport.Height / 2160.0).ceil() as i32,
        }).collect();
        scissors(list, &rects);
    }

    fn hud_viewport(&mut self) -> Option<D3D12_VIEWPORT> {
        if !crate::hud_layout::active() {
            return None;
        }
        let &[target] = self.targets.as_slice() else { return None };
        let [viewport] = self.viewports.as_slice() else { return None };
        if (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, 3840.0, 2160.0) {
            return None;
        }
        let resource = crate::resource::host_copy_made(target as This)?;
        // SAFETY: the shared host copy remains live for this query.
        let desc = unsafe { resource.texture.GetDesc() };
        if (desc.Width, desc.Height, desc.Format.0) != (3840, 2160, 28) {
            return None;
        }
        let pipeline = crate::pipeline::host_pipeline(self.pipeline as This)?;
        // A stencil quad begins the radar background group. Identify its
        // geometry as well as its shader, since menus use the same shader.
        if pipeline.stages.iter().any(|s| s.shader.hash == "2372f66e8b65736f") {
            self.hud_radar_group = (|| {
                let Root::Table(table) = self.roots_ref(false).first()? else { return None };
                let View::Constant(address, 768) = crate::descriptor::view(*table)? else { return None };
                let mut bytes = [0u8; 16];
                if !crate::host::read_into(address as *const u8, &mut bytes) { return None; }
                let x = f32::from_le_bytes(bytes[..4].try_into().ok()?);
                let translation = f32::from_le_bytes(bytes[12..].try_into().ok()?);
                Some((x - 0.3229167).abs() < 0.0001 && (translation + 0.97083336).abs() < 0.0001)
            })().is_some_and(|matched| matched) as u8;
        }
        let minimap = (|| {
            if !pipeline.stages.iter().any(|s| s.shader.hash == "67e814f3c3be6dac")
                || !pipeline.stages.iter().any(|s| s.shader.hash == "46447d58f4954cd1")
            {
                return None;
            }
            let Root::Table(table) = self.roots_ref(false).first()? else { return None };
            let View::Shader(source, _) = crate::descriptor::view(*table)? else { return None };
            let source = crate::resource::host_copy_made(source as This)?;
            // SAFETY: the shared host copy remains live for this query.
            let source = unsafe { source.texture.GetDesc() };
            // The isolated radar surface observed in the retail Series X capture.
            Some((source.Width, source.Height, source.Format.0) == (994, 624, 87))
        })().unwrap_or(false);
        let radar_group = self.hud_radar_group != 0;
        if minimap {
            // The adjacent clock and mouse glyph are submitted after the
            // radar texture, until the next stencil group starts.
            self.hud_radar_group = 2;
        }
        crate::hud_layout::viewport(*viewport, minimap || radar_group)
    }

    fn native_frontend_viewport(&self) -> Option<D3D12_VIEWPORT> {
        let &(width, height) = caipi_core::NATIVE_OUTPUT.get()?;
        if self.depth != 0 {
            return None;
        }
        let [viewport] = self.viewports.as_slice() else {
            return None;
        };
        if (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, width as f32, height as f32) {
            return None;
        }
        let pipeline = crate::pipeline::host_pipeline(self.pipeline as This)?;
        if !pipeline.stages.iter().any(|stage| stage.shader.hash == "0602c2384acbb3b2")
            || !pipeline.stages.iter().any(|stage| stage.shader.hash == "a78d088fa55aa495")
        {
            return None;
        }
        let Root::Table(table) = self.roots_ref(false).first()? else {
            return None;
        };
        let View::Constant(address, 480) = crate::descriptor::view(table.checked_add(64)?)? else {
            return None;
        };
        let mut matrix = [0u8; 64];
        if !crate::host::read_into(address.checked_add(64)? as *const u8, &mut matrix) {
            return None;
        }
        #[rustfmt::skip]
        let legacy_projection: [f32; 16] = [
            2.0 / 3840.0, 0.0, 0.0, 0.0,
            0.0, -2.0 / 2160.0, 0.0, 0.0,
            0.0, 0.0, -1.0, 0.0,
            -1.0, 1.0, 0.0, 1.0,
        ];
        if !matrix.as_chunks::<4>().0.iter().zip(legacy_projection).all(|(word, expected)| f32::from_le_bytes(*word) == expected)
        {
            return None;
        }
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| tracing::info!("the frontend's legacy 4K projection drawn on the 1440p target"));
        Some(D3D12_VIEWPORT { Width: 3840.0, Height: 2160.0, ..*viewport })
    }

    /// Binds vertex buffers holding the rectangles of vertices `first..first
    /// + count` as triangles, made when the list is submitted.
    fn rectangles(&self, list: &HostList, count: u32, first: u32) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let rects = u64::from(count / 3);
        for slot in 0..32 {
            let elements: Vec<(u32, u32)> = p
                .inputs
                .iter()
                .filter(|e| e.slot == slot && !e.per_instance)
                .map(|e| (e.offset, e.format))
                .collect();
            if elements.is_empty() {
                continue;
            }
            let v = self.vertex[slot as usize];
            let stride = u64::from(v.stride);
            let from = v.address + u64::from(first) * stride;
            // A product that overflows u64 is refused, not wrapped: a
            // wrapped size would hand the GPU a tiny buffer for a huge
            // draw.
            let (Some(vertex_len), Some(scratch_len)) = (
                rects_scratch_len(rects, 3, stride),
                rects_scratch_len(rects, 6, stride),
            ) else {
                once!(slot, "rectangles: scratch size overflows, not drawn");
                return false;
            };
            // The view's `SizeInBytes` is u32: a scratch that does not fit
            // in u32 would truncate there, so the view would not describe
            // the bytes the CPU filled. Refused before any allocation.
            if scratch_len > u64::from(u32::MAX) {
                once!(slot, "rectangles: scratch size exceeds u32, not drawn");
                return false;
            }
            if v.address == 0
                || stride == 0
                || !vertices_fit(first, count, stride, u64::from(v.size))
                || crate::shadow::find(from, vertex_len).is_none()
            {
                once!(slot, "rectangles: vertices outside their buffer, not drawn");
                return false;
            }
            // Vertices in memory the GPU owns: title memory there holds
            // nothing (said once, counted).
            if crate::regions::touches_owned(from as usize, vertex_len as usize) {
                crate::regions::refused(crate::regions::Refused::Rects, from as usize, vertex_len as usize);
                return false;
            }
            let Some((gpu, to)) = list.scratch(scratch_len) else {
                return false;
            };
            // A piece's address is not memory: its system copy is read
            // (`crate::pieces`).
            let address = from;
            let from = crate::pieces::readable(from, vertex_len, crate::pieces::Reader::Rects);
            // No live piece behind a piece's address: nothing to read.
            if crate::pieces::holds(from, 1) {
                once!(slot, "rectangles: vertices at a piece's address with no piece, not drawn");
                return false;
            }
            // A piece's system copy lies in the streaming allocator's arena,
            // whose blocks' pages are decommitted at their release
            // (`crate::pager`), which nothing orders with the submission
            // that reads them.
            let system_copy = from != address;
            let (from, to, stride) = (from as usize, to as usize, stride as usize);
            let n = rects as usize;
            list.defer_host_read(from as *const u8, n * 3 * stride, move || {
                // The vertices are read in place, at submission: no change
                // of mapping under the read (see
                // `crate::watch::title_memory_reading`).
                let _mapped = crate::watch::title_memory_reading(from, n * 3 * stride);
                // SAFETY: the scratch memory is the list's.
                let dst = unsafe { std::slice::from_raw_parts_mut(to as *mut u8, n * 6 * stride) };
                if system_copy {
                    // A piece's system copy may be gone by now: copied with
                    // a read that fails instead of faulting. Gone, the
                    // vertices are zeros: every vertex the same, triangles
                    // of no area, nothing drawn (but by a vertex shader
                    // that places vertices by `SV_VertexID`).
                    let mut src = vec![0u8; n * 3 * stride];
                    if crate::safecopy::copy_known(from as *const u8, src.as_mut_ptr(), src.len()) {
                        crate::primitive::expand_rects(&src, dst, stride, &elements);
                    } else {
                        dst.fill(0);
                        crate::pieces::rects_gone();
                    }
                    return;
                }
                // In a buffer the title writes in the card's memory, the
                // vertices are there (`crate::directlock`).
                if crate::directlock::holds(from, n * 3 * stride) {
                    let mut src = vec![0u8; n * 3 * stride];
                    if crate::host::read_title(from as *const u8, &mut src) {
                        crate::primitive::expand_rects(&src, dst, stride, &elements);
                    } else {
                        dst.fill(0);
                    }
                    return;
                }
                // SAFETY: the vertices lie in a title buffer (checked when
                // recorded).
                let src = unsafe { std::slice::from_raw_parts(from as *const u8, n * 3 * stride) };
                crate::primitive::expand_rects(src, dst, stride, &elements);
            });
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: scratch_len as u32,
                StrideInBytes: v.stride,
            };
            // SAFETY: an open list; the view names live scratch memory.
            unsafe { list.list.IASetVertexBuffers(slot, Some(&[view])) };
        }
        true
    }

    pub(crate) fn draw_indexed(
        &mut self,
        list: &HostList,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        // A title barrier held for the list's next command (`crate::relax`).
        crate::relax::flush(list);
        if self.masked_out() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        // Indexed rectangles are drawn by the rectangle geometry stage or a
        // zero-GS expansion replacement (nothing expands them on the CPU).
        let rect_mode = self.rect_mode();
        let lost = self.topology == RECTANGLES
            && rect_mode == crate::pipeline::host::RectMode::None;
        let expand_rects = self.topology == RECTANGLES
            && rect_mode == crate::pipeline::host::RectMode::ExpandTriangles;
        if lost {
            once!("rectangles: indexed ones not drawn");
        }
        if crate::hudless::wanted() {
            self.before_shown_target(list, false);
        }
        let ran = !lost && self.prepare(list, !expand_rects);
        if ran {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("indexed"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded = self.record_before(list, false, || {
                format!("indexed {indices}x{instances} from {first} base {base} instance {first_instance}")
            });
            let hud = self.hud_viewport();
            if let Some(viewport) = hud {
                self.set_hud_scissors(list, viewport);
                viewports(list, &[viewport]);
            }
            self.census(list, false, !expand_rects, &[]);
            if crate::inspector::capturing_draws() {
                self.inspector_record("draw_indexed", indices, instances, first);
            }
            // SAFETY: an open list with everything set.
            unsafe {
                if expand_rects {
                    list.list.DrawInstanced(
                        crate::indirect::expand_rect_vertices(indices),
                        instances,
                        crate::indirect::expand_rect_vertices(first),
                        first_instance,
                    )
                } else {
                    list.list
                        .DrawIndexedInstanced(indices, instances, first, base, first_instance)
                }
            };
            crate::switches::graphics(&list.list7);
            if hud.is_some() {
                scissors(list, &self.scissors);
                viewports(list, &self.viewports);
            }
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            count_drawn();
        }
        self.queried(list, ran);
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }
}

impl State {
    /// Records this graphics call into the F3 Frame & Shader Inspector when active.
    #[cold]
    fn inspector_record(&self, kind: &'static str, a: u32, b: u32, c: u32) {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return;
        };
        let mut targets = String::new();
        for (i, &t) in self.targets.iter().enumerate() {
            if let Some(res) = crate::resource::host_resource(t as This) {
                if i > 0 {
                    targets.push(',');
                }
                // SAFETY: live D3D12 resource.
                let d = unsafe { res.GetDesc() };
                use std::fmt::Write as _;
                let _ = write!(targets, "{}x{}f{}", d.Width, d.Height, d.Format.0);
            }
        }
        let viewport = self
            .viewports
            .first()
            .map(|v| format!("{}x{}", v.Width as u32, v.Height as u32))
            .unwrap_or_default();
        crate::inspector::record_call(
            kind,
            p,
            a,
            b,
            c,
            self.shading_rate,
            self.quad_mask.is_some(),
            self.topology,
            targets,
            viewport,
        );
    }

    /// `CAIPI_EI_CENSUS`: what the host list has (`crate::eimerge::Host`).
    fn census_host(&self) -> crate::eimerge::Host {
        use std::hash::{Hash, Hasher};
        let mut inputs = std::collections::hash_map::DefaultHasher::new();
        (self.input_vertex, self.input_index).hash(&mut inputs);
        crate::eimerge::Host {
            pipeline: self.host_pipeline,
            roots: self.host_roots,
            heaps: self.host_heaps,
            sends: self.sent.sends,
            inputs: inputs.finish(),
        }
    }

    /// The groups the bound tile list of `layout` can name at most
    /// (`CAIPI_INDIRECT_ADAPTIVE_SPLIT=1`, `crate::indirect::active_parts`);
    /// none unless every view is the exact shape the layout expects.
    fn split_groups(&self, p: &HostPipeline, layout: crate::indirect::TileList) -> Option<u64> {
        use crate::indirect::TileList;
        use ResourceType::{Srv, Uav};
        let stage = p.stages.first()?.translated();
        // Table offsets in dwords. Never read a partial heap slot or an
        // entry absent from the current program.
        let view = |slot: u8, offset: u32, kind| {
            if !stage.used.iter().any(|u| {
                u.root == RootType::Table && u.slot == slot && u.kind == kind && u.table_offset_dwords == offset
            }) {
                return None;
            }
            let &Root::Table(table) = self.roots_ref(true).get(usize::from(slot))? else {
                return None;
            };
            let heap = self.heap_of(table)?;
            let handle = table.checked_add(u64::from(offset) * 4)?;
            if heap.samplers() || heap.handle(heap.index(handle)?)? != handle {
                return None;
            }
            crate::descriptor::view(handle)
        };
        match layout {
            TileList::Gather => {
                // Full-rate metadata and flags, never the half-size UAV.
                let output = split_texture(view(1, 88, Uav)?, Uav)?;
                if split_texture(view(1, 64, Srv)?, Srv)? != output {
                    return None;
                }
                let mask = split_texture(view(0, 448, Srv)?, Srv)?;
                let list = split_buffer(&view(1, 8, Srv)?, Srv, 4)?;
                crate::indirect::gather_groups(output, mask, list)
            }
            TileList::DecalReduce | TileList::DecalResolve => {
                // Reduce writes the list and masks only. Resolve also
                // writes the G-buffer at the visibility texel coordinates.
                let resolve = layout == TileList::DecalResolve;
                let offset = if resolve { 24 } else { 8 };
                let visibility = split_texture(view(1, offset, Srv)?, Srv)?;
                if resolve && split_texture(view(1, 48, Uav)?, Uav)? != visibility {
                    return None;
                }
                let masks = split_buffer(&view(1, offset + 8, Uav)?, Uav, 16)?;
                let list = split_buffer(&view(1, offset + 16, Uav)?, Uav, 4)?;
                crate::indirect::decal_groups(visibility, list, masks)
            }
        }
    }

    /// Indirect execution of a one-argument signature of `kind` (PC
    /// numbering: 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch) with
    /// records `stride` bytes apart at title address `arguments`, and the
    /// record count at `count` if the title gives one: the GPU reads them
    /// from the buffer's host copy, where earlier dispatches may have
    /// written them. False if it cannot run on the host.
    pub(crate) fn execute_indirect(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> bool {
        // Skip before the argument clamp can mutate the indirect buffer.
        if crate::pipeline::is_skipped(self.pipeline as This) {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        }
        if crate::pipeline::is_builder(self.pipeline as This) {
            return false;
        }
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        // A title barrier held for the list's next command (`crate::relax`)
        // is recorded before anything but an indirect dispatch.
        if kind != DISPATCH {
            crate::relax::flush(list);
        } else {
            crate::twinsync::settle(list);
        }
        // (done: nothing of it exists)
        if kind != DISPATCH && self.masked_out() {
            return true;
        }
        // (done: a dispatch of a pass left out of this frame, `crate::halfrate`)
        if kind == DISPATCH
            && crate::halfrate::on()
            && crate::halfrate::dispatch(self.pipeline as This, |out| self.written(out))
        {
            return true;
        }
        #[cfg(feature = "diagnostics")]
        let why = |what: &str| crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        #[cfg(not(feature = "diagnostics"))]
        let why = |_: &str| {};
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        };
        // Indirect rectangles (the title's tiled lighting, 256
        // indirect draws a frame, makes their corners from the vertex
        // number) are completed either by a zero-GS vertex replacement
        // (`RectMode::ExpandTriangles`, where `indirect::expand_rect_draw`
        // scales `3 -> 6` vertices per rectangle) or by the pipeline's
        // geometry stage (`RectMode::GeometryShader`).
        let rect_mode = p.rects;
        let expand_rects = self.topology == RECTANGLES
            && rect_mode == crate::pipeline::host::RectMode::ExpandTriangles
            && matches!(kind, DRAW | INDEXED);
        let made_rects = rect_mode == crate::pipeline::host::RectMode::None
            && kind == DRAW
            && self.topology == RECTANGLES
            && !p.inputs.iter().any(|e| !e.per_instance);
        if made_rects {
            once!("rectangles: indirect ones without vertex inputs drawn as their first triangle");
        }
        let matches_kind = match kind {
            DRAW | INDEXED => {
                (self.topology != RECTANGLES
                    || made_rects
                    || rect_mode != crate::pipeline::host::RectMode::None)
                    && !p.compute
                    && !p.mesh
            }
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };
        if !matches_kind {
            why(&format!(
                "pipeline mismatch (compute {}, mesh {}, topology {})",
                p.compute, p.mesh, self.topology
            ));
            return false;
        }
        // Raw shadows skip redundant compute indirect dispatches before argument
        // clamping and binding (`crate::raw_shadows`).
        if kind == DISPATCH && crate::raw_shadows::armed() && self.raw_chains.skip_pipeline(p) {
            return true;
        }
        if kind == DISPATCH {
            self.note_hair_tables(p);
        }
        let len = u64::from(stride) * u64::from(max.max(1));
        // (`CAIPI_CPU_PACK`, read once for the call.)
        let held = crate::pack::on(crate::pack::Part::Draws);
        let Some(args) = self.memo.find_indirect(list, arguments, len, held) else {
            why("arguments outside title buffers");
            return false;
        };
        let counter = match count {
            Some(at) => match self.memo.find_indirect(list, at, 4, held) {
                Some(s) => Some((s, at)),
                None => {
                    why("count outside title buffers");
                    return false;
                }
            },
            None => None,
        };
        if !matches!(kind, DRAW | INDEXED | DISPATCH | MESH) {
            why("no host signature");
            return false;
        }
        let offset = args.offset(arguments);
        // A dispatch by a program that takes the number of its first group,
        // which may have more groups than the host runs in one dimension:
        // in parts if its program's record can pass that
        // (`crate::indirect::bounded` says no), else as the title made it.
        let based = if kind == DISPATCH && max == 1 && count.is_none() {
            group_base(p)
        } else {
            None
        };
        let mut exempt = based.and_then(|_| host_bound(p));
        // (Read below only where no bound exempts the program.)
        let hash = based
            .filter(|_| exempt.is_none())
            .and(p.stages.first())
            .map(|stage| stage.shader.hash.as_str());
        // `CAIPI_INDIRECT_ADAPTIVE_SPLIT=1`: only the parts the bound tile
        // list's capacity can reach; when 1 part suffices, run directly
        // without the clamp pass or scratch slot.
        let active_parts = match hash {
            Some(hash) if exempt.is_none() => crate::indirect::active_parts(
                crate::indirect::adaptive_split_enabled(),
                hash,
                p.stages[0].translated().threads,
                |layout| self.split_groups(p, layout),
            ),
            _ => None,
        };
        if active_parts == Some(1) {
            exempt = Some(crate::indirect::Bound::Screen);
        }
        let parts = based
            .filter(|_| exempt.is_none())
            .and_then(|based| Some((based, host_signature(DISPATCH, crate::indirect::PART_BYTES as u32)?)));
        // Ahead of the refresh, any rectangle expansion and the fetch.
        if p.window_mask {
            crate::barriers::wait(list, crate::barriers::Wait::WindowMask);
        }
        let (clamped, at, split, exec_kind, exec_stride) = {
            args.refresh(list, arguments, len);
            if let Some((s, at)) = &counter {
                s.refresh(list, *at, 4);
            }
            // Records expanded for zero-GS rectangles or split into parts bind
            // a compute clamp pass of our own and write into scratch memory.
            let (clamped, at, split, exec_kind, exec_stride, ran_compute) = if expand_rects {
                let count_arg = counter.as_ref().map(|(s, at)| (&s.buffer, s.offset(*at)));
                // The records around this one are read with it only where
                // nothing is brought up to date record by record.
                let ahead = args.only_held().then(|| args.host_shape().0);
                let Some((buf, off, dst_stride, ran)) = crate::indirect::expand_rect_draw(
                    list,
                    (&args.buffer, offset),
                    count_arg,
                    kind,
                    stride,
                    max,
                    ahead,
                ) else {
                    why("not bounded (no clamp, or arguments not 4-byte aligned)");
                    return false;
                };
                (Some(buf), off, 0, DRAW, dst_stride, ran)
            } else if parts.is_some() {
                let hash = hash.unwrap_or_default();
                let Some((buf, at, split)) = crate::indirect::bound_split(list, (&args.buffer, offset), hash, active_parts) else {
                    why("not bounded (no clamp, or arguments not 4-byte aligned)");
                    return false;
                };
                (Some(buf), at, split, kind, stride, true)
            } else {
                (None, offset, 0, kind, stride, false)
            };
            #[cfg(feature = "diagnostics")]
            note_based(exempt, parts.is_some().then_some(p));
            // Diagnostics: whether a record executed as made by its count's
            // bound asks more than the host runs.
            #[cfg(feature = "diagnostics")]
            let checked = exempt.is_some() && {
                let tag = p.stages.first().and_then(|s| u32::from_str_radix(s.shader.hash.get(..8)?, 16).ok());
                let bounded_ref = clamped.as_ref().unwrap_or(&args.buffer);
                crate::indirect::record_check(list, (bounded_ref, at), tag.unwrap_or(u32::MAX))
            };
            #[cfg(not(feature = "diagnostics"))]
            let checked = false;
            // (A clamp, rect expansion, or check bound its own compute pipeline and root.)
            if ran_compute || checked {
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
            }
            // Where the record is in what the execution reads: in the
            // scratch buffer, or in the host copy itself.
            (clamped, at, split, exec_kind, exec_stride)
        };
        let signature = match parts {
            Some((_, signature)) => Some(signature),
            None => host_signature(exec_kind, exec_stride),
        };
        let Some(signature) = signature else {
            why("no host signature");
            return false;
        };
        let bounded = clamped.as_ref().unwrap_or(&args.buffer);
        // `CAIPI_EI_CENSUS`: what the bind records on the host list.
        let census = crate::eimerge::census().then(|| self.census_host());
        let ran = match exec_kind {
            DRAW | INDEXED => self.prepare_with(list, p, exec_kind == INDEXED),
            MESH => self.prepare_with(list, p, false),
            DISPATCH => {
                if crate::inspector::has_skips() && crate::inspector::should_skip(p) {
                    return true;
                }
                self.bind(list, p, true)
            }
            _ => false,
        };
        if let Some(before) = census {
            crate::eimerge::bound(ran, before, self.census_host());
        }
        if !ran {
            why("prepare failed");
            return false;
        }
        if kind == DISPATCH && crate::rr::watching() {
            self.observe_rr_dispatch(p);
        }
        if kind == DISPATCH && cascade_probe_on() {
            self.probe_cascade_struct(p);
        }
        if kind == DISPATCH && cascade_hold_on() && CASCADE_STRUCT_SIZE.load(Ordering::Relaxed) == 0 {
            self.learn_cascade_struct(p);
        }
        // `CAIPI_GI_PROBE_THROTTLE=N`: skip every Nth frame of ONLY the 3 heavy
        // world-space GI probe-shading kernels while keeping barriers, schedulers,
        // and ping-pong buffers intact.
        if kind == DISPATCH {
            let throttle = crate::perf_flags::gi_probe_throttle();
            if throttle > 1
                && let Some(hash) = p.stages.first().map(|s| s.shader.hash.as_str())
                && matches!(
                    hash,
                    "2fe078146e7045ff" | "a53a7977fe762268" | "5a51983c7d66607b"
                )
            {
                let slot = match hash.as_bytes()[0] {
                    b'2' => 0u64,
                    b'a' => 1,
                    _ => 2,
                };
                if !crate::frame::current().wrapping_add(slot).is_multiple_of(throttle) {
                    return true;
                }
            }
        }
        // A title barrier held for this dispatch: left out before a listed
        // program unless it names the arguments or the count, else recorded
        // now (`crate::relax`; off, one load).
        if kind == DISPATCH {
            let count = counter.as_ref().map_or((0, 0), |&(_, at)| (at, at + 4));
            crate::relax::before_dispatch(list, p, Some([(arguments, arguments + len), count]));
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
        });
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("indirect"));
        #[cfg(feature = "diagnostics")]
        self.draw_bytes(
            list,
            Some(crate::capture::ByteView {
                label: "indirect arguments".to_owned(),
                address: arguments,
                len,
                note: format!("kind {kind}, {max} record(s) of {stride} bytes, as the execution reads them"),
                host: if parts.is_some() {
                    Err("clamped into the scratch buffer in parts: not read".to_owned())
                } else {
                    Ok((bounded.clone(), at, format!("copy {} {}", args.id(), args.placement()), len))
                },
            }),
        );
        #[cfg(feature = "diagnostics")]
        let cells = if kind == DISPATCH { None } else { self.cells_before(list) };
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, kind == DISPATCH, || {
            format!("indirect kind {kind} max {max} stride {stride} at {arguments:#x}{}", if parts.is_some() { " in parts" } else { "" })
        });
        {
            let count = counter.as_ref().map_or((0, 0), |&(_, at)| (at, at + 4));
            self.census(list, kind == DISPATCH, exec_kind == INDEXED, &[(arguments, arguments + len), count]);
        }
        if crate::inspector::capturing_draws() {
            let label = match kind {
                DRAW => "indirect_draw",
                INDEXED => "indirect_indexed",
                MESH => "indirect_mesh",
                DISPATCH => "indirect_dispatch",
                _ => "indirect",
            };
            if kind == DISPATCH {
                crate::inspector::record_call(label, p, max, stride, 0, 0, false, 0, String::new(), String::new());
            } else {
                self.inspector_record(label, max, stride, 0);
            }
        }
        // SAFETY: an open list with everything set; the scratch buffer and
        // host copies are kept alive by the list, and the signature is cached.
        if let Some(((param, dword), _)) = parts {
            unsafe {
                for part in 0..split {
                    list.list.SetComputeRoot32BitConstant(param, part * crate::indirect::PART, dword);
                    let at = at + u64::from(part) * crate::indirect::PART_BYTES;
                    list.list.ExecuteIndirect(signature, 1, bounded, at, None, 0);
                }
                list.list.SetComputeRoot32BitConstant(param, 0, dword);
            }
            self.sent.forget(true, param);
        } else {
            // (Tried 12/24: a dispatch's own groups in x as its count of
            // commands, so that one of no groups is never begun. On a 3090 a
            // count buffer costs each such dispatch ~0.02 ms, +4 to 5 ms a frame.)
            let (count, count_at) = (counter.as_ref().map(|(s, _)| &s.buffer), counter.as_ref().map_or(0, |(s, at)| s.offset(*at)));
            unsafe { list.list.ExecuteIndirect(signature, max, bounded, at, count, count_at) };
        }
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.cells_after(list, cells);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, kind == DISPATCH, Some(if parts.is_some() { None } else { Some((arguments, len)) }));
        if kind == DISPATCH {
            crate::switches::compute(&list.list7);
            count_dispatched();
            if let Some(stage) = p.stages.first() {
                self.ambient_after(list, stage.shader.ambient_role(), stage.translated());
            }
        } else {
            crate::switches::graphics(&list.list7);
            count_drawn();
        }
        true
    }
}

/// Whether a shader view's description names a depth-stencil texture's
/// stencil plane, which the indirect light's stand-in must not take for the
/// depth: formats X32_TYPELESS_G8X24_UINT (22) or
/// X24_TYPELESS_G8_UINT (47), or a view of plane 1 (2D: word 6; 2D array:
/// word 8).
fn stencil_plane(d: &[u32; 10]) -> bool {
    const TEXTURE_2D: u32 = 4;
    const TEXTURE_2D_ARRAY: u32 = 5;
    matches!(crate::resource::pc_format(d[0]), 22 | 47)
        || (d[1] == TEXTURE_2D && d[6] == 1)
        || (d[1] == TEXTURE_2D_ARRAY && d[8] == 1)
}

/// The thread groups that hold `threads` threads in each dimension of a
/// compute pipeline's program: each count divided by the console program's
/// group size, rounded up. The host starts every lane of the last group.
fn groups_of(p: &HostPipeline, threads: [u32; 3]) -> [u32; 3] {
    let Some(stage) = p.stages.first() else { return threads };
    let Some(group) = stage.translated().threads.filter(|g| !g.contains(&0)) else {
        once!(
            pipeline = %p.name,
            "dispatch: counted in threads, of a program without a thread-group size; the counts are dispatched as \
             groups"
        );
        return threads;
    };
    std::array::from_fn(|d| threads[d].div_ceil(group[d]))
}

/// Diagnostics: indirect dispatches of programs with a group base executed
/// as made, by [`crate::indirect::Bound`], and those split, by program.
#[cfg(feature = "diagnostics")]
static BASED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
#[cfg(feature = "diagnostics")]
static SPLIT_BY: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);

/// Diagnostics: an indirect dispatch of a program with a group base,
/// executed as made by its count's bound (`exempt`), or split (`split`,
/// its pipeline).
#[cfg(feature = "diagnostics")]
fn note_based(exempt: Option<crate::indirect::Bound>, split: Option<&crate::pipeline::host::HostPipeline>) {
    if let Some(b) = exempt {
        BASED[b as usize].fetch_add(1, Ordering::Relaxed);
    }
    if let Some(p) = split {
        let hash = p.stages.first().map_or("?", |s| s.shader.hash.as_str());
        let mut by = SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner());
        let by = by.get_or_insert_with(Default::default);
        match by.get_mut(hash) {
            Some(n) => *n += 1,
            None => {
                by.insert(hash.to_owned(), 1);
            }
        }
    }
}

/// The split lines (diagnostics): indirect dispatches of programs with a
/// group base, executed as made or in parts, and the check of those
/// executed as made, per frame.
#[cfg(feature = "diagnostics")]
fn split_report(frames: f64) {
    let [cpu, writer, screen, unread] = [0, 1, 2, 3].map(|i| BASED[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let mut by: Vec<(String, u64)> =
        SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default().into_iter().collect();
    by.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let split = by.iter().map(|(_, n)| *n).sum::<u64>() as f64 / frames;
    let most: Vec<String> = by.iter().take(16).map(|(h, n)| format!("{h} {:.1}", *n as f64 / frames)).collect();
    tracing::debug!(
        "  indirect dispatches of programs that take their first group's number, per frame: {:.1} executed as the \
         title made them ({cpu:.1} bounded by the CPU's caps, {writer:.1} by their writer's groups, {screen:.1} by \
         the screen's tiles, {unread:.1} with no bound read and nothing read that passes the limit); {split:.1} \
         executed in two parts through our clamp pass ({} programs), by program, most first: {}",
        cpu + writer + screen + unread,
        by.len(),
        most.join(", "),
    );
    let asked = &crate::indirect::EXEMPT_ASKED;
    let [over, largest, tag] = [0, 1, 2].map(|i| asked[i].swap(0, Ordering::Relaxed));
    tracing::debug!(
        "  indirect records executed as made that asked more than 65,535 groups in a dimension (must be 0; a \
         program that does belongs in indirect.rs OVER): {:.1} per frame; the most groups in x one asked: \
         {largest}; a program one of them was of: {}",
        over as f64 / frames,
        if over == 0 { "none".to_owned() } else { format!("{tag:08x}") },
    );
}

/// Only a full-size single-slice texture identifies the screen grid
/// (`CAIPI_INDIRECT_ADAPTIVE_SPLIT=1`).
fn split_extent(desc: &D3D12_RESOURCE_DESC) -> Option<(u32, u32)> {
    let limit = D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION;
    let width = u32::try_from(desc.Width).ok()?;
    (desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.SampleDesc.Count == 1
        && desc.MipLevels != 0
        && (1..=limit).contains(&width)
        && (1..=limit).contains(&desc.Height))
    .then_some((width, desc.Height))
}

/// The extent of the 2D texture a whole-resource view reads
/// (`CAIPI_INDIRECT_ADAPTIVE_SPLIT=1`).
fn split_texture(view: View, kind: ResourceType) -> Option<(u32, u32)> {
    let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
    let resource = match (kind, view) {
        (ResourceType::Srv, View::Shader(r, None)) | (ResourceType::Uav, View::Unordered(r, 0, None)) => r,
        (ResourceType::Srv, View::Shader(r, Some(d)))
            if d[1] == D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32 && d[4] == 0 && d[5] != 0 && d[6] == 0 && d[7] == 0 =>
        {
            r
        }
        (ResourceType::Uav, View::Unordered(r, 0, Some(d)))
            if d[1] == D3D12_UAV_DIMENSION_TEXTURE2D.0 as u32 && d[2] == 0 && d[3] == 0 =>
        {
            r
        }
        _ => return None,
    };
    let copy = crate::resource::host_copy_made(resource as This)?;
    // SAFETY: the shared copy retains the texture.
    split_extent(&unsafe { copy.texture.GetDesc() })
}

/// The bytes of a typed gather list or a raw/structured decal UAV: a
/// complete view from element zero, with no counter.
fn split_buffer(view: &View, kind: ResourceType, stride: u32) -> Option<u64> {
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32_UINT};
    let words: &[u32] = match (kind, view) {
        (ResourceType::Srv, View::Shader(_, Some(d))) | (ResourceType::Uav, View::Unordered(_, 0, Some(d))) => d,
        (ResourceType::Srv, View::Placed(false, r, d)) | (ResourceType::Uav, View::Placed(true, r, d))
            if r[0] == D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32 =>
        {
            d
        }
        _ => return None,
    };
    let valid = match kind {
        ResourceType::Srv => {
            words[1] == D3D12_SRV_DIMENSION_BUFFER.0 as u32
                && words[0] == DXGI_FORMAT_R32_UINT.0 as u32
                && words[4..6] == [0, 0]
                && words[7..9] == [0, 0]
        }
        ResourceType::Uav => {
            words[1] == D3D12_UAV_DIMENSION_BUFFER.0 as u32
                && words[2..4] == [0, 0]
                && words[6..8] == [0, 0]
                && ((words[0] == 0 && words[5] == stride && words[8] == 0)
                    || (words[0] == DXGI_FORMAT_R32_TYPELESS.0 as u32
                        && words[5] == 0
                        && words[8] == D3D12_BUFFER_UAV_FLAG_RAW.0 as u32))
        }
        _ => false,
    };
    if !valid {
        return None;
    }
    let (at, bytes) = crate::descriptor::host::buffer_range(view)?;
    let (base, size) = crate::descriptor::host::buffer_extent(view)?;
    (base != 0 && at == base && bytes != 0 && bytes <= size && base.checked_add(size).is_some()).then_some(bytes)
}

/// Where a compute pipeline's program takes the number of its first thread
/// group (`caipi_shader::emit::USER_GROUP_BASE`): the root parameter of
/// its user data and the dword in it. Looked for once a pipeline.
fn group_base(p: &crate::pipeline::host::HostPipeline) -> Option<(u32, u32)> {
    *p.group_base.get_or_init(|| {
        let stage = p.stages.first().filter(|_| p.compute)?;
        let (param, _) = stage.user_data?;
        let base = RootType::Other(caipi_shader::emit::USER_GROUP_BASE);
        let word = stage.translated().host.user_data.iter().find(|u| u.root == base)?;
        Some((param, word.index))
    })
}

/// `crate::indirect::bounded` of a compute pipeline's program, whose answer
/// is the program's and the run's. Asked once a pipeline.
fn host_bound(p: &crate::pipeline::host::HostPipeline) -> Option<crate::indirect::Bound> {
    *p.host_bound.get_or_init(|| crate::indirect::bounded(p.stages.first()?.shader.hash.as_str()))
}

/// The host command signatures made, by argument kind and stride: a few for
/// the run, never let go.
type HostSignatures = Vec<((u32, u32), &'static ID3D12CommandSignature)>;

// Each thread keeps the host command signatures it asked for: the global lock
// is taken only on a thread's first ask of a `(kind, stride)` pair.
thread_local! {
    static HOST_SIGNATURES: std::cell::RefCell<HostSignatures> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The host command signature for `(kind, stride)`, made at its first ask;
/// `None` where the host refuses it (asked again at the next). No COM count
/// is taken: it is kept for the run.
fn host_signature(kind: u32, stride: u32) -> Option<&'static ID3D12CommandSignature> {
    if let Some(s) = HOST_SIGNATURES.with_borrow(|m| m.iter().find(|(k, _)| *k == (kind, stride)).map(|&(_, s)| s)) {
        return Some(s);
    }
    let signature = host_signature_made(kind, stride)?;
    HOST_SIGNATURES.with_borrow_mut(|m| m.push(((kind, stride), signature)));
    Some(signature)
}

/// [`host_signature`], from the signatures every thread shares.
fn host_signature_made(kind: u32, stride: u32) -> Option<&'static ID3D12CommandSignature> {
    static MADE: std::sync::Mutex<HostSignatures> = std::sync::Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&(_, s)) = made.iter().find(|(k, _)| *k == (kind, stride)) {
        return Some(s);
    }
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    };
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of one argument; no root arguments.
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        once!(error = %e, kind, stride, "host command signature: refused");
        return None;
    }
    let signature = signature?;
    #[cfg(feature = "diagnostics")]
    crate::passes::signature(&signature, kind);
    crate::audit::signature(&signature, kind);
    let signature: &'static ID3D12CommandSignature = Box::leak(Box::new(signature));
    made.push(((kind, stride), signature));
    Some(signature)
}

/// For the table at `table`, the entries among the shader's half places
/// there (`halves`, their dwords, `HostShader::half_views`) whose view has
/// an unsigned twin (`crate::halves::twin`): (entry, view, twin). Each half
/// place's view is counted by its format (`crate::halves::looked`).
fn half_twins(
    heap: &crate::descriptor::Heap,
    live: &crate::descriptor::stage::Live,
    table: u64,
    halves: &[u32],
) -> Vec<(u32, View, View)> {
    let mut twins = Vec::new();
    for &dword in halves {
        let k = dword / 8;
        let handle = table + u64::from(k) * 32;
        // (An entry past the heap's end has no record: the list names the null slot.)
        let view = if heap.index(handle).is_none() {
            None
        } else if let Some(r) = crate::descriptor::staged_record(handle)
            && let Some(taken) = crate::descriptor::stage::find(&r, live)
        {
            Some(taken.view().clone())
        } else {
            crate::descriptor::view(handle)
        };
        if let Some(twin) = crate::halves::looked(view.as_ref())
            && let Some(view) = view
            && !twins.iter().any(|w: &(u32, View, View)| w.0 == k)
        {
            twins.push((k, view, twin));
        }
    }
    twins
}

/// The barrier census (`State::census`): the title memory `view` shows,
/// read, or written if it is an unordered access view of a stage that may
/// store (`stores`). Samplers and views of nothing touch nothing; a view
/// whose memory is not found is counted and taken as unknown memory.
fn census_view(a: &mut crate::audit::census::Access, view: &View, stores: bool) {
    use crate::audit::census as c;
    if crate::descriptor::stage::of_nothing(view) {
        return;
    }
    let write = stores && matches!(view, View::Unordered(..) | View::Placed(true, ..));
    match view {
        View::Sampler(_) | View::ConsoleSampler(_) => {}
        View::Constant(at, size) => {
            if *at != 0 {
                a.touch(false, *at, at.saturating_add(u64::from(*size).max(1)), false, false);
            }
        }
        _ => {
            if let Some((at, len)) = crate::descriptor::host::buffer_range(view) {
                a.touch(write, at, at.saturating_add(len.max(1)), false, false);
                return;
            }
            match view {
                View::Shader(r, _) | View::Unordered(r, ..) => a.resource(write, *r as This),
                View::Placed(_, resource, desc) => {
                    let at = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    let bytes = if resource[0] == 1 {
                        Some(u64::from(resource[4]) | u64::from(resource[5]) << 32)
                    } else {
                        crate::resource::placed_bytes(resource)
                    };
                    match bytes {
                        Some(n) if at != 0 => a.touch(write, at, at.saturating_add(n.max(1)), resource[0] != 1, false),
                        _ => {
                            a.unresolved += 1;
                            a.unknown |= if write { c::WRITES_MEMORY } else { c::READS_MEMORY };
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// The kind a list's entry is made readable as: its class in the table's
/// layout ([`Built::entries`]).
fn entry_kind(entry: u32) -> ResourceType {
    match entry >> crate::tablefill::CLASS_SHIFT & 3 {
        crate::tablefill::SRV => ResourceType::Srv,
        crate::tablefill::UAV => ResourceType::Uav,
        _ => ResourceType::Cbv,
    }
}

impl Meeting {
    /// The list's entry of the staged view at slot `word` met so; none where
    /// it is to be found from the view.
    fn entry(self, word: u32) -> Option<Entry> {
        let (owed, lasts) = match self {
            Meeting::Ready(lasts) => (false, lasts),
            Meeting::Owed => (true, Lasts::Counts),
            Meeting::Asked => return None,
        };
        Some(Entry { word, owed, lasts, own: Own::None })
    }
}

/// What an entry told late is, by its record, for the counts.
fn late_kind(words: [u32; 8], record: Option<&crate::descriptor::Record>) -> crate::tablefill::M {
    use crate::descriptor::stage::Unsaid;
    use crate::tablefill::M;
    match record.map(crate::descriptor::stage::unsaid) {
        Some(Unsaid::Entry) => M::LateEntry,
        Some(Unsaid::Placed) => M::LatePlaced,
        Some(Unsaid::Words) => M::LateWords,
        None if crate::descriptor::whole_constant(words).is_some() => M::LateConstants,
        None => M::LateOther,
    }
}

/// The word of the table entry at `handle` if its record carries bytes of
/// the fed heap (`crate::descriptor::stage::carried_bytes`): their place in
/// the heap view (`caipi_shader::emit::BYTES_IN_HEAP`), and the list's
/// read of them noted, as for a table's constants ([`table_constants`]):
/// they are complete before the list is closed, and its submission goes
/// behind their copies. No view is made and nothing is held; the word
/// stands while the list does. None for any other record, and for bytes the
/// heap view does not show on 16 bytes (or with no heap view): that entry
/// is a view like any other.
#[cfg(feature = "diagnostics")]
fn bytes_word(list: &HostList, host: &crate::descriptor::host::HostHeap, handle: u64) -> Option<u32> {
    let r = crate::descriptor::staged_record(handle)?;
    bytes_word_of(list, host, &r)
}

fn bytes_word_of(list: &HostList, host: &crate::descriptor::host::HostHeap, r: &crate::descriptor::Record) -> Option<u32> {
    let (at, len) = crate::descriptor::stage::carried_bytes(r)?;
    let units = host.heap_view(at, len)?;
    let copy = crate::heapfeed::copy_holding(at, u64::from(len))?;
    copy.refresh(list, at, u64::from(len), Ask::sized(Who::TableSrv, u64::from(len)));
    Some(caipi_shader::emit::BYTES_IN_HEAP | units)
}

/// A list's entry (its index and class) with what a walk found: what its
/// word is ([`Own`]), whether its work is owed again ([`OWED`]) and how long
/// the work done stands ([`Lasts`]).
fn walked(entry: u32, found: &Entry) -> u32 {
    entry & !(3 << OWN_SHIFT | OWED | 3 << LASTS_SHIFT)
        | (found.own as u32) << OWN_SHIFT
        | if found.owed { OWED } else { 0 }
        | (found.lasts as u32) << LASTS_SHIFT
}

impl Built {
    /// Sets `owed` and `owing` by the entries that are [`OWED`].
    fn owe(&mut self) {
        self.owing.clear();
        self.owing.resize(self.words.len().div_ceil(64), 0);
        self.owed = 0;
        self.lasts_mask = 0;
        for &e in &self.entries {
            self.lasts_mask |= Lasts::of(e).bit();
            if e & OWED != 0 {
                let k = (e & crate::tablefill::INDEX) as usize;
                self.owing[k / 64] |= 1 << (k % 64);
                self.owed += 1;
            }
        }
    }

    /// Whether the entry at slot `k` of the table is owed.
    fn owes(&self, k: u32) -> bool {
        self.owing.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0)
    }
}

/// How long the work of `readable`'s answer stands; with none, it is owed
/// at every read.
fn lasts_of(steady: Option<Steady>) -> Lasts {
    steady.map_or(Lasts::Counts, Steady::lasts)
}

/// What a depth view does with its texture: `DEPTH_READ` if the view
/// writes no plane the format has (the title's read-only flags, with
/// which the host view is made), else `DEPTH_WRITE`
/// (`State::targets_used` notes each).
fn depth_state(texture: &ID3D12Resource, desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> u32 {
    // D16_UNORM and D32_FLOAT: depth formats without a stencil plane.
    const ONE_PLANE: [i32; 2] = [55, 40];
    let Some(desc) = desc else {
        return DEPTH_WRITE;
    };
    let format = if desc.Format.0 == 0 {
        // SAFETY: a live texture; a view without a format has its own.
        unsafe { texture.GetDesc() }.Format.0
    } else {
        desc.Format.0
    };
    let mut needed = D3D12_DSV_FLAG_READ_ONLY_DEPTH.0;
    if !ONE_PLANE.contains(&format) {
        needed |= D3D12_DSV_FLAG_READ_ONLY_STENCIL.0;
    }
    if desc.Flags.0 & needed == needed {
        DEPTH_READ
    } else {
        DEPTH_WRITE
    }
}

/// Whether a list's slot made for `view` ([`State::view_entry`]) shows at a
/// later bind of the list what a slot made then would (`CAIPI_BYTE_VIEWS_CACHE`):
/// a shader or unordered view of a texture object. Its record names its table
/// entry and the entry's generation, which `crate::descriptor::forget` changes
/// when the title releases the object, so a texture made later at the same
/// address (raw pointer reuse) has other record words and another key; and the
/// object's host copy (and a depth texture's twin) is made once for the
/// object's life (`crate::resource`'s `hosted_ref`), so the slot names what a
/// new one would. Not kept: views found by an address (constant views, views
/// of placed memory and mip handles, whose memory another resource can take
/// while the list records, `crate::texevents`), buffer objects' views (their
/// copy is found by range, `crate::shadow`), samplers.
fn byte_view_lasts(view: &View) -> bool {
    match view {
        View::Shader(resource, _) | View::Unordered(resource, ..) => {
            crate::resource::buffer_bytes(*resource as This).is_none()
        }
        _ => false,
    }
}

/// The fed heap's copy and the bytes of it (their address and length) that
/// `view` reads, if the record `words` it was decoded from carries them
/// (`crate::descriptor::stage::carried_bytes`). A slot made for such a view
/// shows at a later bind of the list what a slot made then would: the
/// record names the view whole (its address, and its shape by a number that
/// stays that shape's for the run); every lookup of those bytes answers with
/// the fed heap's one copy, made once and never let go, whatever the title
/// registers or releases (`crate::descriptor::host`'s `fed_bytes`); and the
/// slot and the early bytes noted for it (`HostHeap::set_shift`) are the
/// list's until its slots are given back, when what it kept is emptied.
fn fed_bytes_of(view: &View, words: [u64; 4]) -> Option<(&'static std::sync::Arc<crate::shadow::Shadow>, u64, u64)> {
    let (at, len) = carried_by(view, words)?;
    Some((crate::heapfeed::copy_holding(at, len)?, at, len))
}

/// The address and length of the bytes of the fed heap that the record
/// `words` of `view` carries: a shader view of a placed buffer's.
fn carried_by(view: &View, words: [u64; 4]) -> Option<(u64, u64)> {
    const BUFFER: u32 = 1;
    if !matches!(view, View::Placed(false, resource, _) if resource[0] == BUFFER) {
        return None;
    }
    let words = std::array::from_fn(|i| (words[i / 2] >> (32 * (i % 2))) as u32);
    let record = crate::descriptor::staged_record_of(words)?;
    let (at, len) = crate::descriptor::stage::carried_bytes(&record)?;
    Some((at, u64::from(len)))
}

/// `staged`: the staged view the list took for `view`. What its making
/// resolved is used in place of resolving the view again: a buffer view's
/// copy (`crate::descriptor::stage`'s `Answer`), and what a use of a texture
/// view finds it to be (`crate::descriptor::host::TextureUse`: the view a
/// placed one stands for, the host copy, a cast, an alias). What is left
/// here is the list's and the command's: the note of the use, an alias's
/// copy, the cast's read or write, the twin's hold. Returns what a later use
/// of the view in the same list needs ([`Steady`]); none: all of this again.
///
/// A buffer view's copy whose card buffer is the layer's
/// (`Shadow::only_held`: the fed heap, pieces, memory the GPU owns, a
/// buffer object's copy) needs of the list only that it hold the copy
/// (`Shadow::owned_use`), so the answer stands while the list does; of a
/// buffer object's copy, until a write lock on an object opens (the use
/// under an open lock is noted, `crate::bufobj::opened`). Any other copy
/// gets its refresh step, which stands until the list's refreshes are
/// emptied. Shaders' writes through a copy whose writes do not stay are
/// declared at every use.
fn readable(
    list: &HostList,
    kind: ResourceType,
    view: &View,
    staged: Option<&crate::descriptor::stage::Taken>,
) -> Option<Steady> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    #[cfg(feature = "diagnostics")]
    let _timed = drawstat::span(drawstat::READABLE, drawstat::READABLE_T);
    #[cfg(feature = "diagnostics")]
    crate::texevents::picked(view);
    #[cfg(feature = "diagnostics")]
    if let View::Shader(resource, _) = view
        && crate::descriptor::host::is_texture_view(view)
    {
        crate::texevents::drawn_object(*resource as crate::object::This);
    }
    // Diagnostics: what the ask found.
    #[cfg(feature = "diagnostics")]
    let mut found = drawstat::OTHER;
    const UNORDERED_ACCESS: u32 = 0x8;
    // A view of nothing: nothing to make readable, now or later.
    if crate::descriptor::stage::of_nothing(view) {
        #[cfg(feature = "diagnostics")]
        drawstat::add(found, 1);
        return Some(Steady::Any);
    }
    let mut steady = None;
    // A texture view's resolution, kept by its staged view.
    let kept = staged.and_then(crate::descriptor::stage::Taken::texture);
    #[cfg(feature = "diagnostics")]
    if let Some(kept) = kept {
        use crate::descriptor::host::texture_check;
        drawstat::add(drawstat::TEXTURE_KEPT, 1);
        texture_check::compare(view, kept);
    }
    let fresh_placed;
    let placed = match kept {
        Some(kept) => kept.placed.as_ref(),
        None => {
            fresh_placed = crate::descriptor::host::placed_texture(view);
            fresh_placed.as_ref()
        }
    };
    let view = placed.unwrap_or(view);
    // Buffer views read title memory: their range is copied at submission;
    // what shaders write through unordered access goes back to it after.
    let fresh;
    let copy = match staged.and_then(crate::descriptor::stage::Taken::answer) {
        Some((resolved, _stamp, _range)) => {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_STAGED, 1);
                let (shadow, address, len) = resolved;
                let now = crate::descriptor::host::buffer_copy(view);
                resolved_check::compare(
                    Asker::TableView.words(),
                    "the staged view",
                    address,
                    len,
                    _stamp,
                    Some(_range),
                    Some((shadow, address, len)),
                    now.as_ref().map(|(s, a, l)| (&**s, *a, *l)),
                );
            }
            resolved.0.used_again();
            Some(resolved)
        }
        // A view of a texture has no buffer copy.
        None if kept.is_some() => None,
        None => {
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::buffer_range(view).is_some_and(|r| r.1 > 0) {
                drawstat::add(drawstat::FINDS + Asker::TableView as usize, 1);
            }
            fresh = crate::descriptor::host::buffer_copy(view);
            fresh.as_ref().map(|(copy, address, len)| (&**copy, *address, *len))
        }
    };
    if let Some((shadow, address, len)) = copy {
        let who = match kind {
            ResourceType::Srv => Who::TableSrv,
            ResourceType::Uav => Who::TableUav,
            ResourceType::Cbv => Who::TableCbv,
            _ => Who::TableOther,
        };
        // Shaders' writes through it stay in the buffer, with nothing to
        // declare: the fed heap. Through any other copy they are declared at
        // every use.
        let declared = kind == ResourceType::Uav && !shadow.writes_stay();
        if shadow.only_held() {
            let _first = shadow.owned_use(list, address, len, Ask::sized(who, len));
            steady = match (shadow.uploaded(), declared) {
                (_, true) => None,
                (true, false) => Some(Steady::Object),
                (false, false) => Some(Steady::Held { writes: shadow.writes_stay() }),
            };
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_OWNED;
                drawstat::add(if _first { drawstat::OWNED_FIRST } else { drawstat::OWNED_AGAIN }, 1);
                drawstat::add(drawstat::OWNED_OBJECT, u64::from(matches!(steady, Some(Steady::Object))));
            }
        } else {
            shadow.refresh(list, address, len, Ask::sized(who, len));
            if !declared {
                steady = Some(Steady::Read);
            }
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_REFRESH;
                drawstat::add(drawstat::REFRESHES, 1);
            }
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::UNORDERED_DECLARED, u64::from(declared));
        if kind == ResourceType::Uav {
            // A shader that cannot store to buffers leaves the range as
            // the title has it: nothing to find afterwards.
            if STORES.get() {
                shadow.gpu_writes(list, address, len);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOut, 1);
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOutBytes, len);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    if found == drawstat::OTHER && view.is_buffer() {
        found = drawstat::BUFFER_NONE;
    }
    // A buffer view has no host side below (`crate::resource::host_side` and
    // `alias_of` give none for a buffer), and the title's object need not be
    // looked at to hear so. (The diagnostics count and trace it below.)
    #[cfg(not(feature = "diagnostics"))]
    if staged.and_then(crate::descriptor::stage::Taken::answer).is_some() {
        return steady;
    }
    // A texture view's host side, asked by the uses below that read it
    // (`crate::descriptor::host::TextureSide`) unless it was kept.
    let mut asked = None;
    match (view, kind) {
        (View::Shader(resource, _), ResourceType::Srv) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE;
            }
            let this = *resource as This;
            // Its host side: whether it is a view the title placed in
            // another format that is a view of the texture the host writes
            // there (`crate::formatviews`), its host copy, and an alias.
            let side = match kept {
                Some(kept) => &kept.side,
                None => &*asked.insert(crate::descriptor::host::TextureSide::of(view, placed.is_some())),
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::TEXTURE_RESOLVED, u64::from(side.copy.is_some()));
            // A view the title placed, in another format, in the memory of
            // a texture the host writes: that texture's texels, copied on
            // the host (title memory does not have them).
            let alias = side.alias.map(|source| source as This);
            let aliased = alias.is_some_and(|source| crate::texture::alias(list, this, source));
            // Diagnostics: a use of a texture the title fills.
            #[cfg(feature = "diagnostics")]
            if !aliased
                && let Some(copy) = &side.copy
                && copy.title_written()
            {
                crate::texture::used(this);
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = aliased;
            if let Some(copy) = &side.copy {
                // Read through a view in another format by a command that
                // also writes it (`CS_ScreenProbes_PrefilterRadianceMips`):
                // the command's use of it is the write, as the console
                // reads the memory as it is.
                let written_here = side.cast && CAST_USE.with_borrow_mut(|c| c.read(*resource));
                if !written_here {
                    const SHADER_READ: u32 = 0x40 | 0x80;
                    list.uses(this, copy, SHADER_READ);
                }
                // Read again in the list, the note stands until a texture
                // of the list is written: but a view placed by the title,
                // an alias's copy, and a depth texture (a draw between may
                // write it) are asked at every use.
                const DEPTH_STENCIL: u32 = 0x2;
                if placed.is_none() && alias.is_none() && copy.flags() & DEPTH_STENCIL == 0 {
                    steady = Some(Steady::Texture);
                }
            }
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                // SAFETY: a live resource.
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::read(*resource as usize, &d);
                if d.Flags.0 & 7 == 0 {
                    tracing::trace!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "texture read: a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, _), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE_UNORDERED;
            }
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            // Its host side: its host copy and a depth texture's twin.
            let side = match kept {
                Some(kept) => &kept.side,
                None => &*asked.insert(crate::descriptor::host::TextureSide::of(view, placed.is_some())),
            };
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                drawstat::add(drawstat::TEXTURE_RESOLVED, 1);
                // SAFETY: a live resource.
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::written(*resource as usize, &d);
            }
            if let Some(copy) = &side.copy {
                list.uses(*resource as This, copy, UNORDERED_ACCESS);
                match &side.twin {
                    // Unordered access to a depth texture is its colour
                    // twin's, which holds what the texture does from the
                    // title's barrier into that layout on
                    // (`HostList::twin_in`).
                    Some(twin) => list.holds_twin(twin),
                    None => CAST_USE.with_borrow_mut(|c| c.wrote(*resource)),
                }
            }
        }
        _ => {}
    }
    #[cfg(feature = "diagnostics")]
    drawstat::add(found, 1);
    steady
}

/// A view in a few words (diagnostics builds).
#[cfg(feature = "diagnostics")]
fn describe(view: Option<&View>) -> String {
    let texture = |r: This| {
        crate::resource::host_made(r).map(|t| {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!("{}x{} f{} flags {:#x} of {r:?}", d.Width, d.Height, d.Format.0, d.Flags.0)
        })
    };
    match view {
        None => "no view".into(),
        // A ray-tracing structure (dimension 11): its location.
        Some(View::Shader(0, Some(d))) if d[1] == 11 => {
            format!("structure at {:#x}", u64::from(d[4]) | u64::from(d[5]) << 32)
        }
        Some(v @ View::Shader(r, _)) => texture(*r as This)
            .unwrap_or_else(|| format!("buffer {:?}", crate::descriptor::host::buffer_range(v))),
        Some(v @ View::Unordered(r, ..)) => match texture(*r as This) {
            Some(t) => format!("uav texture {t}"),
            None => format!(
                "uav resource {r:#x} buffer {:?}",
                crate::descriptor::host::buffer_range(v)
            ),
        },
        Some(View::Placed(u, r, d)) => format!(
            "placed uav={u} dim {} {}x{} f{} layout {:#x} at {:#x}",
            r[0],
            u64::from(r[4]) | u64::from(r[5]) << 32,
            r[6],
            r[8],
            r[11],
            u64::from(d[10]) | u64::from(d[11]) << 32
        ),
        // The first four values, as a colour rectangle's constants are.
        Some(View::Constant(address, size))
            if *size >= 16 && crate::texture::committed(*address as *const u8, 16) =>
        {
            // Read through the kernel, not in place.
            let mut bytes = [0u8; 16];
            crate::host::read_into(*address as *const u8, &mut bytes);
            let v: [f32; 4] = std::array::from_fn(|i| f32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap_or_default()));
            format!("Constant({address:#x}, {size}) {v:?}")
        }
        Some(v) => format!("{v:?}").chars().take(60).collect(),
    }
}

/// The console's own primitive topologies.
const TRIANGLE_FAN: u32 = 6;
const RECTANGLES: u32 = 17;
const LINE_LOOP: u32 = 18;
const QUADS: u32 = 19;
const QUAD_STRIP: u32 = 20;

/// What one draw or dispatch does with textures it may also read through
/// a view in another format ([`CAST_USE`]).
struct CastUse {
    written: Vec<usize>,
    /// Diagnostics: those read through such a view, and whether one is
    /// both (counted, `crate::formatviews::both_ways`).
    #[cfg(feature = "diagnostics")]
    read: Vec<usize>,
    #[cfg(feature = "diagnostics")]
    both: bool,
}

impl CastUse {
    fn clear(&mut self) {
        self.written.clear();
        #[cfg(feature = "diagnostics")]
        {
            self.read.clear();
            self.both = false;
        }
    }

    /// The command reads `texture` through a view in another format:
    /// whether it moved it to unordered access already.
    fn read(&mut self, texture: usize) -> bool {
        let written = self.written.contains(&texture);
        #[cfg(feature = "diagnostics")]
        {
            self.read.push(texture);
            self.both |= written;
        }
        written
    }

    /// The command moves `texture` to unordered access.
    fn wrote(&mut self, texture: usize) {
        self.written.push(texture);
        #[cfg(feature = "diagnostics")]
        if !self.read.is_empty() && self.read.contains(&texture) {
            self.both = true;
        }
    }
}

/// Fixed-function state, straight onto the host list.
pub(crate) fn viewports(list: &HostList, viewports: &[D3D12_VIEWPORT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetViewports(viewports) };
}

pub(crate) fn scissors(list: &HostList, rects: &[RECT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetScissorRects(rects) };
}

pub(crate) fn blend_factor(list: &HostList, factor: Option<&[f32; 4]>) {
    // SAFETY: an open list.
    unsafe { list.list.OMSetBlendFactor(factor) };
}

pub(crate) fn stencil_ref(list: &HostList, reference: u32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || format!("STENCIL REF {reference:#x}"));
    // SAFETY: an open list.
    unsafe { list.list.OMSetStencilRef(reference) };
}

pub(crate) fn depth_bounds(list: &HostList, min: f32, max: f32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        format!("DEPTH BOUNDS {min}..{max}")
    });
    if crate::host::host().is_some_and(|h| h.depth_bounds()) {
        // SAFETY: an open `ID3D12GraphicsCommandList7` (inherits List1) on a
        // device that supports depth bounds.
        unsafe { list.list7.OMSetDepthBounds(min, max) };
    }

}

/// `CAIPI_SAME_STATE_SKIP=1` (or `on`): a title's call that sets the
/// fixed-function state its host list holds already is not passed on.
/// Off unless asked.
fn same_state_skipped() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = matches!(std::env::var("CAIPI_SAME_STATE_SKIP").as_deref(), Ok("1" | "on"));
        if on {
            tracing::info!("draw: calls that set the fixed-function state a host list holds are skipped (CAIPI_SAME_STATE_SKIP)");
        }
        on
    })
}

/// The title's topology onto the host list; console-only ones become host
/// lists (see [`crate::primitive`]).
fn emit_topology(list: &HostList, topology: u32) {
    let host = match topology {
        RECTANGLES => 4,
        TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP => {
            once!(topology, "topology: a console topology is drawn as a triangle list");
            4
        }
        t => t,
    };
    // SAFETY: an open list.
    unsafe {
        list.list
            .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32))
    };
}

/// Bit for bit: -0.0 is not 0.0, and a NaN is itself.
fn f32_array_eq<const N: usize>(a: &[f32; N], b: &[f32; N]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

fn viewports_eq(a: &[D3D12_VIEWPORT], b: &[D3D12_VIEWPORT]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.TopLeftX.to_bits() == y.TopLeftX.to_bits()
                && x.TopLeftY.to_bits() == y.TopLeftY.to_bits()
                && x.Width.to_bits() == y.Width.to_bits()
                && x.Height.to_bits() == y.Height.to_bits()
                && x.MinDepth.to_bits() == y.MinDepth.to_bits()
                && x.MaxDepth.to_bits() == y.MaxDepth.to_bits()
        })
}

fn rects_eq(a: &[RECT], b: &[RECT]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.left == y.left && x.top == y.top && x.right == y.right && x.bottom == y.bottom)
}

#[cfg(test)]
mod byte_views_tests {
    use super::{View, byte_view_lasts, carried_by, fed_bytes_of};

    /// `CAIPI_BYTE_VIEWS_CACHE`: a slot of a view found by an address (another
    /// resource can take the memory while the list records) or of a sampler is
    /// never kept for the list's later binds.
    #[test]
    fn views_found_by_an_address_are_never_kept() {
        assert!(!byte_view_lasts(&View::Constant(0x1000, 256)));
        assert!(!byte_view_lasts(&View::Placed(false, [2; 14], [0; 16])));
        assert!(!byte_view_lasts(&View::Placed(true, [1; 14], [0; 16])));
        assert!(!byte_view_lasts(&View::Sampler([0; 13])));
        assert!(!byte_view_lasts(&View::ConsoleSampler([0; 27])));
    }

    /// The four words of a record of ours: a view of placed memory (kind 2)
    /// with shape 5, which carries `carried`.
    fn words(carried: [u32; 5]) -> ([u64; 4], crate::descriptor::Record) {
        let r = crate::descriptor::Record { i: 0x1234_5000, generation: 2 << 30 | 5 << 8, carried };
        let w = [u32::from_le_bytes(*b"vVIE"), r.i, r.generation, carried[0], carried[1], carried[2], carried[3], carried[4]];
        (std::array::from_fn(|i| u64::from(w[2 * i]) | u64::from(w[2 * i + 1]) << 32), r)
    }

    /// `CAIPI_CPU_PACK`: of the views found by an address only a shader's of a
    /// buffer whose record carries its bytes of the fed heap is one kept; not
    /// one that carries nothing, whose carried words are another record's, or
    /// that is unordered or a texture's.
    #[test]
    fn only_a_buffer_view_whose_record_carries_its_bytes_is_of_the_fed_heap() {
        let buffer = View::Placed(false, [1; 14], [0; 16]);
        let (bare, r) = words([0; 5]);
        assert_eq!(carried_by(&buffer, bare), None);
        let carried = crate::descriptor::stage::bytes_words(&r, 0x12_3456_7890, 4096);
        let (fed, _) = words(carried);
        assert_eq!(carried_by(&buffer, fed), Some((0x12_3456_7890, 4096)));
        assert_eq!(carried_by(&View::Placed(true, [1; 14], [0; 16]), fed), None);
        assert_eq!(carried_by(&View::Placed(false, [2; 14], [0; 16]), fed), None);
        assert_eq!(carried_by(&View::Constant(0x1000, 256), fed), None);
        // The same words beside another view's index: the check is not theirs.
        let mut other = fed;
        other[0] ^= 1 << 40;
        assert_eq!(carried_by(&buffer, other), None);
        // No heap is fed here: nothing is kept.
        assert!(fed_bytes_of(&buffer, fed).is_none());
    }
}

#[cfg(test)]
mod views_by_slot_tests {
    use super::*;

    /// What later stages name in a table is found by its root parameter, all
    /// of them together, up to a table's most entries.
    #[test]
    fn later_stages_names_are_of_their_table() {
        let many = [1u64; LATER_WORDS + 3];
        let tables: [(u8, &[u64]); 4] = [(2, &[0b0110]), (3, &[u64::MAX, 7]), (2, &[0b1000, 1 << 63]), (4, &many)];
        let names = later_names(2, tables.into_iter());
        assert_eq!(names[..3], [0b1110, 1 << 63, 0]);
        assert_eq!(later_names(4, tables.into_iter()), [1; LATER_WORDS]);
        assert_eq!(later_names(5, tables.into_iter()), [0; LATER_WORDS]);
        let reads = Reads { named: &[], bits: &[], picks: &[9], later: &names, views: true, more: true };
        assert!(reads.later(1) && reads.later(127) && !reads.later(0) && !reads.later(9) && !reads.later(5000));
        assert!(reads.has(9) && !reads.has(1));
    }

    /// The slots kept by records' words go with the state's place in the
    /// order of lists, and with any slot that moved.
    #[test]
    fn slots_kept_by_words_go_when_a_slot_moves() {
        let mut kept = ByWords::default();
        kept.under(5, 1).insert(77, 4);
        assert_eq!(kept.under(5, 1).get(&77), Some(&4));
        assert_eq!(kept.under(5, 2).get(&77), None);
        kept.under(5, 2).insert(77, 6);
        assert_eq!(kept.under(6, 2).get(&77), None);
    }

    /// A slot made for constants goes when the list's refreshes are emptied, in
    /// another list and in another view heap.
    #[test]
    fn constants_slots_go_with_the_lists_refreshes() {
        let mut kept = ConstantViews::default();
        kept.under(1, ((5, 0), 3)).insert((0x1000, 256), (4, false));
        assert_eq!(kept.under(1, ((5, 0), 3)).get(&(0x1000, 256)), Some(&(4, false)));
        assert_eq!(kept.under(1, ((5, 0), 3)).get(&(0x1000, 512)), None);
        assert!(kept.under(1, ((5, 1), 3)).is_empty());
        kept.under(1, ((5, 1), 3)).insert((0x1000, 256), (5, true));
        assert!(kept.under(1, ((6, 1), 3)).is_empty());
        kept.under(1, ((6, 1), 3)).insert((0x1000, 256), (6, true));
        assert!(kept.under(2, ((6, 1), 3)).is_empty());
        // And when a host copy changed since.
        kept.under(2, ((6, 1), 3)).insert((0x1000, 256), (7, true));
        assert!(kept.under(2, ((6, 1), 4)).is_empty());
    }

    /// A view met with nothing left to do is owed nothing in its list; one
    /// asked at every read is.
    #[test]
    fn a_meeting_is_the_lists_entry() {
        let ready = Meeting::Ready(Lasts::List).entry(9).unwrap();
        assert!(!ready.owed && ready.word == 9 && ready.lasts == Lasts::List && ready.own == Own::None);
        let owed = Meeting::Owed.entry(9).unwrap();
        assert!(owed.owed && owed.lasts == Lasts::Counts && owed.own == Own::None);
        assert!(Meeting::Asked.entry(9).is_none());
    }
}

/// `CAIPI_CPU_PACK`: a copy an indirect call uses with no count of its own is
/// held by the list alone from then on, whatever the memo lets go, until the
/// list is released; without the pack the call has a count.
#[cfg(test)]
#[test]
#[ignore = "requires D3D12; one small buffer and a list, no title"]
fn an_indirect_calls_copy_lives_until_the_list_is_released() {
    use std::sync::Arc;
    const AT: u64 = 0x7000_0000;
    let host = crate::host::host().unwrap();
    let list = host.new_list().unwrap();
    let buffer = host.uav_buffer(crate::hostmem::Pool::Copies, 1 << 16).unwrap();
    let copy = Arc::new(crate::shadow::Shadow::pieces(buffer, AT, 1 << 16));
    assert!(copy.only_held());
    let weak = Arc::downgrade(&copy);
    let mut memo = Memo { seq: crate::descriptor::stage::buffer_seq(), frame: crate::frame::current(), ..Memo::default() };
    memo.spans.push((AT, AT + (1 << 16), AT + (1 << 16), copy));
    let Some(counted) = memo.find_indirect(&list, AT + 64, 12, false) else { panic!("not found") };
    assert!(matches!(counted, IndirectCopy::Counted(_)) && weak.strong_count() == 2);
    drop(counted);
    let Some(held) = memo.find_indirect(&list, AT + 64, 12, true) else { panic!("not found") };
    assert!(matches!(held, IndirectCopy::Held(_)) && weak.strong_count() == 2);
    // The memo's count goes: the list's is left, and the call's use stands.
    memo.clear();
    assert_eq!(weak.strong_count(), 1);
    assert_eq!(held.offset(AT + 64), 64);
    list.close();
    list.release();
    assert_eq!(weak.strong_count(), 0);
}

#[cfg(test)]
mod same_state_tests {
    use super::*;

    const VIEWPORT: D3D12_VIEWPORT =
        D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: 2560.0, Height: 1440.0, MinDepth: 0.0, MaxDepth: 1.0 };
    const RECT_A: RECT = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };

    #[test]
    fn floats_are_compared_bit_for_bit() {
        assert!(f32_array_eq(&[0.0, 1.0, -0.0, 2.5], &[0.0, 1.0, -0.0, 2.5]));
        assert!(!f32_array_eq(&[0.0, 1.0], &[-0.0, 1.0]));
        assert!(f32_array_eq(&[f32::NAN], &[f32::NAN]));
        assert!(viewports_eq(&[VIEWPORT], &[VIEWPORT]));
        assert!(!viewports_eq(&[VIEWPORT], &[VIEWPORT, VIEWPORT]));
        assert!(!viewports_eq(&[VIEWPORT], &[D3D12_VIEWPORT { TopLeftX: -0.0, ..VIEWPORT }]));
        assert!(!viewports_eq(&[VIEWPORT], &[D3D12_VIEWPORT { MaxDepth: 0.5, ..VIEWPORT }]));
        assert!(!rects_eq(&[RECT_A], &[RECT { bottom: 720, ..RECT_A }]));
    }

    #[test]
    fn an_empty_set_is_always_passed_on() {
        let mut state = State::default();
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[]));
        assert!(state.cache_viewports(&[VIEWPORT]));
        assert!(!state.cache_viewports(&[VIEWPORT]));
        assert!(state.cache_scissors(&[RECT_A]));
        assert!(!state.cache_scissors(&[RECT_A]));
        // After an empty one, the next is passed on again.
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[VIEWPORT]));
        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[RECT_A]));
        // The default blend factor (none given) is always passed on.
        assert!(state.cache_blend_factor(None));
        assert!(state.cache_blend_factor(None));
    }

    #[test]
    fn a_pipeline_keeps_what_is_kept_and_a_reset_drops_it() {
        let mut state = State::default();
        let blend = [1.0, 0.5, 0.25, 1.0];
        assert!(state.cache_topology(4));
        assert!(state.cache_viewports(&[VIEWPORT]));
        assert!(state.cache_scissors(&[RECT_A]));
        assert!(state.cache_blend_factor(Some(&blend)));
        assert!(state.cache_stencil_ref(0x7f));
        assert!(state.cache_depth_bounds(0.1, 0.9));

        state.set_pipeline(0xdead_beef_usize as This);
        assert!(!state.cache_topology(4));
        assert!(!state.cache_viewports(&[VIEWPORT]));
        assert!(!state.cache_scissors(&[RECT_A]));
        assert!(!state.cache_blend_factor(Some(&blend)));
        assert!(!state.cache_stencil_ref(0x7f));
        assert!(!state.cache_depth_bounds(0.1, 0.9));
        assert!(state.cache_topology(5));
        assert!(state.cache_stencil_ref(0x80));
        assert!(state.cache_depth_bounds(0.1, 1.0));

        state.clear();
        assert!(state.cache_topology(5));
        assert!(state.cache_viewports(&[VIEWPORT]));
        assert!(state.cache_scissors(&[RECT_A]));
        assert!(state.cache_blend_factor(Some(&blend)));
        assert!(state.cache_stencil_ref(0x80));
        assert!(state.cache_depth_bounds(0.1, 1.0));
    }
}

#[cfg(test)]
mod slot_table_tests {
    use super::SlotTable;

    /// The empty at a list's end leaves a slot not set or built since the
    /// last one, and empties one that was.
    #[test]
    fn an_empty_skips_a_slot_not_used_since_the_last() {
        let mut s = SlotTable { used: true, ..Default::default() };
        s.built.made = true;
        s.built.words.push(3);
        s.reuse();
        assert!(!s.built.made && s.built.words.is_empty());
        // Untouched since: left as the empty left it.
        s.built.words.push(7);
        s.reuse();
        assert_eq!(s.built.words, [7], "an unused slot's list is not touched");
        // Used again: emptied at the next.
        s.used = true;
        s.reuse();
        assert!(s.built.words.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Valid draws keep the exact products the unchecked code computed:
    /// `rects * 3 * stride` (vertices) and `rects * 6 * stride` (scratch).
    #[test]
    fn rects_scratch_len_keeps_valid_products() {
        for &(rects, stride) in &[
            (0u64, 16u64),
            (1, 16),
            (1, u64::MAX / 6),
            (1_431_655_765, 16),
            (u64::from(u32::MAX) / 3, 2),
            (1_000_000, 1024),
        ] {
            let vertex = rects.checked_mul(3).unwrap().checked_mul(stride).unwrap();
            let scratch = rects.checked_mul(6).unwrap().checked_mul(stride).unwrap();
            assert_eq!(rects_scratch_len(rects, 3, stride), Some(vertex));
            assert_eq!(rects_scratch_len(rects, 6, stride), Some(scratch));
        }
    }

    /// The evidence's inputs: `rects = u32::MAX / 3`, `stride = u32::MAX`.
    /// Pre-fix, `rects * 6 * stride` wrapped to a wrong small u64; the
    /// helper must refuse instead.
    #[test]
    fn rects_scratch_len_refuses_overflow() {
        let rects = u64::from(u32::MAX) / 3;
        let stride = u64::from(u32::MAX);
        assert_eq!(
            rects.checked_mul(6).and_then(|v| v.checked_mul(stride)),
            None,
            "the pre-fix unchecked product must overflow"
        );
        // The pre-fix unchecked `rects * 6 * stride` wraps to this wrong
        // small value: a tiny scratch buffer for a huge draw.
        assert_eq!(rects.wrapping_mul(6).wrapping_mul(stride), 18446744056529682434);
        assert_eq!(rects_scratch_len(rects, 6, stride), None);
        // The vertex product `rects * 3 * stride` does not overflow here
        // (it wraps only past u64::MAX at the scratch factor 6); the
        // helper keeps it exact.
        assert_eq!(
            rects_scratch_len(rects, 3, stride),
            Some(rects.wrapping_mul(3).wrapping_mul(stride))
        );
    }

    /// A scratch product that fits u64 but not u32 (the reviewer's case:
    /// `rects = 699_050`, `stride = 2_048`) must be refused by the u32 cap
    /// before `list.scratch`: `SizeInBytes` is u32, so an unchecked
    /// `scratch_len as u32` would truncate the view.
    #[test]
    fn rects_scratch_len_refuses_u32_narrowing() {
        let rects = 699_050u64;
        let stride = 2_048u64;
        let vertex = rects_scratch_len(rects, 3, stride).unwrap();
        let scratch = rects_scratch_len(rects, 6, stride).unwrap();
        // The vertex span fits u32 (the source limit), so only the scratch
        // cap catches this shape.
        assert!(vertex <= u64::from(u32::MAX));
        assert_eq!(vertex, 4_294_963_200);
        // The scratch product fits u64 but not u32: the pre-cap code would
        // truncate `scratch as u32` in `SizeInBytes`.
        assert!(scratch > u64::from(u32::MAX));
        assert_eq!(scratch, 8_589_926_400);
        assert_ne!(u64::from(scratch as u32), scratch, "the truncation is lossy");
        // The guard's condition refuses this draw.
        assert!(scratch > u64::from(u32::MAX));
    }

    /// The range guard's `first + count` is added in u32: a near-max `first`
    /// plus a small `count` wraps to a small range, so the guard passes and
    /// the GPU is handed a tiny vertex span for a draw whose vertices are at
    /// the end of the buffer. The helper must add in u64 and refuse.
    #[test]
    fn rectangles_vertices_fit_refuses_wrapping_range() {
        // Pre-fix, `first + count` wraps to 0x10, `0x10 * 4 = 64 <= 4096`,
        // so the u32 sum passed the guard.
        let (first, count, stride, size) = (0xFFFF_FFF0u32, 0x20u32, 4u64, 4096u64);
        assert_eq!(
            u64::from(first.wrapping_add(count)) * stride,
            64,
            "the pre-fix wrapped product must fit the buffer"
        );
        assert!(
            !vertices_fit(first, count, stride, size),
            "a range that wraps in u32 must be refused, not drawn"
        );
        // A well-formed draw keeps passing: no behavior change in range.
        assert!(vertices_fit(100, 300, 16, 6400));
    }

    #[test]
    fn forgetting_a_heap_drops_only_that_heaps_picks() {
        let (gone, kept) = (usize::MAX - 1, usize::MAX - 2);
        {
            let mut guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
            let picks = guard.get_or_insert_with(Default::default);
            picks.insert(gone, Picks::default());
            picks.insert(kept, Picks::default());
        }

        forget_heap_at(gone);

        let guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = guard.as_ref().expect("the cache is made");
        assert!(!picks.contains_key(&gone), "the destroyed heap's picks must go");
        assert!(picks.contains_key(&kept), "another heap's picks must stay");
        drop(guard);
        forget_heap_at(kept);
    }

    #[test]
    fn a_slot_is_the_same_only_with_the_same_watch_and_entry() {
        let mut picks = Picks::default();
        let picked = |watch, entry| super::Picked { copy: None, watch, entry };
        assert!(picks.same(7, None));
        assert!(!picks.same(7, Some(&picked((1, 2), None))));
        picks.put(7, picked((1, 2), Some(3)));
        assert!(picks.same(7, Some(&picked((1, 2), Some(3)))));
        assert!(!picks.same(7, Some(&picked((1, 2), None))));
        assert!(!picks.same(7, Some(&picked((1, 3), Some(3)))));
        assert!(!picks.same(7, None));
    }

    #[test]
    fn held_keys_are_found_in_their_parts() {
        let copies: Vec<usize> = (0..5000).map(|i| 0x7f00_0000 + i * 0x240).collect();
        let keys = super::HeldKeys(std::array::from_fn(|k| {
            copies.iter().copied().filter(|&c| super::held_chunk(c) == k).collect::<Vec<_>>().into()
        }));
        assert!(copies.iter().all(|&c| keys.contains(c)));
        assert!(copies.iter().all(|&c| !keys.contains(c + 0x10)));
        assert_eq!(keys.iter().count(), copies.len());
        // No part holds much more than its share.
        assert!(keys.0.iter().all(|part| part.len() < 4 * copies.len() / super::HELD_CHUNKS));
    }

    #[test]
    fn bucketed_changes_match_a_full_scan_without_duplicate_slots() {
        let b = 1u64 << super::WATCH_BUCKET_SHIFT;
        let points = [0, 1, b - 3, b - 1, b, b + 2, b + 4, 2 * b + 1, 4 * b, 4 * b + 1, u64::MAX - 1, u64::MAX];
        let mut picks = Picks::default();
        let mut watches = Vec::new();
        for (i, &from) in points.iter().enumerate() {
            for &to in &points[i + 1..] {
                watches.push((from, to));
            }
        }
        watches.push((b - 1, b + 2));
        for (slot, &watch) in watches.iter().enumerate() {
            picks.put(slot as u32, super::Picked { copy: None, watch, entry: None });
        }

        // Each subset of the intervals between the endpoints is one pass.
        for mask in 0..1usize << (points.len() - 1) {
            let changes = super::joined(
                points
                    .windows(2)
                    .enumerate()
                    .filter(|(i, _)| mask & (1 << i) != 0)
                    .map(|(_, w)| (w[0], w[1]))
                    .collect(),
            );
            let mut slots = vec![u32::MAX];
            picks.slots_meeting(&changes, &mut slots);
            let mut expected = vec![u32::MAX];
            for (slot, &(a, b)) in watches.iter().enumerate() {
                if changes.iter().any(|&(from, to)| a < to && b > from) {
                    expected.push(slot as u32);
                }
            }
            slots[1..].sort_unstable();
            assert_eq!(slots, expected, "changes {changes:?}");
        }

        for slot in 0..watches.len() {
            picks.take(slot as u32);
        }
        assert!(picks.by_watch.is_empty());
        assert!(picks.by_bucket.is_empty());
        assert!(picks.large_watches.is_empty());
    }
}

thread_local! {
    static DEFER_HEAP_PASS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Set while a subrender lighting worker records (`apps/caipi` `subrender`'s
/// lighting split), so its lists leave the once-a-frame heap buffer pass to
/// another list when the previous frame's has run.
pub fn set_defer_heap_pass(defer: bool) {
    DEFER_HEAP_PASS.with(|d| d.set(defer));
}

/// `CAIPI_CASCADE_PROBE`: whether the cascade struct is logged (diagnostic).
fn cascade_probe_on() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| caipi_core::switch::on("CAIPI_CASCADE_PROBE"));
    *ON
}

#[cfg(test)]
#[test]
fn cascade_hold_moves_the_light_space_by_the_matrix_columns() {
    // A sun turned 90 degrees about z: M = [[0, -1, 0], [1, 0, 0], [0, 0, 1]].
    // The struct holds M's columns at words 0, 4 and 8 (the console's shaders
    // take component k as Σ_j w[4j + k] · d_j), so a camera step along x
    // moves the light space along +y, not -y as rows would have it.
    let col = |c: [f32; 3]| c.map(f32::to_bits);
    let mut w = [0u32; 64];
    w[0..3].copy_from_slice(&col([0.0, 1.0, 0.0]));
    w[4..7].copy_from_slice(&col([-1.0, 0.0, 0.0]));
    w[8..11].copy_from_slice(&col([0.0, 0.0, 1.0]));
    assert_eq!(light_space_delta(&w, [1.0, 0.0, 0.0]), [0.0, 1.0, 0.0]);
    assert_eq!(light_space_delta(&w, [0.0, 2.0, 0.0]), [-2.0, 0.0, 0.0]);
    assert_eq!(light_space_delta(&w, [0.0, 0.0, 3.0]), [0.0, 0.0, 3.0]);
}
