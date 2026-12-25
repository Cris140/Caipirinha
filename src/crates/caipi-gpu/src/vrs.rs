//! The title's variable rate shading (`CAIPI_VRS`, off unless `1`/`on`), plus
//! opt-in Tier 1 per-pass (`CAIPI_VRS_FORCE`), Tier 2 radial foveated shading-rate
//! image (`CAIPI_VRS_TIER2=1|tight`), a content adaptive one made each frame
//! from the picture (`CAIPI_VRS_TIER2=adaptive`, [`adaptive`]), and gentle
//! peripheral-only foliage VRS (`CAIPI_VRS_FOLIAGE=1`).

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BOX, D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FEATURE_D3D12_OPTIONS6, D3D12_FEATURE_DATA_D3D12_OPTIONS6,
    D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT,
    D3D12_HEAP_TYPE_UPLOAD, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0,
    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_GENERIC_READ,
    D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE, D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_SHADING_RATE,
    D3D12_SHADING_RATE_COMBINER, D3D12_SHADING_RATE_COMBINER_MAX, D3D12_SHADING_RATE_COMBINER_PASSTHROUGH,
    D3D12_SUBRESOURCE_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0,
    D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
    D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN, D3D12_VIEWPORT, ID3D12CommandAllocator,
    ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8_UINT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ForceMode {
    Off,
    Volumetric,
    Lights,
    Balanced,
    Aggressive,
}

pub(crate) fn force_mode() -> ForceMode {
    static MODE: OnceLock<ForceMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("CAIPI_VRS_FORCE").ok().as_deref().map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("volumetric") || v.eq_ignore_ascii_case("vol") => ForceMode::Volumetric,
            Some(v) if v.eq_ignore_ascii_case("lights") || v.eq_ignore_ascii_case("1") => ForceMode::Lights,
            Some(v) if v.eq_ignore_ascii_case("balanced") || v.eq_ignore_ascii_case("2") => ForceMode::Balanced,
            Some(v) if v.eq_ignore_ascii_case("aggressive") || v.eq_ignore_ascii_case("3") => ForceMode::Aggressive,
            _ => ForceMode::Off,
        };
        if mode != ForceMode::Off {
            tracing::info!(?mode, "VRS: forced Tier 1 per-pass shading rate active (CAIPI_VRS_FORCE)");
        }
        mode
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tier2Mode {
    Off,
    /// Safe lossless-on-ground mode: ONLY volumetrics (`VOLUMETRIC_PS`) and optional
    /// peripheral-only foliage (`CAIPI_VRS_FOLIAGE=1`); never touches G-buffer or tiled lights.
    Safe,
    Balanced,
    Tight,
    /// G-buffer (and tiled lights') draws read an image made each frame
    /// from the last frame's picture ([`adaptive`]): coarser only where it
    /// was flat. Volumetrics and foliage as in [`Tier2Mode::Safe`].
    Adaptive,
}

pub(crate) fn tier2_mode() -> Tier2Mode {
    static MODE: OnceLock<Tier2Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("CAIPI_VRS_TIER2").ok().as_deref().map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("safe") || v.eq_ignore_ascii_case("volumetric") => Tier2Mode::Safe,
            Some(v) if v.eq_ignore_ascii_case("2") || v.eq_ignore_ascii_case("tight") => Tier2Mode::Tight,
            Some(v) if v.eq_ignore_ascii_case("adaptive") || v.eq_ignore_ascii_case("content") => Tier2Mode::Adaptive,
            Some(v)
                if v == "1"
                    || v.eq_ignore_ascii_case("on")
                    || v.eq_ignore_ascii_case("true")
                    || v.eq_ignore_ascii_case("yes") =>
            {
                Tier2Mode::Balanced
            }
            _ => Tier2Mode::Off,
        };
        if mode == Tier2Mode::Adaptive {
            tracing::info!(?mode, "VRS: Tier 2 content adaptive shading-rate image enabled (CAIPI_VRS_TIER2)");
        } else if mode != Tier2Mode::Off {
            tracing::info!(?mode, "VRS: Tier 2 radial foveated shading-rate image enabled (CAIPI_VRS_TIER2)");
        }
        mode
    })
}

pub(crate) fn tier2_asked() -> bool {
    tier2_mode() != Tier2Mode::Off
}

/// `CAIPI_VRS_FOLIAGE=1` (opt-in): gentle peripheral-only Tier 2 VRS for foliage G-buffer
/// draws (1x1 up to radius 0.62, 2x1/1x2 outside, NEVER 2x2 so leaves stay crisp).
pub(crate) fn foliage_tier2_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_VRS_FOLIAGE");
        if on {
            tracing::info!("VRS: peripheral-only (no-2x2) Tier 2 foveated VRS enabled for foliage (CAIPI_VRS_FOLIAGE)");
        }
        on
    })
}

/// Precomputed per-pipeline VRS classification flags (`HostPipeline::vrs_flags`).
pub(crate) const VRS_FLAG_EXCLUDED: u8 = 1 << 0;
pub(crate) const VRS_FLAG_TILED_LIGHT: u8 = 1 << 1;
pub(crate) const VRS_FLAG_VOLUMETRIC: u8 = 1 << 2;
pub(crate) const VRS_FLAG_FOLIAGE: u8 = 1 << 3;

/// Computes [`HostPipeline::vrs_flags`] once at pipeline creation (zero per-draw string scans).
pub(crate) fn pipeline_flags(stages: &[crate::pipeline::host::Stage]) -> u8 {
    let mut flags = 0u8;
    for s in stages {
        let h = s.shader.hash.as_str();
        if s.shader.stage == "pixel" {
            if EXCLUDED_PS.contains(&h) {
                flags |= VRS_FLAG_EXCLUDED;
            }
            if VOLUMETRIC_PS.contains(&h) {
                flags |= VRS_FLAG_VOLUMETRIC;
            }
            if FOLIAGE_PS.contains(&h) {
                flags |= VRS_FLAG_FOLIAGE;
            }
        } else if s.shader.stage == "vertex" && TILED_LIGHTING_VS.contains(&h) {
            flags |= VRS_FLAG_TILED_LIGHT;
        }
    }
    flags
}

/// `CAIPI_VRS`, `CAIPI_VRS_FORCE`, or `CAIPI_VRS_TIER2` requested.
pub(crate) fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| caipi_core::switch::on("CAIPI_VRS") || force_mode() != ForceMode::Off || tier2_asked())
}

#[derive(Clone, Copy, Debug)]
struct Support {
    tier: i32,
    additional: bool,
    tile: u32,
}

static SUPPORT: OnceLock<Option<Support>> = OnceLock::new();

