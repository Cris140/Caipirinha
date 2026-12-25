//! `waiters`: the lists in which one stage's jobs wait for another's.
//!
//! The stages of a graph run over entities in chunks. A chunk that needs what
//! earlier stages do to its entities puts a node in the list of each entity's
//! slot in those stages, and the last job to leave a slot takes one off the
//! `pending` of every chunk in its list and gives the nodes back. All nodes
//! of the game come from one pool: a list of free ones with a `lock cmpxchg`
//! on its head, and beside it a count of those in use. The title goes there
//! once for every node, from every worker at once.
//!
//! - `register` (0x5036370) puts a chunk in the lists it has to wait in. Up
//!   to [`HELD`] slots are looked at first, and their nodes taken from the
//!   pool at once.
//! - `release` (0x4e7f170) empties the list of one slot, and `notify`
//!   (0x4e7eea0) leaves the slots of a chunk that is done and releases those
//!   nobody else holds. The nodes are linked to each other as they come free
//!   and given back at once.
//!
//! What is in memory afterwards is what the title leaves, to the bit when
//! nothing else runs meanwhile (the counter in the pool's head too, which the
//! original moves on by one for a whole chain of nodes), so either way takes
//! over from the other at any call, and both can run at the same time.
//!
//! The title stops (`int3`) when no node is free. Nodes not yet given back
//! are few ([`APART`] for each thread) and only kept while the pool has
//! plenty ([`Pool::apart`]).
//!
//! Adapted from GPL-3.0 code of another project.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's graph throughout, as its own code reads it

use std::mem::{MaybeUninit, offset_of};
use std::ptr;
use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use super::{Code, Item, over, same, title};

static ITEM: Item = Item::new("waiters");

/// Of a node's word: the node behind it, or [`END`]; above that, how often
/// it was given back.
const INDEX: u32 = 0x1_ffff;
const END: u32 = 0x1_fffe;
/// A slot in whose list is no node.
const NONE: u32 = 0xffff;
/// What the title adds to the pool's head for each node given back.
const TAG: u64 = 1 << 32;

/// Slots looked at before their nodes are taken.
const HELD: usize = 32;
/// Nodes a thread gives back at once.
const APART: u32 = 64;

/// The most entities of a chunk the title has room for.
const MOST: usize = 0x800;
/// An entity a stage has no slot for.
const SKIPPED: u16 = 0xffff;
/// How one stage waits for another: for its own entities, for all of them.
const EITHER: u8 = 5;
const EVERY: u8 = 4;

/// The pool of nodes.
#[repr(C)]
struct Pool {
    nodes: *mut u8,
    stride: u32,
    capacity: u32,
    live: AtomicU32,
    _14: u32,
    pages: *const u8,
    head: AtomicU64,
    states: *mut u32,
    mask: u32,
}

/// A chunk that waits; the nodes of a list go round, and its slot names the
/// last.
#[derive(Clone, Copy)]
#[repr(C)]
struct Node {
    stage: i16,
    chunk: i16,
    next: u32,
}

#[repr(C)]
struct Slot {
    last: u32,
    holds: AtomicU8,
    waiting: AtomicU8,
    _6: u16,
}

#[repr(C)]
struct Chunk {
    ids: *const u16,
    count: u16,
    _a: [u8; 0xe],
    pending: AtomicU16,
    _1a: u8,
    parked: u8,
    _1c: u32,
}

#[repr(C)]
struct Job {
    _0: [u8; 0x18],
    early: *mut Chunk,
    split: u16,
    _22: [u8; 0xe],
    late: *mut Chunk,
    _38: [u8; 0xb8],
    owner: *const u8,
}

#[repr(C)]
struct Stage {
    job: *const Job,
    _8: u32,
    size: i32,
    slots: *mut Slot,
    entities: Entities,
    convert: Convert,
    _28: [u8; 0x12],
    before: i16,
    _3c: u16,
    active: AtomicU16,
    _40: u64,
}

#[repr(C)]
struct Graph {
    _0: [u8; 0x24],
    width: u32,
    stages: *const Stage,
    _30: u64,
    order: *const u16,
    _40: [u8; 0x10],
    links: *const u8,
}

