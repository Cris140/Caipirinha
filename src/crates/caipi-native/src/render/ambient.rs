// Ported from Darner (TrustNo1, git.gtahub.st/TrustNo1/Darner, GPL-3.0-or-later) and AURA
// (nogueiraaaabb/aura, GPL-3.0-or-later), adapted to `caipi-native` Soft RT mode (GTX 16xx /
// non-DXR 1.1 GPUs).
//! Screen-space indirect lighting stand-in for Soft RT mode (`super::soft_rt::on()`).
//!
//! When hardware ray tracing is unavailable (e.g. GTX 1650/1660 without DXR 1.1), the title's
//! BVH walks answer misses (and occluded hit for `CS_IrradianceCache_ShadowTrace_WithFar`).
//! Without this stand-in:
//! - Indoor rooms have pitch-black diffuse GI (`Role::Resolve`).
//! - Volumetric fog / indoor air picks up bright sky light (`Role::Air`, `Role::Alpha`).
//! - Reflection misses paint bright blue sky onto indoor floors and tunnels (`Role::Miss`).
//!
//! This module estimates directional first-order spherical-harmonic indirect light from the
//! previous frame's visible surface radiance (`Role::Radiance`, 64x36 cells -> 160x90 points)
//! and injects it right after `Resolve`, caps `Air`/`Alpha`, and optionally skips/replaces
//! opaque `Miss` sky-leaks.
//!
//! On DXR 1.1 GPUs (`!soft_rt::on()`), this module is completely inert (zero allocations,
//! zero shader compilations, zero dispatches).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{PCSTR, s};

use super::relay::List;

/// Compute program roles tracked by the lighting stand-in.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    Resolve = 1,
    Radiance = 2,
    Air = 3,
    Alpha = 4,
    Miss = 5,
}

impl Role {
    #[inline]
    pub(crate) fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Resolve),
            2 => Some(Self::Radiance),
            3 => Some(Self::Air),
            4 => Some(Self::Alpha),
            5 => Some(Self::Miss),
            _ => None,
        }
    }
}

/// Rolling-hash text matcher (matching Darner/AURA `program_text.rs`, no game strings in repo).
const BASE: u64 = 0x0000_0100_0000_01B3;

#[derive(Clone, Copy)]
struct Text {
    len: usize,
    hash: u64,
}

impl Text {
    const fn new(len: usize, hash: u64) -> Self {
        Self { len, hash }
    }

    fn is_in(self, bytes: &[u8]) -> bool {
        self.any_at(bytes, |_| true)
    }

    fn any_at(self, bytes: &[u8], mut at: impl FnMut(usize) -> bool) -> bool {
        let n = self.len;
        if n == 0 || bytes.len() < n {
            return false;
        }
        let top = (1..n).fold(1u64, |p, _| p.wrapping_mul(BASE));
        let mut h = bytes[..n].iter().fold(0u64, |acc, &b| acc.wrapping_mul(BASE).wrapping_add(u64::from(b)));
        if h == self.hash && at(0) {
            return true;
        }
        for i in n..bytes.len() {
            h = h
                .wrapping_sub(u64::from(bytes[i - n]).wrapping_mul(top))
                .wrapping_mul(BASE)
                .wrapping_add(u64::from(bytes[i]));
            if h == self.hash && at(i + 1 - n) {
                return true;
            }
        }
        false
    }
}

const T_RESOLVE: Text = Text::new(31, 0xF917_60D0_9E1B_E54D);
const T_RADIANCE: Text = Text::new(27, 0xBA1F_7BE3_9D9E_F11E);
const T_AIR: Text = Text::new(41, 0x679A_F7A2_C0C9_AF57);
const T_ALPHA: Text = Text::new(21, 0x7CB4_4D95_99AE_83ED);
const T_MISS: Text = Text::new(11, 0x3342_8CD1_26A0_2D00);

fn detect_role(container: &[u8]) -> Option<Role> {
    if T_RESOLVE.is_in(container) {
        Some(Role::Resolve)
    } else if T_RADIANCE.is_in(container) {
        Some(Role::Radiance)
    } else if T_AIR.is_in(container) {
        Some(Role::Air)
    } else if alpha() > 0.0 && T_ALPHA.is_in(container) {
        Some(Role::Alpha)
    } else if is_miss(container) {
        Some(Role::Miss)
    } else {
        None
    }
}

