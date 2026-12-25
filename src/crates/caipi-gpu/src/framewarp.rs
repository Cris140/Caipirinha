//! NVIDIA Reflex 2 Frame Warp at the present (`nvngx_latewarp.dll`, NGX
//! feature 15), off by default (`frame_warp` in the F10 menu,
//! `CAIPI_FRAME_WARP`).
//!
//! The input tracker, its online calibration and orbit, the target camera
//! and NGX's latewarp feature. Left out: the warp of frame generation's
//! picture (`CAIPI_FRAME_WARP_WITH_FG`): with frame generation on, nothing
//! is warped.
//!
//! The mouse (`caipi_hle::mousehook`) and the pad (`gameinput`) publish
//! what they gave the camera; the upscaler dispatch's camera and depth
//! (`crate::dlssfg::dispatched`) say what the frame was rendered with. At
//! the present (`Host::present`) only the motion newer than the rendered
//! view is estimated, within a radial angle budget and an orbit inferred
//! from recent camera positions, and the title's picture without the planes
//! laid over it is warped to that camera into a texture of ours, which is
//! copied to the back buffer in its place. The interface planes go over it
//! unwarped.
//!
//! Off: every hook costs one atomic load ([`active`]); nothing is made,
//! loaded or searched for. The DLL is not part of caipi: NVIDIA ships it only
//! inside games that have Reflex 2. It is looked for in `bin\dlss\` (the
//! DLSS model folder NGX already searches), beside `caipi.exe`, in the folder
//! `CAIPI_LATEWARP_PATH` names, or in the driver's own NGX model store.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::dlssfg::View;
use crate::host::Host;

/// NVIDIA NGX feature 15 (`NVSDK_NGX_Feature_Reserved15`, Reflex 2 latewarp).
const NGX_FEATURE_LATEWARP: i32 = 15;

/// Whether Frame Warp is on: the menu's choice (1 off, 2 on), else
/// `CAIPI_FRAME_WARP` (0).
static ASKED_OVERRIDE: AtomicU8 = AtomicU8::new(0);
/// What every hook reads: on or off.
static ON: AtomicBool = AtomicBool::new(false);

/// `MENU_LOCKED`: set by `gameinput` while the F10 menu or the pipeline
/// warm-up hold the input.
static MENU_LOCKED: AtomicBool = AtomicBool::new(false);
static BLOCK_LOCKED: AtomicBool = AtomicBool::new(false);
static FIRST_PERSON: AtomicBool = AtomicBool::new(false);
static VEHICLE: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU64 = AtomicU64::new(1);

/// Live telemetry (lock-free reads for the F10 status).
static LAST_AGE_MS_X10: AtomicU32 = AtomicU32::new(0);
static LAST_WARP_DEG_X100: AtomicU32 = AtomicU32::new(0);
static TRUSTED_NOW: AtomicBool = AtomicBool::new(false);
static WARPED_FRAMES: AtomicU64 = AtomicU64::new(0);
static SKIPPED_FRAMES: AtomicU64 = AtomicU64::new(0);
/// Why nothing is warped, for good this run ([`Why`] as a number).
static WHY: AtomicU8 = AtomicU8::new(Why::None as u8);

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Why {
    None = 0,
    NoNgx = 1,
    NoDll = 2,
    Refused = 3,
    Failed = 4,
}

/// `CAIPI_FRAME_WARP`, read once: the environment is the launch's.
fn env_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| caipi_core::switch::on("CAIPI_FRAME_WARP"))
}

fn asked() -> bool {
    match ASKED_OVERRIDE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => env_asked(),
    }
}

/// The menu's choice (`caipi_hle::settings`): `None` leaves `CAIPI_FRAME_WARP`'s.
/// Takes effect at the next present.
pub fn ask(on: Option<bool>) {
    ASKED_OVERRIDE.store(
        match on {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        },
        Ordering::Relaxed,
    );
    let now = asked();
    if ON.swap(now, Ordering::AcqRel) != now {
        GENERATION.fetch_add(1, Ordering::AcqRel);
        TRUSTED_NOW.store(false, Ordering::Relaxed);
        if now {
            tracing::info!(
                max_deg = crate::perf_flags::frame_warp_max_deg(),
                input_delay_ms = crate::perf_flags::frame_warp_input_delay_ms(),
                "frame warp (Reflex 2): on; needs NGX (an NVIDIA card) and nvngx_latewarp.dll, warps only without frame generation"
            );
        } else {
            tracing::info!("frame warp (Reflex 2): off");
        }
    }
}

/// Fast-path check: Frame Warp is on. One atomic load, all any hook costs
/// with it off.
#[inline]
pub fn active() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Live status for the F10 menu.
pub fn status() -> String {
    if !active() {
        return "Off.".to_owned();
    }
    match WHY.load(Ordering::Relaxed) {
        1 => return "Unavailable: no NGX (an NVIDIA card with DLSS).".to_owned(),
        2 => return "Unavailable: nvngx_latewarp.dll not found (bin\\dlss, beside caipi.exe or CAIPI_LATEWARP_PATH).".to_owned(),
        3 => return "Unavailable: NGX refused the latewarp feature (this card or driver may not have Reflex 2).".to_owned(),
        4 => return "Stopped: the latewarp evaluation failed (see the log).".to_owned(),
        _ => {}
    }
    if crate::dlssfg::generated_each() > 0 || crate::slfg::live() || crate::xefg::presents() {
        return "Paused while frame generation runs.".to_owned();
    }
    if !crate::dlss::on() {
        return "Waits for an upscaler of ours (DLSS, FSR, DittoSR or XeSS).".to_owned();
    }
    if !TRUSTED_NOW.load(Ordering::Relaxed) {
        return "On, calibrating to the camera (turn it for a second or two).".to_owned();
    }
    let age = LAST_AGE_MS_X10.load(Ordering::Relaxed) as f32 / 10.0;
    let deg = LAST_WARP_DEG_X100.load(Ordering::Relaxed) as f32 / 100.0;
    let warped = WARPED_FRAMES.load(Ordering::Relaxed);
    format!("Active: {warped} frames warped, input age {age:.1} ms, last turn {deg:.2} deg.")
}

// ============================================================================
// 1. Live raw mouse and pad tracker, and online camera calibration
// ============================================================================

/// Fixed-point scale for integrated pad stick units (`sx * dt`, 1e-6 precision).
const STICK_SCALE: f64 = 1_000_000.0;

/// Monotonic cumulative shaped right-stick integral (`sx * dt`, `sy * dt` * `STICK_SCALE`).
static LIVE_STICK_X: AtomicI64 = AtomicI64::new(0);
static LIVE_STICK_Y: AtomicI64 = AtomicI64::new(0);

static EPOCH: OnceLock<Instant> = OnceLock::new();

#[inline]
fn now_ns() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// Snapshot of consumed raw mouse and stick totals taken beside a frame's
/// camera in `dlssfg::dispatched`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ConsumedInput {
    mouse_ts: u64,
    stick_ts: u64,
    scale: [f64; 2],
    generation: u64,
    first: bool,
    vehicle: bool,
    frame_ns: u64,
    pub(crate) mouse_x: i64,
    pub(crate) mouse_y: i64,
    pub(crate) stick_x: i64,
    pub(crate) stick_y: i64,
}

