//! The title's function and ours over the same lists, in the same memory put
//! back in between: all of that memory is compared, the queues, and what the
//! title's functions called from there were given, in order.
//!
//! In the image the first and the second walk, the box in the world, the part
//! and the proxy of an object, the test of what is held and the common ranks
//! are the title's own. What those ask of the rest of the title is stood in
//! for: a function that notes its arguments and answers by them.

use std::sync::Mutex;

use super::super::retail::{self, Memory, Random, stand_in};
use super::*;

/// What stood in for the title's functions was called with.
static CALLS: Mutex<Vec<[u64; 12]>> = Mutex::new(Vec::new());

fn mixed(values: &[u64]) -> u64 {
    values.iter().fold(0x9e37_79b9_7f4a_7c15, |all, v| (all ^ v).wrapping_mul(0x2545_f491_4f6c_dd1d).rotate_left(29))
}

/// Notes a call and makes its answer of it.
fn called(who: u64, with: &[u64]) -> u64 {
    let mut row = [0; 12];
    row[0] = who;
    row[1..=with.len()].copy_from_slice(with);
    CALLS.lock().unwrap().push(row);
    mixed(&row)
}

unsafe fn halves(at: *const __m128) -> [u64; 2] {
    unsafe { at.cast::<[u64; 2]>().read_unaligned() }
}

unsafe extern "win64" fn too_far(object: usize, main: bool, reach: f32) -> bool {
    called(1, &[object as u64, u64::from(main), u64::from(reach.to_bits())]) & 1 != 0
}

unsafe extern "win64" fn hold(class: u32, object: usize) {
    called(2, &[u64::from(class), object as u64]);
}

unsafe extern "win64" fn seen(object: usize, at: *const __m128, toward: *const __m128, lens: f32) -> bool {
    let ([a, b], [c, d]) = unsafe { (halves(at), halves(toward)) };
    called(3, &[object as u64, a, b, c, d, u64::from(lens.to_bits())]) & 1 != 0
}

unsafe extern "win64" fn scripted(
    line: *const Line,
    object: usize,
    views: *const u64,
    main: bool,
    place: u32,
    room: u32,
    at: *const __m128,
    toward: *const __m128,
    lens: f32,
    flags: u32,
    skip: *mut u8,
) -> f32 {
    let ([a, b], [c, d]) = unsafe { (halves(at), halves(toward)) };
    let small = u64::from(place) << 32 | u64::from(room);
    let kinds = u64::from(flags) << 2 | u64::from(main) << 1 | u64::from(!skip.is_null());
    let with = [line as u64, object as u64, views as u64, kinds, small, a, b, c, d, u64::from(lens.to_bits())];
    let answer = called(4, &with);
    if !skip.is_null() && answer & 7 == 0 {
        unsafe { skip.write(1) };
    }
    (answer >> 8 & 0xff) as f32 / 16.0 - 2.0
}

unsafe extern "win64" fn watched(object: usize, at: *const __m128) -> bool {
    let [a, b] = unsafe { halves(at) };
    called(5, &[object as u64, a, b]) & 1 != 0
}

unsafe extern "win64" fn sought(object: usize) -> bool {
    called(6, &[object as u64]) & 1 != 0
}

unsafe extern "win64" fn no_place(id: u32) -> usize {
    called(7, &[u64::from(id)]);
    0
}

/// A box of an object's own, in the world or its own axes.
unsafe extern "win64" fn own_box(object: usize, out: *mut [__m128; 2]) -> usize {
    let answer = called(8, &[object as u64]);
    let value = |shift: u32| (answer >> shift & 0x3f) as f32 - 32.0;
    let low = [value(0), value(6), value(12), 0.0];
    let high = [low[0] + value(18).abs(), low[1] + value(24).abs(), low[2] + value(30).abs(), 1.0];
    unsafe { out.cast::<[[f32; 4]; 2]>().write_unaligned([low, high]) };
    0
}

unsafe extern "win64" fn own_radius(object: usize) -> f32 {
    (called(9, &[object as u64]) & 0x3f) as f32
}

