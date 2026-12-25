//! The title's own code against ours, on worlds made here. All that run the
//! title's need the original image (`CAIPI_PREFETCH_TEST_IMAGE`).

use std::arch::x86_64::{__m128, _mm_setzero_ps};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use super::*;
use crate::title_opt::{map_image_for_test, win32::*};

/// Where a copy of the image is mapped, runnable; never freed.
fn map() -> usize {
    let path = std::env::var_os("CAIPI_PREFETCH_TEST_IMAGE").expect("original image path");
    let raw = std::fs::read(path).expect("read original image");
    assert_eq!(blake3::hash(&raw).to_hex().as_str(), TITLE_IMAGE_BLAKE3);
    let (_, mapped) = map_image_for_test(&raw);
    unsafe {
        let at = VirtualAlloc(std::ptr::null(), mapped.len(), MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        assert!(!at.is_null());
        std::ptr::copy_nonoverlapping(mapped.as_ptr(), at.cast(), mapped.len());
        let mut was = 0;
        assert_ne!(VirtualProtect(at, mapped.len(), PAGE_EXECUTE_READWRITE, &mut was), 0);
        at as usize
    }
}

unsafe fn put<T>(at: usize, value: T) {
    unsafe { (at as *mut T).write_unaligned(value) }
}

/// Puts `function` in place of the title's at `at`.
unsafe fn stand_in(at: usize, function: usize) {
    unsafe {
        put(at, jump(function));
        FlushInstructionCache(GetCurrentProcess(), at as *const _, 14);
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, end: usize) -> usize {
        (self.next() >> 16) as usize % end
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

unsafe extern "win64" fn get(_align: usize, len: usize) -> *mut u8 {
    vec![0xabu8; len].leak().as_mut_ptr()
}
unsafe extern "win64" fn drop_it(_: *mut u8) {}
unsafe extern "win64" fn copy(to: *mut u8, from: *const u8, len: usize) -> *mut u8 {
    unsafe { std::ptr::copy(from, to, len) };
    to
}
unsafe extern "win64" fn odd(_kind: usize, number: u32) -> u32 {
    number % 3
}
unsafe extern "win64" fn no(_: u32) -> u8 {
    0
}
unsafe extern "win64" fn some(file: u32) -> u8 {
    (file % 5 == 0) as u8
}

const STREAMER_LEN: usize = 0x1_6a00;
const WORKER_LEN: usize = 0x2ca8;
const LISTS_N: usize = 503;
const FRAME_NOW: i32 = 70_000;
/// Files of the kinds with large records, in a world to time.
const FEW: usize = 1 << 17;

struct Shape {
    entries: usize,
    /// Files are below this.
    files: usize,
    /// Only what a held file nothing changed about looks like.
    plain: bool,
    /// The bits of each list apart from each other's.
    apart: bool,
}

/// A streamer as the title's code reads it, over one copy of the image.
struct World {
    base: usize,
    streamer: Vec<u64>,
    workers: Vec<Vec<u64>>,
    /// Each list's old and new entries.
    old: Vec<Vec<u8>>,
    _kept: Vec<Vec<u64>>,
}

impl World {
    fn new(base: usize, seed: u64, shape: &Shape, asked: usize) -> World {
        let mut random = Random(seed | 1);
        let mut kept: Vec<Vec<u64>> = Vec::new();
        let mut room = |bytes: usize| {
            kept.push(vec![0u64; bytes.div_ceil(8) + 2]);
            kept.last_mut().unwrap().as_mut_ptr() as usize
        };
        let mut streamer = vec![0u64; STREAMER_LEN / 8];
        let ctx = streamer.as_mut_ptr() as usize;
        let turn = random.below(2);
        unsafe {
            put(ctx, 3u32);
            put(ctx + 0x14, turn as u32);
            put(ctx + 0x1_6700, if random.one_in(2) { 0xffffu16 } else { random.below(6) as u16 });
            put(ctx + 0x1_68e0, asked);
            put(base + 0x0764_aa00, FRAME_NOW);
            put(base + 0x0764_b240, ctx);

            // The kinds, by the function that says whether a file is in use:
            // two by marks, one by record, one by object, one unknown here.
            let table = room(256 * 8);
            put(base + 0x0abc_d210, table);
            let mut firsts = [0u32; 5];
            for (kind, first) in firsts.iter_mut().enumerate() {
                let (at, methods) = (room(0x100), room(0xb0));
                put(table + kind * 8, at);
                put(at, methods);
                *first = if shape.plain { 0 } else { 1 + random.below(shape.files) as u32 };
                put(at + 8, *first);
                put(at + 0xc, random.next() as u32);
                // Any number of 22 bits may come out of a file and a first.
                let most = match (shape.plain, kind) {
                    (true, 0 | 1) => shape.files,
                    (true, _) => FEW,
                    _ => 0x40_0000,
                };
                match kind {
                    0 | 1 => {
                        put(methods + 0x98, base + 0x04f8_3000);
                        let marks = room(most * 2 + 16) + 16;
                        for i in 0..most / 4 {
                            // Mostly in use.
                            let bits = if shape.plain {
                                (random.next() | 0x0011_0011_0011_0011) & !0x0080_0080_0080_0080
                            } else {
                                random.next() & random.next()
                            };
                            put(marks + i * 8, bits);
                        }
                        put(at + 0xe0, marks);
                    }
                    2 => {
                        put(methods + 0x98, base + 0x055a_b360);
                        let stride = if shape.plain { 0xb0usize } else { 1 };
                        let records = room(most * stride + 0x400) + 0x200;
                        for i in 0..most {
                            put(records + i * stride + 0x29, if shape.plain { 1u8 } else { random.next() as u8 });
                        }
                        put(records - stride + 0x29, random.next() as u8);
                        put(at + 0x70, records);
                        put(at + 0x88, stride);
                    }
                    3 => {
                        put(methods + 0x98, base + 0x0540_60b0);
                        let map = room(most / 8 + 16);
                        let stride = if shape.plain { 0x60usize } else { 4 };
                        let objects = room(most * stride + 64);
                        for i in 0..most / 8 {
                            put(map + i, 0xffu8);
                        }
                        for i in 0..most {
                            put(objects + i * stride + 8, if shape.plain { 1 } else { random.below(2) as u32 });
                        }
                        put(at + 0x60, map);
                        put(at + 0x38, objects);
                        put(at + 0x40, stride as u32);
                    }
                    _ => put(methods + 0x98, odd as *const () as usize),
                }
            }

            // Files of the third state that are left as they are.
            let still = room(shape.files / 8 + 64);
            for i in 0..if shape.plain { 0 } else { shape.files / 8 } {
                put(still + i, 0xffu8);
            }
            put(ctx + 0x1_6850, still);

            // The bits of a list go to the number of no file, 0x824a4e.
            let far = if shape.apart { shape.files / LISTS_N / 8 + 8 } else { 0x82_4a4e / 8 + 8 };
            let shared = room(far);
            let mut fill = |at: usize| {
                for i in 0..far / 8 {
                    put(at + i * 8, random.next() & random.next() & random.next() & random.next());
                }
            };
            fill(shared);
            let apart: Vec<usize> = (0..if shape.apart { LISTS_N } else { 0 }).map(|_| room(far)).collect();
            apart.iter().for_each(|&at| fill(at));

            let mut old = Vec::new();
            for list in 0..LISTS_N {
                let head = ctx + 0x20 + list * 0xa0;
                let count = match shape.plain {
                    true => shape.entries / LISTS_N + random.below(3),
                    false => [0, 1, 2, 5, 9, 70][random.below(6)],
                };
                let mut entries = vec![0u8; count * 28 + 32];
                for i in 0..count {
                    Self::entry(&mut random, entries.as_mut_ptr() as usize + i * 28, list, shape, &firsts);
                }
                // Room for all in the new one, or not.
                let space = if shape.plain || !random.one_in(3) { count + 3 } else { random.below(count + 1) };
                let new = room(space * 28 + 32);
                put(head + turn * 16, count as u32);
                put(head + turn * 16 + 4, count as u32);
                put(head + turn * 16 + 8, entries.as_ptr() as usize);
                put(head + (1 - turn) * 16, space as u32);
                put(head + (1 - turn) * 16 + 4, 77u32);
                put(head + (1 - turn) * 16 + 8, new);
                put(head + 0x38, apart.get(list).copied().unwrap_or(shared));
                old.push(entries);
            }
            World { base, streamer, workers: Vec::new(), old, _kept: kept }
        }
    }

    unsafe fn entry(random: &mut Random, at: usize, list: usize, shape: &Shape, firsts: &[u32; 5]) {
        unsafe {
            let of = if shape.plain { [0, 0, 0, 1, 1, 2, 2, 3][random.below(8)] } else { random.below(5) };
            let files = if shape.plain && of > 1 { FEW } else { shape.files };
            let mut file = (random.below(files / LISTS_N - 1) * LISTS_N + list) as u32;
            if shape.plain {
                put(at, file);
                put(at + 8, -1i32);
                put(at + 0x10, random.next() as u32);
                put(at + 0x16, of as u8);
                put(at + 0x17, random.below(6) as u8);
                put(at + 0x18, 0u8);
                put(at + 0x1a, 5u16 << 5 | random.below(7) as u16);
                return;
            }
            let state = [5, 5, 5, 5, 5, 5, 4, 3, 7, 15][random.below(10)];
            if state != 3 {
                if random.one_in(12) {
                    file = 0x0fff_ffff;
                } else if of == 2 && random.one_in(4) {
                    // The number that is none to its kind: it reads the
                    // record before the first (the others would fault).
                    file = firsts[of].wrapping_sub(1) & 0x0fff_ffff;
                }
                file |= (random.next() as u32) << 28;
            }
            if of != 2 && file.wrapping_sub(firsts[of]) & 0x3f_ffff == 0x3f_ffff {
                file ^= 503 * 32;
            }
            put(at, file);
            put(at + 4, random.next() as u32);
            let until = match random.below(4) {
                0 => -1,
                1 => FRAME_NOW + random.below(12) as i32 - 5,
                2 => random.next() as i32,
                _ => [i32::MAX, i32::MIN, 0, FRAME_NOW.wrapping_add(i32::MAX)][random.below(4)],
            };
            put(at + 8, until);
            let sometimes = |random: &mut Random| if random.one_in(8) { random.next() as u16 } else { 0 };
            // (One of the third state is looked at no further with a user.)
            put(at + 0xc, if state == 3 { 1 } else { sometimes(random) });
            put(at + 0xe, sometimes(random));
            put(at + 0x10, random.next() as u32);
            put(at + 0x14, sometimes(random));
            put(at + 0x16, of as u8);
            put(at + 0x17, random.below(6) as u8);
            // With 0x20 a file not in use is left as it is.
            put(at + 0x18, random.next() as u8 | 0x20);
            put(at + 0x19, if random.one_in(6) { random.next() as u8 } else { (random.next() & 0x0e) as u8 });
            let low = if random.one_in(6) { 0xd } else { random.below(32) as u16 };
            put(at + 0x1a, state << 5 | low | (random.next() as u16 & 0xfe00));
        }
    }

    fn at(&self) -> usize {
        self.streamer.as_ptr() as usize
    }

    /// Runs 0x9d93f0 on `threads` threads, each with sums of its own.
    fn run(&mut self, threads: usize) {
        self.workers = (0..threads).map(|t| vec![t as u64 * 1000; WORKER_LEN / 8]).collect();
        let (all, streamer) = (self.base + 0x009d_93f0, self.at());
        for worker in &mut self.workers {
            // No room in the lists of what is to be done.
            for at in [0x10, 0x20, 0x30, 0x48] {
                unsafe { put(worker.as_mut_ptr() as usize + at, 0u64) };
            }
        }
        std::thread::scope(|scope| {
            for worker in &mut self.workers {
                let worker = worker.as_mut_ptr() as usize;
                scope.spawn(move || unsafe {
                    let all: unsafe extern "win64" fn(usize, usize) = std::mem::transmute(all);
                    all(streamer, worker);
                });
            }
        });
    }

    /// The next frame: the new entries are the old ones.
    fn turn(&mut self) {
        unsafe {
            let turn: u32 = std::ptr::read_volatile((self.at() + 0x14) as *const u32);
            put(self.at() + 0x14, turn ^ 1);
            put(self.at() + 0x1_68e8, 0u32);
        }
    }

    /// All that a run leaves: each list's count and entries, old and new, the
    /// sums of all workers, and the streamer's own words.
    fn left(&self) -> (Vec<(u32, u32, Vec<u8>)>, Vec<u64>, [u32; 3]) {
        unsafe {
            let read = |at: usize| std::ptr::read_volatile(at as *const u32);
            let mut lists = Vec::new();
            for list in 0..LISTS_N {
                for array in 0..2 {
                    let head = self.at() + 0x20 + list * 0xa0 + array * 16;
                    let first = std::ptr::read_volatile((head + 8) as *const usize);
                    let count = read(head + 4) as usize;
                    let entries = std::slice::from_raw_parts(first as *const u8, count * 28).to_vec();
                    lists.push((read(head), count as u32, entries));
                }
            }
            let sums = (0..WORKER_LEN / 8)
                .map(|i| self.workers.iter().fold(0u64, |sum, w| sum.wrapping_add(w[i])))
                .collect();
            (lists, sums, [read(self.at() + 0x1_6914), read(self.at() + 0x1_6918), read(self.at() + 0x1_6988)])
        }
    }
}

/// An image whose memory functions and thread marks are ours.
fn image() -> usize {
    let base = map();
    unsafe {
        stand_in(base + 0x04d9_c140, get as *const () as usize);
        stand_in(base + 0x04d9_c130, drop_it as *const () as usize);
        stand_in(base + 0x05f4_0560, copy as *const () as usize);
        stand_in(base + 0x055a_e0a0, no as *const () as usize);
        stand_in(base + 0x055a_e050, no as *const () as usize);
    }
    base
}

/// What the title's code goes by in the tests.
static FLAG: AtomicU8 = AtomicU8::new(0);

fn flag() -> usize {
    FLAG.as_ptr() as usize
}

fn switch(on: bool) {
    FLAG.store(on.into(), Ordering::SeqCst);
}

/// One test with an image at a time: the items know one image, as in the
/// game, and `requests` finds the title's globals by it, while each test has
/// an image and a world of its own.
fn alone() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(PoisonError::into_inner)
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn requests_leave_what_the_title_leaves() {
    let _alone = alone();
    let (theirs, ours) = (image(), image());
    unsafe { requests::install(ours, flag()) }.unwrap();
    let mut entries = 0;
    let dead = Shape { entries: 0, files: 1 << 21, plain: false, apart: false };
    for seed in 1..=120u64 {
        let asked = |base: usize| match seed % 4 {
            0 => 0,
            1 => some as *const () as usize,
            _ => base + 0x0229_48f0,
        };
        let mut title = World::new(theirs, seed * 0x9e37_79b9, &dead, asked(theirs));
        title.run(1);
        for (threads, on) in [(1, true), (3, true), (1, false)] {
            // (The items go by one place for the image.)
            let mut world = World::new(ours, seed * 0x9e37_79b9, &dead, asked(ours));
            switch(on);
            world.run(threads);
            switch(false);
            let (a, b) = (title.left(), world.left());
            for (i, (a, b)) in a.0.iter().zip(&b.0).enumerate() {
                assert!(a == b, "seed {seed}, {threads} threads, on {on}: list {} array {}", i / 2, i % 2);
            }
            // The workers' blocks start apart from each other.
            let start = |i: usize| match i * 8 {
                0x10 | 0x20 | 0x30 | 0x48 => 0,
                _ => (0..threads as u64).map(|t| t * 1000).sum::<u64>(),
            };
            for (i, (a, b)) in a.1.iter().zip(&b.1).enumerate() {
                assert_eq!(*a, b.wrapping_sub(start(i)), "seed {seed}, {threads} threads, on {on}: sum at {:#x}", i * 8);
            }
            assert_eq!(a.2, b.2, "seed {seed}");
        }
        entries += title.old.iter().map(|o| o.len() / 28).sum::<usize>();
    }
    println!("{entries} entries");
}

#[test]
#[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn times_of_requests() {
    let _alone = alone();
    let base = image();
    unsafe { requests::install(base, flag()) }.unwrap();
    // The card's and the drawing's memory goes through the caches between
    // two frames.
    let mut flood = vec![1u64; (96 << 20) / 8];
    for entries in [3500, 7000, 20_000] {
        for threads in [1, 4, 8] {
            let shape = Shape { entries, files: 1 << 22, plain: true, apart: true };
            let mut world = World::new(base, 0xbead, &shape, base + 0x0229_48f0);
            let (mut off, mut on) = (Vec::new(), Vec::new());
            for round in 0..60 {
                for i in (0..flood.len()).step_by(8) {
                    flood[i] = flood[i].wrapping_add(round);
                }
                let now = round % 2 == 1;
                switch(now);
                let took = world.timed(threads);
                if round >= 4 {
                    if now { on.push(took) } else { off.push(took) }
                }
                world.turn();
            }
            switch(false);
            let mid = |v: &mut Vec<f64>| {
                v.sort_by(f64::total_cmp);
                v[v.len() / 2]
            };
            let (off, on) = (mid(&mut off), mid(&mut on));
            println!(
                "{entries} files, {threads} threads: title {off:.0} us, ours {on:.0} us of all threads ({:+.0} %)",
                (on / off - 1.0) * 100.0
            );
        }
    }
    std::hint::black_box(&flood);
}

impl World {
    /// As [`Self::run`], on threads that start together: the sum of what each
    /// took, in microseconds.
    fn timed(&mut self, threads: usize) -> f64 {
        self.workers = (0..threads).map(|_| vec![0; WORKER_LEN / 8]).collect();
        let (all, streamer) = (self.base + 0x009d_93f0, self.at());
        let ready = AtomicU32::new(0);
        std::thread::scope(|scope| {
            let running: Vec<_> = self
                .workers
                .iter_mut()
                .map(|worker| {
                    let (worker, ready) = (worker.as_mut_ptr() as usize, &ready);
                    scope.spawn(move || unsafe {
                        let all: unsafe extern "win64" fn(usize, usize) = std::mem::transmute(all);
                        ready.fetch_add(1, Ordering::SeqCst);
                        while ready.load(Ordering::SeqCst) < threads as u32 {
                            std::hint::spin_loop();
                        }
                        let from = Instant::now();
                        all(streamer, worker);
                        from.elapsed().as_nanos() as f64 / 1e3
                    })
                })
                .collect();
            running.into_iter().map(|t| t.join().unwrap()).sum()
        })
    }
}

#[test]
fn items_are_left_out_by_name() {
    assert_eq!(left_out(None), (vec![], vec![]));
    assert_eq!(left_out(Some(" Requests,, nothing ")), (vec!["requests".to_owned()], vec!["nothing".to_owned()]));
}

/// A job of 0x4834530 as the title makes it: boxes and meshes that hide
/// things, and the view they go to.
struct Occluders {
    job: Vec<u64>,
    view: usize,
    _kept: Vec<Vec<__m128>>,
}

/// What a world of [`Occluders`] has.
struct Many {
    boxes: usize,
    meshes: usize,
    /// Strange numbers in one of this many corners, 0 for none.
    strange: usize,
    /// How far things are, least and most.
    far: (f32, f32),
    /// Which checks small ones get, 8 for any.
    checks: u32,
    /// All for the way of what an edge may cut, or as they lie.
    all_cut: bool,
}

impl Occluders {
    fn new(seed: u64, many: &Many) -> Occluders {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut kept: Vec<Vec<__m128>> = Vec::new();
        let mut room = |bytes: usize| {
            kept.push(vec![unsafe { _mm_setzero_ps() }; bytes.div_ceil(16) + 2]);
            kept.last_mut().unwrap().as_mut_ptr() as usize
        };
        fn unit(random: &mut Random) -> f32 {
            random.below(1 << 20) as f32 / (1 << 20) as f32
        }
        fn between(random: &mut Random, (from, to): (f32, f32)) -> f32 {
            from + (to - from) * unit(random)
        }
        let strange = |random: &mut Random, v: f32| {
            if many.strange == 0 || !random.one_in(many.strange) {
                return v;
            }
            let odd = [
                f32::NAN,
                f32::INFINITY,
                f32::NEG_INFINITY,
                0.0,
                -0.0,
                f32::from_bits(1),
                f32::from_bits(0x807f_ffff),
                f32::MAX,
                f32::MIN_POSITIVE,
                1e30,
                -1e-30,
            ];
            odd[random.below(odd.len())]
        };
        let view = room(0x2_6a00);
        let (settings, counter) = (room(0x90), room(16));
        let mut job = vec![0u64; 0x14];
        unsafe {
            // As much picture as a lens of 60 degrees gives: x and y by w.
            let f = 100.0f32;
            let matrix = [[f, 0.0, 0.0, 0.0], [0.0, f, 0.0, 0.0], [64.0, 36.0, 1.0, 1.0], [0.0, 0.0, -0.05, 0.0f32]];
            put(settings, matrix);
            put(settings + 0x6c, [1.0f32, 0.01, 300.0][random.below(3)]);
            put(view + 0xf0, between(&mut random, (0.0, 0.1)));
            put(view + 0xf4, if many.checks == 8 { random.below(8) as u32 } else { many.checks });
            let moved = if random.one_in(2) { [0.0f32; 4] } else { [0.25, -0.5, 0.001, 0.0] };
            put(view + 0x2_6910, moved);
            put(counter, 5u64);
            for (list, count, len) in [(0x11, many.boxes, 0x50), (0x12, many.meshes, 0x40)] {
                let (head, cut, entries) = (room(0x20), room(count), room(count * len));
                put(head, cut);
                put(head + 8, entries);
                put(head + 0x10, count as u32);
                job[list] = head as u64;
                for i in 0..count {
                    let entry = entries + i * len;
                    let z = between(&mut random, many.far);
                    let at = [between(&mut random, (-0.75, 0.75)) * z, between(&mut random, (-0.45, 0.45)) * z, z];
                    let size = between(&mut random, (0.1, 6.0));
                    // Whether the edge of the view may cut it.
                    let out = |v: f32, half: f32| v.abs() + size > half * z;
                    let edge = out(at[0], 0.63) || out(at[1], 0.35) || z < size + 0.1;
                    put(cut + i, u8::from(many.all_cut || if many.strange != 0 { random.one_in(2) } else { edge }));
                    if len == 0x50 {
                        // The least and the most along three axes.
                        let turn = between(&mut random, (0.0, 1.5));
                        let axes = [[turn.cos(), 0.0, turn.sin()], [0.0, 1.0, 0.0], [-turn.sin(), 0.0, turn.cos()]];
                        for (k, axis) in axes.iter().enumerate() {
                            let along: f32 = (0..3).map(|j| axis[j] * at[j]).sum();
                            let half = size * between(&mut random, (0.1, 1.0));
                            put(entry + k * 4, strange(&mut random, along - half));
                            put(entry + 0x10 + k * 4, strange(&mut random, along + half));
                            put(entry + 0x20 + k * 16, *axis);
                        }
                        continue;
                    }
                    // A ball of so many rings, or a cloud of triangles.
                    let (around, up) = (3 + random.below(12), 2 + random.below(9));
                    let corners = (around * up).min(256);
                    let triangles = (around * (up - 1) * 2).min(if many.strange != 0 { 700 } else { 300 });
                    let first = room(corners * 12 + triangles * 3 + 16);
                    for k in 0..corners {
                        let (a, b) = ((k % around) as f32 / around as f32 * 6.283, (k / around) as f32 / (up - 1) as f32 * 3.14);
                        let way = [a.cos() * b.sin(), b.cos(), a.sin() * b.sin()];
                        for (j, way) in way.iter().enumerate() {
                            put(first + k * 12 + j * 4, strange(&mut random, at[j] + way * size));
                        }
                    }
                    let bytes = first + corners * 12;
                    let cloud = random.one_in(5);
                    for k in 0..triangles {
                        let (ring, step) = (k / 2 / around, k / 2 % around);
                        let (a, b) = (ring * around + step, ring * around + (step + 1) % around);
                        let mut three = if k % 2 == 0 { [a, b, a + around] } else { [b, b + around, a + around] };
                        if cloud {
                            three = [0; 3].map(|_| random.below(corners));
                        }
                        put(bytes + k * 3, three.map(|c| (c % corners) as u8));
                    }
                    put(entry + 0x28, first);
                    put(entry + 0x30, (corners * 12) as u16);
                    put(entry + 0x32, triangles as u16 | if random.one_in(2) { 0x8000 } else { 0 });
                }
            }
        }
        job[0xf] = counter as u64;
        job[0x10] = view as u64;
        job[0x13] = settings as u64;
        Occluders { job, view, _kept: kept }
    }

    fn run(&self, base: usize) {
        unsafe {
            let all: unsafe extern "win64" fn(*const u64) -> u8 = std::mem::transmute(base + 0x0483_4530);
            all(self.job.as_ptr());
        }
    }

    fn word(&self, at: usize) -> i32 {
        unsafe { std::ptr::read_volatile((self.view + at) as *const i32) }
    }

    /// The triangles as numbers (one for all that are none) and each tile's
    /// lists.
    fn left(&self) -> (Vec<[u32; 16]>, Vec<(Vec<u16>, Vec<u16>)>) {
        let count = self.word(0xf8) as usize;
        let numbers = |i: usize| unsafe {
            std::ptr::read((self.view + 0xa900 + i * 64) as *const [f32; 16]).map(|v| if v.is_nan() { 0x7fc0_0000 } else { v.to_bits() })
        };
        let lists = (0..12).map(|tile| {
            let at = |i: i32| unsafe { std::ptr::read((self.view + 0xfc + tile * 0xe00 + i as usize * 2) as *const u16) };
            ((0..self.word(tile * 4)).map(at).collect(), (self.word(0x30 + tile * 4) + 1..0x700).map(at).collect())
        });
        ((0..count).map(numbers).collect(), lists.collect())
    }
}

unsafe extern "win64" fn fill(to: *mut u8, byte: i32, len: usize) -> *mut u8 {
    unsafe { std::ptr::write_bytes(to, byte as u8, len) };
    to
}

fn image_of_occluders() -> usize {
    let base = image();
    unsafe { stand_in(base + 0x05f4_0580, fill as *const () as usize) };
    base
}

/// The processor's rules for floats, for the calling thread.
fn rules(word: u32) {
    unsafe { std::arch::asm!("ldmxcsr [{}]", in(reg) &word, options(nostack, readonly)) };
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn cut_leaves_what_the_title_leaves() {
    let _alone = alone();
    let (theirs, ours) = (image_of_occluders(), image_of_occluders());
    unsafe { cut::install(ours, flag()) }.unwrap();
    let (mut triangles, mut full, mut strange, mut small, mut large) = (0, 0, 0, 0, 0);
    for seed in 0..3000u64 {
        let mut random = Random(seed * 77 + 1);
        let many = Many {
            boxes: [0, 1, 5, 40][random.below(4)],
            meshes: [0, 1, 6, 30, 90][random.below(5)],
            strange: [0, 0, 0, 40, 400][random.below(5)],
            far: [(0.5, 20.0), (3.0, 60.0), (30.0, 400.0)][random.below(3)],
            checks: 8,
            all_cut: seed % 3 == 0,
        };
        let (title, mine, off) = (Occluders::new(seed, &many), Occluders::new(seed, &many), Occluders::new(seed, &many));
        // As a thread starts, and with the smallest numbers taken for 0.
        rules([0x1f80, 0x9fc0][seed as usize % 2]);
        title.run(theirs);
        off.run(ours);
        switch(true);
        mine.run(ours);
        switch(false);
        rules(0x1f80);
        let expected = title.left();
        assert!(expected == off.left(), "seed {seed}: off");
        let found = mine.left();
        assert_eq!(expected.0.len(), found.0.len(), "seed {seed}: triangles");
        for (i, (a, b)) in expected.0.iter().zip(&found.0).enumerate() {
            assert_eq!(a, b, "seed {seed}: triangle {i}");
        }
        for (i, (a, b)) in expected.1.iter().zip(&found.1).enumerate() {
            assert_eq!(a, b, "seed {seed}: tile {i}");
        }
        triangles += found.0.len();
        full += usize::from(found.0.len() >= 0x700);
        strange += usize::from(found.0.iter().flatten().any(|v| *v == 0x7fc0_0000));
        large += expected.1.iter().map(|t| t.0.len()).sum::<usize>();
        small += expected.1.iter().map(|t| t.1.len()).sum::<usize>();
    }
    println!("{triangles} triangles, {large} places of large ones, {small} of small; {full} views full, {strange} with no numbers");
    assert!(triangles > 100_000 && full > 20 && strange > 20 && small > 10_000 && large > 10_000);
}

#[test]
#[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn times_of_cut() {
    let _alone = alone();
    let base = image_of_occluders();
    unsafe { cut::install(base, flag()) }.unwrap();
    let mut flood = vec![1u64; (96 << 20) / 8];
    for (name, boxes, meshes, far) in [
        ("boxes near", 60, 0, (3.0, 40.0)),
        ("boxes far", 60, 0, (40.0, 300.0)),
        ("meshes near", 0, 25, (3.0, 40.0)),
        ("meshes far", 0, 25, (40.0, 300.0)),
        ("both", 30, 12, (3.0, 150.0)),
    ] {
        let many = Many { boxes, meshes, strange: 0, far, checks: 7, all_cut: true };
        let worlds: Vec<Occluders> = (0..8).map(|seed| Occluders::new(seed + 1, &many)).collect();
        for cold in [false, true] {
            let mut times = [Vec::new(), Vec::new()];
            for round in 0..if cold { 40 } else { 400 } {
                for (on, times) in times.iter_mut().enumerate() {
                    if cold {
                        for i in (0..flood.len()).step_by(8) {
                            flood[i] = flood[i].wrapping_add(round);
                        }
                    }
                    switch(on == 1);
                    let start = Instant::now();
                    for world in &worlds {
                        world.run(base);
                    }
                    times.push(start.elapsed().as_nanos() as f64 / 1e3 / worlds.len() as f64);
                }
            }
            switch(false);
            let [title, ours] = times.map(|mut t| {
                t.sort_by(f64::total_cmp);
                t[t.len() / 2]
            });
            let kept: i32 = worlds.iter().map(|w| w.word(0xf8)).sum::<i32>() / worlds.len() as i32;
            println!(
                "{name}{}: {kept} triangles kept a job; title {title:.1} us, ours {ours:.1} us ({:+.0} %)",
                if cold { ", cold" } else { "" },
                (ours / title - 1.0) * 100.0
            );
        }
    }
}

thread_local! {
    /// The triangles [`met`] was asked about.
    static ASKED: RefCell<Vec<(u32, [u32; 4])>> = const { RefCell::new(Vec::new()) };
}

/// Stands for what a ray does with a triangle: some are met, nearer than all
/// before.
unsafe extern "win64" fn met(
    first: usize,
    hit: *mut f32,
    third: usize,
    triangle: u32,
    fifth: usize,
    sixth: *const [u32; 4],
    seventh: usize,
) -> u8 {
    assert_eq!([first, third, fifth, seventh], [11, 13, 15, 17]);
    unsafe {
        ASKED.with_borrow_mut(|asked| asked.push((triangle, *sixth)));
        if triangle % 7 == 3 {
            *hit.add(9) *= 0.8;
            return 1 << (triangle % 5);
        }
    }
    0
}

/// A tree of boxes as the title has it, over boxes of 16-bit numbers.
struct Tree {
    nodes: Vec<u128>,
    /// Where the first is, in bytes.
    from: usize,
}

impl Tree {
    fn new(random: &mut Random, leaves: usize, from: usize) -> Tree {
        let mut boxes: Vec<[i16; 6]> = (0..leaves)
            .map(|_| {
                let at: [i32; 3] = std::array::from_fn(|_| random.below(60_000) as i32 - 30_000);
                let size: [i32; 3] = std::array::from_fn(|_| random.below(2_500) as i32);
                std::array::from_fn(|i| if i < 3 { at[i] - size[i] } else { at[i - 3] + size[i - 3] } as i16)
            })
            .collect();
        let mut nodes = Vec::new();
        let mut triangles = 0;
        Self::under(random, &mut nodes, &mut boxes, 0, &mut triangles);
        let mut room = vec![0u128; nodes.len() + 2];
        unsafe {
            std::ptr::copy_nonoverlapping(nodes.as_ptr().cast::<u8>(), room.as_mut_ptr().cast::<u8>().add(from), nodes.len() * 16);
        }
        Tree { nodes: room, from }
    }

    fn under(random: &mut Random, nodes: &mut Vec<[u16; 8]>, boxes: &mut [[i16; 6]], axis: usize, triangles: &mut u16) {
        let me = nodes.len();
        let around: [i16; 6] = std::array::from_fn(|i| {
            let all = boxes.iter().map(|b| b[i]);
            if i < 3 { all.min().unwrap() } else { all.max().unwrap() }
        });
        let around = around.map(|v| v as u16);
        let [a, b, c, d, e, f] = around;
        nodes.push([a, b, c, d, e, f, 0, 0]);
        if boxes.len() == 1 {
            let count = 1 + random.below(3) as u16;
            nodes[me][6] = *triangles;
            nodes[me][7] = count | (random.next() as u16 & 0xff00);
            *triangles += count;
            return;
        }
        boxes.sort_by_key(|b| b[axis]);
        let (one, other) = boxes.split_at_mut(boxes.len() / 2);
        Self::under(random, nodes, one, (axis + 1) % 3, triangles);
        Self::under(random, nodes, other, (axis + 1) % 3, triangles);
        nodes[me][6] = (nodes.len() - me) as u16;
    }

    fn first(&self) -> usize {
        self.nodes.as_ptr() as usize + self.from
    }
}

/// A ray and what is asked about it, as the title's structures.
#[repr(C, align(16))]
#[derive(Clone)]
struct Cast {
    ray: [u32; 28],
    hit: [f32; 12],
    query: [u64; 9],
}

impl Cast {
    fn new(random: &mut Random, strange: bool) -> Box<Cast> {
        let mut any = |least: f32, most: f32| {
            if strange && random.one_in(9) {
                return [0.0, -0.0, f32::NAN, f32::INFINITY, f32::from_bits(3), -1e-39, f32::MAX][random.below(7)];
            }
            least + (most - least) * (random.below(1 << 20) as f32 / (1 << 20) as f32)
        };
        let scale: [f32; 4] = std::array::from_fn(|_| any(0.0009, 0.0011));
        let moved: [f32; 4] = std::array::from_fn(|_| any(-1.0, 1.0));
        let start: [f32; 4] = std::array::from_fn(|_| any(-70.0, 70.0));
        let to: [f32; 4] = std::array::from_fn(|_| any(-70.0, 70.0));
        let grown: [f32; 4] = std::array::from_fn(|_| any(0.0, 0.5));
        let far = any(0.2, 1.5);
        let mut way: [f32; 4] = std::array::from_fn(|i| to[i] - start[i]);
        if random.one_in(4) {
            way[random.below(3)] = [0.0, -0.0][random.below(2)];
        }
        let mut cast = Box::new(Cast { ray: [0; 28], hit: [7.0; 12], query: [0; 9] });
        for (i, four) in [[far; 4], scale, moved, start, way, grown].iter().enumerate() {
            for (j, v) in four.iter().enumerate() {
                cast.ray[4 + i * 4 + j] = v.to_bits();
            }
        }
        cast.hit[9] = far;
        cast.query = [11, 0, 13, 15, 17, 0, random.next(), random.next(), 0];
        cast
    }

    fn run(&mut self, base: usize, first: usize) {
        self.query[1] = self.hit.as_mut_ptr() as u64;
        let query = self.query.as_mut_ptr() as u64;
        self.ray[0] = query as u32;
        self.ray[1] = (query >> 32) as u32;
        unsafe {
            let walk: unsafe extern "win64" fn(usize, *mut u32) = std::mem::transmute(base + 0x04fe_bc20);
            walk(first, self.ray.as_mut_ptr());
        }
    }

    fn left(&self) -> (u32, u32, u64) {
        (self.ray[4], self.hit[9].to_bits(), self.query[8])
    }
}

fn image_of_rays() -> usize {
    let base = image();
    unsafe { stand_in(base + 0x04fe_c260, met as *const () as usize) };
    base
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn rays_meet_what_the_titles_do_in_its_order() {
    let _alone = alone();
    let (theirs, ours) = (image_of_rays(), image_of_rays());
    unsafe { rays::install(ours, flag()) }.unwrap();
    let asked = || ASKED.with_borrow_mut(std::mem::take);
    let (mut met, mut none) = (0, 0);
    for seed in 1..=400u64 {
        let mut random = Random(seed * 0x9e37_79b9);
        let leaves = [1, 2, 3, 20, 300, 4000][random.below(6)];
        let from = [0, 0, 0, 2, 6, 8, 10, 14][random.below(8)];
        let tree = Tree::new(&mut random, leaves, from);
        for _ in 0..200 {
            let strange = random.one_in(3);
            let title = Cast::new(&mut random, strange);
            let (mut title, mut off, mut on) = (title.clone(), title.clone(), title);
            rules([0x1f80, 0x9fc0][seed as usize % 2]);
            title.run(theirs, tree.first());
            let expected = asked();
            off.run(ours, tree.first());
            let left_off = asked();
            switch(true);
            on.run(ours, tree.first());
            on.run(ours, 0);
            switch(false);
            rules(0x1f80);
            let found = asked();
            assert!(expected == left_off, "seed {seed}: off");
            assert!(expected == found, "seed {seed}: {} triangles, ours {}", expected.len(), found.len());
            assert_eq!(title.left(), off.left(), "seed {seed}: off");
            assert_eq!(title.left(), on.left(), "seed {seed}");
            met += found.len();
            none += usize::from(found.is_empty());
        }
    }
    println!("{met} triangles asked about, {none} rays of 80000 met none");
    assert!(met > 100_000 && none > 1_000);
}

#[test]
#[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn times_of_rays() {
    let _alone = alone();
    let base = image_of_rays();
    unsafe { rays::install(base, flag()) }.unwrap();
    for (leaves, trees) in [(30, 1), (400, 1), (4000, 1), (400, 60)] {
        let mut random = Random(0xbead);
        let forest: Vec<Tree> = (0..trees).map(|_| Tree::new(&mut random, leaves, 0)).collect();
        let casts: Vec<Box<Cast>> = (0..240).map(|_| Cast::new(&mut random, false)).collect();
        let mut times = [Vec::new(), Vec::new()];
        let mut asked = 0;
        for _ in 0..300 {
            for (on, times) in times.iter_mut().enumerate() {
                switch(on == 1);
                let mut casts = casts.clone();
                let start = Instant::now();
                for (i, cast) in casts.iter_mut().enumerate() {
                    cast.run(base, forest[i % trees].first());
                }
                times.push(start.elapsed().as_nanos() as f64 / casts.len() as f64);
                asked = ASKED.with_borrow_mut(|asked| std::mem::replace(asked, Vec::with_capacity(1 << 16)).len());
            }
        }
        switch(false);
        let [title, ours] = times.map(|mut t| {
            t.sort_by(f64::total_cmp);
            t[t.len() / 2]
        });
        println!(
            "{leaves} leaves, {trees} trees: {:.1} triangles a ray; title {title:.0} ns, ours {ours:.0} ns a ray ({:+.0} %)",
            asked as f64 / casts.len() as f64,
            (ours / title - 1.0) * 100.0
        );
    }
}
