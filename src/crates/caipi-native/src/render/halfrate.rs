//! Half-rate shadow cascades, local paraboloid shadows, and low-frequency compute passes in the PC native renderer.
//!
//! Every pass goes through a 16-frame probation window (after a 60-frame warmup) before anything is ever skipped:
//! * Verifies that every output is written on both even and odd frames (`parity == 0b11`) — automatically refusing
//!   ping-pong double-buffered or per-frame transient outputs so nothing ever flickers.
//! * Detects external draws, copies, clears, or UAV writes touching a pass's outputs and refuses the pass automatically.
//! * For shadow passes (`CAIPI_CASCADE_ALTERNATE` default `"2,3"`, `CAIPI_LOCAL_SHADOW_ALT` default `"1"`), tracks
//!   multi-view/multi-rect footprints and cuts depth/colour clears around skipped tiles/slices.
//! * For compute passes (`CAIPI_HALF_RATE_WATER` default `"1"`, `CAIPI_HALF_RATE_FOG` default `"1"`, `CAIPI_HALF_RATE_GI`
//!   default `"1"`), only skips dispatches in their own render phase whose hash ran steadily (`>= STEADY` of `PROBATION`
//!   invocations) and whose UAV outputs passed probation cleanly.
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex, OnceLock};

use windows::Win32::Foundation::RECT;

use super::layouts::Bound;
use super::textures::Tex;

/// Initial frames where nothing is skipped so every volume/cache/shadow map is populated.
const WARMUP: u64 = 60;
/// Every N invocations, run regardless of parity so temporal patterns don't lock.
const SHIFT_EVERY: u64 = 32;
/// Invocations of its phase a pass learns from before it is first skipped.
const PROBATION: u32 = 16;
/// Minimum invocations with work (and minimum invocations per compute hash) inside probation.
const STEADY: u32 = 12;
/// Times a pass may restart learning on a new output before being refused.
const AGAIN_MOST: u8 = 4;
/// Maximum distinct `(mip, first_slice, slice_count)` views tracked per texture for multi-view shadow atlases.
const MAX_VIEWS: usize = 64;
/// While any compute pass is learning, scan external compute dispatches every N frames.
const CHECK_EVERY: u64 = 3;

pub(crate) const NONE: u8 = 0;
pub(crate) const KIND_WATER: u8 = 1;
pub(crate) const KIND_FOG: u8 = 2;
pub(crate) const KIND_GI: u8 = 3;

const LEARNS: u8 = 0;
const HALF: u8 = 1;
const REFUSED: u8 = 2;
const NO_PASS: u8 = u8::MAX;

#[inline]
fn off_val(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
}

