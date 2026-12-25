//! Low-frequency passes of the title's at half rate, and its distant
//! shadow cascades on alternate frames, each by a switch of its own, off
//! unless set: `CAIPI_HALF_RATE_FOG`, `CAIPI_HALF_RATE_GI`,
//! `CAIPI_HALF_RATE_WATER`, `CAIPI_CASCADE_ALTERNATE`. On a frame a pass is
//! left out of, its work is not recorded, and what it wrote on the frame
//! before is read in its place. With none of them set nothing here runs:
//! every entry point returns at one load ([`on`]).
//!
//! **Which work.** A pass is one of the title's render phases (the number
//! in the title's record of the phase, `caipi::hooks` `phase_invoke`) and in
//! it either its draws and the clears of what they draw (a cascade's)
//! or the dispatches of a set of programs, by hash (the volumetric fog's
//! gathers, the irradiance cache's update, the ocean's FFT; the tables at
//! the end, from the names file of the title's programs). The phase is
//! named at the title's call of it, on the thread that records it, as the
//! card's time names it (`crate::cardzones::title_records`), and the name
//! carries the frame's plan ([`phase_scope`]): a list whose calls are
//! written down and translated elsewhere (`crate::list::thin`) carries the
//! plan in its words, and is translated as it was recorded ([`scope`]).
//!
//! **Which frames.** The plan is made where the title starts the run of a
//! frame's render phases (`caipi::subrender` `run_phases`, [`frame`]): a
//! pass whose phase was called since the last plan flips, and is left out
//! on one of its two flips. The offsets spread the passes over both frames
//! (the fog and the first cascade asked for on one, the irradiance cache,
//! the ocean and the second cascade on the other). Every [`SHIFT_EVERY`]
//! calls a frame a pass would be left out of runs: the frames it runs move
//! against the title's own frame count, which may pick the work of a frame
//! (a schedule of probes, a jitter). Without the frame hook a pass flips at
//! its own phase's call, and one that needs the plan outside its phase is
//! refused.
//!
//! **What must survive.** What a pass wrote is read on the next frame. On
//! the frames it runs its outputs are learned: the textures its draws
//! render to (a cascade's), the resources its programs' tables name for
//! unordered access (a pass of programs'), for [`PROBATION`] calls of its
//! phase before it is first left out. It is refused, and then runs on every
//! frame (said once, with why), where that cannot hold:
//! - the card shares the alias pool's memory between its members
//!   (`crate::cardmem::share_pool`): an output's memory is another
//!   resource's in another pass;
//! - an output is written on frames of one parity only (a pair of
//!   resources by frame): what would be read was not written;
//! - something else writes an output: a draw (a cascade's: within its
//!   footprint, the view and viewport its draws used), a dispatch of a
//!   program outside the set, a copy, or a clear outside the pass's phase
//!   (a cascade's clears, in its phase or not, are cut to leave out its
//!   footprint instead, [`cleared_depth`]);
//! - the title takes an output out of the undefined layout (a discard) and
//!   the layout it leaves the output in at the end of a frame is not known
//!   from its barriers: on a frame the pass is left out of, such an entry
//!   is made one out of that layout, without the discard
//!   ([`texture_entry`]).
//!
//! A cascade's dispatches (its casters' culling, a few hundredths of a
//! millisecond) run on every frame: whatever reads their lists, in its
//! phase or after, finds the frame's.
//!
//! A pass of programs leaves out only those it saw run on most of the
//! frames it learned from (not one that runs on an event, which would be
//! lost). An output that turns up later sends the pass back to learning
//! (the work that writes it runs on that frame); after [`AGAIN_MOST`] times
//! the pass is refused.
//!
//! Not seen here: writes through root views (buffer addresses, no table),
//! and parts of one buffer that the title gives out anew on every frame.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex, MutexGuard};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_CLEAR_FLAGS, D3D12_DEPTH_STENCIL_VIEW_DESC, D3D12_DSV_DIMENSION_TEXTURE2D, D3D12_DSV_DIMENSION_TEXTURE2DARRAY,
    D3D12_RENDER_TARGET_VIEW_DESC, D3D12_RTV_DIMENSION_TEXTURE2D, D3D12_RTV_DIMENSION_TEXTURE2DARRAY, D3D12_VIEWPORT,
    ID3D12Resource,
};

use crate::descriptor::RtvRecord;
use crate::host::{Host, HostList};
use crate::object::This;

/// Calls of its phase a pass learns from before it is first left out, and
/// again after an output turned up that it had not seen.
const PROBATION: u32 = 16;
/// Of those, the least that must hold work of the pass, and that a program
/// of a pass of programs must run in to be left out: the phase may run
/// empty on some frames, and a program that runs on an event is kept.
const STEADY: u32 = 12;
/// Times a pass may go back to learning before it is refused.
const AGAIN_MOST: u8 = 4;
/// Learnings in a row that may end without enough work before the pass is
/// refused (its phase runs on too few frames).
const WINDOWS_MOST: u8 = 32;
/// Calls of its phase between two frames a pass runs in a row.
const SHIFT_EVERY: u32 = 32;
/// While a pass learns, every how many frames the dispatches outside it are
/// looked at for writes to its outputs.
const CHECK_EVERY: u64 = 3;
/// Frames between two lines of what was left out.
const REPORT_EVERY: u64 = 1800;
/// The most (before, after) layout pairs a texture range's barriers are
/// followed by, and the most ranges a texture's are.
const PAIRS: usize = 8;
const RANGES: usize = 16;
/// D3D12_BARRIER_LAYOUT_UNDEFINED.
const UNDEFINED: u32 = u32::MAX;

/// What a pass leaves out of its phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    /// The dispatches of these programs (sorted hashes).
    Programs(&'static [u64]),
    /// Everything: draws, dispatches, clears.
    Whole,
}

/// A pass's states.
const LEARNS: u8 = 0;
const HALF: u8 = 1;
const REFUSED: u8 = 2;

struct Pass {
    /// Its switch and what it leaves out, for the log.
    name: &'static str,
    phase: u32,
    what: What,
    /// Left out where its flip is not this (0 or 1).
    offset: u8,
    flip: AtomicU8,
    /// Its phase was called since the last plan.
    invoked: AtomicBool,
    /// Plans made after a call of its phase.
    invocations: AtomicU32,
    state: AtomicU8,
    /// The invocation its learning began at.
    from: AtomicU32,
    again: AtomicU8,
    windows: AtomicU8,
    /// Invocations with work of the pass since its learning began, by the
    /// frame's parity, and the last one counted (plus one).
    work: [AtomicU32; 2],
    worked: AtomicU32,
}

impl Pass {
    fn new(name: &'static str, phase: u32, what: What, offset: u8) -> Self {
        Self {
            name,
            phase,
            what,
            offset,
            flip: AtomicU8::new(0),
            invoked: AtomicBool::new(false),
            invocations: AtomicU32::new(0),
            state: AtomicU8::new(LEARNS),
            from: AtomicU32::new(0),
            again: AtomicU8::new(0),
            windows: AtomicU8::new(0),
            work: [AtomicU32::new(0), AtomicU32::new(0)],
            worked: AtomicU32::new(0),
        }
    }

    fn state(&self) -> u8 {
        self.state.load(Relaxed)
    }

    /// Work of the pass seen in the invocation now recorded.
    fn note_work(&self, parity: u8) {
        let at = self.invocations.load(Relaxed) + 1;
        if self.worked.swap(at, Relaxed) != at {
            self.work[usize::from(parity & 1)].fetch_add(1, Relaxed);
        }
    }

    /// Learns from invocation `at` on, from nothing.
    fn restart(&self, at: u32) {
        self.from.store(at, Relaxed);
        self.work.iter().for_each(|w| w.store(0, Relaxed));
        self.worked.store(0, Relaxed);
    }
}

static PASSES: LazyLock<Vec<Pass>> = LazyLock::new(passes);
static ON: LazyLock<bool> = LazyLock::new(|| !PASSES.is_empty());
/// Passes that learn.
static LEARNING: AtomicU32 = AtomicU32::new(0);

/// The pass of each of the title's phase numbers.
static PASS_OF: LazyLock<[u8; 256]> = LazyLock::new(|| {
    let mut of = [NO_PASS; 256];
    for (i, p) in PASSES.iter().enumerate() {
        of[p.phase as usize] = i as u8;
    }
    of
});
const NO_PASS: u8 = u8::MAX;

/// Whether any pass is at half rate in this run.
#[inline]
pub fn on() -> bool {
    *ON
}

const CASCADES: [&str; 4] = [
    "CAIPI_CASCADE_ALTERNATE: shadow cascade 0 (phase 23)",
    "CAIPI_CASCADE_ALTERNATE: shadow cascade 1 (phase 24)",
    "CAIPI_CASCADE_ALTERNATE: shadow cascade 2 (phase 25)",
    "CAIPI_CASCADE_ALTERNATE: shadow cascade 3 (phase 26)",
];

