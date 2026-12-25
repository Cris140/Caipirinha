//! Title barriers left out before delay-tolerant programs
//! (`CAIPI_BARRIER_RELAX`, off by default; a test of the flicker family).
//!
//! The barrier audit (run 2, 16/12) counted ~760 barrier calls of the
//! title's a frame on the 3090 at 1440p, 59% of them between shader stages,
//! 394 with a single command between two of them; each makes the card wait
//! for the work before it to end before the work after it starts. This
//! module lets a listed program's dispatch start while the work recorded
//! before the barrier the title put ahead of it still runs.
//!
//! **Leaving a barrier out is a race, not a read of last frame's data.** The
//! dispatch after it may read memory the work before it is still writing,
//! write memory that work still reads, or both: what it reads is part old
//! (whatever was there: last frame's values in a buffer kept from frame to
//! frame, anything at all in one another pass also uses) and part new, and
//! which part differs from frame to frame. Only a program whose result
//! stands such a mix for one frame (a filter or a gather over a cache that
//! is refreshed every frame anyway) may be listed; a wrong one shows as
//! flicker, black or white specks, or blocks of a wrong colour, and a
//! program whose output decides how much later work runs (counts, offsets,
//! bins, indirect arguments, lists of work) can make the card hang.
//!
//! What may be left out: a title call ([`hold`]) whose entries are all
//! buffer barriers (global ones on the host) between shader stages, with
//! unordered access before (the work before wrote) and shader access after
//! (unordered access, shader resource, constant buffer), that orders no
//! indirect argument (`crate::barriers::Global::orders_indirect`) and names
//! no texture. Never: a call with a texture entry (a layout change, or one
//! of a texture the host has no copy of), a global group of the title's
//! (kept as everything before and after), an entry with copy, depth,
//! target, indirect or ray-tracing structure syncs or accesses, no access
//! (aliasing), any barrier of the layer's own (waits, copies, clamps, twins,
//! ray-tracing builds, upscalers and frame generation: none comes here), or
//! one that names the buffer an indirect dispatch takes its arguments or
//! count from ([`before_dispatch`]).
//!
//! Such a call is held on its list instead of recorded, and decided at the
//! list's next command:
//! - a dispatch, direct or indirect, of a listed program ([`listed`]): left
//!   out, in mode 1 only where the list's last title dispatch was not of a
//!   listed program (the barrier that enters a listed pass), in mode 2 also
//!   between two listed dispatches;
//! - any other dispatch, a draw, a copy, a clear, a query, a value write or
//!   wait, another barrier, the list's close, a ray-tracing build or an
//!   upscaler's work ([`flush`]): recorded first, as the title made it.
//!
//! The title's state calls (pipeline, tables, constants, views, targets)
//! record no work on the host and leave a held call held: the decision sees
//! the program the dispatch runs, whichever order the title binds it in. A
//! held call is recorded later than it was asked, after state calls only;
//! with the switch off nothing is held, and every call is recorded at the
//! title's call as before.
//!
//! `CAIPI_BARRIER_RELAX_PROGRAMS`: the listed programs, comma-separated
//! 16-digit hashes (the logged shader hash: a compute program's first eight
//! bytes of BLAKE3), in place of [`DEFAULT_PROGRAMS`].
//!
//! Every report (the fps line) a line says how many calls a frame were
//! held and left out, and why the others were recorded after all.
//!
//! Not with `CAIPI_DEFER_LISTS=1` (the calls are translated by threads of
//! ours there): off, said once.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{LazyLock, Mutex, OnceLock};

use crate::barriers::Global;
use crate::host::HostList;
use crate::pipeline::host::HostPipeline;

/// The default listed programs: the spatial filters of the probe caches of the
/// indirect light, which read the cache another pass of the same filter (or the
/// pass that integrated it) has just written, every frame (GPU Trace 2 of
/// 16/12, a buffer barrier alone before each of their 5 dispatches a frame).
pub(crate) const DEFAULT_PROGRAMS: [u64; 2] = [
    // indirect_light_probes: CS_IrradianceCache_SpatialFilter_Separable
    // (three indirect dispatches a frame, each reading the one before).
    0x24da_8a76_ee9d_2bda,
    // indirect_diffuse_lighting: CS_ScreenProbes_ResponsivenessSpatialFilter
    // (two dispatches a frame after the radiance filter).
    0x51b2_cf55_e244_b3f5,
];

