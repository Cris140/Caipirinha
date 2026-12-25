//! The hints of every row on sets made here, whose items and entities end
//! where memory ends, through the functions' own entry; and over the original
//! image the pieces its heads find beside ours.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU8};
use std::sync::{Mutex, MutexGuard};

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

use super::*;
use crate::title_tasks::retail::{self, Frame, Page};
use crate::title_tasks::world::{IMAGE, JUNK, PAGE, World};
use crate::title_opt::{map_image_for_test, verify_image_spans};

thread_local! {
    /// Every line asked for on this thread.
    static ASKED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}
/// Whether to keep them: not while time is taken.
static KEEP: AtomicBool = AtomicBool::new(false);

/// Hears of each line [`ask`] asks for.
#[inline(always)]
pub(super) fn asked(at: usize) {
    if KEEP.load(Ordering::Relaxed) {
        ASKED.with_borrow_mut(|asked| asked.push(at));
    }
}

static FLAG: AtomicU8 = AtomicU8::new(0);

/// The tests share what [`install`] sets: one at a time.
fn alone() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn strays() -> u32 {
    net::caught_so_far().into_iter().filter(|&(at, _)| at == "lots").map(|(_, n)| n).sum()
}

/// The quads of a row by what they are of.
struct Asked<'a> {
    own: &'a [Quad],
    fields: &'a [Quad],
    entity: &'a [Quad],
    parts: &'a [Quad],
}

fn quads(lot: &Lot) -> Asked<'_> {
    let (own, rest) = lot.quads.split_at(usize::from(lot.own));
    let (fields, rest) = rest.split_at(usize::from(lot.fields));
    let (entity, rest) = rest.split_at(usize::from(lot.entity));
    Asked { own, fields, entity, parts: &rest[..usize::from(lot.parts)] }
}

#[test]
fn the_rows_are_of_functions_of_their_own() {
    let functions: BTreeSet<_> = LOTS.iter().map(|lot| lot.at).collect();
    assert_eq!(functions.len(), LOTS.len());
    for lot in &LOTS {
        assert!(usize::from(lot.head) > ENTRY.len() && lot.pool != 0, "{:#x}", lot.at);
        assert!(lot.entity != 0 || lot.parts == 0, "{:#x}: parts of no entity", lot.at);
        let asked = quads(lot);
        assert!(asked.fields.iter().all(|quad| quad[1] != ALONE), "{:#x}", lot.at);
    }
}

/// A set of one piece of `count` numbers, the arguments its function is given
/// for it, and what is to be asked for.
struct Made {
    frame: Frame,
    /// Where a pointer lies that the hints follow.
    pointers: Vec<usize>,
    lines: BTreeSet<usize>,
}

const KINDS: usize = 0x0abb_f3b0;
/// The kinds of entity here: one with parts, one with none in its table, one
/// whose table names no column; and one an entity says it is and is not.
const WHOLE: usize = 3;
const NONE: usize = 4;
const BLANK: usize = 5;
const OTHER: usize = 6;

