//! The layouts of our textures in the list being recorded, and the barriers between its commands (`docs/PC_RENDER.md`, "Barriers").
//!
//! The rule that keeps lists independent of each other: every texture is at **home** (`COMMON`) when a list begins and when it ends. Home
//! is good for reading and copying on any queue, so only three things leave it: what shaders write, targets, and depth.
//!
//! * What shaders write is what the engine says: its barriers, and its note of the first state it wants a texture in in a segment
//!   ([`Tracker::state`]). That is remembered over the ends of our lists ([`Tracker::enter`]).
//! * A target is one as long as it is bound ([`Tracker::bind`]): the next draw into something else, a dispatch or a copy takes it back to
//!   what the engine said of it. So the engine's own barriers for its targets are not needed, and neither is its book-keeping of them.
//!
//! What a barrier waits for is everything in front of it: the engine's own lists do that too where it counts (its caches are flushed whole),
//! and it is right for every case. It costs this card 1 us, and no less with fewer stages. What does count is that a texture's barrier says
//! exactly what is done in the layout it is written in ([`Layout::uses`]): "anything by anybody" on both sides took 2.6 us instead of a half
//! (measured in `barriers_cost.rs`), and there are some hundred in a frame.
use std::sync::{Arc, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use super::asked;
use super::decode::Part;
use super::fast::Map;
use super::relay::List;
use super::textures::Tex;

/// A layout a texture of ours can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(crate) enum Layout {
    Home,
    /// Shaders write it.
    Written,
    Target,
    Depth,
    /// Depth that is tested against and may be read by shaders at the same time.
    DepthRead,
}

impl Layout {
    fn api(self) -> D3D12_BARRIER_LAYOUT {
        match self {
            Layout::Home => D3D12_BARRIER_LAYOUT_COMMON,
            Layout::Written => D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
            Layout::Target => D3D12_BARRIER_LAYOUT_RENDER_TARGET,
            Layout::Depth => D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE,
            Layout::DepthRead => D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ,
        }
    }

    /// Who does something with a texture in this layout, and what.
    fn uses(self, _narrow: bool, compute: bool) -> (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS) {
        let shading = if compute { D3D12_BARRIER_SYNC_COMPUTE_SHADING } else { D3D12_BARRIER_SYNC_ALL_SHADING };
        match self {
            // (Read by anybody, copied from/into, or handed across queues.)
            Layout::Home => (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON),
            Layout::Written => (
                D3D12_BARRIER_SYNC(shading.0 | D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW.0),
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            ),
            Layout::Target => (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET),
            Layout::Depth => (D3D12_BARRIER_SYNC_DEPTH_STENCIL, D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE),
            Layout::DepthRead => (
                D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_DEPTH_STENCIL.0 | shading.0),
                D3D12_BARRIER_ACCESS(D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ.0 | D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0),
            ),
        }
    }
}

/// A part of a texture: levels, slices and planes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    pub(crate) mips: [u32; 2],
    pub(crate) slices: [u32; 2],
    pub(crate) planes: [u32; 2],
}

/// `[mips, slices, planes]` of a texture.
fn shape(tex: &Tex) -> [u32; 3] {
    [tex.title.mips.max(1), tex.title.slices(), tex.planes.max(1)]
}

impl Range {
    pub(crate) fn whole(tex: &Tex) -> Range {
        let [m, s, p] = shape(tex);
        Range { mips: [0, m], slices: [0, s], planes: [0, p] }
    }

    /// The engine's short form of a part (`+0x4dbe170`): first level, plane and slice; their numbers; the texture's levels, or everything.
    pub(crate) fn of_engine(words: [u16; 3], tex: &Tex) -> Range {
        if words[2] >= 0xf000 {
            return Range::whole(tex);
        }
        let [first, count, _] = words.map(u32::from);
        Range { mips: [first & 0xf, count & 0xf], slices: [first >> 5, count >> 5], planes: [first >> 4 & 1, 1 + (count >> 4 & 1)] }.within(tex)
    }

    /// A barrier's `D3D12_BARRIER_SUBRESOURCE_RANGE`.
    pub(crate) fn of_barrier(sub: [u32; 6], tex: &Tex) -> Range {
        let [mips, slices, _] = shape(tex);
        if sub[1] != 0 {
            return Range { mips: [sub[0], sub[1]], slices: [sub[2], sub[3]], planes: [sub[4], sub[5]] }.within(tex);
        }
        if sub[0] == u32::MAX {
            return Range::whole(tex);
        }
        Range::one(sub[0], mips, slices).within(tex)
    }

    /// The subresource of number `n`.
    pub(crate) fn one(n: u32, mips: u32, slices: u32) -> Range {
        Range { mips: [n % mips, 1], slices: [n / mips % slices, 1], planes: [n / (mips * slices), 1] }
    }

    /// What a target view names, of plane `plane`.
    pub(crate) fn of_part(part: &Part, plane: u32) -> Range {
        Range { mips: [part.first_mip, part.mips], slices: [part.first_slice, part.slices], planes: [plane, 1] }
    }

    fn within(self, tex: &Tex) -> Range {
        let cut = |[first, count]: [u32; 2], of: u32| {
            let first = first.min(of);
            [first, count.min(of - first)]
        };
        let [m, s, p] = shape(tex);
        Range { mips: cut(self.mips, m), slices: cut(self.slices, s), planes: cut(self.planes, p) }
    }

    /// The numbers of its subresources in a texture of `mips` levels and `slices` slices.
    fn each(self, mips: u32, slices: u32) -> impl Iterator<Item = usize> {
        let run = |[first, count]: [u32; 2]| first..first + count;
        run(self.planes).flat_map(move |p| run(self.slices).flat_map(move |s| run(self.mips).map(move |m| (m + mips * (s + slices * p)) as usize)))
    }

    fn api(self) -> D3D12_BARRIER_SUBRESOURCE_RANGE {
        D3D12_BARRIER_SUBRESOURCE_RANGE {
            IndexOrFirstMipLevel: self.mips[0],
            NumMipLevels: self.mips[1],
            FirstArraySlice: self.slices[0],
            NumArraySlices: self.slices[1],
            FirstPlane: self.planes[0],
            NumPlanes: self.planes[1],
        }
    }
}

struct State {
    tex: Arc<Tex>,
    /// Of each subresource: the layout it has, and the one the engine said.
    now: Box<[Layout]>,
    want: Box<[Layout]>,
    /// The list being recorded may write it.
    wrote: bool,
    /// For a depth texture with twins: the twin already holds the same texels as the depth texture in this list.
    twin_alike: bool,
}

/// A bound target: the texture, its part and the layout it must have.
#[derive(Clone)]
pub(crate) struct Bound {
    pub(crate) tex: Arc<Tex>,
    pub(crate) range: Range,
    pub(crate) layout: Layout,
}

impl Bound {
    /// For people.
    pub(crate) fn says(&self) -> String {
        format!("tex{}:{:?}", self.tex.id, self.layout)
    }
}

