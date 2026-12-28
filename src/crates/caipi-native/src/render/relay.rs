//! Lists whose commands another thread hands to the driver.
//!
//! A recording job does two things in turns: it works out what the next command is (the engine's code and ours), and it gives that to the driver, which
//! writes it down for the card. In the job that ends nearly every frame, the lighting's, the driver had half of the time: 7.3 of 15.8 ms (66 jobs in the
//! city on a Ryzen 7 5700X, by samples of the processors; it hardly stood at all). A list has to be written in order, by one thread at a time, but it need
//! not be the one that knows what to write. So a long job ([`super::super::engine::order`]) puts its commands into a ring in memory, and a thread of ours
//! that does nothing else follows it and calls the driver. The list has the same commands in the same order.
//!
//! What a command names has to be there until it is given on, which is before the list is closed: it must be there until the card has run it anyway. The
//! exceptions are what the driver reads during the call: arrays, which are copied into the ring, and the descriptors of targets, whose heap waits for the
//! list before it writes over them ([`super::targets::Targets::room`]).
//!
//! Whatever has no command here goes to the list itself, after all that is in the ring ([`List::drained`]). Whoever waits for the ring does what is left
//! itself if the other thread is not at it: nobody ever waits for a thread that did not get a processor yet.
//!
//! A job writes some dozens of lists. It does not wait at the end of one: closing it is a command too, and the next one follows in the ring. Whoever has
//! the card run a list asks first whether it is closed ([`Closing`]). (At first the job waited: 9 ms a frame, in which its thread span.)
//!
//! `CAIPI_PC_RELAY` says how many such threads there are (nought: every job calls the driver itself, as before). Behind a stroke it can say from how many
//! microseconds on a job gets one, and behind another one from how many on it keeps it (`4/3500/1750`: [`Use`]). Several of these with commas between
//! them take turns, one for each report in the log: that is for measuring.
use std::cell::{Cell, RefCell, UnsafeCell};
use std::ffi::c_void;
use std::marker::PhantomData;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering::*, fence};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

type Real = ID3D12GraphicsCommandList7;

/// Bytes in a ring (2 MiB so long lighting jobs rarely wait for room), what a command begins on, and how many are told of at a time.
const ROOM: usize = 2 << 20;
const STEP: usize = 16;
const BATCH: u64 = 32 << 10;
/// A command larger than this goes to the list itself.
const LARGE: usize = ROOM / 16;
/// How long the thread looks for more before it sleeps.
/// (Nobody waits for it, as a rule, and the processors have other things to do.)
const LOOKS: Duration = Duration::from_micros(15);
/// How many threads there are unless somebody says otherwise, and at the most.
const THREADS: usize = 2;
const MOST: usize = 8;
/// The least a job has to take for that (microseconds), and the least for it to stay so: it is shorter then.
const FROM: [u32; 2] = [7_000, 3_500];
/// Where shorter ones get a thread too, only a job at least so long gets the last one that is free: the frame waits for the longest.
const LAST: u32 = 5_000;

/// What every command begins with; what [`Head::run`] is given follows.
#[repr(C, align(16))]
struct Head {
    run: unsafe fn(&Relay, *const u8, usize),
    bytes: u32,
    count: u32,
}

const HEAD: usize = size_of::<Head>();
const _: () = assert!(HEAD == STEP);

/// On a line of its own: two threads write these.
#[repr(align(128))]
struct Apart<T>(T);

pub(crate) struct Relay {
    ring: Box<[UnsafeCell<[u8; STEP]>]>,
    /// A job and lists that are open: as long as there is one, it is theirs.
    holders: AtomicU32,
    /// What the next command is for: of whoever is `busy`.
    list: AtomicPtr<c_void>,
    /// Where the last list ended that could not be closed.
    failed: AtomicU64,
    /// Of the thread that writes commands: how far it has written, how far it has told, how far the list was when it last looked.
    written: Cell<u64>,
    told: Cell<u64>,
    seen: Cell<u64>,
    commands: Cell<u64>,
    /// What the last command that was written is for.
    writes: Cell<*mut c_void>,
    /// Commands up to here may be given on, and those up to there were. (Counted in bytes, from the beginning of time.)
    published: Apart<AtomicU64>,
    done: Apart<AtomicU64>,
    /// Somebody gives commands on.
    busy: Apart<AtomicBool>,
    asleep: AtomicU32,
}

// SAFETY: the cells belong to whoever holds the relay ([`Held`]), one thread at a time. Of the ring, what is not published is that thread's too, and what is
// published is read by whoever is `busy`, until `done` says that it was.
unsafe impl Sync for Relay {}
// SAFETY: as above.
unsafe impl Send for Relay {}

/// Since the last line in the log.
#[derive(Default)]
struct Counts {
    lists: AtomicU64,
    without: AtomicU64,
    commands: AtomicU64,
    bytes: AtomicU64,
    /// Bytes of commands the job's own thread gave on.
    own: AtomicU64,
    /// Waits for the ring while the list went on, and how long those took (nanoseconds).
    drained: AtomicU64,
    drains: AtomicU64,
    /// Lists that were not closed yet when the card was to run them, and how long that took.
    waited: AtomicU64,
    ends: AtomicU64,
}

static COUNTS: Counts = Counts {
    lists: AtomicU64::new(0),
    without: AtomicU64::new(0),
    commands: AtomicU64::new(0),
    bytes: AtomicU64::new(0),
    own: AtomicU64::new(0),
    drained: AtomicU64::new(0),
    drains: AtomicU64::new(0),
    waited: AtomicU64::new(0),
    ends: AtomicU64::new(0),
};

fn back_off(turn: &mut u32) {
    *turn += 1;
    if *turn < 2_000 { std::hint::spin_loop() } else { std::thread::yield_now() }
}