fn is_miss(container: &[u8]) -> bool {
    let n = T_MISS.len;
    T_MISS.any_at(container, |at| {
        container
            .get(at + n..at + n + 9)
            .is_some_and(|w| w[..8].iter().all(u8::is_ascii_hexdigit) && w[8] == b'_')
    })
}

/// Root table `(slot, entry)` locations in `caipi-native` (entry = console dword offset / 8).
pub(crate) const LIGHT: (u8, u32) = (1, 22);      // (1, 176 dwords)
pub(crate) const DEPTH: (u8, u32) = (0, 58);      // (0, 464 dwords)
pub(crate) const RADIANCE: (u8, u32) = (1, 2);    // (1, 16 dwords)
pub(crate) const AIR: (u8, u32) = (1, 4);         // (1, 32 dwords)
pub(crate) const ALPHA: (u8, u32) = (1, 3);       // (1, 24 dwords)
pub(crate) const MISS_OPAQUE: u32 = 0;

static ROLES: OnceLock<RwLock<HashMap<u64, u8>>> = OnceLock::new();

fn role_map() -> &'static RwLock<HashMap<u64, u8>> {
    ROLES.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Inspects a compute shader's console DXBC once (in Soft RT mode) and records its ambient role.
pub(crate) fn register(hash: u64, console_dxbc: &[u8]) {
    if !super::soft_rt::on() {
        return;
    }
    if role_map().read().unwrap_or_else(|e| e.into_inner()).contains_key(&hash) {
        return;
    }
    let role = detect_role(console_dxbc).map_or(0u8, |r| r as u8);
    if role != 0 {
        tracing::info!(
            hash = %format!("{hash:016x}"),
            role = ?Role::from_u8(role),
            "PC renderer (Soft RT): identified lighting stand-in program"
        );
    }
    role_map().write().unwrap_or_else(|e| e.into_inner()).insert(hash, role);
}

/// Returns the recorded ambient role (`0` = none, `1..=5` = [`Role`]) for a compute hash.
pub(crate) fn role_of(hash: Option<u64>) -> u8 {
    if !super::soft_rt::on() {
        return 0;
    }
    let Some(h) = hash else { return 0 };
    role_map().read().unwrap_or_else(|e| e.into_inner()).get(&h).copied().unwrap_or(0)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Setting {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse_setting(raw: &str) -> Setting {
    let raw = raw.trim();
    let num = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
    match raw.strip_prefix("constant:") {
        Some(level) => num(level).map_or(Setting::Off, Setting::Constant),
        None => num(raw).map_or(Setting::Off, Setting::Estimate),
    }
}

fn setting() -> Setting {
    static SET: OnceLock<Setting> = OnceLock::new();
    *SET.get_or_init(|| parse_setting(&std::env::var("CAIPI_AMBIENT").unwrap_or_else(|_| "0.8".to_owned())))
}

fn air() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        std::env::var("CAIPI_AMBIENT_AIR")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(1.0)
    })
}

fn alpha() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        std::env::var("CAIPI_AMBIENT_ALPHA")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(1.0)
    })
}

fn floor() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        std::env::var("CAIPI_AMBIENT_FLOOR")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.03)
    })
}

fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| {
        let mut s = [1.0, 0.6];
        if let Ok(raw) = std::env::var("CAIPI_AMBIENT_SHADE") {
            for (to, v) in s.iter_mut().zip(raw.split(',')) {
                if let Ok(n) = v.trim().parse::<f32>()
                    && n.is_finite()
                {
                    *to = n;
                }
            }
        }
        s
    })
}

/// Whether the opaque reflections' sky-miss pass should be skipped in Soft RT mode
/// (prevents blinding blue sky leaking onto indoor floors and tunnels).
pub(crate) fn skip_opaque_sky_miss() -> bool {
    if !super::soft_rt::on() || setting() == Setting::Off {
        return false;
    }
    static KEEP: OnceLock<bool> = OnceLock::new();
    let keep = *KEEP.get_or_init(|| std::env::var("CAIPI_RAYMISS_KEEP").is_ok_and(|v| v.trim() == "1"));
    !keep
}

