//! Variable Rate Shading (Tier 1 per-pass + Tier 2 radial foveated image) for the PC native renderer.
//!
//! Uses the same switches as `caipi-gpu`:
//! * `CAIPI_VRS`: `0`/`off` disables all VRS here (on by default in native).
//! * `CAIPI_VRS_FORCE`: `off`, `volumetric` (default: 2x2 on volumetrics), `lights`, `balanced`, `aggressive`.
//! * `CAIPI_VRS_TIER2`: `off`, `safe` (default: radial foveated on volumetrics + peripheral-only on foliage), `1`/`balanced`, `2`/`tight`.
//! * `CAIPI_VRS_FOLIAGE`: `0`/`off` disables peripheral-only (no-2x2) Tier 2 foliage VRS (on by default when Tier 2 is on).
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8_UINT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::Interface;

use super::desc::Pipeline;
use super::relay::List;

pub(crate) const FLAG_EXCLUDED: u8 = 1 << 0;
pub(crate) const FLAG_TILED_LIGHT: u8 = 1 << 1;
pub(crate) const FLAG_VOLUMETRIC: u8 = 1 << 2;
pub(crate) const FLAG_FOLIAGE: u8 = 1 << 3;

const TILED_LIGHTING_VS: [u64; 6] = [
    0x1d2c_9707_73ce_2183,
    0x1d7b_3021_7b39_5cd8,
    0x23f7_0fe3_8637_57dc,
    0x25eb_c920_75b6_2822,
    0x4bb5_3f5b_21e1_c578,
    0x72c7_39b6_1097_456d,
];
const VOLUMETRIC_PS: [u64; 3] = [
    0x15c3_4c90_6ac8_b908,
    0x1d4d_2029_c33a_d76f,
    0xc3f6_5a5e_b6b8_cbb3,
];
const FOLIAGE_PS: [u64; 2] = [
    0x6539_386a_badf_88c7,
    0x64ea_0f34_28db_6a24,
];
const EXCLUDED_PS: [u64; 3] = [
    0x7c64_9c42_2f62_08e4,
    0x0602_c238_4acb_b3b2,
    0xa78d_088f_a55a_a495,
];

/// Precomputes VRS classification flags once per pipeline object.
pub(crate) fn classify_pipeline(of: &Pipeline) -> u8 {
    let mut flags = 0u8;
    if let Some(ps) = of.pixel {
        if EXCLUDED_PS.contains(&ps) {
            flags |= FLAG_EXCLUDED;
        }
        if VOLUMETRIC_PS.contains(&ps) {
            flags |= FLAG_VOLUMETRIC;
        }
        if FOLIAGE_PS.contains(&ps) {
            flags |= FLAG_FOLIAGE;
        }
    }
    if let Some(vs) = of.vertex
        && TILED_LIGHTING_VS.contains(&vs)
    {
        flags |= FLAG_TILED_LIGHT;
    }
    flags
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ForceMode {
    Off,
    Volumetric,
    Lights,
    Balanced,
    Aggressive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tier2Mode {
    Off,
    Safe,
    Balanced,
    Tight,
}

fn off_val(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("CAIPI_VRS").ok().is_some_and(|v| off_val(&v)))
}

fn force_mode() -> ForceMode {
    static MODE: OnceLock<ForceMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        if !enabled() {
            return ForceMode::Off;
        }
        let mode = match std::env::var("CAIPI_VRS_FORCE").ok().as_deref().map(str::trim) {
            Some(v) if off_val(v) => ForceMode::Off,
            Some(v) if v.eq_ignore_ascii_case("volumetric") || v.eq_ignore_ascii_case("vol") => ForceMode::Volumetric,
            Some(v) if v.eq_ignore_ascii_case("lights") || v == "1" => ForceMode::Lights,
            Some(v) if v.eq_ignore_ascii_case("balanced") || v == "2" => ForceMode::Balanced,
            Some(v) if v.eq_ignore_ascii_case("aggressive") || v == "3" => ForceMode::Aggressive,
            _ => ForceMode::Volumetric,
        };
        tracing::info!(?mode, "PC renderer: VRS Tier 1 mode (CAIPI_VRS_FORCE)");
        mode
    })
}

