//! The queue of recordings waiting for a translating thread without the
//! global `Mutex<VecDeque>` and `Condvar` (`CAIPI_THIN_READY=lockfree`).
//!
//! Two bounded rings (Vyukov's multi-producer, multi-consumer queue): one
//! for recordings a blocked submission waits for ([`Ready::push_urgent`]),
//! taken first, and one for the rest, in the order they were handed over.
//! A ring that is full spills into a locked queue, taken in turn with the
//! ring so neither starves. A thread with nothing to take parks on an
//! epoch word with `WaitOnAddress`; a push bumps the epoch and wakes one
//! only when a thread is parked. A parked thread counts itself and looks
//! again before it sleeps, and a push looks at the count after its value is
//! in, each behind a full fence: one of the two sees the other, so no wake
//! is lost. The park is timed all the same ([`Ready::park`]).
//!
//! Taking a recording out of the middle (a waiting thread that translates
//! it itself) is not done here: an entry is only a ticket, and the
//! recording's own flag says who takes it (`Recording::take`); an entry
//! whose recording was taken already is passed over.

use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::mem::MaybeUninit;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*, fence};

/// On a cache line of its own.
#[repr(align(64))]
struct Padded<T>(T);

#[repr(align(64))]
struct Slot<T> {
    /// Vyukov's sequence: the place it can be pushed at (empty), or that
    /// place plus one (full).
    seq: AtomicUsize,
    value: UnsafeCell<MaybeUninit<T>>,
}

/// A bounded ring that many threads push to and pop from.
pub(super) struct Ring<T> {
    slots: Box<[Slot<T>]>,
    mask: usize,
    tail: Padded<AtomicUsize>,
    head: Padded<AtomicUsize>,
}

// SAFETY: a slot's value is written only by the one pusher that won its
// place (the tail's compare-exchange) and read only by the one popper that
// won it (the head's), and the slot's sequence (stored with Release, loaded
// with Acquire) orders the write before the read and the read before the
// next write. Values move between threads, so `T: Send`.
unsafe impl<T: Send> Send for Ring<T> {}
// SAFETY: as above.
unsafe impl<T: Send> Sync for Ring<T> {}

impl<T> Ring<T> {
    /// A ring of `capacity` places, rounded up to a power of two (at least 2).
    pub(super) fn new(capacity: usize) -> Self {
        let capacity = capacity.max(2).next_power_of_two();
        let slots = (0..capacity)
            .map(|i| Slot { seq: AtomicUsize::new(i), value: UnsafeCell::new(MaybeUninit::uninit()) })
            .collect();
        Ring { slots, mask: capacity - 1, tail: Padded(AtomicUsize::new(0)), head: Padded(AtomicUsize::new(0)) }
    }

    /// `value` put at the end; given back if the ring is full.
    pub(super) fn push(&self, value: T) -> Result<(), T> {
        let mut pos = self.tail.0.load(Relaxed);
        loop {
            let slot = &self.slots[pos & self.mask];
            let seq = slot.seq.load(Acquire);
            let dif = seq.wrapping_sub(pos) as isize;
            if dif == 0 {
                match self.tail.0.compare_exchange_weak(pos, pos.wrapping_add(1), Relaxed, Relaxed) {
                    Ok(_) => {
                        // SAFETY: this thread won place `pos`; the slot is
                        // empty (its sequence is `pos`) and no other thread
                        // touches its value until the store below.
                        unsafe { (*slot.value.get()).write(value) };
                        slot.seq.store(pos.wrapping_add(1), Release);
                        return Ok(());
                    }
                    Err(now) => pos = now,
                }
            } else if dif < 0 {
                return Err(value);
            } else {
                pos = self.tail.0.load(Relaxed);
            }
        }
    }

    /// The value at the front, if there is one.
    pub(super) fn pop(&self) -> Option<T> {
        let mut pos = self.head.0.load(Relaxed);
        loop {
            let slot = &self.slots[pos & self.mask];
            let seq = slot.seq.load(Acquire);
            let dif = seq.wrapping_sub(pos.wrapping_add(1)) as isize;
            if dif == 0 {
                match self.head.0.compare_exchange_weak(pos, pos.wrapping_add(1), Relaxed, Relaxed) {
                    Ok(_) => {
                        // SAFETY: this thread won place `pos`, which is full
                        // (its sequence is `pos + 1`, stored after the
                        // value's write); the value is read once.
                        let value = unsafe { (*slot.value.get()).assume_init_read() };
                        slot.seq.store(pos.wrapping_add(self.mask + 1), Release);
                        return Some(value);
                    }
                    Err(now) => pos = now,
                }
            } else if dif < 0 {
                return None;
            } else {
                pos = self.head.0.load(Relaxed);
            }
        }
    }

