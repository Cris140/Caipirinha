//! `CAIPI_DIRECT_LOCK`: a write lock on a buffer object (`crate::bufobj`)
//! gives the title the object's copy in the card's memory to write, instead
//! of title memory whose bytes go up whole at the lock's close.
//!
//! A close says no range, so [`crate::shadow`]'s `write_up` sends the whole
//! object: 28.9 MB a frame in the city (24/12/2026, `CAIPI_UPLOAD_STAT`), of
//! which 96 % was as before and 61 % of the closes had changed nothing. The
//! copy lies in card memory the CPU maps (`CAIPI_BUFOBJ_MAPPED`),
//! write-combined, as the title's own heap is on the console: the title may
//! write it where its code only writes.
//!
//! **Which objects.** Only those whose lock is closed by a caller on the
//! list ([`callers`]: places in the title's code whose use of the pointer was
//! read and only writes). An object is decided at a close that has just sent
//! its bytes up, with no other lock on it open: title memory and the copy
//! are the same then, and from the next lock on the copy is the truth, for
//! every lock. A lock that reads (mode 1, 3) takes the object out of here.
//!
//! **Readers of title memory.** The layer's (`crate::host`: `copy_mapped`,
//! `read_into`, `read_title`) get the copy's bytes over what they read
//! ([`overlay`], counted by reader): right, and slow. An object that leaves
//! its class, or this module, has the copy's bytes put back into title memory
//! first ([`end`]). A lock still open then goes on writing the copy: what it
//! writes is brought over at its close ([`late`]).
//!
//! **Buffers that stay in title memory** but whose close can tell how much
//! was written ([`Counted`]): the instance records of the ray tracing's
//! top levels, 2 MB sent twice a frame for some 340 KB of records. The
//! layer reads those on the CPU (`crate::rt`), so they are not given to the
//! card alone; only the records written go up ([`written`]).
//!
//! `CAIPI_DIRECT_LOCK=1` takes the list as built, `=0x...,0x...` one of the
//! environment's (offsets in the title's image). `=guard`, or `=guard:` and
//! a list, also makes title memory under the objects unreadable: any reader
//! left faults. For a test only.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use crate::bufobj::Object;

/// An object's state here (`crate::bufobj::Object::direct`).
const UNDECIDED: u8 = 0;
const NEVER: u8 = 1;
const DECIDING: u8 = 2;
const DIRECT: u8 = 3;

/// The state kept with an object.
#[derive(Default)]
pub(crate) struct State(AtomicU8);

impl State {
    /// Whether the copy is the truth: a close sends nothing up.
    pub(crate) fn direct(&self) -> bool {
        self.0.load(Ordering::Acquire) == DIRECT
    }
}

/// An object whose copy the title writes.
struct Held {
    title: usize,
    len: usize,
    card: usize,
    /// Title memory under it was made unreadable (`guard`).
    guarded: bool,
    /// Title memory is the truth again, but locks given the copy were open:
    /// the copy's bytes that title memory was given (the entry only maps their
    /// pointers back, and is gone with the last of them).
    left: Option<Vec<u8>>,
    /// Keeps the mapping alive.
    _copy: Option<Arc<crate::shadow::Shadow>>,
}

impl Held {
    fn card_holds(&self, at: usize) -> bool {
        (self.card..self.card + self.len).contains(&at)
    }
}

/// Buffers this big are named when they are left out.
const SAID: usize = 512 << 10;

static ANY: AtomicBool = AtomicBool::new(false);
static HELD: RwLock<Vec<Held>> = RwLock::new(Vec::new());

/// Locks given the copy, closes that sent nothing for it, their bytes;
/// reads of title memory answered from the copy, their bytes; objects ever
/// taken, and given back.
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

fn count(what: usize, n: u64) {
    COUNTS[what].fetch_add(n, Ordering::Relaxed);
}

/// What the switch asks for.
#[derive(Debug, PartialEq)]
struct Mode {
    guard: bool,
    /// The places, where not the built ones.
    list: Option<Vec<usize>>,
}

