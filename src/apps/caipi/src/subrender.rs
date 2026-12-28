//! More recording threads than the title's build has: eight, or what
//! `CAIPI_SUBRENDER_WORKERS` asks (6 to 8; 5 leaves the title as it is;
//! `auto` half the logical processors, 5 to 8).
//!
//! The title records its parallel render phases on five threads, a count
//! compiled into it: its per-thread data are static arrays of five (by the
//! index byte in the thread's TLS block) or six (by index + flag, the
//! render thread first), addressed from some four thousand instructions,
//! and a setter called off those threads changes all six elements with
//! code written out six times. What is done about each, before the title
//! runs (the arrays first, the count last):
//!
//! 1. Every such array is moved to memory near the image with room behind
//!    it, and every instruction that addresses it is aimed there
//!    (`caipi_loader::move_data`, which finds them itself and refuses on
//!    a count the build's table does not give). The first elements stay as
//!    they are laid out, so the title's code for its own five is unchanged.
//! 2. An added thread gets an index byte the build never used
//!    (`caipi_game::subrender`, `added`), so its elements lie in that
//!    room, and the title's indexed code serves it as written.
//! 3. The setters that change "all six" are detoured to a thunk that runs
//!    each again for every added element (`caipi_loader`, `replay`), from
//!    the first start of the recording threads on.
//! 4. What the title counts or encodes by thread: the count itself, the
//!    index byte a thread is given, the waiter's tag in a task's budget
//!    word (the thread's number, so it stays in four bits), the ranks that
//!    have a page reservation, and the mask of slots its contexts take in
//!    the textures' state records (a byte: eight threads at most). A record
//!    has two pointers for each of five such slots; an added thread's are
//!    kept here, by the record's address (`track_cell`).
//! 5. Arrays inside objects (the particle manager's, the async queue's
//!    events, the render-phase objects' viewports): the object is made
//!    longer and the added elements lie behind its end, or the array is
//!    used at its end. Where the title builds or rewrites an array element
//!    by element, with code written out for five, the added elements are
//!    done right after its last (`caipi_loader::call_after`): the same
//!    call, or a copy of the last element where the title makes them alike.
//!
//! Async compute is turned off by the title's own switch: each recording
//! thread would have a second context for it, and the title has twelve
//! track slots for all its contexts (the render thread's and five threads'
//! two each are eleven).
//!
//! After the arrays are moved, a step that fails leaves the title's count
//! at five: the moved arrays alone change nothing it does.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use caipi_game::subrender::{Act, By, Fill, Subrender, Table};
use caipi_gpu::pack::{Did, Own, Part, did};

/// The build's recording threads, and the elements it has by slot.
const BUILT: usize = 5;

pub(crate) static LPT_THREADS: AtomicU32 = AtomicU32::new(BUILT as u32);
static ASYNC_SEAM_BASE: AtomicUsize = AtomicUsize::new(0);

struct Live {
    table: &'static Subrender,
    base: usize,
    /// Where each of the table's arrays is now.
    homes: Vec<usize>,
    /// The index bytes of the threads added.
    added: &'static [u8],
}

static LIVE: OnceLock<Live> = OnceLock::new();

/// Returns the relocated address of a table moved by `caipi_loader::move_data`, if any.
pub(crate) fn moved_table_addr(rva: usize) -> Option<usize> {
    let live = LIVE.get()?;
    let idx = live.table.tables.iter().position(|t| t.rva == rva)?;
    live.homes.get(idx).copied()
}

/// Whether `P11` split is enabled (not used in this build).
pub(crate) fn p11_split_enabled() -> bool {
    false
}

/// Checks whether a queued phase task has no unsatisfied dependency semaphore.
pub(crate) fn is_task_ready_for_lend(task: usize, base: usize) -> bool {
    if task == 0 || base == 0 {
        return false;
    }
    // SAFETY: caller holds `queue_mutex`; `task` is a live ring entry.
    unsafe {
        let phase = (task as *const usize).read();
        if phase == 0 {
            return true;
        }
        let dep_sem = (phase as *const usize).read();
        if dep_sem == 0 {
            true
        } else {
            (*(dep_sem as *const std::sync::atomic::AtomicI32)).load(Ordering::Acquire) < 0
        }
    }
}

/// The element of an added thread (its number among the added ones, its
/// index byte) in an array addressed by `by`.
fn element(by: By, k: usize, index: u8) -> usize {
    match by {
        By::Slot => index as usize + 1,
        By::Worker => index as usize,
        By::Thread | By::Rank => BUILT + k,
    }
}

/// The elements the build has in an array, and the elements it gets.
fn elements(by: By, highest: u8) -> (usize, usize) {
    match by {
        By::Slot => (BUILT + 1, highest as usize + 2),
        By::Worker => (BUILT, highest as usize + 1),
        By::Thread | By::Rank => (BUILT, 16),
    }
}

/// The bytes a moved array gets: every row where it is, and the last one
/// as long as the highest element needs.
fn room(t: &Table, highest: u8) -> usize {
    let (built, all) = elements(t.by, highest);
    t.len - built * t.stride + all * t.stride
}

impl Live {
    /// Calls `each` with the address of every added thread's element in
    /// every row of array `i`, and of the build's last element in that row.
    fn added_elements(&self, i: usize, mut each: impl FnMut(usize, usize)) {
        let t = &self.table.tables[i];
        let (built, _) = elements(t.by, 0);
        for &row in t.rows {
            let first = self.homes[i] + row;
            for (k, &index) in self.added.iter().enumerate() {
                each(first + element(t.by, k, index) * t.stride, first + (built - 1) * t.stride);
            }
        }
    }
}

/// Fast non-cryptographic hasher for `TRACK` and `SHADOW_VIEWS`.
#[derive(Default)]
struct SubHasher(u64);

impl std::hash::Hasher for SubHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks_exact(8) {
            let v = u64::from_ne_bytes(chunk.try_into().unwrap());
            self.0 = self.0.rotate_left(5).bitxor(v).wrapping_mul(0x517cc1b727220a95);
        }
        let rem = bytes.chunks_exact(8).remainder();
        if !rem.is_empty() {
            let mut v = 0u64;
            for &b in rem {
                v = (v << 8) | u64::from(b);
            }
            self.0 = self.0.rotate_left(5).bitxor(v).wrapping_mul(0x517cc1b727220a95);
        }
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = self.0.rotate_left(5).bitxor(i as u64).wrapping_mul(0x517cc1b727220a95);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

use std::ops::BitXor;

type SubMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<SubHasher>>;

const TRACK_SHARDS: usize = 64;
const TRACK_TLS_SIZE: usize = 512;

/// The pointers a texture's state record would hold for the queue slots
/// behind the build's five (two for each: `first_use_rec`, `worker_xrec`),
/// by the record's address. A record's cells are never taken away: the
/// title clears a record it allocates, and so are they then.
static TRACK: [std::sync::RwLock<Option<SubMap<usize, &'static [std::sync::atomic::AtomicU64; 6]>>>; TRACK_SHARDS] =
    [const { std::sync::RwLock::new(None) }; TRACK_SHARDS];

thread_local! {
    /// Lock-free per-thread direct-mapped L1 cache of `entry -> &'static [AtomicU64; 6]`.
    static TRACK_TLS: std::cell::RefCell<Box<[(usize, Option<&'static [std::sync::atomic::AtomicU64; 6]>); TRACK_TLS_SIZE]>> =
        std::cell::RefCell::new(Box::new([(0, None); TRACK_TLS_SIZE]));
    /// Lock-free per-thread cache of `shadow_view` pointers.
    static SHADOW_VIEWS_TLS: std::cell::RefCell<SubMap<(usize, usize, usize), usize>> =
        std::cell::RefCell::new(SubMap::default());
}

#[inline]
fn track_shard(entry: usize) -> usize {
    (entry.wrapping_mul(0x9e3779b97f4a7c15_u64 as usize) >> 58) & (TRACK_SHARDS - 1)
}

#[inline]
fn track_tls_slot(entry: usize) -> usize {
    (entry.wrapping_mul(0x9e3779b97f4a7c15_u64 as usize) >> 55) & (TRACK_TLS_SIZE - 1)
}

/// Where record `entry` keeps pointer `kind` (0, 1) of queue slot `slot`
/// (5 to 7).
extern "C" fn track_cell(entry: usize, slot: usize, kind: usize) -> *const std::sync::atomic::AtomicU64 {
    let at = ((slot - BUILT) * 2 + kind).min(5);
    let idx = track_tls_slot(entry);
    if let Some(cells) = TRACK_TLS.with(|tls| {
        let c = tls.borrow();
        if c[idx].0 == entry { c[idx].1 } else { None }
    }) {
        return &cells[at];
    }
    let shard = &TRACK[track_shard(entry)];
    let cells = if let Some(cells) = shard
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|map| map.get(&entry).copied())
    {
        cells
    } else {
        let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
        *map.get_or_insert_with(Default::default)
            .entry(entry)
            .or_insert_with(|| Box::leak(Box::new([const { std::sync::atomic::AtomicU64::new(0) }; 6])))
    };
    TRACK_TLS.with(|tls| {
        tls.borrow_mut()[idx] = (entry, Some(cells));
    });
    &cells[at]
}

/// After the title cleared a record it just allocated (`entry`).
fn track_made(entry: usize, _: usize) {
    let idx = track_tls_slot(entry);
    if let Some(cells) = TRACK_TLS.with(|tls| {
        let c = tls.borrow();
        if c[idx].0 == entry { c[idx].1 } else { None }
    }) {
        for cell in cells.iter() {
            cell.store(0, Ordering::Relaxed);
        }
        return;
    }
    let shard = &TRACK[track_shard(entry)];
    if let Some(cells) = shard
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|map| map.get(&entry).copied())
    {
        for cell in cells.iter() {
            cell.store(0, Ordering::Relaxed);
        }
    }
}

/// A view as the title keeps it (`title_tex_view`): the texture at +8, the
/// range of its last transition at +0x12, its descriptor at +0x18.
#[repr(C, align(16))]
struct View([u8; 32]);

/// Sharded fallback for [`SHADOW_VIEWS`] so cold TLS misses do not contend on
/// a single global RwLock across all recording threads.
const SHADOW_SHARDS: usize = 64;
static SHADOW_VIEWS: [std::sync::RwLock<Option<SubMap<(usize, usize, usize), usize>>>; SHADOW_SHARDS] =
    [const { std::sync::RwLock::new(None) }; SHADOW_SHARDS];

#[inline]
fn shadow_shard(key: (usize, usize, usize)) -> usize {
    let h = (key.0 ^ key.1.rotate_left(13) ^ key.2.rotate_left(29))
        .wrapping_mul(0x9e3779b97f4a7c15_u64 as usize);
    (h >> 58) & (SHADOW_SHARDS - 1)
}

/// The view of target `index` of the row at `row` for the thread whose
/// index byte is `scaled / 16`. The title's five views of a target differ
/// in nothing but the range each thread writes before it uses its own
/// (they have one descriptor), and a use begins and ends within one call
/// on one thread: an added thread's is a copy of the first thread's, taken
/// again at every use so that it follows the title's making the views anew.
extern "C" fn shadow_view(row: usize, scaled: usize, index: usize) -> usize {
    let key = (row, scaled >> 4, index);
    let view = SHADOW_VIEWS_TLS.with(|tls| tls.borrow().get(&key).copied()).unwrap_or_else(|| {
        let shard = &SHADOW_VIEWS[shadow_shard(key)];
        let known = shard
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|map| map.get(&key).copied());
        let v = known.unwrap_or_else(|| {
            let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
            *map.get_or_insert_with(Default::default)
                .entry(key)
                .or_insert_with(|| Box::leak(Box::new(View([0; 32]))) as *mut View as usize)
        });
        SHADOW_VIEWS_TLS.with(|tls| {
            tls.borrow_mut().insert(key, v);
        });
        v
    });
    unsafe {
        let first = *((*(row as *const usize) + index * 8) as *const usize);
        std::ptr::copy_nonoverlapping(first as *const u8, view as *mut u8, 32);
    }
    view
}

unsafe extern "C" {
    fn caipi_shadow_view_r12();
    fn caipi_shadow_view_r15();
    fn caipi_track_load_first();
    fn caipi_track_store_first();
    fn caipi_track_clear_second();
    fn caipi_track_load_second();
    fn caipi_track_store_second();
    fn caipi_track_clear_first();
}

// One routine for each of the six instructions (`track_slots`), called in
// its place: the instruction itself for a slot below five, else the same
// on the cell `track_cell` gives. `caipi_track_cell` takes the record,
// the slot and the kind on the stack, returns the cell in rax and keeps
// every other register and the flags; the two that clear keep the flags
// themselves, the others stand before a `test` or a `cmp`.
std::arch::global_asm!(
    "
    .globl caipi_track_cell
caipi_track_cell:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {cell}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl caipi_shadow_view
caipi_shadow_view:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {view}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl caipi_shadow_view_r12
caipi_shadow_view_r12:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r12, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call caipi_shadow_view
    lea rsp, [rsp + 24]
    mov r12, rax
    popfq
    ret

    .globl caipi_shadow_view_r15
caipi_shadow_view_r15:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r15, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call caipi_shadow_view
    lea rsp, [rsp + 24]
    mov r15, rax
    popfq
    ret

    .globl caipi_track_load_first
caipi_track_load_first:
    cmp edi, 5
    jae 1f
    mov r12, [r13 + rdi*8]
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call caipi_track_cell
    lea rsp, [rsp + 24]
    mov r12, [rax]
    pop rax
    ret

    .globl caipi_track_store_first
caipi_track_store_first:
    cmp edi, 5
    jae 1f
    mov [r13 + rdi*8], r12
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call caipi_track_cell
    lea rsp, [rsp + 24]
    mov [rax], r12
    pop rax
    ret

    .globl caipi_track_clear_second
caipi_track_clear_second:
    pushfq
    cmp edi, 5
    jae 1f
    mov qword ptr [r13 + rdi*8 + 0x28], 0
    popfq
    ret
1:  push rax
    push r13
    push rdi
    push 1
    call caipi_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret

    .globl caipi_track_load_second
caipi_track_load_second:
    cmp r12d, 5
    jae 1f
    mov rbx, [r14 + r12*8 + 0x28]
    ret
1:  push rax
    push r14
    push r12
    push 1
    call caipi_track_cell
    lea rsp, [rsp + 24]
    mov rbx, [rax]
    pop rax
    ret

    .globl caipi_track_store_second
caipi_track_store_second:
    cmp r12d, 5
    jae 1f
    mov [r14 + r12*8 + 0x28], rbx
    ret
1:  push rax
    push r14
    push r12
    push 1
    call caipi_track_cell
    lea rsp, [rsp + 24]
    mov [rax], rbx
    pop rax
    ret

    .globl caipi_track_clear_first
caipi_track_clear_first:
    pushfq
    cmp r12d, 5
    jae 1f
    mov qword ptr [r14 + r12*8], 0
    popfq
    ret
1:  push rax
    push r14
    push r12
    push 0
    call caipi_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret
    ",
    cell = sym track_cell,
    view = sym shadow_view,
);