/// Extended program list for `CAIPI_BARRIER_RELAX_MORE=1`: census-verified
/// `free` barrier compute programs plus delay-tolerant temporal/spatial passes.
pub(crate) const EXTRA_PROGRAMS: [u64; 10] = [
    // Census-verified `free` barrier shaders (play-censo-1.log)
    0x8dd8_d739_047f_e557, // CS_GenerateShaderBinOffsets (5.0 free/f)
    0x969c_1cef_8b78_3b39, // CS_InstanceRotationFixup (5.0 free/f)
    0x570f_1473_f464_1b30, // CS_ClearShaderBins (4.0 free/f)
    0x4372_34b9_8c5d_2b7b, // CS_WriteOutDeepOceanTexture (3.0 free/f)
    0xf9ed_5334_3e37_1f47, // CS_ClearRayBins (2.0 free/f)
    0x731d_3da2_c35a_9194, // CS_InitDepthPyramid4x4 (2.0 free/f)
    // Delay-tolerant temporal/spatial filters
    0x34fb_51b8_a031_2e82, // CS_ScreenProbes_TemporalResolve
    0x7188_3e40_620a_567a, // CS_TemporalResolve2_Opaque
    0x8cb2_7ccf_2d50_c606, // CS_ScreenProbes_RadianceSpatialFilter
    0xcf7a_9d32_8289_d2a8, // CS_SkyRadianceCache_Camera_Gather
];
const ENTRY: u8 = 1;
const RUNS: u8 = 2;

/// D3D12_BARRIER_SYNC: VERTEX_SHADING, PIXEL_SHADING, COMPUTE_SHADING,
/// ALL_SHADING, NON_PIXEL_SHADING.
const SHADING: u32 = 0x8 | 0x10 | 0x80 | 0x1000 | 0x2000;
/// D3D12_BARRIER_ACCESS: UNORDERED_ACCESS, and the reads of shaders
/// (CONSTANT_BUFFER, SHADER_RESOURCE).
const UNORDERED: u32 = 0x10;
const SHADER_ACCESS: u32 = 0x2 | UNORDERED | 0x80;

/// The most entries and named buffers a held call has; a larger call is
/// recorded at once.
const MOST_GLOBALS: usize = 8;
const MOST_RANGES: usize = 16;

struct Config {
    mode: u8,
    /// The listed programs' hashes, sorted.
    programs: Vec<u64>,
}

fn config() -> Option<&'static Config> {
    static CONFIG: OnceLock<Option<Config>> = OnceLock::new();
    CONFIG.get_or_init(read_config).as_ref()
}

fn read_config() -> Option<Config> {
    let asked = std::env::var("CAIPI_BARRIER_RELAX").ok();
    let mode = parse_mode(asked.as_deref());
    if mode == 0 {
        if asked.is_some() {
            tracing::info!("barriers: none left out before delay-tolerant programs (CAIPI_BARRIER_RELAX off)");
        }
        return None;
    }
    let listed = std::env::var("CAIPI_BARRIER_RELAX_PROGRAMS").ok().filter(|v| !v.trim().is_empty());
    let programs = match listed.as_deref() {
        Some(text) => parse_programs(text, |word| {
            tracing::warn!("CAIPI_BARRIER_RELAX_PROGRAMS: {word:?} is not a 16-digit program hash; left out");
        }),
        None => {
            let mut programs = DEFAULT_PROGRAMS.to_vec();
            if caipi_core::switch::on("CAIPI_BARRIER_RELAX_MORE") {
                programs.extend_from_slice(&EXTRA_PROGRAMS);
            }
            programs.sort_unstable();
            programs.dedup();
            programs
        }
    };
    tracing::warn!(
        mode,
        programs = %programs.iter().map(|p| format!("{p:016x}")).collect::<Vec<_>>().join(","),
        "barriers: title barriers of buffers alone are left out before the dispatches of the listed programs \
         (CAIPI_BARRIER_RELAX: 1 the barrier entering a listed pass, 2 also those inside one). A race: flicker, specks \
         or blocks there are this switch's"
    );
    Some(Config { mode, programs })
}