/// Classifies a compute program hash once at pipeline creation.
pub(crate) fn classify_compute(hash: Option<u64>) -> u8 {
    let Some(h) = hash else { return NONE };
    if WATER.binary_search(&h).is_ok() {
        KIND_WATER
    } else if FOG.binary_search(&h).is_ok() {
        KIND_FOG
    } else if GI.binary_search(&h).is_ok() {
        KIND_GI
    } else {
        NONE
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PassKind {
    Shadow,
    Compute(u8),
}

struct Pass {
    name: &'static str,
    phase: u32,
    kind: PassKind,
    offset: u8,
    flip: AtomicU8,
    invoked: AtomicBool,
    invocations: AtomicU32,
    state: AtomicU8,
    from: AtomicU32,
    again: AtomicU8,
    work: [AtomicU32; 2],
    worked: AtomicU32,
    skipped_draws: AtomicU64,
    skipped_dispatches: AtomicU64,
    skipped_clears: AtomicU64,
    cut_clears: AtomicU64,
    observed_phase: AtomicU32,
    reason: Mutex<Option<String>>,
}

impl Pass {
    fn new(name: &'static str, phase: u32, kind: PassKind, offset: u8) -> Self {
        Self {
            name,
            phase,
            kind,
            offset,
            flip: AtomicU8::new(0),
            invoked: AtomicBool::new(false),
            invocations: AtomicU32::new(0),
            state: AtomicU8::new(LEARNS),
            from: AtomicU32::new(0),
            again: AtomicU8::new(0),
            work: [AtomicU32::new(0), AtomicU32::new(0)],
            worked: AtomicU32::new(0),
            skipped_draws: AtomicU64::new(0),
            skipped_dispatches: AtomicU64::new(0),
            skipped_clears: AtomicU64::new(0),
            cut_clears: AtomicU64::new(0),
            observed_phase: AtomicU32::new(u32::MAX),
            reason: Mutex::new(None),
        }
    }

    #[inline]
    fn state(&self) -> u8 {
        self.state.load(Relaxed)
    }

    fn note_work(&self, parity: u8) {
        let at = self.invocations.load(Relaxed).wrapping_add(1);
        if self.worked.swap(at, Relaxed) != at {
            self.work[usize::from(parity & 1)].fetch_add(1, Relaxed);
        }
    }

    fn restart(&self, at: u32) {
        self.from.store(at, Relaxed);
        self.work[0].store(0, Relaxed);
        self.work[1].store(0, Relaxed);
        self.worked.store(0, Relaxed);
    }
}

/// Parses `CAIPI_CASCADE_ALTERNATE` (default `"0"` / off; set e.g. `"2,3"` or `"3"` to opt in).
fn cascades(value: Option<&str>) -> Vec<usize> {
    let value = match value.map(str::trim) {
        Some(v) => v,
        None => "0",
    };
    match value.to_ascii_lowercase().as_str() {
        "" | "0" | "off" | "false" | "no" => return Vec::new(),
        "1" | "on" | "true" | "yes" => return vec![2],
        _ => {}
    }
    let mut out = Vec::new();
    for part in value.split(',') {
        let Ok(n) = part.trim().parse::<usize>() else { return Vec::new() };
        if !(1..=3).contains(&n) {
            return Vec::new();
        }
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

const CASCADE_NAMES: [&str; 4] = ["cascade 0", "cascade 1", "cascade 2", "cascade 3"];

static PASSES: LazyLock<Vec<Pass>> = LazyLock::new(|| {
    let mut passes = Vec::new();
    let asked = std::env::var("CAIPI_CASCADE_ALTERNATE").ok();
    for (n, c) in cascades(asked.as_deref()).into_iter().enumerate() {
        passes.push(Pass::new(CASCADE_NAMES[c], 23 + c as u32, PassKind::Shadow, (n % 2) as u8));
    }
    if std::env::var("CAIPI_LOCAL_SHADOW_ALT").ok().is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")) {
        passes.push(Pass::new("paraboloid", 21, PassKind::Shadow, 1));
    }
    if !std::env::var("CAIPI_HALF_RATE_WATER").ok().is_some_and(|v| off_val(&v)) {
        passes.push(Pass::new("water", 17, PassKind::Compute(KIND_WATER), 1));
    }
    if !std::env::var("CAIPI_HALF_RATE_FOG").ok().is_some_and(|v| off_val(&v)) {
        passes.push(Pass::new("fog", 11, PassKind::Compute(KIND_FOG), 0));
    }
    if !std::env::var("CAIPI_HALF_RATE_GI").ok().is_some_and(|v| off_val(&v)) {
        passes.push(Pass::new("gi", 1, PassKind::Compute(KIND_GI), 1));
    }
    if !passes.is_empty() {
        let names: Vec<&str> = passes.iter().map(|p| p.name).collect();
        let compute_learning = passes.iter().filter(|p| matches!(p.kind, PassKind::Compute(_))).count() as u32;
        COMPUTE_LEARNING.store(compute_learning, Relaxed);
        tracing::info!(
            "PC renderer: half-rate passes configured (probation {PROBATION} frames): {}",
            names.join(", ")
        );
    }
    passes
});

static ON: LazyLock<bool> = LazyLock::new(|| !PASSES.is_empty());
/// Number of compute passes still in `LEARNS`.
static COMPUTE_LEARNING: AtomicU32 = AtomicU32::new(0);

static PASS_OF_PHASE: LazyLock<[u8; 256]> = LazyLock::new(|| {
    let mut map = [NO_PASS; 256];
    for (i, p) in PASSES.iter().enumerate() {
        if p.kind == PassKind::Shadow && (p.phase as usize) < map.len() {
            map[p.phase as usize] = i as u8;
        }
    }
    map
});

/// Direct lookup from compute `prog_kind` (`KIND_WATER`/`KIND_FOG`/`KIND_GI`) to pass index.
static PASS_OF_KIND: LazyLock<[u8; 4]> = LazyLock::new(|| {
    let mut map = [NO_PASS; 4];
    for (i, p) in PASSES.iter().enumerate() {
        if let PassKind::Compute(kind) = p.kind
            && (kind as usize) < map.len()
        {
            map[kind as usize] = i as u8;
        }
    }
    map
});

/// Bitmask of passes skipped on the current frame (up to 16 passes), and the frame counter.
static FRAME_PLAN: AtomicU32 = AtomicU32::new(0);
static FRAME_COUNT: AtomicU64 = AtomicU64::new(0);
/// Set once any pass records at least one output in `BLOOM` so external dispatch checks stay zero-cost before then.
static HAS_OUTPUTS: AtomicBool = AtomicBool::new(false);

/// Fast lock-free bloom filter over resource keys (`u64`: `tex_id`, `obj | (1<<62)`, or `va | (1<<63)`).
static BLOOM: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];

#[inline]
pub(crate) fn tex_key(tex_id: u32) -> u64 {
    u64::from(tex_id)
}

#[inline]
pub(crate) fn obj_key(object: usize) -> u64 {
    (object as u64) | (1u64 << 62)
}

#[inline]
pub(crate) fn addr_key(addr: u64) -> u64 {
    addr | (1u64 << 63)
}

#[inline]
fn bloom_slot(key: u64) -> (usize, u64) {
    let h = (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 52) as usize;
    (h >> 6, 1u64 << (h & 63))
}

#[inline]
fn bloom_has(key: u64) -> bool {
    let (w, bit) = bloom_slot(key);
    BLOOM[w].load(Relaxed) & bit != 0
}

fn bloom_set(key: u64) {
    let (w, bit) = bloom_slot(key);
    BLOOM[w].fetch_or(bit, Relaxed);
    HAS_OUTPUTS.store(true, Relaxed);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PhaseSnap {
    pass: u8,
    plan: u32,
    parity: u8,
    frame: u32,
    phase_id: u32,
    named: bool,
}

impl PhaseSnap {
    const NONE: Self = Self { pass: NO_PASS, plan: 0, parity: 0, frame: 0, phase_id: u32::MAX, named: false };

    #[inline]
    fn skips(self, pass: usize) -> bool {
        (self.plan >> pass) & 1 != 0
    }
}

thread_local! {
    static NOW: Cell<PhaseSnap> = const { Cell::new(PhaseSnap::NONE) };
    /// Per-thread dedup for repeated draws to the exact same `(frame, pass, tex_id, view, rect)`.
    static LAST_DRAW: Cell<(u32, u8, u32, [u32; 3], Option<[i32; 4]>)> = const { Cell::new((u32::MAX, NO_PASS, 0, [0; 3], None)) };
}

/// Learned output footprint of a pass on a resource (`u64` key).
#[derive(Clone, Debug, Default)]
struct Output {
    /// Bit 0: written on even frame; bit 1: written on odd frame.
    parity: u8,
    /// For shadow passes: distinct `([mip, first_slice, slice_count], union_rect)` footprints drawn on this texture.
    footprints: Vec<([u32; 3], Option<[i32; 4]>)>,
    /// True if more than `MAX_VIEWS` distinct views were drawn (cannot cleanly cut clears).
    too_many: bool,
}

impl Output {
    fn record_footprint(&mut self, view: [u32; 3], rect: Option<[i32; 4]>) {
        if self.too_many {
            return;
        }
        for (v, r) in &mut self.footprints {
            if *v == view {
                *r = match (*r, rect) {
                    (Some(old), Some(new)) => Some([old[0].min(new[0]), old[1].min(new[1]), old[2].max(new[2]), old[3].max(new[3])]),
                    _ => None,
                };
                return;
            }
        }
        if self.footprints.len() >= MAX_VIEWS {
            self.too_many = true;
            return;
        }
        self.footprints.push((view, rect));
    }
}

#[derive(Default)]
struct Book {
    /// `(pass_idx, res_key) -> Output`.
    outputs: HashMap<(u8, u64), Output>,
    /// `res_key -> bitmask of pass indices that own it`.
    owners: HashMap<u64, u32>,
    /// For compute passes: `(pass_idx, hash) -> (invocations_seen, last_invocation_id)`.
    program_seen: HashMap<(u8, u64), (u32, u32)>,
    /// For compute passes: hashes proven steady (`>= STEADY` during probation).
    steady_programs: HashSet<(u8, u64)>,
}

static BOOK: OnceLock<Mutex<Book>> = OnceLock::new();

fn book() -> std::sync::MutexGuard<'static, Book> {
    BOOK.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn finish_learning(p: &Pass) {
    if matches!(p.kind, PassKind::Compute(_)) {
        let _ = COMPUTE_LEARNING.fetch_update(Relaxed, Relaxed, |v| Some(v.saturating_sub(1)));
    }
}

fn refuse(i: usize, why: &str) {
    let p = &PASSES[i];
    let prev = p.state.swap(REFUSED, Relaxed);
    if prev != REFUSED {
        if prev == LEARNS {
            finish_learning(p);
        }
        *p.reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.to_owned());
        tracing::info!("PC renderer: half-rate refused {}: {why}", p.name);
    }
}

fn decide(i: usize, at: u32) {
    let p = &PASSES[i];
    let from = p.from.load(Relaxed);
    if at.wrapping_sub(from) < PROBATION {
        return;
    }
    let retry = || {
        p.restart(at);
        if matches!(p.kind, PassKind::Compute(_)) {
            book().program_seen.retain(|&(q, _), _| usize::from(q) != i);
        }
    };
    let work = [p.work[0].load(Relaxed), p.work[1].load(Relaxed)];
    if work[0] + work[1] < STEADY || work[0] == 0 || work[1] == 0 {
        retry();
        return;
    }
    let mut guard = book();
    let mut outputs = 0u32;
    let mut problem = None;
    for (&(q, key), o) in &guard.outputs {
        if usize::from(q) != i {
            continue;
        }
        outputs += 1;
        if o.parity != 0b11 {
            problem = Some(format!("output {key:#x} is written on one frame parity only (ping-pong or transient)"));
            break;
        }
        if o.too_many {
            problem = Some(format!("output {key:#x} drawn through more than {MAX_VIEWS} views"));
            break;
        }
    }
    if let Some(why) = problem {
        drop(guard);
        refuse(i, &why);
        return;
    }
    if outputs == 0 {
        drop(guard);
        retry();
        return;
    }
    let mut steady_count = 0u32;
    if matches!(p.kind, PassKind::Compute(_)) {
        guard.steady_programs.retain(|&(q, _)| usize::from(q) != i);
        let ready: Vec<u64> = guard
            .program_seen
            .iter()
            .filter_map(|(&(q, h), &(count, _))| (usize::from(q) == i && count >= STEADY).then_some(h))
            .collect();
        steady_count = ready.len() as u32;
        for h in ready {
            guard.steady_programs.insert((i as u8, h));
        }
        if steady_count == 0 {
            drop(guard);
            retry();
            return;
        }
    }
    drop(guard);
    if p.state.compare_exchange(LEARNS, HALF, Relaxed, Relaxed).is_ok() {
        finish_learning(p);
        match p.kind {
            PassKind::Shadow => tracing::info!("PC renderer: shadow alternate active: {} ({outputs} output(s) verified)", p.name),
            PassKind::Compute(_) => tracing::info!(
                "PC renderer: half-rate compute active: {} ({steady_count} steady program(s), {outputs} output(s) verified)",
                p.name
            ),
        }
    }
}

/// Called once at the start of every frame when the first render job is queued.
pub(crate) fn on_frame_begin() {
    if !*ON {
        return;
    }
    let frame = FRAME_COUNT.fetch_add(1, Relaxed) + 1;
    if frame < WARMUP {
        FRAME_PLAN.store(0, Relaxed);
        return;
    }
    let mut plan = 0u32;
    for (i, p) in PASSES.iter().enumerate() {
        if !p.invoked.swap(false, Relaxed) {
            continue;
        }
        let at = p.invocations.fetch_add(1, Relaxed) + 1;
        let flip = p.flip.fetch_xor(1, Relaxed) ^ 1;
        match p.state() {
            LEARNS => decide(i, at),
            HALF => {
                if u64::from(at) % SHIFT_EVERY != 0 && flip != p.offset {
                    plan |= 1u32 << i;
                }
            }
            _ => {}
        }
    }
    FRAME_PLAN.store(plan, Relaxed);
}

/// Enters a render phase on the current recording thread; returns the previous snapshot to restore on exit.
#[inline]
pub(crate) fn enter_phase(phase: u32) -> PhaseSnap {
    if !*ON {
        return PhaseSnap::NONE;
    }
    let pass = if (phase as usize) < 256 { PASS_OF_PHASE[phase as usize] } else { NO_PASS };
    if pass != NO_PASS {
        PASSES[usize::from(pass)].invoked.store(true, Relaxed);
    }
    let frame = FRAME_COUNT.load(Relaxed);
    let snap = PhaseSnap {
        pass,
        plan: FRAME_PLAN.load(Relaxed),
        parity: (frame & 1) as u8,
        frame: frame as u32,
        phase_id: phase,
        named: true,
    };
    NOW.replace(snap)
}

/// Restores the previous phase snapshot on exit.
#[inline]
pub(crate) fn leave_phase(prev: PhaseSnap) {
    if *ON {
        NOW.set(prev);
    }
}

/// Fast check at the top of `Recorder::draw`: whether this draw belongs to a skipped shadow pass.
#[inline]
pub(crate) fn skip_draw() -> bool {
    if !*ON {
        return false;
    }
    let now = NOW.get();
    if now.pass != NO_PASS {
        let idx = usize::from(now.pass);
        if PASSES[idx].kind == PassKind::Shadow && now.skips(idx) {
            PASSES[idx].skipped_draws.fetch_add(1, Relaxed);
            return true;
        }
    }
    false
}

/// Fast check in `Recorder::dispatch`: whether we need to inspect this dispatch's UAVs for probation or skipping.
#[inline]
pub(crate) fn need_dispatch_check(prog_kind: u8) -> bool {
    if !*ON {
        return false;
    }
    if prog_kind != NONE {
        let idx = PASS_OF_KIND[usize::from(prog_kind)];
        if idx != NO_PASS && PASSES[usize::from(idx)].state() != REFUSED {
            return true;
        }
    }
    if !HAS_OUTPUTS.load(Relaxed) || COMPUTE_LEARNING.load(Relaxed) == 0 {
        return false;
    }
    let frame = FRAME_COUNT.load(Relaxed);
    frame >= WARMUP && frame % CHECK_EVERY == 0
}

/// Handles a compute dispatch with its `prog_kind`, `hash`, and bound UAV resource keys.
/// Returns `true` if the dispatch should be skipped on this frame.
pub(crate) fn check_dispatch(prog_kind: u8, hash: u64, uavs: &[u64]) -> bool {
    let own_pass = if prog_kind != NONE {
        let idx = PASS_OF_KIND[usize::from(prog_kind)];
        (idx != NO_PASS && PASSES[usize::from(idx)].state() != REFUSED).then_some(usize::from(idx))
    } else {
        None
    };

    if let Some(idx) = own_pass {
        let p = &PASSES[idx];
        p.invoked.store(true, Relaxed);
        if p.observed_phase.load(Relaxed) == u32::MAX {
            let now = NOW.get();
            let ph = if now.named { now.phase_id } else { u32::MAX - 1 };
            if p.observed_phase.compare_exchange(u32::MAX, ph, Relaxed, Relaxed).is_ok() {
                tracing::info!(
                    "PC renderer: half-rate compute {} observed in phase {} (hash {hash:#018x}, {} uav(s))",
                    p.name,
                    if now.named { now.phase_id.to_string() } else { "unnamed".into() },
                    uavs.len(),
                );
            }
        }
        let state = p.state();
        let plan = FRAME_PLAN.load(Relaxed);
        if state == HALF && (plan >> idx) & 1 != 0 {
            if book().steady_programs.contains(&(idx as u8, hash)) {
                p.skipped_dispatches.fetch_add(1, Relaxed);
                return true;
            }
            return false;
        }
        let frame = FRAME_COUNT.load(Relaxed);
        if frame < WARMUP {
            return false;
        }
        let parity = (frame & 1) as u8;
        p.note_work(parity);
        let inv = p.invocations.load(Relaxed).wrapping_add(1);
        let mut guard = book();
        let entry = guard.program_seen.entry((idx as u8, hash)).or_insert((0, u32::MAX));
        if entry.1 != inv {
            entry.0 += 1;
            entry.1 = inv;
        }
        let mut restart = false;
        for &key in uavs {
            let owners = guard.owners.entry(key).or_insert(0);
            let is_new = *owners & (1u32 << idx) == 0;
            if is_new {
                *owners |= 1u32 << idx;
                bloom_set(key);
            }
            let o = guard.outputs.entry((idx as u8, key)).or_default();
            if is_new && state == HALF {
                restart = true;
            }
            o.parity |= 1u8 << parity;
        }
        drop(guard);
        if restart {
            if p.again.fetch_add(1, Relaxed) + 1 > AGAIN_MOST {
                refuse(idx, "kept producing new UAV outputs");
            } else if p.state.compare_exchange(HALF, LEARNS, Relaxed, Relaxed).is_ok() {
                COMPUTE_LEARNING.fetch_add(1, Relaxed);
                p.restart(p.invocations.load(Relaxed));
            }
        }
        return false;
    }

    // External dispatch: check if it writes any compute or shadow pass's owned output.
    if !uavs.iter().any(|&k| bloom_has(k)) {
        return false;
    }
    let guard = book();
    for &key in uavs {
        let Some(&mask) = guard.owners.get(&key) else { continue };
        for q in 0..PASSES.len() {
            if (mask >> q) & 1 != 0 && PASSES[q].state() != REFUSED {
                refuse(q, &format!("another dispatch writes one of its outputs ({key:#x})"));
            }
        }
    }
    false
}

#[inline]
fn viewport_rect(vp: Option<[u32; 6]>) -> Option<[i32; 4]> {
    let v = vp?.map(f32::from_bits);
    if !(v[2] > 0.0 && v[3] > 0.0) {
        return None;
    }
    Some([v[0].floor() as i32, v[1].floor() as i32, (v[0] + v[2]).ceil() as i32, (v[1] + v[3]).ceil() as i32])
}

#[inline]
fn ranges_meet(a: [u32; 3], b: [u32; 3]) -> bool {
    a[0] == b[0] && a[1] < b[1].saturating_add(b[2]) && b[1] < a[1].saturating_add(a[2])
}

#[inline]
fn rects_meet(a: Option<[i32; 4]>, b: Option<[i32; 4]>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3],
        _ => true,
    }
}