fn passes() -> Vec<Pass> {
    let mut passes = Vec::new();
    if caipi_core::switch::on("CAIPI_HALF_RATE_FOG") {
        passes.push(Pass::new("CAIPI_HALF_RATE_FOG: the volumetric fog's raymarch (phase 11)", 11, What::Programs(&FOG), 0));
    }
    if caipi_core::switch::on("CAIPI_HALF_RATE_GI") {
        passes.push(Pass::new("CAIPI_HALF_RATE_GI: the irradiance cache's update (phase 1)", 1, What::Programs(&GI), 1));
    }
    if caipi_core::switch::on("CAIPI_HALF_RATE_WATER") {
        passes.push(Pass::new("CAIPI_HALF_RATE_WATER: the ocean's FFT (phase 17)", 17, What::Programs(&WATER), 1));
    }
    let asked = std::env::var("CAIPI_CASCADE_ALTERNATE").ok();
    for (n, cascade) in cascades(asked.as_deref()).into_iter().enumerate() {
        passes.push(Pass::new(CASCADES[cascade], 23 + cascade as u32, What::Whole, (n % 2) as u8));
    }
    if caipi_core::switch::on("CAIPI_LOCAL_SHADOW_ALT") {
        passes.push(Pass::new("CAIPI_LOCAL_SHADOW_ALT: local light paraboloid shadows (phase 21)", 21, What::Whole, 1));
    }
    if !passes.is_empty() {
        let names: Vec<&str> = passes.iter().map(|p| p.name).collect();
        tracing::info!(
            "half rate: {} left out of every other frame, each once it has learned from {PROBATION} calls of its phase: {}",
            passes.len(),
            names.join("; ")
        );
    }
    LEARNING.store(passes.len() as u32, Relaxed);
    passes
}

/// The cascades `CAIPI_CASCADE_ALTERNATE` asks for: a list of 1 to 3 (the
/// nearest, 0, is not offered); an on word alone is cascade 2, the
/// heaviest; an off word or nothing, none.
fn cascades(value: Option<&str>) -> Vec<usize> {
    let Some(value) = value.map(str::trim) else { return Vec::new() };
    match value.to_ascii_lowercase().as_str() {
        "" | "0" | "off" | "false" | "no" => return Vec::new(),
        "1" | "on" | "true" | "yes" => return vec![2],
        _ => {}
    }
    let mut out = Vec::new();
    for part in value.split([',', ' ', ';']).filter(|p| !p.is_empty()) {
        match part.parse::<usize>() {
            Ok(c @ 1..=3) => {
                if !out.contains(&c) {
                    out.push(c);
                }
            }
            _ => {
                tracing::warn!("CAIPI_CASCADE_ALTERNATE: {value:?} is not a list of cascades 1 to 3 (2, or 2,3): off");
                return Vec::new();
            }
        }
    }
    out
}

fn pass_of(phase: u32) -> Option<usize> {
    PASS_OF.get(phase as usize).copied().filter(|&i| i != NO_PASS).map(usize::from)
}

fn bit(i: usize) -> u8 {
    1 << i
}

fn bits(mask: u8) -> impl Iterator<Item = usize> {
    (0..8).filter(move |&i| mask & bit(i) != 0)
}

/// Moves pass `p` from state `from` to `to`, if it is in `from`.
fn move_state(p: &Pass, from: u8, to: u8) -> bool {
    let moved = p.state.compare_exchange(from, to, Relaxed, Relaxed).is_ok();
    if moved {
        if from == LEARNS {
            LEARNING.fetch_sub(1, Relaxed);
        }
        if to == LEARNS {
            LEARNING.fetch_add(1, Relaxed);
        }
    }
    moved
}

fn refuse(i: usize, why: &str) {
    let p = &PASSES[i];
    if probing() {
        static SAID: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
        let line = format!("{}: {why}", p.name);
        if SAID.lock().unwrap_or_else(|e| e.into_inner()).insert(line.clone()) {
            trace("would-refuse", format_args!("{line}"));
        }
        return;
    }
    loop {
        let state = p.state();
        if state == REFUSED {
            return;
        }
        if move_state(p, state, REFUSED) {
            tracing::warn!("half rate: {} runs on every frame from here on: {why}", p.name);
            return;
        }
    }
}

/// Pass `i` learns again, if it was at half rate (`why`: an output it had
/// not seen).
fn again(i: usize, why: &str) {
    let p = &PASSES[i];
    if !move_state(p, HALF, LEARNS) {
        return;
    }
    if p.again.fetch_add(1, Relaxed) + 1 > AGAIN_MOST {
        refuse(i, "its outputs keep changing");
        return;
    }
    p.restart(p.invocations.load(Relaxed));
    tracing::info!("half rate: {} learns again: {why}", p.name);
}

/// The frame's plan: the passes left out of it.
static PLAN: AtomicU8 = AtomicU8::new(0);
/// The parity of the frame, by pass, at its last plan.
static PARITY: AtomicU8 = AtomicU8::new(0);
/// Plans made at the title's runs of its render phases ([`frame`]).
static FRAMES: AtomicU64 = AtomicU64::new(0);
/// The camera's position in the world at the last plan ([`frame`], read on
/// the title's render thread), for `CAIPI_CASCADE_HOLD` (`crate::draw`).
static FRAME_EYE: Mutex<Option<[f32; 3]>> = Mutex::new(None);

/// The camera's position in the world at the last plan, as the title's
/// render thread had it ([`frame`]); `None` without a camera source for
/// this build. The translator threads that read the sun's cascade struct
/// have no title thread record of their own, and the upscaler's camera
/// (`crate::dlssfg::last_eye`) is read only with frame generation on.
pub(crate) fn frame_eye() -> Option<[f32; 3]> {
    *FRAME_EYE.lock().unwrap_or_else(|e| e.into_inner())
}

fn set_bit(mask: &AtomicU8, i: usize, on: bool) {
    if on {
        mask.fetch_or(bit(i), Relaxed);
    } else {
        mask.fetch_and(!bit(i), Relaxed);
    }
}

/// Where the title starts the run of a frame's render phases, on its render
/// thread, before any phase of it is called: the frame's plan.
pub fn frame() {
    if !on() {
        return;
    }
    // (Read before the plan's number moves: a translator that sees the new
    // number sees this frame's camera.)
    if crate::draw::cascade_hold_on() {
        let eye = crate::dlssfg::eye_here().filter(|e| e.iter().all(|v| v.is_finite()));
        *FRAME_EYE.lock().unwrap_or_else(|e| e.into_inner()) = eye;
    }
    let n = FRAMES.fetch_add(1, Relaxed) + 1;
    SEQUENCE.store(0, Relaxed);
    for i in 0..PASSES.len() {
        advance(i, Some(n));
    }
    if n % REPORT_EVERY == 0 {
        report();
    }
}

/// `CAIPI_CASCADE_EVERY=N` (2..=4, default 2): cadence for `CAIPI_CASCADE_ALTERNATE`
/// passes (2 = draw 1 of every 2 frames; 3 = draw 1 of every 3 frames, skipping 2/3).
fn cascade_every() -> u32 {
    static N: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        let n = std::env::var("CAIPI_CASCADE_EVERY")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(2)
            .clamp(2, 4);
        if n > 2 {
            tracing::info!(every = n, "half rate: shadow cascades drawn 1 in {n} frames (CAIPI_CASCADE_EVERY)");
        }
        n
    })
}

/// Pass `i`'s part of the plan of frame `frame` (none: made at its own
/// phase's call): flipped if its phase was called since the last, and left
/// out on its offset's flip once it has learned.
fn advance(i: usize, frame: Option<u64>) {
    let p = &PASSES[i];
    if !p.invoked.swap(false, Relaxed) {
        return;
    }
    let n = p.invocations.fetch_add(1, Relaxed) + 1;
    let is_cascade = (23..=26).contains(&p.phase);
    let every = if is_cascade { cascade_every() } else { 2 };
    let mut flip = p.flip.load(Relaxed) ^ 1;
    if every == 2 && n % SHIFT_EVERY == 0 && flip ^ p.offset == 1 {
        flip ^= 1;
    }
    p.flip.store(flip, Relaxed);
    if p.state() == LEARNS {
        decide(i, n);
    }
    set_bit(&PARITY, i, frame.map_or(flip, |n| (n & 1) as u8) == 1);
    let skip = if every > 2 {
        !((n + u32::from(p.offset)).is_multiple_of(every))
    } else {
        flip ^ p.offset == 1
    };
    set_bit(&PLAN, i, p.state() == HALF && skip);
}

