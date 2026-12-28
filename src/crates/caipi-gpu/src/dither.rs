//! TEST (opt-in, live): a filter of the title's temporal dither before DLSS.
//!
//! The title draws thin wires, leaves and hair as a screen-door dither its
//! own TAA resolves; DLSS keeps part of the pattern as jaggies. This pass
//! finds the dither by the depth (along an axis, at least four pixels in a
//! row whose depth alternates between two surfaces) and blurs the colour
//! there with [1, 2, 1] / 4 along each axis it was found on, into a texture
//! of ours that DLSS then takes as its colour. Elsewhere the colour is
//! copied as it is.
//!
//! Controlled by `dlss-filtro.txt` beside `caipi.exe`, read again every few
//! dispatches: the first word of the first line that is not a comment,
//! `off` (or no file), `on`, `leve` or `mascara` (flagged pixels painted
//! magenta), and an optional threshold after it (`on 0.005`). A change of
//! mode restarts DLSS's history once.
//!
//! The live controls are for `CAIPI_DITHER_DEBUG` (off) only: with it the two
//! files are read again every 20 evaluations and the quad masks are counted
//! (a shared counter the translators bump). Without it each file is read
//! once, at the first evaluation (where the first read always was), and
//! nothing is counted: the same modes, the same picture, no file reads or
//! shared counters in play. A file edited during a run is then seen at the
//! next run.
//!
//! With `CAIPI_GPU_PACK` ([`record_clean`]) the same thread also cleans the
//! filtered colour and the motion vectors of what is not finite
//! (`crate::dlss` `sanitize`), which else is a pass of its own that reads
//! this one's output only to write it again.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::barriers::{ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS, LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS};
use crate::host::HostList;

/// Views in our heap, used as a ring of [`SLOT`] a pass: colour, depth, motion vectors; ours, the
/// clean vectors (the two of the vectors only with [`record_clean`]).
const VIEWS: u32 = 32 * SLOT;
const SLOT: u32 = 5;
/// Where the outputs begin in it.
const OURS: u32 = 3;
const FIRST: [u32; 6] = [0; 6];
const GROUP: u32 = 8;

static GIVEN_UP: OnceLock<String> = OnceLock::new();
static PASSES: AtomicU64 = AtomicU64::new(0);

fn give_up(why: String) {
    if GIVEN_UP.set(why.clone()).is_ok() {
        tracing::warn!("dither filter (test): given up for the run; DLSS takes the title's colour: {why}");
    }
}

/// The mode asked for: 0 off, 1 the filter, 2 the mask shown; and the
/// threshold.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Mode {
    pub(crate) kind: u32,
    pub(crate) eps: f32,
}

const OFF: Mode = Mode { kind: 0, eps: 0.003 };

static MODE: Mutex<Mode> = Mutex::new(OFF);
static POLLS: AtomicU64 = AtomicU64::new(0);

/// `CAIPI_DITHER_DEBUG` (a switch, off): the files read again every 20
/// evaluations and the quad masks counted; off, read once.
fn debug() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| caipi_core::switch::on("CAIPI_DITHER_DEBUG"))
}

fn read_mode() -> Mode {
    let Some(path) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("dlss-filtro.txt"))) else {
        return OFF;
    };
    let Ok(text) = std::fs::read_to_string(path) else { return OFF };
    let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')) else { return OFF };
    let mut words = line.split_whitespace();
    let word = words.next().unwrap_or("").to_lowercase();
    let (kind, eps) = match word.as_str() {
        "on" | "ligado" => (1, 0.003),
        "leve" => (1, 0.01),
        "mascara" | "máscara" => (2, 0.003),
        _ => (0, 0.003),
    };
    let eps = words.next().and_then(|w| w.replace(',', ".").parse::<f32>().ok()).filter(|e| *e > 0.0).unwrap_or(eps);
    Mode { kind, eps }
}

/// TEST: what is done with the title's quad sample mask (`crate::draw`
/// `quad_class_of`), from `pontilhado-teste.txt` beside `caipi.exe`: 0
/// `normal`, 1 `inteiro` (a draw with some pixels of the quad is drawn
/// whole), 2 `metade` (whole with two or more of the four, else not at
/// all), 3 `fixo` (the same number of pixels, always the same ones).
static QUAD_MODE: AtomicU32 = AtomicU32::new(u32::MAX);
/// Quad masks set, by the pixels they enable (bit i: pixel i of the quad).
static QUAD_SEEN: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];