/// Records targets written by a non-skipped draw (learning shadow footprints, or detecting conflicting writes).
#[inline]
pub(crate) fn note_draw(bound: &[Bound], viewport: Option<[u32; 6]>) {
    if !*ON || bound.is_empty() {
        return;
    }
    let now = NOW.get();
    let is_shadow = now.pass != NO_PASS && PASSES[usize::from(now.pass)].kind == PassKind::Shadow;
    if !is_shadow {
        if !bound.iter().any(|b| bloom_has(tex_key(b.tex.id))) {
            return;
        }
        note_draw_outside(bound, viewport_rect(viewport));
        return;
    }
    let p = &PASSES[usize::from(now.pass)];
    if p.state() == REFUSED || FRAME_COUNT.load(Relaxed) < WARMUP {
        return;
    }
    let rect = viewport_rect(viewport);
    if bound.len() == 1 {
        let b = &bound[0];
        let view = [b.range.mips[0], b.range.slices[0], b.range.slices[1]];
        let key = (now.frame, now.pass, b.tex.id, view, rect);
        if LAST_DRAW.get() == key {
            return;
        }
        LAST_DRAW.set(key);
    }
    note_draw_inside(now, bound, rect);
}

#[cold]
fn note_draw_inside(now: PhaseSnap, bound: &[Bound], rect: Option<[i32; 4]>) {
    let idx = usize::from(now.pass);
    let p = &PASSES[idx];
    p.note_work(now.parity);
    let mut guard = book();
    let mut restart = false;
    for b in bound {
        let key = tex_key(b.tex.id);
        let view = [b.range.mips[0], b.range.slices[0], b.range.slices[1]];
        let owners = guard.owners.entry(key).or_insert(0);
        let is_new = *owners & (1u32 << idx) == 0;
        if is_new {
            *owners |= 1u32 << idx;
            bloom_set(key);
        }
        let o = guard.outputs.entry((now.pass, key)).or_default();
        if is_new && p.state() == HALF {
            restart = true;
        }
        o.parity |= 1u8 << (now.parity & 1);
        o.record_footprint(view, rect);
    }
    drop(guard);
    if restart {
        if p.again.fetch_add(1, Relaxed) + 1 > AGAIN_MOST {
            refuse(idx, "kept producing new shadow output textures");
        } else if p.state.compare_exchange(HALF, LEARNS, Relaxed, Relaxed).is_ok() {
            p.restart(p.invocations.load(Relaxed));
        }
    }
}

