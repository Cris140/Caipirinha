//! Stage 2 of the barrier audit (`CAIPI_BARRIER_AUDIT=2`): whether each of
//! the title's barrier calls orders anything.
//!
//! Stage 1 counted what stands between the title's commands. This asks, of
//! every barrier call the title records on a host list, whether the work
//! right before it (since the title's barrier before, on the list) and the
//! work right after it (until the title's next) touch title memory in
//! common in a way that needs ordering: one writes what the other reads or
//! writes. Each title command's reads and writes are declared just before
//! the layer records it ([`declare`]: its views resolved to title memory,
//! its targets, depth, vertex, index and argument buffers; a copy's or
//! clear's resources), and are joined per stretch here. Nothing recorded
//! changes.
//!
//! A barrier is, by the first that holds:
//! - needed: the two sides meet in memory a view names with its size;
//! - needed loosely: they meet only through a root view the title gave no
//!   size, taken as all that is left of its buffer;
//! - not known: a side reads or writes memory no view names (by address,
//!   by a heap index the program computes, structures, a command not
//!   declared) where the other side could meet it;
//! - first or last on its list: the work of the lists before or after it
//!   (on the queue) is not seen; ordered nothing within its own list;
//! - free beside the layer's work: nothing in common, but the layer
//!   recorded work of its own beside the title's (copies, clamps, builds),
//!   which may lean on it;
//! - free: nothing in common.
//!
//! A title barrier right after another, with no command between them, is
//! taken with it (back-to-back) and judged once.
//!
//! The chain line goes further: barriers are left out in order as long as
//! the work since the last one kept meets nothing after (the most that
//! could be left out together, each removal leaving the others' work
//! unordered).
//!
//! Resolution is coarse where it must be safe: a texture is its whole
//! memory, a buffer view its whole range, a root view of no size all that
//! is left of its buffer; writes are every unordered-access view of a stage
//! that may store. That calls more barriers needed than are, never fewer.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex, OnceLock};

/// `CAIPI_BARRIER_AUDIT=2` (or `3`, which adds the frame's dependency graph).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("CAIPI_BARRIER_AUDIT").is_ok_and(|v| matches!(v.trim(), "2" | "3")))
}

/// `CAIPI_BARRIER_HOLD=1` (off by default; a test of the flicker family):
/// the title's barrier calls of global entries alone are held on their list
/// and recorded only before the first command after them that meets, in
/// title memory, what any command before them on the list touched
/// ([`hold_barrier`], [`hold_command`]). The census's declarations
/// ([`declaring`]) are made for it; nothing of the census is judged unless
/// `CAIPI_BARRIER_AUDIT=2`/`3` asks it too.
///
/// What is never held: a call with a texture entry (a layout change), a
/// call of the layer's own, any title call before the list has recorded a
/// full wait (SyncBefore and SyncAfter ALL: the work of the lists before it
/// on the queue, which the census does not see, is ordered by that one).
/// A held call recorded later waits for more than it did (the work recorded
/// since), never for less.
/// What records what is held first: any command whose access is not
/// declared (the layer's own work, a title command not declared), any
/// barrier not held, a command the hooks see only as work
/// (`crate::audit`: queries resolved, values written, bundles, predication),
/// and the list's close. A list's first title call of global entries, and
/// the first after a command whose access is not declared, is recorded
/// widened to a full wait (what came before it is then ordered).
pub(crate) fn hold_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("CAIPI_BARRIER_HOLD").is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true"));
        if on {
            tracing::warn!(
                "barriers: the title's global barriers are held until a command meets earlier work on the list \
                 (CAIPI_BARRIER_HOLD). A race if the census misses an access: flicker, specks or blocks are this switch's"
            );
        }
        on
    })
}

/// Whether the title's commands declare what they touch (`State::census`,
/// [`resources`], [`bytes`]): for the census or for [`hold_on`].
pub(crate) fn declaring() -> bool {
    on() || hold_on()
}

/// Stage 3 (`CAIPI_BARRIER_AUDIT=3`, with `CAIPI_CARD_TIMES` for the card's
/// clock): every stretch between the title's barriers, with what it touches
/// and when the card ran it, written for a few frames at a time to
/// `CAIPI_FRAME_DAG_DIR` ([`frame`]). An offline script builds the frame's
/// dependency graph from it and its critical path. Nothing recorded changes;
/// each title barrier takes one more timestamp.
pub(crate) fn dag() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("CAIPI_BARRIER_AUDIT").is_ok_and(|v| v.trim() == "3")
            && crate::cardzones::times()
            && std::env::var_os("CAIPI_FRAME_DAG_DIR").is_some()
    })
}

/// What a command touches that no view names: buffers it picks by a heap
/// index or walks as structures (read; written), title memory by address
/// (read; written).
pub(crate) const READS_BUFFERS: u8 = 1;
pub(crate) const WRITES_BUFFERS: u8 = 2;
pub(crate) const READS_MEMORY: u8 = 4;
pub(crate) const WRITES_MEMORY: u8 = 8;
const ALL_UNKNOWN: u8 = 15;

/// Title memory `[at, end)`; of a texture or a buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rg {
    at: u64,
    end: u64,
}

