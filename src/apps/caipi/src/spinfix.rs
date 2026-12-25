//! The title's lock, job queue pop and frame heap allocation, rewritten,
//! behind `CAIPI_TTAS_SPINFIX` (off unless `1`: the title's own):
//!
//! - `sysCriticalSectionToken::Lock`: test, then test-and-set, with a short
//!   backoff of 1 to 4 `pause`, and at most `CAIPI_TTAS_SPIN_CAP` spins (1024;
//!   512 on Intel 12th generation and later, whose `pause` is about twice as
//!   long) before the title's own wait. The token, its recursion and its wait
//!   are the title's.
//! - The job queue's pop: the same Vyukov pop, with a `pause` when another
//!   thread took the slot first.
//! - The frame heap's bump allocation: the same `lock cmpxchg` on the same
//!   state, without its `div` (the alignment by masks and constants); a heap
//!   that is full, or an alignment it does not know, goes to the title's.
//!
//! Placed last before the title runs: other hooks check the lock's entry
//! bytes when they are placed.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::titlesync::COUNTS;

const CS_FREE_OWNER: u64 = 0xFFFF_FFFF_0000_0000;
const CS_TTAS_SPIN_CAP_DEFAULT: u32 = 1024;
/// Intel hybrid and 12th generation and later: `pause` stalls ~140 cycles
/// (~2.2x AMD Zen 4/5's ~65), so half the spins take as long.
const CS_TTAS_SPIN_CAP_INTEL_DEFAULT: u32 = 512;
const MPMC_RING_MASK: u32 = 0x7FF;
const MPMC_RING_STRIDE: u32 = 0x800;

static SPIN_CLAIMED: AtomicBool = AtomicBool::new(false);
static TLS_INDEX: AtomicU32 = AtomicU32::new(u32::MAX);
static TID_OFFSET: AtomicUsize = AtomicUsize::new(0);
static GET_TID: AtomicUsize = AtomicUsize::new(0);
static SLOW_WAIT: AtomicUsize = AtomicUsize::new(0);
static FRAMEHEAP_ALIGN_TABLE: AtomicUsize = AtomicUsize::new(0);
static FRAMEHEAP_BIAS: AtomicUsize = AtomicUsize::new(0);
static FRAMEHEAP_BASE: AtomicUsize = AtomicUsize::new(0);
static FRAMEHEAP_BUFFERS: AtomicUsize = AtomicUsize::new(0);
static FRAMEHEAP_STATE: AtomicUsize = AtomicUsize::new(0);
static FRAMEHEAP_BUFFER_STRIDE: AtomicUsize = AtomicUsize::new(0);
static FRAMEHEAP_ALLOC_ORIG: AtomicUsize = AtomicUsize::new(0);

/// `CAIPI_TTAS_SPINFIX` (off unless `1`: the title's own).
fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| caipi_core::switch::on("CAIPI_TTAS_SPINFIX"))
}

/// `CAIPI_TTAS_SPIN_CAP`: (the value set, 0 to 16384, if any; the default
/// for this processor).
fn resolve_cs_ttas_spin_cap(override_raw: Option<&str>, intel_long_pause: bool) -> (Option<u32>, u32) {
    let explicit = override_raw.and_then(|s| s.trim().parse::<u32>().ok()).filter(|&v| v <= 16_384);
    let default = if intel_long_pause { CS_TTAS_SPIN_CAP_INTEL_DEFAULT } else { CS_TTAS_SPIN_CAP_DEFAULT };
    (explicit, default)
}

#[inline]
fn cs_ttas_spin_cap() -> u32 {
    static CAP: AtomicU32 = AtomicU32::new(u32::MAX);
    let cap = CAP.load(Ordering::Relaxed);
    if cap != u32::MAX {
        return cap;
    }
    let (explicit, default) =
        resolve_cs_ttas_spin_cap(std::env::var("CAIPI_TTAS_SPIN_CAP").ok().as_deref(), is_intel_long_pause_cpu());
    let cap = explicit.unwrap_or(default);
    CAP.store(cap, Ordering::Relaxed);
    cap
}

/// The processor's vendor as CPUID leaf 0 spells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CpuVendor {
    Intel,
    Amd,
    Other,
}

impl CpuVendor {
    fn from_cpuid_vendor(bytes: &[u8; 12]) -> Self {
        match bytes {
            b"GenuineIntel" => Self::Intel,
            b"AuthenticAMD" => Self::Amd,
            _ => Self::Other,
        }
    }
}

/// Intel parts whose P-core `pause` is
/// long (hybrid, CPUID.(7,0):EDX[15], or family 6 model of the 12th
/// generation and later; 10th and 11th stay out).
fn is_intel_hybrid_or_12th_plus(vendor: CpuVendor, is_hybrid: bool, leaf1_eax: u32, leaf7_edx: u32) -> bool {
    if vendor != CpuVendor::Intel {
        return false;
    }
    if is_hybrid || leaf7_edx & (1 << 15) != 0 {
        return true;
    }
    let base_family = (leaf1_eax >> 8) & 0xF;
    let ext_family = (leaf1_eax >> 20) & 0xFF;
    let family = if base_family == 0xF { base_family + ext_family } else { base_family };
    if family > 6 {
        return true;
    }
    if family != 6 {
        return false;
    }
    let model = (((leaf1_eax >> 16) & 0xF) << 4) | ((leaf1_eax >> 4) & 0xF);
    matches!(model, 0x97 | 0x9A | 0xAA | 0xAC | 0xB5 | 0xB7 | 0xBA | 0xBD | 0xBE | 0xBF | 0xC5 | 0xC6 | 0xCC..=0xFF)
}

