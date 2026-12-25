//! What the tests of the parts share: the original image with every part in
//! it, its code run at the very calls that were changed, and entities made up
//! for it. And that the image takes every part.
//!
//! The title's functions around a hook reach far into the title's data; where
//! a test has none for them, a function of its own stands [`instead`] of them,
//! put there after the parts were compared and placed.

use super::*;
use crate::title_tasks::retail::{Aligned, Frame, map, run, stop};

/// Held by each test that goes by the statics of the parts, of which a
/// process has one.
pub(super) fn alone() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The image with every part in it, `sound` too.
pub(super) fn image() -> usize {
    let image = map();
    BASE.store(image, Relaxed);
    place_all(image, 0..PARTS.len());
    image
}

/// Compares the code of all parts, and then places them in this order.
fn place_all(image: usize, order: impl Iterator<Item = usize>) {
    for part in &PARTS {
        // SAFETY: a copy of the image of the test's own, that nothing runs.
        assert_eq!(unsafe { part.holds(image) }, Ok(()), "{}", part.name);
    }
    for i in order {
        // SAFETY: as above.
        assert_eq!(unsafe { (PARTS[i].place)(image) }, Ok(()), "{}", PARTS[i].name);
    }
}

/// Compares the code of a part in `image`, and places it.
fn put(part: &Part, image: usize) -> Result<(), String> {
    // SAFETY: a copy of the image of the test's own, that nothing runs.
    unsafe { part.holds(image).and_then(|()| (part.place)(image)) }
}

/// Sets a global of `image`.
pub(super) fn set<T>(image: usize, rva: usize, value: T) {
    // SAFETY: the tests' own copy of the image, all of it writable.
    unsafe { ((image + rva) as *mut T).write_unaligned(value) }
}

/// Puts `function` in place of the title's at `rva`.
pub(super) fn instead(image: usize, rva: usize, function: usize) {
    set(image, rva, jump(function));
}

/// Runs the call at `rva` with its four first arguments, and gives RAX.
///
/// # Safety
/// What it calls takes them.
pub(super) unsafe fn call(image: usize, rva: usize, arguments: [usize; 4]) -> u64 {
    // SAFETY: by contract.
    unsafe { stretch(image, rva, rva + 5, |frame| {
        for (register, argument) in [1, 2, 8, 9].into_iter().zip(arguments) {
            frame.regs[register] = argument as u64;
        }
    }) }
}

/// Runs the title's code from `from` to `to`, and gives RAX.
///
/// # Safety
/// It gets there with what `fill` puts into the registers.
pub(super) unsafe fn stretch(image: usize, from: usize, to: usize, fill: impl FnOnce(&mut Frame)) -> u64 {
    let mut frame = Frame::new();
    fill(&mut frame);
    // What stands behind the stretch goes back, for the next to run.
    // SAFETY: by contract.
    unsafe {
        let behind = ((image + to) as *const [u8; 14]).read_unaligned();
        stop(image + to);
        run(image + from, &mut frame);
        set(image, to, behind);
    }
    frame.regs[0]
}

/// Memory of a test's own, from a 32-byte boundary, for one of the title's
/// things.
pub(super) struct Block(Aligned<u8>);

impl Block {
    pub(super) fn new(len: usize) -> Block {
        Block(Aligned::new(vec![0; len]))
    }

    pub(super) fn at(&self) -> usize {
        self.0.as_ptr() as usize
    }

    pub(super) fn put<T: Copy>(&self, offset: usize, value: T) {
        assert!(offset + size_of::<T>() <= self.0.len());
        // SAFETY: inside the block; the title's code writes there as well.
        unsafe { ((self.at() + offset) as *mut T).write_unaligned(value) }
    }

    pub(super) fn get<T: Copy>(&self, offset: usize) -> T {
        assert!(offset + size_of::<T>() <= self.0.len());
        // SAFETY: inside the block.
        unsafe { ((self.at() + offset) as *const T).read_unaligned() }
    }
}

/// An entity of `kind`, number `index` of its kind, `metres` from the middle
/// along x, in the cell it is in there.
pub(super) fn entity(kind: u8, index: u32, metres: f32) -> Block {
    let entity = Block::new(0x200);
    entity.put(0x30, kind);
    entity.put(0x9c, u32::from(kind) << 17 | index);
    move_to(&entity, metres);
    entity
}

pub(super) fn move_to(entity: &Block, metres: f32) {
    let cell = (metres / SECTOR).round();
    entity.put(0x70, [metres - cell * SECTOR, 0.0f32, 0.0]);
    entity.put(0x7c, [cell as i16, 0]);
}

