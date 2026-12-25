//! Frame generation with the title's own upscaler (`CAIPI_FG_TAA=1`, off by
//! default): XeSS-FG (`crate::xefg`) fed from the title's TAA2 resolve, so
//! the title's own temporal anti-aliasing (upscaler `off` in the settings)
//! and frame generation run together.
//!
//! Frame generation takes each frame's depth and motion vectors, how to read
//! them, and the camera, from the layer's answer to the title's upscaler
//! dispatch (`crate::dlssfg::dispatched`). With the title's own upscaler
//! there is no such dispatch: the title resolves its frame in a compute pass
//! of its own (`TAA2U: CS_TAA2_Resolve`, [`RESOLVE`]), which reads the same
//! depth and motion vectors. Here:
//!
//! - On the title's thread, as a list binds the resolve's pipeline
//!   ([`title_bound`]), the title's camera is read: the camera source reads
//!   the calling thread's viewport record, as at the upscaler dispatch, and
//!   the translation of a list written down runs on threads of ours.
//! - Where the resolve's dispatch is translated ([`before_dispatch`]), the
//!   textures it reads through its tables are looked at: the depth and the
//!   motion vectors are the two of the formats the upscaler dispatch was last
//!   given ([`learn`]; until one was, a depth format and `R16G16_FLOAT`) at
//!   one size, the render size. They go to frame generation as an upscaler
//!   dispatch's would, with the camera's planes and field of view.
//! - How the motion vectors are read (their scale) and whether the depth is
//!   inverted are the upscaler dispatch's, learned whenever DLSS or FSR
//!   answers it and kept in `fg-taa.txt` in `CAIPI_DATA_DIR` for later runs.
//!   A scale near the render size (vectors in parts of the frame) follows
//!   the render size; any other (vectors in pixels) is taken as it is.
//!   Until one is learned: `[1, 1]` and inverted, as this title's dispatch
//!   says (vectors in render pixels; FidelityFX flags `0x29`).
//!   `CAIPI_FG_TAA_MV_SCALE=<x>,<y>` (as handed to the generator) wins.
//! - The jitter is not known (the title's own sequence): 0. The motion
//!   vectors are not jittered (the title's flags), so only the depth is off
//!   by under half a render pixel.
//!
//! `CAIPI_FG_TAA_PICK=<depth>,<vectors>`: the two by their place among the
//! textures the resolve reads (as the log line lists them), in place of the
//! rule. The first resolve of a run logs what it reads.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex};

use crate::dlssfg::Camera;
use crate::host::HostList;
use crate::object::This;

/// The title's TAA2 resolve programs: the upscaling one (`TAA2U`), and the
/// one at the output size.
pub(crate) const RESOLVE: [&str; 2] = ["22f4971293b8fdcc", "df11dcd012cd7382"];

/// `CAIPI_FG_TAA` on (read once).
pub(crate) fn on() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let on = caipi_core::switch::on("CAIPI_FG_TAA");
        if on {
            tracing::info!(
                "frame generation with the title's own upscaler: XeSS-FG takes its inputs from the title's TAA2 resolve \
                 when the upscaler is the title's (CAIPI_FG_TAA)"
            );
        }
        on
    });
    *ON
}

/// Frame generation wants inputs and the title's own upscaler runs.
#[inline]
pub(crate) fn armed() -> bool {
    on() && !crate::dlss::on() && crate::xefg::wants_inputs()
}

// ---------------------------------------------------------------------------
// The camera, read on the title's thread.

/// Cameras by the list (as its submission names it) that bound the resolve.
static CAMERAS: Mutex<Vec<(usize, Camera)>> = Mutex::new(Vec::new());
/// The last camera read, for a resolve whose list has none.
static LAST_CAMERA: Mutex<Option<Camera>> = Mutex::new(None);

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's thread binds `pipeline` on `list` (the title's list): if it
/// is the resolve's, the camera is read for the list.
#[inline]
pub(crate) fn title_bound(list: This, pipeline: This) {
    if !armed() || !crate::pipeline::is_taa_resolve(pipeline) {
        return;
    }
    let Some(camera) = crate::dlssfg::read_camera() else {
        NO_CAMERA.fetch_add(1, Relaxed);
        return;
    };
    let key = crate::list::submitted_as(list) as usize;
    let mut cameras = held(&CAMERAS);
    cameras.retain(|(k, _)| *k != key);
    if cameras.len() >= 8 {
        cameras.remove(0);
    }
    cameras.push((key, camera));
    *held(&LAST_CAMERA) = Some(camera);
}