const LINES: usize = 0;
const OBJECTS: usize = 0x1_0000;
const OBJECT: usize = 0x140;
const HOW_MANY: usize = 400;
const MODELS: usize = 0x4_0000;
const METHODS: usize = 0x5_0000;
const HOLDERS: usize = 0x6_0000;
const TURNS: usize = 0x6_2000;
const BITS: usize = 0x8_0000;
const PART_ROWS: usize = 0xa_0000;
const PART_LISTS: usize = 0xc_0000;
const PART_BOXES: usize = 0xd_0000;
const ASKS_AT: usize = 0xe_0000;
const ALL: usize = 0xf_0000;
const ASKS_ROOM: usize = 0x800;
const MAKES_ROOM: usize = 0x800;

struct Scene {
    image: usize,
    memory: Memory,
}

impl Scene {
    fn new() -> Scene {
        let image = retail::map();
        // SAFETY: the title's function, by its hash.
        unsafe {
            same(image, &[EMIT]).unwrap();
            same(image, &ALSO).unwrap();
        }
        for (at, function) in [
            (TOO_FAR, too_far as *const () as usize),
            (HOLD, hold as *const () as usize),
            (SEEN, seen as *const () as usize),
            (0x0228_2d20, scripted as *const () as usize),
            (0x0266_a690, watched as *const () as usize),
            (0x00f0_9090, sought as *const () as usize),
            (0x04f5_7850, no_place as *const () as usize),
        ] {
            stand_in(image + at, function);
        }
        let memory = Memory::new(ALL);
        let scene = Scene { image, memory };
        for kind in 0..16 {
            let holder = HOLDERS + kind * 0x40;
            scene.global(POOLS + kind * 8, scene.memory.at(holder));
            scene.memory.put(holder, scene.memory.at(OBJECTS));
            scene.memory.put(holder + 8, (0x90 + kind * 0x18) as u32);
            scene.memory.put(holder + 0x28, scene.memory.at(TURNS + kind * 0x1000));
            scene.global(MARKS + kind * 16, scene.memory.at(BITS + kind * 0x1000));
        }
        // The ways to a box and a radius, the common ones first.
        let theirs = |at: usize| image + at;
        let (of, radius) = (own_box as *const () as usize, own_radius as *const () as usize);
        let ways = [
            (theirs(BOUNDS), theirs(BOX_OF_MODEL), theirs(0x04f2_b490)),
            (theirs(BOUNDS), theirs(BOX_OF_PART), theirs(0x04f2_b4e0)),
            (theirs(BOUNDS), of, radius),
            (of, theirs(BOX_OF_MODEL), theirs(0x04f2_b490)),
        ];
        for (i, (whole, part, radius)) in ways.into_iter().enumerate() {
            scene.memory.put(METHODS + i * 0x240 + 0x238, whole);
            scene.memory.put(METHODS + i * 0x240 + 0x230, part);
            scene.memory.put(METHODS + i * 0x240 + 0x210, radius);
        }
        scene.global(ASKED, scene.memory.at(ASKS_AT));
        scene
    }

    fn global<T: Copy>(&self, at: usize, value: T) {
        // SAFETY: the globals of the test's own image.
        unsafe { write(self.image + at, value) };
    }

    fn get<T: Copy>(&self, at: usize) -> T {
        // SAFETY: as above.
        unsafe { read(self.image + at) }
    }