const _: () = {
    assert!(offset_of!(Pool, live) == 0x10 && offset_of!(Pool, pages) == 0x18);
    assert!(offset_of!(Pool, head) == 0x20 && offset_of!(Pool, states) == 0x28);
    assert!(offset_of!(Pool, mask) == 0x30);
    assert!(size_of::<Node>() == 8 && size_of::<Slot>() == 8);
    assert!(offset_of!(Chunk, pending) == 0x18 && offset_of!(Chunk, parked) == 0x1b);
    assert!(size_of::<Chunk>() == 0x20);
    assert!(offset_of!(Job, split) == 0x20 && offset_of!(Job, late) == 0x30);
    assert!(offset_of!(Job, owner) == 0xf0);
    assert!(offset_of!(Stage, size) == 0xc && offset_of!(Stage, slots) == 0x10);
    assert!(offset_of!(Stage, convert) == 0x20 && offset_of!(Stage, before) == 0x3a);
    assert!(offset_of!(Stage, active) == 0x3e && size_of::<Stage>() == 0x48);
    assert!(offset_of!(Graph, width) == 0x24 && offset_of!(Graph, stages) == 0x28);
    assert!(offset_of!(Graph, order) == 0x38 && offset_of!(Graph, links) == 0x50);
};

type Entities = unsafe extern "win64" fn(*mut u32, *const u16, u32);
type Convert = unsafe extern "win64" fn(*mut u16, *const u32, u32);
type Ready = unsafe extern "win64" fn(*const Job, i32, *mut u8) -> u8;
type Launch = unsafe extern "win64" fn(*mut u8, u32, u32, u32);
type Paged = unsafe extern "win64" fn(*const Pool, *mut Node);
type Free = unsafe extern "win64" fn(*mut u8);
type Finish = unsafe extern "win64" fn(*const Graph, u32, *mut u8);
type Release = unsafe extern "win64" fn(*const Graph, *mut Slot, *mut u8, *mut u8);
type Notify = unsafe extern "win64" fn(*const Graph, u32, *const u16, i32);
type Register = unsafe extern "win64" fn(*const Graph, u32, u32, *mut u8);

const POOL: usize = 0x0764_9c50;
const NOTIFY: usize = 0x04e7_eea0;
const RELEASE: usize = 0x04e7_f170;
const REGISTER: usize = 0x0503_6370;
/// Queues a chunk none waits for any more.
const READY: usize = 0x04e6_a510;
/// Starts what was queued.
const LAUNCH: usize = 0x5_60b0;
/// For a pool whose pages come and go: a node was given back, was taken.
const EMPTIED: usize = 0x18_9080;
const FILLED: usize = 0x4_c030;
const FREE: usize = 0x04d9_c130;
/// Ends a stage nobody uses any more.
const FINISH: usize = 0x04ff_ff90;

/// Where the title's image is.
static BASE: AtomicUsize = AtomicUsize::new(0);

/// The title's function at `rva`.
///
/// # Safety
/// `F` is its type.
#[inline(always)]
unsafe fn call<F: Copy>(rva: usize) -> F {
    const { assert!(size_of::<F>() == size_of::<usize>()) };
    unsafe { std::mem::transmute_copy(&(BASE.load(Ordering::Relaxed) + rva)) }
}

#[inline(always)]
unsafe fn pool<'a>() -> &'a Pool {
    unsafe { &**((BASE.load(Ordering::Relaxed) + POOL) as *const *const Pool) }
}

impl Pool {
    #[inline(always)]
    unsafe fn node(&self, index: u32) -> *mut Node {
        unsafe { self.nodes.add((index & INDEX).wrapping_mul(self.stride) as usize).cast() }
    }

    /// How many nodes a thread may gather before it gives them back.
    #[inline(always)]
    fn apart(&self) -> u32 {
        let plenty = self.capacity >= 64 * APART && self.live.load(Ordering::Relaxed) < self.capacity / 2;
        if plenty && self.pages.is_null() { APART } else { 1 }
    }

