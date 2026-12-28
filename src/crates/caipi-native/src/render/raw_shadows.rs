//! Raw sun & lamp shadows for DLSS Ray Reconstruction in the PC native renderer (`CAIPI_RAW_SHADOWS`).
//!
//! Mirrors `caipi-gpu::raw_shadows` (`NEAT v0.2.0` / `Tequila v0.5.0`): while DLSS Ray Reconstruction
//! is active (`outside().raw_shadows_cleans()`), sun and lamp shadow chains substitute the compact
//! raw DXIL programs from `shader-replace*/raw/` and skip redundant console blur/dilate passes so
//! Ray Reconstruction denoises raw 1-spp shadow rays directly instead of double-denoising.
//!
//! Whenever Ray Reconstruction is inactive or falls back to DLSS SR (menus, fades, loading screens),
//! chains run the normal game pipelines and blurs automatically.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use super::bindings::Bindings;
use super::desc::Stage;
use super::pipelines::{Made, Pipelines};
use super::plan::Source;

/// What `CAIPI_RAW_SHADOWS` asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Off,
    Sun,
    Both,
}

impl Mode {
    fn of(value: Option<&str>) -> Mode {
        match value.map(str::trim) {
            None => Mode::Off,
            Some(v)
                if v.is_empty()
                    || v == "0"
                    || ["off", "false", "no"].iter().any(|w| v.eq_ignore_ascii_case(w)) =>
            {
                Mode::Off
            }
            Some(v) if v.eq_ignore_ascii_case("sun") => Mode::Sun,
            Some(_) => Mode::Both,
        }
    }

    fn covers(self, group: Group) -> bool {
        match self {
            Mode::Off => false,
            Mode::Sun => group == Group::Sun,
            Mode::Both => true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Group {
    Sun = 0,
    Lamps = 1,
}

impl Group {
    const ALL: [Group; 2] = [Group::Sun, Group::Lamps];

    fn name(self) -> &'static str {
        match self {
            Group::Sun => "sun shadows",
            Group::Lamps => "lamp shadows",
        }
    }

    fn programs(self) -> &'static [(u64, Part)] {
        match self {
            Group::Sun => &SUN,
            Group::Lamps => &LAMPS,
        }
    }

    fn extras(self) -> &'static [(u64, Part)] {
        match self {
            Group::Sun => &SUN_EXTRA,
            Group::Lamps => &LAMPS_EXTRA,
        }
    }

    fn run(self) -> &'static Run {
        &RUN[self as usize]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Part {
    Trace,
    Packed,
    Skip,
    First,
    SkipLast,
    Last,
    SkipAfter,
}

impl Part {
    fn skippable(self) -> bool {
        matches!(self, Part::Skip | Part::SkipLast | Part::SkipAfter)
    }

    fn of(hash: u64) -> Option<(Group, Part, u8)> {
        Group::ALL.into_iter().find_map(|group| {
            if let Some(at) = group.programs().iter().position(|&(h, _)| h == hash) {
                return Some((group, group.programs()[at].1, 1 << at));
            }
            group
                .extras()
                .iter()
                .find(|&&(h, _)| h == hash)
                .map(|&(_, part)| (group, part, 0))
        })
    }
}

/// Sun raw-compiled programs (3 traces + 2 SSS-only bilateral blurs).
const SUN: [(u64, Part); 5] = [
    (0xffd9_788b_a9fe_c033, Part::Trace),
    (0x693d_1d78_7d4a_22eb, Part::Trace),
    (0x7ec1_22fc_9eed_f367, Part::Trace),
    (0xc256_ba4a_5ae0_7ebe, Part::First),
    (0x58ea_f4a1_7110_2e0a, Part::Last),
];
const SUN_BLURS: u8 = (1 << 3) | (1 << 4);
const SUN_EXTRA: [(u64, Part); 1] = [
    (0x7f28_08ba_4a8c_e8ad, Part::Skip), // 3x blur radius dilate
];

/// Lamp raw-compiled programs (4 traces + 2 blurs).
const LAMPS: [(u64, Part); 6] = [
    (0x96cc_b14e_f981_fd85, Part::Trace),
    (0x0e64_f14f_ae06_0d04, Part::Trace),
    (0x002e_93a6_cc2a_a355, Part::Trace),
    (0xdbdb_f362_9872_7135, Part::Trace),
    (0xb1eb_5db3_61c1_0621, Part::SkipLast),
    (0xc078_2359_1d4c_66c0, Part::Last),
];
const LAMPS_EXTRA: [(u64, Part); 5] = [
    (0x07c9_3bfb_77fe_cebb, Part::Packed),
    (0x2818_f3c9_10f7_4e70, Part::Skip),
    (0x0354_6d9c_50d8_2518, Part::Skip),
    (0x2f01_0181_4913_d7df, Part::Skip),
    (0x16a2_99aa_a23d_8bfb, Part::SkipAfter),
];

fn sun_leaf_shadows() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("CAIPI_SUN_LEAF_SHADOWS").ok().as_deref().map(str::trim),
            Some(v) if v == "0" || v.eq_ignore_ascii_case("off")
        )
    })
}

