//! The barrier audit (`CAIPI_BARRIER_AUDIT=1`) and the program markers
//! (`CAIPI_MARKERS`): what stands between the title's work on the card.
//!
//! A GPU Trace of the 3090 at 1440p showed the card busy 98% of the time
//! with its SMs at 18% of their peak, a third of the time with under 2% of
//! their warps in use: chains of small or serial steps with barriers
//! between them. Work that could run beside a serial step only does if no
//! barrier stands between the two. This module counts what does, without
//! changing any of it:
//!
//! - every barrier call on every host list (`Barrier`, `ResourceBarrier`),
//!   by who records it: the title (its barrier groups, its legacy
//!   transitions, its wait for earlier work) or the layer (by the site a
//!   [`Scope`] names on the recording thread; none: "ours, no site");
//! - what the title's calls state (global, buffer and texture entries, the
//!   syncs before and after) and whether a call follows another with no
//!   command between them on its list;
//! - the title's commands between two barriers on its host lists, and
//!   whether their pipelines leave what they read and write known from
//!   their bindings (a program that reads title memory by address, picks
//!   buffers from the view heap by an index it computes, walks structures
//!   or takes table entries as slots does not).
//!
//! With `CAIPI_BARRIER_AUDIT=2` the [`census`] also says, of each title
//! barrier, whether a command after it reads or writes what one before it
//! wrote or read: every view resolved per command.
//!
//! With `CAIPI_MARKERS` each draw, dispatch, copy, build and barrier is
//! recorded inside an event range of its own (`BeginEvent` / `EndEvent`,
//! the text PIX and Nsight show): the title's commands with their
//! program's name (`CAIPI_SHADER_NAMES`) and short hash, the layer's with
//! their site. `1`: everything but draws; `2` (or `all`): draws too.
//!
//! Both replace entries of the host lists' method tables, as the
//! diagnostics build's render pass counter does (`crate::passes`), each
//! host list's as it is made (`crate::host::HostList`): on Windows' own
//! D3D12 every list has a table of its own, under vkd3d-proton all share
//! one. Every call on such a list is seen, in its order, the layer's and the
//! libraries' (upscalers, frame generation) too; lists made elsewhere (the
//! layer's preludes, the libraries' own) are not. Neither changes a call's
//! arguments. With both off nothing is installed.

pub(crate) mod census;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{
    AtomicU64, AtomicUsize, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed, Ordering::Release, Ordering::SeqCst,
};
use std::sync::{LazyLock, Mutex, OnceLock, RwLock};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::{HRESULT, Interface};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

/// `CAIPI_BARRIER_AUDIT` set (not empty, not `0`); `2` adds the census of
/// what each title barrier orders ([`census`]).
pub(crate) fn auditing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("CAIPI_BARRIER_AUDIT").is_ok_and(|v| !v.trim().is_empty() && v.trim() != "0"))
}

/// The markers asked (`CAIPI_MARKERS`): 0 none, 1 all but draws, 2 all.
pub(crate) fn markers() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(|| marker_level(std::env::var("CAIPI_MARKERS").ok().as_deref()))
}

fn marker_level(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        None | Some("" | "0" | "off") => 0,
        Some("2" | "all") => 2,
        Some(_) => 1,
    }
}

/// Either asked: the method table is replaced.
#[inline]
pub(crate) fn on() -> bool {
    auditing() || markers() != 0 || census::hold_on()
}

/// Who records the barrier calls (and commands) that follow on a thread.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Site {
    /// Nothing named: the layer's, at a site no scope names.
    None = 0,
    Title,
    TitleTransition,
    TitleLegacy,
    TitleSync,
    WaitClampBefore,
    WaitClampAfter,
    WaitCopyBefore,
    WaitCopyBetween,
    WaitCopyAfter,
    /// (Diagnostics builds.)
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    WaitDump,
    Exposure,
    Twin,
    Own,
    Constants,
    Zero,
    Clamp,
    Rt,
    Alias,
    WaitWindowMask,
}

const SITES: usize = 20;
const SITE_NAMES: [&str; SITES] = [
    "ours, no site",
    "title groups",
    "title transitions",
    "title legacy barriers",
    "title wait 0x420",
    "our wait before a clamp",
    "our wait after a clamp",
    "our wait before a copy",
    "our wait between copies",
    "our wait after a copy",
    "our wait for a dump",
    "our exposure wait",
    "depth twin copies",
    "our textures' own use",
    "card constants",
    "zeros for pooled textures",
    "indirect clamps",
    "ray tracing",
    "texture aliases",
    "our wait before a distant window draw",
];
/// The short names in markers.
const SITE_TAGS: [&str; SITES] = [
    "ours",
    "title",
    "title transition",
    "title legacy",
    "title 0x420",
    "wait clamp before",
    "wait clamp after",
    "wait copy before",
    "wait copy between",
    "wait copy after",
    "wait dump",
    "exposure wait",
    "twin copy",
    "own use",
    "card constants",
    "zeros",
    "clamp",
    "rt",
    "alias",
    "wait window mask",
];

fn is_title(site: u8) -> bool {
    [Site::Title, Site::TitleTransition, Site::TitleLegacy, Site::TitleSync].iter().any(|&s| s as u8 == site)
}

thread_local! {
    static SITE: Cell<u8> = const { Cell::new(0) };
    /// What the title's call being recorded states ([`title_shape`]).
    static SHAPE: Cell<Option<Shape>> = const { Cell::new(None) };
    /// A marker's text, reused.
    static TEXT: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
}

/// While held, the calls this thread records are of `site`; dropped, the
/// site before is back. `None` when neither switch is on (nothing set).
pub(crate) struct Scope(u8);

impl Scope {
    #[inline]
    pub(crate) fn new(site: Site) -> Option<Scope> {
        on().then(|| Scope(SITE.replace(site as u8)))
    }

    /// As [`Scope::new`], unless a site is already named (a title
    /// transition is recorded as the title's barrier groups are).
    #[inline]
    pub(crate) fn unless_named(site: Site) -> Option<Scope> {
        on().then(|| {
            let old = SITE.get();
            Scope(SITE.replace(if old == Site::None as u8 { site as u8 } else { old }))
        })
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        SITE.set(self.0);
    }
}

/// What a title barrier call states: its entries by kind (global groups,
/// which the layer keeps as ALL / COMMON, buffer, texture, and entries of
/// groups of no known kind), the texture entries that change a layout, and
/// the union of the syncs before and after.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Shape {
    pub(crate) globals: u32,
    pub(crate) buffers: u32,
    pub(crate) textures: u32,
    pub(crate) layouts: u32,
    pub(crate) unknown: u32,
    pub(crate) before: u32,
    pub(crate) after: u32,
}

/// The title's call the next barrier call on this thread records states
/// `shape` (`None`: the call is recorded, what is left is not the title's).
pub(crate) fn title_shape(shape: Option<Shape>) {
    if on() {
        SHAPE.set(shape);
    }
}

/// The title's call stating `shape` was recorded as nothing.
pub(crate) fn title_nothing(shape: Shape) {
    if auditing() {
        let mut agg = AGG.lock().unwrap_or_else(|e| e.into_inner());
        agg.title_nothing += 1;
        agg.shape(shape);
    }
}

// What the title's pipelines leave unknown of what they touch.
const BY_ADDRESS: u8 = 1;
const HEAP_INDEX: u8 = 2;
const STRUCTURES: u8 = 4;
const SLOT_TABLES: u8 = 8;

/// A title pipeline as the hook knows it: its name in markers (UTF-16, no
/// terminator), whether it computes, what it leaves unknown, and the host
/// pipeline it is (a pipeline made at a released one's address is another).
#[derive(Clone, Copy)]
struct Program {
    name: &'static [u16],
    compute: bool,
    unknown: u8,
    owner: usize,
}

