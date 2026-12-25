//! On-demand F3 Frame & Shader Inspector (`F3` key, zero overhead when idle)
//! plus live hot-reload shader skip (`shader-debug.txt` beside `caipi.exe`).
//!
//! Pressing `F3` in-game captures the next complete frame into
//! `<caipi_root>\logs\captures\cap-<frame>-<epoch>\`:
//!   - `pre-dlss.png`: full-resolution raw 3D colour right before DLSS (HDR float tonemapped to sRGB)
//!   - `post-dlss.png`: full-resolution final presented frame (after DLSS + post-FX + HUD)
//!   - `summary.tsv`: every unique pipeline executed in that frame, with human-readable shader names
//!     from `shader-names.tsv`, call counts, vertex/group counts, `replaced`, `vrs`, `quad_mask`, and targets
//!   - `draws.tsv`: full chronological trace of every draw / mesh / dispatch / indirect call
//!   - `info.txt`: frame number, render/upscale dimensions, texture formats, and active debug skips
//!
//! Editing `shader-debug.txt` beside `caipi.exe` (one 16-hex shader hash per line, optional `skip ` prefix)
//! hides matching draws/dispatches live within ~1 second without restarting the game.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex, OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::pipeline::host::HostPipeline;

/// Target presented frame number for an armed F3 capture (`u64::MAX` = idle).
static TARGET_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
/// True while draws/dispatches should be recorded for the armed F3 capture.
static CAPTURING_DRAWS: AtomicBool = AtomicBool::new(false);
/// True while DLSS should read back the raw pre-DLSS colour texture once.
static WANTS_PRE_DLSS: AtomicBool = AtomicBool::new(false);
/// True when `shader-debug.txt` has at least one active skip hash.
static HAS_SKIPS: AtomicBool = AtomicBool::new(false);

/// Rising-edge tracker for `F3` (`VK_F3 = 0x72`).
static F3_HELD: AtomicBool = AtomicBool::new(false);

/// Active skip hashes loaded from `shader-debug.txt`.
static SKIP_HASHES: LazyLock<RwLock<HashSet<String>>> = LazyLock::new(|| RwLock::new(HashSet::new()));
/// Last `present` frame on which `shader-debug.txt` was polled.
static LAST_DEBUG_POLL: AtomicU64 = AtomicU64::new(0);

/// Maximum number of raw draw/dispatch entries recorded per F3 capture.
const MAX_DRAW_ENTRIES: usize = 65_536;

#[derive(Clone)]
struct DrawEntry {
    seq: u32,
    kind: &'static str,
    stages: Vec<(&'static str, String, bool)>,
    a: u32,
    b: u32,
    c: u32,
    vrs_flags: u8,
    shading_rate: u32,
    quad_mask: bool,
    topology: u32,
    targets: String,
    viewport: String,
    state: String,
}

static DRAWS: LazyLock<Mutex<Vec<DrawEntry>>> = LazyLock::new(|| Mutex::new(Vec::new()));

struct PreDlssBuffer {
    buffer: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    render: [u32; 2],
    upscale: [u32; 2],
}
// SAFETY: D3D12 readback resources are free-threaded COM objects.
unsafe impl Send for PreDlssBuffer {}

static PRE_DLSS: LazyLock<Mutex<Option<PreDlssBuffer>>> = LazyLock::new(|| Mutex::new(None));

/// Loaded `hash -> name` map from `CAIPI_SHADER_NAMES` or `<exe_dir>\shader-names.tsv`.
fn shader_names() -> &'static HashMap<String, String> {
    static NAMES: OnceLock<HashMap<String, String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut map = HashMap::new();
        let candidates = [
            std::env::var_os("CAIPI_SHADER_NAMES").map(PathBuf::from),
            std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("shader-names.tsv"))),
        ];
        for path in candidates.into_iter().flatten() {
            if let Ok(text) = std::fs::read_to_string(&path) {
                for line in text.lines() {
                    let line = line.trim();
                    if line.is_empty() || line.starts_with('#') {
                        continue;
                    }
                    if let Some((hash, name)) = line.split_once('\t') {
                        let h = hash.trim().to_ascii_lowercase();
                        let n = name.trim();
                        if !h.is_empty() && !n.is_empty() {
                            map.insert(h, n.to_owned());
                        }
                    }
                }
                if !map.is_empty() {
                    tracing::info!(
                        count = map.len(),
                        path = %path.display(),
                        "inspector: loaded shader names table"
                    );
                    break;
                }
            }
        }
        map
    })
}

