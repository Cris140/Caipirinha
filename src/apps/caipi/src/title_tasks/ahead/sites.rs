//! The places in the title's loops the stubs are called from, and what each
//! stub asks for.
//!
//! At each site its comment says what the loop walks. A stub loads only what
//! the loop, or what it calls for the item, loads of that same item under the
//! tests repeated here, or a field of an object the loop reads anyway; every
//! other address is only hinted, null or not. Hints a few items apart go in
//! levels: far ahead the item, nearer what it points to.
//!
//! Adapted from GPL-3.0 code whose stubs load further along each chain and
//! leave it to a signal handler when that goes wrong.

use super::code::*;
use super::{End, Site};
use crate::title_tasks::Code as Stretch;

/// The end of the list of visible objects the drawing walks.
const VISIBLE_END: usize = 0x0957_f170;
/// 24-byte rows of the weights of instances.
const WEIGHTS: usize = 0x0752_89b0;
/// The meshes whose batches have parts of their own.
const MESHED: usize = 0x0011_6200;

/// The visible objects, 32 bytes each: `{entity, distance, flags at 0xc,
/// views at 0x10, ..}`. The loop takes an entry whose views meet its own and
/// whose flag 1 says it has an entity, never null, and reads `[entity +
/// 0x28]`, the model.
fn visible(c: &mut Code, item: u8, [one, two]: [u8; 2], views: Result<u8, Mem>, model: &[i32]) {
    c.global(two, VISIBLE_END);
    c.address(one, at(item, 0x100));
    c.compare(one, two);
    c.leave(If::AtLeast);
    c.load(one, at(one, 0));
    c.touch(at(one, 0x28));
    c.touch(at(one, 0x90));
    c.step();
    c.address(one, at(item, 0x80));
    c.compare(one, two);
    c.leave(If::AtLeast);
    c.load(two, at(one, 0x10));
    c.shift_right(two, 8);
    match views {
        Ok(held) => c.test(two, held),
        Err(mem) => c.test_mem(two, mem),
    }
    c.leave(If::Zero);
    c.test_bits(at(one, 0xc), 1);
    c.leave(If::Zero);
    c.load(one, at(one, 0));
    c.follow(one, 0x28);
    for &line in model {
        c.touch(at(one, line));
    }
}

/// A pool of the title's: items `[0]` of `[8]` bytes each, and at `[0x28]` a
/// word an item, all bits of the mask `[0x30]` set while it lives. Leaves the
/// pool in R10 and the words in R11 for [`pooled`].
fn pool(c: &mut Code, rva: usize) {
    c.global(R10, rva);
    c.load(R11, at(R10, 0));
    c.test(R11, R11);
    c.stop(If::Zero);
    c.load(R11, at(R10, 0x28));
}

/// RAX: the item `ahead` places on in a list of 16-bit numbers, if the list
/// goes that far and the item lives; the loop makes the same two tests.
/// Changes RCX.
fn pooled(c: &mut Code, [list, index, count]: [u8; 3], ahead: i32) {
    c.address(RAX, at(index, ahead));
    c.compare(RAX, count);
    c.leave(If::AtLeast);
    c.load(RCX, at(list, 0));
    c.load_u16(RAX, by(RCX, RAX, 2, 0));
    c.load_u32(RCX, by(R11, RAX, 4, 0));
    c.not_u32(RCX);
    c.test_mem_u32(RCX, at(R10, 0x30));
    c.leave(If::NotZero);
    c.multiply(RAX, at(R10, 8));
    c.add(RAX, at(R10, 0));
}

/// The entity the item in `from` belongs to.
fn owner(c: &mut Code, to: u8, from: u8) {
    c.load(to, at(from, 8));
    c.aligned(to);
    c.leave(If::Zero);
}

/// The skeletons of a job: `[item + 0x30]` is the one posed, and the loop's
/// first call reads the fields of its entity.
fn skeletons(c: &mut Code) {
    const WALK: [u8; 3] = [R12, RBX, R13];
    pool(c, 0x099a_ad80);
    pooled(c, WALK, 6);
    c.touch(at(RAX, 0x8));
    c.touch(at(RAX, 0x30));
    c.step();
    pooled(c, WALK, 4);
    c.load(RCX, at(RAX, 0x30));
    c.touch(at(RCX, 0x18));
    c.touch(at(RCX, 0xa0));
    owner(c, RCX, RAX);
    c.touch(at(RCX, 0));
    c.touch(at(RCX, 0x9c));
    c.touch(at(RCX, 0xd8));
    c.step();
    pooled(c, WALK, 2);
    c.load(RCX, at(RAX, 0x30));
    c.follow(RCX, 0xa0);
    c.touch(at(RCX, 0x18));
    c.touch(at(RCX, 0x119));
    owner(c, RCX, RAX);
    c.load(RCX, at(RCX, 0xd8));
    c.touch(at(RCX, 0x10));
}

/// What moves of a job; the loop's call reads the item's own bytes, then
/// `[entity + 0x20]`, its kind.
fn movement(c: &mut Code) {
    const WALK: [u8; 3] = [R15, R12, R13];
    pool(c, 0x099a_b2f0);
    pooled(c, WALK, 5);
    for line in [0x8, 0x298, 0x4c0, 0x4ec] {
        c.touch(at(RAX, line));
    }
    c.step();
    pooled(c, WALK, 3);
    owner(c, RAX, RAX);
    c.touch(at(RAX, 0x20));
    c.touch(at(RAX, 0x70));
    c.step();
    pooled(c, WALK, 1);
    owner(c, RAX, RAX);
    c.load(RAX, at(RAX, 0x20));
    c.touch(at(RAX, 0x84));
}

/// The things attached to entities: `[item + 0x70]` holds `[item + 0x6c]`
/// parts of 0x28 bytes, and the entity's row of the table of transforms names
/// the pieces the loop's calls read.
fn attachments(c: &mut Code) {
    const WALK: [u8; 3] = [R13, R14, R15];
    /// The table of the entities of kind 2: columns a row, rows, pieces.
    const COLUMNS: usize = 0x0abb_dfe4;
    const ROWS: usize = 0x0abb_dff0;
    const PIECES: usize = 0x0abb_e000;
    /// RDX: the row of the entity in RAX.
    fn row(c: &mut Code) {
        c.load_u32(RDX, at(RAX, 0x9c));
        c.copy_u32(RCX, RDX);
        c.keep_bits(RCX, 0x3e_0000);
        c.compare_to(RCX, 0x4_0000);
        c.leave(If::NotZero);
        c.keep_bits(RDX, 0x1_ffff);
        c.image(RCX, COLUMNS);
        c.multiply(RDX, at(RCX, 0));
        c.global(RCX, ROWS);
        c.address(RDX, by(RCX, RDX, 2, 0));
    }
    pool(c, 0x099a_b2e0);
    pooled(c, WALK, 7);
    c.touch(at(RAX, 0x8));
    c.touch(at(RAX, 0x63));
    c.step();
    pooled(c, WALK, 6);
    c.load(RCX, at(RAX, 0x70));
    for line in [0x8, 0x40, 0x80] {
        c.touch(at(RCX, line));
    }
    owner(c, RAX, RAX);
    for line in [0x20, 0x9c, 0xf8] {
        c.touch(at(RAX, line));
    }
    c.step();
    pooled(c, WALK, 4);
    owner(c, RDX, RAX);
    c.load(RCX, at(RDX, 0x28));
    c.touch(at(RCX, 0x20));
    c.load(RCX, at(RDX, 0x20));
    c.touch(at(RCX, 0x30));
    c.load_u32(RDX, at(RAX, 0x6c));
    c.load(RCX, at(RAX, 0x70));
    for part in 0..4 {
        c.compare_to(RDX, part);
        c.leave(If::NotAbove);
        c.load(RAX, at(RCX, part as i32 * 0x28 + 8));
        c.touch(at(RAX, 0x10));
    }
    c.step();
    pooled(c, WALK, 5);
    owner(c, RAX, RAX);
    row(c);
    c.touch(at(RDX, 0x18));
    c.step();
    pooled(c, WALK, 3);
    owner(c, RAX, RAX);
    row(c);
    c.global(RCX, PIECES);
    for (kind, line) in [(0xc, 0), (0xd, 0xba), (0x12, 0x10)] {
        c.load_u16(RAX, at(RDX, kind * 2));
        c.multiply(RAX, at(RCX, kind * 0x10 + 8));
        c.add(RAX, at(RCX, kind * 0x10));
        c.touch(at(RAX, line));
    }
}

