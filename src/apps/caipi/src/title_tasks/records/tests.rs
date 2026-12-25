//! Both of the title's functions and ours over the same objects. Each array
//! ends where its memory does, so that a read past its last object faults.

use std::sync::Mutex;

use super::super::retail::{self, Frame, Memory, Random, time};
use super::*;

/// The objects told as broken, a call after another.
static TOLD: Mutex<Vec<Vec<usize>>> = Mutex::new(Vec::new());

unsafe extern "win64" fn told(broken: *const Broken) {
    let objects = unsafe { std::slice::from_raw_parts((*broken).objects, (*broken).count as usize) };
    TOLD.lock().unwrap().push(objects.to_vec());
}

const MOST: usize = 512;
const LIST: usize = 0;
const CONTEXT: usize = 0x8000;
const SHAPE: usize = 0x8400;
const CAMERA: usize = 0x8800;
const WORLD: usize = 0x1_0000;
const HANDLES: usize = 0x4_0000;
const PACKS: usize = 0x5_0000;
const ALL: usize = 0x6_0000;

struct Scene {
    memory: Memory,
    /// Shapes, tags, ids, near, distances, flags, locals; hits, hidden.
    words: [Memory; 7],
    views: [Memory; 2],
}

impl Scene {
    fn new() -> Scene {
        Scene {
            memory: Memory::new(ALL),
            words: std::array::from_fn(|_| Memory::new(MOST * 8)),
            views: std::array::from_fn(|_| Memory::new(MOST * 8)),
        }
    }

    /// Where the array of `count` starts, to end where the memory does.
    fn word(&self, row: usize, count: usize) -> usize {
        MOST * 8 - count * 4 + self.words[row].at(0)
    }

    fn rows(&self, count: usize) -> Rows {
        let word = |row| self.word(row, count);
        let views = |row: usize| (MOST * 8 - count * 8 + self.views[row].at(0)) as *const u64;
        Rows {
            _tests: [0; 4],
            shapes: word(0) as *const u32,
            tags: word(1) as *const u32,
            ids: word(2) as *const u32,
            _places: [0; 10],
            near: word(3) as *const f32,
            distances: word(4) as *const f32,
            _channels: 0,
            flags: word(5) as *const u32,
            hits: views(0),
            hidden: views(1),
            locals: word(6) as *const u32,
        }
    }