/// `frame_run_render_phases` as it was.
static RUN_PHASES: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_run_render_phases(list)`, whose first call makes the
/// recording threads: before that call, the added threads' elements of the
/// arrays marked so become copies of the build's last one (which no thread
/// has had for its own yet), their wait semaphores are made, and the
/// setters start to run for them too.
extern "system" fn run_phases(list: usize, b: usize, c: usize, d: usize) -> u64 {
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        let Some(live) = LIVE.get() else { return };
        let s = live.table;
        for (i, t) in s.tables.iter().enumerate() {
            if t.fill == Fill::Copy {
                // SAFETY: elements of an array of ours, `stride` long each;
                // no thread has an added element's index yet.
                live.added_elements(i, |element, last| unsafe {
                    std::ptr::copy_nonoverlapping(last as *const u8, element as *mut u8, t.stride);
                    for &at in t.fix {
                        let pointer = (element + at) as *mut usize;
                        if let Some(inside) = pointer.read().checked_sub(last).filter(|&inside| inside < t.stride) {
                            pointer.write(element + inside);
                        }
                    }
                });
            }
        }
        // SAFETY: the title's own maker of these semaphores, on its render
        // thread; the table of handles is ours, 16 long.
        let create: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(live.base + s.semaphore_create) };
        live.added_elements(s.wait_semaphores, |element, _| unsafe { (element as *mut usize).write(create(0)) });
        caipi_loader::replay_for(live.added);
    });
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RUN_PHASES.load(Ordering::Acquire)) };
    let base = LPT_BASE.load(Ordering::Acquire);
    let (split, split_3way) = if base != 0 && lighting_split_installed() {
        inject_lighting_split(list, base)
    } else {
        (false, false)
    };
    SPLIT_ACTIVE_THIS_FRAME.store(split, Ordering::Release);
    SPLIT_3WAY_ACTIVE_THIS_FRAME.store(split_3way, Ordering::Release);
    // The learned phase times take the frame before (`CAIPI_SUBRENDER_LPT=measured`,
    // `CAIPI_CRIT_CORE`).
    if let Some((_, worker)) = caipi_core::phase::learn_frame_fold() {
        crate::critcore::frame(worker);
    }
    let phase_log = caipi_core::phase::log_on();
    if phase_log {
        caipi_core::phase::frame_begin(thread_cycles());
    }
    // The frame's plan of the passes at half rate (`caipi_hle::halfrate`; off, one load).
    caipi_hle::halfrate::frame();
    let lend_base = LIVE.get().map_or(base, |l| l.base);
    if crate::async_lend::needs_arm_fast() && lend_base != 0 {
        crate::async_lend::ensure_armed_at_scheduler(lend_base);
    }
    let result = original(list, b, c, d);
    if crate::async_lend::needs_arm_fast() && lend_base != 0 {
        crate::async_lend::ensure_armed_at_scheduler(lend_base);
    }
    if phase_log {
        caipi_core::phase::frame_end(thread_cycles());
    }
    SPLIT_ACTIVE_THIS_FRAME.store(false, Ordering::Release);
    SPLIT_3WAY_ACTIVE_THIS_FRAME.store(false, Ordering::Release);
    lpt_flush_deferred_wakes();
    lpt_flush_pending_wakes();
    caipi_core::phase::parity_finish_frame();
    result
}

/// The calling thread's cycle count (`QueryThreadCycleTime`), for the phase
/// log's render-thread wait.
fn thread_cycles() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> isize;
        fn QueryThreadCycleTime(thread: isize, cycles: *mut u64) -> i32;
    }
    let mut cycles = 0u64;
    // SAFETY: the current thread's pseudo-handle and a local to write.
    unsafe {
        QueryThreadCycleTime(GetCurrentThread(), &mut cycles);
    }
    cycles
}

/// Subrender worker-queue scheduling mode (`CAIPI_SUBRENDER_LPT`):
/// - `Off`: passthrough FIFO (baseline).
/// - `TopN(n)`: hoist the `n` heaviest independent phases to the front of the
///   parallel batch while keeping remaining tasks in original FIFO order so
///   the Render/Submit pipeline stays fed from `task[0]` immediately.
/// - `All`: full LPT (sort all weighted independent phases descending).
/// - `Measured(n)` (`measured`, `measured<n>`; n 6 if not given, 1 to 16):
///   `TopN(n)` with weights learned in this run in place of the fixed table ([`lpt_phase_weight`]):
///   each phase's average run time, raised by how often it ends the frame's
///   phases last (`caipi_core::phase::learned_weight`); a phase under
///   [`MEASURED_MIN_US`] is not hoisted.
/// - `Order`: the phases `CAIPI_SUBRENDER_LPT_ORDER` lists hoisted in its
///   order ([`lpt_order`]), the rest left as they are.
///
/// Every mode moves only independent phases (`dep_sem == 0`) and only
/// earlier: a phase that waits on another keeps its place among the rest,
/// so no phase is put before one it waits on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LptMode {
    Off,
    TopN(usize),
    All,
    Measured(usize),
    Order,
}

/// A learned weight under this (in us) is not hoisted by `Measured`.
const MEASURED_MIN_US: u32 = 500;

/// `CAIPI_SUBRENDER_LPT_ORDER` (unset: none): phase ids as the phase log
/// names them (`11,1,78,21`; `1A`, `1B`, `1C` for the lighting split's
/// parts, and `1` also names part A), at most 16. Set with
/// `CAIPI_SUBRENDER_LPT` unset (or `order`, or any mode but off), the
/// scheduler hoists these in this order.
fn lpt_order() -> &'static [u16] {
    static ORDER: OnceLock<Vec<u16>> = OnceLock::new();
    ORDER.get_or_init(|| {
        let Ok(text) = std::env::var("CAIPI_SUBRENDER_LPT_ORDER") else { return Vec::new() };
        let (order, bad) = parse_lpt_order(&text);
        if !bad.is_empty() {
            tracing::warn!("CAIPI_SUBRENDER_LPT_ORDER: {bad:?} are not phase ids (0 to 249, 1A, 1B, 1C); left out");
        }
        order
    })
}

/// The phases of an order list, and the words that are none.
fn parse_lpt_order(text: &str) -> (Vec<u16>, Vec<String>) {
    let mut order: Vec<u16> = Vec::new();
    let mut bad = Vec::new();
    for word in text.split(|c: char| c == ',' || c == ';' || c.is_whitespace()).filter(|w| !w.is_empty()) {
        let key = match word.to_ascii_lowercase().as_str() {
            "1a" => Some(caipi_core::phase::KEY_LIGHT_A),
            "1b" => Some(caipi_core::phase::KEY_LIGHT_B),
            "1c" => Some(caipi_core::phase::KEY_LIGHT_C),
            w => w.parse::<u16>().ok().filter(|&id| id < caipi_core::phase::KEY_OTHER),
        };
        match key {
            Some(key) if !order.contains(&key) && order.len() < 16 => order.push(key),
            Some(_) => {}
            None => bad.push(word.to_owned()),
        }
    }
    (order, bad)
}

/// Key `key`'s place in [`lpt_order`] as a weight (the first the heaviest),
/// 0 if it is not listed.
fn order_weight(order: &[u16], key: u16) -> u32 {
    let at = order.iter().position(|&k| k == key);
    let at = at.or_else(|| if key == caipi_core::phase::KEY_LIGHT_A { order.iter().position(|&k| k == 1) } else { None });
    at.map_or(0, |at| (order.len() - at) as u32)
}

fn lpt_mode() -> LptMode {
    static MODE: OnceLock<LptMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let listed = !lpt_order().is_empty();
        let asked = lpt_mode_asked(listed);
        match asked {
            LptMode::Order if !listed => {
                tracing::warn!("subrender LPT: CAIPI_SUBRENDER_LPT=order with no CAIPI_SUBRENDER_LPT_ORDER list; off");
                LptMode::Off
            }
            LptMode::Off | LptMode::Order => asked,
            _ if listed => {
                tracing::info!("subrender LPT: CAIPI_SUBRENDER_LPT_ORDER orders the phases in place of {asked:?}");
                LptMode::Order
            }
            _ => asked,
        }
    })
}

/// The mode `CAIPI_SUBRENDER_LPT` asks for; unset, `Order` if there is a
/// list, else off.
fn lpt_mode_asked(listed: bool) -> LptMode {
    match std::env::var("CAIPI_SUBRENDER_LPT") {
        Ok(val) => {
            let s = val.trim().to_ascii_lowercase();
            match s.as_str() {
                "" | "0" | "off" | "false" | "no" => LptMode::Off,
                "all" | "full" => LptMode::All,
                "top6" => LptMode::TopN(6),
                "top4" => LptMode::TopN(4),
                "order" => LptMode::Order,
                "measured" => LptMode::Measured(6),
                m if m.starts_with("measured") => match m["measured".len()..].trim_start_matches([':', '-', '=']).parse::<usize>() {
                    Ok(n @ 1..=16) => LptMode::Measured(n),
                    _ => {
                        tracing::warn!("CAIPI_SUBRENDER_LPT={val}: the count after measured is not 1 to 16; measured (6)");
                        LptMode::Measured(6)
                    }
                },
                "1" | "on" | "true" => {
                    if lighting_split_enabled() && lighting_split_3way_enabled() {
                        LptMode::TopN(6)
                    } else {
                        LptMode::TopN(4)
                    }
                }
                _ => match s.parse::<usize>() {
                    Ok(0) => LptMode::Off,
                    Ok(n) => LptMode::TopN(n.min(16)),
                    Err(_) => LptMode::Off,
                },
            }
        }
        Err(_) if listed => LptMode::Order,
        Err(_) => LptMode::Off,
    }
}

/// The phase log's key of a queued phase object, as the exec hook names it
/// (the lighting split's parts their own).
///
/// # Safety
/// `phase` is a live phase object (its function at +0x08, its id at +0x1C).
unsafe fn queued_key(phase: usize, base: usize) -> u16 {
    if phase == (&raw const PART_B_PHASE) as usize {
        return caipi_core::phase::KEY_LIGHT_B;
    }
    if phase == (&raw const PART_C_PHASE) as usize {
        return caipi_core::phase::KEY_LIGHT_C;
    }
    // SAFETY: the caller's.
    let (fn_ptr, id) = unsafe { (((phase + 0x08) as *const usize).read(), ((phase + 0x1C) as *const u32).read()) };
    if fn_ptr.wrapping_sub(base) == 0x015B_4AA0 && SPLIT_ACTIVE_THIS_FRAME.load(Ordering::Acquire) {
        caipi_core::phase::KEY_LIGHT_A
    } else {
        caipi_core::phase::key_for(id)
    }
}

static LPT_BASE: AtomicUsize = AtomicUsize::new(0);
static LPT_PENDING_LEN: AtomicUsize = AtomicUsize::new(0);
static LPT_PENDING_EVENTS: [AtomicUsize; 16] = [const { AtomicUsize::new(0) }; 16];
/// The first events of [`LPT_PENDING_EVENTS`] that [`lpt_wake_wave`] held
/// back for [`lpt_wave_wait`]. Not pending any more: the sentinel loop's
/// later locks find no wave to order.
static LPT_DEFERRED_LEN: AtomicUsize = AtomicUsize::new(0);

/// `CAIPI_SUBRENDER_DEFER_WAKE` (`1` or `0`; unset, with the pack's part
/// `ways`): a wave's workers are woken once its sentinels are queued
/// ([`lpt_wake_wave`]). Needs `CAIPI_SUBRENDER_LPT`, whose hooks buffer the
/// wakes. Asked at each wave.
static DEFER_WAKE: Own = Own::new("CAIPI_SUBRENDER_DEFER_WAKE", Part::Ways);
/// [`lpt_wave_wait`] is placed, so a held wake is always made before a
/// wait. Without it none is held.
static DEFER_WAKE_READY: AtomicBool = AtomicBool::new(false);

/// Title code as it must be for a hook that relies on it.
struct ByteCheck {
    name: &'static str,
    rva: usize,
    expected: &'static [u8],
}

// The end of a wave in `run_phases` ([`DEFER_WAKE`]). For each worker it
// woke, the render thread takes the queue mutex (`0x43c3b41`), queues one
// NULL sentinel, leaves the mutex and releases the queue's semaphore
// (`0x43c3b3e..0x43c3bf1`); a full ring skips the sentinel. Then it waits
// for each task's done event (`0x43c3d48..`) and for each worker's.
/// `call 0x1784d0`, the wait for the done event of a wave's task.
const WAVE_WAIT_SITE: usize = 0x43C_3D58;
const WAVE_WAIT_OLD: [u8; 5] = [0xE8, 0x73, 0x47, 0xDB, 0xFB];
/// `mov edx, INFINITE; jmp [WaitForSingleObject]`.
const WAVE_WAIT_RVA: usize = 0x0017_84D0;
/// The sentinel loop's lock of the queue mutex ([`lpt_lock_and_wake`]).
const WAVE_LOCK_SITE: usize = 0x43C_3B41;
/// The workers the title woke for the wave in flight: its sentinel loop's
/// bound.
const WAVE_WORKERS_RVA: usize = 0x09C3_D7DC;
/// The entries of the workers' task ring, and its words.
const QUEUE_RING_LEN: usize = 128;
const QUEUE_COUNT_RVA: usize = 0x09C3_BE50;
const QUEUE_READ_RVA: usize = 0x09C3_BE4C;
const QUEUE_WRITE_RVA: usize = 0x09C3_BE48;
const DEFER_WAKE_CHECKS: [ByteCheck; 7] = [
    // The sentinel's semaphore, between the push and the loop's end: a count
    // raised by a compare and swap, or the semaphore released; no wait.
    ByteCheck {
        name: "sentinel semaphore",
        rva: 0x043C_3B9B,
        expected: &[
            0x48, 0x8B, 0x05, 0xB6, 0x82, 0x87, 0x05, 0x48, 0x89, 0x44, 0x24, 0x40, 0x48, 0x85, 0xC0, 0x79, 0x21,
            0x48, 0x8D, 0x0D, 0xA5, 0x82, 0x87, 0x05, 0xBA, 0x01, 0x00, 0x00, 0x00, 0x4C, 0x8D, 0x44, 0x24, 0x40,
            0xE8, 0x0E, 0x27, 0xC4, 0xFB, 0x84, 0xC0, 0x75, 0x1B, 0x48, 0x8B, 0x44, 0x24, 0x40, 0xEB, 0xDA, 0x48,
            0x8D, 0x0C, 0x38, 0xF0, 0x48, 0x0F, 0xB1, 0x0D, 0x7E, 0x82, 0x87, 0x05, 0x48, 0x39, 0x44, 0x24, 0x40,
            0x75, 0xC1,
        ],
    },
    // mov eax, 1 << 25; lock xadd [rcx], eax; cmp eax, 1 << 28; jae (release
    // a semaphore); ret: what runs between the loop and the wait marks the
    // task and may wake its waiter, and waits for nobody.
    ByteCheck {
        name: "wave completion mark",
        rva: 0x055A_CF10,
        expected: &[
            0xB8, 0x00, 0x00, 0x00, 0x02, 0xF0, 0x0F, 0xC1, 0x01, 0x3D, 0x00, 0x00, 0x00, 0x10, 0x0F, 0x83, 0xBC,
            0xCD, 0xA6, 0xFA, 0xC3,
        ],
    },
    // cmp dword [workers], 0; movabs rdi, 1 << 32; je 0x43c3d3b;
    // xor r14d, r14d; mov rcx, rbx (then the lock)
    ByteCheck {
        name: "sentinel loop entry",
        rva: 0x043C_3B24,
        expected: &[
            0x83, 0x3D, 0xB1, 0x9C, 0x87, 0x05, 0x00, 0x48, 0xBF, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
            0x0F, 0x84, 0x00, 0x02, 0x00, 0x00, 0x45, 0x31, 0xF6, 0x48, 0x89, 0xD9,
        ],
    },
    // mov eax, [count]; cmp eax, 0x80; je 0x43c3c05; mov eax, [write];
    // inc eax; mov [write], eax; cmp eax, 0x80; je 0x43c3bf6;
    // mov eax, [write]; lea rcx, [ring]; cdqe; mov qword [rcx + rax*8], 0;
    // mov rcx, rbx; mov eax, [write]; inc dword [count]; call 0x4e9b630
    ByteCheck {
        name: "sentinel push",
        rva: 0x043C_3B46,
        expected: &[
            0x8B, 0x05, 0x04, 0x83, 0x87, 0x05, 0x3D, 0x80, 0x00, 0x00, 0x00, 0x0F, 0x84, 0xAE, 0x00, 0x00, 0x00,
            0x8B, 0x05, 0xEB, 0x82, 0x87, 0x05, 0xFF, 0xC0, 0x89, 0x05, 0xE3, 0x82, 0x87, 0x05, 0x3D, 0x80, 0x00,
            0x00, 0x00, 0x0F, 0x84, 0x86, 0x00, 0x00, 0x00, 0x8B, 0x05, 0xD2, 0x82, 0x87, 0x05, 0x48, 0x8D, 0x0D,
            0xB3, 0x7E, 0x87, 0x05, 0x48, 0x98, 0x48, 0xC7, 0x04, 0xC1, 0x00, 0x00, 0x00, 0x00, 0x48, 0x89, 0xD9,
            0x8B, 0x05, 0xB8, 0x82, 0x87, 0x05, 0xFF, 0x05, 0xBA, 0x82, 0x87, 0x05, 0xE8, 0x95, 0x7A, 0xAD, 0x00,
        ],
    },
    // inc r14d; cmp r14d, [workers]; jb 0x43c3b3e; jmp 0x43c3d3b
    ByteCheck {
        name: "sentinel loop end",
        rva: 0x043C_3BE1,
        expected: &[
            0x41, 0xFF, 0xC6, 0x44, 0x3B, 0x35, 0xF1, 0x9B, 0x87, 0x05, 0x0F, 0x82, 0x4D, 0xFF, 0xFF, 0xFF, 0xE9,
            0x45, 0x01, 0x00, 0x00,
        ],
    },
    // mov rdi, rbp; mov r12d, r12d; lea r14, [tasks + 0x28]; mov rcx, r14;
    // lea rbp, [r14 - 0x28]; call 0x55acf10; mov rcx, [r14 - 0x10]
    // (then the wait)
    ByteCheck {
        name: "wave completion wait",
        rva: 0x043C_3D3B,
        expected: &[
            0x48, 0x89, 0xEF, 0x45, 0x89, 0xE4, 0x4C, 0x8D, 0x35, 0x40, 0x81, 0x87, 0x05, 0x4C, 0x89, 0xF1, 0x49,
            0x8D, 0x6E, 0xD8, 0xE8, 0xBC, 0x91, 0x1E, 0x01, 0x49, 0x8B, 0x4E, 0xF0,
        ],
    },
    ByteCheck {
        name: "wait wrapper",
        rva: WAVE_WAIT_RVA,
        expected: &[0xBA, 0xFF, 0xFF, 0xFF, 0xFF, 0x48, 0xFF, 0x25, 0x44, 0xB6, 0x61, 0x06],
    },
];

/// Empirical open-world CPU weights (units of ~0.1 ms) for independent
/// (`dep_sem == 0`) parallel render phases, keyed by `(phase_id, fn_rva)`.
#[inline]
fn lpt_phase_weight(pid: u32, fn_rva: usize) -> u16 {
    match fn_rva {
        0x015b_4aa0 => 230, // pid=1  lighting (~21.9 ms unsplit, ~12.1 ms Part A)
        0x0093_cd10 => 135, // pid=78 (~12.3-13.5 ms)
        0x0135_3d40 => 120, // pid=65 (~11.8 ms)
        0x0125_8ad0 => 100, // pid=11 scene/water (~9.8-11.0 ms)
        0x0047_df60 => if pid == 84 { 70 } else { 25 }, // pid=84 (~7.0 ms) / pid=83 (~2.4 ms)
        0x00d3_ac60 => 60,  // pid=36 (~5.9 ms)
        0x00fd_2d80 => 55,  // pid=67 (~5.4 ms)
        0x004a_db60 => 51,  // pid=15 postfx (~5.1 ms)
        0x0111_c540 => if pid == 25 { 44 } else { 32 }, // pid=25/24/23 (~2.3-4.4 ms)
        0x00c0_2530 => 34,  // pid=58 (~3.3 ms)
        0x0130_4dd0 => 28,  // pid=14 (~2.8 ms)
        0x011c_e190 => 25,  // pid=74 (~2.5 ms)
        0x0107_cbb0 => 24,  // pid=18 (~2.4 ms)
        0x0115_44b0 => 22,  // pid=13 (~2.2 ms)
        0x0122_d9c0 => 20,  // pid=42 (~2.0 ms)
        0x00d0_1b10 => 19,  // pid=81 (~1.9 ms)
        0x0065_7280 => 14,  // pid=21 paraboloid shadows (~1.3 ms x4-5)
        _ => 0,
    }
}

/// Retires the first `len` buffered wakes and makes each of them, once.
fn take_wakes(len: &AtomicUsize, events: &[AtomicUsize], mut wake: impl FnMut(usize)) -> usize {
    // Only the Render thread fills and takes them: with the length at 0 the
    // slots are free, and the next push writes them again.
    let n = len.swap(0, Ordering::AcqRel).min(events.len());
    for slot in &events[..n] {
        let event = slot.load(Ordering::Relaxed);
        if event != 0 {
            wake(event);
        }
    }
    n
}

/// Holds a wave's buffered wakes back: they are no longer pending, and stay
/// buffered until `deferred` is taken.
fn defer_wakes(pending: &AtomicUsize, deferred: &AtomicUsize) -> usize {
    let n = pending.swap(0, Ordering::AcqRel);
    deferred.store(n, Ordering::Release);
    n
}

/// Whether a wave's wakes can be held until its sentinels are queued: one
/// buffered wake for each worker the title woke, a consistent ring, and
/// room in it for a sentinel for every one of them (the workers sleep until
/// then, so nothing is popped meanwhile and the loop never finds it full).
fn may_defer_wake(pending: usize, workers: usize, count: usize, read_idx: usize, write_idx: usize) -> bool {
    pending != 0
        && pending <= LPT_PENDING_EVENTS.len()
        && pending == workers
        && read_idx < QUEUE_RING_LEN
        && write_idx < QUEUE_RING_LEN
        && count + workers <= QUEUE_RING_LEN
        && (read_idx + count) % QUEUE_RING_LEN == write_idx
}

fn lpt_flush_wakes(len: &AtomicUsize) -> usize {
    let base = LPT_BASE.load(Ordering::Acquire);
    if base == 0 {
        return 0;
    }
    take_wakes(len, &LPT_PENDING_EVENTS, |event| {
        // SAFETY: `base + 0x5930` is the title's `SetEvent` wrapper; the
        // events are the title's own, buffered on the Render thread.
        let set_event: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(base + 0x5930) };
        set_event(event);
    })
}

#[inline]
fn lpt_flush_pending_wakes() {
    lpt_flush_wakes(&LPT_PENDING_LEN);
}

/// Makes the wakes [`lpt_wake_wave`] held back, if any. It asks nothing but
/// whether there are some: not the switch, which can have changed since.
#[inline]
fn lpt_flush_deferred_wakes() {
    if LPT_DEFERRED_LEN.load(Ordering::Relaxed) != 0 && lpt_flush_wakes(&LPT_DEFERRED_LEN) != 0 {
        did(Did::WavesHeld, 1);
    }
}

/// Wakes the wave's workers. Without [`DEFER_WAKE`] that is here, inside the
/// queue mutex the sentinel loop has just taken for its first sentinel:
/// every worker wakes into that mutex, and the render thread takes it again
/// against them for each further sentinel. With it the wakes are held until
/// the loop has queued its last sentinel and left the mutex
/// ([`lpt_wave_wait`]), when the queue is seen to take them all
/// ([`may_defer_wake`]); any other wave wakes here.
///
/// A wake held and never made would leave the render thread waiting for
/// ever. What keeps that from happening, from the lock to the wait:
/// - All of it is one thread's straight run. The loop starts with this lock
///   (`sentinel loop entry`), pushes, unlocks and turns (`sentinel push`,
///   `sentinel loop end`), and both its end and its being skipped (no
///   workers) go to `wave completion wait`, which falls into the hooked
///   call with no branch between ([`DEFER_WAKE_CHECKS`], compared with the
///   title's bytes before anything is held).
/// - The loop has two more branches: at the ring's last entry it starts at
///   the first and goes on (it does so with every wave that meets the
///   ring's end, wakes held or not), and on a full ring it leaves the
///   sentinel out, which [`may_defer_wake`] rules out.
/// - A wave with a wake has a task (the title wakes at a batch's first
///   parallel task), so the waits for the tasks run at least once.
/// - The number of workers is read from the title at each wave: another
///   count than the wakes buffered wakes here.
/// - The switch, or a turn of the pack, is asked here alone: once held, a
///   wake is made whatever it says then. (The turns' thread touches none of
///   this: the buffer is the Render thread's.)
/// - Behind it the next wave's first wake ([`lpt_defer_wake`]) and the
///   frame's end make what would be left.
fn lpt_wake_wave(base: usize, pending: usize) {
    if DEFER_WAKE_READY.load(Ordering::Acquire) && DEFER_WAKE.on() {
        // SAFETY: the title's queue words, read under its queue mutex; the
        // workers' count is the render thread's own.
        let [workers, count, read_idx, write_idx] = [WAVE_WORKERS_RVA, QUEUE_COUNT_RVA, QUEUE_READ_RVA, QUEUE_WRITE_RVA]
            .map(|rva| unsafe { ((base + rva) as *const u32).read_volatile() } as usize);
        if may_defer_wake(pending, workers, count, read_idx, write_idx) {
            defer_wakes(&LPT_PENDING_LEN, &LPT_DEFERRED_LEN);
            return;
        }
        did(Did::WavesAtOnce, 1);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                pending,
                workers,
                count,
                read_idx,
                write_idx,
                "subrender wake: a wave woken under the queue's lock as before, its queue not as expected (said once; counted)"
            );
        });
    }
    lpt_flush_pending_wakes();
}

/// Replaces `0x43c3d58: call 0x1784d0`, the render thread's wait for the
/// done event of a wave's task: the first thing it waits for after the
/// sentinel loop, with the queue mutex left. Makes the wakes
/// [`lpt_wake_wave`] held back, then waits as the title does.
extern "system" fn lpt_wave_wait(event: usize) -> usize {
    lpt_flush_deferred_wakes();
    let base = LPT_BASE.load(Ordering::Relaxed);
    // SAFETY: `base + 0x1784d0` is the byte-verified wait the call named.
    let wait: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(base + WAVE_WAIT_RVA) };
    wait(event)
}

/// Places [`lpt_wave_wait`] if the title's code is as [`DEFER_WAKE_CHECKS`]
/// has it; only then can a wake be held.
///
/// # Safety
/// `base` is the title's image, mapped whole, before any title thread runs;
/// [`LPT_BASE`] is set and the wake and lock hooks are placed.
unsafe fn install_defer_wake(base: usize) {
    // SAFETY: by the contract, mapped code.
    let other = DEFER_WAKE_CHECKS
        .iter()
        .find(|c| unsafe { std::slice::from_raw_parts((base + c.rva) as *const u8, c.expected.len()) } != c.expected);
    if let Some(c) = other {
        tracing::warn!("subrender wake: other code at title+{:#x} ({}); the workers wake under the queue's lock", c.rva, c.name);
        return;
    }
    // SAFETY: a call of five bytes, compared again there.
    match unsafe { caipi_loader::call_site(base + WAVE_WAIT_SITE, &WAVE_WAIT_OLD, lpt_wave_wait as *const () as usize) } {
        Ok(()) => {
            DEFER_WAKE_READY.store(true, Ordering::Release);
            tracing::info!("subrender wake: a wave's workers can wake after its sentinels (CAIPI_SUBRENDER_DEFER_WAKE)");
        }
        Err(e) => tracing::warn!("subrender wake: wait hook not placed: {e}; the workers wake under the queue's lock"),
    }
}

/// Replaces `0x43c407a: call 0x5930` (`SetEvent(worker[i].start_event)` on the
/// first parallel task of a batch). Defers worker wakeups until all parallel
/// tasks of the batch have been pushed into the ring queue.
extern "system" fn lpt_defer_wake(event: usize) -> usize {
    let base = LPT_BASE.load(Ordering::Relaxed);
    if lpt_mode() == LptMode::Off || base == 0 {
        let set_event: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(base + 0x5930) };
        return set_event(event);
    }
    // A held wave is woken before its first wait, long before the next
    // wave's first wake. Were one left, it is woken before its slots are
    // written again.
    lpt_flush_deferred_wakes();
    let idx = LPT_PENDING_LEN.load(Ordering::Relaxed);
    if let Some(slot) = LPT_PENDING_EVENTS.get(idx) {
        // Only called from the Render thread inside `run_phases`.
        slot.store(event, Ordering::Relaxed);
        LPT_PENDING_LEN.store(idx + 1, Ordering::Release);
        1
    } else {
        let set_event: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(base + 0x5930) };
        set_event(event)
    }
}

/// Replaces `0x43c3b41: call 0x4e9b640` (`lock(queue_mutex)` at the start of
/// the NULL-sentinel flush loop). While holding the queue mutex (before any
/// worker has popped a task), reorders the queued parallel batch in-place
/// (without changing the GPU submission array order) and wakes the deferred
/// worker `start_event`s, or holds them until the loop is over
/// ([`lpt_wake_wave`]).
extern "system" fn lpt_lock_and_wake(mutex: usize) -> usize {
    let base = LPT_BASE.load(Ordering::Relaxed);
    // SAFETY: `base + 0x4e9b640` is the queue mutex lock function.
    let lock_fn: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(base + 0x4E9_B640) };
    let res = lock_fn(mutex);

    let pending = LPT_PENDING_LEN.load(Ordering::Acquire);
    if pending == 0 || base == 0 {
        return res;
    }

    let mode = lpt_mode();
    if mode != LptMode::Off {
        // SAFETY: we exclusively hold `queue_mutex` and workers have not yet been woken.
        unsafe {
            let ring = (base + 0x9C3_BA30) as *mut usize;
            let write_idx = ((base + 0x9C3_BE48) as *const u32).read_volatile() as usize;
            let read_idx = ((base + 0x9C3_BE4C) as *const u32).read_volatile() as usize;
            let count = ((base + 0x9C3_BE50) as *const u32).read_volatile() as usize;

            // The phase log: which phases this batch queues, and when.
            if caipi_core::phase::log_on() && (1..=120).contains(&count) && (read_idx + count) % 128 == write_idx % 128 {
                let batch = caipi_core::phase::batch_next();
                for j in 0..count {
                    let ptr = ring.add((read_idx + 1 + j) % 128).read();
                    if ptr != 0 {
                        let phase = (ptr as *const usize).read();
                        if phase != 0 {
                            let dep_sem = (phase as *const usize).read();
                            caipi_core::phase::queued(queued_key(phase, base), batch, phase, dep_sem);
                        }
                    }
                }
            }

            if count > 1 && count <= 120 && (read_idx + count) % 128 == write_idx % 128 {
                let learning = caipi_core::phase::learning();
                let mut tasks: [(usize, u32, u8); 128] = [(0, 0, 0); 128];
                for j in 0..count {
                    let ptr = ring.add((read_idx + 1 + j) % 128).read();
                    let weight = if ptr != 0 {
                        let phase = (ptr as *const usize).read();
                        if phase != 0 {
                            let dep_sem = (phase as *const usize).read();
                            if dep_sem != 0 {
                                if learning {
                                    caipi_core::phase::learn_dependent(queued_key(phase, base));
                                }
                                0
                            } else if let LptMode::Measured(_) = mode {
                                let w = caipi_core::phase::learned_weight(queued_key(phase, base));
                                if w >= MEASURED_MIN_US { w } else { 0 }
                            } else if mode == LptMode::Order {
                                order_weight(lpt_order(), queued_key(phase, base))
                            } else {
                                let fn_ptr = ((phase + 0x08) as *const usize).read();
                                if phase == (&raw const PART_B_PHASE) as usize {
                                    if SPLIT_3WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire) { 115 } else { 225 }
                                } else if phase == (&raw const PART_C_PHASE) as usize {
                                    75
                                } else {
                                    let fn_rva = fn_ptr.wrapping_sub(base);
                                    let pid = ((phase + 0x1C) as *const u32).read();
                                    if fn_rva == 0x015b_4aa0 && SPLIT_3WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire) {
                                        125
                                    } else {
                                        u32::from(lpt_phase_weight(pid, fn_rva))
                                    }
                                }
                            }
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                    tasks[j] = (ptr, weight, j as u8);
                }

                let mut out: [usize; 128] = [0; 128];
                match mode {
                    LptMode::Off => {}
                    LptMode::All => {
                        tasks[..count].sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
                        for j in 0..count {
                            out[j] = tasks[j].0;
                        }
                    }
                    LptMode::TopN(_) | LptMode::Measured(_) | LptMode::Order => {
                        let n = match mode {
                            LptMode::TopN(n) | LptMode::Measured(n) => n,
                            _ => lpt_order().len(),
                        };
                        let mut chosen = [false; 128];
                        let mut out_len = 0usize;
                        for _ in 0..n.min(count) {
                            let mut best_j: Option<usize> = None;
                            let mut best_w = 0u32;
                            for j in 0..count {
                                if !chosen[j] && tasks[j].1 > best_w {
                                    best_w = tasks[j].1;
                                    best_j = Some(j);
                                }
                            }
                            let Some(bj) = best_j else { break };
                            chosen[bj] = true;
                            out[out_len] = tasks[bj].0;
                            out_len += 1;
                        }
                        for j in 0..count {
                            if !chosen[j] {
                                out[out_len] = tasks[j].0;
                                out_len += 1;
                            }
                        }
                    }
                }

                // `CAIPI_SUBRENDER_LPT_DEPS`: among the phases that wait on
                // one same signal, the listed ones first, in the slots that
                // group already holds (their dependency is unchanged).
                if lpt_deps_enabled() && !lpt_order().is_empty() {
                    let mut dep = [0usize; 128];
                    let mut rank = [0u32; 128];
                    for j in 0..count {
                        let ptr = out[j];
                        let phase = if ptr != 0 { (ptr as *const usize).read() } else { 0 };
                        if phase != 0 {
                            dep[j] = (phase as *const usize).read();
                            rank[j] = order_weight(lpt_order(), queued_key(phase, base));
                        }
                    }
                    order_within_groups(&mut out[..count], &dep[..count], &rank[..count]);
                }

                for j in 0..count {
                    ring.add((read_idx + 1 + j) % 128).write(out[j]);
                }
            }
        }
    }

    lpt_wake_wave(base, pending);
    res
}

/// `CAIPI_SUBRENDER_LPT_DEPS` (off by default; with `CAIPI_SUBRENDER_LPT_ORDER`):
/// the listed phases that wait on another (`dep_sem != 0`) are put first
/// among the queued phases waiting on the same `dep_sem`, in the slots those
/// already hold. The title frees them all at once when that signal comes,
/// then the workers take them in queue order: phase 11 (~7 ms) came near the
/// end of its group and ended the frame's phases last.
fn lpt_deps_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_SUBRENDER_LPT_DEPS");
        if on {
            tracing::info!(
                "subrender LPT: listed phases first among those waiting on the same signal (CAIPI_SUBRENDER_LPT_DEPS; needs CAIPI_SUBRENDER_LPT_ORDER)"
            );
        }
        on
    })
}

/// Reorders `out` so that, in each group of slots whose `dep` is one same
/// non-zero value, the higher `rank` come first (ties and unranked keep
/// their order), each group staying in the slots it holds. Slots with `dep`
/// 0 do not move.
fn order_within_groups(out: &mut [usize], dep: &[usize], rank: &[u32]) {
    let n = out.len().min(dep.len()).min(rank.len());
    let mut done = [false; 128];
    for first in 0..n.min(128) {
        if done[first] || dep[first] == 0 {
            continue;
        }
        let sem = dep[first];
        let mut slots = [0usize; 128];
        let mut members = [(0usize, 0u32); 128];
        let mut m = 0;
        for j in first..n.min(128) {
            if dep[j] == sem {
                done[j] = true;
                slots[m] = j;
                members[m] = (out[j], rank[j]);
                m += 1;
            }
        }
        // Insertion sort, stable (equal ranks keep the queue's order), and
        // no allocation under the title's queue lock.
        for i in 1..m {
            let mut k = i;
            while k > 0 && members[k - 1].1 < members[k].1 {
                members.swap(k - 1, k);
                k -= 1;
            }
        }
        for i in 0..m {
            out[slots[i]] = members[i].0;
        }
    }
}

/// `CAIPI_LIGHTING_BOOST` (off by default): the worker running the lighting
/// phase (or the split's part A or B) at `TIME_CRITICAL` while it runs, above
/// streaming, the translators and audio. Only with the lighting hooks
/// ([`LIGHTING_HOOKS`]).
fn lighting_boost_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| caipi_core::switch::on("CAIPI_LIGHTING_BOOST"))
}

/// `CAIPI_CRIT_PHASE_BOOST=<id,...>` (opt-in, e.g. `78`): temporarily raises ONLY the
/// worker executing a listed critical subrender phase to `THREAD_PRIORITY_ABOVE_NORMAL`
/// (restored on phase exit), reducing OS/translator preemption without pinning a core.
fn crit_phase_boost_ids() -> &'static [u32] {
    static IDS: OnceLock<Vec<u32>> = OnceLock::new();
    IDS.get_or_init(|| {
        let Ok(v) = std::env::var("CAIPI_CRIT_PHASE_BOOST") else { return Vec::new() };
        let ids: Vec<u32> = v
            .split([',', ';', ' '])
            .filter_map(|s| s.trim().parse::<u32>().ok())
            .collect();
        if !ids.is_empty() {
            tracing::info!(?ids, "subrender: critical phase priority boost enabled (CAIPI_CRIT_PHASE_BOOST)");
        }
        ids
    })
}

/// Set when the exec hook was placed for the lighting work (LPT, the split
/// or the parity verifier): only then does it look for the lighting phase.
/// The phase log alone places the hook only to time the phases.
static LIGHTING_HOOKS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn lighting_split_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| caipi_core::switch::on("CAIPI_LIGHTING_SPLIT"))
}

fn lighting_split_3way_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        lighting_split_enabled()
            && !matches!(
                std::env::var("CAIPI_LIGHTING_SPLIT_3WAY").ok().as_deref().map(str::trim),
                Some("0" | "false" | "off" | "no")
            )
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ThreeWaySync {
    None,
    Past46,
    Past47,
    Full,
}

fn lighting_3way_sync() -> ThreeWaySync {
    static MODE: OnceLock<ThreeWaySync> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("CAIPI_LIGHTING_3WAY_SYNC") {
        Ok(val) => match val.trim().to_ascii_lowercase().as_str() {
            "none" | "0" | "off" => ThreeWaySync::None,
            "past46" | "46" => ThreeWaySync::Past46,
            "past47" | "47" => ThreeWaySync::Past47,
            "full" | "all" => ThreeWaySync::Full,
            _ => ThreeWaySync::None,
        },
        Err(_) => ThreeWaySync::None,
    })
}

fn lighting_prof_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        matches!(
            std::env::var("CAIPI_LIGHTING_PROF").ok().as_deref().map(str::trim),
            Some("1" | "true" | "on" | "yes")
        )
    })
}

// ============================================================================
// Target #4 — Parallel Split of Lighting Phase (`phase=1`, `0x15b4aa0`/`0x15b4ab0`)
// ============================================================================
// Splits `0x15b4ab0` at the exact RT-depth=0, crossing-branches=0 boundary
// before Marker `0x49` (`0x15b5c3c`):
//   - Part A (`0x3e..0x48`): executes Prolog, Markers `0x3e..0x48`, signals
//     `PAST_46` at `0x47` (`0x15b58ae`) and `PART_A_DONE` at `0x49` (`0x15b5c66`),
//     then jumps directly to Epilog (`0x15b6d84`).
//   - Part B (`0x49..0x53`): injected right after Part A in `run_phases`'s list
//     so the engine's own `subrender_exec_task` allocates adjacent GPU command lists
//     in exact submission order (`task[k]` then `task[k+1]`) with native
//     `title_tex_track` cross-list barrier resolution. Executes Prolog, binds
//     per-thread `gctx` globals (`0x50ccb70`, `0x1d9c50`, `0x1d9cf0`), sets
//     `rdi = rbx`, jumps to `0x15b5c3c`, runs `0x49..0x4b` concurrently with
//     Part A, waits for `PAST_46` before `49b` (`0x15b6207`) and `PART_A_DONE`
//     before `0x4e` (`0x15b644a`), then completes `0x4e..0x53` + Epilog.

#[repr(C, align(64))]
struct RagePhase {
    dep_sem: usize,  // +0x00
    fn_ptr: usize,   // +0x08
    this_ptr: usize, // +0x10
    arg_u32: u32,    // +0x18
    phase_id: u32,   // +0x1C
    _pad: [u64; 4],  // +0x20..+0x40
}

static mut PART_B_PHASE: RagePhase = RagePhase {
    dep_sem: 0,
    fn_ptr: 0,
    this_ptr: 0,
    arg_u32: 0,
    phase_id: 1,
    _pad: [0; 4],
};

static mut PART_C_PHASE: RagePhase = RagePhase {
    dep_sem: 0,
    fn_ptr: 0,
    this_ptr: 0,
    arg_u32: 0,
    phase_id: 1,
    _pad: [0; 4],
};

static SPLIT_INSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SPLIT_3WAY_INSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SPLIT_ACTIVE_THIS_FRAME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SPLIT_3WAY_ACTIVE_THIS_FRAME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SPLIT_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PAST_46_FAST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static PAST_47_FAST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static PART_A_DONE_FAST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static PART_B_DONE_FAST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
// (epoch, past_46, past_47, part_a_done, part_b_done)
static LIGHT_SYNC: (std::sync::Mutex<(u64, bool, bool, bool, bool)>, std::sync::Condvar) =
    (std::sync::Mutex::new((0, true, true, true, true)), std::sync::Condvar::new());

static ORIG_FREE_PHASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_MARKER_369A50: AtomicUsize = AtomicUsize::new(0);
static TITLE_TLS_INDEX: AtomicUsize = AtomicUsize::new(0);
#[unsafe(no_mangle)]
static LIGHT_MARKER_TARGET: AtomicUsize = AtomicUsize::new(0);
#[unsafe(no_mangle)]
static LIGHT_63B4_TARGET: AtomicUsize = AtomicUsize::new(0);

// Lightweight optional profiler counters (`CAIPI_LIGHTING_PROF=1`)
static LIGHT_PROF_FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LIGHT_PROF_A_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LIGHT_PROF_B_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LIGHT_PROF_C_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LIGHT_PROF_B_WAIT_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LIGHT_PROF_C_WAIT_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    /// 0 = normal/unsplit, 1 = Part A, 2 = Part B, 3 = Part C
    static TLS_LIGHT_ROLE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static TLS_LIGHT_EPOCH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[inline]
fn lighting_split_installed() -> bool {
    SPLIT_INSTALLED.load(Ordering::Acquire)
}

#[inline]
fn light_prof_now_us() -> u64 {
    static T0: OnceLock<std::time::Instant> = OnceLock::new();
    T0.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

#[inline]
unsafe fn read_tls_base() -> usize {
    let idx = TITLE_TLS_INDEX.load(Ordering::Relaxed);
    let table: *const usize;
    unsafe {
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) table, options(nostack, readonly, preserves_flags));
        *table.add(idx)
    }
}

fn light_sync_reset() -> u64 {
    let mut g = LIGHT_SYNC.0.lock().unwrap_or_else(|e| e.into_inner());
    g.0 = g.0.wrapping_add(1);
    g.1 = false;
    g.2 = false;
    g.3 = false;
    g.4 = false;
    let epoch = g.0;
    SPLIT_EPOCH.store(epoch, Ordering::Release);
    PAST_46_FAST.store(false, Ordering::Release);
    PAST_47_FAST.store(false, Ordering::Release);
    PART_A_DONE_FAST.store(false, Ordering::Release);
    PART_B_DONE_FAST.store(false, Ordering::Release);
    epoch
}

fn light_signal_past_46() {
    if PAST_46_FAST.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut g = LIGHT_SYNC.0.lock().unwrap_or_else(|e| e.into_inner());
    g.1 = true;
    LIGHT_SYNC.1.notify_all();
}

fn light_signal_past_47() {
    PAST_46_FAST.store(true, Ordering::Release);
    if PAST_47_FAST.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut g = LIGHT_SYNC.0.lock().unwrap_or_else(|e| e.into_inner());
    g.1 = true;
    g.2 = true;
    LIGHT_SYNC.1.notify_all();
}

fn light_signal_part_a_done() {
    PAST_46_FAST.store(true, Ordering::Release);
    PAST_47_FAST.store(true, Ordering::Release);
    if PART_A_DONE_FAST.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut g = LIGHT_SYNC.0.lock().unwrap_or_else(|e| e.into_inner());
    g.1 = true;
    g.2 = true;
    g.3 = true;
    LIGHT_SYNC.1.notify_all();
}

fn light_signal_part_b_done() {
    if PART_B_DONE_FAST.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut g = LIGHT_SYNC.0.lock().unwrap_or_else(|e| e.into_inner());
    g.4 = true;
    LIGHT_SYNC.1.notify_all();
}

fn light_wait_past_46() {
    let t0 = if lighting_prof_enabled() { light_prof_now_us() } else { 0 };
    if !PAST_46_FAST.load(Ordering::Acquire) {
        let my_epoch = TLS_LIGHT_EPOCH.with(|c| c.get());
        let mut g = LIGHT_SYNC.0.lock().unwrap_or_else(|e| e.into_inner());
        while g.0 == my_epoch && !g.1 {
            g = LIGHT_SYNC.1.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
    if t0 != 0 {
        LIGHT_PROF_B_WAIT_US.fetch_add(light_prof_now_us().saturating_sub(t0), Ordering::Relaxed);
    }
}

fn light_wait_part_c() {
    let mode = lighting_3way_sync();
    if mode == ThreeWaySync::None {
        return;
    }
    let t0 = if lighting_prof_enabled() { light_prof_now_us() } else { 0 };
    let ready_fast = || match mode {
        ThreeWaySync::None => true,
        ThreeWaySync::Past46 => PAST_46_FAST.load(Ordering::Acquire),
        ThreeWaySync::Past47 => PAST_47_FAST.load(Ordering::Acquire),
        ThreeWaySync::Full => PART_A_DONE_FAST.load(Ordering::Acquire) && PART_B_DONE_FAST.load(Ordering::Acquire),
    };
    if !ready_fast() {
        let my_epoch = TLS_LIGHT_EPOCH.with(|c| c.get());
        let mut g = LIGHT_SYNC.0.lock().unwrap_or_else(|e| e.into_inner());
        while g.0 == my_epoch
            && !match mode {
                ThreeWaySync::None => true,
                ThreeWaySync::Past46 => g.1,
                ThreeWaySync::Past47 => g.2,
                ThreeWaySync::Full => g.3 && g.4,
            }
        {
            g = LIGHT_SYNC.1.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
    if t0 != 0 {
        LIGHT_PROF_C_WAIT_US.fetch_add(light_prof_now_us().saturating_sub(t0), Ordering::Relaxed);
    }
}

fn light_wait_at_4e(role: u8) {
    if role != 2 {
        return;
    }
    let t0 = if lighting_prof_enabled() { light_prof_now_us() } else { 0 };
    if !PART_A_DONE_FAST.load(Ordering::Acquire) {
        let my_epoch = TLS_LIGHT_EPOCH.with(|c| c.get());
        let mut g = LIGHT_SYNC.0.lock().unwrap_or_else(|e| e.into_inner());
        while g.0 == my_epoch && !g.3 {
            g = LIGHT_SYNC.1.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
    if t0 != 0 {
        LIGHT_PROF_B_WAIT_US.fetch_add(light_prof_now_us().saturating_sub(t0), Ordering::Relaxed);
    }
}

static PART_B_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PART_C_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Entry point of the injected Part B `RagePhase`: invokes `0x15b4ab0` directly
/// so Prolog runs on Part B's worker thread and `caipi_light_at_3f` redirects to
/// `0x15b5c3c` (`Marker 0x49`). Distinct static counter prevents `/OPT:ICF`
/// folding with `lighting_part_c_entry`.
#[inline(never)]
extern "system" fn lighting_part_b_entry(this_ptr: usize, arg_u32: u32) -> u64 {
    PART_B_CALLS.fetch_add(1, Ordering::Relaxed);
    let base = LPT_BASE.load(Ordering::Relaxed);
    let body: extern "system" fn(usize, u32) -> u64 = unsafe { std::mem::transmute(base + 0x015B_4AB0) };
    body(this_ptr, arg_u32)
}

/// Entry point of the injected Part C `RagePhase`: invokes `0x15b4ab0` directly
/// so Prolog runs on Part C's worker thread and `caipi_light_at_3f` redirects to
/// `0x15b63ab` (`LockRT(1)` + `Marker 0x4e..0x53`).
#[inline(never)]
extern "system" fn lighting_part_c_entry(this_ptr: usize, arg_u32: u32) -> u64 {
    PART_C_CALLS.fetch_add(1, Ordering::Relaxed);
    let base = LPT_BASE.load(Ordering::Relaxed);
    let body: extern "system" fn(usize, u32) -> u64 = unsafe { std::mem::transmute(base + 0x015B_4AB0) };
    body(this_ptr, arg_u32)
}

/// Detour of `0x4ea5b20(mgr, phase)` (returns a completed `RagePhase` to the
/// title's intrusive free list). Prevents our static `PART_B_PHASE` / `PART_C_PHASE`
/// from ever entering the title's pool while still clearing `tls[0x10e8] = 0`.
extern "system" fn safe_free_phase(mgr: usize, phase: usize) -> u64 {
    if phase == (&raw const PART_B_PHASE) as usize || phase == (&raw const PART_C_PHASE) as usize {
        // SAFETY: matches `0x4ea5b43: mov qword ptr [rax + 0x10e8], 0`.
        unsafe {
            let tls = read_tls_base();
            *((tls + 0x10E8) as *mut usize) = 0;
        }
        return 0;
    }
    let orig: extern "system" fn(usize, usize) -> u64 = unsafe { std::mem::transmute(ORIG_FREE_PHASE.load(Ordering::Acquire)) };
    orig(mgr, phase)
}

/// Scans `run_phases(list)`'s 128-entry ring buffer and inserts `&PART_B_PHASE`
/// (and `&PART_C_PHASE` when 3-way split is enabled) immediately after `phase=1`
/// (`0x15b4aa0`, `dep_sem == 0`, parallel flag set). Returns `(split_active, three_way_active)`.
fn inject_lighting_split(list: usize, base: usize) -> (bool, bool) {
    if list == 0 || !lighting_split_enabled() {
        return (false, false);
    }
    let want_3way = SPLIT_3WAY_INSTALLED.load(Ordering::Acquire) && lighting_split_3way_enabled();
    let add_n = if want_3way { 2usize } else { 1usize };
    // SAFETY: called on the single Render thread at entry of `run_phases(list)`
    // before `run_phases` pops from the ring buffer.
    unsafe {
        let entries = (list + 0x50) as *mut usize;
        let write_ptr = (list + 0x450) as *mut u32;
        let read_idx = *((list + 0x454) as *const u32) as usize;
        let count_ptr = (list + 0x458) as *mut u32;
        let write_idx = write_ptr.read() as usize;
        let count = count_ptr.read() as usize;

        if count < 4 || count + add_n > 121 || (read_idx + count) % 128 != write_idx % 128 {
            return (false, false);
        }
        let flags = *((list + 0x530) as *const usize);
        if flags == 0 || *((flags + 4) as *const u32) == 0x8000_0000 {
            return (false, false);
        }

        let target_fn = base + 0x015B_4AA0;
        let part_b_addr = (&raw mut PART_B_PHASE) as usize;
        let part_c_addr = (&raw mut PART_C_PHASE) as usize;
        let mut found_j: Option<usize> = None;
        for j in 0..count {
            let slot = (read_idx + 1 + j) % 128;
            let phase = entries.add(slot).read();
            if phase == 0 || phase == part_b_addr || phase == part_c_addr {
                continue;
            }
            let dep_sem = (phase as *const usize).read();
            let fn_ptr = ((phase + 0x08) as *const usize).read();
            let phase_id = ((phase + 0x1C) as *const u32).read();
            if dep_sem == 0 && fn_ptr == target_fn && phase_id == 1 {
                found_j = Some(j);
                break;
            }
        }
        let Some(lj) = found_j else {
            return (false, false);
        };

        let src_phase = entries.add((read_idx + 1 + lj) % 128).read();
        let src_this = ((src_phase + 0x10) as *const usize).read();
        let src_arg = ((src_phase + 0x18) as *const u32).read();

        PART_B_PHASE.dep_sem = 0;
        PART_B_PHASE.fn_ptr = lighting_part_b_entry as *const () as usize;
        PART_B_PHASE.this_ptr = src_this;
        PART_B_PHASE.arg_u32 = src_arg;
        PART_B_PHASE.phase_id = 1;

        if want_3way {
            PART_C_PHASE.dep_sem = 0;
            PART_C_PHASE.fn_ptr = lighting_part_c_entry as *const () as usize;
            PART_C_PHASE.this_ptr = src_this;
            PART_C_PHASE.arg_u32 = src_arg;
            PART_C_PHASE.phase_id = 1;
        }

        for j in (lj + 1..count).rev() {
            let from = (read_idx + 1 + j) % 128;
            let to = (read_idx + 1 + j + add_n) % 128;
            entries.add(to).write(entries.add(from).read());
        }
        entries.add((read_idx + 1 + lj + 1) % 128).write(part_b_addr);
        if want_3way {
            entries.add((read_idx + 1 + lj + 2) % 128).write(part_c_addr);
        }
        write_ptr.write(((write_idx + add_n) % 128) as u32);
        count_ptr.write((count + add_n) as u32);

        light_sync_reset();
        (true, want_3way)
    }
}

/// Binds a static global CBV (`base + cbv_rva`) into `gctx + 0x5540` under the
/// engine's global var ID at `base + id_rva`, matching `0x3574440` / `0x1d9c50`.
#[inline]
unsafe fn bind_static_cbv(base: usize, gctx: usize, id_rva: usize, cbv_rva: usize) {
    unsafe {
        let id = *((base + id_rva) as *const u16) as u32;
        if id == 0 {
            return;
        }
        let slot = (id >> 2) as usize;
        let cbv = (base + cbv_rva) as u64;
        let cell = (gctx + 0x5540 + slot * 8) as *mut u64;
        if cell.read() != cbv {
            cell.write(cbv);
            let dirty = (gctx + 0x20) as *mut u64;
            dirty.write(dirty.read() | (0x1000u64 << (id & 3)));
            let notify: extern "system" fn(usize, u32, u32) = std::mem::transmute(base + 0x04DA_8E20);
            notify(gctx, id, 0);
            *((gctx + 0x70C0 + slot * 2) as *mut u16) = 0;
        }
    }
}

/// Called by `caipi_light_at_3f` (`0x15b4b71`). For Part B (`role == 2`) or
/// Part C (`role == 3`), binds the pure per-thread `gctx` deferred lighting
/// globals (zero draws) and returns `base + 0x15b5c3c` (`Marker 0x49`) for
/// Part B or `base + 0x15b63ab` (`LockRT(1)` + `0x4e..0x53`) for Part C.
extern "C" fn on_light_at_3f() -> usize {
    let role = TLS_LIGHT_ROLE.with(|c| c.get());
    if role != 2 && role != 3 {
        return 0;
    }
    let base = LPT_BASE.load(Ordering::Relaxed);
    // SAFETY: called on Part B/C's subrender worker after Prolog initialized TLS
    // and `gctx`; these helpers are verified pure per-thread `gctx` bindings
    // with zero draws and zero shared global writes.
    unsafe {
        let tls = read_tls_base();
        let gctx = *((tls + 0x12A8) as *const usize);
        // Depth copy (`0x11018c0`) is executed by Part A on GPU before Part B/C submits.
        *((tls + 0x973) as *mut u8) = 1;
        *((tls + 0x974) as *mut u32) = 0;
        // Stochastic RT Reflections per-thread TLS state set by Part A (`0x15b5723` ->
        // `0x358f5a0(0)` and `0x15b5728` -> `0x3598ef0`) and read by Part B (`0x3599560`,
        // `0x359a320`, `0x3591060`, `0x3595e10`, `0x3596520` Stochastic Reflections Upscale,
        // `0x4d57c0`, `0x3598130`) and Part C (`0x35db660` -> `0x55bef60`). Without these,
        // workers whose TLS had `0x9a4 == 0` or stale `0x9a0` skipped the second half of
        // `0x3599560` and took the fallback `0x3594660` branch instead of `0x3594a70`.
        *((tls + 0x9A0) as *mut u32) = 0;
        *((tls + 0x9A4) as *mut u8) = 1;
        *((tls + 0x9A5) as *mut u8) = 0;

        let bind_gbuffers: extern "system" fn(usize) = std::mem::transmute(base + 0x050D_0D10);
        let bind_depth_srv: extern "system" fn() = std::mem::transmute(base + 0x050C_CB70);
        let bind_cbv_1: extern "system" fn() = std::mem::transmute(base + 0x001D_9C50);
        let bind_cbv_2: extern "system" fn() = std::mem::transmute(base + 0x001D_9CF0);
        let bind_gi_cbv: extern "system" fn() = std::mem::transmute(base + 0x0357_4440);
        if gctx != 0 {
            bind_gbuffers(gctx);
            bind_static_cbv(base, gctx, 0x0876_A790, 0x0876_A750);
            bind_static_cbv(base, gctx, 0x0876_F2E0, 0x0876_F2A0);
        }
        bind_depth_srv();
        bind_cbv_1();
        bind_cbv_2();
        bind_gi_cbv();
    }
    if role == 3 {
        base + 0x015B_63AB
    } else {
        base + 0x015B_5C3C
    }
}

/// Called by `caipi_light_at_49` (`0x15b5c66`). For Part A (`role == 1`), signals
/// `PART_A_DONE` and returns `base + 0x15b6d84` so Part A jumps directly to Epilog.
extern "C" fn on_light_at_49() -> usize {
    if TLS_LIGHT_ROLE.with(|c| c.get()) != 1 {
        return 0;
    }
    light_signal_part_a_done();
    LPT_BASE.load(Ordering::Relaxed) + 0x015B_6D84
}

/// Called by `caipi_light_at_63b4` (`0x15b63b4: call 0x52d22e0`, right before
/// `LockRT(1)` + `Marker 0x4e..0x53`, at exact RT-depth=0).
/// - In 3-way split mode, Part B (`role == 2`) signals `PART_B_DONE` and jumps
///   directly to Epilog (`0x15b6d84`).
/// - Part C (`role == 3`) waits for the configured sync point before calling
///   `0x52d22e0` (`LockRT(1)`) and executing `0x4e..0x53`.
extern "C" fn on_light_at_63b4() -> usize {
    if !SPLIT_3WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire) {
        return 0;
    }
    let role = TLS_LIGHT_ROLE.with(|c| c.get());
    if role == 2 {
        light_signal_part_b_done();
        return LPT_BASE.load(Ordering::Relaxed) + 0x015B_6D84;
    }
    if role == 3 {
        light_wait_part_c();
    }
    0
}

/// Replaces `0x15b58ae: call 0x369a50` (`Marker 0x47`). Part A signals `PAST_46`.
extern "system" fn light_at_47(ctx: usize, marker_id: u32) -> u64 {
    if TLS_LIGHT_ROLE.with(|c| c.get()) == 1 {
        light_signal_past_46();
    }
    let f: extern "system" fn(usize, u32) -> u64 = unsafe { std::mem::transmute(LIGHT_MARKER_TARGET.load(Ordering::Relaxed)) };
    f(ctx, marker_id)
}

/// Replaces `0x15b5c14: call 0x369a50` (`Marker 0x48`). Part A signals `PAST_47`.
extern "system" fn light_at_48(ctx: usize, marker_id: u32) -> u64 {
    if TLS_LIGHT_ROLE.with(|c| c.get()) == 1 {
        light_signal_past_47();
    }
    let f: extern "system" fn(usize, u32) -> u64 = unsafe { std::mem::transmute(LIGHT_MARKER_TARGET.load(Ordering::Relaxed)) };
    f(ctx, marker_id)
}

/// Replaces `0x15b6207: call 0x3298510` (`49b`). Part B waits for `PAST_46`
/// before `0x25eed00` could touch ping-pong history `0x076b9000`.
extern "system" fn light_at_49b(a: usize, b: usize, c: usize, d: usize) -> u64 {
    if TLS_LIGHT_ROLE.with(|cell| cell.get()) == 2 {
        light_wait_past_46();
    }
    let f: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(LPT_BASE.load(Ordering::Relaxed) + 0x0329_8510) };
    f(a, b, c, d)
}

/// Replaces `0x15b644a: call 0x369a50` (`Marker 0x4e`). In 2-way mode, Part B
/// waits for `PART_A_DONE`; in 3-way mode, Part C syncs at `0x15b63b4` via
/// `CAIPI_LIGHTING_3WAY_SYNC` (default `none`).
extern "system" fn light_at_4e(ctx: usize, marker_id: u32) -> u64 {
    let role = TLS_LIGHT_ROLE.with(|c| c.get());
    if role == 2 || role == 3 {
        light_wait_at_4e(role);
    }
    let f: extern "system" fn(usize, u32) -> u64 = unsafe { std::mem::transmute(LIGHT_MARKER_TARGET.load(Ordering::Relaxed)) };
    f(ctx, marker_id)
}

/// Optional detour on `0x369a50` installed ONLY when `CAIPI_LIGHTING_PARITY` is
/// enabled, so every recorded draw/dispatch carries its exact lighting marker ID.
extern "system" fn light_parity_marker(ctx: usize, marker_id: u32) -> u64 {
    caipi_core::phase::parity_set_marker(marker_id as u8);
    let orig: extern "system" fn(usize, u32) -> u64 = unsafe { std::mem::transmute(ORIG_MARKER_369A50.load(Ordering::Acquire)) };
    orig(ctx, marker_id)
}

unsafe extern "C" {
    fn caipi_light_at_3f();
    fn caipi_light_at_49();
    fn caipi_light_at_63b4();
}

std::arch::global_asm!(
    "
    .globl caipi_light_at_3f
caipi_light_at_3f:
    push rcx
    push rdx
    sub rsp, 0x28
    call {on_3f}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {marker_target}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    mov rdi, rbx
    jmp rax

    .globl caipi_light_at_49
caipi_light_at_49:
    push rcx
    push rdx
    sub rsp, 0x28
    call {on_49}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {marker_target}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    jmp rax

    .globl caipi_light_at_63b4
caipi_light_at_63b4:
    push rcx
    push rdx
    sub rsp, 0x28
    call {on_63b4}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {target_63b4}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    jmp rax
    ",
    on_3f = sym on_light_at_3f,
    on_49 = sym on_light_at_49,
    on_63b4 = sym on_light_at_63b4,
    marker_target = sym LIGHT_MARKER_TARGET,
    target_63b4 = sym LIGHT_63B4_TARGET,
);

/// Replaces `0x43c430f: call 0x43c4370` in the subrender worker loop, placed
/// only when LPT, the lighting split, the parity verifier or the phase log is
/// on. With the lighting hooks ([`LIGHTING_HOOKS`]) the lighting phase
/// (`Part A`, `Part B`, and `Part C`) tracks split role / parity / profiling,
/// defers the ~3 ms once-per-frame `heap_buffers` sweep only while the split
/// is installed, and runs at `TIME_CRITICAL` only with `CAIPI_LIGHTING_BOOST`.
/// With the phase log every phase is timed (`caipi_core::phase`).
extern "system" fn lpt_exec_task(task: usize, gctx: usize, async_ctx: usize) -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> isize;
        fn GetThreadPriority(thread: isize) -> i32;
        fn SetThreadPriority(thread: isize, priority: i32) -> i32;
    }
    const THREAD_PRIORITY_ABOVE_NORMAL: i32 = 1;
    const THREAD_PRIORITY_TIME_CRITICAL: i32 = 15;
    const THREAD_PRIORITY_ERROR_RETURN: i32 = i32::MAX;
    let base = LPT_BASE.load(Ordering::Relaxed);
    let lighting_hooks = LIGHTING_HOOKS.load(Ordering::Relaxed);
    let phase_log = caipi_core::phase::log_on();
    let learning = caipi_core::phase::learning();
    let phase_pin_on = crate::critcore::phase_mode();
    let crit_boost_ids = crit_phase_boost_ids();
    if crate::critcore::enabled() && !phase_pin_on {
        crate::critcore::on_worker(caipi_core::phase::worker_index());
    }
    // SAFETY: `task` is a live record in `[0x9c3be60..]`; `[task]` is the phase object.
    let phase = if task != 0 && base != 0 && (lighting_hooks || phase_log || learning || phase_pin_on || !crit_boost_ids.is_empty()) { unsafe { (task as *const usize).read() } } else { 0 };
    // 0 = normal, 1 = Part A (split), 2 = Part B (split), 3 = Part C (3-way), 4 = Lighting (unsplit)
    let light_kind: u8 = if lighting_hooks && phase != 0 {
        // SAFETY: a live phase object: its function at +0x08.
        let fn_ptr = unsafe { ((phase + 0x08) as *const usize).read() };
        if phase == (&raw const PART_B_PHASE) as usize {
            2
        } else if phase == (&raw const PART_C_PHASE) as usize {
            3
        } else if fn_ptr.wrapping_sub(base) == 0x015B_4AA0 {
            if SPLIT_ACTIVE_THIS_FRAME.load(Ordering::Acquire) { 1 } else { 4 }
        } else {
            0
        }
    } else {
        0
    };
    // The phase log's key and function, read before the phase runs (the
    // title may give the object back to its pool inside it); the learned
    // phase times take the same.
    let log_phase = if (phase_log || learning) && phase != 0 {
        // SAFETY: a live phase object: its function at +0x08, its id at +0x1C.
        let (fn_rva, id) = unsafe { (((phase + 0x08) as *const usize).read().wrapping_sub(base) as u32, ((phase + 0x1C) as *const u32).read()) };
        Some(match light_kind {
            1 => (caipi_core::phase::KEY_LIGHT_A, fn_rva),
            // The parts' entries are ours; they run the title's body.
            2 => (caipi_core::phase::KEY_LIGHT_B, 0x015B_4AB0),
            3 => (caipi_core::phase::KEY_LIGHT_C, 0x015B_4AB0),
            _ => (caipi_core::phase::key_for(id), fn_rva),
        })
    } else {
        None
    };
    let is_lighting = light_kind != 0;
    // The heap pass is deferred only for the split's lists, as before the
    // hook was made optional; with the split off nothing changes it.
    let defer_heap = is_lighting && lighting_split_installed();
    if defer_heap {
        caipi_hle::set_defer_heap_pass(true);
    }
    let want_prio: Option<i32> = if is_lighting && lighting_boost_enabled() && light_kind != 3 {
        Some(THREAD_PRIORITY_TIME_CRITICAL)
    } else if !crit_boost_ids.is_empty() && phase != 0 {
        // SAFETY: live phase object; its id is at +0x1C.
        let pid = unsafe { ((phase + 0x1C) as *const u32).read() };
        crit_boost_ids.contains(&pid).then_some(THREAD_PRIORITY_ABOVE_NORMAL)
    } else {
        None
    };
    let prev_prio = if let Some(target_prio) = want_prio {
        // SAFETY: Win32 pseudo-handle for current thread.
        unsafe {
            let h = GetCurrentThread();
            let old = GetThreadPriority(h);
            if old != THREAD_PRIORITY_ERROR_RETURN && old < target_prio {
                SetThreadPriority(h, target_prio);
                Some(old)
            } else {
                None
            }
        }
    } else {
        None
    };

    if is_lighting {
        let tls_role = if matches!(light_kind, 1..=3) { light_kind } else { 0 };
        TLS_LIGHT_ROLE.with(|c| c.set(tls_role));
        TLS_LIGHT_EPOCH.with(|c| c.set(SPLIT_EPOCH.load(Ordering::Acquire)));
        let (parity_role, parity_start_marker) = match light_kind {
            2 => (2, 0x49),
            3 => (3, 0x49),
            _ => (1, 0x3e),
        };
        caipi_core::phase::parity_set_role(parity_role, parity_start_marker);
    }

    let t0 = if is_lighting && lighting_prof_enabled() { light_prof_now_us() } else { 0 };

    let _phase_pin = if phase_pin_on && phase != 0 {
        // SAFETY: live phase object; its id is at +0x1C.
        let id = unsafe { ((phase + 0x1C) as *const u32).read() };
        Some(crate::critcore::enter_phase(id))
    } else {
        None
    };
    // SAFETY: `base + 0x43c4370` is `subrender_exec_task`.
    let exec: extern "system" fn(usize, usize, usize) -> u64 = unsafe { std::mem::transmute(base + 0x43C_4370) };
    let log_start = if log_phase.is_some() { caipi_core::phase::now_us() } else { 0 };
    let res = exec(task, gctx, async_ctx);
    if let Some((key, fn_rva)) = log_phase {
        let end = caipi_core::phase::now_us();
        caipi_core::phase::task_end(key, fn_rva, log_start, end);
        caipi_core::phase::learn_run(key, log_start, end);
    }

    if is_lighting {
        // Deadlock-proof safety net: if Part A or Part B exits by any path, always unblock waiters.
        if light_kind == 1 {
            light_signal_part_a_done();
        } else if light_kind == 2 {
            light_signal_part_b_done();
        }
        TLS_LIGHT_ROLE.with(|c| c.set(0));
        caipi_core::phase::parity_set_role(0, 0);

        if t0 != 0 {
            let dt = light_prof_now_us().saturating_sub(t0);
            if dt >= 1000 {
                if light_kind == 2 {
                    LIGHT_PROF_B_US.fetch_add(dt, Ordering::Relaxed);
                } else if light_kind == 3 {
                    LIGHT_PROF_C_US.fetch_add(dt, Ordering::Relaxed);
                } else {
                    LIGHT_PROF_A_US.fetch_add(dt, Ordering::Relaxed);
                    let fr = LIGHT_PROF_FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
                    if fr % 120 == 0 {
                        let a_ms = LIGHT_PROF_A_US.swap(0, Ordering::Relaxed) as f64 / 120_000.0;
                        let b_ms = LIGHT_PROF_B_US.swap(0, Ordering::Relaxed) as f64 / 120_000.0;
                        let c_ms = LIGHT_PROF_C_US.swap(0, Ordering::Relaxed) as f64 / 120_000.0;
                        let wb_ms = LIGHT_PROF_B_WAIT_US.swap(0, Ordering::Relaxed) as f64 / 120_000.0;
                        let wc_ms = LIGHT_PROF_C_WAIT_US.swap(0, Ordering::Relaxed) as f64 / 120_000.0;
                        tracing::info!(
                            "LIGHTING_SPLIT_PROF (120fr): partA={a_ms:.2}ms partB={b_ms:.2}ms(wait={wb_ms:.2}ms) partC={c_ms:.2}ms(wait4e={wc_ms:.2}ms)"
                        );
                    }
                }
            }
        }

    }
    if let Some(old) = prev_prio {
        // SAFETY: restore original subrender worker priority.
        unsafe {
            SetThreadPriority(GetCurrentThread(), old);
        }
    }
    if defer_heap {
        caipi_hle::set_defer_heap_pass(false);
    }
    res
}

fn install_lpt_scheduler(s: &Subrender, base: usize) {
    if s.run_phases != 0x43C_38A0 {
        return;
    }
    // The native renderer puts the same ring of jobs in an order of its own
    // (`caipi-native`, `engine/order.rs`).
    if crate::native::asked() {
        tracing::info!("subrender LPT: off, the native renderer orders the recording jobs (CAIPI_NATIVE_RENDER)");
        return;
    }
    caipi_core::phase::parity_init();
    let lpt = lpt_mode() != LptMode::Off;
    match lpt_mode() {
        LptMode::Measured(n) => caipi_core::phase::learn_init(&format!("CAIPI_SUBRENDER_LPT=measured (the {n} heaviest independent phases hoisted)")),
        LptMode::Order => tracing::info!("subrender LPT: the phases of CAIPI_SUBRENDER_LPT_ORDER hoisted in its order: {:?}", lpt_order()),
        _ => {}
    }
    let crit_core = crate::critcore::init();
    if crit_core {
        caipi_core::phase::learn_init("CAIPI_CRIT_CORE");
    }
    let lighting = lpt || lighting_split_enabled() || caipi_core::phase::parity_active();
    let phase_log = caipi_core::phase::log_init();
    if !lighting && !phase_log && !crit_core {
        tracing::info!("subrender LPT: off, no worker hooks (CAIPI_SUBRENDER_LPT, CAIPI_LIGHTING_SPLIT, CAIPI_LIGHTING_PARITY, CAIPI_PHASE_LOG, CAIPI_CRIT_CORE)");
        return;
    }
    if phase_log && RUN_PHASES.load(Ordering::Acquire) == 0 {
        tracing::warn!("phase log: run_phases is not hooked (the title keeps its recording threads), so no report is made");
    }
    if crit_core && RUN_PHASES.load(Ordering::Acquire) == 0 {
        tracing::warn!("crit core: run_phases is not hooked (the title keeps its recording threads), so no frame is counted and no core is kept");
    }
    LPT_BASE.store(base, Ordering::Release);
    if let Some(tls_idx) = caipi_loader::title_tls_index() {
        TITLE_TLS_INDEX.store(tls_idx as usize, Ordering::Release);
    }
    LIGHT_MARKER_TARGET.store(base + 0x0036_9A50, Ordering::Release);
    LIGHT_63B4_TARGET.store(base + 0x052D_22E0, Ordering::Release);

    const WAKE_OLD: [u8; 5] = [0xE8, 0xB1, 0x18, 0xC4, 0xFB];
    const LOCK_OLD: [u8; 5] = [0xE8, 0xFA, 0x7A, 0xAD, 0x00];
    const EXEC_OLD: [u8; 5] = [0xE8, 0x5C, 0x00, 0x00, 0x00];
    // SAFETY: exact 5-byte `call rel32` sites verified in `run_phases` (`0x43c38a0`)
    // and worker loop (`0x43c4140`) before any title thread runs.
    unsafe {
        // The wake and lock hooks only reorder for LPT; off, they would pass
        // straight through.
        if lpt {
            if let Err(e) = caipi_loader::call_site(base + 0x43C_407A, &WAKE_OLD, lpt_defer_wake as *const () as usize) {
                tracing::warn!("subrender LPT: wake hook not placed: {e}");
                return;
            }
            if let Err(e) = caipi_loader::call_site(base + WAVE_LOCK_SITE, &LOCK_OLD, lpt_lock_and_wake as *const () as usize) {
                tracing::warn!("subrender LPT: lock hook not placed: {e}");
                return;
            }
            if DEFER_WAKE.asked() {
                install_defer_wake(base);
            }
        }
        match caipi_loader::call_site(base + 0x43C_430F, &EXEC_OLD, lpt_exec_task as *const () as usize) {
            Ok(()) => LIGHTING_HOOKS.store(lighting, Ordering::Release),
            Err(e) => tracing::warn!("subrender LPT: exec hook not placed: {e}"),
        }

        if caipi_core::phase::parity_active() {
            if let Err(e) = caipi_loader::detour_found(
                base + 0x0036_9A50,
                base + 0x0036_9A79,
                light_parity_marker as *const () as usize,
                &ORIG_MARKER_369A50,
            ) {
                tracing::warn!("lighting parity: marker hook not placed: {e}");
            } else {
                tracing::info!("lighting parity: marker hook installed");
            }
        }

        if lighting_split_enabled() && RUN_PHASES.load(Ordering::Acquire) != 0 {
            const AT_3F_OLD: [u8; 5] = [0xE8, 0xDA, 0x4E, 0xDB, 0xFE];
            const AT_47_OLD: [u8; 5] = [0xE8, 0x9D, 0x41, 0xDB, 0xFE];
            const AT_48_OLD: [u8; 5] = [0xE8, 0x37, 0x3E, 0xDB, 0xFE];
            const AT_49_OLD: [u8; 5] = [0xE8, 0xE5, 0x3D, 0xDB, 0xFE];
            const AT_49B_OLD: [u8; 5] = [0xE8, 0x04, 0x23, 0xCE, 0x01];
            const AT_63B4_OLD: [u8; 5] = [0xE8, 0x27, 0xBF, 0xD1, 0x03];
            const AT_4E_OLD: [u8; 5] = [0xE8, 0x01, 0x36, 0xDB, 0xFE];

            let free_ok = caipi_loader::detour_found(
                base + 0x04EA_5B20,
                base + 0x04EA_5B74,
                safe_free_phase as *const () as usize,
                &ORIG_FREE_PHASE,
            );
            let h1 = caipi_loader::call_site(base + 0x015B_4B71, &AT_3F_OLD, caipi_light_at_3f as *const () as usize);
            let h2 = caipi_loader::call_site(base + 0x015B_58AE, &AT_47_OLD, light_at_47 as *const () as usize);
            let h3 = caipi_loader::call_site(base + 0x015B_5C66, &AT_49_OLD, caipi_light_at_49 as *const () as usize);
            let h4 = caipi_loader::call_site(base + 0x015B_6207, &AT_49B_OLD, light_at_49b as *const () as usize);
            let h5 = caipi_loader::call_site(base + 0x015B_644A, &AT_4E_OLD, light_at_4e as *const () as usize);
            match (free_ok, h1, h2, h3, h4, h5) {
                (Ok(()), Ok(()), Ok(()), Ok(()), Ok(()), Ok(())) => {
                    SPLIT_INSTALLED.store(true, Ordering::Release);
                    let h6 = caipi_loader::call_site(base + 0x015B_5C14, &AT_48_OLD, light_at_48 as *const () as usize);
                    let h7 = caipi_loader::call_site(base + 0x015B_63B4, &AT_63B4_OLD, caipi_light_at_63b4 as *const () as usize);
                    if h6.is_ok() && h7.is_ok() {
                        SPLIT_3WAY_INSTALLED.store(true, Ordering::Release);
                        tracing::info!(
                            "lighting split: installed (3-way={} sync={:?}: Part A=0x3e..0x48, Part B=0x49..0x4b, Part C=0x15b63ab..0x53)",
                            lighting_split_3way_enabled(),
                            lighting_3way_sync()
                        );
                    } else {
                        tracing::warn!("lighting split: 3-way hooks failed ({h6:?}, {h7:?}); falling back to 2-way");
                    }
                }
                res => {
                    tracing::warn!("lighting split: hook failed, disabled: {res:?}");
                }
            }
        }
    }
    tracing::info!(
        "subrender LPT: installed (mode={:?}, lighting hooks={}, boost={}, phase log={phase_log}, wakes can be held={})",
        lpt_mode(),
        LIGHTING_HOOKS.load(Ordering::Acquire),
        lighting_boost_enabled(),
        DEFER_WAKE_READY.load(Ordering::Acquire)
    );
}

/// The function of `reset` as it was.
static RESET: AtomicUsize = AtomicUsize::new(0);

/// In place of the function that sets every element of an array to -1: the
/// function, then the same for the added threads' elements.
extern "system" fn reset(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RESET.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    if let Some(live) = LIVE.get() {
        let i = live.table.reset.1;
        let stride = live.table.tables[i].stride;
        // SAFETY: elements of an array of ours.
        live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, stride) });
    }
    result
}

/// After call `k` of `built`, whose rcx was `first`: the same for each
/// added thread's element, which lies as far behind the build's last as
/// its index says.
fn built(first: usize, k: usize) {
    let Some(live) = LIVE.get() else { return };
    let built = &live.table.built[k];
    let (count, _) = elements(built.by, 0);
    let rel = i32::from_le_bytes([built.call.bytes[1], built.call.bytes[2], built.call.bytes[3], built.call.bytes[4]]);
    let callee = (live.base + built.call.rva + 5).wrapping_add_signed(rel as isize);
    for &row in built.rows {
        let last = first.wrapping_add_signed(row);
        for (k, &index) in live.added.iter().enumerate() {
            let added = match built.into {
                Some(table) => live.homes[table] + element(built.by, k, index) * built.stride,
                None => last + (element(built.by, k, index) - (count - 1)) * built.stride,
            };
            // SAFETY: an element of an array of ours, or of an object the
            // title allocated as long as `grown` says; the function is the
            // one the title's call names, which takes the element only.
            unsafe {
                match built.act {
                    Act::Call => {
                        let call: extern "system" fn(usize) -> usize = std::mem::transmute(callee);
                        call(added);
                    }
                    Act::Copy => std::ptr::copy_nonoverlapping(last as *const u8, added as *mut u8, built.stride),
                }
            }
        }
    }
}

/// The functions that make and that refresh the slots' viewports, as they
/// were.
static VIEWPORTS_CREATE: AtomicUsize = AtomicUsize::new(0);
static VIEWPORTS_REFRESH: AtomicUsize = AtomicUsize::new(0);

/// The added threads' viewports of the table of seven: allocated if the
/// build's last is and they are not, and its bytes.
fn slot_viewports() {
    let Some(live) = LIVE.get() else { return };
    let v = &live.table.slot_viewports;
    let table = live.homes[v.table] as *mut usize;
    // SAFETY: the table of ours, as long as the highest index needs; the
    // title's allocator, on a thread of the title's.
    unsafe {
        let last = table.add(BUILT + 1).read();
        if last == 0 {
            return;
        }
        let allocate: extern "system" fn(usize) -> usize = std::mem::transmute(live.base + v.allocate);
        for &index in live.added {
            // A thread's slot, and the one after it.
            for entry in [index as usize + 1, index as usize + 2] {
                let mut viewport = table.add(entry).read();
                if viewport == 0 {
                    viewport = allocate(v.size);
                    if viewport == 0 {
                        continue;
                    }
                }
                std::ptr::copy_nonoverlapping(last as *const u8, viewport as *mut u8, v.size);
                table.add(entry).write(viewport);
            }
        }
    }
}

extern "system" fn viewports_create(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_CREATE.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

extern "system" fn viewports_refresh(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_REFRESH.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

/// The particle manager's three arrays at its end: (offset, bytes, fill).
fn particle_arrays(s: &Subrender) -> ([(usize, usize, u8); 3], usize) {
    let all = *s.added.iter().max().unwrap_or(&0) as usize + 1;
    let mut at = s.particles.size;
    let arrays = s.particles.arrays.map(|(_, stride, fill)| {
        let array = (at, all * stride, fill);
        at += (all * stride).next_multiple_of(8);
        array
    });
    (arrays, at.next_multiple_of(16))
}

/// The particle manager's constructor as it was.
static PARTICLES: AtomicUsize = AtomicUsize::new(0);

/// In place of the particle manager's constructor: the constructor, then
/// the arrays at the object's end filled as it fills the build's.
extern "system" fn particles(this: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(PARTICLES.load(Ordering::Acquire)) };
    let result = original(this, b, c, d);
    if let Some(live) = LIVE.get() {
        for (at, bytes, fill) in particle_arrays(live.table).0 {
            // SAFETY: the object is allocated as long as these arrays need.
            unsafe { std::ptr::write_bytes((this + at) as *mut u8, fill, bytes) };
        }
    }
    result
}

/// The async queue's length with an event for every slot.
fn async_queue_size(s: &Subrender) -> usize {
    (s.async_queue.events_at + (*s.added.iter().max().unwrap_or(&0) as usize + 2) * 8).next_multiple_of(16)
}

/// In place of the call of the async queue's constructor: the call, then
/// an event for every slot behind the build's six.
extern "system" fn async_queue(this: usize, b: usize, c: usize, d: usize) -> usize {
    let Some(live) = LIVE.get() else { return 0 };
    let q = &live.table.async_queue;
    let rel = i32::from_le_bytes([q.construct.bytes[1], q.construct.bytes[2], q.construct.bytes[3], q.construct.bytes[4]]);
    let target = (live.base + q.construct.rva + 5).wrapping_add_signed(rel as isize);
    // SAFETY: the constructor the title's call names, and its own maker of
    // these events; the object is allocated as long as the events need.
    unsafe {
        let constructor: extern "system" fn(usize, usize, usize, usize) -> usize = std::mem::transmute(target);
        let result = constructor(this, b, c, d);
        let create: extern "system" fn() -> usize = std::mem::transmute(live.base + q.event_create);
        for slot in BUILT + 1..(async_queue_size(live.table) - q.events_at) / 8 {
            ((this + q.events_at + slot * 8) as *mut usize).write(create());
        }
        result
    }
}

/// `mov byte [rax + flag], 1` as the title has it, then the index byte:
/// the thread's number (sil) for the build's five, an added one's from
/// `added`, which are consecutive.
fn index_store_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.index_store.old.to_vec();
    stub.extend([0x40, 0x80, 0xFE, BUILT as u8, 0x72, 0x04]); // cmp sil, 5; jb +4
    stub.extend([0x40, 0x80, 0xC6, s.added[0] - BUILT as u8]); // add sil, first - 5
    stub.extend([0x40, 0x88, 0xB0]); // mov [rax + index], sil
    stub.extend((s.index_at as u32).to_le_bytes());
    stub.push(0xC3);
    stub
}

/// `movzx r10d, byte [rax + index]` as the title has it, then the
/// thread's number from an added thread's index byte.
fn tag_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.tag_index.old.to_vec();
    stub.extend([0x41, 0x80, 0xFA, s.added[0], 0x72, 0x04]); // cmp r10b, first; jb +4
    stub.extend([0x41, 0x83, 0xEA, s.added[0] - BUILT as u8]); // sub r10d, first - 5
    stub.push(0xC3);
    stub
}

/// The recording threads to run, if more than the build's: what
/// `CAIPI_SUBRENDER_WORKERS` asks for, else `most`. `auto`: half the logical
/// processors, from the build's five to `most` ([`auto_workers`]).
fn asked(most: usize) -> Option<usize> {
    let Ok(text) = std::env::var("CAIPI_SUBRENDER_WORKERS") else {
        return (most > BUILT).then_some(most);
    };
    if text.trim().eq_ignore_ascii_case("auto") {
        let logical = std::thread::available_parallelism().map_or(16, |n| n.get());
        let n = auto_workers(logical, most);
        tracing::info!(logical, threads = n, "recording threads: CAIPI_SUBRENDER_WORKERS=auto");
        return (n > BUILT).then_some(n);
    }
    match text.trim().parse::<usize>() {
        Ok(n) if n == BUILT => None,
        Ok(n) if (BUILT + 1..=most).contains(&n) => Some(n),
        _ => {
            tracing::warn!("recording threads: CAIPI_SUBRENDER_WORKERS={text} is not {BUILT} to {most}; the title keeps its {BUILT}");
            None
        }
    }
}

/// `CAIPI_SUBRENDER_WORKERS=auto` on `logical` processors: half of them,
/// from the build's [`BUILT`] to `most`. Sixteen logical processors or
/// more get `most` (eight), as unset; a 6-core, 12-thread processor six,
/// 8 logical processors the build's five. On a processor that small every
/// recording thread past its cores only takes turns with the title's job
/// threads and the translators, and a turn lost by the thread with the
/// frame's longest phase is the frame's.
fn auto_workers(logical: usize, most: usize) -> usize {
    (logical / 2).clamp(BUILT, most.max(BUILT))
}

/// Gives the title in the image at `base` the recording threads
/// [`asked`] says, if it is a build we have the table
/// for. Call before any other hook is placed (a detour's moved
/// instructions would keep an address this aims elsewhere) and before the
/// title runs.
pub fn recording_threads(blake3_hex: &str, base: usize) {
    let Some(s) = caipi_game::hooks::hooks(blake3_hex).and_then(|h| h.subrender) else {
        tracing::warn!("hook: none for this build (recording threads); the title keeps its {BUILT}");
        return;
    };
    // Eight at most: a recording thread's context takes a bit of a byte.
    let Some(threads) = asked((BUILT + s.added.len().min(caipi_loader::MAX_ADDED)).min(8)) else {
        install_lpt_scheduler(s, base);
        return;
    };
    let added = &s.added[..threads - BUILT];
    let Some(tls) = caipi_loader::title_tls_index() else {
        tracing::warn!("recording threads: the title's TLS index is not known; the title keeps its {BUILT}");
        return;
    };
    let highest = *s.added.iter().max().unwrap_or(&0);

    // 1. The arrays.
    let moved: Vec<caipi_loader::Moved> = s
        .tables
        .iter()
        .map(|t| caipi_loader::Moved { rva: t.rva as u32, len: t.len as u32, room: room(t, highest) as u32, sites: t.sites, extra: t.extra, fields: t.fields })
        .collect();
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`; no title code has run and no hook is placed.
    let homes = match unsafe { caipi_loader::move_data(base, &moved) } {
        Ok(homes) => homes,
        Err(e) => {
            tracing::warn!("recording threads: the title's arrays not moved: {e}; the title keeps its {BUILT}");
            return;
        }
    };
    let sites: u32 = s.tables.iter().map(|t| t.sites).sum();
    tracing::debug!("hook: recording threads: {} arrays moved, {sites} instructions aimed at them", s.tables.len());
    let live = LIVE.get_or_init(|| Live { table: s, base, homes, added });
    for (i, t) in s.tables.iter().enumerate() {
        if t.fill == Fill::Ones {
            // SAFETY: elements of an array of ours.
            live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, t.stride) });
        }
    }

    match place(s, base, tls, threads) {
        Ok(replayed) => {
            LPT_THREADS.store(threads as u32, Ordering::Release);
            install_lpt_scheduler(s, base);
            tracing::info!(
                "recording threads: {threads} (index bytes {added:?} for the added ones), {replayed} setters reach each; async compute off"
            );
        }
        Err(e) => tracing::warn!("recording threads: {e}; the title keeps its {BUILT}"),
    }
}

