//! Which of the host's processors the title runs on.
//!
//! The console is uniform: eight cores of one kind with two hardware
//! threads each, seven of them the title's, which are the fourteen
//! processors its masks count. The title places its threads by those
//! numbers with `SetThreadGroupAffinity`, its only placement call (the five
//! recording threads share 8 to 12). On the console that only keeps groups
//! of threads apart; it says nothing about which of a host's cores are the
//! better ones, and a host has kinds: cores with a larger shared cache, or
//! cores of a faster class.
//!
//! `CAIPI_CORES` says what is done:
//! - `fast`, the default: the threads that run the title are bound to the
//!   host's better cores ([`better`]), with the layer's threads that do a
//!   frame's work beside them, and the title's masks are not passed on: the
//!   host's scheduler spreads those threads over those cores. Every other
//!   thread runs on all the processors the process was started with, so
//!   that compiles and writes do not take processors from the title's
//!   threads while the others idle: the layer's pipeline workers, its
//!   writers and watchers, the emulated console units (storage, XMA), and
//!   the host libraries' threads (the host D3D12's, the card driver's, the
//!   host's thread pool). The process itself is not bound: a thread's mask
//!   must lie inside its process's. A new thread starts with its process's
//!   mask, not its creator's (on Windows; Wine's server does the same), so
//!   each thread is bound by itself, before it runs anything of its own:
//!   - the title's main thread first thing (`spawn_main`'s start, [`title_thread`]);
//!   - every thread a title image creates: the title's `CreateThread` is
//!     this module's, which creates it suspended and binds it ([`CreateThread`]);
//!   - the layer's threads that run title code (the task queues' workers,
//!     delayed deliveries and completions, input callbacks, suspend
//!     routines) as each starts ([`title_thread`]);
//!   - the layer's frame threads as each starts (`caipi_gpu::on_frame_thread`).
//!
//!   A mask a title image gives a thread with `SetThreadAffinityMask` (the
//!   video library's, for its own threads: one console processor) is not
//!   passed on either ([`SetThreadAffinityMask`]): it would take the thread
//!   off those cores, or put it on one processor of them.
//!
//!   A thread the card driver starts from the host's own side under Proton
//!   is not a Windows thread: it takes its creator's mask (Linux), which is
//!   all of the process's processors unless a bound thread created it. A host
//!   whose cores are all alike to the process binds nothing.
//!
//!   Where the host has as many processors of that same class beside its
//!   better cores as among them (a processor of two dies of eight cores,
//!   one of them with the larger cache), the better cores are kept for the
//!   threads that record command lists, the title's and the layer's frame
//!   threads; the title's other threads (its job threads, which work
//!   through the first half of a frame while the recording threads record)
//!   are bound to those other processors ([`apart_of`]). A thread of the
//!   title's is one that records from the first list it resets
//!   (`caipi_gpu::on_recording_thread`).
//! - `together`: `fast` without that: all of the title's threads on the
//!   better cores, as `fast` was before.
//! - `title`: the process is not bound, and a mask of console processors is
//!   translated: each console processor is one host core, taken in the
//!   host's order, and the thread may run on every hardware thread of the
//!   cores its mask names. (The call as it was put the five recording
//!   threads on two cores and a half on Windows, which numbers a core's two
//!   hardware threads next to each other: the other hardware thread of a
//!   recording thread's core busy for 76 to 84% of its running time, kernel
//!   traces.) A host that cannot give each console processor
//!   a core of its own gets no placement.
//! - `free`: nothing is bound and no mask is passed on.
//!
//! `CAIPI_CPU_NODE=<n>` (off unless set): on a host of more than one NUMA
//! node (two sockets, or a processor set up as several), the whole process
//! runs on node `n` only (`SetProcessDefaultCpuSets`, before any title code
//! runs: every thread without CPU sets of its own, the host libraries'
//! among them), so that the title's threads, which hand each other a
//! frame's data all through it, and the memory they first touch stay on one
//! node. `CAIPI_CORES` then chooses only among that node's processors, and a
//! mask a title image gives a thread is kept to them. A host of one node
//! has nothing done. Unset on a host of several nodes, a line of the log
//! says so.
//!
//! `CAIPI_TITLE_PRIORITY_MAX=<-2..2>` or `auto` (off unless set): the
//! priorities the title gives its threads (`SetThreadPriority`; its job
//! threads ask for highest) are held to at most that one, except time
//! critical and idle, which are passed on as asked. `auto`: above normal
//! (1) on a host of 12 logical processors or fewer, nothing held above
//! that. On a small processor the title's 14 highest job threads otherwise
//! go before every thread of the layer's at normal (the translators, the
//! host driver's) whenever they are ready.
//!
//! `CAIPI_PRIORITY_BOOST=keep` or `log` (off unless set): the title's
//! `SetProcessPriorityBoost` / `SetThreadPriorityBoost` are noted once each
//! in the log; with `keep` a call that would turn off the host's boost of a
//! thread that wakes from a wait is not passed on (on a full processor
//! the boost is what runs a woken job thread at once).
#![allow(non_snake_case)]
// Title code calls this through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};

use crate::modules::files::host;
use crate::{HleModule, hle_export};

/// `GROUP_AFFINITY`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

/// Processors the console gives a title, numbered from 0.
const CONSOLE_PROCESSORS: usize = 14;