    fn fill(&self, random: &mut Random, count: usize, listed: bool, odd: bool) {
        let m = &self.memory;
        let unit = |random: &mut Random| random.below(1025) as f32 / 1024.0;
        for at in (0x2_85c8..0x2_8680).step_by(4) {
            let value = match (at, random.below(if odd { 8 } else { 1000 })) {
                (_, 0) => [0.0, -1.0, f32::NAN, f32::INFINITY, 1.0, 1e-9, 1e-40][random.below(7)],
                (0x2_85e4..0x2_8600, _) => 1.0 + 40.0 * unit(random),
                _ => 0.3 + 1.5 * unit(random),
            };
            m.put(WORLD + at, value);
        }
        for tier in 0..8 {
            m.put(WORLD + 0x2_8600 + tier * 4, random.next() as u32);
        }
        m.put(WORLD + 0x2_8678, random.next() as u32);
        m.put(WORLD + 0x2_8680, random.next() & random.next() & random.next());
        m.put(WORLD + 0x2_8568, told as *const () as usize);
        let some = |random: &mut Random| random.next() | random.next();
        let seen = [some(random), random.next() & random.next(), 0, u64::MAX][random.below(4)];
        m.put(CONTEXT, m.at(WORLD));
        m.put(CONTEXT + 0x1d8, m.at(CAMERA));
        m.put(CONTEXT + 0x1e0, m.at(SHAPE));
        m.put(CONTEXT + 0x210, seen);
        m.put(CONTEXT + 0x218, random.next() & random.next() & random.next());
        m.put(CONTEXT + 0x220, random.next() & random.next());
        m.put(CONTEXT + 0x230, random.below(3) as u8);
        m.put(CONTEXT + 0x264, random.next() as u32);
        m.put(CAMERA + 0x718, random.next() as u32);
        let first = random.below(40);
        m.put(CONTEXT + 0x1ec, first as u32);
        m.put(SHAPE + 0x8, m.at(PACKS));
        m.put(SHAPE + 0x28, u16::from(listed));
        m.put(SHAPE + 0x50, m.at(HANDLES));
        for i in 0..MOST + 40 {
            let object = if random.below(20) == 0 { 0 } else { random.next() as usize };
            m.put(if listed { HANDLES + i * 8 } else { PACKS + i * 0x50 }, object);
        }
        m.bytes()[LIST..CONTEXT].fill(0x33);
        m.put(LIST + 4, random.below(3) as u32);
        for i in 0..count {
            let whole = random.below(if odd { 0x1_0000 } else { 500 }) as f32;
            let put = |row: usize, value: u32| {
                // SAFETY: inside the array.
                unsafe { ((self.word(row, count) + i * 4) as *mut u32).write(value) }
            };
            let class = [random.below(16), 12, 13, 2][random.below(4)] as u32;
            let tier = [random.below(8), 5][random.below(2)] as u32;
            let whole = if random.below(4) == 0 { random.below(0x18) as f32 } else { whole };
            put(0, whole as u32 | class << 16 | tier << 20 | (random.next() as u32) << 23);
            let what = [random.next() as u32 & 0x7ff_f000, BROKEN as u32][random.below(2)];
            let reach = (random.below(8) as u32) << 27;
            let more = [0, 1 << 24, 1 << 25, 3 << 24][random.below(4)];
            put(1, random.next() as u32 & 0xc000_0fff | reach | more | what & 0xfff_f000 & !(3 << 24));
            put(2, random.next() as u32);
            put(3, (whole * unit(random)).to_bits());
            let mut distance = whole * 1.6 * unit(random);
            if odd && random.below(6) == 0 {
                distance = [f32::NAN, f32::INFINITY, -0.0, 0.0, 1e30, 1e-40][random.below(6)];
            }
            put(4, distance.to_bits());
            put(5, random.next() as u32);
            put(6, random.below(MOST) as u32);
            let hidden = match random.below(3) {
                0 => seen,
                1 => 0,
                _ => random.next() & random.next(),
            };
            let rows = self.rows(count);
            // SAFETY: as above.
            unsafe {
                rows.hits.cast_mut().add(i).write(random.next() & random.next());
                rows.hidden.cast_mut().add(i).write(hidden);
            }
        }
    }

    /// The fifth argument of the title's own calls. For the listed, a view of
    /// the handles from the block's first on.
    fn objects(&self, listed: bool) -> usize {
        let m = &self.memory;
        // SAFETY: the scene's memory.
        let first = unsafe { read::<u32>(m.at(CONTEXT + 0x1ec)) } as usize;
        if listed {
            m.put(SHAPE + 0x100, m.at(HANDLES + first * 8));
            m.at(SHAPE + 0x100)
        } else {
            m.at(PACKS + first * 0x50)
        }
    }

    fn run(&self, count: i32, listed: bool, function: Record) -> (Vec<u8>, Vec<Vec<usize>>) {
        TOLD.lock().unwrap().clear();
        let rows = self.rows(count.max(0) as usize);
        let list = self.memory.bytes()[LIST..CONTEXT].to_vec();
        let objects = self.objects(listed);
        // SAFETY: the scene above.
        unsafe { function(self.memory.at(CONTEXT), self.memory.at(LIST) as *mut List, &rows, count, objects) };
        self.took(&list)
    }

    /// What was written, and the list as it was put back.
    fn took(&self, list: &[u8]) -> (Vec<u8>, Vec<Vec<usize>>) {
        let after = self.memory.bytes()[LIST..CONTEXT].to_vec();
        self.memory.bytes()[LIST..CONTEXT].copy_from_slice(list);
        (after, std::mem::take(&mut *TOLD.lock().unwrap()))
    }
}

/// Ours for any count, few objects as well.
unsafe extern "win64" fn ours_listed(context: usize, list: *mut List, rows: *const Rows, count: i32, objects: usize) {
    if count > 0 {
        unsafe { record::<8>(context, list, &*rows, count as usize, read(objects)) };
    }
}

unsafe extern "win64" fn ours_packed(context: usize, list: *mut List, rows: *const Rows, count: i32, objects: usize) {
    if count > 0 {
        unsafe { record::<0x50>(context, list, &*rows, count as usize, objects) };
    }
}

