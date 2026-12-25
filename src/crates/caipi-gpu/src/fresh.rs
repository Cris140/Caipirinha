//! `CAIPI_DRIVER_BACKGROUND=mix` ([`crate::driverwork`]): the title's compute
//! pipelines made once more behind the driver's background work.
//!
//! That work replaces the code of the pipelines the title runs. Measured on an
//! RTX 3090 (12/23): the few heavy compute programs ([`KEEP`]) and the draws
//! come out faster of it, the hundreds of small dispatches slower (two to three
//! times the time a call), for the rest of the run. So the driver works for a
//! while and is stopped; the pipelines of the other compute programs made up to
//! then are made again, which gives them the code they started with, and binds
//! take those ([`pick`]). Pipelines made later never had the work. The code run
//! is the same program's either way; the picture does not change.
//!
//! `CAIPI_DRIVER_KEEP=<hash>,...`: other programs than [`KEEP`] (their hashes'
//! beginnings). `CAIPI_DRIVER_MIX_TURN=<seconds>` (a measurement): binds take
//! the new ones and the first ones in turns, and the frames of each are said.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::ID3D12RootSignature;

use crate::pipeline::Shader;
use crate::pipeline::host::HostPipeline;

/// The programs whose code the driver's work makes faster: the volumetric
/// fog, the reflections' temporal resolve, the probes' shading, the final
/// gather (1440p quality with Ray Reconstruction, four runs, 23/12/2026).
const KEEP: [&str; 7] =
    ["8bbcbda6008eaa37", "34fb51b8a0312e82", "a53a7977fe762268", "2fe078146e7045ff", "915ed81ea580a276", "2dc364df5d3278b8", "940c2635dc1312f4"];

fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("CAIPI_DRIVER_BACKGROUND").is_ok_and(|v| {
            let v = v.trim().to_ascii_lowercase();
            v == "mix" || v.starts_with("mix:")
        })
    })
}

fn stays(hash: &str) -> bool {
    static OTHER: OnceLock<Option<Vec<String>>> = OnceLock::new();
    let other = OTHER.get_or_init(|| {
        let v = std::env::var("CAIPI_DRIVER_KEEP").ok()?;
        Some(v.split(',').map(|h| h.trim().to_ascii_lowercase()).filter(|h| h.len() >= 8).collect())
    });
    match other {
        Some(list) => list.iter().any(|h| hash.starts_with(h.as_str())),
        None => KEEP.contains(&hash),
    }
}

struct Job {
    shaders: Vec<Arc<Shader>>,
    root: ID3D12RootSignature,
    cell: Arc<OnceLock<HostPipeline>>,
}

/// The pipelines to make again, until the driver's work is over.
static JOBS: Mutex<Option<Vec<Job>>> = Mutex::new(Some(Vec::new()));
/// Some are made; binds take them.
static ON: AtomicBool = AtomicBool::new(false);
static TAKEN: AtomicU64 = AtomicU64::new(0);

/// `made`, a host pipeline just made and kept (`crate::pipeline::make`).
pub(crate) fn kept(shaders: &[Arc<Shader>], made: &HostPipeline) {
    if !asked() {
        return;
    }
    let [cs] = shaders else { return };
    if cs.stage != "compute" || stays(&cs.hash) || made.quad_stage {
        return;
    }
    let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    // (None: the driver's work is over, this one keeps its first code.)
    let Some(jobs) = jobs.as_mut() else { return };
    let cell = Arc::new(OnceLock::new());
    if made.fresh.set(cell.clone()).is_ok() {
        jobs.push(Job { shaders: shaders.to_vec(), root: made.root.clone(), cell });
    }
}

