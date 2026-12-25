//! `sort`: the draws of a list, put in their order and joined.
//!
//! The title sorts the 32-byte draws themselves, comparing two of them at a
//! time (0x50a1150). Here each draw is given one key of 64 bits, its rank
//! and its place, and the keys are sorted: by digits when there are many.
//! Draws the title's comparison calls equal are left as its own sort leaves
//! them ([`exact`], the same steps on the keys). Then draws of one handler
//! that asks for it are joined to the first of them (0x50a1190), found
//! through a table in place of a search of all before.
//!
//! Adapted from GPL-3.0 code of another project.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's list and its draws throughout

use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{Code, Item, same};

static ITEM: Item = Item::new("sort");

mod exact;

const INDEX: u32 = 21;
const DIGIT: u32 = 11;
const DIGITS: usize = 4;
const SPREAD: usize = 1 << DIGIT;
const FEW: usize = 24;
const AHEAD: usize = 12;

const NEAR: u64 = 0xf8_7fff_ffff;
const FAR: u64 = 0xf9_7fff_ffff;

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Draw {
    entity: usize,
    handler: usize,
    part: u16,
    flags: u16,
    state: u32,
    distance: u32,
    level: u16,
    views: u16,
}

#[repr(C)]
struct List {
    _head: u32,
    kind: u32,
    _state: [u8; 0x18],
    room: u32,
    count: u32,
    draws: *mut Draw,
}

const _: () = {
    assert!(size_of::<Draw>() == 0x20);
    assert!(size_of::<List>() == 0x30);
    assert!(std::mem::offset_of!(List, room) == 0x20);
};

type Rule = unsafe extern "win64" fn(*mut List);

impl Draw {
    #[inline(always)]
    fn rank(&self, mask: u64) -> u64 {
        let group = 3 * u64::from(self.level & 4 == 0)
            + match self.state >> 24 & 12 {
                8 | 12 => 0,
                0 => 1,
                _ => 2,
            };
        let key = u64::from(self.distance) | u64::from(self.level) << 32;
        group << 40 | key & mask
    }
}

#[inline(always)]
fn index(key: u64) -> usize {
    key as usize & ((1 << INDEX) - 1)
}

#[derive(Default)]
struct Scratch {
    keys: Vec<u64>,
    other: Vec<u64>,
    draws: Vec<Draw>,
    seen: Vec<u32>,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::default();
}

impl Scratch {
    fn digits(&mut self) {
        let count = self.keys.len();
        let mut tallies = [[0u32; SPREAD]; DIGITS];
        for &key in &self.keys {
            for (digit, tally) in tallies.iter_mut().enumerate() {
                tally[(key >> (INDEX + digit as u32 * DIGIT)) as usize % SPREAD] += 1;
            }
        }
        self.other.clear();
        self.other.resize(count, 0);
        for (digit, tally) in tallies.iter_mut().enumerate() {
            let shift = INDEX + digit as u32 * DIGIT;
            if tally[(self.keys[0] >> shift) as usize % SPREAD] as usize == count {
                continue;
            }
            let mut sum = 0;
            for slot in tally.iter_mut() {
                sum += std::mem::replace(slot, sum);
            }
            for &key in &self.keys {
                let slot = &mut tally[(key >> shift) as usize % SPREAD];
                self.other[*slot as usize] = key;
                *slot += 1;
            }
            std::mem::swap(&mut self.keys, &mut self.other);
        }
    }

    fn rank(&mut self, ranks: impl Iterator<Item = u64>) {
        self.keys.clear();
        let mut last = 0;
        let mut sorted = true;
        self.keys.extend(ranks.enumerate().map(|(index, rank)| {
            let key = rank << INDEX | index as u64;
            sorted &= key >= last;
            last = key;
            key
        }));
        if sorted {
            return;
        }
        if self.keys.len() < 256 {
            self.keys.sort_unstable();
        } else {
            self.digits();
        }
    }

    fn repeat(&mut self, draws: &[Draw]) {
        let Self { keys, other, .. } = self;
        other.clear();
        other.resize(keys.len(), 0);
        let mut class = 0;
        let mut last = None;
        for &key in keys.iter() {
            let at = index(key);
            let own = Some((key >> INDEX, draws[at].entity));
            class += u64::from(own != last);
            last = own;
            let group = key >> (INDEX + 40);
            other[at] = class << 32 | group << INDEX | at as u64;
        }
        let group = |item: &u64| (item >> INDEX) as u32 % 8;
        let own = |item: &u64| group(item) % 3 == 0;
        let near = |item: &u64| group(item) % 3 != 2;
        let whole = exact::partition(other, |item| group(item) < 3);
        let (first, rest) = other.split_at_mut(whole);
        for half in [first, rest] {
            let start = exact::partition(half, own);
            let (start, half) = half.split_at_mut(start);
            let middle = exact::partition(half, near);
            let (middle, end) = half.split_at_mut(middle);
            for part in [start, middle, end] {
                exact::sort(part, &|a, b| a >> 32 < b >> 32);
            }
        }
        std::mem::swap(keys, other);
    }

