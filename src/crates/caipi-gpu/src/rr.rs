//! DLSS Ray Reconstruction (NGX feature 13, `SuperSamplingDenoising`,
//! `nvngx_dlssd.dll`) in place of DLSS Super Resolution: NVIDIA only, and
//! off unless asked (`CAIPI_RR=1`, or the menu's `ray_reconstruction`, live).
//!
//! With a window for fades ([`fresh_frames`]) and no patches of the title's
//! code: the title's own denoisers stay on, and RR gets the colour they
//! made, with these guides.
//!
//! - The G-buffer is found where the title binds it (`OMSetRenderTargets`,
//!   [`gbuffer`]): six targets of formats 29/28/28/28/34/28 and a depth view,
//!   at the render size ([`BUILT_IN`]; `CAIPI_RR_GBUFFER` names another).
//! - A compute pass of ours ([`convert`], compiled when first used, as
//!   `crate::indirect`'s is: no translation and no shader cache) makes of it
//!   linear diffuse albedo, specular albedo integrated with `EnvBRDFApprox2`,
//!   and world normals with linear roughness, right before the evaluation.
//! - The camera is read from the constants of `71883e40620a567a`
//!   ([`note_view`]), the projection made of the FidelityFX description's
//!   planes and field of view (`crate::dlss`).
//! - `CAIPI_RR_WATER=1` (off): the water's surface, which the G-buffer does
//!   not hold, joins the guides ([`water`]).
//!
//! Any frame without the guides, without an HDR colour or that NGX refuses
//! is upscaled by DLSS SR as when RR is off; [`GIVE_UP_AFTER`] refusals in
//! a row end RR for the run. With RR off the hooks of the draws cost one
//! atomic load ([`watching`]).

mod convert;
pub(crate) mod gbuffer;
pub(crate) mod water;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::*};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::HostList;

/// The title's G-buffer pass (1.0.2.1): albedo in slot 0 (sRGB), the normal
/// (24-bit octahedral, `.gba`) and gloss (`.r`) in slot 1, the specular F0
/// (stored `x2*(2-x2)`) in slot 2.
pub const BUILT_IN: &str = "pass:29/28/28/28/34/28,albedo:0,specular:2f0sq,normals:1oct24,roughness:1gloss";

const FFX_HDR: u32 = 1 << 0;
/// NGX's refusals to evaluate in a row after which RR is given up for the
/// run.
pub(crate) const GIVE_UP_AFTER: u64 = 30;
/// Frames a G-buffer binding (and the camera) stays usable after it was
/// seen (`CAIPI_RR_FRESH_FRAMES`): black fades
/// and loading screens skip the G-buffer pass for a few frames, and a
/// shorter window flips RR -> SR -> RR there, each flip a history reset.
const DEFAULT_FRESH_FRAMES: u64 = 30;
const MOST_FRESH_FRAMES: u64 = 600;

/// [`HOOKS`]: RR may run ([`ready`]), the G-buffer probe wants bindings, RR
/// may run and its guides take the water ([`keeps_water`]).
const READY: u8 = 1;
const PROBING: u8 = 2;
const WATER: u8 = 4;
/// What the hooks of the draws look for, one word: 0 with RR off.
static HOOKS: AtomicU8 = AtomicU8::new(0);
/// The menu's choice ([`ask`]): 0 none (the environment's), 1 off, 2 on.
static ASKED_OVERRIDE: AtomicU8 = AtomicU8::new(0);
static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static FAILED_IN_A_ROW: AtomicU64 = AtomicU64::new(0);
/// Since the start: frames upscaled by RR, frames RR was on and SR upscaled.
static USED: AtomicU64 = AtomicU64::new(0);
static FELL_BACK: AtomicU64 = AtomicU64::new(0);
/// Since the last report (diagnostics): the same two.
#[cfg(feature = "diagnostics")]
static USED_LATELY: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static FELL_BACK_LATELY: AtomicU64 = AtomicU64::new(0);
/// Which upscaled the last frame RR was on for ([`Taken`]): 0 none yet, 1
/// SR, 2 RR; and how often that changed.
static LAST_TAKEN: AtomicU8 = AtomicU8::new(0);
static SWITCHES: AtomicU64 = AtomicU64::new(0);
/// An upscaler dispatch was seen with the hooks on (the probe waits for it:
/// the boot's passes are no G-buffer's).
static DISPATCHED: AtomicBool = AtomicBool::new(false);
/// The hit distance texture and the camera, with the frame they were seen in.
static HIT: Mutex<Option<(usize, u64)>> = Mutex::new(None);
static VIEW: Mutex<Option<(View, u64)>> = Mutex::new(None);

/// `CAIPI_RR`, read once: the environment is the launch's.
fn env_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| caipi_core::switch::on("CAIPI_RR"))
}

/// Whether RR is asked for: the menu's choice, else `CAIPI_RR`.
pub fn asked() -> bool {
    match ASKED_OVERRIDE.load(Relaxed) {
        1 => false,
        2 => true,
        _ => env_asked(),
    }
}

/// The menu's choice (`caipi_hle::settings`): `None` leaves `CAIPI_RR`'s.
/// Takes effect at the next upscaler dispatch; turned off, the guides'
/// textures go now and the feature at that dispatch (`crate::dlss`).
pub fn ask(on: Option<bool>) {
    let was = ready();
    ASKED_OVERRIDE.store(
        match on {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        },
        Relaxed,
    );
    refresh();
    if !asked() {
        release_guides();
    }
    if ready() != was {
        tracing::info!(on = ready(), "Ray Reconstruction: switched by the settings");
    }
}

/// [`HOOKS`] again, from what it follows.
fn refresh() {
    let available = crate::dlss::rr_available();
    let ready = asked() && available && !GIVEN_UP.load(Relaxed);
    let probing = available && gbuffer::probe_wanted();
    let water = ready && water_on();
    HOOKS.store(
        if ready { READY } else { 0 } | if probing { PROBING } else { 0 } | if water { WATER } else { 0 },
        Relaxed,
    );
}

