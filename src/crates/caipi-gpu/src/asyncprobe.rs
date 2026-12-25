//! The async compute micro-test (`CAIPI_ASYNC_PROBE`): does the host card
//! run work on a compute queue beside the direct queue's, or does it take
//! turns between them?
//!
//! The title never uses a compute queue: all of its work runs on the direct
//! queue, one command after another, with the card's SMs ~18% busy. Moving
//! some of it to a queue of its own only pays if the card runs the two
//! queues at once. A GPU Trace saw the XeSS frame generation's own queue
//! cost ~77 µs a switch, ~2 ms a frame: taking turns, not running beside.
//!
//! With the switch on, each title frame a dispatch of ours, a few groups of
//! arithmetic for about `micros` µs alone, is submitted on a compute queue of
//! its own: it shares nothing with the title's work and waits for no other
//! queue. It is on and off in turns of [`WINDOW`]; each window logs the
//! frames' mean interval and the dispatch's time on the card (timestamps on
//! its queue). If the two queues run at once, frames take about as long
//! with it as without; if they take turns, each frame takes the dispatch's
//! time longer (or more, with the switches).
//!
//! Value: `1` (4 groups, 1500 µs), or `groups,micros`. The dispatch's
//! length is set at its first use by timing it alone (a few submissions
//! waited for), and said.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{Interface, s};

/// How long the dispatch is on, then off.
const WINDOW: Duration = Duration::from_secs(10);
/// Submissions in flight at most.
const SLOTS: usize = 4;

const SOURCE: &str = r"
RWByteAddressBuffer Out : register(u0);
cbuffer C : register(b0) { uint Iterations; uint Seed; };
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    float a = asfloat((Seed & 0x007fffff) | 0x3f800000) + id.x;
    float b = a * 0.5f, c = a * 0.25f, d = a * 0.125f;
    [loop] for (uint i = 0; i < Iterations; ++i) {
        a = a * 0.99991f + 0.5f;
        b = b * 0.99993f + 0.25f;
        c = c * 0.99995f + 0.125f;
        d = d * 0.99997f + 0.0625f;
    }
    // Never true in practice: keeps the loop.
    if (a + b + c + d == 12345.678f) Out.Store(0, asuint(a));
}
";

/// The switch: groups and the dispatch's length alone, in µs.
fn asked() -> Option<(u32, u32)> {
    static ASKED: OnceLock<Option<(u32, u32)>> = OnceLock::new();
    *ASKED.get_or_init(|| parse(std::env::var("CAIPI_ASYNC_PROBE").ok().as_deref()))
}

fn parse(value: Option<&str>) -> Option<(u32, u32)> {
    let v = value?.trim();
    if v.is_empty() || v == "0" || v.eq_ignore_ascii_case("off") {
        return None;
    }
    match v.split_once(',') {
        Some((g, m)) => Some((g.trim().parse().ok()?, m.trim().parse().ok()?)).filter(|&(g, m)| g > 0 && m > 0),
        None => Some((4, 1500)),
    }
}

struct Slot {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    /// The fence value its last submission signals (0: none yet).
    value: u64,
    /// Whether that submission's times are still to be read.
    pending: bool,
}

struct Probe {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    out: ID3D12Resource,
    stamps: ID3D12QueryHeap,
    back: ID3D12Resource,
    /// The read-back buffer, mapped: two ticks a slot.
    at: *const u64,
    frequency: f64,
    slots: Vec<Slot>,
    next: usize,
    value: u64,
    groups: u32,
    iterations: u32,
    /// The dispatch's time alone, as set.
    alone: f64,
    // The window under way.
    started: Instant,
    window: u64,
    last_frame: Option<Instant>,
    intervals: Vec<f64>,
    times: Vec<f64>,
    skipped: u64,
    /// Means of the windows so far: (on, mean interval ms) of each.
    windows: Vec<(bool, f64)>,
}

// SAFETY: the mapped pointer is read under the probe's lock only.
unsafe impl Send for Probe {}

static PROBE: Mutex<Option<Probe>> = Mutex::new(None);
static FAILED: OnceLock<()> = OnceLock::new();

fn buffer(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, size: u64, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)? };
    made.ok_or_else(windows::core::Error::empty)
}