fn tier2_mode() -> Tier2Mode {
    static MODE: OnceLock<Tier2Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        if !enabled() {
            return Tier2Mode::Off;
        }
        let mode = match std::env::var("CAIPI_VRS_TIER2").ok().as_deref().map(str::trim) {
            Some(v) if off_val(v) => Tier2Mode::Off,
            Some(v) if v.eq_ignore_ascii_case("safe") || v.eq_ignore_ascii_case("volumetric") => Tier2Mode::Safe,
            Some(v) if v == "2" || v.eq_ignore_ascii_case("tight") => Tier2Mode::Tight,
            Some(v)
                if v == "1"
                    || v.eq_ignore_ascii_case("on")
                    || v.eq_ignore_ascii_case("true")
                    || v.eq_ignore_ascii_case("yes")
                    || v.eq_ignore_ascii_case("balanced") =>
            {
                Tier2Mode::Balanced
            }
            _ => Tier2Mode::Safe,
        };
        tracing::info!(?mode, "PC renderer: VRS Tier 2 mode (CAIPI_VRS_TIER2)");
        mode
    })
}

fn foliage_tier2() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled() && !std::env::var("CAIPI_VRS_FOLIAGE").ok().is_some_and(|v| off_val(&v)))
}

#[derive(Clone, Copy, Debug)]
struct Support {
    tier: i32,
    tile: u32,
}

static SUPPORT: OnceLock<Option<Support>> = OnceLock::new();
static SETS: AtomicU64 = AtomicU64::new(0);
static COARSE: AtomicU64 = AtomicU64::new(0);
static IMAGES: AtomicU64 = AtomicU64::new(0);

/// Queries VRS capabilities once from the D3D12 device.
pub(crate) fn init(device: &ID3D12Device) {
    let _ = SUPPORT.get_or_init(|| {
        if !enabled() || (force_mode() == ForceMode::Off && tier2_mode() == Tier2Mode::Off) {
            return None;
        }
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS6::default();
        // SAFETY: plain feature query.
        let ok = unsafe {
            device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS6, (&raw mut options).cast(), size_of_val(&options) as u32).is_ok()
        };
        if !ok || options.VariableShadingRateTier.0 < D3D12_VARIABLE_SHADING_RATE_TIER_1.0 {
            tracing::info!("PC renderer: VRS not supported by device");
            return None;
        }
        let s = Support { tier: options.VariableShadingRateTier.0, tile: options.ShadingRateImageTileSize };
        tracing::info!(tier = s.tier, tile = s.tile, force = ?force_mode(), tier2 = ?tier2_mode(), foliage = foliage_tier2(), "PC renderer: VRS active");
        Some(s)
    });
}

#[inline]
pub(crate) fn active() -> bool {
    SUPPORT.get().is_some_and(Option::is_some)
}

/// Cached immutable `SHADING_RATE_SOURCE` textures keyed by `(tile_w, tile_h, kind)`.
struct Entry(ID3D12Resource);
// SAFETY: immutable D3D12 texture in SHADING_RATE_SOURCE state.
unsafe impl Send for Entry {}
// SAFETY: immutable D3D12 texture in SHADING_RATE_SOURCE state.
unsafe impl Sync for Entry {}

static CACHE: Mutex<Option<HashMap<(u32, u32, u8), Entry>>> = Mutex::new(None);

thread_local! {
    static TLS: RefCell<[Option<((u32, u32, u8), ID3D12Resource)>; 2]> = const { RefCell::new([None, None]) };
}

fn fovea_image(device: &ID3D12Device, tw: u32, th: u32, kind: u8) -> Option<usize> {
    let key = (tw, th, kind);
    let slot = usize::from(kind == 2);
    if let Some(raw) = TLS.with(|c| c.borrow()[slot].as_ref().filter(|(k, _)| *k == key).map(|(_, r)| r.as_raw() as usize)) {
        return Some(raw);
    }
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = guard.as_ref().and_then(|m| m.get(&key)) {
        let tex = entry.0.clone();
        let raw = tex.as_raw() as usize;
        TLS.with(|c| c.borrow_mut()[slot] = Some((key, tex)));
        return Some(raw);
    }
    let tex = make_fovea(device, tw, th, kind)?;
    let raw = tex.as_raw() as usize;
    guard.get_or_insert_with(HashMap::new).insert(key, Entry(tex.clone()));
    TLS.with(|c| c.borrow_mut()[slot] = Some((key, tex)));
    IMAGES.fetch_add(1, Relaxed);
    tracing::info!(tw, th, kind, "PC renderer: VRS Tier 2 radial image ready");
    Some(raw)
}

