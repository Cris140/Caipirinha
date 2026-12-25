//! Intel XeSS frame generation (XeSS-FG 3.0, `frame_generator = xess`): the
//! fifth of the layer's frame generators, from Intel's `libxess_fg.dll` and
//! its latency library `libxell.dll` (XeLL), found as XeSS's upscaler finds
//! `libxess.dll` ([`crate::xess::runtime_path`]: `CAIPI_XESS_PATH`, else
//! `xess\` beside `caipi.exe`). Nothing of Intel's is loaded unless XeSS is
//! the frame generator asked for.
//!
//! Unlike the layer's own generators ([`crate::dlssfg`], whose pacer shows
//! the frames it generates), XeSS-FG is a swap chain: Intel's proxy is made
//! in place of ours ([`swap_chain`], with the window's swap chain), and at
//! each of our presents it generates and paces the frames between the
//! title's itself (on cards other than Intel's, from a high-priority thread
//! of its own on a queue of its own), as Streamline's DLSS-G does
//! ([`crate::slfg`]). The layer presents the title's frames as it does with
//! frame generation off, at the steps of its clock (`crate::frame`), and
//! tells Intel's pacer the time between them (`frameRenderTime`).
//!
//! Each frame's inputs are the ones the layer's upscaler dispatch gives
//! frame generation ([`crate::dlssfg::take_for_xefg`]: our copies of its
//! depth and motion vectors, its jitter and motion vector scale, the
//! camera), tagged on the list that copies the frame into the back buffer
//! ([`tag`]), valid only there (`XEFG_SWAPCHAIN_RV_ONLY_NOW`: Intel records
//! its copies into that list). Where the layer has the frame's colour
//! without the title's interface ([`crate::hudless`]), it is tagged as the
//! HUD-less colour, and the interface is laid over the generated frames
//! from the back buffer (UI composition, `XEFG_SWAPCHAIN_UI_MODE_AUTO`;
//! `CAIPI_XEFG_UI_COMPOSITION=0`: the interface is generated with the
//! rest). Works with any of the layer's upscalers, not the title's own.
//!
//! XeSS-FG needs XeLL beside it (`xess_fg_developer_guide`, "Connect with
//! XeLL"): its context is made with the first swap chain of Intel's and kept
//! for the run, latency reduction on; while Intel's swap chain presents,
//! [`crate::reflex`] gives XeLL the sleep and the markers it gives NVIDIA's
//! driver otherwise, by the same frame numbers, and the driver's Reflex is
//! off (Intel's guide: no other latency reduction beside XeLL). The present
//! id each present carries ([`before_present`]) is that frame number.
//!
//! The choice is taken while the title runs: Intel's swap chain is made, or
//! ours made again in its place, at the first present after the choice has
//! stood for half a second (`crate::host`), as at a window's loss.
//! Intel's guide asks for a full shutdown of XeSS-FG before another frame
//! generator runs, and its swap chain is the window's only one: while it
//! presents, the layer's own generators stay off. A failure (no runtime,
//! a card or driver it refuses, its swap chain not made) is said once (a
//! WARN), XeSS-FG is not tried again in the run, frame generation stays
//! off with it chosen and the menu says why ([`status`]).
//!
//! How many frames: the layer's frame generation setting, within what
//! Intel's runtime says the card gives (`maxSupportedInterpolations`: one
//! on cards other than Intel's, up to three on Intel Arc).
//!
//! It runs on caipi's own frame numbers, input copies, HUD-less capture
//! and swap chain making.

mod even;

use std::ffi::{CStr, c_char, c_void};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATES, ID3D12CommandQueue, ID3D12Device,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R16G16B16A16_FLOAT};
use windows::Win32::Graphics::Dxgi::{DXGI_SWAP_CHAIN_DESC1, IDXGIFactory2, IDXGISwapChain3, IDXGISwapChain4};
use windows::core::{GUID, Interface};

type Handle = *mut c_void;
type LogFn = unsafe extern "C" fn(*const c_char, i32, *mut c_void);
type XellLogFn = unsafe extern "C" fn(*const c_char, i32);

// xefg_swapchain.h, xefg_swapchain_d3d12.h, xell.h (XeSS SDK 3.0.2).
const SUCCESS: i32 = 0;
/// `XEFG_SWAPCHAIN_INIT_FLAG_*`.
const INIT_INVERTED_DEPTH: u32 = 1 << 0;
const INIT_HIGH_RES_MV: u32 = 1 << 2;
const INIT_JITTERED_MV: u32 = 1 << 4;
/// `xefg_swapchain_resource_type_t`.
const RES_HUDLESS_COLOR: u32 = 0;
const RES_DEPTH: u32 = 1;
const RES_MOTION_VECTOR: u32 = 2;
/// `XEFG_SWAPCHAIN_RV_ONLY_NOW`.
const RV_ONLY_NOW: u32 = 1;
/// `XEFG_SWAPCHAIN_UI_MODE_AUTO`: by what is tagged (the back buffer and the
/// HUD-less colour where there is one).
const UI_MODE_AUTO: u32 = 0;
/// `XEFG_SWAPCHAIN_UI_COMPOSITION_STATE_ENABLED`.
const UI_COMPOSITION_ENABLED: u32 = 1;
/// `XEFG_SWAPCHAIN_LOGGING_LEVEL_WARNING`, `XELL_LOGGING_LEVEL_WARNING`.
const LOG_WARNING: i32 = 2;
/// `XEFG_SWAPCHAIN_USE_MAX_SUPPORTED_INTERPOLATED_FRAMES`.
const MOST_SUPPORTED: u32 = u32::MAX;

