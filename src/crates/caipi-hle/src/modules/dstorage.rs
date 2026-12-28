//! The console's DirectStorage (`XCRDAPI.dll`): a factory that opens files
//! and creates request queues and status arrays the title polls. Its
//! interfaces have grown since 2020 (new interface ids, new slots); the
//! slots here are the ones the title calls, read from its call
//! sites. Slots nobody has needed yet log their offset.
//!
//! Submitted requests of every queue run on one pool of workers, as the
//! console's hardware runs them: in parallel, started in queue order,
//! queues served by weighted round robin over their priorities (about 10x
//! per level, counted in bytes), with at most the staging buffer's worth of
//! compressed source in flight. Each request reads its source (a file or
//! memory), inflates zlib data and/or unpacks BCPack data, and writes the
//! destination, an address (a request whose destination is physical pages
//! fails, [`execute`]). Completion is what stays
//! in order: a status entry is written once every request enqueued before
//! it on its queue has finished, with the first failure (in queue order)
//! since the previous status entry, or success.
//!
//! A BCPack request from a file is served from the decoded-result store
//! when it holds the same request's bytes, and its decoded bytes are kept
//! there when not ([`store`]); every other request is decoded.
//! Diagnostics builds count the requests and their time ([`stats`]).
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

use caipi_formats::bcpack::{self, Tables};
use caipi_gpu::mips::Destination;

mod destinations;
mod stats;
mod store;
mod target;

pub use target::{Place, native};
use target::Target;

use stats::{Phase, Served, Stamp};

use super::xasync::{E_INVALIDARG, E_NOTIMPL, E_PENDING};
use super::xgameruntime::{Guid, HRESULT, Methods, Object, S_OK, add_ref, missing, put};
use crate::{HleModule, hle_export};

/// The factory interface the title asks for.
const FACTORY: Guid = Guid::new(
    0x6295_9d11,
    0xd45f,
    0x4884,
    [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae],
);
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_HANDLE_EOF)`: the source ends early.
const END_OF_FILE: HRESULT = 0x8007_0026_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_INVALID_DATA)`: a bad compressed stream.
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;

type Out = *mut *mut c_void;

static FACTORY_OBJECT: Object = Object::new("dstorage factory", &FACTORY_VTABLE);

pub extern "system" fn DStorageGetFactory(iid: *const Guid, out: Out) -> HRESULT {
    // SAFETY: the title passes a GUID (null tolerated).
    match unsafe { iid.as_ref() } {
        Some(&iid) if iid == FACTORY => {
            put(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast())
        }
        iid => {
            tracing::warn!(iid = ?iid.map(Guid::to_string), "DStorageGetFactory: unknown interface");
            E_NOINTERFACE
        }
    }
}

/// One of our objects with state: the runtime's object header (method
/// table first), a reference count, then `T`.
#[repr(C)]
struct Instance<T> {
    base: Object,
    refs: AtomicU32,
    state: T,
}

impl<T> Instance<T> {
    fn create(base: Object, state: T) -> *mut c_void {
        Box::into_raw(Box::new(Instance {
            base,
            refs: AtomicU32::new(1),
            state,
        }))
        .cast()
    }
}

extern "system" fn add_ref_instance<T>(this: *const Instance<T>) -> u32 {
    // SAFETY: an instance we created and the title still holds.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release<T>(this: *mut Instance<T>) -> u32 {
    // SAFETY: as above.
    let left = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference; created by `Instance::create`.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

fn iid_text(iid: *const Guid) -> String {
    // SAFETY: the title passes a GUID (null tolerated).
    unsafe { iid.as_ref() }.map_or_else(|| "null".into(), Guid::to_string)
}

/// `HRESULT_FROM_WIN32` of a host error.
fn from_win32(error: &std::io::Error) -> HRESULT {
    error
        .raw_os_error()
        .map_or(E_INVALIDARG, |e| (0x8007_0000 | (e as u32 & 0xffff)) as i32)
}

// The factory.

type Factory = *const Object;

/// Opens `path` for reading; the file object owns the handle.
extern "system" fn open_file(_: Factory, path: *const u16, iid: *const Guid, out: Out) -> HRESULT {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    if path.is_null() {
        return E_INVALIDARG;
    }
    // Goes through `files`, so paths on our virtual drives work too.
    let handle = super::files::CreateFileW(
        path,
        GENERIC_READ,
        FILE_SHARE_READ,
        std::ptr::null(),
        OPEN_EXISTING,
        0,
        std::ptr::null_mut(),
    );
    // SAFETY: the title passes a NUL-terminated path.
    let name = unsafe {
        let len = (0..).take_while(|&i| *path.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(path, len))
    };
    if handle as isize == -1 {
        let error = std::io::Error::last_os_error();
        tracing::warn!(path = name, %error, "dstorage: opening a file failed");
        return from_win32(&error);
    }
    // SAFETY: a handle we just opened and nobody else owns.
    let file = unsafe { std::fs::File::from_raw_handle(handle) };
    let seeks = seek_penalty(&file);
    tracing::debug!(path = name, iid = iid_text(iid), seek_penalty = ?seeks, "dstorage: file opened");
    let id = store::FileId::of(&name, &file);
    let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), File::new(file, seeks, id));
    put(out, file)
}

/// `(capacity, name, iid, out)`.
extern "system" fn create_status_array(
    _: Factory,
    capacity: u32,
    name: *const c_char,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    tracing::debug!(
        capacity,
        name = text(name),
        iid = iid_text(iid),
        "dstorage: status array"
    );
    let array = Instance::create(
        Object::new("dstorage status array", &STATUS_VTABLE),
        StatusArray::new(capacity as usize, barrier_prio()),
    );
    put(out, array)
}

/// The queue's description: as in 2020 (source type, capacity, priority,
/// name), plus a field the title sets to 1.
#[repr(C)]
struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    unknown: u64,
}

extern "system" fn create_queue(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    // SAFETY: the title passes its description (null tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let name = text(desc.name);
    tracing::debug!(
        source = desc.source_type,
        capacity = desc.capacity,
        priority = desc.priority,
        name,
        unknown = desc.unknown,
        iid = iid_text(iid),
        "dstorage: queue"
    );
    let Some(scheduler) = scheduler() else {
        return E_OUTOFMEMORY;
    };
    let mut lanes = scheduler.lock();
    let id = lanes.next_id;
    lanes.next_id += 1;
    let lane = Lane::new(lanes.priority(desc.priority), desc.capacity);
    let realtime = lane.class == REALTIME;
    lanes.lanes.insert(id, lane);
    drop(lanes);
    if realtime {
        // Without one, CAIPI_DSTORAGE_BARRIER_PRIO changes nothing.
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!(queue = name, "dstorage: the title's first real-time queue"));
    }
    put(
        out,
        Instance::create(Object::new("dstorage queue", &QUEUE_VTABLE), Queue { id }),
    )
}

fn staging_override() -> Option<u64> {
    static BYTES: OnceLock<Option<u64>> = OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("CAIPI_DSTORAGE_STAGING_MB")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|mb| mb.clamp(16, 512) << 20)
    })
}

/// The title asks for 32 MiB and stops if this fails.
extern "system" fn set_staging_buffer_size(_: Factory, size: u32) -> HRESULT {
    let effective = staging_override().unwrap_or_else(|| u64::from(size));
    tracing::debug!(requested = size, effective, "dstorage: staging buffer size");
    if let Some(scheduler) = scheduler() {
        scheduler.lock().staging = effective;
    }
    S_OK
}

fn text(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated name from the title.
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

static FACTORY_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),            // 0x18 (2020: queue creation)
    open_file as *const (),               // 0x20
    create_status_array as *const (),     // 0x28
    missing::<6> as *const (),            // 0x30 (2020: CPU affinity)
    missing::<7> as *const (),            // 0x38 (2020: debug flags)
    set_staging_buffer_size as *const (), // 0x40
    missing::<9> as *const (),
    create_queue as *const (), // 0x50
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

// Files.

struct File {
    file: std::fs::File,
    /// Handles the workers read through, reopened from `file` and given
    /// back after each read. A synchronous handle runs one read at a time,
    /// so workers sharing `file` would wait for each other's reads.
    readers: Mutex<Vec<std::fs::File>>,
    /// No more handles are opened: `file` is on a drive that seeks (or one
    /// the host can't tell), or the host refused to reopen it. Reads that
    /// find `readers` empty go through `file`, one at a time as before.
    no_readers: AtomicBool,
    /// What the decoded-result store knows it by (`None`: its size and
    /// time could not be read; nothing of it is stored).
    id: Option<store::FileId>,
}

impl File {
    /// `seeks`: whether the drive under `file` pays for seeks (`None`: the
    /// host can't tell). Reads go side by side only where it's known not to.
    fn new(file: std::fs::File, seeks: Option<bool>, id: Option<store::FileId>) -> Self {
        File { file, readers: Mutex::new(Vec::new()), no_readers: AtomicBool::new(seeks != Some(false)), id }
    }

    /// A handle of its own for one read: a returned one, else `file`
    /// reopened (`None` if the host refuses; read through `file` then).
    fn reader(&self) -> Option<std::fs::File> {
        if let Some(reader) = self.readers.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            return Some(reader);
        }
        if self.no_readers.load(Ordering::Relaxed) {
            return None;
        }
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, ReOpenFile};
        const GENERIC_READ: u32 = 0x8000_0000;
        // SAFETY: `file` is an open handle; the new one is ours alone.
        let handle = unsafe { ReOpenFile(self.file.as_raw_handle(), GENERIC_READ, FILE_SHARE_READ, 0) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            if !self.no_readers.swap(true, Ordering::Relaxed) {
                tracing::debug!(error = %std::io::Error::last_os_error(), "dstorage: reopening a file failed");
            }
            return None;
        }
        // SAFETY: a handle we just opened and nobody else owns.
        Some(unsafe { std::fs::File::from_raw_handle(handle) })
    }
}

/// Whether the drive under `file` pays for seeks (a spinning disk), where
/// reads side by side could cost more seeks than they save. `None` if the
/// host can't tell.
fn seek_penalty(file: &std::fs::File) -> Option<bool> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFinalPathNameByHandleW, OPEN_EXISTING, VOLUME_NAME_GUID,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY,
        StorageDeviceSeekPenaltyProperty,
    };
    // `\\?\Volume{...}\the\path`: the volume is the part before the 4th `\`.
    let mut path = vec![0u16; 512];
    loop {
        // SAFETY: `path` holds `path.len()` characters.
        let n = unsafe {
            GetFinalPathNameByHandleW(file.as_raw_handle(), path.as_mut_ptr(), path.len() as u32, VOLUME_NAME_GUID)
        } as usize;
        match n {
            0 => return None,
            n if n >= path.len() => path.resize(n + 1, 0),
            n => break path.truncate(n),
        }
    }
    let end = path.iter().enumerate().filter(|&(_, &c)| c == u16::from(b'\\')).nth(3)?.0;
    path.truncate(end);
    path.push(0);
    // SAFETY: a NUL-terminated path; no access is asked, only queries.
    let handle = unsafe {
        CreateFileW(path.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut())
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: a handle we just opened and nobody else owns; closed on drop.
    let volume = unsafe { std::fs::File::from_raw_handle(handle) };
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut size = 0u32;
    // SAFETY: both buffers are the sizes passed; the call is synchronous.
    let ok = unsafe {
        DeviceIoControl(
            volume.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const query).cast(),
            size_of_val(&query) as u32,
            (&raw mut answer).cast(),
            size_of_val(&answer) as u32,
            &mut size,
            std::ptr::null_mut(),
        )
    };
    (ok != 0 && size as usize >= size_of_val(&answer)).then_some(answer.IncursSeekPenalty)
}

static FILE_VTABLE: Methods<8> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<File> as *const (),
    release::<File> as *const (),
    missing::<3> as *const (),
    missing::<4> as *const (),
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
]);

// Status arrays.

struct StatusArray {
    entries: Box<[AtomicI32]>,
    /// When the title first found each entry pending, in microseconds
    /// doubled; odd while it has not asked. A hint for [`Lanes::start`],
    /// empty (no clock is read) without `CAIPI_DSTORAGE_BARRIER_PRIO`.
    first_poll: Box<[AtomicU64]>,
}

impl StatusArray {
    fn new(capacity: usize, track_polls: bool) -> Self {
        let polls = if track_polls { capacity } else { 0 };
        Self {
            entries: (0..capacity).map(|_| AtomicI32::new(S_OK)).collect(),
            first_poll: (0..polls).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    /// Makes an entry pending, not asked for yet; `false` if there is none
    /// at `index`.
    fn begin(&self, index: usize) -> bool {
        let Some(entry) = self.entries.get(index) else {
            return false;
        };
        if let Some(first) = self.first_poll.get(index) {
            // An odd number of its own for each use of the entry: a poll
            // delayed until the entry is used again must not stamp it.
            static NEXT: AtomicU64 = AtomicU64::new(1);
            first.store(NEXT.fetch_add(2, Ordering::Relaxed), Ordering::Release);
        }
        entry.store(E_PENDING, Ordering::Release);
        true
    }

    fn result(&self, index: usize, now: impl FnOnce() -> u64) -> HRESULT {
        let Some(entry) = self.entries.get(index) else {
            return E_INVALIDARG;
        };
        let first = self.first_poll.get(index);
        let token = first.map_or(0, |first| first.load(Ordering::Acquire));
        let result = entry.load(Ordering::Acquire);
        if result == E_PENDING
            && token & 1 != 0
            && let Some(first) = first
        {
            let _ = first.compare_exchange(token, now() << 1, Ordering::Relaxed, Ordering::Relaxed);
        }
        result
    }
}

/// Microseconds since the first poll, from 1: zero is an entry never used.
fn poll_clock_us() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    1 + START.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

type Array = *mut Instance<StatusArray>;

/// The result of the requests before entry `index`: pending, the first
/// failure, or success.
extern "system" fn status_result(this: Array, index: u32) -> HRESULT {
    // SAFETY: an array we created and the title still holds.
    unsafe { &*this }.state.result(index as usize, poll_clock_us)
}

/// The title polls this (entry 0, a `Sleep(1)` loop) and never
/// reads the result itself.
extern "system" fn is_complete(this: Array, index: u32) -> bool {
    status_result(this, index) != E_PENDING
}

static STATUS_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<StatusArray> as *const (),
    release::<StatusArray> as *const (),
    is_complete as *const (),   // 0x18
    status_result as *const (), // 0x20
]);

// Queues.

/// A queue object: its lane in the scheduler.
struct Queue {
    id: u64,
}

impl Drop for Queue {
    fn drop(&mut self) {
        close_lane(self.id);
    }
}

type QueueRef = *const Instance<Queue>;

/// Every queue's requests, run by a pool of workers.
struct Scheduler {
    lanes: Mutex<Lanes>,
    /// Requests to start, or staging space freed.
    work: Condvar,
    /// A request finished (for full queues and `close`).
    finished: Condvar,
}

/// Priority weights per class (low, normal, high, real-time), as the
/// console's: about 10x per level, counted against request sizes. Without
/// `CAIPI_DSTORAGE_BARRIER_PRIO` no queue is in the last class
/// ([`Lanes::priority`]), and only the ratios of the others count.
const COST: [u64; 4] = [1000, 100, 10, 1];
/// The class of real-time queues.
const REALTIME: usize = 3;
/// The console's default staging buffer.
const STAGING: u64 = 32 << 20;
/// Maximum smaller requests that may bypass a blocked minimum-virtual-time
/// winner before `Lanes::start` pauses bypasses so in-flight staging drains.
const MAX_HOL_BYPASS: usize = 4;
/// Most real-time reads in a row that may start ahead of the oldest one
/// because the title waits on them ([`Lanes::polled_realtime`]).
const MAX_BARRIER_OVERRIDES: u8 = 3;