/// DLSS's preparation ended (`crate::dlss::prepare`), `why_not` its error:
/// whether RR can run is known from here. One line when RR is asked.
pub(crate) fn prepared(why_not: Option<&str>) {
    refresh();
    if !asked() {
        return;
    }
    if ready() {
        tracing::info!(
            preset = preset_name(preset()),
            fresh_frames = fresh_frames(),
            hit_distance = hit_on(),
            reactive_mask = reactive_on(),
            water = water_on(),
            camera = !camera_off(),
            keep_sr = keep_sr(),
            "Ray Reconstruction: on (CAIPI_RR); DLSS SR upscales each frame it cannot"
        );
    } else {
        let why = why_not.unwrap_or("NGX has no SuperSamplingDenoising (an NVIDIA card, a recent driver and nvngx_dlssd.dll in the dlss folder)");
        tracing::warn!("Ray Reconstruction: CAIPI_RR is ignored: {why}");
    }
}

/// Whether the draws' hooks look for anything (the G-buffer binding, the
/// camera's constants): one atomic load, all they cost with RR off.
#[inline]
pub(crate) fn watching() -> bool {
    HOOKS.load(Relaxed) != 0
}

/// Whether RR may upscale: asked, available, and not given up.
#[inline]
pub(crate) fn ready() -> bool {
    HOOKS.load(Relaxed) & READY != 0
}

/// Whether the water's surface goes to the guides: [`ready`], with
/// `CAIPI_RR_WATER=1`. One atomic load.
#[inline]
pub(crate) fn keeps_water() -> bool {
    HOOKS.load(Relaxed) & WATER != 0
}

/// The menu's line for the option.
pub fn status() -> String {
    if !crate::dlss::rr_available() {
        return "Unavailable: NGX has no SuperSamplingDenoising (an NVIDIA card and bin\\dlss\\nvngx_dlssd.dll).".to_owned();
    }
    if GIVEN_UP.load(Relaxed) {
        return format!("Given up after {GIVE_UP_AFTER} NGX refusals in a row; DLSS SR upscales.");
    }
    if !asked() {
        return "Off (DLSS Super Resolution).".to_owned();
    }
    let used = USED.load(Relaxed);
    let fell = FELL_BACK.load(Relaxed);
    if used > 0 {
        format!("Active ({used} frames), {fell} SR fallbacks.")
    } else {
        format!("On, waiting for the G-buffer pass ({fell} SR fallbacks).")
    }
}

/// The RR preset (`CAIPI_RR_PRESET`: d, e or f; default e, matching LMB v0.9.0).
/// The runtime (310.9) has D, E and F only, all transformers, and the same cost.
pub(crate) fn preset() -> u32 {
    static PRESET: OnceLock<u32> = OnceLock::new();
    *PRESET.get_or_init(|| preset_of(&std::env::var("CAIPI_RR_PRESET").unwrap_or_default()))
}

const PRESET_E: u32 = 5;
const PRESET_F: u32 = 6;

fn preset_of(value: &str) -> u32 {
    match value.trim().to_ascii_lowercase().as_str() {
        "default" | "0" => 0,
        "d" | "4" => 4,
        "e" | "5" | "" => PRESET_E,
        "f" | "6" => PRESET_F,
        other => {
            tracing::warn!("CAIPI_RR_PRESET={other} is not d, e or f; E is used");
            PRESET_E
        }
    }
}

fn preset_name(preset: u32) -> String {
    match preset {
        0 => "default".to_owned(),
        1..=15 => char::from(b'A' + (preset - 1) as u8).to_string(),
        n => n.to_string(),
    }
}

/// `CAIPI_RR_FRESH_FRAMES` (1 to 600, default 30): the frames a G-buffer
/// binding stays usable ([`DEFAULT_FRESH_FRAMES`]). The caches hold the
/// title's addresses and not the textures, which alone would call for 4 at most:
/// here each slot's format and size are kept with its address and checked
/// again at each use ([`gbuffer::Slot`]), and a target rebuild (the
/// title's reset) forgets every address ([`reset_guides`]).
pub(crate) fn fresh_frames() -> u64 {
    static FRAMES: OnceLock<u64> = OnceLock::new();
    *FRAMES.get_or_init(|| fresh_frames_of(std::env::var("CAIPI_RR_FRESH_FRAMES").ok().as_deref()))
}

fn fresh_frames_of(value: Option<&str>) -> u64 {
    value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(DEFAULT_FRESH_FRAMES, |n| n.clamp(1, MOST_FRESH_FRAMES))
}

/// Whether something seen in frame `seen` is still usable in frame `now`,
/// within `limit` frames.
fn fresh(now: u64, seen: u64, limit: u64) -> bool {
    (now.saturating_sub(limit)..=now).contains(&seen)
}

/// `CAIPI_RR_HIT=1` (off): the reflection filter's table entry taken as the
/// specular hit distance. Off by default: that entry is
/// the half-size linear depth, not a hit distance (our study of 11/12).
fn hit_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| caipi_core::switch::on("CAIPI_RR_HIT"))
}

/// `CAIPI_DLSS_REACTIVE` (default `on`): feeds the title's FidelityFX reactive
/// mask (`0xD8`) into DLSS SR and Ray Reconstruction (`DLSS.Input.Bias.Current.Color.Mask`).
/// - `0` / `off` / `false` / `no`: disabled (previous behaviour).
/// - `both` / `all` / `trans`: combines `max(reactive, transparencyAndComposition)` in RR.
/// - unset / `1` / `on` / `reactive` (default): title reactive mask only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TitleReactive {
    Off,
    Reactive,
    Both,
}