pub(crate) fn quad_mode() -> u32 {
    let mode = QUAD_MODE.load(Relaxed);
    if mode != u32::MAX {
        return mode;
    }
    let read = read_quad_mode();
    if QUAD_MODE.compare_exchange(u32::MAX, read, Relaxed, Relaxed).is_ok() && read != 0 {
        tracing::info!(
            mode = ["normal", "inteiro", "metade", "fixo"][read as usize],
            "quad dither: pontilhado-teste.txt loaded on first use"
        );
    }
    QUAD_MODE.load(Relaxed)
}

pub(crate) fn quad_seen(mask: u64) {
    if !debug() {
        return;
    }
    let pixels = (0..4).fold(0usize, |b, i| b | usize::from((mask >> (16 * i)) & 0xffff != 0) << i);
    QUAD_SEEN[pixels].fetch_add(1, Relaxed);
}

fn read_quad_mode() -> u32 {
    let Some(path) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("pontilhado-teste.txt"))) else {
        return 0;
    };
    let Ok(text) = std::fs::read_to_string(path) else { return 0 };
    let word = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).unwrap_or("").to_lowercase();
    match word.split_whitespace().next().unwrap_or("") {
        "inteiro" => 1,
        "metade" => 2,
        "fixo" => 3,
        _ => 0,
    }
}

fn poll_quad(polls: u64) -> bool {
    let read = read_quad_mode();
    let raw_old = QUAD_MODE.swap(read, Relaxed);
    let old = if raw_old == u32::MAX { 0 } else { raw_old };
    if old != read {
        tracing::info!(
            mode = ["normal", "inteiro", "metade", "fixo"][read as usize],
            "quad dither test: mode changed"
        );
    }
    if debug() && polls % 300 == 0 {
        let counts: Vec<String> = QUAD_SEEN
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let n = c.swap(0, Relaxed);
                (n != 0).then(|| format!("{i:04b}:{n}"))
            })
            .collect();
        tracing::info!(
            mode = ["normal", "inteiro", "metade", "fixo"][QUAD_MODE.load(Relaxed) as usize],
            "quad dither test: quad masks set over the last 300 dispatches, by pixels enabled (bit 0 = x even y even): {}",
            counts.join(" ")
        );
    }
    old != read
}

/// The mode for this dispatch, read again every 20 with `CAIPI_DITHER_DEBUG`
/// (else once, at the first); and whether it changed (DLSS's history is
/// restarted then).
pub(crate) fn poll() -> (Mode, bool) {
    if !debug() {
        static ONCE: OnceLock<Mode> = OnceLock::new();
        let mut changed = false;
        let mode = *ONCE.get_or_init(|| {
            // As the first poll with the live controls: both files read,
            // a change from the start's modes restarts the history.
            let quad_changed = poll_quad(0);
            let read = read_mode();
            changed = quad_changed || read != OFF;
            tracing::info!(
                filter = match read.kind {
                    1 => "filter",
                    2 => "mask shown",
                    _ => "off",
                },
                threshold = read.eps,
                quad = ["normal", "inteiro", "metade", "fixo"][QUAD_MODE.load(Relaxed) as usize],
                "dither tests: dlss-filtro.txt and pontilhado-teste.txt read once (CAIPI_DITHER_DEBUG off: no reading again, no counts)"
            );
            read
        });
        return (mode, changed);
    }
    let mut mode = MODE.lock().unwrap_or_else(|e| e.into_inner());
    let polls = POLLS.fetch_add(1, Relaxed);
    if polls % 20 != 0 {
        return (*mode, false);
    }
    let quad_changed = poll_quad(polls);
    let read = read_mode();
    if read == *mode {
        return (read, quad_changed);
    }
    tracing::info!(
        mode = match read.kind {
            1 => "filter",
            2 => "mask shown",
            _ => "off",
        },
        threshold = read.eps,
        "dither filter (test): mode changed; DLSS's history restarted"
    );
    *mode = read;
    (read, true)
}