/// `CAIPI_DSTORAGE_BARRIER_PRIO=1` (off by default): real-time queues are a
/// class of their own above high, and their reads start in the order they
/// were submitted, whatever their queues have read. The title streams
/// through a ring of 16 real-time queues and retires them in order, so the
/// queue that has read the fewest bytes, the newest, is the one it needs
/// last. Another real-time queue whose status the title polls (a file read
/// it waits for) goes first, up to [`MAX_BARRIER_OVERRIDES`] times in a
/// row. Off, high and real-time are one class, as before. Read once, said
/// once.
fn barrier_prio() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_DSTORAGE_BARRIER_PRIO");
        tracing::info!(
            on,
            "dstorage: real-time reads in submission order, those the title polls first (CAIPI_DSTORAGE_BARRIER_PRIO)"
        );
        on
    })
}

#[derive(Clone, Copy)]
struct BlockedWinner {
    lane: u64,
    seq: u64,
    bypasses: usize,
}

struct Lanes {
    /// [`barrier_prio`], and the starts it has put ahead of the oldest
    /// real-time read since that one last had its turn.
    barrier_prio: bool,
    barrier_overrides: u8,
    lanes: HashMap<u64, Lane>,
    destinations: destinations::Destinations,
    next_id: u64,
    /// Submission order over all queues.
    next_seq: u64,
    /// Bytes of staging held by running requests, and the limit.
    staged: u64,
    staging: u64,
    /// A start waited for staging space since the last finish.
    starved: bool,
    /// Blocked minimum-virtual-time winner and its bypass count for HoL fairness.
    blocked: Option<BlockedWinner>,
    /// Weighted round robin: each class's virtual time (bytes × cost), and
    /// the time of the last start; within a class, the lane clock of the
    /// last start.
    clock: [u64; 4],
    now: u64,
    lane_now: [u64; 4],
}

/// A queue's requests in the scheduler.
struct Lane {
    class: usize,
    capacity: usize,
    /// Bytes started, for round robin among the lanes of a class.
    clock: u64,
    /// Enqueued, not yet submitted.
    unsubmitted: Vec<Command>,
    /// Submitted, by sequence number: reads not started (with when they
    /// were submitted, and their destination: [`Command::Read`]), status
    /// entries not written, reads running, and failures not yet reported.
    reads: VecDeque<(u64, QueuedRequest, Stamp, Option<Target>)>,
    statuses: VecDeque<(u64, Status)>,
    /// Reads running, each with its destination range if it names an
    /// address ([`Request::address_destination`]).
    running: BTreeMap<u64, Option<(usize, usize)>>,
    failures: BTreeMap<u64, HRESULT>,
    closed: bool,
}

// SAFETY: requests point into title memory and our own objects; file sources
// and status arrays count their references atomically, and title buffers stay
// valid until the title has seen them complete.
unsafe impl Send for Lane {}

/// A read a worker runs.
struct Job {
    lane: u64,
    seq: u64,
    request: QueuedRequest,
    /// Its destination ([`Command::Read`]), taken when it has run.
    into: Option<Target>,
    staging: u64,
    queued: Stamp,
}

// SAFETY: as for `Lane`.
unsafe impl Send for Job {}

#[cfg(windows)]
fn total_ram_gib() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `dwLength` is initialized to the struct size and Windows fills the buffer.
    (unsafe { GlobalMemoryStatusEx(&mut mem) } != 0).then_some(mem.ullTotalPhys >> 30)
}

#[cfg(not(windows))]
fn total_ram_gib() -> Option<u64> {
    None
}

/// Physical-RAM worker tiers matching `caipi_gpu::pipeline::make::memory_cap`.
///
/// Unset `CAIPI_DSTORAGE_WORKERS` shares system RAM with concurrent host
/// D3D12 pipeline compilation (~400–600 MiB working set per compile worker,
/// capped by the same tiers) and DirectStorage staging (`STAGING` = 32 MiB
/// default, plus per-worker decode allocations and thread stacks). Bounding
/// default decompression workers to `memory_cap(ram_gib)` (4 at <=16 GiB,
/// 6 at <=24 GiB, 12 at <=32 GiB, 16 at <=64 GiB, 24 above, 8 if unknown;
/// `GlobalMemoryStatusEx` rounds `ullTotalPhys >> 30` down, so 16/24/32/64 GiB
/// hosts typically report 15/23/31/63 GiB) prevents thread/allocator pressure
/// on high-core-count, 16–32 GiB PCs while workers run at
/// `THREAD_PRIORITY_BELOW_NORMAL`. Explicit `CAIPI_DSTORAGE_WORKERS`
/// stays uncapped by RAM (`clamp(1, 64)`).
fn memory_cap(ram_gib: Option<u64>) -> usize {
    match ram_gib {
        Some(gb) if gb <= 16 => 4,
        Some(gb) if gb <= 24 => 6,
        Some(gb) if gb <= 32 => 12,
        Some(gb) if gb <= 64 => 16,
        Some(_) => 24,
        None => 8,
    }
}

fn dstorage_workers_for(ram_gib: Option<u64>, parallelism: usize) -> usize {
    parallelism.max(1).min(memory_cap(ram_gib))
}

/// The workers for `CAIPI_DSTORAGE_WORKERS`'s `value`:
/// a number, that many (1 to 64, not capped
/// by memory); `auto`, half the logical processors, at least 2, under the
/// same memory cap as unset ([`memory_cap`]), so that a 6-core, 12-thread
/// processor with 32 GiB has 6 workers where unset gives it 12, each one a
/// decompression that takes a processor from the title while it streams;
/// unset or anything else, [`dstorage_workers_for`].
fn dstorage_workers_asked(value: Option<&str>, ram_gib: Option<u64>, parallelism: usize) -> usize {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("auto") => (parallelism / 2).max(2).min(memory_cap(ram_gib)),
        Some(v) => v.parse::<usize>().map_or_else(|_| dstorage_workers_for(ram_gib, parallelism), |n| n.clamp(1, 64)),
        None => dstorage_workers_for(ram_gib, parallelism),
    }
}

/// The scheduler, with its workers started on first use; `None` if not
/// even one worker could start.
fn scheduler() -> Option<&'static Scheduler> {
    static SCHEDULER: OnceLock<Option<Scheduler>> = OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let scheduler = SCHEDULER
        .get_or_init(|| {
            Some(Scheduler {
                lanes: Mutex::new(Lanes {
                    barrier_prio: barrier_prio(),
                    barrier_overrides: 0,
                    lanes: HashMap::new(),
                    destinations: Default::default(),
                    next_id: 0,
                    next_seq: 0,
                    staged: 0,
                    staging: staging_override().unwrap_or(STAGING),
                    starved: false,
                    blocked: None,
                    clock: [0; 4],
                    now: 0,
                    lane_now: [0; 4],
                }),
                work: Condvar::new(),
                finished: Condvar::new(),
            })
        })
        .as_ref()?;
    STARTED.call_once(|| {
        let parallelism = std::thread::available_parallelism().map_or(4, |n| n.get());
        let asked = std::env::var("CAIPI_DSTORAGE_WORKERS")
            .ok();
        let workers = dstorage_workers_asked(asked.as_deref(), total_ram_gib(), parallelism);
        let started = (0..workers)
            .filter(|i| {
                std::thread::Builder::new()
                    .name(format!("dstorage {i}"))
                    .spawn(|| work(scheduler))
                    .is_ok()
            })
            .count();
        tracing::debug!(workers = started, "dstorage: workers");
        tracing::info!(
            resource_retry = resource_retry(),
            "dstorage: a file read Windows refuses for want of system resources (1450) is split and tried again \
             (CAIPI_DSTORAGE_RESOURCE_RETRY; 0 = it fails the request, which stops the title)"
        );
        #[cfg(feature = "diagnostics")]
        caipi_gpu::on_report(stats::report);
    });
    Some(scheduler)
}

impl Scheduler {
    fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Keeps BCPack requests' decoded bytes in `dir` (a folder of the cache)
/// across runs ([`store`]).
pub fn use_cache(dir: std::path::PathBuf) {
    store::open(dir);
}

/// Leaves the folder of [`use_cache`] to another process, for the rest of
/// this one's life.
pub fn leave_cache() {
    store::close();
}

/// Requests waiting for a worker and running, over every queue.
#[cfg(feature = "diagnostics")]
fn depth_now() -> (usize, usize) {
    let Some(scheduler) = scheduler() else {
        return (0, 0);
    };
    let lanes = scheduler.lock();
    lanes
        .lanes
        .values()
        .fold((0, 0), |(w, r), l| (w + l.reads.len(), r + l.running.len()))
}

/// `CAIPI_DSTORAGE_PRIORITY=normal` (default `below`): the workers run at
/// normal priority, level with the list translators (`CAIPI_DEFER_PRIORITY`
/// unset) instead of one step below them. Streaming is raised to the
/// translators' level, never above it, and nothing else moves; title
/// threads and audio stay above both. An A/B for pop-in when every core
/// is busy. Read once, said once.
#[cfg_attr(not(windows), allow(dead_code))]
fn workers_at_normal() -> bool {
    static NORMAL: OnceLock<bool> = OnceLock::new();
    *NORMAL.get_or_init(|| {
        let value = std::env::var("CAIPI_DSTORAGE_PRIORITY").ok();
        let normal = priority_normal(value.as_deref());
        if let Some(v) = value.as_deref().map(str::trim)
            && !v.is_empty()
            && !normal
            && !v.eq_ignore_ascii_case("below")
        {
            tracing::warn!("CAIPI_DSTORAGE_PRIORITY: {v:?} is neither normal nor below, read as below");
        }
        tracing::info!(
            priority = if normal { "normal" } else { "below normal" },
            "dstorage: the workers' thread priority (CAIPI_DSTORAGE_PRIORITY)"
        );
        normal
    })
}

/// Whether `CAIPI_DSTORAGE_PRIORITY`'s value asks for normal priority:
/// `normal` in any case, with spaces around it; anything else is below.
#[cfg_attr(not(windows), allow(dead_code))]
fn priority_normal(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|v| v.eq_ignore_ascii_case("normal"))
}

/// A worker: runs the next read of the most deserving queue.
fn work(scheduler: &'static Scheduler) {
    #[cfg(windows)]
    // SAFETY: pseudo-handle is valid for the current thread; keep decompression below title threads.
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL,
        };
        let priority = if workers_at_normal() { THREAD_PRIORITY_NORMAL } else { THREAD_PRIORITY_BELOW_NORMAL };
        SetThreadPriority(GetCurrentThread(), priority);
    }
    let mut lanes = scheduler.lock();
    loop {
        let Some(mut job) = lanes.start() else {
            lanes = scheduler.work.wait(lanes).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        drop(lanes);
        stats::started(job.queued);
        let result = execute(&job.request, job.into.as_ref());
        // Release source staging budget before synchronous mip landing so another
        // queued read can enter staging without waiting on GPU upload scheduling.
        if job.into.as_ref().is_some_and(Target::in_buffer) && job.staging > 0 {
            let mut lanes = scheduler.lock();
            lanes.release_staging(&mut job);
            if std::mem::take(&mut lanes.starved) {
                scheduler.work.notify_all();
            }
        }
        // A read into a mip handle's transient buffer: its bytes are in
        // (or failed), and the buffer it completes is detiled and its copy
        // queued here, before the status entry after it is written
        // (`Lanes::finish`): a view the title writes after the status never
        // names a level whose copy is not queued. Its hold on the buffer's
        // memory goes with it.
        if let Some(into) = job.into.take() {
            into.landed(result.is_ok());
        }
        stats::finished(&job.request, *result.as_ref().unwrap_or(&Served::Failed));
        // Release the file handle before taking the scheduler lock and before
        // `Lanes::finish` publishes status completion.
        job.request.release_file();
        lanes = scheduler.lock();
        lanes.finish(&job, result.map(drop));
        if std::mem::take(&mut lanes.starved) {
            scheduler.work.notify_all();
        }
        scheduler.finished.notify_all();
    }
}

impl Lanes {
    /// The priority a queue asked for, as this scheduler ranks it:
    /// real-time is high without [`barrier_prio`].
    fn priority(&self, asked: i8) -> i8 {
        if self.barrier_prio { asked } else { asked.min(1) }
    }

    /// The real-time lane, other than `winner`, whose front read completes
    /// the status the title has polled the longest, if it `fits`. The ring's
    /// queues behind the oldest are never polled, so such a lane is a read
    /// the title waits for. Reads behind a lane's first status do not help
    /// it complete.
    fn polled_realtime(&self, winner: u64, fits: impl Fn(u64) -> bool) -> Option<u64> {
        self.lanes
            .iter()
            .filter_map(|(&id, lane)| {
                if lane.class != REALTIME || id == winner {
                    return None;
                }
                let (seq, request, _, _) = lane.reads.front()?;
                let (barrier, status) = lane.statuses.front()?;
                if seq >= barrier || !fits(staging_bytes(request)) {
                    return None;
                }
                Some((status.first_poll()?, *seq, id))
            })
            .min()
            .map(|(_, _, id)| id)
    }

    /// Starts the next read of the class with the least virtual time, from
    /// its lane that has started the fewest bytes (or, for real-time queues
    /// with [`barrier_prio`], the oldest read), if the staging buffer
    /// has room for it (or nothing else holds any). If the winning lane's
    /// front request exceeds remaining staging, allows up to `MAX_HOL_BYPASS`
    /// smaller front requests from other lanes to bypass, then pauses bypasses
    /// until in-flight staging drains enough for the blocked winner (or
    /// `staged == 0` for oversized requests).
    fn start(&mut self) -> Option<Job> {
        if let Some(blocked) = self.blocked {
            let still_front = self
                .lanes
                .get(&blocked.lane)
                .and_then(|l| l.reads.front())
                .is_some_and(|(seq, ..)| *seq == blocked.seq);
            if !still_front {
                self.blocked = None;
            }
        }

        let clock = self.clock;
        let staged = self.staged;
        let staging = self.staging;
        let fifo = self.barrier_prio;
        let key = |l: &Lane, seq: u64| {
            (clock[l.class], l.class, if fifo && l.class == REALTIME { 0 } else { l.clock }, seq)
        };
        let fits = |bytes: u64| staged == 0 || staged.saturating_add(bytes) <= staging;

        let (_, winner_id, winner_seq, winner_staging) = self
            .lanes
            .iter()
            .filter_map(|(&id, l)| {
                let (seq, req, _, _) = l.reads.front()?;
                Some((key(l, *seq), id, *seq, staging_bytes(req)))
            })
            .min_by_key(|&(k, _, _, _)| k)?;

        // The lane clock new arrivals start from, if not the started lane's.
        let mut arrival_floor = None;
        let id = if fits(winner_staging) {
            // A winner that waited for staging space is not overtaken again.
            let waited = self.blocked.is_some();
            if self.blocked.is_some_and(|b| b.seq == winner_seq) {
                self.blocked = None;
            }
            match self.lanes.get(&winner_id) {
                Some(winner) if self.barrier_prio && winner.class == REALTIME => {
                    let polled = if !waited && self.barrier_overrides < MAX_BARRIER_OVERRIDES {
                        self.polled_realtime(winner_id, fits)
                    } else {
                        None
                    };
                    if polled.is_some() {
                        // The read that starts is the one charged; arrivals
                        // stay level with the winner it went ahead of.
                        arrival_floor = Some(winner.clock);
                        self.barrier_overrides += 1;
                    } else {
                        self.barrier_overrides = 0;
                    }
                    polled.unwrap_or(winner_id)
                }
                _ => winner_id,
            }
        } else {
            // Preserve accumulated bypasses if another blocked leader takes
            // over while `staged > 0` so alternating leaders cannot starve.
            let bypasses = self.blocked.map_or(0, |b| b.bypasses);
            if self.blocked.is_none_or(|b| b.seq != winner_seq) {
                self.blocked = Some(BlockedWinner {
                    lane: winner_id,
                    seq: winner_seq,
                    bypasses,
                });
            }
            if bypasses >= MAX_HOL_BYPASS {
                self.starved = true;
                stats::refused();
                return None;
            }
            let Some(bypass_id) = self
                .lanes
                .iter()
                .filter_map(|(&id, l)| {
                    let (seq, req, _, _) = l.reads.front()?;
                    fits(staging_bytes(req)).then_some((key(l, *seq), id))
                })
                .min_by_key(|&(k, _)| k)
                .map(|(_, id)| id)
            else {
                self.starved = true;
                stats::refused();
                return None;
            };
            if let Some(blocked) = &mut self.blocked {
                blocked.bypasses += 1;
            }
            bypass_id
        };
        let lane = self.lanes.get_mut(&id)?;
        let class = lane.class;
        let (seq, request, queued, into) = lane.reads.pop_front()?;
        let staging = staging_bytes(&request);
        lane.running.insert(seq, request.address_destination());
        self.staged += staging;
        let size = u64::from(request.destination_size.max(request.source_size)).max(1);
        self.now = self.clock[class];
        self.clock[class] += size * COST[class];
        self.lane_now[class] = arrival_floor.unwrap_or(lane.clock);
        lane.clock += size;
        Some(Job {
            lane: id,
            seq,
            request,
            into,
            staging,
            queued,
        })
    }

