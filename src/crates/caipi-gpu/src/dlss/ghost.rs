//! `CAIPI_RR_GHOST` (a measurement, off): how much of a Ray Reconstruction
//! evaluation the card hides behind the title's work when it runs on a
//! compute queue, by where in the frame it starts.
//!
//! With the switch on, once the title's own RR feature was evaluated, a
//! second one of the same sizes and preset is made on a compute list and
//! evaluated once a frame over textures of ours filled with noise; its
//! output is read by nothing, and the picture is the title's. In turns of
//! [`TURN`], with a turn of nothing between each two:
//! - `at k`: on a compute queue of its own, begun when the card has run the
//!   title frame's first `k` submissions (0: from the frame's start, right
//!   behind the last submission before the present);
//! - `serial`: on the graphics queue, right behind the present: what it
//!   costs with nothing hidden.
//!
//! A frame's length is taken on the card: a timestamp on the compute queue
//! behind the last submission before each present, in every turn. What a
//! turn adds to it, against the turns of nothing beside it, over what
//! `serial` adds is the part of the evaluation that was not hidden.
//!
//! Value: the places `k`, split by commas (`0,4,8`; `1` means those).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::{Map, Params, ray, result_text, succeeded};

/// How long each turn is, and how much of its start is left out.
const TURN: Duration = Duration::from_secs(4);
const SETTLE: Duration = Duration::from_millis(700);
/// Frames in flight at most.
const SLOTS: usize = 6;
/// Ticks a slot writes: the frame's mark, the evaluation's start and end.
const TICKS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Turn {
    Off,
    At(u32),
    Serial,
}

/// The switch's turns, each behind one of nothing.
fn turns() -> Option<&'static [Turn]> {
    static ASKED: OnceLock<Option<Vec<Turn>>> = OnceLock::new();
    ASKED.get_or_init(|| parse(std::env::var("CAIPI_RR_GHOST").ok().as_deref())).as_deref()
}

fn parse(value: Option<&str>) -> Option<Vec<Turn>> {
    let v = value?.trim();
    if v.is_empty() || v == "0" || v.eq_ignore_ascii_case("off") {
        return None;
    }
    let places: Vec<u32> = if v == "1" { vec![0, 4, 8] } else { v.split(',').map(|p| p.trim().parse().ok()).collect::<Option<_>>()? };
    Some(places.into_iter().map(Turn::At).chain([Turn::Serial]).flat_map(|t| [Turn::Off, t]).collect())
}

/// What the title's own feature was made for.
#[derive(Clone, Copy)]
struct Offer {
    request: ray::Request,
    flags: u32,
    packed: bool,
    preset: u32,
}

static OFFER: Mutex<Option<Offer>> = Mutex::new(None);
static PROBE: Mutex<Option<Probe>> = Mutex::new(None);
static FAILED: AtomicBool = AtomicBool::new(false);
/// The title's submissions since the present, and the one behind which the
/// evaluation recorded for this frame goes (0: none waits).
static SINCE: AtomicU32 = AtomicU32::new(0);
static WANTED: AtomicU32 = AtomicU32::new(0);

/// The title's RR feature was evaluated.
pub(super) fn offer(request: ray::Request, flags: u32, packed: bool, preset: u32) {
    if turns().is_none() {
        return;
    }
    *OFFER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Offer { request, flags, packed, preset });
}

struct Slot {
    /// The frame's mark, recorded once.
    mark: ID3D12GraphicsCommandList,
    _mark_allocator: ID3D12CommandAllocator,
    /// The evaluation, for the compute queue and for the graphics queue.
    lists: [(ID3D12CommandAllocator, ID3D12GraphicsCommandList); 2],
    /// The fence values that say the slot is done: on the compute queue, on
    /// the graphics queue (0: nothing sent there).
    done: [u64; 2],
    pending: bool,
    /// Which frame and turn it is, whether its time counts, whether it has an evaluation.
    frame: u64,
    turn: u64,
    counts: bool,
    ran: bool,
}

#[derive(Default)]
struct Window {
    frames: Vec<f64>,
    long: Vec<f64>,
    start: Vec<f64>,
}