/// What one command, or a stretch of them, reads and writes: ranges named
/// with their size, ranges taken loosely (root views with no size), and
/// what is not named at all.
#[derive(Clone, Default, Debug)]
pub(crate) struct Access {
    reads: Vec<Rg>,
    writes: Vec<Rg>,
    loose_reads: Vec<Rg>,
    loose_writes: Vec<Rg>,
    /// Whether any read or write is of a buffer (for what a heap index or
    /// structure walk may meet).
    buffer_reads: bool,
    buffer_writes: bool,
    pub(crate) unknown: u8,
    /// Views or resources no memory was found for (counted, as unknown).
    pub(crate) unresolved: u32,
    /// Root views of no size (taken loosely).
    pub(crate) unsized_views: u32,
}

impl Access {
    /// `[at, end)` read or written (`write`); `texture`: of a texture;
    /// `loose`: of a root view with no size.
    pub(crate) fn touch(&mut self, write: bool, at: u64, end: u64, texture: bool, loose: bool) {
        if end <= at {
            return;
        }
        let r = Rg { at, end };
        match (write, loose) {
            (false, false) => self.reads.push(r),
            (true, false) => self.writes.push(r),
            (false, true) => self.loose_reads.push(r),
            (true, true) => self.loose_writes.push(r),
        }
        if !texture {
            if write {
                self.buffer_writes = true;
            } else {
                self.buffer_reads = true;
            }
        }
    }

    /// A title resource read or written, by its memory.
    pub(crate) fn resource(&mut self, write: bool, this: crate::object::This) {
        match crate::resource::memory_range(this) {
            Some((at, end, texture)) => self.touch(write, at, end, texture, false),
            None => {
                if !this.is_null() {
                    // No memory (an object at a loaded handle): by itself.
                    let key = (this as u64) | 1 << 63;
                    self.touch(write, key, key + 1, true, false);
                }
            }
        }
    }

    fn join(&mut self, other: &Access) {
        self.reads.extend_from_slice(&other.reads);
        self.writes.extend_from_slice(&other.writes);
        self.loose_reads.extend_from_slice(&other.loose_reads);
        self.loose_writes.extend_from_slice(&other.loose_writes);
        self.buffer_reads |= other.buffer_reads;
        self.buffer_writes |= other.buffer_writes;
        self.unknown |= other.unknown;
    }

    fn normalize(&mut self) {
        for v in [&mut self.reads, &mut self.writes, &mut self.loose_reads, &mut self.loose_writes] {
            merge(v);
        }
    }

    fn writes_any(&self) -> bool {
        !self.writes.is_empty() || !self.loose_writes.is_empty() || self.unknown & (WRITES_BUFFERS | WRITES_MEMORY) != 0
    }

    fn any(&self) -> bool {
        self.writes_any()
            || !self.reads.is_empty()
            || !self.loose_reads.is_empty()
            || self.unknown & (READS_BUFFERS | READS_MEMORY) != 0
    }

    fn writes_buffers(&self) -> bool {
        self.buffer_writes || self.unknown & (WRITES_BUFFERS | WRITES_MEMORY) != 0
    }

    fn any_buffers(&self) -> bool {
        self.writes_buffers() || self.buffer_reads || self.unknown != 0
    }
}

/// Sorts ranges and joins those that meet or touch.
fn merge(v: &mut Vec<Rg>) {
    if v.len() < 2 {
        return;
    }
    v.sort_unstable_by_key(|r| r.at);
    let mut out = 0;
    for i in 1..v.len() {
        if v[i].at <= v[out].end {
            v[out].end = v[out].end.max(v[i].end);
        } else {
            out += 1;
            v[out] = v[i];
        }
    }
    v.truncate(out + 1);
}

/// Whether two sorted, joined range lists meet.
fn meets(a: &[Rg], b: &[Rg]) -> bool {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].end <= b[j].at {
            i += 1;
        } else if b[j].end <= a[i].at {
            j += 1;
        } else {
            return true;
        }
    }
    false
}

/// How two sides of a barrier meet.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Meeting {
    exact: bool,
    loose: bool,
    unknown: bool,
}

/// How the work `a` (before) and `b` (after) meet: one writes what the
/// other reads or writes.
fn meeting(a: &Access, b: &Access) -> Meeting {
    let exact = meets(&a.writes, &b.reads) || meets(&a.writes, &b.writes) || meets(&a.reads, &b.writes);
    let loose = !exact && {
        let (aw, ar, bw, br) = (
            [&a.writes, &a.loose_writes],
            [&a.reads, &a.loose_reads],
            [&b.writes, &b.loose_writes],
            [&b.reads, &b.loose_reads],
        );
        let pairs = |x: [&Vec<Rg>; 2], y: [&Vec<Rg>; 2]| {
            meets(x[1], y[0]) || meets(x[0], y[1]) || meets(x[1], y[1])
        };
        pairs(aw, br) || pairs(aw, bw) || pairs(ar, bw)
    };
    let (au, bu) = (a.unknown, b.unknown);
    let unknown = (au & READS_MEMORY != 0 && b.writes_any())
        || (au & WRITES_MEMORY != 0 && b.any())
        || (bu & READS_MEMORY != 0 && a.writes_any())
        || (bu & WRITES_MEMORY != 0 && a.any())
        || (au & READS_BUFFERS != 0 && b.writes_buffers())
        || (au & WRITES_BUFFERS != 0 && b.any_buffers())
        || (bu & READS_BUFFERS != 0 && a.writes_buffers())
        || (bu & WRITES_BUFFERS != 0 && a.any_buffers());
    Meeting { exact, loose, unknown }
}

/// A stretch of a list's work between two of the title's barrier calls:
/// what it touches, its title commands (declared or not), the layer's, the
/// layer's barrier calls, and the title's first program in it.
#[derive(Clone, Default)]
struct Stretch {
    access: Access,
    title: u32,
    undeclared: u32,
    layer: u32,
    layer_barriers: u32,
    first: Option<&'static [u16]>,
}