/// `xefg_swapchain_d3d12_init_params_t`.
#[repr(C)]
struct InitParams {
    application_swap_chain: *mut c_void,
    init_flags: u32,
    max_interpolated_frames: u32,
    creation_node_mask: u32,
    visible_node_mask: u32,
    temp_buffer_heap: *mut c_void,
    buffer_heap_offset: u64,
    temp_texture_heap: *mut c_void,
    texture_heap_offset: u64,
    pipeline_library: *mut c_void,
    ui_mode: u32,
}

/// `xefg_swapchain_d3d12_resource_data_t`.
#[repr(C)]
struct ResourceData {
    kind: u32,
    validity: u32,
    base: [u32; 2],
    size: [u32; 2],
    resource: *mut c_void,
    incoming_state: i32,
}

/// `xefg_swapchain_frame_constant_data_t`.
#[repr(C)]
struct FrameConstants {
    view: [f32; 16],
    projection: [f32; 16],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    reset_history: u32,
    frame_render_time: f32,
}

/// `xefg_swapchain_present_status_t`.
#[repr(C)]
#[derive(Default)]
struct PresentStatus {
    frames_presented: u32,
    frame_gen_result: i32,
    is_frame_gen_enabled: u32,
}

/// `xefg_swapchain_properties_t`.
#[repr(C)]
#[derive(Default)]
struct Properties {
    required_descriptor_count: u32,
    temp_buffer_heap_size: u64,
    temp_texture_heap_size: u64,
    constant_buffer_size: u64,
    max_supported_interpolations: u32,
}

/// `xefg_swapchain_version_t`, `xell_version_t`.
#[repr(C)]
#[derive(Default)]
struct Version {
    major: u16,
    minor: u16,
    patch: u16,
    reserved: u16,
}

/// `xell_sleep_params_t`: the frame limit (0: none; the layer's clock caps
/// the rate) and the bits `bLowLatencyMode` (0) and `bLowLatencyBoost` (1).
#[repr(C)]
struct SleepParams {
    minimum_interval_us: u32,
    bits: u32,
}

const _: () = {
    assert!(size_of::<InitParams>() == 72);
    assert!(std::mem::offset_of!(InitParams, temp_buffer_heap) == 24);
    assert!(std::mem::offset_of!(InitParams, ui_mode) == 64);
    assert!(size_of::<ResourceData>() == 40);
    assert!(std::mem::offset_of!(ResourceData, resource) == 24);
    assert!(size_of::<FrameConstants>() == 152);
    assert!(size_of::<PresentStatus>() == 12);
    assert!(size_of::<Properties>() == 40);
    assert!(std::mem::offset_of!(Properties, max_supported_interpolations) == 32);
    assert!(size_of::<SleepParams>() == 8);
};