const SHADER: &str = r#"
cbuffer C : register(b0) { uint W; uint H; float Eps; uint Mode; };
Texture2D<float4> Colour : register(t0);
Texture2D<float> Depth : register(t1);
RWTexture2D<float4> Out : register(u0);
#ifdef CLEAN
Texture2D<float4> Vectors : register(t2);
RWTexture2D<float4> OutVectors : register(u1);
// As `dlss/sanitize.rs`: what is not finite is 0, and a colour below 0.
float Finite(float v) { return isfinite(v) ? v : 0.0; }
float4 Finite4(float4 v) { return float4(Finite(v.x), Finite(v.y), Finite(v.z), Finite(v.w)); }
#endif

int2 Clamp(int2 p) { return clamp(p, int2(0, 0), int2(int(W) - 1, int(H) - 1)); }
float D(int2 p) { return Depth.Load(int3(Clamp(p), 0)); }
float4 C4(int2 p) { return Colour.Load(int3(Clamp(p), 0)); }

// Whether pixel p lies in (or one pixel beside) a run of four or more
// pixels along dir whose depth alternates between surfaces.
bool Flag(int2 p, int2 dir) {
    float d[10];
    [unroll] for (int i = 0; i < 10; i++) d[i] = D(p + dir * (i - 4));
    int s[8];
    [unroll] for (int k = 0; k < 8; k++) {
        float prev = d[k], cur = d[k + 1], nxt = d[k + 2];
        float dd = cur - 0.5 * (prev + nxt);
        float sc = max(max(cur, prev), max(nxt, 1e-6));
        s[k] = abs(dd) / sc > Eps ? (dd > 0 ? 1 : -1) : 0;
    }
    bool alt[7];
    [unroll] for (int a = 0; a < 7; a++) alt[a] = s[a] != 0 && s[a + 1] == -s[a];
    bool f = false;
    [unroll] for (int k2 = 2; k2 <= 5; k2++) f = f || (alt[k2] && alt[k2 - 1] && (alt[k2 - 2] || alt[k2 + 1]));
    return f;
}

float4 Hx(int2 p, bool fx) {
    float4 c = C4(p);
    float4 h = 0.25 * C4(p - int2(1, 0)) + 0.5 * c + 0.25 * C4(p + int2(1, 0));
    return fx ? h : c;
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= W || id.y >= H) return;
    int2 p = int2(id.xy);
    float4 c = C4(p);
    bool fx = Flag(p, int2(1, 0));
    bool fy = Flag(p, int2(0, 1));
    float4 r;
    if (fy) {
        bool fu = Flag(p - int2(0, 1), int2(1, 0));
        bool fd = Flag(p + int2(0, 1), int2(1, 0));
        r = 0.25 * Hx(p - int2(0, 1), fu) + 0.5 * Hx(p, fx) + 0.25 * Hx(p + int2(0, 1), fd);
    } else {
        r = Hx(p, fx);
    }
    if (Mode == 2 && (fx || fy)) {
        float l = max(dot(c.rgb, float3(0.2126, 0.7152, 0.0722)) * 2.0, 0.25);
        r = float4(l, 0, l, 0);
    }
    r.a = c.a;
#ifdef CLEAN
    r = max(Finite4(r), 0.0);
    OutVectors[id.xy] = Finite4(Vectors.Load(int3(p, 0)));
#endif
    Out[id.xy] = r;
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct Constants {
    width: u32,
    height: u32,
    eps: f32,
    mode: u32,
}
const CONSTANTS: u32 = (size_of::<Constants>() / 4) as u32;

struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    pipeline: OnceLock<Option<ID3D12PipelineState>>,
    /// The one that cleans too; none where it could not be made (the passes stay two).
    clean: OnceLock<Option<ID3D12PipelineState>>,
    ours: Mutex<Option<ID3D12Resource>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| Pass::new(device).map_err(|e| give_up(format!("its heap or root signature ({e})"))).ok())
        .as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // t0 to t2, then u0 and u1.
        let ranges = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: OURS,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: SLOT - OURS,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: OURS,
            },
        ];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: the description points at the live parameters and ranges;
        // the blob's bytes are used before it is dropped; plain creation.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                pipeline: OnceLock::new(),
                clean: OnceLock::new(),
                ours: Mutex::new(None),
            })
        }
    }

    fn pipeline(&self, device: &ID3D12Device) -> Option<&ID3D12PipelineState> {
        self.pipeline.get_or_init(|| self.make(device, SHADER).map_err(|e| give_up(format!("its pipeline ({e})"))).ok()).as_ref()
    }

    fn clean_pipeline(&self, device: &ID3D12Device) -> Option<&ID3D12PipelineState> {
        let made = || {
            let made = self.make(device, &format!("#define CLEAN\n{SHADER}"));
            made.map_err(|e| tracing::warn!(error = %e, "dither filter: no pipeline that cleans DLSS's inputs too; two passes")).ok()
        };
        self.clean.get_or_init(made).as_ref()
    }

    fn make(&self, device: &ID3D12Device, shader: &str) -> windows::core::Result<ID3D12PipelineState> {
        use windows::core::s;
        let code = crate::host::compile(shader, s!("main"), s!("cs_5_1"))?;
        // SAFETY: the description points at the live code and root
        // signature through the call.
        unsafe {
            device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })
        }
    }

    /// Our texture for a colour of `desc` read as `format`: the one there is
    /// if it fits, else a new one in the common layout.
    fn ours(&self, device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC, format: DXGI_FORMAT) -> Option<ID3D12Resource> {
        let mut ours = self.ours.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = ours.as_ref() {
            // SAFETY: a live resource.
            let d = unsafe { c.GetDesc() };
            if (d.Width, d.Height, d.Format) == (desc.Width, desc.Height, format) {
                return Some(c.clone());
            }
        }
        if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.DepthOrArraySize != 1 || desc.SampleDesc.Count != 1 {
            give_up(format!("the colour is no plain 2D texture ({desc:?})"));
            return None;
        }
        if !usable(device, format) {
            give_up(format!("the colour's format {} cannot be sampled and stored by shaders here", format.0));
            return None;
        }
        let made_desc = D3D12_RESOURCE_DESC {
            Format: format,
            MipLevels: 1,
            Alignment: 0,
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..*desc
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a texture; the common state is the
        // common layout.
        let result = unsafe {
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &made_desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
        };
        let made = match (result, made) {
            (Ok(()), Some(t)) => t,
            (result, _) => {
                give_up(format!("its texture ({}x{}, format {}: {result:?})", desc.Width, desc.Height, format.0));
                return None;
            }
        };
        crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &made);
        tracing::info!(
            size = format_args!("{}x{}", desc.Width, desc.Height),
            format = format.0,
            "dither filter (test): a texture made for the colour"
        );
        *ours = Some(made.clone());
        Some(made)
    }
}

fn usable(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
    // SAFETY: a plain query into a struct of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut support).cast(), size_of_val(&support) as u32)
    };
    asked.is_ok()
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_SHADER_LOAD.0 != 0
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0
}

/// The typed format a colour texture is read as.
fn colour_view(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match format {
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_R32G32B32A32_TYPELESS => DXGI_FORMAT_R32G32B32A32_FLOAT,
        f => f,
    }
}

/// The format the depth's first plane is read as, if it is one we know.
fn depth_view(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format {
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_UNORM => DXGI_FORMAT_R16_UNORM,
        _ => return None,
    })
}

/// Records the filter into `list` ahead of DLSS's evaluation, reading the
/// host textures `colour` and `depth` (in the read layouts the title handed
/// them in) over `render`, and gives the texture DLSS should take as its
/// colour: ours, or None (the title's) where the mode is off or the pass
/// could not run.
pub(crate) fn record(
    list: &HostList,
    state: &mut crate::draw::State,
    colour: *mut c_void,
    depth: *mut c_void,
    render: [u32; 2],
    mode: Mode,
) -> Option<*mut c_void> {
    pass_of(list, state, colour, depth, render, mode, None)
}

/// The motion vectors a pass cleans besides: the title's, and where they go (which rests in the
/// common layout), both of [`Vectors::format`].
pub(crate) struct Vectors<'a> {
    pub(crate) source: &'a ID3D12Resource,
    pub(crate) out: ID3D12Resource,
    pub(crate) format: DXGI_FORMAT,
}

/// Whether [`record_clean`] may stand for the filter and the cleaning after it: the filter on, not
/// its mask shown.
pub(crate) fn cleans(mode: Mode) -> bool {
    mode.kind == 1 && GIVEN_UP.get().is_none() && crate::pack::on(crate::pack::Part::Card)
}

/// As [`record`], the colour given clean and `vectors` cleaned into their copy. None: nothing
/// recorded.
pub(crate) fn record_clean(
    list: &HostList,
    state: &mut crate::draw::State,
    colour: *mut c_void,
    depth: *mut c_void,
    render: [u32; 2],
    mode: Mode,
    vectors: &Vectors,
) -> Option<*mut c_void> {
    pass_of(list, state, colour, depth, render, mode, Some(vectors))
}

