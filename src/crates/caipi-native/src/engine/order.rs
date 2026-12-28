//! Which of a frame's recording jobs the engine's threads take first.
//!
//! The render thread cuts a frame into some fifty jobs, a stretch of its draws and dispatches each, and puts them into a ring in the frame's order; the
//! recording threads take the oldest there is. On the console recording is cheap and no job stands out. On a PC one does: in the city (583 frames of a
//! drive on a Ryzen 7 7800X3D, 54 ms of recording a frame on eight threads) the lighting's took 9.6 ms. It stands so far back in the ring that it was
//! begun 3.9 ms after the first one, and in 572 of those frames it was the last one done, after 13.9 ms, while the other threads had nothing left.
//!
//! So a thread that comes for a job gets the longest one that waits, if the others would hardly be done with the rest before it ([`choice`]). All the
//! others keep the frame's order, in which the card runs their lists. For the jobs of those frames that comes to 10.0 ms, and 9.6 would be the least.
//!
//! Some jobs cannot begin at once: all are queued together, and the thread stands in such a one until the engine knows what is seen of it. Taken too
//! early it is done no sooner, and its thread is missing for the others. So none is taken ahead of its turn before it can begin ([`ready_at`]). That and
//! how long a job takes is measured whenever one is recorded, so the choice follows the place, the settings and the PC.
//!
//! The engine hands the memory for commands out in the jobs' order: the first one that is not done can always go on, one far behind it waits until those
//! before it are done. Were every thread in a job it took ahead of its turn, the first one could wait in the ring for them, and they for it. So half of
//! the threads keep the order.
//!
//! Whoever records a job goes before the engine's other threads as long as it does ([`raise`]): the engine's workers stand above its recording
//! threads, and pushed the lighting's off its processor twelve times a frame.
//!
//! `CAIPI_PC_RAISE` says from how many microseconds on a job is long enough for that (nought: every job). A recording thread was found to stand 6 ms of a
//! frame of 26 without a processor, ready to go on (a Ryzen 7 5700X, 13.6 of its 16 logical processors busy). Several numbers with commas between them take
//! turns, one for each report in the log: that is for measuring.
//!
//! When the simulation is what the frame waits for, a thread need not go first to record: it takes a processor from what is late. How late that is the
//! render thread knows, for it stands until the simulation has come to where they meet ([`synced`]). The longer it stood there, the longer the jobs whose
//! threads stay below the engine's workers, and the shorter, the fewer ([`behind`]). That is one of the ways of [`super::ranks`].
//!
//! `CAIPI_PC_JOB_ORDER=0` leaves all of it as the engine has it. What was measured is in the log either way.
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use caipi_game::hooks::Hooks;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_TIME_CRITICAL,
};

use super::ranks::{self, Part};
use super::ring::{PhaseRing, RING};
use crate::render::relay;

/// The engine numbers its kinds of jobs; there are fewer than so many. And no more than so many wait at once.
const KINDS: usize = 256;
const MOST: usize = 128;

/// The least a job has to take to go ahead of its turn (microseconds): a shorter one cannot hold the frame up by much, wherever it stands.
const LONG: u32 = 3_000;
/// Threads are raised for jobs that take at least so long: for all of them. (Only for long ones the frames took 0.9 ms more, in two sessions of the game.)
const RAISED: u32 = 0;

/// How long the render thread should stand for the simulation (microseconds a frame, on average). Frames differ by some milliseconds: with less, the
/// recording would be the later one in many of them.
const STANDS: std::ops::Range<u32> = 1_000..2_000;
/// Longer than any job takes.
const ANY: u32 = 20_000;

/// Jobs that take less than this may be recorded behind the engine's workers, if it was `before` and the render thread stands so long for the simulation.
/// (From none to all in a second, and back in less.)
fn behind(before: u32, stands: u32) -> u32 {
    if stands >= STANDS.end {
        (before + before / 16 + 50).min(ANY)
    } else if stands < STANDS.start {
        (before - before / 6).saturating_sub(50)
    } else {
        before
    }
}

/// The numbers `CAIPI_PC_RAISE` says.
fn raises(says: Option<&str>) -> Vec<u32> {
    let all: Vec<u32> = says.unwrap_or("").split(',').filter_map(|n| n.trim().parse().ok()).collect();
    if all.is_empty() { vec![RAISED] } else { all }
}

/// What is known of a kind of job, in microseconds; moments are counted from when the frame's first job was queued.
#[derive(Default)]
struct Kind {
    /// How long it takes to record, on average (nought: none was recorded yet).
    takes: AtomicU32,
    /// When a thread took it last, and from when on it can begin.
    taken: AtomicU32,
    ready: AtomicU32,
    /// When it begins, on average: for the log.
    begins: AtomicU32,
    /// Another thread calls the driver for it.
    relayed: AtomicBool,
}

/// A job a thread took out of the ring.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Took {
    kind: usize,
    /// Others were before it.
    ahead: bool,
}

thread_local! {
    /// The job this thread is about to record.
    static TOOK: Cell<Option<Took>> = const { Cell::new(None) };
}