fn made(w: &World, lot: &Lot, count: usize) -> Made {
    w.clear();
    let asked = quads(lot);
    let mut lines = BTreeSet::new();
    let mut pointers = Vec::new();
    let mut want = |at: usize, quad: &[u16]| {
        lines.extend(quad.iter().map(|&line| at.wrapping_add(usize::from(line))));
    };
    let last = |quads: &[Quad]| quads.iter().flatten().copied().max().unwrap_or(0);
    let fields_end = asked.fields.iter().map(|quad| quad[0] + 8).max().unwrap_or(0);
    let stride = usize::from(last(asked.own).max(fields_end).max(0x10)).next_multiple_of(16) + 16;
    // A slot more than there are numbers, dead.
    let slots = count + 1;
    let items = w.object(slots * stride);
    let live = w.object(slots * 4);
    let pool = w.object(0x34);
    w.put(pool, items);
    w.put(pool + 8, stride as u32);
    w.put(pool + 0x28, live);
    w.put(pool + 0x30, 0x8000_0001u32);
    w.global(lot.pool as usize, pool);
    pointers.extend([pool, pool + 0x28]);

    // The tables: every slot a row of ours names is a column of its own.
    let columns = asked.parts.len().max(1);
    let index = w.object(slots * columns * 2);
    let stores = w.object(columns * 16);
    for (kind, width, shown) in [(WHOLE, columns, true), (NONE, 0, true), (BLANK, columns, false)] {
        let kind = KINDS + kind * 0x238;
        for (column, quad) in asked.parts.iter().enumerate() {
            w.global(kind + usize::from(quad[0]), if shown { column as u8 } else { 0xff });
        }
        w.global(kind + 0x14, width as u32);
        // Behind a test of the width or the column these are not read.
        w.global(kind + 0x20, if kind == KINDS + WHOLE * 0x238 { index } else { JUNK as usize });
        w.global(kind + 0x30, if kind == KINDS + WHOLE * 0x238 { stores } else { JUNK as usize });
    }
    let wide = usize::from(last(asked.parts).min(0x4000)) + 16;
    for column in 0..asked.parts.len() {
        w.put(stores + column * 16, w.object(slots * wide));
        w.put(stores + column * 16 + 8, wide);
        pointers.push(stores + column * 16);
    }

    let numbers = w.object(count.max(1) * 2);
    let seen = count.min(WINDOW);
    let whole = |k: usize| k % 7 != 1;
    for k in 0..count {
        let number = count - 1 - k;
        w.put(numbers + k * 2, number as u16);
        w.put(live + number * 4, if whole(k) { 0x8000_0001u32 | 0x10 } else { 0x8000_0000 });
        let item = items + number * stride;
        if !whole(k) {
            continue;
        }
        let hinted = k < seen && count >= 2;
        if hinted {
            asked.own.iter().for_each(|quad| want(item, quad));
        }
        for quad in asked.fields {
            let to = if k % 5 == 2 { 0 } else { w.object((usize::from(quad[1..].iter().copied().max().unwrap()) + 16).next_multiple_of(16)) };
            w.put(item + usize::from(quad[0]), to | 0x9);
            if hinted {
                pointers.push(item + usize::from(quad[0]));
                want(to, &quad[1..]);
            }
        }
        if lot.entity == 0 {
            continue;
        }
        // Its owner: none, or an entity of one of the kinds.
        let kind = [WHOLE, WHOLE, NONE, BLANK, OTHER, WHOLE][k % 6];
        let entity = if k % 11 == 10 { 0 } else { w.object(0xa0.max(usize::from(last(asked.entity))).next_multiple_of(16) + 16) };
        w.put(item + OWNER, entity | 0x6);
        if entity != 0 {
            w.put(entity + 0x9c, 0xffc0_0000 | (kind as u32) << 17 | number as u32);
            w.put(entity + 0x30, if kind == OTHER { WHOLE as u8 } else { kind as u8 });
        }
        if hinted {
            pointers.push(item + OWNER);
            want(entity, &asked.entity[0]);
        }
        for (column, quad) in asked.parts.iter().enumerate() {
            let cell = index + (columns * number + column) * 2;
            let there = k % 4 != 3;
            w.put(cell, if there { number as u16 } else { 0xffff });
            if hinted && entity != 0 && kind == WHOLE {
                want(cell, &[0]);
                if there && quad[1] != ALONE {
                    want(w.word(stores + column * 16) + number * wide, &quad[1..]);
                }
            }
        }
    }

    // The piece is the second of three of the first list, or the first of two
    // of the second, as the count is even or odd.
    let set = w.object(0x38);
    let first = w.object(3 * 32);
    let second = w.object(2 * 32);
    w.put(set + 0x18, first);
    w.put(set + 0x20, 3u16);
    w.put(set + 0x30, second);
    let (piece, at) = if count.is_multiple_of(2) { (1usize, first + 32) } else { (3, second) };
    w.put(at, numbers);
    w.put(at + 8, count as u16);
    if count >= 2 {
        pointers.push(at);
    }
    let mut frame = Frame::new();
    let high = 0xcccc_cccc_0000_0000;
    let job = w.object(0x24);
    w.put(job + 0x20, piece as u32);
    let of = w.object(0x10);
    w.put(of + 8, set);
    match lot.form {
        Form::Owner => (frame.regs[1], frame.regs[2]) = (set as u64, high | piece as u64),
        Form::Job => (frame.regs[1], frame.regs[2]) = (of as u64, job as u64),
        Form::Visitor => (frame.regs[1], frame.regs[8]) = (set as u64, high | piece as u64),
    }
    frame.stack = std::array::from_fn(|n| JUNK ^ n as u64);
    Made { frame, pointers, lines }
}

/// [`retail::run`] has the stack as it is inside a function; these give a call
/// its return address and take it off: lea rsp, [rsp - 8]; lea rsp, [rsp + 8].
const CALLED: [u8; 5] = [0x48, 0x8d, 0x64, 0x24, 0xf8];
const RETURNED: [u8; 5] = [0x48, 0x8d, 0x64, 0x24, 0x08];

/// The stub of a row as [`install`] makes it, in a page, and what stands for
/// the title's function behind it.
struct Entry {
    code: Page,
    kept: Page,
}