struct Config {
    mode: Mode,
    /// Loaded raw DXIL bytecodes for each usable hash.
    dxils: HashMap<u64, Arc<[u8]>>,
    /// Which groups have every required raw `.compute.dxil` present.
    ready: [bool; 2],
}

static CONFIG: OnceLock<Config> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(false);

fn find_raw_dir() -> Option<PathBuf> {
    if let Ok(base) = std::env::var("CAIPI_SHADER_REPLACE") {
        let base = base.trim();
        if !base.is_empty() {
            // Support semicolon-separated folders (first one with `raw/`).
            for part in base.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                let candidate = Path::new(part).join("raw");
                if candidate.is_dir() {
                    return Some(candidate);
                }
            }
        }
    }
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let preferred = exe_dir.join("shader-replace-lote36").join("raw");
    if preferred.is_dir() {
        return Some(preferred);
    }
    // Fallback: pick the lexicographically last `shader-replace*/raw` beside caipi.exe.
    let mut found: Vec<PathBuf> = std::fs::read_dir(&exe_dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.to_ascii_lowercase().starts_with("shader-replace"))
        })
        .map(|p| p.join("raw"))
        .filter(|p| p.is_dir())
        .collect();
    found.sort();
    found.pop()
}

fn load_config() -> Config {
    let mode = Mode::of(std::env::var("CAIPI_RAW_SHADOWS").ok().as_deref());
    if mode == Mode::Off {
        return Config { mode, dxils: HashMap::new(), ready: [false, false] };
    }
    let Some(dir) = find_raw_dir() else {
        tracing::warn!("PC renderer: CAIPI_RAW_SHADOWS requested but no shader-replace*/raw folder was found");
        return Config { mode: Mode::Off, dxils: HashMap::new(), ready: [false, false] };
    };
    let mut dxils = HashMap::new();
    let mut ready = [false, false];
    for group in Group::ALL {
        if !mode.covers(group) {
            continue;
        }
        let mut all_ok = true;
        for &(hash, _) in group.programs() {
            let path = dir.join(format!("{hash:016x}.compute.dxil"));
            match std::fs::read(&path) {
                Ok(bytes) if !bytes.is_empty() => {
                    dxils.insert(hash, Arc::<[u8]>::from(bytes));
                }
                Ok(_) => {
                    tracing::warn!(hash = %format!("{hash:016x}"), "PC renderer: raw shadow file is empty");
                    all_ok = false;
                }
                Err(e) => {
                    tracing::warn!(hash = %format!("{hash:016x}"), error = %e, "PC renderer: raw shadow file missing");
                    all_ok = false;
                }
            }
        }
        ready[group as usize] = all_ok;
    }
    if ready[0] || ready[1] {
        ENABLED.store(true, Release);
        tracing::info!(
            ?mode,
            sun = ready[0],
            lamps = ready[1],
            sun_leaf = sun_leaf_shadows(),
            dir = %dir.display(),
            "PC renderer: raw shadows for Ray Reconstruction ready (CAIPI_RAW_SHADOWS)"
        );
    }
    Config { mode, dxils, ready }
}

/// Initializes raw shadow configuration once at native renderer startup.
pub(crate) fn init() {
    let _ = CONFIG.get_or_init(load_config);
}

#[inline(always)]
pub(crate) fn enabled() -> bool {
    ENABLED.load(Relaxed)
}

/// Fast one-byte classification stored on `programs::Program` (0 = not a shadow chain shader).
pub(crate) fn classify(compute: Option<u64>) -> u8 {
    let Some(hash) = compute else { return 0 };
    if Part::of(hash).is_some() { 1 } else { 0 }
}