fn pass_of(
    list: &HostList,
    state: &mut crate::draw::State,
    colour: *mut c_void,
    depth: *mut c_void,
    render: [u32; 2],
    mode: Mode,
    vectors: Option<&Vectors>,
) -> Option<*mut c_void> {
    if mode.kind == 0 || GIVEN_UP.get().is_some() {
        return None;
    }
    // SAFETY: host textures of the title's resources, alive through this
    // call.
    let colour = unsafe { ID3D12Resource::from_raw_borrowed(&colour) }?;
    // SAFETY: as above.
    let depth = unsafe { ID3D12Resource::from_raw_borrowed(&depth) }?;
    let host = crate::host::host()?;
    let pass = pass(&host.device)?;
    let pipeline = match vectors {
        Some(_) => pass.clean_pipeline(&host.device)?,
        None => pass.pipeline(&host.device)?,
    };
    // SAFETY: live resources.
    let (cdesc, ddesc) = unsafe { (colour.GetDesc(), depth.GetDesc()) };
    let Some(dformat) = depth_view(ddesc.Format) else {
        give_up(format!("the depth's format {} is not one the filter reads", ddesc.Format.0));
        return None;
    };
    let cformat = colour_view(cdesc.Format);
    let ours = pass.ours(&host.device, &cdesc, cformat)?;
    let width = render[0].min(cdesc.Width as u32).min(ddesc.Width as u32);
    let height = render[1].min(cdesc.Height).min(ddesc.Height);
    if width == 0 || height == 0 {
        return None;
    }
    // The cleaning is of the whole render area.
    if vectors.is_some() && [width, height] != render {
        return None;
    }
    let constants = Constants { width, height, eps: mode.eps, mode: mode.kind };
    let slot = pass.next.fetch_add(1, Relaxed) % (VIEWS / SLOT) * SLOT;
    let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + ((slot + at) * pass.step) as usize };
    let srv = |format| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let write = |format| D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    };
    // Ours: common -> unordered access for the pass, back to common after
    // it (the common layout holds DLSS's read).
    let around = |out: &ID3D12Resource| {
        let [mut there, mut back] = crate::barriers::around(out, FIRST, LAYOUT_COMMON, ACCESS_SHADER_RESOURCE);
        there.access[1] = ACCESS_UNORDERED_ACCESS;
        there.layout[1] = LAYOUT_UNORDERED_ACCESS;
        back.access[0] = ACCESS_UNORDERED_ACCESS;
        back.layout[0] = LAYOUT_UNORDERED_ACCESS;
        (there, back)
    };
    let (there, back): (Vec<_>, Vec<_>) = [Some(&ours), vectors.map(|v| &v.out)].into_iter().flatten().map(around).unzip();
    crate::cardzones::own(
        list,
        if vectors.is_some() { "layer: dither filter and DLSS input cleaning" } else { "layer: dither filter (test)" },
    );
    let l = &list.list;
    // SAFETY: an open list; slots of our heap; the title's textures, live,
    // and ours, which the list keeps; our heap, root signature and pipeline,
    // live as long as the process; constants of the root signature's count.
    unsafe {
        host.device.CreateShaderResourceView(colour, Some(&srv(cformat)), cpu(0));
        crate::shows::wrote(cpu(0), Some(colour), "as the dither filter's view of the colour");
        host.device.CreateShaderResourceView(depth, Some(&srv(dformat)), cpu(1));
        crate::shows::wrote(cpu(1), Some(depth), "as the dither filter's view of the depth");
        host.device.CreateUnorderedAccessView(&ours, None::<&ID3D12Resource>, Some(&write(cformat)), cpu(OURS));
        crate::shows::wrote(cpu(OURS), Some(&ours), "as the dither filter's view of its output");
        if let Some(v) = vectors {
            host.device.CreateShaderResourceView(v.source, Some(&srv(v.format)), cpu(2));
            crate::shows::wrote(cpu(2), Some(v.source), "as the dither filter's view of the motion vectors");
            host.device.CreateUnorderedAccessView(&v.out, None::<&ID3D12Resource>, Some(&write(v.format)), cpu(OURS + 1));
            crate::shows::wrote(cpu(OURS + 1), Some(&v.out), "as the dither filter's view of the clean motion vectors");
        }
        crate::barriers::record_textures(l, &there);
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(pipeline);
        l.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const constants).cast(), 0);
        l.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) });
        l.Dispatch(width.div_ceil(GROUP), height.div_ceil(GROUP), 1);
        crate::barriers::record_textures(l, &back);
    }
    list.keep(&ours);
    if let Some(v) = vectors {
        list.keep(&v.out);
    }
    state.after_foreign(list);
    if vectors.is_some() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!("dither filter: DLSS's inputs are cleaned in the same pass (CAIPI_GPU_PACK)"));
    }
    let n = PASSES.fetch_add(1, Relaxed);
    if n == 0 {
        tracing::info!(
            size = format_args!("{width}x{height}"),
            colour_format = cdesc.Format.0,
            depth_format = ddesc.Format.0,
            "dither filter (test): first pass recorded"
        );
    }
    Some(ours.as_raw())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};

    const W: u32 = 64;
    const H: u32 = 48;

    /// Colour, depth and vectors made up: surfaces that alternate by columns, by rows, by both and
    /// not at all, and values that are not finite or below 0 here and there.
    const FILL: &str = r#"
