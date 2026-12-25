//! `slots`: the 21 values an animated object puts into its entity's list.
//!
//! The title (0x2ba9ca0) adds them one by one: for each a call for its key,
//! one that makes room, one that writes, one for a digest that values of
//! this kind have none of. All 21 are of one size, so with room for them all
//! they are written in one loop and the list's head once behind it. A list
//! without that room gets them through the title's own function, which makes
//! more.
//!
//! What is written is the title's, byte for byte, so either way goes on from
//! the other at any call.
//!
//! Adapted from GPL-3.0 code of another project.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's objects throughout, as its own code reads them

use std::sync::atomic::{AtomicUsize, Ordering};

use super::{Code, Item, over, same, title};

static ITEM: Item = Item::new("slots");

/// The message that asks for the values.
const UPDATE: u8 = 8;
const SLOTS: usize = 21;
/// An entity's part that is not there.
const NONE: u8 = 0x1e;
/// What a value is: a pointer.
const KIND: u8 = 0x23;
const SIZE: usize = size_of::<Value>();

/// The layer an object shows, and whether that is another than before.
#[derive(Default)]
#[repr(C)]
struct Chosen {
    layer: u32,
    changed: u8,
}

/// A list of values, the last first in `memory`, which fills from its end.
#[repr(C)]
struct Values {
    _lookup: usize,
    memory: *mut u8,
    _digest: u64,
    kinds: u64,
    keys: u32,
    count: u16,
    used: u16,
    room: u16,
    serial: u16,
}

#[repr(C)]
struct Value {
    owner: u64,
    key: u32,
    serial: u16,
    size: u8,
    kind: u8,
    pointer: *mut u8,
}

const _: () = assert!(size_of::<Values>() == 0x30 && SIZE == 0x18);
const _: () = assert!(std::mem::offset_of!(Values, serial) == 0x2a && std::mem::offset_of!(Value, kind) == 0xf);

type Told = unsafe extern "win64" fn(*mut u8, u8, u8, *const u8);
type Rebuild = unsafe extern "win64" fn(*mut u8);
type Layer = unsafe extern "win64" fn(*mut u8, *mut Chosen);
type Add = unsafe extern "win64" fn(*mut Values, u32, *mut u8);

const TOLD: usize = 0x02ba_9ca0;
/// Makes an object's pointers again.
const REBUILD: usize = 0x02ba_9da0;
const LAYER: usize = 0x055b_51a0;
const ADD: usize = 0x04da_2cd0;
/// The key of each value.
const KEYS: usize = 0x0668_13d0;
/// Which row of an entity's parts is read now.
const ROW: usize = 0x0abb_e908;

/// Where the title's image is.
static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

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
unsafe fn read<T: Copy>(at: *const u8, offset: usize) -> T {
    unsafe { at.add(offset).cast::<T>().read_unaligned() }
}

/// Where the lists of the entity's part for `layer` are.
#[inline(always)]
unsafe fn holder(object: *mut u8, layer: u8) -> Option<*mut u8> {
    unsafe {
        let entity: *const u8 = read(object, 8);
        let row = 6 * usize::from(((BASE.load(Ordering::Relaxed) + ROW) as *const u8).read());
        let part: u8 = read(entity.wrapping_add(row).wrapping_offset(isize::from(layer as i8)), 0x19);
        if part == NONE {
            return None;
        }
        let part: *const u8 = read(entity, 0xa0 + 8 * usize::from(part));
        if part.is_null() {
            return None;
        }
        let holder: *mut u8 = read(part, 0x18);
        (!holder.is_null()).then_some(holder)
    }
}

