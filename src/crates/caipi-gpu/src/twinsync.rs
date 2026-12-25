//! The copies between a depth texture and its colour twin
//! (`crate::resource::Twin`) that change nothing: counted, and left out
//! behind two switches, both off by default.
//!
//! The title's barrier into UNORDERED_ACCESS has the twin given what the
//! depth texture holds (`HostList::twin_in`), the one out of it the depth
//! texture what the shaders wrote to the twin (`HostList::twin_out`). The
//! first of the two is for nothing in two cases:
//!
//! - **`CAIPI_TWIN_ALIKE=1`: the twin holds it already.** After a copy out of
//!   the twin the two are alike, bit for bit (one format family, copied as it
//!   is). They stay so in the list until one of them is written. The depth
//!   texture is written only in a layout that allows it: a mark lives while
//!   every barrier of the list on the texture leaves it in a layout that is
//!   only read ([`only_read`]), and ends at any other one, at one out of
//!   UNDEFINED, and at any command the list notes as writing the texture
//!   (`HostList::uses`, which also has shaders' unordered access to it, so to
//!   its twin). The barrier into UNORDERED_ACCESS that asks for the copy ends
//!   it too, once it has been asked ([`Copies::holds`]): from there shaders
//!   write the twin. Marks are of one recording of one list, whose commands run
//!   in their order on one queue. (`CAIPI_SKIP_TWIN_IN` was meant for this and
//!   never leaves one out: it asks whether the list writes the depth texture
//!   after the very barrier into UNORDERED_ACCESS was noted as writing it.)
//! - **`CAIPI_TWIN_LATE=1`: the next command overwrites it whole.** The title's
//!   depth copy ([`DEPTH_COPY`]) is a dispatch that reads another depth
//!   texture and stores each texel its groups cover, with no condition and no
//!   read of what it writes. The copy into the twin waits: such a dispatch,
//!   bound, leaves it out for the mips and slices its groups cover whole, has
//!   it recorded first for one it covers in part, and leaves the others
//!   waiting, which it does not touch. A copy waits too past a dispatch of a
//!   program that touches no texture ([`NO_TEXTURE`]). Anything else has it
//!   recorded first ([`settle`], asked where `crate::relax::flush` is: ahead of
//!   every draw, copy, clear, query, wait, barrier, close, build and
//!   upscaler): what was recorded meanwhile wrote neither the depth texture nor
//!   the twin's waiting part and read neither, so the copy gives what it would
//!   have given at the barrier. What the dispatch covers is read as it reads it
//!   (the view's mip and slices, the constants' first slice); what does not
//!   read has the copy made. Texels past the view's or the texture's end are
//!   none.
//!
//! Neither touches a twin with a stencil plane or a depth plane's twin.
//!
//! - **`CAIPI_GPU_PACK` (`crate::pack` `Card`): the stencil plane of the title's
//!   material class texture**, whose depth plane has a twin of its own. Its
//!   stencil plane goes through a buffer, two copies each way. Alike as above,
//!   the copy in is left out. After the barrier into UNORDERED_ACCESS the
//!   twin's stencil and the texture's are alike whether it was made or not, and
//!   stay so past dispatches that store none ([`KEEPS_STENCIL`]): the copy out
//!   is then left out too, and only the depth plane's pass made.
//!
//! With `CAIPI_CARD_TIMES=1` both are counted without being on ([`line`]): the
//! copies are then made as before, and what the switches would leave out is
//! said.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use crate::host::HostList;
use crate::pipeline::host::HostPipeline;
use crate::resource::{HostTexture, Twin};

/// `shadowSmartBlit: CS_DepthCopy`: groups of 16 by 16 threads, each thread
/// storing two by two texels of the slice `group.z` past the constants' word
/// 3 of its one unordered view (its DXIL: four stores, in no branch).
pub(crate) const DEPTH_COPY: &str = "ec982aaadc623a49";
/// The texels a group of it covers, each way.
const COVERS: u32 = 32;

