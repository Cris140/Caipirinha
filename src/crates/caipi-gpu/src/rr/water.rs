//! The water's surface for Ray Reconstruction's guides (`CAIPI_RR_WATER=1`,
//! off): the title draws water after its G-buffer, so without this a pixel of
//! water has the ground below in the guides, or nothing, and keeps the noise of
//! its reflections. Adapted from another project's water guide.
//!
//! - **Kept** ([`keep`]): the title's textures are read right after the
//!   dispatch that reads them itself, its water ray prepass. Later in the
//!   frame their memory may be another texture's and their layout one no
//!   shader reads. What it read is copied into two textures of ours.
//! - **Shown** ([`show`]): right after the guides' conversion, where water is
//!   in front of the scene's depth, its normal, its roughness and what it
//!   reflects replace the ground's. The conversion's own pass is untouched.
//!
//! Which frame's water it is, the card says, not the CPU (the original counts
//! turns as it records): the title records its water and its upscaling on two
//! threads at once, and lists are translated later still, so either may be
//! recorded first. On the graphics queue the water always runs first. There
//! each copy adds one to a count, and each show writes down the count it found:
//! water is shown where exactly one copy ran since the show before. None is
//! shown of a frame without water, nor where two views have some. The show
//! writes only where the one before was recorded ([`Turns`]), so what a frame
//! upscaled by SR left is counted off, never shown.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::convert::{self, FORMAT, GROUP, HIT_FORMAT};
use crate::barriers::{Texture, record_textures, srv_to_uav_around};
use crate::host::HostList;

const SURFACE: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
const DEPTH: DXGI_FORMAT = DXGI_FORMAT_R32_FLOAT;
const COUNT: DXGI_FORMAT = DXGI_FORMAT_R32_UINT;
/// The count's texels: the copies so far, then what the last show of each
/// turn found there.
const COUNT_SIZE: [u32; 2] = [3, 1];
/// Frames after the last copy in which shows are still recorded: without
/// water in view the pass costs nothing.
const LATELY: u64 = 4;
/// What the card's time in both passes goes under (`crate::cardzones`).
const CARD_ZONE: &str = "layer: Ray Reconstruction water";

/// The root constants, word for word the conversion's
/// ([`convert::constants`]).
const CONSTANTS: &str = "cbuffer Constants : register(b0) {
    uint width;
    uint height;
    float nov;
    uint camera;
    float3 right;
    float scale_x;
    float3 up;
    float scale_y;
    float3 back;
    uint flags;
};
";
/// Bits of `flags` above the conversion's (its first: a hit distance).
const VISIBLE: u32 = 4;
const TURN: u32 = 8;

/// What follows [`CONSTANTS`] and the conversion's helpers ([`source`]).
const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=16, b0), DescriptorTable(SRV(t0, numDescriptors=3), UAV(u0, numDescriptors=7))"
// The title's for keep, ours for show.
Texture2D<float4> water_in : register(t0);
Texture2D<float> water_depth_in : register(t1);
Texture2D<float> depth_in : register(t2);
RWTexture2D<float4> albedo_out : register(u0);
RWTexture2D<float4> specular_out : register(u1);
RWTexture2D<float4> normals_out : register(u2);
RWTexture2D<float> hit_out : register(u3);
RWTexture2D<unorm float4> water_out : register(u4);
RWTexture2D<float> water_depth_out : register(u5);
RWTexture2D<uint> count : register(u6);

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void keep(uint3 id : SV_DispatchThreadID) {
    if (id.x == 0u && id.y == 0u) {
        InterlockedAdd(count[uint2(0u, 0u)], 1u);
    }
    if (id.x < width && id.y < height) {
        water_out[id.xy] = water_in[id.xy];
        water_depth_out[id.xy] = water_depth_in[id.xy];
    }
}

float3 view_ray(uint2 pixel) {
    float2 ndc = float2(((float)pixel.x + 0.5) / width * 2.0 - 1.0, 1.0 - ((float)pixel.y + 0.5) / height * 2.0);
    return normalize(ndc.x / scale_x * right + ndc.y / scale_y * up - back);
}