pub(crate) fn title_reactive_mode() -> TitleReactive {
    static MODE: OnceLock<TitleReactive> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("CAIPI_DLSS_REACTIVE").ok().as_deref().map(str::trim) {
            Some(v) if matches!(v.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") => TitleReactive::Off,
            Some(v) if matches!(v.to_ascii_lowercase().as_str(), "both" | "all" | "trans") => TitleReactive::Both,
            _ => TitleReactive::Reactive,
        };
        tracing::info!(?mode, "DLSS: title FidelityFX reactive mask forwarding (CAIPI_DLSS_REACTIVE)");
        mode
    })
}

/// `CAIPI_RR_REACTIVE=1` (off): a reactive mask made from the colour's
/// brightness (`saturate((luma - 4) / 12) * 0.85`) for RR's history. Off by
/// default: the title's own FidelityFX reactive mask is preferred (`CAIPI_DLSS_REACTIVE`),
/// and the brightness mask is suspected of grain on bright surfaces.
fn reactive_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| caipi_core::switch::on("CAIPI_RR_REACTIVE"))
}

/// `CAIPI_RR_WATER=1` (off): the water's normal and roughness in the guides
/// where water covers the G-buffer, for calmer reflections ([`water`]).
fn water_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| caipi_core::switch::on("CAIPI_RR_WATER"))
}

/// `CAIPI_RR_CAMERA=0`: no camera (no world-to-view matrix, and N.V a
/// constant in the specular albedo). On by default.
fn camera_off() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    !crate::perf_flags::env_bool(&ON, "CAIPI_RR_CAMERA", "Ray Reconstruction: the camera from the title's constants")
}

/// `CAIPI_RR_TRANSLATION=0`: the camera's rotation alone in the world-to-view
/// matrix. On by default.
fn translation_off() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    !crate::perf_flags::env_bool(&ON, "CAIPI_RR_TRANSLATION", "Ray Reconstruction: the camera's position in its matrix")
}

/// `CAIPI_RR_KEEP_SR=0`: the SR feature let go while RR upscales. On by
/// default: made again at a fallback,
/// it would stall that frame.
pub(crate) fn keep_sr() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "CAIPI_RR_KEEP_SR", "Ray Reconstruction: the SR feature kept beside it")
}

/// `CAIPI_RR_PREWARM_SR=0`: no SR feature made beside the first RR one
/// where the card has room. On by default.
pub(crate) fn prewarm_sr() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    keep_sr() && crate::perf_flags::env_bool(&ON, "CAIPI_RR_PREWARM_SR", "Ray Reconstruction: SR made with the first RR feature")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Roughness {
    Packed,
    Slot(usize),
    Gloss(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Normals {
    Plain,
    Oct24,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Specular {
    Albedo,
    F0,
    F0Squared,
}

/// A G-buffer layout: the pass's formats by slot (0 a null slot), and where
/// each guide is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Map {
    pub pass: Vec<u32>,
    pub albedo: usize,
    pub specular: usize,
    pub specular_kind: Specular,
    pub normals: usize,
    pub normals_kind: Normals,
    pub roughness: Roughness,
    pub specular_motion: Option<usize>,
}

fn slot_and_suffix(key: &str, value: &str) -> Result<(usize, String), String> {
    let digits = value.chars().take_while(char::is_ascii_digit).count();
    let slot = value[..digits].parse::<usize>().map_err(|_| format!("{key}: `{value}` is not a slot number"))?;
    Ok((slot, value[digits..].trim().to_ascii_lowercase()))
}

impl Map {
    pub(crate) fn parse(spec: &str) -> Result<Map, String> {
        let mut pass = None;
        let (mut albedo, mut specular, mut normals, mut roughness, mut specular_motion) = (None, None, None, None, None);
        for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (key, value) = part.split_once(':').ok_or_else(|| format!("`{part}` is not key:value"))?;
            let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
            let plain = |v: &str| match slot_and_suffix(&key, v)? {
                (n, s) if s.is_empty() => Ok(n),
                (_, s) => Err(format!("{key}: `{s}` after the slot means nothing here")),
            };
            match key.as_str() {
                "pass" => {
                    let formats = value
                        .split('/')
                        .map(|f| match f.trim() {
                            "_" => Ok(0),
                            f => f.parse::<u32>().map_err(|_| format!("pass: `{f}` is not a format number")),
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    if formats.len() > gbuffer::MOST_TARGETS {
                        return Err(format!("pass: {} targets, at most {} are bound", formats.len(), gbuffer::MOST_TARGETS));
                    }
                    pass = Some(formats);
                }
                "albedo" => albedo = Some(plain(value)?),
                "specular" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    let kind = match s.as_str() {
                        "" => Specular::Albedo,
                        "f0" => Specular::F0,
                        "f0sq" => Specular::F0Squared,
                        _ => return Err(format!("specular: `{s}` is not f0 or f0sq")),
                    };
                    specular = Some((n, kind));
                }
                "normals" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    let kind = match s.as_str() {
                        "" => Normals::Plain,
                        "oct24" => Normals::Oct24,
                        _ => return Err(format!("normals: `{s}` is not oct24")),
                    };
                    normals = Some((n, kind));
                }
                "roughness" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    if !matches!(s.as_str(), "" | "a" | "gloss") {
                        return Err(format!("roughness: `{s}` is not a or gloss"));
                    }
                    roughness = Some((n, s));
                }
                "specmv" => specular_motion = Some(plain(value)?),
                _ => return Err(format!("unknown key `{key}`")),
            }
        }
        let missing = |name: &str| format!("no {name}");
        let pass = pass.ok_or_else(|| missing("pass"))?;
        let albedo = albedo.ok_or_else(|| missing("albedo"))?;
        let (specular, specular_kind) = specular.ok_or_else(|| missing("specular"))?;
        let (normals, normals_kind) = normals.ok_or_else(|| missing("normals"))?;
        let (rough_slot, how) = roughness.ok_or_else(|| missing("roughness"))?;
        let red_free = normals_kind == Normals::Oct24;
        let roughness = match (how.as_str(), rough_slot == normals) {
            ("a", true) if red_free => return Err(format!("roughness:{rough_slot}a conflicts with oct24 normals")),
            ("a", true) => Roughness::Packed,
            ("a", false) => return Err(format!("roughness:{rough_slot}a must match normals slot ({normals})")),
            (_, true) if !red_free => return Err(format!("roughness:{rough_slot} collides with plain normals")),
            ("gloss", _) => Roughness::Gloss(rough_slot),
            _ => Roughness::Slot(rough_slot),
        };
        let map = Map { pass, albedo, specular, specular_kind, normals, normals_kind, roughness, specular_motion };
        for (name, slot) in map.slots() {
            match map.pass.get(slot) {
                None => return Err(format!("{name}:{slot}: slot past pass length {}", map.pass.len())),
                Some(0) => return Err(format!("{name}:{slot}: null slot")),
                Some(_) => {}
            }
        }
        Ok(map)
    }

    fn slots(&self) -> impl Iterator<Item = (&'static str, usize)> {
        let roughness = match self.roughness {
            Roughness::Packed => None,
            Roughness::Slot(s) | Roughness::Gloss(s) => Some(("roughness", s)),
        };
        [("albedo", self.albedo), ("specular", self.specular), ("normals", self.normals)]
            .into_iter()
            .chain(roughness)
            .chain(self.specular_motion.map(|s| ("specmv", s)))
    }

    fn roughness_slot(&self) -> usize {
        match self.roughness {
            Roughness::Packed => self.normals,
            Roughness::Slot(s) | Roughness::Gloss(s) => s,
        }
    }

    pub(crate) fn converts(&self) -> bool {
        self.normals_kind != Normals::Plain
            || self.specular_kind != Specular::Albedo
            || matches!(self.roughness, Roughness::Gloss(_))
            || self.roughness_slot() == self.normals && self.roughness != Roughness::Packed
            || self.pass.get(self.albedo).is_some_and(|&f| srgb(f))
    }

    /// Whether RR is told the roughness is in the normals' alpha
    /// (`DLSS.Roughness.Mode`): always for converted guides.
    pub(crate) fn packed(&self) -> bool {
        self.converts() || self.roughness == Roughness::Packed
    }

    fn plain_normals_refused(&self, format: u32) -> Option<String> {
        (self.normals_kind == Normals::Plain && !matches!(format, 2 | 6 | 10))
            .then(|| format!("format {format} is not RGB16F, RGBA16F or RGBA32F"))
    }
}