/// The compute programs a copy may wait past, by their containers' hashes: each
/// was read, and has no texture operation, so it touches neither the depth
/// texture nor its twin, whatever its tables hold. Not where a replacement runs
/// in one's place ([`waits_past`]).
const NO_TEXTURE: [&str; 1] = [
    // meshlet_culling: CS_BatchCullInitArgs. Its DXIL: one load of its root
    // constants, two of the views' lists, one `rawBufferStore` through the raw
    // buffer view of its one table; the console's code has no image instruction.
    "9146291b38ea9ce1",
];

/// The compute programs that store nothing in the class texture's stencil
/// plane, by their containers' hashes. Not where a replacement runs in one's
/// place ([`dispatched`]).
const KEEPS_STENCIL: [&str; 1] = [
    // tiled_lighting: CS_MaterialTilesInitial. Its DXIL: the class at the
    // pixel (the depth plane's twin); two textures of tiles at the group's
    // place; three at a quarter of the pixel's place, which no texture of the
    // class texture's size takes; one buffer.
    "bad01f53f53248e5",
];

fn planes_asked() -> bool {
    crate::pack::asked(crate::pack::Part::Card)
}

fn planes_on() -> bool {
    crate::pack::on(crate::pack::Part::Card)
}

fn alike_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_TWIN_ALIKE");
        tracing::info!(on, "depth twins: not given what they hold already (CAIPI_TWIN_ALIKE)");
        on
    })
}

fn late_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_TWIN_LATE");
        tracing::info!(on, "depth twins: not given what the title's depth copy overwrites whole (CAIPI_TWIN_LATE)");
        on
    })
}

/// Whether the lists keep any of this: a switch is on, or the counts are
/// asked for (`CAIPI_CARD_TIMES`).
#[inline]
pub(crate) fn watching() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let (alike, late) = (alike_on(), late_on());
        alike || late || planes_asked() || crate::cardzones::times()
    })
}

/// Whether a texture is only read in the title's `layout` (`D3D12_BARRIER_LAYOUT`):
/// the generic, shader, depth, copy source and resolve source reads, and those
/// of one kind of queue. COMMON is not one: a copy may write in it.
pub(crate) fn only_read(layout: u32) -> bool {
    matches!(layout, 1 | 5 | 6 | 7 | 9 | 19 | 21 | 22 | 25 | 27 | 28 | 31)
}

// Counts since the last line.
static OUT: AtomicU64 = AtomicU64::new(0);
static IN: AtomicU64 = AtomicU64::new(0);
static OF_PLANES: AtomicU64 = AtomicU64::new(0);
static ALIKE: AtomicU64 = AtomicU64::new(0);
/// Copies of a stencil plane left out: into its twin, and out of it.
static STENCIL_LEFT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The subresources of copies into twins by what ended their wait ([`Next`]).
static NEXT: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
/// The programs of the other dispatches that ended one, and of those a copy
/// waited past, with the subresources that waited.
static ENDED_BY: Names = Mutex::new(Vec::new());
static WAITED_PAST: Names = Mutex::new(Vec::new());

type Names = Mutex<Vec<(String, u64)>>;

fn name(names: &Names, hash: &str, count: u64) {
    /// More programs than a report names.
    const MOST: usize = 64;
    let mut names = names.lock().unwrap_or_else(|e| e.into_inner());
    let room = names.len() < MOST;
    match names.iter_mut().find(|n| n.0 == hash) {
        Some(n) => n.1 += count,
        None if room => names.push((hash.to_owned(), count)),
        None => {}
    }
}

/// The most frequent of `names` as text, a frame, which starts them anew.
fn told(names: &Names, frames: f64) -> String {
    let mut names = std::mem::take(&mut *names.lock().unwrap_or_else(|e| e.into_inner()));
    if names.is_empty() {
        return "none".to_owned();
    }
    names.sort_by_key(|n| std::cmp::Reverse(n.1));
    let each: Vec<String> = names.iter().take(4).map(|(hash, n)| format!("{hash} {:.1}", *n as f64 / frames)).collect();
    each.join(", ")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Next {
    /// The depth copy, over all of it.
    Whole,
    /// The depth copy, over some of it.
    Part,
    /// The depth copy, whose reach did not read.
    Unread,
    /// Another dispatch.
    Dispatch,
    /// An indirect dispatch.
    Indirect,
    /// A barrier call of the title's.
    Barrier,
    /// Another command or the list's close.
    Other,
}

impl Next {
    /// By the source file that asks for the copies ([`settle`]).
    fn of(file: &str) -> Next {
        if file.ends_with("barriers.rs") {
            Next::Barrier
        } else if file.ends_with("draw.rs") {
            Next::Indirect
        } else {
            Next::Other
        }
    }

    fn count(self, places: usize) {
        NEXT[self as usize].fetch_add(places as u64, Relaxed);
    }
}

/// What a dispatch does to a subresource.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stores {
    All,
    Some,
    None,
}