#[cold]
fn note_draw_outside(bound: &[Bound], rect: Option<[i32; 4]>) {
    let guard = book();
    for b in bound {
        let key = tex_key(b.tex.id);
        let Some(&mask) = guard.owners.get(&key) else { continue };
        let view = [b.range.mips[0], b.range.slices[0], b.range.slices[1]];
        for q in 0..PASSES.len() {
            if (mask >> q) & 1 == 0 || PASSES[q].state() == REFUSED {
                continue;
            }
            match PASSES[q].kind {
                PassKind::Compute(_) => refuse(q, &format!("a draw writes one of its outputs (tex{})", b.tex.id)),
                PassKind::Shadow => {
                    let Some(o) = guard.outputs.get(&(q as u8, key)) else { continue };
                    if o.too_many || o.footprints.iter().any(|&(v, r)| ranges_meet(v, view) && rects_meet(r, rect)) {
                        refuse(q, &format!("another draw outside its phase writes within its footprint (tex{})", b.tex.id));
                    }
                }
            }
        }
    }
}

/// Called when a copy writes to texture `tex_id`.
#[inline]
pub(crate) fn note_copy(tex_id: u32) {
    let key = tex_key(tex_id);
    if !*ON || !bloom_has(key) {
        return;
    }
    note_external_write(key, "a copy writes one of its outputs");
}