impl Relay {
    fn new() -> Relay {
        Relay {
            ring: (0..ROOM / STEP).map(|_| UnsafeCell::new([0; STEP])).collect(),
            holders: AtomicU32::new(0),
            list: AtomicPtr::new(std::ptr::null_mut()),
            failed: AtomicU64::new(0),
            written: Cell::new(0),
            told: Cell::new(0),
            seen: Cell::new(0),
            commands: Cell::new(0),
            writes: Cell::new(std::ptr::null_mut()),
            published: Apart(AtomicU64::new(0)),
            done: Apart(AtomicU64::new(0)),
            busy: Apart(AtomicBool::new(false)),
            asleep: AtomicU32::new(0),
        }
    }

    fn at(&self, place: u64) -> *mut u8 {
        self.ring[place as usize % ROOM / STEP].get().cast()
    }

    /// Room for a command of `bytes` (a multiple of [`STEP`]), in one piece.
    #[inline]
    fn reserve(&self, bytes: usize) -> *mut u8 {
        let mut from = self.written.get();
        let left = ROOM - from as usize % ROOM;
        let need = if left < bytes { left + bytes } else { bytes } as u64;
        if from + need - self.seen.get() > ROOM as u64 {
            self.wait_for_room(from + need - ROOM as u64);
        }
        if left < bytes {
            /// What does not fit at the ring's end begins at its beginning.
            unsafe fn nothing(_: &Relay, _: *const u8, _: usize) {}
            // SAFETY: at least a step is left there, and nobody else has it.
            unsafe { self.at(from).cast::<Head>().write(Head { run: nothing, bytes: left as u32, count: 0 }) };
            from += left as u64;
            self.written.set(from);
        }
        self.at(from)
    }

    #[cold]
    fn wait_for_room(&self, until: u64) {
        self.seen.set(self.done.0.load(Acquire));
        if self.seen.get() < until {
            self.tell();
            self.until(until);
        }
    }

    /// Puts a command for `list` into the ring: `f` with a copy of `items`.
    ///
    /// # Safety
    /// What the command names stays as it is until the list is closed.
    #[inline]
    unsafe fn put<T, F: Fn(&Real, &[T]) + Copy>(&self, list: *mut c_void, items: &[T], f: F) {
        if self.writes.get() != list {
            self.goes_on_with(list);
        }
        const { assert!(!std::mem::needs_drop::<T>() && align_of::<T>() <= STEP && align_of::<F>() <= STEP) };
        let place = const { (HEAD + size_of::<F>()).next_multiple_of(if align_of::<T>() > 8 { STEP } else { 8 }) };
        /// # Safety
        /// `at` points behind the head of a command written below, with the same types.
        unsafe fn run<T, F: Fn(&Real, &[T]) + Copy>(relay: &Relay, at: *const u8, count: usize) {
            let place = const { (HEAD + size_of::<F>()).next_multiple_of(if align_of::<T>() > 8 { STEP } else { 8 }) - HEAD };
            let list = relay.list.load(Relaxed);
            // SAFETY: by contract; there is a list from the first command on ([`Self::goes_on_with`]).
            unsafe { (*at.cast::<F>())(Real::from_raw_borrowed(&list).unwrap_unchecked(), std::slice::from_raw_parts(at.add(place).cast(), count)) }
        }
        let bytes = (place + size_of_val(items)).next_multiple_of(STEP);
        let to = self.reserve(bytes);
        // SAFETY: that much room of ours, on 16 bytes; copies of what has nothing to drop.
        unsafe {
            to.cast::<Head>().write(Head { run: run::<T, F>, bytes: bytes as u32, count: items.len() as u32 });
            to.add(HEAD).cast::<F>().write(f);
            std::ptr::copy_nonoverlapping(items.as_ptr(), to.add(place).cast(), items.len());
        }
        let written = self.written.get() + bytes as u64;
        self.written.set(written);
        self.commands.set(self.commands.get() + 1);
        if written - self.told.get() >= BATCH || all_by_another() {
            self.tell();
        }
    }

    /// What follows is for `list`.
    #[cold]
    fn goes_on_with(&self, list: *mut c_void) {
        /// # Safety
        /// `at` points to a list's address.
        unsafe fn change(relay: &Relay, at: *const u8, _: usize) {
            // SAFETY: by contract.
            relay.list.store(unsafe { at.cast::<*mut c_void>().read() }, Relaxed);
        }
        const { assert!(size_of::<*mut c_void>() <= STEP) };
        let to = self.reserve(HEAD + STEP);
        // SAFETY: that much room of ours.
        unsafe {
            to.cast::<Head>().write(Head { run: change, bytes: (HEAD + STEP) as u32, count: 0 });
            to.add(HEAD).cast::<*mut c_void>().write(list);
        }
        self.written.set(self.written.get() + (HEAD + STEP) as u64);
        self.writes.set(list);
    }

    /// What is written so far may be given on.
    fn tell(&self) {
        let to = self.written.get();
        COUNTS.bytes.fetch_add(to - self.told.replace(to), Relaxed);
        self.published.0.store(to, Release);
        // (Either we see that it sleeps, or it sees this before it does.)
        fence(SeqCst);
        if self.asleep.load(Relaxed) != 0 {
            self.asleep.store(0, Relaxed);
            // SAFETY: a word that lives as long as the process.
            unsafe { windows_sys::Win32::System::Threading::WakeByAddressSingle(self.asleep.as_ptr().cast()) };
        }
    }