/// What a dispatch of [`DEPTH_COPY`] stores, whatever was there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Over {
    /// The title's texture.
    pub(crate) resource: usize,
    mip: u32,
    slices: Range<u32>,
    /// Texels from the first, each way.
    reach: [u32; 2],
}

impl Over {
    /// Of `groups` groups through the unordered access view `desc` (as words,
    /// `crate::descriptor::View::Unordered`) of title texture `resource`, the
    /// constants' first slice being `first`. None for a view that is not of a
    /// 2D array, and for slices whose count from `first` wraps.
    pub(crate) fn of(resource: usize, desc: &[u32; 10], first: u32, groups: [u32; 3]) -> Option<Over> {
        const TEXTURE2DARRAY: u32 = 5;
        let &[_, TEXTURE2DARRAY, mip, view_first, view_slices, ..] = desc else { return None };
        first.checked_add(groups[2])?;
        let end = view_first.saturating_add(view_slices);
        let from = view_first.saturating_add(first).min(end);
        Some(Over {
            resource,
            mip,
            slices: from..from.saturating_add(groups[2]).min(end),
            reach: [0, 1].map(|d| groups[d].saturating_mul(COVERS)),
        })
    }

    /// What it stores of subresource `place` of a texture of `mips` mips,
    /// `size` texels at the first.
    fn stores(&self, place: u32, mips: u32, size: [u32; 2]) -> Stores {
        let mips = mips.max(1);
        let (mip, slice) = (place % mips, place / mips);
        if mip != self.mip || !self.slices.contains(&slice) {
            return Stores::None;
        }
        let texels = size.map(|s| (s >> mip.min(31)).max(1));
        if self.reach[0] >= texels[0] && self.reach[1] >= texels[1] { Stores::All } else { Stores::Some }
    }
}

/// A twin and its depth texture, alike in the subresources `places`.
struct Alike {
    depth: usize,
    twin: usize,
    places: Vec<u32>,
}

/// A copy into a twin not yet known to be of use.
#[derive(Clone)]
struct Late {
    depth: Arc<HostTexture>,
    twin: Arc<Twin>,
    /// The subresources to copy, and the barrier's range while it is all of
    /// that range.
    places: Vec<u32>,
    sub: Option<[u32; 6]>,
    /// Recorded already (`CAIPI_TWIN_LATE` off): only what comes next is counted.
    made: bool,
    /// The dispatch being bound overwrites it whole ([`before_dispatch`]).
    over: bool,
}

impl Late {
    /// The copy of `places` of its own alone; none where there are none.
    fn part(&self, places: Vec<u32>, over: bool) -> Option<Late> {
        let sub = self.sub.filter(|_| places.len() == self.places.len());
        (!places.is_empty()).then(|| Late { places, sub, over, ..self.clone() })
    }

    /// Records it, unless it was.
    fn record(&self, list: &HostList) {
        if self.made {
            return;
        }
        if let Some(sub) = self.sub {
            list.twin_copy(&self.depth, &self.twin, sub, true);
            return;
        }
        for &place in &self.places {
            list.twin_copy(&self.depth, &self.twin, [place, 0, 0, 0, 0, 0], true);
        }
    }
}

#[derive(Default)]
struct State {
    alike: Vec<Alike>,
    late: Vec<Late>,
    /// Depth textures and their twins in UNORDERED_ACCESS whose stencil
    /// planes are alike still.
    still: Vec<(usize, usize)>,
}