    fn release_staging(&mut self, job: &mut Job) {
        self.staged -= std::mem::take(&mut job.staging);
    }

    fn finish(&mut self, job: &Job, result: Result<(), HRESULT>) {
        self.staged -= job.staging;
        if let Some(lane) = self.lanes.get_mut(&job.lane) {
            if let Some(dest) = lane.running.remove(&job.seq) { self.destinations.remove(dest); }
            if let Err(hr) = result {
                lane.failures.insert(job.seq, hr);
            }
            lane.flush();
        }
    }

    /// Moves a queue's enqueued commands to the workers (on the title's
    /// Submit, or because the queue fills). Returns the reads it made
    /// startable ([`wake`]).
    fn submit(&mut self, id: u64) -> usize {
        let Some(class) = self.lanes.get(&id).map(|l| l.class) else {
            return 0;
        };
        // A class that had nothing waiting starts from now, not from the
        // credit it left behind.
        if !self
            .lanes
            .values()
            .any(|l| l.class == class && !l.reads.is_empty())
        {
            self.clock[class] = self.clock[class].max(self.now);
        }
        let Some(lane) = self.lanes.get_mut(&id) else {
            return 0;
        };
        if lane.reads.is_empty() {
            lane.clock = lane.clock.max(self.lane_now[class]);
        }
        let now = Stamp::now();
        let mut reads = 0;
        let batch = std::mem::take(&mut lane.unsubmitted);
        if !batch.is_empty() {
            lane.reads.reserve(batch.len());
        }
        for command in batch {
            let seq = self.next_seq;
            self.next_seq += 1;
            match command {
                Command::Read(request, into) => {
                    lane.reads.push_back((seq, request, now, into));
                    reads += 1;
                }
                Command::Status(mut status) => {
                    status.submitted = now;
                    lane.statuses.push_back((seq, status));
                }
            }
        }
        lane.flush();
        stats::depth(self.lanes.values().map(|l| l.reads.len()).sum());
        reads
    }
}

/// `CAIPI_DSTORAGE_WAKE_ONE=1` (or `on`; off by default): a submission wakes
/// one sleeping worker per read it makes startable ([`wake`]) instead of
/// the whole pool, most of which would only take the lock and sleep again.
/// Read once; said once when on.
fn wake_one() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_DSTORAGE_WAKE_ONE");
        if on {
            tracing::info!("dstorage: a submission wakes one worker per read, not the pool (CAIPI_DSTORAGE_WAKE_ONE)");
        }
        on
    })
}

/// The workers `reads` reads made startable wake with
/// `CAIPI_DSTORAGE_WAKE_ONE`: one each, at least one, at most the most
/// workers there can be. More would find nothing: a worker that is running
/// takes the next read itself when it finishes.
fn wakes(reads: usize) -> usize {
    reads.clamp(1, 64)
}

/// After [`Lanes::submit`] made `reads` reads startable: the workers to run
/// them are woken. A worker sleeps only after [`Lanes::start`] found
/// nothing it could start, under the scheduler's lock (the wait lets go of
/// it atomically), so a read made startable under that lock is either seen
/// by a worker still awake or wakes one that sleeps; one that finds the
/// staging full instead marks it, and the next finish or staging release
/// wakes them all (`starved`). Without `CAIPI_DSTORAGE_WAKE_ONE` (or with
/// `one` false) the whole pool, as before.
fn wake(scheduler: &Scheduler, reads: usize, one: bool) {
    if one {
        for _ in 0..wakes(reads) {
            scheduler.work.notify_one();
        }
    } else {
        scheduler.work.notify_all();
    }
}

impl Lane {
    fn new(priority: i8, capacity: u16) -> Lane {
        Lane {
            class: priority.clamp(-1, 2).wrapping_add(1) as usize,
            capacity: usize::from(capacity),
            clock: 0,
            unsubmitted: Vec::new(),
            reads: VecDeque::new(),
            statuses: VecDeque::new(),
            running: BTreeMap::new(),
            failures: BTreeMap::new(),
            closed: false,
        }
    }

    /// Requests and status entries held, submitted or not.
    fn entries(&self) -> usize {
        self.unsubmitted.len() + self.reads.len() + self.statuses.len() + self.running.len()
    }

    /// Writes the status entries whose earlier reads have all finished.
    fn flush(&mut self) {
        while let Some(&(seq, _)) = self.statuses.front() {
            let waiting = self.reads.front().map(|r| r.0);
            if waiting.into_iter().chain(self.running.first_key_value().map(|r| *r.0)).any(|s| s < seq) {
                return;
            }
            let Some((_, status)) = self.statuses.pop_front() else {
                return;
            };
            let later = self.failures.split_off(&seq);
            let first = std::mem::replace(&mut self.failures, later)
                .into_values()
                .next();
            status
                .entry()
                .store(first.unwrap_or(S_OK), Ordering::Release);
            stats::status_written(status.submitted);
        }
    }
}

/// Staging bytes a request holds while it runs: what it buffers between
/// the file and the destination. Plain file reads have a bounce buffer too;
/// zlib before BCPack also holds the inflated source alongside the input.
fn staging_bytes(request: &Request) -> u64 {
    let file = request.options & MEMORY_SOURCE == 0;
    let two_stages = request.options & ZLIB != 0 && request.options & BCPACK != 0;
    u64::from(file) * u64::from(request.source_size)
        + u64::from(two_stages) * u64::from(request.intermediate_size)
}

/// Notifies `caipi_gpu::mips` that an unrun read's transient mip buffer failed
/// so its buffer and open mip-change counter are released. Must be called
/// without holding the scheduler lock.
fn drop_unrun(command: Command) {
    if let Command::Read(_, Some(into)) = command {
        into.landed(false);
    }
}

/// Ends a queue: what was not started is dropped, and this waits for the
/// reads already running (they write title memory).
fn close_lane(id: u64) {
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut dropped = Vec::new();
    let mut dropped_requests = Vec::new();
    let mut lanes = scheduler.lock();
    let Lanes { lanes: queues, destinations, .. } = &mut *lanes;
    let Some(lane) = queues.get_mut(&id) else {
        return;
    };
    lane.closed = true;
    for command in lane.unsubmitted.drain(..) {
        if let Command::Read(r, into) = command {
            destinations.remove(r.address_destination());
            dropped_requests.push(r);
            if let Some(into) = into {
                dropped.push(into);
            }
        }
    }
    for (_, r, _, into) in lane.reads.drain(..) {
        destinations.remove(r.address_destination());
        dropped_requests.push(r);
        if let Some(into) = into {
            dropped.push(into);
        }
    }
    lane.statuses.clear(); // releases their arrays
    while lanes.lanes.get(&id).is_some_and(|l| !l.running.is_empty()) {
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    lanes.lanes.remove(&id);
    scheduler.finished.notify_all();
    drop(lanes);
    drop(dropped_requests);
    for into in dropped {
        into.landed(false);
    }
}

/// A read request as the title builds it, 0x48 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    options: u64,
    /// An address, or with `PAGE_DESTINATION` an array of 64 KiB page
    /// numbers (such a request fails, [`execute`]).
    destination: *mut c_void,
    /// With `PAGE_DESTINATION`, the low 16 bits are where in the first page
    /// the destination starts.
    _page_offset: u64,
    destination_size: u32,
    /// Our file object, or with `MEMORY_SOURCE` an address.
    source: *const c_void,
    offset: u64,
    source_size: u32,
    /// Compressed size between two decompression stages; unused here.
    intermediate_size: u32,
    /// Matched by cancellation; the title leaves it 0.
    tag: u64,
    name: *const c_char,
}

impl Request {
    /// The range of title memory the read writes, if it names it by address
    /// (not with `PAGE_DESTINATION`).
    fn address_destination(&self) -> Option<(usize, usize)> {
        (self.options & PAGE_DESTINATION == 0).then_some((self.destination as usize, self.destination_size as usize))
    }

    /// Our file object for a file-backed request (`None` for memory sources,
    /// unsupported options that never dereference `source`, or null).
    fn file_source(&self) -> Option<*mut Instance<File>> {
        (self.options & !(ZLIB | BCPACK) == 0 && !self.source.is_null())
            .then(|| self.source.cast_mut().cast())
    }
}

/// A queued read request, holding a reference on its file source (if any) so
/// releasing an `IDStorageFile` after enqueueing cannot free it while the
/// request is still queued or running.
struct QueuedRequest {
    request: Request,
}

impl QueuedRequest {
    fn new(request: Request) -> Self {
        if let Some(file) = request.file_source() {
            add_ref_instance(file);
        }
        Self { request }
    }

    /// Releases the held file reference early (outside the scheduler lock and
    /// before status completion is published).
    fn release_file(&mut self) {
        if let Some(file) = self.request.file_source() {
            self.request.source = std::ptr::null();
            release(file);
        }
    }
}

impl Drop for QueuedRequest {
    fn drop(&mut self) {
        self.release_file();
    }
}

impl std::ops::Deref for QueuedRequest {
    type Target = Request;

    fn deref(&self) -> &Request {
        &self.request
    }
}

/// Whether a read the layer serves, enqueued and not finished or dropped,
/// writes title memory in `[at, at + len)` by address: the streaming
/// allocator's question before it hands a released block out again
/// (`caipi_gpu::pager` `install`).
pub fn destination_in_flight(at: usize, len: usize) -> bool {
    let Some(scheduler) = scheduler() else {
        return false;
    };
    scheduler.lock().destinations.meets(at, len)
}

// Request options.
/// Inflate zlib (RFC 1950) data.
const ZLIB: u64 = 1;
/// Bits 1-4: decode BCPack data of this BC format number (0: none).
const BCPACK: u64 = 0xf << 1;
/// The destination is physical pages: the title's streaming pager's pool
/// named its pages so, and it does not run (`caipi_gpu::pager`), so every
/// read names its destination by address. A request with it fails, said
/// once ([`execute`]).
const PAGE_DESTINATION: u64 = 1 << 21;
const MEMORY_SOURCE: u64 = 1 << 22;
// Bits 5-20 select a further transform, bit 23 a source in physical pages;
// The title's packages need neither, so requests with them fail.

enum Command {
    /// A read, with where its address destination lies, asked at its
    /// enqueue (`caipi_gpu::mips::destination`; none for page
    /// destinations): from then on the request names that memory, and one
    /// in a mip handle's transient buffer holds the buffer's memory until
    /// the request has run (`caipi_gpu::mips::landed`) or is dropped
    /// unrun (a queue closed).
    Read(QueuedRequest, Option<Target>),
    Status(Status),
}


/// A status entry to write, holding a reference on its array.
struct Status {
    array: Array,
    index: u32,
    /// When the title submitted it.
    submitted: Stamp,
}

impl Drop for Status {
    fn drop(&mut self) {
        release(self.array);
    }
}

impl Status {
    fn entry(&self) -> &AtomicI32 {
        // SAFETY: we hold a reference; the index was checked when enqueued.
        &unsafe { &*self.array }.state.entries[self.index as usize]
    }

    /// When the title first found it pending ([`StatusArray::first_poll`]).
    fn first_poll(&self) -> Option<u64> {
        // SAFETY: as above.
        let stamps = &unsafe { &*self.array }.state.first_poll;
        let stamp = stamps.get(self.index as usize)?.load(Ordering::Relaxed);
        (stamp != 0 && stamp & 1 == 0).then_some(stamp >> 1)
    }
}

extern "system" fn enqueue_request(this: QueueRef, request: *const Request) {
    // SAFETY: the title passes its request (null tolerated).
    let Some(&request) = (unsafe { request.as_ref() }) else {
        return;
    };
    let into = request
        .address_destination()
        .map(|(at, len)| Target::of(at, len));
    queue(this, Command::Read(QueuedRequest::new(request), into));
}

extern "system" fn enqueue_status(this: QueueRef, array: Array, index: u32) {
    // SAFETY: the title passes an array we created (null tolerated).
    let Some(state) = (unsafe { array.as_ref() }).map(|a| &a.state) else {
        return;
    };
    if !state.begin(index as usize) {
        tracing::warn!(index, "dstorage: status entry out of range");
        return;
    }
    add_ref_instance(array);
    queue(
        this,
        Command::Status(Status {
            array,
            index,
            submitted: Stamp::now(),
        }),
    );
}

/// Adds a command to the queue; blocks while the queue is full. A queue's
/// requests start at the title's Submit and not before.
///
/// The title fills a batch of up to 4,095 requests into a queue of 4,159
/// (`g_xmem_stream_batch_request_limit` 4095, set by sub_1428CB7D0; the
/// queue line in the log says its capacity) and only at its own Submit
/// (`xmem_pager_submit_vfn` 0x1400E88F0) makes their destinations: first
/// `xmem_pager_flush` 0x140F2C470 maps the batch's pages in its CPU window
/// (`XMemMapPhysicalPagesScatter`) and its GPU window (the page-mapping
/// copies) and writes each mapped page's physical frame into
/// `g_xmem_pager_page_frames` (`xmem_pager_set_page_frame` 0x1455AA6A0,
/// called only there), the array a page-destination request names; then
/// it enqueues the status entry and submits. A request started before
/// that reads the page array of the last mapping of those pages (no code
/// clears an entry when a page is unmapped: `xmem_pager_take_page_frame`
/// 0x14221BA60 leaves it) or zeros (`filled`), and an address destination
/// in the CPU window is written before its pages are mapped there: the
/// bytes go to the pages of the range's previous owner, and the pages the
/// title's resource gets keep what they held. The title sees the request
/// complete all the same and places the resource.
///
/// A queue submits on its own only when it is full and the title could
/// otherwise wait for room forever (never with the title's batches, which
/// fit).
fn queue(this: QueueRef, command: Command) {
    // SAFETY: a queue we created and the title still holds.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        drop_unrun(command);
        return;
    };
    let mut lanes = scheduler.lock();
    loop {
        let Some(lane) = lanes.lanes.get(&id).filter(|l| !l.closed) else {
            drop(lanes);
            drop_unrun(command);
            return; // closed: dropped (a status releases its array; mip reads land failed)
        };
        // One slot stays free, as the console's count of empty slots says.
        if lane.entries() + 1 < lane.capacity.max(2) {
            break;
        }
        // Full with commands the title has not submitted: nothing would
        // ever make room. They go now.
        if !lane.unsubmitted.is_empty() {
            let reads = lanes.submit(id);
            wake(scheduler, reads, wake_one());
            continue;
        }
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    let Lanes { lanes: queues, destinations, .. } = &mut *lanes;
    let Some(lane) = queues.get_mut(&id) else {
        drop(lanes);
        drop_unrun(command);
        return;
    };
    if let Command::Read(r, _) = &command { destinations.add(r.address_destination()); }
    lane.unsubmitted.push(command);
}