/// Both axes and both devices under one lock at the upscaler dispatch;
/// the default (nothing read) with Frame Warp off.
pub(crate) fn snapshot_consumed() -> ConsumedInput {
    if !active() {
        return ConsumedInput::default();
    }
    let tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
    ConsumedInput {
        generation: GENERATION.load(Ordering::Acquire),
        first: FIRST_PERSON.load(Ordering::Relaxed),
        vehicle: VEHICLE.load(Ordering::Relaxed),
        frame_ns: now_ns(),
        ..tracker.consumed
    }
}

/// From `caipi_hle::mousehook` on every `WM_INPUT` mouse motion it keeps
/// for the camera.
#[inline]
pub fn record_mouse_counts(dx: i32, dy: i32) {
    if !active() || (dx == 0 && dy == 0) || MENU_LOCKED.load(Ordering::Acquire) {
        return;
    }
    let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
    let (x, y) = tracker.live_mouse;
    tracker.push_mouse(now_ns(), x + i64::from(dx), y + i64::from(dy));
}

/// From `caipi_hle::mousehook` when the camera took the mouse's counts, at
/// `scale` radians a count (signed, the title's zoom in it).
pub fn mark_input_consumed(scale: [f32; 2]) {
    if active() {
        let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
        tracker.consumed.scale = scale.map(f64::from);
        tracker.consume_mouse(now_ns());
    }
}