/// Why the host has no core for each console processor.
#[derive(Clone, Copy)]
enum NoCores {
    /// The host would not describe its cores.
    NotTold,
    /// Its processors are in more than one group: a thread's mask names
    /// processors of one group only.
    Groups,
    /// It has this many cores of its fastest kind, fewer than the console
    /// has processors.
    Few(usize),
}

/// The host's cores of its fastest kind in the host's order, as the mask of
/// each core's processors: the first [`CONSOLE_PROCESSORS`] of them, one
/// for each console processor.
fn cores() -> &'static Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    static CORES: OnceLock<Result<[u64; CONSOLE_PROCESSORS], NoCores>> = OnceLock::new();
    CORES.get_or_init(|| {
        let cores = host_cores();
        match &cores {
            Ok(cores) => tracing::info!(
                "thread placement: a console processor is a host core; console processors 0 to {} are the host's \
                 processors {}",
                CONSOLE_PROCESSORS - 1,
                cores.iter().map(|&core| listed(core)).collect::<Vec<_>>().join(", ")
            ),
            Err(why) => tracing::info!(
                "thread placement: the host has no core for each of the console's {CONSOLE_PROCESSORS} processors \
                 ({}); the title's placement of its threads is not passed on",
                match why {
                    NoCores::NotTold => "it would not describe its cores".to_owned(),
                    NoCores::Groups => "its processors are in more than one group".to_owned(),
                    NoCores::Few(cores) => format!("it has {cores} cores of its fastest kind"),
                }
            ),
        }
        cores
    })
}

/// `RelationProcessorCore`.
const CORE: u32 = 0;
/// `RelationCache`.
const CACHE: u32 = 2;

/// The host's description of itself by `relation`
/// (`GetLogicalProcessorInformationEx`): of each entry, its bytes.
fn described(relation: u32) -> Option<Vec<Vec<u8>>> {
    let describe = host!("kernel32.dll", "GetLogicalProcessorInformationEx": extern "system" fn(u32, *mut u8, *mut u32) -> i32);
    let mut len = 0u32;
    describe(relation, std::ptr::null_mut(), &mut len);
    // (In 8-byte words: the entries hold 8-byte masks.)
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    if len == 0 || describe(relation, words.as_mut_ptr().cast(), &mut len) == 0 {
        return None;
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let size = word(&bytes, at + 4, 4) as usize;
        if size < 8 || at + size > bytes.len() {
            return None;
        }
        if word(&bytes, at, 4) as u32 == relation {
            entries.push(bytes[at..at + size].to_vec());
        }
        at += size;
    }
    Some(entries)
}

/// The `n` bytes of `bytes` at `at` as a number.
fn word(bytes: &[u8], at: usize, n: usize) -> u64 {
    bytes[at..at + n].iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b))
}

/// The host's cores: of each, its efficiency class and its processors.
fn classed_cores() -> Result<Vec<(u8, u64)>, NoCores> {
    /// A `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` of a core with one group:
    /// relationship and size, flags, efficiency class, 20 reserved bytes,
    /// the group count at 30, the group's mask at 32 and its number at 40.
    const ENTRY: usize = 48;
    let mut found = Vec::new();
    for entry in described(CORE).ok_or(NoCores::NotTold)? {
        if entry.len() < ENTRY {
            return Err(NoCores::NotTold);
        }
        if word(&entry, 30, 2) != 1 || word(&entry, 40, 2) != 0 {
            return Err(NoCores::Groups);
        }
        found.push((entry[9], word(&entry, 32, 8)));
    }
    Ok(found)
}

/// The processors under the largest L3 cache(s), restricted to the fastest core class.
///
/// On symmetric multi-CCD CPUs, equally sized L3 domains would otherwise be
/// unioned and disable `fast` placement. Pick the lowest-numbered domain only
/// when it can provide all console processors; otherwise preserve the union.
fn largest_cache_mask(caches: &[(u64, u64)], fast: u64) -> u64 {
    let largest = caches
        .iter()
        .filter(|(_, mask)| *mask & fast != 0)
        .map(|(size, _)| *size)
        .max();
    let Some(largest) = largest else {
        return 0;
    };
    let mut masks: Vec<u64> = caches
        .iter()
        .filter(|(size, mask)| *size == largest && *mask & fast != 0)
        .map(|(_, mask)| *mask & fast)
        .collect();
    masks.sort_unstable();
    masks.dedup();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() > 1
        && let Some(mask) = masks
            .iter()
            .copied()
            .find(|mask| mask.count_ones() >= CONSOLE_PROCESSORS as u32)
    {
        return mask;
    }
    masks.into_iter().fold(0, |all, mask| all | mask)
}

/// The host's better cores, as a mask of their processors: of its cores of
/// the fastest class, those under the largest third-level cache where cache
/// sizes differ, or one sufficiently large domain when equal-sized L3 caches
/// span multiple CCDs; otherwise all of that class. `None` where the host
/// does not describe its cores or has several processor groups. With them,
/// all the processors of that fastest class.
fn better() -> Option<(u64, u64)> {
    /// A cache's entry: its level at 8, its size at 12, its processors'
    /// mask at 40 and their group at 48.
    const ENTRY: usize = 56;
    let cores = classed_cores().ok()?;
    let fastest = cores.iter().map(|core| core.0).max()?;
    let fast = cores.iter().filter(|core| core.0 == fastest).fold(0, |all, core| all | core.1);
    // (size, the processors under it) of each third-level cache over them.
    let caches: Vec<(u64, u64)> = described(CACHE)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.len() >= ENTRY && entry[8] == 3 && word(entry, 48, 2) == 0)
        .map(|entry| (word(entry, 12, 4), word(entry, 40, 8)))
        .filter(|cache| cache.1 & fast != 0)
        .collect();
    let under = largest_cache_mask(&caches, fast);
    Some((if under & fast != 0 { under & fast } else { fast }, fast))
}

