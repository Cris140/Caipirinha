//! The card this renderer draws with (`docs/PC_RENDER.md`, "The card"): what it has to be able to do, its device and the queue for graphics, both of
//! which those outside make ([`born`], [`set`]).
//!
//! A console has one chip, and the game was built for it. A PC has any card, so what the game takes for granted is asked here, once and before
//! anything is made: a card that is not enough is told all it lacks.
//!
//! What is to watch over the device (`CAIPI_D3D12_DEBUG`, `CAIPI_D3D12_DRED`) has to be there before it: that is with those outside, too.
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, PCSTR};

use super::sampler_places;
use crate::d3d::err;

/// What this renderer cannot do without, as far as a device says it can.
#[derive(Clone, Copy, Debug, Default)]
struct Can {
    /// Shader models, 0x66 and so on; the tiers of the rest.
    model: i32,
    binding: i32,
    tiles: i32,
    mesh: i32,
    rays: i32,
    barriers: bool,
    /// (It does without: [`written_in_place`].)
    in_place: bool,
}

/// What the device says about one group of what it can; noughts if it does not know the group.
///
/// # Safety
/// `T` is the structure for `group`.
unsafe fn asked<T: Default>(device: &ID3D12Device, group: D3D12_FEATURE) -> T {
    let mut said = T::default();
    // SAFETY: the caller's: a structure of the size the query writes.
    let known = unsafe { device.CheckFeatureSupport(group, (&raw mut said).cast(), size_of::<T>() as u32) }.is_ok();
    if known { said } else { T::default() }
}

impl Can {
    fn of(device: &ID3D12Device) -> Can {
        // (This one says how much of what it is asked for there is.)
        let mut model = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
        // SAFETY: plain queries, each with the structure it is for.
        unsafe {
            let known = device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut model).cast(), size_of_val(&model) as u32).is_ok();
            let plain: D3D12_FEATURE_DATA_D3D12_OPTIONS = asked(device, D3D12_FEATURE_D3D12_OPTIONS);
            Can {
                model: if known { model.HighestShaderModel.0 } else { 0 },
                binding: plain.ResourceBindingTier.0,
                tiles: plain.TiledResourcesTier.0,
                mesh: asked::<D3D12_FEATURE_DATA_D3D12_OPTIONS7>(device, D3D12_FEATURE_D3D12_OPTIONS7).MeshShaderTier.0,
                rays: asked::<D3D12_FEATURE_DATA_D3D12_OPTIONS5>(device, D3D12_FEATURE_D3D12_OPTIONS5).RaytracingTier.0,
                barriers: asked::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>(device, D3D12_FEATURE_D3D12_OPTIONS12).EnhancedBarriersSupported.as_bool(),
                in_place: asked::<D3D12_FEATURE_DATA_D3D12_OPTIONS16>(device, D3D12_FEATURE_D3D12_OPTIONS16).GPUUploadHeapSupported.as_bool(),
            }
        }
    }

    fn has_dxr11(&self) -> bool {
        self.rays >= D3D12_RAYTRACING_TIER_1_1.0
    }

    fn lacks(&self) -> Vec<&'static str> {
        [
            (self.model >= D3D_SHADER_MODEL_6_6.0, "programs of shader model 6.6"),
            (self.binding >= D3D12_RESOURCE_BINDING_TIER_3.0, "room for a million views at once (resource binding tier 3)"),
            (self.tiles >= D3D12_TILED_RESOURCES_TIER_2.0, "memory filled in piece by piece (tiled resources tier 2)"),
            (self.mesh >= D3D12_MESH_SHADER_TIER_1.0, "mesh shaders"),
            (self.barriers, "enhanced barriers"),
        ]
        .into_iter()
        .filter(|(can, _)| !can)
        .map(|(_, what)| what)
        .collect()
    }
}

/// The card's device and the queue for graphics, once [`set`] has them, and the bytes of memory it has.
pub(super) struct Card {
    pub(super) device: ID3D12Device,
    pub(super) graphics: ID3D12CommandQueue,
    pub(super) memory: u64,
    pub(super) vendor: u32,
}