fn camera_for(key: usize) -> Option<Camera> {
    let mut cameras = held(&CAMERAS);
    if let Some(i) = cameras.iter().position(|(k, _)| *k == key) {
        return Some(cameras.remove(i).1);
    }
    drop(cameras);
    // Not written down: the dispatch is on the title's thread.
    crate::dlssfg::read_camera().or_else(|| {
        STALE_CAMERA.fetch_add(1, Relaxed);
        *held(&LAST_CAMERA)
    })
}

// ---------------------------------------------------------------------------
// What the upscaler dispatch says, learned.

#[derive(Clone, Copy, PartialEq, Debug)]
struct Learned {
    /// The motion vectors' scale as the dispatch gave it, at `render`.
    scale: [f32; 2],
    render: [f32; 2],
    depth_format: i32,
    vectors_format: i32,
    depth_inverted: bool,
}

const FILE: &str = "fg-taa.txt";

fn file() -> Option<std::path::PathBuf> {
    std::env::var_os("CAIPI_DATA_DIR").map(|d| std::path::PathBuf::from(d).join(FILE))
}

static LEARNED: LazyLock<Mutex<Option<Learned>>> = LazyLock::new(|| Mutex::new(load()));

fn load() -> Option<Learned> {
    let text = std::fs::read_to_string(file()?).ok()?;
    let mut w = text.split_whitespace();
    let mut f = || w.next()?.parse::<f32>().ok();
    let learned = Learned {
        scale: [f()?, f()?],
        render: [f()?, f()?],
        depth_format: f()? as i32,
        vectors_format: f()? as i32,
        depth_inverted: f()? != 0.0,
    };
    tracing::info!(?learned, "frame generation with the title's own upscaler: what the upscaler dispatch said, from {FILE}");
    Some(learned)
}

fn save(l: &Learned) {
    let Some(path) = file() else { return };
    let text = format!(
        "{} {} {} {} {} {} {}\n",
        l.scale[0],
        l.scale[1],
        l.render[0],
        l.render[1],
        l.depth_format,
        l.vectors_format,
        u8::from(l.depth_inverted)
    );
    let _ = std::fs::write(path, text);
}

fn format_of(this: This) -> Option<(i32, [u32; 2])> {
    let r = crate::resource::host_resource(this)?;
    // SAFETY: a live resource.
    let d = unsafe { r.GetDesc() };
    Some((d.Format.0, [d.Width as u32, d.Height]))
}

/// The layer's answer to the title's upscaler dispatch (DLSS or FSR) says
/// how its inputs are read: kept for the resolve's.
pub(crate) fn learn(d: &crate::dlssfg::Dispatched) {
    // (The resolve this is learned for is found by the title's calls, which the native renderer does not make.)
    if !on() || d.render.contains(&0) || crate::native::on() {
        return;
    }
    let (Some((depth_format, _)), Some((vectors_format, _))) = (format_of(d.depth), format_of(d.vectors)) else {
        return;
    };
    let learned = Learned {
        scale: d.vectors_scale,
        render: [d.render[0] as f32, d.render[1] as f32],
        depth_format,
        vectors_format,
        depth_inverted: d.depth_inverted,
    };
    let mut slot = held(&LEARNED);
    if slot.as_ref() != Some(&learned) {
        tracing::info!(
            ?learned,
            vectors_scale = ?d.vectors_scale,
            render = ?d.render,
            jitter = ?d.jitter,
            vectors_jittered = d.vectors_jittered,
            vectors_at_output = d.vectors_at_output,
            "frame generation with the title's own upscaler: what the upscaler dispatch says, kept in {FILE}"
        );
        save(&learned);
        *slot = Some(learned);
    }
}

/// The learned scale at `render`: one near the size it was learned at (the
/// vectors in parts of the frame) follows the size; any other (in pixels)
/// is the same at every size.
fn scale_at(l: &Learned, render: [u32; 2]) -> [f32; 2] {
    let follows = |i: usize| l.render[i] > 0.0 && (l.scale[i].abs() / l.render[i] - 1.0).abs() < 0.1;
    if follows(0) && follows(1) {
        [l.scale[0] / l.render[0] * render[0] as f32, l.scale[1] / l.render[1] * render[1] as f32]
    } else {
        l.scale
    }
}

fn scale_override() -> Option<[f32; 2]> {
    static S: LazyLock<Option<[f32; 2]>> = LazyLock::new(|| {
        let v = std::env::var("CAIPI_FG_TAA_MV_SCALE").ok()?;
        let mut it = v.split(',').map(|s| s.trim().parse::<f32>().ok());
        Some([it.next()??, it.next()??])
    });
    *S
}

fn pick_override() -> Option<[usize; 2]> {
    static P: LazyLock<Option<[usize; 2]>> = LazyLock::new(|| {
        let v = std::env::var("CAIPI_FG_TAA_PICK").ok()?;
        let mut it = v.split(',').map(|s| s.trim().parse::<usize>().ok());
        Some([it.next()??, it.next()??])
    });
    *P
}