impl Stretch {
    fn commands(&self) -> u32 {
        self.title + self.layer
    }

    fn join(&mut self, other: &Stretch) {
        self.access.join(&other.access);
        self.access.normalize();
        self.title += other.title;
        self.undeclared += other.undeclared;
        self.layer += other.layer;
        self.layer_barriers += other.layer_barriers;
        if self.first.is_none() {
            self.first = other.first;
        }
    }
}

/// A title barrier call waiting for the work after it: the work before,
/// the work since the last barrier the chain keeps, the classes of its
/// syncs, its layout changes, whether it is the list's first, and the
/// title calls right after it taken with it.
struct Waiting {
    before: Stretch,
    group: Stretch,
    pair: (u16, u16),
    layouts: u32,
    first: bool,
    joined: u32,
}

#[derive(Default)]
struct ListCensus {
    now: Stretch,
    waiting: Option<Waiting>,
    /// The access the next title command declared, and whether a command
    /// already took it (a dispatch in parts is several host commands).
    declared: Option<Access>,
    taken: bool,
    /// [`hold_on`]: the declaration is a copy's, clear's or resolve's
    /// ([`resources`], [`bytes`]), not a draw's or dispatch's.
    declared_once: bool,
    /// Stage 3 ([`dag`]): the list's stretches so far, in order.
    done: Vec<Piece>,
    /// The card zones' mark the stretch now open begins at (`None`: no
    /// command in it yet; the list's first stretch begins at its start).
    now_mark: Option<usize>,
    /// A title barrier was recorded and the next command takes a mark.
    pending: bool,
    /// [`hold_on`]: what the list holds.
    hold: Hold,
}

/// [`hold_on`]: a list's held barrier calls and what its work touched.
#[derive(Default)]
struct Hold {
    /// A full wait was recorded on the list (holding may begin).
    full: bool,
    /// The global entries held, in order.
    held: Vec<windows::Win32::Graphics::Direct3D12::D3D12_GLOBAL_BARRIER>,
    /// Calls held now.
    calls: u32,
    /// What every command on the list so far touched, and whether a command
    /// was added since [`Hold::old`] was taken.
    prefix: Access,
    dirty: bool,
    /// [`Hold::prefix`] as it was at the last call held.
    old: Access,
}

/// Stage 3: one stretch of a list, as the dependency graph takes it.
struct Piece {
    access: Access,
    title: u32,
    layer: u32,
    undeclared: u32,
    first: Option<&'static [u16]>,
    mark: Option<usize>,
}

impl Piece {
    fn of(now: &Stretch, mark: Option<usize>) -> Piece {
        let mut access = now.access.clone();
        access.normalize();
        Piece { access, title: now.title, layer: now.layer, undeclared: now.undeclared, first: now.first, mark }
    }
}

static LISTS: [Mutex<Option<HashMap<usize, ListCensus>>>; 16] = [const { Mutex::new(None) }; 16];

fn with<R>(list: *mut c_void, f: impl FnOnce(&mut ListCensus) -> R) -> R {
    let key = list as usize;
    let mut shard = LISTS[(key >> 6) % LISTS.len()].lock().unwrap_or_else(|e| e.into_inner());
    f(shard.get_or_insert_with(HashMap::new).entry(key).or_default())
}

// ---------------------------------------------------------------- verdicts

const NEEDED: usize = 0;
const NEEDED_LOOSE: usize = 1;
const NOT_KNOWN: usize = 2;
const FIRST: usize = 3;
const LAST: usize = 4;
const FREE_BESIDE_LAYER: usize = 5;
const FREE: usize = 6;
const VERDICTS: usize = 7;
const VERDICT_NAMES: [&str; VERDICTS] = [
    "needed",
    "needed only through root views of no size",
    "not known (memory no view names)",
    "first on its list, nothing in common within it",
    "last on its list, nothing in common within it",
    "free beside the layer's own work",
    "free",
];