fn query(device: &ID3D12Device) -> Support {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS6::default();
    // SAFETY: writes `options` of the given size.
    let ok = unsafe {
        device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS6, (&raw mut options).cast(), size_of_val(&options) as u32)
            .is_ok()
    };
    if !ok {
        return Support { tier: 0, additional: false, tile: 0 };
    }
    Support {
        tier: options.VariableShadingRateTier.0,
        additional: options.AdditionalShadingRatesSupported.as_bool(),
        tile: options.ShadingRateImageTileSize,
    }
}

fn support() -> Option<&'static Support> {
    if let Some(s) = SUPPORT.get() {
        return s.as_ref();
    }
    if !asked() {
        return SUPPORT.get_or_init(|| None).as_ref();
    }
    let host = crate::host::host_if_initialized()?;
    SUPPORT
        .get_or_init(|| {
            let s = query(&host.device);
            if s.tier >= 1 {
                tracing::info!(
                    tier = s.tier,
                    additional_rates = s.additional,
                    image_tile = s.tile,
                    "VRS: the title's shading rate is passed to the host for its draws (CAIPI_VRS); its rate image is \
                     not (the console's tiles are 8x8)"
                );
                Some(s)
            } else {
                tracing::info!("VRS: the host device has no variable rate shading, the title's rate is not passed on (CAIPI_VRS)");
                None
            }
        })
        .as_ref()
}

pub(crate) fn on() -> bool {
    support().is_some()
}

const RATES: [u32; 7] = [0x0, 0x1, 0x4, 0x5, 0x6, 0x9, 0xA];
const OVERRIDE: u32 = 1;
const MIN: u32 = 2;
const COMBINERS: [&str; 5] = ["pass-through", "override", "minimum", "maximum", "sum"];

fn host_rate(word: u32, additional: bool) -> u32 {
    let rate = word & 0xFF;
    let combiners = [word >> 8 & 0xFF, word >> 16 & 0xFF];
    if !RATES.contains(&rate) || combiners.iter().any(|&c| c >= COMBINERS.len() as u32 || matches!(c, OVERRIDE | MIN)) {
        return 0;
    }
    if additional { rate } else { (rate >> 2).min(1) << 2 | (rate & 3).min(1) }
}

pub(crate) fn set(list: &crate::host::HostList, word: u32) {
    let Some(s) = support() else { return };
    HOST_SETS.fetch_add(1, Relaxed);
    let rate = D3D12_SHADING_RATE(host_rate(word, s.additional) as i32);
    // SAFETY: open list on a VRS-capable device.
    unsafe { list.list7.RSSetShadingRate(rate, None) };
}

pub(crate) fn reset(list: &crate::host::HostList) {
    let Some(s) = support() else { return };
    HOST_SETS.fetch_add(1, Relaxed);
    // SAFETY: open list on a VRS-capable device.
    unsafe {
        if s.tier >= 2 && tier2_asked() {
            list.list7.RSSetShadingRateImage(None);
        }
        list.list7.RSSetShadingRate(D3D12_SHADING_RATE(0), None);
    }
}

const TILED_LIGHTING_VS: [&str; 6] = [
    "1d2c970773ce2183",
    "1d7b30217b395cd8",
    "23f70fe3863757dc",
    "25ebc92075b62822",
    "4bb53f5b21e1c578",
    "72c739b61097456d",
];
const VOLUMETRIC_PS: [&str; 3] = [
    "15c34c906ac8b908",
    "1d4d2029c33ad76f",
    "c3f65a5eb6b8cbb3",
];
const FOLIAGE_PS: [&str; 2] = [
    "6539386abadf88c7",
    "64ea0f3428db6a24",
];
const EXCLUDED_PS: [&str; 3] = [
    "7c649c422f6208e4",
    "0602c2384acbb3b2",
    "a78d088fa55aa495",
];

#[inline]
fn max_rate(a: u32, b: u32) -> u32 {
    let ax = (a >> 2).max(b >> 2).min(1);
    let ay = (a & 3).max(b & 3).min(1);
    (ax << 2) | ay
}

#[inline]
pub(crate) fn classify_draw(
    vrs_flags: u8,
    rt_count: usize,
    title_word: u32,
) -> (u32, u8) {
    let mode = force_mode();
    let t2 = tier2_mode();
    if mode == ForceMode::Off && t2 == Tier2Mode::Off {
        return (title_word, 0);
    }
    if rt_count == 0 {
        return (title_word, 0);
    }
    if vrs_flags & VRS_FLAG_EXCLUDED != 0 {
        return (0, 0);
    }
    let is_tiled_light = vrs_flags & VRS_FLAG_TILED_LIGHT != 0;
    let is_volumetric = vrs_flags & VRS_FLAG_VOLUMETRIC != 0;
    let is_foliage = vrs_flags & VRS_FLAG_FOLIAGE != 0;
    let is_gbuffer = rt_count >= 3;

    let forced: u32 = match mode {
        ForceMode::Off => 0,
        ForceMode::Volumetric => {
            if is_volumetric { 0x5 } else { 0 }
        }
        ForceMode::Lights => {
            if is_volumetric { 0x5 } else if is_tiled_light { 0x4 } else { 0 }
        }
        ForceMode::Balanced => {
            if is_volumetric { 0x5 } else if is_tiled_light || is_foliage || is_gbuffer { 0x4 } else { 0 }
        }
        ForceMode::Aggressive => {
            if is_volumetric || is_tiled_light { 0x5 } else if is_foliage || is_gbuffer { 0x4 } else { 0 }
        }
    };
    let base = host_rate(title_word, support().is_some_and(|s| s.additional));
    let combined = if forced != 0 { max_rate(base, forced) } else { title_word };
    let t2_kind = match t2 {
        Tier2Mode::Off => 0,
        Tier2Mode::Safe => {
            if is_foliage {
                if foliage_tier2_asked() { 2 } else { 0 }
            } else if is_volumetric {
                1
            } else {
                0
            }
        }
        Tier2Mode::Adaptive => {
            if is_foliage {
                if foliage_tier2_asked() { 2 } else { 0 }
            } else if is_volumetric {
                1
            } else if is_gbuffer || (is_tiled_light && adaptive::lights()) {
                3
            } else {
                0
            }
        }
        Tier2Mode::Balanced | Tier2Mode::Tight => {
            if is_foliage {
                if foliage_tier2_asked() { 2 } else { 0 }
            } else {
                let t2_rt_ok = if t2 == Tier2Mode::Tight { rt_count >= 2 } else { is_gbuffer };
                if t2_rt_ok || is_tiled_light || is_volumetric { 1 } else { 0 }
            }
        }
    };
    (combined, t2_kind)
}