/// Whether this processor is one of those (hybrid read from CPUID alone).
fn is_intel_long_pause_cpu() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{__cpuid, __cpuid_count};
        let leaf0 = __cpuid(0);
        let mut bytes = [0u8; 12];
        bytes[0..4].copy_from_slice(&leaf0.ebx.to_le_bytes());
        bytes[4..8].copy_from_slice(&leaf0.edx.to_le_bytes());
        bytes[8..12].copy_from_slice(&leaf0.ecx.to_le_bytes());
        let l1 = if leaf0.eax >= 1 { __cpuid(1).eax } else { 0 };
        let l7 = if leaf0.eax >= 7 { __cpuid_count(7, 0).edx } else { 0 };
        is_intel_hybrid_or_12th_plus(CpuVendor::from_cpuid_vendor(&bytes), false, l1, l7)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

#[cfg(all(target_arch = "x86_64", target_os = "windows"))]
#[inline]
fn current_tls_array() -> usize {
    let array: usize;
    // SAFETY: reads ThreadLocalStoragePointer from the Win64 TEB, `gs:[0x58]`.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    array
}

#[cfg(not(all(target_arch = "x86_64", target_os = "windows")))]
#[inline]
fn current_tls_array() -> usize {
    0
}

#[cold]
#[inline(never)]
fn fetch_title_tid(slot: *mut u32, thunk: &AtomicUsize) -> u32 {
    // SAFETY: the installer publishes the title's thread id function; only
    // a mapped thread-local field is passed for the write-back.
    let get_tid: extern "system" fn() -> u32 = unsafe { std::mem::transmute(thunk.load(Ordering::Relaxed)) };
    let tid = get_tid();
    if !slot.is_null() {
        // SAFETY: as above.
        unsafe { slot.write(tid) };
    }
    tid
}

/// The title's thread id: cached in its TLS block, else asked of the
/// title (and cached when the thread has a block).
#[inline(always)]
fn resolve_title_tid(index: u32, array: impl FnOnce() -> usize, offset: &AtomicUsize, thunk: &AtomicUsize) -> u32 {
    if index != u32::MAX {
        let tls = array();
        if tls != 0 {
            // SAFETY: the title's TLS index selects this thread's block.
            let block = unsafe { *((tls as *const usize).add(index as usize)) };
            if block != 0 {
                let slot = (block + offset.load(Ordering::Relaxed)) as *mut u32;
                // SAFETY: a field of the title's TLS block of this thread.
                let cached = unsafe { slot.read() };
                if cached != u32::MAX {
                    return cached;
                }
                return fetch_title_tid(slot, thunk);
            }
        }
    }
    fetch_title_tid(std::ptr::null_mut(), thunk)
}

#[inline(always)]
fn try_cs(lock: usize, tid: u32) -> Result<(), u64> {
    // SAFETY: the title's token is aligned; only the owner writes its depth.
    let owner = unsafe { &*(lock as *const AtomicU64) };
    let depth = (lock + 0x10) as *mut u32;
    let seen = owner.load(Ordering::Relaxed);
    if (seen >> 32) as u32 == tid {
        // SAFETY: this thread owns the token.
        unsafe { depth.write(depth.read().wrapping_add(1)) };
        return Ok(());
    }
    if seen != CS_FREE_OWNER {
        return Err(seen);
    }
    owner.compare_exchange(CS_FREE_OWNER, ((tid as u64) << 32) | 1, Ordering::Acquire, Ordering::Relaxed)?;
    // SAFETY: just taken.
    unsafe { depth.write(1) };
    Ok(())
}

#[inline(always)]
fn acquire_critical_section_ttas(lock: usize, tid: u32, slow_wait: impl FnMut(usize, u32, u64) -> u64) {
    if let Err(observed) = try_cs(lock, tid) {
        contended(lock, tid, observed, cs_ttas_spin_cap(), slow_wait);
    }
}

#[cold]
#[inline(never)]
fn contended(lock: usize, tid: u32, mut observed: u64, cap: u32, mut slow_wait: impl FnMut(usize, u32, u64) -> u64) {
    // SAFETY: the title's token, as in `try_cs`.
    let owner_word = unsafe { &*(lock as *const AtomicU64) };
    let recursion = (lock + 0x10) as *mut u32;
    // SAFETY: the token's spin count.
    let spin_cap = unsafe { *((lock + 0x1c) as *const u32) };
    let desired = ((tid as u64) << 32) | 1;
    let budget = spin_cap.min(cap);
    let mut rem = budget;
    let mut backoff = 1u32;
    while rem > 0 {
        if observed == CS_FREE_OWNER {
            match owner_word.compare_exchange_weak(CS_FREE_OWNER, desired, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => {
                    // SAFETY: just taken by this thread.
                    unsafe { *recursion = 1 };
                    COUNTS.lock_contended(budget - rem, false);
                    return;
                }
                Err(cur) => observed = cur,
            }
        } else {
            for _ in 0..backoff {
                std::hint::spin_loop();
            }
            if backoff < 4 {
                backoff <<= 1;
            }
            observed = owner_word.load(Ordering::Relaxed);
            rem -= 1;
        }
    }
    COUNTS.lock_contended(budget, true);
    loop {
        while observed != CS_FREE_OWNER {
            let waited = slow_wait(lock, tid, observed);
            if (waited as u8) != 0 {
                return;
            }
            observed = owner_word.load(Ordering::Relaxed);
        }
        match owner_word.compare_exchange(CS_FREE_OWNER, desired, Ordering::Acquire, Ordering::Relaxed) {
            Ok(_) => {
                // SAFETY: just taken by this thread.
                unsafe { *recursion = 1 };
                return;
            }
            Err(cur) => observed = cur,
        }
    }
}