// ---- Per-group async pipeline compilation state ----

const AS_BEFORE: u8 = 1;
const RAW: u8 = 2;
const RAW_PACKED: u8 = 3;

struct Run {
    made: AtomicU8,
    pending: AtomicU32,
    refused: AtomicBool,
    last: AtomicU8,
    blur_skip: AtomicU8,
    changes: AtomicU64,
}

impl Run {
    const fn new() -> Self {
        Self {
            made: AtomicU8::new(0),
            pending: AtomicU32::new(0),
            refused: AtomicBool::new(false),
            last: AtomicU8::new(0),
            blur_skip: AtomicU8::new(0),
            changes: AtomicU64::new(0),
        }
    }

    fn encode(raw: bool, skip_post: bool) -> u8 {
        match (raw, skip_post) {
            (false, _) => AS_BEFORE,
            (true, true) => RAW,
            (true, false) => RAW_PACKED,
        }
    }

    fn decode(code: u8) -> (bool, bool) {
        match code {
            RAW => (true, true),
            RAW_PACKED => (true, false),
            _ => (false, false),
        }
    }

    fn pin_blur(&self, raw: bool, skip_post: bool) {
        self.blur_skip.store(Self::encode(raw, skip_post), Release);
    }

    fn clear_blur(&self) {
        self.blur_skip.store(0, Release);
    }

    fn last_for(&self, part: Part) -> (bool, bool) {
        if part == Part::Last {
            let pinned = self.blur_skip.load(Acquire);
            if pinned != 0 {
                return Self::decode(pinned);
            }
        }
        Self::decode(self.last.load(Relaxed))
    }

    fn record_build(&self, bit: u8, ok: bool) {
        if ok {
            self.made.fetch_or(bit, Release);
        } else {
            self.refused.store(true, Release);
        }
    }

    fn allowed(&self, group: Group) -> bool {
        if self.refused.load(Acquire) || self.pending.load(Acquire) != 0 {
            return false;
        }
        let made = self.made.load(Acquire);
        match group {
            Group::Sun => made & SUN_BLURS == SUN_BLURS,
            Group::Lamps => true,
        }
    }
}

static RUN: [Run; 2] = [Run::new(), Run::new()];

enum Built {
    Pending,
    Ready(Arc<Made>),
    Failed,
}

static BUILT: LazyLock<Mutex<HashMap<u64, Built>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static BUILT_STARTED: AtomicBool = AtomicBool::new(false);

fn blur_bindings() -> Bindings {
    Bindings {
        stage: Stage::Compute,
        words: vec![
            (4, Source::Table { slot: 0, packed: false }),
            (5, Source::Table { slot: 1, packed: false }),
            (7, Source::FirstGroupX),
        ],
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        system: true,
        cbvs: Vec::new(),
        raw_srvs: Vec::new(),
        structures: Vec::new(),
        srvs: Vec::new(),
        bundle: 0,
        uavs: Vec::new(),
        samplers: Vec::new(),
        halves: Vec::new(),
        slot_entries: Vec::new(),
    }
}

fn trace_bindings(base: &Bindings, is_sun_trace: bool) -> Bindings {
    let mut b = base.clone();
    // Ensure table words use unpacked view slots (shifts in t253), as raw HLSL expects.
    for (_, src) in &mut b.words {
        if let Source::Table { packed, .. } = src {
            *packed = false;
        }
    }
    if is_sun_trace {
        let leaf_src = if sun_leaf_shadows() { Source::One } else { Source::Zero };
        if let Some((_, src)) = b.words.iter_mut().find(|(idx, _)| *idx == 0) {
            *src = leaf_src;
        } else {
            b.words.push((0, leaf_src));
        }
    }
    b
}