/// At the title's call of render phase `id`, on the thread that records
/// it: the name its work is recorded under, `base` (the card's time's) or
/// that with the frame's plan behind it.
pub fn phase_scope(id: u32, base: Option<&'static str>) -> Option<&'static str> {
    if !on() {
        return base;
    }
    let pass = pass_of(id);
    if let Some(i) = pass {
        PASSES[i].invoked.store(true, Relaxed);
        // (No plan at the run of the phases: the pass flips at its call.)
        if FRAMES.load(Relaxed) == 0 {
            advance(i, None);
        }
    }
    let plan = PLAN.load(Relaxed);
    let parity = match pass {
        Some(i) if LEARNING.load(Relaxed) > 0 => PARITY.load(Relaxed) >> i & 1,
        _ => 0,
    };
    if plan == 0 && parity == 0 {
        return base;
    }
    Some(variant(id, base, plan, parity))
}

/// What a phase's name with a plan behind it ends in: ` [half rate <plan>/<parity>]`.
const MARK: &str = " [half rate ";

/// `base` with `plan` and `parity` behind it, made once.
fn variant(id: u32, base: Option<&'static str>, plan: u8, parity: u8) -> &'static str {
    static MADE: Mutex<Option<HashMap<(u32, u8, u8), &'static str>>> = Mutex::new(None);
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    made.get_or_insert_with(HashMap::new).entry((id, plan, parity)).or_insert_with(|| {
        let base = base.map_or_else(|| format!("phase {id}"), str::to_owned);
        Box::leak(format!("{base}{MARK}{plan:02x}/{parity}]").into_boxed_str())
    })
}

/// What the title records on a thread, as its phase's name says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Now {
    /// The pass whose phase it is ([`NO_PASS`]: none).
    pass: u8,
    /// The frame's plan.
    plan: u8,
    /// The frame's parity (0 or 1; 0 once no pass learns).
    parity: u8,
    /// A phase is named at all.
    named: bool,
}

impl Now {
    const NONE: Now = Now { pass: NO_PASS, plan: 0, parity: 0, named: false };

    fn pass(self) -> Option<usize> {
        (self.pass != NO_PASS).then_some(usize::from(self.pass))
    }

    fn skips(self, i: usize) -> bool {
        self.plan & bit(i) != 0
    }
}

thread_local! {
    static NOW: Cell<Now> = const { Cell::new(Now::NONE) };
    /// The last draw looked at on this thread ([`draw`]), as a number, and
    /// whether it ran where its pass is left out.
    static DRAWN: Cell<(u64, bool)> = const { Cell::new((0, false)) };
}

/// Plans made so far (`crate::draw`'s `CAIPI_CASCADE_HOLD`: once a frame).
pub(crate) fn frames() -> u64 {
    FRAMES.load(Relaxed)
}

/// For `CAIPI_CASCADE_HOLD` (`crate::draw`): on this thread's recording, the
/// shadow cascades at half rate (bit `i`: cascade `i`) and those of them left
/// out of its frame; None outside a named phase or with no cascade at half
/// rate.
pub(crate) fn cascades_now() -> Option<(u8, u8)> {
    if !on() {
        return None;
    }
    let now = NOW.get();
    if !now.named {
        return None;
    }
    let (mut half, mut skipped) = (0u8, 0u8);
    for (i, p) in PASSES.iter().enumerate() {
        if matches!(p.what, What::Whole) && (23..=26).contains(&p.phase) && p.state() == HALF {
            let c = (p.phase - 23) as u8;
            half |= 1 << c;
            if now.skips(i) {
                skipped |= 1 << c;
            }
        }
    }
    (half != 0).then_some((half, skipped))
}

/// What `scope`, a phase's name as [`phase_scope`] gave it, says.
fn parse(scope: Option<&str>) -> Now {
    let Some(scope) = scope else { return Now::NONE };
    let id = scope
        .strip_prefix("phase ")
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|digits| digits.parse::<u32>().ok());
    let (plan, parity) = scope
        .rfind(MARK)
        .and_then(|at| {
            let (plan, parity) = scope[at + MARK.len()..].strip_suffix(']')?.split_once('/')?;
            Some((u8::from_str_radix(plan, 16).ok()?, parity.parse::<u8>().ok()?))
        })
        .unwrap_or((0, 0));
    Now { pass: id.and_then(pass_of).map_or(NO_PASS, |i| i as u8), plan, parity: parity & 1, named: true }
}

/// What the title records on this thread from here on, by its phase's name
/// (`crate::cardzones::title_records`, and the translation of lists whose
/// calls were written down).
pub fn scope(scope: Option<&'static str>) {
    if on() {
        NOW.set(parse(scope));
    }
}

/// What was left out and made since the last line.
static SKIPPED_DRAWS: AtomicU64 = AtomicU64::new(0);
static SKIPPED_DISPATCHES: AtomicU64 = AtomicU64::new(0);
static SKIPPED_CLEARS: AtomicU64 = AtomicU64::new(0);
static CUT_CLEARS: AtomicU64 = AtomicU64::new(0);
static ENTRIES_FROM: AtomicU64 = AtomicU64::new(0);
static ENTRIES_DROPPED: AtomicU64 = AtomicU64::new(0);
static DISCARDS_KEPT: AtomicU64 = AtomicU64::new(0);
/// By pass: clears of an output on a frame it is left out of, cut and kept
/// whole (`CAIPI_HALF_RATE_TRACE`'s line).
static CUT_BY: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static KEPT_BY: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
/// Dispatches that write an output on a frame its pass is left out of.
static WRITTEN_BY_DISPATCH: AtomicU64 = AtomicU64::new(0);

/// Whether a discard out of a defined layout of an output, on a frame its
/// pass is left out of, loses its discard flag (`CAIPI_HALF_RATE_DISCARD_FIX=0`
/// keeps it, as before).
fn discard_fix() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        !matches!(std::env::var("CAIPI_HALF_RATE_DISCARD_FIX").ok().as_deref().map(str::trim), Some("0" | "off" | "false" | "no"))
    });
    *ON
}

/// `CAIPI_HALF_RATE_TRACE=1`: lines of what touches the passes' outputs (at
/// most [`TRACE_MOST`] of each kind), and counts by pass in the report.
pub(crate) fn tracing_on() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| caipi_core::switch::on("CAIPI_HALF_RATE_TRACE") || probing());
    *ON
}
const TRACE_MOST: u32 = 80;
/// The same, for a probe ([`probing`]).
const PROBE_MOST: u32 = 600;

/// `CAIPI_HALF_RATE_PROBE=1` (diagnostic, implies the trace): no pass is
/// ever left out or refused. Every reason one would be refused for is said
/// once instead, with, for a write by another program, the views of both
/// sides; and every dispatch that writes or reads (table views) a resource
/// so shared is listed on the few frames after ([`PROBE_FRAMES`]). Draws'
/// reads and writes through root views are not seen.
fn probing() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| caipi_core::switch::on("CAIPI_HALF_RATE_PROBE"));
    *ON
}
/// Frames a probe lists the touches of a shared resource on.
const PROBE_FRAMES: u64 = 3;

thread_local! {
    /// The table views of the dispatch looked at, while tracing: resource,
    /// written (unordered access), its view's description.
    static VIEWS: std::cell::RefCell<Vec<(usize, bool, Option<[u32; 10]>)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A dispatch's table views are about to be noted ([`note_view`]).
pub(crate) fn views_begin() {
    VIEWS.with_borrow_mut(Vec::clear);
}

/// A table view of the dispatch looked at (`CAIPI_HALF_RATE_TRACE`).
pub(crate) fn note_view(resource: usize, written: bool, desc: Option<[u32; 10]>) {
    VIEWS.with_borrow_mut(|v| v.push((resource, written, desc)));
}

fn view_of(resource: usize, written: bool) -> Option<[u32; 10]> {
    VIEWS.with_borrow(|v| v.iter().find(|&&(r, w, _)| r == resource && w == written).and_then(|&(_, _, d)| d))
}

/// A view's description as a line names it: a buffer's elements and their
/// bytes (a range of bytes, where the stride or a raw view gives it), a
/// texture's words.
fn describe_view(desc: Option<[u32; 10]>, unordered: bool) -> String {
    let Some(d) = desc else { return "no description".to_owned() };
    if d[1] == 1 {
        // (`D3D12_BUFFER_UAV` from the second word on, `D3D12_BUFFER_SRV`
        // from the fourth, after the component mapping and its padding.)
        let at = if unordered { 2 } else { 4 };
        let first = u64::from(d[at]) | u64::from(d[at + 1]) << 32;
        let (count, stride, flags) = (u64::from(d[at + 2]), u64::from(d[at + 3]), d[8]);
        // (A raw view's elements are words; a typed one's size is its format's.)
        let size = if stride != 0 { Some(stride) } else if flags & 1 != 0 { Some(4) } else { None };
        match size {
            Some(s) => format!(
                "buffer elements {first}..{} stride {stride} format {} flags {flags:#x}: bytes {:#x}..{:#x}",
                first + count,
                d[0],
                first * s,
                (first + count) * s
            ),
            None => format!("buffer elements {first}..{} typed format {} flags {flags:#x}", first + count, d[0]),
        }
    } else {
        format!("texture view {d:?}")
    }
}

/// A probe's frames of listing touches of shared resources, from the first
/// shared one on.
static PROBE_FROM: AtomicU64 = AtomicU64::new(0);
/// Dispatches recorded since the frame's plan (their order in it).
static SEQUENCE: AtomicU32 = AtomicU32::new(0);
static SHARED: LazyLock<Mutex<HashSet<usize>>> = LazyLock::new(Default::default);

/// A probe lists dispatch `program`'s touches of shared resources, in its
/// frames of doing so.
fn probe_touches(program: u64, now: Now) {
    let from = PROBE_FROM.load(Relaxed);
    let frame = FRAMES.load(Relaxed);
    if from == 0 || frame < from || frame >= from + PROBE_FRAMES {
        return;
    }
    let seq = SEQUENCE.fetch_add(1, Relaxed);
    let shared = SHARED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let views: Vec<_> = VIEWS.with_borrow(|v| v.iter().filter(|(r, ..)| shared.contains(r)).copied().collect());
    for (r, written, desc) in views {
        trace(
            "touch",
            format_args!(
                "#{seq} phase {} program {program:016x} {} {r:#x}: {}",
                now.pass,
                if written { "writes" } else { "reads" },
                describe_view(desc, written)
            ),
        );
    }
}

fn trace(kind: &'static str, line: std::fmt::Arguments<'_>) {
    if !tracing_on() {
        return;
    }
    static SAID: Mutex<Option<HashMap<&'static str, u32>>> = Mutex::new(None);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    let n = said.get_or_insert_with(HashMap::new).entry(kind).or_insert(0);
    if *n >= if probing() { PROBE_MOST } else { TRACE_MOST } {
        return;
    }
    *n += 1;
    let frame = FRAMES.load(Relaxed);
    tracing::info!("half rate trace [{kind} {n}] frame {frame}: {line}");
}

fn report() {
    let take = |n: &AtomicU64| n.swap(0, Relaxed);
    let states: Vec<String> = PASSES
        .iter()
        .map(|p| {
            let state = match p.state() {
                LEARNS => "learning",
                HALF => "at half rate",
                _ => "refused",
            };
            format!("{} {state}", p.name)
        })
        .collect();
    tracing::info!(
        "half rate, over the last {REPORT_EVERY} frames: {} draws, {} dispatches and {} clears left out, {} clears cut, {} \
         barrier entries made out of a known layout and {} dropped; {}",
        take(&SKIPPED_DRAWS),
        take(&SKIPPED_DISPATCHES),
        take(&SKIPPED_CLEARS),
        take(&CUT_CLEARS),
        take(&ENTRIES_FROM),
        take(&ENTRIES_DROPPED),
        states.join("; ")
    );
    let kept = take(&DISCARDS_KEPT);
    if kept > 0 || tracing_on() {
        let by: Vec<String> = PASSES
            .iter()
            .enumerate()
            .map(|(i, p)| format!("{}: {} cut, {} whole", p.name, take(&CUT_BY[i]), take(&KEPT_BY[i])))
            .collect();
        tracing::info!(
            "half rate, over the last {REPORT_EVERY} frames: {kept} discards of an output kept from on a frame it is left out \
             of (CAIPI_HALF_RATE_DISCARD_FIX), {} dispatches writing an output on such a frame; clears of an output on such a \
             frame by pass: {}",
            take(&WRITTEN_BY_DISPATCH),
            by.join("; ")
        );
    }
}

/// What is known of a resource as a pass's output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Output {
    /// The parities of the frames it was written on while its pass learned
    /// (bits 0 and 1).
    parity: u8,
    /// The view its draws wrote it through: mip, first slice, slices.
    view: Option<[u32; 3]>,
    /// The rectangle its draws' viewports covered (left, top, right,
    /// bottom); none: all of the view.
    rect: Option<[i32; 4]>,
    /// Written through more than one view, or by a dispatch: no footprint.
    whole: bool,
    /// Cleared outside its pass's phase (the plan is needed there).
    cleared_outside: bool,
}