    /// Whether its front holds a value now. (A push whose place is won but
    /// whose value is not in yet is not seen: it wakes a parked thread
    /// itself once it is in.)
    fn has_any(&self) -> bool {
        let mut pos = self.head.0.load(Acquire);
        loop {
            let seq = self.slots[pos & self.mask].seq.load(Acquire);
            let dif = seq.wrapping_sub(pos.wrapping_add(1)) as isize;
            if dif == 0 {
                return true;
            }
            if dif < 0 {
                return false;
            }
            // Popped meanwhile: the head has moved on.
            pos = self.head.0.load(Acquire);
        }
    }
}

impl<T> Drop for Ring<T> {
    fn drop(&mut self) {
        while self.pop().is_some() {}
    }
}

thread_local! {
    /// Whether this thread looks at the spill before the ring at its next
    /// pop (taken in turn while there is a spill).
    static SPILL_FIRST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The queue: an urgent ring, the ring, the spill of both, and the threads
/// parked on it.
pub(super) struct Ready<T> {
    urgent: Ring<T>,
    main: Ring<T>,
    spill: Mutex<VecDeque<T>>,
    /// Values in [`Self::spill`] (changed under its lock).
    spilled: AtomicUsize,
    /// Bumped by a push that finds a thread parked: the word they wait on.
    epoch: Padded<AtomicU32>,
    /// Threads parked or about to park.
    parked: Padded<AtomicU32>,
}

impl<T> Ready<T> {
    /// A queue whose ring holds `capacity` before it spills, and its urgent
    /// ring a quarter of that.
    pub(super) fn new(capacity: usize) -> Self {
        Ready {
            urgent: Ring::new((capacity / 4).max(2)),
            main: Ring::new(capacity),
            spill: Mutex::new(VecDeque::new()),
            spilled: AtomicUsize::new(0),
            epoch: Padded(AtomicU32::new(0)),
            parked: Padded(AtomicU32::new(0)),
        }
    }

    /// `value` put at the end, and a parked thread woken.
    pub(super) fn push(&self, value: T) {
        if let Err(value) = self.main.push(value) {
            self.spill_push(value);
        }
        self.wake_one();
    }

    /// `value` put at the end of the urgent ring, taken before the others.
    pub(super) fn push_urgent(&self, value: T) {
        if let Err(value) = self.urgent.push(value) {
            self.spill_push(value);
        }
        self.wake_one();
    }

    fn spill_push(&self, value: T) {
        let mut spill = self.spill.lock().unwrap_or_else(|e| e.into_inner());
        spill.push_back(value);
        self.spilled.fetch_add(1, Release);
    }

    fn spill_pop(&self) -> Option<T> {
        let mut spill = self.spill.lock().unwrap_or_else(|e| e.into_inner());
        let value = spill.pop_front()?;
        self.spilled.fetch_sub(1, Release);
        Some(value)
    }

    /// The next value: the urgent ring's first, then the ring's and the
    /// spill's in turn.
    pub(super) fn pop(&self) -> Option<T> {
        if let Some(value) = self.urgent.pop() {
            return Some(value);
        }
        if self.spilled.load(Acquire) != 0 {
            let first = SPILL_FIRST.with(|f| f.replace(!f.get()));
            if first && let Some(value) = self.spill_pop() {
                return Some(value);
            }
        }
        if let Some(value) = self.main.pop() {
            return Some(value);
        }
        if self.spilled.load(Acquire) != 0 {
            return self.spill_pop();
        }
        None
    }

    /// Whether there is a value to take now.
    fn has_any(&self) -> bool {
        self.urgent.has_any() || self.spilled.load(Acquire) != 0 || self.main.has_any()
    }

    /// After a push: a parked thread woken, if any is.
    fn wake_one(&self) {
        // (Against the fence in `park`: either this sees the parked count,
        // or the parked thread's look sees the value.)
        fence(SeqCst);
        if self.parked.0.load(Relaxed) != 0 {
            self.epoch.0.fetch_add(1, Release);
            wake_single(&self.epoch.0);
        }
    }

    /// Every parked thread woken (a test's end).
    #[cfg(test)]
    pub(super) fn wake_all(&self) {
        self.epoch.0.fetch_add(1, Release);
        wake_all(&self.epoch.0);
    }

    /// Sleeps until a push wakes it, unless there is a value to take; at
    /// most `timeout_ms`. True if it slept the whole time and finds a value
    /// that no push woke it for: a wake that would have been lost.
    pub(super) fn park(&self, timeout_ms: u32) -> bool {
        let seen = self.epoch.0.load(Acquire);
        self.parked.0.fetch_add(1, SeqCst);
        fence(SeqCst);
        let mut rescued = false;
        if !self.has_any() {
            let woken = wait_on(&self.epoch.0, seen, timeout_ms);
            rescued = !woken && self.epoch.0.load(Acquire) == seen && self.has_any();
        }
        self.parked.0.fetch_sub(1, SeqCst);
        rescued
    }
}

/// Sleeps while `word` is `seen`, at most `timeout_ms`; false if it timed
/// out (or may have: a spurious return looks woken).
pub(super) fn wait_on(word: &AtomicU32, seen: u32, timeout_ms: u32) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::WaitOnAddress;
        // SAFETY: `word` and `seen` are live, aligned 4-byte values for the
        // whole call.
        unsafe { WaitOnAddress(word.as_ptr().cast(), std::ptr::from_ref(&seen).cast(), 4, timeout_ms) != 0 }
    }
    #[cfg(not(windows))]
    {
        if word.load(Acquire) == seen {
            std::thread::sleep(std::time::Duration::from_millis(u64::from(timeout_ms.min(1))));
        }
        word.load(Acquire) != seen
    }
}