struct Probe {
    queue: ID3D12CommandQueue,
    fences: [ID3D12Fence; 2],
    values: [u64; 2],
    stamps: [ID3D12QueryHeap; 2],
    back: [ID3D12Resource; 2],
    at: [*const u64; 2],
    frequency: f64,
    slots: Vec<Slot>,
    next: usize,
    /// The slot whose evaluation waits for its place in the frame.
    waiting: Option<usize>,
    frame: u64,
    turn: u64,
    started: Instant,
    /// The last mark read: its frame, turn, tick.
    last: Option<(u64, u64, u64)>,
    window: (u64, Window),
    /// Each turn done: its place in [`turns`], mean frame, evaluation, start.
    past: Vec<(usize, f64, f64, f64)>,
    skipped: u64,
    late: u64,
    feature: super::Feature,
    inputs: Vec<ID3D12Resource>,
    output: ID3D12Resource,
    render: [u32; 2],
    evaluated: u64,
}

// SAFETY: the mapped pointers are read under the probe's lock only.
unsafe impl Send for Probe {}

fn heap(kind: D3D12_HEAP_TYPE) -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() }
}

fn buffer(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, size: u64, state: D3D12_RESOURCE_STATES) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation.
    unsafe { device.CreateCommittedResource(&heap(kind), D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)? };
    made.ok_or_else(windows::core::Error::empty)
}

fn texture(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT, output: bool) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: if output { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
        ..Default::default()
    };
    let state = if output { D3D12_RESOURCE_STATE_UNORDERED_ACCESS } else { D3D12_RESOURCE_STATE_COPY_DEST };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation.
    unsafe { device.CreateCommittedResource(&heap(D3D12_HEAP_TYPE_DEFAULT), D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)? };
    made.ok_or_else(windows::core::Error::empty)
}

/// The inputs, in [`Probe::inputs`]' order, and the bits of a noise value of each.
const INPUTS: [(DXGI_FORMAT, u32); 6] = [
    (DXGI_FORMAT_R16G16B16A16_FLOAT, 8), // colour
    (DXGI_FORMAT_R32_FLOAT, 4),          // depth
    (DXGI_FORMAT_R16G16_FLOAT, 4),       // motion vectors
    (DXGI_FORMAT_R16G16B16A16_FLOAT, 8), // diffuse albedo
    (DXGI_FORMAT_R16G16B16A16_FLOAT, 8), // specular albedo
    (DXGI_FORMAT_R16G16B16A16_FLOAT, 8), // normals, roughness
];

/// Half floats of 0.25 to 1 (depth: a float of 0 to 0.5), from a small generator.
fn noise(into: &mut [u8], depth: bool) {
    let mut x = 0x9E37_79B9_u32;
    let mut step = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x
    };
    if depth {
        for w in into.chunks_exact_mut(4) {
            let v = (step() & 0xFFFF) as f32 / 131_072.0;
            w.copy_from_slice(&v.to_le_bytes());
        }
    } else {
        for w in into.chunks_exact_mut(2) {
            let h = 0x3400u16 + (step() & 0x7FF) as u16;
            w.copy_from_slice(&h.to_le_bytes());
        }
    }
}