impl Output {
    /// Its footprint grows by a draw's.
    fn drawn(&mut self, view: [u32; 3], rect: Option<[i32; 4]>) {
        match self.view {
            None if !self.whole => {
                self.view = Some(view);
                self.rect = rect;
            }
            Some(v) if v == view => {
                self.rect = match (self.rect, rect) {
                    (Some(a), Some(b)) => Some([a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]),
                    _ => None,
                }
            }
            _ => self.whole = true,
        }
    }
}

/// A barrier's subresource range (`D3D12_BARRIER_SUBRESOURCE_RANGE`: first
/// mip or a subresource index, mips (0: the index form), first slice,
/// slices, first plane, planes).
type Sub = [u32; 6];

/// Whether two ranges may name a subresource in common (one in the index
/// form: unless it is the other).
fn subs_meet(a: Sub, b: Sub) -> bool {
    if a == b || a[1] == 0 || b[1] == 0 {
        return true;
    }
    let meet = |f: u32, n: u32, g: u32, m: u32| f < g.saturating_add(m) && g < f.saturating_add(n);
    meet(a[0], a[1], b[0], b[1]) && meet(a[2], a[3], b[2], b[3]) && meet(a[4], a[5].max(1), b[4], b[5].max(1))
}

/// The layout moves of the title's barriers on one range of a texture.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Chain {
    /// (before, after) pairs, at most [`PAIRS`].
    pairs: Vec<(u32, u32)>,
    full: bool,
}

impl Chain {
    fn add(&mut self, layout: [u32; 2]) {
        let pair = (layout[0], layout[1]);
        if !self.pairs.contains(&pair) {
            if self.pairs.len() == PAIRS {
                self.full = true;
            } else {
                self.pairs.push(pair);
            }
        }
    }

    fn undefined(&self) -> bool {
        self.pairs.iter().any(|&(before, _)| before == UNDEFINED)
    }

    /// The layout a frame leaves the range in: the one layout the moves go
    /// to and none goes on from, if there is one and it is not the
    /// undefined layout.
    fn end(&self) -> Option<u32> {
        if self.full {
            return None;
        }
        let moves = || self.pairs.iter().filter(|(before, after)| before != after);
        let mut ends = moves().map(|&(_, after)| after).filter(|&after| !moves().any(|&(before, _)| before == after));
        let end = ends.next()?;
        (ends.all(|e| e == end) && end != UNDEFINED).then_some(end)
    }
}

/// The chains of a texture's ranges.
#[derive(Clone, Debug, Default)]
struct Chains {
    by: Vec<(Sub, Chain)>,
    /// Ranges that meet, or too many: no range is followed.
    mixed: bool,
    /// Passes whose output it is that it is taken out of the undefined
    /// layout for outside their phase.
    undefined_outside: u8,
}

impl Chains {
    /// The move `layout` of range `sub`: the range's place.
    fn add(&mut self, layout: [u32; 2], sub: Sub) -> Option<usize> {
        let at = match self.by.iter().position(|(s, _)| *s == sub) {
            Some(at) => at,
            None if self.by.len() == RANGES => {
                self.mixed = true;
                return None;
            }
            None => {
                self.mixed |= self.by.iter().any(|(s, _)| subs_meet(*s, sub));
                self.by.push((sub, Chain::default()));
                self.by.len() - 1
            }
        };
        self.by[at].1.add(layout);
        Some(at)
    }

    fn end(&self, at: Option<usize>) -> Option<u32> {
        if self.mixed {
            return None;
        }
        self.by.get(at?)?.1.end()
    }

    /// Whether each range taken out of the undefined layout has an end.
    fn known(&self) -> bool {
        let undefined = self.by.iter().any(|(_, c)| c.undefined());
        !undefined || (!self.mixed && self.by.iter().all(|(_, c)| !c.undefined() || c.end().is_some()))
    }
}

/// What the passes have learned, under one lock.
#[derive(Default)]
struct Book {
    /// The passes each resource is an output of.
    index: HashMap<usize, u8>,
    outputs: HashMap<(u8, usize), Output>,
    chains: HashMap<usize, Chains>,
    /// A pass's programs: the learning they were seen in (its first
    /// invocation), the last invocation (plus one) and invocations seen.
    programs: HashMap<(u8, u64), (u32, u32, u32)>,
    /// The programs a pass leaves out.
    steady: HashSet<(u8, u64)>,
    /// While tracing: the programs of a pass that wrote each of its
    /// outputs, and through which view (a few).
    writers: HashMap<usize, Vec<(u64, Option<[u32; 10]>)>>,
}

static BOOK: LazyLock<Mutex<Book>> = LazyLock::new(Default::default);

fn book() -> MutexGuard<'static, Book> {
    BOOK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A filter of the resources that are an output of any pass, 4096 bits: one
/// that is not in it is none's, at one load.
static BLOOM: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];
/// Outputs added: a thread looks again at a draw it looked at.
static GENERATION: AtomicU32 = AtomicU32::new(0);

fn bloom_at(resource: usize) -> (usize, u64) {
    let h = (resource as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 52;
    ((h >> 6) as usize, 1 << (h & 63))
}

fn bloom(resource: usize) -> bool {
    let (word, b) = bloom_at(resource);
    BLOOM[word].load(Relaxed) & b != 0
}

/// What a draw wrote: its view and viewport's rectangle.
type Drawn = Option<([u32; 3], Option<[i32; 4]>)>;

impl Book {
    /// Pass `i` writes `resource` on a frame of `parity` (`skipped`: one it
    /// is left out of), through a view within a rectangle for a draw:
    /// whether it was known as an output.
    fn wrote(&mut self, i: usize, resource: usize, parity: u8, drawn: Drawn, skipped: bool) -> bool {
        let state = PASSES[i].state();
        if state == REFUSED {
            return true;
        }
        if let Some(o) = self.outputs.get_mut(&(i as u8, resource)) {
            if !skipped {
                if state == LEARNS {
                    o.parity |= 1 << (parity & 1);
                }
                match drawn {
                    Some((view, rect)) => o.drawn(view, rect),
                    None => o.whole = true,
                }
            }
            return true;
        }
        let mut o = Output { parity: 1 << (parity & 1), ..Output::default() };
        match drawn {
            Some((view, rect)) => o.drawn(view, rect),
            None => o.whole = true,
        }
        self.outputs.insert((i as u8, resource), o);
        *self.index.entry(resource).or_insert(0) |= bit(i);
        let (word, b) = bloom_at(resource);
        BLOOM[word].fetch_or(b, Relaxed);
        GENERATION.fetch_add(1, Relaxed);
        again(i, &format!("an output it had not seen ({resource:#x}), written on this frame"));
        false
    }

    /// A draw outside pass `q`'s work wrote `texture`, one of its outputs,
    /// through `view` within `rect`.
    fn drawn_outside(&mut self, q: usize, texture: usize, view: [u32; 3], rect: Option<[i32; 4]>) {
        match PASSES[q].what {
            What::Programs(_) => refuse(q, &format!("a draw writes one of its outputs ({texture:#x})")),
            What::Whole => {
                let Some(o) = self.outputs.get(&(q as u8, texture)) else { return };
                if o.whole || o.view.is_none_or(|v| ranges_meet(v, view) && rects_meet(o.rect, rect)) {
                    refuse(q, &format!("a draw outside its phase writes within its footprint ({texture:#x})"));
                }
            }
        }
    }
}

/// Two views' ranges (mip, first slice, slices) name a subresource in common.
fn ranges_meet(a: [u32; 3], b: [u32; 3]) -> bool {
    a[0] == b[0] && a[1] < b[1].saturating_add(b[2]) && b[1] < a[1].saturating_add(a[2])
}

/// Two rectangles meet (none: all of the view).
fn rects_meet(a: Option<[i32; 4]>, b: Option<[i32; 4]>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3],
        _ => true,
    }
}

