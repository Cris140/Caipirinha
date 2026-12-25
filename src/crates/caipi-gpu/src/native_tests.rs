//! The frames' numbers between the threads; and on a real device a renderer that is not the layer's: its lists recorded into, its pictures shown.
use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::*;

#[test]
fn a_present_is_of_the_frame_whose_begin_was_told() {
    let mut f = Frames::default();
    f.post(1, true);
    f.post(2, true);
    // The render thread is a frame ahead: the first origin event is the first frame's.
    assert!(f.told(1));
    assert_eq!(f.now, 1);
    assert!(!f.presents(), "it has begun already");
    // Told again right before the present, and shown again: nothing new.
    assert!(!f.told(1));
    assert!(!f.presents());
    f.post(2, false);
    f.post(3, true);
    assert!(f.told(2));
    assert_eq!(f.now, 2);
    // (The second's record, shown again, has no begin of its own: it goes with the third's.)
    assert!(f.told(3));
    assert_eq!((f.now, f.posted.len()), (3, 0));
    // Nobody posts: the numbers go on, and what is recorded is of the last one known.
    assert!(f.told(4));
    assert_eq!(f.now, 3);
}

#[test]
fn frames_that_begin_without_a_present_are_not_left_over() {
    let mut f = Frames::default();
    (1..=3).for_each(|n| f.post(n, true));
    // The caller tells the number at presents alone, and two frames had none.
    assert!(f.told(3));
    assert_eq!((f.now, f.posted.len()), (3, 0));
    // Never submitted: too many wait.
    (4..=10).for_each(|n| f.post(n, true));
    assert_eq!((f.now, f.posted.len()), (6, AHEAD));
}

#[test]
fn without_numbers_each_present_is_of_the_oldest_posted() {
    let mut f = Frames::default();
    assert!(f.presents(), "nobody posts: each present is a frame");
    f.post(1, true);
    f.post(1, false);
    f.post(2, true);
    assert!(f.presents());
    assert_eq!(f.now, 1);
    assert!(!f.presents(), "the first one's record again");
    assert!(f.presents());
    assert_eq!(f.now, 2);
}

// ---- On a device ----

/// The renderer: textures by object, lists sent to the layer's queue as they are written, and a fence behind each.
struct Card {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    textures: HashMap<usize, ID3D12Resource>,
    /// When each list was begun, and the fence's value behind it.
    sent: Vec<(Instant, u64)>,
    alive: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList7)>,
    /// The card is said to be busy with all of them.
    busy: bool,
}

static CARD: Mutex<Option<Card>> = Mutex::new(None);
/// The one list the engine records.
const LIST: usize = 0x1000;
const COLOUR: usize = 0x2000;
const DEPTH: usize = 0x2100;
const VECTORS: usize = 0x2200;
const OUT: usize = 0x2300;
const OVER: usize = 0x2400;
/// (And more of them behind it.)
const PICTURE: usize = 0x3000;
const WIDE: u32 = 256;
const HIGH: u32 = 144;

fn card<T>(f: impl FnOnce(&mut Card) -> T) -> T {
    f(lock(&CARD).as_mut().expect("the device"))
}

fn with_list(list: usize, uses: &[(usize, bool)], f: &mut dyn FnMut(&ID3D12GraphicsCommandList7)) -> bool {
    if list != LIST {
        return false;
    }
    card(|c| assert!(uses.iter().all(|(object, _)| c.textures.contains_key(object)), "asked for something that is no texture: {uses:x?}"));
    let begun = Instant::now();
    let value = card(|c| {
        let value = c.sent.len() as u64 + 1;
        c.sent.push((begun, value));
        value
    });
    let (device, queue, fence) = card(|c| (c.device.clone(), c.queue.clone(), c.fence.clone()));
    // SAFETY: a list and its allocator, made for this and kept to the end of the test.
    unsafe {
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
        let list: ID3D12GraphicsCommandList7 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("a list");
        f(&list);
        list.Close().expect("a list with nothing wrong in it");
        queue.ExecuteCommandLists(&[Some(list.cast().expect("a list"))]);
        queue.Signal(&fence, value).expect("a signal");
        card(|c| c.alive.push((allocator, list)));
    }
    true
}

fn texture(object: usize, _written: bool) -> Option<ID3D12Resource> {
    card(|c| c.textures.get(&object).cloned())
}