pub(super) fn wake_single(word: &AtomicU32) {
    #[cfg(windows)]
    // SAFETY: the address of a live word, used only as a key.
    unsafe {
        windows_sys::Win32::System::Threading::WakeByAddressSingle(word.as_ptr().cast());
    }
    #[cfg(not(windows))]
    let _ = word;
}

#[cfg(test)]
fn wake_all(word: &AtomicU32) {
    #[cfg(windows)]
    // SAFETY: the address of a live word, used only as a key.
    unsafe {
        windows_sys::Win32::System::Threading::WakeByAddressAll(word.as_ptr().cast());
    }
    #[cfg(not(windows))]
    let _ = word;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64};

    #[test]
    fn a_ring_is_first_in_first_out_and_says_when_it_is_full() {
        let ring = Ring::new(4);
        for i in 0..4 {
            assert!(ring.push(i).is_ok());
        }
        assert_eq!(ring.push(9), Err(9));
        assert!(ring.has_any());
        for i in 0..4 {
            assert_eq!(ring.pop(), Some(i));
        }
        assert_eq!(ring.pop(), None);
        assert!(!ring.has_any());
        // Around the end of the places, many times.
        for i in 0..1000 {
            ring.push(i).unwrap();
            ring.push(i + 1).unwrap();
            assert_eq!(ring.pop(), Some(i));
            assert_eq!(ring.pop(), Some(i + 1));
        }
    }

    #[test]
    fn a_ring_drops_what_it_still_holds() {
        let held = Arc::new(());
        {
            let ring = Ring::new(8);
            for _ in 0..5 {
                ring.push(held.clone()).unwrap();
            }
            ring.pop();
        }
        assert_eq!(Arc::strong_count(&held), 1);
    }

    #[test]
    fn urgent_values_go_first_and_a_spill_is_not_starved() {
        let ready = Ready::new(4);
        for i in 0..8 {
            ready.push(i);
        }
        // Four in the ring, four spilled.
        assert_eq!(ready.spilled.load(Relaxed), 4);
        ready.push_urgent(100);
        assert_eq!(ready.pop(), Some(100));
        let mut got: Vec<i32> = std::iter::from_fn(|| ready.pop()).collect();
        assert_eq!(got.len(), 8);
        // Ring and spill taken in turn, each in its order.
        let spilled: Vec<i32> = got.iter().copied().filter(|&i| i >= 4).collect();
        assert_eq!(spilled, [4, 5, 6, 7]);
        assert!(got[..2].iter().any(|&i| i >= 4), "the spill waited behind the whole ring: {got:?}");
        got.sort_unstable();
        assert_eq!(got, (0..8).collect::<Vec<_>>());
        assert!(!ready.has_any());
    }

    /// A job as a recording is to the queue: an entry is a ticket, and its
    /// flag says who takes it.
    struct Job {
        id: usize,
        queued: AtomicBool,
        runs: AtomicU64,
    }

    impl Job {
        fn take(&self) -> bool {
            self.queued.load(Relaxed) && self.queued.compare_exchange(true, false, AcqRel, Relaxed).is_ok()
        }
    }

    /// Many producers and consumers, a ring small enough to spill, urgent
    /// tickets and threads that take jobs out of the middle: every job runs
    /// once, none is lost, and no consumer ever sleeps out its (long) park
    /// with a value waiting that no push woke it for.
    fn stress(capacity: usize, producers: usize, consumers: usize, per: usize) {
        let urgent = |i: usize| i % 7 == 3;
        let ready = Arc::new(Ready::<Arc<Job>>::new(capacity));
        let jobs: Arc<Vec<Arc<Job>>> = Arc::new(
            (0..producers * per)
                .map(|id| Arc::new(Job { id, queued: AtomicBool::new(false), runs: AtomicU64::new(0) }))
                .collect(),
        );
        let ran = Arc::new(AtomicU64::new(0));
        let rescued = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let total = (producers * per) as u64;
        let mut threads = Vec::new();
        for c in 0..consumers {
            let (ready, ran, rescued, stop) = (ready.clone(), ran.clone(), rescued.clone(), stop.clone());
            threads.push(std::thread::spawn(move || {
                // (Per producer, the last job not put first this consumer
                // ran: order kept when nothing spills.)
                let mut last = vec![None::<usize>; producers];
                while !stop.load(Acquire) {
                    match ready.pop() {
                        Some(job) => {
                            if job.take() {
                                job.runs.fetch_add(1, Relaxed);
                                if ran.fetch_add(1, AcqRel) + 1 == total {
                                    stop.store(true, Release);
                                    ready.wake_all();
                                }
                                if capacity >= producers * per && !urgent(job.id % per) {
                                    let (p, i) = (job.id / per, job.id % per);
                                    assert!(last[p].is_none_or(|l| l < i), "consumer {c}: job {i} of {p} after {last:?}");
                                    last[p] = Some(i);
                                }
                            }
                        }
                        None => {
                            if ready.park(2000) {
                                rescued.fetch_add(1, Relaxed);
                            }
                        }
                    }
                }
            }));
        }
        for p in 0..producers {
            let (ready, jobs) = (ready.clone(), jobs.clone());
            threads.push(std::thread::spawn(move || {
                for i in 0..per {
                    let job = &jobs[p * per + i];
                    job.queued.store(true, Release);
                    if urgent(i) {
                        ready.push_urgent(job.clone());
                    } else {
                        ready.push(job.clone());
                    }
                    if i % 64 == 0 {
                        std::thread::yield_now();
                    }
                }
            }));
        }
        // Waiting threads that translate a recording themselves: they take
        // jobs out of the middle; their tickets stay in the queue.
        for t in 0..2 {
            let (jobs, ran, stop, ready) = (jobs.clone(), ran.clone(), stop.clone(), ready.clone());
            threads.push(std::thread::spawn(move || {
                let mut i = t;
                while !stop.load(Acquire) {
                    let job = &jobs[i % jobs.len()];
                    if job.take() {
                        job.runs.fetch_add(1, Relaxed);
                        if ran.fetch_add(1, AcqRel) + 1 == total {
                            stop.store(true, Release);
                            ready.wake_all();
                        }
                    }
                    i += 13;
                    std::hint::spin_loop();
                }
            }));
        }
        let started = std::time::Instant::now();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(ran.load(Relaxed), total);
        for job in jobs.iter() {
            assert_eq!(job.runs.load(Relaxed), 1, "job {} ran {} times", job.id, job.runs.load(Relaxed));
        }
        assert_eq!(rescued.load(Relaxed), 0, "a consumer slept out its park with work waiting");
        assert!(started.elapsed() < std::time::Duration::from_secs(60));
        // Tickets left behind (jobs taken out of the middle) are dropped
        // with the queue.
        drop(ready);
        for job in jobs.iter() {
            assert_eq!(Arc::strong_count(job), 1);
        }
    }

    #[test]
    fn many_producers_and_consumers_lose_nothing() {
        stress(1 << 16, 8, 8, 4000);
    }

    #[test]
    fn many_producers_and_consumers_lose_nothing_when_it_spills() {
        stress(16, 8, 8, 4000);
    }
}