unsafe fn fill(object: *mut u8, layer: u8) {
    unsafe {
        if read::<u8>(object, 0x104) == 1 {
            call::<Rebuild>(REBUILD)(object);
        }
        let Some(holder) = holder(object, layer) else {
            return;
        };
        let mut chosen = Chosen::default();
        call::<Layer>(LAYER)(object, &mut chosen);
        // What a value points to is a row for each layer, and says itself
        // whether the layer is new.
        let pointer = |index: usize| {
            let row: *mut u8 = read(object, 0x18 + 8 * index);
            if row.is_null() {
                return row;
            }
            let at = row.add(0x48 * chosen.layer as usize);
            at.add(0x44).write(chosen.changed);
            at
        };
        let list = || holder.add(0x18 + 0x30 * read::<u32>(holder, 0x10) as usize).cast::<Values>();
        let keys = (BASE.load(Ordering::Relaxed) + KEYS) as *const u32;
        let to = list();
        let (used, room, serial) = ((*to).used, (*to).room, (*to).serial);
        if usize::from(used) + SLOTS * SIZE > usize::from(room) {
            for index in 0..SLOTS {
                let pointer = pointer(index);
                call::<Add>(ADD)(list(), keys.add(index).read(), pointer);
            }
            return;
        }
        // Values go downwards from the end of the list's memory.
        let mut at = (*to).memory.add(usize::from(room)).sub(usize::from(used)).cast::<Value>();
        let mut held = (*to).keys;
        for index in 0..SLOTS {
            let pointer = pointer(index);
            let key = keys.add(index).read();
            held |= 1 << (key & 31);
            at = at.sub(1);
            // The three highest bits of the serial stay as they were there.
            let kept = (&raw const (*at).serial).read_unaligned() & 0xe000;
            at.write_unaligned(Value {
                owner: 0,
                key,
                serial: kept | serial.wrapping_add(index as u16 + 1) & 0xfff,
                size: SIZE as u8,
                kind: KIND,
                pointer,
            });
        }
        (*to).kinds |= 1 << KIND;
        (*to).keys = held;
        (*to).count = (*to).count.wrapping_add(SLOTS as u16);
        (*to).used = used + (SLOTS * SIZE) as u16;
        (*to).serial = serial & 0xf000 | serial.wrapping_add(SLOTS as u16) & 0xfff;
    }
}

unsafe extern "win64" fn hook(object: *mut u8, message: u8, layer: u8, more: *const u8) {
    unsafe {
        if message == UPDATE && ITEM.on() {
            fill(object, layer)
        } else {
            title::<Told>(&ORIGINAL)(object, message, layer, more)
        }
    }
}