    fn arrange(&mut self, draws: &mut [Draw], mask: u64) {
        self.rank(draws.iter().map(|draw| draw.rank(mask)));
        let mut tied = false;
        let mut start = 0;
        while start + 1 < self.keys.len() {
            let rank = self.keys[start] >> INDEX;
            let mut end = start + 1;
            while end < self.keys.len() && self.keys[end] >> INDEX == rank {
                end += 1;
            }
            if end - start > 1 {
                let entity = |&key: &u64| draws[index(key)].entity;
                let same = &mut self.keys[start..end];
                same.sort_by_key(entity);
                tied |= same
                    .windows(2)
                    .any(|pair| entity(&pair[0]) == entity(&pair[1]));
            }
            start = end;
        }
        if tied {
            self.repeat(draws);
        }
        if self
            .keys
            .iter()
            .enumerate()
            .all(|(at, &key)| index(key) == at)
        {
            return;
        }
        self.draws.clear();
        self.draws.extend_from_slice(draws);
        for (draw, &key) in draws.iter_mut().zip(&self.keys) {
            *draw = self.draws[index(key)];
        }
    }

    unsafe fn join(&mut self, draws: &mut [Draw]) {
        let size = (draws.len() * 2).next_power_of_two();
        let turn = 64 - size.trailing_zeros();
        let mut fresh = false;
        for at in 0..draws.len() {
            if let Some(next) = draws.get(at + AHEAD) {
                unsafe {
                    _mm_prefetch::<_MM_HINT_T0>(next.handler.wrapping_add(0x14) as *const i8)
                };
            }
            let handler = draws[at].handler;
            if handler == 0 || unsafe { ((handler + 0x14) as *const i16).read_unaligned() } >= 0 {
                continue;
            }
            if !std::mem::replace(&mut fresh, true) {
                self.seen.clear();
                self.seen.resize(size, 0);
            }
            let mut slot =
                (handler as u64 >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15) as usize >> turn;
            while let Some(first) = self.seen[slot].checked_sub(1)
                && draws[first as usize].handler != handler
            {
                slot = (slot + 1) % size;
            }
            let Some(first) = self.seen[slot].checked_sub(1) else {
                self.seen[slot] = at as u32 + 1;
                continue;
            };
            let extra = draws[at];
            let first = &mut draws[first as usize];
            first.flags |= extra.flags;
            first.state |= extra.state;
            first.level |= extra.level;
            first.views |= extra.views & 0x1f;
            draws[at].handler = 0;
        }
    }
}

const SORT: usize = 0x050a_1150;
const JOIN: usize = 0x050a_1190;
/// Where the title's image is, for its own two functions.
static BASE: AtomicUsize = AtomicUsize::new(0);

unsafe fn title(at: usize, list: *mut List) {
    unsafe { std::mem::transmute::<usize, Rule>(BASE.load(Ordering::Relaxed) + at)(list) }
}

unsafe extern "win64" fn arrange(list: *mut List) {
    unsafe {
        let count = (*list).count as usize;
        let mask = match (*list).kind {
            2 => NEAR,
            4 => FAR,
            _ => return title(SORT, list),
        };
        if !ITEM.on() || !(FEW..1 << INDEX).contains(&count) {
            return title(SORT, list);
        }
        let draws = std::slice::from_raw_parts_mut((*list).draws, count);
        SCRATCH.with_borrow_mut(|scratch| scratch.arrange(draws, mask));
    }
}

unsafe extern "win64" fn join(list: *mut List) {
    unsafe {
        let count = (*list).count as usize;
        if !ITEM.on() || count < FEW {
            return title(JOIN, list);
        }
        let draws = std::slice::from_raw_parts_mut((*list).draws, count);
        SCRATCH.with_borrow_mut(|scratch| scratch.join(draws));
    }
}

/// The caller with the title's sort and join, the two comparisons and their
/// sorts, and the comparison's own helper.
const CODE: [Code; 4] = [
    Code(0x050a_10d0, 0x050a_125f, "4a2cb25f2dff07ec74a958aeb7d58e13baf996931850f34eee80352992c65e51"),
    Code(0x001e_78f0, 0x001e_7b77, "f3830d27da52bab86f447f64cadcacef2ce64320b6c05f333055acb78e31d546"),
    Code(0x001e_7b80, 0x001e_7e07, "c6b5c9bff45dc5b1035b948d070b5571b7330362479e14ca435833e6a23b8b4b"),
    Code(0x05eb_7290, 0x05eb_72ec, "bb23e249a3b7d5a9c1ca5922503d340ff2af31ff13f586d8ebad0b09ffbecc4d"),
];
const CALLS: [(usize, usize); 3] = [(0x050a_1113, SORT), (0x050a_113f, SORT), (0x050a_111b, JOIN)];