static PROGRAMS: RwLock<Option<HashMap<usize, Program>>> = RwLock::new(None);

/// The title's pipeline `p` is about to be bound (`crate::draw` `bind`):
/// known by its host object from now on.
pub(crate) fn program(p: &crate::pipeline::host::HostPipeline) {
    if !on() {
        return;
    }
    let key = p.pso.as_raw() as usize;
    let owner = std::ptr::from_ref(p) as usize;
    if PROGRAMS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&key))
        .is_some_and(|known| known.owner == owner)
    {
        return;
    }
    let mut unknown = 0;
    let mut text = String::new();
    for (i, s) in p.stages.iter().enumerate() {
        if s.plan.memory {
            unknown |= BY_ADDRESS;
        }
        if s.root_srvs.iter().any(|&(slot, _)| slot == caipi_shader::emit::SLOT_STRIDES) {
            unknown |= HEAP_INDEX;
        }
        if s.plan.structures || s.heap_structures || s.walks_listed {
            unknown |= STRUCTURES;
        }
        if s.plan.tables.iter().any(|t| t.every_slot || t.slot_bits.iter().any(|&w| w != 0)) {
            unknown |= SLOT_TABLES;
        }
        if i > 0 {
            text.push_str(" + ");
        }
        let hash = s.shader.hash.as_str();
        let name = crate::cardzones::program(s.shader.stage, hash);
        if name.contains(hash) {
            text.push_str(&name);
        } else {
            text.push_str(&format!("{name} [{}]", hash.get(..8).unwrap_or(hash)));
        }
    }
    if text.is_empty() {
        text.push_str(&p.name);
    }
    let name: &'static [u16] = Box::leak(text.encode_utf16().collect::<Vec<u16>>().into_boxed_slice());
    PROGRAMS
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(key, Program { name, compute: p.compute, unknown, owner });
}

fn program_of(pso: *mut c_void) -> Option<Program> {
    if pso.is_null() {
        return None;
    }
    PROGRAMS.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&(pso as usize)).copied())
}

/// The command signatures the layer made, by kind (`D3D12_INDIRECT_ARGUMENT_TYPE`).
static SIGNATURES: RwLock<Option<HashMap<usize, i32>>> = RwLock::new(None);

/// The layer made `signature`, executing arguments of kind `kind`.
pub(crate) fn signature(signature: &ID3D12CommandSignature, kind: u32) {
    if on() {
        SIGNATURES
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(signature.as_raw() as usize, kind as i32);
    }
}

// ---------------------------------------------------------------- per list

/// A list's title work since its last barrier: title commands, the layer's
/// commands, and title commands whose pipeline leaves something unknown
/// (any of the four; and any but slot tables).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Seg {
    title: u32,
    ours: u32,
    unknown: u32,
    unknown_but_slots: u32,
}

/// The barrier that began a list's current stretch: a site, or the list's start.
const LIST_START: u8 = u8::MAX;

/// A list as the hook knows it since its reset: whether the title records
/// into it (a title pipeline was bound or a title barrier recorded), the
/// title's program bound, its stretch of work, and what began the stretch.
#[derive(Clone, Copy)]
struct ListState {
    host: bool,
    program: Option<Program>,
    seg: Seg,
    opened: u8,
}

impl Default for ListState {
    fn default() -> ListState {
        ListState { host: false, program: None, seg: Seg::default(), opened: LIST_START }
    }
}

static LISTS: [Mutex<Option<HashMap<usize, ListState>>>; 16] = [const { Mutex::new(None) }; 16];

fn with<R>(list: *mut c_void, f: impl FnOnce(&mut ListState) -> R) -> R {
    let key = list as usize;
    let mut shard = LISTS[(key >> 6) % LISTS.len()].lock().unwrap_or_else(|e| e.into_inner());
    f(shard.get_or_insert_with(HashMap::new).entry(key).or_default())
}

// ---------------------------------------------------------------- sums

/// Title commands seen (atomics: every command counts, on every recording thread).
const T_DISPATCH: usize = 0;
const T_INDIRECT_DISPATCH: usize = 1;
const T_MESH: usize = 2;
const T_DRAW: usize = 3;
const T_INDIRECT_DRAW: usize = 4;
static TITLE_COMMANDS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Title commands by what their pipeline leaves unknown (the four bits),
/// and those leaving nothing unknown.
static UNKNOWN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static KNOWN: AtomicU64 = AtomicU64::new(0);
/// The layer's commands (draws, dispatches) by site; copies, clears,
/// structure builds and ray dispatches by anyone.
static OUR_COMMANDS: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];
static COPIES: AtomicU64 = AtomicU64::new(0);
static CLEARS: AtomicU64 = AtomicU64::new(0);
static BUILDS: AtomicU64 = AtomicU64::new(0);
static RAYS: AtomicU64 = AtomicU64::new(0);
static FRAMES: AtomicU64 = AtomicU64::new(0);

/// Buckets of a count of title commands: 0, 1, 2-3, 4-15, 16 and more.
fn bucket(n: u32) -> usize {
    match n {
        0 => 0,
        1 => 1,
        2..=3 => 2,
        4..=15 => 3,
        _ => 4,
    }
}

#[derive(Default)]
struct Agg {
    /// Calls by API (0 `Barrier`, 1 `ResourceBarrier`) and site; on host lists by site.
    calls: [[u64; SITES]; 2],
    on_host: [u64; SITES],
    /// With no command since the list's last barrier.
    back_to_back: [u64; SITES],
    /// Title commands since the list's last barrier (or its start), and
    /// until its next (or its end), by bucket, per site.
    before: [[u64; 5]; SITES],
    after: [[u64; 5]; SITES],
    /// The host entries of `Barrier` calls: global, buffer, texture.
    host_entries: [u64; 3],
    /// The title's calls: recorded, recorded as nothing; their entries; calls with
    /// global entries only, with buffer entries, with texture entries, naming ALL.
    title_calls: u64,
    title_nothing: u64,
    entries: [u64; 5],
    only_global: u64,
    with_buffers: u64,
    with_textures: u64,
    naming_all: u64,
    pairs: HashMap<(u16, u16), u64>,
    /// The syncs before>after of the title's calls as the layer records
    /// them (`Barrier`), by class.
    host_pairs: HashMap<(u16, u16), u64>,
    /// Stretches of title work on host lists: their count, by title
    /// commands, of one command between two barriers, with a command whose
    /// bindings leave something unknown, the same but for slot tables.
    segments: u64,
    by_commands: [u64; 5],
    serial: u64,
    unknown_segments: u64,
    unknown_but_slots: u64,
}

static AGG: LazyLock<Mutex<Agg>> = LazyLock::new(Mutex::default);

impl Agg {
    fn shape(&mut self, s: Shape) {
        self.entries[0] += u64::from(s.globals);
        self.entries[1] += u64::from(s.buffers);
        self.entries[2] += u64::from(s.textures);
        self.entries[3] += u64::from(s.layouts);
        self.entries[4] += u64::from(s.unknown);
        if s.buffers == 0 && s.textures == 0 {
            self.only_global += 1;
        }
        self.with_buffers += u64::from(s.buffers != 0);
        self.with_textures += u64::from(s.textures != 0);
        self.naming_all += u64::from((s.before | s.after) & SYNC_ALL_BIT != 0 || s.unknown != 0);
        *self.pairs.entry((class(s.before), class(s.after))).or_insert(0) += 1;
    }

    /// A stretch of work ended: begun by a barrier (`opened` a site) or the
    /// list's start, ended by a barrier (`closed`) or the list's end.
    fn stretch(&mut self, host: bool, seg: Seg, opened: u8, closed: bool) {
        if opened != LIST_START {
            self.after[usize::from(opened)][bucket(seg.title)] += 1;
        }
        if !host || seg.title == 0 {
            return;
        }
        self.segments += 1;
        self.by_commands[bucket(seg.title)] += 1;
        self.serial += u64::from(seg.title == 1 && seg.ours == 0 && opened != LIST_START && closed);
        self.unknown_segments += u64::from(seg.unknown != 0);
        self.unknown_but_slots += u64::from(seg.unknown_but_slots != 0);
    }
}