fn theirs_and_ours(base: usize, listed: bool) -> [Record; 2] {
    // SAFETY: the title's functions, by their hashes.
    unsafe {
        same(base, &[LISTED, PACKED]).unwrap();
        same(base, &CALLS).unwrap();
        same(base, &PLACES).unwrap();
        if listed { [theirs(base, LISTED.0), ours_listed] } else { [theirs(base, PACKED.0), ours_packed] }
    }
}

fn line(list: &[u8], i: usize) -> Line {
    // SAFETY: inside the list, any bytes are a line.
    unsafe { read(list[0x10 + i * 0x20..][..0x20].as_ptr() as usize) }
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn lines_are_the_titles_own() {
    let base = retail::title();
    let scene = Scene::new();
    let mut random = Random(0x4f2d);
    // Lines, faded out, half faded, told as broken; lists not begun empty.
    let mut came = [0usize; 4];
    for case in 0..12000 {
        let listed = case % 2 == 0;
        let count = if case % 5 == 0 { case / 5 % 18 } else { random.below(ROOM + 1) };
        scene.fill(&mut random, count, listed, case % 3 == 0);
        let zeros = case % 4 > 1;
        let [title, ours] =
            theirs_and_ours(base, listed).map(|f| retail::flushed(zeros, || scene.run(count as i32, listed, f)));
        let had = u32::from_le_bytes(scene.memory.bytes()[LIST + 4..][..4].try_into().unwrap());
        let [n, m] = [&title, &ours].map(|r| u32::from_le_bytes(r.0[4..8].try_into().unwrap()));
        assert_eq!(n, m, "case {case}, {count} objects");
        for i in had as usize..n as usize {
            let [a, b] = [&title, &ours].map(|r| line(&r.0, i));
            assert_eq!(
                (a.object, a.distance.to_bits(), a.flags, a.views, a.kind),
                (b.object, b.distance.to_bits(), b.flags, b.views, b.kind),
                "case {case}, line {i} of {n}"
            );
            came[0] += 1;
            came[1] += usize::from(a.views as u8 == 0);
            came[2] += usize::from(!matches!(a.views as u8, 0 | 255));
        }
        assert!(title.0 == ours.0, "case {case}");
        assert_eq!(title.1, ours.1, "case {case}");
        came[3] += title.1.iter().map(Vec::len).sum::<usize>();
    }
    println!("{came:?}");
    assert!(came.iter().all(|&n| n > 5000), "{came:?}");
}

/// A fade of a width next to nothing is a number past 32 bits, of which the
/// title takes the low ones.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn fades_past_32_bits_are_the_titles_own() {
    let base = retail::title();
    let scene = Scene::new();
    let mut random = Random(0xfade);
    let mut past = 0;
    for case in 0..3000 {
        let listed = case % 2 == 0;
        scene.fill(&mut random, 64, listed, false);
        let width = [1e-6, 3e-7, 1e-9, 1e-12, 1e-16, 1e-20][random.below(6)];
        for tier in 0..8 {
            scene.memory.put(WORLD + 0x2_85e4 + tier * 4, width * (1 + random.below(9)) as f32);
        }
        let [title, ours] = theirs_and_ours(base, listed).map(|f| scene.run(64, listed, f));
        let n = u32::from_le_bytes(title.0[4..8].try_into().unwrap()) as usize;
        assert!(title.0 == ours.0, "case {case}");
        // No byte of the fade is left, yet it is not taken for faded out.
        let lines = (0..n).map(|i| line(&title.0, i));
        past += lines.filter(|line| line.views as u8 == 0 && line.kind & 0x3fff_c000 != 0).count();
    }
    println!("{past}");
    assert!(past > 1000, "{past}");
}