pub(crate) fn enabled() -> bool {
    super::soft_rt::on() && setting() != Setting::Off
}

/// Views and dimensions for a stand-in pass.
pub(crate) struct Views {
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) depth: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
    pub(crate) depth_size: [u32; 2],
}

const WORDS: usize = 16;
const CELLS: u64 = 64 * 36;
const CELL_BYTES: u64 = (2 * CELLS + 1 + 25 * CELLS + 1) * 16;
const POINT_BYTES: u64 = (160 * 90 * 3 + 1) * 16;

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=16, b0), DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2)"
#define CX 64
#define CY 36
#define CELLS (CX * CY)
#define PX 160
#define PY 90
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; float once;
    uint chroma_scrub;
    float least;
    float sky_share; float lowest;
};
Texture2D<float> depth : register(t0);
#define SHARES (2 * CELLS + 1)
#define OUTDOORS (SHARES + 25 * CELLS)
RWStructuredBuffer<float4> cells : register(u1);
RWStructuredBuffer<float4> points : register(u2);
#define POINTS_READY (PX * PY * 3)
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);
static const float MEAN_SHARE = 0.2;

float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(CX, CY));
        float3 c = max(radiance[p], 0.0);
        c = any(isnan(c)) || any(isinf(c)) ? 0.0 : c;
        c /= max(1.0, dot(c, LUMA) / 20.0);
        sum += c;
    }
    cells[at.y * CX + at.x] = float4(sum / 25.0, 1.0);
}
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void mean() {
    float3 sum = 0;
    for (uint i = 0; i < CELLS; i++) sum += cells[i].rgb;
    float4 was = cells[CELLS];
    float3 now = sum / CELLS;
    cells[CELLS] = float4(was.a > 0.0 ? lerp(was.rgb, now, follow) : now, 1.0);
    float3 distant = 0;
    uint n = 0;
    for (uint k = 0; k < CELLS; k++) {
        if (cells[CELLS + 1 + k].z > 40.0 && any(cells[k].rgb > 0.0)) { distant += cells[k].rgb; n++; }
    }
    if (n >= CELLS / 50) {
        float4 before = cells[OUTDOORS];
        cells[OUTDOORS] = float4(before.a > 0.0 ? lerp(before.rgb, distant / n, follow) : distant / n, 1.0);
    }
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(CX, CY)), size);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, p.z * p.z);
}
#endif