fn parse(v: &str) -> Option<Mode> {
    let v = v.trim();
    let (guard, list) = match v.strip_prefix("guard") {
        Some(rest) => (true, rest.strip_prefix(':').unwrap_or(rest)),
        None => (false, v),
    };
    match list {
        "" if guard => return Some(Mode { guard, list: None }),
        "" | "0" => return None,
        "1" => return Some(Mode { guard, list: None }),
        _ => {}
    }
    let one = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok().filter(|a| *a > 0xFFF);
    let list = list.split(',').map(one).collect::<Option<Vec<usize>>>()?;
    Some(Mode { guard, list: Some(list) })
}

fn mode() -> Option<&'static Mode> {
    static MODE: OnceLock<Option<Mode>> = OnceLock::new();
    MODE.get_or_init(|| parse(&std::env::var("CAIPI_DIRECT_LOCK").unwrap_or_default())).as_ref()
}

/// A place where the title closes the lock of a buffer it has filled from
/// the start with records of `record` bytes, their number in `rbx`.
#[derive(Clone, Copy)]
pub struct Counted {
    pub returns_to: usize,
    pub record: usize,
}

static COUNTED: OnceLock<Vec<Counted>> = OnceLock::new();
/// Closes that sent only what was written, and the bytes left out.
static PARTLY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The bytes from the start of a buffer of `len` bytes that the lock now
/// closing wrote, where the title's code that closes it is one of
/// [`COUNTED`]. Called under the hook of `tex_unlock`, on its thread.
pub(crate) fn written(len: usize) -> Option<usize> {
    let places = COUNTED.get().filter(|_| now())?;
    let (caller, rbx) = title_caller()?;
    let place = places.iter().find(|p| p.returns_to == caller)?;
    let bytes = (rbx as usize).checked_mul(place.record).filter(|n| *n <= len)?;
    PARTLY[0].fetch_add(1, Ordering::Relaxed);
    PARTLY[1].fetch_add((len - bytes) as u64, Ordering::Relaxed);
    Some(bytes)
}

/// The nearest frame of the stack outside our executable (the title's) and
/// its `rbx`, as the calls it made give it back.
fn title_caller() -> Option<(usize, u64)> {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        CONTEXT, RtlCaptureContext, RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
    };
    /// The unwinder stores into it aligned.
    #[repr(C, align(16))]
    struct Aligned(CONTEXT);
    let ours = crate::uploadstat::ours();
    // SAFETY: a plain structure of numbers; the calls look functions up and
    // unwind a context of this thread, whose stack is live. A frame of
    // ours always has unwind data (else a leaf, which made no call).
    unsafe {
        let mut ctx: Aligned = std::mem::zeroed();
        RtlCaptureContext(&mut ctx.0);
        for _ in 0..24 {
            let pc = ctx.0.Rip;
            if pc == 0 {
                return None;
            }
            if !(ours.0..ours.1).contains(&(pc as usize)) {
                return Some((pc as usize, ctx.0.Rbx));
            }
            let mut base = 0u64;
            let entry = RtlLookupFunctionEntry(pc, &mut base, std::ptr::null_mut());
            if entry.is_null() {
                return None;
            }
            let (mut data, mut frame) = (std::ptr::null_mut(), 0u64);
            RtlVirtualUnwind(UNW_FLAG_NHANDLER, base, pc, entry, &mut ctx.0, &mut data, &mut frame, std::ptr::null_mut());
        }
    }
    None
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static CALLERS: OnceLock<Vec<usize>> = OnceLock::new();

/// Whether the switch asks for anything (`crate::pack`).
pub(crate) fn asked() -> bool {
    mode().is_some()
}

/// Whether objects are taken now: not in the turns that measure the run
/// without this (`crate::pack`).
fn now() -> bool {
    crate::pack::on(crate::pack::Part::Direct)
}

/// The title's image is at `base`, and `built` are the offsets in it that a
/// call of `tex_unlock` returns to where the code before only wrote through
/// the lock's pointer; `counted` those that say how much was written.
/// Before the title runs.
pub fn callers(base: usize, built: &[usize], counted: &[Counted]) {
    let Some(mode) = mode() else { return };
    let list = mode.list.as_deref().unwrap_or(built);
    tracing::info!(guard = mode.guard, places = list.len(), "perf: write locks that give the title the card's copy (CAIPI_DIRECT_LOCK)");
    let _ = COUNTED.set(counted.iter().map(|c| Counted { returns_to: base + c.returns_to, ..*c }).collect());
    let _ = CALLERS.set(list.iter().map(|a| base + a).collect());
    BASE.store(base, Ordering::Release);
}