fn make_fovea(device: &ID3D12Device, tw: u32, th: u32, kind: u8) -> Option<ID3D12Resource> {
    let pitch = (tw as usize).next_multiple_of(256);
    let upload_size = (pitch * th as usize) as u64;
    let tex_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(tw),
        Height: th,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8_UINT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let def_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let up_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: upload_size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let up_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
    // SAFETY: plain D3D12 creations and a self-contained one-shot upload on a private queue.
    unsafe {
        let mut tex: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(&def_heap, D3D12_HEAP_FLAG_NONE, &tex_desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut tex).ok()?;
        let tex = tex?;
        let mut up: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(&up_heap, D3D12_HEAP_FLAG_NONE, &up_desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut up).ok()?;
        let up = up?;
        let mut ptr: *mut c_void = std::ptr::null_mut();
        up.Map(0, None, Some(&mut ptr)).ok()?;
        let buf = std::slice::from_raw_parts_mut(ptr.cast::<u8>(), upload_size as usize);
        let cx = (tw as f32) * 0.5;
        let cy = (th as f32) * 0.5;
        let inv_rx = 1.0 / cx.max(1.0);
        let inv_ry = 1.0 / cy.max(1.0);
        let (r_inner, r_mid, allow_2x2) = if kind == 2 {
            (0.62f32, 99.0f32, false)
        } else {
            match tier2_mode() {
                Tier2Mode::Tight => (0.42f32, 0.68f32, true),
                _ => (0.52f32, 0.78f32, true),
            }
        };
        let (r_inner2, r_mid2) = (r_inner * r_inner, r_mid * r_mid);
        for y in 0..th {
            let dy = (y as f32 + 0.5 - cy) * inv_ry;
            let row = &mut buf[y as usize * pitch..y as usize * pitch + tw as usize];
            for x in 0..tw {
                let dx = (x as f32 + 0.5 - cx) * inv_rx;
                let r2 = dx * dx + dy * dy;
                row[x as usize] = if r2 <= r_inner2 {
                    0x0
                } else if !allow_2x2 || r2 <= r_mid2 {
                    if dx.abs() >= dy.abs() { 0x4 } else { 0x1 }
                } else {
                    0x5
                };
            }
        }
        up.Unmap(0, None);

        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
            .ok()?;
        let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
        let cmd: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).ok()?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;

        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(tex.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(up.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R8_UINT,
                        Width: tw,
                        Height: th,
                        Depth: 1,
                        RowPitch: pitch as u32,
                    },
                },
            },
        };
        let box_full = D3D12_BOX { left: 0, top: 0, front: 0, right: tw, bottom: th, back: 1 };
        cmd.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, Some(&box_full));
        let _ = std::mem::ManuallyDrop::into_inner(dst_loc.pResource);
        let _ = std::mem::ManuallyDrop::into_inner(src_loc.pResource);

        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(Some(tex.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_COPY_DEST,
                    StateAfter: D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
                }),
            },
        };
        cmd.ResourceBarrier(std::slice::from_ref(&barrier));
        let t = std::mem::ManuallyDrop::into_inner(barrier.Anonymous.Transition);
        let _ = std::mem::ManuallyDrop::into_inner(t.pResource);
        cmd.Close().ok()?;

        let raw_list: ID3D12CommandList = cmd.cast().ok()?;
        queue.ExecuteCommandLists(&[Some(raw_list)]);
        queue.Signal(&fence, 1).ok()?;
        if fence.GetCompletedValue() < 1 {
            let ev = CreateEventW(None, false, false, None).ok()?;
            let _ = fence.SetEventOnCompletion(1, ev);
            let _ = WaitForSingleObject(ev, INFINITE);
            let _ = CloseHandle(ev);
        }
        Some(tex)
    }
}

/// Computes the desired `(rate, image_raw_ptr)` for a draw, or `None` when VRS is unsupported.
#[inline]
pub(crate) fn want(
    device: &ID3D12Device,
    vrs_flags: u8,
    colour_targets: u32,
    viewport_wh: [f32; 2],
) -> Option<(u32, usize)> {
    let s = SUPPORT.get().and_then(|s| s.as_ref())?;
    let (rate, t2_kind) = decide(vrs_flags, colour_targets);
    let image = if t2_kind != 0 && s.tier >= 2 && s.tile != 0 {
        let (w, h) = (viewport_wh[0] as u32, viewport_wh[1] as u32);
        if w >= 640 && h >= 360 && w * 10 >= h * 13 {
            fovea_image(device, w.div_ceil(s.tile), h.div_ceil(s.tile), t2_kind).unwrap_or(0)
        } else {
            0
        }
    } else {
        0
    };
    Some((rate, image))
}