#[inline]
pub(crate) fn tile_dims_for(vp: Option<&D3D12_VIEWPORT>) -> Option<(u32, u32)> {
    let s = support()?;
    if s.tier < 2 || s.tile == 0 {
        return None;
    }
    let vp = vp?;
    let w = vp.Width as u32;
    let h = vp.Height as u32;
    if w < 640 || h < 360 || w * 10 < h * 13 {
        return None;
    }
    Some((w.div_ceil(s.tile), h.div_ceil(s.tile)))
}

struct FoveaEntry {
    tex: ID3D12Resource,
}
// SAFETY: D3D12 resources are thread-safe to share/bind across command lists once in SHADING_RATE_SOURCE.
unsafe impl Send for FoveaEntry {}
unsafe impl Sync for FoveaEntry {}

static FOVEA_CACHE: Mutex<Option<HashMap<(u32, u32, u8), FoveaEntry>>> = Mutex::new(None);

thread_local! {
    static TLS_FOVEA: std::cell::RefCell<[Option<((u32, u32, u8), ID3D12Resource)>; 2]> = const {
        std::cell::RefCell::new([None, None])
    };
}

fn ensure_fovea_in_tls(tw: u32, th: u32, kind: u8) -> bool {
    let key = (tw, th, kind);
    let slot = usize::from(kind == 2);
    if TLS_FOVEA.with(|c| c.borrow()[slot].as_ref().is_some_and(|(k, _)| *k == key)) {
        return true;
    }
    let Some(s) = support() else { return false };
    let mut guard = FOVEA_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = guard.as_ref().and_then(|m| m.get(&key)) {
        let tex = entry.tex.clone();
        TLS_FOVEA.with(|c| c.borrow_mut()[slot] = Some((key, tex)));
        return true;
    }
    let Some(host) = crate::host::host_if_initialized() else { return false };
    let device = &host.device;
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
    let mut tex: Option<ID3D12Resource> = None;
    // SAFETY: standard D3D12 committed texture creation.
    if unsafe {
        device.CreateCommittedResource(
            &def_heap,
            D3D12_HEAP_FLAG_NONE,
            &tex_desc,
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut tex,
        )
    }
    .is_err()
    {
        return false;
    }
    let Some(tex) = tex else { return false };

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
    let mut up: Option<ID3D12Resource> = None;
    // SAFETY: standard upload buffer creation.
    if unsafe {
        device.CreateCommittedResource(
            &up_heap,
            D3D12_HEAP_FLAG_NONE,
            &up_desc,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            None,
            &mut up,
        )
    }
    .is_err()
    {
        return false;
    }
    let Some(up) = up else { return false };

    // SAFETY: mapping upload buffer and running a private one-shot upload list.
    let uploaded: Option<()> = (|| unsafe {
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
        let r_inner2 = r_inner * r_inner;
        let r_mid2 = r_mid * r_mid;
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

        let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
        let cmd: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).ok()?;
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
        host.run_own(&cmd, &fence, 1).ok()?;
        if fence.GetCompletedValue() < 1 {
            let ev = CreateEventW(None, false, false, None).ok()?;
            let _ = fence.SetEventOnCompletion(1, ev);
            let _ = WaitForSingleObject(ev, INFINITE);
            let _ = CloseHandle(ev);
        }
        Some(())
    })();
    if uploaded.is_none() {
        return false;
    }
    let entry = guard.get_or_insert_with(HashMap::new).entry(key).or_insert(FoveaEntry { tex });
    let out = entry.tex.clone();
    TLS_FOVEA.with(|c| c.borrow_mut()[slot] = Some((key, out)));
    tracing::info!(tw, th, kind, tile = s.tile, mode = ?tier2_mode(), "VRS Tier 2: radial foveated shading-rate image ready");
    true
}

pub(crate) fn apply_draw(
    list: &crate::host::HostList,
    word: u32,
    t2_dims: Option<(u32, u32, u8)>,
) -> bool {
    let Some(s) = support() else { return false };
    HOST_SETS.fetch_add(1, Relaxed);
    let rate = D3D12_SHADING_RATE(host_rate(word, s.additional) as i32);
    // (Kind 3: the content adaptive image, `CAIPI_VRS_TIER2=adaptive`; none
    // fresh at the draw's size, the draw shades at its own rate.)
    if let Some((tw, th, 3)) = t2_dims
        && s.tier >= 2
    {
        if let Some(img) = adaptive::image([tw, th]) {
            let combiners: [D3D12_SHADING_RATE_COMBINER; 2] =
                [D3D12_SHADING_RATE_COMBINER_PASSTHROUGH, D3D12_SHADING_RATE_COMBINER_MAX];
            // SAFETY: open list on a Tier 2 VRS device; the image rests in SHADING_RATE_SOURCE.
            unsafe {
                list.list7.RSSetShadingRate(rate, Some(combiners.as_ptr()));
                list.list7.RSSetShadingRateImage(Some(&img));
            }
            list.keep(&img);
            return true;
        }
    } else if let Some((tw, th, kind)) = t2_dims
        && kind != 0
        && s.tier >= 2
        && ensure_fovea_in_tls(tw, th, kind)
    {
        let combiners: [D3D12_SHADING_RATE_COMBINER; 2] = [
            D3D12_SHADING_RATE_COMBINER_PASSTHROUGH,
            D3D12_SHADING_RATE_COMBINER_MAX,
        ];
        let slot = usize::from(kind == 2);
        TLS_FOVEA.with(|c| {
            let borrow = c.borrow();
            if let Some((_, img)) = borrow[slot].as_ref() {
                // SAFETY: open list on a Tier 2 VRS device with live SHADING_RATE_SOURCE texture.
                unsafe {
                    list.list7.RSSetShadingRate(rate, Some(combiners.as_ptr()));
                    list.list7.RSSetShadingRateImage(Some(img));
                }
            }
        });
        return true;
    }
    // SAFETY: open list on a VRS-capable device.
    unsafe {
        if s.tier >= 2 && tier2_asked() {
            list.list7.RSSetShadingRateImage(None);
        }
        list.list7.RSSetShadingRate(rate, None);
    }
    false
}

static RATE_CALLS: AtomicU64 = AtomicU64::new(0);
static OTHER_RATES: AtomicU64 = AtomicU64::new(0);
static IMAGE_CALLS: AtomicU64 = AtomicU64::new(0);
static IMAGES: AtomicU64 = AtomicU64::new(0);
static HOST_SETS: AtomicU64 = AtomicU64::new(0);
static WORDS: [AtomicU32; 8] = [const { AtomicU32::new(EMPTY) }; 8];
const EMPTY: u32 = u32::MAX;

fn note_word(word: u32) {
    for slot in &WORDS {
        let seen = slot.load(Relaxed);
        if seen == word {
            return;
        }
        if seen == EMPTY {
            match slot.compare_exchange(EMPTY, word, Relaxed, Relaxed) {
                Ok(_) => return,
                Err(now) if now == word => return,
                Err(_) => {}
            }
        }
    }
}