cbuffer C : register(b0) { uint W; uint H; uint What; uint Mode; };
RWTexture2D<float4> Out : register(u0);
uint Hash(uint n) { n = (n ^ 61u) ^ (n >> 16); n *= 9u; n ^= n >> 4; n *= 0x27d4eb2du; return n ^ (n >> 15); }
float Any(uint h, float least, float most) { return least + (most - least) * float(h & 0xffffu) / 65535.0; }
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint h = Hash(id.x + id.y * W + What * 77777u);
    if (What == 1) {
        bool other = id.y < H / 2 ? (id.x < W / 2 ? (id.x & 1) != 0 : (id.y & 1) != 0) : id.x < W / 2 && ((id.x + id.y) & 1) != 0;
        Out[id.xy] = other ? Any(h, 0.1, 0.1002) : Any(h, 0.2, 0.2002);
        return;
    }
    float4 v = float4(Any(h, -1, 9), Any(Hash(h), 0, 60000), Any(Hash(h + 1), -0.01, 0.01), Any(Hash(h + 2), 0, 1));
    uint odd = Hash(h + 3) % 40;
    float bad = asfloat(0x7f800000u + (Hash(h + 4) & 0x80400000u));
    v = odd == uint4(0, 1, 2, 3) ? bad.xxxx : v;
    Out[id.xy] = v;
}
"#;

    /// Texels of two textures that are not the same bits, added up at `What`.
    const COMPARE: &str = r#"