/// Whether anything is ever to be taken here.
pub fn on() -> bool {
    BASE.load(Ordering::Relaxed) != 0
}

fn held() -> std::sync::RwLockReadGuard<'static, Vec<Held>> {
    HELD.read().unwrap_or_else(|e| e.into_inner())
}

/// A write lock on `object` was closed and its bytes have just gone up into
/// `copy`: whether the copy is the truth from now on. `quiet`: the object's
/// events after the close, no other lock open (`crate::bufobj::quiet`).
pub(crate) fn sent_up(object: &Object, copy: &Arc<crate::shadow::Shadow>, card: Option<usize>, quiet: u64) {
    if !now() || !on() || object.direct.0.load(Ordering::Relaxed) != UNDECIDED {
        return;
    }
    let caller = crate::uploadstat::caller();
    let Some(card) = card else {
        object.direct.0.store(NEVER, Ordering::Release);
        if object.len >= SAID {
            tracing::info!(
                memory = format_args!("{:#x}", object.start),
                len = object.len,
                caller = format_args!("{:#x}", caller.wrapping_sub(BASE.load(Ordering::Relaxed))),
                "direct lock: a buffer without a copy the processor can write goes up whole"
            );
        }
        return;
    };
    if !CALLERS.get().is_some_and(|list| list.contains(&caller)) {
        object.direct.0.store(NEVER, Ordering::Release);
        if object.len >= SAID {
            tracing::info!(
                memory = format_args!("{:#x}", object.start),
                len = object.len,
                caller = format_args!("{:#x}", caller.wrapping_sub(BASE.load(Ordering::Relaxed))),
                "direct lock: a buffer whose first close is not on the list goes up whole"
            );
        }
        return;
    }
    if decide(object, card, Some(copy.clone()), quiet) {
        tracing::info!(
            memory = format_args!("{:#x}", object.start),
            len = object.len,
            caller = format_args!("{:#x}", caller - BASE.load(Ordering::Relaxed)),
            "direct lock: the title writes this buffer in the card's memory from its next lock on"
        );
    }
}

/// `object` is taken with the copy at `card`, unless a lock on it is open or
/// was since `quiet` (its bytes may be in title memory alone): a lock opened
/// meanwhile either stops this or waits for it ([`opened`]).
fn decide(object: &Object, card: usize, copy: Option<Arc<crate::shadow::Shadow>>, quiet: u64) -> bool {
    object.direct.0.store(DECIDING, Ordering::SeqCst);
    std::sync::atomic::fence(Ordering::SeqCst);
    if !crate::bufobj::quiet_since(object, quiet) || !object.in_class() {
        object.direct.0.store(UNDECIDED, Ordering::SeqCst);
        return false;
    }
    let guarded = mode().is_some_and(|m| m.guard) && guard(object.start, object.len, true);
    let mut held = HELD.write().unwrap_or_else(|e| e.into_inner());
    held.push(Held { title: object.start, len: object.len, card, guarded, left: None, _copy: copy });
    ANY.store(true, Ordering::Release);
    drop(held);
    object.direct.0.store(DIRECT, Ordering::SeqCst);
    count(5, 1);
    true
}

/// A lock of `mode` on `object`, already counted open, gave the title `ptr`:
/// what it gets instead. An object that is locked to be read as well is
/// given back first.
pub(crate) fn opened(object: &Object, ptr: usize, mode: u8) -> Option<usize> {
    if !on() {
        return None;
    }
    std::sync::atomic::fence(Ordering::SeqCst);
    let state = loop {
        match object.direct.0.load(Ordering::SeqCst) {
            DECIDING => std::hint::spin_loop(),
            state => break state,
        }
    };
    if state != DIRECT {
        return None;
    }
    if !matches!(mode, 2 | 4 | 5) || !object.in_class() {
        end(object, "a lock that may read");
        return None;
    }
    let to = held()
        .iter()
        .find(|h| h.left.is_none() && h.title == object.start && (h.title..h.title + h.len).contains(&ptr))
        .map(|h| h.card + (ptr - h.title));
    if to.is_some() {
        count(0, 1);
    }
    to
}