fn wait(fence: &ID3D12Fence, value: u64) -> bool {
    for _ in 0..5000 {
        // SAFETY: a plain query.
        if unsafe { fence.GetCompletedValue() } >= value {
            return true;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    false
}

fn make(host: &crate::host::Host, offer: Offer) -> Result<Probe, String> {
    let ngx = super::ngx().ok_or("no NGX")?;
    let device = &host.device;
    let said = |what: &'static str| move |e: windows::core::Error| format!("{what}: {e}");
    let kinds = [D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_DIRECT];
    let render = offer.request.render;
    // SAFETY: plain creations and recordings on objects of ours; the mapped
    // memory is written within its size.
    unsafe {
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kinds[0], ..Default::default() })
            .map_err(said("queue"))?;
        let fence = || device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE).map_err(said("fence"));
        let fences = [fence()?, fence()?];
        let stamps = || -> Result<(ID3D12QueryHeap, ID3D12Resource, *const u64), String> {
            let mut made: Option<ID3D12QueryHeap> = None;
            let count = (SLOTS * TICKS) as u32;
            device
                .CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: count, NodeMask: 0 }, &mut made)
                .map_err(said("query heap"))?;
            let back = buffer(device, D3D12_HEAP_TYPE_READBACK, u64::from(count) * 8, D3D12_RESOURCE_STATE_COPY_DEST).map_err(said("read back"))?;
            let mut at = std::ptr::null_mut();
            back.Map(0, None, Some(&mut at)).map_err(said("map"))?;
            Ok((made.ok_or("no query heap")?, back, at.cast_const().cast()))
        };
        let (a, b) = (stamps()?, stamps()?);
        // The inputs, their noise and the feature, on a list of the compute queue, waited for.
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(kinds[0]).map_err(said("allocator"))?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, kinds[0], &allocator, None).map_err(said("list"))?;
        let mut inputs = Vec::new();
        let mut uploads = Vec::new();
        for (i, (format, bytes)) in INPUTS.into_iter().enumerate() {
            let t = texture(device, render, format, false).map_err(said("input"))?;
            let pitch = (render[0] * bytes).next_multiple_of(256);
            let size = pitch as usize * render[1] as usize;
            let up = buffer(device, D3D12_HEAP_TYPE_UPLOAD, size as u64, D3D12_RESOURCE_STATE_GENERIC_READ).map_err(said("upload"))?;
            let mut at = std::ptr::null_mut();
            up.Map(0, None, Some(&mut at)).map_err(said("map"))?;
            noise(std::slice::from_raw_parts_mut(at.cast::<u8>(), size), i == 1);
            up.Unmap(0, None);
            let mut to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&t),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                ..Default::default()
            };
            to.Anonymous.SubresourceIndex = 0;
            let mut from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&up),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                ..Default::default()
            };
            from.Anonymous.PlacedFootprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: render[0], Height: render[1], Depth: 1, RowPitch: pitch },
            };
            list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            let mut barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, ..Default::default() };
            barrier.Anonymous.Transition = std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: std::mem::transmute_copy(&t),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: D3D12_RESOURCE_STATE_COPY_DEST,
                StateAfter: D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            });
            list.ResourceBarrier(&[barrier]);
            inputs.push(t);
            uploads.push(up);
        }
        let output = texture(device, offer.request.output, DXGI_FORMAT_R16G16B16A16_FLOAT, true).map_err(said("output"))?;
        let request = ray::Request { auto_exposure: true, ..offer.request };
        let feature = {
            let _held = super::lock();
            ray::make(ngx, offer.flags, list.as_raw(), request, offer.packed, offer.preset)
        }
        .map_err(|r| format!("the feature on a compute list: {}", result_text(r)))?;
        list.Close().map_err(said("the feature's list does not close"))?;
        queue.ExecuteCommandLists(&[Some(list.cast().map_err(said("list"))?)]);
        queue.Signal(&fences[0], 1).map_err(said("signal"))?;
        if !wait(&fences[0], 1) {
            return Err("the feature's list did not end".into());
        }
        drop(uploads);
        let mut slots = Vec::new();
        for i in 0..SLOTS {
            let pair = |k: usize| -> Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList), String> {
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(kinds[k]).map_err(said("allocator"))?;
                let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, kinds[k], &allocator, None).map_err(said("list"))?;
                Ok((allocator, list))
            };
            let (mark_allocator, mark) = pair(0)?;
            let first = (i * TICKS) as u32;
            mark.EndQuery(&a.0, D3D12_QUERY_TYPE_TIMESTAMP, first);
            mark.ResolveQueryData(&a.0, D3D12_QUERY_TYPE_TIMESTAMP, first, 1, &a.1, u64::from(first) * 8);
            mark.Close().map_err(said("mark"))?;
            let lists = [pair(0)?, pair(1)?];
            for l in &lists {
                l.1.Close().map_err(said("list"))?;
            }
            slots.push(Slot { mark, _mark_allocator: mark_allocator, lists, done: [0; 2], pending: false, frame: 0, turn: 0, counts: false, ran: false });
        }
        let frequency = queue.GetTimestampFrequency().map_err(said("frequency"))? as f64;
        Ok(Probe {
            queue,
            fences,
            values: [1, 0],
            stamps: [a.0, b.0],
            back: [a.1, b.1],
            at: [a.2, b.2],
            frequency,
            slots,
            next: 0,
            waiting: None,
            frame: 0,
            turn: 0,
            started: Instant::now(),
            last: None,
            window: (0, Window::default()),
            past: Vec::new(),
            skipped: 0,
            late: 0,
            feature,
            inputs,
            output,
            render,
            evaluated: 0,
        })
    }
}

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len().max(1) as f64
}

