//! `CAIPI_XMEM_LARGE_PAGES=report|cpu` (off by default): the title's
//! reservations that ask for 2 MiB pages and are CPU-only by every label the
//! title gave them, on large pages.
//!
//! On the console the title asks `XMemVirtualAlloc` for 2 MiB pages; the
//! runtime (`caipi_hle` xmem) drops the bit and reserves everything on 4 KiB
//! pages with write watching, as all title memory may be read by our GPU side
//! (decision 0007). The title's code is the process's biggest user of the
//! processor, and it runs on pages the TLB covers 8 MB of (Zen 3's 2,048 L2
//! entries) where 2 MiB pages cover 4 GB.
//!
//! Large pages take no write watch and no guard (`crate::watch`), so only
//! memory our GPU side never refreshes from may go on them. What counts as
//! CPU-only here ([`classify`]), all of it at the reservation:
//! - 2 MiB pages asked (the 64 KiB variant is AWE memory: never);
//! - reserved and committed in one call at an address of our choice (large
//!   pages are committed whole at reservation; a title committing later, or
//!   at its own address, is not taken);
//! - no allocation-type bits but reserve, commit, top-down and 2 MiB;
//! - XMem flags naming the CPU alone (processors field 1), with no other bit
//!   but the address field: not 32-bit, and none of the bits seen on GPU
//!   memory (0x20 on the pager's arena the ray-tracing builds read, 0x80,
//!   0x100, 0x200 on the coherent and write-combined heaps);
//! - protection plain CPU read-write with no GPU label but "GPU no access"
//!   (no GPU read, write, execute, coherent, uncached or write-combining);
//! - a whole number of 2 MiB pages.
//!
//! Anything else is refused and keeps the runtime's path. Afterwards, every
//! kernel asking of the write watch looks whether it meets such a reservation
//! ([`met`]): one met is not CPU-only after all. In `report` mode that is
//! logged (and the memory is watched as before); in `cpu` mode its copies
//! fall back to being taken whole at every refresh (the watch refuses large
//! pages, which every refresh path reads as "not watched": slower, never
//! stale), and no further reservation is converted.
//!
//! `cpu` needs `SeLockMemoryPrivilege` ("Lock pages in memory") held by the
//! account: without it, or when Windows has no contiguous 2 MiB pages left,
//! the reservation keeps the runtime's path, logged once per cause. Large
//! pages are never paged out: `CAIPI_XMEM_LARGE_PAGES_MAX_MB` (4096) caps
//! what is converted.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

const MIB: usize = 1 << 20;
const LARGE: usize = 2 * MIB;

/// The console's 2 MiB-page bit in an allocation type (the host's
/// `MEM_LARGE_PAGES`).
const PAGES_2M: u32 = 0x2000_0000;
/// With [`PAGES_2M`]: 64 KiB pages.
const PAGES_64K_BIT: u32 = 0x40_0000;
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_TOP_DOWN: u32 = 0x10_0000;
const PAGE_READWRITE: u32 = 4;
/// The console's "GPU no access" label in a protection.
const GPU_NO_ACCESS: u32 = 0x800;
/// The XMem flags' processors field: 1 the CPU alone.
const PROCESSORS: u64 = 3;
/// The XMem flags' address field (bits 12-14, `caipi_hle` xmem
/// `address_range`).
const ADDRESS_FIELD: u64 = 7 << 12;

/// `CAIPI_XMEM_LARGE_PAGES`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Off,
    /// Logs what `cpu` would convert; changes nothing.
    Report,
    /// Converts it.
    Cpu,
}

/// The mode, logged once.
pub fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("CAIPI_XMEM_LARGE_PAGES").ok();
        let mode = match value.as_deref().map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            None | Some("" | "0" | "off" | "no" | "false") => Mode::Off,
            Some("report") => Mode::Report,
            Some("cpu") => Mode::Cpu,
            Some(other) => {
                tracing::warn!("CAIPI_XMEM_LARGE_PAGES: {other:?} is not off, report or cpu; read as off");
                Mode::Off
            }
        };
        tracing::info!(
            ?mode,
            max_mb = max_bytes() / MIB,
            "perf: the title's CPU-only 2 MiB-page reservations on large pages (CAIPI_XMEM_LARGE_PAGES; report logs only)"
        );
        mode
    })
}

