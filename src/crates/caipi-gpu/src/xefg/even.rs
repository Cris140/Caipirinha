//! Pictures at even times with XeSS frame generation (`CAIPI_XEFG_EVEN`).
//!
//! Intel's swap chain asks Windows for each picture at a time of its own reckoning, before the card has finished it. When the card has much to
//! do, the picture is ready anywhere between 3 and 17 ms after that, and with the card at its limit the generated picture and the title's own are
//! ready one right behind the other: 60 pictures a second that do not look like 60.
//!
//! Here the present Intel makes on Windows' own swap chain waits until the card is through with the picture, and one that is ready sooner than its
//! turn waits for that: a step behind the picture before it ([`Clock`]). One that is late is shown at once.
//!
//! How long a step is can only be seen by the pictures themselves, and those were held here: whoever takes the whole of what he measures keeps
//! every delay for good and slows the game down (the first version did: from 28 frames a second to 15). So a picture is held for [`PART`] of a step
//! only. Then what is measured shrinks by itself to what the game can do.
//!
//! Windows' swap chain and Intel's queue are found by looking at the calls Intel makes while it builds its chain ([`watched`]).
use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{GUID, HRESULT, Interface};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

/// Pairs whose distance gives the length of a step.
const PAIRS: usize = 24;
/// Of a step, so many hundredths are waited for.
const PART: u32 = 95;
/// No picture is held when its step is longer than this.
const LONGEST: Duration = Duration::from_millis(60);
/// Windows wakes a thread somewhat late.
const AWAKE: Duration = Duration::from_micros(1200);
/// The card is not waited for longer.
const CARD: u32 = 100;

/// `CAIPI_XEFG_EVEN` (off by default): see the module.
fn even() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_XEFG_EVEN");
        tracing::info!(on, "XeSS frame generation: a picture that is ready early waits for its turn (CAIPI_XEFG_EVEN)");
        on
    })
}

/// `CAIPI_XEFG_QUEUE_HIGH` (off by default): Intel's queue, which makes and shows the pictures, goes before the title's.
fn high() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_XEFG_QUEUE_HIGH");
        tracing::info!(on, "XeSS frame generation: Intel's queue goes before the title's on the card (CAIPI_XEFG_QUEUE_HIGH)");
        on
    })
}

/// When pictures are shown.
#[derive(Default)]
struct Clock {
    /// When the last ones were shown.
    shown: VecDeque<Instant>,
}

impl Clock {
    fn last(&self) -> Option<Instant> {
        self.shown.back().copied()
    }

    /// The time between two pictures when `each` belong to one of the title's frames: from how far apart the same ones of two frames are.
    fn step(&self, each: usize) -> Option<Duration> {
        let mut pairs: Vec<Duration> = (each..self.shown.len()).rev().take(PAIRS).map(|i| self.shown[i] - self.shown[i - each]).collect();
        if pairs.len() < 5 {
            return None;
        }
        pairs.sort_unstable();
        // Their mean: what one picture strays by is in two of them, once for and once against. But without those of a long frame.
        let middle = pairs[pairs.len() / 2];
        let usual: Vec<Duration> = pairs.into_iter().filter(|&p| p * 2 > middle && p < middle * 3 / 2).collect();
        Some(usual.iter().sum::<Duration>() / (usual.len() * each) as u32)
    }

    /// A picture is ready `now`, one of `each` to a frame of the title's: when it is shown.
    fn turn(&mut self, now: Instant, each: usize) -> Instant {
        // (After a pause nothing from before it counts.)
        if self.last().is_some_and(|last| now.saturating_duration_since(last) > 6 * LONGEST) {
            self.shown.clear();
        }
        let turn = match (self.last(), self.step(each)) {
            (Some(last), Some(step)) if step < LONGEST => (last + step * PART / 100).max(now),
            _ => now,
        };
        self.shown.push_back(turn);
        if self.shown.len() > PAIRS + each {
            self.shown.pop_front();
        }
        turn
    }
}