/// Called when a texture transitions into UAV-written state (only refuses shadow passes; compute passes check UAVs directly).
#[inline]
pub(crate) fn note_uav(tex_id: u32) {
    let key = tex_key(tex_id);
    if !*ON || !bloom_has(key) {
        return;
    }
    let guard = book();
    let Some(&mask) = guard.owners.get(&key) else { return };
    for q in 0..PASSES.len() {
        if (mask >> q) & 1 != 0 && PASSES[q].kind == PassKind::Shadow && PASSES[q].state() != REFUSED {
            refuse(q, &format!("a shader UAV writes one of its outputs (tex{tex_id})"));
        }
    }
}

#[cold]
fn note_external_write(key: u64, why: &str) {
    let guard = book();
    let Some(&mask) = guard.owners.get(&key) else { return };
    for q in 0..PASSES.len() {
        if (mask >> q) & 1 != 0 && PASSES[q].state() != REFUSED {
            refuse(q, &format!("{why} ({key:#x})"));
        }
    }
}

/// A part of a cut clear: `[first_slice, slice_count]` and optional pixel rects.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ClearPiece {
    pub(crate) slices: [u32; 2],
    pub(crate) rects: Option<Vec<RECT>>,
}

pub(crate) enum ClearPlan {
    Keep,
    Skip,
    Pieces(Vec<ClearPiece>),
}