/// `CAIPI_BARRIER_RELAX`'s scope: 0 off (unset, empty, `0`, `off`, `false`,
/// `no`), 1 (`1`, `on`, `true`, `yes`, `entry`), 2 (`2`, `runs`); any other
/// value is off, with a warning: the switch is a test, not a default.
fn parse_mode(value: Option<&str>) -> u8 {
    let Some(value) = value else { return 0 };
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "0" | "off" | "false" | "no" => 0,
        "1" | "on" | "true" | "yes" | "entry" => ENTRY,
        "2" | "runs" => RUNS,
        other => {
            tracing::warn!("CAIPI_BARRIER_RELAX: {other:?} is not 0, 1 or 2; off");
            0
        }
    }
}

/// The program hashes of `text` (commas, semicolons or blanks between them;
/// `0x` before one is allowed), sorted and without repeats; `refused` is
/// told each word that is not 16 hex digits.
fn parse_programs(text: &str, mut refused: impl FnMut(&str)) -> Vec<u64> {
    let mut programs = Vec::new();
    for word in text.split(|c: char| c == ',' || c == ';' || c.is_whitespace()).filter(|w| !w.is_empty()) {
        let digits = word.strip_prefix("0x").or_else(|| word.strip_prefix("0X")).unwrap_or(word);
        match (digits.len() == 16).then(|| u64::from_str_radix(digits, 16).ok()).flatten() {
            Some(hash) => programs.push(hash),
            None => refused(word),
        }
    }
    programs.sort_unstable();
    programs.dedup();
    programs
}

impl Config {
    /// Whether `p`'s program is listed (a compute pipeline's one stage).
    fn listed(&self, p: &HostPipeline) -> bool {
        p.compute
            && p.stages
                .first()
                .and_then(|s| u64::from_str_radix(&s.shader.hash, 16).ok())
                .is_some_and(|hash| self.programs.binary_search(&hash).is_ok())
    }
}

/// Whether the host entry `g` of a title call may be left out: between
/// shader stages, unordered access before (with shader reads, if any),
/// shader access after ([`SHADING`], [`SHADER_ACCESS`]).
fn relaxable(g: &Global) -> bool {
    let [before, after] = g.sync;
    let [from, to] = g.access;
    before != 0
        && before & !SHADING == 0
        && after != 0
        && after & !SHADING == 0
        && from & UNORDERED != 0
        && from & !SHADER_ACCESS == 0
        && to != 0
        && to & !SHADER_ACCESS == 0
}