/// The rectangle a draw's first viewport covers.
fn viewport_rect(viewports: &[D3D12_VIEWPORT]) -> Option<[i32; 4]> {
    let v = viewports.first()?;
    if !(v.Width > 0.0 && v.Height > 0.0) {
        return None;
    }
    Some([
        v.TopLeftX.floor() as i32,
        v.TopLeftY.floor() as i32,
        (v.TopLeftX + v.Width).ceil() as i32,
        (v.TopLeftY + v.Height).ceil() as i32,
    ])
}

/// A view of every slice: what is not known of a view.
const EVERY: [u32; 3] = [0, 0, u32::MAX];

/// The subresources a target or depth view names: mip, first slice, slices.
fn view_range(record: &RtvRecord, depth: bool) -> [u32; 3] {
    if depth {
        let Some(d) = record.depth_desc() else { return EVERY };
        // SAFETY: the union's member the dimension names.
        unsafe {
            match d.ViewDimension {
                D3D12_DSV_DIMENSION_TEXTURE2D => [d.Anonymous.Texture2D.MipSlice, 0, 1],
                D3D12_DSV_DIMENSION_TEXTURE2DARRAY => {
                    let a = d.Anonymous.Texture2DArray;
                    [a.MipSlice, a.FirstArraySlice, a.ArraySize]
                }
                _ => EVERY,
            }
        }
    } else {
        let Some(d) = record.desc() else { return EVERY };
        // SAFETY: as above.
        unsafe {
            match d.ViewDimension {
                D3D12_RTV_DIMENSION_TEXTURE2D => [d.Anonymous.Texture2D.MipSlice, 0, 1],
                D3D12_RTV_DIMENSION_TEXTURE2DARRAY => {
                    let a = d.Anonymous.Texture2DArray;
                    [a.MipSlice, a.FirstArraySlice, a.ArraySize]
                }
                _ => EVERY,
            }
        }
    }
}

/// Whether a target or depth view is of an array's slices.
fn array_view(record: &RtvRecord, depth: bool) -> bool {
    if depth {
        record.depth_desc().is_some_and(|d| d.ViewDimension == D3D12_DSV_DIMENSION_TEXTURE2DARRAY)
    } else {
        record.desc().is_some_and(|d| d.ViewDimension == D3D12_RTV_DIMENSION_TEXTURE2DARRAY)
    }
}

/// `view` within a texture of `slices` slices.
fn clamp(view: [u32; 3], slices: u32) -> [u32; 3] {
    let first = view[1].min(slices);
    [view[0], first, view[2].min(slices - first)]
}

/// A record's words, as a number's input.
fn record_words(r: &RtvRecord) -> [u64; 5] {
    const _: () = assert!(size_of::<RtvRecord>() == 40);
    // SAFETY: `RtvRecord` is `repr(C)`, two u32, a pointer and six u32:
    // 40 bytes of plain words, no padding.
    unsafe { std::mem::transmute_copy(r) }
}

/// The parts of rectangle `c` outside rectangle `f` (left, top, right,
/// bottom): at most four.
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

/// A part of a clear: slices (first, count) of its view's mip, and
/// rectangles (none: all of each slice).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Piece {
    slices: [u32; 2],
    rects: Option<Vec<[i32; 4]>>,
}

/// `pieces` of a clear at `mip` of a texture of `slices` slices and `size`
/// (at that mip), less the footprint of output `o` (a cascade's).
fn cut(pieces: Vec<Piece>, mip: u32, o: &Output, slices: u32, size: (i32, i32)) -> Result<Vec<Piece>, &'static str> {
    if o.whole {
        return Err("a clear outside its phase clears an output it draws through more than one view");
    }
    let Some(f) = o.view else { return Err("a clear outside its phase clears an output it does not draw") };
    let f = clamp(f, slices);
    if f[0] != mip {
        return Ok(pieces);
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
            out.push(Piece { slices: [first, a - first], rects: piece.rects.clone() });
        }
        if let Some(fr) = o.rect {
            let fr = [fr[0].max(0), fr[1].max(0), fr[2].min(size.0), fr[3].min(size.1)];
            let asked = piece.rects.clone().unwrap_or_else(|| vec![[0, 0, size.0, size.1]]);
            let left: Vec<[i32; 4]> =
                asked.into_iter().flat_map(|c| subtract(c, fr)).filter(|c| c[0] < c[2] && c[1] < c[3]).collect();
            if !left.is_empty() {
                out.push(Piece { slices: [a, b - a], rects: Some(left) });
            }
        }
        if b < end {
            out.push(Piece { slices: [b, end - b], rects: piece.rects });
        }
    }
    Ok(out)
}

/// What becomes of a clear.
enum Clear {
    /// As the title has it.
    Keep,
    /// Left out.
    Skip,
    /// These parts of it.
    Pieces(Vec<Piece>),
}

/// A clear of `record`'s view (a depth view if `depth`) of `texture` with
/// `rects` (none: all of it).
fn plan_clear(record: &RtvRecord, depth: bool, texture: &ID3D12Resource, rects: Option<&[RECT]>) -> Clear {
    let now = NOW.get();
    let t = record.resource as usize;
    if !bloom(t) {
        if tracing_on() && now.pass().is_some_and(|i| PASSES[i].what == What::Whole) {
            trace(
                "clear-not-output",
                format_args!(
                    "{} clear in phase {} (plan {:02x}) of a texture that is no output ({t:#x}), rects {}",
                    if depth { "depth" } else { "colour" },
                    now.pass,
                    now.plan,
                    rects.map_or(0, <[RECT]>::len)
                ),
            );
        }
        return Clear::Keep;
    }
    let mut book = book();
    let Some(&passes) = book.index.get(&t) else { return Clear::Keep };
    // SAFETY: a plain query of a live resource.
    let desc = unsafe { texture.GetDesc() };
    let slices = u32::from(desc.DepthOrArraySize).max(1);
    let view = clamp(view_range(record, depth), slices);
    let mip = view[0].min(31);
    let size = ((desc.Width >> mip).max(1) as i32, (desc.Height >> mip).max(1) as i32);
    let asked = rects.map(|r| r.iter().map(|r| [r.left, r.top, r.right, r.bottom]).collect());
    let whole = Piece { slices: [view[1], view[2]], rects: asked };
    let array = array_view(record, depth);
    let mut pieces = vec![whole.clone()];
    for q in bits(passes) {
        let own = now.pass == q as u8;
        // (A pass refused within a frame it is left out of stays left out
        // of it.)
        if PASSES[q].state() == REFUSED && !now.skips(q) {
            continue;
        }
        match PASSES[q].what {
            What::Programs(_) if own => {
                if now.skips(q) {
                    SKIPPED_CLEARS.fetch_add(1, Relaxed);
                    return Clear::Skip;
                }
            }
            What::Programs(_) => refuse(q, &format!("a clear outside its phase clears one of its outputs ({t:#x})")),
            What::Whole => {
                let Some(o) = book.outputs.get_mut(&(q as u8, t)) else { continue };
                o.cleared_outside |= !own;
                let o = *o;
                if !now.named {
                    refuse(q, &format!("a clear outside any phase clears one of its outputs ({t:#x})"));
                    continue;
                }
                // Less the cascade's footprint, in its phase or not: cut on
                // every frame and kept on those it is left out of (a clear
                // that cannot be cut refuses it before it is).
                match cut(pieces.clone(), mip, &o, slices, size) {
                    Err(why) => refuse(q, why),
                    Ok(cut) if !array && cut.iter().any(|p| p.slices != whole.slices) => {
                        refuse(q, "a clear of more slices than its footprint's, through a view not of an array")
                    }
                    Ok(cut) if now.skips(q) => pieces = cut,
                    Ok(_) => {}
                }
            }
        }
    }
    if tracing_on() {
        for q in bits(passes) {
            if now.skips(q) {
                let counted = if pieces == [whole.clone()] { &KEPT_BY[q] } else { &CUT_BY[q] };
                counted.fetch_add(1, Relaxed);
            }
        }
        let footprints: Vec<String> = bits(passes)
            .filter_map(|q| book.outputs.get(&(q as u8, t)).map(|o| format!("pass {q}: view {:?} rect {:?} whole {}", o.view, o.rect, o.whole)))
            .collect();
        trace(
            if bits(passes).any(|q| now.skips(q)) { "clear-left-out" } else { "clear" },
            format_args!(
                "{} clear of an output ({t:#x}, {}x{}x{} format {} mip {mip}) in phase {} (plan {:02x}): slices {:?} rects {:?}; \
                 footprints {}; made {} pieces {:?}",
                if depth { "depth" } else { "colour" },
                desc.Width,
                desc.Height,
                slices,
                desc.Format.0,
                now.pass,
                now.plan,
                whole.slices,
                whole.rects,
                footprints.join(", "),
                pieces.len(),
                pieces.iter().map(|p| (p.slices, p.rects.clone())).collect::<Vec<_>>(),
            ),
        );
    }
    drop(book);
    if pieces == [whole] {
        Clear::Keep
    } else if pieces.is_empty() {
        SKIPPED_CLEARS.fetch_add(1, Relaxed);
        Clear::Skip
    } else {
        CUT_CLEARS.fetch_add(1, Relaxed);
        Clear::Pieces(pieces)
    }
}