/// The title's two calls, with what is made ready for them, reach ours.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn the_calls_come_here() {
    const FROM: usize = 0x04f2_c82d;
    const BACK: usize = 0x04f2_c870;
    let image = retail::map();
    let scene = Scene::new();
    let mut random = Random(0xca11);
    let run = |seed: u64, count: usize, listed: bool| {
        scene.fill(&mut Random(seed), count, listed, false);
        TOLD.lock().unwrap().clear();
        let list = scene.memory.bytes()[LIST..CONTEXT].to_vec();
        let mut frame = Frame::new();
        frame.regs[7] = scene.memory.at(CONTEXT) as u64;
        frame.regs[6] = scene.memory.at(LIST) as u64;
        frame.regs[3] = count as u64;
        let rows = scene.rows(count);
        // SAFETY: plain addresses.
        let rows: [u64; 24] = unsafe { std::mem::transmute(rows) };
        for (i, row) in rows.into_iter().enumerate() {
            frame.put(0x40 + i * 8, row);
        }
        // SAFETY: the title's code from there to the place it is stopped at.
        unsafe { retail::run(image + FROM, &mut frame) };
        scene.took(&list)
    };
    let before = image + BACK;
    let was = retail::bytes(before, 14).to_vec();
    retail::stop(before);
    // On both sides of the counts ours takes, and any.
    let edges = [0, 1, 2, FEW - 1, FEW, FEW + 1, ROOM - 1, ROOM, ROOM + 1];
    let count = |i: usize, random: &mut Random| edges.get(i / 2).copied().unwrap_or_else(|| random.below(ROOM + 100));
    let cases: Vec<(u64, usize, bool)> =
        (0..1000).map(|i| (random.next() | 1, count(i, &mut random), i % 2 == 0)).collect();
    let expected: Vec<_> = cases.iter().map(|&(seed, count, listed)| run(seed, count, listed)).collect();
    retail::bytes(before, 14).copy_from_slice(&was);
    // SAFETY: the test's own image.
    unsafe { install(image, 0).unwrap() };
    retail::stop(before);
    for on in [false, true] {
        if on {
            // SAFETY: the test runs in a process of its own.
            unsafe { std::env::set_var("CAIPI_TITLE_TASKS", "1") };
            caipi_gpu::pack::start();
        }
        assert_eq!(ITEM.on(), on);
        for (&(seed, count, listed), expected) in cases.iter().zip(&expected) {
            assert!(run(seed, count, listed) == *expected, "{count} {listed} {on}");
        }
    }
}

/// Blocks unlike one another, so that no run is the one before it over again.
/// Their arrays lie inside memory, as the title's do on its stack: a masked
/// read next to memory that is not there costs the processor much more.
#[test]
#[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn times() {
    const BLOCKS: usize = 48;
    let base = retail::title();
    let scenes: Vec<Scene> = (0..BLOCKS).map(|_| Scene::new()).collect();
    let mut random = Random(0x71e5);
    for count in [1, 4, 16, 64, 200] {
        for listed in [true, false] {
            let blocks: Vec<(&Memory, Rows, usize)> = scenes
                .iter()
                .map(|scene| {
                    scene.fill(&mut random, count, listed, false);
                    let m = &scene.memory;
                    m.put(CONTEXT + 0x210, 0xffu64);
                    m.put(WORLD + 0x2_8678, 0xffu32);
                    let mut rows = scene.rows(count);
                    // One in three seen, none in some blocks.
                    let none = random.below(3) == 0;
                    for i in 0..count {
                        let hidden = if !none && random.below(2) == 0 { 0 } else { 0xffu64 };
                        // SAFETY: the arrays above.
                        unsafe { rows.hidden.cast_mut().add(i).write(hidden) };
                    }
                    // From the end of their memory to its start: twice 200
                    // entries fit.
                    let word = |at: *const u32| {
                        let to = (at as usize & !0xfff) as *mut u32;
                        // SAFETY: as above.
                        unsafe { std::ptr::copy(at, to, count) };
                        to.cast_const()
                    };
                    let wide = |at: *const u64| {
                        let to = (at as usize & !0xfff) as *mut u64;
                        // SAFETY: as above.
                        unsafe { std::ptr::copy(at, to, count) };
                        to.cast_const()
                    };
                    rows.shapes = word(rows.shapes);
                    rows.tags = word(rows.tags);
                    rows.ids = word(rows.ids);
                    rows.near = word(rows.near.cast()).cast();
                    rows.distances = word(rows.distances.cast()).cast();
                    rows.flags = word(rows.flags);
                    rows.locals = word(rows.locals);
                    rows.hits = wide(rows.hits);
                    rows.hidden = wide(rows.hidden);
                    (m, rows, scene.objects(listed))
                })
                .collect();
            let [a, b] = theirs_and_ours(base, listed).map(|function| {
                time(|| {
                    for (m, rows, objects) in &blocks {
                        m.put(LIST + 4, 0u32);
                        // SAFETY: the scenes above.
                        unsafe { function(m.at(CONTEXT), m.at(LIST) as *mut List, rows, count as i32, *objects) };
                    }
                }) / BLOCKS as f64
            });
            println!("records, {count} objects, listed {listed}: title {a:.0} ns, ours {b:.0} ns");
        }
    }
}