/// The frames since the last line in the log.
struct Tally {
    frames: u32,
    jobs: u64,
    /// How many were done within each tenth of a millisecond.
    done: [u32; 600],
    /// Until the next frame's first job was queued, all together (microseconds).
    rest: u64,
    /// How often each kind was the last one done.
    last: [u32; KINDS],
    /// How long the render thread stood for the simulation, all together (microseconds), and how many jobs were recorded behind the workers.
    stood: u64,
    behind: u64,
}

impl Tally {
    const NONE: Tally = Tally { frames: 0, jobs: 0, done: [0; 600], rest: 0, last: [0; KINDS], stood: 0, behind: 0 };

    /// So many of a hundred frames were done after so many milliseconds.
    fn within(&self, of_hundred: u32) -> f32 {
        let wanted = (self.frames * of_hundred).div_ceil(100);
        let mut seen = 0;
        let at = self.done.iter().position(|n| {
            seen += n;
            seen >= wanted
        });
        at.unwrap_or(self.done.len()) as f32 / 10.0
    }
}

struct State {
    ring: &'static PhaseRing,
    names: &'static [(u32, &'static str)],
    /// Offset of the phase's u32 ID in its record (`hooks.render_phases.id`).
    phase_id: usize,
    /// The engine's function that locks the ring, and its count of recording threads.
    lock: usize,
    threads: usize,
    /// Whether anything is changed.
    on: bool,
    /// How long a job takes at least for its thread to be raised: these by turns, and whose turn it is.
    raises: Vec<u32>,
    turn: AtomicUsize,
    kinds: [Kind; KINDS],
    since: Instant,
    /// The frame under way: when its first job was queued (microseconds after `since`), how many there are, and which was done last, and when: that times
    /// 256, and its kind.
    began: AtomicU64,
    jobs: AtomicU32,
    last: AtomicU32,
    /// How many threads are in a job they took ahead of its turn.
    ahead: AtomicU32,
    /// How long the render thread stands for the simulation (microseconds, on average), the jobs that may be recorded behind the workers for it (those
    /// that take less than this), and how many of this frame's were.
    stands: AtomicU32,
    behind: AtomicU32,
    were_behind: AtomicU32,
    tally: Mutex<Tally>,
}

static STATE: OnceLock<State> = OnceLock::new();
/// The engine's functions these stand in for.
static RECORD: AtomicUsize = AtomicUsize::new(0);
static MADE: AtomicUsize = AtomicUsize::new(0);
static SYNC: AtomicUsize = AtomicUsize::new(0);
/// Optional post-pick hook invoked while holding the ring lock (`fn(usize) -> bool`).
/// Returns `true` if the hook changed the ring head or temporarily released the lock.
static ON_POP: AtomicUsize = AtomicUsize::new(0);

/// Registers an optional hook run inside `lock_to_take` after `State::take`, while the
/// calling worker still holds the subrender queue mutex.
pub(crate) fn set_pop_hook(hook: fn(usize) -> bool) {
    ON_POP.store(hook as usize, Release);
}

/// A job that waits.
#[derive(Clone, Copy, Debug, Default)]
struct Waits {
    takes: u32,
    ready: bool,
}

/// Which of the jobs that wait (the oldest first) one of `threads` threads is to record now: the oldest, unless there is one that can begin and takes at
/// least [`LONG`], and at least half as long as the rest would keep the others busy. (How long a job takes has in it what its thread stood, so the rest
/// looks longer than it is, and what begins just in time ends the frame.) The longest of those, if there are several.
fn choice(waits: &[Waits], threads: u32) -> usize {
    let all: u64 = waits.iter().map(|w| u64::from(w.takes)).sum();
    let others = 2 * u64::from(threads.max(2) - 1);
    let mut chosen = (0, LONG - 1);
    for (k, w) in waits.iter().enumerate() {
        if w.ready && w.takes > chosen.1 && u64::from(w.takes) * others >= all - u64::from(w.takes) {
            chosen = (k, w.takes);
        }
    }
    chosen.0
}

/// From when on a job can begin, after one that was thought to at `before` was taken at `taken` and began at `began`. If its thread stood in between it could
/// not sooner. One that began at once may have been ready for longer: a little earlier is tried the next time.
fn ready_at(before: u32, taken: u32, began: u32) -> u32 {
    const STOOD: u32 = 300;
    if began > taken.saturating_add(STOOD) {
        if before == 0 { began } else { before - before / 4 + began / 4 }
    } else {
        let at = before.min(began);
        at - at.div_ceil(64)
    }
}

/// The average `before` (nought: there is none) with another reading: an eighth of it, and one far longer than usual counts as four times that.
fn average(before: u32, now: u32) -> u32 {
    if before == 0 {
        return now;
    }
    let now = now.min(before.saturating_mul(4).max(1_000));
    (before - before / 8).saturating_add(now / 8)
}

/// Puts one of the pointers a ring of `len` at `slots` holds behind `read`, the one last taken, in front of the others there, which keep their order.
///
/// # Safety
/// `slots` points to `len` pointers that nobody else touches now, and `read` and `chosen` are below `len`.
unsafe fn put_first(slots: *mut usize, len: usize, read: usize, chosen: usize) {
    // SAFETY (all of it): below `len`, by contract.
    let at = |k: usize| unsafe { slots.add((read + 1 + k) % len) };
    unsafe {
        let job = at(chosen).read();
        for k in (0..chosen).rev() {
            at(k + 1).write(at(k).read());
        }
        at(0).write(job);
    }
}