/// The parts of rectangle `c` outside rectangle `f` (`[left, top, right, bottom]`): at most 4.
fn subtract(c: [i32; 4], f: [i32; 4]) -> Vec<[i32; 4]> {
    let [l, t, r, b] = c;
    if !(f[0] < r && l < f[2] && f[1] < b && t < f[3]) {
        return vec![c];
    }
    let mut out = Vec::new();
    if t < f[1] {
        out.push([l, t, r, f[1]]);
    }
    if f[3] < b {
        out.push([l, f[3], r, b]);
    }
    let (top, bottom) = (t.max(f[1]), b.min(f[3]));
    if l < f[0] {
        out.push([l, top, f[0], bottom]);
    }
    if f[2] < r {
        out.push([f[2], top, r, bottom]);
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RawPiece {
    slices: [u32; 2],
    rects: Option<Vec<[i32; 4]>>,
}

fn clamp_view(view: [u32; 3], slices: u32) -> [u32; 3] {
    let first = view[1].min(slices);
    [view[0], first, view[2].min(slices - first)]
}

fn cut_one(pieces: Vec<RawPiece>, mip: u32, view: [u32; 3], rect: Option<[i32; 4]>, slices: u32, size: (i32, i32)) -> Vec<RawPiece> {
    let f = clamp_view(view, slices);
    if f[0] != mip {
        return pieces;
    }
    let mut out = Vec::new();
    for piece in pieces {
        let [first, count] = piece.slices;
        let end = first + count;
        let (a, b) = (first.max(f[1]), end.min(f[1] + f[2]));
        if a >= b {
            out.push(piece);
            continue;
        }
        if first < a {
            out.push(RawPiece { slices: [first, a - first], rects: piece.rects.clone() });
        }
        if let Some(fr) = rect {
            let fr = [fr[0].max(0), fr[1].max(0), fr[2].min(size.0), fr[3].min(size.1)];
            let asked = piece.rects.clone().unwrap_or_else(|| vec![[0, 0, size.0, size.1]]);
            let left: Vec<[i32; 4]> =
                asked.into_iter().flat_map(|c| subtract(c, fr)).filter(|c| c[0] < c[2] && c[1] < c[3]).collect();
            if !left.is_empty() {
                out.push(RawPiece { slices: [a, b - a], rects: Some(left) });
            }
        }
        if b < end {
            out.push(RawPiece { slices: [b, end - b], rects: piece.rects });
        }
    }
    out
}

fn cut_pieces(mut pieces: Vec<RawPiece>, mip: u32, o: &Output, slices: u32, size: (i32, i32)) -> Result<Vec<RawPiece>, &'static str> {
    if o.too_many {
        return Err("a clear clears an output drawn through too many distinct views");
    }
    if o.footprints.is_empty() {
        return Err("a clear clears an output with no view");
    }
    for &(view, rect) in &o.footprints {
        pieces = cut_one(pieces, mip, view, rect, slices, size);
        if pieces.is_empty() {
            break;
        }
    }
    Ok(pieces)
}

/// Decides what to do with a clear of `tex` through view `[mip, first_slice, slice_count]`.
#[inline]
pub(crate) fn plan_clear(tex: &Tex, view: [u32; 3], is_array: bool) -> ClearPlan {
    if !*ON || !bloom_has(tex_key(tex.id)) {
        return ClearPlan::Keep;
    }
    plan_clear_slow(tex, view, is_array)
}

#[cold]
fn plan_clear_slow(tex: &Tex, view: [u32; 3], is_array: bool) -> ClearPlan {
    let now = NOW.get();
    let key = tex_key(tex.id);
    let guard = book();
    let Some(&mask) = guard.owners.get(&key) else { return ClearPlan::Keep };
    let slices = tex.title.slices().max(1);
    let view = clamp_view(view, slices);
    let mip = view[0].min(31);
    let size = ((tex.title.width >> mip).max(1) as i32, (tex.title.height >> mip).max(1) as i32);
    let whole = RawPiece { slices: [view[1], view[2]], rects: None };
    let mut pieces = vec![whole.clone()];
    let mut skipped_by = None;

    for q in 0..PASSES.len() {
        if (mask >> q) & 1 == 0 {
            continue;
        }
        let p = &PASSES[q];
        if p.state() == REFUSED && !now.skips(q) {
            continue;
        }
        match p.kind {
            PassKind::Compute(_) => {
                let obs = p.observed_phase.load(Relaxed);
                if now.named && obs != u32::MAX && now.phase_id == obs {
                    if (FRAME_PLAN.load(Relaxed) >> q) & 1 != 0 {
                        p.skipped_clears.fetch_add(1, Relaxed);
                        return ClearPlan::Skip;
                    }
                } else {
                    refuse(q, &format!("a clear outside its phase clears tex{}", tex.id));
                }
            }
            PassKind::Shadow => {
                let Some(o) = guard.outputs.get(&(q as u8, key)) else { continue };
                if !now.named {
                    refuse(q, &format!("a clear outside any phase clears tex{}", tex.id));
                    continue;
                }
                match cut_pieces(pieces.clone(), mip, o, slices, size) {
                    Err(why) => refuse(q, why),
                    Ok(cut) if !is_array && cut.iter().any(|c| c.slices != whole.slices) => {
                        refuse(q, "a clear of more slices than its footprint through a non-array view");
                    }
                    Ok(cut) if now.skips(q) => {
                        pieces = cut;
                        skipped_by = Some(q);
                    }
                    Ok(_) => {}
                }
            }
        }
    }
    drop(guard);

    if pieces == [whole] {
        ClearPlan::Keep
    } else if pieces.is_empty() {
        if let Some(q) = skipped_by {
            PASSES[q].skipped_clears.fetch_add(1, Relaxed);
        }
        ClearPlan::Skip
    } else {
        if let Some(q) = skipped_by {
            PASSES[q].cut_clears.fetch_add(1, Relaxed);
        }
        ClearPlan::Pieces(
            pieces
                .into_iter()
                .map(|p| ClearPiece {
                    slices: p.slices,
                    rects: p
                        .rects
                        .map(|rs| rs.into_iter().map(|r| RECT { left: r[0], top: r[1], right: r[2], bottom: r[3] }).collect()),
                })
                .collect(),
        )
    }
}

/// Summary line for compute half-rate passes.
pub(crate) fn line() -> Option<String> {
    if !*ON {
        return None;
    }
    let parts: Vec<String> = PASSES
        .iter()
        .filter(|p| matches!(p.kind, PassKind::Compute(_)))
        .map(|p| match p.state() {
            HALF => format!("{} active (skipped {} dispatches)", p.name, p.skipped_dispatches.load(Relaxed)),
            REFUSED => {
                let why = p.reason.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| "?".into());
                format!("{} refused ({why})", p.name)
            }
            _ => format!(
                "{} learning ({}/{PROBATION}, w={}+{})",
                p.name,
                p.invocations.load(Relaxed),
                p.work[0].load(Relaxed),
                p.work[1].load(Relaxed),
            ),
        })
        .collect();
    if parts.is_empty() {
        return None;
    }
    Some(format!("half-rate compute: {}", parts.join("; ")))
}

/// Summary line for shadow alternate passes.
pub(crate) fn shadow_line() -> Option<String> {
    if !*ON {
        return None;
    }
    let parts: Vec<String> = PASSES
        .iter()
        .filter(|p| p.kind == PassKind::Shadow)
        .map(|p| match p.state() {
            HALF => format!(
                "{} active (skipped {} draws, {} clears, {} cut)",
                p.name,
                p.skipped_draws.load(Relaxed),
                p.skipped_clears.load(Relaxed),
                p.cut_clears.load(Relaxed),
            ),
            REFUSED => {
                let why = p.reason.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| "?".into());
                format!("{} refused ({why})", p.name)
            }
            _ => format!(
                "{} learning ({}/{PROBATION}, w={}+{})",
                p.name,
                p.invocations.load(Relaxed),
                p.work[0].load(Relaxed),
                p.work[1].load(Relaxed),
            ),
        })
        .collect();
    if parts.is_empty() {
        return None;
    }
    Some(format!("shadow alternate: {}", parts.join("; ")))
}

// ---------------------------------------------------------------------------
// Sorted program hash tables (from `caipi-gpu/src/halfrate.rs`)
// ---------------------------------------------------------------------------

const WATER: [u64; 4] = [
    0x1cb095c7bc126063, // CS_ApplyDisplacement
    0x5355f05a838bb7e0, // CS_ApplyOceanDisplacement
    0x811d22a5c9d794db, // CS_InverseFFT_Y
    0xddff4833d895caf0, // CS_InverseFFT_X
];