/// What a list knows of its depth textures' twins. Emptied with the list
/// ([`Copies::clear`]), which holds the textures and the twins until then.
#[derive(Default)]
pub(crate) struct Copies {
    state: Mutex<State>,
    has_alike: AtomicBool,
    has_late: AtomicBool,
    has_still: AtomicBool,
}

fn at<T>(what: &Arc<T>) -> usize {
    Arc::as_ptr(what) as usize
}

impl Copies {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `depth` was given what `twin` holds in `places`.
    pub(crate) fn given(&self, depth: &Arc<HostTexture>, twin: &Arc<Twin>, places: Vec<u32>) {
        self.alike(at(depth), at(twin), places);
    }

    fn alike(&self, depth: usize, twin: usize, places: Vec<u32>) {
        if places.is_empty() {
            return;
        }
        let mut state = self.state();
        match state.alike.iter_mut().find(|a| (a.depth, a.twin) == (depth, twin)) {
            Some(a) => {
                a.places.extend(places);
                a.places.sort_unstable();
                a.places.dedup();
            }
            None => state.alike.push(Alike { depth, twin, places }),
        }
        self.has_alike.store(true, Relaxed);
    }

    /// Whether `twin` holds what `depth` does in all of `places`.
    pub(crate) fn holds(&self, depth: &Arc<HostTexture>, twin: &Arc<Twin>, places: &[u32]) -> bool {
        self.has_alike.load(Relaxed) && self.are_alike(at(depth), at(twin), places)
    }

    fn are_alike(&self, depth: usize, twin: usize, places: &[u32]) -> bool {
        !places.is_empty()
            && self.state().alike.iter().any(|a| {
                (a.depth, a.twin) == (depth, twin) && places.iter().all(|p| a.places.contains(p))
            })
    }

    /// The host texture at `depth` (an `Arc`'s address) or its twin may be
    /// written from here. One load where no mark is.
    #[inline]
    pub(crate) fn written(&self, depth: usize) {
        if self.has_alike.load(Relaxed) {
            let mut state = self.state();
            state.alike.retain(|a| a.depth != depth);
            self.has_alike.store(!state.alike.is_empty(), Relaxed);
        }
    }

    fn still_alike(&self, depth: usize, twin: usize) {
        let mut state = self.state();
        if !state.still.contains(&(depth, twin)) {
            state.still.push((depth, twin));
        }
        self.has_still.store(true, Relaxed);
    }

    /// Whether the stencil planes of `depth` and `twin` are alike still, which
    /// ends with the asking.
    fn take_still(&self, depth: usize, twin: usize) -> bool {
        if !self.has_still.load(Relaxed) {
            return false;
        }
        let mut state = self.state();
        let before = state.still.len();
        state.still.retain(|s| *s != (depth, twin));
        self.has_still.store(!state.still.is_empty(), Relaxed);
        state.still.len() != before
    }

    /// A command that may store in a twin's stencil plane is about to be
    /// recorded. One load where no mark is.
    #[inline]
    fn end_still(&self) {
        if self.has_still.load(Relaxed) {
            self.state().still.clear();
            self.has_still.store(false, Relaxed);
        }
    }

    /// Whether a copy waits for the list's next command.
    #[inline]
    pub(crate) fn waits(&self) -> bool {
        self.has_late.load(Relaxed)
    }

    /// The list is emptied.
    pub(crate) fn clear(&self) {
        self.end_still();
        if self.has_alike.swap(false, Relaxed) | self.has_late.swap(false, Relaxed) {
            let mut state = self.state();
            state.alike.clear();
            if state.late.drain(..).any(|l| !l.made) {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::warn!("depth twins: a list was emptied with a copy into one still waiting (said once)");
                });
            }
        }
    }
}

/// A copy out of a twin was recorded: `places` of `depth` hold what `twin`
/// does. `only_read`: the title's barrier has the whole of what it says of the
/// texture in layouts it is only read in.
pub(crate) fn out(list: &HostList, depth: &Arc<HostTexture>, twin: &Arc<Twin>, places: Vec<u32>, only_read: bool) {
    if !watching() {
        return;
    }
    OUT.fetch_add(1, Relaxed);
    if only_read && (planes_asked() || twin.through.is_none() && twin.plane.is_none()) {
        list.twin_copies.given(depth, twin, places);
    }
}