impl Probe {
    fn turn(&self) -> Turn {
        turns().map_or(Turn::Off, |t| t[self.turn as usize % t.len()])
    }

    /// Records the evaluation on slot `i`'s list for queue `k`.
    fn record(&mut self, i: usize, k: usize) -> Result<(), String> {
        let ngx = super::ngx().ok_or("no NGX")?;
        let said = |what: &'static str| move |e: windows::core::Error| format!("{what}: {e}");
        let (allocator, list) = &self.slots[i].lists[k];
        let first = (i * TICKS) as u32 + 1;
        // SAFETY: the slot's last run is over (its fences were reached); live
        // objects the probe holds; the feature's map under NGX's lock.
        unsafe {
            allocator.Reset().map_err(said("allocator"))?;
            list.Reset(allocator, None).map_err(said("reset"))?;
            list.EndQuery(&self.stamps[k], D3D12_QUERY_TYPE_TIMESTAMP, first);
            {
                let _held = super::lock();
                let map = Map { params: self.feature.params as *mut Params, layout: ngx.layout };
                let names = [
                    c"Color",
                    c"Depth",
                    c"MotionVectors",
                    c"DLSS.Input.DiffuseAlbedo",
                    c"DLSS.Input.SpecularAlbedo",
                    c"GBuffer.Normals",
                ];
                for (name, r) in names.into_iter().zip(&self.inputs) {
                    map.set_resource(name, r.as_raw());
                }
                map.set_resource(c"Output", self.output.as_raw());
                map.set_f32(c"Jitter.Offset.X", 0.0);
                map.set_f32(c"Jitter.Offset.Y", 0.0);
                map.set_f32(c"MV.Scale.X", 1.0);
                map.set_f32(c"MV.Scale.Y", 1.0);
                map.set_i32(c"Reset", i32::from(self.evaluated == 0));
                map.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", self.render[0]);
                map.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", self.render[1]);
                map.set_f32(c"DLSS.Pre.Exposure", 1.0);
                map.set_f32(c"DLSS.Exposure.Scale", 1.0);
                map.set_f32(c"FrameTimeDeltaInMsec", 25.0);
                let result = (ngx.evaluate)(list.as_raw(), self.feature.handle as *const c_void, map.params, std::ptr::null());
                if !succeeded(result) {
                    return Err(format!("evaluating: {}", result_text(result)));
                }
            }
            list.EndQuery(&self.stamps[k], D3D12_QUERY_TYPE_TIMESTAMP, first + 1);
            list.ResolveQueryData(&self.stamps[k], D3D12_QUERY_TYPE_TIMESTAMP, first, 2, &self.back[k], u64::from(first) * 8);
            list.Close().map_err(said("the evaluation's list does not close"))?;
        }
        self.evaluated += 1;
        Ok(())
    }

    /// Sends slot `i`'s evaluation to the compute queue, behind value
    /// `behind` of the graphics queue's fence.
    fn send(&mut self, host: &crate::host::Host, i: usize, behind: u64) -> windows::core::Result<()> {
        let (_, fence, _) = host.graphics_sent();
        self.values[0] += 1;
        self.slots[i].done[0] = self.values[0];
        // SAFETY: closed list, our queue, a fence value signalled already.
        unsafe {
            self.queue.Wait(fence, behind)?;
            self.queue.ExecuteCommandLists(&[Some(self.slots[i].lists[0].1.cast()?)]);
            self.queue.Signal(&self.fences[0], self.values[0])
        }
    }

    fn done(&self, i: usize) -> bool {
        // SAFETY: plain queries.
        (0..2).all(|k| self.slots[i].done[k] <= unsafe { self.fences[k].GetCompletedValue() })
    }

