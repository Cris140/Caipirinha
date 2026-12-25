//! `lots`: the items a job is about to update, asked for all together.
//!
//! The title updates each kind of component in jobs of some dozens of items,
//! a list of 16-bit numbers into the kind's pool. Its 101 loops ([`table`]),
//! and that of the boxes, are alike: number, live word, item, and a call that
//! reads the item, the entity it belongs to and other components of that
//! entity, each lying anywhere, one wait after the other. Here the whole list
//! goes first: the lines of every item, then of what they point to, then of
//! their entities, and at last the entities' other components, so that the
//! waits of a job overlap. Then the title's own function runs, unchanged.
//!
//! What is loaded on the way: the list and the live words, as the loop does;
//! of an item that lives, fields inside its slot of the pool; of the entity
//! it names, two fields the title reads of every entity; the tables of the
//! components at an entity's own row. A load that goes wrong all the same
//! ends the hints of that job and no more ([`super::net`]).
//!
//! The functions are entered through a stub each, which goes by the switch at
//! every call. One frame of ours lies below the title's while the hints run,
//! with its unwind table.
//!
//! Adapted from GPL-3.0 code of another project. The boxes are
//! the first steps of what it does for them; the ones behind them follow five
//! pointers more under tests of their own and are left out.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's own structures, as the module says

use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{jump, net, over};
use table::{HEADS, LOTS};

mod table;

/// What every one of the functions starts with: push r15; push r14; push r13.
const ENTRY: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
/// The most items of a job looked at.
const WINDOW: usize = 96;
/// Where a component names its entity, with marks in the low four bits.
const OWNER: usize = 8;
const QUADS: usize = 6;
/// No line: only the table of a part is asked for.
const ALONE: u16 = u16::MAX;

/// Where a function finds its set and the number of its piece.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Form {
    /// (set, piece).
    Owner,
    /// (_, job): the set at 8 of the first, the piece at 0x20 of the second.
    Job,
    /// (set, _, piece).
    Visitor,
}

type Quad = [u16; 4];
type Lines = &'static [u16];
/// Lines behind a pointer: where it is, and the lines.
type Chains = &'static [(u16, Lines)];

/// What is asked for of one kind, in one line of memory: quads of offsets, in
/// the order the module says.
#[repr(align(64))]
struct Lot {
    quads: [Quad; QUADS],
    at: u32,
    pool: u32,
    /// The bytes from its first to the test of the piece's count.
    head: u8,
    form: Form,
    own: u8,
    entity: u8,
    fields: u8,
    parts: u8,
}

const _: () = assert!(size_of::<Lot>() == 64);

/// Four of `lines` from `from` on, the last again where there are no more.
const fn quad(lines: Lines, from: usize, empty: u16) -> Quad {
    let mut quad = [empty; 4];
    let mut i = 0;
    while i < 4 && !lines.is_empty() {
        let at = from + i;
        quad[i] = lines[if at < lines.len() { at } else { lines.len() - 1 }];
        i += 1;
    }
    quad
}

const fn chain((from, lines): (u16, Lines)) -> Quad {
    assert!(lines.len() < 4);
    let [first, second, third, _] = quad(lines, 0, ALONE);
    [from, first, second, third]
}

/// A row of the table: the function, the length of its head, its form, its
/// pool, then the lines of the item, of its entity, of what its fields point
/// to, and of the entity's parts by their place in the tables.
#[allow(clippy::too_many_arguments)]
const fn lot(
    at: u32,
    head: u8,
    form: Form,
    pool: u32,
    own: Lines,
    entity: Lines,
    fields: Chains,
    parts: Chains,
) -> Lot {
    assert!(!own.is_empty() && entity.len() <= 4);
    let mut quads = [[0; 4]; QUADS];
    let mut used = 0;
    while used * 4 < own.len() {
        quads[used] = quad(own, used * 4, 0);
        used += 1;
    }
    let wide = used;
    let mut i = 0;
    while i < fields.len() {
        quads[used + i] = chain(fields[i]);
        i += 1;
    }
    used += i;
    if !entity.is_empty() {
        quads[used] = quad(entity, 0, 0);
        used += 1;
    }
    i = 0;
    while i < parts.len() {
        quads[used + i] = chain(parts[i]);
        i += 1;
    }
    Lot {
        quads,
        at,
        pool,
        head,
        form,
        own: wide as u8,
        entity: !entity.is_empty() as u8,
        fields: fields.len() as u8,
        parts: parts.len() as u8,
    }
}

#[inline(always)]
unsafe fn read<T: Copy>(at: usize) -> T {
    unsafe { (at as *const T).read_unaligned() }
}

/// Asks for a line. Any address will do.
#[inline(always)]
fn ask(at: usize) {
    #[cfg(test)]
    tests::asked(at);
    unsafe { _mm_prefetch::<_MM_HINT_T0>(at as *const i8) };
}