/// Whether a barrier's range `sub` is the whole of a texture of `[mips, slices, planes]`: named as
/// such, or every mip, slice and plane written out.
fn whole(sub: [u32; 6], [mips, slices, planes]: [u32; 3]) -> bool {
    sub == crate::barriers::WHOLE
        || sub[0] == 0 && sub[1] >= mips && sub[2] == 0 && sub[3] >= slices && sub[4] == 0 && sub[5] >= planes && mips != 0
}

/// Says once each kind of copy of a stencil plane that [`stencil_kept`] and [`into`] meet.
fn say_plane(way: &str, depth: &Arc<HostTexture>, twin: &Arc<Twin>, sub: [u32; 6], alike: bool) {
    static SAID: Mutex<Vec<(bool, [u32; 6], [u32; 3], bool, bool, bool)>> = Mutex::new(Vec::new());
    let what = (way == "in", sub, depth.shape(), twin.through.is_some(), twin.plane.is_some(), alike);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.len() < 12 && !said.contains(&what) {
        said.push(what);
        tracing::info!(?sub, shape = ?what.2, through = what.3, plane = what.4, alike, "depth twins: a stencil plane's copy {way}");
    }
}

/// Whether the copy of `twin`'s stencil plane into `depth` is left out: `sub`
/// is the whole texture, and nothing was stored in the plane since the two were
/// alike.
pub(crate) fn stencil_kept(list: &HostList, depth: &Arc<HostTexture>, twin: &Arc<Twin>, sub: [u32; 6]) -> bool {
    if twin.through.is_none() {
        return false;
    }
    let still = list.twin_copies.take_still(at(depth), at(twin));
    if planes_asked() {
        say_plane("out", depth, twin, sub, still);
    }
    let left = still && planes_on() && whole(sub, depth.shape());
    if left {
        STENCIL_LEFT[1].fetch_add(1, Relaxed);
    }
    left
}

/// A direct dispatch of `p` is about to be bound on `list`: a program not known
/// to leave the stencil planes alone ends what [`stencil_kept`] asks for. One
/// load where no mark is.
#[inline]
pub(crate) fn dispatched(list: &HostList, p: &HostPipeline) {
    if list.twin_copies.has_still.load(Relaxed) && !keeps_stencil(p) {
        list.twin_copies.end_still();
    }
}

fn keeps_stencil(p: &HostPipeline) -> bool {
    matches!(&p.stages[..], [stage] if KEEPS_STENCIL.contains(&stage.shader.hash.as_str()) && !stage.translated().replaced)
}

/// Whether the copy of `sub` (its subresources `places`) of `depth` into
/// `twin` is not to be recorded now: the twin is `alike`, or the copy waits
/// for the list's next command.
pub(crate) fn into(
    list: &HostList,
    depth: &Arc<HostTexture>,
    twin: &Arc<Twin>,
    sub: [u32; 6],
    places: Vec<u32>,
    alike: bool,
) -> bool {
    if !watching() {
        return false;
    }
    IN.fetch_add(1, Relaxed);
    if twin.through.is_some() || twin.plane.is_some() || places.is_empty() {
        OF_PLANES.fetch_add(1, Relaxed);
        if planes_asked() {
            say_plane("in", depth, twin, sub, alike);
        }
        if !(planes_asked() && twin.through.is_some() && twin.plane.is_some() && whole(sub, depth.shape())) {
            return false;
        }
        // Made or left out, the stencil planes are alike from here.
        list.twin_copies.still_alike(at(depth), at(twin));
        let left = alike && planes_on();
        if left {
            STENCIL_LEFT[0].fetch_add(1, Relaxed);
        }
        return left;
    }
    if alike {
        ALIKE.fetch_add(1, Relaxed);
        if alike_on() {
            return true;
        }
    }
    let waits = late_on();
    if !waits && !crate::cardzones::times() {
        return false;
    }
    let mut state = list.twin_copies.state();
    state.late.push(Late { depth: depth.clone(), twin: twin.clone(), places, sub: Some(sub), made: !waits, over: false });
    list.twin_copies.has_late.store(true, Relaxed);
    waits
}