/// The title memory a lock's pointer `ptr` stands for, where it is one that
/// [`opened`] gave.
pub fn title_of(ptr: usize) -> Option<usize> {
    if !ANY.load(Ordering::Acquire) {
        return None;
    }
    held().iter().find(|h| h.card_holds(ptr)).map(|h| h.title + (ptr - h.card))
}

/// A write lock on `object` closes: true if its bytes are in the copy
/// already, and nothing goes up.
pub(crate) fn closing(object: &Object) -> bool {
    if !object.direct.direct() {
        return false;
    }
    drain();
    if !now() && on() && !object.lock_open() {
        // A turn without this: the copy has the bytes, title memory gets
        // them, and the next close decides again.
        put_back(object, UNDECIDED);
        return true;
    }
    count(1, 1);
    count(2, object.len as u64);
    true
}

/// The CPU's write-combined stores of this thread reach the card.
fn drain() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: a plain store fence; SSE is in every x86-64 CPU.
    unsafe {
        std::arch::x86_64::_mm_sfence()
    };
    #[cfg(not(target_arch = "x86_64"))]
    std::sync::atomic::fence(Ordering::SeqCst);
}

/// `object` is no longer the title's to write in the card's memory: title
/// memory gets the copy's bytes and is the truth again.
pub(crate) fn end(object: &Object, why: &str) {
    if let Some((title, len)) = put_back(object, NEVER) {
        tracing::warn!(memory = format_args!("{title:#x}"), len, why, "direct lock: a buffer went back to title memory");
    }
}

fn put_back(object: &Object, state: u8) -> Option<(usize, usize)> {
    let mut h = take(object, state)?;
    let (title, len) = (h.title, h.len);
    let mut bytes = vec![0u8; len];
    // SAFETY: the copy's mapping, `len` bytes, alive with `h`.
    unsafe { read_card(h.card, &mut bytes) };
    if h.guarded {
        guard(title, len, false);
        h.guarded = false;
    }
    let written = crate::watch::writing(title, len);
    // SAFETY: the object's memory in the title's heap, committed and
    // writable while the object is alive.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), title as *mut u8, len) };
    drop(written);
    count(6, 1);
    // The locks open now may have the copy's pointer.
    if object.lock_open() {
        h.left = Some(bytes);
        let mut held = HELD.write().unwrap_or_else(|e| e.into_inner());
        held.push(h);
        ANY.store(true, Ordering::Release);
    }
    Some((title, len))
}

/// A write lock on `object` was closed, and counted closed: what it wrote into
/// the copy after the object was given back ([`end`]) goes into title memory,
/// only the bytes that changed there (title memory has had other writers since).
pub(crate) fn late(object: &Object) {
    if ANY.load(Ordering::Acquire) && held().iter().any(|h| h.left.is_some() && h.title == object.start) {
        bring_late(object);
    }
}

#[cold]
fn bring_late(object: &Object) {
    drain();
    // The entry, once it is out, lets its copy go with the table free again.
    let (title, before, now, _entry) = {
        let mut held = HELD.write().unwrap_or_else(|e| e.into_inner());
        let Some(i) = held.iter().position(|h| h.left.is_some() && h.title == object.start) else { return };
        let mut now = vec![0u8; held[i].len];
        // SAFETY: the copy's mapping, `len` bytes, alive with the entry.
        unsafe { read_card(held[i].card, &mut now) };
        let title = held[i].title;
        let (before, entry) = if object.lock_open() {
            (held[i].left.replace(now.clone()), None)
        } else {
            let mut h = held.swap_remove(i);
            ANY.store(!held.is_empty(), Ordering::Release);
            (h.left.take(), Some(h))
        };
        (title, before.unwrap_or_default(), now, entry)
    };
    let mut changed = 0usize;
    let mut at = 0;
    while at < now.len().min(before.len()) {
        let same = now[at..].iter().zip(&before[at..]).take_while(|(a, b)| a == b).count();
        at += same;
        let run = now[at..].iter().zip(&before[at..]).take_while(|(a, b)| a != b).count();
        if run != 0 {
            let written = crate::watch::writing(title + at, run);
            // SAFETY: inside the object's memory in the title's heap, as in
            // `put_back`.
            unsafe { std::ptr::copy_nonoverlapping(now[at..].as_ptr(), (title + at) as *mut u8, run) };
            drop(written);
        }
        changed += run;
        at += run;
    }
    tracing::warn!(
        memory = format_args!("{title:#x}"),
        changed,
        "direct lock: a lock open while its buffer went back to title memory has closed"
    );
}