/// The run's layout (`CAIPI_RR_GBUFFER`, else [`BUILT_IN`]; `none`: no
/// G-buffer detection).
fn map() -> Option<Result<&'static Map, &'static str>> {
    static MAP: OnceLock<Option<Result<Map, String>>> = OnceLock::new();
    MAP.get_or_init(|| {
        let raw = std::env::var("CAIPI_RR_GBUFFER").ok();
        let spec = raw.as_deref().unwrap_or(BUILT_IN).trim();
        if spec.eq_ignore_ascii_case("none") { None } else { Some(Map::parse(spec)) }
    })
    .as_ref()
    .map(|r| r.as_ref().map_err(String::as_str))
}

fn srgb(format: u32) -> bool {
    matches!(format, 29 | 72 | 75 | 78 | 91 | 93 | 99)
}

pub(crate) fn typeless(format: u32) -> bool {
    matches!(format, 1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 83 | 90 | 92 | 94 | 97)
}

/// The camera, from the constants of the title's opaque temporal resolve
/// (`71883e40620a567a`): rotation rows at word 0, their inverse at 32, the
/// position at 48, the projection's scales at 16 and 21.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub world_to_view: [[f32; 4]; 4],
    pub view_to_world: [[f32; 4]; 4],
    pub position: [f32; 3],
    pub scale: [f32; 2],
}

impl View {
    pub(crate) fn of_constants(words: &[u32]) -> Option<View> {
        if words.len() < 51 {
            return None;
        }
        let w = |i: usize| f32::from_bits(words[i]);
        let block = |at: usize| -> [[f32; 4]; 4] { std::array::from_fn(|r| std::array::from_fn(|c| w(at + r * 4 + c))) };
        let (rotation, inverse) = (block(0), block(32));
        let dot = |a: &[f32; 4], b: &[f32; 4]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let rotation_rows = (0..3).all(|i| {
            (0..3).all(|j| (dot(&rotation[i], &rotation[j]) - f32::from(u8::from(i == j))).abs() < 1e-3) && rotation[i][3] == 0.0
        });
        let no_translation = rotation[3] == [0.0, 0.0, 0.0, 1.0] && inverse[3] == [0.0, 0.0, 0.0, 1.0];
        let transposed = (0..3).all(|i| (0..3).all(|j| (rotation[i][j] - inverse[j][i]).abs() < 1e-4));
        let scale = [w(16), w(21)].map(|s| if s.is_finite() && s > 0.0 { s } else { 0.0 });
        if !(rotation_rows && no_translation && transposed) {
            return None;
        }
        let position = [w(48), w(49), w(50)];
        if !position.iter().all(|p| p.is_finite()) {
            return None;
        }
        let mut world_to_view = rotation;
        // Row-vector convention (`v_row * M`): row 3 holds `-pos * R` so `[pos, 1] * WTV == [0, 0, 0, 1]`.
        for j in 0..3 {
            world_to_view[3][j] = -(position[0] * rotation[0][j] + position[1] * rotation[1][j] + position[2] * rotation[2][j]);
        }
        world_to_view[3][3] = 1.0;
        Some(View { world_to_view, view_to_world: inverse, position, scale })
    }
}