/// Windows' swap chain under Intel's, and what its pictures are waited for with.
struct Below {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    event: usize,
    asked: u64,
    clock: Clock,
}

impl Drop for Below {
    fn drop(&mut self) {
        // SAFETY: our event, which nobody waits for any more.
        let _ = unsafe { CloseHandle(HANDLE(self.event as *mut _)) };
    }
}

static BELOW: Mutex<Option<Below>> = Mutex::new(None);
/// The address of that swap chain (0: none).
static CHAIN: AtomicUsize = AtomicUsize::new(0);
/// The functions that were in the tables we wrote to.
static PRESENT: AtomicUsize = AtomicUsize::new(0);
static PRESENT1: AtomicUsize = AtomicUsize::new(0);
static MAKE_QUEUE: AtomicUsize = AtomicUsize::new(0);
static MAKE_CHAIN: AtomicUsize = AtomicUsize::new(0);

/// Pictures; of them late; microseconds the card was waited for, pictures held, and the unevenness of what was asked for and of what was shown.
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

thread_local! {
    /// This thread is having Intel build its swap chain.
    static BUILDS: Cell<bool> = const { Cell::new(false) };
}

fn below() -> MutexGuard<'static, Option<Below>> {
    BELOW.lock().unwrap_or_else(|e| e.into_inner())
}

type MakeQueue = unsafe extern "system" fn(*mut c_void, *const D3D12_COMMAND_QUEUE_DESC, *const GUID, *mut *mut c_void) -> HRESULT;
type MakeChain = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    HWND,
    *const DXGI_SWAP_CHAIN_DESC1,
    *const DXGI_SWAP_CHAIN_FULLSCREEN_DESC,
    *mut c_void,
    *mut *mut c_void,
) -> HRESULT;
type Present = unsafe extern "system" fn(*mut c_void, u32, DXGI_PRESENT) -> HRESULT;
type Present1 = unsafe extern "system" fn(*mut c_void, u32, DXGI_PRESENT, *const DXGI_PRESENT_PARAMETERS) -> HRESULT;

/// Puts `new` where `slot` has `old`. Whether it did.
///
/// # Safety
/// `slot` is an entry of a method table of a library that stays loaded.
unsafe fn put(slot: *const usize, old: usize, new: usize) -> bool {
    let mut was = 0;
    // SAFETY: the caller's; the page is as it was afterwards.
    unsafe {
        if VirtualProtect(slot.cast(), size_of::<usize>(), PAGE_READWRITE, &mut was) == 0 {
            return false;
        }
        let done = AtomicUsize::from_ptr(slot.cast_mut()).compare_exchange(old, new, SeqCst, SeqCst).is_ok();
        VirtualProtect(slot.cast(), size_of::<usize>(), was, &mut was);
        done
    }
}

/// An entry of a table that is ours for a while.
struct Taken {
    slot: *const usize,
    old: usize,
    new: usize,
}

impl Taken {
    /// # Safety
    /// As for [`put`]; `new` is a function of the entry's kind that calls what is in `keep`.
    unsafe fn new(slot: *const usize, new: usize, keep: &AtomicUsize) -> Option<Taken> {
        // SAFETY: a table's entry.
        let old = unsafe { *slot };
        if old == new {
            return None;
        }
        keep.store(old, Release);
        // SAFETY: the caller's.
        unsafe { put(slot, old, new) }.then_some(Taken { slot, old, new })
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        // SAFETY: the same entry. (Somebody else's by now: it stays.)
        unsafe { put(self.slot, self.new, self.old) };
    }
}