/// One texture barrier to come. Of a depth texture whose twins shaders write ([`Tex::twins`]), [`Layout::Written`] is the twins': the texture
/// itself is at home meanwhile, and the texels go to the other side when that one is next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Change {
    resource: usize,
    /// What shaders write in place of each of its planes (0: the texture has none such).
    twins: [usize; 2],
    /// The levels and slices there are.
    of: [u32; 2],
    from: Layout,
    to: Layout,
    /// `None`: all of it.
    range: Option<Range>,
    /// Depth->twin copy can be skipped because the twin already holds the same texels.
    skip_copy_in: bool,
}

/// The texture barriers to come. Those of one batch go into one call, in no order; what changes a part a second time waits for the next.
#[derive(Default)]
struct Pending {
    changes: Vec<Change>,
    /// Where the last batch begins, and those before it.
    batch: usize,
    before: Vec<usize>,
}

impl Pending {
    /// `true`: two changes of a part took each other back, but what was written between must still be seen.
    fn push(&mut self, c: Change) -> bool {
        if let Some(i) = self.changes[self.batch..].iter().position(|o| o.resource == c.resource && o.meets(&c)) {
            let i = self.batch + i;
            if self.changes[i].range == c.range {
                debug_assert_eq!(self.changes[i].to, c.from);
                self.changes[i].to = c.to;
                if self.changes[i].from == c.to {
                    self.changes.swap_remove(i);
                    return true;
                }
                return false;
            }
            self.before.push(self.batch);
            self.batch = self.changes.len();
        }
        self.changes.push(c);
        false
    }
}

/// `CAIPI_PC_TWIN_ALIKE=0` disables skipping redundant depth->twin copies within a list.
fn twin_alike_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("CAIPI_PC_TWIN_ALIKE").is_ok_and(|v| v.trim() == "0"))
}

/// One texture barrier.
fn barrier(resource: usize, from: Layout, to: Layout, range: Option<Range>, narrow: bool, compute: bool) -> D3D12_TEXTURE_BARRIER {
    let ((before, wrote), (after, does)) = (from.uses(narrow, compute), to.uses(narrow, compute));
    D3D12_TEXTURE_BARRIER {
        SyncBefore: before,
        SyncAfter: after,
        AccessBefore: wrote,
        AccessAfter: does,
        LayoutBefore: from.api(),
        LayoutAfter: to.api(),
        // SAFETY: the texture's own pointer, which its state keeps alive; it is only lent (nothing counts it).
        pResource: unsafe { std::mem::transmute::<usize, std::mem::ManuallyDrop<Option<ID3D12Resource>>>(resource) },
        Subresources: range.map_or(D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() }, Range::api),
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }
}

/// What was recorded since the last barrier for all of memory. A barrier that says "whatever was done before" has the card run empty and write its
/// caches back (some 5 microseconds a time, thousands of times a second); one that names what was done costs nothing where there is nothing to wait for.
pub(crate) mod done {
    pub(crate) const DRAWS: u8 = 1;
    pub(crate) const DISPATCHES: u8 = 2;
    pub(crate) const COPIES: u8 = 4;
    /// Something else, or nobody says what.
    pub(crate) const ANYTHING: u8 = 8;
}

/// One call's barriers: everything written by these ([`done`]) is seen, and these layouts change.
fn put(list: List, memory: u8, textures: &[D3D12_TEXTURE_BARRIER], narrow: bool, compute: bool) -> bool {
    if memory == 0 && textures.is_empty() {
        return false;
    }
    // SAFETY: the textures are in the tracker's states, and stay until the card is through.
    unsafe { list.with(textures, move |l, textures| put_in(l, memory, textures, narrow, compute)) };
    true
}

/// Pass 33A (`CAIPI_SCOPED_GLOBAL`, default on; `0`/`off`/`false`/`no` opts out): replace
/// `(SYNC_ALL, ACCESS_COMMON)` SyncAfter/AccessAfter on scoped shader/copy barriers with
/// shading + copy + clear UAV + RTAS + indirect (+ index/vertex on direct queues) to avoid full ROP drains.
pub(super) fn scoped_global() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("CAIPI_SCOPED_GLOBAL").ok().as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref(),
            Some("0" | "off" | "false" | "no")
        )
    })
}

/// One of the two is there.
fn put_in(list: &ID3D12GraphicsCommandList7, memory: u8, textures: &[D3D12_TEXTURE_BARRIER], _narrow: bool, compute: bool) {
    let scoped = scoped_global();
    let (sync_after_work, access_after_work) = if scoped {
        let shading = if compute { D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 } else { D3D12_BARRIER_SYNC_ALL_SHADING.0 };
        let sync_ia = if compute { 0 } else { D3D12_BARRIER_SYNC_INDEX_INPUT.0 };
        let access_ia = if compute { 0 } else { D3D12_BARRIER_ACCESS_INDEX_BUFFER.0 | D3D12_BARRIER_ACCESS_VERTEX_BUFFER.0 };
        (
            D3D12_BARRIER_SYNC(
                shading
                    | sync_ia
                    | D3D12_BARRIER_SYNC_COPY.0
                    | D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW.0
                    | D3D12_BARRIER_SYNC_EXECUTE_INDIRECT.0
                    | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE.0
                    | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE.0,
            ),
            D3D12_BARRIER_ACCESS(
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0
                    | D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0
                    | D3D12_BARRIER_ACCESS_COPY_SOURCE.0
                    | D3D12_BARRIER_ACCESS_COPY_DEST.0
                    | D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT.0
                    | D3D12_BARRIER_ACCESS_CONSTANT_BUFFER.0
                    | access_ia
                    | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ.0
                    | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE.0,
            ),
        )
    } else {
        (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON)
    };
    let after_all = |before, wrote| D3D12_GLOBAL_BARRIER {
        SyncBefore: before,
        SyncAfter: D3D12_BARRIER_SYNC_ALL,
        AccessBefore: wrote,
        AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
    };
    let after_work = |before, wrote| D3D12_GLOBAL_BARRIER {
        SyncBefore: before,
        SyncAfter: sync_after_work,
        AccessBefore: wrote,
        AccessAfter: access_after_work,
    };
    let (all, n) = if memory & done::ANYTHING != 0 {
        ([after_all(D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON); 2], 1)
    } else {
        // (What only read is waited for too: that is the first half. The second says whose caches matter. Targets and depth change their layouts.)
        let draws = if !compute && memory & done::DRAWS != 0 { D3D12_BARRIER_SYNC_DRAW.0 } else { 0 };
        let dispatches = if memory & done::DISPATCHES != 0 { D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 } else { 0 };
        let shaders = after_work(D3D12_BARRIER_SYNC(draws | dispatches), D3D12_BARRIER_ACCESS_UNORDERED_ACCESS);
        let copies = after_work(D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_DEST);
        match (draws | dispatches != 0, memory & done::COPIES != 0) {
            (true, both) => ([shaders, copies], 1 + u32::from(both)),
            (false, true) => ([copies; 2], 1),
            (false, false) => ([after_all(D3D12_BARRIER_SYNC_NONE, D3D12_BARRIER_ACCESS_NO_ACCESS); 2], 0),
        }
    };
    let has_global = memory != 0 && n != 0;
    if !has_global && textures.is_empty() {
        return;
    }
    let groups = [
        D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: n, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: all.as_ptr() } },
        D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: textures.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr() },
        },
    ];
    // SAFETY: the arrays live for the call.
    unsafe { list.Barrier(&groups[usize::from(!has_global)..1 + usize::from(!textures.is_empty())]) };
}