/// Applies a precomputed `want = (rate, image_raw_ptr)` to `list` when it differs from `last`.
///
/// # Safety
/// `list` is an open direct command list on a VRS-capable device.
#[inline]
pub(crate) unsafe fn apply_want(
    list: &List,
    want: (u32, usize),
    last: &mut (u32, usize),
) {
    let Some(s) = SUPPORT.get().and_then(|s| s.as_ref()) else {
        return;
    };
    if *last == want {
        return;
    }
    let (rate, image) = want;
    *last = want;
    SETS.fetch_add(1, Relaxed);
    if rate != 0 || image != 0 {
        COARSE.fetch_add(1, Relaxed);
    }
    let sr = D3D12_SHADING_RATE(rate as i32);
    // SAFETY: `image` (when non-zero) is kept forever in `CACHE`; direct list on a VRS device.
    unsafe {
        if image != 0 {
            let combiners = [D3D12_SHADING_RATE_COMBINER_PASSTHROUGH, D3D12_SHADING_RATE_COMBINER_MAX];
            list.RSSetShadingRate(sr, Some(combiners));
            list.RSSetShadingRateImage(image);
        } else {
            if s.tier >= 2 && tier2_mode() != Tier2Mode::Off {
                list.RSSetShadingRateImage(0);
            }
            list.RSSetShadingRate(sr, None);
        }
    }
}

/// Computes `(rate, image_raw_ptr)` for a draw and applies it to `list` only when it differs from `last`.
///
/// # Safety
/// `list` is an open direct command list on `device`.
#[inline]
#[allow(dead_code)]
pub(crate) unsafe fn apply(
    device: &ID3D12Device,
    list: &List,
    vrs_flags: u8,
    colour_targets: u32,
    viewport_wh: [f32; 2],
    last: &mut (u32, usize),
) {
    if let Some(w) = want(device, vrs_flags, colour_targets, viewport_wh) {
        // SAFETY: caller's.
        unsafe { apply_want(list, w, last) };
    }
}

/// Resets VRS to 1x1 with no image (before upscalers/aside).
///
/// # Safety
/// `list` is an open direct command list.
pub(crate) unsafe fn reset(list: &List, last: &mut (u32, usize)) {
    let Some(s) = SUPPORT.get().and_then(|s| s.as_ref()) else {
        return;
    };
    if *last == (0, 0) {
        return;
    }
    *last = (0, 0);
    // SAFETY: direct list on a VRS device.
    unsafe {
        if s.tier >= 2 && tier2_mode() != Tier2Mode::Off {
            list.RSSetShadingRateImage(0);
        }
        list.RSSetShadingRate(D3D12_SHADING_RATE_1X1, None);
    }
}

#[inline]
fn decide(flags: u8, colour_targets: u32) -> (u32, u8) {
    if colour_targets == 0 || flags & FLAG_EXCLUDED != 0 {
        return (0, 0);
    }
    let is_tiled_light = flags & FLAG_TILED_LIGHT != 0;
    let is_volumetric = flags & FLAG_VOLUMETRIC != 0;
    let is_foliage = flags & FLAG_FOLIAGE != 0;
    let is_gbuffer = colour_targets >= 3;

    let rate = match force_mode() {
        ForceMode::Off => 0,
        ForceMode::Volumetric => if is_volumetric { 0x5 } else { 0 },
        ForceMode::Lights => if is_volumetric { 0x5 } else if is_tiled_light { 0x4 } else { 0 },
        ForceMode::Balanced => if is_volumetric { 0x5 } else if is_tiled_light || is_foliage || is_gbuffer { 0x4 } else { 0 },
        ForceMode::Aggressive => if is_volumetric || is_tiled_light { 0x5 } else if is_foliage || is_gbuffer { 0x4 } else { 0 },
    };
    let t2 = match tier2_mode() {
        Tier2Mode::Off => 0,
        Tier2Mode::Safe => {
            if is_foliage {
                u8::from(foliage_tier2()) * 2
            } else if is_volumetric {
                1
            } else {
                0
            }
        }
        Tier2Mode::Balanced | Tier2Mode::Tight => {
            if is_foliage {
                u8::from(foliage_tier2()) * 2
            } else {
                let rt_ok = if tier2_mode() == Tier2Mode::Tight { colour_targets >= 2 } else { is_gbuffer };
                u8::from(rt_ok || is_tiled_light || is_volumetric)
            }
        }
    };
    (rate, t2)
}

pub(crate) fn line() -> Option<String> {
    let s = SUPPORT.get()?.as_ref()?;
    Some(format!(
        "VRS tier {} (tile {}): {} sets ({} coarse), {} foveated images",
        s.tier,
        s.tile,
        SETS.load(Relaxed),
        COARSE.load(Relaxed),
        IMAGES.load(Relaxed),
    ))
}