/// Captures folder: `<caipi_root>\logs\captures` (next to `play.log`), falling back to `<exe_dir>\captures`.
fn captures_root() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(bin) = exe.parent()
    {
        if let Some(caipi_root) = bin.parent()
            && caipi_root.join("logs").is_dir()
        {
            return caipi_root.join("logs").join("captures");
        }
        return bin.join("captures");
    }
    PathBuf::from("captures")
}

/// Called from `gameinput` on every keyboard poll with whether `F3` is held.
pub fn key(held: bool) {
    if F3_HELD.swap(held, Relaxed) != held && held {
        trigger();
    }
}

/// Arms a single-frame F3 capture on the next complete frame (`presented() + 2`).
pub fn trigger() {
    if TARGET_FRAME.load(Relaxed) != u64::MAX {
        return;
    }
    let target = crate::queue::presented().saturating_add(2);
    if let Ok(mut d) = DRAWS.lock() {
        d.clear();
    }
    if let Ok(mut p) = PRE_DLSS.lock() {
        *p = None;
    }
    TARGET_FRAME.store(target, Relaxed);
    // Arm pre-DLSS immediately because the title records DLSS 1 frame ahead of present.
    WANTS_PRE_DLSS.store(true, Relaxed);
    tracing::info!(target_frame = target, "inspector (F3): capture armed for next frame");
}

/// Called once per presented frame from `Host::present`.
/// - Polls `F3` via `GetAsyncKeyState` as fallback when the title is not polling keyboard.
/// - Polls `shader-debug.txt` once every 60 frames (~1–2 s) for live shader skip rules.
/// - Arms draw & pre-DLSS capture one frame ahead of `TARGET_FRAME` so deferred lists are included.
pub(crate) fn on_present(frame: u64) {
    // Fallback F3 poll for menus/pauses where the title isn't calling GameInput.
    const VK_F3: i32 = 0x72;
    // SAFETY: plain Win32 key state query.
    let down = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(VK_F3) < 0 };
    if down && !F3_HELD.swap(true, Relaxed) {
        trigger();
    } else if !down {
        F3_HELD.store(false, Relaxed);
    }

    // Poll shader-debug.txt once every 60 frames (or on frame 1).
    let last = LAST_DEBUG_POLL.load(Relaxed);
    if frame == 1 || frame.saturating_sub(last) >= 60 {
        LAST_DEBUG_POLL.store(frame, Relaxed);
        poll_debug_file();
    }

    let target = TARGET_FRAME.load(Relaxed);
    if target != u64::MAX {
        if frame + 1 == target {
            CAPTURING_DRAWS.store(true, Relaxed);
            WANTS_PRE_DLSS.store(true, Relaxed);
        } else if frame > target.saturating_add(4) {
            // Safety disarm if a frame number was skipped.
            TARGET_FRAME.store(u64::MAX, Relaxed);
            CAPTURING_DRAWS.store(false, Relaxed);
            WANTS_PRE_DLSS.store(false, Relaxed);
        }
    }
}

/// True when `Host::present` should synchronously read back `frame` for the F3 inspector.
#[inline]
pub(crate) fn wants_present(frame: u64) -> bool {
    let target = TARGET_FRAME.load(Relaxed);
    target != u64::MAX && frame >= target
}

/// True when `dlss.rs` should capture the raw pre-DLSS colour texture on this dispatch.
#[inline]
pub(crate) fn wants_pre_dlss() -> bool {
    WANTS_PRE_DLSS.load(Relaxed)
}