/// Copies the parts of a texture whose twins take over, or give back.
fn hand_over(list: List, c: &Change) {
    let [mips, slices] = c.of;
    for i in c.parts().each(mips, slices) {
        let (plane, of_plane) = (i as u32 / (mips * slices), i as u32 % (mips * slices));
        let place = |resource: usize, part: u32| D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as in [`barrier`].
            pResource: unsafe { std::mem::transmute::<usize, std::mem::ManuallyDrop<Option<ID3D12Resource>>>(resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part },
        };
        // (A twin has the one plane it stands for.)
        let (own, twin) = (place(c.resource, i as u32), place(c.twins[plane as usize], of_plane));
        let (to, from) = if c.to == Layout::Written { (twin, own) } else { (own, twin) };
        // SAFETY: a plane and a texture of the same shape and family, both at home.
        unsafe { list.CopyTextureRegion(&to, [0; 3], &from, None) };
    }
}

impl Change {
    /// It hands the texels to the twins or back (with a real copy).
    fn hands_over(&self) -> bool {
        self.twins[0] != 0 && (self.from == Layout::Written) != (self.to == Layout::Written) && !self.skip_copy_in
    }

    /// It moves a twin without copying (depth->twin skipped because both hold the same texels).
    fn twin_only(&self) -> bool {
        self.twins[0] != 0 && self.from != Layout::Written && self.to == Layout::Written && self.skip_copy_in
    }

    /// The part it is of, of a texture with twins.
    fn parts(&self) -> Range {
        let planes = 1 + u32::from(self.twins[1] != 0);
        self.range.unwrap_or(Range { mips: [0, self.of[0]], slices: [0, self.of[1]], planes: [0, planes] })
    }

    /// The barriers of the twins for its part.
    fn of_twins(&self, from: Layout, to: Layout, narrow: bool, compute: bool) -> impl Iterator<Item = D3D12_TEXTURE_BARRIER> {
        let (twins, of, parts) = (self.twins, self.range, self.parts());
        (parts.planes[0]..parts.planes[0] + parts.planes[1])
            .map(move |plane| barrier(twins[plane as usize], from, to, of.map(|r| Range { planes: [0, 1], ..r }), narrow, compute))
    }

    /// Whether the two have a subresource in common (of the same texture).
    fn meets(&self, other: &Change) -> bool {
        let (Some(a), Some(b)) = (self.range, other.range) else { return true };
        let runs = [(a.mips, b.mips), (a.slices, b.slices), (a.planes, b.planes)];
        runs.iter().all(|(x, y)| x[0] < y[0] + y[1] && y[0] < x[0] + x[1])
    }
}

/// Since the start (one recorder's).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Counts {
    pub(crate) emitted: u64,
    pub(crate) textures: u64,
    pub(crate) entered: u64,
    /// Parts of depth textures copied to what shaders write, or back.
    pub(crate) handed: u64,
}

/// See the module. One for each context.
#[derive(Default)]
pub(crate) struct Tracker {
    states: Map<u32, State>,
    bound: Vec<Bound>,
    /// The bound targets are in their layouts.
    settled: bool,
    pending: Pending,
    /// What was written before must be seen by what comes.
    memory: bool,
    /// Who said so ([`asked`]), and how often something could have been put into the list since the last barrier went in.
    why: u8,
    since: u32,
    /// What was recorded since the last barrier for all of memory ([`done`]), and whether only that is waited for (`CAIPI_PC_WAITS`).
    done: u8,
    pub(crate) narrow: bool,
    pub(crate) compute: bool,
    pub(crate) counts: Counts,
    /// Reused scratch vectors for [`Self::emit_all`] and [`Self::bind`] to avoid per-barrier/per-bind heap allocations.
    before_buf: Vec<D3D12_TEXTURE_BARRIER>,
    after_buf: Vec<D3D12_TEXTURE_BARRIER>,
    prev_bound: Vec<Bound>,
}

impl Tracker {
    /// Changes the layout of a part: one barrier where all of it was in one layout, else one for each subresource.
    /// Returns whether every subresource in `range` transitioned out of [`Layout::Written`] to [`Layout::Home`].
    fn turn(pending: &mut Pending, memory: &mut bool, state: &mut State, range: Range, to: impl Fn(usize) -> Layout) -> bool {
        Self::turn_inner(pending, memory, &state.tex, &mut state.now, &mut state.wrote, &mut state.twin_alike, range, to)
    }

    /// Transitions `range` back to `state.want` without cloning `state.want`.
    fn turn_want(pending: &mut Pending, memory: &mut bool, state: &mut State, range: Range) -> bool {
        let want = &*state.want;
        Self::turn_inner(pending, memory, &state.tex, &mut state.now, &mut state.wrote, &mut state.twin_alike, range, |i| want[i])
    }