    /// A list of `count` lines and all they lead to.
    fn fill(&self, random: &mut Random, count: usize) {
        let m = &self.memory;
        // What an earlier list left behind this one's end.
        m.bytes()[LINES..OBJECTS].fill(0);
        for word in m.bytes()[TURNS..PART_ROWS].chunks_exact_mut(8) {
            word.copy_from_slice(&(random.next() & random.next() & random.next()).to_le_bytes());
        }
        let small = |random: &mut Random, reach: usize| random.below(2 * reach * 16) as f32 / 16.0 - reach as f32;
        let boxed = |random: &mut Random| {
            let low: [f32; 4] = std::array::from_fn(|_| small(random, 20));
            let high: [f32; 4] = std::array::from_fn(|i| low[i] + random.below(300) as f32 / 16.0);
            [low, high]
        };
        for i in 0..64 {
            m.put(MODELS + i * 0x100 + 0x2c, random.below(400) as f32 / 8.0);
            m.put(MODELS + i * 0x100 + 0x30, boxed(random));
            m.put(MODELS + i * 0x100 + 0x84, [0u8, 8, 0x40, 0x48, 0xb7][random.below(5)]);
            m.put(PART_BOXES + i * 0x40 + 0x20, boxed(random));
            m.put(PART_BOXES + i * 0x40 + 0x40 - 0x14, random.next() as u8);
        }
        for set in 0..32 {
            let parts = PARTS + set * PART_SIZE;
            self.global(parts + 0x14, random.below(9) as u32);
            self.global(parts + 0x4a, if random.below(5) == 0 { 0xff } else { random.below(8) as u8 });
            self.global(parts + 0x75, if random.below(5) == 0 { 0xff } else { random.below(8) as u8 });
            self.global(parts + 0x20, m.at(PART_ROWS + set * 0x1000));
            self.global(parts + 0x30, m.at(PART_LISTS + set * 0x80));
            for four in m.bytes()[PART_ROWS + set * 0x1000..][..0x1000].chunks_exact_mut(8) {
                let four_of = random.next().to_le_bytes();
                for (index, of) in four.chunks_exact_mut(2).zip(four_of) {
                    let value = if of & 3 == 0 { 0xffff } else { u16::from(of >> 2) };
                    index.copy_from_slice(&value.to_le_bytes());
                }
            }
            for kind in 0..8 {
                m.put(PART_LISTS + set * 0x80 + kind * 16, [m.at(PART_BOXES + random.below(4) * 0x40), 0x40]);
            }
        }
        for i in 0..HOW_MANY {
            let object = OBJECTS + i * OBJECT;
            for word in (0..OBJECT).step_by(8) {
                m.put(object + word, random.next());
            }
            m.put(object, m.at(METHODS + random.below(4) * 0x240));
            let model = if random.below(8) == 0 { 0 } else { m.at(MODELS + random.below(64) * 0x100) };
            m.put(object + 0x20, model);
            m.put(object + 0x28, if random.below(2) == 0 { 0 } else { 1usize });
            m.put(object + 0x30, random.below(16) as u8);
            for axis in 0..3 {
                m.put(object + 0x40 + axis * 16, std::array::from_fn::<f32, 4, _>(|_| small(random, 1)));
            }
            let sector = |random: &mut Random| random.below(7) as i16 - 3;
            m.put(object + 0x70, [small(random, 16), small(random, 16), small(random, 40)]);
            m.put(object + 0x7c, [sector(random), sector(random)]);
            m.put(object + 0x9c, (random.below(32) << 17 | random.below(200)) as u32);
            m.put(object + 0xb4, if random.below(2) == 0 { 0x18u32 } else { random.next() as u32 });
            m.put(object + 0xc6, random.below(3) as u16 * 20);
            // The place it is in: often one the viewer may be in.
            m.put(object + 0xa0, random.below(4) as u16);
            for at in [0x110, 0x120] {
                m.put(object + at, std::array::from_fn::<f32, 4, _>(|_| small(random, 40)));
            }
            // Those near the common model's reach, or without a model there.
            if model == 0 {
                m.put(object, m.at(METHODS + 2 * 0x240));
            }
        }
        // Few objects, so that some are there twice, or many.
        let among = [HOW_MANY, 30][random.below(2)];
        for i in 0..count {
            let alive = random.below(10) != 0;
            let tier = random.below(8) as u64;
            let line = Line {
                object: if random.below(30) == 0 { 0 } else { m.at(OBJECTS + random.below(among) * OBJECT) },
                distance: [0.0, 1e-7, 0.5, 1.0527, 10.0, 300.0, -1e-6, f32::NAN, 1e-40][random.below(9)]
                    * [1.0, random.below(100) as f32][random.below(2)],
                flags: (random.next() as u32) & !1 | u32::from(alive),
                views: random.next() & random.next(),
                kind: random.next() & random.next() & !(7 << 30),
            };
            // Without its object the title does not get past these.
            let tier = if tier == 4 && (line.object == 0 || !alive) { 3 } else { tier };
            // The seldom ones less seldom than one in four.
            let common = !(HELD | PROXIED | PLACED) | [0, HELD, PROXIED, PLACED, PLACED][random.below(5)];
            m.put(LINES + i * 0x20, Line { kind: line.kind & common | tier << 30, ..line });
        }
        let mask = |random: &mut Random| {
            let bits = random.next() & random.next() & random.next() & random.next();
            if random.below(4) == 0 { 0 } else { bits >> 8 }
        };
        for at in [MAIN[0], MAIN[1], LIT[0], LIT[1], DISTANT, CASCADES] {
            self.global(at, mask(random));
        }
        self.global(LOADERS, random.next() | random.next() | random.next());
        let camera = random.below(4);
        self.global(CAMERA_INDEX, camera as i32 - 1);
        let eye: [f32; 4] = std::array::from_fn(|_| small(random, 60));
        self.global((CAMERAS + 0xf0 + camera * 0x730) - 0x730, eye);
        self.global(0x06ad_e5c0 + 0xe4, random.below(1600) as f32 / 16.0);
        self.global(0x06ad_e5c0 + 0x11c, random.below(1600) as f32 / 16.0);
        self.global(EYE_AT, [small(random, 16), small(random, 16), small(random, 40)]);
        self.global(EYE_AT + 12, [random.below(5) as i16 - 2, random.below(5) as i16 - 2]);
        self.global(VIEWER + 4, (random.next() & random.next()) as u32);
        self.global(VIEWER + 8, [random.below(3) as u32, random.next() as u32]);
        for at in [0x10, 0x18, 0x20, 0x28] {
            self.global(VIEWER + at, random.next());
        }
        self.global(VIEWER + 0x30, small(random, 50));
        self.global(SCRIPT, usize::from(random.below(6) == 0));
        self.global(0x098d_7810, 1.0f32);
        self.global(0x098d_7814, random.next() as u8);
        self.global(0x098d_781d, u8::from(random.below(5) == 0));
        self.global(0x098d_781f, random.below(2) as u8);
        self.global(0x098d_7820, random.below(2) as u8);
        self.global(0x098d_7830, 0.5f32);
        for i in 0..16 {
            self.global(LIMITS + i * 4, [0.0, 1.0, 5.2, 7.0, 1e-40][random.below(5)] as f32);
        }
        for at in LOADER {
            self.global(at, random.next() as u8);
        }
        // Room for all, for some, for none.
        for (queue, room) in [(ASKS, ASKS_ROOM), (MAKES, MAKES_ROOM)] {
            let used = random.below(room);
            let left = [room, random.below(40), 1, 0][random.below(4)];
            self.global(queue.used, used as u32);
            self.global(queue.limit, (used + left).min(room) as u32);
        }
        m.bytes()[ASKS_AT..].fill(0x5a);
        retail::bytes(self.image + MADE, MAKES_ROOM * 16).fill(0x5a);
    }