/// What `CAIPI_CORES` asks for (the module's text).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Fast,
    Together,
    Title,
    Free,
}

/// The mode, read when first asked ([`start`]).
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("CAIPI_CORES").as_deref().map(str::trim) {
            Ok("together") => Mode::Together,
            Ok("title") => Mode::Title,
            Ok("free") => Mode::Free,
            Ok("fast") | Err(_) => Mode::Fast,
            Ok(other) => {
                tracing::warn!("thread placement: CAIPI_CORES={other} is none of fast, together, title and free; fast is used");
                Mode::Fast
            }
        };
        if mode == Mode::Free {
            tracing::info!("thread placement: CAIPI_CORES=free; nothing is bound");
        }
        mode
    })
}

/// Reads the mode and, in [`Mode::Fast`] and [`Mode::Together`], which
/// processors threads are bound to, and has the layer's frame threads bound
/// as they start (and the title's recording threads as each resets its first
/// list, where its other threads are kept apart). Called once, before
/// any title code runs.
pub fn start() {
    node_confined();
    if bound_to().is_some() {
        caipi_gpu::on_frame_thread(frame_thread);
        if apart().is_some() {
            caipi_gpu::on_recording_thread(recording_thread);
        }
        #[cfg(feature = "diagnostics")]
        caipi_gpu::on_report(report);
    }
}

/// The processors the title's threads and the layer's frame threads are
/// bound to (the module's text): in [`Mode::Fast`] the host's better cores
/// within the process's processors, where they are fewer than those;
/// otherwise none, and nothing is bound.
fn bound_to() -> Option<usize> {
    places().map(|places| places.0)
}

/// The processors the title's threads that record no lists are bound to,
/// where they are kept apart from the better cores ([`apart_of`]; in
/// [`Mode::Fast`] only).
fn apart() -> Option<usize> {
    places()?.1
}

/// [`bound_to`]'s and [`apart`]'s masks, worked out when first asked.
fn places() -> Option<(usize, Option<usize>)> {
    static PLACES: OnceLock<Option<(usize, Option<usize>)>> = OnceLock::new();
    *PLACES.get_or_init(|| match mode() {
        Mode::Fast => chosen(true),
        Mode::Together => chosen(false),
        Mode::Title | Mode::Free => None,
    })
}

fn chosen(split: bool) -> Option<(usize, Option<usize>)> {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process, &mut allowed, &mut system) == 0 {
        tracing::warn!("thread placement: the host would not say the process's processors; nothing is bound");
        return None;
    }
    // (Within the NUMA node the process is kept to, `CAIPI_CPU_NODE`.)
    if let Some(node) = node_confined() {
        allowed &= node as usize;
        if allowed == 0 {
            tracing::info!("thread placement: the node the process is kept to has none of its processors in group 0; nothing is bound");
            return None;
        }
    }
    let Some((better, fast)) = better() else {
        tracing::info!("thread placement: the host does not describe its cores in one group; nothing is bound");
        return None;
    };
    // (Inside what the process was started with.)
    let wanted = better & allowed as u64;
    if wanted == 0 || wanted == allowed as u64 {
        tracing::info!(
            processors = listed(allowed as u64),
            "thread placement: the host's cores are all alike to the process; nothing is bound"
        );
        return None;
    }
    let apart = if split { apart_of(wanted, fast & allowed as u64) } else { None };
    match apart {
        None => tracing::info!(
            bound = listed(wanted),
            free = listed(allowed as u64),
            "thread placement: the title's threads and the layer's frame threads are bound to the host's better cores \
             as each starts; every other thread (pipeline compiles, the layer's writers, storage and XMA, the host \
             libraries' threads) runs on all of the process's processors"
        ),
        Some(others) => tracing::info!(
            recording = listed(wanted),
            others = listed(others),
            free = listed(allowed as u64),
            "thread placement: the title's threads that record lists and the layer's frame threads are bound to the \
             host's better cores, the title's other threads to its other cores of the same class \
             (CAIPI_CORES=together: all on the better cores); every other thread runs on all of the process's processors"
        ),
    }
    Some((wanted as usize, apart.map(|others| others as usize)))
}

/// Where the title's threads that record no lists are bound, with `better`
/// the better cores' processors and `fast` all the processors of their class
/// (both within the process's): the class's other processors, where they
/// are as many as the better ones or more (two dies of one core count, one
/// with the larger cache), so that the threads that record lists have the
/// better cores to themselves. `None`: those threads stay on the better
/// cores (no other cores of the class, as on a processor whose other cores
/// are of a slower class, or too few of them to take the title's threads).
///
/// The title's job threads work through the first half of a frame while
/// its recording threads record; all on the better cores they shared them,
/// two hardware threads to a core.
fn apart_of(better: u64, fast: u64) -> Option<u64> {
    let others = fast & !better;
    (better != 0 && others.count_ones() >= better.count_ones()).then_some(others)
}

/// Whose a bound thread is.
#[derive(Clone, Copy)]
enum Side {
    Title,
    Layer,
}