/// `CAIPI_XMEM_LARGE_PAGES_MAX_MB`: the most converted, bytes.
fn max_bytes() -> usize {
    static MAX: OnceLock<usize> = OnceLock::new();
    *MAX.get_or_init(|| {
        std::env::var("CAIPI_XMEM_LARGE_PAGES_MAX_MB")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(4096)
            .saturating_mul(MIB)
    })
}

/// Why a 2 MiB-page reservation is not taken for CPU-only.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    /// At the title's address: a commit inside a reservation, or a placed one.
    AtAddress,
    /// Reserved without a commit: committed later, which large pages cannot.
    NotCommitted,
    /// Allocation-type bits other than reserve, commit, top-down, 2 MiB.
    KindBits,
    /// The XMem flags name the GPU (or no processor).
    GpuReach,
    /// XMem flag bits not known on CPU-only memory (32-bit, 0x20, ...).
    FlagBits,
    /// A GPU label in the protection (access, coherent, uncached,
    /// write-combined).
    GpuProtection,
    /// The CPU's protection is not plain read-write (none, read-only,
    /// execute, guard).
    HostProtection,
    /// Not a whole number of 2 MiB pages.
    Size,
}
const REFUSALS: usize = 8;

impl Refusal {
    fn words(self) -> &'static str {
        match self {
            Refusal::AtAddress => "at the title's address",
            Refusal::NotCommitted => "reserved without a commit",
            Refusal::KindBits => "other allocation-type bits",
            Refusal::GpuReach => "the flags name the GPU",
            Refusal::FlagBits => "unknown flag bits for CPU memory",
            Refusal::GpuProtection => "a GPU label in the protection",
            Refusal::HostProtection => "not plain CPU read-write",
            Refusal::Size => "not whole 2 MiB pages",
        }
    }
}

/// Whether `XMemVirtualAlloc(base, size, kind, flags, protect)` asks for 2
/// MiB pages (`None` if not) and, if so, whether the memory is CPU-only by
/// the rules of the module docs. `base_given`: the title passed an address.
pub fn classify(base_given: bool, size: usize, kind: u32, flags: u64, protect: u32) -> Option<Result<(), Refusal>> {
    if kind & (PAGES_2M | PAGES_64K_BIT) != PAGES_2M {
        return None;
    }
    Some(if base_given {
        Err(Refusal::AtAddress)
    } else if kind & MEM_COMMIT == 0 {
        Err(Refusal::NotCommitted)
    } else if kind & !(MEM_COMMIT | MEM_RESERVE | MEM_TOP_DOWN | PAGES_2M) != 0 {
        Err(Refusal::KindBits)
    } else if flags & PROCESSORS != 1 {
        Err(Refusal::GpuReach)
    } else if flags & !(PROCESSORS | ADDRESS_FIELD) != 0 {
        Err(Refusal::FlagBits)
    } else if protect & !0xff & !GPU_NO_ACCESS != 0 {
        Err(Refusal::GpuProtection)
    } else if protect & 0xff != PAGE_READWRITE {
        Err(Refusal::HostProtection)
    } else if size == 0 || size % LARGE != 0 {
        Err(Refusal::Size)
    } else {
        Ok(())
    })
}

/// What the runtime does with a reservation ([`plan`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Plan {
    /// The runtime's path, nothing noted.
    Keep,
    /// The runtime's path; the reservation is noted CPU-only, to see whether
    /// the GPU side meets it (`report`, or `cpu` falling back).
    Note,
    /// Large pages (`cpu`): [`converted`] or [`fell_back`] follows.
    Convert,
}

/// Counts: 2 MiB-page requests, CPU-only ones and their bytes, converted and
/// their bytes, fallbacks and their bytes, asks of the GPU side that met a
/// noted reservation, reservations met.
static N: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
static REFUSED: [AtomicU64; REFUSALS] = [const { AtomicU64::new(0) }; REFUSALS];
/// A noted reservation was met by the GPU side: `cpu` converts no more.
static TAINTED: AtomicBool = AtomicBool::new(false);
/// Bytes converted, against [`max_bytes`].
static CONVERTED_BYTES: AtomicU64 = AtomicU64::new(0);