    /// Everything the function may write: the test's memory and the queues.
    /// The bytes the title leaves as they lay on its stack are 0.
    fn state(&self) -> Vec<u8> {
        let mut state = self.memory.bytes().to_vec();
        for ask in state[ASKS_AT..].chunks_exact_mut(0x18) {
            ask[0x10] &= 1;
            ask[0x11..].fill(0);
        }
        let from = state.len();
        state.extend_from_slice(retail::bytes(self.image + MADE, MAKES_ROOM * 16));
        for make in state[from..].chunks_exact_mut(16) {
            make[12..].fill(0);
        }
        for at in [ASKS.limit, ASKS.used, MAKES.limit, MAKES.used] {
            state.extend(self.get::<u32>(at).to_le_bytes());
        }
        state
    }

    /// Runs `function` over the list, and puts all back as it was.
    fn run(&self, count: usize, function: &dyn Fn(*mut Line, u32)) -> (Vec<u8>, Vec<[u64; 12]>) {
        let memory = self.memory.bytes().to_vec();
        let made = retail::bytes(self.image + MADE, MAKES_ROOM * 16).to_vec();
        let used = [ASKS.used, MAKES.used].map(|at| self.get::<u32>(at));
        CALLS.lock().unwrap().clear();
        function(self.memory.at(LINES) as *mut Line, count as u32);
        let after = (self.state(), std::mem::take(&mut *CALLS.lock().unwrap()));
        self.memory.bytes().copy_from_slice(&memory);
        retail::bytes(self.image + MADE, MAKES_ROOM * 16).copy_from_slice(&made);
        self.global(ASKS.used, used[0]);
        self.global(MAKES.used, used[1]);
        after
    }