/// Whether any of title memory `[at, at + len)` is in an object whose copy is
/// the truth.
pub(crate) fn holds(at: usize, len: usize) -> bool {
    ANY.load(Ordering::Acquire)
        && held().iter().any(|h| h.left.is_none() && h.title < at + len && at < h.title + h.len)
}

/// Card memory at `from` into `to`: a line at a time where the processor can
/// (`movntdqa`), as plain loads of write-combined memory go one by one.
///
/// # Safety
/// `from` is readable for `to`'s length.
unsafe fn read_card(from: usize, to: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("sse4.1") {
        use std::arch::x86_64::{__m128i, _mm_mfence, _mm_storeu_si128};
        #[target_feature(enable = "sse4.1")]
        unsafe fn lines(from: usize, to: *mut u8, blocks: usize) {
            // SAFETY: by the caller, `blocks` whole blocks from an aligned address.
            unsafe {
                for i in 0..blocks {
                    let v = std::arch::x86_64::_mm_stream_load_si128((from + 16 * i) as *const __m128i);
                    _mm_storeu_si128(to.add(16 * i).cast(), v);
                }
            }
        }
        let head = (from.next_multiple_of(16) - from).min(to.len());
        let blocks = (to.len() - head) / 16;
        let tail = head + 16 * blocks;
        // SAFETY: inside both; the middle is whole aligned blocks.
        unsafe {
            _mm_mfence();
            std::ptr::copy_nonoverlapping(from as *const u8, to.as_mut_ptr(), head);
            lines(from + head, to.as_mut_ptr().add(head), blocks);
            std::ptr::copy_nonoverlapping((from + tail) as *const u8, to.as_mut_ptr().add(tail), to.len() - tail);
        }
        return;
    }
    // SAFETY: by the caller.
    unsafe { std::ptr::copy_nonoverlapping(from as *const u8, to.as_mut_ptr(), to.len()) };
}

/// `object` is released, or replaced: its copy goes with it.
pub(crate) fn gone(object: &Object) {
    if let Some(h) = take(object, NEVER)
        && h.guarded
    {
        guard(h.title, h.len, false);
    }
    // Locks left open on it end with it.
    if ANY.load(Ordering::Acquire) {
        let mut held = HELD.write().unwrap_or_else(|e| e.into_inner());
        let open: Vec<Held> = held.extract_if(.., |h| h.left.is_some() && h.title == object.start).collect();
        ANY.store(!held.is_empty(), Ordering::Release);
        drop(held);
        drop(open);
    }
}

/// `object`'s entry, out of the table; its state is `then`.
fn take(object: &Object, then: u8) -> Option<Held> {
    if !object.direct.direct() {
        return None;
    }
    object.direct.0.store(then, Ordering::SeqCst);
    let mut held = HELD.write().unwrap_or_else(|e| e.into_inner());
    let i = held.iter().position(|h| h.left.is_none() && h.title == object.start)?;
    let h = held.swap_remove(i);
    ANY.store(!held.is_empty(), Ordering::Release);
    Some(h)
}

/// Title memory `[src, src + dst.len())` was read into `dst`: what of it lies
/// in an object whose copy is the truth is read from the copy instead.
/// Returns whether all of it did (the read of title memory may have failed
/// there).
#[inline]
#[track_caller]
pub(crate) fn overlay(src: usize, dst: &mut [u8]) -> bool {
    ANY.load(Ordering::Acquire) && overlay_from(src, dst, std::panic::Location::caller())
}