/// Wave-lock seam (`0x43C3B41`) used when native renderer owns scheduling and `async_lend` is active.
extern "system" fn async_lend_wave_lock(mutex: usize) -> usize {
    let base = ASYNC_SEAM_BASE.load(Ordering::Relaxed);
    // SAFETY: `base + 0x4E9B640` is the subrender queue mutex lock function.
    let lock_fn: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(base + 0x4E9_B640) };
    let res = lock_fn(mutex);
    if crate::async_lend::is_armed_fast() && base != 0 {
        // SAFETY: we exclusively hold `queue_mutex` at the start of the flush loop.
        unsafe {
            let ring = (base + 0x9C3_BA30) as *const usize;
            let read_idx = ((base + 0x9C3_BE4C) as *const u32).read_volatile() as usize;
            let count = ((base + 0x9C3_BE50) as *const u32).read_volatile() as usize;
            if count > 0 && count <= 128 {
                let bounded = (0..count).take_while(|&j| ring.add((read_idx + 1 + j) & 127).read() != 0).count();
                crate::async_lend::record_wave_order(base, read_idx, bounded);
            }
        }
    }
    res
}

/// Worker pop callback registered into `caipi_native::set_pop_hook` (`0x43C42AC`).
/// Returns `true` if `async_lend` replaced the ring head or temporarily unlocked `queue_mutex`.
fn async_lend_on_pop(mutex: usize) -> bool {
    let base = ASYNC_SEAM_BASE.load(Ordering::Relaxed);
    if base == 0 || !crate::async_lend::is_armed_fast() {
        return false;
    }
    !matches!(
        crate::async_lend::ensure_loan_for_head_pop(base, mutex),
        crate::async_lend::PopOutcome::KeptHead
    )
}