/// From `caipi_hle::mousehook` when counts were dropped (not given to the camera).
pub fn discard_mouse() {
    if active() {
        let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
        if tracker.live_mouse != (tracker.consumed.mouse_x, tracker.consumed.mouse_y) {
            tracker.consume_mouse(now_ns());
            GENERATION.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// From `caipi_hle::modules::gameinput` while the F10 menu or the pipeline
/// warm-up hold the input (called only with Frame Warp on).
#[inline]
pub fn set_menu_locked(locked: bool) {
    if MENU_LOCKED.swap(locked, Ordering::AcqRel) != locked {
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }
}

/// From `caipi_hle::mouselook` when the look input block is locked (minigame/UI).
#[inline]
pub fn set_look_locked(locked: bool) {
    if BLOCK_LOCKED.swap(locked, Ordering::AcqRel) != locked {
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }
}

/// From `caipi_hle::firstperson` when the view changes.
#[inline]
pub fn set_first_person(on: bool) {
    FIRST_PERSON.store(on, Ordering::Relaxed);
}

/// From `caipi_hle::modules::gameinput` (called only with Frame Warp on).
pub fn set_vehicle(on: bool) {
    VEHICLE.store(on, Ordering::Relaxed);
}

/// From `caipi_hle::modules::gameinput` at every poll of a real pad
/// (`rx`, `ry` in `-1.0..=1.0`, up positive).
pub fn record_stick(rx: f32, ry: f32) {
    if !active() || MENU_LOCKED.load(Ordering::Acquire) {
        return;
    }
    let ts = now_ns();
    let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
    let (sx, sy) = tracker.integrate_stick(ts, rx, ry);
    tracker.consumed.stick_x = sx;
    tracker.consumed.stick_y = sy;
    tracker.consumed.stick_ts = ts;
}

/// Radial dead zone and a gentle quadratic curve for the analog stick.
fn stick_curve(rx: f32, ry: f32) -> (f64, f64) {
    const DEADZONE: f64 = 0.12;
    let x = f64::from(rx);
    let y = f64::from(ry);
    let mag = (x * x + y * y).sqrt();
    if mag <= DEADZONE || !mag.is_finite() {
        return (0.0, 0.0);
    }
    let norm = ((mag - DEADZONE) / (1.0 - DEADZONE)).min(1.0);
    let shaped = norm * (0.45 + 0.55 * norm);
    let scale = shaped / mag;
    (x * scale, y * scale)
}

/// Median-window online axis calibrator with a trust gate.
const CAL_WINDOW: usize = 15;
const CAL_MIN_SAMPLES: usize = 8;
const TRUST_MOST: i32 = 24;
const TRUST_ON: i32 = 10;
const TRUST_CUT: i32 = 3;

#[derive(Clone, Debug)]
pub(crate) struct AxisCalibrator {
    /// Learned radians per input unit (signed: captures the axis' sign and Y inversion).
    per_unit: f64,
    known: bool,
    window: [f64; CAL_WINDOW],
    count: usize,
    next: usize,
    trust: i32,
    min_delta: f64,
    max_delta: f64,
    min_abs_per_unit: f64,
}

impl AxisCalibrator {
    fn new(min_delta: f64, max_delta: f64, min_abs_per_unit: f64) -> Self {
        Self {
            per_unit: 0.0,
            known: false,
            window: [0.0; CAL_WINDOW],
            count: 0,
            next: 0,
            trust: 0,
            min_delta,
            max_delta,
            min_abs_per_unit,
        }
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn is_trusted(&self) -> bool {
        self.known && self.trust >= TRUST_ON
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn per_unit(&self) -> f64 {
        if self.is_trusted() { self.per_unit } else { 0.0 }
    }

    fn reset(&mut self) {
        *self = Self::new(self.min_delta, self.max_delta, self.min_abs_per_unit);
    }

    fn observe_mouse(&mut self, delta: f64, angle: f64, scale: f64, old: f64) {
        if (delta != 0.0 || self.known)
            && scale.is_finite()
            && scale.abs() >= self.min_abs_per_unit
            && (!self.known || (scale - old).abs() > 0.04 * old.abs())
        {
            self.reset();
            self.per_unit = scale;
            self.known = true;
            self.trust = 5;
        }
        self.measure(delta, angle);
    }

    fn weighted_scale(&self) -> f64 {
        if !self.known {
            return 0.0;
        }
        let weight = (self.trust as f64 / TRUST_ON as f64).clamp(0.0, 1.0);
        self.per_unit * weight * weight * (3.0 - 2.0 * weight)
    }

    /// Updates the calibration from one observed frame transition (`delta`
    /// input units produced `angle` radians of camera rotation).
    pub(crate) fn measure(&mut self, delta: f64, angle: f64) {
        if delta.abs() < 1e-9 {
            // The camera turned on its own (cutscene, auto-centre, vehicle, smoothing tail).
            if angle.abs() > 0.01 {
                self.trust = (self.trust - TRUST_CUT).max(0);
            }
            return;
        }
        if self.known {
            let told = self.per_unit * delta;
            let off = (angle - told).abs();
            // Up to 1.5 units and 20% of the predicted turn: frame jitter
            // passes, a wrong sensitivity, a zoom change or heavy lag not.
            let tol = (1.5 * self.per_unit.abs()).min(0.0025) + 0.20 * told.abs();
            if off <= tol {
                self.trust = (self.trust + 1).min(TRUST_MOST);
            } else {
                self.trust = (self.trust - TRUST_CUT).max(0);
            }
        }
        if delta.abs() < self.min_delta || delta.abs() > self.max_delta {
            return;
        }
        self.window[self.next] = angle / delta;
        self.next = (self.next + 1) % CAL_WINDOW;
        self.count = (self.count + 1).min(CAL_WINDOW);
        if self.count < CAL_MIN_SAMPLES {
            return;
        }
        let mut sorted = [0.0f64; CAL_WINDOW];
        sorted[..self.count].copy_from_slice(&self.window[..self.count]);
        sorted[..self.count].sort_by(f64::total_cmp);
        let middle = sorted[self.count / 2];
        let agree = sorted[..self.count].iter().filter(|&&v| (v - middle).abs() <= 0.15 * middle.abs()).count();
        if middle.abs() >= self.min_abs_per_unit && agree * 10 >= self.count * 6 {
            // A smoothed camera can lag input by several frames: that
            // transient may not reverse a known mouse axis or amplify it wildly.
            if self.known && self.min_delta >= 1.0 && !(0.15..=3.0).contains(&(middle / self.per_unit)) {
                return;
            }
            self.per_unit = middle;
            self.known = true;
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct MouseSample {
    ts_ns: u64,
    x: i64,
    y: i64,
}

struct PoseTracker {
    consumed: ConsumedInput,
    live_mouse: (i64, i64),
    correction: [f64; 2],
    orbit: Orbit,
    latest: Option<(View, ConsumedInput)>,
    budget: f64,
    mouse_history: VecDeque<MouseSample>,
    stick_last_ts_ns: u64,
    stick_rx: f32,
    stick_ry: f32,
    /// Online calibrators for raw mouse counts (yaw from dx, pitch from dy).
    mouse_yaw: AxisCalibrator,
    mouse_pitch: AxisCalibrator,
    /// Online calibrators for integrated stick units (`sx*dt`, `sy*dt`).
    stick_yaw: AxisCalibrator,
    stick_pitch: AxisCalibrator,
    /// The last rendered camera and its consumed input.
    prev_view: Option<View>,
    prev_consumed: Option<ConsumedInput>,
}

impl PoseTracker {
    fn new() -> Self {
        Self {
            consumed: ConsumedInput::default(),
            live_mouse: (0, 0),
            correction: [0.0; 2],
            orbit: Orbit::default(),
            latest: None,
            budget: 0.7,
            mouse_history: VecDeque::with_capacity(512),
            stick_last_ts_ns: 0,
            stick_rx: 0.0,
            stick_ry: 0.0,
            mouse_yaw: AxisCalibrator::new(6.0, 4000.0, 2e-5),
            mouse_pitch: AxisCalibrator::new(6.0, 4000.0, 2e-5),
            stick_yaw: AxisCalibrator::new(0.004, 1.0, 0.25),
            stick_pitch: AxisCalibrator::new(0.004, 1.0, 0.25),
            prev_view: None,
            prev_consumed: None,
        }
    }

    fn consume_mouse(&mut self, ts: u64) {
        (self.consumed.mouse_x, self.consumed.mouse_y) = self.live_mouse;
        self.consumed.mouse_ts = ts;
    }

    fn push_mouse(&mut self, ts_ns: u64, x: i64, y: i64) {
        self.live_mouse = (x, y);
        if self.mouse_history.len() >= 512 {
            self.mouse_history.pop_front();
        }
        self.mouse_history.push_back(MouseSample { ts_ns, x, y });
    }

    fn live_mouse_at(&self, target: u64, base: ConsumedInput) -> (i64, i64) {
        self.mouse_history
            .iter()
            .rev()
            .find(|s| s.ts_ns <= target && s.ts_ns > base.mouse_ts)
            .map_or((base.mouse_x, base.mouse_y), |s| (s.x, s.y))
    }

    fn integrate_stick(&mut self, ts_ns: u64, rx: f32, ry: f32) -> (i64, i64) {
        let prev_ts = self.stick_last_ts_ns;
        self.stick_last_ts_ns = ts_ns;
        let prev_rx = self.stick_rx;
        let prev_ry = self.stick_ry;
        self.stick_rx = rx;
        self.stick_ry = ry;
        if prev_ts == 0 || ts_ns <= prev_ts {
            return (LIVE_STICK_X.load(Ordering::Acquire), LIVE_STICK_Y.load(Ordering::Acquire));
        }
        let dt = ((ts_ns - prev_ts) as f64 * 1e-9).min(0.05);
        let (sx, sy) = stick_curve(prev_rx, prev_ry);
        let dx = (sx * dt * STICK_SCALE).round() as i64;
        let dy = (sy * dt * STICK_SCALE).round() as i64;
        let nx = if dx != 0 { LIVE_STICK_X.fetch_add(dx, Ordering::AcqRel) + dx } else { LIVE_STICK_X.load(Ordering::Acquire) };
        let ny = if dy != 0 { LIVE_STICK_Y.fetch_add(dy, Ordering::AcqRel) + dy } else { LIVE_STICK_Y.load(Ordering::Acquire) };
        (nx, ny)
    }

    fn predict(&mut self, view: &View, c: ConsumedInput, now: u64, delay: u64, reset: bool) -> Prediction {
        let prev = self.prev_view.zip(self.prev_consumed);
        self.prev_view = Some(*view);
        self.prev_consumed = Some(c);
        let Some((v, p)) = prev else { return Prediction::default() };
        let (yaw, pitch, jump) = observed_camera_delta(&v, view);
        let dt = c.frame_ns.saturating_sub(p.frame_ns);
        if reset
            || !c.compatible(p)
            || dt == 0
            || dt > 120_000_000
            || yaw.hypot(pitch) > 0.61
            || jump > 6.0
            || (v.fov - view.fov).abs() > 0.12
            || dot3(axis(&v, 1), axis(view, 1)) < 0.9
        {
            self.orbit = Orbit::default();
            self.correction = [0.0; 2];
            for a in [&mut self.mouse_yaw, &mut self.mouse_pitch, &mut self.stick_yaw, &mut self.stick_pitch] {
                a.reset();
            }
            return Prediction::default();
        }
        let mouse = [(c.mouse_x - p.mouse_x) as f64, (c.mouse_y - p.mouse_y) as f64];
        let stick = [(c.stick_x - p.stick_x) as f64 / STICK_SCALE, (c.stick_y - p.stick_y) as f64 / STICK_SCALE];
        let observed = [yaw, pitch];
        let error = [yaw - self.correction[0], pitch - self.correction[1]];
        if stick == [0.0; 2] {
            self.mouse_yaw.observe_mouse(mouse[0], yaw, c.scale[0], p.scale[0]);
            self.mouse_pitch.observe_mouse(mouse[1], pitch, c.scale[1], p.scale[1]);
        }
        if mouse == [0.0; 2] {
            self.stick_yaw.measure(stick[0], yaw);
            self.stick_pitch.measure(stick[1], pitch);
        }
        let input_turn = mouse != [0.0; 2] || stick != [0.0; 2];
        if !c.first && !c.vehicle {
            self.orbit.observe(&v, view, input_turn);
        }
        // A newer validated camera, where the render thread has moved on:
        // its consumed watermark replaces the old one for the residual only.
        let newer = self.latest.filter(|(n, b)| {
            let (x, y, d) = observed_camera_delta(view, n);
            delay == 0
                && b.compatible(c)
                && b.frame_ns > c.frame_ns
                && b.frame_ns <= now
                && b.frame_ns - c.frame_ns < 55_000_000
                && (n.fov - view.fov).abs() < 0.015
                && (b.mouse_x != c.mouse_x || b.mouse_y != c.mouse_y || b.stick_x != c.stick_x || b.stick_y != c.stick_y)
                && x.hypot(y) < 0.15
                && d < 0.6
                && dot3(axis(n, 1), axis(view, 1)) > 0.99
        });
        let (base, b) = newer.unwrap_or((*view, c));
        let (lx, ly, _) = observed_camera_delta(view, &base);
        let (mx, my) = if delay == 0 { self.live_mouse } else { self.live_mouse_at(now.saturating_sub(delay), b) };
        let remaining = [(mx - b.mouse_x) as f64, (my - b.mouse_y) as f64];
        let mut pad = [
            (self.consumed.stick_x - b.stick_x) as f64 / STICK_SCALE,
            (self.consumed.stick_y - b.stick_y) as f64 / STICK_SCALE,
        ];
        let elapsed = now.saturating_sub(self.stick_last_ts_ns);
        if self.stick_last_ts_ns != 0 && elapsed < 50_000_000 {
            let (sx, sy) = stick_curve(self.stick_rx, self.stick_ry);
            let seconds = elapsed.min(35_000_000) as f64 * 1e-9;
            pad[0] += sx * seconds;
            pad[1] += sy * seconds;
        }
        let use_mouse = remaining != [0.0; 2]
            || (pad == [0.0; 2] && (mouse != [0.0; 2] || (stick == [0.0; 2] && b.mouse_ts >= b.stick_ts)));
        let (axes, units, ts) = if use_mouse {
            ([&self.mouse_yaw, &self.mouse_pitch], remaining, b.mouse_ts)
        } else {
            ([&self.stick_yaw, &self.stick_pitch], pad, b.stick_ts)
        };
        let mut raw = [lx, ly];
        if ts > 0 && now.saturating_sub(ts) < 100_000_000 {
            for i in 0..2 {
                raw[i] += axes[i].weighted_scale() * units[i];
            }
        }
        // A smaller spatial budget at longer frame intervals; changes to the
        // correction smoothed, never the rendered camera under it.
        let seconds = dt as f64 * 1e-9;
        let response = if c.first {
            0.006
        } else if c.vehicle {
            0.022
        } else {
            0.013
        };
        let alpha = 1.0 - (-seconds / response).exp();
        let time_gain = (0.0167 / seconds).clamp(0.45, 1.0);
        self.budget += (time_gain - self.budget) * 0.2;
        let profile = if c.first {
            1.0
        } else if c.vehicle {
            0.36
        } else {
            0.68
        };
        let zoom = (view.fov as f64 / 0.95).clamp(0.45, 1.0);
        let limit = f64::from(crate::perf_flags::frame_warp_max_deg()).to_radians() * profile * self.budget * zoom;
        let goal = radial_clamp(raw, limit);
        for i in 0..2 {
            let old = self.correction[i];
            let weight = if old * goal[i] < 0.0 || goal[i] == 0.0 { alpha.max(0.88) } else { alpha };
            self.correction[i] += (goal[i] - old) * weight;
        }
        let mag = self.correction[0].hypot(self.correction[1]);
        if mag > limit {
            self.correction = self.correction.map(|x| x * limit / mag);
        }
        let trusted = newer.is_some()
            || [&self.mouse_yaw, &self.mouse_pitch, &self.stick_yaw, &self.stick_pitch]
                .iter()
                .any(|a| a.weighted_scale() != 0.0);
        Prediction {
            turn: self.correction,
            radius: self.orbit.effective(),
            trusted,
            age_ms: if ts == 0 { 0.0 } else { (now.saturating_sub(ts) as f64 * 1e-6).min(100.0) },
            observed,
            error,
            raw,
            newer: newer.is_some(),
        }
    }
}

impl ConsumedInput {
    fn compatible(self, other: Self) -> bool {
        self.generation == other.generation && self.first == other.first && self.vehicle == other.vehicle
    }
}

/// The newest rendered camera, from `dlssfg::dispatched` (Frame Warp on only).
pub(crate) fn publish_view(view: Option<View>, c: ConsumedInput) {
    let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
    tracker.latest = view.map(|v| (v, c));
}

#[derive(Default)]
struct Prediction {
    turn: [f64; 2],
    radius: f64,
    age_ms: f64,
    trusted: bool,
    observed: [f64; 2],
    error: [f64; 2],
    raw: [f64; 2],
    newer: bool,
}

fn radial_clamp(turn: [f64; 2], limit: f64) -> [f64; 2] {
    let mag = turn[0].hypot(turn[1]);
    if !mag.is_finite() || mag < 1e-10 {
        return [0.0; 2];
    }
    turn.map(|x| x * soft_clamp(mag, limit) / mag)
}

fn axis(v: &View, row: usize) -> [f64; 3] {
    std::array::from_fn(|i| v.to_world[row][i])
}

/// For an orbit around a fixed pivot, position = pivot + radius * camera_back.
/// Poorly explained translation and inconsistent radius estimates are rejected.
#[derive(Default)]
struct Orbit {
    radius: f64,
    confidence: f64,
}

impl Orbit {
    fn observe(&mut self, prev: &View, cur: &View, driven: bool) {
        let back = std::array::from_fn(|i| cur.to_world[2][i] - prev.to_world[2][i]);
        let moved = std::array::from_fn(|i| cur.to_world[3][i] - prev.to_world[3][i]);
        let angle_sq = dot3(back, back);
        if !driven || angle_sq < 0.003_f64.powi(2) {
            if dot3(moved, moved) > 0.0004 {
                self.confidence *= 0.65;
            }
            return;
        }
        let r = dot3(moved, back) / angle_sq;
        let residual = std::array::from_fn(|i| moved[i] - r * back[i]);
        if !(0.45..=6.0).contains(&r) || dot3(residual, residual) > 0.12 * dot3(moved, moved) {
            self.confidence *= 0.55;
        } else if self.confidence < 0.05 {
            self.radius = r;
            self.confidence = 0.1;
        } else if (r - self.radius).abs() > 0.35 * self.radius {
            self.confidence *= 0.5;
        } else {
            self.radius += (r - self.radius) * 0.18;
            self.confidence = (self.confidence + 0.14).min(1.0);
        }
    }

    fn effective(&self) -> f64 {
        self.radius * ((self.confidence - 0.25) / 0.75).clamp(0.0, 1.0)
    }
}

static POSE: LazyPose = LazyPose::new();

struct LazyPose(OnceLock<Mutex<PoseTracker>>);

impl LazyPose {
    const fn new() -> Self {
        Self(OnceLock::new())
    }

    fn lock(&self) -> std::sync::LockResult<std::sync::MutexGuard<'_, PoseTracker>> {
        self.0.get_or_init(|| Mutex::new(PoseTracker::new())).lock()
    }
}

// ============================================================================
// 2. Camera geometry
// ============================================================================

#[inline]
fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

#[inline]
fn norm3(v: [f64; 3]) -> [f64; 3] {
    let l = dot3(v, v).sqrt();
    if l > 1e-12 { [v[0] / l, v[1] / l, v[2] / l] } else { [0.0, 0.0, 0.0] }
}

/// Rodrigues rotation of `v` around the unit axis `k` by `angle` radians.
fn rotate_axis(v: [f64; 3], k: [f64; 3], angle: f64) -> [f64; 3] {
    let (s, c) = angle.sin_cos();
    let kxv = cross3(k, v);
    let kdv = dot3(k, v);
    [
        v[0] * c + kxv[0] * s + k[0] * kdv * (1.0 - c),
        v[1] * c + kxv[1] * s + k[1] * kdv * (1.0 - c),
        v[2] * c + kxv[2] * s + k[2] * kdv * (1.0 - c),
    ]
}

/// Soft-knee clamp: fast flicks saturate smoothly below `limit`.
#[inline]
pub(crate) fn soft_clamp(x: f64, limit: f64) -> f64 {
    if limit <= 0.0 {
        return 0.0;
    }
    let knee = limit * 0.75;
    let a = x.abs();
    if a <= knee {
        x
    } else {
        let excess = a - knee;
        let span = limit - knee;
        let out = knee + span * (excess / (excess + span));
        out.copysign(x)
    }
}

/// Yaw around the world's Z and pitch from elevation, as [`orbit_view`] turns them.
pub(crate) fn observed_camera_delta(prev: &View, cur: &View) -> (f64, f64, f64) {
    let f_prev = [-prev.to_world[2][0], -prev.to_world[2][1], -prev.to_world[2][2]];
    let f_cur = axis(cur, 2).map(|x| -x);
    let dyaw = (f_prev[1] * f_cur[0] - f_prev[0] * f_cur[1]).atan2(f_prev[0] * f_cur[0] + f_prev[1] * f_cur[1]);
    let elevation = |f: [f64; 3]| f[2].atan2(f[0].hypot(f[1]));
    let dpitch = elevation(f_cur) - elevation(f_prev);
    let dx = cur.to_world[3][0] - prev.to_world[3][0];
    let dy = cur.to_world[3][1] - prev.to_world[3][1];
    let dz = cur.to_world[3][2] - prev.to_world[3][2];
    (dyaw, dpitch, (dx * dx + dy * dy + dz * dz).sqrt())
}

/// A target [`View`] turned from `rendered` by `(yaw_right_rad, pitch_up_rad)`.
#[cfg(test)]
fn build_target_view(rendered: &View, yaw: f64, pitch: f64) -> View {
    orbit_view(rendered, yaw, pitch, 0.0)
}

fn orbit_view(rendered: &View, yaw_right_rad: f64, pitch_up_rad: f64, radius: f64) -> View {
    let right0 = [rendered.to_world[0][0], rendered.to_world[0][1], rendered.to_world[0][2]];
    let back0 = [rendered.to_world[2][0], rendered.to_world[2][1], rendered.to_world[2][2]];
    let fwd0 = [-back0[0], -back0[1], -back0[2]];
    let pos0 = [rendered.to_world[3][0], rendered.to_world[3][1], rendered.to_world[3][2]];

    let w_up = [0.0, 0.0, 1.0]; // Z up, even at a steep pitch.
    let yaw_angle = -yaw_right_rad;
    let right1 = norm3(rotate_axis(right0, w_up, yaw_angle));
    let fwd1 = norm3(rotate_axis(fwd0, w_up, yaw_angle));

    let cur_pitch = dot3(fwd1, w_up).clamp(-1.0, 1.0).asin();
    const MAX_PITCH: f64 = 1.48;
    let bound = MAX_PITCH.max(cur_pitch.abs());
    let clamped_dp = (cur_pitch + pitch_up_rad).clamp(-bound, bound) - cur_pitch;

    let fwd2 = norm3(rotate_axis(fwd1, right1, clamped_dp));
    let up2 = norm3(cross3(right1, fwd2));
    let right2 = norm3(cross3(fwd2, up2));
    let back2 = [-fwd2[0], -fwd2[1], -fwd2[2]];

    // The inferred pivot kept still; the translation bounded at 5 cm even
    // where a noisy radius estimate meets a fast turn.
    let shift: [f64; 3] = std::array::from_fn(|i| radius * (back2[i] - back0[i]));
    let gain = 0.05 / dot3(shift, shift).sqrt().max(0.05);
    let pos0: [f64; 3] = std::array::from_fn(|i| pos0[i] + gain * shift[i]);
    let to_world = [
        [right2[0], right2[1], right2[2], 0.0],
        [up2[0], up2[1], up2[2], 0.0],
        [back2[0], back2[1], back2[2], 0.0],
        [pos0[0], pos0[1], pos0[2], 1.0],
    ];
    let from_world = [
        [right2[0], up2[0], back2[0], 0.0],
        [right2[1], up2[1], back2[1], 0.0],
        [right2[2], up2[2], back2[2], 0.0],
        [-dot3(pos0, right2), -dot3(pos0, up2), -dot3(pos0, back2), 1.0],
    ];
    View {
        to_world,
        from_world,
        to_clip: rendered.to_clip,
        from_clip: rendered.from_clip,
        near: rendered.near,
        far: rendered.far,
        fov: rendered.fov,
        aspect: rendered.aspect,
    }
}

#[inline]
fn to_f32_16(m: &[[f64; 4]; 4]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for r in 0..4 {
        for c in 0..4 {
            out[r * 4 + c] = m[r][c] as f32;
        }
    }
    out
}

// ============================================================================
// 3. `nvngx_latewarp.dll` and the NGX feature
// ============================================================================

/// Where `nvngx_latewarp.dll` is, looked for once (with Frame Warp on).
pub fn latewarp_dll_path() -> Option<PathBuf> {
    static FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            let mut candidates: Vec<PathBuf> = Vec::new();
            if let Some(p) = std::env::var("CAIPI_LATEWARP_PATH").ok().filter(|p| !p.trim().is_empty()) {
                candidates.push(PathBuf::from(p.trim()));
            }
            if let Some(model) = crate::dlss::model_folder() {
                candidates.push(PathBuf::from(model));
            }
            if let Ok(exe) = std::env::current_exe()
                && let Some(dir) = exe.parent()
            {
                candidates.push(dir.to_path_buf());
                candidates.push(dir.join("dlss"));
            }
            if let Some(dll) = candidates.iter().map(|d| d.join("nvngx_latewarp.dll")).find(|d| d.is_file()) {
                return Some(dll);
            }
            find_file_recursive(Path::new(r"C:\ProgramData\NVIDIA\NGX\models\latewarp"), "nvngx_latewarp.dll", 4)
        })
        .clone()
}

fn find_file_recursive(dir: &Path, target: &str, max_depth: usize) -> Option<PathBuf> {
    if max_depth == 0 || !dir.is_dir() {
        return None;
    }
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_file() && p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(target)) {
            return Some(p);
        }
        if p.is_dir()
            && let Some(hit) = find_file_recursive(&p, target, max_depth - 1)
        {
            return Some(hit);
        }
    }
    None
}

fn give_up(why: Why, line: &str) {
    if WHY.swap(why as u8, Ordering::Relaxed) != why as u8 {
        tracing::warn!("frame warp (Reflex 2): {line}; nothing is warped this run, the present is as with it off");
    }
}

struct NgxLatewarpState {
    params: *mut crate::dlss::Params,
    handle: *mut c_void,
    width: u32,
    height: u32,
    frame_id: u32,
    /// Stable storage for the 4 camera matrices passed by pointer to the evaluation.
    mats: [[f32; 16]; 4],
    failed: bool,
}

// SAFETY: used under the engine's mutex and `crate::dlss::lock()` alone.
unsafe impl Send for NgxLatewarpState {}

impl NgxLatewarpState {
    fn new() -> Option<Self> {
        let Some(ngx) = crate::dlss::ngx() else {
            give_up(Why::NoNgx, "no NGX (DLSS was not readied: an NVIDIA card and its model folder)");
            return None;
        };
        let Some(dll) = latewarp_dll_path() else {
            give_up(
                Why::NoDll,
                "nvngx_latewarp.dll not found (bin\\dlss, beside caipi.exe, CAIPI_LATEWARP_PATH or the driver's NGX models)",
            );
            return None;
        };
        let _guard = crate::dlss::lock();
        let mut params = std::ptr::null_mut();
        // SAFETY: NGX's export; it writes a parameter map's pointer.
        let r = unsafe { (ngx.allocate)(&mut params) };
        if !crate::dlss::succeeded(r) || params.is_null() {
            give_up(Why::NoNgx, &format!("AllocateParameters failed ({})", crate::dlss::result_text(r)));
            return None;
        }
        tracing::info!(dll = %dll.display(), "frame warp (Reflex 2): NGX latewarp ready (feature 15, 4-matrix gather path)");
        Some(Self { params, handle: std::ptr::null_mut(), width: 0, height: 0, frame_id: 0, mats: [[0.0; 16]; 4], failed: false })
    }

    fn release_feature(&mut self) {
        if !self.handle.is_null()
            && let Some(ngx) = crate::dlss::ngx()
        {
            let _guard = crate::dlss::lock();
            // SAFETY: a handle `ngx.create` made; the card is idle (a resize).
            unsafe { (ngx.release)(self.handle) };
        }
        self.handle = std::ptr::null_mut();
        self.width = 0;
        self.height = 0;
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        hudless: &ID3D12Resource,
        depth: &ID3D12Resource,
        output: &ID3D12Resource,
        out_size: [u32; 2],
        depth_size: [u32; 2],
        depth_inverted: bool,
        target: &View,
        rendered: &View,
    ) -> bool {
        if self.failed {
            return false;
        }
        let Some(ngx) = crate::dlss::ngx() else {
            self.failed = true;
            return false;
        };
        let _guard = crate::dlss::lock();
        let map = crate::dlss::Map { params: self.params, layout: ngx.layout };

        if self.handle.is_null() || self.width != out_size[0] || self.height != out_size[1] {
            if !self.handle.is_null() {
                // SAFETY: a handle `ngx.create` made; sizes change only at a resize, card idle.
                unsafe { (ngx.release)(self.handle) };
                self.handle = std::ptr::null_mut();
            }
            map.set_u32(c"Latewarp.Output.Width", out_size[0]);
            map.set_u32(c"Latewarp.Output.Height", out_size[1]);
            let mut handle = std::ptr::null_mut();
            // SAFETY: an open command list, feature 15, a live map.
            let r = unsafe { (ngx.create)(list.as_raw(), NGX_FEATURE_LATEWARP, self.params, &mut handle) };
            if !crate::dlss::succeeded(r) || handle.is_null() {
                give_up(
                    Why::Refused,
                    &format!(
                        "CreateFeature(15) refused at {}x{} ({}): this card or driver may not run Reflex 2",
                        out_size[0],
                        out_size[1],
                        crate::dlss::result_text(r)
                    ),
                );
                self.failed = true;
                return false;
            }
            self.handle = handle;
            self.width = out_size[0];
            self.height = out_size[1];
            tracing::info!(width = out_size[0], height = out_size[1], "frame warp (Reflex 2): NGX feature 15 created");
        }

        // The 4 row-major camera matrices, and `Latewarp.MatrixBuffer` left
        // null so that `nvngx_latewarp.dll` takes its single-pass gather
        // kernel (no scatter holes or blue-noise dither) below 2 degrees.
        self.mats[0] = to_f32_16(&target.from_world);
        self.mats[1] = to_f32_16(&target.to_clip);
        self.mats[2] = to_f32_16(&rendered.from_world);
        self.mats[3] = to_f32_16(&rendered.to_clip);

        map.set_resource(c"Latewarp.HudlessColor", hudless.as_raw());
        map.set_resource(c"Depth", depth.as_raw());
        map.set_resource(c"Output", output.as_raw());
        map.set_resource(c"Latewarp.Backbuffer", std::ptr::null_mut());
        map.set_resource(c"Latewarp.UIColorAlpha", std::ptr::null_mut());
        map.set_resource(c"MotionVectors", std::ptr::null_mut());
        map.set_resource(c"Latewarp.NoWarpMask", std::ptr::null_mut());
        map.set_resource(c"Latewarp.MatrixBuffer", std::ptr::null_mut());

        map.set_pointer(c"Latewarp.WorldToViewMatrix", self.mats[0].as_ptr().cast());
        map.set_pointer(c"Latewarp.ViewToClipMatrix", self.mats[1].as_ptr().cast());
        map.set_pointer(c"Latewarp.PrevRenderedWorldToViewMatrix", self.mats[2].as_ptr().cast());
        map.set_pointer(c"Latewarp.PrevRenderedViewToClipMatrix", self.mats[3].as_ptr().cast());

        let set_rect = |bx: &std::ffi::CStr, by: &std::ffi::CStr, bw: &std::ffi::CStr, bh: &std::ffi::CStr, w: u32, h: u32| {
            map.set_u32(bx, 0);
            map.set_u32(by, 0);
            map.set_u32(bw, w);
            map.set_u32(bh, h);
        };
        set_rect(
            c"Latewarp.HudlessColor.Subrect.Base.X",
            c"Latewarp.HudlessColor.Subrect.Base.Y",
            c"Latewarp.HudlessColor.Subrect.Width",
            c"Latewarp.HudlessColor.Subrect.Height",
            out_size[0],
            out_size[1],
        );
        set_rect(
            c"Latewarp.Output.Subrect.Base.X",
            c"Latewarp.Output.Subrect.Base.Y",
            c"Latewarp.Output.Subrect.Width",
            c"Latewarp.Output.Subrect.Height",
            out_size[0],
            out_size[1],
        );
        set_rect(
            c"Latewarp.Depth.Subrect.Base.X",
            c"Latewarp.Depth.Subrect.Base.Y",
            c"Latewarp.Depth.Subrect.Width",
            c"Latewarp.Depth.Subrect.Height",
            depth_size[0],
            depth_size[1],
        );

        map.set_i32(c"Latewarp.DepthInverted", i32::from(depth_inverted));
        map.set_i32(c"Latewarp.IsRenderedFrame", 0);
        map.set_u32(c"Latewarp.EvalFlags", 0);
        map.set_u32(c"Latewarp.UsePremultiplyUIAlpha", 0);
        self.frame_id = self.frame_id.wrapping_add(1);
        map.set_u32(c"Latewarp.FrameID", self.frame_id);

        // SAFETY: inputs in NON_PIXEL_SHADER_RESOURCE (or a layout that holds
        // a shader's read), the output in UNORDERED_ACCESS; `self.mats`
        // lives through the call.
        let r = unsafe { (ngx.evaluate)(list.as_raw(), self.handle, self.params, std::ptr::null()) };
        if !crate::dlss::succeeded(r) {
            give_up(Why::Failed, &format!("EvaluateFeature failed ({})", crate::dlss::result_text(r)));
            self.failed = true;
            return false;
        }
        true
    }
}

impl Drop for NgxLatewarpState {
    fn drop(&mut self) {
        self.release_feature();
        if !self.params.is_null()
            && let Some(ngx) = crate::dlss::ngx()
        {
            let _guard = crate::dlss::lock();
            // SAFETY: a map `ngx.allocate` made.
            unsafe { (ngx.destroy)(self.params) };
        }
    }
}

// ============================================================================
// 4. The warp at the present
// ============================================================================

/// What the frame being presented was rendered with (`crate::dlssfg::take_for_framewarp`).
pub(crate) struct WarpFrameInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) depth_size: [u32; 2],
    pub(crate) depth_inverted: bool,
    pub(crate) reset: bool,
    pub(crate) view: View,
    pub(crate) consumed: ConsumedInput,
}

struct FrameWarpEngine {
    ngx: Option<NgxLatewarpState>,
    ngx_tried: bool,
    output: Option<ID3D12Resource>,
    out_size: [u32; 2],
    out_fmt: DXGI_FORMAT,
    last_log: Option<Instant>,
}

// SAFETY: used under `ENGINE`'s mutex alone.
unsafe impl Send for FrameWarpEngine {}

impl FrameWarpEngine {
    fn new() -> Self {
        Self { ngx: None, ngx_tried: false, output: None, out_size: [0, 0], out_fmt: DXGI_FORMAT_UNKNOWN, last_log: None }
    }

    /// The warp's output: a texture of ours of the picture's size and
    /// format, at rest in COPY_SOURCE.
    fn ensure_output(&mut self, device: &ID3D12Device, size: [u32; 2], fmt: DXGI_FORMAT) -> bool {
        if self.output.is_some() && self.out_size == size && self.out_fmt == fmt {
            return true;
        }
        self.output = None;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: uav_compatible_format(fmt),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut out: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a texture.
        if let Err(e) = unsafe {
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_SOURCE, None, &mut out)
        } {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::warn!(error = %e, width = size[0], height = size[1], "frame warp (Reflex 2): its output texture could not be made (said once)");
            }
            return false;
        }
        self.output = out;
        self.out_size = size;
        self.out_fmt = fmt;
        true
    }
}