#[derive(Default)]
struct Agg {
    /// Title barrier calls judged, by verdict (a back-to-back run once);
    /// the title commands before and after them; the runs' calls taken
    /// with the first; calls between two stretches of one title command.
    verdicts: [u64; VERDICTS],
    before: [u64; VERDICTS],
    after: [u64; VERDICTS],
    joined: [u64; VERDICTS],
    serial: [u64; VERDICTS],
    /// Free ones that change texture layouts.
    free_layouts: u64,
    /// The chain: left out in order, of those judged (and first/last
    /// excluded).
    chain_out: u64,
    chain_kept: u64,
    /// Syncs before>after of free (and free beside layer) barriers, and of needed ones.
    free_pairs: HashMap<(u16, u16), u64>,
    needed_pairs: HashMap<(u16, u16), u64>,
    /// The first title program after a barrier: free, needed, not known.
    programs: HashMap<usize, (&'static [u16], [u64; 3])>,
    /// Title commands declared and not; views of no memory; root views of no size;
    /// declared commands by what they leave unknown (the four bits).
    declared: u64,
    undeclared: u64,
    unresolved: u64,
    unsized_views: u64,
    unknown_bits: [u64; 4],
    /// Ranges in a judged stretch (after joining), summed.
    ranges: u64,
    stretches: u64,
}

static AGG: LazyLock<Mutex<Agg>> = LazyLock::new(Mutex::default);

fn judge(w: Waiting, after: &Stretch, last: bool, agg: &mut Agg) -> Stretch {
    let m = meeting(&w.before.access, &after.access);
    let verdict = if m.exact {
        NEEDED
    } else if m.loose {
        NEEDED_LOOSE
    } else if m.unknown {
        NOT_KNOWN
    } else if w.first {
        FIRST
    } else if last {
        LAST
    } else if w.before.layer + after.layer + w.before.layer_barriers + after.layer_barriers != 0 {
        FREE_BESIDE_LAYER
    } else {
        FREE
    };
    agg.verdicts[verdict] += 1;
    agg.before[verdict] += u64::from(w.before.title);
    agg.after[verdict] += u64::from(after.title);
    agg.joined[verdict] += u64::from(w.joined);
    agg.serial[verdict] += u64::from(w.before.title == 1 && after.title == 1);
    agg.ranges += (w.before.access.reads.len() + w.before.access.writes.len()) as u64;
    agg.stretches += 1;
    match verdict {
        FREE | FREE_BESIDE_LAYER => {
            agg.free_layouts += u64::from(w.layouts != 0);
            *agg.free_pairs.entry(w.pair).or_insert(0) += 1;
        }
        NEEDED => *agg.needed_pairs.entry(w.pair).or_insert(0) += 1,
        _ => {}
    }
    if let Some(name) = after.first {
        let k = match verdict {
            FREE | FREE_BESIDE_LAYER => Some(0),
            NEEDED | NEEDED_LOOSE => Some(1),
            NOT_KNOWN => Some(2),
            _ => None,
        };
        if let Some(k) = k {
            agg.programs.entry(name.as_ptr() as usize).or_insert((name, [0; 3])).1[k] += 1;
        }
    }
    // The chain: the work since the last barrier kept against the work after.
    let c = meeting(&w.group.access, &after.access);
    let out = !(c.exact || c.loose || c.unknown || w.first || last);
    if out {
        agg.chain_out += 1;
        let mut group = w.group;
        group.join(after);
        group
    } else {
        agg.chain_kept += 1;
        after.clone()
    }
}

// ---------------------------------------------------------------- hooks

/// The title command about to be recorded on `list` (a host list) reads
/// and writes `access`.
pub(crate) fn declare(list: *mut c_void, access: Access) {
    declare_as(list, access, false);
}

fn declare_as(list: *mut c_void, access: Access, once: bool) {
    with(list, |st| {
        st.declared = Some(access);
        st.taken = false;
        st.declared_once = once;
    });
}

/// The title's copy, clear or resolve about to be recorded on `list`
/// reads the resources `reads` and writes `writes` (`crate::list`).
pub(crate) fn resources(list: &crate::host::HostList, reads: &[crate::object::This], writes: &[crate::object::This]) {
    if !declaring() {
        return;
    }
    let mut a = Access::default();
    for &r in reads {
        a.resource(false, r);
    }
    for &w in writes {
        a.resource(true, w);
    }
    declare_as(windows::core::Interface::as_raw(&list.list), a, true);
}

/// The title's copy about to be recorded on `list` reads `len` bytes of
/// title memory at `src` and writes them at `dst` (`crate::list`).
pub(crate) fn bytes(list: &crate::host::HostList, dst: u64, src: u64, len: u64) {
    if !declaring() {
        return;
    }
    let mut a = Access::default();
    a.touch(false, src, src.saturating_add(len), false, false);
    a.touch(true, dst, dst.saturating_add(len), false, false);
    declare_as(windows::core::Interface::as_raw(&list.list), a, true);
}

/// A command recorded on `list`: `title` the name of the title's program
/// bound (a draw or dispatch of it); `once`: a copy, clear or build, which
/// takes a declaration only made for it.
pub(super) fn command(list: *mut c_void, title: Option<&'static [u16]>, once: bool) {
    with(list, |st| {
        if once {
            match st.declared.take() {
                Some(a) if !st.taken => {
                    note_declared(&a);
                    st.now.access.join(&a);
                    st.now.title += 1;
                }
                other => {
                    st.declared = other;
                    st.now.layer += 1;
                }
            }
            return;
        }
        let Some(name) = title else {
            st.now.layer += 1;
            return;
        };
        match &st.declared {
            Some(a) if !st.taken => {
                note_declared(a);
                st.now.access.join(a);
                st.taken = true;
            }
            Some(_) => {}
            None => {
                st.now.undeclared += 1;
                st.now.access.unknown |= ALL_UNKNOWN;
                AGG.lock().unwrap_or_else(|e| e.into_inner()).undeclared += 1;
            }
        }
        st.now.title += 1;
        st.now.first.get_or_insert(name);
    });
}

fn note_declared(a: &Access) {
    let mut agg = AGG.lock().unwrap_or_else(|e| e.into_inner());
    agg.declared += 1;
    agg.unresolved += u64::from(a.unresolved);
    agg.unsized_views += u64::from(a.unsized_views);
    for (i, c) in agg.unknown_bits.iter_mut().enumerate() {
        *c += u64::from(a.unknown & (1 << i) != 0);
    }
}

/// A barrier call on `list`: the title's (`title`; its syncs' classes
/// before>after and its layout changes) or the layer's.
pub(super) fn barrier(list: *mut c_void, title: bool, pair: (u16, u16), layouts: u32) {
    with(list, |st| {
        if !title {
            st.now.layer_barriers += 1;
            return;
        }
        st.declared = None;
        if dag() {
            let mark = st.now_mark.take();
            st.done.push(Piece::of(&st.now, mark));
            st.pending = true;
        }
        let mut now = std::mem::take(&mut st.now);
        now.access.normalize();
        st.waiting = Some(match st.waiting.take() {
            // Right after another title call: taken with it.
            Some(mut w) if now.commands() == 0 => {
                w.joined += 1;
                w.pair = (w.pair.0 | pair.0, w.pair.1 | pair.1);
                w.layouts += layouts;
                w.before.layer_barriers += now.layer_barriers;
                w
            }
            Some(w) => {
                let group = judge(w, &now, false, &mut AGG.lock().unwrap_or_else(|e| e.into_inner()));
                Waiting { before: now, group, pair, layouts, first: false, joined: 0 }
            }
            None => Waiting { group: now.clone(), before: now, pair, layouts, first: true, joined: 0 },
        });
    });
}

/// `list` closed: its last title barrier is judged against the work after it.
pub(super) fn closed(list: *mut c_void) {
    with(list, |st| {
        if dag() {
            let mark = st.now_mark.take();
            st.done.push(Piece::of(&st.now, mark));
            st.pending = false;
        }
        let mut now = std::mem::take(&mut st.now);
        now.access.normalize();
        if let Some(w) = st.waiting.take() {
            judge(w, &now, true, &mut AGG.lock().unwrap_or_else(|e| e.into_inner()));
        }
        st.declared = None;
    });
}

/// `list` reset: nothing carries over.
pub(super) fn reset(list: *mut c_void) {
    with(list, |st| *st = ListCensus::default());
}

/// Another pipeline bound on `list`: a declaration made before it is not the next command's.
pub(super) fn bound(list: *mut c_void) {
    with(list, |st| st.declared = None);
}

// ---------------------------------------------------------------- hold

static HOLD_TITLE: AtomicU64 = AtomicU64::new(0);
static HOLD_HELD: AtomicU64 = AtomicU64::new(0);
static HOLD_BEFORE_FULL: AtomicU64 = AtomicU64::new(0);
static HOLD_TEXTURES: AtomicU64 = AtomicU64::new(0);
static HOLD_MET: AtomicU64 = AtomicU64::new(0);
static HOLD_UNDECLARED: AtomicU64 = AtomicU64::new(0);
static HOLD_BARRIER: AtomicU64 = AtomicU64::new(0);
static HOLD_CLOSE: AtomicU64 = AtomicU64::new(0);
/// Calls held and recorded later merged with others (one wait for several).
static HOLD_MERGED: AtomicU64 = AtomicU64::new(0);

type GlobalB = windows::Win32::Graphics::Direct3D12::D3D12_GLOBAL_BARRIER;

/// A global barrier ALL / COMMON to ALL / COMMON.
const FULL_WAIT: GlobalB = GlobalB {
    SyncBefore: windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_ALL,
    SyncAfter: windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_ALL,
    AccessBefore: windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_ACCESS_COMMON,
    AccessAfter: windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_ACCESS_COMMON,
};

/// Whether `g` waits for everything before and makes everything after wait.
fn full_wait(g: &GlobalB) -> bool {
    g.SyncBefore.0 & 1 != 0 && g.SyncAfter.0 & 1 != 0
}

/// What is held taken, counted by `why`.
fn release(h: &mut Hold, why: &AtomicU64) -> Vec<GlobalB> {
    if h.calls == 0 {
        return Vec::new();
    }
    why.fetch_add(1, Relaxed);
    HOLD_MERGED.fetch_add(u64::from(h.calls - 1), Relaxed);
    h.calls = 0;
    let mut out = std::mem::take(&mut h.held);
    // One entry for repeats.
    let mut i = 0;
    while i < out.len() {
        if out[..i].contains(&out[i]) {
            out.remove(i);
        } else {
            i += 1;
        }
    }
    out
}

/// A barrier call about to be recorded on `list`: the title's (`title`),
/// its entries if they are all global (`globals`). Returns what is held to
/// be recorded before it, and whether the call itself is held (then not
/// recorded now).
pub(crate) fn hold_barrier(list: *mut c_void, title: bool, globals: Option<&[GlobalB]>) -> (Vec<GlobalB>, bool) {
    with(list, |st| {
        let h = &mut st.hold;
        if title {
            HOLD_TITLE.fetch_add(1, Relaxed);
        }
        if title && h.full && let Some(g) = globals && h.held.len() + g.len() <= 64 {
            if h.dirty {
                h.prefix.normalize();
                h.old = h.prefix.clone();
                h.dirty = false;
            }
            h.held.extend_from_slice(g);
            h.calls += 1;
            HOLD_HELD.fetch_add(1, Relaxed);
            return (Vec::new(), true);
        }
        if title && globals.is_none() {
            HOLD_TEXTURES.fetch_add(1, Relaxed);
        }
        let mut out = release(h, &HOLD_BARRIER);
        if globals.is_some_and(|g| g.iter().any(full_wait)) {
            // Everything before it is ordered: nothing left to meet.
            h.full = true;
            h.prefix = Access::default();
            h.dirty = true;
        } else if title && globals.is_some() && !h.full {
            // The list's first: widened to a full wait (it orders the lists
            // before it on the queue, which the census does not see), so the
            // calls after it may be held.
            HOLD_BEFORE_FULL.fetch_add(1, Relaxed);
            out.push(FULL_WAIT);
            h.full = true;
            h.prefix = Access::default();
            h.dirty = true;
        }
        (out, false)
    })
}

/// A command about to be recorded on `list` (as [`command`] takes it:
/// `title` the title's program bound, `once` a copy, clear or build):
/// what is held to be recorded before it. Its access joins the list's.
/// `parts`: a dispatch, direct or indirect, which the layer may record in
/// parts (one title command, several host ones, one declaration); a draw
/// that finds its declaration taken is taken as undeclared.
pub(crate) fn hold_command(list: *mut c_void, title: Option<&'static [u16]>, once: bool, parts: bool) -> Vec<GlobalB> {
    let judging = on();
    with(list, |st| {
        let declared = if once {
            if st.taken || !st.declared_once { None } else { st.declared.as_mut() }
        } else if title.is_some() && !st.declared_once && (!st.taken || parts) {
            st.declared.as_mut()
        } else {
            None
        };
        let h = &mut st.hold;
        let out = match declared {
            Some(a) => {
                a.normalize();
                let met = h.calls != 0 && {
                    let m = meeting(&h.old, a);
                    m.exact || m.loose || m.unknown
                };
                h.prefix.join(a);
                h.dirty = true;
                if met { release(h, &HOLD_MET) } else { Vec::new() }
            }
            None => {
                // Not known: nothing is held until the next title call, which
                // is recorded as a full wait (it orders this work too).
                h.full = false;
                release(h, &HOLD_UNDECLARED)
            }
        };
        if !judging {
            // The census takes declarations itself when it judges.
            if once {
                if !st.taken {
                    st.declared = None;
                }
            } else if title.is_some() {
                st.taken = true;
            }
        }
        out
    })
}

/// `list` about to close (or reset, `closing` false): what is held, to be
/// recorded before the close; the list starts anew.
pub(crate) fn hold_end(list: *mut c_void, closing: bool) -> Vec<GlobalB> {
    with(list, |st| {
        let out = if closing { release(&mut st.hold, &HOLD_CLOSE) } else { Vec::new() };
        st.hold = Hold::default();
        if !on() {
            st.declared = None;
            st.taken = false;
        }
        out
    })
}

/// Each report (`frames` since the last): the holding, per frame.
pub(crate) fn hold_line(frames: f64) {
    if !hold_on() || frames <= 0.0 {
        return;
    }
    let per = |c: &AtomicU64| c.swap(0, Relaxed) as f64 / frames;
    let (title, held, before, textures) = (per(&HOLD_TITLE), per(&HOLD_HELD), per(&HOLD_BEFORE_FULL), per(&HOLD_TEXTURES));
    let (met, undeclared, barrier, close, merged) =
        (per(&HOLD_MET), per(&HOLD_UNDECLARED), per(&HOLD_BARRIER), per(&HOLD_CLOSE), per(&HOLD_MERGED));
    tracing::info!(
        "barrier hold (CAIPI_BARRIER_HOLD), per frame: {title:.1} title barrier calls, {held:.1} held ({merged:.1} of them \
         merged into a later wait); not held: {textures:.1} with texture entries, {before:.1} a list's first, widened to a full \
         wait; held ones recorded: {met:.1} before a command meeting earlier work, {undeclared:.1} before undeclared work, \
         {barrier:.1} before another barrier, {close:.1} at the close"
    );
}

// ---------------------------------------------------------------- stage 3

/// Before the card zones take a mark on `list` (`crate::cardzones::mark`):
/// whether a title barrier came since the last command, so that the mark is
/// taken even for the same kind of work (a stretch boundary).
pub(crate) fn take_pending(list: *mut c_void) -> bool {
    with(list, |st| std::mem::take(&mut st.pending))
}

/// The mark the card zones took at a stretch boundary on `list`.
pub(crate) fn began(list: *mut c_void, mark: usize) {
    with(list, |st| st.now_mark = Some(mark));
}

/// The frames being written and what was gathered for them.
struct Recorder {
    /// Presents left in the window being written (0: none).
    left: u32,
    since: Option<std::time::Instant>,
    windows: u32,
    seq: u64,
    text: String,
}

static RECORDER: Mutex<Recorder> = Mutex::new(Recorder { left: 0, since: None, windows: 0, seq: 0, text: String::new() });

/// Frames written per window, the time between windows, windows per run.
const WINDOW_FRAMES: u32 = 4;
const WINDOW_EVERY_S: u64 = 20;
const WINDOWS: u32 = 20;

fn ranges(out: &mut String, tag: &str, v: &[Rg]) {
    use std::fmt::Write;
    out.push('\t');
    out.push_str(tag);
    for (i, r) in v.iter().enumerate() {
        let _ = write!(out, "{}{:x}-{:x}", if i == 0 { ":" } else { "," }, r.at, r.end);
    }
}

/// After the card ran `list` on host queue `queue`: its stretches, with the
/// times `t` of its marks (`closed` of them, the last its close's).
pub(crate) fn landed(queue: usize, list: *mut c_void, t: &[u64], closed: usize) {
    let pieces = with(list, |st| std::mem::take(&mut st.done));
    if pieces.is_empty() || closed == 0 {
        return;
    }
    let mut rec = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
    if rec.left == 0 {
        return;
    }
    let end = t[closed - 1];
    // Each stretch from its mark to the next stretch's start; one with no
    // command in it is empty, at the next one's start.
    let mut starts = vec![end; pieces.len()];
    let mut next = end;
    for (i, p) in pieces.iter().enumerate().rev() {
        let at = match p.mark {
            Some(m) if m < closed => t[m],
            _ if i == 0 => t[0],
            _ => next,
        };
        starts[i] = at.min(next);
        next = starts[i];
    }
    use std::fmt::Write;
    rec.seq += 1;
    let seq = rec.seq;
    for (i, p) in pieces.iter().enumerate() {
        let stop = if i + 1 < pieces.len() { starts[i + 1] } else { end };
        let first = p.first.map(name_of).unwrap_or_default();
        let a = &p.access;
        let text = &mut rec.text;
        let _ = write!(
            text,
            "S\t{queue}\t{seq}\t{i}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            starts[i],
            stop,
            p.title,
            p.layer,
            p.undeclared,
            a.unknown,
            u8::from(a.buffer_reads) | u8::from(a.buffer_writes) << 1,
            first.replace('\t', " "),
        );
        ranges(text, "R", &a.reads);
        ranges(text, "W", &a.writes);
        ranges(text, "LR", &a.loose_reads);
        ranges(text, "LW", &a.loose_writes);
        text.push('\n');
    }
}

/// After the card ran a list of the layer's own named `name` on `queue`.
pub(crate) fn landed_layer(queue: usize, name: &str, start: u64, end: u64) {
    let mut rec = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
    if rec.left == 0 {
        return;
    }
    rec.seq += 1;
    let seq = rec.seq;
    use std::fmt::Write;
    let _ = writeln!(rec.text, "L\t{queue}\t{seq}\t{start}\t{end}\t{}", name.replace('\t', " "));
}

/// Each frame presented: windows of [`WINDOW_FRAMES`] frames every
/// [`WINDOW_EVERY_S`] seconds, each written to a file of its own.
pub(crate) fn frame() {
    if !dag() {
        return;
    }
    let mut rec = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    if rec.left > 0 {
        rec.text.push_str("P\n");
        rec.left -= 1;
        if rec.left == 0 {
            let text = std::mem::take(&mut rec.text);
            let n = rec.windows;
            drop(rec);
            if let Some(dir) = std::env::var_os("CAIPI_FRAME_DAG_DIR") {
                let path = std::path::Path::new(&dir).join(format!("frame-dag-{n:02}.tsv"));
                match std::fs::write(&path, text) {
                    Ok(()) => tracing::info!("frame dependency graph (CAIPI_BARRIER_AUDIT=3): window {n} written to {}", path.display()),
                    Err(e) => tracing::warn!("frame dependency graph: could not write {}: {e}", path.display()),
                }
            }
        }
        return;
    }
    let since = *rec.since.get_or_insert(now);
    if rec.windows >= WINDOWS || now.duration_since(since).as_secs() < WINDOW_EVERY_S {
        return;
    }
    rec.since = Some(now);
    rec.windows += 1;
    rec.left = WINDOW_FRAMES;
    let freq = crate::host::host().and_then(|h| h.graphics_timestamp_frequency()).unwrap_or(0);
    rec.text = format!("F\t{freq}\n");
}

// ---------------------------------------------------------------- report

fn name_of(name: &[u16]) -> String {
    String::from_utf16_lossy(name)
}

/// Behind the audit's report: the census since the last, per frame.
pub(super) fn report(frames: f64) {
    if !on() {
        return;
    }
    let agg = std::mem::take(&mut *AGG.lock().unwrap_or_else(|e| e.into_inner()));
    let judged: u64 = agg.verdicts.iter().sum();
    let per = |v: u64| v as f64 / frames;
    let pct = |v: u64| v as f64 * 100.0 / judged.max(1) as f64;
    let verdicts = (0..VERDICTS)
        .map(|v| {
            let n = agg.verdicts[v].max(1) as f64;
            format!(
                "{} {:.1} ({:.0}%; title commands before {:.1}, after {:.1}; one command each side {:.1}; back-to-back \
                 taken with them {:.1})",
                VERDICT_NAMES[v],
                per(agg.verdicts[v]),
                pct(agg.verdicts[v]),
                agg.before[v] as f64 / n,
                agg.after[v] as f64 / n,
                per(agg.serial[v]),
                per(agg.joined[v]),
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    tracing::info!(
        "barrier census (CAIPI_BARRIER_AUDIT=2), per frame over {frames:.0} frames: {:.1} title barrier calls judged \
         (back-to-back runs once): {verdicts}; free ones changing texture layouts {:.1}",
        per(judged),
        per(agg.free_layouts),
    );
    let chain = agg.chain_out + agg.chain_kept;
    let heaviest = |pairs: &HashMap<(u16, u16), u64>| {
        let all: u64 = pairs.values().sum();
        let mut v: Vec<_> = pairs.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1));
        v.iter()
            .take(8)
            .map(|((b, a), n)| {
                format!(
                    "{}>{} {:.1} ({:.0}%)",
                    super::class_name(*b),
                    super::class_name(*a),
                    per(**n),
                    **n as f64 * 100.0 / all.max(1) as f64
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    tracing::info!(
        "barrier census, the chain: left out in order {:.1} of {:.1} a frame ({:.0}%), kept {:.1}; syncs of the free ones: \
         {}; of the needed ones: {}",
        per(agg.chain_out),
        per(chain),
        agg.chain_out as f64 * 100.0 / chain.max(1) as f64,
        per(agg.chain_kept),
        heaviest(&agg.free_pairs),
        heaviest(&agg.needed_pairs),
    );
    let mut programs: Vec<_> = agg.programs.values().collect();
    programs.sort_by(|a, b| b.1[0].cmp(&a.1[0]));
    let free_programs = programs
        .iter()
        .take(15)
        .filter(|p| p.1[0] != 0)
        .map(|(name, n)| format!("{} {:.1} free / {:.1} needed / {:.1} not known", name_of(name), per(n[0]), per(n[1]), per(n[2])))
        .collect::<Vec<_>>()
        .join("; ");
    programs.sort_by(|a, b| b.1[2].cmp(&a.1[2]));
    let unknown_programs = programs
        .iter()
        .take(8)
        .filter(|p| p.1[2] != 0)
        .map(|(name, n)| format!("{} {:.1}", name_of(name), per(n[2])))
        .collect::<Vec<_>>()
        .join("; ");
    tracing::info!(
        "barrier census, the title's commands: {:.0} declared, {:.1} not (taken as unknown); views of no memory {:.1}, root \
         views of no size {:.1}; declared ones reading buffers by heap index or structures {:.0}, writing them {:.0}, \
         reading title memory by address {:.0}, writing it {:.0}; ranges per stretch {:.1}; first program after a free \
         barrier, heaviest: {free_programs}; after a not-known one: {unknown_programs}",
        per(agg.declared),
        per(agg.undeclared),
        per(agg.unresolved),
        per(agg.unsized_views),
        per(agg.unknown_bits[0]),
        per(agg.unknown_bits[1]),
        per(agg.unknown_bits[2]),
        per(agg.unknown_bits[3]),
        agg.ranges as f64 / agg.stretches.max(1) as f64,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rw(reads: &[(u64, u64)], writes: &[(u64, u64)]) -> Access {
        let mut a = Access::default();
        for &(x, y) in reads {
            a.touch(false, x, y, true, false);
        }
        for &(x, y) in writes {
            a.touch(true, x, y, true, false);
        }
        a.normalize();
        a
    }

    #[test]
    fn ranges_merge_and_meet() {
        let mut v = vec![Rg { at: 10, end: 20 }, Rg { at: 0, end: 5 }, Rg { at: 18, end: 30 }, Rg { at: 5, end: 6 }];
        merge(&mut v);
        assert_eq!(v, vec![Rg { at: 0, end: 6 }, Rg { at: 10, end: 30 }]);
        assert!(meets(&v, &[Rg { at: 29, end: 40 }]));
        assert!(!meets(&v, &[Rg { at: 6, end: 10 }, Rg { at: 30, end: 31 }]));
    }

    #[test]
    fn a_write_read_after_is_needed_and_reads_alone_are_free() {
        let a = rw(&[(0, 10)], &[(100, 200)]);
        assert!(meeting(&a, &rw(&[(150, 160)], &[(300, 400)])).exact);
        // Read after read: nothing to order.
        assert_eq!(meeting(&a, &rw(&[(0, 10)], &[(300, 400)])), Meeting::default());
        // Write after read.
        assert!(meeting(&a, &rw(&[], &[(5, 6)])).exact);
    }

    #[test]
    fn unknown_reads_meet_only_writes() {
        let mut a = rw(&[(0, 10)], &[]);
        a.unknown = READS_MEMORY;
        assert!(!meeting(&a, &rw(&[(0, 10)], &[])).unknown);
        assert!(meeting(&a, &rw(&[], &[(50, 60)])).unknown);
        // Buffers picked by heap index meet no texture write.
        let mut b = rw(&[], &[]);
        b.unknown = READS_BUFFERS;
        assert!(!meeting(&rw(&[], &[(50, 60)]), &b).unknown);
        let mut w = Access::default();
        w.touch(true, 50, 60, false, false);
        w.normalize();
        assert!(meeting(&w, &b).unknown);
    }

    #[test]
    fn loose_views_are_told_apart() {
        let mut a = Access::default();
        a.touch(true, 0, 1000, false, true);
        a.normalize();
        let m = meeting(&a, &rw(&[(500, 501)], &[]));
        assert!(!m.exact && m.loose);
    }

    #[test]
    fn a_list_is_judged_in_order() {
        let list = 0x1234_5000 as *mut c_void;
        reset(list);
        let name: &'static [u16] = Box::leak("p".encode_utf16().collect::<Vec<_>>().into_boxed_slice());
        let mut agg_before = std::mem::take(&mut *AGG.lock().unwrap());
        // A writes 0..10; barrier 1; B reads 0..10 (needed); barrier 2; C reads 100..110 (free); barrier 3; D; close.
        let step = |r: &[(u64, u64)], w: &[(u64, u64)]| {
            declare(list, rw(r, w));
            command(list, Some(name), false);
        };
        step(&[], &[(0, 10)]);
        barrier(list, true, (4, 4), 0);
        step(&[(0, 10)], &[(50, 60)]);
        barrier(list, true, (4, 4), 0);
        barrier(list, true, (4, 4), 0); // back-to-back: taken with the one before
        step(&[(100, 110)], &[(200, 210)]);
        barrier(list, true, (4, 4), 0);
        step(&[(300, 310)], &[(400, 410)]);
        closed(list);
        let agg = std::mem::take(&mut *AGG.lock().unwrap());
        // Barrier 1: first on its list but needed (B reads what A wrote).
        assert_eq!(agg.verdicts[NEEDED], 1);
        // Barrier 2 (+ its back-to-back twin): free. Barrier 3: last on its list.
        assert_eq!(agg.verdicts[FREE], 1);
        assert_eq!(agg.joined[FREE], 1);
        assert_eq!(agg.verdicts[LAST], 1);
        assert_eq!(agg.declared, 4);
        // The chain left barrier 2 out.
        assert_eq!(agg.chain_out, 1);
        std::mem::swap(&mut *AGG.lock().unwrap(), &mut agg_before);
    }
}