/// True when `draw.rs` should record draws/dispatches for the active F3 capture.
#[inline]
pub(crate) fn capturing_draws() -> bool {
    CAPTURING_DRAWS.load(Relaxed)
}

/// True when `shader-debug.txt` contains at least one live skip hash.
#[inline]
pub(crate) fn has_skips() -> bool {
    HAS_SKIPS.load(Relaxed)
}

/// Whether any shader stage in `p` is listed in `shader-debug.txt`.
pub(crate) fn should_skip(p: &HostPipeline) -> bool {
    let Ok(skips) = SKIP_HASHES.read() else { return false };
    if skips.is_empty() {
        return false;
    }
    p.stages.iter().any(|s| skips.contains(s.shader.hash.as_str()))
}

fn parse_debug_hashes(text: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let token = line
            .strip_prefix("skip ")
            .or_else(|| line.strip_prefix("SKIP "))
            .unwrap_or(line)
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if token.len() == 16 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
            out.insert(token);
        }
    }
    out
}

fn poll_debug_file() {
    let Some(path) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("shader-debug.txt"))) else {
        return;
    };
    let parsed = match std::fs::read_to_string(&path) {
        Ok(text) => parse_debug_hashes(&text),
        Err(_) => HashSet::new(),
    };
    let has = !parsed.is_empty();
    let changed = {
        let mut guard = SKIP_HASHES.write().unwrap_or_else(|e| e.into_inner());
        if *guard != parsed {
            *guard = parsed;
            true
        } else {
            false
        }
    };
    HAS_SKIPS.store(has, Relaxed);
    if changed {
        let guard = SKIP_HASHES.read().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<&str> = guard.iter().map(String::as_str).collect();
        list.sort_unstable();
        tracing::info!(
            count = list.len(),
            hashes = %list.join(","),
            "inspector: shader-debug.txt updated live"
        );
    }
}

/// Records a pre-DLSS readback copy of `color` onto `list` using D3D12
/// Enhanced Barriers (`barriers::FULL`) so we never mix legacy `ResourceBarrier`
/// with the layer's enhanced-barrier layout tracking (`LAYOUT_GENERIC_READ` /
/// `LAYOUT_COMMON` both allow `COPY_SOURCE` without any layout transition).
pub(crate) fn capture_pre_dlss(
    list: &crate::host::HostList,
    color: &ID3D12Resource,
    render: [u32; 2],
    upscale: [u32; 2],
) {
    if !WANTS_PRE_DLSS.swap(false, Relaxed) {
        return;
    }
    let Some(host) = crate::host::host() else {
        return;
    };
    crate::barriers::record(&list.list7, &[crate::barriers::FULL], &[]);
    let rb = crate::capture::read_back(&host.device, &list.list, color);
    crate::barriers::record(&list.list7, &[crate::barriers::FULL], &[]);
    if let Some((buffer, footprint)) = rb {
        // Keep the readback buffer alive until this command list finishes on the GPU.
        list.hold(Box::new(buffer.clone()));
        let mut slot = PRE_DLSS.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(PreDlssBuffer {
            buffer,
            footprint,
            render,
            upscale,
        });
    }
}

/// Records a single draw/mesh/dispatch/indirect call while `CAPTURING_DRAWS` is active.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_call(
    kind: &'static str,
    p: &HostPipeline,
    a: u32,
    b: u32,
    c: u32,
    shading_rate: u32,
    quad_mask: bool,
    topology: u32,
    targets: String,
    viewport: String,
) {
    let Ok(mut guard) = DRAWS.lock() else { return };
    if guard.len() >= MAX_DRAW_ENTRIES {
        return;
    }
    let seq = guard.len() as u32;
    let stages = p
        .stages
        .iter()
        .map(|s| (s.shader.stage, s.shader.hash.clone(), s.translated().replaced))
        .collect();
    guard.push(DrawEntry {
        seq,
        kind,
        stages,
        a,
        b,
        c,
        vrs_flags: p.vrs_flags,
        shading_rate,
        quad_mask,
        topology,
        targets,
        viewport,
        state: p.state.clone(),
    });
}