/// Threads bound so far: the title's, the layer's frame threads; and binds
/// the host refused.
static BOUND_THREADS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Binds `thread` where its side's threads run, if threads are bound: the
/// layer's to [`bound_to`]'s processors; the title's to [`apart`]'s where
/// there are such (one that records lists comes back, [`recording_thread`]).
fn bind(thread: *mut c_void, side: Side) {
    let Some(mask) = bound_to() else { return };
    let mask = match side {
        Side::Title => apart().unwrap_or(mask),
        Side::Layer => mask,
    };
    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    if set(thread, mask) == 0 {
        if BOUND_THREADS[2].fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "thread placement: the host refused to bind a thread; it runs on all of the process's processors"
            );
        }
        return;
    }
    BOUND_THREADS[side as usize].fetch_add(1, Relaxed);
}

fn current_thread() -> *mut c_void {
    host!("kernel32.dll", "GetCurrentThread": extern "system" fn() -> *mut c_void)()
}

/// Binds the calling thread, one that runs title code, where the title's
/// threads run (the module's text). Called first by such a thread.
pub fn title_thread() {
    bind(current_thread(), Side::Title);
}

/// [`title_thread`] for a thread of the layer's that does a frame's work
/// (`caipi_gpu::on_frame_thread`).
fn frame_thread() {
    bind(current_thread(), Side::Layer);
}

/// A thread of the title's records its first list
/// (`caipi_gpu::on_recording_thread`): it runs on the better cores from here
/// ([`apart`]).
fn recording_thread() {
    bind(current_thread(), Side::Layer);
}

/// The report's line, when threads were bound since the last one.
#[cfg(feature = "diagnostics")]
fn report() {
    static SAID: Mutex<[u64; 3]> = Mutex::new([0; 3]);
    let now: [u64; 3] = std::array::from_fn(|i| BOUND_THREADS[i].load(Relaxed));
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if *said == now {
        return;
    }
    *said = now;
    tracing::debug!(
        "thread placement: bound to the better cores so far: {} title threads, {} of the layer's frame threads; \
         {} binds refused",
        now[0],
        now[1],
        now[2]
    );
}

/// `CREATE_SUSPENDED`.
const CREATE_SUSPENDED: u32 = 4;

/// A title image's new thread, bound where the title's threads run (the
/// module's text) before it runs: created suspended, bound, then let go
/// unless the title asked for it suspended.
pub extern "system" fn CreateThread(
    attributes: *const c_void,
    stack: usize,
    start: *const c_void,
    parameter: *mut c_void,
    flags: u32,
    id: *mut u32,
) -> *mut c_void {
    let create = host!("kernel32.dll", "CreateThread": extern "system" fn(*const c_void, usize, *const c_void, *mut c_void, u32, *mut u32) -> *mut c_void);
    if bound_to().is_none() {
        return create(attributes, stack, start, parameter, flags, id);
    }
    let thread = create(attributes, stack, start, parameter, flags | CREATE_SUSPENDED, id);
    if thread.is_null() {
        return thread;
    }
    bind(thread, Side::Title);
    if flags & CREATE_SUSPENDED == 0 {
        host!("kernel32.dll", "ResumeThread": extern "system" fn(*mut c_void) -> u32)(thread);
    }
    thread
}

/// A title image's mask for a thread: in [`Mode::Fast`] not passed on (the
/// module's text; the answer is the mask the thread is taken to have, the
/// better cores); in the other modes the host's call as it is.
pub extern "system" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    static SAID: std::sync::Once = std::sync::Once::new();
    match bound_to() {
        Some(bound) => {
            SAID.call_once(|| {
                tracing::debug!(
                    asked = listed(mask as u64),
                    "thread placement: a title image places a thread with SetThreadAffinityMask; not passed on"
                )
            });
            bound
        }
        None => {
            // (Kept to the node the process runs on, `CAIPI_CPU_NODE`: a mask
            // of none of its processors is not passed on.)
            let mask = match node_confined() {
                Some(node) if mask & node as usize == 0 => return node as usize,
                Some(node) => mask & node as usize,
                None => mask,
            };
            host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize)(thread, mask)
        }
    }
}

// ---------------------------------------------------------------------------
// One NUMA node (`CAIPI_CPU_NODE`, the module's text).
// ---------------------------------------------------------------------------

/// A CPU set of the host (a hardware thread): its id, group, number in the
/// group and NUMA node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CpuSet {
    id: u32,
    group: u16,
    logical: u8,
    node: u8,
}

/// `SYSTEM_CPU_SET_INFORMATION` records: size and type, then (type 0) the
/// id at 8, the group at 12, the logical processor at 14 and the NUMA node
/// at 17.
fn parse_cpu_sets(bytes: &[u8]) -> Vec<CpuSet> {
    let u32_at = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let mut sets = Vec::new();
    let mut at = 0usize;
    while at + 8 <= bytes.len() {
        let size = u32_at(at) as usize;
        if size < 8 || at + size > bytes.len() {
            break;
        }
        if u32_at(at + 4) == 0 && size >= 20 {
            sets.push(CpuSet {
                id: u32_at(at + 8),
                group: u16::from_le_bytes([bytes[at + 12], bytes[at + 13]]),
                logical: bytes[at + 14],
                node: bytes[at + 17],
            });
        }
        at += size;
    }
    sets
}