// Ray Reconstruction then takes what the water reflects for a reflection and cleans it. Water has
// no colour of its own here: all of its light is reflected or comes from below. The larger depth is
// the nearer.
void water(uint2 pixel) {
    float4 texel = water_in[pixel];
    // The roughness is the low 6 bits of the alpha.
    uint gloss = (uint)round(saturate(texel.a) * 255.0) & 63u;
    float depth = water_depth_in[pixel];
    float behind = depth_in[pixel];
    bool there = any(texel.rgb) && gloss != 0u && depth > 0.0 && depth <= 1.0;
    if (!there || !(behind >= 0.0 && depth >= behind * 0.999)) {
        return;
    }
    float3 n = normalize(oct24(texel.rgb));
    float roughness = (float)gloss / 63.0;
    float n_dot_v = camera != 0 ? saturate(dot(n, -view_ray(pixel))) : nov;
    albedo_out[pixel] = float4(0.0, 0.0, 0.0, 1.0);
    specular_out[pixel] = float4(EnvBRDFApprox2(float3(0.02, 0.02, 0.02), roughness * roughness, n_dot_v), 1.0);
    normals_out[pixel] = float4(n, roughness);
    if ((flags & 1u) != 0u) {
        // That of the ground's reflections, not of these.
        hit_out[pixel] = 0.0;
    }
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void show(uint3 id : SV_DispatchThreadID) {
    // Each turn writes its own texel and reads the other's: no thread reads what one writes.
    uint turn = (flags >> 3) & 1u;
    uint kept = count[uint2(0u, 0u)];
    uint before = count[uint2(2u - turn, 0u)];
    if (id.x == 0u && id.y == 0u) {
        count[uint2(1u + turn, 0u)] = kept;
    }
    if ((flags & 4u) != 0u && kept - before == 1u && id.x < width && id.y < height) {
        water(id.xy);
    }
}
"#;

fn source() -> String {
    format!("{CONSTANTS}{}{SOURCE}", convert::helpers())
}

struct Made {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    show: ID3D12PipelineState,
}

// SAFETY: D3D12 root signatures and pipelines are free-threaded.
unsafe impl Send for Made {}
// SAFETY: as above.
unsafe impl Sync for Made {}

impl Made {
    fn new(device: &ID3D12Device) -> Result<Made, String> {
        let source = source();
        let compile = |entry| crate::host::compile(&source, entry, windows::core::s!("cs_5_1")).map_err(|e| format!("HLSL compile: {e}"));
        let (keep, show) = (compile(windows::core::s!("keep"))?, compile(windows::core::s!("show"))?);
        // SAFETY: a valid compiled DXBC blob with `[RootSignature(RS)]`, the same in both.
        let root: ID3D12RootSignature =
            unsafe { device.CreateRootSignature(0, &keep) }.map_err(|e| format!("CreateRootSignature: {e}"))?;
        let pipeline = |code: &[u8]| -> Result<ID3D12PipelineState, String> {
            // SAFETY: a valid compiled DXBC blob; the root signature is live.
            unsafe {
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
            }
            .map_err(|e| format!("CreateComputePipelineState: {e}"))
        };
        let (keep, show) = (pipeline(&keep)?, pipeline(&show)?);
        Ok(Made { root, keep, show })
    }
}

fn made(device: &ID3D12Device) -> Result<&'static Made, String> {
    static MADE: OnceLock<Result<Made, String>> = OnceLock::new();
    MADE.get_or_init(|| {
        let made = Made::new(device);
        if made.is_ok() {
            tracing::info!("Ray Reconstruction: water passes ready (CAIPI_RR_WATER)");
        }
        made
    })
    .as_ref()
    .map_err(String::clone)
}

/// The view of the last upscaling, and whether the card's count is written
/// down. Frames are those of [`crate::queue::presented`].
struct Turns {
    view: Option<([u32; 2], u64)>,
    /// The frame of the last copy recorded.
    kept_in: Option<u64>,
    turn: u32,
    /// The upscaling before this one recorded a show, and so the card knows
    /// what was kept before this frame.
    counted: bool,
}

/// One show: the texel of the count it writes (0 or 1), and whether it may
/// show water or only writes the count down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Show {
    turn: u32,
    visible: bool,
}

impl Turns {
    const fn new() -> Turns {
        Turns { view: None, kept_in: None, turn: 0, counted: false }
    }

    /// Whether water of `size` in frame `now` is for a view Ray
    /// Reconstruction has.
    fn wanted(&self, size: [u32; 2], now: u64) -> bool {
        self.view.is_some_and(|(view, frame)| view == size && now.saturating_sub(frame) <= super::fresh_frames())
    }

    /// An upscaling of a view of `size` in frame `now`: its show, or none
    /// where no water was kept lately. Counted by [`Turns::recorded`] only.
    fn upscaling(&mut self, size: [u32; 2], now: u64) -> Option<Show> {
        let before = self.view.replace((size, now));
        let follows = before.is_some_and(|(view, frame)| view == size && now.saturating_sub(frame) <= LATELY);
        let visible = std::mem::replace(&mut self.counted, false) && follows;
        self.kept_in.is_some_and(|frame| now.saturating_sub(frame) <= LATELY).then(|| {
            self.turn ^= 1;
            Show { turn: self.turn, visible }
        })
    }