fn make(device: &ID3D12Device, groups: u32) -> windows::core::Result<Probe> {
    let kind = D3D12_COMMAND_LIST_TYPE_COMPUTE;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: static source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(SOURCE.as_ptr().cast(), SOURCE.len(), s!("async_probe"), None, None, s!("main"), s!("cs_5_1"), 0, 0, &mut code, Some(&mut errors))
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe { std::slice::from_raw_parts(errors.GetBufferPointer().cast::<u8>(), errors.GetBufferSize()) };
            tracing::warn!("async probe: shader did not compile: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    let root = crate::host::root_signature_from_params(
        device,
        &[crate::host::root_param_constants(0, 2), crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0)],
    )?;
    // SAFETY: plain creations; the blob's own bytes.
    unsafe {
        let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        let pso: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
            ..Default::default()
        })?;
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() })?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let out = buffer(device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
        let back = buffer(device, D3D12_HEAP_TYPE_READBACK, (SLOTS * 16) as u64, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST)?;
        let mut stamps: Option<ID3D12QueryHeap> = None;
        device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: (SLOTS * 2) as u32, NodeMask: 0 }, &mut stamps)?;
        let stamps = stamps.ok_or_else(windows::core::Error::empty)?;
        let mut at = std::ptr::null_mut();
        back.Map(0, None, Some(&mut at))?;
        let mut slots = Vec::new();
        for _ in 0..SLOTS {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(kind)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, kind, &allocator, &pso)?;
            list.Close()?;
            slots.push(Slot { allocator, list, value: 0, pending: false });
        }
        let frequency = queue.GetTimestampFrequency()? as f64;
        Ok(Probe {
            queue,
            fence,
            root,
            pso,
            out,
            stamps,
            back,
            at: at.cast(),
            frequency,
            slots,
            next: 0,
            value: 0,
            groups,
            iterations: 0,
            alone: 0.0,
            started: Instant::now(),
            window: 0,
            last_frame: None,
            intervals: Vec::new(),
            times: Vec::new(),
            skipped: 0,
            windows: Vec::new(),
        })
    }
}