/// The host's CPU sets (`GetSystemCpuSetInformation`); none where the host
/// lacks the call or will not answer.
fn cpu_sets() -> Vec<CpuSet> {
    type Info = extern "system" fn(*mut u8, u32, *mut u32, *mut c_void, u32) -> i32;
    let Some(address) = crate::host::function("kernel32.dll", "GetSystemCpuSetInformation") else {
        return Vec::new();
    };
    // SAFETY: the host exports this function with this signature.
    let info = unsafe { std::mem::transmute::<usize, Info>(address) };
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let mut length = 0u32;
    info(std::ptr::null_mut(), 0, &mut length, process, 0);
    if length == 0 {
        return Vec::new();
    }
    // (In 8-byte words: the records hold an 8-byte tag.)
    let mut words = vec![0u64; (length as usize).div_ceil(8)];
    if info(words.as_mut_ptr().cast(), length, &mut length, process, 0) == 0 {
        return Vec::new();
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(length as usize).collect();
    parse_cpu_sets(&bytes)
}

/// The NUMA nodes of `sets`, in order.
fn nodes_of(sets: &[CpuSet]) -> Vec<u8> {
    let mut nodes: Vec<u8> = sets.iter().map(|set| set.node).collect();
    nodes.sort_unstable();
    nodes.dedup();
    nodes
}

/// Node `node`'s CPU set ids, and its processors in group 0 as a mask.
fn node_sets(sets: &[CpuSet], node: u8) -> (Vec<u32>, u64) {
    let ids = sets.iter().filter(|set| set.node == node).map(|set| set.id).collect();
    let mask = sets
        .iter()
        .filter(|set| set.node == node && set.group == 0 && set.logical < 64)
        .fold(0u64, |mask, set| mask | 1 << set.logical);
    (ids, mask)
}

/// `CAIPI_CPU_NODE`'s `value`: the node asked for; `Err` for a value that is
/// no node number.
fn node_asked(value: Option<&str>) -> Result<Option<u8>, String> {
    match value.map(str::trim) {
        None | Some("") => Ok(None),
        Some(v) if v.eq_ignore_ascii_case("off") => Ok(None),
        Some(v) => v.parse::<u8>().map(Some).map_err(|_| v.to_owned()),
    }
}

/// The processors of group 0 of the node the process is kept to
/// (`CAIPI_CPU_NODE`), as a mask; `None` where it is not kept to one.
/// Worked out, and the process's default CPU sets set, when first asked
/// ([`start`]).
fn node_confined() -> Option<u64> {
    static NODE: OnceLock<Option<u64>> = OnceLock::new();
    *NODE.get_or_init(|| {
        let asked = match node_asked(std::env::var("CAIPI_CPU_NODE").ok().as_deref()) {
            Ok(asked) => asked,
            Err(v) => {
                tracing::warn!("thread placement: CAIPI_CPU_NODE={v} is no node number; the process runs on all nodes");
                None
            }
        };
        let sets = cpu_sets();
        let nodes = nodes_of(&sets);
        let Some(node) = asked else {
            if nodes.len() > 1 {
                tracing::info!(
                    nodes = nodes.len(),
                    processors = sets.len(),
                    "thread placement: the host has more than one NUMA node and the process runs on all of them \
                     (CAIPI_CPU_NODE=<n> keeps it on one; CAIPI_CORES=together keeps the title's threads off the other \
                     die's cores)"
                );
            }
            return None;
        };
        if nodes.len() < 2 {
            tracing::info!(node, "thread placement: CAIPI_CPU_NODE is set, but the host has one NUMA node; nothing is done");
            return None;
        }
        let (ids, mask) = node_sets(&sets, node);
        if ids.is_empty() {
            tracing::warn!(node, nodes = ?nodes, "thread placement: CAIPI_CPU_NODE names no node of the host's; the process runs on all nodes");
            return None;
        }
        let set = host!("kernel32.dll", "SetProcessDefaultCpuSets": extern "system" fn(*mut c_void, *const u32, u32) -> i32);
        let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
        if set(process, ids.as_ptr(), ids.len() as u32) == 0 {
            tracing::warn!(
                node,
                error = %std::io::Error::last_os_error(),
                "thread placement: the host would not keep the process to one NUMA node (CAIPI_CPU_NODE); it runs on all"
            );
            return None;
        }
        tracing::info!(
            node,
            processors = ids.len(),
            of = sets.len(),
            group0 = listed(mask),
            "thread placement: the process runs on one NUMA node only (CAIPI_CPU_NODE)"
        );
        Some(mask)
    })
}

// ---------------------------------------------------------------------------
// The title's thread priorities (`CAIPI_TITLE_PRIORITY_MAX`) and priority
// boosts (`CAIPI_PRIORITY_BOOST`): the module's text.
// ---------------------------------------------------------------------------

/// `THREAD_PRIORITY_TIME_CRITICAL`; at and above it (the background modes'
/// values among them) a priority is passed on as asked.
const TIME_CRITICAL: i32 = 15;
/// `THREAD_PRIORITY_IDLE`, passed on as asked.
const IDLE: i32 = -15;

/// The highest priority the title's threads are given, for
/// `CAIPI_TITLE_PRIORITY_MAX`'s `value` on `logical` processors; `None`:
/// none held. `Err` for a value that is none of the module's text's.
fn priority_cap_for(value: Option<&str>, logical: usize) -> Result<Option<i32>, String> {
    match value.map(str::trim) {
        None | Some("") => Ok(None),
        Some(v) if v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("none") => Ok(None),
        Some(v) if v.eq_ignore_ascii_case("auto") => Ok((logical <= 12).then_some(1)),
        Some(v) => v.parse::<i32>().map(|n| Some(n.clamp(-2, 2))).map_err(|_| v.to_owned()),
    }
}

/// [`priority_cap_for`] for this run, read once.
fn priority_cap() -> Option<i32> {
    static CAP: OnceLock<Option<i32>> = OnceLock::new();
    *CAP.get_or_init(|| {
        let logical = std::thread::available_parallelism().map_or(16, |n| n.get());
        let cap = priority_cap_for(std::env::var("CAIPI_TITLE_PRIORITY_MAX").ok().as_deref(), logical).unwrap_or_else(|v| {
            tracing::warn!("thread placement: CAIPI_TITLE_PRIORITY_MAX={v} is none of -2 to 2, auto and off; nothing is held");
            None
        });
        match cap {
            Some(cap) => tracing::info!(cap, logical, "thread placement: the title's thread priorities are held to at most this (CAIPI_TITLE_PRIORITY_MAX)"),
            None if std::env::var_os("CAIPI_TITLE_PRIORITY_MAX").is_some() => {
                tracing::info!(logical, "thread placement: CAIPI_TITLE_PRIORITY_MAX holds nothing on this host")
            }
            None => {}
        }
        cap
    })
}

/// `priority` as the title's thread is given it under `cap`.
fn held_priority(priority: i32, cap: Option<i32>) -> i32 {
    match cap {
        Some(cap) if priority > cap && priority < TIME_CRITICAL && priority > IDLE => cap,
        _ => priority,
    }
}

/// Title priorities held lower so far ([`SetThreadPriority`]).
static PRIORITIES_HELD: AtomicU64 = AtomicU64::new(0);

/// The title's `SetThreadPriority`, held to [`priority_cap`]. Exported only
/// with `CAIPI_TITLE_PRIORITY_MAX` set ([`module`]).
pub extern "system" fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32 {
    let given = held_priority(priority, priority_cap());
    if given != priority && PRIORITIES_HELD.fetch_add(1, Relaxed) == 0 {
        tracing::info!(asked = priority, given, "thread placement: a title thread's priority held lower (CAIPI_TITLE_PRIORITY_MAX); said once");
    }
    host!("kernel32.dll", "SetThreadPriority": extern "system" fn(*mut c_void, i32) -> i32)(thread, given)
}

/// `CAIPI_PRIORITY_BOOST`: 0 unset (nothing exported), 1 `log`, 2 `keep`.
fn boost_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("CAIPI_PRIORITY_BOOST").as_deref().map(str::trim) {
        Err(_) | Ok("" | "0" | "off") => 0,
        Ok("log") => 1,
        Ok("keep" | "1" | "on") => 2,
        Ok(other) => {
            tracing::warn!("thread placement: CAIPI_PRIORITY_BOOST={other} is neither keep nor log; read as log");
            1
        }
    })
}