/// Ensures raw PSOs for all ready groups have begun compiling once RR first activates.
fn ensure_built(pipelines: &Pipelines, group: Group, hash: u64, part: Part, bit: u8) -> Option<Arc<Made>> {
    if bit == 0 {
        return None;
    }
    let cfg = CONFIG.get()?;
    if !cfg.ready[group as usize] {
        return None;
    }
    let mut map = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    match map.get(&hash) {
        Some(Built::Ready(m)) => return Some(m.clone()),
        Some(Built::Pending | Built::Failed) => return None,
        None => {}
    }
    let Some(dxil) = cfg.dxils.get(&hash).cloned() else {
        map.insert(hash, Built::Failed);
        group.run().record_build(bit, false);
        return None;
    };
    let is_blur = matches!(part, Part::First | Part::Last | Part::SkipLast);
    let bindings = if is_blur {
        blur_bindings()
    } else {
        let Some(base) = pipelines.pack_bindings(hash) else {
            tracing::warn!(hash = %format!("{hash:016x}"), "PC renderer: raw shadow hash missing from render.pack");
            map.insert(hash, Built::Failed);
            group.run().record_build(bit, false);
            return None;
        };
        trace_bindings(&base, group == Group::Sun && part == Part::Trace)
    };
    map.insert(hash, Built::Pending);
    drop(map);

    let run = group.run();
    run.pending.fetch_add(1, AcqRel);
    let result = pipelines.make_raw_compute(hash, &dxil, bindings);
    let mut map = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    match result {
        Ok(made) => {
            map.insert(hash, Built::Ready(made.clone()));
            run.record_build(bit, true);
            run.pending.fetch_sub(1, AcqRel);
            if !BUILT_STARTED.swap(true, Relaxed) {
                tracing::info!("PC renderer: raw shadow pipelines active for Ray Reconstruction");
            }
            tracing::info!(hash = %format!("{hash:016x}"), group = group.name(), "PC renderer: raw shadow pipeline made");
            Some(made)
        }
        Err(why) => {
            map.insert(hash, Built::Failed);
            run.record_build(bit, false);
            run.pending.fetch_sub(1, AcqRel);
            tracing::warn!(hash = %format!("{hash:016x}"), group = group.name(), why, "PC renderer: raw shadow pipeline refused; group stays normal");
            None
        }
    }
}

// ---- Per-recorder shadow chain state machine ----

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
enum Chain {
    #[default]
    Idle,
    Active {
        raw: bool,
        skip_post: bool,
    },
    Over {
        raw: bool,
        skip_post: bool,
    },
}

pub(crate) enum Action {
    Normal,
    Raw(Arc<Made>),
    Skip,
}

#[derive(Default)]
pub(crate) struct Chains {
    sun: Chain,
    lamps: Chain,
}

impl Chains {
    pub(crate) fn reset(&mut self) {
        self.sun = Chain::Idle;
        self.lamps = Chain::Idle;
    }

    fn chain_mut(&mut self, group: Group) -> &mut Chain {
        match group {
            Group::Sun => &mut self.sun,
            Group::Lamps => &mut self.lamps,
        }
    }