    /// Reads what slot `i` wrote.
    fn read(&mut self, i: usize) {
        let tick = |k: usize, n: usize| {
            // SAFETY: ticks the slot's lists resolved, its fences reached.
            unsafe { self.at[k].add(i * TICKS + n).read_volatile() }
        };
        let frequency = self.frequency;
        let ms = |a: u64, b: u64| b.saturating_sub(a) as f64 * 1e3 / frequency;
        let s = &self.slots[i];
        let (frame, turn, counts, ran) = (s.frame, s.turn, s.counts, s.ran);
        let k = usize::from(s.done[1] != 0);
        let mark = tick(0, 0);
        let took = ran.then(|| (ms(tick(k, 1), tick(k, 2)), if k == 0 { ms(mark, tick(0, 1)) } else { 0.0 }));
        let before = self.last.replace((frame, turn, mark));
        if self.window.0 != turn {
            self.close(turn);
        }
        if !counts {
            return;
        }
        // The frame that this evaluation is in ends at the next mark, but a
        // turn's frames are all alike: the interval behind it stands for it.
        if let Some((f, t, m)) = before
            && f + 1 == frame
            && t == turn
        {
            self.window.1.frames.push(ms(m, mark));
        }
        if let Some((long, start)) = took {
            self.window.1.long.push(long);
            self.window.1.start.push(start);
        }
    }

    /// The turn read so far is over; `now` begins.
    fn close(&mut self, now: u64) {
        let (turn, w) = std::mem::replace(&mut self.window, (now, Window::default()));
        let Some(turns) = turns() else { return };
        if w.frames.len() < 20 {
            // Too little to say (a loading, a menu): the turns beside it are not compared across it.
            self.past.push((usize::MAX, 0.0, 0.0, 0.0));
            return;
        }
        let place = turn as usize % turns.len();
        self.past.push((place, mean(&w.frames), mean(&w.long), mean(&w.start)));
        if place + 1 == turns.len() {
            self.report(turns);
        }
    }

    fn report(&self, turns: &[Turn]) {
        let mut said = String::new();
        let mut serial = 0.0;
        let mut rows = Vec::new();
        for (p, turn) in turns.iter().enumerate().filter(|(_, t)| **t != Turn::Off) {
            let mut adds = Vec::new();
            let (mut long, mut start) = (Vec::new(), Vec::new());
            for w in self.past.windows(3) {
                if w[1].0 == p && [w[0].0, w[2].0].iter().all(|&o| o < turns.len() && turns[o] == Turn::Off) {
                    adds.push(w[1].1 - (w[0].1 + w[2].1) / 2.0);
                    long.push(w[1].2);
                    start.push(w[1].3);
                }
            }
            if adds.is_empty() {
                continue;
            }
            let m = mean(&adds);
            let sd = (adds.iter().map(|a| (a - m).powi(2)).sum::<f64>() / (adds.len().max(2) - 1) as f64).sqrt();
            if *turn == Turn::Serial {
                serial = m;
            }
            rows.push((*turn, m, sd / (adds.len() as f64).sqrt(), mean(&long), mean(&start), adds.len()));
        }
        for (turn, m, se, long, start, n) in rows {
            let part = if serial > 0.0 { 100.0 * m / serial } else { 0.0 };
            said += &format!(" | {turn:?}: {m:+.3} ms a frame (se {se:.3}, {n} turns), {part:.0}% of serial, itself {long:.2} ms, begun {start:.2} ms in");
        }
        let off: Vec<f64> = self.past.iter().filter(|p| p.0 < turns.len() && turns[p.0] == Turn::Off).map(|p| p.1).collect();
        tracing::info!(
            "RR ghost (CAIPI_RR_GHOST): a frame {:.2} ms without{said}; {} evaluations, {} frames left out, {} late",
            mean(&off),
            self.evaluated,
            self.skipped,
            self.late
        );
    }