fn rects_of(piece: &Piece) -> Option<Vec<RECT>> {
    piece.rects.as_ref().map(|rects| rects.iter().map(|r| RECT { left: r[0], top: r[1], right: r[2], bottom: r[3] }).collect())
}

/// A colour target view's description with its slices made `slices`.
fn colour_slices(desc: Option<D3D12_RENDER_TARGET_VIEW_DESC>, slices: [u32; 2]) -> Option<D3D12_RENDER_TARGET_VIEW_DESC> {
    let mut d = desc?;
    if d.ViewDimension == D3D12_RTV_DIMENSION_TEXTURE2DARRAY {
        // SAFETY: the union's member the dimension names.
        let mut a = unsafe { d.Anonymous.Texture2DArray };
        (a.FirstArraySlice, a.ArraySize) = (slices[0], slices[1]);
        d.Anonymous.Texture2DArray = a;
    }
    Some(d)
}

/// A depth view's description with its slices made `slices`.
fn depth_slices(desc: Option<D3D12_DEPTH_STENCIL_VIEW_DESC>, slices: [u32; 2]) -> Option<D3D12_DEPTH_STENCIL_VIEW_DESC> {
    let mut d = desc?;
    if d.ViewDimension == D3D12_DSV_DIMENSION_TEXTURE2DARRAY {
        // SAFETY: the union's member the dimension names.
        let mut a = unsafe { d.Anonymous.Texture2DArray };
        (a.FirstArraySlice, a.ArraySize) = (slices[0], slices[1]);
        d.Anonymous.Texture2DArray = a;
    }
    Some(d)
}

/// The title's clear of colour target `record` of `texture` to `colour`
/// with `rects`: whether it is done here (left out, or cut to leave out a
/// cascade's footprint).
pub(crate) fn cleared_colour(
    list: &HostList,
    host: &Host,
    record: &RtvRecord,
    texture: &ID3D12Resource,
    colour: &[f32; 4],
    rects: Option<&[RECT]>,
) -> bool {
    let pieces = match plan_clear(record, false, texture, rects) {
        Clear::Keep => return false,
        Clear::Skip => return true,
        Clear::Pieces(pieces) => pieces,
    };
    const RENDER_TARGET: u32 = 0x4;
    crate::list::uses(list, record.resource, RENDER_TARGET);
    for piece in &pieces {
        let desc = colour_slices(record.desc(), piece.slices);
        let rects = rects_of(piece);
        let rtv = host.rtv(0, Some(texture), desc.as_ref());
        // SAFETY: an open list, a fresh view of a live texture.
        unsafe { list.list.ClearRenderTargetView(rtv, colour, rects.as_deref()) };
    }
    true
}

/// The title's clear of depth view `record` of `texture` (flags 1 depth, 2
/// stencil) with `rects`: as [`cleared_colour`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn cleared_depth(
    list: &HostList,
    host: &Host,
    record: &RtvRecord,
    texture: &ID3D12Resource,
    flags: u32,
    depth: f32,
    stencil: u8,
    rects: Option<&[RECT]>,
) -> bool {
    let pieces = match plan_clear(record, true, texture, rects) {
        Clear::Keep => return false,
        Clear::Skip => return true,
        Clear::Pieces(pieces) => pieces,
    };
    const DEPTH_WRITE: u32 = 0x10;
    crate::list::uses(list, record.resource, DEPTH_WRITE);
    for piece in &pieces {
        let desc = depth_slices(record.depth_desc(), piece.slices);
        let rects = rects_of(piece);
        let dsv = host.dsv(texture, desc.as_ref());
        // SAFETY: an open list, a fresh view of a live texture.
        unsafe { list.list.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAGS(flags as i32 & 3), depth, stencil, rects.as_deref()) };
    }
    true
}

/// Ends pass `i`'s learning at invocation `at`, if it has learned enough:
/// at half rate from the next plan, another learning, or refused.
fn decide(i: usize, at: u32) {
    let p = &PASSES[i];
    let from = p.from.load(Relaxed);
    let runs = at.wrapping_sub(from);
    if runs < PROBATION {
        return;
    }
    let retry = |why: &str| {
        if p.windows.fetch_add(1, Relaxed) + 1 > WINDOWS_MOST {
            refuse(i, why);
        } else {
            p.restart(at);
        }
    };
    let work = [p.work[0].load(Relaxed), p.work[1].load(Relaxed)];
    if work[0] + work[1] < STEADY || work[0] == 0 || work[1] == 0 {
        retry("its work is not there on most frames");
        return;
    }
    if crate::cardmem::share_pool() {
        refuse(i, "the card shares the alias pool's memory between its members (an output's memory is another's)");
        return;
    }
    let planned = FRAMES.load(Relaxed) != 0;
    let mut book = book();
    let mut outputs = 0;
    let mut problem = None;
    for (&(q, r), o) in &book.outputs {
        if usize::from(q) != i {
            continue;
        }
        outputs += 1;
        let chains = book.chains.get(&r);
        if o.parity != 0b11 {
            problem = Some(format!("an output ({r:#x}) is written on frames of one parity only (a pair of resources by frame)"));
        } else if chains.is_some_and(|c| !c.known()) {
            problem = Some(format!(
                "the layout the title leaves an output ({r:#x}) in at a frame's end is not known from its barriers: {chains:?}"
            ));
        } else if !planned && (o.cleared_outside || chains.is_some_and(|c| c.undefined_outside & bit(i) != 0)) {
            problem = Some(format!(
                "an output ({r:#x}) is cleared or discarded outside its phase, where no frame's plan reaches (run_phases is not hooked)"
            ));
        }
        if problem.is_some() {
            break;
        }
    }
    if let Some(why) = problem {
        drop(book);
        refuse(i, &why);
        return;
    }
    let mut steady = 0;
    if let What::Programs(_) = p.what {
        let picked: Vec<u64> = book
            .programs
            .iter()
            .filter(|&(&(q, _), &(window, _, seen))| usize::from(q) == i && window == from && seen >= STEADY)
            .map(|(&(_, hash), _)| hash)
            .collect();
        book.steady.retain(|&(q, _)| usize::from(q) != i);
        steady = picked.len();
        book.steady.extend(picked.into_iter().map(|hash| (i as u8, hash)));
        if steady == 0 {
            drop(book);
            retry("no program of its set runs on most frames");
            return;
        }
    }
    if tracing_on() {
        for (&(q, r), o) in &book.outputs {
            if usize::from(q) == i {
                trace(
                    "learned",
                    format_args!("{}: output {r:#x} {o:?}; its barriers' layout moves {:?}", p.name, book.chains.get(&r)),
                );
            }
        }
    }
    drop(book);
    if probing() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            trace("would-halve", format_args!("{} would be left out from here on ({outputs} outputs, {steady} programs)", p.name));
        }
        p.restart(at);
        return;
    }
    if move_state(p, LEARNS, HALF) {
        p.windows.store(0, Relaxed);
        tracing::info!(
            "half rate: {} left out of every other frame from here on ({outputs} outputs, {steady} programs left out; learned \
             from {runs} calls of its phase, {} and {} with its work by the frame's parity)",
            p.name,
            work[0],
            work[1]
        );
    }
}

/// The program of a title compute pipeline, by its hash.
fn program(pipeline: This) -> Option<u64> {
    let p = crate::pipeline::host_pipeline(pipeline)?;
    u64::from_str_radix(p.stages.first()?.shader.hash.as_str(), 16).ok()
}

/// A draw into `targets` and `depth` (`None`: no depth written) with
/// `viewports` set: whether it is left out (a cascade's, on a frame it is
/// left out of). What it writes is learned or looked at.
pub(crate) fn draw(targets: &[RtvRecord], depth: Option<&RtvRecord>, viewports: &[D3D12_VIEWPORT]) -> bool {
    let now = NOW.get();
    let own = now.pass().filter(|&i| PASSES[i].what == What::Whole);
    let skip = own.is_some_and(|i| now.skips(i));
    let written = || targets.iter().map(|r| (r, false)).chain(depth.map(|r| (r, true)));
    let watched = match own {
        Some(i) => PASSES[i].state() != REFUSED,
        None => written().any(|(r, _)| bloom(r.resource as usize)),
    };
    let mut runs = false;
    if watched {
        let rect = viewport_rect(viewports);
        // (A draw like the last one on this thread is not looked at again.)
        let mut key = 0xcbf2_9ce4_8422_2325u64;
        let mut mix = |v: u64| key = (key ^ v).wrapping_mul(0x0100_0000_01b3);
        mix(u64::from(now.pass) | u64::from(now.plan) << 8 | u64::from(now.parity) << 16);
        mix(u64::from(GENERATION.load(Relaxed)));
        rect.into_iter().flatten().for_each(|v| mix(v as u64));
        for (r, depth) in written() {
            mix(u64::from(depth));
            record_words(r).into_iter().for_each(&mut mix);
        }
        let (last, ran) = DRAWN.get();
        runs = if last == key {
            ran
        } else {
            let mut known = true;
            let mut book = book();
            for (r, depth) in written() {
                let texture = r.resource as usize;
                if texture == 0 {
                    continue;
                }
                let view = view_range(r, depth);
                if let Some(i) = own {
                    known &= book.wrote(i, texture, now.parity, Some((view, rect)), skip);
                }
                let others = book.index.get(&texture).copied().unwrap_or(0) & !own.map_or(0, bit);
                for q in bits(others) {
                    if PASSES[q].state() != REFUSED {
                        book.drawn_outside(q, texture, view, rect);
                    }
                }
            }
            drop(book);
            // (An output not seen before: its draw runs, on a frame its
            // pass is left out of too.)
            DRAWN.set((key, !known));
            !known
        };
    }
    match own {
        Some(_) if skip && !runs => {
            SKIPPED_DRAWS.fetch_add(1, Relaxed);
            true
        }
        Some(i) => {
            if PASSES[i].state() == LEARNS {
                PASSES[i].note_work(now.parity);
            }
            false
        }
        None => false,
    }
}