    fn recorded(&mut self) {
        self.counted = true;
    }
}

/// Ours, all at rest readable by shaders; the first two of the view's size.
struct Kept {
    size: [u32; 2],
    /// Normals packed as the G-buffer's, the roughness in alpha.
    surface: ID3D12Resource,
    depth: ID3D12Resource,
    count: ID3D12Resource,
}

impl Kept {
    fn new(device: &ID3D12Device, size: [u32; 2]) -> Result<Kept, String> {
        let make = |size, format| convert::create_texture(device, size, format).map_err(|e| format!("no texture to keep it in: {e}"));
        Ok(Kept { size, surface: make(size, SURFACE)?, depth: make(size, DEPTH)?, count: make(COUNT_SIZE, COUNT)? })
    }
}

struct Water {
    turns: Turns,
    kept: Option<Kept>,
}
// SAFETY: D3D12 resources are free-threaded; reached under `WATER`'s lock.
unsafe impl Send for Water {}
static WATER: Mutex<Water> = Mutex::new(Water { turns: Turns::new(), kept: None });

impl Water {
    /// Without a view no prepass of a frame still on its way makes the
    /// textures again.
    fn release(&mut self) -> Option<Kept> {
        self.turns = Turns::new();
        self.kept.take()
    }
}

fn water() -> MutexGuard<'static, Water> {
    WATER.lock().unwrap_or_else(|e| e.into_inner())
}

/// Lets the textures go (lists that name them keep them). Water is kept
/// again once Ray Reconstruction has another view.
pub(super) fn release() {
    let kept = water().release();
    drop(kept);
}

/// An upscaling Ray Reconstruction was on for went to SR: what its frame
/// kept is not the next one's.
pub(crate) fn skipped() {
    if super::keeps_water() {
        water().turns.counted = false;
    }
}

/// Copies and visible shows recorded since the start.
static KEPT: AtomicU64 = AtomicU64::new(0);
static SHOWN: AtomicU64 = AtomicU64::new(0);

/// A view's water does not reach the guides: said once for each of the
/// first reasons.
pub(crate) fn left_out(why: &str) {
    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.len() < 8 && !said.iter().any(|s| s == why) {
        tracing::warn!("Ray Reconstruction: a view's water is left out of the guides: {why} (said once for each reason)");
        said.push(why.to_owned());
    }
}

/// The title's textures, as its prepass has them bound: whole, and not
/// views of memory.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Bound {
    pub surface: usize,
    pub depth: usize,
}

/// Whether `desc` is one a pass of ours can read by pixel.
fn plain(desc: &D3D12_RESOURCE_DESC) -> bool {
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.SampleDesc.Count == 1
        && !desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
}

/// The format to read a depth texture's depth with.
fn depth_view(desc: &D3D12_RESOURCE_DESC) -> Option<DXGI_FORMAT> {
    let view = match desc.Format {
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R32G8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_R24G8_TYPELESS => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_UNORM => DXGI_FORMAT_R16_UNORM,
        _ => return None,
    };
    plain(desc).then_some(view)
}

/// The size of the prepass' surface and depth, and the formats to read them
/// with.
fn readable(surface: &D3D12_RESOURCE_DESC, depth: &D3D12_RESOURCE_DESC) -> Option<([u32; 2], [DXGI_FORMAT; 2])> {
    let known = plain(surface) && matches!(surface.Format, DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM);
    let same = (surface.Width, surface.Height) == (depth.Width, depth.Height);
    let size = [u32::try_from(surface.Width).ok()?, surface.Height];
    (known && same).then_some((size, [SURFACE, depth_view(depth)?]))
}

fn shape(desc: &D3D12_RESOURCE_DESC) -> String {
    format!("{}x{} format {}", desc.Width, desc.Height, desc.Format.0)
}

/// Right after the title's water ray prepass was recorded into `list` with
/// `bound`: records the copy of what it read. `compute`: the list is one of
/// the title's compute queue. Whether it did, and so left the list with
/// heaps, a root signature and a pipeline of its own.
pub(crate) fn keep(list: &HostList, bound: Bound, compute: bool) -> bool {
    record_kept(list, bound, compute).unwrap_or_else(|why| {
        left_out(&why);
        false
    })
}

/// Right after the native renderer's water ray prepass (`crate::native::water`):
/// copies `surface` and `depth` directly from the host resources already in
/// shader-resource layout on `list`.
pub(crate) fn keep_resources(list: &HostList, surface: &ID3D12Resource, depth: &ID3D12Resource) -> bool {
    record_kept_resources(list, surface, depth).unwrap_or_else(|why| {
        left_out(&why);
        false
    })
}