impl Entry {
    fn new() -> Entry {
        Entry { code: Page::new(PAGE), kept: Page::new(PAGE) }
    }

    /// Enters the function of `row` with `frame`: the registers it finds, and
    /// XMM0 to XMM3.
    fn enter(&self, row: usize, frame: &Frame) -> (Frame, [u128; 4]) {
        let given: [u128; 4] = std::array::from_fn(|n| 0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10 << n);
        // SAFETY: a page of ours.
        unsafe { (self.kept.at(0) as *mut [u128; 4]).write(given) };
        let place = (self.kept.at(0) as u64).to_le_bytes();
        // vmovups xmm n, [r11 + n * 16] and back.
        let each = |opcode: u8| (0..4u8).flat_map(move |n| [0xc4, 0xc1, 0x78, opcode, 0x43 | n << 3, n * 16]);
        let mut code = [&CALLED[..], &[0x49, 0xbb], &place].concat();
        code.extend(each(0x10));
        // mov r11, what it was
        code.extend([0x49, 0xbb]);
        code.extend(frame.regs[11].to_le_bytes());
        self.code.write(0, &[&code[..], &stub(row)].concat());
        // The same without the stub, for the time of all but it.
        self.code.write(0x400, &[&code[..], &jump(self.code.at(0x200))].concat());
        // The function: it clears the place, so what is there is from here.
        let mut function = [&[0x49, 0xbb][..], &place].concat();
        function.extend(each(0x11));
        function.extend(RETURNED);
        self.code.write(0x200, &function);
        retail::stop(self.code.at(0x200 + function.len()));
        ORIGINALS[row].store(self.code.at(0x200), Ordering::Relaxed);
        let mut frame = *frame;
        // SAFETY: the stub, on memory laid out for it, ends in the function
        // above, with RSP as it was.
        unsafe {
            retail::run(self.code.at(0), &mut frame);
            (frame, (self.kept.at(0) as *const [u128; 4]).read())
        }
    }
}

fn open(w: &World) {
    FLAG.store(1, Ordering::Relaxed);
    GATE.store(FLAG.as_ptr() as usize, Ordering::Relaxed);
    BASE.store(w.image, Ordering::Relaxed);
    net::guard_call(net::Called { back: caipi_lots_back as *const () as usize, gate: &GATE, name: "lots" });
}

/// The registers a function may find changed at its entry: RAX, R10 and R11,
/// which hold no argument.
fn arguments(mut frame: Frame) -> Frame {
    for scratch in [0, 10, 11] {
        frame.regs[scratch] = 0;
    }
    frame
}

/// For every row, with the switch off and on: the function finds its
/// arguments and all a callee must keep; no load goes wrong, with junk in
/// what is dead or of another kind; and what is asked for is the lines of the
/// table, of the living, and nothing else.
#[test]
fn the_function_is_entered_as_it_was_and_the_lines_are_the_tables() {
    let _alone = alone();
    let w = World::new();
    let entry = Entry::new();
    open(&w);
    KEEP.store(true, Ordering::Relaxed);
    let before = strays();
    let (mut runs, mut all) = (0, 0);
    for (row, lot) in LOTS.iter().enumerate() {
        for count in [0, 1, 2, 3, 24, 45, WINDOW, WINDOW + 7] {
            let made = made(&w, lot, count);
            let given: [u128; 4] = std::array::from_fn(|n| 0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10 << n);
            for on in [0, 1] {
                FLAG.store(on, Ordering::Relaxed);
                ASKED.with_borrow_mut(Vec::clear);
                let (got, xmm) = entry.enter(row, &made.frame);
                assert_eq!(arguments(got), arguments(made.frame), "{:#x}, {count}, switch {on}", lot.at);
                assert_eq!(xmm, given, "{:#x}, {count}, switch {on}", lot.at);
                let asked: BTreeSet<usize> = ASKED.with_borrow(|asked| asked.iter().copied().collect());
                if on == 0 {
                    assert!(asked.is_empty());
                } else {
                    assert_eq!(asked, made.lines, "{:#x}, {count}", lot.at);
                    assert!(asked.iter().all(|&at| w.near(at)), "{:#x}, {count}", lot.at);
                    all += asked.len();
                }
                runs += 1;
            }
        }
    }
    KEEP.store(false, Ordering::Relaxed);
    assert_eq!(strays(), before, "a load went wrong");
    println!("{} rows, {runs} runs, {all} lines", LOTS.len());
}