extern "system" fn critical_lock_hook(lock: usize) {
    let tid = resolve_title_tid(TLS_INDEX.load(Ordering::Acquire), current_tls_array, &TID_OFFSET, &GET_TID);
    acquire_critical_section_ttas(lock, tid, |l, t, obs| {
        // SAFETY: the title's slow wait, verified with the lock's entry; it
        // returns in AL whether it took the lock.
        let slow_wait: extern "system" fn(usize, u32, u64) -> u64 =
            unsafe { std::mem::transmute(SLOW_WAIT.load(Ordering::Relaxed)) };
        slow_wait(l, t, obs)
    });
}

/// The title's bounded 2048-slot Vyukov MPMC pop, with a `pause` on each
/// retry.
extern "system" fn mpmc_pop_hook(queue: usize) -> u64 {
    // SAFETY: the queue's layout at the verified pop.
    let dequeue_pos = unsafe { &*((queue + 0x04) as *const AtomicU32) };
    let seqs = (queue + 0x08) as *const AtomicU32;
    let items = (queue + 0x2008) as *const u64;
    let mut retries = 0u64;
    let mut pos = dequeue_pos.load(Ordering::Relaxed);
    loop {
        let idx = (pos & MPMC_RING_MASK) as usize;
        // SAFETY: `idx < 2048`.
        let seq_cell = unsafe { &*seqs.add(idx) };
        let expected = pos.wrapping_add(1);
        let seq = seq_cell.load(Ordering::Acquire);
        let diff = seq.wrapping_sub(expected) as i32;
        if diff == 0 {
            match dequeue_pos.compare_exchange_weak(pos, expected, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => {
                    // SAFETY: slot `idx` is this consumer's until the store.
                    let item = unsafe { *items.add(idx) };
                    seq_cell.store(pos.wrapping_add(MPMC_RING_STRIDE), Ordering::Release);
                    COUNTS.queue_retried(retries);
                    return item;
                }
                Err(new_pos) => {
                    std::hint::spin_loop();
                    retries += 1;
                    pos = new_pos;
                }
            }
        } else if diff < 0 {
            COUNTS.queue_retried(retries);
            return 0;
        } else {
            std::hint::spin_loop();
            retries += 1;
            pos = dequeue_pos.load(Ordering::Relaxed);
        }
    }
}

fn binary_gcd_u64(mut u: u64, mut v: u64) -> u64 {
    if u == 0 {
        return v;
    }
    if v == 0 {
        return u;
    }
    let shift = (u | v).trailing_zeros();
    u >>= u.trailing_zeros();
    loop {
        v >>= v.trailing_zeros();
        if u > v {
            std::mem::swap(&mut u, &mut v);
        }
        v -= u;
        if v == 0 {
            return u << shift;
        }
    }
}

fn frameheap_lcm_exact(table_align: u64, caller_align: u64) -> Option<u64> {
    if table_align == 0 || caller_align == 0 {
        return None;
    }
    if table_align.is_power_of_two()
        && caller_align.is_power_of_two()
        && (table_align.trailing_zeros() + caller_align.trailing_zeros() < 64)
    {
        return Some(table_align.max(caller_align));
    }
    if table_align == 0x30 && caller_align.is_power_of_two() && caller_align <= (1u64 << 57) {
        return Some(if caller_align <= 16 { 0x30 } else { caller_align * 3 });
    }
    let g = binary_gcd_u64(table_align, caller_align);
    let lcm = table_align.wrapping_mul(caller_align) / g;
    (lcm != 0).then_some(lcm)
}

#[inline]
fn rem_fast_u64(x: u64, align: u64) -> u64 {
    if align.is_power_of_two() {
        x & (align - 1)
    } else if align == 0x30 {
        x % 0x30
    } else if align == 0x60 {
        x % 0x60
    } else if align == 0xC0 {
        x % 0xC0
    } else {
        x % align
    }
}

#[inline]
fn frameheap_align_up_exact(off: u64, delta: u64, align: u64) -> u64 {
    let sum = delta.wrapping_add(off);
    if rem_fast_u64(sum, align) == 0 {
        off
    } else {
        let a = align.wrapping_add(sum).wrapping_sub(1);
        let b = align.wrapping_add(off).wrapping_sub(1);
        b.wrapping_sub(rem_fast_u64(a, align))
    }
}