struct Api {
    create: unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32,
    destroy: unsafe extern "C" fn(Handle) -> i32,
    set_logging: unsafe extern "C" fn(Handle, i32, LogFn, *mut c_void) -> i32,
    set_latency: unsafe extern "C" fn(Handle, Handle) -> i32,
    init_from_desc: unsafe extern "C" fn(
        Handle,
        HWND,
        *const DXGI_SWAP_CHAIN_DESC1,
        *const c_void,
        *mut c_void,
        *mut c_void,
        *const InitParams,
    ) -> i32,
    swap_chain_ptr: unsafe extern "C" fn(Handle, *const GUID, *mut *mut c_void) -> i32,
    properties: unsafe extern "C" fn(Handle, *mut Properties) -> i32,
    set_interpolated: unsafe extern "C" fn(Handle, u32) -> i32,
    set_enabled: unsafe extern "C" fn(Handle, u32) -> i32,
    set_ui_composition: unsafe extern "C" fn(Handle, u32) -> i32,
    tag_resource: unsafe extern "C" fn(Handle, *mut c_void, u32, *const ResourceData) -> i32,
    tag_constants: unsafe extern "C" fn(Handle, u32, *const FrameConstants) -> i32,
    set_present_id: unsafe extern "C" fn(Handle, u32) -> i32,
    last_status: unsafe extern "C" fn(Handle, *mut PresentStatus) -> i32,
    xell_create: unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32,
    xell_set_logging: unsafe extern "C" fn(Handle, i32, XellLogFn) -> i32,
    xell_sleep_mode: unsafe extern "C" fn(Handle, *const SleepParams) -> i32,
    xell_sleep: unsafe extern "C" fn(Handle, u32) -> i32,
    xell_marker: unsafe extern "C" fn(Handle, u32, u32) -> i32,
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();
static VERSION: OnceLock<String> = OnceLock::new();

/// Why XeSS-FG is not used for the rest of the run, once it is not: said
/// once (a WARN), and never tried again.
static GAVE_UP: OnceLock<String> = OnceLock::new();

/// Intel's swap chain presents now (made at [`swap_chain`], gone at
/// [`shut_down`]). Read without [`RUNNING`]'s lock: the title's threads ask
/// it at each tick, submission and present ([`crate::reflex`]).
static PRESENTS: AtomicBool = AtomicBool::new(false);

/// The XeLL context (0: none yet), made with the first swap chain of
/// Intel's and kept for the run: Intel's swap chains are made and destroyed
/// with the choice, and XeLL must outlive each.
static XELL: AtomicUsize = AtomicUsize::new(0);

/// The most frames Intel's runtime generates to each of the title's on this
/// card, as it said (0: not asked yet).
static MOST: AtomicU32 = AtomicU32::new(0);

/// The frames shown for each of the title's while XeSS-FG generates (0:
/// not generating), as its last present said.
static SHOWN_EACH: AtomicU32 = AtomicU32::new(0);

/// The input kinds (`INIT_*`) Intel's swap chain is to be made for: the
/// title's, as its last frame showed them (`u32::MAX`: not seen yet; the
/// title's own then, inverted depth and motion vectors at the render size
/// without jitter). A frame of another kind asks for the swap chain to be
/// made again ([`REMAKE`]), at most [`MOST_REMAKES`] times in the run.
static FLAGS: AtomicU32 = AtomicU32::new(u32::MAX);
static REMAKE: AtomicBool = AtomicBool::new(false);
static REMAKES: AtomicU32 = AtomicU32::new(0);
const MOST_REMAKES: u32 = 2;

/// Frame numbers XeLL slept on last ([`xell_sleep`]), for its markers: a
/// frame no tick numbered (one shown again, the loading screen) has no
/// sleep, and XeLL takes no markers of a frame before its sleep.
static SLEPT: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

fn held() -> MutexGuard<'static, Option<Running>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// XeSS-FG is the frame generator chosen (`frame_generator = xess`), in a
/// run where it can be: DLSS-G's start option (`crate::dlssg`) and
/// Streamline's swap chain (`crate::slfg`) take frame generation for DLSS.
pub(crate) fn chosen() -> bool {
    crate::dlssfg::xess_chosen() && !crate::slfg::ready()
}

/// Intel's swap chain is wanted for the window: chosen, and not given up.
/// With `CAIPI_XESS_IDLE_LEAVE=1`, only while frames are asked for: it presents
/// from a queue of its own, and the card stands 0.45 ms a frame behind the
/// present's copy though it generates nothing (1440p, 24/12/2026; none with
/// the plain swap chain). The driver's Reflex, which Intel's chain keeps
/// off, must stay so where nothing sleeps for it (`crate::reflex`).
pub(crate) fn wants_swap_chain() -> bool {
    chosen() && GAVE_UP.get().is_none() && (idle_kept() || STAYS.load(Relaxed) || crate::dlssfg::asked_count() != 0)
}

/// The plain swap chain was refused after Intel's had gone
/// ([`plain_refused`]): Intel's stays for the rest of the run.
static STAYS: AtomicBool = AtomicBool::new(false);

/// The window took no plain swap chain, `times` presents in a row: where
/// Intel's was left only because no frames are asked for, it comes back at the
/// next present, and stays. True the time that is decided.
pub(crate) fn plain_refused(times: u32) -> bool {
    times >= 2 && chosen() && GAVE_UP.get().is_none() && !idle_kept() && !STAYS.swap(true, Relaxed)
}

/// Intel's swap chain stays while no frames are asked for.
fn idle_kept() -> bool {
    static KEPT: OnceLock<bool> = OnceLock::new();
    *KEPT.get_or_init(|| !caipi_core::switch::on("CAIPI_XESS_IDLE_LEAVE"))
}

/// Intel's swap chain presents (the title's threads ask: one atomic load).
#[inline]
pub(crate) fn presents() -> bool {
    PRESENTS.load(Acquire)
}

/// The upscaler dispatch is to copy the frame's inputs for XeSS-FG
/// ([`crate::dlssfg::dispatched`]): Intel's swap chain presents and frames
/// are asked for.
#[inline]
pub(crate) fn wants_inputs() -> bool {
    presents() && crate::dlssfg::asked_count() != 0
}

/// Frames shown for each of the title's (0 or 1: none generated), for the
/// overlay's frame line.
pub(crate) fn shown_per_frame() -> u32 {
    if presents() { SHOWN_EACH.load(Relaxed) } else { 0 }
}

fn give_up(why: String) {
    if GAVE_UP.set(why.clone()).is_ok() {
        tracing::warn!(
            "XeSS frame generation: not used in this run: {why}; frame generation is off while it is chosen (pick \
             another generator in the menu)"
        );
    }
}

/// The swap chain [`crate::host`] made for the window is Intel's (`intel`)
/// where [`wants_swap_chain`] now says the other, or Intel's is to be made
/// again for the title's input kinds ([`REMAKE`]): whether to make it again
/// at this present. A change of choice is taken once it has stood for half
/// a second, so that going through the choices in the menu does not make
/// the window's swap chain again at each.
pub(crate) fn remake_due(intel: bool) -> bool {
    static SINCE: Mutex<Option<(bool, Instant)>> = Mutex::new(None);
    static PENDING: AtomicBool = AtomicBool::new(false);
    let want = wants_swap_chain();
    if want == intel {
        if PENDING.swap(false, Relaxed) {
            *SINCE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        return intel && REMAKE.swap(false, Relaxed);
    }
    PENDING.store(true, Relaxed);
    let mut since = SINCE.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    match *since {
        Some((asked, at)) if asked == want => now.duration_since(at) >= Duration::from_millis(500),
        _ => {
            *since = Some((want, now));
            false
        }
    }
}

fn load() -> Result<Api, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    let open = |name: &str| -> Result<_, String> {
        let path = crate::xess::runtime_path(name)?;
        let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
        // SAFETY: a terminated path.
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if module.is_null() { Err(format!("{path} did not load")) } else { Ok((module, path)) }
    };
    // XeLL first: Intel's frame generation looks for it.
    let (xell, _) = open("libxell.dll")?;
    let (fg, path) = open("libxess_fg.dll")?;
    let find = |m, name: &CStr| -> Result<usize, String> {
        // SAFETY: a loaded module and a terminated name.
        unsafe { GetProcAddress(m, name.as_ptr().cast()) }
            .map(|f| f as usize)
            .ok_or_else(|| format!("no {} in Intel's runtime", name.to_string_lossy()))
    };
    macro_rules! f {
        ($m:expr, $n:literal) => {
            // SAFETY: the SDK's export of the field's signature
            // (`xefg_swapchain.h`, `xefg_swapchain_d3d12.h`, `xell.h`).
            unsafe { std::mem::transmute::<usize, _>(find($m, $n)?) }
        };
    }
    let mut v = Version::default();
    let get_version: unsafe extern "C" fn(*mut Version) -> i32 = f!(fg, c"xefgSwapChainGetVersion");
    // SAFETY: room for the answer.
    if unsafe { get_version(&mut v) } == SUCCESS {
        let _ = VERSION.set(format!("{}.{}.{}", v.major, v.minor, v.patch));
    }
    tracing::info!(version = VERSION.get().map_or("?", String::as_str), path, "XeSS frame generation: Intel's runtime loaded");
    Ok(Api {
        create: f!(fg, c"xefgSwapChainD3D12CreateContext"),
        destroy: f!(fg, c"xefgSwapChainDestroy"),
        set_logging: f!(fg, c"xefgSwapChainSetLoggingCallback"),
        set_latency: f!(fg, c"xefgSwapChainSetLatencyReduction"),
        init_from_desc: f!(fg, c"xefgSwapChainD3D12InitFromSwapChainDesc"),
        swap_chain_ptr: f!(fg, c"xefgSwapChainD3D12GetSwapChainPtr"),
        properties: f!(fg, c"xefgSwapChainGetProperties"),
        set_interpolated: f!(fg, c"xefgSwapChainSetNumInterpolatedFrames"),
        set_enabled: f!(fg, c"xefgSwapChainSetEnabled"),
        set_ui_composition: f!(fg, c"xefgSwapChainSetUiCompositionState"),
        tag_resource: f!(fg, c"xefgSwapChainD3D12TagFrameResource"),
        tag_constants: f!(fg, c"xefgSwapChainTagFrameConstants"),
        set_present_id: f!(fg, c"xefgSwapChainSetPresentId"),
        last_status: f!(fg, c"xefgSwapChainGetLastPresentStatus"),
        xell_create: f!(xell, c"xellD3D12CreateContext"),
        xell_set_logging: f!(xell, c"xellSetLoggingCallback"),
        xell_sleep_mode: f!(xell, c"xellSetSleepMode"),
        xell_sleep: f!(xell, c"xellSleep"),
        xell_marker: f!(xell, c"xellAddMarkerData"),
    })
}

/// Intel's runtime, loaded at the first call (made only with XeSS-FG
/// chosen); `None`, given up, where it does not load.
fn api() -> Option<&'static Api> {
    match API.get_or_init(load) {
        Ok(api) => Some(api),
        Err(why) => {
            give_up(why.clone());
            None
        }
    }
}