/// A dispatch of title pipeline `pipeline`, the resources its tables name
/// for unordered access given by `outputs` when asked: whether it is left
/// out.
pub(crate) fn dispatch(pipeline: This, outputs: impl FnOnce(&mut Vec<usize>)) -> bool {
    let now = NOW.get();
    // (A probe looks at every dispatch's views, for the touches it lists.)
    let mut outputs = Some(outputs);
    let mut first = None;
    if probing()
        && let Some(f) = outputs.take()
    {
        let mut out = Vec::new();
        f(&mut out);
        if let Some(h) = program(pipeline) {
            probe_touches(h, now);
        }
        first = Some(out);
    }
    let outputs = move |o: &mut Vec<usize>| match (first, outputs) {
        (Some(out), _) => o.extend(out),
        (None, Some(f)) => f(o),
        (None, None) => {}
    };
    dispatch_with(pipeline, now, outputs)
}

fn dispatch_with(pipeline: This, now: Now, outputs: impl FnOnce(&mut Vec<usize>)) -> bool {
    let own = now.pass();
    let mut hash = None;
    if let Some(i) = own {
        let p = &PASSES[i];
        match p.what {
            // (A cascade's dispatches run on every frame: the module's notes.)
            What::Whole => return false,
            What::Programs(set) => {
                hash = program(pipeline);
                if let Some(hash) = hash
                    && set.binary_search(&hash).is_ok()
                {
                    return ours(i, hash, now, outputs);
                }
            }
        }
    }
    // (`CAIPI_HALF_RATE_TRACE`, once every pass has learned: whether it
    // writes an output of a pass left out of the frame.)
    if tracing_on() && LEARNING.load(Relaxed) == 0 {
        let plan = if now.named { now.plan } else { PLAN.load(Relaxed) };
        if plan != 0 {
            let mut out = Vec::new();
            outputs(&mut out);
            if out.iter().any(|&r| bloom(r)) {
                let hits = {
                    let book = book();
                    out.iter().fold(0u8, |hits, r| hits | book.index.get(r).copied().unwrap_or(0))
                } & plan;
                if hits != 0 {
                    WRITTEN_BY_DISPATCH.fetch_add(1, Relaxed);
                    let program = hash.or_else(|| program(pipeline)).map_or_else(|| "?".to_owned(), |h| format!("{h:016x}"));
                    trace(
                        "dispatch-writes",
                        format_args!(
                            "a dispatch of {program} in phase {} writes an output of passes {hits:#04b}, left out of this frame",
                            now.pass
                        ),
                    );
                }
            }
        }
        return false;
    }
    // Not a pass's work: while one learns, whether it writes an output of
    // one (in a pass's phase on every frame, elsewhere on some).
    if LEARNING.load(Relaxed) > 0 && (own.is_some() || FRAMES.load(Relaxed) % CHECK_EVERY == 0) {
        let mut out = Vec::new();
        outputs(&mut out);
        if out.iter().any(|&r| bloom(r)) {
            let hits = {
                let book = book();
                out.iter().fold(0u8, |hits, r| hits | book.index.get(r).copied().unwrap_or(0))
            };
            if hits != 0 {
                let program = hash.or_else(|| program(pipeline)).map_or_else(|| "?".to_owned(), |h| format!("{h:016x}"));
                if tracing_on() {
                    let book = book();
                    for &r in &out {
                        let of = book.index.get(&r).copied().unwrap_or(0);
                        if of == 0 {
                            continue;
                        }
                        static SAID: LazyLock<Mutex<HashSet<(String, usize)>>> = LazyLock::new(Default::default);
                        if !SAID.lock().unwrap_or_else(|e| e.into_inner()).insert((program.clone(), r)) {
                            continue;
                        }
                        let writers: Vec<String> = book
                            .writers
                            .get(&r)
                            .into_iter()
                            .flatten()
                            .map(|&(h, v)| format!("{h:016x} through {}", describe_view(v, true)))
                            .collect();
                        trace(
                            "shared",
                            format_args!(
                                "{program} in phase {} writes {r:#x} ({}; {}) through {}, an output of passes {of:#04b}, written by {}",
                                now.pass,
                                crate::resource::shape(r as This),
                                crate::resource::memory_range(r as This)
                                    .map_or_else(|| "no memory".to_owned(), |(a, b, _)| format!("{:#x} bytes", b - a)),
                                describe_view(view_of(r, true), true),
                                if writers.is_empty() { "none seen yet".to_owned() } else { writers.join("; ") }
                            ),
                        );
                        if probing() {
                            SHARED.lock().unwrap_or_else(|e| e.into_inner()).insert(r);
                            let _ = PROBE_FROM.compare_exchange(0, FRAMES.load(Relaxed) + 1, Relaxed, Relaxed);
                        }
                    }
                }
                for q in bits(hits) {
                    refuse(q, &format!("a dispatch of a program outside its set ({program}) writes one of its outputs"));
                }
            }
        }
    }
    false
}

/// A dispatch of program `hash` of pass `i`'s set, in its phase.
fn ours(i: usize, hash: u64, now: Now, outputs: impl FnOnce(&mut Vec<usize>)) -> bool {
    let p = &PASSES[i];
    let skip = now.skips(i);
    if !skip && p.state() == REFUSED {
        return false;
    }
    let mut out = Vec::new();
    outputs(&mut out);
    let mut book = book();
    if skip {
        if !book.steady.contains(&(i as u8, hash)) {
            return false;
        }
        // (An output not seen before: the dispatch runs.)
        if out.iter().any(|&r| !book.outputs.contains_key(&(i as u8, r))) {
            for r in out {
                book.wrote(i, r, now.parity, None, false);
            }
            return false;
        }
        SKIPPED_DISPATCHES.fetch_add(1, Relaxed);
        return true;
    }
    for r in out {
        book.wrote(i, r, now.parity, None, false);
        if tracing_on() {
            let w = book.writers.entry(r).or_default();
            let view = view_of(r, true);
            if w.len() < 6 && !w.contains(&(hash, view)) {
                w.push((hash, view));
            }
        }
    }
    if p.state() == LEARNS {
        let (at, from) = (p.invocations.load(Relaxed) + 1, p.from.load(Relaxed));
        let seen = book.programs.entry((i as u8, hash)).or_insert((from, 0, 0));
        if seen.0 != from {
            *seen = (from, 0, 0);
        }
        if seen.1 != at {
            seen.1 = at;
            seen.2 += 1;
        }
        drop(book);
        p.note_work(now.parity);
    }
    false
}

/// A copy of the title's into `resource`: a pass it is an output of is
/// refused (on a frame the pass is left out of, the copy's would be read).
pub(crate) fn copied_into(resource: usize) {
    if !bloom(resource) {
        return;
    }
    let passes = book().index.get(&resource).copied().unwrap_or(0);
    for q in bits(passes) {
        refuse(q, &format!("a copy writes one of its outputs ({resource:#x})"));
    }
}

/// What becomes of a texture entry of a title barrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    /// As the title has it.
    Pass,
    /// Left out: the texture is in its layout after it already.
    Drop,
    /// Out of this layout in place of the undefined one, without the
    /// discard.
    From(u32),
    /// As the title has it, without its discard flag: an entry out of a
    /// layout the texture holds what its pass wrote in, which would discard
    /// it (on the host a compressed depth texture reads as cleared after).
    NoDiscard,
}

/// A texture entry of a title barrier: `resource` from `layout[0]` to
/// `layout[1]` over `sub`. An output's entries are followed; on a frame its
/// pass is left out of, an entry out of the undefined layout (the title's
/// discard) is made one out of the layout the title leaves the texture in
/// at a frame's end, in which it holds what the pass wrote.
pub(crate) fn texture_entry(resource: usize, layout: [u32; 2], sub: Sub, flags: u32) -> Entry {
    if !bloom(resource) {
        return Entry::Pass;
    }
    let now = NOW.get();
    let mut book = book();
    let Some(&passes) = book.index.get(&resource) else { return Entry::Pass };
    let skipped = bits(passes).any(|q| now.skips(q));
    trace(
        "barrier",
        format_args!(
            "barrier entry on an output ({resource:#x}, passes {passes:#04b}) in phase {} (plan {:02x}{}): layout {} -> {}, \
             flags {flags:#x}, range {sub:?}",
            now.pass,
            now.plan,
            if skipped { ", left out" } else { "" },
            layout[0] as i32,
            layout[1] as i32,
        ),
    );
    let chains = book.chains.entry(resource).or_default();
    let at = chains.add(layout, sub);
    // A discard out of a layout it holds the pass's work in, on a frame the
    // pass is left out of: the work of the frame before would be lost.
    if flags & 1 != 0 && layout[0] != UNDEFINED && skipped && discard_fix() {
        DISCARDS_KEPT.fetch_add(1, Relaxed);
        return Entry::NoDiscard;
    }
    if layout[0] != UNDEFINED || layout[1] == UNDEFINED {
        return Entry::Pass;
    }
    let mut entry = Entry::Pass;
    for q in bits(passes) {
        if now.pass != q as u8 {
            chains.undefined_outside |= bit(q);
        }
        if !now.skips(q) {
            if !now.named && PASSES[q].state() != REFUSED {
                refuse(q, &format!("an output ({resource:#x}) is taken out of the undefined layout outside any phase"));
            }
            continue;
        }
        match chains.end(at) {
            Some(end) if end == layout[1] => entry = Entry::Drop,
            Some(end) => entry = Entry::From(end),
            None => refuse(
                q,
                &format!("the layout the title leaves an output ({resource:#x}) in at a frame's end is not known from its barriers"),
            ),
        }
    }
    match entry {
        Entry::Drop => ENTRIES_DROPPED.fetch_add(1, Relaxed),
        Entry::From(_) => ENTRIES_FROM.fetch_add(1, Relaxed),
        Entry::Pass | Entry::NoDiscard => 0,
    };
    entry
}