const FOG: [u64; 84] = [
    0x0184869d6e47e5fa, // CS_Gather_Classified_8
    0x022eb4531da1421b, // CS_GenerateRayCoords
    0x037ba4fa5aecbf89, // CS_Gather_Classified_15
    0x06796b9a23b4a7b1, // CS_GatherRaymarchedLocalLightsClassified13
    0x08055d95e9ee79c0, // CS_ClearScatteringTransmittanceVolumes
    0x0a4eca09cad151c0, // CS_Gather_Classified_31
    0x0d6e8ac93ccea91b, // CS_GatherRaymarchedLocalLightsClassified6
    0x13f18b271bfdaca6, // CS_GatherRaymarchedLocalLightsClassified28
    0x1ac5f63486c4698b, // CS_GatherRaymarchedLocalLightsClassified30
    0x20ab5ea44cad8dca, // CS_GatherRaymarchedLocalLightsClassified3
    0x26cf79a814c4a7c8, // CS_Gather_Classified_25
    0x2862e80ae0bfbd1f, // CS_Gather_Classified_5
    0x2d1a812e23c2b70f, // CS_GatherRaymarchedLocalLightsClassified11
    0x2dc1a06791036e46, // CS_GatherRaymarchedLocalLightsClassified8
    0x308ea2eba12a6cdb, // CS_GatherRaymarchedLocalLights
    0x34d88edf583f3778, // CS_GeneratePrecisionVolumeDistanceField
    0x481d8caa494c661c, // CS_Gather_Classified_22
    0x4a88a9732b2f30c4, // CS_GatherRaymarchedLocalLightsClassified10
    0x4c97c2ac777ebc3c, // CS_GatherRaymarchedLocalLightsClassified5
    0x4c9cd93d98b9347f, // CS_GatherRaymarchedLocalLightsClassified15
    0x4fed4bf6248dbea2, // CS_GatherRaymarchedLocalLightsClassified29
    0x542917a7b1af4dcd, // CS_GatherRaymarchedLocalLightsClassified21
    0x5b919f378a79b1a1, // CS_GatherRaymarchedLocalLightsClassified19
    0x5d31643ffcd84085, // CS_Gather_Classified_27
    0x5e197ce95da2d6ad, // CS_GatherRaymarchedLocalLightsClassified22
    0x6697dff15287e544, // CS_GatherRaymarchedLocalLightsClassified16
    0x68029c67dca01425, // CS_GenerateDiffusionMask
    0x690e2883f9dd25d8, // CS_ClassifyRayTiles
    0x6a00f3f2f3518924, // CS_ResetRayTileArgs
    0x7398df71d31fc190, // CS_GatherRaymarchedLocalLightsClassified4
    0x756fa3f4e4b4e935, // CS_Gather_Classified_29
    0x776d835da5ffa646, // CS_Gather_Classified_18
    0x782e8e19cfa21ce1, // CS_GatherRaymarchedLocalLightsClassified12
    0x7a071f906f98311b, // CS_GatherRaymarchedLocalLightsClassified20
    0x7c1419b5888b6d38, // CS_Gather_Classified_4
    0x80bdad8d1c7d2579, // CS_GenerateLightImportanceSampleVolume
    0x84eafa50504bc9ef, // CS_Gather_Classified_16
    0x85f8e9aba7fde2a6, // CS_Gather_Classified_20
    0x87df99711607dd60, // CS_Gather_Classified_19
    0x8a7b68076089f7a8, // CS_Gather_Classified_17
    0x8bbcbda6008eaa37, // CS_Gather_Classified_2
    0x8d0899ce5fcf72a7, // CS_GatherRaymarchedLocalLightsClassified9
    0x90f66a7ce8cd6085, // CS_Gather_Classified_7
    0x914e86141fa3b37f, // CS_ProcessTransmittanceVolume
    0x915ed81ea580a276, // CS_Gather_Classified_3
    0x919bafe017d59512, // CS_Gather_Classified_11
    0x95233550c259a69e, // CS_GatherRaymarchedLocalLightsClassified31
    0x962a7cfc5520cf4f, // CS_GatherRaymarchedLocalLightsClassified7
    0x982f3cccd5c04294, // CS_ReconstructRaymarchClassifiedNoAlpha
    0x9c15f00bc28065f6, // CS_GatherRaymarchedLocalLightsClassified0
    0x9c6637ef8c1f1d96, // CS_Gather_Classified_13
    0xa1bf269d5b19f025, // CS_SortRayTiles
    0xa3d1a26ad0c8c2cd, // CS_GeneratePrecisionVolume
    0xa76402b7158613cf, // CS_Gather_Classified_23
    0xa9983f75e1e974a1, // CS_GatherRaymarchedLocalLightsClassified14
    0xab8bd5a9904baf76, // CS_GatherRaymarchedLocalLightsClassified2
    0xb2711644ca5566cc, // CS_Gather
    0xb3077d23eaff71b8, // CS_Gather_Classified_14
    0xb461734931c923ed, // CS_GatherRaymarchedLocalLightsClassified18
    0xb4939788e50c1ed7, // CS_Gather_Classified_12
    0xb7de1a805fbbac3c, // CS_AccumulateLocalLightInscatteringVolume
    0xb90ad53ea8b086b0, // CS_GatherRaymarchedLocalLightsClassified26
    0xbba90b2f0ff2eada, // CS_Gather_Classified_9
    0xbc6ca78d5425c179, // CS_Gather_Classified_1
    0xc33149466b5352ed, // CS_Gather_Classified_28
    0xc5c4a7e31b5aa399, // CS_GatherRaymarchedLocalLightsClassified27
    0xc7feccae4e01e454, // CS_Gather_Classified_0
    0xce2378e5e8711aad, // CS_GatherDiffusion
    0xce30cb330ef34306, // CS_Gather_Classified_10
    0xd1934235b4c1a802, // CS_GatherRaymarchedLocalLightsClassified17
    0xd9978c76c746d809, // CS_ReconstructRaymarchClassifiedFull
    0xdafaedf3b3cf3c09, // CS_GatherRaymarchedLocalLightsClassified1
    0xdb18772fff8e2c62, // CS_Gather_Classified_21
    0xdb967f7b25eba39a, // CS_ReconstructRaymarch_Low
    0xdd1a1a8167ae636e, // CS_Gather_Classified_24
    0xdf3aef23e6df0b24, // CS_Gather_Classified_6
    0xe10bafd88a7467ad, // CS_ProcessScatteringVolume
    0xe1a4af1d3785a7ab, // CS_ReconstructRaymarch_High
    0xe5008781a83e9e6d, // CS_Gather_Classified_26
    0xe510f34f4e2abadb, // CS_GatherRaymarchedLocalLightsClassified23
    0xe71c92f2a86c8760, // CS_GatherRaymarchedLocalLightsClassified24
    0xede59e0c382bd4d9, // CS_Gather_Classified_30
    0xf1bebc473f4923fc, // CS_IntegrateDiffusion
    0xfb251bdc3c450bd3, // CS_GatherRaymarchedLocalLightsClassified25
];