/// Worker task-exec seam (`0x43C430F -> call 0x43C4370`) for native renderer + `async_lend`.
extern "system" fn async_lend_exec_task(task: usize, gctx: usize, async_ctx: usize) -> u64 {
    let base = ASYNC_SEAM_BASE.load(Ordering::Relaxed);
    // SAFETY: `base + 0x43C4370` is `subrender_exec_task`.
    let exec: extern "system" fn(usize, usize, usize) -> u64 = unsafe { std::mem::transmute(base + 0x43C_4370) };
    if !crate::async_lend::is_active_for_exec_fast() {
        if crate::async_lend::active()
            && let Some(stale) = crate::async_lend::take_tls_loan()
        {
            crate::async_lend::rollback_loan_for_requeue(stale);
        }
        return exec(task, gctx, async_ctx);
    }
    struct LoanDropGuard(Option<crate::async_lend::ActiveLoan>);
    impl Drop for LoanDropGuard {
        fn drop(&mut self) {
            if let Some(loan) = self.0.take() {
                crate::async_lend::release_loan(loan);
            }
        }
    }
    struct ScopedTaskGuard(Option<crate::async_lend::ScopedTaskToken>);
    impl Drop for ScopedTaskGuard {
        fn drop(&mut self) {
            if let Some(tok) = self.0.take() {
                let _ = crate::async_lend::finish_scoped_task(tok);
            }
        }
    }
    let is_scoped = crate::async_lend::is_scoped_task(base, task);
    let mut loaned = match crate::async_lend::take_tls_loan() {
        Some(l) if !is_scoped && l.task == task => Some(l),
        Some(stale) => {
            crate::async_lend::rollback_loan_for_requeue(stale);
            if is_scoped { None } else { crate::async_lend::reserve_loan_for_exec(base, task) }
        }
        None if is_scoped => None,
        None => crate::async_lend::reserve_loan_for_exec(base, task),
    };
    if let Some(ref mut loan) = loaned {
        crate::async_lend::bind_loan_partners(loan, gctx);
    }
    let effective_async = loaned.map_or(async_ctx, |l| l.async_ctx);
    let _loan_guard = LoanDropGuard(loaned);
    let mut scoped_guard = if is_scoped {
        ScopedTaskGuard(crate::async_lend::begin_scoped_task(base, task, gctx))
    } else {
        ScopedTaskGuard(None)
    };
    crate::async_lend::guard_producer_has_loan(base, task, effective_async);
    let lend_gen = crate::async_order_ring::current_generation();
    let lend_ow = if task != 0 { crate::async_lend::read_task_order_word(task) } else { None };
    let r = exec(task, gctx, effective_async);
    let scope_ran = scoped_guard.0.take().is_some_and(crate::async_lend::finish_scoped_task);
    drop(_loan_guard);
    crate::async_lend::on_task_done(base, lend_gen, lend_ow, effective_async != 0 || scope_ran);
    r
}