/// A reservation the title is about to make: what to do with it. Counts and
/// logs 2 MiB-page requests (the title makes a few dozen reservations).
pub fn plan(base_given: bool, size: usize, kind: u32, flags: u64, protect: u32) -> Plan {
    let mode = mode();
    if mode == Mode::Off {
        return Plan::Keep;
    }
    let Some(class) = classify(base_given, size, kind, flags, protect) else { return Plan::Keep };
    N[0].fetch_add(1, Relaxed);
    let words = format!("{:.1} MB, allocation type {kind:#x}, XMem flags {flags:#x}, protection {protect:#x}", size as f64 / 1e6);
    if let Err(why) = class {
        REFUSED[why as usize].fetch_add(1, Relaxed);
        tracing::info!("xmem large pages: a 2 MiB-page request not taken ({}): {words}", why.words());
        return Plan::Keep;
    }
    N[1].fetch_add(1, Relaxed);
    N[2].fetch_add(size as u64, Relaxed);
    if mode == Mode::Report {
        tracing::info!("xmem large pages (report): CPU-only, would be converted: {words}");
        return Plan::Note;
    }
    let why_not = if TAINTED.load(Relaxed) {
        Some("a CPU-only reservation was met by the GPU side")
    } else if CONVERTED_BYTES.load(Relaxed) as usize + size > max_bytes() {
        Some("over CAIPI_XMEM_LARGE_PAGES_MAX_MB")
    } else if let Err(why) = privilege() {
        Some(why)
    } else {
        None
    };
    if let Some(why) = why_not {
        fell_back_counted(size);
        once(why, || tracing::warn!("xmem large pages: kept on the runtime's path ({why}): {words}"));
        return Plan::Note;
    }
    Plan::Convert
}

/// A [`Plan::Convert`] reservation was made on large pages at `at`.
pub fn converted(at: usize, size: usize) {
    N[3].fetch_add(1, Relaxed);
    N[4].fetch_add(size as u64, Relaxed);
    CONVERTED_BYTES.fetch_add(size as u64, Relaxed);
    tracing::info!(at = format_args!("{at:#x}"), size_mb = size / MIB, "xmem large pages: a CPU-only reservation on large pages");
}

/// A [`Plan::Convert`] reservation failed on large pages with `error`: the
/// runtime's path makes it.
pub fn fell_back(size: usize, error: &std::io::Error) {
    fell_back_counted(size);
    let why = match error.raw_os_error() {
        Some(1450) => "no contiguous memory for 2 MiB pages (ERROR_NO_SYSTEM_RESOURCES)",
        Some(1314) => "privilege not held (ERROR_PRIVILEGE_NOT_HELD)",
        Some(1455) => "commit limit (ERROR_COMMITMENT_LIMIT)",
        Some(8) => "not enough memory (ERROR_NOT_ENOUGH_MEMORY)",
        Some(87) => "refused by the system (ERROR_INVALID_PARAMETER)",
        _ => "the allocation failed",
    };
    once(why, || tracing::warn!(size_mb = size / MIB, %error, "xmem large pages: kept on the runtime's path ({why})"));
}

fn fell_back_counted(size: usize) {
    N[5].fetch_add(1, Relaxed);
    N[6].fetch_add(size as u64, Relaxed);
}

/// Runs `log` the first time `why` is seen.
fn once(why: &'static str, log: impl FnOnce()) {
    static SEEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&why) {
        seen.push(why);
        drop(seen);
        log();
    }
}

/// Enables `SeLockMemoryPrivilege` in the process's token, once: an error
/// says why it cannot be (the account does not hold it, no large pages).
fn privilege() -> Result<(), &'static str> {
    static DONE: OnceLock<Result<(), &'static str>> = OnceLock::new();
    *DONE.get_or_init(|| {
        let r = enable_lock_memory();
        match r {
            Ok(()) => tracing::info!("xmem large pages: SeLockMemoryPrivilege enabled"),
            Err(why) => tracing::warn!("xmem large pages: off for the run, {why}; the reservations keep the runtime's path"),
        }
        r
    })
}

fn enable_lock_memory() -> Result<(), &'static str> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_NOT_ALL_ASSIGNED, GetLastError, HANDLE, LUID};
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
        TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Memory::GetLargePageMinimum;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // SAFETY: no arguments.
    match unsafe { GetLargePageMinimum() } {
        0 => return Err("the system has no large pages"),
        LARGE => {}
        _ => return Err("the system's large page is not 2 MiB"),
    }
    let name: Vec<u16> = "SeLockMemoryPrivilege\0".encode_utf16().collect();
    let mut luid = LUID { LowPart: 0, HighPart: 0 };
    // SAFETY: a NUL-terminated name and an out pointer.
    if unsafe { LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut luid) } == 0 {
        return Err("SeLockMemoryPrivilege unknown to the system");
    }
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: our own process's token, an out pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) } == 0 {
        return Err("the process's token cannot be opened");
    }
    let state = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
    };
    // SAFETY: the token opened above, one privilege, no previous state asked.
    let ok = unsafe { AdjustTokenPrivileges(token, 0, &state, 0, std::ptr::null_mut(), std::ptr::null_mut()) } != 0;
    // SAFETY: read right after the call.
    let error = unsafe { GetLastError() };
    // SAFETY: the token opened above.
    unsafe { CloseHandle(token) };
    if !ok {
        return Err("the privilege could not be adjusted");
    }
    if error == ERROR_NOT_ALL_ASSIGNED {
        return Err("SeLockMemoryPrivilege is not held by this account (Local Security Policy: Lock pages in memory)");
    }
    Ok(())
}