/// A command other than a direct dispatch is about to be recorded on `list`:
/// the copies that wait are recorded first. One load where none does. (Its
/// caller's file says which kind of command it is, for the counts.)
#[inline]
#[track_caller]
pub(crate) fn settle(list: &HostList) {
    let file = std::panic::Location::caller().file();
    if list.twin_copies.waits() {
        settle_as(list, Next::of(file));
    }
    // (A barrier stores nothing; every other command that asks may.)
    if list.twin_copies.has_still.load(Relaxed) && Next::of(file) != Next::Barrier {
        list.twin_copies.end_still();
    }
}

/// The subresources whose copies were waiting.
fn settle_as(list: &HostList, next: Next) -> usize {
    let late = {
        let mut state = list.twin_copies.state();
        list.twin_copies.has_late.store(false, Relaxed);
        std::mem::take(&mut state.late)
    };
    for l in &late {
        next.count(l.places.len());
        l.record(list);
    }
    late.iter().map(|l| l.places.len()).sum()
}

/// Whether a copy waits past a dispatch of `p`: the program itself runs, and is
/// one of [`NO_TEXTURE`].
fn waits_past(p: &HostPipeline) -> bool {
    matches!(&p.stages[..], [stage] if NO_TEXTURE.contains(&stage.shader.hash.as_str()) && !stage.translated().replaced)
}

/// A direct dispatch of `p` is about to be bound on `list`, on which copies
/// wait. `depth_copy`: whether it is of [`DEPTH_COPY`], and then what it
/// stores. The subresources it stores the whole of are left to
/// [`overwritten`]; those it stores a part of are recorded; those it does not
/// touch wait on, as it reads no twin. All wait on past a program that touches
/// no texture ([`waits_past`]). Ahead of any other dispatch, or where its reach
/// does not read, all are recorded.
pub(crate) fn before_dispatch(list: &HostList, p: &HostPipeline, depth_copy: Option<Option<Over>>) {
    let hash = p.stages.first().map_or("no stage", |s| s.shader.hash.as_str());
    if waits_past(p) {
        let mut state = list.twin_copies.state();
        for l in &mut state.late {
            // (Marked by a dispatch that was not bound: it overwrote nothing.)
            l.over = false;
            name(&WAITED_PAST, hash, l.places.len() as u64);
        }
        return;
    }
    // (A replacement in the depth copy's place may store otherwise.)
    let replaced = p.stages.first().is_some_and(|s| s.translated().replaced);
    let over = match depth_copy {
        Some(Some(over)) if !replaced => over,
        Some(_) => {
            settle_as(list, Next::Unread);
            return;
        }
        None => {
            let places = settle_as(list, Next::Dispatch);
            name(&ENDED_BY, hash, places as u64);
            return;
        }
    };
    let Some((target, _)) = crate::resource::host_side(over.resource as crate::object::This) else {
        settle_as(list, Next::Unread);
        return;
    };
    // SAFETY: a plain query on a live texture.
    let desc = unsafe { target.texture.GetDesc() };
    let (mips, size) = (target.shape()[0], [desc.Width as u32, desc.Height]);
    let mut now = Vec::new();
    {
        let mut state = list.twin_copies.state();
        for mut l in std::mem::take(&mut state.late) {
            l.over = false;
            if !Arc::ptr_eq(&l.depth, &target) {
                state.late.push(l);
                continue;
            }
            let of = |stores: Stores| l.places.iter().copied().filter(|&at| over.stores(at, mips, size) == stores).collect();
            let (all, some, none): (Vec<u32>, Vec<u32>, Vec<u32>) = (of(Stores::All), of(Stores::Some), of(Stores::None));
            Next::Whole.count(all.len());
            Next::Part.count(some.len());
            now.extend(l.part(some, false));
            state.late.extend(l.part(all, true));
            state.late.extend(l.part(none, false));
        }
        list.twin_copies.has_late.store(!state.late.is_empty(), Relaxed);
    }
    for l in now {
        l.record(list);
    }
}