fn record_kept(list: &HostList, bound: Bound, compute: bool) -> Result<bool, String> {
    // Shown on the graphics queue: a write from another could meet its read.
    if compute {
        return Err("its rays are prepared on the compute queue".to_owned());
    }
    let copy = |resource: usize| {
        let held = crate::resource::held_texture(resource).ok_or("one of its textures is released")?;
        if crate::resource::alias_of(held.get()).is_some() {
            return Err("one of its textures is another's memory");
        }
        crate::resource::host_copy_made(held.get()).ok_or("one of its textures has no host copy")
    };
    let (surface, depth) = (copy(bound.surface)?, copy(bound.depth)?);
    record_kept_resources(list, &surface.texture, &depth.texture)
}

fn record_kept_resources(list: &HostList, surface: &ID3D12Resource, depth: &ID3D12Resource) -> Result<bool, String> {
    let Some(host) = crate::host::host() else {
        return Err("host device unavailable".to_owned());
    };
    // SAFETY: live D3D12 resources, both of them.
    let (surface_desc, depth_desc) = unsafe { (surface.GetDesc(), depth.GetDesc()) };
    let (size, views) = readable(&surface_desc, &depth_desc)
        .ok_or_else(|| format!("its surface is {}, its depth {}", shape(&surface_desc), shape(&depth_desc)))?;
    let now = crate::queue::presented() + 1;
    let mut water = water();
    if !water.turns.wanted(size, now) {
        return Ok(false);
    }
    let made = made(&host.device)?;
    if water.kept.as_ref().is_none_or(|kept| kept.size != size) {
        // The old size's go first: the card need not hold both at once.
        water.kept = None;
        water.kept = Some(Kept::new(&host.device, size)?);
        // Their count starts at nothing.
        water.turns.counted = false;
        tracing::info!(?size, "Ray Reconstruction: the water's surface joins the guides (CAIPI_RR_WATER)");
    }
    let Some(kept) = &water.kept else {
        return Err("no texture to keep it in".to_owned());
    };
    let from = [(surface, views[0]), (depth, views[1])];
    record_keep(list, &host.device, made, from, kept)?;
    water.turns.kept_in = Some(now);
    KEPT.fetch_add(1, Relaxed);
    Ok(true)
}

/// Right after this frame's `guides` of size `render` were recorded into
/// `list`: records the water over them. `scene`: the upscaler's depth,
/// readable on the list; none where the larger is not the nearer. A failure
/// leaves the guides as they are.
pub(super) fn show(
    list: &HostList,
    render: [u32; 2],
    view: Option<super::View>,
    scene: Option<&ID3D12Resource>,
    guides: &convert::Outputs,
) {
    if let Err(why) = record_shown(list, render, view, scene, guides) {
        left_out(&why);
    }
}

fn record_shown(
    list: &HostList,
    render: [u32; 2],
    view: Option<super::View>,
    scene: Option<&ID3D12Resource>,
    guides: &convert::Outputs,
) -> Result<(), String> {
    let Some(host) = crate::host::host() else {
        return Err("host device unavailable".to_owned());
    };
    let mut water = water();
    let show = water.turns.upscaling(render, crate::queue::presented() + 1);
    // Made with the first guides, not when water first comes into view.
    let made = made(&host.device)?;
    let Some(show) = show else { return Ok(()) };
    let scene = scene.ok_or("the scene's depth is not inverted")?;
    // SAFETY: a live D3D12 resource.
    let desc = unsafe { scene.GetDesc() };
    let format = depth_view(&desc)
        .filter(|_| desc.Width >= u64::from(render[0]) && desc.Height >= render[1])
        .ok_or_else(|| format!("the scene's depth is {} for a render of {}x{}", shape(&desc), render[0], render[1]))?;
    // (Another size's until this one's first water.)
    let Some(kept) = water.kept.as_ref().filter(|kept| kept.size == render) else { return Ok(()) };
    record_show(list, &host.device, made, (kept, show), view, (scene, format), guides)?;
    water.turns.recorded();
    if show.visible {
        let shown = SHOWN.fetch_add(1, Relaxed) + 1;
        if matches!(shown, 1 | 1_000 | 10_000 | 100_000) {
            // As many of both: one water a frame. Twice as many kept: two, and the card shows none.
            tracing::info!(shown, kept = KEPT.load(Relaxed), "Ray Reconstruction: frames with the water's surface in the guides");
        }
    }
    Ok(())
}

const READS: usize = 3;
const WRITES: usize = 7;
/// The formats of `u0..u6`.
const WRITTEN: [DXGI_FORMAT; WRITES] = [FORMAT, FORMAT, FORMAT, HIT_FORMAT, SURFACE, DEPTH, COUNT];
type Reads<'a> = [Option<(&'a ID3D12Resource, DXGI_FORMAT)>; READS];
type Writes<'a> = [Option<&'a ID3D12Resource>; WRITES];