/// Whether the ranges `a` and `b` (start, end) overlap.
fn overlap(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// A title call held on a list.
#[derive(Clone, Copy)]
struct Held {
    /// The list's recording it was held in (`HostList::id`).
    id: u64,
    globals: [Global; MOST_GLOBALS],
    globals_n: u8,
    /// The title addresses of the buffers it names (start, end).
    ranges: [(u64, u64); MOST_RANGES],
    ranges_n: u8,
    /// The list's last title dispatch before it was not of a listed program.
    entry: bool,
    /// What the call states, for the barrier audit (`crate::audit`).
    shape: Option<crate::audit::Shape>,
}

impl Held {
    fn globals(&self) -> &[Global] {
        &self.globals[..usize::from(self.globals_n)]
    }

    fn names(&self, range: (u64, u64)) -> bool {
        range.0 < range.1 && self.ranges[..usize::from(self.ranges_n)].iter().any(|&r| overlap(r, range))
    }
}

/// What a list in a slot has: a held call, and the recording whose last
/// title dispatch was of a listed program.
#[derive(Default)]
struct State {
    held: Option<Held>,
    listed: Option<u64>,
}

/// A list's place: the host list's address (0: free), taken and given back
/// by the thread that records the list (D3D12 lets one thread record a list
/// at a time), and what it has.
struct Slot {
    list: AtomicUsize,
    state: Mutex<State>,
}

/// The slots, a list's from its address up to [`PROBES`] on. Only lists
/// that have a call held or whose last title dispatch was listed have one;
/// a list that finds none free is not relaxed (counted).
const SLOTS: usize = 256;
const PROBES: usize = 16;
static TABLE: LazyLock<Box<[Slot]>> =
    LazyLock::new(|| (0..SLOTS).map(|_| Slot { list: AtomicUsize::new(0), state: Mutex::new(State::default()) }).collect());
/// Slots in use, and held calls, on every list: none, and a command looks
/// no further than this load.
static TRACKED: AtomicUsize = AtomicUsize::new(0);
static PENDING: AtomicUsize = AtomicUsize::new(0);

fn home(list: usize) -> usize {
    ((list as u64 >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - SLOTS.trailing_zeros())) as usize
}

/// The slot of the host list at `list`; with `take`, one taken for it if it
/// has none.
fn find(list: usize, take: bool) -> Option<&'static Slot> {
    let table = &**TABLE;
    let at = home(list);
    let mut probe = (0..PROBES).map(|i| &table[(at + i) % SLOTS]);
    if let Some(slot) = probe.clone().find(|s| s.list.load(Acquire) == list) {
        return Some(slot);
    }
    if !take {
        return None;
    }
    match probe.find(|s| s.list.compare_exchange(0, list, AcqRel, Relaxed).is_ok()) {
        Some(slot) => {
            TRACKED.fetch_add(1, Relaxed);
            Some(slot)
        }
        None => {
            NO_SLOT.fetch_add(1, Relaxed);
            None
        }
    }
}

/// `slot`'s list has nothing left in it: the slot is given back.
fn give_back(slot: &Slot, state: std::sync::MutexGuard<'_, State>) {
    if state.held.is_none() && state.listed.is_none() {
        drop(state);
        slot.list.store(0, Release);
        TRACKED.fetch_sub(1, Relaxed);
    }
}

fn locked(slot: &Slot) -> std::sync::MutexGuard<'_, State> {
    slot.state.lock().unwrap_or_else(|e| e.into_inner())
}

// Counts for the report, since the last one.
static CALLS: AtomicU64 = AtomicU64::new(0);
static HELD: AtomicU64 = AtomicU64::new(0);
static LEFT_ENTRY: AtomicU64 = AtomicU64::new(0);
static LEFT_INSIDE: AtomicU64 = AtomicU64::new(0);
static KEPT_WORK: AtomicU64 = AtomicU64::new(0);
static KEPT_OTHER: AtomicU64 = AtomicU64::new(0);
static KEPT_INSIDE: AtomicU64 = AtomicU64::new(0);
static KEPT_ARGUMENTS: AtomicU64 = AtomicU64::new(0);
// So far.
static NO_SLOT: AtomicU64 = AtomicU64::new(0);
static LOST: AtomicU64 = AtomicU64::new(0);