/// # Safety
/// `base` is where the original image is mapped, and nothing of it runs yet.
pub(super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    const CODE: [Code; 6] = [
        Code(TOLD, 0x02ba_9d9b, "661a9e8ce80d89b74c6d6a975269819ac58a01cc509e6d49228454fa4d51b332"),
        // The key of a value, and the keys.
        Code(0x0483_8b30, 0x0483_8b41, "b5cc726310b9032496d93e2097285eff3b2c6f5a504de0769a007789b7718c89"),
        Code(KEYS, 0x0668_1424, "732a4c854010c0f29179ea98286b4e8afb4c0cf859cb628bce250b43a64f6bb0"),
        // What adds one, the digest of one, and which kinds have none.
        Code(ADD, 0x04da_2ed5, "74a9fd3c80f13d6a576fe7a9a6c4d1a3fb5e9f3c4f0ae00214ce506953422960"),
        Code(0x04da_2ee0, 0x04da_2f96, "00ed4d800ab0655dd09b37557f7e5de2f6632c1f28a7b97f6650a862be58b2f9"),
        Code(0x0676_c8cc, 0x0676_c8fc, "3dc92a1c9e2eb968786769ff9f63824e027388d40ac9c191a010177da7b0bf3c"),
    ];
    unsafe {
        same(base, &CODE)?;
        BASE.store(base, Ordering::Relaxed);
        // push r15; push r14; push r13
        over(base, TOLD, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], hook as *const () as usize, &ORIGINAL)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::ptr;

    use super::super::retail::{self, Land, Random, time};
    use super::*;

    thread_local! {
        static SEEN: RefCell<Vec<[u64; 3]>> = const { RefCell::new(Vec::new()) };
        /// Rows an object may point to.
        static ROWS: Cell<*mut u8> = const { Cell::new(ptr::null_mut()) };
        static CHOSEN: Cell<(u32, u8)> = const { Cell::new((0, 0)) };
        /// Memory for the lists that grow: what is left, and where.
        static HEAP: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    }

    fn see(what: u64, a: u64, b: u64) {
        SEEN.with_borrow_mut(|seen| seen.push([what, a, b]));
    }

    unsafe extern "win64" fn see_rebuild(object: *mut u8) {
        see(1, object as u64, 0);
        unsafe {
            // Other pointers, and the list and layer read behind it.
            for i in (0..SLOTS).step_by(3) {
                object.add(0x18 + 8 * i).cast::<*mut u8>().write(ROWS.get().add(0x480 * (SLOTS - i)));
            }
            object.add(0x104).write(0);
        }
    }
    unsafe extern "win64" fn see_layer(object: *mut u8, chosen: *mut Chosen) {
        see(2, object as u64, 0);
        let (layer, changed) = CHOSEN.get();
        unsafe { chosen.write(Chosen { layer, changed }) };
    }
    unsafe extern "win64" fn see_grow(size: usize) -> *mut u8 {
        let (left, at) = HEAP.get();
        let size = size.next_multiple_of(16);
        assert!(left >= size);
        HEAP.set((left - size, at + size));
        see(3, size as u64, at as u64);
        at as *mut u8
    }
    unsafe extern "win64" fn see_free(at: *mut u8) {
        see(4, at as u64, 0);
    }

    unsafe extern "win64" fn copy(to: *mut u8, from: *const u8, len: usize) -> *mut u8 {
        unsafe { ptr::copy(from, to, len) };
        to
    }

    fn image() -> usize {
        let image = retail::map();
        unsafe { install(image, 0) }.unwrap();
        for (at, to) in [
            (REBUILD, see_rebuild as *const () as usize),
            (LAYER, see_layer as *const () as usize),
            (0x0013_79f0, see_grow as *const () as usize),
            (0x0001_8ce0, see_free as *const () as usize),
        ] {
            let code = super::super::jump(to);
            unsafe { ptr::copy_nonoverlapping(code.as_ptr(), (image + at) as *mut u8, code.len()) };
        }
        // The import `memcpy`, for a list that grows.
        unsafe { ((image + 0x0679_4358) as *mut usize).write(copy as *const () as usize) };
        image
    }

    /// An object with an entity, and lists with `used` of `room` bytes taken.
    struct World {
        object: *mut u8,
        entity: *mut u8,
        part: *mut u8,
        holder: *mut u8,
        heap: (usize, usize),
    }

    const LISTS: usize = 3;

    impl World {
        unsafe fn new(land: &mut Land) -> World {
            let world = World {
                object: land.room(0x110),
                entity: land.room(0x900),
                part: land.room(0x20),
                holder: land.room(0x18 + 0x30 * LISTS),
                heap: (0x2_0000, land.room::<u8>(0x2_0000) as usize),
            };
            ROWS.set(land.room(0x480 * (SLOTS + 1)));
            unsafe {
                world.object.add(8).cast::<*mut u8>().write(world.entity);
                world.part.add(0x18).cast::<*mut u8>().write(world.holder);
                for list in 0..LISTS {
                    let list = &mut *world.holder.add(0x18 + 0x30 * list).cast::<Values>();
                    list.memory = land.room(0x1000);
                }
            }
            world
        }

        /// Everything drawn anew; whether the values have room.
        unsafe fn shuffle(&self, image: usize, random: &mut Random) -> (u8, bool) {
            unsafe {
                for i in 0..SLOTS {
                    let row = if random.below(5) == 0 { ptr::null_mut() } else { ROWS.get().add(0x480 * random.below(SLOTS)) };
                    self.object.add(0x18 + 8 * i).cast::<*mut u8>().write(row);
                }
                self.object.add(0x104).write([0, 0, 0, 1, 2][random.below(5)]);
                CHOSEN.set((random.below(15) as u32, random.below(3) as u8));
                let row = random.below(3);
                ((image + ROW) as *mut u8).write(row as u8);
                // (Before the entity's first row too: the layer has a sign.)
                let layer = random.below(8) as i32 - 2;
                let part = [0, 3, NONE - 1, NONE, 0x20, 0xff][random.below(6)];
                ptr::write_bytes(self.entity.add(0xa0), 0, 0x800);
                self.entity.offset(0x19 + 6 * row as isize + layer as isize).write(part);
                let held = [self.part, self.part, self.part, ptr::null_mut()][random.below(4)];
                self.entity.add(0xa0 + 8 * usize::from(part)).cast::<*mut u8>().write(held);
                let holder = if random.below(12) == 0 { ptr::null_mut() } else { self.holder };
                self.part.add(0x18).cast::<*mut u8>().write(holder);
                let list = random.below(LISTS);
                self.holder.add(0x10).cast::<u32>().write(list as u32);
                let list = &mut *self.holder.add(0x18 + 0x30 * list).cast::<Values>();
                for i in 0..0x1000 / 8 {
                    list.memory.cast::<u64>().add(i).write(random.next());
                }
                // Around the last size that has room, or any.
                let room = 0x100 * (1 + random.below(16));
                let needed = SLOTS * SIZE;
                let used = match random.below(3) {
                    0 if room >= needed => room - needed + 8 * random.below(3),
                    _ => 0x18 * random.below(room / 0x18 + 1),
                };
                let used = used.min(room);
                // Values of the size the list is made of, for when it grows.
                let count = used / SIZE;
                for i in 0..count {
                    let value = list.memory.add(room - used + SIZE * i).cast::<Value>();
                    (*value).size = SIZE as u8;
                    (*value).kind = [KIND, 0][usize::from(random.below(9) == 0)];
                }
                (list.used, list.room, list.count) = (used as u16, room as u16, count as u16);
                if random.below(8) == 0 && used + needed <= room {
                    list.count = 0xffff - random.below(30) as u16;
                }
                list.serial = random.next() as u16 & [0xffff, 0xbfff][random.below(2)];
                list.kinds = random.next() & random.next();
                list.keys = (random.next() & random.next()) as u32;
                list._digest = random.next();
                (layer as u8, used + needed <= room)
            }
        }
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn the_list_is_the_titles_byte_for_byte() {
        let image = image();
        let told: Told = unsafe { title(&ORIGINAL) };
        let mut random = Random(0x5107);
        let mut land = Land::new(1 << 19);
        let world = unsafe { World::new(&mut land) };
        let (mut fitted, mut grown, mut none) = (0, 0, 0);
        for case in 0..60_000 {
            let (layer, fits) = unsafe { world.shuffle(image, &mut random) };
            let before = land.words();
            let [title, ours] = [false, true].map(|ours| {
                land.put(&before);
                HEAP.set(world.heap);
                SEEN.with_borrow_mut(Vec::clear);
                unsafe { if ours { fill(world.object, layer) } else { told(world.object, UPDATE, layer, ptr::null()) } };
                (land.words(), SEEN.with_borrow_mut(std::mem::take))
            });
            assert_eq!(title.1, ours.1, "case {case}: other calls");
            if title.0 != ours.0 {
                let i = (0..title.0.len()).find(|&i| title.0[i] != ours.0[i]).unwrap();
                panic!("case {case}: {:#x} is {:#x} the title's way, {:#x} ours", 8 * i, title.0[i], ours.0[i]);
            }
            match () {
                _ if !title.1.iter().any(|seen| seen[0] == 2) => none += 1,
                _ if fits => fitted += 1,
                _ => grown += 1,
            }
        }
        // Any other message does nothing, through the hook as placed.
        let before = land.words();
        for message in (0..=255).filter(|&m| m != UPDATE) {
            unsafe { std::mem::transmute::<usize, Told>(image + TOLD)(world.object, message, 0, ptr::null()) };
        }
        assert!(land.words() == before);
        println!("60000 objects: {fitted} lists had room, {grown} had not, {none} objects without one");
        assert!(fitted > 10_000 && grown > 5_000 && none > 5_000);
    }

    #[test]
    #[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn times() {
        let image = image();
        let told: Told = unsafe { title(&ORIGINAL) };
        let mut random = Random(9);
        let mut land = Land::new(1 << 19);
        let world = unsafe { World::new(&mut land) };
        let layer = loop {
            let (layer, fits) = unsafe { world.shuffle(image, &mut random) };
            if fits && unsafe { holder(world.object, layer) }.is_some() {
                break layer;
            }
        };
        let list = unsafe { &raw mut *world.holder.add(0x18 + 0x30 * world.holder.add(0x10).cast::<u32>().read() as usize).cast::<Values>() };
        let (used, count) = unsafe { ((*list).used, (*list).count) };
        unsafe { world.object.add(0x104).write(0) };
        let [title, ours] = [false, true].map(|ours| {
            time(|| unsafe {
                SEEN.with_borrow_mut(Vec::clear);
                ((*list).used, (*list).count) = (used, count);
                if ours { fill(world.object, layer) } else { told(world.object, UPDATE, layer, ptr::null()) }
            })
        });
        println!("21 values: title {title:.0} ns, ours {ours:.0} ns");
    }
}