/// What Intel's results are (`xefg_swapchain_result_t`).
fn result_name(code: i32) -> &'static str {
    match code {
        0 => "success",
        2 => "warning: old driver",
        3 => "warning: too few frames",
        4 => "warning: frame ids mismatch",
        5 => "warning: missing present status",
        6 => "warning: resource sizes mismatch",
        -1 => "unsupported device",
        -2 => "unsupported driver",
        -3 => "uninitialized",
        -4 => "invalid argument",
        -5 => "device out of memory",
        -6 => "device error",
        -7 => "not implemented",
        -8 => "invalid context",
        -9 => "operation in progress",
        -10 => "unsupported",
        -11 => "cannot load library",
        -12 => "mismatched input resources",
        -13 => "incorrect output resources",
        -14 => "incorrect input resources",
        -15 => "latency reduction unsupported",
        -16 => "latency reduction function missing",
        -17 => "HRESULT failure",
        -18 => "DXGI invalid call",
        -19 => "pointer still in use",
        -20 => "invalid descriptor heap",
        -21 => "wrong call order",
        _ => "unknown",
    }
}

unsafe extern "C" fn log(message: *const c_char, level: i32, _: *mut c_void) {
    if message.is_null() {
        return;
    }
    // SAFETY: the SDK passes a terminated message for the call.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    if level >= 3 {
        tracing::warn!(%text, "XeSS frame generation (Intel's runtime)");
    } else {
        tracing::info!(%text, "XeSS frame generation (Intel's runtime)");
    }
}

unsafe extern "C" fn xell_log(message: *const c_char, level: i32) {
    if message.is_null() {
        return;
    }
    // SAFETY: as above.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    if level >= 3 {
        tracing::warn!(%text, "XeLL");
    } else {
        tracing::info!(%text, "XeLL");
    }
}

/// The lines for the start's account of frame generation
/// (`crate::dlssfg::prepare`): with XeSS-FG chosen, Intel's runtime is
/// loaded and a context made and dropped on the host device, to say at once
/// whether the card takes it and how many frames it generates; else nothing
/// of Intel's is loaded.
pub(crate) fn prepare() -> Vec<String> {
    if !chosen() {
        return vec!["frame generation by XeSS: not loaded (Intel's runtime loads when XeSS is the frame generator chosen)".to_owned()];
    }
    let Some(host) = crate::host::host() else { return Vec::new() };
    let probed = probe(&host.device);
    vec![match probed {
        Ok(most) => format!(
            "frame generation by XeSS available: at most {most} generated to each frame of the title ({}x); XeSS-FG {}, \
             presented and paced by Intel's swap chain, made with the window's",
            most + 1,
            VERSION.get().map_or("?", String::as_str),
        ),
        Err(why) => format!("frame generation by XeSS not there: {why}"),
    }]
}