fn through(when: Instant) -> bool {
    // SAFETY: a plain query.
    card(|c| !c.busy && c.sent.iter().all(|&(begun, value)| begun > when || unsafe { c.fence.GetCompletedValue() } >= value))
}

/// How many hold it.
fn holders(what: &ID3D12Resource) -> u32 {
    let raw = what.clone().into_raw();
    // SAFETY: the reference just made, given back by hand: what is left is what the others have.
    unsafe { ((**raw.cast::<*const windows::core::IUnknown_Vtbl>()).Release)(raw) }
}

/// A texture as the renderer makes them: in the layout COMMON, with the formats it is viewed in.
fn make(device: &ID3D12Device, (width, height): (u32, u32), format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, casts: &[DXGI_FORMAT]) -> ID3D12Resource {
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: width.into(),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made = None;
    // SAFETY: a plain creation.
    unsafe {
        let device: ID3D12Device10 = device.cast().expect("a device with barriers");
        device
            .CreateCommittedResource3(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_BARRIER_LAYOUT_COMMON,
                None,
                None::<&ID3D12ProtectedResourceSession>,
                (!casts.is_empty()).then_some(casts),
                &mut made,
            )
            .expect("a texture");
    }
    made.expect("a texture")
}

/// The renderer draws one colour all over a target of its own.
fn paint(object: usize, colour: [f32; 4]) {
    let target = texture(object, true).expect("a target");
    let device = card(|c| c.device.clone());
    let made = with_list(LIST, &[(object, true)], &mut |list| {
        // SAFETY: an open list, a target in the layout COMMON; the view is read as it is recorded.
        unsafe {
            let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() };
            let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&desc).expect("a heap");
            let view = heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateRenderTargetView(&target, None, view);
            let to = |before, after, from: (i32, u32), into: (i32, u32)| {
                let barrier = D3D12_TEXTURE_BARRIER {
                    SyncBefore: from.0.into_sync(),
                    SyncAfter: into.0.into_sync(),
                    AccessBefore: D3D12_BARRIER_ACCESS(from.1 as i32),
                    AccessAfter: D3D12_BARRIER_ACCESS(into.1 as i32),
                    LayoutBefore: before,
                    LayoutAfter: after,
                    pResource: std::mem::transmute_copy(&target),
                    Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                    Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                };
                let group = D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_TEXTURE,
                    NumBarriers: 1,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: &barrier },
                };
                list.Barrier(&[group]);
            };
            let (common, target_layout) = (D3D12_BARRIER_LAYOUT_COMMON, D3D12_BARRIER_LAYOUT_RENDER_TARGET);
            let (all, drawn) = ((D3D12_BARRIER_SYNC_ALL.0, 0), (D3D12_BARRIER_SYNC_RENDER_TARGET.0, D3D12_BARRIER_ACCESS_RENDER_TARGET.0 as u32));
            to(common, target_layout, all, drawn);
            list.ClearRenderTargetView(view, &colour, None);
            to(target_layout, common, drawn, all);
        }
    });
    assert!(made);
}

trait IntoSync {
    fn into_sync(self) -> D3D12_BARRIER_SYNC;
}
impl IntoSync for i32 {
    fn into_sync(self) -> D3D12_BARRIER_SYNC {
        D3D12_BARRIER_SYNC(self)
    }
}

/// What the log gets of warnings and errors, and the debug layer's messages with them.
static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Log;