/// The title's call to turn a boost off or on (`disable`), noted once a
/// kind; whether it is passed on.
fn boost_passed(what: &'static str, disable: i32, said: &std::sync::Once) -> bool {
    let pass = disable == 0 || boost_mode() != 2;
    said.call_once(|| {
        tracing::info!(
            disable,
            passed_on = pass,
            "thread placement: the title calls {what} (CAIPI_PRIORITY_BOOST; said once)"
        )
    });
    pass
}

/// The title's `SetProcessPriorityBoost` ([`boost_passed`]); exported only
/// with `CAIPI_PRIORITY_BOOST` set.
pub extern "system" fn SetProcessPriorityBoost(process: *mut c_void, disable: i32) -> i32 {
    static SAID: std::sync::Once = std::sync::Once::new();
    if !boost_passed("SetProcessPriorityBoost", disable, &SAID) {
        return 1;
    }
    host!("kernel32.dll", "SetProcessPriorityBoost": extern "system" fn(*mut c_void, i32) -> i32)(process, disable)
}

/// The title's `SetThreadPriorityBoost`, as [`SetProcessPriorityBoost`].
pub extern "system" fn SetThreadPriorityBoost(thread: *mut c_void, disable: i32) -> i32 {
    static SAID: std::sync::Once = std::sync::Once::new();
    if !boost_passed("SetThreadPriorityBoost", disable, &SAID) {
        return 1;
    }
    host!("kernel32.dll", "SetThreadPriorityBoost": extern "system" fn(*mut c_void, i32) -> i32)(thread, disable)
}

fn host_cores() -> Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    // (efficiency class, the core's processors)
    let found = classed_cores()?;
    // On a host with two kinds of core, the faster kind (the higher class).
    let fastest = found.iter().map(|core| core.0).max().ok_or(NoCores::NotTold)?;
    let mut masks: Vec<u64> = found.iter().filter(|core| core.0 == fastest && core.1 != 0).map(|core| core.1).collect();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() < CONSOLE_PROCESSORS {
        return Err(NoCores::Few(masks.len()));
    }
    Ok(std::array::from_fn(|k| masks[k]))
}

/// The processors of `mask` as text: "8-12", "0-7, 13".
fn listed(mask: u64) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut n = 0;
    while n < 64 {
        if mask >> n & 1 == 0 {
            n += 1;
            continue;
        }
        let first = n;
        while n < 64 && mask >> n & 1 == 1 {
            n += 1;
        }
        out.push(if n - 1 == first { format!("{first}") } else { format!("{first}-{}", n - 1) });
    }
    out.join(", ")
}