// The syncs, in classes for the report.
const SYNC_ALL_BIT: u32 = 0x1;
const C_ALL: u16 = 1;
const C_GRAPHICS: u16 = 2;
const C_SHADING: u16 = 4;
const C_COMPUTE: u16 = 8;
const C_RAYS: u16 = 16;
const C_COPY: u16 = 32;
const C_INDIRECT: u16 = 64;
const C_CLEAR: u16 = 128;
const C_RTAS: u16 = 256;
const C_SPLIT: u16 = 512;
const C_OTHER: u16 = 1024;
const CLASS_NAMES: [(u16, &str); 11] = [
    (C_ALL, "all"),
    (C_GRAPHICS, "graphics"),
    (C_SHADING, "shading"),
    (C_COMPUTE, "compute"),
    (C_RAYS, "rays"),
    (C_COPY, "copy"),
    (C_INDIRECT, "indirect"),
    (C_CLEAR, "clear"),
    (C_RTAS, "rtas"),
    (C_SPLIT, "split"),
    (C_OTHER, "other"),
];

/// The classes of D3D12 sync bits `sync`.
fn class(sync: u32) -> u16 {
    let mut c = 0;
    let mut left = sync;
    let mut take = |bits: u32, class: u16| {
        if sync & bits != 0 {
            c |= class;
            left &= !bits;
        }
    };
    take(0x1, C_ALL);
    take(0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40, C_GRAPHICS);
    take(0x1000 | 0x2000, C_SHADING);
    take(0x80, C_COMPUTE);
    take(0x100, C_RAYS);
    take(0x200 | 0x400, C_COPY);
    take(0x800, C_INDIRECT);
    take(0x8000, C_CLEAR);
    take(0x4000 | 0x80_0000 | 0x100_0000, C_RTAS);
    take(0x8000_0000, C_SPLIT);
    if left != 0 {
        c |= C_OTHER;
    }
    c
}

fn class_name(c: u16) -> String {
    if c == 0 {
        return "none".to_owned();
    }
    CLASS_NAMES.iter().filter(|(bit, _)| c & bit != 0).map(|(_, n)| *n).collect::<Vec<_>>().join("|")
}

// ---------------------------------------------------------------- events

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cmd {
    Dispatch,
    IndirectDispatch,
    Mesh,
    Draw,
    IndirectDraw,
    Indirect,
    Rays,
    Copy,
    Clear,
    Build,
}

impl Cmd {
    fn text(self) -> &'static str {
        match self {
            Cmd::Dispatch => "dispatch",
            Cmd::IndirectDispatch => "indirect dispatch",
            Cmd::Mesh => "mesh",
            Cmd::Draw => "draw",
            Cmd::IndirectDraw => "indirect draw",
            Cmd::Indirect => "indirect",
            Cmd::Rays => "rays",
            Cmd::Copy => "copy",
            Cmd::Clear => "clear",
            Cmd::Build => "structure build or copy",
        }
    }

    fn draws(self) -> bool {
        matches!(self, Cmd::Mesh | Cmd::Draw | Cmd::IndirectDraw)
    }
}

/// A command on `list`: counted, and the title's program it runs if it
/// is the title's (a draw or dispatch with a title pipeline bound).
fn command(list: *mut c_void, cmd: Cmd) -> Option<Program> {
    let shader = matches!(cmd, Cmd::Dispatch | Cmd::IndirectDispatch | Cmd::Mesh | Cmd::Draw | Cmd::IndirectDraw | Cmd::Indirect);
    let auditing = auditing();
    with(list, |st| {
        let title = st.program.filter(|_| shader);
        if auditing {
            match title {
                Some(p) => {
                    st.seg.title += 1;
                    if p.unknown != 0 {
                        st.seg.unknown += 1;
                    }
                    if p.unknown & !SLOT_TABLES != 0 {
                        st.seg.unknown_but_slots += 1;
                    }
                }
                None => st.seg.ours += 1,
            }
        }
        let once = matches!(cmd, Cmd::Copy | Cmd::Clear | Cmd::Build);
        if census::hold_on() {
            let parts = matches!(cmd, Cmd::Dispatch | Cmd::IndirectDispatch | Cmd::Indirect);
            let held = census::hold_command(list, title.map(|p| p.name), once, parts);
            record_held(list, &held);
        }
        if census::on() {
            census::command(list, title.map(|p| p.name), once);
        }
        title
    })
    .inspect(|p| {
        if auditing {
            let k = match cmd {
                Cmd::Dispatch => T_DISPATCH,
                Cmd::IndirectDispatch => T_INDIRECT_DISPATCH,
                Cmd::Mesh => T_MESH,
                Cmd::IndirectDraw => T_INDIRECT_DRAW,
                Cmd::Indirect if p.compute => T_INDIRECT_DISPATCH,
                Cmd::Indirect => T_INDIRECT_DRAW,
                _ => T_DRAW,
            };
            TITLE_COMMANDS[k].fetch_add(1, Relaxed);
            if p.unknown == 0 {
                KNOWN.fetch_add(1, Relaxed);
            }
            for (i, c) in UNKNOWN.iter().enumerate() {
                if p.unknown & (1 << i) != 0 {
                    c.fetch_add(1, Relaxed);
                }
            }
        }
    })
    .or_else(|| {
        if auditing {
            match cmd {
                Cmd::Copy => COPIES.fetch_add(1, Relaxed),
                Cmd::Clear => CLEARS.fetch_add(1, Relaxed),
                Cmd::Build => BUILDS.fetch_add(1, Relaxed),
                Cmd::Rays => RAYS.fetch_add(1, Relaxed),
                _ => OUR_COMMANDS[usize::from(SITE.get()).min(SITES - 1)].fetch_add(1, Relaxed),
            };
        }
        None
    })
}

/// [`census::hold_on`]: the global entries `held` recorded on `list` (none: nothing).
fn record_held(list: *mut c_void, held: &[D3D12_GLOBAL_BARRIER]) {
    if held.is_empty() {
        return;
    }
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: held.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: held.as_ptr() },
    };
    // SAFETY: an open list; the group and its entries outlive the call.
    unsafe { (original_of(list).Barrier)(list, 1, &group) };
}

/// [`census::hold_on`]: work the hooks see only as work is about to be
/// recorded on `list`: what is held is recorded first.
fn work(list: *mut c_void) {
    if census::hold_on() {
        let held = census::hold_command(list, None, false, false);
        record_held(list, &held);
    }
}

/// What a host barrier call holds: its entries (global, buffer, texture;
/// a legacy call's unordered access entries as global, the others as
/// texture), and of a `Barrier` call the union of its syncs before and after.
#[derive(Clone, Copy, Default)]
struct Entries {
    counts: [u32; 3],
    sync: Option<(u32, u32)>,
}