/// The opaque temporal resolve's constants (`crate::draw`), with RR ready.
pub(crate) fn note_view(words: &[u32]) {
    if let Some(view) = View::of_constants(words) {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(forward = ?view.view_to_world[2], position = ?view.position, "Ray Reconstruction: captured camera view");
        }
        *VIEW.lock().unwrap_or_else(|e| e.into_inner()) = Some((view, crate::queue::presented() + 1));
    }
}

/// The reflection filter's table entry (`63381c3250b287fa`, `crate::draw`),
/// with RR ready and `CAIPI_RR_HIT=1`.
pub(crate) fn note_hit_distance(resource: usize) {
    *HIT.lock().unwrap_or_else(|e| e.into_inner()) = Some((resource, crate::queue::presented() + 1));
}

/// Whether the hooks of the compute dispatches want the hit distance.
pub(crate) fn wants_hit_distance() -> bool {
    hit_on()
}

fn view(now: u64, limit: u64) -> Option<View> {
    if camera_off() {
        return None;
    }
    let (mut v, frame) = (*VIEW.lock().unwrap_or_else(|e| e.into_inner()))?;
    if !fresh(now, frame, limit) {
        return None;
    }
    if translation_off() {
        v.world_to_view[3] = [0.0, 0.0, 0.0, 1.0];
    }
    Some(v)
}

/// Which upscaled a frame RR was on for, and the changes between them: one
/// word of the two values (1 SR, 2 RR; 0 none yet).
struct Taken<'a> {
    last: &'a AtomicU8,
    switches: &'a AtomicU64,
}

impl Taken<'_> {
    /// `by_rr` upscaled: whether that is a change from the frame before.
    fn took(&self, by_rr: bool) -> Option<u64> {
        let now = if by_rr { 2 } else { 1 };
        let before = self.last.swap(now, Relaxed);
        (before != 0 && before != now).then(|| self.switches.fetch_add(1, Relaxed) + 1)
    }
}

static TAKEN: Taken<'static> = Taken { last: &LAST_TAKEN, switches: &SWITCHES };

/// A frame RR was on for was upscaled by RR (`by_rr`) or by SR. A change
/// is said for the first ten and each hundredth (the histories need no
/// word of it: each feature resets where it missed a dispatch, `crate::dlss`
/// `History`).
pub(crate) fn took(by_rr: bool) {
    if let Some(switches) = TAKEN.took(by_rr)
        && (switches <= 10 || switches.is_multiple_of(100))
    {
        tracing::info!(switches, to = if by_rr { "Ray Reconstruction" } else { "DLSS SR" }, "DLSS: switched denoiser");
    }
}

/// NGX refusals in a row, given up at [`GIVE_UP_AFTER`].
struct Refusals<'a> {
    in_a_row: &'a AtomicU64,
    given_up: &'a AtomicBool,
}

impl Refusals<'_> {
    fn succeeded(&self) {
        self.in_a_row.store(0, Relaxed);
    }

    /// Another refusal: whether RR is given up with it (true once).
    fn refused(&self) -> bool {
        self.in_a_row.fetch_add(1, Relaxed) + 1 >= GIVE_UP_AFTER && !self.given_up.swap(true, Relaxed)
    }
}

static REFUSALS: Refusals<'static> = Refusals { in_a_row: &FAILED_IN_A_ROW, given_up: &GIVEN_UP };

pub(crate) fn eval_succeeded() {
    REFUSALS.succeeded();
    USED.fetch_add(1, Relaxed);
    #[cfg(feature = "diagnostics")]
    USED_LATELY.fetch_add(1, Relaxed);
    took(true);
}

fn refused(why: &str) {
    let _: Option<()> = fallback(why);
    if REFUSALS.refused() {
        tracing::warn!("Ray Reconstruction: {GIVE_UP_AFTER} NGX refusals in a row; DLSS SR upscales for the rest of the run");
        refresh();
        release_guides();
    }
}

/// NGX would not make the feature (not asked again for the same sizes,
/// not counted toward giving up; a new size may be made).
pub(crate) fn creation_failed(result: &str) {
    let _: Option<()> = fallback(&format!("NGX could not make the Ray Reconstruction feature ({result})"));
}

pub(crate) fn eval_failed(result: &str) {
    refused(&format!("NGX refused to evaluate Ray Reconstruction ({result})"));
}

/// A frame RR was on for and SR upscales, `why`: counted, said once for
/// each new reason.
fn fallback<T>(why: &str) -> Option<T> {
    FELL_BACK.fetch_add(1, Relaxed);
    #[cfg(feature = "diagnostics")]
    FELL_BACK_LATELY.fetch_add(1, Relaxed);
    static LAST: Mutex<String> = Mutex::new(String::new());
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last != why {
        tracing::warn!(
            used = USED.load(Relaxed),
            fell_back = FELL_BACK.load(Relaxed),
            "Ray Reconstruction: {why}; DLSS SR upscales this frame (said once for each reason)"
        );
        why.clone_into(&mut last);
    }
    None
}

/// The title asked a history reset: the G-buffer and camera addresses go
/// unless seen in frame `keep_frame` (a camera cut keeps this frame's,
/// bound before the dispatch); `None` forgets them all.
pub(crate) fn reset_guides(keep_frame: Option<u64>) {
    gbuffer::reset(keep_frame);
    let _ = HIT.lock().unwrap_or_else(|e| e.into_inner()).take_if(|(_, frame)| Some(*frame) != keep_frame);
    let _ = VIEW.lock().unwrap_or_else(|e| e.into_inner()).take_if(|(_, frame)| Some(*frame) != keep_frame);
}

/// RR off: the addresses, the guides' textures and their views let go
/// (lists that still name them hold their own references).
pub(crate) fn release_guides() {
    reset_guides(None);
    water::release();
    convert::release_targets();
}