#[inline]
fn frameheap_align_down_exact(off: u64, delta: u64, align: u64) -> u64 {
    let sum = delta.wrapping_add(off);
    off.wrapping_sub(rem_fast_u64(sum, align))
}

/// The bump of the heap's state (bottom cursor low, top cursor high): the
/// offset taken, or `None` when it does not fit.
fn frameheap_bump_cas(state_slot: &AtomicU64, size32: u32, is_reverse: bool, delta: u64, lcm: u64) -> Option<u32> {
    let mut state = state_slot.load(Ordering::Relaxed);
    let mut retries = 0u64;
    let taken = if !is_reverse {
        loop {
            let low32 = state as u32 as u64;
            let high32 = (state >> 32) as u32;
            let aligned = frameheap_align_up_exact(low32, delta, lcm) as u32;
            let end = aligned.wrapping_add(size32);
            if (end as i32) > (high32 as i32) {
                break None;
            }
            let next = (end as i32 as i64 as u64) | (state & 0xFFFF_FFFF_0000_0000);
            match state_slot.compare_exchange_weak(state, next, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => break Some(aligned),
                Err(cur) => {
                    std::hint::spin_loop();
                    retries += 1;
                    state = cur;
                }
            }
        }
    } else {
        loop {
            let top = ((state >> 32) as u32).wrapping_sub(size32) & 0xFFFF_FF80;
            let aligned = frameheap_align_down_exact(top as u64, delta, lcm) as u32;
            if (state as i32) > (aligned as i32) {
                break None;
            }
            let next = (state as i32 as i64 as u64) | ((aligned as u64) << 32);
            match state_slot.compare_exchange_weak(state, next, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => break Some(aligned),
                Err(cur) => {
                    std::hint::spin_loop();
                    retries += 1;
                    state = cur;
                }
            }
        }
    };
    COUNTS.heap_retried(retries);
    taken
}

#[cold]
#[inline(never)]
fn frameheap_fallback(size: u64, reverse: u64, class: u64, align: u64, heap: u64) -> u64 {
    COUNTS.heap_fell_back();
    let trampoline = FRAMEHEAP_ALLOC_ORIG.load(Ordering::Acquire);
    assert_ne!(trampoline, 0, "missing frameheap trampoline");
    // SAFETY: placed before the title runs, the stock five-argument ABI.
    let original: extern "system" fn(u64, u64, u64, u64, u64) -> u64 = unsafe { std::mem::transmute(trampoline) };
    original(size, reverse, class, align, heap)
}

extern "system" fn frameheap_alloc_hook(size: u64, is_reverse: u64, class_idx: u64, caller_align: u64, heap_idx: u64) -> u64 {
    let class = (class_idx as u32) as usize;
    // SAFETY: the table holds a `u64` alignment per class.
    let table_align = unsafe { *((FRAMEHEAP_ALIGN_TABLE.load(Ordering::Relaxed) + class * 8) as *const u64) };
    let Some(lcm) = frameheap_lcm_exact(table_align, caller_align) else {
        return frameheap_fallback(size, is_reverse, class_idx, caller_align, heap_idx);
    };
    let heap = (heap_idx as u32) as usize;
    // SAFETY: the title's frame heap arrays, indexed by heap (`u32`).
    let (delta, heap_base, state_slot) = unsafe {
        let bias = *((FRAMEHEAP_BIAS.load(Ordering::Relaxed) + heap * 4) as *const u32) as u64;
        let heap_base = *((FRAMEHEAP_BASE.load(Ordering::Relaxed) + heap * 8) as *const u64);
        let buf_base = *((FRAMEHEAP_BUFFERS.load(Ordering::Relaxed) + heap * FRAMEHEAP_BUFFER_STRIDE.load(Ordering::Relaxed))
            as *const u64);
        let state_slot = &*((FRAMEHEAP_STATE.load(Ordering::Relaxed) + heap * 8) as *const AtomicU64);
        (bias.wrapping_add(heap_base).wrapping_sub(buf_base), heap_base, state_slot)
    };
    match frameheap_bump_cas(state_slot, size as u32, (is_reverse as u8) != 0, delta, lcm) {
        Some(offset) => (offset as u64).wrapping_add(heap_base),
        None => frameheap_fallback(size, is_reverse, class_idx, caller_align, heap_idx),
    }
}