/// A list of pointers in a row: index and count in registers, 64 bits.
fn listed(c: &mut Code, to: u8, [list, index, count]: [u8; 3], ahead: i32) {
    c.address(to, at(index, ahead));
    c.compare(to, count);
    c.leave(If::AtLeast);
    c.load(to, by(list, to, 8, 0));
}

/// The columns of a structure of arrays at row `row`: `(field, bytes a row)`.
/// Its fields are loaded, the rows hinted.
fn columns(c: &mut Code, table: u8, row: u8, spare: u8, columns: &[(i32, u8)]) {
    // The first is of twelve bytes a row.
    c.load(spare, at(table, 0));
    c.address(spare, by(spare, row, 4, 0));
    c.touch(by(spare, row, 8, 0));
    for &(field, wide) in columns {
        c.load(spare, at(table, field));
        c.touch(by(spare, row, wide, 0));
    }
}

/// The shape of lights: positions and seven arrays more.
const LIGHT_SHAPE: [(i32, u8); 7] =
    [(0x10, 4), (0x20, 4), (0x40, 4), (0x50, 2), (0x60, 2), (0x70, 2), (0x80, 2)];

/// The lights placed, 32 bytes each from RBX: `{block, shape, places, ..,
/// row at 0x1c}`, R12 the offset of the one before the next, up to `[rsp +
/// 0x138]`. The loop skips an entry with no block or no shape, or whose row
/// is not below their counts, and reads the rest from their arrays.
fn lights(c: &mut Code) {
    const BLOCK: [(i32, u8); 7] =
        [(0x10, 4), (0x40, 1), (0x50, 1), (0x60, 4), (0x30, 1), (0x90, 1), (0x80, 4)];
    fn near(c: &mut Code, gap: i32) {
        c.address(R10, at(R12, gap));
        c.compare_mem(R10, stack(0x138));
        c.leave(If::AtLeast);
    }
    near(c, 0xc0);
    c.load(RCX, by(RBX, R12, 1, 0xc0));
    for line in [0, 0x40, 0x80] {
        c.touch(at(RCX, line));
    }
    c.load(RCX, by(RBX, R12, 1, 0xc8));
    for line in [0, 0x40, 0x80, 0x130] {
        c.touch(at(RCX, line));
    }
    c.step();
    near(c, 0x60);
    c.load_u16(RDX, by(RBX, R12, 1, 0x7c));
    c.load(RCX, by(RBX, R12, 1, 0x60));
    c.needs(RCX);
    c.load(RBP, by(RBX, R12, 1, 0x68));
    c.needs(RBP);
    columns(c, RCX, RDX, R10, &BLOCK);
    columns(c, RBP, RDX, R10, &LIGHT_SHAPE);
    c.step();
    near(c, 0x20);
    c.load_u16(RDX, by(RBX, R12, 1, 0x3c));
    c.load(RCX, by(RBX, R12, 1, 0x20));
    c.needs(RCX);
    // Its place: `[block + 0x80]` has as many as the 16 bits behind it say.
    c.load_u16(R10, at(RCX, 0x88));
    c.compare_u32(RDX, R10);
    c.leave(If::AtLeast);
    c.load(RCX, at(RCX, 0x80));
    c.load_u16(RDX, by(RCX, RDX, 4, 0));
    c.load(RCX, by(RBX, R12, 1, 0x30));
    c.needs(RCX);
    c.load(R10, at(RCX, 0x10));
    c.touch(by(R10, RDX, 4, 0));
    c.load(R10, at(RCX, 0));
    c.shift_left(RDX, 4);
    c.touch(by(R10, RDX, 1, 0));
}

/// The glows, 16 bytes each from RSI to `[rsp + 0x58]`: `{shape, .., row at
/// 0xc}`, the shape never null.
fn glows(c: &mut Code) {
    c.address(RAX, at(RSI, 0x60));
    c.compare_mem(RAX, stack(0x58));
    c.leave(If::AtLeast);
    c.load(RCX, at(RAX, 0));
    for line in [0, 0x40, 0x80, 0x130] {
        c.touch(at(RCX, line));
    }
    c.step();
    c.address(RAX, at(RSI, 0x30));
    c.compare_mem(RAX, stack(0x58));
    c.leave(If::AtLeast);
    c.load_u16(RDX, at(RAX, 0xc));
    c.load(RCX, at(RAX, 0));
    c.needs(RCX);
    columns(c, RCX, RDX, RAX, &LIGHT_SHAPE);
}

/// The groups of what is shown: 32 bytes each in `[rcx]`, R15 the one at
/// hand, R14 from one to the next, EAX in all. `[item + 0x20]` is the shape,
/// but not in kinds 2 and 3, and `[shape + 0xa8]` its mask of groups.
fn groups(c: &mut Code) {
    fn item(c: &mut Code, ahead: u8) {
        c.address_u32(R9, by(R15, R14, ahead, 0));
        c.compare_u32(R9, RAX);
        c.leave(If::AtLeast);
        c.shift_left(R9, 5);
        c.load(R10, by(RCX, R9, 1, 0));
    }
    item(c, 4);
    c.touch(at(R10, 0x20));
    c.step();
    item(c, 2);
    c.load(R10, at(R10, 0x20));
    c.touch(at(R10, 0xa8));
    c.step();
    item(c, 1);
    c.load_u8(R11, at(R10, 0x30));
    c.keep_bits(R11, 0xfe);
    c.compare_to(R11, 2);
    c.leave(If::Zero);
    c.load(R10, at(R10, 0x20));
    c.follow(R10, 0xa8);
    c.load_u16(R11, by(RCX, R9, 1, 0x1e));
    c.keep_bits(R11, 0x1f);
    c.lowest_bit(R11);
    c.multiply_by(R11, R12);
    c.shift_right(R11, 5);
    c.touch(by(R10, R11, 4, 0));
    c.touch(by(R10, R11, 4, 0x40));
}

/// The parts of what is worn, pointers from `[r14 + 0x18]`, RBP the offset of
/// the one at hand and R13 that of the end. The loop calls the method at 0xd0
/// of each; the one named here reads the meshes of `[part + 0x70]` where
/// `[part + 0x18]` is set and the part is not of kind 2.
fn worn(c: &mut Code) {
    fn part(c: &mut Code, ahead: i32) {
        c.address(RCX, at(RBP, 8 * ahead));
        c.compare(RCX, R13);
        c.leave(If::AtLeast);
        c.load(RAX, by(R14, RCX, 1, 0x18));
    }
    part(c, 2);
    for line in [0, 0x3c, 0x70] {
        c.touch(at(RAX, line));
    }
    c.step();
    part(c, 1);
    c.load(RCX, at(RAX, 0));
    c.load(RCX, at(RCX, 0xd0));
    c.image(R10, MESHED);
    c.compare(RCX, R10);
    c.leave(If::NotZero);
    c.load(RCX, at(RAX, 0x18));
    c.needs(RCX);
    c.load_u8(RCX, at(RAX, 0x3c));
    c.compare_to(RCX, 2);
    c.leave(If::Zero);
    c.load(RAX, at(RAX, 0x70));
    c.follow(RAX, 8);
    c.touch(at(RAX, 0x8c));
}