/// Any pointer on the way made a bad one: the hints end there and the
/// function is entered as it was.
#[test]
fn a_load_that_goes_wrong_ends_the_hints_alone() {
    let _alone = alone();
    let w = World::new();
    let entry = Entry::new();
    open(&w);
    let nowhere = w.image + IMAGE - PAGE;
    let (mut runs, before) = (0, strays());
    for (row, lot) in LOTS.iter().enumerate() {
        let made = made(&w, lot, 13);
        for &at in &made.pointers {
            let was = w.word(at);
            for bad in [nowhere, JUNK as usize, 0x10] {
                w.put(at, bad);
                let (got, _) = entry.enter(row, &made.frame);
                assert_eq!(arguments(got), arguments(made.frame), "{:#x}", lot.at);
                runs += 1;
            }
            w.put(at, was);
        }
        // With all in place again nothing goes wrong.
        let now = strays();
        entry.enter(row, &made.frame);
        assert_eq!(strays(), now);
    }
    println!("{runs} runs with a bad pointer, {} faults", strays() - before);
    assert!(strays() - before >= 6 * LOTS.len() as u32);
}

/// Where a head of the title's has the numbers of a piece, for each way
/// through it: the load of the count, the register, and the end.
fn ways(image: usize, lot: &Lot) -> Vec<(Instruction, Register, usize)> {
    let decode = |from: usize| {
        // SAFETY: inside the mapped image.
        let code = unsafe { std::slice::from_raw_parts((image + from) as *const u8, 0x80) };
        let mut decoder = Decoder::with_ip(64, code, from as u64, DecoderOptions::NONE);
        std::iter::from_fn(move || Some(decoder.decode()))
    };
    let mut from = vec![lot.at as usize];
    let mut ways = Vec::new();
    while let Some(start) = from.pop() {
        let mut count = None;
        for i in decode(start) {
            assert!(i.ip() < start as u64 + 0x70, "{start:#x}: no test of a count");
            match i.mnemonic() {
                Mnemonic::Jge if start == lot.at as usize => from.push(i.near_branch64() as usize),
                Mnemonic::Movzx if i.memory_displacement64() == 8 => count = Some(i),
                Mnemonic::Test => {
                    let count = count.expect("the load of the count");
                    assert_eq!(count.op0_register().full_register(), i.op0_register().full_register());
                    ways.push((count, i.op0_register().full_register(), i.next_ip() as usize));
                    break;
                }
                _ => {}
            }
        }
        if start == lot.at as usize {
            assert_eq!(ways[0].2, start + usize::from(lot.head), "{start:#x}: the head's end");
        }
    }
    ways
}