/// A barrier call on `list` (`api` 0: `Barrier`, 1: `ResourceBarrier`)
/// holding `host`, of the title's call stating `shape` if it is one.
fn barrier_call(list: *mut c_void, api: usize, host: Entries, shape: Option<Shape>) {
    let site = SITE.get().min(SITES as u8 - 1);
    if census::on() {
        let (pair, layouts) = match (shape, host.sync) {
            (Some(s), _) => ((class(s.before), class(s.after)), s.layouts),
            (None, Some((before, after))) => ((class(before), class(after)), 0),
            // A legacy call: its transitions may change layouts.
            (None, None) => ((C_OTHER, C_OTHER), host.counts[2]),
        };
        census::barrier(list, is_title(site) || shape.is_some(), pair, layouts);
    }
    with(list, |st| {
        st.host |= is_title(site);
        let seg = std::mem::take(&mut st.seg);
        let mut agg = AGG.lock().unwrap_or_else(|e| e.into_inner());
        let s = usize::from(site);
        agg.calls[api][s] += 1;
        if st.host {
            agg.on_host[s] += 1;
        }
        if seg.title == 0 && seg.ours == 0 && st.opened != LIST_START {
            agg.back_to_back[s] += 1;
        }
        agg.before[s][bucket(seg.title)] += 1;
        if api == 0 {
            for (sum, n) in agg.host_entries.iter_mut().zip(host.counts) {
                *sum += u64::from(n);
            }
        }
        if let Some(shape) = shape {
            agg.shape(shape);
        }
        if is_title(site) || shape.is_some() {
            agg.title_calls += 1;
            if let Some((before, after)) = host.sync {
                *agg.host_pairs.entry((class(before), class(after))).or_insert(0) += 1;
            }
        }
        agg.stretch(st.host, seg, st.opened, true);
        st.opened = site;
    });
}

/// `list` closed: its last stretch ends.
fn closed(list: *mut c_void) {
    if census::hold_on() {
        let held = census::hold_end(list, true);
        record_held(list, &held);
    }
    let auditing = auditing();
    if census::on() {
        census::closed(list);
    }
    with(list, |st| {
        if auditing {
            let seg = std::mem::take(&mut st.seg);
            AGG.lock().unwrap_or_else(|e| e.into_inner()).stretch(st.host, seg, st.opened, false);
        }
        st.opened = LIST_START;
        st.seg = Seg::default();
    });
}

/// `list` reset with `pso` bound.
fn reset(list: *mut c_void, pso: *mut c_void) {
    if census::hold_on() {
        census::hold_end(list, false);
    }
    if census::on() {
        census::reset(list);
    }
    let program = program_of(pso);
    with(list, |st| *st = ListState { host: program.is_some(), program, ..ListState::default() });
}

fn bound(list: *mut c_void, pso: *mut c_void) {
    if census::on() || census::hold_on() {
        census::bound(list);
    }
    let program = program_of(pso);
    with(list, |st| {
        st.host |= program.is_some();
        st.program = program;
    });
}

/// Each frame presented.
pub(crate) fn frame() {
    if auditing() {
        FRAMES.fetch_add(1, Relaxed);
        census::frame();
    }
}

// ---------------------------------------------------------------- markers

/// The text of a marker: `what`, then `dims` (a dispatch's groups), then
/// the program's name; UTF-16 with its terminator, into `out`.
fn marker_text(out: &mut Vec<u16>, what: &str, dims: Option<[u32; 3]>, name: Option<&[u16]>) {
    out.clear();
    out.extend(what.encode_utf16());
    if let Some([x, y, z]) = dims {
        out.extend(format!(" {x}x{y}x{z}").encode_utf16());
    }
    if let Some(name) = name {
        out.push(u16::from(b' '));
        out.extend_from_slice(name);
    }
    out.push(0);
}

/// Opens the event range of a command (`markers()` at `level` or more),
/// closed by [`end`]: whether one was opened.
fn begin(list: *mut c_void, level: u8, what: &str, dims: Option<[u32; 3]>, program: Option<Program>) -> bool {
    if markers() < level {
        return false;
    }
    TEXT.with_borrow_mut(|text| {
        match program {
            Some(p) => marker_text(text, what, dims, Some(p.name)),
            None => {
                let site = SITE_TAGS[usize::from(SITE.get()).min(SITES - 1)];
                let what = format!("{site} {what}");
                marker_text(text, &what, dims, None);
            }
        }
        let o = original_of(list);
        // SAFETY: an open list; the text is a terminated wide string the call copies.
        unsafe { (l0(o).BeginEvent)(list, 0, text.as_ptr().cast(), (text.len() * 2) as u32) };
    });
    true
}

fn end(list: *mut c_void, opened: bool) {
    if opened {
        // SAFETY: the range [`begin`] opened on this list.
        unsafe { (l0(original_of(list)).EndEvent)(list) };
    }
}

/// A command: counted, its range opened, the host's call made, the range closed.
fn around<R>(list: *mut c_void, cmd: Cmd, dims: Option<[u32; 3]>, call: impl FnOnce() -> R) -> R {
    let program = command(list, cmd);
    let level = if cmd.draws() { 2 } else { 1 };
    let what = match (cmd, program) {
        (Cmd::Indirect, Some(p)) if p.compute => Cmd::IndirectDispatch.text(),
        (Cmd::Indirect, Some(_)) => Cmd::IndirectDraw.text(),
        _ => cmd.text(),
    };
    let opened = begin(list, level, what, dims, program);
    let r = call();
    end(list, opened);
    r
}

// ---------------------------------------------------------------- the table

type Table = ID3D12GraphicsCommandList7_Vtbl;

/// Replaced tables and their original entries, by table address: an open
/// addressed map read without a lock (written under [`watch`]'s). On
/// Windows' own D3D12 each list has a method table of its own (in the heap,
/// 15/12 on the 3090: a table per list), under vkd3d-proton all share one.
const SLOTS: usize = 1 << 16;
static TABLES: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];
static ORIGINALS: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];
/// Tables replaced, and the first's original entries (a call through a
/// replaced entry whose table is not found, never expected: those).
static REPLACED: AtomicU64 = AtomicU64::new(0);
static FIRST: AtomicUsize = AtomicUsize::new(0);

/// Where the table at `table` is looked up first.
fn slot_of(table: usize) -> usize {
    ((table as u64 >> 3).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - SLOTS.trailing_zeros())) as usize
}

/// The slot of `table`, or the free slot it would take (`None`: the map is full).
fn find(table: usize) -> Option<usize> {
    let mut i = slot_of(table);
    for _ in 0..SLOTS {
        let at = TABLES[i].load(Acquire);
        if at == table || at == 0 {
            return Some(i);
        }
        i = (i + 1) & (SLOTS - 1);
    }
    None
}

fn original_of(this: *mut c_void) -> &'static Table {
    // SAFETY: a list's first word is its method table's address.
    let table = unsafe { *(this as *const usize) };
    let original = match find(table) {
        Some(i) if TABLES[i].load(Acquire) == table => ORIGINALS[i].load(Acquire),
        _ => FIRST.load(Acquire),
    };
    // SAFETY: stored before the table's entries were replaced, never freed.
    unsafe { &*(original as *const Table) }
}