/// An upscaler dispatch reached the layer with the hooks on.
pub(crate) fn dispatched() {
    if !DISPATCHED.load(Relaxed) {
        DISPATCHED.store(true, Relaxed);
    }
}

fn has_dispatched() -> bool {
    DISPATCHED.load(Relaxed)
}

/// What a frame's RR needs before anything is recorded ([`plan`]).
pub(crate) struct Plan {
    map: &'static Map,
    bound: gbuffer::Bound,
    now: u64,
    limit: u64,
}

impl Plan {
    pub(crate) fn packed(&self) -> bool {
        self.map.packed()
    }
}

/// Whether RR can upscale this frame, from what is known without a
/// command: the layout, an HDR colour (the context's `flags`) and a
/// G-buffer binding of size `render` seen lately. None: SR upscales it
/// (said and counted).
pub(crate) fn plan(render: [u32; 2], flags: u32) -> Option<Plan> {
    if !ready() {
        return None;
    }
    let map = match map() {
        None => return fallback("CAIPI_RR_GBUFFER=none: no G-buffer detection"),
        Some(Err(why)) => return fallback(&format!("CAIPI_RR_GBUFFER invalid: {why}")),
        Some(Ok(map)) => map,
    };
    if flags & FFX_HDR == 0 {
        return fallback("the colour input is not HDR");
    }
    let now = crate::queue::presented() + 1;
    let bound = if let Some(bound) = gbuffer::latest_for(render) {
        bound
    } else if let Some(other) = gbuffer::latest() {
        return fallback(&format!(
            "G-buffer size {}x{} != render {}x{}",
            other.size[0], other.size[1], render[0], render[1]
        ));
    } else {
        return fallback(&format!("G-buffer {} not yet seen", gbuffer::pass_key(&map.pass)));
    };
    let limit = fresh_frames();
    if !fresh(now, bound.frame, limit) {
        return fallback(&format!("G-buffer {} not bound in the last {limit} frames", gbuffer::pass_key(&map.pass)));
    }
    Some(Plan { map, bound, now, limit })
}

/// A frame's guides, held through its evaluation.
pub(crate) struct Guides {
    pub albedo: ID3D12Resource,
    pub specular: ID3D12Resource,
    pub normals: ID3D12Resource,
    pub roughness: Option<ID3D12Resource>,
    pub hit: Option<ID3D12Resource>,
    pub reactive: Option<ID3D12Resource>,
    pub specular_mv: Option<ID3D12Resource>,
    pub view: Option<View>,
    _held: Vec<crate::resource::Held>,
}

/// A title texture at `resource` readable on `list` (as the upscaler's own
/// inputs are, `crate::dlss::input_resource`), held while the frame is
/// recorded; `seen` its format and size where it was bound, which it must
/// still have (the address may be another texture's by now).
fn prepared_texture(
    list: &HostList,
    resource: usize,
    name: &str,
    held: &mut Vec<crate::resource::Held>,
    least: [u32; 2],
    seen: Option<&gbuffer::Slot>,
) -> Result<ID3D12Resource, String> {
    // (The native renderer's list holds what it was lent with.)
    let this = if crate::native::on() {
        resource as crate::object::This
    } else {
        let Some(pinned) = crate::resource::held_texture(resource) else {
            return Err(format!("{name}: texture released"));
        };
        let this = pinned.get();
        held.push(pinned);
        this
    };
    let Some(tex) = crate::dlss::input_resource(list, this) else {
        return Err(format!("{name}: no host copy"));
    };
    // SAFETY: live D3D12 resource.
    let desc = unsafe { tex.GetDesc() };
    if let Some(seen) = seen
        && !seen.same_texture(desc.Format.0 as u32, desc.Width, desc.Height)
    {
        return Err(format!("{name}: the texture at its address is not the one bound in the G-buffer pass"));
    }
    if desc.Width < u64::from(least[0]) || desc.Height < least[1] {
        return Err(format!("{name} is {}x{}, smaller than render {}x{}", desc.Width, desc.Height, least[0], least[1]));
    }
    list.keep(tex);
    Ok(tex.clone())
}