struct MappedTexture {
    width: u32,
    height: u32,
    crop: [u32; 2],
    pitch: usize,
    format: DXGI_FORMAT,
    bytes: Vec<u8>,
}

fn map_readback(
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    crop: Option<[u32; 2]>,
) -> Option<MappedTexture> {
    let f = footprint.Footprint;
    let mut data = std::ptr::null_mut();
    // SAFETY: GPU execution for this readback has completed.
    unsafe {
        buffer.Map(0, None, Some(&mut data)).ok()?;
        let len = f.RowPitch as usize * f.Height as usize;
        let slice = std::slice::from_raw_parts(data.cast::<u8>(), len);
        let bytes = slice.to_vec();
        buffer.Unmap(0, None);
        let cw = crop.map_or(f.Width, |c| c[0].min(f.Width)).max(1);
        let ch = crop.map_or(f.Height, |c| c[1].min(f.Height)).max(1);
        Some(MappedTexture {
            width: f.Width,
            height: f.Height,
            crop: [cw, ch],
            pitch: f.RowPitch as usize,
            format: f.Format,
            bytes,
        })
    }
}

/// Finalizes an F3 capture once the synchronous present readback has finished on the GPU.
pub(crate) fn finish_present(
    frame: u64,
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) {
    TARGET_FRAME.store(u64::MAX, Relaxed);
    CAPTURING_DRAWS.store(false, Relaxed);
    WANTS_PRE_DLSS.store(false, Relaxed);

    let post = map_readback(buffer, footprint, None);
    let pre_slot = PRE_DLSS.lock().ok().and_then(|mut s| s.take());
    let (pre, dlss_dims) = match pre_slot {
        Some(p) => {
            let dims = Some((p.render, p.upscale));
            let mapped = map_readback(&p.buffer, &p.footprint, Some(p.render));
            (mapped, dims)
        }
        None => (None, None),
    };
    let draws: Vec<DrawEntry> = DRAWS
        .lock()
        .map(|mut d| std::mem::take(&mut *d))
        .unwrap_or_default();
    let active_skips: Vec<String> = SKIP_HASHES
        .read()
        .map(|s| {
            let mut v: Vec<String> = s.iter().cloned().collect();
            v.sort_unstable();
            v
        })
        .unwrap_or_default();

    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let dir = captures_root().join(format!("cap-f{frame}-{epoch}"));

    let write = move || {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!(error = %e, path = %dir.display(), "inspector (F3): failed to create capture folder");
            return;
        }
        let names = shader_names();

        // Write draws.tsv and summary.tsv FIRST (fast, <5ms) before compressing 4K PNGs.
        let mut draws_tsv = String::with_capacity(draws.len() * 128 + 256);
        draws_tsv.push_str("seq\tkind\ta\tb\tc\tshaders\tnames\treplaced\tvrs_flags\tshading_rate\tquad_mask\ttopology\ttargets\tviewport\tstate\n");

        #[derive(Hash, PartialEq, Eq)]
        struct GroupKey {
            kind: &'static str,
            shaders: String,
            replaced: bool,
            vrs_flags: u8,
            targets: String,
        }
        struct GroupAcc {
            calls: u64,
            sum_a: u64,
            sum_b: u64,
            names: String,
            quad_any: bool,
            state: String,
        }
        let mut groups: HashMap<GroupKey, GroupAcc> = HashMap::new();
        let mut n_draws = 0u64;
        let mut n_dispatches = 0u64;

        for e in &draws {
            if e.kind == "dispatch" || e.kind == "indirect_dispatch" {
                n_dispatches += 1;
            } else {
                n_draws += 1;
            }
            let mut sh_str = String::new();
            let mut nm_str = String::new();
            let mut any_replaced = false;
            for (i, (stage, hash, rep)) in e.stages.iter().enumerate() {
                if i > 0 {
                    sh_str.push_str(" + ");
                    nm_str.push_str(" + ");
                }
                let short = match *stage {
                    "vertex" => "VS",
                    "pixel" => "PS",
                    "mesh" => "MS",
                    "compute" => "CS",
                    "geometry" => "GS",
                    other => other,
                };
                let _ = write!(sh_str, "{short}:{hash}");
                if let Some(n) = names.get(hash.as_str()) {
                    nm_str.push_str(n);
                } else {
                    let _ = write!(nm_str, "{short}:{hash}");
                }
                if *rep {
                    any_replaced = true;
                }
            }
            let _ = writeln!(
                draws_tsv,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:#x}\t{:#x}\t{}\t{}\t{}\t{}\t{}",
                e.seq,
                e.kind,
                e.a,
                e.b,
                e.c,
                sh_str,
                nm_str,
                if any_replaced { "yes" } else { "no" },
                e.vrs_flags,
                e.shading_rate,
                if e.quad_mask { "yes" } else { "no" },
                e.topology,
                e.targets,
                e.viewport,
                e.state,
            );
            let key = GroupKey {
                kind: e.kind,
                shaders: sh_str,
                replaced: any_replaced,
                vrs_flags: e.vrs_flags,
                targets: e.targets.clone(),
            };
            let acc = groups.entry(key).or_insert_with(|| GroupAcc {
                calls: 0,
                sum_a: 0,
                sum_b: 0,
                names: nm_str,
                quad_any: false,
                state: e.state.clone(),
            });
            acc.calls += 1;
            acc.sum_a += u64::from(e.a);
            acc.sum_b += u64::from(e.b);
            acc.quad_any |= e.quad_mask;
        }
        let _ = std::fs::write(dir.join("draws.tsv"), draws_tsv);

        let mut rows: Vec<(GroupKey, GroupAcc)> = groups.into_iter().collect();
        rows.sort_by(|a, b| b.1.calls.cmp(&a.1.calls).then_with(|| b.1.sum_a.cmp(&a.1.sum_a)));
        let mut summary_tsv = String::with_capacity(rows.len() * 140 + 256);
        summary_tsv.push_str("calls\tsum_a\tsum_b\tkind\tshaders\tnames\treplaced\tvrs_flags\tquad_mask\ttargets\tstate\n");
        for (k, v) in &rows {
            let _ = writeln!(
                summary_tsv,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:#x}\t{}\t{}\t{}",
                v.calls,
                v.sum_a,
                v.sum_b,
                k.kind,
                k.shaders,
                v.names,
                if k.replaced { "yes" } else { "no" },
                k.vrs_flags,
                if v.quad_any { "yes" } else { "no" },
                k.targets,
                v.state,
            );
        }
        let _ = std::fs::write(dir.join("summary.tsv"), summary_tsv);

        let post_ok = post.as_ref().is_some_and(|tex| {
            let Some(png) = encode_texture_png(tex) else { return false };
            std::fs::write(dir.join("post-dlss.png"), png).is_ok()
        });
        let pre_ok = pre.as_ref().is_some_and(|tex| {
            let Some(png) = encode_texture_png(tex) else { return false };
            std::fs::write(dir.join("pre-dlss.png"), png).is_ok()
        });

        let mut info = String::new();
        let _ = writeln!(info, "frame = {frame}");
        let _ = writeln!(info, "draws = {n_draws}");
        let _ = writeln!(info, "dispatches = {n_dispatches}");
        let _ = writeln!(info, "unique_pipelines = {}", rows.len());
        let _ = writeln!(info, "pre_dlss_saved = {pre_ok}");
        let _ = writeln!(info, "post_dlss_saved = {post_ok}");
        if let Some((render, upscale)) = dlss_dims {
            let _ = writeln!(info, "dlss_render = {}x{}", render[0], render[1]);
            let _ = writeln!(info, "dlss_upscale = {}x{}", upscale[0], upscale[1]);
        }
        if let Some(ref tex) = pre {
            let _ = writeln!(
                info,
                "pre_dlss_texture = {}x{} (crop {}x{}) format={}",
                tex.width, tex.height, tex.crop[0], tex.crop[1], tex.format.0
            );
        }
        if let Some(ref tex) = post {
            let _ = writeln!(
                info,
                "post_dlss_texture = {}x{} format={}",
                tex.width, tex.height, tex.format.0
            );
        }
        let _ = writeln!(info, "vrs_tier2 = {:?}", crate::vrs::tier2_mode());
        let _ = writeln!(info, "vrs_foliage = {}", crate::vrs::foliage_tier2_asked());
        let _ = writeln!(info, "quad_dither_mode = {}", crate::dither::quad_mode());
        let _ = writeln!(info, "shader_debug_skips = {}", active_skips.join(", "));
        let _ = std::fs::write(dir.join("info.txt"), info);

        tracing::info!(
            path = %dir.display(),
            frame,
            draws = n_draws,
            dispatches = n_dispatches,
            unique_pipelines = rows.len(),
            pre_dlss = pre_ok,
            post_dlss = post_ok,
            "inspector (F3): capture saved"
        );
    };

    if let Err(e) = std::thread::Builder::new().name("inspector-save".into()).spawn(write) {
        tracing::warn!(error = %e, "inspector (F3): failed to spawn save thread");
    }
}