fn l4(o: &'static Table) -> &'static ID3D12GraphicsCommandList4_Vtbl {
    &o.base__.base__.base__
}

fn l0(o: &'static Table) -> &'static ID3D12GraphicsCommandList_Vtbl {
    &l4(o).base__.base__.base__.base__
}

unsafe extern "system" fn h_close(this: *mut c_void) -> HRESULT {
    closed(this);
    // SAFETY: the call as made.
    unsafe { (l0(original_of(this)).Close)(this) }
}

unsafe extern "system" fn h_reset(this: *mut c_void, allocator: *mut c_void, pso: *mut c_void) -> HRESULT {
    reset(this, pso);
    // SAFETY: the call as made.
    unsafe { (l0(original_of(this)).Reset)(this, allocator, pso) }
}

unsafe extern "system" fn h_set_pipeline(this: *mut c_void, pso: *mut c_void) {
    bound(this, pso);
    // SAFETY: the call as made.
    unsafe { (l0(original_of(this)).SetPipelineState)(this, pso) }
}

unsafe extern "system" fn h_set_pipeline1(this: *mut c_void, state: *mut c_void) {
    with(this, |st| st.program = None);
    if census::on() || census::hold_on() {
        census::bound(this);
    }
    // SAFETY: the call as made.
    unsafe { (l4(original_of(this)).SetPipelineState1)(this, state) }
}

unsafe extern "system" fn h_draw(this: *mut c_void, a: u32, b: u32, c: u32, d: u32) {
    // SAFETY: the call as made.
    around(this, Cmd::Draw, None, || unsafe { (l0(original_of(this)).DrawInstanced)(this, a, b, c, d) })
}

unsafe extern "system" fn h_draw_indexed(this: *mut c_void, a: u32, b: u32, c: u32, d: i32, e: u32) {
    // SAFETY: the call as made.
    around(this, Cmd::Draw, None, || unsafe { (l0(original_of(this)).DrawIndexedInstanced)(this, a, b, c, d, e) })
}

unsafe extern "system" fn h_dispatch(this: *mut c_void, x: u32, y: u32, z: u32) {
    // SAFETY: the call as made.
    around(this, Cmd::Dispatch, Some([x, y, z]), || unsafe { (l0(original_of(this)).Dispatch)(this, x, y, z) })
}

unsafe extern "system" fn h_dispatch_mesh(this: *mut c_void, x: u32, y: u32, z: u32) {
    // SAFETY: the call as made.
    around(this, Cmd::Mesh, Some([x, y, z]), || unsafe { (original_of(this).base__.DispatchMesh)(this, x, y, z) })
}

unsafe extern "system" fn h_dispatch_rays(this: *mut c_void, desc: *const D3D12_DISPATCH_RAYS_DESC) {
    // SAFETY: the call as made.
    around(this, Cmd::Rays, None, || unsafe { (l4(original_of(this)).DispatchRays)(this, desc) })
}

unsafe extern "system" fn h_execute_indirect(
    this: *mut c_void,
    signature: *mut c_void,
    count: u32,
    arguments: *mut c_void,
    at: u64,
    counts: *mut c_void,
    counts_at: u64,
) {
    let kind = SIGNATURES.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&(signature as usize)).copied());
    let cmd = match kind.map(D3D12_INDIRECT_ARGUMENT_TYPE) {
        Some(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH) => Cmd::IndirectDispatch,
        Some(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_RAYS) => Cmd::Rays,
        Some(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH) => Cmd::Mesh,
        Some(_) => Cmd::IndirectDraw,
        None => Cmd::Indirect,
    };
    // SAFETY: the call as made.
    around(this, cmd, None, || unsafe {
        (l0(original_of(this)).ExecuteIndirect)(this, signature, count, arguments, at, counts, counts_at)
    })
}

unsafe extern "system" fn h_copy_buffer(this: *mut c_void, to: *mut c_void, to_at: u64, from: *mut c_void, from_at: u64, bytes: u64) {
    // SAFETY: the call as made.
    around(this, Cmd::Copy, None, || unsafe { (l0(original_of(this)).CopyBufferRegion)(this, to, to_at, from, from_at, bytes) })
}

unsafe extern "system" fn h_copy_texture(
    this: *mut c_void,
    to: *const D3D12_TEXTURE_COPY_LOCATION,
    x: u32,
    y: u32,
    z: u32,
    from: *const D3D12_TEXTURE_COPY_LOCATION,
    part: *const D3D12_BOX,
) {
    // SAFETY: the call as made.
    around(this, Cmd::Copy, None, || unsafe { (l0(original_of(this)).CopyTextureRegion)(this, to, x, y, z, from, part) })
}

unsafe extern "system" fn h_copy_resource(this: *mut c_void, to: *mut c_void, from: *mut c_void) {
    // SAFETY: the call as made.
    around(this, Cmd::Copy, None, || unsafe { (l0(original_of(this)).CopyResource)(this, to, from) })
}

unsafe extern "system" fn h_resolve(this: *mut c_void, to: *mut c_void, to_part: u32, from: *mut c_void, from_part: u32, format: DXGI_FORMAT) {
    // SAFETY: the call as made.
    around(this, Cmd::Copy, None, || unsafe { (l0(original_of(this)).ResolveSubresource)(this, to, to_part, from, from_part, format) })
}

unsafe extern "system" fn h_clear_depth(
    this: *mut c_void,
    view: D3D12_CPU_DESCRIPTOR_HANDLE,
    flags: D3D12_CLEAR_FLAGS,
    depth: f32,
    stencil: u8,
    rects: u32,
    rect: *const RECT,
) {
    // SAFETY: the call as made.
    around(this, Cmd::Clear, None, || unsafe {
        (l0(original_of(this)).ClearDepthStencilView)(this, view, flags, depth, stencil, rects, rect)
    })
}

unsafe extern "system" fn h_clear_colour(this: *mut c_void, view: D3D12_CPU_DESCRIPTOR_HANDLE, colour: *const f32, rects: u32, rect: *const RECT) {
    // SAFETY: the call as made.
    around(this, Cmd::Clear, None, || unsafe { (l0(original_of(this)).ClearRenderTargetView)(this, view, colour, rects, rect) })
}

unsafe extern "system" fn h_clear_uint(
    this: *mut c_void,
    table: D3D12_GPU_DESCRIPTOR_HANDLE,
    view: D3D12_CPU_DESCRIPTOR_HANDLE,
    resource: *mut c_void,
    values: *const u32,
    rects: u32,
    rect: *const RECT,
) {
    // SAFETY: the call as made.
    around(this, Cmd::Clear, None, || unsafe {
        (l0(original_of(this)).ClearUnorderedAccessViewUint)(this, table, view, resource, values, rects, rect)
    })
}

unsafe extern "system" fn h_clear_float(
    this: *mut c_void,
    table: D3D12_GPU_DESCRIPTOR_HANDLE,
    view: D3D12_CPU_DESCRIPTOR_HANDLE,
    resource: *mut c_void,
    values: *const f32,
    rects: u32,
    rect: *const RECT,
) {
    // SAFETY: the call as made.
    around(this, Cmd::Clear, None, || unsafe {
        (l0(original_of(this)).ClearUnorderedAccessViewFloat)(this, table, view, resource, values, rects, rect)
    })
}

unsafe extern "system" fn h_build(
    this: *mut c_void,
    desc: *const D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
    infos: u32,
    info: *const D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC,
) {
    // SAFETY: the call as made.
    around(this, Cmd::Build, None, || unsafe {
        (l4(original_of(this)).BuildRaytracingAccelerationStructure)(this, desc, infos, info)
    })
}

unsafe extern "system" fn h_copy_structure(
    this: *mut c_void,
    to: u64,
    from: u64,
    mode: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE,
) {
    // SAFETY: the call as made.
    around(this, Cmd::Build, None, || unsafe { (l4(original_of(this)).CopyRaytracingAccelerationStructure)(this, to, from, mode) })
}

unsafe extern "system" fn h_write_immediate(
    this: *mut c_void,
    count: u32,
    params: *const D3D12_WRITEBUFFERIMMEDIATE_PARAMETER,
    modes: *const D3D12_WRITEBUFFERIMMEDIATE_MODE,
) {
    work(this);
    // SAFETY: the call as made.
    unsafe { (l4(original_of(this)).base__.base__.WriteBufferImmediate)(this, count, params, modes) }
}

unsafe extern "system" fn h_resolve_query(
    this: *mut c_void,
    heap: *mut c_void,
    kind: D3D12_QUERY_TYPE,
    first: u32,
    count: u32,
    to: *mut c_void,
    at: u64,
) {
    work(this);
    // SAFETY: the call as made.
    unsafe { (l0(original_of(this)).ResolveQueryData)(this, heap, kind, first, count, to, at) }
}

unsafe extern "system" fn h_predication(this: *mut c_void, buffer: *mut c_void, at: u64, op: D3D12_PREDICATION_OP) {
    work(this);
    // SAFETY: the call as made.
    unsafe { (l0(original_of(this)).SetPredication)(this, buffer, at, op) }
}

unsafe extern "system" fn h_bundle(this: *mut c_void, bundle: *mut c_void) {
    work(this);
    // SAFETY: the call as made.
    unsafe { (l0(original_of(this)).ExecuteBundle)(this, bundle) }
}