    /// Takes up to as many nodes as there is room for in `taken`, in the
    /// order the title would one after another, and says how many.
    unsafe fn take(&self, taken: &mut [u32]) -> usize {
        let mut head = self.head.load(Ordering::Acquire);
        loop {
            let mut next = head as u32;
            let mut count = 0;
            while count < taken.len() && next < self.capacity {
                taken[count] = next;
                count += 1;
                // Whatever another thread makes of the chain meanwhile, it
                // takes the first of it and so changes the head.
                next = unsafe { AtomicU32::from_ptr(self.states.add(next as usize)) }.load(Ordering::Acquire) & INDEX;
            }
            if count == 0 && next == END {
                // Where the title has it too: there is no way on.
                unsafe { std::arch::asm!("int3") };
                std::process::abort();
            }
            // The end of the free ones, or a node of the pool. Anything else
            // is of a node somebody took: the head is no longer the same.
            if count == 0 || (next != END && next >= self.capacity) {
                head = self.head.load(Ordering::Acquire);
                continue;
            }
            let after = head & !(TAG - 1) | u64::from(next);
            match self.head.compare_exchange(head, after, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break unsafe { self.taken(&taken[..count]) },
                Err(now) => head = now,
            }
        }
    }

    unsafe fn taken(&self, taken: &[u32]) -> usize {
        self.live.fetch_add(taken.len() as u32, Ordering::AcqRel);
        for &index in taken {
            unsafe {
                let state = self.states.add(index as usize);
                state.write(state.read() | self.mask);
            }
        }
        taken.len()
    }
}

/// Nodes come free that the pool does not have yet, each naming the one
/// before it.
struct Freed<'a> {
    pool: &'a Pool,
    apart: u32,
    count: u32,
    /// The last one, which will be the pool's first.
    top: u32,
    /// The first one, and its count in place.
    bottom: u32,
    round: u32,
}

impl<'a> Freed<'a> {
    fn new(pool: &'a Pool) -> Freed<'a> {
        Freed { pool, apart: pool.apart(), count: 0, top: 0, bottom: 0, round: 0 }
    }

    #[inline(always)]
    unsafe fn add(&mut self, index: u32) {
        let state = unsafe { self.pool.states.add(index as usize) };
        // The count of a node goes round, past 0.
        let round = match unsafe { state.read() } & !INDEX {
            0xfffe_0000 => INDEX + 1,
            before => before + INDEX + 1,
        };
        if self.count == 0 {
            (self.bottom, self.round) = (index, round);
        } else {
            unsafe { state.write(self.top | round) };
        }
        self.top = index;
        self.count += 1;
        if self.count >= self.apart {
            unsafe { self.give_back() };
        }
    }

    unsafe fn give_back(&mut self) {
        if self.count == 0 {
            return;
        }
        let pool = self.pool;
        pool.live.fetch_sub(self.count, Ordering::AcqRel);
        let mut head = pool.head.load(Ordering::Acquire);
        loop {
            unsafe { pool.states.add(self.bottom as usize).write(head as u32 & INDEX | self.round) };
            let after = (head & !(TAG - 1)).wrapping_add(TAG * u64::from(self.count)) | u64::from(self.top);
            match pool.head.compare_exchange_weak(head, after, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break,
                Err(now) => head = now,
            }
        }
        self.count = 0;
    }
}

/// Empties the list of `slot`: one less to wait for in every chunk of it.
unsafe fn empty(graph: *const Graph, slot: *mut Slot, out: *mut u8, launched: *mut u8, freed: &mut Freed) {
    unsafe {
        let pool = freed.pool;
        let first = (*pool.node((*slot).last)).next;
        (*slot).last = NONE;
        let stages = (*graph).stages;
        let mut index = first;
        loop {
            let at = pool.node(index);
            let chunk = i32::from((*at).chunk);
            let job = (*stages.add(i32::from((*at).stage) as u32 as usize)).job;
            let split = i32::from((*job).split);
            let (chunks, before) = if split > chunk { ((*job).early, 0) } else { ((*job).late, split) };
            let own = chunks.add((chunk - before) as u32 as usize);
            if (*own).pending.fetch_sub(1, Ordering::AcqRel) == 1 && call::<Ready>(READY)(job, chunk, out) != 0 {
                launched.write(1);
            }
            let next = (*at).next;
            freed.add(index & INDEX);
            if !pool.pages.is_null() {
                call::<Paged>(EMPTIED)(pool, at);
            }
            if next == first {
                return;
            }
            index = next;
        }
    }
}

unsafe fn release(graph: *const Graph, slot: *mut Slot, out: *mut u8, launched: *mut u8) {
    unsafe {
        let mut freed = Freed::new(pool());
        empty(graph, slot, out, launched, &mut freed);
        freed.give_back();
    }
}

/// The jobs a call made ready, by kind, before they are started: five lists
/// that begin inside it.
const LISTS: [(usize, u64, usize); 5] =
    [(0x000, 0x78, 0x010), (0x3d0, 0x78, 0x3e0), (0x458, 0x40, 0x468), (0x668, 0x40, 0x678), (0x878, 0x40, 0x888)];

/// The title has it at the start of 16 bytes in `register` and in the middle
/// of them in `notify`: `N` words come before it.
#[repr(C, align(16))]
struct Batch<const N: usize> {
    _before: [u64; N],
    bytes: MaybeUninit<[u8; 0xaa0]>,
}

impl<const N: usize> Batch<N> {
    /// In place: most of it is never written.
    unsafe fn open(this: *mut Self, owner: *const u8) -> *mut u8 {
        unsafe {
            let to: *mut u8 = (&raw mut (*this).bytes).cast();
            for (list, room, inside) in LISTS {
                to.add(list).cast::<u64>().write(room);
                to.add(list + 8).cast::<*mut u8>().write(to.add(inside));
            }
            let shared = owner.add(0x80).cast::<*const u8>().read();
            to.add(0xa88).cast::<u64>().write(0);
            to.add(0xa90).cast::<u64>().write(shared.add(0xb8).cast::<u64>().read());
            to.add(0xa98).write(0);
            to
        }
    }