static CARD: OnceLock<Card> = OnceLock::new();

pub(super) fn get() -> Option<&'static Card> {
    CARD.get()
}

/// True on NVIDIA GPUs (vendor ID `0x10DE`), or when no card has been registered yet (unit tests).
pub(super) fn is_nvidia() -> bool {
    CARD.get().is_none_or(|c| c.vendor == 0x10DE)
}

/// What this process has of the card's own memory, and how much of it Windows gives it (beyond that, some of it is put away elsewhere).
pub(super) fn memory_used() -> Option<[u64; 2]> {
    memory_of(DXGI_MEMORY_SEGMENT_GROUP_LOCAL)
}

/// So much of what Windows gives us is left free, or the card's memory is short.
const SHORT: u64 = 768 << 20;
static IS_SHORT: AtomicBool = AtomicBool::new(false);
static NEAR_BUDGET: AtomicBool = AtomicBool::new(false);

/// A frame ended: whether the card's memory is short is looked at anew.
pub(super) fn look() {
    let local = memory_used();
    IS_SHORT.store(local.is_some_and(|[used, room]| used + SHORT > room), Relaxed);
    NEAR_BUDGET.store(local.is_some_and(|[used, room]| room.saturating_sub(used) < 2 * SHORT), Relaxed);
}

/// Whether the card's memory is short: what is only kept for the next one who might want it goes back at once then.
pub(super) fn short() -> bool {
    IS_SHORT.load(Relaxed)
}

/// True when remaining dedicated VRAM headroom is within `2 * SHORT` (PengVIn adaptive RT memory).
pub(super) fn near_budget() -> bool {
    NEAR_BUDGET.load(Relaxed)
}

/// Memory of the card's that the processor writes in place.
const ON_CARD: D3D12_HEAP_PROPERTIES = D3D12_HEAP_PROPERTIES {
    Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
    CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
    MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
    CreationNodeMask: 0,
    VisibleNodeMask: 0,
};
/// Ordinary memory, which the card reads across the bus.
const BESIDE: D3D12_HEAP_PROPERTIES = D3D12_HEAP_PROPERTIES {
    Type: D3D12_HEAP_TYPE_CUSTOM,
    CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
    MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
    CreationNodeMask: 0,
    VisibleNodeMask: 0,
};

/// A card with less memory than this is a small one.
const SMALL: u64 = 10 << 30;
static IS_SMALL: AtomicBool = AtomicBool::new(false);
/// The card has no memory the processor writes in place, or none is wanted.
static ALL_BESIDE: AtomicBool = AtomicBool::new(false);

/// Where what the processor writes and the card reads goes. On the card, where a card has such memory: that takes a large window to it (Resizable BAR), a
/// driver and a Windows that know of it, and there are cards enough without. For those it is ordinary memory: slower for the card, and right.
///
/// `CAIPI_PC_OWN_MEMORY`: `1` has it all in ordinary memory, `0` none of it that need not be.
pub(super) fn written_in_place() -> D3D12_HEAP_PROPERTIES {
    if ALL_BESIDE.load(Relaxed) { BESIDE } else { ON_CARD }
}

/// The same for what comes bit by bit as the game goes on. On a small card that is about to be full it goes beside it: what is on the card already stays
/// there, and Windows need not put away what a frame draws into.
pub(super) fn written_in_place_later() -> D3D12_HEAP_PROPERTIES {
    if IS_SMALL.load(Relaxed) && short() { BESIDE } else { written_in_place() }
}

/// Whether memory like that is on the card.
pub(super) fn is_on_card(memory: &D3D12_HEAP_PROPERTIES) -> bool {
    memory.MemoryPoolPreference != D3D12_MEMORY_POOL_L0
}

/// Ensures writes go to ordinary L0 write-back memory when the card does not support GPU upload heaps (ReBAR off / Turing).
pub(super) fn force_beside() {
    ALL_BESIDE.store(true, Relaxed);
}