#[inline(always)]
fn ask_quad(at: usize, lines: &Quad) {
    for &line in lines {
        ask(at.wrapping_add(usize::from(line)));
    }
}

/// The items of piece `piece` of `set`: where their numbers are and how many,
/// as the head of each function finds them. A set has a first list, `[0x18]`,
/// of `[0x20]` pieces, and a second, `[0x30]`, for those behind.
#[inline(always)]
unsafe fn numbers(set: usize, piece: u32) -> (*const u16, usize) {
    unsafe {
        let whole = u32::from(read::<u16>(set + 0x20));
        let at = match piece.checked_sub(whole) {
            None => read::<usize>(set + 0x18) + piece as usize * 32,
            Some(behind) => read::<usize>(set + 0x30) + behind as usize * 32,
        };
        (read(at), usize::from(read::<u16>(at + 8)))
    }
}

/// A component of an entity: the place of its number in the entity's row of
/// the table of its kind, and the pool.
struct Part {
    index: usize,
    items: usize,
    stride: usize,
}

impl Part {
    #[inline(always)]
    unsafe fn of(base: usize, entity: usize, slot: usize) -> Option<Part> {
        unsafe {
            let handle = read::<u32>(entity + 0x9c);
            let kind = (handle >> 17) as usize & 0x1f;
            if kind != usize::from(read::<u8>(entity + 0x30)) {
                return None;
            }
            let kind = base + 0x0abb_f3b0 + kind * 0x238;
            let width = read::<u32>(kind + 0x14) as usize;
            let column = usize::from(read::<u8>(kind + slot));
            if width == 0 || column == 0xff {
                return None;
            }
            let store = read::<usize>(kind + 0x30) + column * 16;
            Some(Part {
                index: read::<usize>(kind + 0x20) + (width * (handle as usize & 0x1_ffff) + column) * 2,
                items: read(store),
                stride: read(store + 8),
            })
        }
    }

    #[inline(always)]
    unsafe fn at(&self) -> Option<usize> {
        match unsafe { read::<u16>(self.index) } {
            0xffff => None,
            index => Some(self.items + usize::from(index) * self.stride),
        }
    }
}

impl Lot {
    #[inline(always)]
    unsafe fn ask(&self, base: usize, set: usize, piece: u32) {
        unsafe {
            let (numbers, count) = numbers(set, piece);
            let pool = read::<usize>(base + self.pool as usize);
            // One item alone waits for itself.
            if count < 2 || pool == 0 {
                return;
            }
            let items = read::<usize>(pool);
            if items == 0 {
                return;
            }
            let stride = read::<u32>(pool + 8) as usize;
            let live = read::<usize>(pool + 0x28);
            let alive = read::<u32>(pool + 0x30);
            let numbers = std::slice::from_raw_parts(numbers, count.min(WINDOW));
            let (first, quads) = self.quads.split_first().unwrap_unchecked();
            let mut held = [const { MaybeUninit::uninit() }; WINDOW];
            let mut left = 0;
            for &number in numbers {
                let number = usize::from(number);
                if !read::<u32>(live + number * 4) & alive == 0 {
                    let item = items + number * stride;
                    ask_quad(item, first);
                    held[left].write(item);
                    left += 1;
                }
            }
            let held = std::slice::from_raw_parts_mut(held.as_mut_ptr().cast::<usize>(), left);
            let (own, quads) = quads.split_at_unchecked(usize::from(self.own) - 1);
            for lines in own {
                held.iter().for_each(|&item| ask_quad(item, lines));
            }
            let (fields, quads) = quads.split_at_unchecked(usize::from(self.fields));
            for &[field, first, second, third] in fields {
                let field = usize::from(field);
                if field + 8 > stride {
                    continue;
                }
                for &item in held.iter() {
                    let to = read::<usize>(item + field) & !0xf;
                    for line in [first, second, third] {
                        ask(to.wrapping_add(usize::from(line)));
                    }
                }
            }
            if self.entity == 0 {
                return;
            }
            let (lines, parts) = quads.split_first().unwrap_unchecked();
            for item in held.iter_mut() {
                *item = read::<usize>(*item + OWNER) & !0xf;
                ask_quad(*item, lines);
            }
            let parts = parts.get_unchecked(..usize::from(self.parts));
            for &[slot, ..] in parts {
                for &entity in held.iter().filter(|&&entity| entity != 0) {
                    if let Some(part) = Part::of(base, entity, usize::from(slot)) {
                        ask(part.index);
                    }
                }
            }
            for &[slot, first, second, third] in parts.iter().filter(|part| part[1] != ALONE) {
                for &entity in held.iter().filter(|&&entity| entity != 0) {
                    if let Some(at) = Part::of(base, entity, usize::from(slot)).and_then(|part| part.at()) {
                        for line in [first, second, third] {
                            ask(at.wrapping_add(usize::from(line)));
                        }
                    }
                }
            }
        }
    }
}