/// A context of Intel's made and dropped on `device`: the most frames it
/// generates to one of the title's on the card (`maxSupportedInterpolations`,
/// asked before a swap chain is made), or why there are none.
fn probe(device: &ID3D12Device) -> Result<u32, String> {
    if let Some(why) = GAVE_UP.get() {
        return Err(why.clone());
    }
    let api = api().ok_or_else(|| GAVE_UP.get().cloned().unwrap_or_default())?;
    let mut fg = null_mut();
    // SAFETY: the host device and room for the handle.
    let code = unsafe { (api.create)(device.as_raw(), &mut fg) };
    if code < SUCCESS || fg.is_null() {
        let why = format!("Intel's runtime takes no context on this card ({code}, {})", result_name(code));
        give_up(why.clone());
        return Err(why);
    }
    let mut props = Properties::default();
    // SAFETY: a made context and room for the answer.
    let code = unsafe { (api.properties)(fg, &mut props) };
    // SAFETY: the context just made, used by nothing else.
    unsafe { (api.destroy)(fg) };
    let most = if code >= SUCCESS { props.max_supported_interpolations.max(1) } else { 1 };
    MOST.store(most, Relaxed);
    Ok(most)
}

/// The running swap chain of Intel's: its context, the present id it was
/// last given, and what it was made and set with.
struct Running {
    fg: Handle,
    /// The present id of the frame being presented.
    id: u32,
    flags: u32,
    most: u32,
    interpolated: u32,
    enabled: bool,
    /// The time between the title's presents, smoothed, for
    /// `frameRenderTime` (Intel's pacer on cards not Intel's).
    step_ms: f32,
    last: Option<Instant>,
    meter: Meter,
}

// SAFETY: Intel's context is thread-safe for what is called on it here
// (`xess_fg_developer_guide`, "Multithreading"), under this lock.
unsafe impl Send for Running {}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

/// What a log line every 5 s says of the presents through Intel's swap
/// chain: the times between them, the pictures shown, and the frames
/// generation paused for.
struct Meter {
    start: Instant,
    last: Option<Instant>,
    presents: u32,
    shown: u64,
    longest_ms: f32,
    over_50: u32,
    untagged: u32,
    pauses: u32,
}

impl Meter {
    fn new() -> Meter {
        Meter { start: Instant::now(), last: None, presents: 0, shown: 0, longest_ms: 0.0, over_50: 0, untagged: 0, pauses: 0 }
    }

    fn presented(&mut self, shown: u32) {
        let now = Instant::now();
        if let Some(last) = self.last {
            let ms = now.duration_since(last).as_secs_f32() * 1000.0;
            self.longest_ms = self.longest_ms.max(ms);
            self.over_50 += u32::from(ms > 50.0);
        }
        self.last = Some(now);
        self.presents += 1;
        self.shown += u64::from(shown.max(1));
        let secs = now.duration_since(self.start).as_secs_f64();
        if secs >= 5.0 {
            tracing::info!(
                "XeSS frame generation: {:.1} presents a second, {:.1} pictures shown; between presents longest {:.1} ms, \
                 {} over 50 ms; {} without inputs, {} paused",
                f64::from(self.presents) / secs,
                self.shown as f64 / secs,
                self.longest_ms,
                self.over_50,
                self.untagged,
                self.pauses,
            );
            if let Some(even) = even::line() {
                tracing::info!("XeSS frame generation: {even}");
            }
            let last = self.last;
            *self = Meter::new();
            self.last = last;
        }
    }
}

/// The XeLL context, made once on `device` with latency reduction on.
fn xell(api: &Api, device: &ID3D12Device) -> Option<Handle> {
    let made = XELL.load(Acquire);
    if made != 0 {
        return Some(made as Handle);
    }
    let mut xell = null_mut();
    // SAFETY: the host device and room for the handle.
    let code = unsafe { (api.xell_create)(device.as_raw(), &mut xell) };
    if code != SUCCESS || xell.is_null() {
        give_up(format!("Intel's latency library (XeLL), which XeSS-FG needs, takes no context on this card ({code})"));
        return None;
    }
    // SAFETY: a made XeLL context. Latency reduction on (`bLowLatencyMode`):
    // Intel's swap chain generates nothing while it is off ("Frame
    // generation will be disabled if XeLL is not initialized and enabled",
    // `xess_fg_developer_guide`). No frame limit: the layer's clock caps
    // the title's rate.
    unsafe {
        (api.xell_set_logging)(xell, LOG_WARNING, xell_log);
        (api.xell_sleep_mode)(xell, &SleepParams { minimum_interval_us: 0, bits: 1 });
    }
    XELL.store(xell as usize, Release);
    tracing::info!("XeLL: latency reduction on (in place of Reflex while Intel's swap chain presents)");
    Some(xell)
}