// ---------------------------------------------------------------------------
// At the resolve's dispatch.

const R16G16_FLOAT: i32 = 34;

fn is_depth_format(f: i32) -> bool {
    // R32G8X24_TYPELESS .. R32_FLOAT_X8X24_TYPELESS, R32_TYPELESS .. R32_FLOAT,
    // R24G8_TYPELESS .. R24_UNORM_X8_TYPELESS, R16_TYPELESS, D16_UNORM.
    matches!(f, 19..=21 | 39..=41 | 44..=46 | 53 | 55)
}

static FED: AtomicU64 = AtomicU64::new(0);
static NOT_FOUND: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STALE_CAMERA: AtomicU64 = AtomicU64::new(0);
static SAID: AtomicBool = AtomicBool::new(false);
static SHOWN: AtomicU64 = AtomicU64::new(0);

/// The resolve's dispatch is translated on `list` (`key`: the list as its
/// submission names it), reading `textures` through its tables (the title's,
/// in order; `placed`: views of memory, not seen).
pub(crate) fn before_dispatch(key: This, list: &HostList, textures: &[This], placed: usize) {
    let described: Vec<(This, i32, [u32; 2])> =
        textures.iter().filter_map(|&t| format_of(t).map(|(f, s)| (t, f, s))).collect();
    if !SAID.swap(true, Relaxed) {
        let listed: Vec<String> = described
            .iter()
            .enumerate()
            .map(|(i, (_, f, s))| format!("{i}: format {f} {}x{}", s[0], s[1]))
            .collect();
        tracing::info!(
            reads = %listed.join("; "),
            placed_views = placed,
            learned = ?*held(&LEARNED),
            "frame generation with the title's own upscaler: the TAA2 resolve reads (said once)"
        );
    }
    let learned = *held(&LEARNED);
    let found = match pick_override() {
        Some([d, v]) => described.get(d).zip(described.get(v)).map(|(d, v)| (*d, *v)),
        None => {
            let depth_ok = |f: i32| learned.map_or(is_depth_format(f), |l| l.depth_format == f);
            let vectors_ok = |f: i32| learned.map_or(f == R16G16_FLOAT, |l| l.vectors_format == f);
            described.iter().filter(|(_, f, _)| depth_ok(*f)).find_map(|d| {
                described.iter().find(|v| vectors_ok(v.1) && v.2 == d.2 && v.0 != d.0).map(|v| (*d, *v))
            })
        }
    };
    let Some(((depth, _, render), (vectors, _, _))) = found else {
        NOT_FOUND.fetch_add(1, Relaxed);
        return;
    };
    if SHOWN.fetch_add(1, Relaxed) < 6 {
        let at = |t: This| described.iter().position(|d| d.0 == t);
        let objects: Vec<String> = described.iter().map(|d| format!("{:#x}", d.0 as usize)).collect();
        tracing::info!(
            depth = ?at(depth),
            vectors = ?at(vectors),
            objects = %objects.join(" "),
            "frame generation with the title's own upscaler: a resolve's picks (the first six)"
        );
    }
    let Some(camera) = camera_for(key as usize) else {
        NO_CAMERA.fetch_add(1, Relaxed);
        return;
    };
    let vectors_scale = scale_override().unwrap_or_else(|| learned.map_or([1.0, 1.0], |l| scale_at(&l, render)));
    let d = crate::dlssfg::Dispatched {
        depth,
        vectors,
        render,
        upscale: render,
        vectors_scale,
        jitter: [0.0, 0.0],
        reset: false,
        // The camera's own (the dispatch's would be the same).
        planes: [camera.near, camera.far],
        fov: camera.fov_degrees.to_radians(),
        depth_inverted: learned.is_none_or(|l| l.depth_inverted),
        vectors_jittered: false,
        vectors_at_output: false,
    };
    FED.fetch_add(1, Relaxed);
    crate::dlssfg::dispatched_with(list, key, &d, Some(camera));
}

/// The line behind the fps line: per frame over `frames`.
pub(crate) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let take = |n: &AtomicU64| n.swap(0, Relaxed) as f64 / frames;
    let (fed, not_found, no_camera, stale) = (take(&FED), take(&NOT_FOUND), take(&NO_CAMERA), take(&STALE_CAMERA));
    if fed + not_found + no_camera + stale == 0.0 {
        return;
    }
    tracing::info!(
        "frame generation with the title's own upscaler (per frame): {fed:.2} resolves fed, {not_found:.2} without the \
         two inputs found, {no_camera:.2} without a camera, {stale:.2} with the last camera read"
    );
}