cbuffer C : register(b0) { uint W; uint H; uint What; uint Mode; };
Texture2D<float4> A : register(t0);
Texture2D<float4> B : register(t1);
RWByteAddressBuffer Out : register(u0);
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(asuint(A.Load(int3(id.xy, 0))) != asuint(B.Load(int3(id.xy, 0))))) Out.InterlockedAdd(4 * What, 1);
}
"#;

    #[test]
    fn one_pass_gives_the_bits_of_the_filter_and_the_cleaning() {
        // SAFETY: plain creations on the software adapter; every object outlives the work that
        // names it, which is waited for.
        unsafe {
            let made = || {
                let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
                let adapter: IDXGIAdapter = factory.EnumWarpAdapter().ok()?;
                let mut device: Option<ID3D12Device> = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
                device
            };
            let Some(device) = made() else { return };
            let device = &device;
            let pass = Pass::new(device).unwrap();
            let cleaning = crate::dlss::cleaning_shader().replace("void caipi_dlss_sanitize(", "void main(");
            let filter = pass.make(device, SHADER).unwrap();
            let both = pass.make(device, &format!("#define CLEAN\n{SHADER}")).unwrap();
            let [fill, compare, cleaning] = [FILL, COMPARE, &cleaning].map(|s| pass.make(device, s).unwrap());

            let resource = |desc: &D3D12_RESOURCE_DESC, kind, state| {
                let mut made: Option<ID3D12Resource> = None;
                let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
                device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made).unwrap();
                made.unwrap()
            };
            // (Simultaneous access: each submission takes them from and leaves them in the common state.)
            let texture = |format| {
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: W.into(),
                    Height: H,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
                    ..Default::default()
                };
                (resource(&desc, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON), format)
            };
            let buffer = |kind, state, flags| {
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: 256,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: flags,
                    ..Default::default()
                };
                resource(&desc, kind, state)
            };
            let (rgba, two) = (DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16_FLOAT);
            let [colour, filtered, clean, clean_1] = std::array::from_fn(|_| texture(rgba));
            let [vectors, vectors_2, vectors_1] = std::array::from_fn(|_| texture(two));
            let depth = texture(DXGI_FORMAT_R32_FLOAT);
            let counts = buffer(D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let back = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE);
            let counts_format = DXGI_FORMAT_R32_TYPELESS;

            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let done = std::cell::Cell::new(0u64);
            let submit = |record: &dyn Fn(&ID3D12GraphicsCommandList)| {
                let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(kind).unwrap();
                let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, kind, &allocator, None).unwrap();
                record(&list);
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                done.set(done.get() + 1);
                queue.Signal(&fence, done.get()).unwrap();
                fence.SetEventOnCompletion(done.get(), Default::default()).unwrap();
            };
            type View<'a> = &'a (ID3D12Resource, DXGI_FORMAT);
            let result = (counts.clone(), counts_format);
            let run = |pipeline: &ID3D12PipelineState, reads: &[View], writes: &[View], last: [u32; 2]| {
                let slot = pass.next.fetch_add(1, Relaxed) % (VIEWS / SLOT) * SLOT;
                let cpu = |at: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + (slot as usize + at) * pass.step as usize };
                for (i, (resource, format)) in reads.iter().enumerate() {
                    let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: *format,
                        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                        },
                    };
                    device.CreateShaderResourceView(resource, Some(&view), cpu(i));
                }
                for (i, (resource, format)) in writes.iter().enumerate() {
                    let raw = D3D12_BUFFER_UAV { NumElements: 64, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default() };
                    let (dimension, view) = if *format == counts_format {
                        (D3D12_UAV_DIMENSION_BUFFER, D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: raw })
                    } else {
                        (D3D12_UAV_DIMENSION_TEXTURE2D, D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: Default::default() })
                    };
                    let view = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: *format, ViewDimension: dimension, Anonymous: view };
                    device.CreateUnorderedAccessView(resource, None::<&ID3D12Resource>, Some(&view), cpu(OURS as usize + i));
                }
                let words = [W, H, last[0], last[1]];
                submit(&|l| {
                    l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
                    l.SetComputeRootSignature(&pass.root);
                    l.SetPipelineState(pipeline);
                    l.SetComputeRoot32BitConstants(0, 4, words.as_ptr().cast(), 0);
                    let table = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) };
                    l.SetComputeRootDescriptorTable(1, table);
                    l.Dispatch(W.div_ceil(8), H.div_ceil(8), 1);
                });
            };
            for (what, to) in [(0, &colour), (1, &depth), (2, &vectors)] {
                run(&fill, &[], &[to], [what, 0]);
            }
            let eps = [0.01f32.to_bits(), 1];
            // As the two passes are recorded now (the cleaning's third constant: the colour's is 1).
            run(&filter, &[&colour, &depth], &[&filtered], eps);
            run(&cleaning, &[&filtered], &[&clean], [1, 0]);
            run(&cleaning, &[&vectors], &[&vectors_2], [0, 0]);
            // The one.
            run(&both, &[&colour, &depth, &vectors], &[&clean_1, &vectors_1], eps);
            for (what, a, b) in [
                (0, &clean, &clean_1),
                (1, &vectors_2, &vectors_1),
                (2, &colour, &filtered),
                (3, &filtered, &clean),
                (4, &vectors, &vectors_2),
            ] {
                run(&compare, &[a, b], &[&result], [what, 0]);
            }
            submit(&|l| l.CopyResource(&back, &counts));
            let mut at = std::ptr::null_mut();
            back.Map(0, None, Some(&mut at)).unwrap();
            let counted: [u32; 5] = at.cast::<[u32; 5]>().read();
            back.Unmap(0, None);
            device.GetDeviceRemovedReason().unwrap();
            assert_eq!(counted[..2], [0, 0], "texels that differ (colour, vectors), of {}", W * H);
            // What the inputs try: the filter changes texels, the cleaning too.
            assert!(counted[2..].iter().all(|n| *n > 100), "{counted:?}");
        }
    }
}