impl tracing::Subscriber for Log {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::INFO
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Text(String);
        impl tracing::field::Visit for Text {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                let said = format!("{value:?}");
                self.0 += &if field.name() == "message" { said } else { format!(" [{} {said}]", field.name()) };
            }
        }
        let mut text = Text(String::new());
        event.record(&mut text);
        eprintln!("{} {}", event.metadata().level(), text.0);
        if *event.metadata().level() <= tracing::Level::WARN {
            lock(&SAID).push(text.0);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// Lets go of all that waits, as the presents to come would.
fn drain() {
    let until = Instant::now() + std::time::Duration::from_secs(10);
    while waiting() != 0 {
        release();
        assert!(Instant::now() < until, "{} things still wait for the card", waiting());
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// The mode and the device are the whole process's: the test is run in one of its own.
const CHILD: &str = "CAIPI_TEST_NATIVE_CHILD";

#[test]
#[ignore = "requires a D3D12 adapter with enhanced barriers"]
fn its_lists_are_recorded_into_and_its_pictures_shown() {
    if std::env::var_os(CHILD).is_some() {
        let device = begin((WIDE, HIGH), (2 * WIDE, 2 * HIGH));
        paint(COLOUR, [0.5, 0.25, 0.125, 1.0]);
        paint(OUT, [0.5, 0.25, 0.125, 1.0]);
        the_upscalers_lists();
        what_is_retired();
        the_pictures(&device);
        return end(&device);
    }
    alone("its_lists_are_recorded_into_and_its_pictures_shown");
}

/// The title's own calls, from its context to its dispatches, with whichever runtimes there are: `CAIPI_DLSS_PATH`, `CAIPI_FSR_PATH`,
/// `CAIPI_XESS_PATH`.
#[test]
#[ignore = "requires an NVIDIA card and CAIPI_DLSS_PATH; FSR and XeSS where CAIPI_FSR_PATH and CAIPI_XESS_PATH name them"]
fn the_titles_dispatches_are_upscaled() {
    if std::env::var_os(CHILD).is_some() {
        return the_dispatches();
    }
    alone("the_titles_dispatches_are_upscaled");
}

/// Runs the test of this name in a process of its own.
fn alone(name: &str) {
    let folder = std::env::temp_dir().join(format!("caipi-native-test-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("a folder for the picture");
    let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", &format!("native::tests::{name}"), "--ignored", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .env("CAIPI_CAPTURE", &folder)
        .env("CAIPI_D3D12_DEBUG", "1")
        .output()
        .expect("the test binary started again");
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    eprintln!("{said}");
    let _ = std::fs::remove_dir_all(&folder);
    // One test run: a name that matches none passes with 0.
    assert!(out.status.success() && said.contains("1 passed;"), "{said}");
}

/// The renderer is there, with textures of these sizes for an upscaler.
fn begin(small: (u32, u32), large: (u32, u32)) -> ID3D12Device {
    tracing::subscriber::set_global_default(Log).expect("nobody logs yet");
    static TOLD: AtomicUsize = AtomicUsize::new(0);
    before_anything(|device| {
        TOLD.store(device.as_raw() as usize, Ordering::Relaxed);
        Ok(())
    });
    assert!(!on() && !wants_rays());
    let (device, queue) = device().expect("a D3D12 device");
    assert_eq!(TOLD.load(Ordering::Relaxed), device.as_raw() as usize, "told of the device as it was made");
    let half = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let (drawn, stored) = (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    let textures = HashMap::from([
        (COLOUR, make(&device, small, half, drawn, &[])),
        (DEPTH, make(&device, small, DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, &[])),
        (VECTORS, make(&device, small, DXGI_FORMAT_R16G16_FLOAT, drawn | stored, &[])),
        (OUT, make(&device, large, half, drawn | stored, &[])),
        (PICTURE, make(&device, large, DXGI_FORMAT_R8G8B8A8_UNORM, drawn, &[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB])),
        (OVER, make(&device, small, DXGI_FORMAT_R8G8B8A8_UNORM, drawn, &[])),
    ]);
    // SAFETY: a plain creation.
    let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("a fence");
    *lock(&CARD) = Some(Card { device: device.clone(), queue, fence, textures, sent: Vec::new(), alive: Vec::new(), busy: false });
    set(Native { with_list, texture, through, figures: Figures::default });
    assert!(on());
    device
}

/// Nothing went wrong.
fn end(device: &ID3D12Device) {
    // SAFETY: a plain query.
    unsafe { device.GetDeviceRemovedReason() }.expect("the device is still there");
    crate::host::host().and_then(|h| h.log_messages());
    let said = lock(&SAID);
    let wrong: Vec<_> = said.iter().filter(|s| s.contains("D3D12 debug layer: ") && !s.contains("not available") || s.contains("native renderer")).collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The pixel in the middle of a texture of four half floats, once all lists so far have run.
fn pixel(object: usize) -> [f32; 4] {
    let from = texture(object, false).expect("a texture");
    let device = card(|c| c.device.clone());
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: 256,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    // SAFETY: a plain creation; a copy of one pixel out of the layout COMMON into a buffer the test keeps until it has run.
    unsafe {
        let mut back: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back).expect("a buffer");
        let back = back.expect("a buffer");
        assert!(with_list(LIST, &[(object, false)], &mut |list| {
            let of = from.GetDesc();
            let source = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&from),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let footprint = D3D12_SUBRESOURCE_FOOTPRINT { Format: of.Format, Width: 1, Height: 1, Depth: 1, RowPitch: 256 };
            let into = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&back),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: footprint } },
            };
            let (x, y) = (of.Width as u32 / 2, of.Height / 2);
            let one = D3D12_BOX { left: x, top: y, front: 0, right: x + 1, bottom: y + 1, back: 1 };
            list.CopyTextureRegion(&into, 0, 0, 0, &source, Some(&one));
        }));
        let (now, until) = (Instant::now(), Instant::now() + std::time::Duration::from_secs(10));
        while !through(now) {
            assert!(Instant::now() < until, "the card does not finish");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let mut at = std::ptr::null_mut();
        back.Map(0, None, Some(&mut at)).expect("mapped");
        let halves = at.cast::<[u16; 4]>().read();
        back.Unmap(0, None);
        // (Positive and not tiny, or nought.)
        halves.map(|h| if h & 0x7c00 == 0 { 0.0 } else { f32::from_bits((u32::from(h) << 13) + (112 << 23)) })
    }
}

/// Some frames of one colour with each upscaler, and with Ray Reconstruction, by the title's calls: the output has that colour.
fn the_dispatches() {
    use crate::dlss;
    const ALBEDO: usize = 0x4000;
    let (small, large) = ((960, 540), (1920, 1080));
    let device = begin(small, large);
    let colour = [0.5, 0.25, 0.125, 1.0];
    paint(COLOUR, colour);
    paint(PICTURE, colour);
    // The G-buffer's targets, as the pass is known by (`crate::rr::BUILT_IN`): typed, the first drawn into through a view in sRGB.
    let views = [29, 28, 28, 28, 34, 28];
    let targets: Vec<(usize, u32)> = views.iter().enumerate().map(|(i, &view)| (ALBEDO + i, view)).collect();
    for &(object, view) in &targets {
        let (own, casts): (_, &[DXGI_FORMAT]) = match view {
            34 => (DXGI_FORMAT_R16G16_FLOAT, &[]),
            _ => (DXGI_FORMAT_R8G8B8A8_UNORM, &[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB]),
        };
        let made = make(&device, small, own, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, casts);
        card(|c| c.textures.insert(object, made));
        paint(object, [0.5; 4]);
    }
    // Turned nowhere, at the start of the world.
    let mut camera = [0u32; 51];
    for i in 0..4 {
        (camera[5 * i], camera[32 + 5 * i]) = (1.0f32.to_bits(), 1.0f32.to_bits());
    }
    (camera[16], camera[21]) = (1.0f32.to_bits(), 1.0f32.to_bits());

    let mut with = vec![];
    match dlss::prepare() {
        Ok(what) => {
            eprintln!("DLSS: {what}");
            with.extend([(dlss::DLSS, false), (dlss::DLSS, true)]);
        }
        Err(why) => eprintln!("no DLSS: {why}"),
    }
    let there = |path: &str| std::env::var_os(path).is_some();
    if there("CAIPI_FSR_PATH") {
        eprintln!("FSR: {:?}", crate::fsr::prepare(crate::ffx::Library::Amd));
        with.push((dlss::FSR, false));
    }
    if there("CAIPI_XESS_PATH") {
        eprintln!("XeSS: {:?}", crate::xess::prepare());
        with.push((dlss::XESS, false));
    }
    assert!(!with.is_empty(), "nothing to test");
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WINDOW_EX_STYLE, WS_POPUP};
    // SAFETY: a predefined class; the window is never shown, and goes with the process.
    let window = unsafe {
        let (class, name) = (windows::core::w!("STATIC"), windows::core::w!("caipi native test"));
        CreateWindowExW(WINDOW_EX_STYLE(0), class, name, WS_POPUP, 0, 0, large.0 as i32, large.1 as i32, None, None, None, None)
    };
    crate::host::show_in(window.expect("a window"));
    let mut number = 0;
    // XeSS frame generation last, over the last upscaler, with no picture without the interface: there is none in this mode.
    let generates = there("CAIPI_XESS_PATH");
    let last = with.len() - 1;
    for (which, (upscaler, rays)) in with.into_iter().enumerate() {
        if generates && which == last {
            eprintln!("frame generation: {:?}", crate::dlssfg::prepare());
            crate::dlssfg::ask_generator(Some(5));
            crate::dlssfg::ask(1);
        }
        dlss::ask_upscaler(Some(upscaler));
        dlss::resetting();
        crate::rr::ask(Some(rays));
        assert_eq!(wants_rays(), rays, "{}", crate::rr::status());
        paint(OUT, [0.0; 4]);
        // The title's descriptions, by their places (`crate::dlss`, `crate::fsr`).
        let put = |desc: &mut [u64], at: usize, words: &[u32]| {
            // SAFETY: inside the description, at a multiple of four.
            unsafe { desc.as_mut_ptr().cast::<u8>().add(at).cast::<u32>().copy_from_nonoverlapping(words.as_ptr(), words.len()) }
        };
        let mut create = vec![0u64; 0x40 / 8];
        create[0] = 0x0001_0000;
        // HDR, the larger depth is the nearer, and it finds the exposure.
        put(&mut create, 0x10, &[1 | 1 << 3 | 1 << 5, small.0, small.1, large.0, large.1]);
        let mut context = std::ptr::null_mut();
        assert_eq!(dlss::create_context(&mut context, create.as_ptr().cast(), std::ptr::null()), 0);
        // (The window gets Intel's swap chain once the choice has stood for half a second, `crate::xefg::remake_due`.)
        let until = Instant::now() + std::time::Duration::from_secs(10);
        let more = |frame: u32| frame < 4 || generates && which == last && crate::xefg::shown_per_frame() != 2 && Instant::now() < until;
        let mut frame = 0;
        while more(frame) {
            number += 1;
            crate::reflex::frame_posted(0);
            if wants_rays() {
                super::targets(&targets, (DEPTH, 40));
                super::camera(&camera);
            }
            let mut desc = vec![0u64; 0x1b0 / 8];
            desc[0] = 0x0001_0001;
            desc[2] = LIST as u64;
            let named = [(0, COLOUR, 2, small), (1, DEPTH, 41, small), (2, VECTORS, 16, small), (6, OUT, 2, large)];
            for (place, object, format, (width, height)) in named {
                desc[(0x18 + 0x30 * place) / 8] = object as u64;
                // `FfxApiResourceDescription`: a texture, its format, sizes and mips; then its state: read by compute, or written.
                let state = if object == OUT { 1 << 1 } else { 1 << 2 };
                put(&mut desc, 0x18 + 0x30 * place + 8, &[2, format, width, height, 1, 1, 0, 0, state]);
            }
            let f = |v: f32| v.to_bits();
            put(&mut desc, 0x170, &[f(1.0), f(1.0), small.0, small.1, large.0, large.1]);
            put(&mut desc, 0x190, &[f(16.6), f(1.0), u32::from(frame == 0), f(0.1), f(1000.0), f(1.0), f(1.0)]);
            let was = card(|c| c.sent.len());
            assert_eq!(dlss::dispatch(&mut context, desc.as_ptr().cast()), 0, "upscaler {upscaler}, Ray Reconstruction {rays}, frame {frame}");
            assert_eq!(card(|c| c.sent.len()), was + 1, "in a list of its own");
            super::frame(number);
            present(&texture(PICTURE, false).expect("a texture"), PICTURE, &[], false);
            if generates && which == last {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            frame += 1;
        }
        if generates && which == last {
            eprintln!("shown for each of the engine's: {}; {}", crate::xefg::shown_per_frame(), crate::dlssfg::status());
            assert_eq!(crate::xefg::shown_per_frame(), 2);
        }
        let out = pixel(OUT);
        eprintln!("upscaler {upscaler}, Ray Reconstruction {rays}: {out:?}; {}", crate::rr::status());
        assert!(out.iter().zip(&colour).take(3).all(|(is, was)| (is / was - 1.0).abs() < 0.1), "upscaler {upscaler}, Ray Reconstruction {rays}: {out:?}");
        // Its last lists hold what they evaluated with; the context goes before they have run.
        assert_eq!(dlss::destroy_context(&mut context, std::ptr::null()), 0);
        drain();
        if rays {
            assert!(crate::rr::status().starts_with("Active (4 frames), 0 SR fallbacks"), "{}", crate::rr::status());
        }
    }
    assert_eq!(crate::queue::presented(), number);
    end(&device);
}

/// Two frames' upscaler dispatches, the second recorded before the first is presented.
fn the_upscalers_lists() {
    let object = |object: usize| object as This;
    let raw = |object: usize| texture(object, false).expect("a texture").as_raw();
    let out = texture(OUT, true).expect("a texture");
    // (Two of the test's: this one and the renderer's.)
    assert_eq!(holders(&out), 2);
    crate::sharpen::ask(0.5);
    crate::dlssfg::testing::generates(1);
    card(|c| c.busy = true);
    let mut first = 0;
    for frame in 1..=2u64 {
        // (As the render thread's begin of a frame tells it.)
        crate::reflex::frame_posted(0);
        assert_eq!(records(), frame);
        let uses = crate::dlss::uses([object(COLOUR), object(DEPTH), object(VECTORS), std::ptr::null()], object(OUT), [WIDE, HIGH]);
        assert_eq!(uses.len(), 5);
        let mut ran = 0;
        recorded(LIST as This, &uses, |list, state| {
            ran += 1;
            first = if frame == 1 { std::ptr::from_ref(list) as usize } else { first };
            crate::relax::flush(list);
            state.own_pass(list);
            let input = |of: usize| crate::dlss::input_resource(list, object(of)).map(Interface::as_raw);
            assert_eq!([COLOUR, DEPTH, VECTORS].map(input), [COLOUR, DEPTH, VECTORS].map(|of| Some(raw(of))));
            assert_eq!([PICTURE, OUT, 0].map(input), [None; 3], "only what the list was lent with, and as it was");
            let out = crate::dlss::output_resource(list, object(OUT)).expect("the output").as_raw();
            assert_eq!(out, raw(OUT));
            assert!(crate::dlss::output_resource(list, object(COLOUR)).is_none());
            crate::sharpen::record(list, state, out, true);
            let dispatched = crate::dlssfg::Dispatched {
                depth: object(DEPTH),
                vectors: object(VECTORS),
                render: [WIDE, HIGH],
                upscale: [2 * WIDE, 2 * HIGH],
                vectors_scale: [1.0, 1.0],
                jitter: [0.0, 0.0],
                reset: frame == 1,
                planes: [0.1, 1000.0],
                fov: 1.0,
                depth_inverted: true,
                vectors_jittered: false,
                vectors_at_output: false,
            };
            crate::dlssfg::dispatched(list, LIST as This, &dispatched);
            assert_eq!(list.owed_at_submission(), None);
        });
        assert_eq!(ran, 1);
    }
    TEXTURES.with_borrow(|t| assert!(t.is_empty()));
    // A list the renderer does not know.
    recorded(0x9999 as This, &[], |_, _| panic!("there is no such list"));
    // The first frame's inputs go with its present, the second's wait for theirs; the first one's cut is not lost.
    assert_eq!(crate::dlssfg::testing::inputs(), (2, None));
    crate::dlssfg::recorded_until(1);
    assert_eq!(crate::dlssfg::testing::inputs(), (1, Some(true)));
    crate::dlssfg::recorded_until(2);
    assert_eq!(crate::dlssfg::testing::inputs(), (0, Some(true)));
    crate::dlssfg::testing::generates(0);
    // While the card is at it, everything stays.
    assert_eq!(waiting(), 2);
    release();
    assert_eq!(waiting(), 2);
    assert!(holders(&out) > 2);
    card(|c| c.busy = false);
    drain();
    assert_eq!(holders(&out), 2, "nothing of the layer's holds it any more");
    assert_eq!(lock(&POOL).len(), 2);
    // The next one takes what a last one made for itself.
    let pooled: Vec<usize> = lock(&POOL).iter().map(|l| &raw const l.list as usize).collect();
    assert!(pooled.contains(&first));
    recorded(LIST as This, &[(object(COLOUR), false)], |list, _| assert!(pooled.contains(&(std::ptr::from_ref(list) as usize))));
    assert_eq!(lock(&POOL).len(), 1);
    drain();
    assert_eq!(lock(&POOL).len(), 2);
}

/// What is retired waits for the renderer's lists too, though none is a submission of the layer's.
fn what_is_retired() {
    static GONE: AtomicUsize = AtomicUsize::new(0);
    struct Thing;
    impl Drop for Thing {
        fn drop(&mut self) {
            GONE.fetch_add(1, Ordering::Relaxed);
        }
    }
    card(|c| c.busy = true);
    crate::host::retire(Thing);
    crate::host::retire_release(16, Thing);
    release();
    assert_eq!(GONE.load(Ordering::Relaxed), 0);
    card(|c| c.busy = false);
    drain();
    assert_eq!(GONE.load(Ordering::Relaxed), 2);
}

/// Pictures shown in a window nobody sees, the first one saved.
fn the_pictures(device: &ID3D12Device) {
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP};
    // SAFETY: a predefined class; the window is never shown.
    let window = unsafe {
        let (class, name) = (windows::core::w!("STATIC"), windows::core::w!("caipi native test"));
        CreateWindowExW(WINDOW_EX_STYLE(0), class, name, WS_POPUP, 0, 0, 2 * WIDE as i32, 2 * HIGH as i32, None, None, None, None)
    }
    .expect("a window");
    crate::host::show_in(window);
    let first = texture(PICTURE, false).expect("a texture");
    // (Two of the test's: this one and the renderer's.)
    assert_eq!(holders(&first), 2);
    paint(PICTURE, [1.0, 0.5, 0.25, 1.0]);
    // Laid over it, stretched: nothing but a quarter of blue, its colours multiplied by how much it covers.
    paint(OVER, [0.0, 0.0, 0.25, 0.0]);
    let over = texture(OVER, false).expect("a texture");
    let began = crate::frame::current();
    frame(1);
    frame(1);
    assert_eq!(crate::frame::current(), began + 1);
    present(&first, PICTURE, &[(&over, OVER)], false);
    assert_eq!((crate::queue::presented(), crate::frame::current()), (1, began + 1));
    assert!(holders(&first) > 2);
    assert_eq!(lock(&PICTURES).len(), 2);
    let saved = std::path::PathBuf::from(std::env::var_os("CAIPI_CAPTURE").expect("a folder")).join("frame-1.png");
    let colour = colour_of(&saved);
    assert!(colour[0] >= 254 && (127..=128).contains(&colour[1]) && (126..=129).contains(&colour[2]), "{colour:?}");
    // Other pictures, alone: the first one and what was over it are let go of.
    for number in 2..=20 {
        let object = PICTURE + 0x10 * (number as usize % 3 + 1);
        if number <= 4 {
            let made = make(device, (2 * WIDE, 2 * HIGH), DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, &[]);
            card(|c| c.textures.insert(object, made));
        }
        paint(object, [0.0, 0.0, 0.0, 1.0]);
        frame(number);
        present(&texture(object, false).expect("a texture"), object, &[], false);
    }
    assert_eq!(crate::queue::presented(), 20);
    assert_eq!(lock(&PICTURES).len(), 3);
    drain();
    assert_eq!((holders(&first), holders(&over)), (2, 2), "nobody shows them any more");
    // A picture of another size and format, as after a change of resolution.
    let object = PICTURE + 0x100;
    let made = make(device, (WIDE, 2 * HIGH), DXGI_FORMAT_R10G10B10A2_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, &[]);
    card(|c| c.textures.insert(object, made.clone()));
    paint(object, [0.0, 1.0, 0.0, 1.0]);
    frame(21);
    present(&made, object, &[], true);
    assert_eq!(crate::queue::presented(), 21);
    drain();
    // SAFETY: the test's own window, on its thread.
    let _ = unsafe { DestroyWindow(window) };
}

/// The first pixel of a picture the layer saved (8 bits a colour, the filter 0 before each row).
fn colour_of(path: &std::path::Path) -> [u8; 3] {
    let until = Instant::now() + std::time::Duration::from_secs(10);
    // (Written by a thread of its own.)
    let png = loop {
        match std::fs::read(path) {
            Ok(png) if png.ends_with(b"IEND\xaeB`\x82") => break png,
            _ => assert!(Instant::now() < until, "{} was not saved", path.display()),
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let at = png.windows(4).position(|w| w == b"IDAT").expect("a picture");
    let bytes = u32::from_be_bytes(png[at - 4..at].try_into().expect("four")) as usize;
    let mut rows = vec![0; (WIDE as usize * 3 + 1) * HIGH as usize];
    let (rows, done) = zlib_rs::decompress_slice(&mut rows, &png[at + 4..][..bytes], zlib_rs::InflateConfig::default());
    assert_eq!(done, zlib_rs::ReturnCode::Ok);
    rows[1..4].try_into().expect("three")
}
