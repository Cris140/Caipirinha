//! The title's three functions beside ours, on graphs of the tests' own: the
//! same calls one after another, all memory compared after each, and then
//! many threads at once with either way chosen anew at every call.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering::{AcqRel, Acquire, Relaxed, SeqCst}};
use std::sync::{Barrier, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::super::retail::{self, Land, Random};
use super::*;

const TITLE: u8 = 0;
const OURS: u8 = 1;
const EITHER_WAY: u8 = 2;
const UNSAID: u8 = 3;
static WAY: AtomicU8 = AtomicU8::new(UNSAID);

/// Which way the hooks go in a test.
pub(super) fn way() -> Option<bool> {
    thread_local!(static TURNS: Cell<u64> = const { Cell::new(0) });
    match WAY.load(Relaxed) {
        TITLE => Some(false),
        OURS => Some(true),
        EITHER_WAY => TURNS.with(|turns| {
            let mut random = Random(turns.get() | (turns.as_ptr() as u64) << 1 | 1);
            let next = random.next();
            turns.set(random.0);
            Some(next >> 40 & 1 == 0)
        }),
        _ => None,
    }
}

/// The image and the pool it names are one for the process: a test at a time.
fn alone() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the three call, as the test has it.
struct Calls {
    ready: Ready,
    launch: Launch,
    emptied: Paged,
    filled: Paged,
    free: Free,
    finish: Finish,
}

/// The image with ours placed and `calls` for the title's.
fn image(calls: &Calls) -> usize {
    let image = retail::map();
    unsafe { install(image, 0) }.unwrap();
    let to = [
        (READY, calls.ready as *const () as usize),
        (LAUNCH, calls.launch as *const () as usize),
        (EMPTIED, calls.emptied as *const () as usize),
        (FILLED, calls.filled as *const () as usize),
        (FREE, calls.free as *const () as usize),
        (FINISH, calls.finish as *const () as usize),
    ];
    for (at, to) in to {
        let code = super::super::jump(to);
        unsafe { ptr::copy_nonoverlapping(code.as_ptr(), (image + at) as *mut u8, code.len()) };
    }
    image
}

/// A pool of `capacity` nodes, free in the order of `order`.
unsafe fn make_pool(land: &mut Land, capacity: usize, stride: usize, random: &mut Random) -> *mut Pool {
    let pool: *mut Pool = land.room(1);
    let nodes: *mut u8 = land.room::<u8>(capacity * stride);
    let states: *mut u32 = land.room(capacity);
    let mut order: Vec<u32> = (0..capacity as u32).collect();
    for i in (1..capacity).rev() {
        order.swap(i, random.below(i + 1));
    }
    unsafe {
        for (i, &index) in order.iter().enumerate() {
            let next = order.get(i + 1).copied().unwrap_or(END);
            // Counts near their end now and then.
            let round = if random.below(4) == 0 { 0x7fff - random.below(2) as u32 } else { random.below(0x8000) as u32 };
            states.add(index as usize).write(next | round << 17);
        }
        let tag = if random.below(4) == 0 { u32::MAX - random.below(40) as u32 } else { random.next() as u32 };
        pool.write(Pool {
            nodes,
            stride: stride as u32,
            capacity: capacity as u32,
            live: AtomicU32::new(0),
            _14: 0,
            pages: ptr::null(),
            head: AtomicU64::new(u64::from(tag) << 32 | u64::from(order[0])),
            states,
            mask: INDEX,
        });
    }
    pool
}

/// The free nodes of a pool nobody uses, in their order.
unsafe fn free_nodes(pool: *const Pool) -> Vec<u32> {
    let mut nodes = Vec::new();
    unsafe {
        let mut next = (*pool).head.load(Acquire) as u32;
        while next != END {
            assert!(next < (*pool).capacity && nodes.len() < (*pool).capacity as usize, "the free list is broken");
            nodes.push(next);
            next = (*pool).states.add(next as usize).read_volatile() & INDEX;
        }
    }
    nodes
}

/// The last slot of every stage.
static LAST: AtomicU32 = AtomicU32::new(0);

// Three kinds of slots: by the entity's number, from the last on, and with
// none for every fifth.
unsafe extern "win64" fn as_they_are(to: *mut u32, ids: *const u16, count: u32) {
    for i in 0..count as usize {
        unsafe { to.add(i).write(u32::from(ids.add(i).read())) };
    }
}
unsafe extern "win64" fn from_the_last(to: *mut u32, ids: *const u16, count: u32) {
    for i in 0..count as usize {
        unsafe { to.add(i).write(LAST.load(Relaxed) - u32::from(ids.add(i).read())) };
    }
}
unsafe extern "win64" fn slot_as_it_is(to: *mut u16, entities: *const u32, count: u32) {
    for i in 0..count as usize {
        unsafe { to.add(i).write(entities.add(i).read() as u16) };
    }
}
unsafe extern "win64" fn slot_from_the_last(to: *mut u16, entities: *const u32, count: u32) {
    for i in 0..count as usize {
        unsafe { to.add(i).write((LAST.load(Relaxed) - entities.add(i).read()) as u16) };
    }
}
unsafe extern "win64" fn slot_but_every_fifth(to: *mut u16, entities: *const u32, count: u32) {
    for i in 0..count as usize {
        let entity = unsafe { entities.add(i).read() } as u16;
        unsafe { to.add(i).write(if entity.is_multiple_of(5) { SKIPPED } else { entity }) };
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Same,
    Last,
    Fifth,
}

impl Kind {
    fn any(random: &mut Random) -> Kind {
        [Kind::Same, Kind::Same, Kind::Last, Kind::Fifth][random.below(4)]
    }

    fn functions(self) -> (Entities, Convert) {
        match self {
            Kind::Same => (as_they_are, slot_as_it_is),
            Kind::Last => (from_the_last, slot_from_the_last),
            Kind::Fifth => (as_they_are, slot_but_every_fifth),
        }
    }

    fn entity(self, slot: usize) -> usize {
        if self == Kind::Last { LAST.load(Relaxed) as usize - slot } else { slot }
    }

    fn slot(self, entity: usize) -> Option<usize> {
        match self {
            Kind::Same => Some(entity),
            Kind::Last => Some(LAST.load(Relaxed) as usize - entity),
            Kind::Fifth => (!entity.is_multiple_of(5)).then_some(entity),
        }
    }
}

/// A graph that is a test's own, with what the test knows of it behind what
/// the title does.
#[repr(C)]
struct Own {
    graph: Graph,
    number: usize,
}

#[repr(C)]
struct OwnJob {
    job: Job,
    graph: usize,
    stage: usize,
}

/// A graph of some stages over some slots each, none registered yet.
struct Built {
    graph: *mut Own,
    stages: *mut Stage,
    jobs: *mut OwnJob,
    order: *mut u16,
    links: *mut u8,
    width: usize,
    kinds: Vec<Kind>,
    /// Of each stage, the chunks and the slots of each.
    chunks: Vec<Vec<*mut Chunk>>,
    /// Room for the slots' numbers of a stage.
    ids: Vec<*mut u16>,
    slots: usize,
}

impl Built {
    unsafe fn new(land: &mut Land, number: usize, count: usize, slots: usize, chunks: usize) -> Built {
        let width = count + number % 2;
        let graph: *mut Own = land.room(1);
        let stages: *mut Stage = land.room(count);
        let jobs: *mut OwnJob = land.room(count);
        let order: *mut u16 = land.room(count);
        let links: *mut u8 = land.room(width * count);
        let owner: *mut u64 = land.room(0x20);
        let shared: *mut u64 = land.room(0x20);
        let mut built = Built {
            graph,
            stages,
            jobs,
            order,
            links,
            width,
            kinds: vec![Kind::Same; count],
            chunks: Vec::new(),
            ids: Vec::new(),
            slots,
        };
        unsafe {
            owner.add(0x10).write(shared as u64);
            shared.add(0x17).write(0x5a5a_0000_1234_5678);
            (*graph).number = number;
            (*graph).graph.width = width as u32;
            (*graph).graph.stages = stages;
            (*graph).graph.order = order;
            (*graph).graph.links = links;
            for s in 0..count {
                let all: *mut Slot = land.room(slots);
                for i in 0..slots {
                    (*all.add(i)).last = NONE;
                }
                let rows = [land.room::<Chunk>(chunks), land.room::<Chunk>(chunks)];
                let job = jobs.add(s);
                (*job).job.early = rows[0];
                (*job).job.late = rows[1];
                (*job).job.owner = owner.cast();
                (*job).graph = number;
                (*job).stage = s;
                let stage = stages.add(s);
                (*stage).job = job.cast();
                (*stage).slots = all;
                (*stage).size = slots as i32;
                built.chunks.push(Vec::new());
                built.ids.push(land.room(slots));
            }
        }
        built
    }

    /// Gives stage `s` another kind, other chunks (`sizes`, as far as its
    /// slots go) and other links to those before it.
    unsafe fn shuffle(&mut self, s: usize, sizes: &[usize], links: &[u8], random: &mut Random) {
        unsafe {
            let kind = Kind::any(random);
            self.kinds[s] = kind;
            let stage = self.stages.add(s);
            ((*stage).entities, (*stage).convert) = kind.functions();
            let mut ids: Vec<u16> = (0..self.slots).filter(|&i| kind != Kind::Fifth || !i.is_multiple_of(5)).map(|i| i as u16).collect();
            for i in (1..ids.len()).rev() {
                ids.swap(i, random.below(i + 1));
            }
            let row = self.ids[s];
            ptr::copy_nonoverlapping(ids.as_ptr(), row, ids.len());
            let job = &raw mut (*self.jobs.add(s)).job;
            let split = random.below(sizes.len() + 1);
            (*job).split = split as u16;
            self.chunks[s].clear();
            let mut from = 0;
            for (c, &size) in sizes.iter().enumerate() {
                let size = size.min(ids.len() - from);
                let chunk = if c < split { (*job).early.add(c) } else { (*job).late.add(c - split) };
                (*chunk).ids = row.add(from);
                (*chunk).count = size as u16;
                self.chunks[s].push(chunk);
                from += size;
            }
            for other in 0..self.width {
                self.links.add(self.width * s + other).write(links[random.below(links.len())]);
            }
        }
    }

    fn graph(&self) -> *const Graph {
        self.graph.cast()
    }

    unsafe fn slot(&self, s: usize, i: usize) -> *mut Slot {
        unsafe { (*self.stages.add(s)).slots.add(i) }
    }
}

thread_local! {
    /// What the functions of the title's that a test has instead saw.
    static SEEN: RefCell<Vec<[u64; 24]>> = const { RefCell::new(Vec::new()) };
    /// Where the memory compared is, and the pool in it.
    static LAND: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

/// An address as the same in both runs: in the memory compared, or, on the
/// stack, how it is aligned.
fn place(at: usize) -> u64 {
    let (from, to) = LAND.get();
    if (from..to).contains(&at) { at as u64 } else { 1 << 63 | at as u64 & 15 }
}

fn see(what: u64, of: [u64; 4], out: *mut u8) {
    let mut row = [0; 24];
    row[0] = what;
    row[1..5].copy_from_slice(&of);
    if !out.is_null() {
        unsafe {
            row[5] = place(out as usize);
            for (i, (list, ..)) in LISTS.into_iter().enumerate() {
                row[6 + 2 * i] = out.add(list).cast::<u64>().read();
                let held = out.add(list + 8).cast::<u64>().read();
                let inside = held.wrapping_sub(out as u64);
                row[7 + 2 * i] = if inside < 0xaa0 { inside } else { held };
            }
            row[16] = out.add(0xa88).cast::<u64>().read();
            row[17] = out.add(0xa90).cast::<u64>().read();
            row[18] = u64::from(out.add(0xa98).read());
        }
    }
    SEEN.with_borrow_mut(|seen| {
        row[19] = seen.len() as u64;
        seen.push(row);
    });
}

unsafe extern "win64" fn see_ready(job: *const Job, chunk: i32, out: *mut u8) -> u8 {
    see(1, [job as u64, chunk as u64, 0, 0], out);
    let turn = SEEN.with_borrow(|seen| seen.len() as u64) + chunk as u64;
    let list = LISTS[turn as usize % 5].0;
    unsafe {
        // A list that outgrew its place, one that went away, one more in it.
        match turn % 7 {
            0 => out.add(list + 8).cast::<u64>().write(0x7000_0000_0000 + turn),
            1 => out.add(list + 8).cast::<u64>().write(0),
            _ => *out.add(list + 4).cast::<u32>() += 1,
        }
    }
    [0, 1, 1, 2, 0][turn as usize % 5]
}
unsafe extern "win64" fn see_launch(out: *mut u8, a: u32, b: u32, c: u32) {
    see(2, [a.into(), b.into(), c.into(), 0], out);
}
unsafe extern "win64" fn see_emptied(pool: *const Pool, node: *mut Node) {
    // The node is free already.
    let (head, live) = unsafe { ((*pool).head.load(Relaxed), (*pool).live.load(Relaxed)) };
    see(3, [pool as u64, node as u64, head, live.into()], ptr::null_mut());
}
unsafe extern "win64" fn see_filled(pool: *const Pool, node: *mut Node) {
    see(4, [pool as u64, node as u64, 0, 0], ptr::null_mut());
}
unsafe extern "win64" fn see_free(held: *mut u8) {
    see(5, [held as u64, 0, 0, 0], ptr::null_mut());
}
unsafe extern "win64" fn see_finish(graph: *const Graph, stage: u32, out: *mut u8) {
    see(6, [graph as u64, stage.into(), 0, 0], out);
}

const SEE: Calls = Calls {
    ready: see_ready,
    launch: see_launch,
    emptied: see_emptied,
    filled: see_filled,
    free: see_free,
    finish: see_finish,
};

/// Runs `call` the title's way and ours from the same memory, compares all
/// they left and called, and goes on from there.
fn both(land: &mut Land, what: &str, call: impl Fn()) -> usize {
    let before = land.words();
    let [title, ours] = [TITLE, OURS].map(|way| {
        land.put(&before);
        SEEN.with_borrow_mut(Vec::clear);
        WAY.store(way, Relaxed);
        call();
        WAY.store(UNSAID, Relaxed);
        (land.words(), SEEN.with_borrow_mut(std::mem::take))
    });
    for (i, (t, o)) in title.1.iter().zip(&ours.1).enumerate() {
        assert_eq!(t, o, "{what}: call {i} of the title's differs");
    }
    assert_eq!(title.1.len(), ours.1.len(), "{what}: more calls on one side");
    if title.0 != ours.0 {
        let i = (0..title.0.len()).find(|&i| title.0[i] != ours.0[i]).unwrap();
        panic!("{what}: {:#x} is {:#x} the title's way, {:#x} ours", i * 8, title.0[i], ours.0[i]);
    }
    title.1.len()
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn one_after_another_they_leave_what_the_title_does() {
    let _alone = alone();
    let image = image(&SEE);
    let mut random = Random(0x3d_a11ce);
    let (mut registered, mut notified, mut released, mut calls) = (0, 0, 0, 0);
    let mut finished = 0;
    for round in 0..3000 {
        // Few of the worlds with chunks larger than the title has room for.
        let large = round % 60 == 7;
        let slots = if large { 0x900 } else { 1 + random.below(70) };
        let stages = if large { 3 } else { 1 + random.below(7) };
        LAST.store(slots as u32 - 1, Relaxed);
        let mut land = Land::new(3 << 20);
        // (Node 0xffff would be [`NONE`] to the title: no pool goes so far.)
        let capacity = if large { 0xfff0 } else { 0x4000 };
        let pool = unsafe { make_pool(&mut land, capacity, [8, 16][round % 2], &mut random) };
        let mut built = unsafe { Built::new(&mut land, round % 2, stages, slots, 12) };
        let given: *mut u8 = land.room::<u64>(0xaa0 / 8).cast();
        let launched: *mut u8 = land.room::<u64>(1).cast();
        LAND.set(land.ends());
        unsafe {
            ((image + POOL) as *mut *mut Pool).write(pool);
            // Past the half of the pool nodes go back one by one.
            (*pool).live.store([0, capacity as u32 / 2 - 60, capacity as u32 - 1][random.below(3)], Relaxed);
            if random.below(5) == 0 {
                (*pool).pages = 0x1000 as *const u8;
            }
        }
        let mut held: Vec<(usize, usize)> = Vec::new();
        for s in 0..stages {
            let sizes: Vec<usize> = match (large, random.below(4)) {
                (true, _) => vec![0x850, 7, 0, 60],
                (_, 0) => vec![slots],
                (_, 1) => (0..12).map(|_| random.below(4)).collect(),
                _ => (0..1 + random.below(8)).map(|_| random.below(20)).collect(),
            };
            unsafe {
                built.shuffle(s, &sizes, &[0, 1, 1, 1, 4, 5, 2, 8, 0xfe, 0xf1], &mut random);
                if large && s == 2 {
                    // Not for every slot of a chunk this large twice.
                    built.links.add(built.width * s).write(1);
                    built.links.add(built.width * s + 1).write(4);
                    built.chunks[s].truncate(1);
                }
                let stage = &mut *built.stages.add(s);
                stage.before = [s as i16, s as i16, s as i16, s as i16, 0, -3][random.below(6)];
                stage.active = AtomicU16::new([1, 1, 1, 2, 0, 0xffff][random.below(6)]);
                stage.size = if large { 0x900 } else { [slots as i32, slots as i32, 0, -5][random.below(4)] };
                // What the last to leave a slot may have left there.
                for i in 0..slots {
                    if random.below(6) == 0 {
                        let slot = &mut *built.slot(s, i);
                        slot.waiting = AtomicU8::new([0, 1, 2][random.below(3)]);
                        slot.holds = AtomicU8::new([0, 1, 1, 3][random.below(4)]);
                    }
                }
            }
            for c in 0..built.chunks[s].len() {
                let out = if random.below(2) == 0 { ptr::null_mut() } else { given };
                unsafe {
                    if !out.is_null() {
                        let mut fresh = Box::new(MaybeUninit::<Batch<0>>::uninit());
                        let from = Batch::open(fresh.as_mut_ptr(), (*(*built.stages.add(s)).job).owner);
                        for (list, _, inside) in LISTS {
                            out.add(list).cast::<u64>().write(from.add(list).cast::<u64>().read());
                            out.add(list + 8).cast::<*mut u8>().write(out.add(inside));
                        }
                    }
                }
                let seen = both(&mut land, &format!("world {round}, stage {s}, chunk {c} registered"), || unsafe {
                    call::<Register>(REGISTER)(built.graph(), s as u32, c as u32, out);
                });
                calls += seen;
                registered += 1;
                held.push((s, c));
                // Some of those before are done meanwhile.
                while random.below(3) == 0 && !held.is_empty() {
                    let (s, c) = held.swap_remove(random.below(held.len()));
                    let chunk = built.chunks[s][c];
                    let (ids, count) = unsafe { ((*chunk).ids, i32::from((*chunk).count)) };
                    let count = if random.below(20) == 0 { -1 } else { count };
                    calls += both(&mut land, &format!("world {round}, stage {s}, chunk {c} notified"), || unsafe {
                        call::<Notify>(NOTIFY)(built.graph(), s as u32, ids, count);
                    });
                    notified += 1;
                }
                // Any slot with a list, now and then.
                let from = random.below(slots * (s + 1));
                let all = (0..slots * (s + 1)).map(|i| (i + from) % (slots * (s + 1))).map(|i| (i / slots, i % slots));
                let listed = all.into_iter().find(|&(s, i)| unsafe { (*built.slot(s, i)).last } != NONE);
                if let Some((s, i)) = listed.filter(|_| random.below(4) == 0) {
                    let slot = unsafe { built.slot(s, i) };
                    // By itself, and by way of the title's for one slot.
                    let (one, holds) = (random.below(2) == 0, unsafe { &(*slot).holds });
                    holds.store(1, Relaxed);
                    calls += both(&mut land, &format!("world {round}, slot {i} of stage {s} released"), || unsafe {
                        launched.write(0);
                        let mut fresh = MaybeUninit::<Batch<0>>::uninit();
                        let out = Batch::open(fresh.as_mut_ptr(), (*(*built.stages.add(s)).job).owner);
                        let at = if one { 0x04e7_f150 } else { RELEASE };
                        call::<Release>(at)(built.graph(), slot, out, launched);
                    });
                    released += 1;
                }
            }
            finished += 1;
        }
        // And the rest.
        while !held.is_empty() {
            let (s, c) = held.swap_remove(random.below(held.len()));
            let chunk = built.chunks[s][c];
            let (ids, count) = unsafe { ((*chunk).ids, i32::from((*chunk).count)) };
            calls += both(&mut land, &format!("world {round}, stage {s}, chunk {c} notified last"), || unsafe {
                call::<Notify>(NOTIFY)(built.graph(), s as u32, ids, count);
            });
            notified += 1;
        }
    }
    println!(
        "{finished} stages: {registered} chunks registered, {notified} notified, {released} slots released, \
         {calls} calls of the title's compared"
    );
    assert!(registered > 5_000 && notified > 5_000 && released > 500 && calls > 5_000);
}

/// Graphs whose jobs run on many threads.
struct Play {
    graphs: Vec<Mutex<Turn>>,
    seen: Vec<Seen>,
    /// Jobs that may run, a row for each thread.
    ready: Vec<Mutex<Vec<(usize, usize, usize)>>>,
    /// Lists that left a chunk ready, and stages ended.
    launches: AtomicU64,
}

/// A graph, for the one thread that registers in it.
struct Turn {
    built: Built,
    /// The next stage to register.
    next: usize,
    rounds: u64,
    random: Random,
}

/// What all threads read and write of a graph.
struct Seen {
    ran: Vec<[AtomicU8; CHUNKS]>,
    done: Vec<[AtomicBool; CHUNKS]>,
    left: Vec<AtomicU32>,
    finished: Vec<AtomicU32>,
    over: AtomicU32,
    graph: AtomicPtr<Built>,
}

const CHUNKS: usize = 10;
const STAGES: usize = 7;
const SLOTS: usize = 64;

unsafe impl Send for Turn {}

static PLAY: AtomicPtr<Play> = AtomicPtr::new(ptr::null_mut());
thread_local!(static THREAD: Cell<usize> = const { Cell::new(0) });

fn play() -> &'static Play {
    unsafe { &*PLAY.load(Acquire) }
}

unsafe extern "win64" fn play_ready(job: *const Job, chunk: i32, _out: *mut u8) -> u8 {
    let job = job.cast::<OwnJob>();
    let (graph, stage) = unsafe { ((*job).graph, (*job).stage) };
    play().ready[THREAD.get()].lock().unwrap().push((graph, stage, chunk as usize));
    1
}
unsafe extern "win64" fn play_launch(_out: *mut u8, _a: u32, _b: u32, _c: u32) {
    play().launches.fetch_add(1, Relaxed);
}
unsafe extern "win64" fn never_paged(_pool: *const Pool, _node: *mut Node) {
    wrong("a pool without pages asked for one".into())
}
unsafe extern "win64" fn never_free(_held: *mut u8) {
    wrong("a list was freed that never grew".into())
}
unsafe extern "win64" fn play_finish(graph: *const Graph, stage: u32, _out: *mut u8) {
    let seen = &play().seen[unsafe { (*graph.cast::<Own>()).number }];
    seen.finished[stage as usize].fetch_add(1, AcqRel);
    seen.over.fetch_add(1, AcqRel);
}

const PLAYED: Calls = Calls {
    ready: play_ready,
    launch: play_launch,
    emptied: never_paged,
    filled: never_paged,
    free: never_free,
    finish: play_finish,
};

/// Says what went wrong and ends the process: the other threads would wait
/// for good.
fn wrong(what: String) -> ! {
    // (Past the capture of the tests' output, which ends with the process.)
    let _ = std::io::Write::write_all(&mut std::io::stderr(), format!("WRONG: {what}\n").as_bytes());
    std::process::abort();
}

impl Play {
    /// Registers the next stage of `turn`, or checks what a round left and
    /// begins another.
    unsafe fn step(&self, g: usize, turn: &mut Turn, more: bool) -> bool {
        let seen = &self.seen[g];
        let (built, random) = (&mut turn.built, &mut turn.random);
        unsafe {
            if turn.next == STAGES {
                if seen.over.load(Acquire) != STAGES as u32 {
                    return false;
                }
                for s in 0..STAGES {
                    for (c, &chunk) in built.chunks[s].iter().enumerate() {
                        let (ran, pending) = (seen.ran[s][c].load(Acquire), (*chunk).pending.load(Acquire));
                        if ran != u8::from((*chunk).count != 0) || pending != 0 {
                            wrong(format!("graph {g}, stage {s}, chunk {c}: ran {ran} times, waits for {pending}"));
                        }
                    }
                    if seen.finished[s].load(Acquire) != 1 {
                        wrong(format!("graph {g}, stage {s} ended {} times", seen.finished[s].load(Acquire)));
                    }
                    for i in 0..SLOTS {
                        let slot = &*built.slot(s, i);
                        let left = (ptr::read_volatile(&slot.last), slot.holds.load(Acquire), slot.waiting.load(Acquire));
                        if left != (NONE, 0, 0) {
                            wrong(format!("graph {g}, stage {s}, slot {i} was left as {left:?}"));
                        }
                    }
                }
                turn.rounds += 1;
                turn.next = STAGES + 1;
            }
            if turn.next == STAGES + 1 {
                if !more {
                    return false;
                }
                seen.over.store(0, Relaxed);
                for s in 0..STAGES {
                    let sizes: Vec<usize> = (0..CHUNKS).map(|_| random.below(15)).collect();
                    built.shuffle(s, &sizes, &[0, 1, 1, 1, 4, 5], random);
                    let some = built.chunks[s].iter().filter(|c| (***c).count != 0).count();
                    seen.left[s].store(some as u32, Relaxed);
                    seen.finished[s].store(0, Relaxed);
                    for c in 0..CHUNKS {
                        seen.ran[s][c].store(0, Relaxed);
                        seen.done[s][c].store(false, Relaxed);
                    }
                }
                turn.next = 0;
            }
            // As 0x256fe80 does.
            let s = turn.next;
            let stage = &mut *built.stages.add(s);
            stage.before = s as i16;
            stage.active.store(1, SeqCst);
            built.order.add(s).write(s as u16);
            let some = |c: &&*mut Chunk| (***c).count != 0;
            if !built.chunks[s].iter().any(|c| some(&c)) {
                // (All its chunks were empty: over at once.)
                if stage.active.fetch_sub(1, AcqRel) == 1 {
                    play_finish(built.graph(), s as u32, ptr::null_mut());
                }
            }
            let mut batch = MaybeUninit::<Batch<0>>::uninit();
            let given = Batch::open(batch.as_mut_ptr(), (*stage.job).owner);
            let from = random.below(CHUNKS);
            for c in (0..CHUNKS).map(|c| (c + from) % CHUNKS) {
                if (*built.chunks[s][c]).count != 0 {
                    let out = if random.below(2) == 0 { ptr::null_mut() } else { given };
                    call::<Register>(REGISTER)(built.graph(), s as u32, c as u32, out);
                }
            }
            turn.next += 1;
            // Those that wait for nothing; the others are said to be ready
            // by who leaves the last slot they wait for.
            for c in 0..CHUNKS {
                let chunk = built.chunks[s][c];
                if (*chunk).count != 0 && ptr::read_volatile(&raw const (*chunk).parked) == 0 {
                    self.ready[THREAD.get()].lock().unwrap().push((g, s, c));
                }
            }
        }
        true
    }

    /// Runs a job: everything it waits for is done, and it never ran.
    unsafe fn run(&self, (g, s, c): (usize, usize, usize)) {
        let seen = &self.seen[g];
        unsafe {
            let built = &*seen.graph.load(Acquire);
            let chunk = built.chunks[s][c];
            if seen.ran[s][c].fetch_add(1, AcqRel) != 0 {
                wrong(format!("graph {g}, stage {s}, chunk {c} ran twice"));
            }
            let (ids, count) = ((*chunk).ids, usize::from((*chunk).count));
            let ids = std::slice::from_raw_parts(ids, count);
            for other in 0..s {
                let link = built.links.add(built.width * s + other).read();
                let waits = |id: u16| built.kinds[other].slot(built.kinds[s].entity(id.into()));
                for (theirs, &of) in built.chunks[other].iter().enumerate() {
                    let slots = std::slice::from_raw_parts((*of).ids, usize::from((*of).count));
                    let needed = link & EVERY != 0 && !slots.is_empty()
                        || link & 1 != 0 && ids.iter().any(|&id| waits(id).is_some_and(|i| slots.contains(&(i as u16))));
                    if needed && !seen.done[other][theirs].load(Acquire) {
                        wrong(format!("graph {g}: stage {s}, chunk {c} ran before stage {other}, chunk {theirs}"));
                    }
                }
            }
            seen.done[s][c].store(true, Ordering::Release);
            call::<Notify>(NOTIFY)(built.graph(), s as u32, ids.as_ptr(), count as i32);
            if seen.left[s].fetch_sub(1, AcqRel) == 1 && (*built.stages.add(s)).active.fetch_sub(1, AcqRel) == 1 {
                play_finish(built.graph(), s as u32, ptr::null_mut());
            }
        }
    }
}

/// `threads` threads run what is ready, or register the next stage of a
/// graph nobody else registers in, for `time`; each call goes `way`. Gives
/// the rounds of all graphs.
fn work(way: u8, threads: usize, graphs: usize, time: Duration) -> u64 {
    let image = image(&PLAYED);
    let mut random = Random(0x5ca1ab1e ^ u64::from(way));
    LAST.store(SLOTS as u32 - 1, Relaxed);
    let mut land = Land::new(8 << 20);
    let capacity = 0xfff0;
    let pool = unsafe { make_pool(&mut land, capacity, 8, &mut random) };
    unsafe { ((image + POOL) as *mut *mut Pool).write(pool) };
    let mut play = Box::new(Play {
        graphs: Vec::new(),
        seen: Vec::new(),
        ready: (0..threads).map(|_| Mutex::new(Vec::new())).collect(),
        launches: AtomicU64::new(0),
    });
    for g in 0..graphs {
        let built = unsafe { Built::new(&mut land, g, STAGES, SLOTS, CHUNKS) };
        play.graphs.push(Mutex::new(Turn { built, next: STAGES + 1, rounds: 0, random: Random(random.next() | 1) }));
        play.seen.push(Seen {
            ran: (0..STAGES).map(|_| Default::default()).collect(),
            done: (0..STAGES).map(|_| Default::default()).collect(),
            left: (0..STAGES).map(|_| AtomicU32::new(0)).collect(),
            finished: (0..STAGES).map(|_| AtomicU32::new(0)).collect(),
            over: AtomicU32::new(0),
            graph: AtomicPtr::new(ptr::null_mut()),
        });
    }
    for g in 0..graphs {
        let built: *mut Built = &mut play.graphs[g].get_mut().unwrap().built;
        play.seen[g].graph.store(built, Ordering::Release);
    }
    PLAY.store(&mut *play, Ordering::Release);
    WAY.store(way, Ordering::Release);
    let from = Instant::now();
    let moved = AtomicU64::new(0);
    std::thread::scope(|scope| {
        for t in 0..threads {
            let (play, moved) = (&play, &moved);
            scope.spawn(move || {
                THREAD.set(t);
                let mut random = Random(0x9e37 + t as u64 * 77);
                let mut idle = (moved.load(Relaxed), Instant::now());
                loop {
                    let mine = play.ready[t].lock().unwrap().pop();
                    let job = mine.or_else(|| play.ready[random.below(threads)].lock().unwrap().pop());
                    if let Some(job) = job {
                        unsafe { play.run(job) };
                        moved.fetch_add(1, Relaxed);
                        continue;
                    }
                    let g = random.below(graphs);
                    let more = from.elapsed() < time;
                    if let Ok(mut turn) = play.graphs[g].try_lock()
                        && unsafe { play.step(g, &mut turn, more) }
                    {
                        moved.fetch_add(1, Relaxed);
                        continue;
                    }
                    if !more && play.graphs.iter().all(|g| g.try_lock().is_ok_and(|turn| turn.next == STAGES + 1)) {
                        return;
                    }
                    if idle.0 != moved.load(Relaxed) {
                        idle = (moved.load(Relaxed), Instant::now());
                    } else if idle.1.elapsed() > Duration::from_secs(15) {
                        wrong("a job waits that nobody will start".into());
                    }
                    std::hint::spin_loop();
                }
            });
        }
    });
    WAY.store(UNSAID, Ordering::Release);
    let rounds = play.graphs.iter_mut().map(|g| g.get_mut().unwrap().rounds).sum();
    // The pool has every node, once.
    let mut free = unsafe { free_nodes(pool) };
    free.sort_unstable();
    assert_eq!(unsafe { (*pool).live.load(Acquire) }, 0);
    assert!(free.iter().copied().eq(0..capacity as u32), "{} of {capacity} nodes are free", free.len());
    println!(
        "way {way}, {threads} threads: {rounds} rounds of {STAGES} stages in {:.1} s, {} jobs, {} launches",
        from.elapsed().as_secs_f64(),
        moved.into_inner(),
        play.launches.load(Relaxed)
    );
    PLAY.store(ptr::null_mut(), Ordering::Release);
    rounds
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn no_job_is_forgotten_when_both_ways_run_at_once() {
    let _alone = alone();
    // The title alone passes the test too.
    assert!(work(TITLE, 8, 4, Duration::from_secs(2)) > 100);
    assert!(work(OURS, 8, 4, Duration::from_secs(4)) > 100);
    assert!(work(EITHER_WAY, 8, 4, Duration::from_secs(8)) > 100);
    // More threads than processors: one stops in the middle of a call.
    assert!(work(EITHER_WAY, 24, 6, Duration::from_secs(8)) > 100);
}

unsafe extern "win64" fn no_ready(_job: *const Job, _chunk: i32, _out: *mut u8) -> u8 {
    1
}
unsafe extern "win64" fn no_launch(_out: *mut u8, _a: u32, _b: u32, _c: u32) {}
unsafe extern "win64" fn no_finish(_graph: *const Graph, _stage: u32, _out: *mut u8) {}

/// Chunks of eight entities that wait for some earlier stages, then those
/// stages' chunks done.
#[test]
#[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn times() {
    let _alone = alone();
    let image = image(&Calls { ready: no_ready, launch: no_launch, finish: no_finish, ..PLAYED });
    let mut random = Random(77);
    LAST.store(SLOTS as u32 - 1, Relaxed);
    let mut land = Land::new(8 << 20);
    let pool = unsafe { make_pool(&mut land, 0x8000, 8, &mut random) };
    unsafe { ((image + POOL) as *mut *mut Pool).write(pool) };
    let mut graphs: Vec<Built> = (0..8).map(|_| unsafe { Built::new(&mut land, 0, STAGES, SLOTS, 8) }).collect();
    for built in &mut graphs {
        for s in 0..STAGES {
            unsafe {
                loop {
                    built.shuffle(s, &[8; 8], &[1], &mut random);
                    if built.kinds[s] == Kind::Same {
                        break;
                    }
                }
                built.order.add(s).write(s as u16);
                (*built.stages.add(s)).active.store(1, Relaxed);
            }
        }
    }
    struct Shared<'a>(&'a Built);
    unsafe impl Send for Shared<'_> {}
    for (threads, waits) in [(1, 0), (1, 1), (1, 6), (8, 0), (8, 1), (8, 6)] {
        let [title, ours] = [TITLE, OURS].map(|way| {
            WAY.store(way, Ordering::Release);
            let ready = Barrier::new(threads);
            let times: Vec<[f64; 2]> = std::thread::scope(|scope| {
                let all: Vec<_> = graphs[..threads]
                    .iter()
                    .map(|built| {
                        let (built, ready) = (Shared(built), &ready);
                        scope.spawn(move || {
                            let built = { built }.0;
                            let last = STAGES - 1;
                            let mut spent = [Vec::new(), Vec::new()];
                            ready.wait();
                            for _ in 0..3000 {
                                unsafe {
                                    for s in 0..last {
                                        for i in 0..SLOTS {
                                            (*built.slot(s, i)).holds.store(1, Relaxed);
                                            (*built.slot(s, i)).waiting.store(1, Relaxed);
                                        }
                                        (*built.stages.add(s)).active.store(u16::from(s < waits), Relaxed);
                                    }
                                    (*built.stages.add(last)).before = last as i16;
                                    let from = Instant::now();
                                    for c in 0..8 {
                                        call::<Register>(REGISTER)(built.graph(), last as u32, c, ptr::null_mut());
                                    }
                                    let middle = Instant::now();
                                    for s in 0..last {
                                        for c in 0..8 {
                                            let ids = (*built.chunks[s][c]).ids;
                                            call::<Notify>(NOTIFY)(built.graph(), s as u32, ids, 8);
                                        }
                                    }
                                    spent[0].push((middle - from).as_nanos() as f64 / 8.0);
                                    spent[1].push(middle.elapsed().as_nanos() as f64 / (8 * last) as f64);
                                }
                            }
                            spent.map(|mut times| {
                                times.sort_by(f64::total_cmp);
                                times[times.len() / 2]
                            })
                        })
                    })
                    .collect();
                all.into_iter().map(|t| t.join().unwrap()).collect()
            });
            [0, 1].map(|i| times.iter().map(|t| t[i]).sum::<f64>() / threads as f64)
        });
        WAY.store(UNSAID, Ordering::Release);
        println!(
            "8 entities that wait for {waits} of 6 stages, {threads} threads: registered: title {:.0} ns, ours {:.0} ns; \
             notified: title {:.0} ns, ours {:.0} ns",
            title[0], ours[0], title[1], ours[1]
        );
    }
}