/// Has Intel build its swap chain (`build`) and notes which queue and which swap chain of Windows' it makes for it.
pub(super) fn watched<R>(device: &ID3D12Device, factory: &IDXGIFactory2, build: impl FnOnce() -> R) -> R {
    if !even() && !high() {
        return build();
    }
    gone();
    // SAFETY: the tables of two live objects of system libraries, whose functions have these types; both are put back when this returns.
    let taken = unsafe {
        [
            Taken::new(&raw const device.vtable().CreateCommandQueue as *const usize, make_queue as *const () as usize, &MAKE_QUEUE),
            Taken::new(&raw const factory.vtable().CreateSwapChainForHwnd as *const usize, make_chain as *const () as usize, &MAKE_CHAIN),
        ]
    };
    BUILDS.set(true);
    let made = build();
    BUILDS.set(false);
    drop(taken);
    let found = CHAIN.load(Acquire) != 0;
    if found {
        tracing::info!("XeSS frame generation: Windows' swap chain under Intel's was found");
    } else {
        tracing::warn!("XeSS frame generation: Windows' swap chain under Intel's was not found; its pictures are shown when Intel asks");
    }
    made
}

/// Intel's swap chain goes.
pub(super) fn gone() {
    CHAIN.store(0, Release);
    *below() = None;
}

unsafe extern "system" fn make_queue(this: *mut c_void, desc: *const D3D12_COMMAND_QUEUE_DESC, id: *const GUID, out: *mut *mut c_void) -> HRESULT {
    // SAFETY: what was in the table, which has this type.
    let make: MakeQueue = unsafe { std::mem::transmute(MAKE_QUEUE.load(Acquire)) };
    // SAFETY: the caller's arguments.
    unsafe {
        if BUILDS.get() && !desc.is_null() {
            let mut d = *desc;
            tracing::info!(kind = d.Type.0, priority = d.Priority, "XeSS frame generation: Intel makes a queue");
            if high() && d.Type == D3D12_COMMAND_LIST_TYPE_DIRECT {
                d.Priority = D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0;
                let made = make(this, &d, id, out);
                if made.is_ok() {
                    return made;
                }
                tracing::warn!("XeSS frame generation: no queue that goes before the others ({made:?})");
            }
        }
        make(this, desc, id, out)
    }
}

unsafe extern "system" fn make_chain(
    this: *mut c_void,
    on: *mut c_void,
    hwnd: HWND,
    desc: *const DXGI_SWAP_CHAIN_DESC1,
    full: *const DXGI_SWAP_CHAIN_FULLSCREEN_DESC,
    output: *mut c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: what was in the table, which has this type; the caller's arguments.
    unsafe {
        let make: MakeChain = std::mem::transmute(MAKE_CHAIN.load(Acquire));
        let made = make(this, on, hwnd, desc, full, output, out);
        if BUILDS.get() && even() && made.is_ok() && !out.is_null() && !(*out).is_null() && !on.is_null() {
            found(on, *out);
        }
        made
    }
}

/// Windows' swap chain `chain` was made, on the queue `on`.
///
/// # Safety
/// Both are live objects.
unsafe fn found(on: *mut c_void, chain: *mut c_void) {
    // SAFETY: live objects; references of our own are let go of again, but for the queue's ([`gone`]).
    unsafe {
        let Some(Ok(queue)) = windows::core::IUnknown::from_raw_borrowed(&on).map(|u| u.cast::<ID3D12CommandQueue>()) else { return };
        let mut device: Option<ID3D12Device> = None;
        if queue.GetDevice(&mut device).is_err() {
            return;
        }
        let Some(fence) = device.and_then(|d| d.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE).ok()) else { return };
        let Ok(event) = CreateEventW(None, false, false, None) else { return };
        let table = *chain.cast::<*const IDXGISwapChain1_Vtbl>();
        // (These stay ours: the table is every swap chain's of Windows, and the others' calls go straight on.)
        for (slot, new, keep) in [
            (&raw const (*table).base__.Present as *const usize, present as *const () as usize, &PRESENT),
            (&raw const (*table).Present1 as *const usize, present1 as *const () as usize, &PRESENT1),
        ] {
            if let Some(taken) = Taken::new(slot, new, keep) {
                std::mem::forget(taken);
            }
        }
        *below() = Some(Below { queue, fence, event: event.0 as usize, asked: 0, clock: Clock::default() });
        CHAIN.store(chain as usize, Release);
    }
}