/// The lists of lamps: pointers in the one list at 0x849bc90, RBX the one at
/// hand and RDI the end. The loop reads `[lamp + 0xe8]` and `[lamp + 0xe0]`.
fn lamps(c: &mut Code) {
    c.global(RAX, 0x0849_bc90);
    listed(c, RCX, [RAX, RBX, RDI], 4);
    c.touch(at(RCX, 0x34));
    c.touch(at(RCX, 0xe0));
    c.step();
    listed(c, RCX, [RAX, RBX, RDI], 2);
    c.load(R10, at(RCX, 0xe8));
    c.touch(at(R10, 0x34));
    c.touch(at(R10, 0x9c));
    c.load(R10, at(RCX, 0xe0));
    c.touch(at(R10, 0xa0));
}

/// The members of a group, 32-bit numbers from R14 to `[rsp + 0x20]`, in a
/// pool tested as the loop tests it.
fn members(c: &mut Code) {
    fn member(c: &mut Code, ahead: i32) {
        c.address(RCX, at(R14, 4 * ahead));
        c.compare_mem(RCX, stack(0x20));
        c.leave(If::AtLeast);
        c.load_u32(RCX, at(RCX, 0));
        c.keep_bits(RCX, 0x1_ffff);
    }
    c.global(RAX, 0x0a04_ec10);
    member(c, 3);
    c.multiply(RCX, at(RAX, 8));
    c.add(RCX, at(RAX, 0));
    for line in [0xabc, 0xc28, 0xc64, 0xc98] {
        c.touch(at(RCX, line));
    }
    c.step();
    member(c, 1);
    c.load(R10, at(RAX, 0x28));
    c.load_u32(R10, by(R10, RCX, 4, 0));
    c.not_u32(R10);
    c.test_mem_u32(R10, at(RAX, 0x30));
    c.leave(If::NotZero);
    c.load(R10, at(RAX, 0));
    c.needs(R10);
    c.multiply(RCX, at(RAX, 8));
    c.address(RCX, by(RCX, R10, 1, 0));
    for field in [0xc38, 0xc30, 0xc28] {
        c.load(R10, at(RCX, field));
        c.touch(at(R10, 0));
    }
}

/// The fragments of a grid of lights, pointers from RAX, EBX the one at hand
/// and `[rsp + 0xb0]` the end. One that is there and has anything (`[4]`) is
/// read at the same place of three lists more.
fn fragments(c: &mut Code) {
    fn fragment(c: &mut Code, ahead: i32) {
        c.address_u32(RCX, at(RBX, ahead));
        c.compare_mem_u32(RCX, stack(0xb0));
        c.leave(If::AtLeast);
        c.load(RDX, by(RAX, RCX, 8, 0));
    }
    fragment(c, 4);
    c.touch(at(RDX, 0));
    c.step();
    fragment(c, 2);
    c.follow(RDX, 8);
    c.touch(at(RDX, 0));
    c.step();
    fragment(c, 1);
    c.needs(RDX);
    c.load_u32(RDX, at(RDX, 4));
    c.needs(RDX);
    c.global(RDX, 0x0898_2178);
    c.load(RDX, by(RDX, RCX, 8, 0));
    c.touch(at(RDX, 0));
    c.shift_left(RCX, 4);
    for list in [0x0898_2198, 0x0898_21b8] {
        c.global(RDX, list);
        c.load(RDX, by(RDX, RCX, 1, 8));
        c.touch(at(RDX, 0));
    }
}

/// A copy of EBP bytes from RDI to RSI: its first 256, 512 or 1024, as many as
/// it is long, and what it is told in RBX.
fn copied(c: &mut Code) {
    for (from, to, more) in [(0, 4, 0x100), (4, 8, 0x200), (8, 16, 0)] {
        for line in from..to {
            c.touch_to_write(at(RSI, 0x40 * line));
            c.touch(at(RDI, 0x40 * line));
        }
        if from == 0 {
            c.touch(at(RBX, 0));
            c.touch(at(RBX, 0x40));
        }
        if more != 0 {
            c.compare_to(RBP, more);
            c.stop(If::NotAbove);
        }
    }
}

/// The objects a view builds its draws from, `{object, ..}` of 16 bytes, R14
/// the offset of the one at hand and 12, in the list `[rbx]`, with ESI left.
/// The loop calls a method of each, which reads all over the object.
fn meshes(c: &mut Code) {
    fn object(c: &mut Code, ahead: u8) {
        c.compare_to(RSI, u32::from(ahead));
        c.leave(If::NotAbove);
        c.load(RAX, at(RBX, 0));
        c.load(RAX, by(RAX, R14, 1, i32::from(ahead) * 0x10 - 0xc));
    }
    object(c, 4);
    for line in [0x00, 0xc0, 0x125, 0x138, 0x220, 0x260, 0x2c0, 0x300, 0x33f] {
        c.touch(at(RAX, line));
    }
    c.touch_to_write(at(RAX, 0x2b0));
    c.step();
    object(c, 2);
    c.load(RCX, at(RAX, 8));
    c.touch(at(RCX, 0x10));
    c.touch(at(RCX, 0x50));
    c.load(RCX, at(RAX, 0x298));
    c.touch(at(RCX, 0));
}

/// The objects whose boxes are made again: a bit each, R13 the bit at hand of
/// the word R14 of the words at RBX, of the pool at RDI. The next bit of the
/// same word is looked for; the loop makes the same tests of its object and
/// calls what reads its model (0x110) first.
fn scenes(c: &mut Code) {
    c.load_u32(RAX, by(RBX, R14, 4, 0));
    c.address_u32(RCX, at(R13, 1));
    c.shift_right_by(RAX, RAX, RCX);
    c.test(RAX, RAX);
    c.leave(If::Zero);
    c.lowest_bit(RAX);
    c.address_u32(RAX, by(RAX, RCX, 1, 0));
    c.address_u32(RAX, by(R12, RAX, 1, 0));
    c.load(RCX, at(RDI, 0x28));
    c.load_u32(RCX, by(RCX, RAX, 4, 0));
    c.not_u32(RCX);
    c.test_mem_u32(RCX, at(RDI, 0x30));
    c.leave(If::NotZero);
    c.load(RCX, at(RDI, 0));
    c.needs(RCX);
    c.multiply(RAX, at(RDI, 8));
    c.address(RAX, by(RAX, RCX, 1, 0));
    c.touch(at(RAX, 0));
    c.touch_to_write(at(RAX, 0xe0));
    c.load(RCX, at(RAX, 0x110));
    c.touch(at(RCX, 0x90));
    c.load(RCX, at(RAX, 0x20));
    c.touch(at(RCX, 0x30));
}