extern "system" fn submit(this: QueueRef) {
    let _zone = caipi_tracy::zone!("dstorage: the title submits");
    // SAFETY: as above.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let pending = lanes.lanes.get(&id).map_or(0, |l| l.unsubmitted.len());
    tracing::trace!(commands = pending, "dstorage: submit");
    let reads = lanes.submit(id);
    // Woken with the lock let go: a worker woken does not wait for it.
    drop(lanes);
    wake(scheduler, reads, wake_one());
}

/// Ends the queue whatever its reference count: what was not started never
/// completes, and this returns once the reads already running have
/// finished. The title calls this, not `Release`.
extern "system" fn close(this: QueueRef) {
    // SAFETY: as above.
    close_lane(unsafe { &*this }.state.id);
}

/// Says why a request failed; its result.
fn fail(request: &Request, hr: HRESULT, why: &str) -> HRESULT {
    tracing::warn!(
        options = format_args!("{:#x}", request.options),
        offset = request.offset,
        source_size = request.source_size,
        destination_size = request.destination_size,
        intermediate_size = request.intermediate_size,
        tag = request.tag,
        name = text(request.name),
        hr = format_args!("{:#010x}", hr as u32),
        "dstorage: request failed: {why}"
    );
    hr
}

/// Reads, inflates and/or unpacks, and writes one request; how it was
/// served.
fn execute(request: &Request, into: Option<&Target>) -> Result<Served, HRESULT> {
    let _zone = caipi_tracy::zone!("dstorage: request", "{} B", request.destination_size);
    // How hard the title streams, for `CAIPI_DRIVER_BACKGROUND=streaming`.
    caipi_gpu::driverwork::streamed(u64::from(request.destination_size));
    let options = request.options;
    let fail = |hr: HRESULT, why: &str| fail(request, hr, why);
    if options & PAGE_DESTINATION != 0 {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                options = format_args!("{options:#x}"),
                destination_size = request.destination_size,
                name = text(request.name),
                "dstorage: requests that name their destination by physical pages are not supported: they fail \
                 with their destinations unwritten"
            );
        });
        return Err(E_NOTIMPL);
    }
    if options & !(ZLIB | BCPACK | MEMORY_SOURCE) != 0 {
        return Err(fail(E_NOTIMPL, "unsupported options"));
    }
    if request.source.is_null() || request.destination.is_null() {
        return Err(fail(E_INVALIDARG, "no source or destination"));
    }
    let bc = ((options & BCPACK) >> 1) as u8;
    let size = request.destination_size as usize;
    if options & (ZLIB | BCPACK) == 0 {
        if request.source_size > request.destination_size {
            return Err(fail(E_INVALIDARG, "source larger than destination"));
        }
        let size = request.source_size as usize;
        if !into.is_some_and(Target::has_memory) {
            return Err(fail(E_INVALIDARG, "copying"));
        }
        // A file read into a title address is the kernel's write, and the
        // kernel does not fault into the GPU side's guard: a block guarded
        // again between `kernel_write_begins` and the read (the guard over all
        // the views of a page protects other views from other threads) made
        // the read fail with ERROR_INVALID_USER_BUFFER, and the title stops
        // at the failed request (runs amd-C and amd-C2, seconds after the
        // world's first frame). It is read beside and copied in: our copy
        // faults into the guard like the title's own writes.
        // Opening title pages before file I/O leaves them exposed throughout
        // the disk wait, and reports a write even if no bytes could be read.
        if options & MEMORY_SOURCE == 0 {
            thread_local! {
                static PLAIN_SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
            }
            const KEEP_MOST: usize = 16 << 20;
            let mut data = PLAIN_SCRATCH.with(|s| std::mem::take(&mut *s.borrow_mut()));
            if data.len() < size {
                data.resize(size, 0);
            }
            let read_res = read_into(request, &mut data[..size]).map_err(|hr| fail(hr, "reading the plain source"));
            if let Err(err) = read_res {
                if data.capacity() <= KEEP_MOST {
                    PLAIN_SCRATCH.with(|s| *s.borrow_mut() = data);
                }
                return Err(err);
            }
            let res = stats::timed(Phase::Write, || {
                into_destination(request, into, size, |out| {
                    out.copy_from_slice(&data[..size]);
                    Ok(size)
                })
            })
            .map(|()| Served::Plain)
            .map_err(|hr| fail(hr, "copying"));
            if data.capacity() <= KEEP_MOST {
                PLAIN_SCRATCH.with(|s| *s.borrow_mut() = data);
            }
            return res;
        }
        return stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                read_into(request, out)?;
                Ok(size)
            })
        })
        .map(|()| Served::Plain)
        .map_err(|hr| fail(hr, "copying"));
    }
    let tables = if bc != 0 { Some(bcpack_tables()?) } else { None };
    // The store: a BCPack request (and with CAIPI_DSTORAGE_CACHE_ZLIB a zlib
    // one) from a file it holds is written from there, through the same
    // destination path as a decode.
    let wanted = store::wanted(request, file_id(request));
    let stored = wanted.as_ref().and_then(|w| stats::timed(Phase::Store, || w.get()));
    if let (Some(wanted), Some(stored)) = (&wanted, stored) {
        let bytes = stored.bytes();
        if store::check() {
            let mut decoded = vec![0; size];
            let n = with_unpacked_source(request, bc, |source| unpack(request, bc, tables, source, &mut decoded)).ok();
            wanted.checked(request, bytes, n.map(|n| &decoded[..n]));
        }
        let n = bytes.len().min(size);
        stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                out[..n].copy_from_slice(&bytes[..n]);
                Ok(n)
            })
        })?;
        return Ok(Served::Stored);
    }
    let mut kept = None;
    with_unpacked_source(request, bc, |source| {
        stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                let n = unpack(request, bc, tables, source, out)?;
                if let Some(wanted) = &wanted {
                    kept = stats::timed(Phase::Store, || wanted.keep(&out[..n]));
                }
                Ok(n)
            })
        })
    })?;
    if let (Some(wanted), Some(kept)) = (wanted, kept) {
        wanted.put(kept);
    }
    tracing::trace!(
        options = format_args!("{options:#x}"),
        offset = request.offset,
        size,
        "dstorage: request done"
    );
    Ok(Served::Decoded)
}

/// The store's name for a request's file (none for a memory source).
fn file_id(request: &Request) -> Option<&store::FileId> {
    if request.options & MEMORY_SOURCE != 0 {
        return None;
    }
    // SAFETY: a file object we created; `QueuedRequest` holds a reference on
    // it until the request finishes.
    unsafe { &*request.source.cast::<Instance<File>>() }
        .state
        .id
        .as_ref()
}

/// Maximum retained TLS scratch size per worker thread (16 MiB).
const TLS_SCRATCH_CAP: usize = 16 << 20;

/// Runs `f` with a compressed request's source bytes (read from file/memory,
/// and with zlib-before-BCPack inflated), reusing per-thread TLS scratch buffers
/// to avoid per-read `vec![0; size]` demand-zero page faults and `memset`.
fn with_unpacked_source<R>(
    request: &Request,
    bc: u8,
    f: impl FnOnce(&[u8]) -> Result<R, HRESULT>,
) -> Result<R, HRESULT> {
    if request.options & MEMORY_SOURCE != 0 {
        let size = request.source_size as usize;
        // SAFETY: the title's source holds `size` bytes until completion.
        let raw = unsafe { std::slice::from_raw_parts(request.source.cast::<u8>(), size) };
        return with_zlib_stage(request, bc, raw, f);
    }
    thread_local! {
        static RAW_SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let size = request.source_size as usize;
    let mut raw = RAW_SCRATCH.with(|c| std::mem::take(&mut *c.borrow_mut()));
    if raw.len() < size {
        raw.resize(size, 0);
    }
    let res = read_into(request, &mut raw[..size])
        .map_err(|hr| fail(request, hr, "reading the source"))
        .and_then(|()| with_zlib_stage(request, bc, &raw[..size], f));
    if raw.capacity() > TLS_SCRATCH_CAP {
        raw.truncate(TLS_SCRATCH_CAP);
        raw.shrink_to_fit();
    }
    RAW_SCRATCH.with(|c| *c.borrow_mut() = raw);
    res
}

fn with_zlib_stage<R>(
    request: &Request,
    bc: u8,
    raw: &[u8],
    f: impl FnOnce(&[u8]) -> Result<R, HRESULT>,
) -> Result<R, HRESULT> {
    if bc != 0 && request.options & ZLIB != 0 {
        thread_local! {
            static PACKED_SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let need = request.intermediate_size as usize;
        let mut packed = PACKED_SCRATCH.with(|c| std::mem::take(&mut *c.borrow_mut()));
        if packed.len() < need {
            packed.resize(need, 0);
        }
        let res = inflate(raw, &mut packed[..need])
            .map_err(|hr| fail(request, hr, "zlib"))
            .and_then(|n| f(&packed[..n]));
        if packed.capacity() > TLS_SCRATCH_CAP {
            packed.truncate(TLS_SCRATCH_CAP);
            packed.shrink_to_fit();
        }
        PACKED_SCRATCH.with(|c| *c.borrow_mut() = packed);
        return res;
    }
    f(raw)
}

/// The last stage into `out` (the destination's size): BCPack with
/// `tables`, else zlib. Returns the bytes it produced.
fn unpack(request: &Request, bc: u8, tables: Option<&Tables>, source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    match tables {
        Some(tables) => stats::timed(Phase::Unpack, || bcpack::decode(bc, source, out, tables))
            .map(|()| out.len())
            .map_err(|e| fail(request, INVALID_DATA, &e.to_string())),
        None => {
            let n = inflate(source, out).map_err(|hr| fail(request, hr, "zlib"))?;
            if n < out.len() {
                note_short_stream(n, out.len());
            }
            Ok(n)
        }
    }
}

/// A zlib stream that ended short of the title's destination. Past its end
/// both libraries may leave bytes of their match copies inside the
/// destination (zlib-rs one in a test, libdeflate up to ~300 by design),
/// not the same ones, so with libdeflate those bytes may differ from a
/// zlib-rs run. Said once; the title's chunks fill their destinations
/// exactly.
fn note_short_stream(written: usize, room: usize) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if inflater() == Inflater::Libdeflate && !SAID.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            written,
            room,
            "dstorage: a zlib stream ended short of its destination; with CAIPI_INFLATE=libdeflate the bytes after it may differ from zlib-rs's"
        );
    }
}

/// Inflates a zlib stream into `out`, returning the bytes written. A stream
/// that ends short of `out` passes: the title's chunks fill it exactly, and
/// nothing says that is required.
fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    let _zone = caipi_tracy::zone!("dstorage: inflate");
    stats::timed(Phase::Inflate, || inflate_into(source, out))
}

/// The library that inflates zlib streams (`CAIPI_INFLATE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Inflater {
    /// zlib-rs's streaming inflate, the default.
    ZlibRs,
    /// libdeflate's one-shot zlib decoder.
    Libdeflate,
}

/// `CAIPI_INFLATE=libdeflate` (default `zlib-rs`): zlib streams (the chunks
/// the zlib cache does not hold, and every one without it) are inflated by
/// libdeflate instead of zlib-rs. Same bytes: both check the stream's
/// Adler-32, and both refuse a stream that stops short or needs more room
/// than the destination has. Only past the end of a stream that ends short
/// of its destination may they differ ([`note_short_stream`]). Built
/// through the crates.io `libdeflater` bindings. Read once, said once.
fn inflater() -> Inflater {
    static WHICH: OnceLock<Inflater> = OnceLock::new();
    *WHICH.get_or_init(|| {
        let value = std::env::var("CAIPI_INFLATE").ok();
        let which = inflater_asked(value.as_deref());
        if let Some(v) = value.as_deref().map(str::trim)
            && !v.is_empty()
            && which == Inflater::ZlibRs
            && !v.eq_ignore_ascii_case("zlib-rs")
        {
            tracing::warn!("CAIPI_INFLATE: {v:?} is neither zlib-rs nor libdeflate, read as zlib-rs");
        }
        tracing::info!(library = ?which, "dstorage: zlib streams inflated by (CAIPI_INFLATE)");
        which
    })
}

/// The library `CAIPI_INFLATE`'s value asks for: `libdeflate` in any case,
/// with spaces around it; anything else is zlib-rs.
fn inflater_asked(value: Option<&str>) -> Inflater {
    if value.map(str::trim).is_some_and(|v| v.eq_ignore_ascii_case("libdeflate")) {
        Inflater::Libdeflate
    } else {
        Inflater::ZlibRs
    }
}

fn inflate_into(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    inflate_with(inflater(), source, out)
}

fn inflate_with(library: Inflater, source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    match library {
        Inflater::ZlibRs => inflate_zlib_rs(source, out),
        Inflater::Libdeflate => inflate_libdeflate(source, out),
    }
}

fn inflate_libdeflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    thread_local! {
        static DECOMPRESSOR: std::cell::RefCell<libdeflater::Decompressor> =
            std::cell::RefCell::new(libdeflater::Decompressor::new());
    }
    DECOMPRESSOR.with_borrow_mut(|decompressor| {
        // As with zlib-rs: an empty destination gets a 1-byte scratch one,
        // and a stream that writes more than `out` holds is refused.
        let out_len = out.len();
        let mut scratch = [0u8; 1];
        let dest = if out_len == 0 { &mut scratch[..] } else { out };
        match decompressor.zlib_decompress(source, dest) {
            Ok(written) if written <= out_len => Ok(written),
            other => {
                tracing::debug!(?other, "dstorage: zlib stream (libdeflate)");
                Err(INVALID_DATA)
            }
        }
    })
}

fn inflate_zlib_rs(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    thread_local! {
        static INFLATE: std::cell::RefCell<zlib_rs::Inflate> =
            std::cell::RefCell::new(zlib_rs::Inflate::new(true, 15));
    }
    INFLATE.with_borrow_mut(|state| {
        state.reset(true);
        // `Inflate::decompress` cannot distinguish a valid empty stream from
        // an insufficient buffer when `avail_out == 0`, so use a 1-byte scratch
        // destination and verify `written <= out_len` afterward.
        let out_len = out.len();
        let mut scratch = [0u8; 1];
        let dest = if out_len == 0 { &mut scratch[..] } else { out };
        let (mut in_pos, mut out_pos) = (0usize, 0usize);
        let status = loop {
            match state.decompress(
                &source[in_pos..],
                &mut dest[out_pos..],
                zlib_rs::InflateFlush::NoFlush,
            ) {
                Ok(zlib_rs::Status::StreamEnd) => break Ok(zlib_rs::Status::StreamEnd),
                Ok(zlib_rs::Status::Ok) => {
                    let next_in = state.total_in() as usize;
                    let next_out = state.total_out() as usize;
                    if next_in == in_pos && next_out == out_pos {
                        break Ok(zlib_rs::Status::BufError);
                    }
                    in_pos = next_in;
                    out_pos = next_out;
                }
                other => break other,
            }
        };
        let written = state.total_out() as usize;
        match status {
            Ok(zlib_rs::Status::StreamEnd) if written <= out_len => Ok(written),
            other => {
                tracing::debug!(?other, "dstorage: zlib stream");
                Err(INVALID_DATA)
            }
        }
    })
}