/// The calling thread goes before the engine's others from now on. What it was before, if it has to be put back.
pub(crate) fn raise() -> Option<i32> {
    static RANK: OnceLock<THREAD_PRIORITY> = OnceLock::new();
    // (Where there are few processors the driver's own threads need one too.)
    let rank = *RANK.get_or_init(|| if std::thread::available_parallelism().map_or(1, |n| n.get()) > 12 { THREAD_PRIORITY_TIME_CRITICAL } else { THREAD_PRIORITY_HIGHEST });
    // SAFETY: the calling thread's own.
    unsafe {
        let me = GetCurrentThread();
        let own = GetThreadPriority(me);
        ((-15..rank.0).contains(&own) && SetThreadPriority(me, rank).is_ok()).then_some(own)
    }
}

impl State {
    fn new(ring: &'static PhaseRing, names: &'static [(u32, &'static str)], phase_id: usize, lock: usize, threads: usize, on: bool) -> State {
        State {
            ring,
            names,
            phase_id,
            lock,
            threads,
            on,
            raises: raises(std::env::var("CAIPI_PC_RAISE").ok().as_deref()),
            turn: AtomicUsize::new(0),
            kinds: [const { Kind { takes: AtomicU32::new(0), taken: AtomicU32::new(0), ready: AtomicU32::new(0), begins: AtomicU32::new(0), relayed: AtomicBool::new(false) } }; KINDS],
            since: Instant::now(),
            began: AtomicU64::new(0),
            jobs: AtomicU32::new(0),
            last: AtomicU32::new(0),
            ahead: AtomicU32::new(0),
            stands: AtomicU32::new(0),
            behind: AtomicU32::new(0),
            were_behind: AtomicU32::new(0),
            tally: Mutex::new(Tally::NONE),
        }
    }

    fn clock(&self) -> u64 {
        self.since.elapsed().as_micros() as u64
    }

    /// Microseconds since the frame's first job was queued.
    fn now(&self) -> u32 {
        u32::try_from(self.clock().saturating_sub(self.began.load(Relaxed))).unwrap_or(u32::MAX)
    }

    /// The first job of another frame is queued: all of the one before are done.
    fn begins(&self) {
        crate::render::halfrate::on_frame_begin();
        let now = self.clock();
        let (before, last, jobs) = (self.began.swap(now, Relaxed), self.last.swap(0, Relaxed), self.jobs.swap(0, Relaxed));
        let were_behind = self.were_behind.swap(0, Relaxed);
        let done = last / 256;
        // (Not what lies between two worlds.)
        if done == 0 || now - before > 1_000_000 {
            return;
        }
        let mut t = self.tally.lock().unwrap_or_else(PoisonError::into_inner);
        t.frames += 1;
        t.jobs += u64::from(jobs);
        let slot = (done as usize / 100).min(t.done.len() - 1);
        t.done[slot] += 1;
        t.rest += (now - before).saturating_sub(u64::from(done));
        t.last[last as usize % 256] += 1;
        t.behind += u64::from(were_behind);
    }

    /// The render thread stood so long for the simulation, at the end of a frame (microseconds).
    fn stood(&self, us: u64) {
        // (A stop of the game's says nothing.)
        let us = us.min(10_000) as u32;
        let stands = self.stands.load(Relaxed);
        let stands = stands - stands / 8 + us / 8;
        self.stands.store(stands, Relaxed);
        if ranks::yields() {
            self.behind.store(behind(self.behind.load(Relaxed), stands), Relaxed);
        }
        self.tally.lock().unwrap_or_else(PoisonError::into_inner).stood += u64::from(us);
    }

    /// A thread has locked the ring at `ring` to take a job: puts the one it is to take in front. That one, unless there is none.
    ///
    /// # Safety
    /// The engine's ring, locked by the calling thread, and its jobs.
    unsafe fn take(&self, ring: usize) -> Option<Took> {
        let r = self.ring;
        let now = self.now();
        // SAFETY (all of it): by contract. A job is a record that stays, with its kind's number in it.
        unsafe {
            let count = ((ring + r.count_at) as *const u32).read_volatile() as usize;
            let read = ((ring + r.read_at) as *const u32).read_volatile() as usize;
            if !(1..=r.len).contains(&count) || read >= r.len {
                return None;
            }
            let slots = (ring - r.slots_before) as *mut usize;
            let job = |k: usize| slots.add((read + 1 + k) % r.len).read();
            let kind = |job: usize| ((job + r.task_id) as *const u32).read() as usize;
            // Up to the first that is none: behind a frame's jobs there is one for each thread, which sends it to sleep until the next frame.
            let mut waits = [Waits::default(); MOST];
            let mut n = 0;
            while n < count.min(MOST) && job(n) != 0 {
                if let Some(k) = self.kinds.get(kind(job(n))) {
                    waits[n] = Waits { takes: k.takes.load(Relaxed), ready: k.ready.load(Relaxed) <= now };
                }
                n += 1;
            }
            if n == 0 {
                return None;
            }
            let threads = (self.threads as *const u32).read_volatile();
            let chosen = if self.on && self.ahead.load(Relaxed) < threads / 2 { choice(&waits[..n], threads) } else { 0 };
            if chosen > 0 {
                put_first(slots, r.len, read, chosen);
                self.ahead.fetch_add(1, Relaxed);
            }
            let kind = kind(job(0));
            self.kinds.get(kind)?.taken.store(now, Relaxed);
            Some(Took { kind, ahead: chosen > 0 })
        }
    }

    /// Reads the current ring head without reordering (used when an external pop hook replaced head or dropped/re-locked the mutex).
    ///
    /// # Safety
    /// The engine's ring, locked by the calling thread, and its jobs.
    unsafe fn peek_head(&self, ring: usize) -> Option<Took> {
        let r = self.ring;
        let now = self.now();
        // SAFETY: by contract.
        unsafe {
            let count = ((ring + r.count_at) as *const u32).read_volatile() as usize;
            let read = ((ring + r.read_at) as *const u32).read_volatile() as usize;
            if !(1..=r.len).contains(&count) || read >= r.len {
                return None;
            }
            let slots = (ring - r.slots_before) as *mut usize;
            let head = slots.add((read + 1) % r.len).read();
            if head == 0 {
                return None;
            }
            let kind = ((head + r.task_id) as *const u32).read() as usize;
            self.kinds.get(kind)?.taken.store(now, Relaxed);
            Some(Took { kind, ahead: false })
        }
    }

    /// The job a thread took is recorded now, by `f`.
    fn record<T>(&self, took: Took, f: impl FnOnce() -> T) -> T {
        let kind = &self.kinds[took.kind];
        let began = self.now();
        kind.ready.store(ready_at(kind.ready.load(Relaxed), kind.taken.load(Relaxed), began), Relaxed);
        kind.begins.store(average(kind.begins.load(Relaxed), began.max(1)), Relaxed);
        let takes = kind.takes.load(Relaxed);
        let behind = self.on && ranks::yields() && takes < self.behind.load(Relaxed);
        ranks::stands(if behind { Part::Behind } else { Part::Chain });
        let own = if self.on && !behind && takes >= self.raised_from() { raise() } else { None };
        // (Another thread would only take one more processor from the simulation.)
        let relayed = self.on && !behind && relay::wanted(takes, kind.relayed.load(Relaxed));
        kind.relayed.store(relayed, Relaxed);
        let answer = if relayed { relay::long(takes, f) } else { f() };
        if let Some(own) = own {
            // SAFETY: the calling thread's own.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(own)) };
        }
        if behind {
            self.were_behind.fetch_add(1, Relaxed);
            ranks::stands(Part::Chain);
        }
        let ended = self.now();
        // (Two threads with jobs of the same kind may lose one of two readings: it is an average of many.)
        kind.takes.store(average(kind.takes.load(Relaxed), ended.saturating_sub(began).max(1)), Relaxed);
        self.last.fetch_max(ended.min(u32::MAX / 256) * 256 + took.kind as u32, Relaxed);
        if took.ahead {
            self.ahead.fetch_sub(1, Relaxed);
        }
        answer
    }

    fn raised_from(&self) -> u32 {
        self.raises[self.turn.load(Relaxed) % self.raises.len()]
    }

    fn name(&self, kind: usize) -> String {
        self.names.iter().find(|(id, _)| *id as usize == kind).map_or_else(|| format!("job {kind}"), |(_, name)| name.to_string())
    }

    fn line(&self) -> Option<String> {
        let t = std::mem::replace(&mut *self.tally.lock().unwrap_or_else(PoisonError::into_inner), Tally::NONE);
        if t.frames == 0 {
            return None;
        }
        let mut last: Vec<_> = t.last.iter().enumerate().filter(|(_, n)| **n > 0).collect();
        last.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        let last: Vec<_> = last.iter().take(4).map(|(k, n)| format!("{} {:.0} %", self.name(*k), f64::from(**n) * 100.0 / f64::from(t.frames))).collect();
        let ms = |us: &AtomicU32| f64::from(us.load(Relaxed)) / 1000.0;
        let mut long: Vec<_> = self.kinds.iter().enumerate().collect();
        long.sort_by_key(|(_, k)| std::cmp::Reverse(k.takes.load(Relaxed)));
        let long: Vec<_> = long.iter().take(6).map(|(n, k)| format!("{} {:.1} ms from {:.1}", self.name(*n), ms(&k.takes), ms(&k.begins))).collect();
        let raised = self.raised_from();
        self.turn.fetch_add(1, Relaxed);
        Some(format!(
            "recording{}: {} frames of {:.0} jobs; all done {:.1} ms after the first was queued (half of the frames; 9 of 10 {:.1}, 99 of 100 {:.1}), and {:.1} ms until the \
             next frame's; the render thread stood {:.1} ms for the simulation, {:.0} jobs were behind the workers; last done: {}; the longest: {}; threads raised for jobs from {raised} us on, the engine's workers stand in way {}, and look on for {} us; {}",
            if self.on { "" } else { " in the engine's order" },
            t.frames,
            t.jobs as f64 / f64::from(t.frames),
            t.within(50),
            t.within(90),
            t.within(99),
            t.rest as f64 / 1000.0 / f64::from(t.frames),
            t.stood as f64 / 1000.0 / f64::from(t.frames),
            t.behind as f64 / f64::from(t.frames),
            last.join(", "),
            long.join(", "),
            ranks::line(),
            super::jobs::said(),
            relay::line(t.frames),
        ))
    }
}

/// How the recording of the frames since the last time went, for the log.
pub(crate) fn line() -> Option<String> {
    STATE.get()?.line()
}

/// In place of the engine's `(job, record, number, index, count)`: a job is about to be queued, as the frame's `index`th.
extern "system" fn made(job: usize, record: usize, number: u32, index: u32, count: u32) {
    super::char_graph::claim_record(record);
    // SAFETY: the function this stands in for, with its arguments.
    unsafe { std::mem::transmute::<usize, extern "system" fn(usize, usize, u32, u32, u32)>(MADE.load(Acquire))(job, record, number, index, count) };
    if let Some(s) = STATE.get() {
        if index == 0 {
            ranks::stands(Part::Chain);
            super::object_room::look();
            s.begins();
        }
        s.jobs.fetch_add(1, Relaxed);
    }
}

/// In place of the engine's `(thread)`: the render thread is done with a frame, and waits for the simulation to have come to where the two meet.
extern "system" fn synced(thread: usize) {
    let from = STATE.get().map(|s| (s, s.clock()));
    // SAFETY: the function this stands in for, with its argument.
    unsafe { std::mem::transmute::<usize, extern "system" fn(usize)>(SYNC.load(Acquire))(thread) };
    if let Some((s, from)) = from {
        s.stood(s.clock() - from);
    }
}

/// In place of the call a recording thread locks the ring with to take a job.
extern "system" fn lock_to_take(ring: usize) -> usize {
    let s = STATE.get().expect("there before the engine runs");
    // SAFETY: the function the call was to, with its argument.
    let answer = unsafe { std::mem::transmute::<usize, extern "system" fn(usize) -> usize>(s.lock)(ring) };
    // SAFETY: the engine's ring, locked now.
    let mut took = unsafe { s.take(ring) };
    let hook = ON_POP.load(Acquire);
    if hook != 0 {
        // SAFETY: registered as `fn(usize) -> bool` via `set_pop_hook`.
        let hook: fn(usize) -> bool = unsafe { std::mem::transmute(hook) };
        if hook(ring) {
            if let Some(prev) = took.take()
                && prev.ahead
            {
                s.ahead.fetch_sub(1, Relaxed);
            }
            // SAFETY: ring is locked again on return from `hook`.
            took = unsafe { s.peek_head(ring) };
        }
    }
    TOOK.set(took);
    answer
}

/// In place of the engine's call of a job.
extern "system" fn record(what: usize) -> u64 {
    struct PhaseGuard(crate::render::halfrate::PhaseSnap);
    impl Drop for PhaseGuard {
        fn drop(&mut self) {
            crate::render::halfrate::leave_phase(self.0);
        }
    }
    let state = STATE.get();
    let _phase = state.map(|s| {
        // SAFETY: the title's record of the phase, which it is about to read.
        let id = unsafe { ((what + s.phase_id) as *const u32).read_unaligned() };
        PhaseGuard(crate::render::halfrate::enter_phase(id))
    });
    // SAFETY: the function this stands in for, with its argument.
    let engines = || unsafe { std::mem::transmute::<usize, extern "system" fn(usize) -> u64>(RECORD.load(Acquire))(what) };
    // (The render thread has some of its own, which never were in the ring.)
    match (state, TOOK.take()) {
        (Some(s), Some(took)) => s.record(took, engines),
        _ => engines(),
    }
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    const WHAT: &str = "the recording jobs' order";
    let phases = super::known(hooks.render_phases.as_ref(), WHAT)?;
    let ring = &RING;
    let on = std::env::var("CAIPI_PC_JOB_ORDER").map_or(true, |v| v.trim() != "0");
    let to = i32::from_le_bytes(ring.take.bytes[1..].try_into().expect("four bytes"));
    let lock = (base + ring.take.rva + 5).wrapping_add_signed(to as isize);
    let _ = STATE.set(State::new(ring, phases.names, phases.id, lock, base + ring.threads, on));
    // SAFETY (all of it): by contract; ours take and give what the engine's do.
    unsafe {
        super::before(base, &phases.invoke, record as *const () as usize, &RECORD, WHAT)?;
        super::before(base, &ring.task_init, made as *const () as usize, &MADE, WHAT)?;
        super::before(base, &ring.sync, synced as *const () as usize, &SYNC, WHAT)?;
        caipi_loader::call_site(base + ring.take.rva, &ring.take.bytes, lock_to_take as *const () as usize)
            .map_err(|e| format!("the engine: {WHAT} at +{:#x}: {e}", ring.take.rva))?;
    }
    tracing::info!("the engine: {}", if on { "the longest recording jobs go first" } else { "its recording jobs keep their order" });
    // (The threads are there before the first frame.)
    if on && relay::on() {
        tracing::info!("the engine: threads of ours call the driver for the longest recording jobs (CAIPI_PC_RELAY)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_jobs_raise_their_thread_is_said_by_turns() {
        assert_eq!(raises(None), [RAISED]);
        assert_eq!(raises(Some("0")), [0]);
        assert_eq!(raises(Some("3000, 0")), [3000, 0]);
        assert_eq!(raises(Some("x")), [RAISED]);
    }

    fn ready(takes: &[u32]) -> Vec<Waits> {
        takes.iter().map(|&takes| Waits { takes, ready: true }).collect()
    }

    /// Eight threads that each take their next job when they are done with one: when the last is done, and when the first dozen of the ring are. Each job:
    /// how long it takes, and from when on it can begin.
    fn frame(jobs: &[(u32, u32)], order: bool) -> (u32, u32) {
        let mut waits: Vec<_> = jobs.iter().copied().enumerate().collect();
        // Until when each is busy, and whether with a job taken ahead of its turn.
        let mut threads = [(0u32, false); 8];
        let mut first = 0;
        while !waits.is_empty() {
            let free = (0..8).min_by_key(|&i| threads[i].0).unwrap();
            let now = threads[free].0;
            threads[free].1 = false;
            let asked: Vec<_> = waits.iter().map(|&(_, (takes, from))| Waits { takes, ready: from <= now }).collect();
            let k = if order && threads.iter().filter(|t| t.1).count() < 4 { choice(&asked, 8) } else { 0 };
            let (place, (takes, from)) = waits.remove(k);
            threads[free] = (now.max(from) + takes, k > 0);
            if place < 12 {
                first = first.max(threads[free].0);
            }
        }
        (threads.iter().map(|t| t.0).max().unwrap(), first)
    }

    #[test]
    fn the_lighting_no_longer_ends_the_frame() {
        // The city as measured (tenths of a millisecond), in the ring's order: the lighting (98) and the water (65), which can begin after 2.7 ms.
        let city = [
            20, 7, 2, 7, 8, 16, 31, 5, 10, 36, 19, 14, 11, 7, 5, 29, 23, 3, 2, 5, 5, 5, 5, 27, 11, 4, 23, 16, 98, 11, 65, 22, 21, 14, 17, 5,
        ];
        let jobs: Vec<_> = city.iter().map(|&t| (t * 100, if t == 65 { 2_700 } else { 0 })).collect();
        let ((before, first_before), (after, first_after)) = (frame(&jobs, false), frame(&jobs, true));
        assert!(before >= 12_000, "{before}");
        assert!(after <= 10_300, "{after}: no longer than its longest job, or hardly");
        assert!(first_after <= first_before + 1_500, "what the card runs first is not much later: {first_after} and {first_before}");
    }

    #[test]
    fn the_longest_goes_first_and_the_rest_keep_their_order() {
        let mut waits = ready(&[1_600, 500, 5_200, 900, 11_000, 1_200, 8_300, 2_700, 3_300]);
        for next in [11_000, 8_300, 5_200, 3_300] {
            let k = choice(&waits, 8);
            assert_eq!(waits.remove(k).takes, next);
        }
        assert_eq!(choice(&waits, 8), 0, "then the engine's own");
        // One that cannot begin yet is not taken for it.
        let mut waits = ready(&[1_600, 9_000, 4_000]);
        waits[1].ready = false;
        assert_eq!(choice(&waits, 8), 2);
    }

    #[test]
    fn nothing_is_moved_without_need() {
        let choice = |takes: &[u32], threads: u32| choice(&ready(takes), threads);
        assert_eq!(choice(&[], 8), 0);
        assert_eq!(choice(&[500], 8), 0);
        assert_eq!(choice(&[0, 0, 0], 8), 0, "nothing is known yet");
        assert_eq!(choice(&[200, 2_900], 8), 0, "short ones, however few there are");
        assert_eq!(choice(&[4_000; 16], 8), 0, "the others are busy for longer still");
        assert_eq!(choice(&[4_000, 4_000], 8), 0, "the oldest of equally long ones");
        assert_eq!(choice(&[100, 4_000, 4_000], 8), 1);
        assert_eq!(choice(&[100, 4_000], 0), 1, "a count of threads that cannot be");
    }

    #[test]
    fn when_a_job_can_begin_is_learnt() {
        assert_eq!(ready_at(0, 100, 150), 0, "it began when it was taken: no reason to think it has to wait");
        assert_eq!(ready_at(0, 100, 4_100), 4_100, "its thread stood for 4 ms");
        assert_eq!(ready_at(4_000, 100, 4_400), 4_100);
        let at = ready_at(4_000, 4_050, 4_100);
        assert!((3_900..4_000).contains(&at), "{at}: taken when it could begin: a little earlier next time");
        assert_eq!(ready_at(4_000, 9_000, 9_010), at);
        for start in [0, 9_000] {
            let mut ready = start;
            for _ in 0..200 {
                ready = ready_at(ready, ready, ready.max(4_000));
            }
            assert!((3_500..=4_000).contains(&ready), "{ready} from {start}: it settles near the moment it can");
        }
    }

    #[test]
    fn the_average_follows_and_one_hitch_does_not_throw_it() {
        assert_eq!((average(0, 5_000), average(8_000, 8_000), average(8_000, 1_000_000)), (5_000, 8_000, 11_000));
        let after = |from: u32, to: u32, n: u32| (0..n).fold(from, |a, _| average(a, to));
        assert!((9_500..=10_000).contains(&after(2_000, 10_000, 40)));
        assert!(after(1, 6_000, 60) > 5_000, "from next to nothing it still grows");
    }

    /// A ring as the engine has it, and jobs that say no more than their kind.
    struct Ring {
        words: Vec<usize>,
        jobs: Vec<Box<[u32; 4]>>,
        state: State,
    }

    impl Ring {
        fn new(read: u32, on: bool) -> Ring {
            let phases = super::super::places().unwrap().render_phases.as_ref().unwrap();
            let threads = Box::leak(Box::new(8u32));
            let state = State::new(&RING, phases.names, phases.id, 0, std::ptr::from_ref(threads) as usize, on);
            let mut ring = Ring { words: vec![0; RING.len + 8], jobs: Vec::new(), state };
            ring.set(RING.read_at, read);
            ring
        }

        fn lock(&self) -> usize {
            self.words.as_ptr() as usize + self.state.ring.slots_before
        }

        fn at(&self, offset: usize) -> u32 {
            // SAFETY: words of ours.
            unsafe { ((self.lock() + offset) as *const u32).read() }
        }

        fn set(&mut self, offset: usize, value: u32) {
            let at = (self.words.as_mut_ptr() as usize + self.state.ring.slots_before + offset) as *mut u32;
            // SAFETY: as above.
            unsafe { at.write(value) };
        }

        /// As the render thread queues them; `None`: a thread that takes it is to sleep.
        fn queue(&mut self, kinds: &[Option<u32>]) {
            let r = self.state.ring;
            for kind in kinds {
                let (read, count) = (self.at(r.read_at) as usize, self.at(r.count_at));
                self.words[(read + 1 + count as usize) % r.len] = kind.map_or(0, |kind| {
                    let mut job = Box::new([0u32; 4]);
                    job[r.task_id / 4] = kind;
                    let at = job.as_ptr() as usize;
                    self.jobs.push(job);
                    at
                });
                self.set(r.count_at, count + 1);
            }
        }

        /// What a thread of the engine's does once it has the lock: the kind of job it has then, and what we think it has.
        fn take(&mut self) -> (Option<u32>, Option<Took>) {
            let r = self.state.ring;
            // SAFETY: a ring of ours.
            let took = unsafe { self.state.take(self.lock()) };
            let read = (self.at(r.read_at) + 1) % r.len as u32;
            self.set(r.read_at, read);
            self.set(r.count_at, self.at(r.count_at) - 1);
            let job = self.words[read as usize];
            // SAFETY: a job of ours.
            ((job != 0).then(|| unsafe { ((job + r.task_id) as *const u32).read() }), took)
        }

        fn takes(&self, kinds: &[(usize, u32)]) {
            kinds.iter().for_each(|&(kind, us)| self.state.kinds[kind].takes.store(us, Relaxed));
        }
    }

    #[test]
    fn threads_get_the_longest_across_the_rings_end_and_never_one_of_the_next_frame() {
        for read in [0, 60, 124, 127] {
            let mut ring = Ring::new(read, true);
            ring.takes(&[(1, 10_000), (11, 7_000), (90, 400), (68, 700), (4, 3_100)]);
            ring.queue(&[Some(90), Some(68), Some(68), Some(11), Some(90), Some(1), Some(4), None, None, Some(1)]);
            let kinds: Vec<_> = (0..10).map(|_| ring.take()).collect();
            let took = |kind: usize, ahead| (Some(kind as u32), Some(Took { kind, ahead }));
            assert_eq!(
                kinds,
                [took(1, true), took(11, true), took(4, true), took(90, false), took(68, false), took(68, false), took(90, false), (None, None), (None, None), took(1, false)],
                "from {read}"
            );
            assert_eq!(ring.state.ahead.load(Relaxed), 3);
        }
        // Switched off, nothing moves.
        let mut ring = Ring::new(3, false);
        ring.takes(&[(1, 10_000)]);
        ring.queue(&[Some(90), Some(1)]);
        assert_eq!([ring.take().0, ring.take().0], [Some(90), Some(1)]);
    }

    #[test]
    fn half_of_the_threads_keep_the_order() {
        let mut ring = Ring::new(9, true);
        ring.takes(&[(1, 9_000), (2, 8_000), (3, 7_000), (4, 6_000), (5, 5_000), (90, 10)]);
        ring.queue(&[Some(90), Some(90), Some(5), Some(4), Some(3), Some(2), Some(1)]);
        let took: Vec<_> = (0..4).map(|_| ring.take().1.unwrap()).collect();
        assert_eq!(took.iter().map(|t| t.kind).collect::<Vec<_>>(), [1, 2, 3, 4]);
        assert_eq!(ring.take().1, Some(Took { kind: 90, ahead: false }), "four of eight are ahead");
        // One of them is done.
        ring.state.record(took[2], || ());
        assert_eq!(ring.take().1, Some(Took { kind: 5, ahead: true }));
        assert_eq!(ring.take().1, Some(Took { kind: 90, ahead: false }));
    }

    #[test]
    fn a_job_goes_before_others_only_while_it_is_recorded() {
        // SAFETY: the thread's own.
        let rank = || unsafe { GetThreadPriority(GetCurrentThread()) };
        let mut ring = Ring::new(0, true);
        ring.takes(&[(1, LONG), (2, LONG - 1)]);
        let own = rank();
        // Every one of them, or only the long ones.
        for (from, short) in [(RAISED, true), (LONG, false)] {
            ring.state.raises = vec![from];
            assert!(ring.state.record(Took { kind: 1, ahead: false }, rank) > own);
            assert_eq!(rank(), own);
            assert_eq!(ring.state.record(Took { kind: 2, ahead: false }, rank) > own, short);
            assert_eq!(rank(), own);
            ring.takes(&[(1, LONG), (2, LONG - 1)]);
        }
        let off = Ring::new(0, false);
        off.takes(&[(1, LONG)]);
        assert_eq!(off.state.record(Took { kind: 1, ahead: false }, rank), own);
    }

    #[test]
    fn the_recording_gives_way_as_far_as_the_simulation_is_late() {
        // Frames in which the simulation needs `simulation` microseconds beside a recording that takes nothing from it, and up to 4 ms more beside one that
        // goes first with everything; the recording needs 14 ms, and up to 6 more behind the workers. What each frame takes then, on average, and the end.
        let run = |simulation: f32, mut from: u32| {
            let (mut stands, mut sum, mut n) = (0u32, 0.0, 0.0);
            for frame in 0..600 {
                let gives = (from as f32 / 8_000.0).min(1.0);
                // (They differ from one to the next.)
                let differs = [-2_000.0, 500.0, 1_500.0, -500.0, 2_000.0, -1_500.0][frame % 6];
                let (late, recording) = (simulation + differs + 4_000.0 * (1.0 - gives), 14_000.0 + 6_000.0 * gives);
                let stood = (late - recording).max(0.0);
                stands = stands - stands / 8 + (stood as u32).min(10_000) / 8;
                from = behind(from, stands);
                if frame >= 200 {
                    (sum, n) = (sum + late.max(recording), n + 1.0);
                }
            }
            (sum / n, from)
        };
        for start in [0, 3_000, ANY] {
            // The simulation is far behind: all jobs give way, and it gets all there is to get.
            let (takes, from) = run(24_000.0, start);
            assert!((takes - 24_000.0).abs() < 100.0 && from == ANY, "{takes} {from}");
            // It is through long before: none does, and the recording takes no longer than before.
            let (takes, from) = run(6_000.0, start);
            assert!((takes - 14_000.0).abs() < 50.0 && from == 0, "{takes} {from}");
            // In between the two meet: better than either all or none (18.5 and 20.1 ms).
            let (takes, _) = run(14_500.0, start);
            assert!(takes < 17_900.0, "{takes}");
        }
        assert_eq!((behind(0, 0), behind(ANY, u32::MAX), behind(5_000, 1_500)), (0, ANY, 5_000));
    }

    #[test]
    fn only_a_short_job_is_recorded_behind_and_only_if_the_simulation_is_late() {
        // SAFETY: the thread's own.
        let rank = || unsafe { GetThreadPriority(GetCurrentThread()) };
        let own = rank();
        let top = THREAD_PRIORITY_TIME_CRITICAL.0;
        let took = |kind| Took { kind, ahead: false };
        let ring = Ring::new(0, true);
        let s = &ring.state;
        let set = || ring.takes(&[(1, 9_000), (2, 500)]);
        ranks::WAY.set(Some(1));
        (0..100).for_each(|_| s.stood(5_000));
        set();
        assert_eq!([s.record(took(1), rank), s.record(took(2), rank), rank()], [top; 3], "not in this way");
        ranks::WAY.set(Some(3));
        set();
        s.behind.store(0, Relaxed);
        assert_eq!([s.record(took(1), rank), s.record(took(2), rank)], [top; 2], "nobody was late yet");
        (0..40).for_each(|_| s.stood(5_000));
        assert!((501..9_000).contains(&s.behind.load(Relaxed)), "{}", s.behind.load(Relaxed));
        set();
        assert_eq!([s.record(took(1), rank), s.record(took(2), rank), rank()], [top, own, top], "between two jobs it goes first");
        (0..100).for_each(|_| s.stood(5_000));
        set();
        assert_eq!([s.record(took(1), rank), rank()], [own, top], "and in the end no job is too long for it");
        assert_eq!(s.were_behind.load(Relaxed), 2);
        ranks::WAY.set(Some(1));
        set();
        assert_eq!([s.record(took(2), rank), s.were_behind.load(Relaxed) as i32], [top, 2], "the other way has its turn, and none gives way");
        ranks::WAY.set(Some(3));
        (0..100).for_each(|_| s.stood(0));
        set();
        assert_eq!([s.record(took(2), rank), s.were_behind.load(Relaxed) as i32], [top, 2]);
        ranks::WAY.set(Some(0));
        ranks::stands(Part::Chain);
        assert_eq!(rank(), own);
        ranks::WAY.set(None);
    }

    #[test]
    fn the_log_says_what_ended_the_frames() {
        let ring = Ring::new(0, true);
        let s = &ring.state;
        assert_eq!(s.line(), None);
        for _ in 0..4 {
            s.begins();
            s.jobs.store(2, Relaxed);
            s.record(Took { kind: 200, ahead: false }, || ());
            s.record(Took { kind: 1, ahead: false }, || std::thread::sleep(std::time::Duration::from_millis(3)));
            s.stood(2_500);
            s.were_behind.store(7, Relaxed);
        }
        s.begins();
        let line = s.line().unwrap();
        assert!(line.starts_with("recording: 4 frames of 2 jobs; all done "), "{line}");
        assert!(line.contains("the render thread stood 2.5 ms for the simulation, 7 jobs were behind the workers; "), "{line}");
        assert!(line.contains("last done: lighting 100 %; the longest: lighting "), "{line}");
        assert_eq!(s.line(), None);
    }
}
