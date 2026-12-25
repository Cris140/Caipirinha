//! The title's function and ours for the same objects, over stores, shards and
//! a table of stores made up here; all memory either may write is compared.
//!
//! What a light set seen for the first time asks of the rest of the title is
//! stood in for (five functions), and so is the search in the one other kind
//! of store (0x3b530): ours sends both to the title's own function.

use std::cell::Cell;

use super::super::retail::{self, Frame, Memory, Random, stand_in};
use super::*;

const OBJECT: usize = 0;
const ACTOR: usize = 0x100;
const MODEL: usize = 0x300;
const LOADED: usize = 0x400;
const TABLE: usize = 0x800;
const LISTED_AT: usize = 0x1000;
const LISTED_ROOM: usize = 64;
const STREAM: usize = 0x1_0000;
const BITS: usize = 0x3_0000;
const RESIDENT_AT: usize = 0x5_0000;
const HELD: usize = 0x5_4000;
const REFUSED: usize = 0x5_8000;
const SLOTS: usize = 0x6_0000;
const SETS: usize = 0x7_0000;
const ALL: usize = 0x8_0000;
/// The third kind of store, which ours does not answer for.
const OTHER: usize = 0x076d_5be8;
/// The most numbers a store has here.
const NUMBERS: usize = 0x800;

static NULL: usize = 0;

unsafe extern "win64" fn nothing() -> usize {
    0
}

unsafe extern "win64" fn no_slot() -> usize {
    &raw const NULL as usize
}

unsafe extern "win64" fn first_look(_: usize, out: *mut u8) -> bool {
    unsafe { out.write(0) };
    true
}

struct Scene {
    image: usize,
    memory: Memory,
    /// Numbers a model may have: past the last store's the title stops itself.
    room: Cell<usize>,
}

impl Scene {
    fn new(image: usize) -> Scene {
        relocate(image);
        // SAFETY: the title's functions, by their hashes.
        unsafe {
            same(image, &[LIGHT]).unwrap();
            same(image, &ALSO).unwrap();
        }
        for at in [0x04e9_1330, 0x055c_eb20, 0x0086_55b0, 0x044b_b3b0] {
            stand_in(image + at, nothing as *const () as usize);
        }
        stand_in(image + 0x0046_84a0, first_look as *const () as usize);
        stand_in(image + 0x3_b530, no_slot as *const () as usize);
        let scene = Scene { image, memory: Memory::new(ALL), room: Cell::new(0) };
        scene.global(KINDS + 16, image + OTHER);
        scene
    }

    fn global<T: Copy>(&self, at: usize, value: T) {
        // SAFETY: the globals of the test's own image.
        unsafe { ((self.image + at) as *mut T).write_unaligned(value) };
    }

    fn fill(&self, random: &mut Random) {
        let m = &self.memory;
        // A bit is there three times in four, or nearly always.
        let often = random.below(2) == 0;
        for word in m.bytes()[BITS..SLOTS].chunks_exact_mut(8) {
            let more = if often { random.next() | random.next() } else { 0 };
            word.copy_from_slice(&(random.next() | random.next() | more).to_le_bytes());
        }
        self.global(STREAMER, m.at(STREAM));
        for shard in 0..SHARDS as usize {
            m.put(STREAM + shard * SHARD + 0x68, m.at(BITS + shard * 8));
            m.put(STREAM + shard * SHARD + 0x58, m.at(BITS + 0x1_0000 + shard * 8));
            m.put(BITS + 0x1_0000 + shard * 8, random.next() & random.next());
        }
        m.put(STREAM + RESIDENT, m.at(RESIDENT_AT));
        // The stores in some order, the numbers of each behind the last's.
        let stores = [OURS[0].at, OURS[1].at, OTHER];
        let turn = random.below(3);
        let mut end = random.below(3000) as u32;
        for i in 0..3 {
            let which = (i + turn) % 3;
            let at = stores[which];
            // The last has some, so that the others' numbers run past their ends.
            let count = (1 + random.below(NUMBERS)).max(if i == 2 { 100 } else { 1 }) as u32;
            self.room.set(count as usize);
            let first = end;
            end += count;
            let methods = OURS[which % 2].methods;
            self.global(at, self.image + methods);
            self.global(at + 8, first);
            self.global(at + 0xc, i as u32);
            self.global(at + 0x10, count);
            self.global(at + 0x38, m.at(SLOTS + which * 0x4000));
            self.global(at + 0x40, 8u32);
            // As many as it has, seldom fewer or more than the table knows.
            let known = [count, count, count, count / 2, count + 40][random.below(5)];
            self.global(at + 0x48, known);
            self.global(at + 0x60, m.at(HELD + which * 0x400));
            m.put(TABLE + i * 16, [self.image + at, end as usize]);
            for number in 0..NUMBERS {
                let set = if random.below(8) == 0 { 0 } else { m.at(SETS + random.below(64) * 0x80) };
                m.put(SLOTS + which * 0x4000 + number * 8, set);
            }
        }
        // The title does not look whether a slot is held once the asset is in
        // memory: all are, or it would read from nowhere.
        m.bytes()[HELD..HELD + 0xc00].fill(0xff);
        self.global(STORES, m.at(TABLE));
        self.global(STORES_COUNT, 3u16);
        for (i, store) in OURS.iter().enumerate() {
            let refused = REFUSED + i * 0x400;
            for word in 0..0x80 {
                m.put(refused + word * 8, random.next() & random.next() & random.next());
            }
            self.global(store.refused, m.at(refused));
        }
        for set in 0..64 {
            let flags = random.next() as u16 & !6 | [2, 2, 2, 2, 0, 4, 6][random.below(7)];
            m.put(SETS + set * 0x80 + 0x12, flags);
            m.put(SETS + set * 0x80 + 0x40, random.below(2));
        }
        self.global(LISTED, random.below(3) as u8);
        self.global(LIST, m.at(LISTED_AT));
        self.global(LIST_ROOM, LISTED_ROOM as u32);
        self.global(LIST_COUNT, [LISTED_ROOM, LISTED_ROOM - 1, 0, random.below(LISTED_ROOM)][random.below(4)] as u32);
    }