/// The BCPack format's constant tables, parsed once for the process. If
/// they do not parse every BCPack request fails: one warning, then debug.
fn bcpack_tables() -> Result<&'static Tables, HRESULT> {
    static TABLES: OnceLock<Result<Tables, String>> = OnceLock::new();
    static WARNED: AtomicBool = AtomicBool::new(false);
    match TABLES.get_or_init(load_bcpack_tables) {
        Ok(tables) => Ok(tables),
        Err(why) if !WARNED.swap(true, Ordering::Relaxed) => {
            tracing::warn!("dstorage: BCPack requests fail: {why}");
            Err(E_NOTIMPL)
        }
        Err(_) => {
            tracing::trace!("dstorage: BCPack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

/// The tables caipi ships with.
fn load_bcpack_tables() -> Result<Tables, String> {
    Tables::builtin().map_err(|e| format!("the built-in BCPack tables: {e}"))
}

/// A compressed request's source: borrowed from memory, or read from the
/// file.
/// Fills `out` (the source size) from the request's file or memory.
fn read_into(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    let _zone = caipi_tracy::zone!("dstorage: read");
    stats::timed(Phase::Read, || read_from(request, out))
}

fn read_from(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `out.len()` bytes until completion.
        out.copy_from_slice(unsafe { std::slice::from_raw_parts(request.source.cast(), out.len()) });
        return Ok(());
    }
    // SAFETY: a file object we created; `QueuedRequest` holds a reference on
    // it until the request finishes.
    let state = &unsafe { &*request.source.cast::<Instance<File>>() }.state;
    let reader = state.reader();
    let file = reader.as_ref().unwrap_or(&state.file);
    let read = read_whole(
        out,
        request.offset,
        resource_retry(),
        |buf, at| file.seek_read(buf, at),
        std::thread::sleep,
        std::time::Instant::now,
    )
    .map_err(|(_, hr)| hr);
    if let Some(reader) = reader {
        state.readers.lock().unwrap_or_else(|e| e.into_inner()).push(reader);
    }
    read
}

/// `CAIPI_DSTORAGE_RESOURCE_RETRY` (unset: on; `0`/`off`: a read fails at
/// its first error, as before): a file read refused for want of kernel
/// resources is split and retried ([`read_whole`]) instead of failing the
/// request, which stops the title.
fn resource_retry() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| retry_is_on(std::env::var("CAIPI_DSTORAGE_RESOURCE_RETRY").ok().as_deref()))
}