    fn theirs(&self) -> impl Fn(*mut Line, u32) + use<> {
        let image = self.image;
        // SAFETY: the title's function, by its hash, on the scene.
        move |lines, count| unsafe { theirs::<Emit>(image, EMIT.0)(lines, count) }
    }

    fn ours(&self) -> impl Fn(*mut Line, u32) + use<> {
        let image = self.image;
        // SAFETY: as above.
        move |lines, count| unsafe { emit(image, lines, count) }
    }

    fn assert_same(&self, a: &(Vec<u8>, Vec<[u64; 12]>), b: &(Vec<u8>, Vec<[u64; 12]>), case: &str) {
        if a.0 != b.0 {
            let at = a.0.iter().zip(&b.0).position(|(a, b)| a != b).expect("as long");
            let near = at & !7..(at & !7) + 16;
            panic!("{case}: byte {at:#x} differs: title {:x?}, ours {:x?}", &a.0[near.clone()], &b.0[near]);
        }
        assert_eq!(a.1, b.1, "{case}: other calls");
    }
}

/// Where the title keeps the place its test of what is held goes by.
const EYE_AT: usize = 0x0a02_cf70;

fn counts(random: &mut Random, case: usize) -> usize {
    const EDGES: [usize; 12] = [0, 1, 2, 3, 7, 127, 128, 129, 255, 256, 257, 320];
    if case.is_multiple_of(3) { EDGES[case / 3 % EDGES.len()] } else { random.below(400) }
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn lists_are_marked_and_asked_for_as_the_title_does() {
    let scene = Scene::new();
    let mut random = Random(0x4f2a);
    // What came up: lines faded, dropped, bits set, asks, makes, queues that
    // were too short, and calls by function.
    let mut seen = [0usize; 6];
    let mut calls = [0usize; 10];
    for case in 0..3000 {
        let count = counts(&mut random, case);
        scene.fill(&mut random, count);
        let before = scene.state();
        let zeros = case % 2 == 1;
        let title = retail::flushed(zeros, || scene.run(count, &scene.theirs()));
        let ours = retail::flushed(zeros, || scene.run(count, &scene.ours()));
        scene.assert_same(&title, &ours, &format!("case {case}, {count} lines"));
        for i in 0..count {
            let at = LINES + i * 0x20;
            seen[0] += usize::from(before[at + 0x10..at + 0x18] != title.0[at + 0x10..at + 0x18]);
            seen[1] += usize::from(before[at + 0xc] != title.0[at + 0xc]);
        }
        seen[2] += usize::from(before[BITS..PART_ROWS] != title.0[BITS..PART_ROWS]);
        let end = title.0.len() - 16;
        for (row, queue) in [(3, end), (4, end + 8)] {
            let word = |state: &[u8], at: usize| u32::from_le_bytes(state[at..at + 4].try_into().unwrap());
            let taken = word(&title.0, queue + 4) - word(&before, queue + 4);
            seen[row] += taken as usize;
            seen[5] += usize::from(taken != 0 && word(&title.0, queue + 4) == word(&title.0, queue));
        }
        for call in &title.1 {
            calls[call[0] as usize] += 1;
        }
    }
    println!("{seen:?} {calls:?}");
    assert!(seen.iter().all(|&n| n > 300), "{seen:?}");
    assert!(calls[1..].iter().all(|&n| n > 80), "{calls:?}");
}

/// Nothing else of the title's own memory is written either.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn nothing_else_of_the_image_changes() {
    let scene = Scene::new();
    let mut random = Random(0x967e);
    let data = 0x067e_2000..0x0abc_f000;
    for case in 0..12 {
        scene.fill(&mut random, 320);
        let lines = scene.memory.at(LINES) as *mut Line;
        let memory = scene.memory.bytes().to_vec();
        let image = retail::bytes(scene.image + data.start, data.len());
        let before = image.to_vec();
        let mut after: Vec<Vec<u8>> = Vec::new();
        for function in [&scene.theirs() as &dyn Fn(*mut Line, u32), &scene.ours()] {
            function(lines, 320);
            for make in image[MADE - data.start..][..MAKES_ROOM * 16].chunks_exact_mut(16) {
                make[12..].fill(0);
            }
            after.push(image.to_vec());
            image.copy_from_slice(&before);
            scene.memory.bytes().copy_from_slice(&memory);
        }
        assert!(after[0] == after[1], "case {case}");
        assert!(after[0] != before, "case {case}");
    }
}