unsafe extern "system" fn h_discard(this: *mut c_void, resource: *mut c_void, region: *const D3D12_DISCARD_REGION) {
    work(this);
    // SAFETY: the call as made.
    unsafe { (l0(original_of(this)).DiscardResource)(this, resource, region) }
}

unsafe extern "system" fn h_resolve_region(
    this: *mut c_void,
    to: *mut c_void,
    to_part: u32,
    x: u32,
    y: u32,
    from: *mut c_void,
    from_part: u32,
    rect: *const RECT,
    format: DXGI_FORMAT,
    mode: D3D12_RESOLVE_MODE,
) {
    work(this);
    // SAFETY: the call as made.
    unsafe { (l4(original_of(this)).base__.base__.base__.ResolveSubresourceRegion)(this, to, to_part, x, y, from, from_part, rect, format, mode) }
}

unsafe extern "system" fn h_postbuild(
    this: *mut c_void,
    desc: *const D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC,
    count: u32,
    from: *const u64,
) {
    work(this);
    // SAFETY: the call as made.
    unsafe { (l4(original_of(this)).EmitRaytracingAccelerationStructurePostbuildInfo)(this, desc, count, from) }
}

/// The marker of a barrier call holding `host`: its site, its entries and
/// syncs, and what the title's call states (`shape`).
fn barrier_marker(list: *mut c_void, host: Entries, shape: Option<Shape>) -> bool {
    if markers() == 0 {
        return false;
    }
    let site = SITE_TAGS[usize::from(SITE.get()).min(SITES - 1)];
    let [g, b, t] = host.counts;
    let mut what = match host.sync {
        Some((before, after)) => format!(
            "barrier {site} ({g} global, {b} buffer, {t} texture; {}>{})",
            class_name(class(before)),
            class_name(class(after))
        ),
        None => format!("legacy barrier {site} ({g} unordered access, {t} other)"),
    };
    if let Some(s) = shape {
        what.push_str(&format!(
            " title: {} global, {} buffer, {} texture, {} unread; {}>{}",
            s.globals,
            s.buffers,
            s.textures,
            s.unknown,
            class_name(class(s.before)),
            class_name(class(s.after))
        ));
    }
    TEXT.with_borrow_mut(|text| {
        marker_text(text, &what, None, None);
        // SAFETY: an open list; the text is a terminated wide string the call copies.
        unsafe { (l0(original_of(list)).BeginEvent)(list, 0, text.as_ptr().cast(), (text.len() * 2) as u32) };
    });
    true
}

unsafe extern "system" fn h_resource_barrier(this: *mut c_void, count: u32, barriers: *const D3D12_RESOURCE_BARRIER) {
    let shape = SHAPE.take();
    let mut host = Entries::default();
    if count != 0 && !barriers.is_null() {
        // SAFETY: the call's `count` entries.
        for b in unsafe { std::slice::from_raw_parts(barriers, count as usize) } {
            host.counts[if b.Type == D3D12_RESOURCE_BARRIER_TYPE_UAV { 0 } else { 2 }] += 1;
        }
    }
    if census::hold_on() {
        let title = is_title(SITE.get().min(SITES as u8 - 1)) || shape.is_some();
        let (held, _) = census::hold_barrier(this, title, None);
        record_held(this, &held);
    }
    let opened = barrier_marker(this, host, shape);
    if auditing() {
        barrier_call(this, 1, host, shape);
    }
    // SAFETY: the call as made.
    unsafe { (l0(original_of(this)).ResourceBarrier)(this, count, barriers) };
    end(this, opened);
}

/// The entries of a `Barrier` call's `(count, groups)`, and the union of
/// their syncs.
///
/// # Safety
/// `groups` is `count` barrier groups with their entries.
unsafe fn entries(count: u32, groups: *const D3D12_BARRIER_GROUP) -> Entries {
    let mut host = Entries { counts: [0; 3], sync: Some((0, 0)) };
    if count == 0 || groups.is_null() {
        return host;
    }
    let mut sync = (0u32, 0u32);
    let mut add = |before: D3D12_BARRIER_SYNC, after: D3D12_BARRIER_SYNC| {
        sync.0 |= before.0 as u32;
        sync.1 |= after.0 as u32;
    };
    // SAFETY: by the contract.
    for g in unsafe { std::slice::from_raw_parts(groups, count as usize) } {
        let n = g.NumBarriers as usize;
        // SAFETY: the group's type says which entries it points at.
        unsafe {
            match g.Type {
                D3D12_BARRIER_TYPE_GLOBAL if n != 0 => {
                    host.counts[0] += g.NumBarriers;
                    std::slice::from_raw_parts(g.Anonymous.pGlobalBarriers, n).iter().for_each(|b| add(b.SyncBefore, b.SyncAfter));
                }
                D3D12_BARRIER_TYPE_BUFFER if n != 0 => {
                    host.counts[1] += g.NumBarriers;
                    std::slice::from_raw_parts(g.Anonymous.pBufferBarriers, n).iter().for_each(|b| add(b.SyncBefore, b.SyncAfter));
                }
                D3D12_BARRIER_TYPE_TEXTURE if n != 0 => {
                    host.counts[2] += g.NumBarriers;
                    std::slice::from_raw_parts(g.Anonymous.pTextureBarriers, n).iter().for_each(|b| add(b.SyncBefore, b.SyncAfter));
                }
                _ => {}
            }
        }
    }
    host.sync = Some(sync);
    host
}

/// The entries of a `Barrier` call `(count, groups)` if every group is of
/// global entries (and there is one), else None.
///
/// # Safety
/// `groups` is `count` barrier groups with their entries.
unsafe fn only_globals(count: u32, groups: *const D3D12_BARRIER_GROUP) -> Option<Vec<D3D12_GLOBAL_BARRIER>> {
    if count == 0 || groups.is_null() {
        return None;
    }
    let mut out = Vec::new();
    // SAFETY: by the contract.
    for g in unsafe { std::slice::from_raw_parts(groups, count as usize) } {
        if g.Type != D3D12_BARRIER_TYPE_GLOBAL {
            return None;
        }
        let n = g.NumBarriers as usize;
        if n != 0 {
            // SAFETY: a global group points at its entries.
            out.extend_from_slice(unsafe { std::slice::from_raw_parts(g.Anonymous.pGlobalBarriers, n) });
        }
    }
    (!out.is_empty()).then_some(out)
}

unsafe extern "system" fn h_barrier(this: *mut c_void, count: u32, groups: *const D3D12_BARRIER_GROUP) {
    let shape = SHAPE.take();
    // SAFETY: the call's groups, as the host reads them.
    let host = unsafe { entries(count, groups) };
    if census::hold_on() {
        let title = is_title(SITE.get().min(SITES as u8 - 1)) || shape.is_some();
        // SAFETY: the call's groups.
        let globals = unsafe { only_globals(count, groups) };
        let (held, hold) = census::hold_barrier(this, title, globals.as_deref());
        record_held(this, &held);
        if hold {
            if auditing() {
                barrier_call(this, 0, host, shape);
            }
            return;
        }
    }
    let opened = barrier_marker(this, host, shape);
    if auditing() {
        barrier_call(this, 0, host, shape);
    }
    // SAFETY: the call as made.
    unsafe { (original_of(this).Barrier)(this, count, groups) };
    end(this, opened);
}