    #[allow(clippy::too_many_arguments)]
    fn turn_inner(
        pending: &mut Pending,
        memory: &mut bool,
        tex: &Tex,
        now: &mut [Layout],
        wrote: &mut bool,
        twin_alike: &mut bool,
        range: Range,
        to: impl Fn(usize) -> Layout,
    ) -> bool {
        let [mips, slices, planes] = shape(tex);
        // Fast path for single-subresource ranges (common RT/depth case): avoids 3 iterator passes and COM raw pointer reads on no-ops.
        if range.mips[1] == 1 && range.slices[1] == 1 && range.planes[1] == 1 {
            let i = (range.mips[0] + mips * (range.slices[0] + slices * range.planes[0])) as usize;
            let target = to(i);
            *wrote |= target != Layout::Home;
            let from = now[i];
            if from != target {
                let resource = windows::core::Interface::as_raw(&tex.resource) as usize;
                let twins = tex.twins.each_ref().map(|t| t.as_ref().map_or(0, |t| windows::core::Interface::as_raw(t) as usize));
                let has_twins = twins[0] != 0;
                let whole = mips == 1 && slices == 1 && planes == 1 && range.mips[0] == 0 && range.slices[0] == 0 && range.planes[0] == 0;
                let skip_copy_in = has_twins && whole && from != Layout::Written && target == Layout::Written && *twin_alike && twin_alike_on();
                if has_twins {
                    if from == Layout::Written && target == Layout::Home && whole {
                        *twin_alike = true;
                    } else if matches!(target, Layout::Depth | Layout::Written) {
                        *twin_alike = false;
                    }
                }
                *memory |= pending.push(Change { resource, twins, of: [mips, slices], from, to: target, range: (!whole).then_some(range), skip_copy_in });
                now[i] = target;
                return from == Layout::Written && target == Layout::Home;
            }
            return false;
        }
        let mut each = range.each(mips, slices);
        let Some(first) = each.next() else { return false };
        let (from, target) = (now[first], to(first));
        let mut any_wrote = target != Layout::Home;
        let mut alike = true;
        for i in each {
            let t = to(i);
            any_wrote |= t != Layout::Home;
            if now[i] != from || t != target {
                alike = false;
            }
        }
        *wrote |= any_wrote;
        let whole = range == Range::whole(tex);
        if alike {
            if from != target {
                let resource = windows::core::Interface::as_raw(&tex.resource) as usize;
                let twins = tex.twins.each_ref().map(|t| t.as_ref().map_or(0, |t| windows::core::Interface::as_raw(t) as usize));
                let has_twins = twins[0] != 0;
                let skip_copy_in = has_twins && whole && from != Layout::Written && target == Layout::Written && *twin_alike && twin_alike_on();
                if has_twins {
                    if from == Layout::Written && target == Layout::Home && whole {
                        *twin_alike = true;
                    } else if matches!(target, Layout::Depth | Layout::Written) {
                        *twin_alike = false;
                    }
                }
                *memory |= pending.push(Change { resource, twins, of: [mips, slices], from, to: target, range: (!whole).then_some(range), skip_copy_in });
                range.each(mips, slices).for_each(|i| now[i] = target);
                return from == Layout::Written && target == Layout::Home;
            }
            return false;
        }
        let resource = windows::core::Interface::as_raw(&tex.resource) as usize;
        let twins = tex.twins.each_ref().map(|t| t.as_ref().map_or(0, |t| windows::core::Interface::as_raw(t) as usize));
        let has_twins = twins[0] != 0;
        let of = [mips, slices];
        let mut all_from_written = true;
        if has_twins {
            *twin_alike = false;
        }
        for i in range.each(mips, slices) {
            let (from, to) = (now[i], to(i));
            if from != Layout::Written || to != Layout::Home {
                all_from_written = false;
            }
            if from != to {
                *memory |= pending.push(Change { resource, twins, of, from, to, range: Some(Range::one(i as u32, mips, slices)), skip_copy_in: false });
                now[i] = to;
            }
        }
        all_from_written
    }

    fn entry(&mut self, tex: &Arc<Tex>) -> &mut State {
        self.states.entry(tex.id).or_insert_with(|| {
            let n = shape(tex).iter().product::<u32>() as usize;
            State { tex: tex.clone(), now: vec![Layout::Home; n].into(), want: vec![Layout::Home; n].into(), wrote: false, twin_alike: false }
        })
    }

    /// The engine says how a part of a texture is used from here on: shaders write it, or not. `now`: the change is due (a list of ours is
    /// being recorded, and it is no target the part becomes, which binding it sees to).
    /// Returns whether every subresource in `range` transitioned out of [`Layout::Written`] to [`Layout::Home`].
    pub(crate) fn state(&mut self, tex: &Arc<Tex>, range: Range, written: bool, now: bool) -> bool {
        let to = if written && tex.written() { Layout::Written } else { Layout::Home };
        if to == Layout::Home && !self.states.contains_key(&tex.id) {
            return false;
        }
        let [mips, slices, _] = shape(tex);
        let state = self.entry(tex);
        range.each(mips, slices).for_each(|i| state.want[i] = to);
        let mut transitioned = false;
        if now {
            transitioned = Self::turn(&mut self.pending, &mut self.memory, self.states.get_mut(&tex.id).expect("just there"), range, |_| to);
        }
        if self.bound.iter().any(|b| b.tex.id == tex.id) {
            self.settled = false;
        }
        transitioned
    }

    /// What was written before is seen by what comes.
    pub(crate) fn memory(&mut self) {
        self.memory_for(asked::OWN);
    }

    pub(crate) fn memory_for(&mut self, why: u8) {
        self.memory = true;
        self.why |= why;
    }

    /// Pass 28D: true when `self.bound` is already in its target layouts and untouched since the last `bind()`.
    #[inline]
    pub(crate) fn is_settled(&self) -> bool {
        self.settled
    }

    /// The next draw's targets. (Told again for every draw: nothing to do as long as they are the same and nothing moved them.)
    pub(crate) fn bind(&mut self, targets: &[Bound]) {
        let same = self.bound.len() == targets.len()
            && self.bound.iter().zip(targets).all(|(a, b)| a.tex.id == b.tex.id && a.range == b.range && a.layout == b.layout);
        if same && self.settled {
            return;
        }
        if !same {
            // What is no target any more goes back; what stays one keeps its layout.
            let mut before = std::mem::take(&mut self.prev_bound);
            before.clear();
            std::mem::swap(&mut self.bound, &mut before);
            for b in before.iter().filter(|b| !targets.iter().any(|t| t.tex.id == b.tex.id && t.range == b.range)) {
                self.back(b);
            }
            before.clear();
            self.prev_bound = before;
            self.bound.extend_from_slice(targets);
        }
        for b in targets {
            self.entry(&b.tex);
            let state = self.states.get_mut(&b.tex.id).expect("just there");
            Self::turn(&mut self.pending, &mut self.memory, state, b.range, |_| b.layout);
        }
        self.settled = true;
    }

    /// Nothing is drawn into for now: targets go back to what the engine said of them.
    #[cfg(test)]
    pub(crate) fn unbind(&mut self) {
        for b in std::mem::take(&mut self.bound) {
            self.back(&b);
        }
        self.settled = false;
    }

    fn back(&mut self, b: &Bound) {
        if let Some(state) = self.states.get_mut(&b.tex.id) {
            Self::turn_want(&mut self.pending, &mut self.memory, state, b.range);
        }
    }

    /// A command of ours (a copy) takes the part at home; [`Self::after_visit`] says that it is over.
    pub(crate) fn visit(&mut self, tex: &Arc<Tex>, range: Range) {
        if let Some(state) = self.states.get_mut(&tex.id) {
            Self::turn(&mut self.pending, &mut self.memory, state, range, |_| Layout::Home);
        }
    }

    /// What was at home for a command goes back to what the engine said.
    pub(crate) fn after_visit(&mut self, tex: &Arc<Tex>, range: Range) {
        if let Some(state) = self.states.get_mut(&tex.id) {
            Self::turn_want(&mut self.pending, &mut self.memory, state, range);
        }
        if self.bound.iter().any(|b| b.tex.id == tex.id) {
            self.settled = false;
        }
    }