/// What the layer does with a mask the title places a thread with, in
/// [`Mode::Title`].
enum Placed {
    /// A mask of console processors: these host processors.
    Host(u64),
    /// A mask of console processors on a host with no core for each: the
    /// thread is not placed.
    Dropped,
    /// Not console processors (no processor, or one past the console's:
    /// the title's mask of "all", which it makes from the host's own
    /// count): to the host as it is.
    AsItIs,
}

fn placed(mask: u64) -> Placed {
    if mask == 0 || mask >> CONSOLE_PROCESSORS != 0 {
        return Placed::AsItIs;
    }
    match cores() {
        Ok(cores) => Placed::Host(
            (0..CONSOLE_PROCESSORS).filter(|k| mask >> k & 1 == 1).fold(0, |host, k| host | cores[k]),
        ),
        Err(_) => Placed::Dropped,
    }
}

/// Says each mask of console processors the title places threads with once,
/// with what became of it.
fn said(mask: u64, host: Option<u64>, done: bool) {
    static SAID: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.contains(&mask) {
        return;
    }
    said.push(mask);
    match host {
        Some(host) => tracing::debug!(
            console = listed(mask),
            host = listed(host),
            accepted = done,
            "thread placement: the title places a thread on console processors; it runs on the host's"
        ),
        None => tracing::debug!(console = listed(mask), "thread placement: the title places a thread on console processors; not passed on"),
    }
}