/// The dispatch [`before_dispatch`] was told of is recorded next, bound: what
/// it stores the whole of needs no copy.
#[inline]
pub(crate) fn overwritten(list: &HostList) {
    if list.twin_copies.waits() {
        let mut state = list.twin_copies.state();
        state.late.retain(|l| !l.over);
        list.twin_copies.has_late.store(!state.late.is_empty(), Relaxed);
    }
}

/// Each report (`frames` since the last): the copies a frame and what the
/// switches leave out of them, or would.
pub(crate) fn line(frames: f64) {
    if !watching() || frames <= 0.0 {
        return;
    }
    let per = |c: &AtomicU64| c.swap(0, Relaxed) as f64 / frames;
    let (out, into, planes, alike) = (per(&OUT), per(&IN), per(&OF_PLANES), per(&ALIKE));
    let [stencil_in, stencil_out] = [per(&STENCIL_LEFT[0]), per(&STENCIL_LEFT[1])];
    let [whole, part, unread, dispatch, indirect, barrier, other] = std::array::from_fn(|i| per(&NEXT[i]));
    let (ended, past) = (told(&ENDED_BY, frames), told(&WAITED_PAST, frames));
    tracing::info!(
        "depth twins, per frame: {out:.1} copies into depth textures; {into:.1} asked into twins, {planes:.1} of them of \
         stencil planes, {alike:.1} into twins that hold it already ({}); the others by mips and slices: {whole:.1} \
         overwritten whole by the title's depth copy ({}); needed ahead of: {part:.1} a depth copy over a part, \
         {unread:.1} one not read, {dispatch:.1} another dispatch ({ended}), {indirect:.1} an indirect one, \
         {barrier:.1} a barrier, {other:.1} another command; waited past: {past}; stencil planes' copies left out: \
         {stencil_in:.2} into twins, {stencil_out:.2} out of them",
        if alike_on() { "left out" } else { "made, CAIPI_TWIN_ALIKE off" },
        if late_on() { "left out" } else { "made, CAIPI_TWIN_LATE off" },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_twin_is_alike_until_either_is_written() {
        let copies = Copies::default();
        assert!(!copies.are_alike(1, 2, &[0]));
        copies.alike(1, 2, vec![4, 5]);
        assert!(copies.are_alike(1, 2, &[4]) && copies.are_alike(1, 2, &[5, 4]));
        assert!(!copies.are_alike(1, 2, &[4, 6]), "a slice no copy named");
        assert!(!copies.are_alike(1, 3, &[4]) && !copies.are_alike(3, 2, &[4]), "another pair");
        assert!(!copies.are_alike(1, 2, &[]), "a range that names nothing");
        copies.alike(1, 2, vec![6]);
        copies.alike(7, 8, vec![0]);
        assert!(copies.are_alike(1, 2, &[4, 5, 6]));
        copies.written(1);
        assert!(!copies.are_alike(1, 2, &[4]) && copies.are_alike(7, 8, &[0]));
        copies.written(7);
        assert!(!copies.has_alike.load(Relaxed));
        copies.alike(1, 2, vec![4]);
        copies.clear();
        assert!(!copies.are_alike(1, 2, &[4]));
    }

    #[test]
    fn a_stencil_plane_is_kept_until_another_command_or_the_first_asking() {
        let copies = Copies::default();
        assert!(!copies.take_still(1, 2));
        copies.still_alike(1, 2);
        copies.still_alike(1, 2);
        copies.still_alike(3, 4);
        assert!(!copies.take_still(1, 4), "another pair");
        assert!(copies.take_still(1, 2) && !copies.take_still(1, 2), "asked once");
        copies.end_still();
        assert!(!copies.take_still(3, 4) && !copies.has_still.load(Relaxed));
        copies.still_alike(5, 6);
        copies.clear();
        assert!(!copies.take_still(5, 6));
    }

    #[test]
    fn a_range_written_out_is_the_whole_texture() {
        let shape = [1, 1, 2];
        assert!(whole(crate::barriers::WHOLE, shape) && whole([0, 1, 0, 1, 0, 2], shape));
        assert!(!whole([0, 1, 0, 1, 0, 1], shape) && !whole([0, 1, 0, 1, 1, 1], shape), "one plane");
        assert!(!whole([0, 0, 0, 0, 0, 0], shape), "subresource 0");
        assert!(!whole([0, 1, 0, 1, 0, 2], [2, 1, 2]) && !whole([0, 1, 0, 1, 0, 2], [1, 6, 2]), "one of its mips or slices");
    }

    #[test]
    fn only_layouts_nothing_writes_in_keep_the_mark() {
        // RENDER_TARGET, UNORDERED_ACCESS, DEPTH_STENCIL_WRITE, COPY_DEST, RESOLVE_DEST and
        // the queues' own of those, and COMMON (a copy may write there) and UNDEFINED.
        for layout in [0, 2, 3, 4, 8, 10, 18, 20, 23, 24, 26, 29, 30, u32::MAX] {
            assert!(!only_read(layout), "{layout}");
        }
        for layout in [1, 5, 6, 7, 9, 19, 21, 22, 25, 27, 28, 31] {
            assert!(only_read(layout), "{layout}");
        }
    }

    #[test]
    fn who_settles_is_told_by_its_file() {
        let of = |file| Next::of(file);
        assert_eq!(of("crates\\caipi-gpu\\src\\barriers.rs"), Next::Barrier);
        assert_eq!([of("src/draw.rs"), of("src/relax.rs")], [Next::Indirect, Next::Other]);
    }

    #[test]
    fn the_most_frequent_names_are_told_once() {
        let names: Names = Mutex::new(Vec::new());
        for (hash, n) in [("a", 1), ("b", 6), ("a", 3)] {
            name(&names, hash, n);
        }
        assert_eq!(told(&names, 2.0), "b 3.0, a 2.0");
        assert_eq!(told(&names, 2.0), "none");
    }

    fn view(mip: u32, first: u32, slices: u32) -> [u32; 10] {
        [41, 5, mip, first, slices, 0, 0, 0, 0, 0]
    }

    #[test]
    fn the_depth_copy_covers_what_its_groups_reach() {
        // 32 by 32 groups over 1024 texels: slice 2 of the view, slice 5 of the texture.
        let over = Over::of(9, &view(0, 3, 4), 2, [32, 32, 1]).unwrap();
        assert_eq!(over, Over { resource: 9, mip: 0, slices: 5..6, reach: [1024, 1024] });
        let of = |place, size| over.stores(place, 1, size);
        assert_eq!([of(5, [1024, 1024]), of(5, [1000, 1024])], [Stores::All; 2]);
        assert_eq!([of(4, [1024, 1024]), of(6, [1024, 1024])], [Stores::None; 2], "other slices");
        assert_eq!([of(5, [1025, 1024]), of(5, [1024, 2048])], [Stores::Some; 2], "texels past its groups");
        // Subresource 10 of 2 mips: mip 0 of slice 5; 11 is mip 1.
        assert_eq!([10, 11].map(|p| over.stores(p, 2, [1024, 1024])), [Stores::All, Stores::None]);
        // Its second mip needs half the groups.
        let mip = Over::of(9, &view(1, 0, 1), 0, [16, 16, 1]).unwrap();
        assert_eq!([1, 0].map(|p| mip.stores(p, 2, [1024, 1024])), [Stores::All, Stores::None]);
    }

    #[test]
    fn slices_past_the_view_are_none() {
        assert_eq!(Over::of(9, &view(0, 3, 2), 0, [1, 1, 6]).unwrap().slices, 3..5);
        assert!(Over::of(9, &view(0, 3, 2), 2, [1, 1, 1]).unwrap().slices.is_empty());
        assert!(Over::of(9, &view(0, 0, u32::MAX), 4, [1, 1, 2]).unwrap().slices == (4..6));
        let mut flat = view(0, 0, 1);
        flat[1] = 4;
        assert!(Over::of(9, &flat, 0, [1, 1, 1]).is_none(), "not a view of an array");
        assert!(Over::of(9, &view(0, 0, 4), u32::MAX, [1, 1, 2]).is_none(), "a first slice that wraps");
    }
}