    /// Decides whether compute dispatch `hash` runs normally, uses its raw pipeline, or is skipped.
    pub(crate) fn decide(&mut self, hash: u64, pipelines: &Pipelines, rr_cleans: bool) -> Action {
        let Some(cfg) = CONFIG.get() else { return Action::Normal };
        let Some((group, part, bit)) = Part::of(hash) else { return Action::Normal };
        if !cfg.mode.covers(group) || !cfg.ready[group as usize] {
            return Action::Normal;
        }
        // Only start compiling raw PSOs once RR is actually active (zero cost when RR is off).
        let raw_pso = if rr_cleans || BUILT_STARTED.load(Relaxed) {
            ensure_built(pipelines, group, hash, part, bit)
        } else {
            None
        };
        let run = group.run();
        let chain = self.chain_mut(group);

        let (raw, skip_post) = match part {
            Part::Trace => match *chain {
                Chain::Active { raw, skip_post } => (raw, skip_post),
                Chain::Idle | Chain::Over { .. } => {
                    let raw = rr_cleans && run.allowed(group);
                    let skip_post = raw;
                    *chain = Chain::Active { raw, skip_post };
                    let encoded = Run::encode(raw, skip_post);
                    let prev = run.last.swap(encoded, Relaxed);
                    if prev != 0 && (prev != AS_BEFORE) != raw {
                        let n = run.changes.fetch_add(1, Relaxed) + 1;
                        if n <= 6 || n.is_multiple_of(100) {
                            tracing::info!(
                                group = group.name(),
                                raw,
                                changes = n,
                                "PC renderer: raw shadows switched mode"
                            );
                        }
                    }
                    (raw, skip_post)
                }
            },
            Part::Packed => {
                match *chain {
                    Chain::Active { raw, .. } => {
                        *chain = Chain::Active { raw, skip_post: false };
                    }
                    Chain::Idle | Chain::Over { .. } => {
                        let raw = rr_cleans && run.allowed(group);
                        *chain = Chain::Active { raw, skip_post: false };
                        run.last.store(Run::encode(raw, false), Relaxed);
                    }
                }
                return Action::Normal;
            }
            Part::Skip => match *chain {
                Chain::Active { raw, skip_post } => (raw, skip_post),
                Chain::Idle | Chain::Over { .. } => run.last_for(part),
            },
            Part::First => {
                let (raw, skip_post) = match *chain {
                    Chain::Active { raw, skip_post } => (raw, skip_post),
                    Chain::Idle | Chain::Over { .. } => run.last_for(part),
                };
                run.pin_blur(raw, skip_post);
                (raw, skip_post)
            }
            Part::SkipLast | Part::Last => {
                let (raw, skip_post) = match *chain {
                    Chain::Active { raw, skip_post } => (raw, skip_post),
                    Chain::Idle | Chain::Over { .. } => run.last_for(part),
                };
                if part == Part::Last {
                    run.clear_blur();
                }
                *chain = Chain::Over { raw, skip_post };
                (raw, skip_post)
            }
            Part::SkipAfter => match *chain {
                Chain::Over { raw, skip_post } | Chain::Active { raw, skip_post } => (raw, skip_post),
                Chain::Idle => run.last_for(part),
            },
        };

        if raw && skip_post && part.skippable() {
            return Action::Skip;
        }
        if raw && let Some(pso) = raw_pso {
            return Action::Raw(pso);
        }
        Action::Normal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_parsing_matches_larp_gpu() {
        assert_eq!(Mode::of(None), Mode::Off);
        assert_eq!(Mode::of(Some("")), Mode::Off);
        assert_eq!(Mode::of(Some("0")), Mode::Off);
        assert_eq!(Mode::of(Some("off")), Mode::Off);
        assert_eq!(Mode::of(Some("false")), Mode::Off);
        assert_eq!(Mode::of(Some("no")), Mode::Off);
        assert_eq!(Mode::of(Some("sun")), Mode::Sun);
        assert_eq!(Mode::of(Some("SUN")), Mode::Sun);
        assert_eq!(Mode::of(Some("1")), Mode::Both);
        assert_eq!(Mode::of(Some("both")), Mode::Both);
    }

    #[test]
    fn every_known_shadow_hash_classifies_to_its_group_and_part() {
        assert_eq!(Part::of(0xffd9_788b_a9fe_c033), Some((Group::Sun, Part::Trace, 1 << 0)));
        assert_eq!(Part::of(0xc256_ba4a_5ae0_7ebe), Some((Group::Sun, Part::First, 1 << 3)));
        assert_eq!(Part::of(0x58ea_f4a1_7110_2e0a), Some((Group::Sun, Part::Last, 1 << 4)));
        assert_eq!(Part::of(0x7f28_08ba_4a8c_e8ad), Some((Group::Sun, Part::Skip, 0)));
        assert_eq!(Part::of(0xdbdb_f362_9872_7135), Some((Group::Lamps, Part::Trace, 1 << 3)));
        assert_eq!(Part::of(0xb1eb_5db3_61c1_0621), Some((Group::Lamps, Part::SkipLast, 1 << 4)));
        assert_eq!(Part::of(0xc078_2359_1d4c_66c0), Some((Group::Lamps, Part::Last, 1 << 5)));
        assert_eq!(Part::of(0x07c9_3bfb_77fe_cebb), Some((Group::Lamps, Part::Packed, 0)));
        assert_eq!(Part::of(0x16a2_99aa_a23d_8bfb), Some((Group::Lamps, Part::SkipAfter, 0)));
        assert_eq!(Part::of(0xdead_beef_cafe_babe), None);
    }

    #[test]
    fn blur_bindings_cover_tables_and_group_base() {
        let b = blur_bindings();
        assert!(b.system);
        assert_eq!(b.stage, Stage::Compute);
        assert!(b.words.contains(&(4, Source::Table { slot: 0, packed: false })));
        assert!(b.words.contains(&(5, Source::Table { slot: 1, packed: false })));
        assert!(b.words.contains(&(7, Source::FirstGroupX)));
    }
}