    fn object(&self, random: &mut Random) {
        let m = &self.memory;
        m.put(OBJECT + 0x20, m.at(MODEL));
        m.put(OBJECT + 0x28, if random.below(30) == 0 { 0 } else { m.at(ACTOR) });
        m.put(ACTOR + 0x138, if random.below(8) == 0 { random.below(0x1a) as u8 } else { 6 });
        let local = match random.below(12) {
            0 => NONE,
            1..4 => random.below(self.room.get()) as u32,
            _ => random.below(100) as u32,
        };
        m.put(MODEL + 0x78, local | (random.next() as u32) << 22);
        let low = [1, 2, random.below(8) as u8][random.below(3)] | [8, 8, 8, 0][random.below(4)];
        m.put(MODEL + 0x83, [0u8, 0xfd, 7][random.below(3)]);
        m.put(MODEL + 0x84, low | (random.next() as u8) << 4);
        m.put(LOADED, 0u8);
    }

    /// Runs `function`, and puts all back.
    fn run(&self, function: impl FnOnce(usize, *mut u8) -> usize) -> (usize, Vec<u8>, u32) {
        let before = self.memory.bytes().to_vec();
        // SAFETY: a global of the test's image.
        let count = || unsafe { read::<u32>(self.image + LIST_COUNT) };
        let had = count();
        let light = function(self.memory.at(OBJECT), self.memory.at(LOADED) as *mut u8);
        let after = (light, self.memory.bytes().to_vec(), count());
        self.memory.bytes().copy_from_slice(&before);
        self.global(LIST_COUNT, had);
        after
    }
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn answers_are_the_titles_own() {
    let scene = Scene::new(retail::map());
    let base = scene.image;
    let mut random = Random(0x4e3e);
    // Light sets, "may come", none, listed; answered here, sent on.
    let mut came = [0usize; 6];
    for case in 0..1500 {
        scene.fill(&mut random);
        for one in 0..20 {
            scene.object(&mut random);
            // SAFETY: the title's function, by its hash, on the scene.
            let title = scene.run(|object, loaded| unsafe { theirs::<Light>(base, LIGHT.0)(object, loaded) });
            // SAFETY: as above.
            let ours = scene.run(|object, loaded| unsafe { light(base, object, loaded) });
            assert_eq!((title.0, title.2), (ours.0, ours.2), "case {case}, {one}");
            if title.1 != ours.1 {
                let at = title.1.iter().zip(&ours.1).position(|(a, b)| a != b).expect("as long");
                panic!("case {case}, {one}: byte {at:#x}: title {:#x}, ours {:#x}", title.1[at], ours.1[at]);
            }
            came[if title.0 != 0 { 0 } else { 2 - usize::from(title.1[LOADED]) }] += 1;
            // SAFETY: as above.
            let had = unsafe { read::<u32>(base + LIST_COUNT) };
            came[3] += usize::from(title.2 != had);
            // SAFETY: as above.
            let here = unsafe { find(base, scene.memory.at(MODEL)) }.is_some();
            came[if here { 4 } else { 5 }] += 1;
        }
    }
    println!("{came:?}");
    assert!(came.iter().all(|&n| n > 1000), "{came:?}");
}

/// The title's call reaches ours, off, on, and with each answer compared.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn the_call_comes_here() {
    const FROM: usize = 0x8_fbe5;
    const BACK: usize = 0x8_fbf8;
    let scene = Scene::new(retail::map());
    let image = scene.image;
    let run = |seed: u64| {
        let mut random = Random(seed);
        scene.fill(&mut random);
        scene.object(&mut random);
        let (light, memory, count) = scene.run(|object, _| {
            let mut frame = Frame::new();
            frame.regs[3] = object as u64;
            // SAFETY: the title's code from there to the place it is stopped at.
            unsafe { retail::run(image + FROM, &mut frame) };
            // The byte on the title's stack is not looked at here.
            frame.regs[0] as usize
        });
        (light, blake3::hash(&memory), count)
    };
    let was = retail::bytes(image + BACK, 14).to_vec();
    retail::stop(image + BACK);
    let mut random = Random(0x8fbf);
    let seeds: Vec<u64> = (0..2000).map(|_| random.next() | 1).collect();
    let expected: Vec<_> = seeds.iter().map(|&seed| run(seed)).collect();
    retail::bytes(image + BACK, 14).copy_from_slice(&was);
    // SAFETY: the test's own image; the variables are set in a process of the
    // test's own.
    unsafe {
        install(image, 0).unwrap();
        std::env::set_var("CAIPI_TITLE_TASKS_CHECK", "1");
    }
    retail::stop(image + BACK);
    for on in [false, true] {
        if on {
            // SAFETY: as above.
            unsafe { std::env::set_var("CAIPI_TITLE_TASKS", "1") };
            caipi_gpu::pack::start();
        }
        assert_eq!(ITEM.on(), on);
        for (&seed, expected) in seeds.iter().zip(&expected) {
            assert!(run(seed) == *expected, "{seed:#x} {on}");
        }
    }
}