/// With either switch on: the method table of the host list `list`
/// (`crate::host::HostList`) is replaced if it is not yet.
pub(crate) fn watch(list: &ID3D12GraphicsCommandList) {
    if !on() {
        return;
    }
    static INSTALL: Mutex<()> = Mutex::new(());
    // SAFETY: an interface pointer points at its method table's address.
    let table = unsafe { *(list.as_raw() as *const usize) };
    let _one = INSTALL.lock().unwrap_or_else(|e| e.into_inner());
    // Replaced already when its entry is ours (not when the map knows the
    // address: a released list's table may be reused for a new list's).
    // SAFETY: the table holds at least the first interface's methods.
    if l0(unsafe { &*(table as *const Table) }).Close as usize == h_close as *const () as usize {
        return;
    }
    let free = find(table).filter(|_| REPLACED.load(Relaxed) < (SLOTS as u64) * 3 / 4);
    let Some(free) = free else {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("barrier audit / markers: more host list method tables than kept, a list's calls are not seen"));
        return;
    };
    // The table must be the newest interface's too, or the entries past the
    // first interface are not there.
    if list.cast::<ID3D12GraphicsCommandList7>().map(|l| l.as_raw() != list.as_raw()).unwrap_or(true) {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("barrier audit / markers: the host list's newest interface is another object, not installed"));
        return;
    }
    let words = size_of::<Table>() / size_of::<usize>();
    let copy: &'static mut [usize] = Box::leak(vec![0usize; words].into_boxed_slice());
    // SAFETY: the table holds the newest interface's methods (checked
    // above); it is copied, made writable, and its entries replaced one
    // pointer at a time, each by a function of the entry's own type. The
    // copy and the table's place are kept before any entry is replaced.
    unsafe {
        std::ptr::copy_nonoverlapping(table as *const usize, copy.as_mut_ptr(), words);
        ORIGINALS[free].store(copy.as_ptr() as usize, Release);
        if TABLES[free].swap(table, AcqRel) != table {
            REPLACED.fetch_add(1, Relaxed);
        }
        let _ = FIRST.compare_exchange(0, copy.as_ptr() as usize, AcqRel, Relaxed);
        std::sync::atomic::fence(SeqCst);
        let mut old = 0;
        if VirtualProtect(table as *const c_void, size_of::<Table>(), PAGE_READWRITE, &mut old) == 0 {
            tracing::warn!("barrier audit / markers: the host list's method table cannot be written, not installed");
            return;
        }
        let l7 = &mut *(table as *mut Table);
        l7.Barrier = h_barrier;
        l7.base__.DispatchMesh = h_dispatch_mesh;
        let l4 = &mut l7.base__.base__.base__;
        l4.BuildRaytracingAccelerationStructure = h_build;
        l4.CopyRaytracingAccelerationStructure = h_copy_structure;
        l4.DispatchRays = h_dispatch_rays;
        l4.SetPipelineState1 = h_set_pipeline1;
        if census::hold_on() {
            l4.EmitRaytracingAccelerationStructurePostbuildInfo = h_postbuild;
            l4.base__.base__.WriteBufferImmediate = h_write_immediate;
            l4.base__.base__.base__.ResolveSubresourceRegion = h_resolve_region;
            let l0 = &mut l4.base__.base__.base__.base__;
            l0.ResolveQueryData = h_resolve_query;
            l0.SetPredication = h_predication;
            l0.ExecuteBundle = h_bundle;
            l0.DiscardResource = h_discard;
        }
        let l0 = &mut l4.base__.base__.base__.base__;
        l0.Close = h_close;
        l0.Reset = h_reset;
        l0.SetPipelineState = h_set_pipeline;
        l0.DrawInstanced = h_draw;
        l0.DrawIndexedInstanced = h_draw_indexed;
        l0.Dispatch = h_dispatch;
        l0.CopyBufferRegion = h_copy_buffer;
        l0.CopyTextureRegion = h_copy_texture;
        l0.CopyResource = h_copy_resource;
        l0.ResolveSubresource = h_resolve;
        l0.ResourceBarrier = h_resource_barrier;
        l0.ClearDepthStencilView = h_clear_depth;
        l0.ClearRenderTargetView = h_clear_colour;
        l0.ClearUnorderedAccessViewUint = h_clear_uint;
        l0.ClearUnorderedAccessViewFloat = h_clear_float;
        l0.ExecuteIndirect = h_execute_indirect;
        VirtualProtect(table as *const c_void, size_of::<Table>(), old, &mut old);
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::info!(
            audit = auditing(),
            markers = markers(),
            "barrier audit / markers: host list calls are seen (the method table of each host list made from now on, \
             first {table:#x})"
        )
    });
}

// ---------------------------------------------------------------- report

fn per(v: u64, frames: f64) -> f64 {
    v as f64 / frames
}

/// The mean of a bucketed count (0, 1, 2-3 as 2.5, 4-15 as 9.5, 16+ as 24).
fn mean(buckets: &[u64; 5]) -> f64 {
    const MID: [f64; 5] = [0.0, 1.0, 2.5, 9.5, 24.0];
    let n: u64 = buckets.iter().sum();
    if n == 0 {
        return 0.0;
    }
    buckets.iter().zip(MID).map(|(&c, m)| c as f64 * m).sum::<f64>() / n as f64
}

fn take(c: &AtomicU64) -> u64 {
    c.swap(0, Relaxed)
}