/// Where the image is mapped.
static BASE: AtomicUsize = AtomicUsize::new(0);
/// The address of the byte the stubs go by, until [`net`] shuts them.
static GATE: AtomicUsize = AtomicUsize::new(0);
/// The functions as they were.
static ORIGINALS: [AtomicUsize; LOTS.len()] = [const { AtomicUsize::new(0) }; LOTS.len()];

/// The hints of the function of row `lot`, with the arguments it was given.
unsafe extern "win64" fn ask_for(first: usize, second: usize, third: u32, lot: u32) {
    net::in_call(|| unsafe {
        let lot = LOTS.get_unchecked(lot as usize);
        let (set, piece) = match lot.form {
            Form::Owner => (first, second as u32),
            Form::Job => (read(first + 8), read(second + 0x20)),
            Form::Visitor => (first, third),
        };
        lot.ask(BASE.load(Ordering::Relaxed), set, piece);
    });
}

// What the stub of each function jumps to, with its row in EAX, which no
// argument is in. With the byte 0 it goes on to the function at once; else
// the arguments it may have been given are kept over the call for the hints.
core::arch::global_asm!(
    r"
    .text
    .globl caipi_lots_enter
    .globl caipi_lots_back
caipi_lots_enter:
    mov r10, [rip + {gate}]
    cmp byte ptr [r10], 0
    jne caipi_lots_ask
    lea r10, [rip + {originals}]
    jmp qword ptr [r10 + rax*8]
    .seh_proc caipi_lots_ask
caipi_lots_ask:
    sub rsp, 0x88
    .seh_stackalloc 0x88
    .seh_endprologue
    vmovaps [rsp + 0x20], xmm0
    vmovaps [rsp + 0x30], xmm1
    vmovaps [rsp + 0x40], xmm2
    vmovaps [rsp + 0x50], xmm3
    mov [rsp + 0x60], rcx
    mov [rsp + 0x68], rdx
    mov [rsp + 0x70], r8
    mov [rsp + 0x78], r9
    mov [rsp + 0x80], rax
    mov r9d, eax
    call {ask_for}
caipi_lots_back:
    vmovaps xmm0, [rsp + 0x20]
    vmovaps xmm1, [rsp + 0x30]
    vmovaps xmm2, [rsp + 0x40]
    vmovaps xmm3, [rsp + 0x50]
    mov rcx, [rsp + 0x60]
    mov rdx, [rsp + 0x68]
    mov r8, [rsp + 0x70]
    mov r9, [rsp + 0x78]
    mov rax, [rsp + 0x80]
    lea r10, [rip + {originals}]
    mov r10, [r10 + rax*8]
    add rsp, 0x88
    jmp r10
    .seh_endproc
    ",
    gate = sym GATE,
    originals = sym ORIGINALS,
    ask_for = sym ask_for,
);

unsafe extern "C" {
    fn caipi_lots_enter();
    fn caipi_lots_back();
}

/// The stub of row `lot`: mov eax, lot, and to [`caipi_lots_enter`].
fn stub(lot: usize) -> Vec<u8> {
    let mut code = vec![0xb8];
    code.extend((lot as u32).to_le_bytes());
    code.extend(jump(caipi_lots_enter as *const () as usize));
    code
}

/// The hash of the heads of all the functions, one after the other.
unsafe fn heads(base: usize) -> String {
    let mut heads = blake3::Hasher::new();
    for lot in &LOTS {
        heads.update(unsafe {
            std::slice::from_raw_parts((base + lot.at as usize) as *const u8, usize::from(lot.head))
        });
    }
    heads.finalize().to_hex().to_string()
}

/// Puts the hints before every function of the table, or before none if one
/// starts otherwise than it did.
///
/// # Safety
/// `base` is where the title's image is mapped, `flag` the address of the
/// switch's byte, and no title thread runs yet.
pub(super) unsafe fn install(base: usize, flag: usize) -> Result<(), String> {
    if unsafe { heads(base) } != HEADS {
        return Err("other code at the start of one of the updates".into());
    }
    GATE.store(flag, Ordering::Relaxed);
    BASE.store(base, Ordering::Relaxed);
    net::guard_call(net::Called { back: caipi_lots_back as *const () as usize, gate: &GATE, name: "lots" });
    for (row, (lot, original)) in LOTS.iter().zip(&ORIGINALS).enumerate() {
        let at = base + lot.at as usize;
        let to = caipi_loader::place_stub(at, &stub(row)).map_err(|e| e.to_string())?;
        unsafe { over(base, lot.at as usize, &ENTRY, to, original) }?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