fn retry_is_on(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Win32 `ERROR_NO_SYSTEM_RESOURCES` (1450): the kernel's pool or the pages
/// to lock for a large or concurrent read ran short for a moment.
const ERROR_NO_SYSTEM_RESOURCES: i32 = 1450;
/// The smallest piece a refused read is split to: small enough for a
/// fragmented mapping, large enough to keep a read of MiBs to few calls.
const MIN_READ_CHUNK: usize = 64 << 10;
/// The waits before a refused read at [`MIN_READ_CHUNK`] or less is tried
/// again (260 ms in all).
const RESOURCE_RETRY_BACKOFFS: [std::time::Duration; 3] = [
    std::time::Duration::from_millis(10),
    std::time::Duration::from_millis(50),
    std::time::Duration::from_millis(200),
];
/// At most this long is spent on refused reads and waits in one read.
const RESOURCE_RETRY_DEADLINE: std::time::Duration = std::time::Duration::from_millis(500);
const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
/// Reads refused for want of system resources and tried again ([`read_whole`]), all runs.
static RESOURCE_RETRIES: AtomicU64 = AtomicU64::new(0);

/// Fills `out` from `offset` with `read`; on error, how much was read. A
/// failed request stops the title, so with `retry` a read refused with
/// [`ERROR_NO_SYSTEM_RESOURCES`] goes on from its first unread byte: one
/// above [`MIN_READ_CHUNK`] halves its piece, one at or below it waits
/// ([`RESOURCE_RETRY_BACKOFFS`]), all within [`RESOURCE_RETRY_DEADLINE`].
/// Any other error, an early end, an offset past
/// `u64` or a spent budget fails at once.
fn read_whole(
    out: &mut [u8],
    offset: u64,
    retry: bool,
    mut read: impl FnMut(&mut [u8], u64) -> std::io::Result<usize>,
    mut wait: impl FnMut(std::time::Duration),
    mut now: impl FnMut() -> std::time::Instant,
) -> Result<(), (usize, HRESULT)> {
    let mut done = 0usize;
    let mut piece = out.len();
    let mut backoffs = RESOURCE_RETRY_BACKOFFS.into_iter();
    let mut spent = std::time::Duration::ZERO;
    let mut retrying = false;
    let (mut splits, mut waits) = (0u32, 0u32);
    while done < out.len() {
        let Some(at) = u64::try_from(done).ok().and_then(|n| offset.checked_add(n)) else {
            return Err((done, END_OF_FILE));
        };
        let want = (out.len() - done).min(piece);
        let tried = retrying.then(&mut now);
        match read(&mut out[done..done + want], at) {
            Ok(0) => return Err((done, END_OF_FILE)),
            Ok(n) if n > want => return Err((done, E_FAIL)),
            Ok(n) => {
                done += n;
                retrying = false;
            }
            Err(error) => {
                if !retry || error.raw_os_error() != Some(ERROR_NO_SYSTEM_RESOURCES) {
                    return Err((done, from_win32(&error)));
                }
                if let Some(start) = tried {
                    spent = spent.saturating_add(now().saturating_duration_since(start));
                }
                if spent >= RESOURCE_RETRY_DEADLINE {
                    return Err((done, from_win32(&error)));
                }
                retrying = true;
                if RESOURCE_RETRIES.fetch_add(1, Ordering::Relaxed) == 0 {
                    tracing::info!(
                        offset,
                        bytes = out.len(),
                        "dstorage: the first file read Windows refused for want of system resources (1450); split \
                         and tried again (CAIPI_DSTORAGE_RESOURCE_RETRY)"
                    );
                }
                if want > MIN_READ_CHUNK {
                    piece = (want / 2).max(MIN_READ_CHUNK);
                    splits += 1;
                    continue;
                }
                let Some(delay) = backoffs.next() else {
                    return Err((done, from_win32(&error)));
                };
                let delay = delay.min(RESOURCE_RETRY_DEADLINE.saturating_sub(spent));
                let slept = now();
                wait(delay);
                spent = spent.saturating_add(now().saturating_duration_since(slept).max(delay));
                waits += 1;
            }
        }
    }
    if splits > 0 || waits > 0 {
        tracing::debug!(
            offset,
            bytes = out.len(),
            piece,
            splits,
            waits,
            "dstorage: a file read refused for want of system resources (1450) went through"
        );
    }
    Ok(())
}

/// Runs `fill` on the destination's first `len` bytes; `fill` returns how
/// many it produced. GPU-visible destinations are host memory like the
/// rest (GPU address = CPU address), so the address is written in place.
/// `into` is where the destination lies, asked at the request's enqueue
/// ([`Command::Read`]). One inside a mip handle's transient buffer
/// (`caipi_gpu::mips::read_into`) is the layer's own memory: written
/// there, with nothing announced. One that is a handle, or that runs past
/// such a buffer, is no memory to write: the request fails.
fn into_destination(
    request: &Request,
    into: Option<&Target>,
    len: usize,
    fill: impl FnOnce(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    let _zone = caipi_tracy::zone!("dstorage: into the destination");
    match into {
        Some(Target::Layer(Destination::Title)) => {}
        // (The native renderer draws from the title's memory itself: there is
        // no copy of it anywhere to be told of the write.)
        Some(Target::Layer(Destination::Buffer(_)) | Target::Native(Place::There | Place::Buffer(_))) => {
            // SAFETY: the buffer holds the request's `destination_size`
            // bytes, at least `len`, and the request's hold keeps them until
            // it has run.
            let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
            return fill(out).map(drop);
        }
        // (None: a page destination, which `execute` fails before.)
        Some(Target::Layer(Destination::Refused) | Target::Native(Place::Nowhere)) | None => return Err(E_INVALIDARG),
    }
    // Opens the guarded blocks. `fill` writes from user mode (a file read is
    // read beside first, see `execute`), so a block guarded again meanwhile
    // faults into the guard instead of failing the write.
    caipi_gpu::kernel_write_begins(request.destination as usize, len);
    // SAFETY: the title's destination holds `destination_size` bytes, at
    // least `len`, and nothing else writes it until completion.
    let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
    let done = fill(out);
    // The GPU side is told the bytes changed once they are in: `fill` reads
    // the file and decodes, and told before it a submission or a texture
    // drain that began meanwhile took the destination half written, with
    // nothing to tell it again. (After a failure too: part may be written.)
    caipi_gpu::kernel_wrote(request.destination as usize, len);
    done.map(drop)
}

/// Slots by the 2020 order, which the argument shapes at
/// the title's call sites match (0x18, 0x20, 0x30 and 0x40 are called).
/// Spare slots follow, as on the factory: a method a newer interface adds
/// logs its offset instead of jumping into whatever lies past the table.
static QUEUE_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (), // 0x18
    enqueue_status as *const (),  // 0x20
    missing::<5> as *const (),    // 0x28 (2020: fence signal)
    submit as *const (),          // 0x30
    missing::<7> as *const (),    // 0x38 (2020: cancel by tag)
    close as *const (),           // 0x40
    missing::<9> as *const (),    // 0x48 (2020: error event)
    missing::<10> as *const (),   // 0x50 (2020: error record)
    missing::<11> as *const (),   // 0x58 (2020: queue info)
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dstorage",
        dlls: &["xcrdapi.dll"],
        exports: vec![hle_export!(DStorageGetFactory)],
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    /// The queue's table has spare slots past the 2020 ones, each its own
    /// logging stub, so a newer method never jumps past the table.
    #[test]
    fn the_queue_table_has_room_after_its_last_method() {
        let table = &QUEUE_VTABLE.0;
        assert!(table.len() >= 16, "{} slots", table.len());
        let spares = &table[12..];
        assert!(spares.iter().all(|f| !f.is_null()));
        for (i, f) in spares.iter().enumerate() {
            assert!(!spares[..i].contains(f), "spare slot {} repeats", 12 + i);
        }
    }

    #[test]
    fn the_staging_gate_charges_plain_files_and_the_overlapping_decode_buffers() {
        let base = Request {
            options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 64 << 20,
            source: std::ptr::null(), offset: 0, source_size: 8 << 20, intermediate_size: 24 << 20,
            tag: 0, name: std::ptr::null(),
        };
        let size = |options| staging_bytes(&Request { options, ..base });
        assert_eq!(size(0) * 4, STAGING);
        assert_eq!(size(MEMORY_SOURCE), 0);
        assert_eq!(size(ZLIB), 8 << 20);
        assert_eq!(size(ZLIB | 2), STAGING);
        assert_eq!(size(MEMORY_SOURCE | ZLIB | 2), 24 << 20);
    }

    /// Workers reading one file at once each read through a handle of
    /// their own, which is kept for the next read.
    #[test]
    fn concurrent_reads_of_a_file_take_handles_of_their_own() {
        let path = std::env::temp_dir().join(format!("caipi-dstorage-readers-{}", std::process::id()));
        let bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let state = File {
            file: std::fs::File::open(&path).unwrap(),
            readers: Mutex::new(Vec::new()),
            no_readers: AtomicBool::new(false),
            id: None,
        };
        let (mut a, mut b) = (state.reader().unwrap(), state.reader().unwrap());
        let handles = [state.file.as_raw_handle(), a.as_raw_handle(), b.as_raw_handle()];
        assert!(handles[0] != handles[1] && handles[0] != handles[2] && handles[1] != handles[2]);
        // Each its own file object (a duplicated handle would share one, and
        // its reads would still wait for each other): positions are apart.
        use std::io::Seek;
        a.seek(std::io::SeekFrom::Start(9)).unwrap();
        assert_eq!(b.stream_position().unwrap(), 0);
        state.readers.lock().unwrap().extend([a, b]);

        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        let request = Request {
            options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 16,
            source: file.cast_const(), offset: 40, source_size: 16, intermediate_size: 0, tag: 0,
            name: std::ptr::null(),
        };
        let mut out = [0u8; 16];
        assert_eq!(read_from(&request, &mut out), Ok(()));
        assert_eq!(out[..], bytes[40..56]);
        let mut past = [0u8; 32];
        assert_eq!(read_from(&request, &mut past), Err(END_OF_FILE));
        // SAFETY: created above and not shared.
        assert_eq!(unsafe { &*file.cast::<Instance<File>>() }.state.readers.lock().unwrap().len(), 2);
        release::<File>(file.cast());
        std::fs::remove_file(&path).unwrap();
    }

    /// Only a drive known not to seek reads side by side: one that seeks,
    /// or one the host can't tell, keeps reading through its one handle.
    #[test]
    fn only_a_drive_known_not_to_seek_reads_side_by_side() {
        let path = std::env::temp_dir().join(format!("caipi-dstorage-seeks-{}", std::process::id()));
        let bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        for (seeks, side_by_side) in [(Some(false), true), (Some(true), false), (None, false)] {
            let state = File::new(std::fs::File::open(&path).unwrap(), seeks, None);
            assert_eq!(state.reader().is_some(), side_by_side, "{seeks:?}");
            let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
            let request = Request {
                options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 16,
                source: file.cast_const(), offset: 8, source_size: 16, intermediate_size: 0, tag: 0,
                name: std::ptr::null(),
            };
            let mut out = [0u8; 16];
            assert_eq!(read_from(&request, &mut out), Ok(()));
            assert_eq!(out[..], bytes[8..24]);
            // A reopened handle is kept for the next read; none is opened otherwise.
            // SAFETY: created above and not shared.
            let kept = unsafe { &*file.cast::<Instance<File>>() }.state.readers.lock().unwrap().len();
            assert_eq!(kept, usize::from(side_by_side), "{seeks:?}");
            release::<File>(file.cast());
        }

        // The real query, through `open_file`: the file starts the way
        // `File::new` says for whatever this drive answers.
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut raw = std::ptr::null_mut();
        assert_eq!(open_file(std::ptr::null(), wide.as_ptr(), std::ptr::null(), &mut raw), 0);
        // SAFETY: just created and not shared.
        let state = &unsafe { &*raw.cast::<Instance<File>>() }.state;
        assert_eq!(state.no_readers.load(Ordering::Relaxed), seek_penalty(&state.file) != Some(false));
        release::<File>(raw.cast());
        std::fs::remove_file(&path).unwrap();
    }

    /// A file the host refuses to reopen (here: held without sharing)
    /// stops trying and reads through its own handle, to the end and past.
    #[test]
    fn a_file_that_cannot_be_reopened_reads_through_its_own_handle() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = std::env::temp_dir().join(format!("caipi-dstorage-unshared-{}", std::process::id()));
        let bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let state = File {
            file: std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap(),
            readers: Mutex::new(Vec::new()),
            no_readers: AtomicBool::new(false),
            id: None,
        };
        assert!(state.reader().is_none());
        assert!(state.no_readers.load(Ordering::Relaxed));

        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        let request = |offset| Request {
            options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 16,
            source: file.cast_const(), offset, source_size: 16, intermediate_size: 0, tag: 0,
            name: std::ptr::null(),
        };
        for _ in 0..2 {
            let mut out = [0u8; 16];
            assert_eq!(read_from(&request(48), &mut out), Ok(()));
            assert_eq!(out[..], bytes[48..64]);
            assert_eq!(read_from(&request(56), &mut out), Err(END_OF_FILE));
        }
        // SAFETY: created above and not shared.
        assert!(unsafe { &*file.cast::<Instance<File>>() }.state.readers.lock().unwrap().is_empty());
        release::<File>(file.cast());
        std::fs::remove_file(&path).unwrap();
    }

    fn queue_for_test() -> *mut Instance<Queue> {
        let desc = QueueDesc { source_type: 0, capacity: 8, priority: 0, name: std::ptr::null(), unknown: 1 };
        let mut raw = std::ptr::null_mut();
        assert_eq!(create_queue(std::ptr::null(), &desc, std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    #[test]
    fn cancelling_a_queue_leaves_an_overlapping_running_read_protected() {
        let (a, b) = (queue_for_test(), queue_for_test());
        let mut bytes = [0u8; 96];
        let source = [1u8; 32];
        let at = bytes.as_ptr() as usize;
        let r = Request {
            options: MEMORY_SOURCE, destination: bytes.as_mut_ptr().cast(), _page_offset: 0, destination_size: 32,
            source: source.as_ptr().cast(), offset: 0, source_size: 32, intermediate_size: 0, tag: 0, name: std::ptr::null(),
        };
        enqueue_request(a, &r);
        enqueue_request(b, &r);
        enqueue_request(b, &Request { destination: bytes[64..].as_mut_ptr().cast(), ..r });
        assert!(destination_in_flight(at + 64, 32));

        let scheduler = scheduler().unwrap();
        let job = {
            let mut lanes = scheduler.lock();
            // SAFETY: the test holds its newly created queue until `release`.
            let id = unsafe { (*a).state.id };
            lanes.submit(id);
            assert!(lanes.destinations.meets(at, 32));
            let job = lanes.start().expect("the submitted read");
            assert_eq!(job.lane, id);
            job
        };
        close(b);
        assert!(!destination_in_flight(at + 64, 32));
        assert!(destination_in_flight(at + 31, 1));
        scheduler.lock().finish(&job, Err(E_INVALIDARG));
        assert!(!destination_in_flight(at, 32));
        release(a);
        release(b);
    }

    #[test]
    fn dstorage_workers_are_capped_by_installed_memory() {
        assert_eq!(dstorage_workers_for(Some(15), 16), 4);
        assert_eq!(dstorage_workers_for(Some(16), 16), 4);
        assert_eq!(dstorage_workers_for(Some(17), 16), 6);
        assert_eq!(dstorage_workers_for(Some(23), 16), 6);
        assert_eq!(dstorage_workers_for(Some(24), 16), 6);
        assert_eq!(dstorage_workers_for(Some(25), 16), 12);
        assert_eq!(dstorage_workers_for(Some(31), 24), 12);
        assert_eq!(dstorage_workers_for(Some(32), 16), 12);
        assert_eq!(dstorage_workers_for(Some(33), 32), 16);
        assert_eq!(dstorage_workers_for(Some(63), 32), 16);
        assert_eq!(dstorage_workers_for(Some(64), 32), 16);
        assert_eq!(dstorage_workers_for(Some(65), 32), 24);
        assert_eq!(dstorage_workers_for(Some(128), 32), 24);
        assert_eq!(dstorage_workers_for(None, 12), 8);
        assert_eq!(dstorage_workers_for(Some(32), 4), 4);
        assert_eq!(dstorage_workers_for(Some(16), 0), 1);
    }

    #[test]
    fn auto_dstorage_workers_are_half_the_processors_under_the_memory_cap() {
        // Unset and unreadable: as before.
        assert_eq!(dstorage_workers_asked(None, Some(31), 12), 12);
        assert_eq!(dstorage_workers_asked(Some("x"), Some(31), 12), 12);
        // A number: as asked, not capped by memory.
        assert_eq!(dstorage_workers_asked(Some(" 6 "), Some(15), 12), 6);
        assert_eq!(dstorage_workers_asked(Some("0"), Some(31), 12), 1);
        assert_eq!(dstorage_workers_asked(Some("99"), Some(31), 12), 64);
        // auto: half the processors, at least 2, under the memory cap.
        assert_eq!(dstorage_workers_asked(Some("auto"), Some(31), 12), 6);
        assert_eq!(dstorage_workers_asked(Some("AUTO"), Some(31), 8), 4);
        assert_eq!(dstorage_workers_asked(Some("auto"), Some(15), 12), 4);
        assert_eq!(dstorage_workers_asked(Some("auto"), Some(31), 16), 8);
        assert_eq!(dstorage_workers_asked(Some("auto"), Some(63), 48), 16);
        assert_eq!(dstorage_workers_asked(Some("auto"), Some(127), 64), 24);
        assert_eq!(dstorage_workers_asked(Some("auto"), Some(31), 2), 2);
        assert_eq!(dstorage_workers_asked(Some("auto"), None, 12), 6);
    }

    #[test]
    fn workers_stay_below_normal_unless_normal_is_asked_for() {
        assert!(!priority_normal(None));
        for below in ["", "below", "BELOW", "1", "on", "high", "above", "highest", "normalish"] {
            assert!(!priority_normal(Some(below)), "{below:?}");
        }
        for normal in ["normal", "NORMAL", " Normal ", "normal\r\n"] {
            assert!(priority_normal(Some(normal)), "{normal:?}");
        }
    }

    fn test_lanes(staging: u64) -> Lanes {
        Lanes {
            barrier_prio: false,
            barrier_overrides: 0,
            lanes: HashMap::new(),
            destinations: Default::default(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging,
            starved: false,
            blocked: None,
            clock: [0; 4],
            now: 0,
            lane_now: [0; 4],
        }
    }

    fn test_req(source_size: u32, options: u64) -> Request {
        Request {
            options,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: source_size,
            source: std::ptr::null(),
            offset: 0,
            source_size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    fn push_read(lanes: &mut Lanes, id: u64, source_size: u32) {
        lanes
            .lanes
            .get_mut(&id)
            .unwrap()
            .unsubmitted
            .push(Command::Read(QueuedRequest::new(test_req(source_size, 0)), None));
        lanes.submit(id);
    }

    /// A status entry after what lane `id` holds; the one returned names the
    /// same entry and keeps its array.
    fn push_status(lanes: &mut Lanes, id: u64) -> Status {
        let state = StatusArray::new(1, lanes.barrier_prio);
        assert!(state.begin(0));
        let array: Array = Instance::create(Object::new("dstorage status array", &STATUS_VTABLE), state).cast();
        add_ref_instance(array);
        let status = || Status { array, index: 0, submitted: Stamp::now() };
        lanes.lanes.get_mut(&id).unwrap().unsubmitted.push(Command::Status(status()));
        lanes.submit(id);
        status()
    }

    fn poll_at(status: &Status, us: u64) -> HRESULT {
        // SAFETY: `status` holds a reference on its array.
        unsafe { &*status.array }.state.result(0, || us)
    }

    /// Two real-time lanes: one read on lane 1, older than `reads` on lane 2
    /// with a status after them.
    fn realtime_barrier(reads: usize, enabled: bool) -> (Lanes, Status) {
        let mut lanes = test_lanes(STAGING);
        lanes.barrier_prio = enabled;
        for id in [1, 2] {
            lanes.lanes.insert(id, Lane::new(2, 128));
        }
        push_read(&mut lanes, 1, 32);
        for _ in 0..reads {
            push_read(&mut lanes, 2, 32);
        }
        let status = push_status(&mut lanes, 2);
        (lanes, status)
    }

    #[test]
    fn realtime_is_a_class_of_its_own_only_with_the_switch() {
        let mut lanes = test_lanes(STAGING);
        let classes = |lanes: &Lanes| [-9i8, -1, 0, 1, 2, 9].map(|p| Lane::new(lanes.priority(p), 8).class);
        assert_eq!(classes(&lanes), [0, 0, 1, 2, 2, 2]);
        lanes.barrier_prio = true;
        assert_eq!(classes(&lanes), [0, 0, 1, 2, 3, 3]);
    }

    #[test]
    fn realtime_fifo_drains_older_batch_before_newer_slots_and_serves_polled_sync_lane_immediately() {
        // 1. On, the older ring slot (lane 1) drains ahead of a newly
        //    arrived one (lane 2) even after lane 1 has read bytes.
        let mut lanes = test_lanes(1024);
        lanes.barrier_prio = true;
        for id in [1, 2, 3] {
            lanes.lanes.insert(id, Lane::new(2, 128));
        }
        for _ in 0..8 {
            push_read(&mut lanes, 1, 64);
        }
        let head_status = push_status(&mut lanes, 1);
        let first = lanes.start().unwrap();
        assert_eq!(first.lane, 1);
        lanes.finish(&first, Ok(()));
        push_read(&mut lanes, 2, 16);
        let second = lanes.start().unwrap();
        assert_eq!(second.lane, 1);
        lanes.finish(&second, Ok(()));

        // 2. A small polled lane (lane 3) wins at once even while the oldest
        //    lane (lane 1) is polled too.
        assert_eq!(poll_at(&head_status, 10_000), E_PENDING);
        push_read(&mut lanes, 3, 16);
        let sync_small = push_status(&mut lanes, 3);
        assert_eq!(poll_at(&sync_small, 10_000), E_PENDING);
        let escaped = lanes.start().unwrap();
        assert_eq!(escaped.lane, 3);
        assert_eq!(lanes.barrier_overrides, 1);
        lanes.finish(&escaped, Ok(()));

        // 3. A long polled lane wins three times; the fourth real-time start
        //    is the oldest read's (lane 1).
        for _ in 0..40 {
            push_read(&mut lanes, 3, 16);
        }
        let sync_large = push_status(&mut lanes, 3);
        assert_eq!(poll_at(&sync_large, 10_000), E_PENDING);
        lanes.barrier_overrides = 0;
        for expected in [3, 3, 3, 1] {
            let job = lanes.start().unwrap();
            assert_eq!(job.lane, expected);
            lanes.finish(&job, Ok(()));
        }
        assert_eq!(lanes.barrier_overrides, 0);

        // 4. Off, the lane that has read the fewest bytes goes first.
        let mut wrr = test_lanes(1024);
        for id in [1, 2] {
            wrr.lanes.insert(id, Lane::new(wrr.priority(2), 128));
        }
        for _ in 0..4 {
            push_read(&mut wrr, 1, 64);
        }
        let first = wrr.start().unwrap();
        assert_eq!(first.lane, 1);
        wrr.finish(&first, Ok(()));
        push_read(&mut wrr, 2, 16);
        let second = wrr.start().unwrap();
        assert_eq!(second.lane, 2);
        wrr.finish(&second, Ok(()));
    }

    #[test]
    fn polled_realtime_lanes_go_first_only_with_the_switch_and_a_poll() {
        for (enabled, polled, reads, expected) in
            [(false, true, 1, 1), (true, false, 1, 1), (true, true, 1, 2), (true, true, 40, 2)]
        {
            let (mut lanes, status) = realtime_barrier(reads, enabled);
            // This read is on the other side of the status.
            push_read(&mut lanes, 2, 32);
            assert_eq!(status.first_poll(), None);
            if polled {
                assert!(!is_complete(status.array, 0));
            }
            let job = lanes.start().unwrap();
            assert_eq!(job.lane, expected);
            assert_eq!(lanes.barrier_overrides, u8::from(expected == 2));
            lanes.finish(&job, Ok(()));
        }
        // Never ahead of a winner of another class.
        for class in 0..REALTIME {
            let (mut lanes, status) = realtime_barrier(1, true);
            lanes.lanes.get_mut(&1).unwrap().class = class;
            assert!(!is_complete(status.array, 0));
            assert_eq!(lanes.start().unwrap().lane, 1);
        }
    }

    #[test]
    fn barrier_overrides_keep_fair_turns_and_arrivals() {
        let (mut lanes, status) = realtime_barrier(8, true);
        assert_eq!(poll_at(&status, 20), E_PENDING);
        for expected in [2, 2, 2, 1] {
            let job = lanes.start().unwrap();
            assert_eq!(job.lane, expected);
            assert_eq!(lanes.lane_now[REALTIME], 0);
            lanes.finish(&job, Ok(()));
        }
        assert_eq!(lanes.lanes[&2].clock, 96);
        assert_eq!(lanes.clock[REALTIME], 128);
        assert_eq!(lanes.barrier_overrides, 0);
    }

    #[test]
    fn a_read_that_waited_for_staging_is_not_overtaken_by_a_polled_one() {
        let mut lanes = test_lanes(64);
        lanes.barrier_prio = true;
        for id in [1, 2, 3] {
            lanes.lanes.insert(id, Lane::new(2, 8));
        }
        push_read(&mut lanes, 2, 32);
        let hold = lanes.start().unwrap();
        push_read(&mut lanes, 1, 64);
        push_read(&mut lanes, 2, 16);
        push_read(&mut lanes, 3, 16);
        let status = push_status(&mut lanes, 3);
        assert!(!is_complete(status.array, 0));
        // Lane 1 does not fit: the oldest that does starts, not the polled one.
        let bypass = lanes.start().unwrap();
        assert_eq!(bypass.lane, 2);
        assert_eq!(lanes.barrier_overrides, 0);
        lanes.finish(&hold, Ok(()));
        lanes.finish(&bypass, Ok(()));
        // It fits now, and has waited long enough.
        assert_eq!(lanes.start().unwrap().lane, 1);
        assert_eq!(lanes.barrier_overrides, 0);
    }

    #[test]
    fn first_pending_poll_is_once_per_use_even_when_delayed_across_reuse() {
        let state = StatusArray::new(1, true);
        assert_eq!(state.result(0, || unreachable!()), S_OK);
        assert_eq!(state.result(1, || unreachable!()), E_INVALIDARG);
        assert!(!state.begin(1));
        assert!(state.begin(0));
        // Used again exactly between finding it pending and stamping it.
        let delayed = state.result(0, || {
            state.entries[0].store(S_OK, Ordering::Release);
            assert!(state.begin(0));
            10
        });
        assert_eq!(delayed, E_PENDING);
        assert_eq!(state.first_poll[0].load(Ordering::Relaxed) & 1, 1);
        assert_eq!(state.result(0, || 20), E_PENDING);
        assert_eq!(state.result(0, || unreachable!()), E_PENDING);
        assert_eq!(state.first_poll[0].load(Ordering::Relaxed), 20 << 1);
        state.entries[0].store(END_OF_FILE, Ordering::Release);
        assert_eq!(state.result(0, || unreachable!()), END_OF_FILE);
        let off = StatusArray::new(1, false);
        assert!(off.first_poll.is_empty());
        assert!(off.begin(0));
        assert_eq!(off.result(0, || unreachable!()), E_PENDING);
    }

    #[test]
    fn start_bypasses_head_of_line_blocking_across_lanes_and_allows_first_large_request() {
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 8));
        lanes.lanes.insert(2, Lane::new(0, 8));

        // First large request (> staging) is still allowed when staged == 0.
        push_read(&mut lanes, 1, 20 << 20);
        let mut large = lanes.start().expect("first large request allowed");
        assert_eq!(large.lane, 1);
        assert_eq!(lanes.staged, 20 << 20);
        lanes.release_staging(&mut large);
        assert_eq!(lanes.staged, 0);
        assert_eq!(large.staging, 0);
        lanes.finish(&large, Ok(()));
        assert_eq!(lanes.staged, 0);

        // Hold 10 MiB in flight; high-priority lane 1 wants 12 MiB (doesn't fit),
        // normal-priority lane 2 wants 4 MiB (fits) -> lane 2 starts instead of HoL blocking.
        push_read(&mut lanes, 2, 10 << 20);
        let hold = lanes.start().expect("10 MiB request fits");
        assert_eq!(lanes.staged, 10 << 20);

        push_read(&mut lanes, 1, 12 << 20);
        push_read(&mut lanes, 2, 4 << 20);

        let small = lanes.start().expect("smaller lane 2 request bypasses HoL");
        assert_eq!(small.lane, 2);
        assert_eq!(lanes.staged, 14 << 20);
        assert!(!lanes.starved);

        // Now only lane 1's 12 MiB remains and doesn't fit -> starved.
        assert!(lanes.start().is_none());
        assert!(lanes.starved);

        lanes.finish(&hold, Ok(()));
        lanes.finish(&small, Ok(()));
        assert_eq!(lanes.staged, 0);
        let now_fits = lanes.start().expect("lane 1 fits once staging freed");
        assert_eq!(now_fits.lane, 1);
        lanes.finish(&now_fits, Ok(()));
    }

    #[test]
    fn submit_counts_the_reads_it_makes_startable() {
        let mut lanes = test_lanes(32 << 20);
        lanes.lanes.insert(1, Lane::new(0, 64));
        assert_eq!(lanes.submit(1), 0, "nothing enqueued");
        assert_eq!(lanes.submit(7), 0, "no such queue");
        for _ in 0..3 {
            lanes.lanes.get_mut(&1).unwrap().unsubmitted.push(Command::Read(QueuedRequest::new(test_req(1 << 10, 0)), None));
        }
        assert_eq!(lanes.submit(1), 3);
        assert_eq!(lanes.submit(1), 0, "submitted already");
        assert_eq!(lanes.lanes[&1].reads.len(), 3);
    }

    #[test]
    fn wake_one_wakes_a_worker_per_read_at_least_one_at_most_the_pool() {
        assert_eq!(wakes(0), 1);
        assert_eq!(wakes(1), 1);
        assert_eq!(wakes(5), 5);
        assert_eq!(wakes(4095), 64);
    }

    /// Workers that sleep as [`work`]'s do, on reads a submission wakes one
    /// each for ([`wake`] with `one`), with a staging buffer that holds two
    /// reads at once: every read is run, none waits on a wake that never
    /// came.
    #[test]
    fn one_wake_per_read_leaves_no_read_unrun() {
        use std::sync::atomic::AtomicUsize;
        const WORKERS: usize = 4;
        const ROUNDS: usize = 200;
        let scheduler: &'static Scheduler = Box::leak(Box::new(Scheduler {
            lanes: Mutex::new(test_lanes(8 << 20)),
            work: Condvar::new(),
            finished: Condvar::new(),
        }));
        scheduler.lock().lanes.insert(1, Lane::new(0, 4096));
        static RUN: AtomicUsize = AtomicUsize::new(0);
        static STOP: AtomicBool = AtomicBool::new(false);
        let workers: Vec<_> = (0..WORKERS)
            .map(|_| {
                std::thread::spawn(move || {
                    let mut lanes = scheduler.lock();
                    loop {
                        if STOP.load(Ordering::Acquire) {
                            return;
                        }
                        let Some(job) = lanes.start() else {
                            lanes = scheduler.work.wait(lanes).unwrap_or_else(|e| e.into_inner());
                            continue;
                        };
                        drop(lanes);
                        std::thread::yield_now();
                        lanes = scheduler.lock();
                        lanes.finish(&job, Ok(()));
                        if std::mem::take(&mut lanes.starved) {
                            scheduler.work.notify_all();
                        }
                        RUN.fetch_add(1, Ordering::AcqRel);
                    }
                })
            })
            .collect();
        let mut sent = 0;
        for round in 0..ROUNDS {
            let reads = {
                let mut lanes = scheduler.lock();
                let lane = lanes.lanes.get_mut(&1).unwrap();
                for _ in 0..1 + round % 5 {
                    lane.unsubmitted.push(Command::Read(QueuedRequest::new(test_req(3 << 20, 0)), None));
                    sent += 1;
                }
                lanes.submit(1)
            };
            wake(scheduler, reads, true);
            if round % 7 == 0 {
                std::thread::yield_now();
            }
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while RUN.load(Ordering::Acquire) < sent && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let run = RUN.load(Ordering::Acquire);
        STOP.store(true, Ordering::Release);
        {
            let _lanes = scheduler.lock();
            scheduler.work.notify_all();
        }
        for w in workers {
            w.join().unwrap();
        }
        assert_eq!(run, sent, "reads left unrun with every worker asleep");
        assert!(scheduler.lock().lanes[&1].reads.is_empty());
    }

    #[test]
    fn start_prevents_hol_starvation_under_sustained_small_requests() {
        // 1. Sustained stream of small requests while a holding job keeps staging > 0.
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 32));
        lanes.lanes.insert(2, Lane::new(0, 64));

        push_read(&mut lanes, 2, 10 << 20);
        let hold = lanes.start().expect("10 MiB hold starts");
        assert_eq!(lanes.staged, 10 << 20);

        push_read(&mut lanes, 1, 12 << 20);
        for _ in 0..8 {
            push_read(&mut lanes, 2, 2 << 20);
        }

        let mut bypasses = 0usize;
        for _ in 0..(MAX_HOL_BYPASS + 4) {
            if let Some(job) = lanes.start() {
                assert_eq!(job.lane, 2, "only small fitting requests may bypass hold");
                bypasses += 1;
                lanes.finish(&job, Ok(()));
                push_read(&mut lanes, 2, 2 << 20);
            } else {
                assert!(lanes.starved);
                break;
            }
        }
        assert_eq!(bypasses, MAX_HOL_BYPASS);

        lanes.finish(&hold, Ok(()));
        assert_eq!(lanes.staged, 0);
        let large = lanes
            .start()
            .expect("blocked large winner starts immediately after drain");
        assert_eq!(large.lane, 1);
        assert_eq!(large.staging, 12 << 20);
        lanes.finish(&large, Ok(()));

        // 2. Partial drain where hold finishes while a 6 MiB bypass stays in flight:
        //    subsequent 6 MiB requests cannot keep staged >= 6 MiB forever.
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 32));
        lanes.lanes.insert(2, Lane::new(0, 64));

        push_read(&mut lanes, 2, 8 << 20);
        let hold = lanes.start().expect("8 MiB hold starts");
        push_read(&mut lanes, 1, 12 << 20);
        push_read(&mut lanes, 2, 6 << 20);
        push_read(&mut lanes, 2, 6 << 20);

        let mut in_flight = lanes.start().expect("first 6 MiB bypasses hold");
        assert_eq!(in_flight.lane, 2);
        lanes.finish(&hold, Ok(()));
        assert_eq!(lanes.staged, 6 << 20);

        let mut total_bypasses = 1usize;
        for _ in 0..MAX_HOL_BYPASS {
            push_read(&mut lanes, 2, 6 << 20);
            if let Some(next) = lanes.start() {
                assert_eq!(next.lane, 2);
                total_bypasses += 1;
                lanes.finish(&in_flight, Ok(()));
                in_flight = next;
            } else {
                assert!(lanes.starved);
                break;
            }
        }
        assert_eq!(total_bypasses, MAX_HOL_BYPASS);
        assert!(lanes.start().is_none());
        assert!(lanes.starved);

        lanes.finish(&in_flight, Ok(()));
        assert_eq!(lanes.staged, 0);
        let large = lanes
            .start()
            .expect("12 MiB winner starts once remaining bypass drains");
        assert_eq!(large.lane, 1);
        lanes.finish(&large, Ok(()));

        // 3. Oversized winner (> staging) still starts at staged == 0 even with small stream.
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 32));
        lanes.lanes.insert(2, Lane::new(0, 64));

        push_read(&mut lanes, 2, 10 << 20);
        let hold = lanes.start().expect("10 MiB hold starts");
        push_read(&mut lanes, 1, 20 << 20);
        for _ in 0..8 {
            push_read(&mut lanes, 2, 2 << 20);
        }

        for _ in 0..MAX_HOL_BYPASS {
            let job = lanes.start().expect("bypass within budget");
            assert_eq!(job.lane, 2);
            lanes.finish(&job, Ok(()));
            push_read(&mut lanes, 2, 2 << 20);
        }
        assert!(lanes.start().is_none());
        assert!(lanes.starved);

        lanes.finish(&hold, Ok(()));
        assert_eq!(lanes.staged, 0);
        let oversized = lanes
            .start()
            .expect("oversized request starts when staged == 0");
        assert_eq!(oversized.lane, 1);
        assert_eq!(lanes.staged, 20 << 20);
        lanes.finish(&oversized, Ok(()));

        let resumed = lanes
            .start()
            .expect("small stream resumes once oversized finishes");
        assert_eq!(resumed.lane, 2);
        lanes.finish(&resumed, Ok(()));
    }

    fn mip_handle_with_buffer(len: u64) -> (u64, *mut u8) {
        let handle = caipi_gpu::mips::hand_out(&caipi_gpu::mips::Range {
            kind: caipi_gpu::mips::Kind::Whole,
            texinfo: 0x1000,
            class: 0,
            desc: [0; 14],
            first: 0,
            size: len,
            cpu_read: true,
            shifted: false,
            content: None,
        });
        let ptr = caipi_gpu::mips::read_into(handle, 0, len);
        caipi_gpu::mips::issued(handle);
        assert!(caipi_gpu::mips::reads_pending(handle));
        assert!(matches!(
            caipi_gpu::mips::destination(ptr as usize, len as usize),
            Destination::Buffer(_)
        ));
        (handle, ptr)
    }

    #[test]
    fn close_lane_releases_unsubmitted_mip_destinations() {
        let q = queue_for_test();
        let (handle, ptr) = mip_handle_with_buffer(64);
        let req = Request {
            options: MEMORY_SOURCE,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: std::ptr::null(),
            offset: 0,
            source_size: 64,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue_request(q, &req);
        close(q);

        assert!(
            !caipi_gpu::mips::reads_pending(handle),
            "closing a queue with an unsubmitted mip read must land it failed"
        );
        assert!(
            matches!(caipi_gpu::mips::destination(ptr as usize, 64), Destination::Title),
            "transient mip buffer must be removed after unsubmitted read is dropped"
        );
        caipi_gpu::mips::release(handle);
        release(q);
    }

    #[test]
    fn close_lane_releases_submitted_unstarted_mip_destinations() {
        let q = queue_for_test();
        let (handle, ptr) = mip_handle_with_buffer(64);
        let scheduler = scheduler().unwrap();

        // Reserve 1 byte of staging while submitting a read whose staging size
        // equals `lanes.staging`, so workers cannot start it before `close(q)`
        // drains `lane.reads` (without blocking other tests' 0-staging reads).
        let source_size = {
            let mut lanes = scheduler.lock();
            lanes.staged += 1;
            u32::try_from(lanes.staging.max(1)).unwrap_or(u32::MAX)
        };

        let req = Request {
            options: 0,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: std::ptr::null(),
            offset: 0,
            source_size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue_request(q, &req);
        {
            let mut lanes = scheduler.lock();
            // SAFETY: test holds `q` until `release(q)`.
            let q_id = unsafe { (*q).state.id };
            lanes.submit(q_id);
            assert_eq!(lanes.lanes[&q_id].reads.len(), 1);
        }

        close(q);
        {
            let mut lanes = scheduler.lock();
            lanes.staged -= 1;
            scheduler.work.notify_all();
        }

        assert!(
            !caipi_gpu::mips::reads_pending(handle),
            "closing a queue with a submitted unstarted mip read must land it failed"
        );
        assert!(
            matches!(caipi_gpu::mips::destination(ptr as usize, 64), Destination::Title),
            "transient mip buffer must be removed after queued read is dropped"
        );
        caipi_gpu::mips::release(handle);
        release(q);
    }

    #[test]
    fn enqueue_on_closed_queue_releases_mip_destination() {
        let q = queue_for_test();
        close(q);

        let (handle, ptr) = mip_handle_with_buffer(64);
        let req = Request {
            options: MEMORY_SOURCE,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: std::ptr::null(),
            offset: 0,
            source_size: 64,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue_request(q, &req);

        assert!(
            !caipi_gpu::mips::reads_pending(handle),
            "enqueueing onto an already-closed queue must land the mip destination failed"
        );
        assert!(
            matches!(caipi_gpu::mips::destination(ptr as usize, 64), Destination::Title),
            "transient mip buffer must be removed when enqueue drops a read on a closed queue"
        );
        caipi_gpu::mips::release(handle);
        release(q);
    }

    fn status_array_for_test(count: u32) -> Array {
        let mut raw = std::ptr::null_mut();
        assert_eq!(create_status_array(std::ptr::null(), count, std::ptr::null(), std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    fn open_file_for_test(path: &std::path::Path) -> *mut Instance<File> {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut raw = std::ptr::null_mut();
        assert_eq!(open_file(std::ptr::null(), wide.as_ptr(), std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    #[test]
    fn file_read_completes_after_title_releases_file_handle() {
        let path = std::env::temp_dir().join(format!("caipi-dstorage-file-addref-{}", std::process::id()));
        let expected: Vec<u8> = (0..64u8).map(|b| b.wrapping_mul(3).wrapping_add(7)).collect();
        std::fs::write(&path, &expected).unwrap();

        let file = open_file_for_test(&path);
        // SAFETY: newly created file with refcount 1.
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 1);

        let q = queue_for_test();
        let array = status_array_for_test(1);
        let mut out = [0u8; 32];
        let req = Request {
            options: 0,
            destination: out.as_mut_ptr().cast(),
            _page_offset: 0,
            destination_size: out.len() as u32,
            source: file.cast(),
            offset: 16,
            source_size: out.len() as u32,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue_request(q, &req);
        // SAFETY: queue now holds a second reference on `file`.
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 2);

        // Title drops its own reference immediately after enqueueing, before Submit.
        assert_eq!(release::<File>(file), 1);

        enqueue_status(q, array, 0);
        submit(q);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !is_complete(array, 0) {
            assert!(std::time::Instant::now() < deadline, "file read did not complete in time");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        assert_eq!(status_result(array, 0), S_OK);
        assert_eq!(&out[..], &expected[16..48]);
        // `open_file` opens without `FILE_SHARE_DELETE`; immediate removal proves
        // the worker released the last `IDStorageFile` reference and closed its
        // OS handles before publishing status completion.
        std::fs::remove_file(&path).unwrap();

        release(array);
        release(q);
    }

    #[test]
    fn closing_queue_and_closed_enqueue_release_file_reference() {
        let path = std::env::temp_dir().join(format!("caipi-dstorage-file-close-{}", std::process::id()));
        std::fs::write(&path, [0x5Au8; 64]).unwrap();
        let file = open_file_for_test(&path);

        let make_req = |options: u64, source_size: u32| Request {
            options,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: source_size,
            source: file.cast(),
            offset: 0,
            source_size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };

        // 1. Unsubmitted file read dropped by `close(q)` releases its reference.
        let q1 = queue_for_test();
        enqueue_request(q1, &make_req(0, 16));
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 2);
        close(q1);
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 1);
        release(q1);

        // 2. Submitted-but-unstarted file read dropped by `close(q)` releases its reference.
        let q2 = queue_for_test();
        let scheduler = scheduler().unwrap();
        let source_size = {
            let mut lanes = scheduler.lock();
            lanes.staged += 1;
            u32::try_from(lanes.staging.max(1)).unwrap_or(u32::MAX)
        };
        enqueue_request(q2, &make_req(0, source_size));
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 2);
        {
            let mut lanes = scheduler.lock();
            // SAFETY: test holds `q2` until `release(q2)`.
            let q_id = unsafe { (*q2).state.id };
            lanes.submit(q_id);
            assert_eq!(lanes.lanes[&q_id].reads.len(), 1);
        }
        close(q2);
        {
            let mut lanes = scheduler.lock();
            lanes.staged -= 1;
            scheduler.work.notify_all();
        }
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 1);
        release(q2);

        // 3. Enqueueing onto an already-closed queue releases its reference immediately.
        let q3 = queue_for_test();
        close(q3);
        enqueue_request(q3, &make_req(0, 16));
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 1);

        // 4. Memory-source and unsupported-option requests do not touch `file`'s refcount.
        let q4 = queue_for_test();
        enqueue_request(q4, &make_req(MEMORY_SOURCE, 16));
        enqueue_request(q4, &make_req(PAGE_DESTINATION, 16));
        enqueue_request(q4, &make_req(1 << 23, 16));
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 1);
        close(q4);
        release(q3);
        release(q4);

        assert_eq!(release::<File>(file), 0);
        std::fs::remove_file(&path).unwrap();
    }
}

/// How many decoded textures are in `dir` for this version; `None` when they are another one's. It changes nothing there.
pub fn entries_that_fit(dir: &std::path::Path) -> Option<u64> {
    store::entries_that_fit(dir)
}

/// Pre-decodes all BCPack chunks from `.ttpf` archives into `<cache_dir>\dstorage`.
pub fn prewarm_cache(game_dir: &std::path::Path, cache_dir: &std::path::Path, jobs: Option<usize>) -> std::io::Result<()> {
    store::prewarm(game_dir, cache_dir, jobs)
}

#[cfg(test)]
mod inflate_tests {
    use super::*;

    const BOTH: [Inflater; 2] = [Inflater::ZlibRs, Inflater::Libdeflate];

    fn adler32(bytes: &[u8]) -> u32 {
        let (mut a, mut b) = (1u32, 0u32);
        for &x in bytes {
            a = (a + u32::from(x)) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }

    /// `data` (at most 64 KiB) as a zlib stream of one stored block.
    fn stored(data: &[u8]) -> Vec<u8> {
        let len = u16::try_from(data.len()).unwrap();
        let mut s = vec![0x78, 0x01, 0x01];
        s.extend_from_slice(&len.to_le_bytes());
        s.extend_from_slice(&(!len).to_le_bytes());
        s.extend_from_slice(data);
        s.extend_from_slice(&adler32(data).to_be_bytes());
        s
    }

    /// `data` compressed by libdeflate's default level.
    fn compressed(data: &[u8]) -> Vec<u8> {
        let mut c = libdeflater::Compressor::new(libdeflater::CompressionLvl::default());
        let mut out = vec![0; c.zlib_compress_bound(data.len())];
        let n = c.zlib_compress(data, &mut out).unwrap();
        out.truncate(n);
        out
    }

    /// Repeats and noise: long matches, literals and several blocks.
    fn sample(len: usize) -> Vec<u8> {
        let mut x = 0x2545_f491u32;
        (0..len)
            .map(|i| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                if i % 3000 < 2000 { (i % 251) as u8 } else { x as u8 }
            })
            .collect()
    }

    /// Both libraries' result for `stream` into `room` bytes (prefilled
    /// with 0xcc), which must agree, as must the bytes they wrote; then
    /// zlib-rs's destination and libdeflate's.
    fn both(stream: &[u8], room: usize) -> (Result<usize, HRESULT>, Vec<u8>, Vec<u8>) {
        let [(zlib_result, zlib_out), (deflate_result, deflate_out)] = BOTH.map(|library| {
            let mut out = vec![0xcc; room];
            (inflate_with(library, stream, &mut out), out)
        });
        let what = format!("{} bytes into {room}", stream.len());
        assert_eq!(zlib_result, deflate_result, "{what}");
        if let Ok(n) = zlib_result {
            assert!(zlib_out[..n] == deflate_out[..n], "{what}: the bytes differ");
        }
        (zlib_result, zlib_out, deflate_out)
    }

    #[test]
    fn both_libraries_inflate_and_refuse_the_same_streams() {
        for data in [sample(60_000), sample(1 << 20), vec![7; 300_000]] {
            let mut streams = vec![compressed(&data)];
            if data.len() <= 0xffff {
                streams.push(stored(&data));
            }
            for stream in &streams {
                let len = data.len();
                // Exact fit.
                let (result, out, _) = both(stream, len);
                assert_eq!(result, Ok(len));
                assert!(out == data);
                // Ends short of the destination: both may write bytes of
                // their match copies past the end (`note_short_stream`),
                // but no more than 300.
                let (result, out, deflate_out) = both(stream, len + 1000);
                assert_eq!(result, Ok(len));
                assert!(out[..len] == data[..]);
                for out in [out, deflate_out] {
                    assert!(out[len + 300..].iter().all(|&b| b == 0xcc));
                }
                // Bytes after the stream are left unread.
                let mut trailing = stream.clone();
                trailing.extend_from_slice(&[1, 2, 3, 4, 5]);
                assert_eq!(both(&trailing, len).0, Ok(len));
                // Destination too small.
                assert_eq!(both(stream, len - 1).0, Err(INVALID_DATA));
                // Bad Adler-32.
                let mut bad = stream.clone();
                *bad.last_mut().unwrap() ^= 1;
                assert_eq!(both(&bad, len).0, Err(INVALID_DATA));
                // The stream stops short.
                assert_eq!(both(&stream[..stream.len() - 9], len).0, Err(INVALID_DATA));
                // Not a zlib header.
                let mut header = stream.clone();
                header[1] ^= 0x20;
                assert_eq!(both(&header, len).0, Err(INVALID_DATA));
            }
        }
        // An empty stream fits an empty destination; one byte does not.
        assert_eq!(both(&stored(&[]), 0).0, Ok(0));
        assert_eq!(both(&compressed(&[]), 0).0, Ok(0));
        assert_eq!(both(&stored(&[9]), 0).0, Err(INVALID_DATA));
        assert_eq!(both(&stored(&[9]), 1), (Ok(1), vec![9], vec![9]));
        assert_eq!(both(&[], 16).0, Err(INVALID_DATA));
    }

    #[test]
    fn zlib_rs_inflates_unless_libdeflate_is_asked_for() {
        assert_eq!(inflater_asked(None), Inflater::ZlibRs);
        for value in ["", "zlib-rs", "zlib", "1", "on", "libdeflate2"] {
            assert_eq!(inflater_asked(Some(value)), Inflater::ZlibRs, "{value:?}");
        }
        for value in ["libdeflate", " LibDeflate ", "LIBDEFLATE"] {
            assert_eq!(inflater_asked(Some(value)), Inflater::Libdeflate, "{value:?}");
        }
    }
}

#[cfg(test)]
mod resource_retry_tests {
    use super::*;

    const NO_SYSTEM_RESOURCES_HR: HRESULT = 0x8007_05AA_u32 as i32;

    fn refused() -> std::io::Error {
        std::io::Error::from_raw_os_error(ERROR_NO_SYSTEM_RESOURCES)
    }

    fn pattern_byte(at: u64) -> u8 {
        (at.wrapping_mul(31) ^ (at >> 8)) as u8
    }

    /// [`read_whole`] with retries on and a clock that moves only by its
    /// waits and by `took` per read; the result and the waits.
    fn read_with_clock(
        out: &mut [u8],
        offset: u64,
        took: std::time::Duration,
        mut read: impl FnMut(&mut [u8], u64) -> std::io::Result<usize>,
    ) -> (Result<(), (usize, HRESULT)>, Vec<std::time::Duration>) {
        let clock = std::cell::Cell::new(std::time::Instant::now());
        let mut waits = Vec::new();
        let result = read_whole(
            out,
            offset,
            true,
            |buf, at| {
                clock.set(clock.get() + took);
                read(buf, at)
            },
            |d| {
                waits.push(d);
                clock.set(clock.get() + d);
            },
            || clock.get(),
        );
        (result, waits)
    }

    #[test]
    fn should_read_the_resource_retry_switch() {
        assert!(retry_is_on(None));
        assert!(retry_is_on(Some("1")));
        assert!(!retry_is_on(Some(" Off ")));
        assert!(!retry_is_on(Some("0")));
    }

    /// A refused small read waits and goes on from its first unread byte.
    #[test]
    fn transient_no_system_resources_retries_and_resumes_at_unread_offset() {
        let run = |refusals: std::ops::Range<usize>, out: &mut [u8]| {
            let (mut calls, mut retried_at) = (0, Vec::new());
            let (result, waits) = read_with_clock(out, 40, std::time::Duration::ZERO, |buf, at| {
                calls += 1;
                if refusals.contains(&(calls - 1)) {
                    retried_at.push(at);
                    return Err(refused());
                }
                buf[..2].copy_from_slice(&[at as u8, at.wrapping_add(1) as u8]);
                Ok(2)
            });
            (result, calls, retried_at, waits)
        };
        let mut clean = [0u8; 6];
        assert_eq!(run(0..0, &mut clean), (Ok(()), 3, Vec::new(), Vec::new()));
        assert_eq!(clean, [40, 41, 42, 43, 44, 45]);
        let mut recovered = [0u8; 6];
        assert_eq!(run(1..4, &mut recovered), (Ok(()), 6, vec![42, 42, 42], RESOURCE_RETRY_BACKOFFS.to_vec()));
        assert_eq!(recovered, [40, 41, 42, 43, 44, 45]);
        assert_eq!(run(0..0, &mut []), (Ok(()), 0, Vec::new(), Vec::new()));
    }

    /// A refused large read halves its piece, without waiting, and every
    /// byte lands at its offset, after a short read and an uneven rest too.
    #[test]
    fn large_no_system_resources_splits_chunk_size_and_preserves_offsets() {
        let fill = |buf: &mut [u8], at: u64| {
            for (i, byte) in buf.iter_mut().enumerate() {
                *byte = pattern_byte(at + i as u64);
            }
        };
        let mut out = vec![0u8; 512 << 10];
        let mut calls = Vec::new();
        let (result, waits) = read_with_clock(&mut out, 0x10_0000, std::time::Duration::ZERO, |buf, at| {
            calls.push((at, buf.len()));
            if buf.len() > (128 << 10) {
                return Err(refused());
            }
            fill(buf, at);
            Ok(buf.len())
        });
        assert_eq!((result, waits), (Ok(()), Vec::new()));
        let pieces = [(0x10_0000, 512 << 10), (0x10_0000, 256 << 10), (0x10_0000, 128 << 10)];
        let rest = [(0x12_0000, 128 << 10), (0x14_0000, 128 << 10), (0x16_0000, 128 << 10)];
        assert_eq!(calls, [pieces, rest].concat());
        assert!(out.iter().enumerate().all(|(i, &b)| b == pattern_byte(0x10_0000 + i as u64)));

        let mut out = vec![0u8; 204_837];
        let mut calls = Vec::new();
        let (result, waits) = read_with_clock(&mut out, 777, std::time::Duration::ZERO, |buf, at| {
            calls.push((at, buf.len()));
            match calls.len() {
                1 => {
                    fill(&mut buf[..30_000], at);
                    Ok(30_000)
                }
                2..=4 => Err(refused()),
                _ => {
                    fill(buf, at);
                    Ok(buf.len())
                }
            }
        });
        assert_eq!((result, waits), (Ok(()), vec![std::time::Duration::from_millis(10)]));
        assert_eq!(
            calls,
            [
                (777, 204_837),
                (30_777, 174_837),
                (30_777, 87_418),
                (30_777, MIN_READ_CHUNK),
                (30_777, MIN_READ_CHUNK),
                (96_313, MIN_READ_CHUNK),
                (161_849, 43_765),
            ]
        );
        assert!(out.iter().enumerate().all(|(i, &b)| b == pattern_byte(777 + i as u64)));
    }

    /// A read refused for good fails after its waits, or at the deadline.
    #[test]
    fn persistent_no_system_resources_fails_closed_on_attempt_and_deadline_bounds() {
        let zero = std::time::Duration::ZERO;
        let mut calls = 0;
        let (result, waits) = read_with_clock(&mut [0u8; 16], 0, zero, |_, _| {
            calls += 1;
            Err(refused())
        });
        assert_eq!((result, calls), (Err((0, NO_SYSTEM_RESOURCES_HR)), 4));
        assert_eq!(waits, RESOURCE_RETRY_BACKOFFS);

        let mut lengths = Vec::new();
        let (result, waits) = read_with_clock(&mut vec![0u8; 256 << 10], 0, zero, |buf, _| {
            lengths.push(buf.len());
            Err(refused())
        });
        assert_eq!(result, Err((0, NO_SYSTEM_RESOURCES_HR)));
        assert_eq!(lengths, [256 << 10, 128 << 10, MIN_READ_CHUNK, MIN_READ_CHUNK, MIN_READ_CHUNK, MIN_READ_CHUNK]);
        assert_eq!(waits, RESOURCE_RETRY_BACKOFFS);

        let mut calls = 0;
        let slow = std::time::Duration::from_millis(200);
        let (result, waits) = read_with_clock(&mut vec![0u8; 256 << 10], 0, slow, |_, _| {
            calls += 1;
            Err(refused())
        });
        assert_eq!((result, calls), (Err((0, NO_SYSTEM_RESOURCES_HR)), 4));
        assert_eq!(waits, [std::time::Duration::from_millis(10)]);
    }

    /// Any other error, an early end, an offset past `u64` and a read that
    /// says it read more than asked fail at once; with the switch off, so
    /// does a refused read, as before.
    #[test]
    fn other_errors_and_eof_fail_immediately_without_retry_or_split() {
        let zero = std::time::Duration::ZERO;
        let mut out = vec![0u8; 256 << 10];
        let mut calls = 0;
        let (result, waits) = read_with_clock(&mut out, 10, zero, |buf, at| {
            calls += 1;
            if calls == 1 {
                buf[..2].copy_from_slice(&[at as u8, (at + 1) as u8]);
                return Ok(2);
            }
            Err(std::io::Error::from_raw_os_error(5))
        });
        assert_eq!((result, calls, waits), (Err((2, 0x8007_0005_u32 as i32)), 2, Vec::new()));
        assert_eq!(out[..2], [10, 11]);

        let mut calls = 0;
        let (result, waits) = read_with_clock(&mut vec![0u8; 256 << 10], 0, zero, |_, _| {
            calls += 1;
            Err(if calls == 1 { refused() } else { std::io::Error::from_raw_os_error(23) })
        });
        assert_eq!((result, calls, waits), (Err((0, 0x8007_0017_u32 as i32)), 2, Vec::new()));

        let synthetic = read_with_clock(&mut [0u8; 4], 0, zero, |_, _| Err(std::io::Error::other("synthetic")));
        assert_eq!(synthetic, (Err((0, E_INVALIDARG)), Vec::new()));
        assert_eq!(read_with_clock(&mut [0u8; 4], 0, zero, |_, _| Ok(0)), (Err((0, END_OF_FILE)), Vec::new()));
        let past = read_with_clock(&mut [0u8; 8], u64::MAX - 3, zero, |_, _| Ok(4));
        assert_eq!(past, (Err((4, END_OF_FILE)), Vec::new()));
        let more = read_with_clock(&mut [0u8; 8], 0, zero, |buf, _| Ok(buf.len() + 1));
        assert_eq!(more, (Err((0, E_FAIL)), Vec::new()));

        let mut calls = 0;
        let off = read_whole(
            &mut [0u8; 16],
            0,
            false,
            |_, _| {
                calls += 1;
                Err(refused())
            },
            |_| panic!("no wait with the switch off"),
            std::time::Instant::now,
        );
        assert_eq!((off, calls), (Err((0, NO_SYSTEM_RESOURCES_HR)), 1));
    }
}