pub(crate) fn title_rate(rate: u32, combiners: *const [u32; 2]) -> Option<u32> {
    if !asked() {
        return None;
    }
    let [c0, c1] = if combiners.is_null() {
        [0, 0]
    } else {
        // SAFETY: the title passes its two combiners there.
        unsafe { combiners.read_unaligned() }
    };
    let byte = |v: u32| v.min(0xFF);
    let word = byte(rate) | byte(c0) << 8 | byte(c1) << 16;
    RATE_CALLS.fetch_add(1, Relaxed);
    if word != 0 {
        OTHER_RATES.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(rate = %described(word), "VRS: the title's first shading rate other than 1x1 (CAIPI_VRS)");
        }
    }
    note_word(word);
    Some(word)
}

pub(crate) fn title_image(resource: *const c_void) {
    if !asked() {
        return;
    }
    IMAGE_CALLS.fetch_add(1, Relaxed);
    if !resource.is_null() {
        IMAGES.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!("VRS: the title set a shading rate image, which is not passed on (CAIPI_VRS)");
        }
    }
}

fn described(word: u32) -> String {
    let rate = |r: u32| {
        if RATES.contains(&r) { format!("{}x{}", 1 << (r >> 2), 1 << (r & 3)) } else { format!("{r:#x}") }
    };
    let combiner = |c: u32| COMBINERS.get(c as usize).map_or_else(|| format!("{c}"), |s| (*s).to_owned());
    let additional = support().is_none_or(|s| s.additional);
    format!(
        "{} ({}, {}) -> {}",
        rate(word & 0xFF),
        combiner(word >> 8 & 0xFF),
        combiner(word >> 16 & 0xFF),
        rate(host_rate(word, additional))
    )
}

static FRAMES: AtomicU64 = AtomicU64::new(0);
static SPOKE: AtomicBool = AtomicBool::new(false);

pub(crate) fn line(frames: f64) {
    if !asked() || SPOKE.load(Relaxed) {
        return;
    }
    let total = FRAMES.fetch_add(frames as u64, Relaxed) + frames as u64;
    if total < 1800 || SPOKE.swap(true, Relaxed) {
        return;
    }
    let per = |a: &AtomicU64| a.load(Relaxed) as f64 / total as f64;
    let seen: Vec<String> = WORDS.iter().map(|w| w.load(Relaxed)).filter(|&w| w != EMPTY).map(described).collect();
    tracing::info!(
        "VRS (CAIPI_VRS), the first {total} frames: the title set a shading rate {:.2} times a frame ({:.2} other than \
         1x1 passed through; seen: {}), a shading rate image {:.2} times a frame ({:.2} with an image, not passed on); \
         host lists were given a rate {:.2} times a frame",
        per(&RATE_CALLS),
        per(&OTHER_RATES),
        if seen.is_empty() { "none".to_owned() } else { seen.join(", ") },
        per(&IMAGE_CALLS),
        per(&IMAGES),
        per(&HOST_SETS),
    );
}

/// `CAIPI_VRS_TIER2=adaptive`: a Tier 2 shading rate image made each frame
/// from the frame's own picture, in place of the fixed radial one. At the
/// upscaler's dispatch (`crate::dlss`, `crate::fsr`; the colour it is handed,
/// at render size) two small compute passes look at every tile of the image:
/// the first measures, per tile, how far apart the two pixels of each 2x1
/// and 1x2 pair and the four of each 2x2 block are (luminance taken to a
/// perceptual scale against the frame's mean, so exposure does not count),
/// the second gives a tile a coarser rate only where it and its neighbours
/// (more of them where the motion vectors say the picture moves) are all
/// flat. The next frame's G-buffer draws (and the tiled lights') shade with
/// it; anything with detail stays 1x1. A frame with a reset (a cut) and the
/// first frames are all 1x1; an image older than a few frames is not used.
///
/// Knobs: `CAIPI_VRS_ADAPTIVE_T` (default 0.025: the largest difference in a
/// pair, on a 0..1 perceptual scale, that may be shaded once; smaller is
/// stricter), `CAIPI_VRS_ADAPTIVE_2X2=0` (no 2x2), `CAIPI_VRS_ADAPTIVE_RADIUS`
/// (default 3: tiles of motion past which a tile stays 1x1),
/// `CAIPI_VRS_ADAPTIVE_LIGHTS=0` (the tiled lights at 1x1).
pub(crate) mod adaptive {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
    use std::sync::{Mutex, OnceLock};

    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::core::{Interface, s};

    use crate::barriers::{
        ACCESS_COPY_SOURCE, ACCESS_UNORDERED_ACCESS, Global, SYNC_ALL, SYNC_COMPUTE_SHADING, SYNC_COPY,
    };

    const ROOT: &str = "RootConstants(num32BitConstants=16, b0), DescriptorTable(SRV(t0, numDescriptors=2), UAV(u0, numDescriptors=2))";