/// How the switch and the card's word go together: whether all of it is beside the card, and whether some may come to be.
fn beside(says: Option<&str>, in_place: bool, memory: u64) -> (bool, bool) {
    let says = says.map(str::trim);
    (says == Some("1") || !in_place, says != Some("0") && memory != 0 && memory < SMALL)
}

/// What is kept for so long with nothing in it is not wanted any more.
const KEPT: Duration = Duration::from_secs(5);

/// Whether memory nothing has been in since then goes back to the card. (By the clock and not by frames alone: those are longest when there is not
/// enough memory.)
pub(super) fn is_done_with(since: Instant) -> bool {
    short() || since.elapsed() >= KEPT
}

/// This memory of the card's is to stay there when there is not enough for everybody. Windows puts away what counts least, and what it put away lies
/// in ordinary memory then, which the card reads fifty times slower, long after there is room again. By itself it holds textures that are drawn to
/// above all the rest; what a frame cannot do without comes to them or above them (`above`), and the textures of the files are the first to go.
pub(super) fn stays(device: &ID3D12Device, heap: &ID3D12Heap, above: bool) {
    let how = if above { D3D12_RESIDENCY_PRIORITY_MAXIMUM } else { D3D12_RESIDENCY_PRIORITY_HIGH };
    // SAFETY: a live heap; both lists live for the call. (If it fails the heap counts as others do.)
    let _ = unsafe { device.cast::<ID3D12Device1>().and_then(|d| d.SetResidencyPriority(1, &heap.cast().ok(), &how)) };
}

/// The bytes in the card's memory, how many there is room for, and how many lie beside it: ordinary memory the card reads, slowly. Some are there on
/// purpose, and what was put away for want of room comes on top.
pub(super) fn memory() -> Option<[u64; 3]> {
    let ([used, room], [beside, _]) = (memory_used()?, memory_of(DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL)?);
    Some([used, room, beside])
}

/// The same in a few words, for the log.
pub(super) fn memory_line([used, room, beside]: [u64; 3]) -> String {
    let strayed = super::strayed::bytes();
    let moved = if strayed < super::strayed::WORTH_A_WORD {
        String::new()
    } else {
        format!(" ({} MiB of the card's moved out by Windows)", strayed >> 20)
    };
    format!("{} of {} MiB on the card, {} beside it{moved}", used >> 20, room >> 20, beside >> 20)
}

/// What this process has of one kind of memory, and what Windows gives it.
fn memory_of(kind: DXGI_MEMORY_SEGMENT_GROUP) -> Option<[u64; 2]> {
    static ADAPTER: OnceLock<Option<IDXGIAdapter3>> = OnceLock::new();
    let device = &get()?.device;
    // SAFETY: plain creations and questions.
    let adapter = ADAPTER.get_or_init(|| unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        factory.EnumAdapterByLuid(device.GetAdapterLuid()).ok()
    });
    let mut said = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    // SAFETY: as above.
    unsafe { adapter.as_ref()?.QueryVideoMemoryInfo(0, kind, &mut said) }.ok()?;
    Some([said.CurrentUsage, if kind == DXGI_MEMORY_SEGMENT_GROUP_LOCAL { room_as_if(said.Budget) } else { said.Budget }])
}

/// `CAIPI_PC_CARD_MEMORY`: the card is taken for one with no more than so many MiB. For looking at what a small one gets, on one that is not.
pub(super) fn as_if(bytes: u64) -> u64 {
    bytes.min(most())
}

/// The same for what Windows gives us of its memory: about seven eighths of all.
pub(super) fn room_as_if(room: u64) -> u64 {
    room.min(most() / 8 * 7)
}

fn most() -> u64 {
    static MOST: OnceLock<u64> = OnceLock::new();
    *MOST.get_or_init(|| std::env::var("CAIPI_PC_CARD_MEMORY").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&v| v != 0).map_or(u64::MAX, |v| v << 20))
}

/// A message of the debug layer's without its numbers: one says the same of many objects.
fn kind(text: &str) -> String {
    let number = |word: &str| word.starts_with("0x") || word.bytes().all(|c| c.is_ascii_digit());
    text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|word| !number(word)).collect::<Vec<_>>().join(" ")
}