#ifdef GATHER
[RootSignature(RS)]
[numthreads(8, 2, 1)]
void gather(uint3 at : SV_DispatchThreadID) {
    if (cells[CELLS].a == 0.0) return;
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(PX, PY)), size);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    for (uint i = 0; i < CELLS; i++) {
        float4 c = cells[CELLS + 1 + i];
        float3 L = cells[i].rgb;
        float3 d = c.xyz - p;
        float dd = dot(d, d);
        float w = c.w / (dd + r2);
        float3 dir = d / sqrt(dd + 0.25 * r2);
        whole += w;
        toward += w * dir;
        light += w * L;
        red += w * L.r * dir;
        green += w * L.g * dir;
        blue += w * L.b * dir;
    }
    whole = max(whole, 1e-6);
    light /= whole;
    toward /= whole;
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = float4(red / whole - light.r * toward, light.r);
    points[at0 + 1] = float4(green / whole - light.g * toward, light.g);
    points[at0 + 2] = float4(blue / whole - light.b * toward, light.b);
    if (at0 == 0) points[POINTS_READY] = float4(1, 0, 0, 0);
}
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
    float4 room = cells[CELLS];
    if (room.a == 0.0) return;
    uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    uint at0 = (q.y * PX + q.x) * 3;
    float3 seen_there = room.rgb;
    if (points[POINTS_READY].x > 0.0) {
        seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
    }
    float far = float(at.z) / float(d);
    float cap = air * lerp(dot(room.rgb, LUMA), dot(seen_there, LUMA), far);
    float3 c = scattered[at];
    float has = dot(c, LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#ifdef RAISE
RWTexture2D<uint> light : register(u0);
float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    float open = 1.0;
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    if (strength > 0.0 && px >= 1.5 && c.z < 400.0) {
        float sum = 0.0;
        const int N = 12;
        for (int i = 0; i < N; i++) {
            float a = i * 2.399963 + noise * 6.2831853;
            float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
            float3 v = seen(p + int2(round(o)), size) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * c.z - 0.005;
            sum += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
        }
        open = saturate(1.0 - strength * 2.0 * sum / N);
    }
    float3 found;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
        light[p] = pack(found);
        return;
    }
    if (cells[CELLS].a == 0.0 || points[POINTS_READY].x == 0.0) return;
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    found = all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;
    found = clamp(found, 0.2 * all, 2.5 * all);
    found = lerp(found, cells[CELLS].rgb, MEAN_SHARE) * level * open;
    found = max(found, max(cells[OUTDOORS].rgb * sky_share, lowest) * open);
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    float3 was = unpack(light[p]);
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
    if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
    float top = max(dot(found, LUMA) * most, 1e-6);
    float has = dot(was, LUMA);
    was *= min(1.0, top / max(has, 1e-6));
    float3 now = max(was, found * least);
    light[p] = pack(now);
}
#endif
"#;

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    air: ID3D12PipelineState,
    cells: ID3D12Resource,
    points: ID3D12Resource,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn compile_hlsl(source: &str, entry: PCSTR) -> Result<Vec<u8>, String> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: source and entry are valid for the duration of the call.
    let res = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            s!("caipi_ambient"),
            None,
            None,
            entry,
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = res {
        let msg = errors
            .map(|b| unsafe {
                String::from_utf8_lossy(std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize())).into_owned()
            })
            .unwrap_or_default();
        return Err(format!("{e}: {msg}"));
    }
    let blob = code.ok_or_else(|| "D3DCompile returned no bytecode".to_owned())?;
    // SAFETY: valid blob pointer and size.
    Ok(unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) }.to_vec())
}

fn uav_buffer(device: &ID3D12Device, bytes: u64) -> Result<ID3D12Resource, String> {
    let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: plain committed buffer creation.
    unsafe {
        device
            .CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut res)
            .map_err(|e| format!("ambient UAV buffer ({bytes} bytes): {e}"))?;
    }
    res.ok_or_else(|| "ambient UAV buffer returned null".to_owned())
}

fn build(device: &ID3D12Device) -> Result<Pass, String> {
    let mut root: Option<ID3D12RootSignature> = None;
    let mut make_pso = |part: &str, entry: PCSTR| -> Result<ID3D12PipelineState, String> {
        let src = format!("#define {part}\n{SOURCE}");
        let code = compile_hlsl(&src, entry)?;
        // SAFETY: root signature is embedded in shader bytecode; desc lives for the call.
        unsafe {
            if root.is_none() {
                root = Some(
                    device
                        .CreateRootSignature(0, &code)
                        .map_err(|e| format!("ambient root signature: {e}"))?,
                );
            }
            let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(root.clone()),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let made = device.CreateComputePipelineState(&desc);
            std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
            made.map_err(|e| format!("ambient PSO ({part}): {e}"))
        }
    };
    let keep = make_pso("KEEP", s!("keep"))?;
    let mean = make_pso("KEEP", s!("mean"))?;
    let place = make_pso("PLACE", s!("place"))?;
    let gather = make_pso("GATHER", s!("gather"))?;
    let raise = make_pso("RAISE", s!("raise"))?;
    let air = make_pso("AIR", s!("clear_air"))?;
    let cells = uav_buffer(device, CELL_BYTES)?;
    let points = uav_buffer(device, POINT_BYTES)?;
    Ok(Pass {
        root: root.ok_or_else(|| "ambient root signature missing".to_owned())?,
        keep,
        mean,
        place,
        gather,
        raise,
        air,
        cells,
        points,
    })
}

static PASS: OnceLock<Option<Pass>> = OnceLock::new();

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    PASS.get_or_init(|| match build(device) {
        Ok(p) => {
            tracing::info!("PC renderer (Soft RT): indirect lighting stand-in pipelines ready");
            Some(p)
        }
        Err(why) => {
            tracing::warn!(why, "PC renderer (Soft RT): failed to initialize indirect lighting stand-in");
            None
        }
    })
    .as_ref()
}