/// The title's call `(count, groups)` on `list`, read into the host entries
/// `kept` (`crate::barriers::title_groups`; `no_textures`: the call has no
/// texture entry left for the host), stating `shape` for the audit: held
/// on the list if it may be left out (the module's notes), else not.
/// Whether it was held: if not, the caller records it now.
pub(crate) fn hold(
    list: &HostList,
    no_textures: bool,
    kept: &[Global],
    orders_indirect: bool,
    (count, groups): (u32, *const u8),
    shape: Option<crate::audit::Shape>,
) -> bool {
    if config().is_none() {
        return false;
    }
    CALLS.fetch_add(1, Relaxed);
    if !no_textures || orders_indirect || kept.is_empty() || kept.len() > MOST_GLOBALS || !kept.iter().all(relaxable) {
        return false;
    }
    let mut held = Held {
        id: list.id(),
        globals: [crate::barriers::FULL; MOST_GLOBALS],
        globals_n: kept.len() as u8,
        ranges: [(0, 0); MOST_RANGES],
        ranges_n: 0,
        entry: true,
        shape,
    };
    held.globals[..kept.len()].copy_from_slice(kept);
    // The buffers it names, as title addresses: a call naming anything else,
    // more buffers than a held call keeps, or a buffer with no memory, is
    // recorded now.
    let mut known = true;
    let buffers_only = crate::barriers::named_buffers(count, groups, |resource, offset, size| {
        let range = crate::resource::buffer_bytes(resource as crate::object::This).map(|(at, width)| {
            let start = (at as u64).saturating_add(offset.min(width));
            (start, start.saturating_add(size.min(width - offset.min(width))))
        });
        match range {
            Some(range) if usize::from(held.ranges_n) < MOST_RANGES => {
                held.ranges[usize::from(held.ranges_n)] = range;
                held.ranges_n += 1;
            }
            _ => known = false,
        }
    });
    if !(buffers_only && known) {
        return false;
    }
    let Some(slot) = find(std::ptr::from_ref(list) as usize, true) else { return false };
    let mut state = locked(slot);
    // (The list's calls record what is held first: none is left here.)
    if let Some(earlier) = state.held.take() {
        PENDING.fetch_sub(1, Relaxed);
        resolve(list, &earlier, Kept::Work);
    }
    held.entry = state.listed != Some(held.id);
    state.held = Some(held);
    PENDING.fetch_add(1, Relaxed);
    HELD.fetch_add(1, Relaxed);
    true
}

/// Why a held call was recorded after all.
#[derive(Clone, Copy)]
enum Kept {
    /// Work other than a dispatch came first.
    Work,
    /// A dispatch of a program not listed.
    Other,
    /// Mode 1: a listed dispatch after a listed dispatch.
    Inside,
    /// It names the buffer of an indirect dispatch's arguments or count.
    Arguments,
}

/// The held call `held` recorded on `list` (`why`), as the title's.
fn resolve(list: &HostList, held: &Held, why: Kept) {
    if held.id != list.id() {
        // Held in a recording the list has been reset from (never expected:
        // its close records it): nothing to record it into.
        LOST.fetch_add(1, Relaxed);
        return;
    }
    let counter = match why {
        Kept::Work => &KEPT_WORK,
        Kept::Other => &KEPT_OTHER,
        Kept::Inside => &KEPT_INSIDE,
        Kept::Arguments => &KEPT_ARGUMENTS,
    };
    counter.fetch_add(1, Relaxed);
    let _site = crate::audit::Scope::new(crate::audit::Site::Title);
    crate::audit::title_shape(held.shape);
    crate::indirect::rects_stale(list);
    crate::barriers::record(&list.list7, held.globals(), &[]);
    crate::audit::title_shape(None);
}

/// Work other than a title dispatch is about to be recorded on `list`: a
/// call held there is recorded first. One load where none is held anywhere
/// (always, with the switch off).
#[inline]
pub(crate) fn flush(list: &HostList) {
    // (A copy into a depth texture's twin that waited for this command; one load.)
    crate::twinsync::settle(list);
    if PENDING.load(Relaxed) == 0 {
        return;
    }
    flush_held(list);
}

fn flush_held(list: &HostList) {
    let Some(slot) = find(std::ptr::from_ref(list) as usize, false) else { return };
    let mut state = locked(slot);
    if let Some(held) = state.held.take() {
        PENDING.fetch_sub(1, Relaxed);
        resolve(list, &held, Kept::Work);
    }
    give_back(slot, state);
}