    /// The list being recorded copies something into the texture.
    pub(crate) fn wrote(&mut self, tex: &Arc<Tex>) {
        if let Some(state) = self.states.get_mut(&tex.id) {
            state.twin_alike = false;
        }
        if tex.in_place.is_some() {
            self.entry(tex).wrote = true;
        }
    }

    /// The textures the list may have written so far (since this was last asked) that the title's processor reads in place ([`Tex::in_place`]).
    pub(crate) fn written(&mut self) -> Vec<Arc<Tex>> {
        let read = |s: &mut State| (std::mem::take(&mut s.wrote) && s.tex.in_place.is_some()).then(|| s.tex.clone());
        self.states.values_mut().filter_map(read).collect()
    }

    /// A list begins: what the engine said of textures in this segment holds for it too.
    pub(crate) fn enter(&mut self) {
        self.memory_for(asked::ENTER);
        self.since = 0;
        // (Every list ends with a barrier for what was done in it: [`Self::leave`]. Behind that one there are at most copies: rows for the title's
        // processor.)
        self.done = done::COPIES;
        self.settled = false;
        debug_assert!(self.pending.changes.is_empty());
        for state in self.states.values_mut() {
            state.twin_alike = false;
            if state.want.iter().any(|w| *w != Layout::Home) {
                self.counts.entered += 1;
                let whole = Range::whole(&state.tex);
                Self::turn_want(&mut self.pending, &mut self.memory, state, whole);
            }
        }
    }

    /// A list ends: everything goes home. Its [`Self::written`].
    pub(crate) fn leave(&mut self) -> Vec<Arc<Tex>> {
        let written = self.written();
        self.bound.clear();
        self.settled = false;
        self.memory_for(asked::LEAVE);
        for state in self.states.values_mut() {
            let whole = Range::whole(&state.tex);
            Self::turn(&mut self.pending, &mut self.memory, state, whole, |_| Layout::Home);
        }
        written
    }

    /// Nothing recorded in the list is worth running: it is as if it had not begun (nothing was sent, everything is at home).
    pub(crate) fn forget(&mut self) {
        self.pending = Pending::default();
        self.memory = false;
        self.why = 0;
    }

    /// The textures that left home in this segment.
    pub(crate) fn seen(&self) -> Vec<Arc<Tex>> {
        self.states.values().map(|s| s.tex.clone()).collect()
    }

    /// A segment of the engine's ended (no list is open): it says anew what it wants of a texture from here on.
    pub(crate) fn segment(&mut self) {
        debug_assert!(self.states.values().all(|s| s.now.iter().all(|l| *l == Layout::Home)));
        self.states.clear();
    }

    /// Whether a texture is written by shaders as far as the engine said (for the log).
    #[cfg(test)]
    fn layout(&self, tex: &Tex, subresource: usize) -> Layout {
        self.states.get(&tex.id).map_or(Layout::Home, |s| s.now[subresource])
    }

    /// Puts the barriers that wait into the list. Anything may come next.
    pub(crate) fn emit(&mut self, list: impl Into<List>) {
        self.emit_for(list, done::ANYTHING);
    }