/// Installs the 3 scheduler seams (`0x43C3B41`, `0x43C430F`, and `caipi_native` pop/status hooks)
/// required by `async_lend` when running with the native renderer.
///
/// # Safety
/// Must be called after `async_lend::install` and `native::install`, before any title thread starts.
pub(crate) unsafe fn install_async_lend_seams(base: usize, native: bool) -> Result<(), String> {
    if !native {
        return Ok(());
    }
    ASYNC_SEAM_BASE.store(base, Ordering::Release);
    const LOCK_OLD: [u8; 5] = [0xE8, 0xFA, 0x7A, 0xAD, 0x00];
    const EXEC_OLD: [u8; 5] = [0xE8, 0x5C, 0x00, 0x00, 0x00];
    // SAFETY: exact verified call sites in `run_phases` (`0x43C3B41`) and worker loop (`0x43C430F`).
    unsafe {
        caipi_loader::call_site(base + WAVE_LOCK_SITE, &LOCK_OLD, async_lend_wave_lock as *const () as usize)
            .map_err(|e| format!("async_lend wave lock at +{WAVE_LOCK_SITE:#x}: {e}"))?;
        caipi_loader::call_site(base + 0x43C_430F, &EXEC_OLD, async_lend_exec_task as *const () as usize)
            .map_err(|e| format!("async_lend exec hook at +0x43c430f: {e}"))?;
    }
    caipi_native::set_pop_hook(async_lend_on_pop);
    caipi_native::set_status_hook(crate::async_lend::status_line);
    tracing::info!("async_lend: native scheduler seams installed (0x43c3b41, 0x43c430f, order::pop_hook)");
    Ok(())
}