    /// Frees the lists that outgrew their place, from the last on.
    unsafe fn close(this: *mut Self) {
        unsafe {
            let from: *mut u8 = (&raw mut (*this).bytes).cast();
            for (list, _, inside) in LISTS.into_iter().rev() {
                let held = from.add(list + 8).cast::<*mut u8>().read();
                if held != from.add(inside) && !held.is_null() {
                    call::<Free>(FREE)(held);
                }
            }
        }
    }
}

unsafe fn notify(graph: *const Graph, stage: u32, ids: *const u16, count: i32) {
    unsafe {
        let stage = (*graph).stages.add(stage as usize);
        let mut batch = MaybeUninit::<Batch<1>>::uninit();
        let out = Batch::open(batch.as_mut_ptr(), (*(*stage).job).owner);
        let mut launched = 0u8;
        if count > 0 {
            let slots = (*stage).slots;
            // Most jobs have none waiting: the pool, which other processors
            // write to all the time, is not looked at before one has.
            let mut freed: Option<Freed> = None;
            for i in 0..count as usize {
                let slot = slots.add(usize::from(ids.add(i).read()));
                if (*slot).holds.fetch_sub(1, Ordering::AcqRel) != 1 {
                    continue;
                }
                (*slot).waiting.store(0, Ordering::Release);
                if (*slot).last != NONE {
                    let freed = freed.get_or_insert_with(|| Freed::new(pool()));
                    empty(graph, slot, out, &mut launched, freed);
                }
            }
            if let Some(freed) = &mut freed {
                freed.give_back();
            }
        }
        if launched & 1 != 0 {
            call::<Launch>(LAUNCH)(out, 0, 7, 4);
        }
        Batch::close(batch.as_mut_ptr());
    }
}

/// A chunk on its way into the lists of what it waits for.
struct Waiter {
    graph: *const Graph,
    chunk: *mut Chunk,
    stage: u16,
    index: u16,
    out: *mut u8,
    launched: u8,
    /// Slots held but not joined yet.
    held: [MaybeUninit<*mut Slot>; HELD],
    count: usize,
}

impl Waiter {
    #[inline(always)]
    unsafe fn look(&mut self, slot: *mut Slot) {
        unsafe {
            if (*slot).waiting.load(Ordering::Acquire) != 1 || (*slot).holds.load(Ordering::Acquire) == 0 {
                return;
            }
            // The last job left between the two: nothing to wait for.
            if (*slot).holds.fetch_add(1, Ordering::AcqRel) == 0 {
                (*slot).holds.store(0, Ordering::Release);
                return;
            }
        }
        self.held[self.count].write(slot);
        self.count += 1;
        if self.count == HELD {
            unsafe { self.join() };
        }
    }