/// Places the three for a build that has them, unless `CAIPI_TTAS_SPINFIX=0`.
/// Call after every other hook and before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    if !enabled() {
        tracing::info!("title spin fixes: off (CAIPI_TTAS_SPINFIX=1 turns them on); the title's own lock, queue pop and frame heap");
        return;
    }
    let Some(fixes) = caipi_game::hooks::hooks(blake3_hex).and_then(|h| h.spin_fixes) else {
        tracing::debug!("title spin fixes: none for this build");
        return;
    };
    if SPIN_CLAIMED.compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        tracing::warn!("title spin fixes: already placed");
        return;
    }
    TID_OFFSET.store(fixes.tls_tid_at, Ordering::Relaxed);
    GET_TID.store(base + fixes.get_current_tid, Ordering::Relaxed);
    SLOW_WAIT.store(base + fixes.critical_slow_wait, Ordering::Relaxed);
    FRAMEHEAP_ALIGN_TABLE.store(base + fixes.frameheap_align_table, Ordering::Relaxed);
    FRAMEHEAP_BIAS.store(base + fixes.frameheap_bias, Ordering::Relaxed);
    FRAMEHEAP_BASE.store(base + fixes.frameheap_base, Ordering::Relaxed);
    FRAMEHEAP_BUFFERS.store(base + fixes.frameheap_buffers, Ordering::Relaxed);
    FRAMEHEAP_STATE.store(base + fixes.frameheap_state, Ordering::Relaxed);
    FRAMEHEAP_BUFFER_STRIDE.store(fixes.frameheap_buffer_stride, Ordering::Relaxed);
    TLS_INDEX.store(caipi_loader::title_tls_index().unwrap_or(u32::MAX), Ordering::Release);
    let cap = cs_ttas_spin_cap();
    // SAFETY: the mapped image of this build, before the title runs; the
    // state the hooks read is published above.
    let [lock_ok, mpmc_ok, heap_ok] = unsafe { install_spin_sites(base, &fixes, &FRAMEHEAP_ALLOC_ORIG) };
    match (&lock_ok, &mpmc_ok, &heap_ok) {
        (Ok(()), Ok(()), Ok(())) => tracing::info!(
            spin_cap = cap,
            "title spin fixes: placed (CAIPI_TTAS_SPINFIX): title+{:#x} lock test then set, title+{:#x} job queue pop \
             with pause, title+{:#x} frame heap without div",
            fixes.critical_lock.rva,
            fixes.mpmc_pop.rva,
            fixes.frameheap_alloc.rva
        ),
        _ => tracing::warn!("title spin fixes: partly placed: lock={lock_ok:?}, queue pop={mpmc_ok:?}, frame heap={heap_ok:?}"),
    }
    crate::titlesync::start_report();
}