/// Intel's proxy swap chain for `hwnd` in place of a plain one, where
/// XeSS-FG is chosen ([`wants_swap_chain`]); `None` (chosen or not) leaves
/// the plain one to the caller, and a failure gives XeSS-FG up for the run.
/// Made on `queue`, the one the frame's lists run on, and with no swap
/// chain of the window's left (the caller's).
pub(crate) fn swap_chain(
    factory: &IDXGIFactory2,
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    hwnd: HWND,
    desc: &DXGI_SWAP_CHAIN_DESC1,
) -> Option<IDXGISwapChain3> {
    if !wants_swap_chain() {
        return None;
    }
    if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        // `xess_fg_developer_guide`, "HDR Display Support".
        give_up("Intel's swap chain takes no 16-bit floating point (scRGB) HDR output; HDR10 or SDR only".to_owned());
        return None;
    }
    let api = api()?;
    let xell = xell(api, device)?;
    let mut fg = null_mut();
    // SAFETY: the host device and room for the handle.
    let code = unsafe { (api.create)(device.as_raw(), &mut fg) };
    if code < SUCCESS || fg.is_null() {
        give_up(format!("Intel's runtime takes no context on this card ({code}, {})", result_name(code)));
        return None;
    }
    let flags = match FLAGS.load(Relaxed) {
        u32::MAX => INIT_INVERTED_DEPTH,
        seen => seen,
    };
    let params = InitParams {
        application_swap_chain: null_mut(),
        init_flags: flags,
        // The most the card offers (a number past it is refused); the count
        // asked is set within it at each frame.
        max_interpolated_frames: MOST_SUPPORTED,
        creation_node_mask: 0,
        visible_node_mask: 0,
        temp_buffer_heap: null_mut(),
        buffer_heap_offset: 0,
        temp_texture_heap: null_mut(),
        texture_heap_offset: 0,
        pipeline_library: null_mut(),
        ui_mode: UI_MODE_AUTO,
    };
    let mut chain = null_mut();
    // SAFETY: live handles; the description, factory and queue outlive the
    // call; no swap chain of ours is left on the window.
    let code = unsafe {
        (api.set_logging)(fg, LOG_WARNING, log, null_mut());
        (api.set_latency)(fg, xell);
        let code = even::watched(device, factory, || (api.init_from_desc)(fg, hwnd, desc, null(), queue.as_raw(), factory.as_raw(), &params));
        if code >= SUCCESS { (api.swap_chain_ptr)(fg, &IDXGISwapChain4::IID, &mut chain) } else { code }
    };
    if code < SUCCESS || chain.is_null() {
        // SAFETY: the context made above, holding no swap chain of ours.
        unsafe { (api.destroy)(fg) };
        give_up(format!("Intel's swap chain could not be made ({code}, {})", result_name(code)));
        return None;
    }
    // SAFETY: the SDK hands out an IDXGISwapChain4 with a reference for us.
    let swap_chain: IDXGISwapChain3 = match unsafe { IDXGISwapChain4::from_raw(chain) }.cast() {
        Ok(sc) => sc,
        Err(e) => {
            // SAFETY: the proxy's reference is gone with the cast's error.
            unsafe { (api.destroy)(fg) };
            give_up(format!("Intel's swap chain is no IDXGISwapChain3 ({e})"));
            return None;
        }
    };
    let mut props = Properties::default();
    // SAFETY: a made context and room for the answer.
    let most = if unsafe { (api.properties)(fg, &mut props) } >= SUCCESS { props.max_supported_interpolations.max(1) } else { 1 };
    MOST.store(most, Relaxed);
    let composition = crate::perf_flags::xefg_ui_composition();
    if composition {
        // SAFETY: a made context.
        unsafe { (api.set_ui_composition)(fg, UI_COMPOSITION_ENABLED) };
    }
    tracing::info!(
        version = VERSION.get().map_or("?", String::as_str),
        most_generated = most,
        flags,
        ui_composition = composition,
        format = desc.Format.0,
        width = desc.Width,
        height = desc.Height,
        "XeSS frame generation: Intel's swap chain presents (generation enabled at the first frame with the upscaler's inputs)"
    );
    *held() = Some(Running {
        fg,
        id: 0,
        flags,
        most,
        interpolated: 0,
        enabled: false,
        step_ms: 0.0,
        last: None,
        meter: Meter::new(),
    });
    SHOWN_EACH.store(0, Relaxed);
    PRESENTS.store(true, Release);
    Some(swap_chain)
}

/// After [`crate::host`] has let go of Intel's swap chain (every reference
/// of ours, nothing of ours in flight): its context is destroyed, which
/// releases the window's own swap chain. XeLL's context stays for the next.
pub(crate) fn shut_down() {
    PRESENTS.store(false, Release);
    SHOWN_EACH.store(0, Relaxed);
    let Some(r) = held().take() else { return };
    even::gone();
    let Some(Ok(api)) = API.get() else { return };
    // SAFETY: the context, no longer used: no reference of ours to its
    // swap chain is left.
    let code = unsafe { (api.destroy)(r.fg) };
    if code < SUCCESS {
        tracing::warn!(code, result = result_name(code), "XeSS frame generation: Intel's swap chain did not go");
    } else {
        tracing::info!("XeSS frame generation: Intel's swap chain gone; the layer's presents the window again");
    }
}

fn flat(m: [[f32; 4]; 4]) -> [f32; 16] {
    let mut out = [0.0; 16];
    for (i, row) in m.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(row);
    }
    out
}

/// The input kinds of a frame (`INIT_*`).
fn flags_of(depth_inverted: bool, vectors_jittered: bool, vectors_at_output: bool) -> u32 {
    (if depth_inverted { INIT_INVERTED_DEPTH } else { 0 })
        | (if vectors_jittered { INIT_JITTERED_MV } else { 0 })
        | (if vectors_at_output { INIT_HIGH_RES_MV } else { 0 })
}

/// Smooths the time between the title's presents (`frameRenderTime`): 0
/// until there is one, and a step of over 200 ms (a load, a pause) not
/// taken.
fn smoothed(step_ms: f32, now_ms: f32) -> f32 {
    if !(now_ms > 0.0 && now_ms <= 200.0) {
        return step_ms;
    }
    if step_ms == 0.0 { now_ms } else { step_ms + (now_ms - step_ms) * 0.1 }
}