// The programs, by hash (the title's names file, `shader-names.tsv`). Each
// set is the work that makes a pass's result, not the work that applies
// it to the frame, which runs on every frame on what was made last.

/// The volumetric fog's raymarch, gathers, reconstruction and diffusion in
/// phase 11 (`scattering_transmittance_system`). Not here: the applies to
/// the frame (`CS_ApplyCombinedDeferred*`, `CS_*ApplyDiffusionInScattering*`),
/// the far depth's downsample, the sky's, clouds', rain's and density
/// maps' work, the read-backs, the cube gathers and the fog volumes'
/// clusters.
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

/// The irradiance cache's and the primary probes' update in phase 1
/// (`indirect_light_probes`): scheduling, gathers, shadow traces, shading,
/// integration, filters and change signals. Not here: allocation,
/// activation, the virtual table and its job sort, the first frame's clear,
/// the inside-geometry check, the light mixer's reads and the alpha probes.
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

/// The ocean's inverse FFT and displacement in phase 17 (`OceanWaveSim`),
/// a function of the time. Not here: the power spectrum (made on an event),
/// the largest amplitude, and the shallow water simulation, which carries
/// its state from frame to frame and scrolls its grid by the camera's move.
const WATER: [u64; 4] = [
    0x1cb095c7bc126063, // CS_ApplyDisplacement
    0x5355f05a838bb7e0, // CS_ApplyOceanDisplacement
    0x811d22a5c9d794db, // CS_InverseFFT_Y
    0xddff4833d895caf0, // CS_InverseFFT_X
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tables_are_sorted_for_their_search() {
        for table in [&FOG[..], &GI[..], &WATER[..]] {
            assert!(table.windows(2).all(|w| w[0] < w[1]));
        }
        // The heaviest of each, from the card's time by program.
        assert!(FOG.binary_search(&0x87df_9971_1607_dd60).is_ok());
        assert!(GI.binary_search(&0xa53a_7977_fe76_2268).is_ok());
        assert!(GI.binary_search(&0x2fe0_7814_6e70_45ff).is_ok());
        assert!(WATER.binary_search(&0xddff_4833_d895_caf0).is_ok());
        // The fog's apply and the virtual table's job sort are not.
        assert!(FOG.binary_search(&0x5772_4872_8544_d74b).is_err());
        assert!(GI.binary_search(&0xb131_7a69_b110_72be).is_err());
    }

    #[test]
    fn cascades_are_read_as_a_list() {
        assert_eq!(cascades(None), Vec::<usize>::new());
        assert_eq!(cascades(Some("0")), Vec::<usize>::new());
        assert_eq!(cascades(Some("1")), vec![2]);
        assert_eq!(cascades(Some("on")), vec![2]);
        assert_eq!(cascades(Some("2")), vec![2]);
        assert_eq!(cascades(Some(" 2,3 ")), vec![2, 3]);
        assert_eq!(cascades(Some("3,2,3")), vec![3, 2]);
        assert_eq!(cascades(Some("2,4")), Vec::<usize>::new());
    }

    #[test]
    fn a_phase_name_says_its_plan() {
        assert_eq!(parse(None), Now::NONE);
        let plain = parse(Some("phase 25: cascade shadows 2"));
        assert_eq!((plain.plan, plain.parity, plain.named), (0, 0, true));
        let planned = parse(Some("phase 25: cascade shadows 2 [half rate 05/1]"));
        assert_eq!((planned.plan, planned.parity, planned.named), (5, 1, true));
        let bare = parse(Some("phase 7 [half rate 81/0]"));
        assert_eq!((bare.plan, bare.parity), (0x81, 0));
    }

    #[test]
    fn a_chain_ends_where_no_move_goes_on() {
        let (dw, sr, ua) = (4, 6, 3);
        let mut c = Chain::default();
        c.add([UNDEFINED, dw]);
        c.add([dw, sr]);
        assert!(c.undefined());
        assert_eq!(c.end(), Some(sr));
        // Back to the write layout within the frame: no one end.
        c.add([sr, dw]);
        assert_eq!(c.end(), None);
        // A barrier within a layout is not a move.
        let mut c = Chain::default();
        c.add([UNDEFINED, ua]);
        c.add([ua, ua]);
        assert_eq!(c.end(), Some(ua));
        // Left undefined at the end: nothing to make the entry out of.
        let mut c = Chain::default();
        c.add([UNDEFINED, dw]);
        c.add([dw, UNDEFINED]);
        assert_eq!(c.end(), None);
    }

    #[test]
    fn a_textures_ranges_are_followed_apart_unless_they_meet() {
        let (dw, sr) = (4, 6);
        let slice = |s: u32| [0, 1, s, 1, 0, 1];
        let mut c = Chains::default();
        let a = c.add([UNDEFINED, dw], slice(2));
        c.add([dw, sr], slice(2));
        let b = c.add([UNDEFINED, dw], slice(3));
        assert!(!c.mixed);
        assert_eq!((c.end(a), c.end(b)), (Some(sr), Some(dw)));
        assert!(c.known());
        // All subresources at once, and one slice: not followed.
        c.add([sr, dw], [u32::MAX, 0, 0, 0, 0, 0]);
        assert!(c.mixed);
        assert_eq!(c.end(a), None);
        assert!(!c.known());
    }

    #[test]
    fn a_rectangle_less_another_is_up_to_four() {
        let whole = [0, 0, 100, 100];
        assert_eq!(subtract(whole, [200, 0, 300, 100]), vec![whole]);
        assert!(subtract(whole, whole).is_empty());
        let parts = subtract(whole, [25, 50, 75, 100]);
        assert_eq!(parts, vec![[0, 0, 100, 50], [0, 50, 25, 100], [75, 50, 100, 100]]);
        let area: i32 = parts.iter().map(|r| (r[2] - r[0]) * (r[3] - r[1])).sum();
        assert_eq!(area, 100 * 100 - 50 * 50);
    }

    #[test]
    fn a_clear_leaves_out_a_cascades_footprint() {
        let area = |pieces: &[Piece], size: i64| -> i64 {
            pieces
                .iter()
                .map(|p| {
                    let per = p
                        .rects
                        .as_ref()
                        .map_or(size * size, |r| r.iter().map(|r| i64::from(r[2] - r[0]) * i64::from(r[3] - r[1])).sum());
                    per * i64::from(p.slices[1])
                })
                .sum()
        };
        // A quarter of an atlas.
        let atlas = Output { parity: 3, view: Some([0, 0, 1]), rect: Some([2048, 0, 4096, 2048]), ..Output::default() };
        let all = vec![Piece { slices: [0, 1], rects: None }];
        let cut_atlas = cut(all.clone(), 0, &atlas, 1, (4096, 4096)).unwrap();
        assert_eq!(area(&cut_atlas, 4096), 4096 * 4096 - 2048 * 2048);
        // Its footprint asked alone: left out.
        let inside = vec![Piece { slices: [0, 1], rects: Some(vec![[2048, 0, 4096, 2048]]) }];
        assert!(cut(inside, 0, &atlas, 1, (4096, 4096)).unwrap().is_empty());
        // Slice 2 of four, all of it: the others are cleared.
        let slice = Output { parity: 3, view: Some([0, 2, 1]), rect: None, ..Output::default() };
        let four = vec![Piece { slices: [0, 4], rects: None }];
        let cut_four = cut(four, 0, &slice, 4, (2048, 2048)).unwrap();
        assert_eq!(cut_four, vec![Piece { slices: [0, 2], rects: None }, Piece { slices: [3, 1], rects: None }]);
        // Another mip: as asked.
        assert_eq!(cut(all.clone(), 1, &slice, 4, (1024, 1024)).unwrap(), all);
        // No footprint: not cut.
        let whole = Output { whole: true, ..slice };
        assert!(cut(all, 0, &whole, 4, (2048, 2048)).is_err());
    }

    #[test]
    fn a_footprint_grows_by_its_draws() {
        let mut o = Output::default();
        o.drawn([0, 0, 1], Some([0, 0, 10, 10]));
        o.drawn([0, 0, 1], Some([5, 5, 20, 30]));
        assert_eq!((o.view, o.rect, o.whole), (Some([0, 0, 1]), Some([0, 0, 20, 30]), false));
        o.drawn([0, 1, 1], Some([0, 0, 10, 10]));
        assert!(o.whole);
        assert!(ranges_meet([0, 0, 4], [0, 3, 1]));
        assert!(!ranges_meet([0, 0, 1], [0, 1, 1]));
        assert!(!ranges_meet([1, 0, 1], [0, 0, 1]));
        assert!(!rects_meet(Some([0, 0, 10, 10]), Some([10, 0, 20, 10])));
        assert!(rects_meet(None, Some([10, 0, 20, 10])));
    }
}