    /// Gives commands on, up to `to`, if nobody else is at it.
    fn give_on(&self, to: u64) -> bool {
        if self.busy.0.swap(true, Acquire) {
            return false;
        }
        let mut at = self.done.0.load(Relaxed);
        while at < to {
            // SAFETY: commands that were written, by this thread or before `published` said so, for lists nobody else calls now.
            unsafe {
                let from = self.at(at).cast_const();
                let Head { run, bytes, count } = from.cast::<Head>().read();
                run(self, from.add(HEAD), count as usize);
                at += u64::from(bytes);
            }
            self.done.0.store(at, Release);
        }
        self.busy.0.store(false, Release);
        true
    }

    /// The commands up to `to` are in the list when this returns. The thread that writes them asks.
    fn until(&self, to: u64) {
        let mut turn = 0;
        loop {
            let done = self.done.0.load(Acquire);
            // (Who gave the last one on may still be `busy`, but does nothing more with the list than look for the next.)
            if done >= to {
                self.seen.set(done);
                return;
            }
            if !all_by_another() && self.give_on(to) {
                COUNTS.own.fetch_add(self.done.0.load(Relaxed).saturating_sub(done), Relaxed);
            } else {
                back_off(&mut turn);
            }
        }
    }

    /// All commands are in the list when this returns.
    fn drain(&self) {
        let to = self.written.get();
        self.until(to);
        // (They were given on before anybody is told of them: there is nothing to do for the other thread.)
        COUNTS.bytes.fetch_add(to - self.told.replace(to), Relaxed);
        self.published.0.store(to, Release);
    }

    /// Gives on what is written, until the process ends.
    fn follow(&self) {
        let mut idle: Option<Instant> = None;
        let mut turn = 0u32;
        loop {
            let to = self.published.0.load(Acquire);
            if self.done.0.load(Acquire) < to {
                if !self.give_on(to) {
                    std::hint::spin_loop();
                }
                idle = None;
                continue;
            }
            turn = turn.wrapping_add(1);
            std::hint::spin_loop();
            if !turn.is_multiple_of(32) || idle.get_or_insert_with(Instant::now).elapsed() < LOOKS {
                continue;
            }
            self.asleep.store(1, Relaxed);
            fence(SeqCst);
            if self.published.0.load(Relaxed) <= to {
                let awake = 1u32;
                // SAFETY: a word that lives as long as the process, and what it is compared with.
                unsafe { windows_sys::Win32::System::Threading::WaitOnAddress(self.asleep.as_ptr().cast(), (&raw const awake).cast(), 4, u32::MAX) };
            }
            self.asleep.store(0, Relaxed);
            idle = None;
        }
    }
}

/// How many threads are used, and for which jobs.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Use {
    threads: usize,
    /// As [`FROM`].
    from: [u32; 2],
}

impl Use {
    const USUAL: Use = Use { threads: THREADS, from: FROM };

    fn says(one: &str) -> Option<Use> {
        let mut parts = one.split('/').map(|n| n.trim().parse::<u32>().ok());
        let threads = (parts.next()?? as usize).min(MOST);
        let start = parts.next().flatten().unwrap_or(FROM[0]);
        Some(Use { threads, from: [start, parts.next().flatten().unwrap_or(start / 2).min(start)] })
    }

    /// Shorter jobs than usual get one: then there are more jobs than threads, as a rule.
    fn shared(&self) -> bool {
        self.from[0] < FROM[0]
    }
}

/// The threads there are, and how they are used now.
struct Pool {
    relays: &'static [Relay],
    turns: Vec<Use>,
    turn: AtomicUsize,
}

fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| {
        let turns = turns(std::env::var("CAIPI_PC_RELAY").ok().as_deref());
        let count = turns.iter().map(|u| u.threads).max().unwrap_or(0);
        let relays: &'static [Relay] = Box::leak((0..count).map(|_| Relay::new()).collect());
        for relay in relays {
            let follows = move || {
                super::super::engine::order::raise();
                relay.follow();
            };
            if let Err(why) = std::thread::Builder::new().name("larp-relay".into()).spawn(follows) {
                // (Then the job's own thread gives its commands on.)
                tracing::warn!("PC renderer: no thread to hand commands on: {why}");
            }
        }
        Pool { relays, turns, turn: AtomicUsize::new(0) }
    })
}

fn turns(says: Option<&str>) -> Vec<Use> {
    let all: Vec<Use> = says.unwrap_or("").split(',').filter_map(Use::says).collect();
    if all.is_empty() { vec![Use::USUAL] } else { all }
}

impl Pool {
    fn used(&self) -> Use {
        self.turns[self.turn.load(Relaxed) % self.turns.len()]
    }
}

/// Whether there may be such threads at all.
pub(crate) fn on() -> bool {
    pool().turns.iter().any(|u| u.threads != 0)
}

/// Whether a job that takes so long (microseconds) is long enough for one, or, if its last one was done like that, still is.
pub(crate) fn wanted(takes: u32, was: bool) -> bool {
    takes >= pool().used().from[usize::from(was)]
}

/// The job a thread records is a long one: its relay if it got one, and how long it takes.
struct Long(Option<Held>, u32);

thread_local! {
    static LONG: RefCell<Option<Long>> = const { RefCell::new(None) };
}

/// Does `f`, a job that takes so long: its lists are given on by another thread if there is one.
pub(crate) fn long<T>(takes: u32, f: impl FnOnce() -> T) -> T {
    let before = LONG.replace(Some(Long(Held::free(takes), takes)));
    let answer = f();
    drop(LONG.replace(before));
    answer
}

/// For tests: the other thread gives every single command on, nothing is left for the job's own.
#[cfg(test)]
pub(crate) static BY_ANOTHER: AtomicBool = AtomicBool::new(false);

#[inline]
fn all_by_another() -> bool {
    #[cfg(test)]
    return BY_ANOTHER.load(Relaxed);
    #[cfg(not(test))]
    false
}