unsafe extern "system" fn present(this: *mut c_void, interval: u32, flags: DXGI_PRESENT) -> HRESULT {
    wait(this, flags);
    // SAFETY: what was in the table, which has this type; the caller's arguments.
    unsafe { std::mem::transmute::<usize, Present>(PRESENT.load(Acquire))(this, interval, flags) }
}

unsafe extern "system" fn present1(this: *mut c_void, interval: u32, flags: DXGI_PRESENT, more: *const DXGI_PRESENT_PARAMETERS) -> HRESULT {
    wait(this, flags);
    // SAFETY: as in `present`.
    unsafe { std::mem::transmute::<usize, Present1>(PRESENT1.load(Acquire))(this, interval, flags, more) }
}

/// Before a picture is handed to Windows: until the card is through with it, and it is its turn.
fn wait(chain: *mut c_void, flags: DXGI_PRESENT) {
    if chain as usize != CHAIN.load(Acquire) || flags.0 & DXGI_PRESENT_TEST.0 != 0 {
        return;
    }
    let each = super::shown_per_frame() as usize;
    if each < 2 {
        return;
    }
    // (Intel makes one present after the other; the lock is nobody else's but at the chain's end.)
    let mut below = below();
    let Some(b) = below.as_mut() else { return };
    let asked = Instant::now();
    b.asked += 1;
    // SAFETY: the queue the swap chain shows its pictures on, our fence and our event.
    unsafe {
        if b.queue.Signal(&b.fence, b.asked).is_err() {
            return;
        }
        if b.fence.GetCompletedValue() < b.asked && b.fence.SetEventOnCompletion(b.asked, HANDLE(b.event as *mut _)).is_ok() {
            while b.fence.GetCompletedValue() < b.asked {
                if WaitForSingleObject(HANDLE(b.event as *mut _), CARD).0 != 0 {
                    break;
                }
            }
        }
    }
    let ready = Instant::now();
    let before = b.clock.last();
    let turn = b.clock.turn(ready, each);
    let step = b.clock.step(each).unwrap_or_default();
    until(turn);
    let [pictures, late, card, held, off, _] = &COUNTS;
    pictures.fetch_add(1, Relaxed);
    late.fetch_add((turn <= ready).into(), Relaxed);
    card.fetch_add((ready - asked).as_micros() as u64, Relaxed);
    held.fetch_add(turn.saturating_duration_since(ready).as_micros() as u64, Relaxed);
    if let Some(before) = before {
        off.fetch_add((turn - before).abs_diff(step).as_micros() as u64, Relaxed);
    }
}

fn until(turn: Instant) {
    if let Some(sleep) = turn.saturating_duration_since(Instant::now()).checked_sub(AWAKE) {
        std::thread::sleep(sleep);
    }
    while Instant::now() < turn {
        std::hint::spin_loop();
    }
}