/// This frame's guides on `list` for `plan`: converted by our pass where
/// the layout asks it, the G-buffer's own textures otherwise. `color` is
/// the upscaler's colour input (for the reactive mask), `depth` its depth
/// where the larger is the nearer (for the water, [`water`]). None: SR
/// upscales (said and counted); nothing was recorded then.
pub(crate) fn gather(
    list: &HostList,
    plan: &Plan,
    render: [u32; 2],
    color: Option<&ID3D12Resource>,
    depth: Option<&ID3D12Resource>,
    title_reactive: Option<&ID3D12Resource>,
    title_trans: Option<&ID3D12Resource>,
) -> Option<Guides> {
    let (map, bound) = (plan.map, &plan.bound);
    let (now, limit) = (plan.now, plan.limit);
    let mut held = Vec::new();
    let mut hit_tex = None;
    if hit_on() {
        let noted = *HIT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((res, frame)) = noted
            && fresh(now, frame, limit)
            && let Ok(tex) = prepared_texture(list, res, "specular hit distance", &mut held, [1, 1], None)
            // SAFETY: a live texture.
            && matches!(unsafe { tex.GetDesc() }.Format.0 as u32, 41 | 54)
        {
            hit_tex = Some(tex);
        }
    }
    let mut slot_tex = |slot: usize, name: &str| -> Result<ID3D12Resource, String> {
        let seen = bound.slot(slot).ok_or_else(|| format!("{name}: slot {slot} missing"))?;
        prepared_texture(list, seen.resource, name, &mut held, render, Some(&seen))
    };
    let view = view(now, limit);
    if map.converts() {
        let mut cache: Vec<(usize, ID3D12Resource)> = Vec::new();
        let mut get_slot = |slot: usize, name: &str| -> Result<ID3D12Resource, String> {
            if let Some((_, t)) = cache.iter().find(|(s, _)| *s == slot) {
                return Ok(t.clone());
            }
            let t = slot_tex(slot, name)?;
            cache.push((slot, t.clone()));
            Ok(t)
        };
        let found = (|| {
            Ok::<_, String>([
                get_slot(map.albedo, "albedo")?,
                get_slot(map.normals, "normals")?,
                get_slot(map.roughness_slot(), "roughness")?,
                get_slot(map.specular, "specular")?,
            ])
        })();
        let [albedo_in, normals_in, rough_in, specular_in] = match found {
            Ok(t) => t,
            Err(why) => return fallback(&why),
        };
        let inputs = [
            convert::Input { texture: &albedo_in, view_format: map.pass[map.albedo] },
            convert::Input { texture: &normals_in, view_format: map.pass[map.normals] },
            convert::Input { texture: &rough_in, view_format: map.pass[map.roughness_slot()] },
            convert::Input { texture: &specular_in, view_format: map.pass[map.specular] },
        ];
        if let Some(why) = map.plain_normals_refused(convert::view_format(&inputs[1]).0 as u32) {
            return fallback(&format!("normals: {why}"));
        }
        let specular_mv = map
            .specular_motion
            .and_then(|slot| slot_tex(slot, "specular motion vectors").ok())
            // SAFETY: a live texture.
            .filter(|t| matches!(unsafe { t.GetDesc() }.Format.0, 16 | 34));
        // The reactive mask reads the colour as its own format: a typeless one has none.
        // SAFETY: a live texture.
        let color = color.filter(|c| reactive_on() && !typeless(unsafe { c.GetDesc() }.Format.0 as u32));
        let mode = title_reactive_mode();
        let reactive_in = (mode != TitleReactive::Off)
            .then_some(title_reactive)
            .flatten()
            .and_then(|t| convert::mask_view_format(t).map(|fmt| (t, fmt)));
        let trans_in = (mode == TitleReactive::Both)
            .then_some(title_trans)
            .flatten()
            .and_then(|t| convert::mask_view_format(t).map(|fmt| (t, fmt)));
        if reactive_in.is_some() || trans_in.is_some() {
            static SAID_MASK: AtomicBool = AtomicBool::new(false);
            if !SAID_MASK.swap(true, Relaxed) {
                let describe = |m: Option<(&ID3D12Resource, windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT)>| {
                    m.map(|(t, fmt)| {
                        // SAFETY: live D3D12 resource.
                        let d = unsafe { t.GetDesc() };
                        format!("{}x{} f{} (view f{})", d.Width, d.Height, d.Format.0, fmt.0)
                    })
                };
                tracing::info!(
                    ?mode,
                    reactive = ?describe(reactive_in),
                    transparency = ?describe(trans_in),
                    "Ray Reconstruction: forwarding title FidelityFX reactive mask into RR guides"
                );
            }
        }
        let made = match convert::record(list, render, convert::Kinds::of(map), &inputs, hit_tex.as_ref(), color, reactive_in, trans_in, view) {
            Ok(m) => m,
            Err(why) => return fallback(&why),
        };
        // (Without `CAIPI_RR_WATER`, one atomic load.)
        if keeps_water() {
            water::show(list, render, view, depth, &made);
        }
        // The hit distance and reactive mask are made only where their input is.
        let convert::Outputs { albedo, specular, normals, hit, reactive } = made;
        return Some(Guides { albedo, specular, normals, roughness: None, hit, reactive, specular_mv, view, _held: held });
    }
    let plain = (|| {
        let albedo = slot_tex(map.albedo, "albedo")?;
        let specular = slot_tex(map.specular, "specular")?;
        let normals = slot_tex(map.normals, "normals")?;
        let roughness = match map.roughness {
            Roughness::Packed => None,
            Roughness::Slot(s) | Roughness::Gloss(s) => Some(slot_tex(s, "roughness")?),
        };
        let specular_mv = map.specular_motion.and_then(|s| slot_tex(s, "specular motion vectors").ok());
        Ok::<_, String>((albedo, specular, normals, roughness, specular_mv))
    })();
    let (albedo, specular, normals, roughness, specular_mv) = match plain {
        Ok(t) => t,
        Err(why) => return fallback(&why),
    };
    let hit = hit_tex.filter(|t| {
        // SAFETY: live texture.
        let desc = unsafe { t.GetDesc() };
        desc.Width >= u64::from(render[0]) && desc.Height >= render[1]
    });
    let reactive = (title_reactive_mode() != TitleReactive::Off)
        .then_some(title_reactive)
        .flatten()
        .filter(|t| {
            // SAFETY: live texture.
            let desc = unsafe { t.GetDesc() };
            desc.Format == windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UNORM
                && desc.Width >= u64::from(render[0])
                && desc.Height >= render[1]
        })
        .cloned();
    Some(Guides { albedo, specular, normals, roughness, hit, reactive, specular_mv, view, _held: held })
}