/// What the debug layer says goes into the log: what it says of many objects for the first two of them, and so many different things at the most.
fn hear(device: &ID3D12Device) {
    const TIMES: usize = 2;
    const KINDS: usize = 500;
    unsafe extern "system" fn said(_: D3D12_MESSAGE_CATEGORY, severity: D3D12_MESSAGE_SEVERITY, id: D3D12_MESSAGE_ID, text: PCSTR, _: *mut c_void) {
        static HEARD: Mutex<BTreeMap<(i32, String), usize>> = Mutex::new(BTreeMap::new());
        if severity.0 > D3D12_MESSAGE_SEVERITY_WARNING.0 {
            return;
        }
        // SAFETY: the layer's text, there until this returns.
        let text = unsafe { text.to_string() }.unwrap_or_default();
        let mut heard = HEARD.lock().unwrap_or_else(PoisonError::into_inner);
        let kinds = heard.len();
        let times = heard.entry((id.0, kind(&text))).or_default();
        *times += 1;
        if *times <= TIMES && kinds < KINDS {
            drop(heard);
            // (It also has something to say while a thread goes, which can write no log any more.)
            let _ = std::panic::catch_unwind(|| tracing::warn!("PC renderer: Direct3D's debug layer ({}): {text}", id.0));
        }
    }
    if std::env::var_os("CAIPI_D3D12_DEBUG").is_some()
        && let Ok(messages) = device.cast::<ID3D12InfoQueue1>()
    {
        let mut kept = 0;
        // SAFETY: a function that is always there.
        let heard = unsafe { messages.RegisterMessageCallback(Some(said), D3D12_MESSAGE_CALLBACK_FLAG_NONE, std::ptr::null_mut(), &mut kept) };
        tracing::info!("PC renderer: Direct3D's debug layer watches{}", if heard.is_ok() { "; what it says stands here" } else { "" });
    }
}

/// (Kept, so that the samplers keep their places.)
static SAMPLERS: OnceLock<Vec<ID3D12RootSignature>> = OnceLock::new();

/// The device is new, and nothing else has been made with it: whether it can do all it takes (an error says what it lacks), and what has to come first.
pub(super) fn born(device: &ID3D12Device) -> Result<(), String> {
    let can = Can::of(device);
    let lacks = can.lacks();
    if !lacks.is_empty() {
        return Err(format!("the card does not have {}", lacks.join(", ")));
    }
    if !can.has_dxr11() {
        super::soft_rt::enable("GPU lacks DXR 1.1 (e.g. GTX 16xx)");
    } else if super::soft_rt::forced() {
        super::soft_rt::enable("CAIPI_PC_SOFT_RT=1");
    }
    tracing::info!("PC renderer: what the card can do: {can:x?}");
    let (all, _) = beside(std::env::var("CAIPI_PC_OWN_MEMORY").ok().as_deref(), can.in_place, 0);
    ALL_BESIDE.store(all, Relaxed);
    if all {
        tracing::warn!(
            can.in_place,
            "PC renderer: what the processor writes for the card lies in ordinary memory, which is slower. (Memory on the card for that takes Resizable BAR in the \
             computer's firmware and Windows 11 24H2.)"
        );
    }
    hear(device);
    let samplers = sampler_places::take(device)?;
    // (What the game's heaps are made of is opened from here on, before the game has it.)
    crate::system::pieces::open_with(device)?;
    SAMPLERS.set(samplers).map_err(|_| "there was a device before this one".into())
}