#[cold]
fn overlay_from(src: usize, dst: &mut [u8], from: &'static std::panic::Location<'static>) -> bool {
    let end = src + dst.len();
    let mut covered = 0;
    for h in held().iter().filter(|h| h.left.is_none() && h.title < end && src < h.title + h.len) {
        let (a, b) = (src.max(h.title), end.min(h.title + h.len));
        // SAFETY: inside the copy's mapping, alive while the table is held.
        unsafe { read_card(h.card + (a - h.title), &mut dst[a - src..b - src]) };
        covered += b - a;
        count(3, 1);
        count(4, (b - a) as u64);
        let nth = COUNTS[3].load(Ordering::Relaxed);
        if nth <= 16 || nth.is_power_of_two() {
            tracing::warn!(
                at = format_args!("{a:#x}"),
                len = b - a,
                buffer = format_args!("{:#x}+{:#x}", h.title, h.len),
                reader = %from,
                nth,
                "direct lock: the layer read a buffer the title writes in the card's memory (right, but slow)"
            );
        }
    }
    covered != 0 && covered >= dst.len()
}

/// The whole pages of `[at, at + len)` made unreadable, or as they were.
fn guard(at: usize, len: usize, on: bool) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_NOACCESS, PAGE_READWRITE, VirtualProtect};
    let (from, to) = (at.next_multiple_of(4096), (at + len) & !4095);
    if from >= to {
        return false;
    }
    let mut old = 0;
    // SAFETY: whole pages of a live object's memory in the title's heap.
    let ok = unsafe {
        VirtualProtect(from as *const _, to - from, if on { PAGE_NOACCESS } else { PAGE_READWRITE }, &mut old)
    } != 0;
    tracing::info!(at = format_args!("{from:#x}"), len = to - from, on, ok, "direct lock: guard over title memory");
    ok
}