/// Objects none of whose memory is in any cache, as the title's are.
#[test]
#[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn times() {
    const MANY: usize = 60_000;
    /// Objects, actors, models, light sets, slots, bits: each its own place.
    const APART: usize = 0x200;
    let scene = Scene::new(retail::map());
    let base = scene.image;
    let mut random = Random(0x1161);
    scene.fill(&mut random);
    let m = &scene.memory;
    let far = Memory::new(MANY * APART * 4 + (1 << 24));
    let ends = MANY * APART * 4;
    let bits = far.at(ends);
    far.bytes()[ends..].fill(0xff);
    for shard in 0..SHARDS as usize {
        m.put(STREAM + shard * SHARD + 0x68, bits + shard * 0x80);
        m.put(STREAM + shard * SHARD + 0x58, bits + 0x8_0000 + shard * 0x80);
    }
    m.put(STREAM + RESIDENT, bits + 0x10_0000);
    let store = OURS[1].at;
    scene.global(store + 8, 1000u32);
    scene.global(store + 0x10, MANY as u32);
    scene.global(store + 0x48, MANY as u32);
    scene.global(store + 0x38, bits + 0x20_0000);
    scene.global(store + 0x60, bits + 0x18_0000);
    scene.global(OURS[1].refused, bits + 0x1c_0000);
    far.bytes()[ends + 0x1c_0000..ends + 0x1e_0000].fill(0);
    m.put(TABLE, [base + OURS[0].at, 1000]);
    m.put(TABLE + 16, [base + store, 1000 + MANY]);
    m.put(TABLE + 32, [base + OTHER, 1100 + MANY]);
    scene.global(LISTED, 0u8);
    let mut places: Vec<usize> = (0..MANY * 4).collect();
    for i in (1..places.len()).rev() {
        places.swap(i, random.below(i + 1));
    }
    let objects: Vec<usize> = (0..MANY)
        .map(|i| {
            let [object, actor, model, set] = std::array::from_fn(|j| places[i * 4 + j] * APART);
            far.put(object + 0x20, far.at(model));
            far.put(object + 0x28, far.at(actor));
            far.put(actor + 0x138, 6u8);
            far.put(model + 0x78, i as u32);
            far.put(model + 0x83, [0u8, 0x0a]);
            far.put(set + 0x12, 2u16);
            far.put(ends + 0x20_0000 + i * 8, far.at(set));
            far.at(object)
        })
        .collect();
    let mut order = objects.clone();
    for i in (1..order.len()).rev() {
        order.swap(i, random.below(i + 1));
    }
    let pass = |function: &dyn Fn(usize, *mut u8) -> usize| {
        let mut loaded = 0;
        let from = std::time::Instant::now();
        let found = order.iter().filter(|&&object| function(object, &mut loaded) != 0).count();
        assert_eq!(found, MANY);
        from.elapsed().as_nanos() as f64 / MANY as f64
    };
    // SAFETY: the title's function and ours on the scene above.
    let title = |object, loaded: *mut u8| unsafe { theirs::<Light>(base, LIGHT.0)(object, loaded) };
    // SAFETY: as above.
    let ours = |object, loaded: *mut u8| unsafe { light(base, object, loaded) };
    let (mut a, mut b) = (f64::MAX, f64::MAX);
    for _ in 0..12 {
        a = a.min(pass(&title));
        b = b.min(pass(&ours));
    }
    println!("lights, out of cache: title {a:.1} ns, ours {b:.1} ns");
    let one = objects[0];
    let near = |function: &dyn Fn(usize, *mut u8) -> usize| {
        let mut loaded = 0;
        retail::time(|| {
            for _ in 0..100 {
                std::hint::black_box(function(one, &mut loaded));
            }
        }) / 100.0
    };
    println!("lights, in cache: title {:.1} ns, ours {:.1} ns", near(&title), near(&ours));
}