/// This device, which was [`born`], is drawn with from here on, and `graphics` is its queue for graphics.
pub(super) fn set(device: &ID3D12Device, graphics: &ID3D12CommandQueue) -> Result<(), String> {
    if SAMPLERS.get().is_none() {
        return Err("nobody said that the device was made (device_born)".into());
    }
    // SAFETY: plain creations and queries.
    let (said, driver) = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err("the list of graphics cards"))?;
        let card: IDXGIAdapter1 = factory.EnumAdapterByLuid(device.GetAdapterLuid()).map_err(err("the device's card"))?;
        (card.GetDesc1().map_err(err("the device's card"))?, card.CheckInterfaceSupport(&IDXGIDevice::IID).unwrap_or(0) as u64)
    };
    let name = String::from_utf16_lossy(&said.Description).trim_end_matches('\0').to_owned();
    let version: Vec<_> = (0..4).rev().map(|i| (driver >> (16 * i) & 0xffff).to_string()).collect();
    tracing::info!("PC renderer: the card: {name}, {} MiB, driver {}", said.DedicatedVideoMemory >> 20, version.join("."));
    let card = Card { device: device.clone(), graphics: graphics.clone(), memory: as_if(said.DedicatedVideoMemory as u64), vendor: said.VendorId };
    IS_SMALL.store(beside(std::env::var("CAIPI_PC_OWN_MEMORY").ok().as_deref(), true, card.memory).1, Relaxed);
    CARD.set(card).map_err(|_| "there is a device already".into())
}

/// A device of our own and its queue, for a process that only compiles ([`super::prepare`]): on the card `on`, the one the game draws with.
pub(super) fn make(on: LUID) -> Result<(), String> {
    // SAFETY: plain creations.
    let (device, graphics) = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err("the list of graphics cards"))?;
        let card: IDXGIAdapter1 = factory.EnumAdapterByLuid(on).map_err(err("the game's card"))?;
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(&card, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err("no Direct3D 12 device"))?;
        let device = device.ok_or("no Direct3D 12 device")?;
        born(&device)?;
        let queue = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
        let graphics: ID3D12CommandQueue = device.CreateCommandQueue(&queue).map_err(err("the queue for graphics"))?;
        (device, graphics)
    };
    set(&device, &graphics)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_that_is_not_enough_is_told_all_it_lacks() {
        assert_eq!(Can::default().lacks().len(), 5);
        let enough = Can { model: 0x66, binding: 3, tiles: 2, mesh: 10, rays: 11, barriers: true, in_place: true };
        assert_eq!(enough.lacks(), Vec::<&str>::new());
        assert!(enough.has_dxr11());
        let gtx16 = Can { rays: 10, ..enough };
        assert_eq!(gtx16.lacks(), Vec::<&str>::new());
        assert!(!gtx16.has_dxr11());
        assert_eq!(Can { rays: 10, tiles: 1, ..enough }.lacks().iter().map(|l| &l[..6]).collect::<Vec<_>>(), ["memory"]);
        assert_eq!(Can { in_place: false, ..enough }.lacks(), Vec::<&str>::new());
    }

    #[test]
    fn what_the_processor_writes_lies_beside_a_card_without_room_for_it() {
        let of = |gib: u64| gib << 30;
        assert_eq!(beside(None, true, of(24)), (false, false));
        assert_eq!(beside(None, true, of(8)), (false, true));
        assert_eq!(beside(None, false, of(6)), (true, true));
        assert_eq!(beside(Some("0"), true, of(6)), (false, false));
        // (What there is not cannot be asked for.)
        assert_eq!(beside(Some("0"), false, of(24)), (true, false));
        assert_eq!(beside(Some(" 1 "), true, of(24)), (true, false));
        assert_eq!(beside(None, true, 0), (false, false));
        assert!(is_on_card(&ON_CARD) && !is_on_card(&BESIDE));
    }

    #[test]
    fn what_is_said_of_many_objects_is_one_kind() {
        let said = |object, slot| kind(&format!("ID3D12Device::CreateView: Resource (0x{object:016X}:'window {object:#x}') in slot {slot} is no 2D texture"));
        assert_eq!(said(0x255_B8B8_5D10_u64, 7), said(0x9, 341_573));
        assert_ne!(said(9, 7), kind("ID3D12Device::CreateView: Resource (0x9:'window 0x9') in slot 7 is no 3D texture"));
    }

    #[test]
    fn the_card_the_tests_draw_with_is_enough() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        assert_eq!(Can::of(&gpu.device).lacks(), Vec::<&str>::new());
    }
}