fn uav_barrier(list: &ID3D12GraphicsCommandList7) {
    let g = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS(D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0 | D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0),
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &g },
    };
    // SAFETY: open command list; barrier lives for the call.
    unsafe { list.Barrier(&[group]) };
}

/// Runs the stand-in compute pass(es) immediately after the title's `role` dispatch.
/// Returns `true` if the command list's compute root signature/PSO were modified.
pub(crate) fn after(device: &ID3D12Device, list: &List, role: Role, views: &Views) -> bool {
    if !enabled() || role == Role::Miss {
        return false;
    }
    let (level, constant) = match setting() {
        Setting::Off => return false,
        Setting::Estimate(v) => (v, 0.0f32),
        Setting::Constant(v) => (0.0f32, v),
    };
    if role == Role::Air && (constant > 0.0 || air() == 0.0) {
        return false;
    }
    if role == Role::Alpha && (constant > 0.0 || alpha() == 0.0) {
        return false;
    }
    let Some(pass) = pass(device) else {
        return false;
    };
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut n = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *n < 5 {
            *n += 1;
            tracing::info!(?role, size = ?views.size, depth_size = ?views.depth_size, level, "PC renderer (Soft RT): running indirect lighting stand-in");
        }
    }
    let [strength, radius] = shade();
    let mut words = [0u32; WORDS];
    for (to, v) in words.iter_mut().zip([level, constant, strength, radius, 0.1f32, 0.45f32]) {
        *to = v.to_bits();
    }
    words[6] = views.depth_size[0];
    words[7] = views.depth_size[1];
    words[8] = 0.04f32.to_bits(); // follow
    words[9] = 1.0f32.to_bits();  // most (Soft RT bound)
    words[10] = if role == Role::Alpha { alpha() } else { air() }.to_bits();
    words[11] = 0.0f32.to_bits(); // once
    words[12] = 0;                // chroma_scrub
    words[13] = 1.0f32.to_bits(); // least
    words[14] = 0.0f32.to_bits(); // sky_share (no voxel grid)
    words[15] = floor().to_bits(); // lowest
    let size = views.size;
    let slices = views.slices.max(1);
    let image = views.image;
    let depth = views.depth;
    list.drained(|l| unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, depth);
        l.SetComputeRootDescriptorTable(2, image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x: u32, y: u32, z: u32| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            uav_barrier(l);
        };
        match role {
            Role::Radiance => {
                run(&pass.keep, 8, 9, 1);
                run(&pass.mean, 1, 1, 1);
            }
            Role::Air | Role::Alpha => {
                run(&pass.air, size[0].div_ceil(8), size[1].div_ceil(8), slices.div_ceil(2));
            }
            Role::Resolve => {
                if constant == 0.0 {
                    run(&pass.place, 8, 9, 1);
                    run(&pass.gather, 20, 45, 1);
                }
                run(&pass.raise, size[0].div_ceil(8), size[1].div_ceil(8), 1);
            }
            Role::Miss => {}
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_ambient_passes_compile_with_fxc() {
        for (part, entry) in [
            ("KEEP", s!("keep")),
            ("KEEP", s!("mean")),
            ("PLACE", s!("place")),
            ("GATHER", s!("gather")),
            ("RAISE", s!("raise")),
            ("AIR", s!("clear_air")),
        ] {
            let src = format!("#define {part}\n{SOURCE}");
            let code = compile_hlsl(&src, entry).unwrap_or_else(|e| panic!("failed {part}: {e}"));
            assert!(code.starts_with(b"DXBC"), "{part} did not produce DXBC");
        }
    }

    #[test]
    fn parses_ambient_setting() {
        assert_eq!(parse_setting("0"), Setting::Off);
        assert_eq!(parse_setting("off"), Setting::Off);
        assert_eq!(parse_setting("0.8"), Setting::Estimate(0.8));
        assert_eq!(parse_setting("constant:0.15"), Setting::Constant(0.15));
    }
}