/// A noted reservation: its end and whether it is on large pages.
struct Noted {
    end: usize,
    large: bool,
    met: bool,
}

static NOTED: Mutex<BTreeMap<usize, Noted>> = Mutex::new(BTreeMap::new());
/// Whether [`NOTED`] holds any (asked first by [`met`]).
static ANY: AtomicBool = AtomicBool::new(false);

fn noted() -> std::sync::MutexGuard<'static, BTreeMap<usize, Noted>> {
    NOTED.lock().unwrap_or_else(|e| e.into_inner())
}

/// A reservation the runtime made at `[at, at + size)` (every one, with or
/// without a plan): one at an address of our choice replaces whatever was
/// noted there (the title gave that back with `VirtualFree`, which we do not
/// see); then a [`Plan::Note`] or converted one is noted. One at the title's
/// address inside memory on large pages is logged.
pub fn reserved(at: usize, size: usize, base_given: bool, plan: Plan, large: bool) {
    if mode() == Mode::Off {
        return;
    }
    let end = at.saturating_add(size);
    let mut map = noted();
    if base_given {
        let inside = map.range(..end).next_back().is_some_and(|(_, n)| n.end > at && n.large);
        if inside {
            drop(map);
            once("title call inside", || {
                tracing::warn!(at = format_args!("{at:#x}"), size, "xmem large pages: the title reserves or commits inside memory on large pages")
            });
        }
        return;
    }
    let gone: Vec<usize> = map.range(..end).filter(|(_, n)| n.end > at).map(|(&a, _)| a).collect();
    for a in gone {
        map.remove(&a);
    }
    if plan != Plan::Keep {
        map.insert(at, Noted { end, large, met: false });
    }
    ANY.store(!map.is_empty(), Relaxed);
}

/// The write watch is about to ask about `[start, end)` for the GPU side's
/// copies: if that meets a noted reservation, the reservation is not
/// CPU-only. Logged once per reservation; `cpu` converts no more.
#[inline]
pub(crate) fn met(start: usize, end: usize) {
    if !ANY.load(Relaxed) {
        return;
    }
    met_slow(start, end);
}

#[cold]
fn met_slow(start: usize, end: usize) {
    let mut map = noted();
    let Some((&at, n)) = map.range_mut(..end).next_back() else { return };
    if n.end <= start {
        return;
    }
    N[7].fetch_add(1, Relaxed);
    if n.met {
        return;
    }
    n.met = true;
    let (len, large) = (n.end - at, n.large);
    drop(map);
    N[8].fetch_add(1, Relaxed);
    TAINTED.store(true, Relaxed);
    if large {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            size_mb = len / MIB,
            asked = format_args!("{start:#x}..{end:#x}"),
            "xmem large pages: memory on large pages is read by the GPU side: its copies are taken whole at every refresh \
             (slower, not stale); no more reservations converted"
        );
    } else {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            size_mb = len / MIB,
            asked = format_args!("{start:#x}..{end:#x}"),
            "xmem large pages: a reservation taken for CPU-only is read by the GPU side: it is not, and is not converted"
        );
    }
}

/// The counts in words for the write watch's periodic line, or nothing when
/// off.
pub(crate) fn summary() -> String {
    let mode = mode();
    if mode == Mode::Off {
        return String::new();
    }
    let n = N.each_ref().map(|c| c.load(Relaxed));
    let refused: Vec<String> = REFUSED
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let c = c.load(Relaxed);
            (c > 0).then(|| format!("{} {c}", REFUSAL_WORDS[i]))
        })
        .collect();
    format!(
        "; xmem large pages ({}): 2 MiB requests {}, CPU-only {} ({:.0} MB), converted {} ({:.0} MB), fallbacks {} ({:.0} MB), \
         met by the GPU side {} (asks {}){}",
        if mode == Mode::Cpu { "cpu" } else { "report" },
        n[0],
        n[1],
        n[2] as f64 / 1e6,
        n[3],
        n[4] as f64 / 1e6,
        n[5],
        n[6] as f64 / 1e6,
        n[8],
        n[7],
        if refused.is_empty() { String::new() } else { format!(", refused: {}", refused.join(", ")) },
    )
}