/// Decodes IEEE-754 binary16 (half float) to f32.
#[inline]
fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1f);
    let frac = u32::from(bits & 0x3ff);
    let out = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            // Subnormal
            let val = (frac as f32) * 2.0f32.powi(-24);
            return if sign != 0 { -val } else { val };
        }
    } else if exp == 31 {
        sign | (0xff << 23) | (frac << 13)
    } else {
        sign | ((exp + 112) << 23) | (frac << 13)
    };
    f32::from_bits(out)
}

/// Decodes an unsigned mini-float (6-bit or 5-bit mantissa, 5-bit exponent, bias 15) from R11G11B10_FLOAT.
#[inline]
fn ufloat_to_f32(val: u32, mant_bits: u32) -> f32 {
    let exp = val >> mant_bits;
    let mant = val & ((1 << mant_bits) - 1);
    if exp == 0 {
        if mant == 0 {
            0.0
        } else {
            (mant as f32) * 2.0f32.powi(-14 - mant_bits as i32)
        }
    } else if exp == 31 {
        0.0
    } else {
        let f_exp = exp + 112;
        let f_mant = mant << (23 - mant_bits);
        f32::from_bits((f_exp << 23) | f_mant)
    }
}

/// ACES-film approximation tonemap + sRGB encoding for linear HDR pre-DLSS colour buffers.
#[inline]
fn hdr_to_srgb_u8(v: f32) -> u8 {
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    let mapped = (v * (2.51 * v + 0.03)) / (v * (2.43 * v + 0.59) + 0.14);
    let clamped = mapped.clamp(0.0, 1.0);
    let srgb = if clamped <= 0.003_130_8 {
        clamped * 12.92
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    };
    (srgb * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

/// Encodes a full-resolution 8-bit RGB PNG from a mapped readback texture.
fn encode_texture_png(tex: &MappedTexture) -> Option<Vec<u8>> {
    let w = tex.crop[0] as usize;
    let h = tex.crop[1] as usize;
    let mut raw = Vec::with_capacity((w * 3 + 1) * h);
    match tex.format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_R8G8B8A8_TYPELESS => {
            for y in 0..h {
                raw.push(0);
                let row = &tex.bytes[y * tex.pitch..];
                for x in 0..w {
                    let p = &row[x * 4..x * 4 + 3];
                    raw.extend_from_slice(p);
                }
            }
        }
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_TYPELESS => {
            for y in 0..h {
                raw.push(0);
                let row = &tex.bytes[y * tex.pitch..];
                for x in 0..w {
                    let p = &row[x * 4..x * 4 + 3];
                    raw.extend([p[2], p[1], p[0]]);
                }
            }
        }
        DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_TYPELESS => {
            for y in 0..h {
                raw.push(0);
                let row = &tex.bytes[y * tex.pitch..];
                for x in 0..w {
                    let word = u32::from_le_bytes(row[x * 4..x * 4 + 4].try_into().ok()?);
                    let r = ((word & 0x3ff) * 255 / 1023) as u8;
                    let g = (((word >> 10) & 0x3ff) * 255 / 1023) as u8;
                    let b = (((word >> 20) & 0x3ff) * 255 / 1023) as u8;
                    raw.extend([r, g, b]);
                }
            }
        }
        DXGI_FORMAT_R11G11B10_FLOAT => {
            for y in 0..h {
                raw.push(0);
                let row = &tex.bytes[y * tex.pitch..];
                for x in 0..w {
                    let word = u32::from_le_bytes(row[x * 4..x * 4 + 4].try_into().ok()?);
                    let r = hdr_to_srgb_u8(ufloat_to_f32(word & 0x7ff, 6));
                    let g = hdr_to_srgb_u8(ufloat_to_f32((word >> 11) & 0x7ff, 6));
                    let b = hdr_to_srgb_u8(ufloat_to_f32((word >> 22) & 0x3ff, 5));
                    raw.extend([r, g, b]);
                }
            }
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => {
            for y in 0..h {
                raw.push(0);
                let row = &tex.bytes[y * tex.pitch..];
                for x in 0..w {
                    let o = x * 8;
                    let r = hdr_to_srgb_u8(f16_to_f32(u16::from_le_bytes([row[o], row[o + 1]])));
                    let g = hdr_to_srgb_u8(f16_to_f32(u16::from_le_bytes([row[o + 2], row[o + 3]])));
                    let b = hdr_to_srgb_u8(f16_to_f32(u16::from_le_bytes([row[o + 4], row[o + 5]])));
                    raw.extend([r, g, b]);
                }
            }
        }
        other => {
            tracing::warn!(format = other.0, "inspector (F3): unsupported texture format for PNG");
            return None;
        }
    }

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::with_capacity(13);
    header.extend((w as u32).to_be_bytes());
    header.extend((h as u32).to_be_bytes());
    header.extend([8, 2, 0, 0, 0]);
    png_chunk(&mut png, b"IHDR", &header);
    let mut compressed = vec![0u8; zlib_rs::compress_bound(raw.len())];
    let (idat, rc) = zlib_rs::compress_slice(&mut compressed, &raw, zlib_rs::DeflateConfig::new(2));
    if rc != zlib_rs::ReturnCode::Ok {
        return None;
    }
    png_chunk(&mut png, b"IDAT", idat);
    png_chunk(&mut png, b"IEND", &[]);
    Some(png)
}

fn png_chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    png.extend((data.len() as u32).to_be_bytes());
    let start = png.len();
    png.extend(kind);
    png.extend(data);
    let crc = crc32(&png[start..]);
    png.extend(crc.to_be_bytes());
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_shader_debug_hashes() {
        let text = "\
# comment
d42a2d8a9d2c954a
skip FF25DD14B2E3C94B # cable 2
not_a_hash
1234
";
        let got = parse_debug_hashes(text);
        assert_eq!(got.len(), 2);
        assert!(got.contains("d42a2d8a9d2c954a"));
        assert!(got.contains("ff25dd14b2e3c94b"));
    }

    #[test]
    fn f16_and_r11g11b10_decode() {
        assert!((f16_to_f32(0x3c00) - 1.0).abs() < 1e-6);
        assert!((f16_to_f32(0x0000)).abs() < 1e-6);
        assert!((ufloat_to_f32(15 << 6, 6) - 1.0).abs() < 1e-6);
        assert!((ufloat_to_f32(15 << 5, 5) - 1.0).abs() < 1e-6);
        assert_eq!(hdr_to_srgb_u8(0.0), 0);
        assert!(hdr_to_srgb_u8(1.0) > 180);
    }

    #[test]
    fn encodes_valid_png_header() {
        let tex = MappedTexture {
            width: 2,
            height: 2,
            crop: [2, 2],
            pitch: 8,
            format: DXGI_FORMAT_R8G8B8A8_UNORM,
            bytes: vec![255u8; 16],
        };
        let png = encode_texture_png(&tex).expect("png");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png.ends_with(b"IEND\xaeB`\x82"));
    }
}
