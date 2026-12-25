//! Bounded background trimmer of the driver shader cache's resident pages
//! (`CAIPI_RAM_TRIM`, default on; `0`/`off`/`false`/`no` turns it off).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

const SLICE_BYTES: usize = 4 << 20;
const BUDGET: Duration = Duration::from_millis(2);
const MIN_VIEW_BYTES: usize = 16 << 20;
const PASS_INTERVAL: Duration = Duration::from_secs(15);
const LOW_RAM_MB: u64 = 4096;

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_enabled(std::env::var("CAIPI_RAM_TRIM").ok().as_deref());
        tracing::info!(on, "perf: driver shader-cache working-set trimmer (CAIPI_RAM_TRIM, default on)");
        on
    })
}

fn parse_enabled(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn is_driver_cache_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".nvph")
        || lower.contains("\\nvidia\\dxcache\\")
        || lower.contains("\\nvidia\\glcache\\")
        || lower.contains("\\d3dscache\\")
        || lower.contains("\\amd\\dxcache\\")
}

fn pipelines_busy() -> bool {
    let [_, _, making, waiting] = crate::pipeline::host_counts();
    making != 0 || waiting != 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Region {
    base: usize,
    end: usize,
    trim: bool,
}

#[derive(Debug)]
struct Walk {
    cursor: usize,
    pass_done: Option<Instant>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Tick {
    unlocked: usize,
    wrapped: bool,
}

impl Walk {
    fn new() -> Self {
        Self { cursor: 0, pass_done: None }
    }

    fn due(&self, now: Instant, low_ram: impl FnOnce() -> bool) -> bool {
        self.cursor != 0 || self.pass_done.is_none_or(|t| now.duration_since(t) >= PASS_INTERVAL) || low_ram()
    }

    fn step(
        &mut self,
        mut out_of_time: impl FnMut() -> bool,
        mut busy: impl FnMut() -> bool,
        mut query: impl FnMut(usize) -> Option<Region>,
        mut unlock: impl FnMut(usize, usize),
    ) -> Tick {
        let mut tick = Tick::default();
        loop {
            if out_of_time() || busy() {
                return tick;
            }
            let Some(region) = query(self.cursor).filter(|r| r.end > r.base && r.end > self.cursor) else {
                self.cursor = 0;
                tick.wrapped = true;
                return tick;
            };
            if region.trim {
                let mut at = self.cursor.max(region.base);
                while at < region.end {
                    if out_of_time() || busy() {
                        self.cursor = at;
                        return tick;
                    }
                    let len = (region.end - at).min(SLICE_BYTES);
                    unlock(at, len);
                    tick.unlocked += len;
                    at += len;
                }
            }
            self.cursor = region.end;
        }
    }
}

static POKE: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();
static STARTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn poke() {
    if !enabled() || pipelines_busy() {
        return;
    }
    let pair = POKE.get_or_init(|| (Mutex::new(false), Condvar::new()));
    if !STARTED.swap(true, Ordering::AcqRel)
        && let Err(error) = std::thread::Builder::new().name("caipi-ramtrim".into()).spawn(worker)
    {
        tracing::warn!(%error, "ramtrim: no thread, the driver cache's pages stay resident");
        return;
    }
    if let Ok(mut pending) = pair.0.try_lock() {
        *pending = true;
        pair.1.notify_one();
    }
}

#[cfg(windows)]
fn worker() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
    }
    let Some(pair) = POKE.get() else { return };
    let mut walk = Walk::new();
    let mut total_mib: u64 = 0;
    let mut names = win::Names::default();
    loop {
        {
            let mut pending = pair.0.lock().unwrap_or_else(|e| e.into_inner());
            while !*pending {
                pending = pair.1.wait(pending).unwrap_or_else(|e| e.into_inner());
            }
            *pending = false;
        }
        if pipelines_busy() || !walk.due(Instant::now(), || win::available_ram_mb() < LOW_RAM_MB) {
            continue;
        }
        let began = Instant::now();
        let tick = walk.step(
            || began.elapsed() >= BUDGET,
            pipelines_busy,
            |at| win::region(at, &mut names),
            |at, len| win::unlock(at, len),
        );
        if tick.wrapped {
            walk.pass_done = Some(Instant::now());
            names.clear();
        }
        if tick.unlocked > 0 {
            total_mib += (tick.unlocked as u64) >> 20;
            tracing::debug!(
                slice_mib = tick.unlocked >> 20,
                total_mib,
                "ramtrim: driver shader-cache pages taken out of the working set"
            );
        }
    }
}

#[cfg(not(windows))]
fn worker() {}

#[cfg(windows)]
mod win {
    use super::{MIN_VIEW_BYTES, Region, is_driver_cache_path};
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, VirtualQuery,
        VirtualUnlock,
    };
    use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    #[derive(Default)]
    pub(super) struct Names(crate::host::FastMap<usize, bool>);

    impl Names {
        pub(super) fn clear(&mut self) {
            self.0.clear();
        }
    }

    pub(super) fn available_ram_mb() -> u64 {
        let mut mem: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        mem.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 { mem.ullAvailPhys >> 20 } else { u64::MAX }
    }

    pub(super) fn region(at: usize, names: &mut Names) -> Option<Region> {
        let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let got = unsafe { VirtualQuery(at as *const _, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if got == 0 || mbi.RegionSize == 0 {
            return None;
        }
        let base = mbi.BaseAddress as usize;
        let end = base.saturating_add(mbi.RegionSize);
        let candidate = mbi.State == MEM_COMMIT
            && mbi.Type == MEM_MAPPED
            && mbi.RegionSize >= MIN_VIEW_BYTES
            && mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0
            && mbi.Protect & 0xff == PAGE_READONLY;
        let trim = candidate
            && *names.0.entry(mbi.AllocationBase as usize).or_insert_with(|| {
                let mut name = [0u16; 512];
                let n = unsafe {
                    K32GetMappedFileNameW(GetCurrentProcess(), mbi.AllocationBase, name.as_mut_ptr(), name.len() as u32)
                } as usize;
                n > 0 && n <= name.len() && is_driver_cache_path(&String::from_utf16_lossy(&name[..n]))
            });
        Some(Region { base, end, trim })
    }

    pub(super) fn unlock(at: usize, len: usize) {
        unsafe {
            VirtualUnlock(at as *const _, len);
        }
    }
}