fn record_keep(
    list: &HostList,
    device: &ID3D12Device,
    made: &Made,
    [surface, depth]: [(&ID3D12Resource, DXGI_FORMAT); 2],
    kept: &Kept,
) -> Result<(), String> {
    let writes = [None, None, None, None, Some(&kept.surface), Some(&kept.depth), Some(&kept.count)];
    let words = convert::constants(kept.size, None, false, false);
    run(list, device, (&made.root, &made.keep), [Some(surface), Some(depth), None], writes, &words, kept.size)
}

fn record_show(
    list: &HostList,
    device: &ID3D12Device,
    made: &Made,
    (kept, show): (&Kept, Show),
    view: Option<super::View>,
    scene: (&ID3D12Resource, DXGI_FORMAT),
    guides: &convert::Outputs,
) -> Result<(), String> {
    let mut words = convert::constants(kept.size, view, guides.hit.is_some(), false);
    words[15] |= (u32::from(show.visible) * VISIBLE) | (show.turn * TURN);
    let reads = [Some((&kept.surface, SURFACE)), Some((&kept.depth, DEPTH)), Some(scene)];
    let mut writes: Writes<'_> = [None; WRITES];
    writes[6] = Some(&kept.count);
    if show.visible {
        writes[..3].copy_from_slice(&[Some(&guides.albedo), Some(&guides.specular), Some(&guides.normals)]);
        writes[3] = guides.hit.as_ref();
    }
    // The count alone: one group.
    let area = if show.visible { kept.size } else { [1, 1] };
    run(list, device, (&made.root, &made.show), reads, writes, &words, area)
}

/// Records one pass over `area` pixels: what it writes is taken out of the
/// shaders' layout and back, what it reads must be in one.
fn run(
    list: &HostList,
    device: &ID3D12Device,
    (root, pso): (&ID3D12RootSignature, &ID3D12PipelineState),
    reads: Reads<'_>,
    writes: Writes<'_>,
    words: &[u32; 16],
    area: [u32; 2],
) -> Result<(), String> {
    let (heap, slot) = convert::views_slot(list, device).map_err(|e| format!("no heap for its views: {e}"))?;
    let table = make_views(device, &heap, slot, &reads, &writes);
    for texture in reads.iter().flatten().map(|(texture, _)| *texture).chain(writes.iter().flatten().copied()) {
        list.keep(texture);
    }
    list.keep(&heap);
    let (to_uav, to_srv): (Vec<Texture>, Vec<Texture>) =
        writes.iter().flatten().map(|texture| srv_to_uav_around(texture)).map(|[to_uav, to_srv]| (to_uav, to_srv)).unzip();
    crate::cardzones::own(list, CARD_ZONE);
    record_textures(&list.list, &to_uav);
    // SAFETY: open command list, the ring's shader-visible heap & compiled root signature/PSO.
    unsafe {
        list.list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.list.SetComputeRootSignature(root);
        list.list.SetPipelineState(pso);
        list.list.SetComputeRoot32BitConstants(0, 16, words.as_ptr().cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, table);
        list.list.Dispatch(area[0].div_ceil(GROUP), area[1].div_ceil(GROUP), 1);
    }
    record_textures(&list.list, &to_srv);
    Ok(())
}