/// The marks of a kind's entities by the four views, in `image`.
pub(super) struct Marks(Block);

impl Marks {
    pub(super) fn new(image: usize, kind: u8) -> Marks {
        let marks = Block::new(0x1000);
        set(image, VIEWED + usize::from(kind) * 16, marks.at());
        Marks(marks)
    }

    pub(super) fn put(&self, index: u32, views: u32) {
        let (at, shift) = (index as usize / 8 * 4, index % 8 * 4);
        self.0.put(at, self.0.get::<u32>(at) & !(0xf << shift) | views << shift);
    }
}

/// The clocks of `image` in a frame of `step` seconds, and its camera in the
/// middle.
pub(super) fn clocks(image: usize, frame: u32, step: f32) {
    set(image, FRAME, frame);
    set(image, TURN, frame);
    set(image, REAL_STEP, step);
    set(image, GAME_STEP, step);
    set(image, VIEW + 0x90, 50.0f32);
}

/// A pool of components, all of them taken.
pub(super) struct Components {
    _items: Vec<u8>,
    _states: Vec<u32>,
    _pool: Block,
}

/// Has the global at `rva` name a pool of `items`, each `stride` bytes; they
/// are copied, and the first is at the address given back.
pub(super) fn pool(image: usize, rva: usize, stride: usize, items: usize) -> (Components, Vec<usize>) {
    let bytes = vec![0u8; stride * items + 32];
    let states = vec![0x8000_0000u32; items.max(1)];
    let pool = Block::new(0x40);
    let first = (bytes.as_ptr() as usize).next_multiple_of(32);
    pool.put(0, first);
    pool.put(8, stride as u32);
    pool.put(0xc, items as u32);
    pool.put(0x28, states.as_ptr());
    pool.put(0x30, 0x8000_0000u32);
    set(image, rva, pool.at());
    let places = (0..items).map(|i| first + i * stride).collect();
    (Components { _items: bytes, _states: states, _pool: pool }, places)
}

/// Writes into a component a test has the address of.
pub(super) fn poke<T>(at: usize, offset: usize, value: T) {
    // SAFETY: a component of the test's own, larger than the offset.
    unsafe { ((at + offset) as *mut T).write_unaligned(value) }
}

pub(super) fn peek<T: Copy>(at: usize, offset: usize) -> T {
    // SAFETY: as above.
    unsafe { ((at + offset) as *const T).read_unaligned() }
}

const PAGE: usize = 0x1000;

/// The bytes of the whole image.
fn bytes<'a>(image: usize, len: usize) -> &'a [u8] {
    // SAFETY: mapped, and nothing writes there while the test reads.
    unsafe { std::slice::from_raw_parts(image as *const u8, len) }
}

/// Where two images differ, as the first byte of each run of bytes that do,
/// with gaps of less than four between them.
fn changed(a: &[u8], b: &[u8]) -> Vec<usize> {
    let mut found: Vec<usize> = Vec::new();
    let mut last = usize::MAX;
    for (page, (a, b)) in a.chunks(PAGE).zip(b.chunks(PAGE)).enumerate() {
        if a == b {
            continue;
        }
        for i in 0..a.len() {
            if a[i] != b[i] {
                let at = page * PAGE + i;
                if last == usize::MAX || at - last > 4 {
                    found.push(at);
                }
                last = at;
            }
        }
    }
    found
}