/// Tags the frame about to be presented as present id `frame` (its number,
/// [`crate::reflex::presenting`]) on `list`, the one that copies it into the
/// back buffer of `size`: its depth and motion vectors, its colour without
/// the interface (`hudless`, ours, at rest in `COPY_DEST`, of the back
/// buffer's size and format) where there is one, and its constants. With no
/// frames asked, or no inputs (no dispatch of the layer's upscaler this
/// frame) generation pauses.
///
/// Returns what the list must hold until it has run: Intel's swap chain
/// records its copies of them into `list`, and their other holders may let
/// go of them before it runs.
#[must_use]
pub(crate) fn tag(
    list: &ID3D12GraphicsCommandList,
    frame: u64,
    hudless: Option<&ID3D12Resource>,
    size: [u32; 2],
    format: DXGI_FORMAT,
) -> Vec<ID3D12Resource> {
    let mut running = held();
    let Some(r) = running.as_mut() else { return Vec::new() };
    let Some(Ok(api)) = API.get() else { return Vec::new() };
    // (0, no number: never while XeLL takes the frames, `crate::reflex`;
    // then one of the swap chain's own.)
    r.id = if frame != 0 { frame as u32 } else { r.id.wrapping_add(1) };
    let now = Instant::now();
    if let Some(last) = r.last.replace(now) {
        r.step_ms = smoothed(r.step_ms, now.duration_since(last).as_secs_f32() * 1000.0);
    }
    let asked = crate::dlssfg::asked_count().min(r.most);
    if asked == 0 || format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        set_enabled(api, r, false);
        return Vec::new();
    }
    if asked != r.interpolated {
        // SAFETY: a live context; a count within what it was made for.
        let code = unsafe { (api.set_interpolated)(r.fg, asked) };
        tracing::info!(generated = asked, times = asked + 1, code, "XeSS frame generation: frames generated to each of the title's");
        r.interpolated = asked;
    }
    let Some(input) = crate::dlssfg::take_for_xefg() else {
        r.meter.untagged += 1;
        set_enabled(api, r, false);
        return Vec::new();
    };
    let want = flags_of(input.depth_inverted, input.vectors_jittered, input.vectors_at_output);
    if want != r.flags {
        FLAGS.store(want, Relaxed);
        if REMAKES.fetch_add(1, Relaxed) < MOST_REMAKES {
            tracing::info!(made = r.flags, frame = want, "XeSS frame generation: the title's depth or motion vectors are of another kind; Intel's swap chain is made again for them");
            REMAKE.store(true, Relaxed);
        } else {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(made = r.flags, frame = want, "XeSS frame generation: the title's depth or motion vectors keep changing kind; frames presented as they are (said once)");
            }
        }
        set_enabled(api, r, false);
        return vec![input.depth, input.vectors];
    }
    let tag = |kind: u32, res: &ID3D12Resource, size: [u32; 2], state: D3D12_RESOURCE_STATES| ResourceData {
        kind,
        validity: RV_ONLY_NOW,
        base: [0, 0],
        size,
        resource: res.as_raw(),
        incoming_state: state.0,
    };
    let rest = crate::dlssfg::XEFG_INPUT_STATE;
    let (view, projection) = input.camera;
    let constants = FrameConstants {
        view: flat(view),
        projection: flat(projection),
        jitter: input.jitter,
        motion_scale: input.vectors_scale.map(|v| if v == 0.0 { 1.0 } else { v }),
        reset_history: u32::from(input.reset),
        frame_render_time: if crate::perf_flags::xefg_frame_time() { r.step_ms } else { 0.0 },
    };
    let raw = list.as_raw();
    let mut hold = vec![input.depth.clone(), input.vectors.clone()];
    // SAFETY: a live context and an open list; the resources are held by
    // the list until it has run (the caller holds what is returned).
    let code = unsafe {
        let mut code = (api.tag_resource)(r.fg, raw, r.id, &tag(RES_DEPTH, &input.depth, input.vectors_size, rest));
        if code >= SUCCESS {
            code = (api.tag_resource)(r.fg, raw, r.id, &tag(RES_MOTION_VECTOR, &input.vectors, input.vectors_size, rest));
        }
        if code >= SUCCESS
            && let Some(hudless) = hudless
        {
            code = (api.tag_resource)(r.fg, raw, r.id, &tag(RES_HUDLESS_COLOR, hudless, size, D3D12_RESOURCE_STATE_COPY_DEST));
            hold.push(hudless.clone());
        }
        if code >= SUCCESS {
            code = (api.tag_constants)(r.fg, r.id, &constants);
        }
        code
    };
    if code < SUCCESS {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(code, result = result_name(code), "XeSS frame generation: a frame could not be tagged; presented as it is (said once)");
        }
        set_enabled(api, r, false);
        return hold;
    }
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        tracing::info!(
            motion_vectors = ?input.vectors_size,
            back_buffer = ?size,
            hudless = hudless.is_some(),
            camera = input.has_camera,
            jitter = ?input.jitter,
            mvec_scale = ?input.vectors_scale,
            flags = r.flags,
            "XeSS frame generation: the first frame tagged"
        )
    });
    set_enabled(api, r, true);
    hold
}

fn set_enabled(api: &Api, r: &mut Running, on: bool) {
    if r.enabled != on {
        // SAFETY: a live context.
        let code = unsafe { (api.set_enabled)(r.fg, u32::from(on)) };
        if on && code < SUCCESS {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(code, result = result_name(code), "XeSS frame generation: Intel's swap chain refused to generate (said once)");
            }
        }
        r.enabled = on;
        if !on {
            r.meter.pauses += 1;
            SHOWN_EACH.store(0, Relaxed);
        }
    }
}

/// Right before the present call: the frame's id handed to the swap chain.
pub(crate) fn before_present() {
    let running = held();
    let Some(r) = running.as_ref() else { return };
    let Some(Ok(api)) = API.get() else { return };
    // SAFETY: a live context.
    unsafe { (api.set_present_id)(r.fg, r.id) };
}