/// A title dispatch of `p` is about to be recorded on `list`, everything it
/// binds set; `indirect`: the title address ranges (start, end) its
/// arguments and count are read from. A call held there is left out if `p`
/// is listed and the mode allows it here, and it names neither range; else
/// recorded first.
pub(crate) fn before_dispatch(list: &HostList, p: &HostPipeline, indirect: Option<[(u64, u64); 2]>) {
    let Some(config) = config() else { return };
    let listed = config.listed(p);
    // A listed dispatch is noted on its list (whether a call held after it
    // enters a listed pass); another has nothing to do where no call is
    // held and no list noted.
    if !listed && PENDING.load(Relaxed) == 0 && TRACKED.load(Relaxed) == 0 {
        return;
    }
    let Some(slot) = find(std::ptr::from_ref(list) as usize, listed) else { return };
    let mut state = locked(slot);
    if let Some(held) = state.held.take() {
        PENDING.fetch_sub(1, Relaxed);
        let named = indirect.is_some_and(|ranges| ranges.iter().any(|&r| held.names(r)));
        if !listed {
            resolve(list, &held, Kept::Other);
        } else if config.mode == ENTRY && !held.entry {
            resolve(list, &held, Kept::Inside);
        } else if named {
            resolve(list, &held, Kept::Arguments);
        } else if held.id != list.id() {
            LOST.fetch_add(1, Relaxed);
        } else {
            // Left out: the dispatch may start while the work before the
            // call still runs (the module's notes).
            (if held.entry { &LEFT_ENTRY } else { &LEFT_INSIDE }).fetch_add(1, Relaxed);
            if let Some(shape) = held.shape {
                crate::audit::title_nothing(shape);
            }
        }
    }
    state.listed = listed.then(|| list.id());
    give_back(slot, state);
}