/// # Safety
/// `base` is where the original image is mapped, and no title code runs.
pub(super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    unsafe { same(base, &CODE)? };
    BASE.store(base, Ordering::Relaxed);
    for (at, target) in CALLS {
        let ours = if target == SORT { arrange as *const () as usize } else { join as *const () as usize };
        let mut old = [0xe8; 5];
        old[1..].copy_from_slice(&(target as i32 - at as i32 - 5).to_le_bytes());
        // SAFETY: a call of the title's to a function of ours of its
        // signature, compared; no title code runs yet.
        unsafe { caipi_loader::call_site(base + at, &old, ours) }.map_err(|e| format!("{at:#x}: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::retail::{self, Random, time};
    use super::*;

    fn list(draws: &mut [Draw], kind: u32) -> List {
        List { _head: 0, kind, _state: [0; 0x18], room: draws.len() as u32, count: draws.len() as u32, draws: draws.as_mut_ptr() }
    }

    /// `count` draws, their ranks from few enough values that many are tied.
    fn draws(random: &mut Random, count: usize, spread: usize, handlers: &[usize]) -> Vec<Draw> {
        (0..count)
            .map(|i| Draw {
                entity: 0x1000 + random.below(1 + count / 3) * 0x40,
                handler: handlers[random.below(handlers.len())],
                part: i as u16,
                flags: random.next() as u16,
                state: random.next() as u32,
                distance: (random.below(spread) as f32 * 0.37).to_bits(),
                level: random.next() as u16 & 0xff,
                views: random.next() as u16,
            })
            .collect()
    }

    fn content(draws: &[Draw]) -> Vec<[u64; 4]> {
        // SAFETY: 32 bytes of plain numbers each, with no padding.
        draws.iter().map(|d| unsafe { std::mem::transmute::<Draw, [u64; 4]>(*d) }).collect()
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn draws_end_in_the_titles_order() {
        let base = retail::title();
        // SAFETY: the title's code, compared.
        unsafe { same(base, &CODE) }.unwrap();
        BASE.store(base, Ordering::Relaxed);
        // Handlers of which half ask to be joined, by the sign at 0x14.
        let memory: Vec<[u64; 8]> =
            (0..400).map(|i| [0, 0, if i % 2 == 0 { 0x8000 << 32 } else { 1 << 32 }, 0, 0, 0, 0, 0]).collect();
        let mut handlers: Vec<usize> = memory.iter().map(|m| m.as_ptr() as usize).collect();
        handlers.push(0);
        let mut random = Random(0x50a1);
        for case in 0..6000 {
            let count = if case % 40 == 0 { 2000 + random.below(3000) } else { FEW + random.below(500) };
            let spread = [2, 20, 400, 100_000][random.below(4)];
            let (kind, mask) = [(2, NEAR), (4, FAR)][random.below(2)];
            let mut theirs = draws(&mut random, count, spread, &handlers);
            let mut ours = theirs.clone();
            // SAFETY: lists of the draws above.
            unsafe { title(SORT, &mut list(&mut theirs, kind)) };
            SCRATCH.with_borrow_mut(|s| s.arrange(&mut ours, mask));
            assert!(content(&theirs) == content(&ours), "case {case}: order of {count}, kind {kind}, spread {spread}");
            // SAFETY: as above; the handlers are the memory above.
            unsafe {
                title(JOIN, &mut list(&mut theirs, kind));
                SCRATCH.with_borrow_mut(|s| s.join(&mut ours));
            }
            assert!(content(&theirs) == content(&ours), "case {case}: joined {count}");
        }
    }

    #[test]
    #[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn times() {
        let base = retail::title();
        // SAFETY: the title's code, compared.
        unsafe { same(base, &CODE) }.unwrap();
        BASE.store(base, Ordering::Relaxed);
        let mut random = Random(5);
        for count in [30, 100, 200, 400, 1500] {
            // Many lists in turn, for the processor not to learn their order.
            let lists: Vec<_> = (0..150_000 / count).map(|_| draws(&mut random, count, 100_000, &[0])).collect();
            let mut turn = lists.iter().cycle();
            let mut work = lists[0].clone();
            let copy = time(|| work.copy_from_slice(turn.next().unwrap()));
            let a = time(|| {
                work.copy_from_slice(turn.next().unwrap());
                // SAFETY: a list of the draws above.
                unsafe { title(SORT, &mut list(&mut work, 2)) };
            });
            let b = time(|| {
                work.copy_from_slice(turn.next().unwrap());
                SCRATCH.with_borrow_mut(|s| s.arrange(&mut work, NEAR));
            });
            println!("sort {count}: title {:.0} ns, ours {:.0} ns", a - copy, b - copy);
        }
    }
}