/// The tests can be run with every list given on by another thread (`CAIPI_TEST_RELAY=own`: through the ring, but mostly by the job itself).
fn always() -> bool {
    #[cfg(test)]
    return std::env::var_os("CAIPI_TEST_RELAY").is_some_and(|how| {
        if how != "own" {
            BY_ANOTHER.store(true, Relaxed);
        }
        true
    });
    #[cfg(not(test))]
    false
}

/// A relay that is a job's, or an open list's of one. Nobody else gets it before the last of these is gone; what is in its ring by then goes on.
pub(crate) struct Held(&'static Relay);

impl Held {
    /// One that nobody has, for a job that takes so long: one with an empty ring, if there is one.
    fn free(takes: u32) -> Option<Held> {
        let pool = pool();
        let used = pool.used();
        Held::free_of(&pool.relays[..used.threads], used.shared() && takes < LAST)
    }

    /// One of these. (`leaves`: not the last one. Two that ask at the same time may take it still, and then it is gone for once.)
    fn free_of(relays: &'static [Relay], leaves: bool) -> Option<Held> {
        let mine = |r: &&'static Relay| r.holders.load(Relaxed) == 0 && r.holders.compare_exchange(0, 1, Acquire, Relaxed).is_ok();
        if leaves && relays.iter().filter(|r| r.holders.load(Relaxed) == 0).count() < 2 {
            return None;
        }
        let empty = |r: &&'static Relay| r.done.0.load(Relaxed) >= r.published.0.load(Relaxed);
        relays.iter().filter(empty).find(mine).or_else(|| relays.iter().find(mine)).map(Held)
    }

    fn again(&self) -> Held {
        self.0.holders.fetch_add(1, Relaxed);
        Held(self.0)
    }

    /// One for a list this thread begins, if its job is a long one that got one. (Where they are shared, one that got none asks again for each list:
    /// some job may be done by then.)
    pub(crate) fn of_job() -> Option<Held> {
        let held = LONG.with_borrow_mut(|job| match job {
            None if always() => Some(Held::free(u32::MAX)),
            None => None,
            Some(Long(held, takes)) => {
                if held.is_none() && pool().used().shared() {
                    *held = Held::free(*takes);
                }
                Some(held.as_ref().map(Held::again))
            }
        })?;
        COUNTS.lists.fetch_add(u64::from(held.is_some()), Relaxed);
        COUNTS.without.fetch_add(u64::from(held.is_none()), Relaxed);
        held
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let r = self.0;
        // (Still ours: what is not told of yet is told of by us, and counted.)
        if r.told.get() != r.written.get() {
            r.tell();
        }
        COUNTS.commands.fetch_add(r.commands.replace(0), Relaxed);
        r.holders.fetch_sub(1, Release);
    }
}

/// A list is closed when all up to there was given on.
#[derive(Clone, Copy)]
pub(crate) struct Closing(&'static Relay, u64);

impl Closing {
    /// The later of two. Whoever waits for it has waited for the earlier one too: those of one relay end in their order, another's is waited for now.
    pub(crate) fn after(self, before: Option<Closing>) -> Closing {
        if let Some(before) = before.filter(|b| !std::ptr::eq(b.0, self.0)) {
            before.wait();
        }
        self
    }

    /// Waits until the list is closed. `false`: it could not be. (For any thread.)
    pub(crate) fn wait(self) -> bool {
        let Closing(relay, to) = self;
        if relay.done.0.load(Acquire) < to {
            let began = Instant::now();
            let mut turn = 0;
            while relay.done.0.load(Acquire) < to {
                if all_by_another() || !relay.give_on(to) {
                    back_off(&mut turn);
                }
            }
            COUNTS.waited.fetch_add(1, Relaxed);
            COUNTS.ends.fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
        }
        relay.failed.load(Relaxed) != to
    }
}

/// Lists that had a relay so far, their commands, and the bytes of all commands and of those the job's own thread gave on (for tests).
#[cfg(test)]
pub(crate) fn so_far() -> [u64; 4] {
    [&COUNTS.lists, &COUNTS.commands, &COUNTS.bytes, &COUNTS.own].map(|c| c.load(Relaxed))
}

/// How it went since the last time, for the log, over so many frames. The next number of threads has its turn from now on.
pub(crate) fn line(frames: u32) -> String {
    let pool = pool();
    let used = pool.used();
    pool.turn.fetch_add(1, Relaxed);
    let c = &COUNTS;
    let n = |c: &AtomicU64| c.swap(0, Relaxed) as f64 / f64::from(frames.max(1));
    let (lists, without, commands, bytes, own, drained) = (n(&c.lists), n(&c.without), n(&c.commands), n(&c.bytes), n(&c.own), n(&c.drained));
    let (drains, waited, ends) = (n(&c.drains) / 1e6, n(&c.waited), n(&c.ends) / 1e6);
    let Use { threads, from: [from, stay] } = used;
    if threads == 0 {
        return "each calls the driver itself".into();
    }
    format!(
        "{threads} threads call the driver for those from {from} us on (then {stay}), per frame: {lists:.1} lists ({without:.1} found none free), {commands:.0} commands of {:.0} KiB \
         ({:.0} by the job itself), {drained:.1} waits in between of {drains:.2} ms, {waited:.1} lists not closed in time, {ends:.2} ms",
        bytes / 1024.0,
        own / 1024.0,
    )
}

/// An object whose owner keeps it until the list has run, as a plain word.
struct Lent<T>(*mut c_void, PhantomData<*const T>);

impl<T> Clone for Lent<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Lent<T> {}

impl<T: Interface> Lent<T> {
    fn of(object: &T) -> Lent<T> {
        Lent(object.as_raw(), PhantomData)
    }

    /// # Safety
    /// The object is still there.
    unsafe fn get(&self) -> &T {
        // SAFETY: the caller's; it was not null.
        unsafe { T::from_raw_borrowed(&self.0).unwrap_unchecked() }
    }
}

/// The list a recorder has open, as long as it is: commands go to it or through a [`Relay`]. (They have the names and the arguments of D3D12's.)
#[derive(Clone, Copy)]
pub(crate) struct List {
    real: *mut c_void,
    relay: Option<&'static Relay>,
}

impl From<&Real> for List {
    fn from(list: &Real) -> List {
        List { real: list.as_raw(), relay: None }
    }
}

impl From<&List> for List {
    fn from(list: &List) -> List {
        *list
    }
}

#[allow(non_snake_case)]
impl List {
    pub(crate) fn new(list: &Real, held: Option<&Held>) -> List {
        List { real: list.as_raw(), relay: held.map(|h| h.0) }
    }

    /// # Safety
    /// The list is open still.
    unsafe fn real(&self) -> &Real {
        // SAFETY: the caller's; it was made of one.
        unsafe { Real::from_raw_borrowed(&self.real).unwrap_unchecked() }
    }

    /// Does something with the list itself, behind all commands so far.
    pub(crate) fn drained<T>(&self, f: impl FnOnce(&Real) -> T) -> T {
        if let Some(relay) = self.relay {
            let began = Instant::now();
            relay.drain();
            COUNTS.drains.fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
            COUNTS.drained.fetch_add(1, Relaxed);
        }
        // SAFETY: a list that is open: who holds this has it from the recorder, or has it itself.
        f(unsafe { self.real() })
    }

    /// Closes the list, now or behind its commands: then it says when.
    pub(crate) fn close(&self) -> windows::core::Result<Option<Closing>> {
        let Some(relay) = self.relay else {
            // SAFETY: as above.
            return unsafe { self.real().Close() }.map(|()| None);
        };
        // (The command ends where the next one begins. Its own place in the ring is not known before: a relay that fails says where it is.)
        // SAFETY: the relay is there for good.
        unsafe {
            relay.put::<u8, _>(self.real, &[], move |l, _| {
                if let Err(why) = l.Close() {
                    let at = relay.done.0.load(Relaxed);
                    let bytes = (*relay.at(at).cast::<Head>()).bytes;
                    relay.failed.store(at + u64::from(bytes), Relaxed);
                    tracing::error!("PC renderer: a list that does not close: {why}");
                }
            });
        }
        // (The next list may lie at the same address, and it is another one.)
        relay.writes.set(std::ptr::null_mut());
        Ok(Some(Closing(relay, relay.written.get())))
    }

    /// Whether commands wait in a ring before they are in the list.
    pub(crate) fn waits(&self) -> bool {
        self.relay.is_some()
    }

    /// Waits until the driver has read whatever it reads during a call.
    pub(crate) fn settle(&self) {
        if self.relay.is_some() {
            self.drained(|_| ());
        }
    }

    /// # Safety
    /// (This and all below.) The list is open, `f` is a valid call for it, and what it names stays until the card has run the list.
    #[inline]
    unsafe fn give(&self, f: impl Fn(&Real) + Copy) {
        // SAFETY: the caller's.
        unsafe { self.give_with::<u8, _>(&[], move |l, _| f(l)) }
    }

    #[inline]
    unsafe fn give_with<T, F: Fn(&Real, &[T]) + Copy>(&self, items: &[T], f: F) {
        // SAFETY: the caller's.
        unsafe {
            match self.relay {
                None => f(self.real(), items),
                Some(relay) if size_of_val(items) + size_of::<F>() > LARGE => {
                    relay.drain();
                    f(self.real(), items);
                }
                Some(relay) => relay.put(self.real, items, f),
            }
        }
    }

    /// `f` with a copy of `items`, for what has no name here.
    pub(crate) unsafe fn with<T>(&self, items: &[T], f: impl Fn(&Real, &[T]) + Copy) {
        // SAFETY: the caller's.
        unsafe { self.give_with(items, f) }
    }

    pub(crate) unsafe fn SetDescriptorHeaps(&self, heaps: &[Option<ID3D12DescriptorHeap>; 2]) {
        let heaps = heaps.each_ref().map(|h| h.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw));
        // SAFETY (all below): the caller's. An option of an interface is its pointer, or null.
        unsafe { self.give(move |l| l.SetDescriptorHeaps(&*(&raw const heaps).cast::<[Option<ID3D12DescriptorHeap>; 2]>())) }
    }
    pub(crate) unsafe fn SetComputeRootSignature(&self, signature: &ID3D12RootSignature) {
        let s = Lent::of(signature);
        unsafe { self.give(move |l| l.SetComputeRootSignature(s.get())) }
    }
    pub(crate) unsafe fn SetGraphicsRootSignature(&self, signature: &ID3D12RootSignature) {
        let s = Lent::of(signature);
        unsafe { self.give(move |l| l.SetGraphicsRootSignature(s.get())) }
    }
    pub(crate) unsafe fn SetPipelineState(&self, state: &ID3D12PipelineState) {
        let s = Lent::of(state);
        unsafe { self.give(move |l| l.SetPipelineState(s.get())) }
    }
    #[inline]
    pub(crate) unsafe fn SetComputeRootConstantBufferView(&self, param: u32, at: u64) {
        unsafe { self.give(move |l| l.SetComputeRootConstantBufferView(param, at)) }
    }
    #[inline]
    pub(crate) unsafe fn SetComputeRootShaderResourceView(&self, param: u32, at: u64) {
        unsafe { self.give(move |l| l.SetComputeRootShaderResourceView(param, at)) }
    }
    #[inline]
    pub(crate) unsafe fn SetComputeRootUnorderedAccessView(&self, param: u32, at: u64) {
        unsafe { self.give(move |l| l.SetComputeRootUnorderedAccessView(param, at)) }
    }
    #[inline]
    pub(crate) unsafe fn SetComputeRootDescriptorTable(&self, param: u32, at: D3D12_GPU_DESCRIPTOR_HANDLE) {
        unsafe { self.give(move |l| l.SetComputeRootDescriptorTable(param, at)) }
    }
    #[inline]
    pub(crate) unsafe fn SetGraphicsRootConstantBufferView(&self, param: u32, at: u64) {
        unsafe { self.give(move |l| l.SetGraphicsRootConstantBufferView(param, at)) }
    }
    #[inline]
    pub(crate) unsafe fn SetGraphicsRootShaderResourceView(&self, param: u32, at: u64) {
        unsafe { self.give(move |l| l.SetGraphicsRootShaderResourceView(param, at)) }
    }
    #[inline]
    pub(crate) unsafe fn SetGraphicsRootUnorderedAccessView(&self, param: u32, at: u64) {
        unsafe { self.give(move |l| l.SetGraphicsRootUnorderedAccessView(param, at)) }
    }
    #[inline]
    pub(crate) unsafe fn SetGraphicsRootDescriptorTable(&self, param: u32, at: D3D12_GPU_DESCRIPTOR_HANDLE) {
        unsafe { self.give(move |l| l.SetGraphicsRootDescriptorTable(param, at)) }
    }
    /// (The words as they are, not where they lie.)
    pub(crate) unsafe fn SetComputeRoot32BitConstants(&self, param: u32, words: &[u32]) {
        unsafe { self.give_with(words, move |l, w| l.SetComputeRoot32BitConstants(param, w.len() as u32, w.as_ptr().cast(), 0)) }
    }
    pub(crate) unsafe fn SetGraphicsRoot32BitConstants(&self, param: u32, words: &[u32]) {
        unsafe { self.give_with(words, move |l, w| l.SetGraphicsRoot32BitConstants(param, w.len() as u32, w.as_ptr().cast(), 0)) }
    }
    pub(crate) unsafe fn Dispatch(&self, x: u32, y: u32, z: u32) {
        unsafe { self.give(move |l| l.Dispatch(x, y, z)) }
    }
    pub(crate) unsafe fn DispatchMesh(&self, x: u32, y: u32, z: u32) {
        unsafe { self.give(move |l| l.DispatchMesh(x, y, z)) }
    }
    pub(crate) unsafe fn DrawInstanced(&self, count: u32, instances: u32, first: u32, of: u32) {
        unsafe { self.give(move |l| l.DrawInstanced(count, instances, first, of)) }
    }
    pub(crate) unsafe fn DrawIndexedInstanced(&self, count: u32, instances: u32, first: u32, base: i32, of: u32) {
        unsafe { self.give(move |l| l.DrawIndexedInstanced(count, instances, first, base, of)) }
    }
    /// (One command, with its arguments at `at` of `buffer`.)
    pub(crate) unsafe fn ExecuteIndirect(&self, signature: &ID3D12CommandSignature, buffer: &ID3D12Resource, at: u64) {
        let (s, b) = (Lent::of(signature), Lent::of(buffer));
        unsafe { self.give(move |l| l.ExecuteIndirect(s.get(), 1, b.get(), at, None, 0)) }
    }
    /// (`count` commands packed at `at` of `buffer`.)
    pub(crate) unsafe fn ExecuteIndirectMany(&self, signature: &ID3D12CommandSignature, count: u32, buffer: &ID3D12Resource, at: u64) {
        let (s, b) = (Lent::of(signature), Lent::of(buffer));
        unsafe { self.give(move |l| l.ExecuteIndirect(s.get(), count, b.get(), at, None, 0)) }
    }
    pub(crate) unsafe fn RSSetViewports(&self, viewports: &[D3D12_VIEWPORT; 1]) {
        let v = *viewports;
        unsafe { self.give(move |l| l.RSSetViewports(&v)) }
    }
    pub(crate) unsafe fn RSSetScissorRects(&self, rects: &[RECT; 1]) {
        let r = *rects;
        unsafe { self.give(move |l| l.RSSetScissorRects(&r)) }
    }
    pub(crate) unsafe fn RSSetShadingRate(&self, rate: D3D12_SHADING_RATE, combiners: Option<[D3D12_SHADING_RATE_COMBINER; 2]>) {
        unsafe { self.give(move |l| l.RSSetShadingRate(rate, combiners.as_ref().map(|c| c.as_ptr()))) }
    }
    /// `image`: raw `ID3D12Resource` pointer kept alive forever (0 = `None`).
    pub(crate) unsafe fn RSSetShadingRateImage(&self, image: usize) {
        unsafe {
            self.give(move |l| {
                if image == 0 {
                    l.RSSetShadingRateImage(None);
                } else {
                    let raw = image as *mut c_void;
                    let res = ID3D12Resource::from_raw_borrowed(&raw);
                    l.RSSetShadingRateImage(res.as_deref());
                }
            });
        }
    }
    pub(crate) unsafe fn OMSetBlendFactor(&self, factor: [f32; 4]) {
        unsafe { self.give(move |l| l.OMSetBlendFactor(Some(&factor))) }
    }
    pub(crate) unsafe fn OMSetStencilRef(&self, value: u32) {
        unsafe { self.give(move |l| l.OMSetStencilRef(value)) }
    }
    pub(crate) unsafe fn OMSetDepthBounds(&self, from: f32, to: f32) {
        unsafe { self.give(move |l| l.OMSetDepthBounds(from, to)) }
    }
    /// (What the descriptors show has to stay until [`Self::settle`].)
    pub(crate) unsafe fn OMSetRenderTargets(&self, colours: &[D3D12_CPU_DESCRIPTOR_HANDLE], depth: Option<D3D12_CPU_DESCRIPTOR_HANDLE>) {
        unsafe {
            self.give_with(colours, move |l, c| {
                l.OMSetRenderTargets(c.len() as u32, (!c.is_empty()).then_some(c.as_ptr()), false, depth.as_ref().map(std::ptr::from_ref));
            });
        }
    }
    pub(crate) unsafe fn IASetPrimitiveTopology(&self, topology: D3D_PRIMITIVE_TOPOLOGY) {
        unsafe { self.give(move |l| l.IASetPrimitiveTopology(topology)) }
    }
    pub(crate) unsafe fn IASetIndexBuffer(&self, view: Option<D3D12_INDEX_BUFFER_VIEW>) {
        unsafe { self.give(move |l| l.IASetIndexBuffer(view.as_ref().map(std::ptr::from_ref))) }
    }
    pub(crate) unsafe fn IASetVertexBuffers(&self, views: &[D3D12_VERTEX_BUFFER_VIEW]) {
        unsafe { self.give_with(views, |l, v| l.IASetVertexBuffers(0, Some(v))) }
    }
    pub(crate) unsafe fn ClearRenderTargetView(&self, view: D3D12_CPU_DESCRIPTOR_HANDLE, colour: [f32; 4]) {
        unsafe { self.give(move |l| l.ClearRenderTargetView(view, &colour, None)) }
    }
    pub(crate) unsafe fn ClearRenderTargetViewRects(&self, view: D3D12_CPU_DESCRIPTOR_HANDLE, colour: [f32; 4], rects: &[RECT]) {
        unsafe { self.give_with(rects, move |l, r| l.ClearRenderTargetView(view, &colour, Some(r))) }
    }
    pub(crate) unsafe fn ClearDepthStencilView(&self, view: D3D12_CPU_DESCRIPTOR_HANDLE, what: D3D12_CLEAR_FLAGS, depth: f32, stencil: u8) {
        unsafe { self.give(move |l| l.ClearDepthStencilView(view, what, depth, stencil, None)) }
    }
    pub(crate) unsafe fn ClearDepthStencilViewRects(&self, view: D3D12_CPU_DESCRIPTOR_HANDLE, what: D3D12_CLEAR_FLAGS, depth: f32, stencil: u8, rects: &[RECT]) {
        unsafe { self.give_with(rects, move |l, r| l.ClearDepthStencilView(view, what, depth, stencil, Some(r))) }
    }
    pub(crate) unsafe fn CopyBufferRegion(&self, to: &ID3D12Resource, to_at: u64, from: &ID3D12Resource, from_at: u64, bytes: u64) {
        let (to, from) = (Lent::of(to), Lent::of(from));
        unsafe { self.give(move |l| l.CopyBufferRegion(to.get(), to_at, from.get(), from_at, bytes)) }
    }
    pub(crate) unsafe fn CopyResource(&self, to: &ID3D12Resource, from: &ID3D12Resource) {
        let (to, from) = (Lent::of(to), Lent::of(from));
        unsafe { self.give(move |l| l.CopyResource(to.get(), from.get())) }
    }
    /// (The places borrow their resources.)
    pub(crate) unsafe fn CopyTextureRegion(&self, to: &D3D12_TEXTURE_COPY_LOCATION, at: [u32; 3], from: &D3D12_TEXTURE_COPY_LOCATION, cut: Option<D3D12_BOX>) {
        let [x, y, z] = at;
        // SAFETY: copies of descriptions that own nothing.
        unsafe {
            let both = [std::ptr::read(to), std::ptr::read(from)];
            self.give_with(&both, move |l, b| l.CopyTextureRegion(&b[0], x, y, z, &b[1], cut.as_ref().map(std::ptr::from_ref)));
        }
    }
    pub(crate) unsafe fn BeginQuery(&self, heap: &ID3D12QueryHeap, kind: D3D12_QUERY_TYPE, n: u32) {
        let h = Lent::of(heap);
        unsafe { self.give(move |l| l.BeginQuery(h.get(), kind, n)) }
    }
    pub(crate) unsafe fn EndQuery(&self, heap: &ID3D12QueryHeap, kind: D3D12_QUERY_TYPE, n: u32) {
        let h = Lent::of(heap);
        unsafe { self.give(move |l| l.EndQuery(h.get(), kind, n)) }
    }
    pub(crate) unsafe fn ResolveQueryData(&self, heap: &ID3D12QueryHeap, kind: D3D12_QUERY_TYPE, first: u32, count: u32, to: &ID3D12Resource, at: u64) {
        let (h, to) = (Lent::of(heap), Lent::of(to));
        unsafe { self.give(move |l| l.ResolveQueryData(h.get(), kind, first, count, to.get(), at)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Something that is no list: commands of these tests do not touch it.
    fn no_list() -> List {
        static WORD: u64 = 0;
        List { real: (&raw const WORD).cast_mut().cast(), relay: None }
    }

    fn with_relay(threads: usize, f: impl FnOnce(List, &'static Relay)) {
        let relay: &'static Relay = Box::leak(Box::new(Relay::new()));
        let list = List { relay: Some(relay), ..no_list() };
        for _ in 0..threads {
            std::thread::spawn(move || relay.follow());
        }
        f(list, relay);
        assert_eq!(relay.done.0.load(Acquire), relay.written.get());
    }

    /// All of these in their order, each with its items, however many bytes they have, and whether somebody follows or not.
    fn in_order(list: List, commands: u32) {
        let seen: &'static std::sync::Mutex<Vec<(u32, bool)>> = Box::leak(Box::default());
        let items: Vec<u64> = (0..700).collect();
        for n in 0..commands {
            let some = &items[..(n as usize * 7919) % if n % 50 == 0 { 700 } else { 9 }];
            let told = (n, some.len() as u32, some.iter().map(|i| i * u64::from(n)).sum());
            // SAFETY: a command that does not touch the list.
            unsafe { list.with(some, move |_, items| {
                let same = (items.len() as u32, items.iter().map(|i| i * u64::from(told.0)).sum::<u64>()) == (told.1, told.2);
                seen.lock().unwrap().push((told.0, same));
            }) };
            if n % 3_001 == 3_000 {
                assert_eq!(list.drained(|_| seen.lock().unwrap().len()), n as usize + 1);
            }
            if n % 7_001 == 7_000 {
                // (The other one falls asleep.)
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        list.settle();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), commands as usize);
        assert!(seen.iter().enumerate().all(|(n, s)| *s == (n as u32, true)));
    }

    #[test]
    fn commands_come_in_their_order() {
        in_order(no_list(), 5_000);
        with_relay(1, |list, relay| {
            in_order(list, 60_000);
            assert!(relay.written.get() > 3 * ROOM as u64, "{} bytes", relay.written.get());
        });
    }

    /// The thread never came: whoever writes does it all.
    #[test]
    fn nobody_waits_for_a_thread_that_is_not_there() {
        with_relay(0, |list, _| in_order(list, 60_000));
    }

    /// A slow one behind, and a ring that is full most of the time.
    #[test]
    fn a_full_ring_is_waited_for() {
        with_relay(1, |list, _| {
            static RAN: AtomicU64 = AtomicU64::new(0);
            static WRONG: AtomicU64 = AtomicU64::new(0);
            let large = vec![1u8; LARGE - 64];
            for n in 0..200u64 {
                // SAFETY: as above.
                unsafe { list.with(&large, move |_, items| {
                    std::thread::sleep(Duration::from_micros(50));
                    if RAN.fetch_add(1, Relaxed) != n || items.len() != LARGE - 64 || items[items.len() - 1] != 1 {
                        WRONG.fetch_add(1, Relaxed);
                    }
                }) };
            }
            // One too large for the ring goes past it, behind the others.
            // SAFETY: as above.
            unsafe { list.with(&vec![2u8; 2 * ROOM], |_, items| assert_eq!((items.len(), RAN.load(Relaxed)), (2 * ROOM, 200))) };
            assert_eq!(WRONG.load(Relaxed), 0);
        });
    }

    /// Two lists by turns: each command knows its own. Whoever wants one that ended waits for that one only.
    #[test]
    fn lists_follow_each_other() {
        with_relay(1, |a, relay| {
            static WORD: u64 = 0;
            static WRONG: AtomicU64 = AtomicU64::new(0);
            static LAST: AtomicU64 = AtomicU64::new(0);
            let b = List { real: (&raw const WORD).cast_mut().cast(), ..a };
            assert_ne!(a.real, b.real);
            let mut ends = Vec::new();
            for n in 1..20_000u64 {
                let list = if n / 7 % 2 == 0 { a } else { b };
                let real = list.real as usize;
                // SAFETY: as above.
                unsafe { list.with::<u8>(&[], move |l, _| {
                    WRONG.fetch_add(u64::from(l.as_raw() as usize != real || LAST.swap(n, Relaxed) != n - 1), Relaxed);
                }) };
                if n % 1_999 == 0 {
                    relay.tell();
                    ends.push((n, Closing(relay, relay.written.get())));
                }
            }
            std::thread::scope(|s| {
                s.spawn(|| ends.iter().for_each(|(n, end)| assert!(end.wait() && LAST.load(Relaxed) >= *n)));
            });
            a.settle();
            assert_eq!((LAST.load(Relaxed), WRONG.load(Relaxed)), (19_999, 0));
        });
    }

    /// A relay is one job's, and its lists' as long as they are open.
    #[test]
    fn a_relay_is_held_by_a_job_and_its_lists() {
        let relay: &'static Relay = Box::leak(Box::new(Relay::new()));
        relay.holders.store(1, Relaxed);
        let job = Held(relay);
        let list = job.again();
        drop(job);
        assert_eq!(relay.holders.load(Relaxed), 1);
        drop(list);
        assert_eq!(relay.holders.load(Relaxed), 0);
    }

    #[test]
    fn the_numbers_of_threads_take_turns() {
        let of = |threads, from| Use { threads, from };
        assert_eq!(turns(None), [Use::USUAL]);
        assert_eq!(turns(Some("0")), [of(0, FROM)]);
        assert_eq!(turns(Some("0, 1,3")), [0, 1, 3].map(|n| of(n, FROM)));
        assert_eq!(turns(Some("99,x")), [of(MOST, FROM)]);
        assert_eq!(turns(Some("2, 4/3000,4/3000/2000, 3/1000/5000,/7,5/")), [Use::USUAL, of(4, [3_000, 1_500]), of(4, [3_000, 2_000]), of(3, [1_000; 2]), of(5, FROM)]);
        assert!(!Use::USUAL.shared() && of(2, [3_000, 1_500]).shared());
    }

    /// Where there are more jobs than threads the last thread is left for a long one.
    #[test]
    fn the_last_one_is_left_for_the_longest() {
        let relays: &'static [Relay] = Box::leak((0..3).map(|_| Relay::new()).collect());
        let one = |leaves| Held::free_of(relays, leaves);
        let (a, b) = (one(true), one(true));
        assert!(a.is_some() && b.is_some());
        assert!(one(true).is_none(), "one is left");
        let c = one(false);
        assert!(c.is_some() && one(false).is_none());
        drop(a);
        assert!(one(true).is_none(), "again there is only one");
        drop(b);
        let again = one(true);
        assert!(again.is_some());
        drop((c, again));
        assert!(relays.iter().all(|r| r.holders.load(Relaxed) == 0));
    }
}