/// Made at the first warp's attempt; none in a run Frame Warp never warped in.
static ENGINE: OnceLock<Mutex<FrameWarpEngine>> = OnceLock::new();

fn engine() -> &'static Mutex<FrameWarpEngine> {
    ENGINE.get_or_init(|| Mutex::new(FrameWarpEngine::new()))
}

/// The swap chain is resized (every submission waited for): the feature and
/// the output, made for the old size, go (also with Frame Warp turned off
/// since). Nothing where it never tried to warp.
pub(crate) fn before_resize() {
    let Some(eng) = ENGINE.get() else { return };
    let mut eng = eng.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ngx) = eng.ngx.as_mut() {
        ngx.release_feature();
    }
    eng.output = None;
    eng.out_size = [0, 0];
}

fn uav_compatible_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    match fmt {
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
        other => other,
    }
}

fn transition(res: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer for the barrier's recording; no reference is taken.
                pResource: unsafe { std::mem::transmute_copy(res) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// Records Reflex 2 Frame Warp on `list`: the picture without the planes
/// over it (`hudless`, readable by a compute shader as it stands: the
/// caller put it in a layout that holds a shader's read) warped to the
/// newest camera into a texture of ours, left in COPY_SOURCE for the caller
/// to copy to the back buffer in the picture's place. `None`: nothing
/// warped this frame (no turn to show, not calibrated, or not available);
/// the caller presents the picture as with Frame Warp off.
pub(crate) fn record_warp(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    hudless: &ID3D12Resource,
    out_size: [u32; 2],
    color_fmt: DXGI_FORMAT,
    inputs: &WarpFrameInputs,
) -> Option<ID3D12Resource> {
    if !active() || WHY.load(Ordering::Relaxed) != Why::None as u8 {
        return None;
    }
    let _zone = caipi_tracy::zone!("frame warp (Reflex 2)");
    let now = now_ns();
    let delay_ns = (f64::from(crate::perf_flags::frame_warp_input_delay_ms()) * 1_000_000.0) as u64;

    let c = inputs.consumed;
    let pred = {
        let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
        let reset = inputs.reset
            || MENU_LOCKED.load(Ordering::Acquire)
            || BLOCK_LOCKED.load(Ordering::Acquire)
            || c.generation != GENERATION.load(Ordering::Acquire)
            || c.first != FIRST_PERSON.load(Ordering::Relaxed)
            || c.vehicle != VEHICLE.load(Ordering::Relaxed);
        tracker.predict(&inputs.view, c, now, delay_ns, reset)
    };
    TRUSTED_NOW.store(pred.trusted, Ordering::Relaxed);
    let [dyaw, dpitch] = pred.turn;
    let turn_deg = dyaw.hypot(dpitch).to_degrees();
    let age_ms = pred.age_ms;
    LAST_AGE_MS_X10.store((age_ms * 10.0).round() as u32, Ordering::Relaxed);
    LAST_WARP_DEG_X100.store((turn_deg * 100.0).round() as u32, Ordering::Relaxed);
    if crate::perf_flags::frame_warp_trace() {
        tracing::info!(
            frame_ns = c.frame_ns,
            mouse_ns = c.mouse_ts,
            pad_ns = c.stick_ts,
            first = c.first,
            vehicle = c.vehicle,
            observed = ?pred.observed,
            raw = ?pred.raw,
            applied = ?pred.turn,
            next_frame_residual = ?pred.error,
            radius = pred.radius,
            newer = pred.newer,
            age_ms,
            "frame warp: camera trace (radians)"
        );
    }
    if turn_deg < 0.02 {
        return None;
    }

    let mut eng = engine().lock().unwrap_or_else(|e| e.into_inner());
    if !eng.ngx_tried {
        eng.ngx_tried = true;
        eng.ngx = NgxLatewarpState::new();
    }
    eng.ngx.as_ref()?;
    if !eng.ensure_output(&host.device, out_size, color_fmt) {
        return None;
    }
    let output = eng.output.as_ref()?.clone();
    let target_view = orbit_view(&inputs.view, dyaw, dpitch, pred.radius);

    // SAFETY: an open list of ours and our own texture in its state of rest.
    unsafe {
        list.ResourceBarrier(&[transition(&output, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
    }
    let ok = eng.ngx.as_mut().is_some_and(|ngx| {
        ngx.evaluate(
            list,
            hudless,
            &inputs.depth,
            &output,
            out_size,
            inputs.depth_size,
            inputs.depth_inverted,
            &target_view,
            &inputs.view,
        )
    });
    // SAFETY: as above; our texture back to its state of rest.
    unsafe {
        list.ResourceBarrier(&[transition(&output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
    }
    if !ok {
        SKIPPED_FRAMES.fetch_add(1, Ordering::Relaxed);
        return None;
    }

    let warped = WARPED_FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    if eng.last_log.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(5)) {
        eng.last_log = Some(Instant::now());
        tracing::info!(
            age_ms = format_args!("{age_ms:.1}"),
            warp_deg = format_args!("{turn_deg:.2}"),
            warped,
            skipped = SKIPPED_FRAMES.load(Ordering::Relaxed),
            first_person = FIRST_PERSON.load(Ordering::Relaxed),
            "frame warp (Reflex 2): telemetry"
        );
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_view(pos: [f64; 3], yaw_right: f64, pitch_up: f64) -> View {
        let base = View {
            to_world: [[1.0, 0.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, -1.0, 0.0, 0.0], [pos[0], pos[1], pos[2], 1.0]],
            from_world: [[1.0, 0.0, 0.0, 0.0], [0.0, 0.0, -1.0, 0.0], [0.0, 1.0, 0.0, 0.0], [-pos[0], -pos[2], pos[1], 1.0]],
            to_clip: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.7777778, 0.0, 0.0], [0.0, 0.0, 0.0001, -1.0], [0.0, 0.0, 0.1, 0.0]],
            from_clip: [[1.0, 0.0, 0.0, 0.0], [0.0, 0.5625, 0.0, 0.0], [0.0, 0.0, 0.0, 10.0], [0.0, 0.0, -1.0, 0.001]],
            near: 0.1,
            far: 1000.0,
            fov: 1.0,
            aspect: 16.0 / 9.0,
        };
        if yaw_right == 0.0 && pitch_up == 0.0 { base } else { build_target_view(&base, yaw_right, pitch_up) }
    }

    #[test]
    fn off_by_default_and_the_menu_wins_over_the_environment() {
        // (Tests share the process: only the override's effect is checked.)
        ask(Some(false));
        assert!(!active());
        assert_eq!(status(), "Off.");
        assert_eq!(snapshot_consumed().generation, 0, "nothing read while off");
        ask(Some(true));
        assert!(active());
        ask(Some(false));
        assert!(!active());
    }

    #[test]
    fn axis_calibrator_learns_scale_and_gates_trust() {
        let mut cal = AxisCalibrator::new(6.0, 4000.0, 2e-5);
        assert!(!cal.is_trusted());
        let true_scale = 0.0018_f64;
        for _ in 0..20 {
            cal.measure(20.0, 20.0 * true_scale);
        }
        assert!(cal.is_trusted());
        assert!((cal.per_unit() - true_scale).abs() < 1e-6);
        // A sudden unpredicted camera jump (cutscene, smoothing mismatch) cuts trust.
        for _ in 0..5 {
            cal.measure(20.0, 20.0 * true_scale * 2.5);
        }
        assert!(!cal.is_trusted());
    }

    #[test]
    fn target_view_rotation_matches_observed_delta() {
        let v0 = test_view([10.0, 20.0, 1.8], 0.0, 0.0);
        let v1 = build_target_view(&v0, 0.03, 0.015);
        let (dyaw, dpitch, pos_jump) = observed_camera_delta(&v0, &v1);
        assert!((dyaw - 0.03).abs() < 1e-5, "dyaw={dyaw}");
        assert!((dpitch - 0.015).abs() < 1e-5, "dpitch={dpitch}");
        assert!(pos_jump < 1e-9);
    }

    #[test]
    fn diagonal_turn_respects_radial_limit() {
        let limit = 1.9_f64.to_radians();
        let [x, y] = radial_clamp([0.2, -0.1], limit);
        assert!(x.hypot(y) < limit && x.hypot(y) > 0.95 * limit);
        assert!((x + 2.0 * y).abs() < 1e-10);
        assert_eq!(radial_clamp([f64::NAN, 0.0], limit), [0.0; 2]);
    }

    #[test]
    fn orbit_preserves_pivot_and_rejects_unrelated_translation() {
        let mut v = test_view([15.0, 10.0, 2.0], 0.0, 0.0);
        let mut orbit = Orbit::default();
        for _ in 0..12 {
            let next = orbit_view(&v, 0.01, 0.003, 3.0);
            for i in 0..3 {
                let pivot = |v: &View| v.to_world[3][i] - 3.0 * v.to_world[2][i];
                assert!((pivot(&v) - pivot(&next)).abs() < 1e-9);
                assert!((dot3(axis(&next, 3), axis(&next, i)) + next.from_world[3][i]).abs() < 1e-9);
            }
            orbit.observe(&v, &next, true);
            v = next;
        }
        assert!((orbit.effective() - 3.0).abs() < 1e-8);
        let mut bad = orbit_view(&v, 0.01, 0.0, 0.0);
        bad.to_world[3][2] += 0.5;
        for _ in 0..3 {
            orbit.observe(&v, &bad, true);
        }
        assert_eq!(orbit.effective(), 0.0);
        let far = orbit_view(&v, 0.2, 0.1, 5.5);
        assert!(observed_camera_delta(&v, &far).2 <= 0.050001);
    }

    #[test]
    fn steep_pitch_and_yaw_wrap_use_world_z() {
        let v = test_view([0.0; 3], 3.13, -1.16);
        let next = build_target_view(&v, 0.04, -0.01);
        let (yaw, pitch, _) = observed_camera_delta(&v, &next);
        assert!((yaw - 0.04).abs() < 1e-8 && (pitch + 0.01).abs() < 1e-8);
    }

    #[test]
    fn delayed_input_never_rewinds_past_the_consumed_packet() {
        let mut t = PoseTracker::new();
        t.push_mouse(10, 3, 5);
        t.consume_mouse(11);
        let base = t.consumed;
        t.push_mouse(12, 10, 20);
        t.push_mouse(13, 20, 30);
        assert_eq!(t.live_mouse_at(5, base), (3, 5));
        assert_eq!(t.live_mouse_at(12, base), (10, 20));
        assert_eq!(t.live_mouse_at(14, base), (20, 30));
        assert_eq!((t.consumed.mouse_x, t.consumed.mouse_y), (3, 5));
    }

    #[test]
    fn newer_view_consumes_its_input_once_and_cuts_clear_prediction() {
        let mut tracker = PoseTracker::new();
        let v = test_view([0.0; 3], 0.0, 0.0);
        let c = ConsumedInput { first: true, frame_ns: 10_000_000, mouse_ts: 9_000_000, scale: [0.001, -0.001], ..Default::default() };
        tracker.predict(&v, c, c.frame_ns, 0, false);
        let c2 = ConsumedInput { frame_ns: 30_000_000, mouse_ts: 29_000_000, mouse_x: 10, ..c };
        let c3 = ConsumedInput { frame_ns: 50_000_000, mouse_ts: 49_000_000, mouse_x: 20, ..c };
        tracker.latest = Some((build_target_view(&v, 0.02, 0.0), c3));
        tracker.push_mouse(48_000_000, 20, 0);
        let pred = tracker.predict(&build_target_view(&v, 0.01, 0.0), c2, 51_000_000, 0, false);
        assert!(pred.newer && (pred.raw[0] - 0.01).abs() < 1e-8);
        assert!(pred.turn[0] > 0.0 && pred.radius == 0.0);
        assert_eq!(tracker.predict(&v, c3, 52_000_000, 0, true).turn, [0.0; 2]);
    }

    #[test]
    fn confidence_and_zoom_recalibrate_without_an_on_off_threshold() {
        let mut a = AxisCalibrator::new(6.0, 4000.0, 2e-5);
        a.observe_mouse(10.0, 0.01, 0.001, 0.0);
        assert!(a.weighted_scale() > 0.0 && a.weighted_scale() < 0.001);
        a.observe_mouse(10.0, -0.005, -0.0005, 0.001);
        assert!(a.weighted_scale() < 0.0 && a.weighted_scale() > -0.0005);
    }

    #[test]
    fn soft_clamp_stays_below_gather_threshold() {
        let lim = 1.9_f64.to_radians();
        assert!((soft_clamp(0.01, lim) - 0.01).abs() < 1e-9);
        assert!(soft_clamp(0.5, lim) < lim);
        assert!(soft_clamp(-0.5, lim) > -lim);
    }
}