impl Probe {
    /// Records and submits the dispatch on slot `i` with `iterations`.
    fn submit(&mut self, i: usize, iterations: u32) -> windows::core::Result<()> {
        self.value += 1;
        let value = self.value;
        let s = &mut self.slots[i];
        // SAFETY: the slot's last submission is done (its fence was reached);
        // live objects the probe holds.
        unsafe {
            s.allocator.Reset()?;
            s.list.Reset(&s.allocator, &self.pso)?;
            let first = (i * 2) as u32;
            s.list.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, first);
            s.list.SetComputeRootSignature(&self.root);
            let constants = [iterations, value as u32];
            s.list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
            s.list.SetComputeRootUnorderedAccessView(1, self.out.GetGPUVirtualAddress());
            s.list.Dispatch(self.groups, 1, 1);
            s.list.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, first + 1);
            s.list.ResolveQueryData(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, first, 2, &self.back, (i * 16) as u64);
            s.list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(s.list.cast()?)]);
            self.queue.Signal(&self.fence, value)?;
        }
        s.value = value;
        s.pending = true;
        Ok(())
    }

    fn done(&self, i: usize) -> bool {
        // SAFETY: a plain query.
        self.slots[i].value <= unsafe { self.fence.GetCompletedValue() }
    }

    /// The card's time of slot `i`'s last dispatch, in µs.
    fn time(&self, i: usize) -> f64 {
        // SAFETY: two ticks the slot's resolve wrote, its fence reached.
        let (a, b) = unsafe { (self.at.add(i * 2).read_volatile(), self.at.add(i * 2 + 1).read_volatile()) };
        b.saturating_sub(a) as f64 * 1e6 / self.frequency
    }

    /// Waits for every submission.
    fn wait(&self) {
        for _ in 0..2000 {
            // SAFETY: a plain query.
            if unsafe { self.fence.GetCompletedValue() } >= self.value {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Sets the iterations that take `micros` µs alone: a few submissions
    /// timed, each waited for.
    fn calibrate(&mut self, micros: u32) -> windows::core::Result<()> {
        let mut iterations = 20_000u32;
        let mut took = 0.0;
        for _ in 0..6 {
            self.submit(0, iterations)?;
            self.wait();
            took = self.time(0);
            self.slots[0].pending = false;
            if took <= 0.0 {
                break;
            }
            let scaled = (f64::from(iterations) * f64::from(micros) / took).clamp(100.0, 50_000_000.0) as u32;
            if (took - f64::from(micros)).abs() < f64::from(micros) * 0.05 {
                break;
            }
            iterations = scaled;
        }
        self.iterations = iterations;
        self.alone = took;
        Ok(())
    }

    fn on(&self) -> bool {
        // Windows 0, 2, 4…: off; 1, 3, 5…: on.
        self.window % 2 == 1
    }

    /// Closes the window under way: its line, and the sums of the windows so far.
    fn close_window(&mut self) {
        let on = self.on();
        let n = self.intervals.len();
        if n > 0 {
            let mean = self.intervals.iter().sum::<f64>() / n as f64;
            let mut sorted = self.intervals.clone();
            sorted.sort_by(f64::total_cmp);
            let median = sorted[n / 2];
            let mut times = self.times.clone();
            times.sort_by(f64::total_cmp);
            let t = |q: f64| times.get(((times.len() as f64 - 1.0) * q) as usize).copied().unwrap_or(0.0);
            let tmean = if times.is_empty() { 0.0 } else { times.iter().sum::<f64>() / times.len() as f64 };
            tracing::info!(
                "async probe (CAIPI_ASYNC_PROBE), window {} {}: {n} frames, a frame {mean:.2} ms mean ({median:.2} median, {:.1} \
                 fps); the dispatch on the card {} times, {tmean:.0} µs mean ({:.0} median, {:.0} p90, {:.0} max; {:.0} alone), \
                 {} frames without one (the queue behind)",
                self.window,
                if on { "ON" } else { "off" },
                1000.0 / mean,
                times.len(),
                t(0.5),
                t(0.9),
                t(1.0),
                self.alone,
                self.skipped,
            );
            // Frames over a second are loading or a pause: the window is not counted.
            if median < 1000.0 {
                self.windows.push((on, mean));
            }
        }
        // Pairs of windows next to each other, on against off.
        let (mut on_sum, mut off_sum, mut pairs) = (0.0, 0.0, 0);
        for w in self.windows.windows(2) {
            if let [(a_on, a), (b_on, b)] = *w
                && a_on != b_on
            {
                let (on_ms, off_ms) = if a_on { (a, b) } else { (b, a) };
                on_sum += on_ms;
                off_sum += off_ms;
                pairs += 1;
            }
        }
        if pairs > 0 {
            let (on_ms, off_ms) = (on_sum / f64::from(pairs), off_sum / f64::from(pairs));
            tracing::info!(
                "async probe, so far over {pairs} neighbouring on/off pairs: a frame {on_ms:.2} ms with the dispatch, {off_ms:.2} ms \
                 without: {:+.2} ms a frame for a dispatch of {:.0} µs alone ({:.0}% of it; 0% = the queues run at once, 100% \
                 = they take turns)",
                on_ms - off_ms,
                self.alone,
                (on_ms - off_ms) * 1000.0 * 100.0 / self.alone.max(1.0),
            );
        }
        self.intervals.clear();
        self.times.clear();
        self.skipped = 0;
        self.window += 1;
        self.started = Instant::now();
    }

    fn frame(&mut self) {
        let now = Instant::now();
        if let Some(before) = self.last_frame.replace(now) {
            self.intervals.push((now - before).as_secs_f64() * 1000.0);
        }
        // Times of the submissions done.
        for i in 0..SLOTS {
            if self.slots[i].pending && self.done(i) {
                self.slots[i].pending = false;
                let t = self.time(i);
                self.times.push(t);
            }
        }
        if self.started.elapsed() >= WINDOW {
            self.close_window();
            self.last_frame = Some(now);
        }
        if !self.on() {
            return;
        }
        let i = self.next;
        if self.slots[i].pending || !self.done(i) {
            self.skipped += 1;
            return;
        }
        if let Err(e) = self.submit(i, self.iterations) {
            tracing::warn!(error = %e, "async probe: a submission failed; off from now on");
            let _ = FAILED.set(());
            return;
        }
        self.next = (i + 1) % SLOTS;
    }
}

/// Each title frame presented (`crate::host` frame count): with the switch
/// on, the probe's turn. Off: one load.
pub(crate) fn frame() {
    let Some((groups, micros)) = asked() else {
        return;
    };
    if FAILED.get().is_some() {
        return;
    }
    let mut probe = PROBE.lock().unwrap_or_else(|e| e.into_inner());
    if probe.is_none() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let made = make(&host.device, groups).and_then(|mut p| p.calibrate(micros).map(|()| p));
        match made {
            Ok(p) => {
                tracing::info!(
                    groups,
                    iterations = p.iterations,
                    alone_us = format_args!("{:.0}", p.alone),
                    window_s = WINDOW.as_secs(),
                    "async probe (CAIPI_ASYNC_PROBE): a dispatch of ours on a compute queue of its own, nothing shared with \
                     the title's, on and off in turns; first window off"
                );
                *probe = Some(p);
            }
            Err(e) => {
                tracing::warn!(error = %e, "async probe: not made");
                let _ = FAILED.set(());
                return;
            }
        }
    }
    if let Some(p) = probe.as_mut() {
        p.frame();
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn the_switch_is_read() {
        assert_eq!(parse(None), None);
        assert_eq!(parse(Some("0")), None);
        assert_eq!(parse(Some(" ")), None);
        assert_eq!(parse(Some("1")), Some((4, 1500)));
        assert_eq!(parse(Some("8, 3000")), Some((8, 3000)));
        assert_eq!(parse(Some("0,10")), None);
        assert_eq!(parse(Some("x,y")), None);
    }
}