    const SOURCE: &str = r#"
cbuffer Constants : register(b0)
{
    uint area_x; uint area_y; uint tiles_x; uint tiles_y;
    float mv_x; float mv_y; uint mv_w; uint mv_h;
    float t_max; float t_mean; float t_quad; uint flags;
    uint max_radius; uint warmup; uint pad0; uint pad1;
};
Texture2D<float4> colour_in : register(t0);
Texture2D<float2> motion_in : register(t1);
RWTexture2D<uint> rate_out : register(u0);
RWByteAddressBuffer stats : register(u1);

#define T CAIPI_VRS_TILE
#define Q (CAIPI_VRS_TILE / 2)
#define BITS_AT 32u

groupshared uint g_max_x;
groupshared uint g_max_y;
groupshared uint g_max_q;
groupshared uint g_sum_x;
groupshared uint g_sum_y;
groupshared uint g_sum_q;
groupshared uint g_quads;
groupshared uint g_log;
groupshared uint g_speed;

float luma_at(int2 p)
{
    p = min(p, int2(area_x, area_y) - 1);
    float3 c = colour_in.Load(int3(p, 0)).rgb;
    float l = dot(c, float3(0.2126, 0.7152, 0.0722));
    return (l >= 0.0 && l < 65504.0) ? l : 0.0;
}

float seen(float l, float scale)
{
    float x = l * scale;
    return sqrt(x / (1.0 + x));
}

[RootSignature(CAIPI_VRS_ROOT)]
[numthreads(Q, Q, 1)]
void caipi_vrs_tiles(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID, uint index : SV_GroupIndex)
{
    if (index == 0)
    {
        g_max_x = 0; g_max_y = 0; g_max_q = 0;
        g_sum_x = 0; g_sum_y = 0; g_sum_q = 0;
        g_quads = 0; g_log = 0; g_speed = 0;
    }
    GroupMemoryBarrierWithGroupSync();
    float key = asfloat(stats.Load(8));
    float scale = (key > 0.0 && key < 1e30) ? 0.18 / key : 1.0;
    int2 p = int2(group.xy * T + thread.xy * 2);
    if (p.x < (int)area_x && p.y < (int)area_y)
    {
        float l00 = luma_at(p);
        float l10 = luma_at(p + int2(1, 0));
        float l01 = luma_at(p + int2(0, 1));
        float l11 = luma_at(p + int2(1, 1));
        float a = seen(l00, scale), b = seen(l10, scale), c = seen(l01, scale), d = seen(l11, scale);
        // The next pair along each axis too: where this frame was shaded
        // coarser, the two pixels of a pair are one value, and only the step
        // to the next pair shows the detail that came back.
        float e = seen(luma_at(p + int2(2, 0)), scale), f = seen(luma_at(p + int2(2, 1)), scale);
        float g = seen(luma_at(p + int2(0, 2)), scale), h = seen(luma_at(p + int2(1, 2)), scale);
        float dx = max(max(abs(a - b), abs(c - d)), max(abs(b - e), abs(d - f)));
        float dy = max(max(abs(a - c), abs(b - d)), max(abs(c - g), abs(d - h)));
        float dq = max(max(a, b), max(c, d)) - min(min(a, b), min(c, d));
        InterlockedMax(g_max_x, asuint(dx));
        InterlockedMax(g_max_y, asuint(dy));
        InterlockedMax(g_max_q, asuint(dq));
        InterlockedAdd(g_sum_x, (uint)(dx * 4096.0));
        InterlockedAdd(g_sum_y, (uint)(dy * 4096.0));
        InterlockedAdd(g_sum_q, (uint)(dq * 4096.0));
        InterlockedAdd(g_quads, 1u);
        float mean = (l00 + l10 + l01 + l11) * 0.25;
        InterlockedAdd(g_log, (uint)clamp((log2(max(mean, 1e-6)) + 32.0) * 64.0, 0.0, 4095.0));
        if ((flags & 1u) != 0u)
        {
            int2 m = int2(float2(p) * float2(mv_w, mv_h) / float2(area_x, area_y));
            m = clamp(m, int2(0, 0), int2(mv_w, mv_h) - 1);
            float2 v = motion_in.Load(int3(m, 0)) * float2(mv_x, mv_y);
            float sp = length(v);
            sp = (sp >= 0.0 && sp < 1e6) ? sp : 1e6;
            InterlockedMax(g_speed, (uint)min(ceil(sp / T), 255.0));
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (index == 0)
    {
        uint bits = 0;
        uint quads = g_quads;
        if (quads > 0)
        {
            float n = (float)quads;
            float mx = g_sum_x / 4096.0 / n;
            float my = g_sum_y / 4096.0 / n;
            float mq = g_sum_q / 4096.0 / n;
            if (asfloat(g_max_x) < t_max && mx < t_mean) bits |= 1u;
            if (asfloat(g_max_y) < t_max && my < t_mean) bits |= 2u;
            if ((bits & 3u) == 3u && asfloat(g_max_q) < t_quad && mq < t_mean) bits |= 4u;
            uint was;
            stats.InterlockedAdd(0, (uint)(g_log / n), was);
            stats.InterlockedAdd(4, 1u, was);
        }
        stats.Store(BITS_AT + 4u * (group.y * tiles_x + group.x), bits | (g_speed << 8));
    }
}

uint bits_at(int2 t)
{
    t = clamp(t, int2(0, 0), int2(tiles_x, tiles_y) - 1);
    return stats.Load(BITS_AT + 4u * ((uint)t.y * tiles_x + (uint)t.x));
}

[RootSignature(CAIPI_VRS_ROOT)]
[numthreads(8, 8, 1)]
void caipi_vrs_rate(uint3 id : SV_DispatchThreadID)
{
    if (id.x == 0 && id.y == 0)
    {
        uint n = stats.Load(4);
        if (n > 0)
        {
            float mean = stats.Load(0) / 64.0 / n - 32.0;
            float old = asfloat(stats.Load(8));
            float key = (old > 0.0 && old < 1e30) ? exp2(lerp(log2(old), mean, 0.25)) : exp2(mean);
            stats.Store(8, asuint(key));
        }
        stats.Store(0, 0u);
        stats.Store(4, 0u);
        uint was;
        if ((flags & 4u) != 0u)
            stats.Store(12, 0u);
        else
            stats.InterlockedAdd(12, 1u, was);
    }
    if (id.x >= tiles_x || id.y >= tiles_y)
        return;
    int2 t = int2(id.xy);
    uint speed = 0;
    [unroll] for (int sy = -1; sy <= 1; sy++)
        [unroll] for (int sx = -1; sx <= 1; sx++)
            speed = max(speed, bits_at(t + int2(sx, sy)) >> 8);
    // Content moves at most `speed` tiles a frame (the most of the tile and
    // its neighbours, rounded up): the tiles it may come from. At least 1,
    // for what moves less than the vectors say (and the next frame's jitter).
    int r = max(1, (int)speed);
    uint rate = 0;
    bool fine = (flags & 4u) != 0u || stats.Load(12) < warmup || r > (int)max_radius;
    if (!fine)
    {
        uint all = 7u;
        [loop] for (int y = -r; y <= r; y++)
            [loop] for (int x = -r; x <= r; x++)
                all &= bits_at(t + int2(x, y));
        if ((all & 4u) != 0u && (flags & 2u) != 0u)
            rate = 0x5u;
        else if ((all & 1u) != 0u)
            rate = 0x4u;
        else if ((all & 2u) != 0u)
            rate = 0x1u;
    }
    rate_out[id.xy] = rate;
    uint slot = rate == 0x5u ? 3u : (rate == 0x4u ? 1u : (rate == 0x1u ? 2u : 0u));
    uint was2;
    stats.InterlockedAdd(16 + 4 * slot, 1u, was2);
}
"#;

    /// Where the tiles' bits start in the stats buffer (after the frame's
    /// luminance sum and count, the mean it keeps, the frames analysed, and
    /// the tiles counted at 1x1, 2x1, 1x2 and 2x2).
    const BITS_AT: u64 = 32;
    const HEAPS: usize = 16;
    const VIEWS: u32 = 4;
    /// Frames analysed before a tile may be coarser (the mean settles).
    const WARMUP: u32 = 3;
    /// Frames an image is used for after the analysis that made it.
    const FRESH: u64 = 3;
    /// Analyses between the counts the log gets.
    const REPORT_EVERY: u64 = 1800;

    struct Settings {
        t: f32,
        quad: bool,
        radius: u32,
        lights: bool,
    }

    fn off(name: &str) -> bool {
        matches!(
            std::env::var(name).ok().as_deref().map(str::trim).map(str::to_ascii_lowercase).as_deref(),
            Some("0" | "off" | "false" | "no")
        )
    }

    fn settings() -> &'static Settings {
        static SETTINGS: OnceLock<Settings> = OnceLock::new();
        SETTINGS.get_or_init(|| {
            let t = std::env::var("CAIPI_VRS_ADAPTIVE_T")
                .ok()
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(0.025)
                .clamp(0.002, 0.2);
            let radius = std::env::var("CAIPI_VRS_ADAPTIVE_RADIUS")
                .ok()
                .and_then(|v| v.trim().parse::<u32>().ok())
                .unwrap_or(3)
                .clamp(1, 6);
            let quad = !off("CAIPI_VRS_ADAPTIVE_2X2");
            let lights = !off("CAIPI_VRS_ADAPTIVE_LIGHTS");
            tracing::info!(
                threshold = t,
                two_by_two = quad,
                radius,
                tiled_lights = lights,
                "VRS: Tier 2 shading rate image made each frame from the picture (CAIPI_VRS_TIER2=adaptive): \
                 G-buffer draws shade coarser only where the last frame was flat"
            );
            Settings { t, quad, radius, lights }
        })
    }

    /// Whether the tiled lights' draws use the image too.
    pub(crate) fn lights() -> bool {
        settings().lights
    }

    struct Pass {
        root: ID3D12RootSignature,
        tiles: ID3D12PipelineState,
        rate: ID3D12PipelineState,
    }
    // SAFETY: D3D12 objects are free-threaded.
    unsafe impl Send for Pass {}
    // SAFETY: as above.
    unsafe impl Sync for Pass {}

    static PASS: OnceLock<Option<Pass>> = OnceLock::new();

    fn pass(device: &ID3D12Device, tile: u32) -> Option<&'static Pass> {
        PASS.get_or_init(|| {
            let source = format!("#define CAIPI_VRS_ROOT \"{ROOT}\"\n#define CAIPI_VRS_TILE {tile}\n{SOURCE}");
            let compiled = crate::host::compile(&source, s!("caipi_vrs_tiles"), s!("cs_5_1"))
                .and_then(|tiles| Ok((tiles, crate::host::compile(&source, s!("caipi_vrs_rate"), s!("cs_5_1"))?)));
            let (tiles_code, rate_code) = match compiled {
                Ok(code) => code,
                Err(e) => {
                    tracing::warn!(error = %e, "VRS: the adaptive image's shaders did not compile; the G-buffer shades at 1x1");
                    return None;
                }
            };
            // SAFETY: bytecode with its root signature in it.
            let made = unsafe {
                device.CreateRootSignature::<ID3D12RootSignature>(0, &tiles_code).and_then(|root| {
                    let pso = |code: &[u8]| {
                        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                            pRootSignature: std::mem::transmute_copy(&root),
                            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                            ..Default::default()
                        };
                        device.CreateComputePipelineState::<ID3D12PipelineState>(&desc)
                    };
                    let tiles = pso(&tiles_code)?;
                    let rate = pso(&rate_code)?;
                    Ok(Pass { root, tiles, rate })
                })
            };
            match made {
                Ok(pass) => Some(pass),
                Err(e) => {
                    tracing::warn!(error = %e, "VRS: the adaptive image's pipelines were not made; the G-buffer shades at 1x1");
                    None
                }
            }
        })
        .as_ref()
    }

    /// The image and what goes with it, for one size of tiles.
    struct Made {
        tiles: [u32; 2],
        image: ID3D12Resource,
        stats: ID3D12Resource,
        stats_bytes: u64,
        readback: [ID3D12Resource; 2],
        mapped: [*const u32; 2],
    }
    // SAFETY: D3D12 resources are free-threaded; the mapped pointers are only
    // read, of buffers held here.
    unsafe impl Send for Made {}

    static MADE: Mutex<Option<Made>> = Mutex::new(None);
    /// Bumped when [`MADE`] is made again (another size).
    static GENERATION: AtomicU64 = AtomicU64::new(0);
    /// `crate::frame::current` at the last analysis recorded (0: none).
    static AT: AtomicU64 = AtomicU64::new(0);
    static ANALYSES: AtomicU64 = AtomicU64::new(0);
    static LAST_COUNTS: Mutex<[u32; 4]> = Mutex::new([0; 4]);

    struct Heaps(Vec<ID3D12DescriptorHeap>);
    // SAFETY: D3D12 descriptor heaps are free-threaded; handed out round-robin.
    unsafe impl Send for Heaps {}
    static HEAP_LIST: Mutex<Heaps> = Mutex::new(Heaps(Vec::new()));
    static NEXT_HEAP: AtomicUsize = AtomicUsize::new(0);

    fn acquire_heap(device: &ID3D12Device) -> Option<ID3D12DescriptorHeap> {
        let mut heaps = HEAP_LIST.lock().unwrap_or_else(|e| e.into_inner());
        while heaps.0.len() < HEAPS {
            // SAFETY: plain shader-visible CBV/SRV/UAV descriptor heap creation.
            let made = unsafe {
                device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: VIEWS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
            }
            .ok()?;
            heaps.0.push(made);
        }
        Some(heaps.0[NEXT_HEAP.fetch_add(1, Relaxed) % HEAPS].clone())
    }

    fn committed(
        device: &ID3D12Device,
        kind: D3D12_HEAP_TYPE,
        desc: &D3D12_RESOURCE_DESC,
        state: D3D12_RESOURCE_STATES,
    ) -> Option<ID3D12Resource> {
        let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain committed resource creation (zeroed memory).
        unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) }.ok()?;
        made
    }

    fn buffer_desc(bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
            ..Default::default()
        }
    }

    fn make(device: &ID3D12Device, tiles: [u32; 2]) -> Option<Made> {
        let image_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(tiles[0]),
            Height: tiles[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8_UINT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let image =
            committed(device, D3D12_HEAP_TYPE_DEFAULT, &image_desc, D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE)?;
        let stats_bytes = BITS_AT + 4 * u64::from(tiles[0]) * u64::from(tiles[1]);
        let stats = committed(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            &buffer_desc(stats_bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
            D3D12_RESOURCE_STATE_COMMON,
        )?;
        let readback = [0, 1].map(|_| {
            committed(device, D3D12_HEAP_TYPE_READBACK, &buffer_desc(256, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COPY_DEST)
        });
        let [Some(r0), Some(r1)] = readback else { return None };
        let map = |r: &ID3D12Resource| -> Option<*const u32> {
            let mut at: *mut c_void = std::ptr::null_mut();
            // SAFETY: a readback buffer of ours, mapped for its life.
            unsafe { r.Map(0, None, Some(&mut at)) }.ok()?;
            (!at.is_null()).then_some(at.cast_const().cast())
        };
        let mapped = [map(&r0)?, map(&r1)?];
        tracing::info!(tiles_x = tiles[0], tiles_y = tiles[1], "VRS: adaptive shading rate image made");
        Some(Made { tiles, image, stats, stats_bytes, readback: [r0, r1], mapped })
    }

    thread_local! {
        static SEEN: std::cell::RefCell<Option<([u32; 2], u64, ID3D12Resource)>> = const { std::cell::RefCell::new(None) };
    }

    /// The image for draws whose viewport makes `tiles` tiles: `None` if it
    /// is another size, or older than [`FRESH`] frames (the upscaler stopped,
    /// a menu), or not made yet.
    pub(crate) fn image(tiles: [u32; 2]) -> Option<ID3D12Resource> {
        let at = AT.load(Relaxed);
        if at == 0 || crate::frame::current().saturating_sub(at) > FRESH {
            return None;
        }
        let generation = GENERATION.load(Relaxed);
        SEEN.with(|seen| {
            if let Some((t, g, image)) = seen.borrow().as_ref()
                && *t == tiles
                && *g == generation
            {
                return Some(image.clone());
            }
            let image = MADE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .filter(|m| m.tiles == tiles)
                .map(|m| m.image.clone())?;
            *seen.borrow_mut() = Some((tiles, generation, image.clone()));
            Some(image)
        })
    }

    fn colour_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
        Some(match format {
            DXGI_FORMAT_R11G11B10_FLOAT => DXGI_FORMAT_R11G11B10_FLOAT,
            DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R32G32B32A32_TYPELESS | DXGI_FORMAT_R32G32B32A32_FLOAT => DXGI_FORMAT_R32G32B32A32_FLOAT,
            DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => {
                DXGI_FORMAT_R8G8B8A8_UNORM
            }
            DXGI_FORMAT_B8G8R8A8_TYPELESS | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => {
                DXGI_FORMAT_B8G8R8A8_UNORM
            }
            DXGI_FORMAT_R10G10B10A2_TYPELESS | DXGI_FORMAT_R10G10B10A2_UNORM => DXGI_FORMAT_R10G10B10A2_UNORM,
            _ => return None,
        })
    }

    fn vector_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
        Some(match format {
            DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => DXGI_FORMAT_R16G16_FLOAT,
            DXGI_FORMAT_R32G32_TYPELESS | DXGI_FORMAT_R32G32_FLOAT => DXGI_FORMAT_R32G32_FLOAT,
            DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R32G32B32A32_TYPELESS | DXGI_FORMAT_R32G32B32A32_FLOAT => DXGI_FORMAT_R32G32B32A32_FLOAT,
            _ => return None,
        })
    }

    /// A plain 2D texture a shader may read, its view format, and its size.
    fn readable(resource: *mut c_void, format: fn(DXGI_FORMAT) -> Option<DXGI_FORMAT>) -> Option<(ID3D12Resource, DXGI_FORMAT, [u32; 2])> {
        if resource.is_null() {
            return None;
        }
        // SAFETY: a live host resource the caller named; borrowed, then held.
        let texture = unsafe { ID3D12Resource::from_raw_borrowed(&resource) }?.clone();
        // SAFETY: a live D3D12 resource.
        let desc = unsafe { texture.GetDesc() };
        if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || desc.SampleDesc.Count != 1
            || desc.DepthOrArraySize != 1
            || desc.Width == 0
            || desc.Width > u64::from(u32::MAX)
            || desc.Height == 0
            || (desc.Flags & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE) != D3D12_RESOURCE_FLAG_NONE
        {
            return None;
        }
        let view = format(desc.Format)?;
        Some((texture, view, [desc.Width as u32, desc.Height]))
    }

    /// The tiles of a draw's target `area` pixels wide and high, as
    /// `super::tile_dims_for` gives them for its viewport.
    fn tiles_for(area: [u32; 2], tile: u32) -> Option<[u32; 2]> {
        let [w, h] = area;
        if w < 640 || h < 360 || w * 10 < h * 13 {
            return None;
        }
        Some([w.div_ceil(tile), h.div_ceil(tile)])
    }

    /// At the upscaler's dispatch in `list` (a direct list, before the
    /// upscaler is recorded): the image for the next frame's draws, from
    /// `colour` (`render` pixels of it) and the motion vectors `vectors`
    /// (`vector_area` pixels; `vectors_scale` takes them to pixels of theirs).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record(
        list: &crate::host::HostList,
        state: &mut crate::draw::State,
        colour: Option<*mut c_void>,
        vectors: Option<*mut c_void>,
        render: [u32; 2],
        vector_area: [u32; 2],
        vectors_scale: [f32; 2],
        reset: bool,
    ) {
        // (The native renderer's draws do not read the image this makes.)
        if super::tier2_mode() != super::Tier2Mode::Adaptive || crate::native::on() {
            return;
        }
        let Some(support) = super::support().filter(|s| s.tier >= 2 && matches!(s.tile, 8 | 16 | 32)) else {
            return;
        };
        // SAFETY: an open host list.
        if unsafe { list.list7.GetType() } != D3D12_COMMAND_LIST_TYPE_DIRECT {
            return;
        }
        let Some((colour, colour_view, colour_size)) = colour.and_then(|c| readable(c, colour_format)) else {
            return;
        };
        let area = [render[0].min(colour_size[0]), render[1].min(colour_size[1])];
        let Some(tiles) = tiles_for(area, support.tile) else { return };
        let Some(host) = crate::host::host() else { return };
        let device = &host.device;
        let settings = settings();
        let Some(pass) = pass(device, support.tile) else { return };
        let mut guard = MADE.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_none_or(|m| m.tiles != tiles) {
            let Some(made) = make(device, tiles) else { return };
            if let Some(old) = guard.replace(made) {
                crate::host::retire((old.image, old.stats, old.readback));
            }
            GENERATION.fetch_add(1, Relaxed);
        }
        let Some(made) = guard.as_ref() else { return };
        let Some(heap) = acquire_heap(device) else { return };
        let motion = vectors.and_then(|v| readable(v, vector_format));
        let scale = |s: f32| if s == 0.0 || !s.is_finite() { 1.0 } else { s };
        let (mv, mv_size) = match &motion {
            Some((_, _, size)) => {
                let seen = [vector_area[0].clamp(1, size[0]), vector_area[1].clamp(1, size[1])];
                let to_render = [area[0] as f32 / seen[0] as f32, area[1] as f32 / seen[1] as f32];
                ([scale(vectors_scale[0]) * to_render[0], scale(vectors_scale[1]) * to_render[1]], seen)
            }
            None => ([0.0, 0.0], [1, 1]),
        };
        let flags = u32::from(motion.is_some()) | u32::from(settings.quad) << 1 | u32::from(reset) << 2;
        let words: [u32; 16] = [
            area[0],
            area[1],
            tiles[0],
            tiles[1],
            mv[0].to_bits(),
            mv[1].to_bits(),
            mv_size[0],
            mv_size[1],
            settings.t.to_bits(),
            (settings.t / 3.0).to_bits(),
            (settings.t * 0.8).to_bits(),
            flags,
            settings.radius,
            WARMUP,
            0,
            0,
        ];
        let analyses = ANALYSES.fetch_add(1, Relaxed) + 1;
        let report = analyses % REPORT_EVERY == 0;
        crate::cardzones::own(list, "layer: adaptive VRS image");
        // SAFETY: an open direct host list; the colour and motion vectors are
        // where the title hands them to its upscaler (shader reads); the
        // image rests in SHADING_RATE_SOURCE, the stats buffer and readback
        // buffers are ours.
        unsafe {
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            let gpu = heap.GetGPUDescriptorHandleForHeapStart();
            let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + i * step };
            let srv = |format: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
            };
            device.CreateShaderResourceView(Some(&colour), Some(&srv(colour_view)), at(0));
            match &motion {
                Some((texture, view, _)) => device.CreateShaderResourceView(Some(texture), Some(&srv(*view)), at(1)),
                None => device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv(DXGI_FORMAT_R16G16_FLOAT)), at(1)),
            }
            let image_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R8_UINT,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
            };
            device.CreateUnorderedAccessView(Some(&made.image), None::<&ID3D12Resource>, Some(&image_uav), at(2));
            let stats_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: (made.stats_bytes / 4) as u32,
                        StructureByteStride: 0,
                        CounterOffsetInBytes: 0,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    },
                },
            };
            device.CreateUnorderedAccessView(Some(&made.stats), None::<&ID3D12Resource>, Some(&stats_uav), at(3));

            let [to_write, to_rest] = crate::barriers::shading_rate_around(&made.image);
            let start = Global { sync: [SYNC_ALL, SYNC_COMPUTE_SHADING], access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS] };
            let between = Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
            };
            crate::barriers::record(&list.list7, &[start], &[to_write]);
            let raw = &list.list;
            raw.SetDescriptorHeaps(&[Some(heap.clone())]);
            raw.SetComputeRootSignature(&pass.root);
            raw.SetPipelineState(&pass.tiles);
            raw.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            raw.SetComputeRootDescriptorTable(1, gpu);
            raw.Dispatch(tiles[0], tiles[1], 1);
            crate::barriers::record(&list.list7, &[between], &[]);
            raw.SetPipelineState(&pass.rate);
            raw.Dispatch(tiles[0].div_ceil(8), tiles[1].div_ceil(8), 1);
            if report {
                let to_copy = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_COPY], access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE] };
                crate::barriers::record(&list.list7, &[to_copy], &[to_rest]);
                let slot = ((analyses / REPORT_EVERY) % 2) as usize;
                raw.CopyBufferRegion(&made.readback[slot], 0, &made.stats, 16, 16);
                // The other slot was copied REPORT_EVERY analyses ago.
                let older = made.mapped[1 - slot];
                if analyses >= 2 * REPORT_EVERY {
                    let counts: [u32; 4] = std::array::from_fn(|i| older.add(i).read_volatile());
                    log_counts(counts);
                }
            } else {
                crate::barriers::record(&list.list7, &[], &[to_rest]);
            }
        }
        state.after_foreign(list);
        list.keep(&heap);
        list.keep(&made.image);
        list.keep(&made.stats);
        list.keep(&colour);
        if let Some((texture, _, _)) = &motion {
            list.keep(texture);
        }
        drop(guard);
        AT.store(crate::frame::current().max(1), Relaxed);
    }

    /// The share of tiles at each rate since the counts were last read.
    fn log_counts(counts: [u32; 4]) {
        let mut last = LAST_COUNTS.lock().unwrap_or_else(|e| e.into_inner());
        let window: [u32; 4] = std::array::from_fn(|i| counts[i].wrapping_sub(last[i]));
        *last = counts;
        let total: u64 = window.iter().map(|&c| u64::from(c)).sum();
        if total == 0 {
            return;
        }
        let pct = |c: u32| 100.0 * f64::from(c) / total as f64;
        tracing::info!(
            "VRS adaptive (CAIPI_VRS_TIER2=adaptive): tiles of the image {:.1}% at 1x1, {:.1}% at 2x1, {:.1}% at 1x2, {:.1}% at 2x2 ({:.1}% coarser)",
            pct(window[0]),
            pct(window[1]),
            pct(window[2]),
            pct(window[3]),
            100.0 - pct(window[0]),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_rates_follow_the_combiners_with_1x1_beside() {
        let word = |rate: u32, c0: u32, c1: u32| rate | c0 << 8 | c1 << 16;
        for c in [0, 3, 4] {
            assert_eq!(host_rate(word(0x5, c, 0), true), 0x5, "combiner 0: {c}");
            assert_eq!(host_rate(word(0xA, 0, c), true), 0xA, "combiner 1: {c}");
        }
        for c in [OVERRIDE, MIN] {
            assert_eq!(host_rate(word(0x5, c, 0), true), 0, "combiner 0: {c}");
            assert_eq!(host_rate(word(0x5, 3, c), true), 0, "combiner 1: {c}");
        }
        assert_eq!(host_rate(word(0x5, 5, 0), true), 0, "no such combiner");
        assert_eq!(host_rate(word(0x2, 0, 0), true), 0, "no such rate (1x4)");
        assert_eq!(host_rate(word(0x8, 0, 0), true), 0, "no such rate (4x1)");
        assert_eq!(host_rate(0, true), 0);
        assert_eq!(host_rate(word(0x6, 0, 0), false), 0x5);
        assert_eq!(host_rate(word(0x9, 0, 0), false), 0x5);
        assert_eq!(host_rate(word(0xA, 0, 0), false), 0x5);
        assert_eq!(host_rate(word(0x4, 0, 0), false), 0x4);
        assert_eq!(host_rate(word(0x1, 0, 0), false), 0x1);
    }

    #[test]
    fn words_are_described() {
        assert_eq!(described(0x5 | 3 << 8), "2x2 (maximum, pass-through) -> 2x2");
        assert_eq!(described(0xA | 1 << 16), "4x4 (pass-through, override) -> 1x1");
    }
}