const GI: [u64; 50] = [
    0x00e6aef268b1ef81, // CS_IrradianceCache_GenerateSchedulerDispatchArgs
    0x09b5889f51b2bf19, // CS_IrradianceCache_SpatialFilter
    0x0a5d4f9047b3dce4, // CS_IrradianceCache_IntegrateIrradianceSH
    0x0b66319d2ec8ee68, // CS_Primary_GenerateShaderBins
    0x1a1c5c02e73751b6, // CS_Primary_Gather_Voxels
    0x1b6fe0fd2e81c2dc, // CS_Primary_GenerateShadeSignalArgs
    0x24da8a76ee9d2bda, // CS_IrradianceCache_SpatialFilter_Separable
    0x2696f3313bf3f628, // CS_Primary_IntegrateIrradianceOcta
    0x27eda70a9b51b1b7, // CS_Primary_SpatialFilter
    0x29cb081b31c4db70, // CS_IrradianceCache_Schedule
    0x2fe078146e7045ff, // CS_Primary_Shade
    0x321cc098721d9ca3, // CS_Primary_Schedule
    0x3506a565e0d3a428, // CS_Primary_PropagateProbeShadingSignal
    0x3592426e3e9142d8, // CS_Primary_GatherVBuffer_WithFar
    0x3a3c2b3f2364d207, // CS_IrradianceCache_ConsumeProbeShadingSignal
    0x3ead96ab96fd6411, // CS_IrradianceCache_GenerateArgs
    0x4a1a6cda9de2974b, // CS_Primary_ShadeCopy
    0x52e4d3db5aca7758, // CS_IrradianceCache_GenerateShaderBins
    0x5a51983c7d66607b, // CS_IrradianceCache_ShadeVerify
    0x5ed77e9e8f084dea, // CS_Primary_PrefilterAndIntegrateIrradianceSH
    0x5f13c9550dc4ab39, // CS_IrradianceCache_ShadowTrace
    0x5f371dd102a2f5da, // CS_Primary_CompressLQ
    0x6200a2bc2cf0e9e8, // CS_IrradianceCache_ClearShadingChangeSignals
    0x64673ea7805c27be, // CS_IrradianceCache_Gather_Voxels
    0x655606bde02cfb00, // CS_IrradianceCache_ShadeCopy
    0x6613b1f43caafb87, // CS_Primary_CompressHQ
    0x68c2568ad0d4f2eb, // CS_Primary_ConsumeProbeShadingSignal
    0x76c35de1c2444e67, // CS_Primary_EstimateProbeShadingChange
    0x81560230fcde2b0a, // CS_Primary_Gather_Fallback
    0x8463df89f38deca1, // CS_Primary_GenerateShadeArgs
    0x88427a63493a5fe2, // CS_Primary_IntegrateDepth
    0x93fb87bdc7295d2b, // CS_IrradianceCache_PropagateProbeShadingSignal
    0xa119712dc08b0171, // CS_IrradianceCache_GenerateShadowTraceArgs
    0xa53a7977fe762268, // CS_IrradianceCache_Shade
    0xa74a0746279f960d, // CS_IrradianceCache_GatherVBuffer
    0xad20c49d82b0501b, // CS_Primary_ClearShadingChangeSignals
    0xaeb93e0888250bd3, // CS_Primary_GatherVBuffer
    0xb2efa9e53e9aa087, // CS_IrradianceCache_RegisterShadowTraceRequests
    0xb58eb3ca6ee46427, // CS_IrradianceCache_GatherVBuffer_WithFar
    0xba8d7e9186d13c60, // CS_Primary_ShadeVerify
    0xbe14e72d86362031, // CS_IrradianceCache_ShadeSecondary
    0xc519f7a7946e3702, // CS_IrradianceCache_GatherCopy
    0xca7946cd9fb13845, // CS_IrradianceCache_GenerateShadeSignalArgs
    0xce33eeaaf36bce05, // CS_Primary_GatherCopy_WithDepthMoment
    0xcfd83392ec9ae408, // CS_Primary_GatherCopy
    0xd1644714f77a1cc1, // CS_IrradianceCache_RadianceCopy
    0xdd300c5b7ad5fad2, // CS_Primary_GenerateSchedulerDispatchArgs
    0xe127e3469993ae80, // CS_IrradianceCache_GenerateShadeArgs
    0xe947e7be26d05c57, // CS_Primary_GenerateArgs
    0xf607780aa8e502d0, // CS_IrradianceCache_ShadowTrace_WithFar
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_sorted() {
        for table in [&WATER[..], &FOG[..], &GI[..]] {
            assert!(table.windows(2).all(|w| w[0] < w[1]));
        }
    }

    #[test]
    fn cascades_parsing() {
        assert_eq!(cascades(None), Vec::<usize>::new());
        assert_eq!(cascades(Some("0")), Vec::<usize>::new());
        assert_eq!(cascades(Some("off")), Vec::<usize>::new());
        assert_eq!(cascades(Some("1")), vec![2]);
        assert_eq!(cascades(Some("on")), vec![2]);
        assert_eq!(cascades(Some("2")), vec![2]);
        assert_eq!(cascades(Some(" 1, 2, 3 ")), vec![1, 2, 3]);
        assert_eq!(cascades(Some("2,4")), Vec::<usize>::new());
    }

    #[test]
    fn clear_cut_leaves_out_multi_view_and_atlas_tiles() {
        let mut atlas = Output { parity: 3, ..Output::default() };
        atlas.record_footprint([0, 0, 1], Some([2048, 0, 4096, 2048]));
        atlas.record_footprint([0, 0, 1], Some([0, 2048, 2048, 4096]));
        // Union rect covers whole 4096x4096 when same view; separate views cut cleanly:
        let mut multi = Output { parity: 3, ..Output::default() };
        multi.record_footprint([0, 1, 1], Some([0, 0, 2048, 2048]));
        multi.record_footprint([0, 3, 1], Some([0, 0, 2048, 2048]));
        let cut = cut_pieces(vec![RawPiece { slices: [0, 4], rects: None }], 0, &multi, 4, (2048, 2048)).unwrap();
        assert_eq!(cut, vec![RawPiece { slices: [0, 1], rects: None }, RawPiece { slices: [2, 1], rects: None }]);
    }
}