/// Every site, by the weight of its waits in the original's measure (12/22) from
/// `programs` to `asked`; behind them the hints of its whole-function jobs.
pub(super) static SITES: [Site; 46] = [
    // The program and the state of one draw, two pointers of what the
    // function is given; it reads both when the draw has anything to set.
    Site {
        name: "programs",
        at: 0x0003_3cd0,
        old: &[0x48, 0x89, 0x54, 0x24, 0x38],
        // Up to where caipi's own pieces of this function start.
        within: Stretch(0x0003_3cc0, 0x0003_3ec3, "a88fd5ba62c3e0734e7de603de8cbbefee9b00e55184c19eae9b89254b3b8c35"),
        free: &[RAX],
        end: End::As(|c| c.store(stack(0x38), RDX)),
        ahead: |c| {
            c.load(RAX, at(RCX, 0x8));
            c.touch(at(RAX, 0x18));
            c.load(RAX, at(RCX, 0x40));
            c.follow(RAX, 0);
            c.touch(at(RAX, 0x28));
        },
    },
    Site {
        name: "copied",
        at: 0x048a_db2b,
        old: &[0x45, 0x31, 0xff, 0x8a, 0x48, 0x0c],
        within: Stretch(0x048a_db00, 0x048a_db9e, "234e38be58c97af1b61ad47b377fce29b7ca7f820598d6ba79f9fa5b810fcf93"),
        free: &[R10],
        end: End::Old,
        ahead: copied,
    },
    Site {
        name: "lights",
        at: 0x04e4_fa20,
        old: &[0x49, 0x83, 0xc4, 0x20, 0x4c, 0x39, 0xa4, 0x24, 0x38, 0x01, 0x00, 0x00],
        within: Stretch(0x04e4_f7f0, 0x04e5_0628, "b51fc5d49d194b44120abf38748288d94b52d47f658a43779a8b6e7d8048d379"),
        free: &[RCX, RDX, RBP, R10],
        end: End::As(|c| {
            c.add_u8(R12, 0x20);
            c.compare_mem_with(stack(0x138), R12);
        }),
        ahead: lights,
    },
    // One who wears parts, of a list of pointers: RBX the offset of the one
    // at hand, `[rbp + 0x20]` that of the end. What is called reads the count
    // at 0x14 and the first part at 0x18.
    Site {
        name: "wearers",
        at: 0x0164_97de,
        old: &[0x48, 0x8b, 0x55, 0x18, 0x48, 0x8b, 0x45, 0xf8],
        within: Stretch(0x0164_8f60, 0x0164_a1b9, "2c02e24701e0901f96a9d02e37353d109eaf06c57e0b953e4bf6793690b2a7f1"),
        free: &[RAX, RCX],
        end: End::Old,
        ahead: |c| {
            c.load(RAX, at(RBP, -8));
            c.address(RCX, at(RBX, 8));
            c.compare_mem(RCX, at(RBP, 0x20));
            c.leave(If::AtLeast);
            c.load(RCX, by(RAX, RCX, 1, 0));
            c.needs(RCX);
            c.touch(at(RCX, 0x14));
            c.touch(at(RCX, 0x99));
            c.load(RAX, at(RCX, 0x18));
            c.touch(at(RAX, 0));
        },
    },
    Site {
        name: "worn",
        at: 0x050b_4787,
        old: &[0x4d, 0x8b, 0x64, 0x2e, 0x18],
        within: Stretch(0x050b_4750, 0x050b_48b6, "ca4e55b416f0c4ee47e1d9269f70c1543957534273fd57e0ded575f70f1d98e0"),
        free: &[RAX, RCX, R10],
        end: End::Old,
        ahead: worn,
    },
    // The instances of a list, 32-bit numbers from R13, RSI the offset of the
    // one at hand and R12 the end: their rows of weights.
    Site {
        name: "weights",
        at: 0x0557_b2b0,
        old: &[0x41, 0x8b, 0x4c, 0x35, 0x00],
        within: Stretch(0x0557_b220, 0x0557_b33f, "43c52128ce2bc4bc8ff49b680200e042cf696a95b94acefad53fe65ee4c83aa0"),
        free: &[RAX, RCX],
        end: End::Old,
        ahead: |c| {
            c.address(RAX, at(RSI, 0x30));
            c.compare(RAX, R12);
            c.leave(If::AtLeast);
            c.load_u32(RAX, by(R13, RAX, 1, 0));
            c.global(RCX, WEIGHTS);
            c.address(RAX, by(RAX, RAX, 2, 0));
            c.address(RAX, by(RCX, RAX, 8, 0));
            c.touch(at(RAX, 0));
            c.touch(at(RAX, 0x14));
        },
    },
    // Resources gathered on the stack, pointers from R15, R14 the one at hand
    // and RSI the count. The original stub's place moves RSP; this is the call
    // behind it, which reads each at 0x7e to 0xfe.
    Site {
        name: "resources",
        at: 0x0042_e965,
        old: &[0xe8, 0xc6, 0xba, 0x9a, 0x04],
        within: Stretch(0x0042_e750, 0x0042_ea13, "2b39154c809972b6d555e79581f1a91b4055ff8b2d23f3c1a18372759630bb93"),
        free: &[RAX],
        end: End::Call(0x04dd_a430),
        ahead: |c| {
            listed(c, RAX, [R15, R14, RSI], 2);
            for line in [0x10, 0x5c, 0x88, 0xd4] {
                c.touch(at(RAX, line));
            }
            c.step();
            listed(c, RAX, [R15, R14, RSI], 1);
            c.load(RAX, at(RAX, 0x10));
            c.touch(at(RAX, 0x10));
        },
    },
    // A block taken from a free list, about to be written.
    Site {
        name: "blocks",
        at: 0x04da_2de2,
        old: &[0x41, 0x0f, 0xb7, 0x4e, 0x2a],
        within: Stretch(0x04da_2d90, 0x04da_2e26, "7978352ea10e6d22f3523d92ebd4083d483b02305d5151de1b8a6367cb65ddf8"),
        free: &[RCX],
        end: End::Old,
        ahead: |c| {
            c.touch_to_write(at(RAX, 0x40));
            c.touch_to_write(at(RAX, 0x80));
        },
    },
    // A list of `[rdi + 4]` pointers at `[rdi + 8]`, RBX the one at hand; the
    // loop calls a method of each its mask names.
    Site {
        name: "materials",
        at: 0x04e6_6e60,
        old: &[0x48, 0x8b, 0x47, 0x08, 0x48, 0x89, 0xf2],
        within: Stretch(0x04e6_6e10, 0x04e6_6e8e, "04b6e59982e9ad2bf81bff494524717cfb14987a8b0683d98e60065c21bf68df"),
        free: &[RAX, RCX],
        end: End::Old,
        ahead: |c| {
            for ahead in [1, 2] {
                c.address_u32(RAX, at(RBX, ahead));
                c.compare_mem_u32(RAX, at(RDI, 4));
                c.leave(If::AtLeast);
                c.load(RCX, at(RDI, 8));
                c.load(RCX, by(RCX, RAX, 8, 0));
                c.touch(at(RCX, 0));
                c.step();
            }
        },
    },
    Site {
        name: "fragments",
        at: 0x04d9_c5f4,
        old: &[0x4c, 0x8b, 0x24, 0xd8, 0x4d, 0x85, 0xe4],
        within: Stretch(0x04d9_c460, 0x04d9_d6f2, "0c7c49233d6b6d45e281aeed60c73fa50a16d2dcf40da11765d05a7197844372"),
        free: &[RCX, RDX],
        end: End::Old,
        ahead: fragments,
    },
    // The parts of a shape from its last to its first: pointers from RAX, RCX
    // the offset of the one at hand. A null one is skipped; its box is at
    // 0x20.
    Site {
        name: "parts",
        at: 0x0538_3480,
        old: &[0x4c, 0x8b, 0x14, 0x08, 0x4d, 0x85, 0xd2],
        within: Stretch(0x0538_3290, 0x0538_3ba0, "d3fe80866de21d019c4f9b56e08ebaacd3606ef7aa65dc7eba5a9787b3d83db2"),
        free: &[R10],
        end: End::Old,
        ahead: |c| {
            c.compare_to(RCX, 0x60);
            c.leave(If::Below);
            c.load(R10, by(RAX, RCX, 1, -0x60));
            c.touch(at(R10, 0x20));
        },
    },
    // Visible objects again, RDI the entry behind the one at hand and RSI the
    // end; the loop calls a method of the model of each, which reads the
    // entity's shape (0x20). The original stub's place holds a branch; this one
    // is where the loop reads the model.
    Site {
        name: "models",
        at: 0x0267_86a0,
        old: &[0x48, 0x8b, 0x4a, 0x28, 0x48, 0x8b, 0x01],
        within: Stretch(0x0267_8660, 0x0267_86bd, "4afc6cfcfc94c468cf723742c29673806b283ff3496551c779a090b0258cbbfb"),
        free: &[RAX, R10],
        end: End::Old,
        ahead: |c| {
            for ahead in [0xe0, 0x60] {
                c.address(RAX, at(RDI, ahead));
                c.compare(RAX, RSI);
                c.leave(If::AtLeast);
                c.test_bits(at(RAX, 0xc), 1);
                c.leave(If::Zero);
                c.load(RAX, at(RAX, 0));
                if ahead == 0xe0 {
                    c.touch(at(RAX, 0x20));
                } else {
                    c.needs(RAX);
                    c.load(R10, at(RAX, 0x28));
                    c.touch(at(R10, 0));
                    c.load(R10, at(RAX, 0x20));
                    c.touch(at(R10, 0x5c));
                    c.touch(at(R10, 0x84));
                }
                c.step();
            }
        },
    },
    Site {
        name: "skeletons",
        at: 0x03d8_ab78,
        old: &[0x49, 0x8b, 0x04, 0x24, 0x44, 0x0f, 0xb7, 0x34, 0x58],
        within: Stretch(0x03d8_ab4f, 0x03d8_ad53, "77fcc69fa51bdb83d76d5ae35e392a8429836ff9dde2855303572ae99377ac31"),
        free: &[RAX, RCX, R10, R11],
        end: End::Old,
        ahead: skeletons,
    },
    // Draws of 32 bytes in `[r15 + 0x28]`, R14 the one at hand of `[r15 +
    // 0x24]` and RSI its offset and 0x1e: its two objects.
    Site {
        name: "draws",
        at: 0x050e_d100,
        old: &[0x49, 0x8b, 0x47, 0x28, 0x4c, 0x8b, 0x6c, 0x30, 0xea],
        within: Stretch(0x050e_cfd0, 0x050e_d6bb, "d03e4b7877851b2105e31b643771c975271f12f240a3170bd42173f5e211365c"),
        free: &[RAX, RCX, RDX],
        end: End::Old,
        ahead: |c| {
            c.address_u32(RAX, at(R14, 8));
            c.compare_mem_u32(RAX, at(R15, 0x24));
            c.leave(If::NotLess);
            c.load(RCX, at(R15, 0x28));
            c.load(RDX, by(RCX, RSI, 1, 0xea));
            c.touch_to_write(at(RDX, 0x12b));
            c.load(RDX, by(RCX, RSI, 1, 0xe2));
            c.touch(at(RDX, 0x30));
            c.touch(at(RDX, 0x96));
        },
    },
    // A stack of nodes, `[rsi + 0xc8]`, EDI on it: the one below the top.
    Site {
        name: "nodes",
        at: 0x0074_05a5,
        old: &[0x4c, 0x8b, 0xbe, 0xc8, 0x00, 0x00, 0x00],
        within: Stretch(0x0074_0520, 0x0074_0bb6, "b6fd3ca08d7ed19ff0d1542afb2a6f4cae66147b28089eb918f0aa59f9131e85"),
        free: &[RAX, RCX],
        end: End::Old,
        ahead: |c| {
            c.copy_u32(RCX, RDI);
            c.compare_to(RCX, 2);
            c.leave(If::Below);
            c.load(RAX, at(RSI, 0xc8));
            c.load(RAX, by(RAX, RCX, 8, -0x10));
            c.touch(at(RAX, 0));
        },
    },
    // Pointers from RSI, RDI the offset of the one at hand and R13 the end:
    // the loop reads the model (0x28), if there is one, and the shape (0x20).
    Site {
        name: "boxes",
        at: 0x0326_ebd0,
        old: &[0x4c, 0x8b, 0x3c, 0x3e, 0x49, 0x8b, 0x47, 0x28],
        within: Stretch(0x0326_eb80, 0x0326_eddd, "8daf9bd2d7352c8aef2f801dfe22f20d5e7e5590d4ef155b3d4fafa447652e06"),
        free: &[RAX, RCX, RDX],
        end: End::Old,
        ahead: |c| {
            for ahead in [0x60, 0x30] {
                c.address(RAX, at(RDI, ahead));
                c.compare(RAX, R13);
                c.leave(If::AtLeast);
                c.load(RCX, by(RSI, RAX, 1, 0));
                if ahead == 0x60 {
                    c.touch(at(RCX, 0x20));
                } else {
                    c.load(RDX, at(RCX, 0x28));
                    c.touch(at(RDX, 0x12a));
                    c.load(RDX, at(RCX, 0x20));
                    c.touch(at(RDX, 0x5c));
                }
                c.step();
            }
        },
    },
    Site {
        name: "visible 1",
        at: 0x0260_1bd0,
        old: &[0x49, 0x8b, 0x4d, 0x10, 0x48, 0xc1, 0xe9, 0x08],
        within: Stretch(0x0260_1a20, 0x0260_254b, "9926a5555446013a339a69c66de46eb20767f9449de1f72ff67750561b74db9e"),
        free: &[RCX, R10],
        end: End::Old,
        ahead: |c| visible(c, R13, [RCX, R10], Ok(RDI), &[0x14, 0x138]),
    },
    Site {
        name: "attachments",
        at: 0x03d9_0ac6,
        old: &[0x49, 0x8b, 0x45, 0x00, 0x48, 0x8b, 0x15, 0x0f, 0xa8, 0xc1, 0x05],
        within: Stretch(0x03d9_0a5e, 0x03d9_0d94, "8cc7a2fae67066b4e1fee99296f6da0d99029cac02ce7f33e740fd1064978bee"),
        free: &[RAX, RCX, RDX, R10, R11],
        end: End::As(|c| {
            c.load(RAX, at(R13, 0));
            c.global(RDX, 0x099a_b2e0);
        }),
        ahead: attachments,
    },
    Site {
        name: "visible 2",
        at: 0x025f_7a3f,
        old: &[0x49, 0x8b, 0x4f, 0x10, 0x48, 0xc1, 0xe9, 0x08],
        within: Stretch(0x025f_7910, 0x025f_add4, "0922622b96c73d9534474a4de09476ae921f21979089dd771744938e24ca5e3e"),
        free: &[RCX, RDX],
        end: End::Old,
        ahead: |c| visible(c, R15, [RCX, RDX], Err(stack(0xd0)), &[0, 0xa4]),
    },
    Site {
        name: "groups",
        at: 0x0556_3cec,
        old: &[0x45, 0x89, 0xfb, 0x49, 0xc1, 0xe3, 0x05],
        within: Stretch(0x0556_3be0, 0x0556_3de0, "5770a5b928475a47e465d16773356d05b641ef020f9796d2e3df58f12fd0ffe6"),
        free: &[R10, R9, R11],
        end: End::Old,
        ahead: groups,
    },
    // What is shown, 24 bytes each from `r12 + r15 * 8`, EBX left with the
    // one at hand: the loop reads 0x90 of the object, then what 0xe0 and
    // 0xe8 point to.
    Site {
        name: "shown",
        at: 0x0055_0c21,
        old: &[0x4b, 0x8b, 0x3c, 0xfc, 0x48, 0x8b, 0x87, 0xe8, 0x00, 0x00, 0x00],
        within: Stretch(0x0055_0bb0, 0x0055_0d04, "21b841ac8a87b9b930641532300972a1ac2627ca0ac2e6273f84edea9a96e7bb"),
        free: &[RAX, RCX],
        end: End::Old,
        ahead: |c| {
            c.compare_to(RBX, 8);
            c.leave(If::NotAbove);
            c.load(RAX, by(R12, R15, 8, 8 * 24));
            c.touch(at(RAX, 0x90));
            c.touch(at(RAX, 0xe0));
            c.step();
            c.compare_to(RBX, 4);
            c.leave(If::NotAbove);
            c.load(RAX, by(R12, R15, 8, 4 * 24));
            c.load(RCX, at(RAX, 0xe0));
            for line in [0x68, 0x98, 0xf0] {
                c.touch(at(RCX, line));
            }
            c.load(RCX, at(RAX, 0xe8));
            for line in [0, 0x20, 0x9c] {
                c.touch(at(RCX, line));
            }
        },
    },
    Site {
        name: "visible 3",
        at: 0x025f_aeaf,
        old: &[0x49, 0x8b, 0x4e, 0x10, 0x48, 0xc1, 0xe9, 0x08],
        within: Stretch(0x025f_ade0, 0x025f_c3ca, "436c1fb4802a6eb04adc147d61145bb9c3d0472e99746f7a65a008b3259326ed"),
        free: &[RCX, R11],
        end: End::Old,
        ahead: |c| visible(c, R14, [RCX, R11], Ok(R10), &[0x14, 0x138, 0x32c]),
    },
    Site {
        name: "movement",
        at: 0x03d8_03c6,
        old: &[0x49, 0x8b, 0x07, 0x48, 0x8b, 0x15, 0x20, 0xaf, 0xc2, 0x05],
        within: Stretch(0x03d8_02d0, 0x03d8_04dd, "af6f96fb68efb4983a152863ff5eed0fcdfd3fe8564d7c2b5c762245191eb054"),
        free: &[RAX, RCX, R10, R11],
        end: End::As(|c| {
            c.load(RAX, at(R15, 0));
            c.global(RDX, 0x099a_b2f0);
        }),
        ahead: movement,
    },
    // A block of eight lines just taken, which the loop fills.
    Site {
        name: "blended",
        at: 0x04dc_ee48,
        old: &[0x48, 0x89, 0xc7, 0x48, 0x63, 0x86, 0x40, 0x02, 0x00, 0x00],
        within: Stretch(0x04dc_ee00, 0x04dc_f89d, "f8bd04881b1ab057c448e745130e5a8e22a5a936b58e779a6a17c4857a551594"),
        free: &[RCX],
        end: End::Old,
        ahead: |c| {
            for line in 0..8 {
                c.touch_to_write(at(RAX, 0x40 * line));
            }
        },
    },
    // A list linked by the first word of each, two functions alike.
    Site {
        name: "linked 1",
        at: 0x04e9_b4b2,
        old: &[0x49, 0x8b, 0x4f, 0x08, 0x41, 0x8b, 0x57, 0x10],
        within: Stretch(0x04e9_b480, 0x04e9_b515, "bc15d4ec6ffb0cda2c02d52b86ced1ae30c16b9038de2cfa1c3998b5b167acfa"),
        free: &[RAX],
        end: End::Old,
        ahead: linked,
    },
    Site {
        name: "linked 2",
        at: 0x050b_89a2,
        old: &[0x49, 0x8b, 0x4f, 0x08, 0x41, 0x8b, 0x57, 0x10],
        within: Stretch(0x050b_8970, 0x050b_8a02, "ecd7fcded3fc865a2fc8ac83109e1bf688af6c4ea776b0a0e1ae84d48c7d40e3"),
        free: &[RAX],
        end: End::Old,
        ahead: linked,
    },
    // Meshes of 64 bytes from R14, ESI the one at hand of `[r13 + 0x10]`:
    // the vertices of each (0x28), null or not.
    Site {
        name: "vertices",
        at: 0x0483_461c,
        old: &[0x4d, 0x8b, 0x66, 0x28, 0x4d, 0x85, 0xe4],
        within: Stretch(0x0483_4530, 0x0483_47b0, "1c46b7da51732f69b536f5c2bbaa28a9d0fc447ccef389eb3bcdd4cc8a782388"),
        free: &[RAX],
        end: End::Old,
        ahead: |c| {
            c.address_u32(RAX, at(RSI, 2));
            c.compare_mem_u32(RAX, at(R13, 0x10));
            c.leave(If::NotLess);
            c.load(RAX, at(R14, 0xa8));
            for line in [0, 0x40, 0x80] {
                c.touch(at(RAX, line));
            }
        },
    },
    // Boxes of 64 bytes in the order of a list of 16-bit numbers, RAX the
    // place of it a thread took and `[0x8982264]` the end.
    Site {
        name: "sorted boxes",
        at: 0x0545_b2bc,
        old: &[0x48, 0x8b, 0x0d, 0xa5, 0x6f, 0x52, 0x03],
        within: Stretch(0x0545_b0f0, 0x0545_b7a4, "5619e95d9f11b3890d7a5125dadd966b818bd63d5c257ccd879e7d27a657a153"),
        free: &[RCX, R10, R11],
        end: End::As(|c| c.global(RCX, 0x0898_2268)),
        ahead: |c| {
            const ROWS: usize = 0x0898_2238;
            c.image(R10, ROWS);
            for ahead in [6, 10] {
                c.address_u32(RCX, at(RAX, ahead));
                c.compare_mem_u32(RCX, at(R10, 0x0898_2264 - ROWS as i32));
                c.leave(If::AtLeast);
                c.load(R11, at(R10, 0x0898_2268 - ROWS as i32));
                c.load_u16(RCX, by(R11, RCX, 2, 0));
                c.shift_left(RCX, 6);
                c.add(RCX, at(R10, 0));
                c.touch(at(RCX, 0));
                c.step();
            }
        },
    },
    // The conditions of a rule: `[rdi + 0x18]` pointers at `[rdi + 0x10]`,
    // ECX the one at hand; the loop calls a method of each until one holds.
    Site {
        name: "conditions",
        at: 0x04e6_e4fa,
        old: &[0x48, 0x8b, 0x47, 0x10, 0x89, 0xc9],
        within: Stretch(0x04e6_e4e0, 0x04e6_e529, "f862a82c8716a2df21af68843c1bdb719123a53fdb427b48aa23d83bd54ada4f"),
        free: &[RAX, R10, R11],
        end: End::Old,
        ahead: |c| {
            c.load(R11, at(RDI, 0x10));
            for ahead in [2, 1] {
                c.address_u32(R10, at(RCX, ahead));
                c.load_u16(RAX, at(RDI, 0x18));
                c.compare_u32(R10, RAX);
                c.leave(If::AtLeast);
                c.load(RAX, by(R11, R10, 8, 0));
                c.touch(at(RAX, 0));
                if ahead == 1 {
                    c.load(RAX, at(RAX, 0));
                    c.touch(at(RAX, 0x20));
                }
                c.step();
            }
        },
    },
    Site {
        name: "lamps",
        at: 0x0327_de82,
        old: &[0x48, 0x8b, 0x05, 0x07, 0xde, 0x21, 0x05],
        within: Stretch(0x0327_dd30, 0x0327_e30a, "fc23797796e7a68546e9d6250c8951e59f27d874843ece209324dc9ef1d19887"),
        free: &[RAX, RCX, R10],
        end: End::As(|c| c.global(RAX, 0x0849_bc90)),
        ahead: lamps,
    },
    Site {
        name: "members",
        at: 0x04a7_1066,
        old: &[0x48, 0x8b, 0x05, 0xa3, 0xdb, 0x5d, 0x05],
        within: Stretch(0x04a7_0890, 0x04a7_15c6, "0fcdf6553927eefa623c433f0fd9f64f1f4b90fb201ad6828f6d8bc4f2441238"),
        free: &[RAX, RCX, R10],
        end: End::As(|c| c.global(RAX, 0x0a04_ec10)),
        ahead: members,
    },
    // Requests, pointers in `[rbx]`, R15 the one at hand and EDI the count;
    // the loop reads the first word of each and what it points to.
    Site {
        name: "requests",
        at: 0x0022_5289,
        old: &[0x48, 0x8b, 0x03, 0x48, 0x89, 0xf2],
        within: Stretch(0x0022_51e0, 0x0022_52b6, "1908e963bfcd504a9b9b4e4332d3ad230fabb51353e455a9ffb3760c57dc3a4a"),
        free: &[RAX, RCX],
        end: End::Old,
        ahead: |c| {
            c.load(RAX, at(RBX, 0));
            for ahead in [2, 1] {
                c.address_u32(RCX, at(R15, ahead));
                c.compare_u32(RCX, RDI);
                c.leave(If::AtLeast);
                c.load(RCX, by(RAX, RCX, 8, 0));
                if ahead == 1 {
                    c.load(RCX, at(RCX, 0));
                }
                c.touch(at(RCX, 0));
                c.step();
            }
        },
    },
    // Records of 80 bytes in a row, 0x40 of the one at hand at R13: the third on.
    Site {
        name: "records",
        at: 0x04f4_fe95,
        old: &[0x41, 0x80, 0x7d, 0xdc, 0x01],
        within: Stretch(0x04f4_fbd0, 0x04f5_0516, "7376a612f7820485728befa7bab7b97b87aab215cf3b2a9d6def2540af1a64d2"),
        free: &[R10],
        end: End::Old,
        ahead: |c| {
            c.touch(at(R13, 0xc0));
            c.touch(at(R13, 0x100));
        },
    },
    Site {
        name: "glows",
        at: 0x04dd_445b,
        old: &[0x4c, 0x8b, 0x3e, 0x44, 0x0f, 0xb7, 0x66, 0x0c],
        within: Stretch(0x04dd_4340, 0x04dd_4812, "f2cf43f791ce887671aa2182771ec51eb997e69b31edfe9886b755e73d81aa90"),
        free: &[RAX, RCX, RDX],
        end: End::Old,
        ahead: glows,
    },
    // Rows of ten bytes in `[rsi + 0x1d8]`, R12 the offset of the one at hand
    // and R15 the end: each begins with the number of 64 bytes at `[rsi +
    // 0x1e8]`.
    Site {
        name: "rows",
        at: 0x04e7_2ebd,
        old: &[0x4c, 0x8b, 0x8e, 0xd8, 0x01, 0x00, 0x00],
        within: Stretch(0x04e7_2e10, 0x04e7_2fc8, "3049702d5c595fdfc360c49c55b58333e7725591bd05d0cb972227f218b80d85"),
        free: &[RAX, RCX],
        end: End::Old,
        ahead: |c| {
            c.address(RAX, at(R12, 60));
            c.compare(RAX, R15);
            c.leave(If::AtLeast);
            c.load(RCX, at(RSI, 0x1d8));
            c.load_u16(RCX, by(RCX, RAX, 1, 0));
            c.shift_left(RCX, 6);
            c.add(RCX, at(RSI, 0x1e8));
            c.touch(at(RCX, 0x1d));
            c.touch(at(RCX, 0x3f));
        },
    },
    // Counters, `[rcx + 0x3c]` pointers at `[rcx + 0x40]`, RDX the one at
    // hand; the loop writes each.
    Site {
        name: "counters",
        at: 0x0500_a154,
        old: &[0x4c, 0x8b, 0x41, 0x40, 0x4d, 0x8b, 0x04, 0xd0],
        within: Stretch(0x0500_a130, 0x0500_a1f0, "802b2b7da86cd88be1d1c1d40a36ee46894ef7cc3273d1db1fb2df4698a1aa8b"),
        free: &[R8, R9],
        end: End::Old,
        ahead: |c| {
            c.address(R9, at(RDX, 12));
            c.compare_mem_u32(R9, at(RCX, 0x3c));
            c.leave(If::NotLess);
            c.load(R8, at(RCX, 0x40));
            c.load(R8, by(R8, R9, 8, 0));
            for line in [0x70, 0xa0, 0xc9] {
                c.touch_to_write(at(R8, line));
            }
        },
    },
    // Pointers from R13, R12 the offset of the one at hand and RBP the end;
    // a null one is skipped.
    Site {
        name: "asked",
        at: 0x04ec_fd00,
        old: &[0x4f, 0x8b, 0x7c, 0x25, 0x00],
        within: Stretch(0x04ec_fc10, 0x04ec_fdb8, "572500474b46d336b881bb2327f5abdef1790c65977f98c41fbb36d5be93f992"),
        free: &[RAX],
        end: End::Old,
        ahead: |c| {
            c.address(RAX, at(R12, 0x20));
            c.compare(RAX, RBP);
            c.leave(If::AtLeast);
            c.load(RAX, by(R13, RAX, 1, 0));
            c.touch(at(RAX, 0));
        },
    },
    // The items of a pool by their number, EDI the one at hand: ten lines of
    // the one two places on. No pointer of it is read.
    Site {
        name: "items",
        at: 0x0030_1731,
        old: &[0x4c, 0x8b, 0x46, 0x28, 0x89, 0xfa],
        within: Stretch(0x0030_1700, 0x0030_1812, "3b50874b09d0e8cf468214af8989eee302c08a20ef0faef597162e6d02225dce"),
        free: &[RCX],
        end: End::Old,
        ahead: |c| {
            c.address_u32(RCX, at(RDI, 2));
            c.multiply(RCX, at(RSI, 8));
            c.add(RCX, at(RSI, 0));
            for line in [0x41, 0x290, 0x2c4, 0x324, 0x354, 0x384, 0x3b4, 0x414, 0x444, 0xc45] {
                c.touch(at(RCX, line));
            }
        },
    },
    // A stack of `{pointer, ..}` of 16 bytes, just popped at R8; `[rcx + 8]`
    // is the block it is in, whose first record lies 0x10 behind its start.
    Site {
        name: "collected",
        at: 0x0508_5f35,
        old: &[0x4c, 0x89, 0x0a, 0x48, 0x8b, 0x40, 0xf8],
        within: Stretch(0x0508_5f20, 0x0508_604e, "0526e720c7eda527b536e4d727a071771c7f22949904c52ef8ed805c70e52a5c"),
        free: &[R10, R11],
        end: End::Old,
        ahead: |c| {
            c.load(R11, at(RCX, 8));
            c.address(R11, at(R11, 0x10));
            for back in [0x10, 0x20, 0x30, 0x40] {
                c.address(R10, at(R8, -back));
                c.compare(R10, R11);
                c.leave(If::Below);
                c.load(R10, at(R10, 0));
                c.touch(at(R10, 0));
                c.touch(at(R10, 0x40));
            }
        },
    },
    // Fading objects, 32 bytes each from RDI to RSI. The title asks for the
    // objects themselves eight at a time; what is called for each reads the
    // one it hangs on (0x80) first, at 0x91. (`native_jobs/body/fades.rs`)
    Site {
        name: "fading",
        at: 0x04e6_9e00,
        old: &[0x48, 0x8d, 0x57, 0x10, 0x49, 0x89, 0xd8, 0x41, 0x89, 0xe9],
        within: Stretch(0x04e6_9da0, 0x04e6_9e6c, "18de5c7e8d17385c360f07fef4e509158ebb12be4a61607a6262e53511bd87ad"),
        free: &[RDX],
        end: End::Old,
        ahead: |c| {
            c.address(RDX, at(RDI, 0x40));
            c.compare(RDX, RSI);
            c.leave(If::AtLeast);
            c.load(RDX, at(RDX, 0));
            c.follow(RDX, 0x80);
            c.touch(at(RDX, 0x91));
        },
    },
    // Visible objects whose materials are marked, RBX the entry behind the
    // one at hand of the list `{R8, EAX of them}`. The loop goes on only with
    // an entry of its views (RDI) and with an entity, then reads the list of
    // materials 0x18 into the model, if there is one.
    // (`native_jobs/body/marks.rs` and `ahead`)
    Site {
        name: "marked",
        at: 0x04e6_6dd5,
        old: &[0x48, 0x8b, 0x4b, 0xf0, 0x48, 0xc1, 0xe9, 0x08],
        within: Stretch(0x04e6_6d30, 0x04e6_6e10, "d10333e755f7481f3fc1099619024450273d06be67031e595871ba72de2f087c"),
        free: &[RCX, RDX, R10],
        end: End::Old,
        ahead: |c| {
            c.copy_u32(R10, RAX);
            c.shift_left(R10, 5);
            c.address(R10, by(R10, R8, 1, 0));
            for ahead in [0xe0, 0x60, 0x20] {
                c.address(RCX, at(RBX, ahead));
                c.compare(RCX, R10);
                c.leave(If::AtLeast);
                if ahead != 0xe0 {
                    c.load(RDX, at(RCX, 0x10));
                    c.shift_right(RDX, 8);
                    c.test(RDX, RDI);
                    c.leave(If::Zero);
                }
                c.test_bits(at(RCX, 0xc), 1);
                c.leave(If::Zero);
                c.load(RCX, at(RCX, 0));
                if ahead == 0xe0 {
                    c.touch(at(RCX, 0x28));
                } else {
                    c.follow(RCX, 0x28);
                    if ahead == 0x60 {
                        c.touch(at(RCX, 0x18));
                    } else {
                        c.needs(RCX);
                        c.load(RCX, at(RCX, 0x20));
                        c.touch(at(RCX, 0));
                    }
                }
                c.step();
            }
        },
    },
    // The lights mounted on an entity: pointers from RBX, R14 the offset of
    // the one at hand and RDI the end; the loop calls for each that moves
    // what reads its shape (0xe0). (`native_jobs/decide/mounts.rs`)
    Site {
        name: "mounted",
        at: 0x04eb_75d3,
        old: &[0x4a, 0x8b, 0x0c, 0x33, 0xf6, 0x81, 0xf9, 0x00, 0x00, 0x00, 0x80],
        within: Stretch(0x04eb_75a0, 0x04eb_7614, "cd0791825ad214610ac24f5014916e8ab57c7374389480484ae046ed2af6ce68"),
        free: &[RCX, R10],
        end: End::Old,
        ahead: |c| {
            for ahead in [2, 1] {
                c.address(R10, at(R14, 8 * ahead));
                c.compare(R10, RDI);
                c.leave(If::AtLeast);
                c.load(R10, by(RBX, R10, 1, 0));
                if ahead == 2 {
                    for line in [0x40, 0xc0, 0x100] {
                        c.touch(at(R10, line));
                    }
                } else {
                    c.load(R10, at(R10, 0xe0));
                    c.touch(at(R10, 0));
                    c.touch(at(R10, 0x100));
                }
                c.step();
            }
        },
    },
    // (`native_jobs/body/boxes.rs`)
    Site {
        name: "scenes",
        at: 0x04ea_f2d3,
        old: &[0x48, 0x8b, 0x47, 0x28, 0x48, 0x8b, 0x0f],
        within: Stretch(0x04ea_f250, 0x04ea_f34c, "d1697974b44d66fc4e8bc1e51b3986ef619f30a899c0f6b350e5f4f6e98425bb"),
        free: &[RAX, RCX],
        end: End::Old,
        ahead: scenes,
    },
    // Two loops alike, of the draws as they are and of those merged.
    // (`native_jobs/scene/meshes.rs`)
    Site {
        name: "meshes 1",
        at: 0x04eb_13b6,
        old: &[0x48, 0x8b, 0x03, 0x44, 0x8b, 0x97, 0x88, 0x01, 0x00, 0x00],
        within: Stretch(0x04eb_1340, 0x04eb_1450, "cb3e2ea15fd1d30292b83c5d5763ba5eff6572038f0236e6637fc0085c75d119"),
        free: &[RAX, RCX],
        end: End::Old,
        ahead: meshes,
    },
    Site {
        name: "meshes 2",
        at: 0x0556_3970,
        old: &[0x48, 0x8b, 0x03, 0x44, 0x8b, 0x97, 0x88, 0x01, 0x00, 0x00],
        within: Stretch(0x0556_3920, 0x0556_3a07, "6198354a22a82b2398e34f8037d402e43c3199762068db9a2a3e747500a37fab"),
        free: &[RAX, RCX],
        end: End::Old,
        ahead: meshes,
    },
    // The boxes of what a thread takes at once: R10 the one at hand and
    // `[rsp + 0xd8]` the end of its part, the numbers of rows of 80 bytes.
    // (`native_jobs/herds`)
    Site {
        name: "taken boxes",
        at: 0x01cd_7e3a,
        old: &[0x42, 0x0f, 0xb7, 0x0c, 0x96],
        within: Stretch(0x01cd_7bf0, 0x01cd_8b1b, "0e90345275f4ef251f954baf6e9f820bf37cd8f01672cba7c23cc79004fc0f0a"),
        free: &[RAX, RCX, R9],
        end: End::Old,
        ahead: |c| {
            c.global(RAX, 0x0898_2228);
            for ahead in [6, 3] {
                c.address(RCX, at(R10, ahead));
                c.compare_mem(RCX, stack(0xd8));
                c.leave(If::AtLeast);
                c.load_u16(RCX, by(RSI, RCX, 4, 0));
                c.address(RCX, by(RCX, RCX, 4, 0));
                c.shift_left(RCX, 4);
                if ahead == 6 {
                    c.touch(by(RAX, RCX, 1, 0));
                    c.touch(by(RAX, RCX, 1, 0x28));
                } else {
                    c.load(R9, by(RAX, RCX, 1, 0x28));
                    c.touch(at(R9, 0x130));
                }
                c.step();
            }
        },
    },
];

fn linked(c: &mut Code) {
    c.load(RAX, at(R15, 0));
    c.touch(at(RAX, 0));
}