/// The image takes every part; the places each changes are as many as it
/// says, and with a byte of any of them, or of any code it compares, changed
/// before, it is refused and changes nothing.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn the_original_image_takes_every_part() {
    let _alone = alone();
    // How many places, and one inside each stretch of code compared.
    let parts: [(&str, usize, &[usize]); 8] = [
        (
            "people",
            4,
            &[
                0x0500_7800, 0x0500_7900, 0x0014_1400, 0x054a_6900, 0x04da_6560, 0x0500_8100, 0x0506_4fa0,
                0x0500_1c00, 0x04ec_a700, 0x04ec_a900,
            ],
        ),
        ("effects", 6, &[0x04ec_12e0]),
        ("drivers", 1, &[0x0103_2b00, 0x0103_3000, 0x02e2_a800, 0x055c_5f00, 0x055c_5f28]),
        (
            "vehicles",
            19,
            &[
                0x0103_3000, 0x04da_4b00, 0x04da_4700, 0x04e2_a200, 0x04ec_e570, 0x03d4_4000, 0x037e_c000,
                0x03d1_6e00, 0x03d1_9f00, 0x04ee_7000, 0x0528_e400, 0x04eb_be00, 0x0086_1000, 0x037e_7d30,
                0x03d5_8e00, 0x04fd_ad90, 0x050e_68c0, 0x0518_c800,
            ],
        ),
        (
            "parts",
            2,
            &[0x010a_c700, 0x0111_3600, 0x03d1_5d00, 0x03ae_2180, 0x04f2_b100, 0x053d_3cd4, 0x04ed_a3c0],
        ),
        ("distant", 2, &[0x04ec_8c00, 0x04ec_8e00, 0x04e6_6e00, 0x04e6_6e40]),
        ("textures", 1, &[0x0220_2300, 0x0062_ba00]),
        (
            "sound",
            6 + 77,
            &[0x006e_3bc0, 0x0274_1ff0, 0x0274_2020, 0x0047_bad0, 0x0054_7b10, 0x0067_ec60, 0x0274_2060],
        ),
    ];
    let len = 0x0abd_0000;
    let (original, image) = (map(), map());
    let (original, whole) = (bytes(original, len), bytes(image, len));
    let restore = |from: &[usize]| {
        for &at in from {
            // SAFETY: the test's own copy, that nothing runs.
            unsafe { std::ptr::copy_nonoverlapping(original[at..].as_ptr(), (image + at) as *mut u8, 16) };
        }
    };
    BASE.store(image, Relaxed);
    for part in &PARTS {
        let (name, places, inside) = parts.into_iter().find(|p| p.0 == part.name).unwrap();
        assert_eq!(put(part, image), Ok(()), "{name}");
        let sites = changed(original, whole);
        assert_eq!(sites.len(), places, "{name}: {sites:x?}");
        assert!(put(part, image).is_err(), "{name} is never placed twice");
        restore(&sites);
        assert!(original == whole, "{name}");
        for &at in sites.iter().chain(inside) {
            let byte = (image + at) as *mut u8;
            // SAFETY: inside the test's own copy, that nothing runs.
            let flip = || unsafe { *byte ^= 0x40 };
            flip();
            assert!(put(part, image).is_err(), "{name}: {at:#x}");
            flip();
            assert!(original == whole, "{name}: {at:#x} left something behind");
        }
    }
    // And all of them beside each other, compared before any is placed, as in
    // a run, and in any order.
    let places: usize = parts.iter().map(|p| p.1).sum();
    for backwards in [false, true] {
        place_all(image, (0..PARTS.len()).map(|i| if backwards { PARTS.len() - 1 - i } else { i }));
        let sites = changed(original, whole);
        assert_eq!(sites.len(), places);
        restore(&sites);
    }
}

/// As a run does it: compared, then what is under `CAIPI_TITLE_TASKS` placed, then
/// the parts, with the sound only where the run starts with `Full`.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn a_run_compares_before_the_others_and_places_after_them() {
    let _alone = alone();
    use caipi_hle::fast_simulation::{set as choose, status};
    let len = 0x0abd_0000;
    let original = map();
    // SAFETY: Windows', which any thread may call; read once, below.
    unsafe { std::env::set_var("CAIPI_TITLE_TASKS", "1") };
    for (choice, sound) in [(None, false), (Some(1.0), false), (Some(2.0), true)] {
        choose(choice);
        let image = map();
        let others = map();
        let compared = compare(TITLE_IMAGE_BLAKE3, image);
        assert!(bytes(original, len) == bytes(image, len), "comparing changes nothing");
        crate::title_tasks::install(TITLE_IMAGE_BLAKE3, image);
        crate::title_tasks::install(TITLE_IMAGE_BLAKE3, others);
        compared.install();
        let of = |image| changed(bytes(original, len), bytes(image, len)).len();
        assert!(of(others) >= 5, "{} places of theirs", of(others));
        assert_eq!(of(image) - of(others), 35 + if sound { 83 } else { 0 }, "{choice:?}");
        assert_eq!(status(), "", "{choice:?}");
    }
    // Chosen only now, without a clock for the sound.
    let image = map();
    choose(None);
    compare(TITLE_IMAGE_BLAKE3, image).install();
    choose(Some(2.0));
    assert!(status().contains("sound"));
    // Another title is left alone.
    let image = map();
    compare("0000", image).install();
    assert!(bytes(original, len) == bytes(image, len));
    assert!(status().contains("unavailable"));
}

mod full;
mod people;
mod street;