/// Right after the present call: what the present showed.
pub(crate) fn after_present() {
    let mut running = held();
    let Some(r) = running.as_mut() else { return };
    let Some(Ok(api)) = API.get() else { return };
    let mut status = PresentStatus::default();
    // SAFETY: a live context and room for the answer.
    unsafe { (api.last_status)(r.fg, &mut status) };
    r.meter.presented(status.frames_presented);
    if r.enabled && status.frame_gen_result < SUCCESS {
        // The first few: generation is enabled again at the next frame
        // tagged, so a lasting failure would say it every other frame.
        static SAID: AtomicU32 = AtomicU32::new(0);
        if SAID.fetch_add(1, Relaxed) < 20 {
            tracing::warn!(
                result = status.frame_gen_result,
                what = result_name(status.frame_gen_result),
                "XeSS frame generation: generating failed; paused for this frame"
            );
        }
        set_enabled(api, r, false);
        return;
    }
    if status.frames_presented > 1 {
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| tracing::info!(shown = status.frames_presented, "XeSS frame generation: generating"));
    }
    SHOWN_EACH.store(if r.enabled { status.frames_presented } else { 0 }, Relaxed);
}

/// XeLL's wait before the frame numbered `frame` (a game tick's, from
/// [`crate::reflex`] while Intel's swap chain presents): the first XeLL
/// call with a new frame id.
pub(crate) fn xell_sleep(frame: u64) {
    let xell = XELL.load(Acquire);
    let Some(Ok(api)) = API.get() else { return };
    if xell == 0 {
        return;
    }
    SLEPT[frame as usize % SLEPT.len()].store(frame, Relaxed);
    // SAFETY: the XeLL context, kept for the run.
    unsafe { (api.xell_sleep)(xell as Handle, frame as u32) };
}

/// XeLL's marker `kind` (NVAPI's numbering, which is XeLL's) of the frame
/// numbered `frame`, where XeLL slept on it ([`xell_sleep`]).
pub(crate) fn xell_marker(frame: u64, kind: u32) {
    let xell = XELL.load(Acquire);
    if xell == 0 || frame == 0 || SLEPT[frame as usize % SLEPT.len()].load(Relaxed) != frame {
        return;
    }
    let Some(Ok(api)) = API.get() else { return };
    // SAFETY: as above.
    unsafe { (api.xell_marker)(xell as Handle, frame as u32, kind) };
}

/// For the settings menu, with XeSS-FG chosen (`crate::dlssfg::status`):
/// how it stands, or why it does not run.
pub(crate) fn status(asked: u32) -> String {
    if let Some(why) = GAVE_UP.get() {
        return format!("Intel XeSS frame generation is not there: {why}. Frame generation is off; pick another generator.");
    }
    if crate::slfg::ready() {
        return "Streamline's swap chain is in this run (CAIPI_FG_BACKEND=streamline): DLSS generates, not XeSS.".to_owned();
    }
    if asked == 0 && !idle_kept() {
        return String::new();
    }
    if !presents() {
        return "Intel XeSS frame generation: its swap chain is made in place of the window's at the next present.".to_owned();
    }
    if asked == 0 {
        return String::new();
    }
    if !crate::dlss::on() && !crate::taafg::on() {
        return caipi_core::i18n::text("status.fg_needs_upscaler").to_owned();
    }
    let most = MOST.load(Relaxed).max(1);
    let count = asked.min(most);
    let version = VERSION.get().map_or("?", String::as_str);
    let mut said = match SHOWN_EACH.load(Relaxed) {
        shown if shown > 1 => format!(
            "Intel XeSS {version} generates {count} to each frame ({}x), presented and paced by Intel's swap chain; XeLL in place of Reflex.",
            count + 1
        ),
        _ => format!("Intel XeSS {version}: on, waiting for the upscaler's frames."),
    };
    if asked > most {
        said.push_str(&format!(" Its most on this card is {}x (Intel: 3x and 4x on Intel Arc only).", most + 1));
    }
    said
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_input_kinds_follow_the_title() {
        assert_eq!(flags_of(true, false, false), INIT_INVERTED_DEPTH);
        assert_eq!(flags_of(false, true, true), INIT_JITTERED_MV | INIT_HIGH_RES_MV);
        assert_eq!(flags_of(false, false, false), 0);
    }

    #[test]
    fn the_frame_time_is_smoothed_and_skips_pauses() {
        assert_eq!(smoothed(0.0, 33.3), 33.3);
        assert!((smoothed(33.3, 43.3) - 34.3).abs() < 1e-4);
        assert_eq!(smoothed(33.3, 500.0), 33.3, "a load or a pause is not the frame time");
        assert_eq!(smoothed(33.3, 0.0), 33.3);
        assert_eq!(smoothed(0.0, f32::NAN), 0.0);
    }

    #[test]
    fn matrices_are_laid_out_row_by_row() {
        let m = [[1.0, 2.0, 3.0, 4.0], [5.0, 6.0, 7.0, 8.0], [9.0, 10.0, 11.0, 12.0], [13.0, 14.0, 15.0, 16.0]];
        assert_eq!(flat(m)[3], 4.0);
        assert_eq!(flat(m)[12], 13.0, "translation in the fourth row, as Intel's row-major view matrix has it");
    }

    #[test]
    fn markers_go_only_to_frames_xell_slept_on() {
        // No XeLL context in a test: nothing is called, and nothing panics.
        xell_marker(0, 0);
        xell_marker(12, 1);
        assert_eq!(SLEPT[12 % SLEPT.len()].load(Relaxed), 0);
    }

    #[test]
    fn results_are_named() {
        assert_eq!(result_name(0), "success");
        assert_eq!(result_name(-12), "mismatched input resources");
        assert_eq!(result_name(-999), "unknown");
    }
}