/// Each loader call compares its own entry bytes before it writes; a
/// mismatch leaves that site as it was and the other two independent.
///
/// # Safety
/// The three sites are mapped and no thread runs them; the hooks' state and
/// the frame heap's trampoline slot are published before title code runs.
unsafe fn install_spin_sites(
    base: usize,
    fixes: &caipi_game::hooks::SpinFixes,
    original: &AtomicUsize,
) -> [Result<(), caipi_loader::DetourError>; 3] {
    // SAFETY: as this function's contract; the hooks have the functions'
    // signatures.
    unsafe {
        [
            caipi_loader::replace(base + fixes.critical_lock.rva, fixes.critical_lock.entry, critical_lock_hook as *const () as usize),
            caipi_loader::replace(base + fixes.mpmc_pop.rva, fixes.mpmc_pop.entry, mpmc_pop_hook as *const () as usize),
            caipi_loader::detour(
                base + fixes.frameheap_alloc.rva,
                fixes.frameheap_alloc.entry,
                fixes.frameheap_alloc.rip_relative,
                frameheap_alloc_hook as *const () as usize,
                original,
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

    #[test]
    fn missing_title_tls_uses_the_thread_id_thunk() {
        extern "system" fn get_tid() -> u32 {
            731
        }
        let get = AtomicUsize::new(get_tid as *const () as usize);
        let offset = AtomicUsize::new(4);
        assert_eq!(resolve_title_tid(u32::MAX, || unreachable!(), &offset, &get), 731);
        assert_eq!(resolve_title_tid(1, || 0, &offset, &get), 731);
        let mut block = [0, u32::MAX];
        let array = [0, block.as_mut_ptr() as usize];
        let read = |index| resolve_title_tid(index, || array.as_ptr() as usize, &offset, &get);
        assert_eq!(read(0), 731);
        assert_eq!(read(1), 731);
        assert_eq!(block[1], 731);
        block[1] = 99;
        assert_eq!(read(1), 99);
        assert_eq!(block[1], 99);
    }

    #[test]
    fn heap_fallback_forwards_the_original_arguments() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        static ARGS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
        extern "system" fn original(a: u64, b: u64, c: u64, d: u64, e: u64) -> u64 {
            for (out, arg) in ARGS.iter().zip([a, b, c, d, e]) {
                out.store(arg, Ordering::Relaxed);
            }
            CALLS.fetch_add(1, Ordering::Relaxed);
            0xaaaa_5555_3333_0000
        }
        // An alignment of 0 for the class: no fast path.
        let table = [0u64];
        FRAMEHEAP_ALIGN_TABLE.store(table.as_ptr() as usize, Ordering::Relaxed);
        FRAMEHEAP_ALLOC_ORIG.store(original as *const () as usize, Ordering::Release);
        let args = [1 << 35, 2 << 35, 3 << 35, 4 << 35, 5 << 35];
        let [a, b, c, d, e] = args;
        assert_eq!(frameheap_alloc_hook(a, b, c, d, e), 0xaaaa_5555_3333_0000);
        assert_eq!(CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(ARGS.each_ref().map(|v| v.load(Ordering::Relaxed)), args);
    }

    #[test]
    fn spin_sites_skip_only_the_mismatched_prologue() {
        const MEM_COMMIT: u32 = 0x1000;
        const MEM_RESERVE: u32 = 0x2000;
        const MEM_RELEASE: u32 = 0x8000;
        const PAGE_READWRITE: u32 = 0x04;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            // Same signature as record_room.rs, so the two test-only
            // declarations do not clash.
            fn VirtualAlloc(at: *const u8, bytes: usize, how: u32, protect: u32) -> *mut u8;
            fn VirtualFree(at: *mut u8, bytes: usize, how: u32) -> i32;
        }

        let mut fixes = caipi_game::hooks::hooks(RETAIL_BUILD).unwrap().spin_fixes.unwrap();
        fixes.critical_lock.rva = 0x100;
        fixes.mpmc_pop.rva = 0x200;
        fixes.frameheap_alloc.rva = 0x300;
        let sites = [fixes.critical_lock, fixes.mpmc_pop, fixes.frameheap_alloc];
        // SAFETY: every site fits in this private page; the jumps are never
        // run and the trampoline never reaches the live hooks.
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
            assert!(!page.is_null());
            for bad in sites {
                for site in sites {
                    std::ptr::copy_nonoverlapping(site.entry.as_ptr(), page.add(site.rva), site.entry.len());
                }
                *page.add(bad.rva + bad.entry.len() - 1) ^= 1;
                let original = AtomicUsize::new(0);
                let results = install_spin_sites(page as usize, &fixes, &original);
                for (site, result) in sites.into_iter().zip(results) {
                    if site.rva == bad.rva {
                        assert!(matches!(result, Err(caipi_loader::DetourError::OtherCode(_))));
                        assert_eq!(*page.add(site.rva), site.entry[0]);
                    } else {
                        result.unwrap();
                        assert_eq!(*page.add(site.rva), 0xe9);
                    }
                }
                assert_eq!(original.load(Ordering::Acquire) != 0, bad.rva != fixes.frameheap_alloc.rva);
            }
            VirtualFree(page, 0, MEM_RELEASE);
        }
    }

    #[repr(C, align(8))]
    struct MockCritSec {
        owner: AtomicU64,
        wait_sema: u64,
        recursion: u32,
        pad: [u32; 2],
        spin_cap: u32,
    }

    #[test]
    fn ttas_critical_section_recursion_and_slow_wait() {
        let mut cs = MockCritSec { owner: AtomicU64::new(CS_FREE_OWNER), wait_sema: 0, recursion: 0, pad: [0; 2], spin_cap: 16 };
        let addr = (&raw mut cs) as usize;
        acquire_critical_section_ttas(addr, 42, |_, _, _| unreachable!());
        assert_eq!(cs.owner.load(Ordering::Relaxed), (42u64 << 32) | 1);
        assert_eq!(cs.recursion, 1);
        acquire_critical_section_ttas(addr, 42, |_, _, _| unreachable!());
        assert_eq!(cs.recursion, 2);

        cs.owner.store((42u64 << 32) | 0x1234, Ordering::Relaxed);
        cs.recursion = u32::MAX;
        assert_eq!(try_cs(addr, 42), Ok(()));
        assert_eq!(cs.recursion, 0);
        assert_eq!(cs.owner.load(Ordering::Relaxed), (42u64 << 32) | 0x1234);

        let mut contended = MockCritSec { owner: AtomicU64::new((99u64 << 32) | 1), wait_sema: 0, recursion: 1, pad: [0; 2], spin_cap: 4 };
        let c_addr = (&raw mut contended) as usize;
        let mut slow_calls = 0u32;
        acquire_critical_section_ttas(c_addr, 77, |lock_ptr, tid, obs| {
            slow_calls += 1;
            assert_eq!(obs, (99u64 << 32) | 1);
            // SAFETY: the mock token above.
            unsafe {
                (&*(lock_ptr as *const AtomicU64)).store(((tid as u64) << 32) | 1, Ordering::Release);
                *((lock_ptr + 0x10) as *mut u32) = 1;
            }
            0x101
        });
        assert_eq!(slow_calls, 1);
        acquire_critical_section_ttas(c_addr, 78, |_, _, _| {
            contended.owner.store(CS_FREE_OWNER, Ordering::Release);
            0x100
        });
        assert_eq!(contended.owner.load(Ordering::Relaxed), (78u64 << 32) | 1);
        assert_eq!(contended.recursion, 1);
    }

    #[test]
    fn the_spin_never_passes_the_tokens_own_count_or_the_cap() {
        let mut cs = MockCritSec { owner: AtomicU64::new((5u64 << 32) | 1), wait_sema: 0, recursion: 1, pad: [0; 2], spin_cap: 10 };
        let addr = (&raw mut cs) as usize;
        for (cap, spins) in [(1024, 10), (3, 3), (0, 0)] {
            let mut waits = 0;
            let began = COUNTS.snapshot();
            contended(addr, 6, (5u64 << 32) | 1, cap, |l, t, _| {
                waits += 1;
                // SAFETY: the mock token above.
                unsafe {
                    (&*(l as *const AtomicU64)).store(((t as u64) << 32) | 1, Ordering::Release);
                }
                1
            });
            assert_eq!(waits, 1, "cap {cap}");
            let now = COUNTS.snapshot();
            // Other tests may add at the same time: at least these.
            assert!(now[crate::titlesync::LOCK_SPINS] - began[crate::titlesync::LOCK_SPINS] >= spins, "cap {cap}");
            cs.owner.store((5u64 << 32) | 1, Ordering::Relaxed);
        }
    }

    #[test]
    fn frameheap_lcm_and_bump_cas_match_exact() {
        assert_eq!(frameheap_lcm_exact(0x10, 0x100), Some(0x100));
        assert_eq!(frameheap_lcm_exact(0x30, 0x10), Some(0x30));
        assert_eq!(frameheap_lcm_exact(0x30, 0x20), Some(0x60));
        assert_eq!(frameheap_lcm_exact(0, 0x10), None);

        let slot = AtomicU64::new((4096u64 << 32) | 0x10);
        let off = frameheap_bump_cas(&slot, 0x40, false, 0, 0x100).unwrap();
        assert_eq!(off, 0x100);
        assert_eq!(slot.load(Ordering::Relaxed) as u32, 0x140);
        assert_eq!(frameheap_bump_cas(&slot, 8192, false, 0, 0x100), None);
    }

    #[test]
    fn frameheap_alignment_matches_division_for_every_small_offset() {
        // What the title's `div` gives: the next multiple of `align` at or
        // above `delta + off`, as an offset; and the one at or below.
        for align in [0x10u64, 0x30, 0x40, 0x60, 0x80, 0xC0, 0x100, 0x50] {
            for delta in [0u64, 8, 0x30, 0x1234] {
                for off in 0..0x400u64 {
                    let sum = delta + off;
                    let up = sum.div_ceil(align) * align - delta;
                    // Below the heap's start the offset wraps, as the title's does.
                    let down = (sum / align * align).wrapping_sub(delta);
                    assert_eq!(frameheap_align_up_exact(off, delta, align), up, "up {align:#x} {delta:#x} {off:#x}");
                    assert_eq!(frameheap_align_down_exact(off, delta, align), down, "down {align:#x} {delta:#x} {off:#x}");
                }
            }
        }
    }

    #[test]
    fn frameheap_reverse_bump_takes_from_the_top_and_stops_at_the_bottom() {
        let slot = AtomicU64::new((0x1000u64 << 32) | 0x100);
        // 0x1000 - 0x40 = 0xFC0, rounded down to 0x80: 0xF80.
        assert_eq!(frameheap_bump_cas(&slot, 0x40, true, 0, 0x80), Some(0xF80));
        assert_eq!(slot.load(Ordering::Relaxed), (0xF80u64 << 32) | 0x100);
        assert_eq!(frameheap_bump_cas(&slot, 0x1000, true, 0, 0x80), None);
        assert_eq!(slot.load(Ordering::Relaxed), (0xF80u64 << 32) | 0x100);
    }

    #[test]
    fn mpmc_pop_wraps_both_position_and_sequence() {
        let mut q = vec![0u64; 0x6008 / 8];
        let ptr = q.as_mut_ptr() as usize;
        // SAFETY: inside the queue above.
        unsafe {
            ((ptr + 4) as *mut u32).write(u32::MAX);
            ((ptr + 8 + 2047 * 4) as *mut u32).write(0);
            ((ptr + 0x2008 + 2047 * 8) as *mut u64).write(17);
            ((ptr + 8) as *mut u32).write(1);
            ((ptr + 0x2008) as *mut u64).write(19);
            assert_eq!(mpmc_pop_hook(ptr), 17);
            assert_eq!(((ptr + 8 + 2047 * 4) as *const u32).read(), 2047);
            assert_eq!(mpmc_pop_hook(ptr), 19);
            assert_eq!(mpmc_pop_hook(ptr), 0);
        }
    }

    #[test]
    fn mpmc_concurrent_producers_and_consumers_recycle_every_slot() {
        let _timed = crate::titlesync::timed_test();
        const JOBS: usize = 8192;
        let mut q = vec![0u64; 0x6008 / 8];
        let ptr = q.as_mut_ptr() as usize;
        // SAFETY: inside the queue above.
        let seq = |i: usize| unsafe { &*((ptr + 8 + 4 * i) as *const AtomicU32) };
        for i in 0..2048 {
            seq(i).store(i as u32, Ordering::Relaxed);
        }
        let next = AtomicU32::new(0);
        let seen = (0..JOBS).map(|_| AtomicBool::new(false)).collect::<Vec<_>>();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    for _ in 0..JOBS / 2 {
                        let pos = next.fetch_add(1, Ordering::Relaxed);
                        let i = (pos & MPMC_RING_MASK) as usize;
                        while seq(i).load(Ordering::Acquire) != pos {
                            assert!(std::time::Instant::now() < deadline);
                            std::thread::yield_now();
                        }
                        // SAFETY: slot `i` is this producer's until the store.
                        unsafe { ((ptr + 0x2008 + i * 8) as *mut u64).write(pos as u64 + 1) };
                        seq(i).store(pos + 1, Ordering::Release);
                    }
                });
                scope.spawn(|| {
                    for _ in 0..JOBS / 2 {
                        loop {
                            let job = mpmc_pop_hook(ptr);
                            if job != 0 {
                                assert!(!seen[job as usize - 1].swap(true, Ordering::Relaxed));
                                break;
                            }
                            assert!(std::time::Instant::now() < deadline);
                            std::thread::yield_now();
                        }
                    }
                });
            }
        });
        assert!(seen.iter().all(|s| s.load(Ordering::Relaxed)));
        assert_eq!(mpmc_pop_hook(ptr), 0);
    }

    #[test]
    fn mpmc_pop_hook_drains_and_returns_zero_when_empty() {
        #[repr(C)]
        struct MockQueue {
            enqueue_pos: AtomicU32,
            dequeue_pos: AtomicU32,
            seqs: [AtomicU32; 2048],
            items: [u64; 2048],
        }
        let mut q = Box::new(MockQueue {
            enqueue_pos: AtomicU32::new(1),
            dequeue_pos: AtomicU32::new(0),
            seqs: std::array::from_fn(|i| AtomicU32::new(i as u32)),
            items: [0u64; 2048],
        });
        q.items[0] = 0xDEAD_BEEF;
        q.seqs[0].store(1, Ordering::Release);
        let ptr = (&raw mut *q) as usize;
        assert_eq!(mpmc_pop_hook(ptr), 0xDEAD_BEEF);
        assert_eq!(q.seqs[0].load(Ordering::Acquire), MPMC_RING_STRIDE);
        assert_eq!(mpmc_pop_hook(ptr), 0);
    }

    #[test]
    fn ttas_spin_cap_calibrates_intel_pause_and_honors_override() {
        assert_eq!(resolve_cs_ttas_spin_cap(None, false), (None, CS_TTAS_SPIN_CAP_DEFAULT));
        assert_eq!(CS_TTAS_SPIN_CAP_DEFAULT, 1024);
        assert_eq!(resolve_cs_ttas_spin_cap(None, true), (None, CS_TTAS_SPIN_CAP_INTEL_DEFAULT));
        assert_eq!(CS_TTAS_SPIN_CAP_INTEL_DEFAULT, 512);
        assert_eq!(resolve_cs_ttas_spin_cap(Some("1024"), true), (Some(1024), 512));
        assert_eq!(resolve_cs_ttas_spin_cap(Some(" 256 "), false), (Some(256), 1024));
        assert_eq!(resolve_cs_ttas_spin_cap(Some("0"), true), (Some(0), 512));
        assert_eq!(resolve_cs_ttas_spin_cap(Some("20000"), true), (None, 512));
        assert_eq!(resolve_cs_ttas_spin_cap(Some("bad"), false), (None, 1024));
    }

    #[test]
    fn cpu_vendor_and_intel_long_pause_classification() {
        assert_eq!(CpuVendor::from_cpuid_vendor(b"GenuineIntel"), CpuVendor::Intel);
        assert_eq!(CpuVendor::from_cpuid_vendor(b"AuthenticAMD"), CpuVendor::Amd);
        assert_eq!(CpuVendor::from_cpuid_vendor(b"OtherVendor!"), CpuVendor::Other);
        let fam6 = |model: u32| -> u32 { (6u32 << 8) | ((model & 0xF) << 4) | (((model >> 4) & 0xF) << 16) };
        assert!(!is_intel_hybrid_or_12th_plus(CpuVendor::Amd, false, 0x00B4_0F40, 0));
        assert!(!is_intel_hybrid_or_12th_plus(CpuVendor::Amd, true, 0x00B4_0F40, 1 << 15));
        assert!(!is_intel_hybrid_or_12th_plus(CpuVendor::Intel, false, fam6(0xA5), 0));
        assert!(!is_intel_hybrid_or_12th_plus(CpuVendor::Intel, false, fam6(0xA7), 0));
        for model in [0x97, 0x9A, 0xB7, 0xBA, 0xBF, 0xAA, 0xC5, 0xC6, 0xBD] {
            assert!(is_intel_hybrid_or_12th_plus(CpuVendor::Intel, false, fam6(model), 0), "model {model:#x}");
        }
        assert!(is_intel_hybrid_or_12th_plus(CpuVendor::Intel, true, fam6(0xA7), 0));
        assert!(is_intel_hybrid_or_12th_plus(CpuVendor::Intel, false, fam6(0xA7), 1 << 15));
    }

    #[test]
    fn the_ttas_lock_keeps_mutual_exclusion_under_contention() {
        let _timed = crate::titlesync::timed_test();
        let mut cs = MockCritSec { owner: AtomicU64::new(CS_FREE_OWNER), wait_sema: 0, recursion: 0, pad: [0; 2], spin_cap: 64 };
        let addr = (&raw mut cs) as usize;
        let inside = AtomicU32::new(0);
        let total = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for t in 1..=6u32 {
                let (inside, total) = (&inside, &total);
                scope.spawn(move || {
                    for _ in 0..2000 {
                        // The slow wait here: yield, then say not taken.
                        acquire_critical_section_ttas(addr, t, |_, _, _| {
                            std::thread::yield_now();
                            0
                        });
                        assert_eq!(inside.fetch_add(1, Ordering::SeqCst), 0);
                        total.fetch_add(1, Ordering::Relaxed);
                        inside.fetch_sub(1, Ordering::SeqCst);
                        // The title's unlock: depth to 0, then the owner free.
                        // SAFETY: the mock token, owned by this thread.
                        unsafe {
                            *((addr + 0x10) as *mut u32) = 0;
                            (&*(addr as *const AtomicU64)).store(CS_FREE_OWNER, Ordering::Release);
                        }
                    }
                });
            }
        });
        assert_eq!(total.load(Ordering::Relaxed), 6 * 2000);
    }
}