/// Each report (`frames` since the last): what was held and left out, per
/// frame.
pub(crate) fn line(frames: f64) {
    let Some(config) = config() else { return };
    if frames <= 0.0 {
        return;
    }
    let per = |c: &AtomicU64| c.swap(0, Relaxed) as f64 / frames;
    let (calls, held, entry, inside) = (per(&CALLS), per(&HELD), per(&LEFT_ENTRY), per(&LEFT_INSIDE));
    let (work, other, kept_inside, arguments) = (per(&KEPT_WORK), per(&KEPT_OTHER), per(&KEPT_INSIDE), per(&KEPT_ARGUMENTS));
    tracing::info!(
        "barrier relax (CAIPI_BARRIER_RELAX={}, {} programs), per frame: {calls:.1} title barrier calls, {held:.1} held for \
         the next command, {:.1} left out before listed programs ({entry:.1} entering a listed pass, {inside:.1} inside \
         one); recorded after all: {work:.1} before other work, {other:.1} before other dispatches, {kept_inside:.1} \
         inside a listed pass (mode 1), {arguments:.1} naming an indirect dispatch's arguments; so far {} lists found \
         no slot, {} held calls lost",
        config.mode,
        config.programs.len(),
        entry + inside,
        NO_SLOT.load(Relaxed),
        LOST.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_words() {
        assert_eq!(parse_mode(None), 0);
        for off in ["", " ", "0", "off", "OFF", "false", "no", "0 "] {
            assert_eq!(parse_mode(Some(off)), 0, "{off:?}");
        }
        for one in ["1", "on", "true", "yes", "entry", " 1\r"] {
            assert_eq!(parse_mode(Some(one)), ENTRY, "{one:?}");
        }
        for two in ["2", "runs", "RUNS"] {
            assert_eq!(parse_mode(Some(two)), RUNS, "{two:?}");
        }
        assert_eq!(parse_mode(Some("3")), 0);
        assert_eq!(parse_mode(Some("all")), 0);
    }

    #[test]
    fn program_lists() {
        let mut refused = Vec::new();
        let programs = parse_programs(
            "51b2cf55e244b3f5, 0x24DA8A76EE9D2BDA;51b2cf55e244b3f5 24da8a76 zz 24da8a76ee9d2bda00",
            |w| refused.push(w.to_owned()),
        );
        assert_eq!(programs, vec![0x24da_8a76_ee9d_2bda, 0x51b2_cf55_e244_b3f5]);
        assert_eq!(refused, ["24da8a76", "zz", "24da8a76ee9d2bda00"]);
        assert!(parse_programs(" , ", |_| panic!("nothing to refuse")).is_empty());
        let mut default = DEFAULT_PROGRAMS.to_vec();
        default.sort_unstable();
        assert_eq!(parse_programs("24da8a76ee9d2bda,51b2cf55e244b3f5", |_| {}), default);
    }

    fn g(sync: [u32; 2], access: [u32; 2]) -> Global {
        Global { sync, access }
    }

    #[test]
    fn what_may_be_left_out() {
        const ALL_SHADING: u32 = 0x1000;
        const COMPUTE: u32 = 0x80;
        const SRV: u32 = 0x80;
        // Buffer writes before shader reads or writes, between shader stages.
        assert!(relaxable(&g([ALL_SHADING, ALL_SHADING], [UNORDERED, SRV])));
        assert!(relaxable(&g([COMPUTE, ALL_SHADING], [UNORDERED, UNORDERED])));
        assert!(relaxable(&g([ALL_SHADING, COMPUTE], [UNORDERED | SRV, SRV | 0x2])));
        // Reads before (nothing written), any access, no access (aliasing).
        assert!(!relaxable(&g([ALL_SHADING, ALL_SHADING], [SRV, UNORDERED])));
        assert!(!relaxable(&g([ALL_SHADING, ALL_SHADING], [0, 0])));
        assert!(!relaxable(&g([ALL_SHADING, ALL_SHADING], [0x8000_0000, UNORDERED])));
        assert!(!relaxable(&g([ALL_SHADING, ALL_SHADING], [UNORDERED, 0x8000_0000])));
        // Indirect arguments, copies, vertex or index input, ray-tracing structures after.
        assert!(!relaxable(&g([ALL_SHADING, ALL_SHADING | 0x800], [UNORDERED, SRV | 0x200])));
        assert!(!relaxable(&g([ALL_SHADING, ALL_SHADING], [UNORDERED, SRV | 0x200])));
        assert!(!relaxable(&g([ALL_SHADING, 0x200], [UNORDERED, 0x800])));
        assert!(!relaxable(&g([ALL_SHADING, ALL_SHADING], [UNORDERED, 0x1])));
        assert!(!relaxable(&g([ALL_SHADING, ALL_SHADING], [UNORDERED, 0x4000])));
        // Everything (the title's global groups, unknown values), no sync, a split.
        assert!(!relaxable(&crate::barriers::FULL));
        assert!(!relaxable(&g([0, ALL_SHADING], [UNORDERED, SRV])));
        assert!(!relaxable(&g([ALL_SHADING, 0x8000_0000], [UNORDERED, SRV])));
        // Copies, depth or targets before.
        assert!(!relaxable(&g([0x200, ALL_SHADING], [UNORDERED, SRV])));
        assert!(!relaxable(&g([ALL_SHADING | 0x40, ALL_SHADING], [UNORDERED | 0x8, SRV])));
    }

    #[test]
    fn named_ranges() {
        let mut held = Held {
            id: 1,
            globals: [crate::barriers::FULL; MOST_GLOBALS],
            globals_n: 0,
            ranges: [(0, 0); MOST_RANGES],
            ranges_n: 2,
            entry: true,
            shape: None,
        };
        held.ranges[0] = (0x1000, 0x2000);
        held.ranges[1] = (0x8000, 0x8010);
        assert!(held.names((0x1ff0, 0x2000)));
        assert!(held.names((0x0, 0x1001)));
        assert!(held.names((0x8008, 0x800c)));
        assert!(!held.names((0x2000, 0x2010)));
        assert!(!held.names((0x0, 0x1000)));
        // An indirect dispatch without a count names no range for it.
        assert!(!held.names((0, 0)));
        assert!(!held.names((0x1800, 0x1800)));
    }

    #[test]
    fn slots_are_found_and_given_back() {
        // Addresses no host list has (the test touches no list).
        let lists = [0x10usize, 0x10 + (SLOTS << 4), 0x7_0000];
        let taken: Vec<_> = lists.iter().map(|&l| find(l, true).expect("a slot") as *const Slot).collect();
        assert_ne!(taken[0], taken[1], "two lists get two slots");
        for (&l, &s) in lists.iter().zip(&taken) {
            assert_eq!(find(l, false).map(|s| s as *const Slot), Some(s));
            let slot = find(l, false).unwrap();
            give_back(slot, locked(slot));
            assert!(find(l, false).is_none());
        }
    }
}