    #[inline(never)]
    unsafe fn join(&mut self) {
        let count = std::mem::take(&mut self.count);
        if count == 0 {
            return;
        }
        unsafe {
            let pool = pool();
            // One more than these is pending until the end of `register`, so
            // that no list emptied meanwhile starts the chunk.
            (*self.chunk).pending.fetch_add(count as u16, Ordering::AcqRel);
            let mut taken = [0; HELD];
            let mut done = 0;
            while done < count {
                let got = pool.take(&mut taken[done..count]);
                for i in done..done + got {
                    self.enter(pool, taken[i], self.held[i].assume_init());
                }
                done += got;
            }
        }
    }

    #[inline(always)]
    unsafe fn enter(&mut self, pool: &Pool, index: u32, slot: *mut Slot) {
        unsafe {
            let node = pool.node(index);
            if !pool.pages.is_null() {
                call::<Paged>(FILLED)(pool, node);
            }
            let last = (*slot).last;
            (*slot).last = index;
            let next = if last == NONE { index } else { ptr::replace(&raw mut (*pool.node(last)).next, index) };
            node.write(Node { stage: self.stage as i16, chunk: self.index as i16, next });
            if (*slot).holds.fetch_sub(1, Ordering::AcqRel) == 1 {
                // The last job left meanwhile, and left the list to us.
                (*slot).waiting.store(0, Ordering::Release);
                call::<Release>(RELEASE)(self.graph, slot, self.out, &mut self.launched);
            }
        }
    }
}

unsafe fn register(graph: *const Graph, stage: u32, index: u32, out: *mut u8) {
    unsafe {
        let own = (*graph).stages.add(stage as usize);
        let job = (*own).job;
        let split = i32::from((*job).split);
        let chunk = if split > index as i32 {
            (*job).early.add(index as usize)
        } else {
            (*job).late.add((index as i32 - split) as u32 as usize)
        };
        (*chunk).parked = 0;
        let count = usize::from((*chunk).count);
        if count == 0 {
            return;
        }
        let ids = (*chunk).ids;
        let slots = (*own).slots;
        for i in 0..count {
            let slot = slots.add(usize::from(ids.add(i).read()));
            (*slot).waiting.store(1, Ordering::Release);
            (*slot).holds.store(1, Ordering::Release);
        }
        if (*own).before == 0 {
            return;
        }
        (*chunk).pending.fetch_add(1, Ordering::SeqCst);

        let count = count.min(MOST);
        let mut batch = MaybeUninit::<Batch<0>>::uninit();
        let kept = out.is_null();
        let out = if kept { Batch::open(batch.as_mut_ptr(), (*job).owner) } else { out };
        let mut entities = MaybeUninit::<[u32; MOST]>::uninit();
        let mut found = MaybeUninit::<[u16; MOST]>::uninit();
        let entities: *mut u32 = entities.as_mut_ptr().cast();
        let found: *mut u16 = found.as_mut_ptr().cast();
        let mut named = false;
        let mut waiter = Waiter {
            graph,
            chunk,
            stage: stage as u16,
            index: index as u16,
            out,
            launched: 0,
            held: [MaybeUninit::uninit(); HELD],
            count: 0,
        };
        for place in (0..(*own).before.max(0) as usize).rev() {
            let other = (*graph).order.add(place).read();
            let link = (*graph).width.wrapping_mul(stage).wrapping_add(u32::from(other));
            let link = (*graph).links.add(link as usize).read();
            if link & EITHER == 0 {
                continue;
            }
            let theirs = (*graph).stages.add(usize::from(other));
            let active = &(*theirs).active;
            // Theirs is over, or is with the last who used it.
            if active.load(Ordering::SeqCst) == 0 {
                continue;
            }
            if active.fetch_add(1, Ordering::AcqRel) == 0 {
                active.store(0, Ordering::Release);
                continue;
            }
            let slots = (*theirs).slots;
            if link & EVERY != 0 {
                for i in 0..(*theirs).size.clamp(0, MOST as i32) as usize {
                    waiter.look(slots.add(i));
                }
            } else {
                let theirs_of_ids = if (*theirs).convert as usize == (*own).convert as usize {
                    ids
                } else {
                    if !named {
                        ((*own).entities)(entities, ids, count as u32);
                        named = true;
                    }
                    ((*theirs).convert)(found, entities, count as u32);
                    found.cast_const()
                };
                for i in 0..count {
                    let slot = theirs_of_ids.add(i).read();
                    if slot != SKIPPED {
                        waiter.look(slots.add(usize::from(slot)));
                    }
                }
            }
            waiter.join();
            if active.fetch_sub(1, Ordering::AcqRel) == 1 {
                call::<Finish>(FINISH)(graph, u32::from(other), out);
            }
        }
        if waiter.launched & 1 != 0 {
            call::<Launch>(LAUNCH)(out, 0, 7, 4);
        }
        if (*chunk).pending.fetch_sub(1, Ordering::AcqRel) != 1 {
            (*chunk).parked = 1;
        }
        if kept {
            Batch::close(batch.as_mut_ptr());
        }
    }
}

static TITLE_NOTIFY: AtomicUsize = AtomicUsize::new(0);
static TITLE_RELEASE: AtomicUsize = AtomicUsize::new(0);
static TITLE_REGISTER: AtomicUsize = AtomicUsize::new(0);

#[inline(always)]
fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = tests::way() {
        return on;
    }
    ITEM.on()
}