/// With `CAIPI_BARRIER_AUDIT`, behind the frame line: the counts since the
/// last report, per frame.
pub(crate) fn report() {
    if !auditing() {
        return;
    }
    let frames = take(&FRAMES).max(1) as f64;
    let agg = std::mem::take(&mut *AGG.lock().unwrap_or_else(|e| e.into_inner()));
    let total: [u64; 2] = [agg.calls[0].iter().sum(), agg.calls[1].iter().sum()];
    let on_host: u64 = agg.on_host.iter().sum();
    let mut by_site: Vec<(u64, String)> = (0..SITES)
        .filter(|&s| agg.calls[0][s] + agg.calls[1][s] != 0)
        .map(|s| {
            let calls = agg.calls[0][s] + agg.calls[1][s];
            let after = &agg.after[s];
            let after_n: u64 = after.iter().sum::<u64>().max(1);
            (
                calls,
                format!(
                    "{} {:.1} ({:.1} on title lists, {:.1} back-to-back; title commands before {:.1}, after {:.1}, after \
                     none {:.0}% one {:.0}%)",
                    SITE_NAMES[s],
                    per(calls, frames),
                    per(agg.on_host[s], frames),
                    per(agg.back_to_back[s], frames),
                    mean(&agg.before[s]),
                    mean(after),
                    after[0] as f64 * 100.0 / after_n as f64,
                    after[1] as f64 * 100.0 / after_n as f64,
                ),
            )
        })
        .collect();
    by_site.sort_by(|a, b| b.0.cmp(&a.0));
    tracing::info!(
        "barrier audit (CAIPI_BARRIER_AUDIT), per frame over {frames:.0} frames: {:.1} barrier calls ({:.1} Barrier with {:.1} \
         global, {:.1} buffer and {:.1} texture entries; {:.1} ResourceBarrier), {:.1} on the title's host lists; by who \
         records them: {}",
        per(total[0] + total[1], frames),
        per(total[0], frames),
        per(agg.host_entries[0], frames),
        per(agg.host_entries[1], frames),
        per(agg.host_entries[2], frames),
        per(total[1], frames),
        per(on_host, frames),
        by_site.into_iter().map(|(_, t)| t).collect::<Vec<_>>().join("; "),
    );
    let heaviest = |pairs: HashMap<(u16, u16), u64>| {
        let all: u64 = pairs.values().sum();
        let mut pairs: Vec<((u16, u16), u64)> = pairs.into_iter().collect();
        pairs.sort_by(|a, b| b.1.cmp(&a.1));
        pairs
            .iter()
            .take(12)
            .map(|((b, a), n)| {
                format!("{}>{} {:.1} ({:.0}%)", class_name(*b), class_name(*a), per(*n, frames), *n as f64 * 100.0 / all.max(1) as f64)
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    tracing::info!(
        "barrier audit, the title's barrier calls per frame: {:.1} recorded, {:.1} recorded as nothing; the entries of its \
         barrier groups: {:.1} global (kept as ALL/COMMON), {:.1} buffer, {:.1} texture ({:.1} change a layout), {:.1} in \
         groups not read (kept as ALL/COMMON); calls with no buffer or texture entry {:.1}, with buffer entries {:.1}, \
         with texture entries {:.1}, naming ALL {:.1}; syncs before>after as the title states them, heaviest: {}; as the \
         layer records them: {}",
        per(agg.title_calls, frames),
        per(agg.title_nothing, frames),
        per(agg.entries[0], frames),
        per(agg.entries[1], frames),
        per(agg.entries[2], frames),
        per(agg.entries[3], frames),
        per(agg.entries[4], frames),
        per(agg.only_global, frames),
        per(agg.with_buffers, frames),
        per(agg.with_textures, frames),
        per(agg.naming_all, frames),
        heaviest(agg.pairs),
        heaviest(agg.host_pairs),
    );
    let titles: Vec<u64> = TITLE_COMMANDS.iter().map(take).collect();
    let title_sum: u64 = titles.iter().sum();
    let unknown: Vec<u64> = UNKNOWN.iter().map(take).collect();
    let known = take(&KNOWN);
    let segs = agg.segments.max(1) as f64;
    tracing::info!(
        "barrier audit, the title's work per frame: {:.0} commands ({:.0} dispatches, {:.0} indirect dispatches, {:.0} mesh, \
         {:.0} draws, {:.0} indirect draws); their pipelines read title memory by address {:.0}, pick buffers by a heap \
         index {:.0}, walk structures {:.0}, take table entries as slots {:.0}, none of these {:.0} ({:.0}%); {:.1} \
         stretches of title work between barriers on the title's lists, by title commands 1: {:.1}, 2-3: {:.1}, 4-15: {:.1}, \
         16+: {:.1}; one title command alone between two barriers: {:.1}; stretches whose commands all leave nothing \
         unknown: {:.0}%, nothing but slot tables: {:.0}%",
        per(title_sum, frames),
        per(titles[T_DISPATCH], frames),
        per(titles[T_INDIRECT_DISPATCH], frames),
        per(titles[T_MESH], frames),
        per(titles[T_DRAW], frames),
        per(titles[T_INDIRECT_DRAW], frames),
        per(unknown[0], frames),
        per(unknown[1], frames),
        per(unknown[2], frames),
        per(unknown[3], frames),
        per(known, frames),
        known as f64 * 100.0 / title_sum.max(1) as f64,
        per(agg.segments, frames),
        per(agg.by_commands[1], frames),
        per(agg.by_commands[2], frames),
        per(agg.by_commands[3], frames),
        per(agg.by_commands[4], frames),
        per(agg.serial, frames),
        (agg.segments - agg.unknown_segments) as f64 * 100.0 / segs,
        (agg.segments - agg.unknown_but_slots) as f64 * 100.0 / segs,
    );
    let ours: Vec<u64> = OUR_COMMANDS.iter().map(take).collect();
    let mut ours_text: Vec<(u64, String)> = ours
        .iter()
        .enumerate()
        .filter(|(_, n)| **n != 0)
        .map(|(s, &n)| (n, format!("{} {:.1}", SITE_NAMES[s], per(n, frames))))
        .collect();
    ours_text.sort_by(|a, b| b.0.cmp(&a.0));
    tracing::info!(
        "barrier audit, other work per frame: draws and dispatches of no title pipeline {:.1} ({}); copies {:.1}, clears {:.1}, \
         structure builds and copies {:.1}, ray dispatches {:.1}; host list method tables replaced so far {}",
        per(ours.iter().sum(), frames),
        ours_text.into_iter().map(|(_, t)| t).collect::<Vec<_>>().join(", "),
        per(take(&COPIES), frames),
        per(take(&CLEARS), frames),
        per(take(&BUILDS), frames),
        per(take(&RAYS), frames),
        REPLACED.load(Relaxed),
    );
    census::report(frames);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_are_read() {
        assert_eq!(marker_level(None), 0);
        assert_eq!(marker_level(Some("0")), 0);
        assert_eq!(marker_level(Some(" ")), 0);
        assert_eq!(marker_level(Some("1")), 1);
        assert_eq!(marker_level(Some("yes")), 1);
        assert_eq!(marker_level(Some("2")), 2);
        assert_eq!(marker_level(Some("all")), 2);
    }

    /// Tables a list's size apart (heap neighbours) spread over the map.
    #[test]
    fn tables_spread_over_the_map() {
        let base = 0x1e7_d9a1_1b68usize;
        let slots: std::collections::HashSet<usize> = (0..4096).map(|i| slot_of(base + i * 0x2400)).collect();
        assert!(slots.iter().all(|&s| s < SLOTS));
        assert!(slots.len() > 3900, "{} distinct slots of 4096", slots.len());
        // Not in the map: the free slot it would take.
        assert!(find(base).is_some_and(|i| TABLES[i].load(Relaxed) == 0));
    }

    #[test]
    fn buckets_and_means() {
        assert_eq!([0, 1, 2, 3, 4, 15, 16, 99].map(bucket), [0, 1, 2, 2, 3, 3, 4, 4]);
        assert_eq!(mean(&[0; 5]), 0.0);
        assert_eq!(mean(&[1, 1, 0, 0, 0]), 0.5);
    }

    #[test]
    fn syncs_go_by_class() {
        assert_eq!(class(0), 0);
        assert_eq!(class_name(class(0)), "none");
        assert_eq!(class_name(class(0x80)), "compute");
        assert_eq!(class_name(class(0x80 | 0x800)), "compute|indirect");
        assert_eq!(class_name(class(0x1)), "all");
        assert_eq!(class_name(class(0x10 | 0x40)), "graphics");
        assert_eq!(class_name(class(0x4_0000)), "other");
    }

    #[test]
    fn marker_texts_are_terminated() {
        let mut out = Vec::new();
        let name: Vec<u16> = "CS_X [abcd1234]".encode_utf16().collect();
        marker_text(&mut out, "dispatch", Some([5, 1, 1]), Some(&name));
        assert_eq!(out.last(), Some(&0));
        assert_eq!(String::from_utf16(&out[..out.len() - 1]).unwrap(), "dispatch 5x1x1 CS_X [abcd1234]");
        marker_text(&mut out, "barrier title", None, None);
        assert_eq!(String::from_utf16(&out[..out.len() - 1]).unwrap(), "barrier title");
    }

    #[test]
    fn a_stretch_of_one_command_between_barriers_is_serial() {
        let mut agg = Agg::default();
        let one = Seg { title: 1, ..Seg::default() };
        agg.stretch(true, one, Site::Title as u8, true);
        assert_eq!((agg.segments, agg.serial, agg.after[Site::Title as usize][1]), (1, 1, 1));
        // From the list's start, or to its end: not between two barriers.
        agg.stretch(true, one, LIST_START, true);
        agg.stretch(true, one, Site::Title as u8, false);
        assert_eq!((agg.segments, agg.serial), (3, 1));
        // Not the title's lists: only the barrier's after is counted.
        agg.stretch(false, one, Site::Rt as u8, true);
        assert_eq!((agg.segments, agg.after[Site::Rt as usize][1]), (3, 1));
    }

    #[test]
    fn shapes_are_summed() {
        let mut agg = Agg::default();
        agg.shape(Shape { globals: 2, before: 0x80, after: 0x80, ..Shape::default() });
        agg.shape(Shape { buffers: 1, textures: 1, layouts: 1, before: 0x1, after: 0x800, ..Shape::default() });
        assert_eq!(agg.entries, [2, 1, 1, 1, 0]);
        assert_eq!((agg.only_global, agg.with_buffers, agg.with_textures, agg.naming_all), (1, 1, 1, 1));
        assert_eq!(agg.pairs.get(&(C_COMPUTE, C_COMPUTE)), Some(&1));
    }
}