/// Several jobs at once: the bits of all are there, and so are the requests,
/// each once, whoever came first.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn jobs_at_the_same_time_lose_nothing() {
    let scene = Scene::new();
    let mut random = Random(0x7ead);
    let image = scene.image;
    let mut requests = 0;
    for case in 0..150 {
        scene.fill(&mut random, 384);
        // Room for all, and nothing whose answer hangs on the order.
        for (queue, room) in [(ASKS, ASKS_ROOM), (MAKES, MAKES_ROOM)] {
            scene.global(queue.used, 0u32);
            scene.global(queue.limit, room as u32);
        }
        let lines = scene.memory.at(LINES);
        let one = |jobs: usize| {
            scene.run(0, &|_, _| {
                std::thread::scope(|threads| {
                    for job in 0..jobs {
                        threads.spawn(move || {
                            let part = 384 / jobs;
                            // SAFETY: each its own lines of the scene.
                            unsafe { emit(image, (lines + job * part * 0x20) as *mut Line, part as u32) };
                        });
                    }
                });
            })
        };
        let sorted = |state: &[u8]| {
            let mut asks: Vec<&[u8]> = state[ASKS_AT..].chunks_exact(0x18).take(ASKS_ROOM).collect();
            asks.sort();
            let marks = state[BITS..PART_ROWS].to_vec();
            (asks.concat(), marks, state[state.len() - 16..].to_vec())
        };
        let (alone, together) = (one(1), one(4));
        assert!(sorted(&alone.0) == sorted(&together.0), "case {case}");
        requests += u32::from_le_bytes(alone.0[alone.0.len() - 12..][..4].try_into().unwrap());
    }
    assert!(requests > 500, "{requests}");
}

/// The hint of `marks` goes in after this, and all ways do the same: neither
/// on, the hint alone, ours.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn the_hint_of_marks_goes_in_as_well() {
    let scene = Scene::new();
    let mut random = Random(0xaca9);
    let raw = std::fs::read(std::env::var_os("CAIPI_PREFETCH_TEST_IMAGE").unwrap()).unwrap();
    let info = caipi_pe::ImageInfo::parse(&raw).unwrap();
    let mut expected = Vec::new();
    for _ in 0..200 {
        let count = random.below(320);
        let seed = random.next() | 1;
        scene.fill(&mut Random(seed), count);
        expected.push((count, seed, scene.run(count, &scene.theirs())));
    }
    let flag = Box::leak(Box::new(0u8)) as *mut u8;
    // SAFETY: the test's own image, which no other thread runs.
    unsafe {
        install(scene.image, 0).unwrap();
        crate::title_prefetch::place_for_test("marks", scene.image, &info, flag as usize).unwrap();
        assert!(install(scene.image, 0).is_err());
    }
    for way in ["off", "the hint", "ours"] {
        match way {
            "off" => {}
            // SAFETY: the byte above.
            "the hint" => unsafe { flag.write_volatile(1) },
            _ => {
                // SAFETY: the test runs in a process of its own.
                unsafe { std::env::set_var("CAIPI_TITLE_TASKS", "1") };
                caipi_gpu::pack::start();
                assert!(ITEM.on());
            }
        }
        for (count, seed, title) in &expected {
            scene.fill(&mut Random(*seed), *count);
            // Through the entry, as the title calls it.
            scene.assert_same(title, &scene.run(*count, &scene.theirs()), way);
        }
    }
}