    fn frame(&mut self, host: &crate::host::Host) -> Result<(), String> {
        let said = |what: &'static str| move |e: windows::core::Error| format!("{what}: {e}");
        let (graphics, fence, sent) = host.graphics_sent();
        self.frame += 1;
        // An evaluation whose place the frame did not reach goes now.
        if let Some(i) = self.waiting.take() {
            self.late += 1;
            self.send(host, i, sent).map_err(said("sending"))?;
        }
        // Oldest first.
        for n in 0..SLOTS {
            let i = (self.next + n) % SLOTS;
            if self.slots[i].pending {
                if !self.done(i) {
                    break;
                }
                self.slots[i].pending = false;
                self.read(i);
            }
        }
        if self.started.elapsed() >= TURN {
            self.turn += 1;
            self.started = Instant::now();
        }
        let i = self.next;
        if self.slots[i].pending {
            self.skipped += 1;
            return Ok(());
        }
        let turn = self.turn();
        let counts = self.started.elapsed() >= SETTLE;
        if turn != Turn::Off {
            self.record(i, usize::from(turn == Turn::Serial))?;
        }
        self.next = (i + 1) % SLOTS;
        self.values[0] += 1;
        let value = self.values[0];
        let slot = &mut self.slots[i];
        (slot.pending, slot.frame, slot.turn, slot.counts, slot.ran) = (true, self.frame, self.turn, counts, turn != Turn::Off);
        slot.done = [value, 0];
        // SAFETY: closed lists, live queues, a fence value signalled already.
        unsafe {
            self.queue.Wait(fence, sent).map_err(said("waiting"))?;
            self.queue.ExecuteCommandLists(&[Some(slot.mark.cast().map_err(said("list"))?)]);
            self.queue.Signal(&self.fences[0], value).map_err(said("signal"))?;
        }
        match turn {
            Turn::Off => {}
            Turn::At(0) => self.send(host, i, sent).map_err(said("sending"))?,
            Turn::At(k) => {
                // Not done until it is sent.
                self.slots[i].done[0] = u64::MAX;
                self.waiting = Some(i);
                WANTED.store(k, Relaxed);
            }
            Turn::Serial => {
                self.values[1] += 1;
                self.slots[i].done[1] = self.values[1];
                // SAFETY: a closed list of the graphics queue's kind.
                unsafe {
                    graphics.ExecuteCommandLists(&[Some(self.slots[i].lists[1].1.cast().map_err(said("list"))?)]);
                    graphics.Signal(&self.fences[1], self.values[1]).map_err(said("signal"))?;
                }
            }
        }
        Ok(())
    }
}

fn give_up(why: &str) {
    if !FAILED.swap(true, Relaxed) {
        tracing::warn!("RR ghost (CAIPI_RR_GHOST): off from now on: {why}");
    }
}

/// A submission's fence value was signalled on the graphics queue
/// (`crate::host::Host::signal`). Off: one load.
pub(crate) fn signalled(host: &crate::host::Host, value: u64) {
    let wanted = WANTED.load(Relaxed);
    if wanted == 0 || SINCE.fetch_add(1, Relaxed) + 1 != wanted {
        return;
    }
    WANTED.store(0, Relaxed);
    let mut probe = PROBE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = probe.as_mut()
        && let Some(i) = p.waiting.take()
        && let Err(e) = p.send(host, i, value)
    {
        give_up(&format!("sending: {e}"));
    }
}

/// Each title frame presented (`crate::host` frame count).
pub(crate) fn frame() {
    if turns().is_none() || FAILED.load(Relaxed) {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    WANTED.store(0, Relaxed);
    let mut probe = PROBE.lock().unwrap_or_else(|e| e.into_inner());
    SINCE.store(0, Relaxed);
    if probe.is_none() {
        let Some(offer) = *OFFER.lock().unwrap_or_else(|e| e.into_inner()) else { return };
        match make(host, offer) {
            Ok(p) => {
                tracing::info!(turns = ?turns(), render = ?p.render, "RR ghost (CAIPI_RR_GHOST): a second feature made on a compute list");
                *probe = Some(p);
            }
            Err(e) => return give_up(&e),
        }
    }
    if let Some(p) = probe.as_mut()
        && let Err(e) = p.frame(host)
    {
        give_up(&e);
    }
}

#[cfg(test)]
mod tests {
    use super::{Turn, parse};

    #[test]
    fn the_places_are_read() {
        assert_eq!(parse(None), None);
        assert_eq!(parse(Some("0")), None);
        assert_eq!(parse(Some("x")), None);
        assert_eq!(parse(Some("0,6")), Some(vec![Turn::Off, Turn::At(0), Turn::Off, Turn::At(6), Turn::Off, Turn::Serial]));
        assert_eq!(parse(Some("1")).map(|t| t.len()), Some(8));
    }
}