/// The driver's work is over: makes them, on the caller's thread.
pub(crate) fn learned() {
    let Some(jobs) = JOBS.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    let (asked, begun) = (jobs.len(), Instant::now());
    let mut made = 0u32;
    // SAFETY: this thread's own pseudo-handle; it draws nothing.
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    for job in jobs {
        let code = crate::recordread::Code { instead: &[], own_root: false, root: &job.root };
        if let Some(p) = HostPipeline::twin(&job.shaders, None, &code)
            && job.cell.set(p).is_ok()
        {
            made += 1;
        }
    }
    tracing::info!(
        asked,
        made,
        seconds = format_args!("{:.1}", begun.elapsed().as_secs_f32()),
        "driver background: the other compute pipelines made again, as they were before its work (CAIPI_DRIVER_BACKGROUND=mix)"
    );
    ON.store(true, Relaxed);
}

/// What a dispatch binds for `p`. Off: one load.
#[inline(always)]
pub(crate) fn pick(p: &HostPipeline) -> &HostPipeline {
    if !ON.load(Relaxed) {
        return p;
    }
    match p.fresh.get().and_then(|cell| cell.get()) {
        Some(fresh) => {
            #[cfg(feature = "diagnostics")]
            TAKEN.fetch_add(1, Relaxed);
            fresh
        }
        None => p,
    }
}

struct Turns {
    long: Duration,
    began: Instant,
    last: Instant,
    frames: Vec<f64>,
    /// Whether each turn done was the new ones', its mean frame.
    past: Vec<(bool, f64)>,
}

/// Each title frame presented: the measurement's turns (`CAIPI_DRIVER_MIX_TURN`).
pub(crate) fn frame() {
    static LONG: OnceLock<Option<Duration>> = OnceLock::new();
    static TURNS: Mutex<Option<Turns>> = Mutex::new(None);
    static BEGUN: AtomicBool = AtomicBool::new(false);
    let long = LONG.get_or_init(|| {
        let v = std::env::var("CAIPI_DRIVER_MIX_TURN").ok()?;
        asked().then(|| v.trim().parse().ok()).flatten().filter(|s| *s > 1).map(Duration::from_secs)
    });
    let Some(long) = *long else { return };
    if !BEGUN.load(Relaxed) && !ON.load(Relaxed) {
        return;
    }
    BEGUN.store(true, Relaxed);
    let now = Instant::now();
    let mut turns = TURNS.lock().unwrap_or_else(|e| e.into_inner());
    let t = turns.get_or_insert_with(|| Turns { long, began: now, last: now, frames: Vec::new(), past: Vec::new() });
    let ms = (now - t.last).as_secs_f64() * 1e3;
    t.last = now;
    // The frames in flight at a turn's start are the last one's.
    if now - t.began > Duration::from_millis(700) {
        t.frames.push(ms);
    }
    if now - t.began < t.long {
        return;
    }
    let fresh = ON.load(Relaxed);
    let mean = t.frames.iter().sum::<f64>() / t.frames.len().max(1) as f64;
    t.past.push((fresh, mean));
    t.frames.clear();
    t.began = now;
    ON.store(!fresh, Relaxed);
    let gains: Vec<f64> =
        t.past.windows(3).filter(|w| w[1].0).map(|w| w[1].1 - (w[0].1 + w[2].1) / 2.0).collect();
    if !gains.is_empty() {
        let n = gains.len() as f64;
        let m = gains.iter().sum::<f64>() / n;
        let se = (gains.iter().map(|g| (g - m).powi(2)).sum::<f64>() / (n - 1.0).max(1.0) / n).sqrt();
        tracing::info!(
            "driver background, turns: {} {mean:.3} ms a frame; made again against first ones {m:+.3} ms (se {se:.3}, {n} turns)",
            if fresh { "made again" } else { "first ones" }
        );
    }
}

#[cfg(test)]
mod tests {
    use super::stays;

    #[test]
    fn the_heavy_programs_stay() {
        assert!(stays("8bbcbda6008eaa37"));
        assert!(!stays("a25ed0e3d4d521ba"));
    }
}