const REFUSAL_WORDS: [&str; REFUSALS] = [
    "at the title's address",
    "reserved without a commit",
    "other allocation-type bits",
    "the flags name the GPU",
    "unknown flag bits for CPU memory",
    "a GPU label in the protection",
    "not plain CPU read-write",
    "not whole 2 MiB pages",
];

#[cfg(test)]
mod tests {
    use super::*;

    const RC: u32 = MEM_RESERVE | MEM_COMMIT;

    #[test]
    fn classify_takes_only_plain_cpu_only_2mib_reservations() {
        let mb = |n: usize| n * MIB;
        // Not 2 MiB pages: not asked about at all.
        assert_eq!(classify(false, mb(4), RC, 1, PAGE_READWRITE), None);
        assert_eq!(classify(false, mb(4), RC | PAGES_2M | PAGES_64K_BIT, 1, PAGE_READWRITE), None);
        // The one shape taken, with top-down, the address field and "GPU no access".
        assert_eq!(classify(false, mb(4), RC | PAGES_2M, 1, PAGE_READWRITE), Some(Ok(())));
        assert_eq!(classify(false, mb(64), RC | PAGES_2M | MEM_TOP_DOWN, 0x3001, PAGE_READWRITE | GPU_NO_ACCESS), Some(Ok(())));
        let refused = |base, size, kind, flags, protect| classify(base, size, kind, flags, protect).unwrap().unwrap_err();
        assert_eq!(refused(true, mb(4), RC | PAGES_2M, 1, PAGE_READWRITE), Refusal::AtAddress);
        assert_eq!(refused(false, mb(4), MEM_RESERVE | PAGES_2M, 1, PAGE_READWRITE), Refusal::NotCommitted);
        assert_eq!(refused(false, mb(4), RC | PAGES_2M | 0x8_0000, 1, PAGE_READWRITE), Refusal::KindBits);
        // The GPU named, or no processor.
        for flags in [0, 2, 3, 0x23, 0x27, 0x183, 0x283] {
            assert_eq!(refused(false, mb(4), RC | PAGES_2M, flags, PAGE_READWRITE), Refusal::GpuReach, "{flags:#x}");
        }
        // CPU-only with bits seen on GPU memory or unknown: 32-bit, the pager's 0x20.
        for flags in [0x5, 0x21, 0x81, 0x101, 0x201, 0x1_0001] {
            assert_eq!(refused(false, mb(4), RC | PAGES_2M, flags, PAGE_READWRITE), Refusal::FlagBits, "{flags:#x}");
        }
        // Any GPU label but "no access": read, write, execute, coherent, uncached, write-combined; the guard.
        for label in [0x100, 0x400, 0x1000, 0x2000, 0x4000, 0x8000, 0x1_0000, 0x2_0000, 0x4_0000] {
            assert_eq!(refused(false, mb(4), RC | PAGES_2M, 1, PAGE_READWRITE | label), Refusal::GpuProtection, "{label:#x}");
        }
        for host in [0, 1, 2, 0x20, 0x40] {
            assert_eq!(refused(false, mb(4), RC | PAGES_2M, 1, host), Refusal::HostProtection, "{host:#x}");
        }
        for size in [0, MIB, mb(3), mb(4) + 4096] {
            assert_eq!(refused(false, size, RC | PAGES_2M, 1, PAGE_READWRITE), Refusal::Size, "{size}");
        }
        // The title's GPU heaps as `regions` knows them: never taken, 2 MiB asked or not.
        for (kind, flags, protect) in [(0x2040_2000, 0x23, 0x2404), (0x2000_3000, 0x283, 0x2404), (0x2000_3000, 0x183, 0x2_2004)] {
            assert!(classify(false, mb(64), kind, flags, protect).is_none_or(|c| c.is_err()));
        }
        assert_eq!(REFUSAL_WORDS[Refusal::Size as usize], Refusal::Size.words());
        assert_eq!(REFUSAL_WORDS[Refusal::AtAddress as usize], Refusal::AtAddress.words());
    }
}