/// The title's placement of a thread: not passed on, or translated from the
/// console's processors to the host's, by the mode (the module's text).
pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    let set = host!("kernel32.dll", "SetThreadGroupAffinity": extern "system" fn(*mut c_void, *const GroupAffinity, *mut GroupAffinity) -> i32);
    if affinity.is_null() {
        return set(thread, affinity, previous);
    }
    // SAFETY: the title passes a `GROUP_AFFINITY`.
    let asked = unsafe { affinity.read_unaligned() };
    let placed = if mode() == Mode::Title { placed(asked.mask as u64) } else { Placed::Dropped };
    match placed {
        Placed::AsItIs => set(thread, affinity, previous),
        Placed::Host(mask) => {
            // (The group as the title has it: it reads the thread's own
            // first, and the cores are all of group 0.)
            let host = GroupAffinity { mask: mask as usize, ..asked };
            let done = set(thread, &host, previous);
            said(asked.mask as u64, Some(mask), done != 0);
            done
        }
        Placed::Dropped => {
            said(asked.mask as u64, None, true);
            if previous.is_null() {
                return 1;
            }
            // What the thread has, as the call would have told it.
            let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
            get(thread, previous)
        }
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "placement",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-processthreads-*",
        ],
        exports: {
            let mut exports = vec![hle_export!(SetThreadGroupAffinity), hle_export!(SetThreadAffinityMask), hle_export!(CreateThread)];
            // (Only when asked for: unset, the host's calls as they are.)
            if std::env::var_os("CAIPI_TITLE_PRIORITY_MAX").is_some() {
                exports.push(hle_export!(SetThreadPriority));
            }
            if boost_mode() != 0 {
                exports.push(hle_export!(SetProcessPriorityBoost));
                exports.push(hle_export!(SetThreadPriorityBoost));
            }
            exports
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{CONSOLE_PROCESSORS, apart_of, largest_cache_mask};
    use super::{CpuSet, IDLE, TIME_CRITICAL, held_priority, node_asked, node_sets, nodes_of, parse_cpu_sets, priority_cap_for};

    /// A `SYSTEM_CPU_SET_INFORMATION` record of 32 bytes.
    fn record(id: u32, group: u16, logical: u8, node: u8) -> Vec<u8> {
        let mut r = vec![0u8; 32];
        r[0..4].copy_from_slice(&32u32.to_le_bytes());
        r[8..12].copy_from_slice(&id.to_le_bytes());
        r[12..14].copy_from_slice(&group.to_le_bytes());
        r[14] = logical;
        r[15] = logical / 2;
        r[17] = node;
        r
    }

    #[test]
    fn a_node_s_cpu_sets_and_group_zero_mask() {
        // Two sockets of eight processors, one group; then a node in group 1.
        let mut bytes: Vec<u8> = (0..16u8).flat_map(|k| record(256 + u32::from(k), 0, k, k / 8)).collect();
        bytes.extend(record(300, 1, 0, 2));
        // A torn last record is left out.
        bytes.extend([32, 0, 0, 0, 0, 0]);
        let sets = parse_cpu_sets(&bytes);
        assert_eq!(sets.len(), 17);
        assert_eq!(sets[9], CpuSet { id: 265, group: 0, logical: 9, node: 1 });
        assert_eq!(nodes_of(&sets), [0, 1, 2]);
        let (ids, mask) = node_sets(&sets, 1);
        assert_eq!(ids, (264..272).collect::<Vec<u32>>());
        assert_eq!(mask, 0xff00);
        // A node of group 1 only: its ids, no group 0 processors.
        assert_eq!(node_sets(&sets, 2), (vec![300], 0));
        assert_eq!(node_sets(&sets, 5), (vec![], 0));
    }

    /// This host's own CPU sets (a query, nothing set): one a logical
    /// processor at least, ids apart, on some node.
    #[test]
    fn this_host_s_cpu_sets_are_read() {
        let sets = super::cpu_sets();
        let logical = std::thread::available_parallelism().map_or(1, |n| n.get());
        assert!(sets.len() >= logical, "{} CPU sets for {logical} logical processors", sets.len());
        let mut ids: Vec<u32> = sets.iter().map(|set| set.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), sets.len());
        let nodes = nodes_of(&sets);
        assert!(!nodes.is_empty());
        let all: usize = nodes.iter().map(|&node| node_sets(&sets, node).0.len()).sum();
        assert_eq!(all, sets.len());
    }

    #[test]
    fn the_node_asked_for() {
        assert_eq!(node_asked(None), Ok(None));
        assert_eq!(node_asked(Some(" ")), Ok(None));
        assert_eq!(node_asked(Some("off")), Ok(None));
        assert_eq!(node_asked(Some(" 1 ")), Ok(Some(1)));
        assert_eq!(node_asked(Some("gpu")), Err("gpu".to_owned()));
    }

    #[test]
    fn title_priorities_are_held_but_time_critical_and_idle_pass() {
        assert_eq!(priority_cap_for(None, 12), Ok(None));
        assert_eq!(priority_cap_for(Some("off"), 12), Ok(None));
        assert_eq!(priority_cap_for(Some("auto"), 12), Ok(Some(1)));
        assert_eq!(priority_cap_for(Some("auto"), 8), Ok(Some(1)));
        assert_eq!(priority_cap_for(Some("AUTO"), 16), Ok(None));
        assert_eq!(priority_cap_for(Some("0"), 16), Ok(Some(0)));
        assert_eq!(priority_cap_for(Some("9"), 16), Ok(Some(2)));
        assert_eq!(priority_cap_for(Some("high"), 16), Err("high".to_owned()));
        let cap = Some(1);
        // Highest (2) is held to above normal; normal and below pass.
        assert_eq!(held_priority(2, cap), 1);
        assert_eq!(held_priority(1, cap), 1);
        assert_eq!(held_priority(0, cap), 0);
        assert_eq!(held_priority(-2, cap), -2);
        // Time critical, the background modes and idle pass as asked.
        assert_eq!(held_priority(TIME_CRITICAL, cap), TIME_CRITICAL);
        assert_eq!(held_priority(0x10000, cap), 0x10000);
        assert_eq!(held_priority(0x20000, cap), 0x20000);
        assert_eq!(held_priority(IDLE, cap), IDLE);
        assert_eq!(held_priority(2, None), 2);
    }

    #[test]
    fn symmetric_l3_domains_choose_one_console_sized_domain() {
        let first = 0xffff;
        let second = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, second), (32, first)], first | second),
            first
        );
    }

    #[test]
    fn symmetric_l3_domains_smaller_than_console_keep_the_union() {
        let first = 0x0fff;
        let second = 0x0fff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, first), (32, second)], first | second),
            first | second
        );
    }

    #[test]
    fn two_dies_of_one_class_keep_the_better_one_for_recording() {
        // Sixteen cores of one class, two hardware threads each: the die
        // with the larger cache is the better one, the other takes the
        // title's other threads.
        let (better, other) = (0xffff, 0xffff_0000);
        assert_eq!(apart_of(better, better | other), Some(other));
        // Twelve cores, six a die.
        assert_eq!(apart_of(0xfff, 0xff_ffff), Some(0xff_f000));
    }

    #[test]
    fn cores_of_a_slower_class_take_none_of_the_titles_threads() {
        // Eight fast cores of two hardware threads and sixteen slower ones:
        // the fast class has no processors beside the better ones.
        let fast = 0xffff;
        assert_eq!(apart_of(fast, fast), None);
    }

    #[test]
    fn fewer_other_processors_than_better_ones_take_none() {
        // The process was started with half of the other die only.
        assert_eq!(apart_of(0xffff, 0xffff | 0x00ff_0000), None);
        // No better processors: nothing to keep apart from.
        assert_eq!(apart_of(0, 0xffff), None);
    }

    #[test]
    fn symmetric_l3_tie_uses_the_exact_console_processor_threshold() {
        let fourteen = (1u64 << CONSOLE_PROCESSORS) - 1;
        let second_fourteen = fourteen << 16;
        assert_eq!(
            largest_cache_mask(
                &[(32, second_fourteen), (32, fourteen)],
                fourteen | second_fourteen
            ),
            fourteen
        );

        let thirteen = (1u64 << (CONSOLE_PROCESSORS - 1)) - 1;
        let second_thirteen = thirteen << 16;
        assert_eq!(
            largest_cache_mask(
                &[(32, second_thirteen), (32, thirteen)],
                thirteen | second_thirteen
            ),
            thirteen | second_thirteen
        );
    }

    #[test]
    fn unequal_l3_sizes_keep_the_largest_domain() {
        let first = 0xffff;
        let second = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, first), (96, second)], first | second),
            second
        );
    }

    #[test]
    fn a_single_largest_l3_domain_keeps_existing_selection() {
        let larger_cache = 0x0fff;
        let smaller_cache = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(
                &[(96, larger_cache), (32, smaller_cache)],
                larger_cache | smaller_cache
            ),
            larger_cache
        );
    }

    #[test]
    fn selected_l3_mask_is_limited_to_the_fastest_class() {
        let first = 0xffff;
        let fastest = 0x00ff;
        assert_eq!(largest_cache_mask(&[(96, first)], fastest), fastest);
    }

    #[test]
    fn no_l3_cache_data_returns_an_empty_mask() {
        assert_eq!(largest_cache_mask(&[], u64::MAX), 0);
    }
}