unsafe extern "win64" fn always() -> bool {
    true
}

/// Lists of a hundred objects, none of them in any cache: the title's city.
#[test]
#[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn times() {
    let scene = Scene::new();
    for at in [TOO_FAR, HOLD, SEEN] {
        stand_in(scene.image + at, always as *const () as usize);
    }
    let mut random = Random(0x1eaf);
    scene.fill(&mut random, 1);
    const LISTS: usize = 2500;
    const LONG: usize = 100;
    let many = Memory::new(LISTS * LONG * (OBJECT + 0x20));
    let bits = Memory::new(16 << 20);
    for kind in 0..16 {
        let holder = HOLDERS + kind * 0x40;
        scene.memory.put(holder, many.at(0));
        scene.memory.put(holder + 8, OBJECT as u32);
        scene.global(MARKS + kind * 16, bits.at(kind << 20));
    }
    let mut order: Vec<usize> = (0..LISTS * LONG).collect();
    for i in (1..order.len()).rev() {
        order.swap(i, random.below(i + 1));
    }
    let lines = LISTS * LONG * OBJECT;
    for (i, object) in order.into_iter().enumerate() {
        let object = object * OBJECT;
        many.put(object, scene.memory.at(METHODS));
        many.put(object + 0x20, scene.memory.at(MODELS));
        many.put(object + 0x28, 1usize);
        many.put(object + 0x96, 3u8);
        let class = [1u64, 2, 3, 4, 5, 6][random.below(6)];
        let line = Line {
            object: many.at(object),
            distance: random.below(1000) as f32 / 4.0,
            flags: 1,
            views: (1 << random.below(8) | 1 << random.below(8)) << 8 | 0xff,
            kind: class << 33 | 2 << 30 | [0, LOADING][random.below(2)],
        };
        many.put(lines + i * 0x20, line);
    }
    for (i, at) in [MAIN[0], LIT[0], CASCADES, DISTANT].into_iter().enumerate() {
        scene.global(at, 1u64 << i);
    }
    for at in [MAIN[1], LIT[1], DISTANT] {
        scene.global(at, 0u64);
    }
    scene.global(SCRIPT, 0usize);
    scene.global(SOUGHT, 0u8);
    scene.global(VIEWER + 4, 0u32);
    let pass = |function: &dyn Fn(*mut Line, u32)| {
        let from = std::time::Instant::now();
        for list in 0..LISTS {
            function(many.at(lines + list * LONG * 0x20) as *mut Line, LONG as u32);
        }
        from.elapsed().as_nanos() as f64 / LISTS as f64
    };
    let (theirs, ours) = (scene.theirs(), scene.ours());
    let (mut a, mut b) = (f64::MAX, f64::MAX);
    for _ in 0..12 {
        a = a.min(pass(&theirs));
        b = b.min(pass(&ours));
    }
    println!("emit, {LONG} objects out of cache: title {a:.0} ns, ours {b:.0} ns");
    let near = |function: &dyn Fn(*mut Line, u32)| retail::time(|| function(many.at(lines) as *mut Line, LONG as u32));
    println!("emit, {LONG} objects in cache: title {:.0} ns, ours {:.0} ns", near(&theirs), near(&ours));
    // The title's with the hint of `marks`, which the switch turns on as well.
    let raw = std::fs::read(std::env::var_os("CAIPI_PREFETCH_TEST_IMAGE").unwrap()).unwrap();
    let info = caipi_pe::ImageInfo::parse(&raw).unwrap();
    let flag = Box::leak(Box::new(1u8)) as *const u8 as usize;
    crate::title_prefetch::place_for_test("marks", scene.image, &info, flag).unwrap();
    let hinted = (0..12).map(|_| pass(&theirs)).fold(f64::MAX, f64::min);
    println!("emit, {LONG} objects out of cache: title with its hint {hinted:.0} ns");
}