/// For the log, since it was last asked.
pub(super) fn line() -> Option<String> {
    let [pictures, late, card, held, off, _] = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    let of = |n: u64| n as f64 / pictures as f64 / 1000.0;
    (pictures > 0).then(|| {
        format!(
            "{pictures} pictures, {late} of them shown late; to each: the card {:.1} ms, held {:.1} ms, off the step {:.2} ms",
            of(card),
            of(held),
            of(off)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const US: Duration = Duration::from_micros(1);

    /// A game whose `n`th frame has its two pictures ready `ready(n)` microseconds after the frame before it was through with its own work of `work`,
    /// or after its pictures were shown, whichever is later. The unevenness of the pictures shown (the mean) once the clock has settled, and the time of a frame.
    fn shown(frames: u64, work: u64, ready: impl Fn(u64) -> [u64; 2]) -> (u64, u64) {
        let start = Instant::now();
        let mut c = Clock::default();
        let (mut free, mut begun, mut all) = (start, start, Vec::new());
        for n in 0..frames {
            for r in ready(n) {
                // (A picture is not made before the one ahead of it was shown: the same threads make them.)
                free = c.turn((begun + r as u32 * US).max(free), 2);
                all.push(free);
            }
            // Its next frame waits for a place, two behind.
            begun = (begun + work as u32 * US).max(free.checked_sub(work as u32 * US).unwrap_or(begun));
        }
        let tail = &all[all.len() / 2..];
        let step = (tail[tail.len() - 1] - tail[0]).as_micros() as u64 / (tail.len() as u64 - 1);
        let off = tail.windows(2).map(|w| ((w[1] - w[0]).as_micros() as u64).abs_diff(step)).sum::<u64>() / (tail.len() as u64 - 1);
        (off, 2 * step)
    }

    /// Something uneven that is the same every time.
    fn any(i: u64, most: u64) -> u64 {
        (i.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40) % most
    }

    #[test]
    fn two_that_are_ready_together_are_shown_a_step_apart_and_the_game_is_no_slower() {
        // The card at its limit: 36 ms to a frame, both its pictures ready within a millisecond. As they come, they stray by 17 ms.
        let (off, frame) = shown(1000, 36_000, |n| [any(n, 1500), any(n, 1500) + 800]);
        assert!(off < 1500, "{off}");
        assert!(frame.abs_diff(36_000) < 200, "{frame}");
    }

    #[test]
    fn even_ones_are_not_held() {
        let start = Instant::now();
        let mut c = Clock::default();
        for i in 0..200u32 {
            let now = start + i * 16_667 * US;
            assert_eq!(c.turn(now, 2), now);
        }
    }

    #[test]
    fn one_that_comes_early_waits_and_one_that_comes_late_does_not() {
        let start = Instant::now();
        let mut c = Clock::default();
        for i in 0..60u32 {
            c.turn(start + i * 16_667 * US, 2);
        }
        let (early, late) = (start + (60 * 16_667 - 5_000) * US, start + (62 * 16_667 + 3_000) * US);
        let turn = c.turn(early, 2);
        assert!(turn > early + 4_000 * US && turn < early + 5_000 * US, "{:?}", turn - early);
        assert_eq!(c.turn(late, 2), late);
    }

    #[test]
    fn a_game_that_was_slow_is_as_fast_as_before_afterwards() {
        // 28 frames a second, then for two seconds only 14, then 28 again.
        let start = Instant::now();
        let mut c = Clock::default();
        let (mut free, mut last) = (start, Vec::new());
        let mut at = 0u64;
        for n in 0..400u64 {
            at += if (100..130).contains(&n) { 72_000 } else { 36_000 };
            for r in [0, 500] {
                free = c.turn((start + (at + r) as u32 * US).max(free), 2);
                last.push(free.saturating_duration_since(start + at as u32 * US));
            }
        }
        // No picture is behind its own time by more than its step.
        assert!(last[700..].iter().all(|&l| l < 19_000 * US), "{:?}", last[700..].iter().max());
    }

    #[test]
    fn after_a_pause_it_begins_anew() {
        let start = Instant::now();
        let mut c = Clock::default();
        for i in 0..60u32 {
            c.turn(start + i * 16_667 * US, 2);
        }
        let later = start + Duration::from_secs(3);
        assert_eq!([0, 1, 2].map(|i| c.turn(later + i * US, 2)), [0, 1, 2].map(|i| later + i * US));
    }

    #[test]
    fn a_table_is_as_it_was_afterwards() {
        let table = [1usize, 2, 3];
        let keep = AtomicUsize::new(0);
        // SAFETY: a table of our own.
        let taken = unsafe { Taken::new(&raw const table[1], 9, &keep) }.expect("the entry");
        // SAFETY: the same one.
        assert_eq!((unsafe { (&raw const table[1]).read_volatile() }, keep.load(Relaxed)), (9, 2));
        drop(taken);
        // SAFETY: the same one.
        assert_eq!(unsafe { (&raw const table[1]).read_volatile() }, 2);
    }
}