    /// Whether any texture transition or memory barrier is waiting to be emitted.
    #[inline]
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.changes.is_empty() || self.memory
    }

    /// The same, where nothing but `next` ([`done`]) is recorded until this is called again.
    pub(crate) fn emit_for(&mut self, list: impl Into<List>, next: u8) {
        if !self.pending.changes.is_empty() || self.memory {
            self.emit_all(list.into(), next);
        }
        self.done |= next;
        self.since += 1;
    }

    fn emit_all(&mut self, list: List, next: u8) {
        let memory = match (self.memory, self.narrow) {
            (false, _) => 0,
            (true, false) => done::ANYTHING,
            (true, true) => self.done,
        };
        let mut changes = std::mem::take(&mut self.pending.changes);
        if asked::on() {
            let pairs = changes.iter().fold(0, |all, c| all | 1 << (c.from as u32 * 5 + c.to as u32));
            asked::put(self.why, pairs, [self.done, next], self.since);
        }
        (self.why, self.since) = (0, 0);
        let mut starts = std::mem::take(&mut self.pending.before);
        starts.push(self.pending.batch);
        let (narrow, compute) = (self.narrow, self.compute);
        let (mut before, mut after) = (std::mem::take(&mut self.before_buf), std::mem::take(&mut self.after_buf));
        for (n, &from) in starts.iter().enumerate() {
            let of = &changes[from..starts.get(n + 1).copied().unwrap_or(changes.len())];
            // What hands texels to twins or back has the copy between two barriers: both sides at home, then where they go.
            before.clear();
            after.clear();
            for c in of {
                if c.twin_only() {
                    if c.from != Layout::Home {
                        before.push(barrier(c.resource, c.from, Layout::Home, c.range, narrow, compute));
                    }
                    before.extend(c.of_twins(Layout::Home, Layout::Written, narrow, compute));
                    continue;
                }
                if !c.hands_over() {
                    before.push(barrier(c.resource, c.from, c.to, c.range, narrow, compute));
                    continue;
                }
                match (c.from, c.to) {
                    (Layout::Written, to) => {
                        before.extend(c.of_twins(Layout::Written, Layout::Home, narrow, compute));
                        if to != Layout::Home {
                            after.push(barrier(c.resource, Layout::Home, to, c.range, narrow, compute));
                        }
                    }
                    (from, _) => {
                        if from != Layout::Home {
                            before.push(barrier(c.resource, from, Layout::Home, c.range, narrow, compute));
                        }
                        after.extend(c.of_twins(Layout::Home, Layout::Written, narrow, compute));
                    }
                }
            }
            let hands = of.iter().filter(|c| c.hands_over()).count() as u64;
            let mem_before = if hands != 0 {
                if narrow { memory | done::COPIES } else { done::ANYTHING }
            } else if n == 0 {
                memory
            } else {
                0
            };
            self.counts.emitted += u64::from(put(list, mem_before, &before, narrow, compute));
            if hands != 0 {
                of.iter().filter(|c| c.hands_over()).for_each(|c| hand_over(list, c));
                self.counts.handed += hands;
                let mem_after = if narrow { done::COPIES } else { done::ANYTHING };
                self.counts.emitted += u64::from(put(list, mem_after, &after, narrow, compute));
            }
        }
        before.clear();
        after.clear();
        (self.before_buf, self.after_buf) = (before, after);
        self.counts.textures += changes.len() as u64;
        // (Their memory is for the next ones.)
        changes.clear();
        starts.clear();
        (self.pending.changes, self.pending.before) = (changes, starts);
        if std::mem::take(&mut self.memory) {
            self.done = 0;
        }
        self.pending.batch = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;
    use crate::render::textures::{DEPTH, Shape, TARGET, Textures, UNORDERED};

    fn texture(textures: &Textures, mips: u32, slices: u32, format: u32, flags: u32) -> Arc<Tex> {
        Arc::new(textures.make(Shape { dimension: 3, width: 64, height: 64, depth: slices, mips, format, samples: 1, flags }).expect("a texture"))
    }

    #[test]
    fn the_engines_short_ranges_and_barriers_name_the_same_parts() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let t = texture(&textures, 5, 3, 28, TARGET);
        let r = |mips, slices, planes| Range { mips, slices, planes };
        assert_eq!(Range::of_engine([0xffff, 0xffff, 0xffff], &t), r([0, 5], [0, 3], [0, 1]));
        // Level 2 to 3 of slice 1.
        assert_eq!(Range::of_engine([2 | 1 << 5, 2 | 1 << 5, 0x5003], &t), r([2, 2], [1, 1], [0, 1]));
        assert_eq!(Range::of_barrier([2, 2, 1, 1, 0, 1], &t), r([2, 2], [1, 1], [0, 1]));
        assert_eq!(Range::of_barrier([u32::MAX, 0, 0, 0, 0, 0], &t), Range::whole(&t));
        assert_eq!(Range::of_barrier([7, 0, 0, 0, 0, 0], &t), r([2, 1], [1, 1], [0, 1]));
        // Past the end: what there is of it.
        assert_eq!(Range::of_barrier([4, 9, 2, 9, 0, 9], &t), r([4, 1], [2, 1], [0, 1]));
        assert_eq!(r([1, 2], [1, 2], [0, 1]).each(5, 3).collect::<Vec<_>>(), [6, 7, 11, 12]);
    }

    /// Dispatches that each read all of what the one before wrote, some of it late. With a tracker that is told what was not done they do not wait.
    #[test]
    fn what_was_done_is_waited_for_and_nothing_else() {
        let Some(gpu) = Gpu::get() else { return };
        let d = &gpu.device;
        let Some(code) = crate::render::pipelines::tests::compiled(
            "cs_6_6",
            "RWStructuredBuffer<uint> a : register(u0); RWStructuredBuffer<uint> b : register(u1); [numthreads(64, 1, 1)] void main(uint3 t : SV_DispatchThreadID) { \
             uint i = t.x, v = a[(i * 40503 + 7) & 65535] + i, n = (i * 2654435761u >> 24) < 4 ? 3000 : 20; [loop] for (uint k = 0; k < n; k++) v = v * 1664525 + 1013904223; b[i] = v; }",
        ) else {
            return;
        };
        const BYTES: u64 = 65536 * 4;
        let root = crate::render::barriers_cost::signature(d, 2);
        let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        // SAFETY: a plain creation; the description is not used again.
        let program: ID3D12PipelineState = unsafe {
            let made = d.CreateComputePipelineState(&desc).expect("a program");
            std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
            made
        };
        let both = [0; 2].map(|_| crate::render::testgpu::committed(d, D3D12_HEAP_TYPE_DEFAULT, BYTES, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
        let ran = |narrow, said: u8| {
            both.iter().for_each(|b| gpu.write_buffer(b, 0, &vec![0; BYTES as usize]));
            let mut t = Tracker { narrow, ..Default::default() };
            t.enter();
            gpu.run(|l| {
                // SAFETY: buffers and a program that outlive the run.
                unsafe {
                    l.SetComputeRootSignature(&root);
                    l.SetPipelineState(&program);
                    for n in 0..25 {
                        l.SetComputeRootUnorderedAccessView(0, both[n % 2].GetGPUVirtualAddress());
                        l.SetComputeRootUnorderedAccessView(1, both[1 - n % 2].GetGPUVirtualAddress());
                        t.memory();
                        t.emit_for(l, said);
                        l.Dispatch(1024, 1, 1);
                    }
                }
                t.leave();
                t.emit_for(l, 0);
                let before = t.counts.emitted;
                t.memory();
                t.emit_for(l, 0);
                assert_eq!(t.counts.emitted - before, u64::from(!narrow), "nothing was done since");
                t.emit(l);
                t.memory();
                t.emit(l);
                assert_eq!(t.counts.emitted - before, 1 + u64::from(!narrow), "anything may have been");
            });
            gpu.read_buffer(&both[1], 0, BYTES)
        };
        let right = ran(false, done::ANYTHING);
        for n in 0..6 {
            assert!(ran(true, done::DISPATCHES) == right, "run {n}");
        }
        assert!(ran(true, done::ANYTHING) == right && ran(true, done::DISPATCHES | done::COPIES) == right);
        assert!((0..6).any(|_| ran(true, done::COPIES) != right), "the test sees it when nobody waits");
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// Goes through what a frame does to textures; the debug layer checks every barrier against the ones before it.
    #[test]
    fn textures_leave_home_and_come_back_with_barriers_the_card_takes() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let colour = texture(&textures, 4, 2, 28, TARGET | UNORDERED);
        let other = texture(&textures, 1, 1, 10, TARGET);
        let depth = texture(&textures, 1, 1, 45, DEPTH);
        let mut t = Tracker::default();
        let target = |tex: &Arc<Tex>, range, layout| Bound { tex: tex.clone(), range, layout };
        let level = |m| Range { mips: [m, 1], slices: [0, 1], planes: [0, 1] };
        let work = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        // (The second time level 3 is written already, so its neighbours change one by one, and level 2 in the barrier that waits for it.)
        for calls in [4, 2] {
            t.enter();
            gpu.run(|l| {
                // (A list of barriers alone is something the debug layer remarks on.)
                // SAFETY: a buffer of ours that outlives the run.
                unsafe { l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 1 }, None) };
                // Shaders write two levels, one is then drawn into and back.
                t.state(&colour, Range { mips: [1, 2], slices: [0, 2], planes: [0, 1] }, true, true);
                t.emit(l);
                assert_eq!((t.layout(&colour, 0), t.layout(&colour, 1), t.layout(&colour, 6)), (Layout::Home, Layout::Written, Layout::Written));
                let planes = |p| Range { mips: [0, 1], slices: [0, 1], planes: [p, 1] };
                let first = [target(&colour, level(1), Layout::Target), target(&depth, planes(0), Layout::DepthRead), target(&depth, planes(1), Layout::Depth)];
                t.bind(&first);
                t.emit(l);
                let before = t.counts.textures;
                t.bind(&first);
                t.emit(l);
                assert_eq!((t.counts.textures, t.layout(&colour, 1)), (before, Layout::Target), "the same targets again cost nothing");
                // The engine reads the level while it is still bound; the next draw takes it back.
                t.state(&colour, level(1), false, true);
                t.emit(l);
                assert_eq!(t.layout(&colour, 1), Layout::Home);
                t.bind(&first);
                t.emit(l);
                assert_eq!(t.layout(&colour, 1), Layout::Target);
                // Another target: the first goes to what was said last, depth stays.
                t.bind(&[target(&other, Range::whole(&other), Layout::Target), first[1].clone(), first[2].clone()]);
                t.emit(l);
                assert_eq!((t.layout(&colour, 1), t.layout(&colour, 2), t.layout(&depth, 0)), (Layout::Home, Layout::Written, Layout::DepthRead));
                t.unbind();
                t.emit(l);
                assert_eq!((t.layout(&other, 0), t.layout(&depth, 1)), (Layout::Home, Layout::Home));
                // Changed twice before a command: one barrier where it is the same part, two calls where it is not.
                let before = (t.counts.emitted, t.counts.textures);
                t.state(&colour, level(2), false, true);
                t.bind(&[target(&colour, level(2), Layout::Target)]);
                t.emit(l);
                assert_eq!((t.counts.emitted - before.0, t.counts.textures - before.1), (1, 1));
                t.unbind();
                t.state(&colour, Range { mips: [1, 3], slices: [0, 1], planes: [0, 1] }, true, true);
                t.visit(&colour, level(2));
                t.emit(l);
                assert_eq!((t.counts.emitted - before.0, t.layout(&colour, 2), t.layout(&colour, 3)), (calls, Layout::Home, Layout::Written));
                t.after_visit(&colour, level(2));
                t.emit(l);
                assert_eq!(t.layout(&colour, 2), Layout::Written);
                t.leave();
                t.emit(l);
            });
            assert!((0..8).all(|i| t.layout(&colour, i) == Layout::Home), "everything is home at the end of a list");
        }
        // The second list began with what shaders write; a new segment does not.
        assert_eq!(t.counts.entered, 1);
        t.segment();
        t.enter();
        assert!(t.pending.changes.is_empty() && t.memory);
        // Without a list only the wish is noted.
        t.state(&colour, level(3), true, false);
        assert!(t.pending.changes.is_empty());
        t.enter();
        assert_eq!(t.pending.changes.len(), 1);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// The card has no depth texture that shaders write: the texels go to another one, and come back when something else is next.
    #[test]
    fn what_shaders_write_of_a_depth_texture_goes_there_and_comes_back() {
        const ROW: u64 = 256;
        const SLICE: u64 = 64 * ROW;
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let textures = Textures::new(device).expect("textures");
        let tex = texture(&textures, 1, 3, 53, DEPTH | UNORDERED);
        let twin = tex.twins[0].clone().expect("one for shaders to write");
        let bytes = crate::render::testgpu::committed(device, D3D12_HEAP_TYPE_DEFAULT, 6 * SLICE, D3D12_RESOURCE_FLAG_NONE);
        let texels: Vec<u8> = (0..3 * SLICE / 2).flat_map(|i| ((i * 37 + 11) as u16).to_le_bytes()).collect();
        gpu.write_buffer(&bytes, 0, &texels);
        let slice = |s| Range { mips: [0, 1], slices: [s, 1], planes: [0, 1] };
        let lent = |r: &ID3D12Resource| std::mem::ManuallyDrop::new(Some(r.clone()));
        let texel_side = |s: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&tex.resource),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: s },
        };
        let byte_side = |at: u64| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&bytes),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: at,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(53), Width: 64, Height: 64, Depth: 1, RowPitch: ROW as u32 },
                },
            },
        };
        // Views of what shaders write, one for each slice: where the processor finds them, and where the card does.
        // SAFETY: heaps of our own, views of a live texture.
        let (seen, plain, step) = unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 3, Flags: flags, NodeMask: 0 };
                device.CreateDescriptorHeap(&desc).expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for s in 0..3 {
                let asked = [57, 5, 0, s, 1, 0, 0, 0, 0, 0];
                let (w, _) = tex.view(Some(&asked), true).expect("a view for shaders to write");
                let w = crate::render::textures::as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&w);
                for h in [&seen, &plain] {
                    let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h.GetCPUDescriptorHandleForHeapStart().ptr + (s * step) as usize };
                    device.CreateUnorderedAccessView(tex.viewed(true, 0), None, Some(&w), at);
                }
            }
            (seen, plain, step)
        };
        let write = |l: &ID3D12GraphicsCommandList7, s: u32, value: u32| {
            // SAFETY: the views just made; the heap stays until the work is done.
            unsafe {
                l.SetDescriptorHeaps(&[Some(seen.clone())]);
                let card = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: seen.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(s * step) };
                let here = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: plain.GetCPUDescriptorHandleForHeapStart().ptr + (s * step) as usize };
                l.ClearUnorderedAccessViewUint(card, here, &twin, &[value; 4], &[]);
            }
        };
        let mut t = Tracker::default();
        t.enter();
        gpu.run(|l| {
            t.emit(l);
            // SAFETY: whole slices, both sides at home.
            (0..3).for_each(|s| unsafe { l.CopyTextureRegion(&texel_side(s), 0, 0, 0, &byte_side(u64::from(s) * SLICE), None) });
            t.memory();
            // Slice 1: from home and home again.
            t.state(&tex, slice(1), true, true);
            t.emit(l);
            assert_eq!((t.counts.handed, t.layout(&tex, 1), t.layout(&tex, 0)), (1, Layout::Written, Layout::Home));
            write(l, 1, 0x1234);
            // Said twice before a command, there and back: nothing to do.
            t.state(&tex, slice(1), false, true);
            t.state(&tex, slice(1), true, true);
            t.memory();
            t.emit(l);
            assert_eq!(t.counts.handed, 1);
            t.state(&tex, slice(1), false, true);
            // Slice 2: a target, then written, then a target again, and home with the list's end.
            let target = [Bound { tex: tex.clone(), range: slice(2), layout: Layout::Depth }];
            t.bind(&target);
            t.emit(l);
            t.unbind();
            t.state(&tex, slice(2), true, true);
            t.emit(l);
            write(l, 2, 0x4321);
            t.state(&tex, slice(2), false, false);
            t.bind(&target);
            t.emit(l);
            assert_eq!((t.counts.handed, t.layout(&tex, 2)), (4, Layout::Depth));
            t.leave();
            t.emit(l);
        });
        let read_back = || {
            gpu.run(|l| {
                // SAFETY: as above.
                (0..3).for_each(|s| unsafe { l.CopyTextureRegion(&byte_side((3 + u64::from(s)) * SLICE), 0, 0, 0, &texel_side(s), None) });
            });
            let all = gpu.read_buffer(&bytes, 3 * SLICE, 3 * SLICE);
            // (Of each row what the texture has: 128 bytes.)
            move |s: u64, y: u64| all[(s * SLICE + y * ROW) as usize..][..128].to_vec()
        };
        let of = |value: u16| value.to_le_bytes().repeat(64);
        let row = read_back();
        for y in [0, 63] {
            assert_eq!(row(0, y), texels[(y * ROW) as usize..][..128], "nobody wrote the first slice");
            assert_eq!((row(1, y), row(2, y)), (of(0x1234), of(0x4321)));
        }
        // On a compute queue too.
        // SAFETY: objects of our own; the wait returns when the queue is done.
        unsafe {
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COMPUTE, ..Default::default() }).expect("a queue");
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE).expect("an allocator");
            let l: ID3D12GraphicsCommandList7 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None).expect("a list");
            t.segment();
            t.enter();
            t.state(&tex, slice(0), true, true);
            t.emit(&l);
            write(&l, 0, 0x777);
            t.leave();
            t.emit(&l);
            l.Close().expect("closed");
            queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&l).expect("a list"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            queue.Signal(&fence, 1).expect("a signal");
            fence.SetEventOnCompletion(1, Default::default()).expect("done");
        }
        let row = read_back();
        assert_eq!((row(0, 0), row(0, 63), row(1, 5), row(2, 5)), (of(0x777), of(0x777), of(0x1234), of(0x4321)));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
    /// Depth with a stencil: compute programs write each half on its own, and the other one keeps what it has.
    #[test]
    fn both_halves_of_depth_with_a_stencil_go_there_and_come_back() {
        const ROW: u64 = 256;
        const PART: u64 = 64 * ROW;
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let textures = Textures::new(device).expect("textures");
        // Two slices; the parts in the buffer as the texture numbers them: depth, depth, stencil, stencil.
        let tex = texture(&textures, 1, 2, 118, DEPTH | UNORDERED);
        let bytes = crate::render::testgpu::committed(device, D3D12_HEAP_TYPE_DEFAULT, 8 * PART, D3D12_RESOURCE_FLAG_NONE);
        let mut first = vec![0u8; 4 * PART as usize];
        for i in 0..2 * PART as usize / 4 {
            first[4 * i..][..4].copy_from_slice(&((i % 9973) as f32 / 9973.0).to_le_bytes());
        }
        for (i, b) in first[2 * PART as usize..].iter_mut().enumerate() {
            *b = if i % 256 < 64 { (i * 7 / 3) as u8 } else { 0 };
        }
        gpu.write_buffer(&bytes, 0, &first);
        let lent = |r: &ID3D12Resource| std::mem::ManuallyDrop::new(Some(r.clone()));
        let texels = |part: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&tex.resource),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part },
        };
        let place = |at: u64, part: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&bytes),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: at + u64::from(part) * PART,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(if part < 2 { 39 } else { 60 }),
                        Width: 64,
                        Height: 64,
                        Depth: 1,
                        RowPitch: ROW as u32,
                    },
                },
            },
        };
        // The views compute programs write through: 16-bit numbers and bytes, as the engine asks for them.
        // SAFETY: heaps of our own, views of a live texture.
        let (seen, plain, step) = unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 4, Flags: flags, NodeMask: 0 };
                device.CreateDescriptorHeap(&desc).expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for part in 0..4 {
                let (slice, plane) = (part % 2, part / 2);
                let (w, of) = tex.view(Some(&[[56, 62][plane as usize], 5, 0, slice, 1, plane, 0, 0, 0, 0]), true).expect("a view");
                assert_eq!(of.plane, plane);
                let w = crate::render::textures::as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&w);
                for h in [&seen, &plain] {
                    let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h.GetCPUDescriptorHandleForHeapStart().ptr + (part * step) as usize };
                    device.CreateUnorderedAccessView(tex.viewed(true, plane), None, Some(&w), at);
                }
            }
            (seen, plain, step)
        };
        // A kind of light, as the engine writes it down and compares it, and bits beside it.
        let kind = |k: u32| k as f32 * 1.525_902_2e-5;
        let write = |l: &ID3D12GraphicsCommandList7, part: u32, value: u32| {
            // SAFETY: the views just made; the heap stays until the work is done.
            unsafe {
                l.SetDescriptorHeaps(&[Some(seen.clone())]);
                let card = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: seen.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(part * step) };
                let here = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: plain.GetCPUDescriptorHandleForHeapStart().ptr + (part * step) as usize };
                if part < 2 {
                    l.ClearUnorderedAccessViewFloat(card, here, tex.viewed(true, 0), &[kind(value); 4], &[]);
                } else {
                    l.ClearUnorderedAccessViewUint(card, here, tex.viewed(true, 1), &[value; 4], &[]);
                }
            }
        };
        let read_back = || {
            gpu.run(|l| {
                // SAFETY: whole parts, both sides at home.
                (0..4).for_each(|p| unsafe { l.CopyTextureRegion(&place(4 * PART, p), 0, 0, 0, &texels(p), None) });
            });
            let all = gpu.read_buffer(&bytes, 4 * PART, 4 * PART);
            // (Of each row what the part has.)
            move |part: usize, y: usize| all[part * PART as usize + y * ROW as usize..][..if part < 2 { 256 } else { 64 }].to_vec()
        };
        let before = |part: usize, y: usize| first[part * PART as usize + y * ROW as usize..][..if part < 2 { 256 } else { 64 }].to_vec();
        let depth = |k: u32| kind(k).to_le_bytes().repeat(64);
        let mut t = Tracker::default();
        t.enter();
        gpu.run(|l| {
            t.emit(l);
            // SAFETY: whole parts, both sides at home.
            (0..4).for_each(|p| unsafe { l.CopyTextureRegion(&texels(p), 0, 0, 0, &place(0, p), None) });
            t.memory();
            // The stencil of the second slice alone, then both halves of the first.
            t.state(&tex, Range { mips: [0, 1], slices: [1, 1], planes: [1, 1] }, true, true);
            t.emit(l);
            assert_eq!((t.counts.handed, t.layout(&tex, 3), t.layout(&tex, 1)), (1, Layout::Written, Layout::Home));
            write(l, 3, 0x85);
            t.state(&tex, Range { mips: [0, 1], slices: [0, 1], planes: [0, 2] }, true, true);
            t.emit(l);
            write(l, 0, 3);
            write(l, 2, 7);
            t.leave();
            t.emit(l);
        });
        let row = read_back();
        for y in [0, 31, 63] {
            assert_eq!((row(0, y), row(2, y)), (depth(3), vec![7; 64]), "row {y}: both halves written");
            assert_eq!((row(1, y), row(3, y)), (before(1, y), vec![0x85; 64]), "row {y}: the stencil alone");
        }
        // All of it at once, of which one part is written, on its way to be a target that is only compared.
        t.segment();
        t.enter();
        gpu.run(|l| {
            t.state(&tex, Range::whole(&tex), true, true);
            t.emit(l);
            write(l, 1, 254);
            t.state(&tex, Range::whole(&tex), false, false);
            t.bind(&[Bound { tex: tex.clone(), range: Range::whole(&tex), layout: Layout::DepthRead }]);
            t.emit(l);
            assert_eq!(t.layout(&tex, 1), Layout::DepthRead);
            t.leave();
            t.emit(l);
        });
        let row = read_back();
        for y in [0, 63] {
            assert_eq!((row(0, y), row(1, y), row(2, y), row(3, y)), (depth(3), depth(254), vec![7; 64], vec![0x85; 64]), "row {y}");
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
}