/// The report's fragment (diagnostics builds): since the last, frames by
/// RR and SR fallbacks; empty with RR off.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let (used, fell) = (USED_LATELY.swap(0, Relaxed), FELL_BACK_LATELY.swap(0, Relaxed));
    if !asked() {
        return String::new();
    }
    format!(
        "; Ray Reconstruction {:.2} evaluated, {:.2} SR fallbacks per frame, {} switches since the start{}",
        used as f64 / frames,
        fell as f64 / frames,
        SWITCHES.load(Relaxed),
        if GIVEN_UP.load(Relaxed) { ", given up" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fade_window_defaults_to_30_frames_within_1_to_600() {
        for value in [None, Some(""), Some("invalid"), Some("-1")] {
            assert_eq!(fresh_frames_of(value), 30, "{value:?}");
        }
        assert_eq!(fresh_frames_of(Some(" 2 ")), 2);
        assert_eq!(fresh_frames_of(Some("0")), 1);
        assert_eq!(fresh_frames_of(Some("600")), 600);
        assert_eq!(fresh_frames_of(Some("100000")), 600);
    }

    #[test]
    fn a_binding_is_fresh_for_its_window_and_never_from_ahead() {
        assert!(fresh(100, 100, 30));
        assert!(fresh(100, 70, 30));
        assert!(!fresh(100, 69, 30));
        assert!(!fresh(100, 101, 30), "a frame not yet presented");
        // The window reaches back to frame 0 at the start, never below it.
        assert!(fresh(3, 0, 30));
        assert!(fresh(1, 1, 1) && fresh(1, 0, 1) && !fresh(2, 0, 1));
    }

    #[test]
    fn built_in_map_matches_default_gbuffer() {
        let map = Map::parse(BUILT_IN).unwrap();
        assert_eq!(map.pass, vec![29, 28, 28, 28, 34, 28]);
        assert_eq!((map.albedo, map.specular, map.normals), (0, 2, 1));
        assert_eq!((map.normals_kind, map.specular_kind, map.roughness), (Normals::Oct24, Specular::F0Squared, Roughness::Gloss(1)));
        assert!(map.converts());
        assert!(map.packed(), "converted guides carry the roughness in the normals' alpha");
        assert_eq!(map.roughness_slot(), 1);
    }

    #[test]
    fn invalid_mapped_slots_are_rejected_including_optional_inputs() {
        for (suffix, expected) in [
            ("roughness:1", "roughness:1: null slot"),
            ("roughness:3gloss", "roughness:3: slot past pass length 3"),
            ("roughness:0a,specmv:1", "specmv:1: null slot"),
            ("roughness:0a,specmv:3", "specmv:3: slot past pass length 3"),
        ] {
            let spec = format!("pass:10/_/28,albedo:2,specular:2,normals:0,{suffix}");
            assert_eq!(Map::parse(&spec).unwrap_err(), expected);
        }
        assert!(Map::parse("pass:1/2/3/4/5/6/7/8/9,albedo:0,specular:1,normals:2,roughness:3").is_err(), "nine targets");
    }

    #[test]
    fn only_a_change_of_upscaler_counts_as_a_switch() {
        let (last, switches) = (AtomicU8::new(0), AtomicU64::new(0));
        let taken = Taken { last: &last, switches: &switches };
        assert_eq!(taken.took(true), None, "the first frame switches from nothing");
        assert_eq!(taken.took(true), None);
        assert_eq!(taken.took(false), Some(1), "RR to SR");
        assert_eq!(taken.took(false), None);
        assert_eq!(taken.took(true), Some(2), "SR to RR");
    }

    #[test]
    fn rr_is_given_up_once_after_thirty_refusals_in_a_row() {
        let (in_a_row, given_up) = (AtomicU64::new(0), AtomicBool::new(false));
        let refusals = Refusals { in_a_row: &in_a_row, given_up: &given_up };
        for _ in 0..GIVE_UP_AFTER - 1 {
            assert!(!refusals.refused());
        }
        // A success between them starts the count again.
        refusals.succeeded();
        for _ in 0..GIVE_UP_AFTER - 1 {
            assert!(!refusals.refused());
        }
        assert!(!given_up.load(Relaxed));
        assert!(refusals.refused(), "the thirtieth in a row gives up");
        assert!(given_up.load(Relaxed));
        assert!(!refusals.refused(), "given up once");
    }

    #[test]
    fn the_preset_is_d_e_or_f_and_e_by_default() {
        assert_eq!(preset_of(""), 5);
        assert_eq!(preset_of(" F "), 6);
        assert_eq!(preset_of("d"), 4);
        assert_eq!(preset_of("E"), 5);
        assert_eq!(preset_of("default"), 0);
        assert_eq!(preset_of("k"), 5, "an SR preset is not RR's");
        assert_eq!(preset_name(5), "E");
        assert_eq!(preset_name(6), "F");
    }

    #[test]
    fn with_nothing_asked_and_no_ngx_the_hooks_stay_off() {
        // No NGX in the tests: RR is never available, whatever is asked.
        ask(Some(true));
        assert!(!watching() && !ready());
        ask(None);
        assert!(!watching());
    }

    #[test]
    fn view_world_to_view_maps_camera_position_to_origin() {
        // 90-deg yaw rotation around Z: view_to_world rows, world_to_view = transpose.
        let r = [[0.0f32, -1.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        let inv = [[0.0f32, 1.0, 0.0, 0.0], [-1.0, 0.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        let pos = [12.5f32, -34.25, 7.75];
        let mut words = vec![0u32; 51];
        for row in 0..4 {
            for col in 0..4 {
                words[row * 4 + col] = r[row][col].to_bits();
                words[32 + row * 4 + col] = inv[row][col].to_bits();
            }
        }
        words[16] = 1.0f32.to_bits();
        words[21] = 1.0f32.to_bits();
        words[48] = pos[0].to_bits();
        words[49] = pos[1].to_bits();
        words[50] = pos[2].to_bits();

        let view = View::of_constants(&words).expect("valid camera constants");
        let p = [pos[0], pos[1], pos[2], 1.0f32];
        let mut transformed = [0.0f32; 4];
        for (j, out) in transformed.iter_mut().enumerate() {
            *out = (0..4).map(|i| p[i] * view.world_to_view[i][j]).sum();
        }
        for (actual, expected) in transformed.iter().zip([0.0f32, 0.0, 0.0, 1.0]) {
            assert!((actual - expected).abs() < 1e-5, "got {transformed:?}");
        }
        assert!(View::of_constants(&words[..50]).is_none());
    }
}