unsafe extern "win64" fn notify_hook(graph: *const Graph, stage: u32, ids: *const u16, count: i32) {
    unsafe {
        if on() {
            notify(graph, stage, ids, count)
        } else {
            title::<Notify>(&TITLE_NOTIFY)(graph, stage, ids, count)
        }
    }
}

unsafe extern "win64" fn release_hook(graph: *const Graph, slot: *mut Slot, out: *mut u8, launched: *mut u8) {
    unsafe {
        if on() {
            release(graph, slot, out, launched)
        } else {
            title::<Release>(&TITLE_RELEASE)(graph, slot, out, launched)
        }
    }
}

unsafe extern "win64" fn register_hook(graph: *const Graph, stage: u32, index: u32, out: *mut u8) {
    unsafe {
        if on() {
            register(graph, stage, index, out)
        } else {
            title::<Register>(&TITLE_REGISTER)(graph, stage, index, out)
        }
    }
}

/// Places the three.
///
/// # Safety
/// `base` is where the original image is mapped, and nothing of it runs yet.
pub(super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    const CODE: [Code; 4] = [
        Code(NOTIFY, 0x04e7_f150, "db5dacbe5262e95c4806be704227bfcabd66c672efc858a45a674cf8c8e2327e"),
        // The one slot of `notify`, called from elsewhere too: goes on in
        // `release`.
        Code(0x04e7_f150, 0x04e7_f165, "a2143ad6e40c77b45673b8bcf2babbcc547395d9063fc0f11375260ca10cf268"),
        Code(RELEASE, 0x04e7_f340, "fc071cc0cd19f28c6c29e5baf128b8c5bf8ad10d19b46c3dea27a9d124d0f70c"),
        Code(REGISTER, 0x0503_6f0c, "81c2c999636a0480c2db1f1b6d237f4aee9ef33abd39185be538dc3c8ae396de"),
    ];
    // push r15; push r14; push r13
    const ENTRY: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
    unsafe {
        same(base, &CODE)?;
        BASE.store(base, Ordering::Relaxed);
        over(base, NOTIFY, &ENTRY, notify_hook as *const () as usize, &TITLE_NOTIFY)?;
        over(base, RELEASE, &ENTRY, release_hook as *const () as usize, &TITLE_RELEASE)?;
        over(base, REGISTER, &ENTRY, register_hook as *const () as usize, &TITLE_REGISTER)
    }
}

#[cfg(test)]
mod tests;