/// The figures of `frames` frames, for the frame lines.
pub(crate) fn report(frames: f64) {
    if !on() {
        return;
    }
    let [locks, closes, bytes, reads, read, taken, back] = std::array::from_fn(|i| COUNTS[i].load(Ordering::Relaxed));
    static BEFORE: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
    static BEFORE_PARTLY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    let per = |i: usize, now: u64| (now - BEFORE[i].swap(now, Ordering::Relaxed)) as f64 / frames.max(1.0);
    let [partly, left_out] = std::array::from_fn(|i| {
        let now = PARTLY[i].load(Ordering::Relaxed);
        (now - BEFORE_PARTLY[i].swap(now, Ordering::Relaxed)) as f64 / frames.max(1.0)
    });
    tracing::info!(
        "direct locks (CAIPI_DIRECT_LOCK), per frame: {:.1} locks given the card's copy, {:.1} closes that sent nothing \
         ({:.2} MB not copied); {partly:.1} closes that sent what was written ({:.2} MB left out); {:.2} reads answered from the card ({:.3} MB); {} buffers now, {taken} ever, {back} \
         given back",
        per(0, locks),
        per(1, closes),
        per(2, bytes) / 1e6,
        left_out / 1e6,
        per(3, reads),
        per(4, read) / 1e6,
        held().len(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_frame_outside_ours_is_found_with_its_registers() {
        // The test's own thread was begun by the system: past our frames
        // comes one of its libraries'.
        let (pc, _) = std::thread::spawn(|| title_caller().expect("a frame")).join().unwrap();
        let ours = crate::uploadstat::ours();
        assert!(pc > 0xFFFF && !(ours.0..ours.1).contains(&pc));
        assert_eq!(written(4096), None);
    }

    fn object(title: &[u8]) -> Arc<Object> {
        Object::new(title.as_ptr() as usize, title.len(), 0, 4, crate::bufobj::Heap::WcHeap, false, false)
    }

    #[test]
    fn the_switch_takes_a_list_or_the_built_one() {
        let some = |guard, list: Option<&[usize]>| Some(Mode { guard, list: list.map(<[usize]>::to_vec) });
        assert_eq!(parse(""), None);
        assert_eq!(parse("0"), None);
        assert_eq!(parse("yes"), None);
        assert_eq!(parse("1"), some(false, None));
        assert_eq!(parse("guard"), some(true, None));
        assert_eq!(parse("guard:0x758e8"), some(true, Some(&[0x758e8])));
        assert_eq!(parse("0x758e8, 24821e3"), some(false, Some(&[0x758e8, 0x24821e3])));
    }

    #[test]
    fn a_lock_gets_the_copy_and_every_reader_its_bytes() {
        BASE.store(1, Ordering::Release);
        let title = vec![1u8; 256];
        let card = vec![1u8; 256];
        let (t, c) = (title.as_ptr() as usize, card.as_ptr() as usize);
        let o = object(&title);
        assert_eq!(opened(&o, t, 2), None);
        // A lock open on it: not now.
        let quiet = |o: &Object| crate::bufobj::quiet(o).expect("no lock open");
        let before = quiet(&o);
        crate::bufobj::lock_opened(&o);
        assert_eq!(crate::bufobj::quiet(&o), None);
        assert!(!decide(&o, c, None, before));
        crate::bufobj::lock_closing(&o);
        assert!(!closing(&o));
        // One was open since the bytes went up: not now either.
        assert!(!decide(&o, c, None, before));
        assert!(decide(&o, c, None, quiet(&o)));
        assert!(o.direct.direct());
        assert_eq!(opened(&o, t + 16, 2), Some(c + 16));
        assert_eq!(opened(&o, t + 16, 5), Some(c + 16));
        assert_eq!(title_of(c + 16), Some(t + 16));
        assert_eq!(title_of(t + 16), None);
        // SAFETY: inside `card`.
        unsafe { ((c + 16) as *mut u8).write_volatile(9) };
        let mut read = vec![1u8; 32];
        assert!(overlay(t + 8, &mut read));
        assert_eq!((read[7], read[8], read[9]), (1, 9, 1));
        assert!(!overlay(t + 256, &mut read));
        // Partly in it: the copy's bytes, and no word for the rest.
        assert!(!overlay(t + 240, &mut read));
        assert!(holds(t + 255, 8) && !holds(t + 256, 8));
        for (at, len) in [(0, 256), (3, 40), (5, 6), (250, 6)] {
            let mut read = vec![0u8; len];
            // SAFETY: inside `card`.
            unsafe { read_card(c + at, &mut read) };
            assert_eq!(read, (at..at + len).map(|i| if i == 16 { 9 } else { 1 }).collect::<Vec<u8>>());
        }
        // A lock that reads: title memory has the bytes again.
        assert_eq!(opened(&o, t, 3), None);
        // SAFETY: inside `title`.
        assert_eq!(unsafe { ((t + 16) as *const u8).read_volatile() }, 9);
        assert!(!closing(&o));
        assert_eq!(title_of(c + 16), None);
        assert_eq!(opened(&o, t, 2), None);
        // Released: nothing is left of it.
        let other = object(&title);
        assert!(decide(&other, c, None, quiet(&other)));
        // A turn without this (the pack never started: off).
        assert!(closing(&other));
        assert!(!other.direct.direct());
        assert_eq!(title_of(c), None);
        assert!(!closing(&other));
        assert!(decide(&other, c, None, quiet(&other)));
        gone(&other);
        assert_eq!(title_of(c), None);
        assert!(!closing(&other));
        // Given back with a lock open on the copy: its pointer is still known,
        // readers read title memory, and its late writes arrive at its close.
        let third = object(&title);
        assert!(decide(&third, c, None, quiet(&third)));
        crate::bufobj::lock_opened(&third);
        assert_eq!(opened(&third, t, 2), Some(c));
        // SAFETY: inside `card` and `title`.
        unsafe { ((c + 20) as *mut u8).write_volatile(20) };
        end(&third, "a test");
        // SAFETY: as above.
        unsafe {
            assert_eq!(((t + 20) as *const u8).read_volatile(), 20);
            ((c + 21) as *mut u8).write_volatile(21);
            ((t + 40) as *mut u8).write_volatile(40);
        }
        assert_eq!(title_of(c + 20), Some(t + 20));
        assert!(!holds(t, 256) && !overlay(t, &mut read));
        crate::bufobj::lock_closing(&third);
        late(&third);
        // SAFETY: as above.
        unsafe {
            assert_eq!(((t + 21) as *const u8).read_volatile(), 21);
            assert_eq!(((t + 40) as *const u8).read_volatile(), 40);
        }
        assert_eq!(title_of(c + 20), None);
        assert!(!ANY.load(Ordering::Acquire));
    }
}