/// Steps 3 to 5, the count last: with any of them missing the title keeps
/// its five threads.
fn place(s: &'static Subrender, base: usize, tls: u32, threads: usize) -> Result<usize, String> {
    // SAFETY (every call below): the table is for this exact image (its
    // hash), mapped at `base`; each patch compares the bytes it replaces,
    // each detour decodes the function it is placed in, and no title code
    // runs yet.
    let patch = |what: &str, rva: usize, old: &[u8], new: &[u8]| unsafe {
        caipi_loader::patch(base + rva, old, new).map_err(|e| format!("{what} at title+{rva:#x} not patched: {e}"))
    };
    let ends = |starts: &[usize]| -> Result<Vec<(usize, usize)>, String> {
        let rvas: Vec<u32> = starts.iter().map(|&f| f as u32).collect();
        unsafe { caipi_loader::function_ends(base, &rvas) }
            .iter()
            .zip(starts)
            .map(|(end, &start)| end.map(|end| (base + start, base + end as usize)).ok_or(format!("title+{start:#x} is no function of the image")))
            .collect()
    };
    let detour = |what: &str, rva: usize, hook: usize, original: &AtomicUsize| -> Result<(), String> {
        let (start, end) = ends(&[rva])?[0];
        unsafe { caipi_loader::detour_found(start, end, hook, original) }.map_err(|e| format!("{what} at title+{rva:#x} not placed: {e}"))
    };
    let with_last = |site: &caipi_game::subrender::Site, last: &[u8]| -> Vec<u8> {
        let mut new = site.old.to_vec();
        let at = new.len() - last.len();
        new[at..].copy_from_slice(last);
        new
    };

    // 3. The setters.
    caipi_loader::replay_bytes(tls, s.flag_at, s.index_at);
    let dirty = LIVE.get().map_or(0, |live| live.homes[s.dirty_words]);
    caipi_loader::replay_dirty(std::array::from_fn(|row| dirty + s.tables[s.dirty_words].rows[row]));
    let starts: Vec<usize> = s.replay.iter().map(|&(start, _)| start).collect();
    let functions: Vec<(usize, usize, u32)> = ends(&starts)?.iter().zip(s.replay).map(|(&(start, end), &(_, dirty))| (start, end, dirty)).collect();
    let failed = unsafe { caipi_loader::replay_install(&functions) };
    if let Some((at, e)) = failed.first() {
        return Err(format!("{} of {} setters not detoured, the first at {at:#x}: {e}", failed.len(), s.replay.len()));
    }

    // 5. Arrays inside objects, and elements the title constructs.
    let p = &s.particles;
    let (arrays, size) = particle_arrays(s);
    patch("the particle manager's size", p.alloc.rva, p.alloc.old, &with_last(&p.alloc, &(size as u32).to_le_bytes()))?;
    patch("the particle manager's size", p.free.rva, p.free.old, &with_last(&p.free, &(size as u32).to_le_bytes()))?;
    detour("the particle manager's constructor", p.constructor, particles as *const () as usize, &PARTICLES)?;
    for &(rva, array) in p.uses {
        patch("a particle array's offset", rva, &(p.arrays[array].0 as u32).to_le_bytes(), &(arrays[array].0 as u32).to_le_bytes())?;
    }
    let q = &s.async_queue;
    let size = (async_queue_size(s) as u32).to_le_bytes();
    patch("the async queue's size", q.alloc.rva, q.alloc.old, &with_last(&q.alloc, &size))?;
    patch("the async queue's size", q.free.rva, q.free.old, &with_last(&q.free, &size))?;
    unsafe { caipi_loader::call_site(base + q.construct.rva, &q.construct.bytes, async_queue as *const () as usize) }
        .map_err(|e| format!("the async queue's constructor call not replaced: {e}"))?;
    for (k, b) in s.built.iter().enumerate() {
        unsafe { caipi_loader::call_after(base + b.call.rva, &b.call.bytes, built, k) }
            .map_err(|e| format!("the call at title+{:#x} not replaced: {e}", b.call.rva))?;
    }
    for (site, size) in s.grown {
        patch("an object's size", site.rva, site.old, &with_last(site, &size.to_le_bytes()))?;
    }
    detour("the slot viewports' maker", s.slot_viewports.create, viewports_create as *const () as usize, &VIEWPORTS_CREATE)?;
    detour("the slot viewports' refresh", s.slot_viewports.refresh, viewports_refresh as *const () as usize, &VIEWPORTS_REFRESH)?;
    detour("the reset of an array", s.reset.0, reset as *const () as usize, &RESET)?;

    // 4. Counted or encoded by thread.
    unsafe { caipi_loader::call_stub(base + s.tag_index.rva, s.tag_index.old, &tag_stub(s)) }
        .map_err(|e| format!("the waiter's tag at title+{:#x} not patched: {e}", s.tag_index.rva))?;
    unsafe { caipi_loader::call_stub(base + s.index_store.rva, s.index_store.old, &index_store_stub(s)) }
        .map_err(|e| format!("the index byte's store at title+{:#x} not patched: {e}", s.index_store.rva))?;
    // Every rank the table of ours has an entry for; the title fills as
    // many as it has threads and the rest stay 0, which is what a rank
    // without an entry gets.
    for bound in &s.rank_bounds {
        patch("a rank bound", bound.rva, bound.old, &with_last(bound, &[(BUILT + s.added.len() - 1) as u8]))?;
    }
    let routines: [unsafe extern "C" fn(); 6] = [
        caipi_track_load_first,
        caipi_track_store_first,
        caipi_track_clear_second,
        caipi_track_load_second,
        caipi_track_store_second,
        caipi_track_clear_first,
    ];
    for (site, routine) in s.track_slots.iter().zip(routines) {
        // `jmp [rip]` and the routine's address: the title's call of the
        // stub goes on into the routine, which returns to the title.
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { caipi_loader::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a state record's slot at title+{:#x} not patched: {e}", site.rva))?;
    }
    let views: [unsafe extern "C" fn(); 2] = [caipi_shadow_view_r12, caipi_shadow_view_r15];
    for (site, routine) in s.shadow_views.iter().zip(views) {
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { caipi_loader::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a shadow map's view at title+{:#x} not patched: {e}", site.rva))?;
    }
    unsafe { caipi_loader::call_after(base + s.track_made.rva, &s.track_made.bytes, track_made, 0) }
        .map_err(|e| format!("the state record's clearing at title+{:#x} not replaced: {e}", s.track_made.rva))?;
    patch("the contexts' slot mask", s.context_slots.rva, s.context_slots.old, &with_last(&s.context_slots, &[((1u32 << threads) - 1) as u8]))?;
    detour("frame_run_render_phases", s.run_phases, run_phases as *const () as usize, &RUN_PHASES)?;
    patch("async compute's switch", s.async_compute.rva, s.async_compute.old, &with_last(&s.async_compute, &[0]))?;
    patch("the count", s.count.rva, s.count.old, &with_last(&s.count, &(threads as u32).to_le_bytes()))?;
    Ok(s.replay.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use caipi_core::phase::{KEY_LIGHT_A, KEY_LIGHT_B};

    #[test]
    fn held_wakes_are_made_once_after_the_sentinels() {
        let (pending, deferred) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let events: [AtomicUsize; 16] = [const { AtomicUsize::new(0) }; 16];
        for (slot, event) in events.iter().zip([0x10, 0x20, 0, 0x40, 0x50, 0x60]) {
            slot.store(event, Ordering::Relaxed);
        }
        pending.store(6, Ordering::Relaxed);
        let mut woken = Vec::new();
        // The first sentinel's lock holds the wave's wakes back.
        assert_eq!(defer_wakes(&pending, &deferred), 6);
        // The later sentinels' locks find no pending wave and wake nobody.
        assert_eq!(pending.load(Ordering::Relaxed), 0);
        assert_eq!(take_wakes(&pending, &events, |event| woken.push(event)), 0);
        assert!(woken.is_empty());
        // The first wait makes them all, in order, null events left out.
        assert_eq!(take_wakes(&deferred, &events, |event| woken.push(event)), 6);
        assert_eq!(woken, [0x10, 0x20, 0x40, 0x50, 0x60]);
        // Once: the waits for the wave's other tasks make none again.
        assert_eq!(take_wakes(&deferred, &events, |event| woken.push(event)), 0);
        assert_eq!(woken.len(), 5);
        // A length past the buffer cannot read past it.
        deferred.store(99, Ordering::Relaxed);
        assert_eq!(take_wakes(&deferred, &events, |_| {}), events.len());
    }

    #[test]
    fn wakes_are_not_held_on_a_tight_or_inconsistent_queue() {
        // Eight workers, forty tasks queued; a wrapped ring.
        assert!(may_defer_wake(8, 8, 40, 10, 50));
        assert!(may_defer_wake(8, 8, 30, 120, 22));
        // The sentinels must all fit: the title drops one it has no room for.
        assert!(may_defer_wake(8, 8, 120, 0, 120));
        assert!(!may_defer_wake(8, 8, 121, 0, 121));
        assert!(may_defer_wake(6, 6, 122, 100, 94));
        assert!(!may_defer_wake(6, 6, 123, 100, 95));
        assert!(!may_defer_wake(1, 1, 128, 5, 5));
        // Indices that do not describe the ring.
        assert!(!may_defer_wake(8, 8, 40, 10, 51));
        assert!(!may_defer_wake(8, 8, 40, 128, 40));
        assert!(!may_defer_wake(8, 8, 40, 10, 178));
        assert!(!may_defer_wake(8, 8, u32::MAX as usize, 10, 9));
        // Buffered wakes that are not one for each of the wave's workers
        // (a count that changed), none, and more than the buffer has.
        assert!(!may_defer_wake(5, 8, 40, 10, 50));
        assert!(!may_defer_wake(8, 5, 40, 10, 50));
        assert!(!may_defer_wake(0, 0, 40, 10, 50));
        assert!(!may_defer_wake(8, 0, 40, 10, 50));
        assert!(!may_defer_wake(17, 17, 40, 10, 50));
    }

    /// The bytes compared before a wake is held say what
    /// [`lpt_wake_wave`] relies on: every way out of the sentinel loop leads
    /// to the hooked wait, and the queue's words are those it reads.
    #[test]
    fn the_checked_code_leads_from_the_sentinels_to_the_wait() {
        let [semaphore, mark, entry, push, end, wait, wrapper] = &DEFER_WAKE_CHECKS;
        // The address a rip-relative operand or branch at `at` names, its
        // instruction ending `tail` bytes after the displacement.
        let rel32 = |check: &ByteCheck, at: usize, tail: usize| {
            let rel = i32::from_le_bytes(check.expected[at..at + 4].try_into().unwrap());
            (check.rva + at + 4 + tail).wrapping_add_signed(rel as isize)
        };
        // No workers: straight to the waits. Else the loop, which begins
        // with the hooked lock and is checked from right behind it.
        assert_eq!(rel32(entry, 2, 1), WAVE_WORKERS_RVA);
        assert_eq!(rel32(entry, 19, 0), wait.rva);
        assert_eq!(entry.rva + entry.expected.len(), WAVE_LOCK_SITE);
        assert_eq!(push.rva, WAVE_LOCK_SITE + 5);
        // The sentinel's semaphore fills the gap up to the loop's end, and the
        // worker's mark is code of its own.
        assert_eq!(push.rva + push.expected.len(), semaphore.rva);
        assert_eq!(semaphore.rva + semaphore.expected.len(), end.rva);
        assert!(mark.rva > wrapper.rva || mark.rva + mark.expected.len() <= entry.rva);
        // The queue's words and the ring's length.
        assert_eq!(rel32(push, 2, 0), QUEUE_COUNT_RVA);
        assert_eq!(u32::from_le_bytes(push.expected[7..11].try_into().unwrap()) as usize, QUEUE_RING_LEN);
        assert_eq!(rel32(push, 19, 0), QUEUE_WRITE_RVA);
        assert_eq!(rel32(push, 51, 0), 0x09C3_BA30);
        assert_eq!(rel32(push, 76, 0), QUEUE_COUNT_RVA);
        // The mutex is left after every sentinel.
        assert_eq!(push.expected[80], 0xE8);
        assert_eq!(rel32(push, 81, 0), 0x04E9_B630);
        // One sentinel for each worker, then the waits.
        assert_eq!(rel32(end, 6, 0), WAVE_WORKERS_RVA);
        assert_eq!(rel32(end, 12, 0), WAVE_LOCK_SITE - 3);
        assert_eq!(rel32(end, 17, 0), wait.rva);
        assert_eq!(wait.rva + wait.expected.len(), WAVE_WAIT_SITE);
        // The wait the hook goes on to: for ever, on the event alone.
        let rel = i32::from_le_bytes(WAVE_WAIT_OLD[1..].try_into().unwrap());
        assert_eq!((WAVE_WAIT_SITE + 5).wrapping_add_signed(rel as isize), WAVE_WAIT_RVA);
        assert_eq!(wrapper.expected[..5], [0xBA, 0xFF, 0xFF, 0xFF, 0xFF]);
    }

    /// `CAIPI_SUBRENDER_WORKERS=auto`: half the logical processors, from the
    /// build's five to the most; 16 or more as unset.
    #[test]
    fn auto_recording_threads_are_half_the_processors() {
        for (logical, threads) in [(4, 5), (8, 5), (10, 5), (12, 6), (14, 7), (16, 8), (24, 8), (64, 8)] {
            assert_eq!(auto_workers(logical, 8), threads, "{logical} logical processors");
        }
        // A build with fewer added slots caps it as unset would.
        assert_eq!(auto_workers(16, 7), 7);
        assert_eq!(auto_workers(16, BUILT), BUILT);
    }

    /// `CAIPI_SUBRENDER_LPT_DEPS`: listed phases go first within their own
    /// signal's group, in that group's slots; independent slots and other
    /// groups do not move, and unlisted ones keep their order.
    #[test]
    fn listed_phases_go_first_among_those_waiting_on_the_same_signal() {
        // Queue as the log saw it: 1 and 36 free, then 66, 67, 78, 18 (free),
        // 81, 11, 21 (another signal), 13.
        let mut out = [1, 36, 66, 67, 78, 18, 81, 11, 21, 13];
        let dep = [0, 0, 7, 7, 7, 0, 7, 7, 9, 7];
        // Order list 1,78,11: ranks 3, 2, 1 (1 is free and stays put).
        let rank = [3, 0, 0, 0, 2, 0, 0, 1, 0, 0];
        order_within_groups(&mut out, &dep, &rank);
        assert_eq!(out, [1, 36, 78, 11, 66, 18, 67, 81, 21, 13]);
        // Nothing listed in a group: unchanged.
        let mut same = [5, 6, 7];
        order_within_groups(&mut same, &[4, 4, 4], &[0, 0, 0]);
        assert_eq!(same, [5, 6, 7]);
    }

    #[test]
    fn an_order_list_reads_ids_and_the_split_parts() {
        let (order, bad) = parse_lpt_order(" 11, 1,78 21;1b, x, 11, 250");
        assert_eq!(order, vec![11, 1, 78, 21, KEY_LIGHT_B]);
        assert_eq!(bad, vec!["x".to_owned(), "250".to_owned()]);
        let (long, _) = parse_lpt_order(&(0..40).map(|i| i.to_string()).collect::<Vec<_>>().join(","));
        assert_eq!(long.len(), 16);
    }

    #[test]
    fn an_order_weighs_the_first_most_and_1_names_part_a() {
        let order = [11, 1, 78];
        assert_eq!(order_weight(&order, 11), 3);
        assert_eq!(order_weight(&order, 78), 1);
        assert_eq!(order_weight(&order, 64), 0);
        assert_eq!(order_weight(&order, KEY_LIGHT_A), 2);
        assert_eq!(order_weight(&[KEY_LIGHT_A, 1], KEY_LIGHT_A), 2);
    }
}