/// Writes a pass's views into slot `slot` of `heap`, a null one for each it
/// does not name; the slot's start for the root table.
fn make_views(
    device: &ID3D12Device,
    heap: &ID3D12DescriptorHeap,
    slot: usize,
    reads: &Reads<'_>,
    writes: &Writes<'_>,
) -> D3D12_GPU_DESCRIPTOR_HANDLE {
    // SAFETY: views of live resources into a slot no list on the card names (`convert`'s ring).
    unsafe {
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let offset = convert::slot_offset(slot, step);
        let start = heap.GetCPUDescriptorHandleForHeapStart().ptr + offset;
        let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + i * step };
        for (i, read) in reads.iter().enumerate() {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: read.map_or(DEPTH, |(_, format)| format),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
            };
            device.CreateShaderResourceView(read.map(|(texture, _)| texture), Some(&desc), at(i));
        }
        for (i, (write, format)) in writes.iter().zip(WRITTEN).enumerate() {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
            };
            device.CreateUnorderedAccessView(*write, None, Some(&desc), at(READS + i));
        }
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: heap.GetGPUDescriptorHandleForHeapStart().ptr + offset as u64 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: [u32; 2] = [1712, 960];

    fn desc(format: i32, size: [u32; 2]) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT(format),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        }
    }

    /// The count as the shader keeps it, and the frames as they are recorded.
    struct Frames {
        turns: Turns,
        now: u64,
        /// The copies, then the two turns' texels.
        count: [u32; 3],
    }

    impl Frames {
        fn new() -> Frames {
            Frames { turns: Turns::new(), now: 0, count: [0; 3] }
        }

        fn keep(&mut self) -> u32 {
            let wanted = self.turns.wanted(VIEW, self.now);
            if wanted {
                self.turns.kept_in = Some(self.now);
            }
            u32::from(wanted)
        }

        /// The next frame with the water of `waters` views, recorded before
        /// its upscaling or after; the card runs it first either way.
        /// Whether the frame shows water.
        fn frame(&mut self, waters: u32, water_first: bool) -> bool {
            self.now += 1;
            let mut kept: u32 = 0;
            if water_first {
                kept = (0..waters).map(|_| self.keep()).sum();
            }
            let show = self.turns.upscaling(VIEW, self.now);
            if show.is_some() {
                self.turns.recorded();
            }
            if !water_first {
                kept = (0..waters).map(|_| self.keep()).sum();
            }
            self.count[0] += kept;
            show.is_some_and(|Show { turn, visible }| {
                let before = self.count[2 - turn as usize];
                self.count[1 + turn as usize] = self.count[0];
                visible && self.count[0] - before == 1
            })
        }

        /// The next frame with water that SR upscales.
        fn by_sr(&mut self) {
            self.now += 1;
            self.count[0] += self.keep();
            self.turns.counted = false;
        }

        /// Runs until water shows.
        fn steady() -> Frames {
            let mut frames = Frames::new();
            while !frames.frame(1, true) {
                assert!(frames.now < 4, "water shows within a few frames");
            }
            frames
        }
    }

    #[test]
    fn each_frame_shows_its_own_water_whichever_is_recorded_first() {
        let mut frames = Frames::new();
        let shown: Vec<bool> = (0..40).map(|i| frames.frame(1, i % 3 != 1)).collect();
        assert!(!shown[0], "nothing is kept before Ray Reconstruction had a view");
        assert!(shown[4..].iter().all(|&shown| shown), "{shown:?}");
        // Always the upscaling first: the same.
        let mut frames = Frames::new();
        assert!((0..40).map(|_| frames.frame(1, false)).skip(4).all(|shown| shown));
    }

    #[test]
    fn a_frame_without_water_shows_none_and_water_comes_back() {
        for water_first in [true, false] {
            let mut frames = Frames::steady();
            for dry in 1..12 {
                assert!((0..dry).all(|_| !frames.frame(0, water_first)), "{dry} frames without water");
                assert!((0..4).fold(false, |_, _| frames.frame(1, water_first)), "back after {dry}");
            }
        }
    }

    #[test]
    fn water_of_a_frame_by_sr_or_of_two_views_is_never_shown() {
        let mut frames = Frames::steady();
        frames.by_sr();
        assert!(!frames.frame(0, true), "what the frame by SR left");
        assert!(frames.frame(1, true));
        // Which of two is the view's? Neither is shown.
        assert!(!frames.frame(2, true) && !frames.frame(3, false));
        assert!(frames.frame(1, true));
    }

    #[test]
    fn without_water_lately_nothing_is_recorded() {
        let mut frames = Frames::steady();
        let last = frames.now;
        assert!(frames.turns.upscaling(VIEW, last + LATELY).is_some());
        assert_eq!(frames.turns.upscaling(VIEW, last + LATELY + 1), None);
    }

    #[test]
    fn only_the_view_ray_reconstruction_had_lately_is_kept() {
        let mut turns = Turns::new();
        assert!(!turns.wanted(VIEW, 1), "no view yet");
        turns.upscaling(VIEW, 1);
        assert!(turns.wanted(VIEW, 2) && !turns.wanted([856, 480], 2));
        assert!(!turns.wanted(VIEW, 2 + super::super::fresh_frames()));
        // Another size: its first show writes the count down only.
        turns.kept_in = Some(2);
        turns.recorded();
        assert!(!turns.upscaling([856, 480], 2).unwrap().visible);
        assert!(!turns.wanted(VIEW, 3));
    }

    #[test]
    fn no_water_is_kept_after_a_release_until_the_next_view() {
        let mut water = Water { turns: Frames::steady().turns, kept: None };
        water.release();
        assert!(!water.turns.wanted(VIEW, 5));
        assert_eq!(water.turns.upscaling(VIEW, 5), None);
        assert!(water.turns.wanted(VIEW, 6));
    }

    #[test]
    fn water_is_read_only_in_shapes_the_pass_knows() {
        let size = [1712, 960];
        // As the title makes them.
        assert_eq!(readable(&desc(28, size), &desc(39, size)), Some((size, [SURFACE, DXGI_FORMAT_R32_FLOAT])));
        assert_eq!(readable(&desc(27, size), &desc(19, size)), Some((size, [SURFACE, DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS])));
        // Another size of either, or a surface that is no packed colour.
        assert_eq!(readable(&desc(28, size), &desc(39, [856, 480])), None);
        assert_eq!(readable(&desc(10, size), &desc(39, size)), None);
        for bad in [
            D3D12_RESOURCE_DESC { DepthOrArraySize: 2, ..desc(39, size) },
            D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 4, Quality: 0 }, ..desc(39, size) },
            D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE, ..desc(39, size) },
        ] {
            assert_eq!(readable(&desc(28, size), &bad), None);
        }
    }

    #[test]
    fn depth_formats_no_shader_reads_are_refused() {
        // D32, D16 and D32S8 themselves, and R16_FLOAT, whose bits are no R16_UNORM.
        for format in [40, 55, 20, 54, 28] {
            assert_eq!(depth_view(&desc(format, [64, 64])), None, "format {format}");
        }
        assert_eq!(depth_view(&desc(53, [64, 64])), Some(DXGI_FORMAT_R16_UNORM));
    }

    #[test]
    fn water_hlsl_compiles() {
        for entry in [windows::core::s!("keep"), windows::core::s!("show")] {
            let code = crate::host::compile(&source(), entry, windows::core::s!("cs_5_1"))
                .expect("RR water HLSL must compile under FXC cs_5_1");
            assert!(!code.is_empty());
        }
    }

    #[test]
    fn the_shader_reads_the_words_and_views_it_is_given() {
        assert!(convert::SOURCE.contains(CONSTANTS), "the conversion's constants, whose words these passes take");
        assert!(READS + WRITES <= convert::VIEWS as usize, "a slot of the conversion's ring holds a pass's views");
        for (kind, n) in [("t", READS), ("u", WRITES)] {
            assert!(SOURCE.contains(&format!("register({kind}{})", n - 1)) && !SOURCE.contains(&format!("register({kind}{n})")));
        }
        assert!(SOURCE.contains(&format!("SRV(t0, numDescriptors={READS}), UAV(u0, numDescriptors={WRITES})")));
        // The count's rule, as `Frames` runs it.
        assert!(SOURCE.contains("count[uint2(2u - turn, 0u)]") && SOURCE.contains("count[uint2(1u + turn, 0u)] = kept;"));
        assert!(SOURCE.contains("(flags & 4u) != 0u && kept - before == 1u") && SOURCE.contains("(flags >> 3) & 1u"));
        assert_eq!((VISIBLE, TURN), (4, 1 << 3));
    }

    #[test]
    fn water_replaces_the_guides_only_where_it_is_in_front() {
        let (_, water) = SOURCE.split_once("void water(uint2 pixel) {").unwrap();
        let (water, _) = water.split_once("\n}\n").unwrap();
        let (before, after) = water.split_once("return;").unwrap();
        assert!(!before.contains("_out["), "no guide is written before the test");
        assert_eq!(after.matches("_out[pixel] =").count(), 4);
        assert_eq!(SOURCE.matches("water(id.xy);").count(), 1);
    }

    /// A finite half float.
    fn half(bits: u16) -> f32 {
        let (exponent, fraction) = (i32::from(bits >> 10 & 31), f32::from(bits & 1023));
        let size = if exponent == 0 { fraction * 2f32.powi(-24) } else { (1.0 + fraction / 1024.0) * 2f32.powi(exponent - 15) };
        if bits >> 15 == 0 { size } else { -size }
    }

    const ROW: usize = 8;
    const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE;

    /// Fills the 8x1 `texture` at rest with `pixels`.
    fn upload(list: &HostList, device: &ID3D12Device, texture: &ID3D12Resource, pixels: &[u8]) {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let mut desc = crate::poolheap::buffer_desc(256);
        desc.Flags = D3D12_RESOURCE_FLAG_NONE;
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: a mapped buffer of 256 bytes, one row of eight pixels, and live resources.
        unsafe {
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut buffer).unwrap();
            let buffer = buffer.unwrap();
            let mut at = std::ptr::null_mut();
            buffer.Map(0, None, Some(&mut at)).unwrap();
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), at.cast(), pixels.len());
            buffer.Unmap(0, None);
            let mut placed = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            device.GetCopyableFootprints(&texture.GetDesc(), 0, 1, 0, Some(&mut placed), None, None, None);
            list.keep(&buffer);
            list.keep(texture);
            list.list.ResourceBarrier(&[crate::host::transition(texture, REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: placed },
            };
            list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            list.list.ResourceBarrier(&[crate::host::transition(texture, D3D12_RESOURCE_STATE_COPY_DEST, REST)]);
        }
    }

    /// A copy of `texture`, at rest, to read once the list ran.
    fn copied(list: &HostList, device: &ID3D12Device, texture: &ID3D12Resource) -> ID3D12Resource {
        // SAFETY: an open list and a live texture.
        unsafe { list.list.ResourceBarrier(&[crate::host::transition(texture, REST, D3D12_RESOURCE_STATE_COPY_SOURCE)]) };
        let (buffer, _) = crate::capture::read_back(device, &list.list, texture).unwrap();
        // SAFETY: as above.
        unsafe { list.list.ResourceBarrier(&[crate::host::transition(texture, D3D12_RESOURCE_STATE_COPY_SOURCE, REST)]) };
        buffer
    }

    /// The first component of each pixel, half floats `pixel` bytes apart.
    fn first_of(buffer: &ID3D12Resource, pixel: usize) -> [f32; ROW] {
        let mut at = std::ptr::null_mut();
        // SAFETY: a read-back buffer that holds a row of eight pixels of `pixel` bytes.
        unsafe {
            buffer.Map(0, None, Some(&mut at)).unwrap();
            std::array::from_fn(|x| half(at.cast::<u8>().add(x * pixel).cast::<u16>().read()))
        }
    }

    #[test]
    #[ignore = "requires D3D12; both passes on a row of eight pixels, no title"]
    fn kept_water_replaces_the_guides_where_it_is_in_front_and_only_once() {
        let host = crate::host::host().unwrap();
        let device = &host.device;
        let made = made(device).unwrap();
        let size = [ROW as u32, 1];
        let list = host.new_list().unwrap();
        let texture = |format, pixels: &[u8]| {
            let t = convert::create_texture(device, size, format).unwrap();
            upload(&list, device, &t, pixels);
            t
        };
        let floats = |v: [f32; ROW]| v.into_iter().flat_map(f32::to_le_bytes).collect::<Vec<u8>>();
        // In front, behind, level, just behind, no surface, no roughness, and two that are no depth.
        let depths = [0.5, 0.1, 0.2, 0.1997, 0.5, 0.5, f32::NAN, f32::INFINITY];
        let is_water = [true, false, true, false, false, false, false, false];
        let texel = |x: usize| if x == 4 { [0, 0, 0, 20] } else { [90, 91, 92, if x == 5 { 0xc0 } else { 20 }] };
        let title_surface = texture(SURFACE, &(0..ROW).flat_map(texel).collect::<Vec<u8>>());
        let title_depth = texture(DEPTH, &floats(depths));
        let scene_depth = texture(DEPTH, &floats([0.2; ROW]));
        let kept = Kept::new(device, size).unwrap();
        // Half floats: 1.0 is 0x3c00.
        let (ones, one) = ([0x00u8, 0x3c].repeat(4 * ROW), [0x00u8, 0x3c].repeat(ROW));
        // Copies before each show, whether it may show, whether it must.
        let mut seen = Vec::new();
        for (i, (copies, visible, wet)) in
            [(1, false, false), (1, true, true), (0, true, false), (1, true, true), (2, true, false), (1, true, true)].into_iter().enumerate()
        {
            for _ in 0..copies {
                record_keep(&list, device, made, [(&title_surface, SURFACE), (&title_depth, DEPTH)], &kept).unwrap();
            }
            let guides = convert::Outputs {
                albedo: texture(FORMAT, &ones),
                specular: texture(FORMAT, &ones),
                normals: texture(FORMAT, &ones),
                hit: (i % 2 == 1).then(|| texture(HIT_FORMAT, &one)),
                reactive: None,
            };
            let show = Show { turn: (i as u32 + 1) % 2, visible };
            record_show(&list, device, made, (&kept, show), None, (&scene_depth, DXGI_FORMAT_R32_FLOAT), &guides).unwrap();
            let hit = guides.hit.as_ref().map(|hit| copied(&list, device, hit));
            seen.push((i, wet, copied(&list, device, &guides.albedo), hit));
        }
        list.close();
        // SAFETY: a queue of the test's own runs the closed list; the fence is waited for.
        unsafe {
            use windows::core::Interface;
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
            queue.ExecuteCommandLists(&[Some(list.list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            // No event: the call returns when the fence is there.
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            device.GetDeviceRemovedReason().unwrap();
        }
        for (i, wet, albedo, hit) in seen {
            let water: [bool; ROW] = first_of(&albedo, 8).map(|red| red == 0.0);
            assert_eq!(water, if wet { is_water } else { [false; ROW] }, "show {i}");
            if let Some(hit) = hit {
                assert_eq!(first_of(&hit, 2), water.map(|w| if w { 0.0 } else { 1.0 }), "show {i}");
            }
        }
        list.release();
    }
}