/// Every function, run in the original image up to its test of the count,
/// finds the list and the count [`numbers`] does.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn the_heads_find_the_same_numbers() {
    let _alone = alone();
    let image = retail::map();
    let w = World::new();
    static KEPT: [AtomicUsize; 17] = [const { AtomicUsize::new(0) }; 17];
    let word = |n: usize| (KEPT[n].as_ptr() as u64).to_le_bytes();
    // The start: push rax; lea rax, [rsp + 8]; mov [word 16], rax; pop rax.
    let start = Page::new(PAGE);
    let opening = [&CALLED[..], &[0x50, 0x48, 0x8d, 0x44, 0x24, 0x08, 0x48, 0xa3], &word(16), &[0x58]].concat();
    // The end: every register to its word by way of RAX, RSP as it was.
    let end = Page::new(PAGE);
    let mut closing = [&[0x48, 0xa3][..], &word(0)].concat();
    for n in 1..16u8 {
        // mov rax, reg n; mov [word n], rax
        closing.extend([0x48 | (n >> 3) << 2, 0x89, 0xc0 | (n & 7) << 3, 0x48, 0xa3]);
        closing.extend(word(usize::from(n)));
    }
    closing.extend([&[0x48, 0xa1][..], &word(16), &[0x48, 0x89, 0xc4], &RETURNED].concat());
    end.write(0, &closing);
    retail::stop(end.at(closing.len()));
    let mut runs = 0;
    for lot in &LOTS {
        let ways = ways(image, lot);
        for &(_, _, at) in &ways {
            // SAFETY: a copy of the image of this test's own; behind the test
            // of the count nothing of it runs.
            unsafe { (image as *mut u8).add(at).cast::<[u8; 14]>().write(jump(end.at(0))) };
        }
        start.write(0, &[&opening[..], &jump(image + lot.at as usize)].concat());
        for (whole, more) in [(3usize, 2usize), (1, 1), (0, 4), (5, 0)] {
            w.clear();
            let set = w.object(0x114);
            let lists = [w.object(whole.max(1) * 32), w.object(more.max(1) * 32)];
            w.put(set + 0x18, lists[0]);
            w.put(set + 0x20, whole as u16);
            w.put(set + 0x30, lists[1]);
            for piece in 0..whole + more {
                let at = if piece < whole { lists[0] + piece * 32 } else { lists[1] + (piece - whole) * 32 };
                w.put(at, 0x1000 + piece);
                w.put(at + 8, (piece * 7) as u16);
                let (of, job) = (w.object(0x10), w.object(0x24));
                w.put(of + 8, set);
                w.put(job + 0x20, piece as u32);
                let mut frame = Frame::new();
                match lot.form {
                    Form::Owner => (frame.regs[1], frame.regs[2]) = (set as u64, piece as u64),
                    Form::Job => (frame.regs[1], frame.regs[2]) = (of as u64, job as u64),
                    Form::Visitor => (frame.regs[1], frame.regs[8]) = (set as u64, piece as u64),
                }
                // SAFETY: the head of the title's function, on a set made for it.
                unsafe { retail::run(start.at(0), &mut frame) };
                let kept = KEPT.each_ref().map(|word| word.load(Ordering::Relaxed));
                // The way taken is the one whose load gives this count's place.
                let ours = unsafe { numbers(set, piece as u32) };
                assert_eq!((ours.0 as usize, ours.1), (0x1000 + piece, piece * 7));
                let found = ways.iter().any(|(load, count, _)| {
                    assert_eq!(load.op_kind(1), OpKind::Memory);
                    let register = |r: Register, _, _| Some(if r.is_gpr() { kept[r.number()] as u64 } else { 0 });
                    // The load may have written over a register of its own.
                    let whole = [load.memory_base(), load.memory_index()].iter().all(|r| r.full_register() != *count);
                    whole && kept[count.number()] == piece * 7 && load.virtual_address(1, 0, register) == Some(at as u64 + 8)
                });
                assert!(found, "{:#x}: piece {piece} of {whole} and {more}", lot.at);
                runs += 1;
            }
        }
    }
    println!("{} functions, {runs} runs", LOTS.len());
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn the_original_image_takes_every_row() {
    let _alone = alone();
    let image = retail::map();
    let flag = FLAG.as_ptr() as usize;
    // SAFETY: a copy of the image of this test's own, that nothing runs.
    unsafe {
        for lot in &LOTS {
            let last = (image + lot.at as usize + usize::from(lot.head) - 1) as *mut u8;
            *last ^= 0xff;
            assert!(install(image, flag).is_err(), "{:#x}", lot.at);
            *last ^= 0xff;
        }
        // In the order they go in: none refuses for another.
        assert_eq!(crate::title_tasks::ahead::install(image, flag), Ok(()));
        assert_eq!(install(image, flag), Ok(()));
        assert_eq!(crate::title_tasks::keep::install(image, flag), Ok(()));
        for (lot, original) in LOTS.iter().zip(&ORIGINALS) {
            assert_ne!(read::<[u8; 6]>(image + lot.at as usize), ENTRY);
            assert_eq!(read::<[u8; 6]>(original.load(Ordering::Relaxed)), ENTRY, "{:#x}", lot.at);
        }
        assert!(install(image, flag).is_err(), "placed twice");
    }
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn no_branch_enters_the_start_of_a_function() {
    let path = std::env::var_os("CAIPI_PREFETCH_TEST_IMAGE").expect("original image path");
    let (info, image) = map_image_for_test(&std::fs::read(path).expect("read original image"));
    let mut spans: Vec<_> = LOTS.iter().map(|lot| (lot.at.into(), u64::from(lot.at) + 6, None)).collect();
    spans.sort_unstable();
    verify_image_spans(image.as_ptr() as usize, &info, &mut spans).expect("no branch into a covered instruction");
}

/// What the hints before a job cost when nothing has to be waited for.
#[test]
#[ignore = "times"]
fn times() {
    let _alone = alone();
    let w = World::new();
    let entry = Entry::new();
    open(&w);
    for (what, row) in [("the row of one line", 0), ("the row with most", 6), ("the boxes", LOTS.len() - 1)] {
        let made = made(&w, &LOTS[row], 32);
        entry.enter(row, &made.frame);
        let run = |at: usize| {
            retail::time(|| {
                let mut frame = made.frame;
                // SAFETY: as in `enter`.
                unsafe { retail::run(at, &mut frame) };
            })
        };
        let title = run(entry.code.at(0x400));
        let [off, on] = [0, 1].map(|on| {
            FLAG.store(on, Ordering::Relaxed);
            run(entry.code.at(0)) - title
        });
        println!("lots, 32 items, {what}: title 0 ns, ours {off:.0} ns off, {on:.0} ns on");
    }
}
