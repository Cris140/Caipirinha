//! `locks`: each worker keeps two of the title's lock slots for itself.
//!
//! A word in an entity says which of 64 slots its lock uses. The first
//! thread to want the lock takes a slot from one list of free slots, the
//! last to leave gives it back, both with a `lock cmpxchg` on the list's
//! head, which so goes from processor to processor for every lock taken by
//! any of them. The compiler put the code of both into every function that
//! locks an entity. In 110 places that take and 109 that give, the slot now
//! comes from a word of the thread's own and goes back to it; when that word
//! holds none (or has no room for one more), the same code does what the
//! title's did.
//!
//! **The word** is a slot of the thread's in its TEB (`TlsAlloc`, one of the
//! first 64: `gs:[0x1480 + 8 * i]`; the original's is Linux's `fs:`): two bytes
//! with a slot's number and one each, 0 for none, the one put there last below,
//! and [`LIVE`] while the thread may keep any. It is 0 on a thread that never
//! asked, and on every thread while the switch is off.
//!
//! **Who keeps slots.** At the title's call that updates an entity ([`CALL`])
//! a thread sees whether its word agrees with the switch ([`settle`]). When
//! it turned on, the thread sits down in one of [`SEATS`] and takes the two
//! slots of that seat from the list; when it turned off, it puts back what
//! it keeps. Off, then, the title's list and its own way of using it are all
//! there is, from each thread's next entity on, and what is held at that
//! moment does not matter: a slot is only a number, and either way takes and
//! gives any.
//!
//! - **A slot given by another thread than took it** (the last to leave is
//!   any of those that waited) stays with the giver, or goes to the list if
//!   that keeps two or none.
//! - **A thread that ends** puts back what it keeps ([`Seat`]'s `Drop`), and
//!   its seat is free. One ended from outside (`TerminateThread`) takes two
//!   slots along; the title ends none so before its process does.
//! - **The list running out**: a taker then waits for a slot in the title's
//!   code and in ours. Kept slots are not in the list, and the title's other
//!   places (253 that take, 274 that give) use the list alone, so it can run
//!   out when 40 are held in place of 64: 20 threads with two entities
//!   locked each. If all of those wanted one more, they would wait for good,
//!   as they would at 64 in the title. How low the list gets is counted
//!   ([`LOW`]).
//!
//! The two slots of a seat share no line of memory with those of the next
//! ([`APART`]): 24 bytes of lock go with each slot, and neighbours would
//! take the line from each other as before the list's head.
//!
//! Adapted from GPL-3.0 code of another project.

use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use caipi_gpu::title_tasks::Count;
use caipi_loader::Change;
use windows_sys::Win32::System::Threading::{TLS_OUT_OF_INDEXES, TlsAlloc, TlsFree, TlsSetValue};

use super::{Item, jump};
use sites::{GIVES, MIXED, TAKES};

mod sites;

static ITEM: Item = Item::new("locks");
static SAT: Count = Count::new("lock slot seats taken");
static LEFT: Count = Count::new("lock slot seats left");
/// Looks at the list, and those that found fewer than [`FEW`] slots in it.
static LOOKS: Count = Count::new("lock slot lists looked at");
static LOW: Count = Count::new("of them with under 16 free");
const FEW: usize = 16;

/// The list: `[count of takes: 32][first slot: 16][the one behind it: 16]`,
/// from the lowest bit, and which slot is behind each.
const HEAD: usize = 0x0a9b_3da8;
const LINKS: usize = 0x0a9b_3d20;
/// The slots there are, and the number that ends the list.
const END: u16 = 0x40;
/// What the title has behind the end.
const BEHIND_END: u16 = 0x41;

/// The thread may keep slots.
const LIVE: u32 = 1 << 31;
/// The thread asked, and every seat was taken.
const REFUSED: u32 = 1 << 30;

/// The threads that may keep slots at once: the title's 8 workers of the
/// simulation, and those of others that update entities.
const SEATS: u32 = 12;
/// From one seat's first slot to the next one's.
const APART: u32 = 5;

/// The title's call of its entity update, and what it calls.
const CALL: usize = 0x052f_4070;
const UPDATE: usize = 0x0053_7580;

/// `TEB.TlsSlots`, and how many of them there are.
const TEB_SLOTS: usize = 0x1480;
const TEB_COUNT: u32 = 64;

/// Where the title's image is, and the word's offset in the TEB.
static BASE: AtomicUsize = AtomicUsize::new(0);
static WORD: AtomicUsize = AtomicUsize::new(0);
/// A bit for each seat that is taken.
static SEATED: AtomicU32 = AtomicU32::new(0);

#[inline(always)]
fn word() -> u32 {
    let word: u32;
    // SAFETY: a TLS slot of ours in the thread's TEB, or, with nothing
    // placed yet, its first field: only read.
    unsafe {
        std::arch::asm!("mov {:e}, gs:[{}]", out(reg) word, in(reg) WORD.load(Ordering::Relaxed),
            options(nostack, readonly, preserves_flags));
    }
    word
}

fn set_word(word: u32) {
    let at = WORD.load(Ordering::Relaxed);
    assert_ne!(at, 0);
    // SAFETY: a TLS slot of ours in the thread's TEB.
    unsafe { std::arch::asm!("mov gs:[{}], {:e}", in(reg) at, in(reg) word, options(nostack, preserves_flags)) };
}

fn head() -> &'static AtomicU64 {
    // SAFETY: the title's word, in its image, aligned and only used whole.
    unsafe { AtomicU64::from_ptr((BASE.load(Ordering::Relaxed) + HEAD) as *mut u64) }
}

fn link(slot: u16) -> &'static AtomicU16 {
    debug_assert!(slot <= END);
    // SAFETY: the title's row of 65, in its image.
    unsafe { AtomicU16::from_ptr((BASE.load(Ordering::Relaxed) + LINKS + 2 * usize::from(slot)) as *mut u16) }
}

fn list(takes: u32, first: u16, second: u16) -> u64 {
    u64::from(takes) | u64::from(first) << 32 | u64::from(second) << 48
}

/// Puts `slots` in front of the list, the first of them first.
fn give(slots: &[u16]) {
    let [first, .., last] = match slots {
        [] => return,
        [one] => [*one, *one],
        [first, .., last] => [*first, *last],
    };
    for pair in slots.windows(2) {
        link(pair[0]).store(pair[1], Ordering::Relaxed);
    }
    let mut seen = head().load(Ordering::Acquire);
    loop {
        let below = (seen >> 32) as u16;
        link(last).store(below, Ordering::Release);
        let second = if slots.len() == 1 { below } else { slots[1] };
        match head().compare_exchange_weak(seen, list(seen as u32, first, second), Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return,
            Err(now) => seen = now,
        }
    }
}

/// Takes `wanted` out of the list: those of them that are free now, first to
/// last. The list is empty meanwhile, for as long as it takes to go through
/// it once.
fn take(wanted: [u16; 2]) -> impl Iterator<Item = u16> {
    let mut seen = head().load(Ordering::Acquire);
    let mut slot = loop {
        let first = (seen >> 32) as u16;
        if first >= END {
            break END;
        }
        // One take, as the title counts them: whoever read the list before
        // and takes from it finds another count.
        let none = list((seen as u32).wrapping_add(1), END, BEHIND_END);
        match head().compare_exchange_weak(seen, none, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => break first,
            Err(now) => seen = now,
        }
    };
    let (mut found, mut others, mut count) = ([false; 2], [0; END as usize], 0);
    while slot < END && count < others.len() {
        match wanted.iter().position(|&w| w == slot) {
            Some(which) => found[which] = true,
            None => {
                others[count] = slot;
                count += 1;
            }
        }
        slot = link(slot).load(Ordering::Acquire);
    }
    give(&others[..count]);
    wanted.into_iter().zip(found).filter(|w| w.1).map(|w| w.0)
}

/// The thread's seat, while its word is [`LIVE`]. Leaves when the thread
/// ends.
struct Seat(std::cell::Cell<Option<u32>>);

thread_local! {
    static SEAT: Seat = const { Seat(std::cell::Cell::new(None)) };
}

impl Seat {
    /// Takes a free seat and its slots, and gives the thread's word.
    fn sit(&self) -> u32 {
        let mut taken = SEATED.load(Ordering::Relaxed);
        let seat = loop {
            let seat = taken.trailing_ones();
            if seat >= SEATS {
                return REFUSED;
            }
            match SEATED.compare_exchange_weak(taken, taken | 1 << seat, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => break seat,
                Err(now) => taken = now,
            }
        };
        self.0.set(Some(seat));
        SAT.add(1);
        let first = (seat * APART) as u16;
        take([first, first + 1]).fold(LIVE, |word, slot| LIVE | (word & 0xff) << 8 | (u32::from(slot) + 1))
    }

    /// Puts back what the thread keeps, and leaves its seat.
    fn leave(&self) {
        let Some(seat) = self.0.take() else { return };
        let word = word();
        set_word(0);
        for kept in [word >> 8 & 0xff, word & 0xff] {
            if kept != 0 {
                give(&[kept as u16 - 1]);
            }
        }
        SEATED.fetch_and(!(1 << seat), Ordering::AcqRel);
        LEFT.add(1);
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.leave();
    }
}

/// The thread's word as the switch has it (`on`).
#[inline(always)]
fn settle(on: bool) {
    if (word() & (LIVE | REFUSED) != 0) != on {
        change(on);
    }
}

#[cold]
fn change(on: bool) {
    // (No seat on a thread that is ending.)
    let _ = SEAT.try_with(|seat| {
        if on {
            set_word(seat.sit());
        } else {
            seat.leave();
            set_word(0);
        }
    });
}

/// Every so often: whether the list still has slots to spare. Others change
/// it meanwhile, so what is counted is about right and no more.
#[inline(always)]
fn look() {
    thread_local!(static TURN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
    let turn = TURN.get().wrapping_add(1);
    TURN.set(turn);
    if turn.is_multiple_of(4096) {
        LOOKS.add(1);
        if spare() < FEW {
            LOW.add(1);
        }
    }
}

/// How many slots the list has, up to [`FEW`].
#[cold]
fn spare() -> usize {
    let mut slot = (head().load(Ordering::Relaxed) >> 32) as u16;
    let mut count = 0;
    while slot < END && count < FEW {
        slot = link(slot).load(Ordering::Relaxed);
        count += 1;
    }
    count
}

unsafe extern "win64" fn update(entity: usize) -> usize {
    let on = ITEM.on();
    settle(on);
    if on {
        look();
    }
    // SAFETY: the title's function, called as it called it.
    unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn(usize) -> usize>(BASE.load(Ordering::Relaxed) + UPDATE)(entity) }
}

/// A register the title's code has a slot's number or the row of links in.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Reg {
    Rbx = 3,
    Rbp = 5,
    Rsi = 6,
    Rdi = 7,
    R8 = 8,
    R11 = 11,
    R12 = 12,
    R13 = 13,
    R14 = 14,
    R15 = 15,
}

impl Reg {
    /// Its bit in a REX prefix, and the rest of its number.
    fn parts(self) -> (u8, u8) {
        (self as u8 >> 3, self as u8 & 7)
    }
}

/// Where a short jump of [`Text`] goes.
#[derive(Clone, Copy)]
enum To {
    /// Behind the code.
    Done,
    /// To the title's own way with the list.
    Shared,
    /// To that with the head another thread left.
    Again,
}

/// Code for `at`, being written.
struct Text {
    at: usize,
    bytes: Vec<u8>,
    jumps: Vec<(usize, To)>,
    shared: usize,
    again: usize,
}

const JE: u8 = 0x74;
const JNE: u8 = 0x75;
const JS: u8 = 0x78;
const JNS: u8 = 0x79;
const JMP: u8 = 0xeb;

impl Text {
    fn new(at: usize) -> Text {
        Text { at, bytes: Vec::with_capacity(128), jumps: Vec::new(), shared: 0, again: 0 }
    }

    fn put(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    fn short(&mut self, opcode: u8, to: To) {
        self.put(&[opcode, 0]);
        self.jumps.push((self.bytes.len(), to));
    }

    /// `opcode` with `[rip + to]` behind it.
    fn reach(&mut self, opcode: &[u8], to: usize) -> Result<(), String> {
        self.put(opcode);
        let from = self.at + self.bytes.len() + 4;
        let far = i32::try_from(to as i64 - from as i64).map_err(|_| "the list is out of reach")?;
        self.put(&far.to_le_bytes());
        Ok(())
    }

    /// `mov eax, gs:[word]`, and to the shared way if the thread keeps none.
    fn load(&mut self, word: u32) {
        self.put(&[0x65, 0x8b, 0x04, 0x25]);
        self.put(&word.to_le_bytes());
        self.put(&[0x85, 0xc0]); // test eax, eax
        self.short(JNS, To::Shared);
    }

    /// `or eax, LIVE; mov gs:[word], eax`, and done.
    fn store(&mut self, word: u32) {
        self.put(&[0x0d, 0x00, 0x00, 0x00, 0x80, 0x65, 0x89, 0x04, 0x25]);
        self.put(&word.to_le_bytes());
        self.short(JMP, To::Done);
    }

    /// The code, filled up to `len` bytes with traps nothing reaches.
    fn finish(mut self, len: usize) -> Result<Vec<u8>, String> {
        if self.bytes.len() < len {
            self.short(JMP, To::Done);
        }
        if self.bytes.len() > len {
            return Err(format!("{} bytes of code for {len}", self.bytes.len()));
        }
        for &(from, to) in &self.jumps {
            let to = match to {
                To::Done => len,
                To::Shared => self.shared,
                To::Again => self.again,
            };
            self.bytes[from - 1] = i8::try_from(to as i64 - from as i64).map_err(|_| "a jump is too long")? as u8;
        }
        self.bytes.resize(len, 0xcc);
        Ok(self.bytes)
    }
}

/// What takes a slot at `at`: DL is its number, as the title's code leaves
/// it. `links` is the register the title has the row of links in; without
/// one its code sets R8 first, and comes back behind that to take another.
/// Of the registers the title's code changes, no other is read behind it.
fn take_code(base: usize, word: u32, at: usize, links: Option<Reg>) -> Result<Vec<u8>, String> {
    let mut t = Text::new(at);
    if links.is_none() {
        t.reach(&[0x4c, 0x8d, 0x05], base + LINKS)?; // lea r8, [LINKS]
    }
    t.load(word);
    t.put(&[0x0f, 0xb6, 0xd0, 0xff, 0xca]); // movzx edx, al; dec edx
    t.short(JS, To::Shared);
    t.put(&[0xc1, 0xe8, 0x08, 0x0f, 0xb6, 0xc0]); // shr eax, 8; movzx eax, al
    t.store(word);
    t.shared = t.bytes.len();
    t.reach(&[0x48, 0x8b, 0x05], base + HEAD)?; // mov rax, [HEAD]
    t.again = t.bytes.len();
    t.put(&[0x48, 0x89, 0xc2, 0x48, 0xc1, 0xea, 0x20]); // mov rdx, rax; shr rdx, 32
    t.put(&[0x66, 0x83, 0xfa, 0x40]); // cmp dx, END
    t.short(JE, To::Shared);
    // mov r9, rax; lea r10d, [rax + 1]; shr r9, 48
    t.put(&[0x49, 0x89, 0xc1, 0x44, 0x8d, 0x50, 0x01, 0x49, 0xc1, 0xe9, 0x30]);
    match links.unwrap_or(Reg::R8) {
        // movzx r11d, word [r8 + r9 * 2]; shl r9, 32; shl r11, 48; or r9, r11
        Reg::R8 => {
            t.put(&[0x47, 0x0f, 0xb7, 0x1c, 0x48]);
            t.put(&[0x49, 0xc1, 0xe1, 0x20, 0x49, 0xc1, 0xe3, 0x30, 0x4d, 0x09, 0xd9]);
        }
        // The same with R8, for a row in another register.
        links => {
            let (far, low) = links.parts();
            t.put(&[0x46 | far, 0x0f, 0xb7, 0x04, 0x48 | low]);
            t.put(&[0x49, 0xc1, 0xe1, 0x20, 0x49, 0xc1, 0xe0, 0x30, 0x4d, 0x09, 0xc1]);
        }
    }
    t.put(&[0x4d, 0x09, 0xca]); // or r10, r9
    t.reach(&[0xf0, 0x4c, 0x0f, 0xb1, 0x15], base + HEAD)?; // lock cmpxchg [HEAD], r10
    t.short(JNE, To::Again);
    t.finish(if links.is_none() { TAKE_WITH_LINKS } else { TAKE })
}

/// What gives the slot in `slot` back at `at`, in the `len` bytes the title
/// has for it. `others` are instructions of the title's that lie among them
/// and have nothing to do with the slot. No register the title's code
/// changes there is read behind it but those `others` set.
fn give_code(base: usize, word: u32, at: usize, len: usize, slot: Reg, others: &[u8]) -> Result<Vec<u8>, String> {
    let (far, low) = slot.parts();
    let mut t = Text::new(at);
    t.put(others);
    t.load(word);
    t.put(&[0xa9, 0x00, 0xff, 0x00, 0x00]); // test eax, 0xff00: two already
    t.short(JNE, To::Shared);
    t.put(&[0xc1, 0xe0, 0x08, 0x40 | far, 0x8d]); // shl eax, 8; lea ecx, [slot + 1]
    if low == 4 {
        t.put(&[0x4c, 0x24, 0x01]);
    } else {
        t.put(&[0x48 | low, 0x01]);
    }
    t.put(&[0x09, 0xc8]); // or eax, ecx
    t.store(word);
    t.shared = t.bytes.len();
    t.reach(&[0x4c, 0x8d, 0x05], base + LINKS)?; // lea r8, [LINKS]
    t.reach(&[0x48, 0x8b, 0x05], base + HEAD)?; // mov rax, [HEAD]
    t.again = t.bytes.len();
    t.put(&[0x48, 0x89, 0xc1, 0x48, 0xc1, 0xe9, 0x20]); // mov rcx, rax; shr rcx, 32
    t.put(&[0x66, 0x41 | far << 1, 0x89, 0x0c, 0x40 | low << 3]); // mov [r8 + slot * 2], cx
    t.put(&[0x0f, 0xb7, 0xc9, 0xc1, 0xe1, 0x10]); // movzx ecx, cx; shl ecx, 16
    t.put(&[0x40 | far, 0x0b, 0xc8 | low]); // or ecx, slot
    t.put(&[0x48, 0xc1, 0xe1, 0x20, 0x89, 0xc2, 0x48, 0x09, 0xd1]); // shl rcx, 32; mov edx, eax; or rcx, rdx
    t.reach(&[0xf0, 0x48, 0x0f, 0xb1, 0x0d], base + HEAD)?; // lock cmpxchg [HEAD], rcx
    t.short(JNE, To::Again);
    t.finish(len)
}

/// The bytes the title takes a slot in: with the row of links in a register
/// already, and with the `lea` that puts it there.
const TAKE: usize = 115;
const TAKE_WITH_LINKS: usize = 122;

/// One place of the title's: where, how many bytes, the first eight bytes of
/// their blake3, and what stands there now.
struct Place {
    at: usize,
    len: usize,
    hash: u64,
    code: Vec<u8>,
}

/// Every place of the image at `base`, with code for the word at `word`.
fn places(base: usize, word: u32) -> Result<Vec<Place>, String> {
    let mut places = Vec::with_capacity(TAKES.len() + GIVES.len() + MIXED.len());
    for &(at, links, hash) in TAKES {
        let code = take_code(base, word, base + at, links)?;
        places.push(Place { at, len: code.len(), hash, code });
    }
    let gives = GIVES.iter().map(|&(at, len, slot, hash)| (at, len, slot, &[][..], hash));
    for (at, len, slot, others, hash) in gives.chain(MIXED.iter().copied()) {
        places.push(Place { at, len, hash, code: give_code(base, word, base + at, len, slot, others)? });
    }
    Ok(places)
}

/// The changes `places` make to the image at `base`, if it holds the title's
/// own code at every one of them.
///
/// # Safety
/// `base` is where the title's image is mapped.
unsafe fn changes(base: usize, places: Vec<Place>) -> Result<Vec<Change>, String> {
    let change = |place: Place| {
        // SAFETY: mapped code, by contract.
        let old = unsafe { std::slice::from_raw_parts((base + place.at) as *const u8, place.len) }.to_vec();
        if blake3::hash(&old).as_bytes()[..8] != place.hash.to_be_bytes() {
            return Err(format!("other code at {:#x}", place.at));
        }
        Ok(Change { at: base + place.at, old, new: place.code })
    };
    places.into_iter().map(change).collect()
}

/// The TLS index taken at the start of the process, when some of the first
/// 64 are free: when the title is mapped, a hundred are taken (12/23).
static RESERVED: std::sync::OnceLock<Result<usize, String>> = std::sync::OnceLock::new();

pub(super) fn reserve() {
    let _ = RESERVED.set(thread_word());
}

/// Where in the TEB a new TLS index has its value. The index is kept until
/// the process ends.
fn thread_word() -> Result<usize, String> {
    const PROBE: u32 = 0x3a3a_0001;
    // SAFETY: a new index of the process, set and read on this thread.
    unsafe {
        let index = TlsAlloc();
        if index < TEB_COUNT {
            WORD.store(TEB_SLOTS + index as usize * 8, Ordering::Relaxed);
            if TlsSetValue(index, std::ptr::without_provenance(PROBE as usize)) != 0 && word() == PROBE {
                set_word(0);
                return Ok(WORD.load(Ordering::Relaxed));
            }
            WORD.store(0, Ordering::Relaxed);
        }
        if index != TLS_OUT_OF_INDEXES {
            TlsFree(index);
        }
        Err(format!("no TLS slot in the thread's TEB (index {index})"))
    }
}

/// # Safety
/// `base` is where the original image is mapped, and no title code runs.
pub(super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    let word = RESERVED.get_or_init(thread_word).clone()?;
    WORD.store(word, Ordering::Relaxed);
    BASE.store(base, Ordering::Relaxed);
    let place = || {
        let relay = caipi_loader::place_stub(base + CALL, &jump(update as *const () as usize)).map_err(|e| e.to_string())?;
        // SAFETY: by contract.
        let mut changes = unsafe { changes(base, places(base, word as u32)?) }?;
        let call = |to| caipi_loader::transfer(0xe8, base + CALL, 5, to).map_err(|e| e.to_string());
        changes.push(Change { at: base + CALL, old: call(base + UPDATE)?, new: call(relay)? });
        // SAFETY: by contract; the code was compared. No branch enters a place
        // but at its first byte, or behind the `lea` of one that takes, where
        // ours begins too (all 219 looked through, 12/23).
        unsafe { caipi_loader::patch_all(&changes) }.map_err(|e| e.to_string())
    };
    place().inspect_err(|_| WORD.store(0, Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::*};
    use std::time::{Duration, Instant};

    use super::super::retail::{self, Frame, Random};
    use super::*;

    /// A place that takes: where, and the register its row of links is in.
    type Take = (usize, Option<Reg>);
    /// One that gives: where, how long it is, and the register of the slot.
    type Give = (usize, usize, Reg);

    fn takes() -> Vec<Take> {
        TAKES.iter().map(|t| (t.0, t.1)).collect()
    }

    fn gives() -> Vec<Give> {
        let gives = GIVES.iter().map(|g| (g.0, g.1, g.2));
        gives.chain(MIXED.iter().map(|g| (g.0, g.1, g.2))).collect()
    }

    fn take_len(links: Option<Reg>) -> usize {
        if links.is_none() { TAKE_WITH_LINKS } else { TAKE }
    }

    /// Makes every place of the image come back to the tests behind it, by a
    /// jump of five bytes: some lie seven apart.
    fn stops(image: usize) {
        let ends = takes().into_iter().map(|t| (t.0, t.0 + take_len(t.1))).chain(gives().into_iter().map(|g| (g.0, g.0 + g.1)));
        let mut ends: Vec<_> = ends.collect();
        ends.sort_unstable();
        assert!(ends.windows(2).all(|w| w[0].1 + 5 <= w[1].0), "a stop would lie over a place");
        // (Where the file has its headers, and the image nothing.)
        let back = 0x100;
        retail::stop(image + back);
        for (_, end) in ends {
            let jump = caipi_loader::transfer(0xe9, image + end, 5, image + back).unwrap();
            // SAFETY: a copy of the image of the test's own, that nothing runs.
            unsafe { std::ptr::copy_nonoverlapping(jump.as_ptr(), (image + end) as *mut u8, 5) };
        }
    }

    /// The image with the places for which `ours` says so changed, and the
    /// word they use.
    fn image(ours: impl Fn(usize) -> bool) -> usize {
        let image = retail::map();
        let word = thread_word().unwrap();
        BASE.store(image, Relaxed);
        let mut at = 0;
        let mut places = places(image, word as u32).unwrap();
        assert_eq!(places.len(), 219);
        places.retain(|_| (at += 1, ours(at - 1)).1);
        // SAFETY: a copy of the image of this test's own, that nothing runs.
        unsafe { caipi_loader::patch_all(&changes(image, places).unwrap()) }.unwrap();
        stops(image);
        image
    }

    /// Runs the title's or our code at a place that takes.
    fn run_take(image: usize, (at, links): Take, behind_lea: bool, frame: &mut Frame) -> u16 {
        if let Some(links) = links.or(behind_lea.then_some(Reg::R8)) {
            frame.regs[links as usize] = (image + LINKS) as u64;
        }
        // SAFETY: the list in the image, not empty for good.
        unsafe { retail::run(image + at + if behind_lea { 7 } else { 0 }, frame) };
        u16::from(frame.regs[2] as u8)
    }

    /// The same for one that gives `slot`.
    fn run_give(image: usize, (at, _, reg): Give, links: usize, slot: u16, frame: &mut Frame) {
        // (R10 or R11, whichever the place reads the row through.)
        for other in [10, 11] {
            if other != reg as usize {
                frame.regs[other] = links as u64;
            }
        }
        frame.regs[reg as usize] = u64::from(slot);
        // SAFETY: as in `run_take`.
        unsafe { retail::run(image + at, frame) };
    }

    /// The list and the rows of links of the image at `at`.
    fn pool(at: usize) -> (u64, [u16; 65]) {
        // SAFETY: the image's data, which no other thread writes meanwhile.
        unsafe { (((at + HEAD) as *const u64).read(), ((at + LINKS) as *const [u16; 65]).read()) }
    }

    fn set_pool(at: usize, pool: &(u64, [u16; 65])) {
        // SAFETY: as in `pool`.
        unsafe {
            ((at + HEAD) as *mut u64).write(pool.0);
            ((at + LINKS) as *mut [u16; 65]).write(pool.1);
        }
    }

    /// A list of `slots` in order, taken from `takes` times.
    fn made(slots: &[u16], takes: u32) -> (u64, [u16; 65]) {
        let mut links = [0x1234; 65];
        links[usize::from(END)] = BEHIND_END;
        let all: Vec<u16> = slots.iter().copied().chain([END, BEHIND_END]).collect();
        for pair in all.windows(2) {
            links[usize::from(pair[0])] = pair[1];
        }
        (list(takes, all[0], all[1]), links)
    }

    /// The free slots of the list at `at`, first to last.
    fn free(at: usize) -> Vec<u16> {
        let (head, links) = pool(at);
        let mut slots = Vec::new();
        let mut slot = (head >> 32) as u16;
        while slot < END && slots.len() < 100 {
            slots.push(slot);
            slot = links[usize::from(slot)];
        }
        slots
    }

    fn shuffled(random: &mut Random, count: usize) -> Vec<u16> {
        let mut slots: Vec<u16> = (0..END).collect();
        for i in 0..slots.len() {
            let with = i + random.below(slots.len() - i);
            slots.swap(i, with);
        }
        slots.truncate(count);
        slots
    }

    /// Each of the 219 places, on lists at random: with nothing kept, the
    /// slot, the list and every register but those the code is free to lose
    /// are as the title's code leaves them; with slots kept, the list is
    /// touched only if the thread has none to give or no room for one more.
    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn every_place_takes_and_gives_as_the_title_does() {
        let theirs = retail::map();
        stops(theirs);
        let ours = image(|_| true);
        let mut random = Random(0xa9b3);
        let mut cases = 0;
        // RAX, RCX, RDX and R8 to R11.
        let lost = |r: usize| matches!(r, 0..=2 | 8..=11);
        for place in 0..219 {
            for case in 0..60u32 {
                let count = if case % 3 == 0 { 1 + random.below(3) } else { 1 + random.below(63) };
                let mut slots = shuffled(&mut random, count + 1);
                let held = slots.pop().unwrap();
                let before = made(&slots, random.next() as u32);
                let kept = [0, REFUSED, LIVE, LIVE | 7, LIVE | 9 << 8 | 64][case as usize % 5];
                let mut start = Frame::new();
                start.stack.iter_mut().for_each(|word| *word = random.next());
                start.regs.iter_mut().for_each(|r| *r = random.next());
                let mut runs = [theirs, ours].map(|at| {
                    set_pool(at, &before);
                    set_word(kept);
                    let mut frame = start;
                    let (slot, links) = if let Some(&take) = takes().get(place) {
                        (run_take(at, take, take.1.is_none() && case % 2 == 0, &mut frame), take.1)
                    } else {
                        // (An empty list takes one back too.)
                        let give = gives()[place - 110];
                        if case % 7 == 0 {
                            set_pool(at, &made(&[], 5));
                        }
                        run_give(at, give, at + LINKS, held, &mut frame);
                        (held, None)
                    };
                    for r in (0..16).filter(|&r| lost(r) || links.is_some_and(|l| l as usize == r)) {
                        frame.regs[r] = 0;
                    }
                    (slot, pool(at), frame, word())
                });
                let taking = place < 110;
                let first = (kept & 0xff) as u16;
                let from_word = kept & LIVE != 0 && if taking { first != 0 } else { kept & 0xff00 == 0 };
                if from_word {
                    // The list as it was, and the thread's word instead.
                    runs[0].1 = if !taking && case % 7 == 0 { made(&[], 5) } else { before };
                    if taking {
                        runs[0].0 = first - 1;
                        runs[0].3 = LIVE | (kept >> 8 & 0xff);
                    } else {
                        runs[0].3 = LIVE | (kept & 0xff) << 8 | u32::from(held + 1);
                    }
                }
                assert!(runs[0] == runs[1], "place {place}, case {case}, word {kept:#x}: {:x?} {:x?}", runs[0], runs[1]);
                cases += 1;
            }
        }
        set_word(0);
        println!("{cases} cases");
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn a_seat_takes_its_own_slots_and_puts_them_back() {
        let at = image(|_| false);
        let mut random = Random(0x5ea7);
        for count in [0, 1, 2, 10, 63, 64] {
            for _ in 0..200 {
                let slots = shuffled(&mut random, count);
                set_pool(at, &made(&slots, 77));
                settle(false);
                assert_eq!((word(), free(at)), (0, slots.clone()));
                assert_eq!(spare(), count.min(FEW));
                settle(true);
                let mine: Vec<u16> = [0, 1].into_iter().filter(|s| slots.contains(s)).collect();
                let kept = word();
                let in_word = [kept >> 8 & 0xff, kept & 0xff].into_iter().filter(|&b| b != 0).map(|b| b as u16 - 1);
                assert_eq!((kept & LIVE, in_word.collect::<Vec<_>>()), (LIVE, mine.clone()));
                let others: Vec<u16> = slots.iter().copied().filter(|&s| s > 1).collect();
                assert_eq!(free(at), others, "in the order they had");
                settle(true);
                assert_eq!(word(), kept);
                settle(false);
                let mut back = free(at);
                back.sort_unstable();
                let mut all = slots.clone();
                all.sort_unstable();
                assert_eq!((word(), back, SEATED.load(Relaxed)), (0, all, 0));
            }
        }
        // More threads than seats: the last ones use the list alone.
        set_pool(at, &made(&shuffled(&mut random, 64), 0));
        let ready = std::sync::Barrier::new(16);
        let words = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|threads| {
            for _ in 0..16 {
                threads.spawn(|| {
                    settle(true);
                    words.lock().unwrap().push(word());
                    ready.wait();
                });
            }
        });
        let words = words.into_inner().unwrap();
        assert_eq!(words.iter().filter(|&&w| w == REFUSED).count(), 4);
        let mut slots: Vec<u32> = words.iter().filter(|&&w| w & LIVE != 0).flat_map(|w| [w & 0xff, w >> 8 & 0xff]).collect();
        slots.sort_unstable();
        let seats: Vec<u32> = (0..12).flat_map(|s| [s * 5 + 1, s * 5 + 2]).collect();
        assert_eq!(slots, seats);
        // They ended with their slots: all are back.
        let mut back = free(at);
        back.sort_unstable();
        assert_eq!((back, SEATED.load(Relaxed)), ((0..64).collect(), 0));
    }

    /// Which slots are held now, by anyone.
    static HELD: [AtomicU8; 64] = [const { AtomicU8::new(0) }; 64];
    /// Slots on their way from the thread that took them to another.
    static PASSED: [AtomicU8; 8] = [const { AtomicU8::new(0) }; 8];
    static ON: AtomicBool = AtomicBool::new(false);
    static STOP: AtomicBool = AtomicBool::new(false);

    /// A thread that takes, gives and passes on slots for a while, never
    /// holding more than `most`: how many it took.
    fn work(at: usize, seed: u64, most: usize, passes: bool) -> u64 {
        let mut random = Random(seed);
        let (takes, gives) = (takes(), gives());
        let mut frame = Frame::new();
        let (mut mine, mut took) = (Vec::new(), 0);
        let until = 2000 + random.below(20_000);
        for turn in 0.. {
            if turn % 16 == 0 {
                settle(ON.load(Relaxed));
            }
            let leaving = turn >= until || STOP.load(Relaxed);
            if leaving && mine.is_empty() {
                break;
            }
            let what = random.below(8);
            if !leaving && what < 4 && mine.len() < most {
                let slot = run_take(at, takes[random.below(takes.len())], false, &mut frame);
                assert_eq!(HELD[usize::from(slot)].swap(1, AcqRel), 0, "slot {slot} is held twice");
                mine.push(slot);
                took += 1;
            } else if passes && what == 4 && !mine.is_empty() {
                let i = random.below(mine.len());
                let there = PASSED[random.below(8)].swap(mine[i] as u8 + 1, AcqRel);
                if there == 0 {
                    mine.swap_remove(i);
                } else {
                    mine[i] = u16::from(there) - 1;
                }
            } else if !mine.is_empty() {
                let slot = mine.swap_remove(random.below(mine.len()));
                assert_eq!(HELD[usize::from(slot)].swap(0, AcqRel), 1, "slot {slot} was not held");
                run_give(at, gives[random.below(gives.len())], at + LINKS, slot, &mut frame);
            }
        }
        // (It ends with what it keeps in its word.)
        took
    }

    /// Eight threads at the title's places and at ours, every other one of
    /// each, on one list, while the switch turns, threads end and others
    /// start, and slots go from one to another: none is held twice, and in
    /// the end none is missing.
    fn all_slots_stay(most: usize, away: usize, passes: bool) {
        let at = image(|place| place % 2 == 0);
        let mut slots = shuffled(&mut Random(0x64), 64);
        set_pool(at, &made(&slots, u32::MAX - 1000));
        // Some that never come back: the list runs out now and then. (Not for
        // good: eight threads that wait hold one fewer than `most` each, and
        // at the title's places may keep two more.)
        assert!(8 * (most - 1 + 2) < 64 - away);
        let away: Vec<u16> = (0..away).map(|_| run_take(at, takes()[0], false, &mut Frame::new())).collect();
        let until = Instant::now() + Duration::from_secs(5);
        let took: u64 = std::thread::scope(|threads| {
            let workers: Vec<_> = (0..8u64)
                .map(|i| {
                    threads.spawn(move || {
                        let (mut took, mut seed) = (0, 0x9e37_79b9 * (i + 1));
                        while Instant::now() < until {
                            seed += 0x1_0001;
                            took += std::thread::spawn(move || work(at, seed, most, passes)).join().unwrap();
                        }
                        took
                    })
                })
                .collect();
            while Instant::now() < until {
                std::thread::sleep(Duration::from_micros(700));
                ON.fetch_xor(true, Relaxed);
            }
            workers.into_iter().map(|w| w.join().unwrap()).sum()
        });
        let passed = PASSED.iter().map(|p| p.swap(0, Relaxed)).filter(|&p| p != 0).map(|p| u16::from(p) - 1);
        let mut found: Vec<u16> = free(at).into_iter().chain(passed).chain(away).collect();
        found.sort_unstable();
        slots.sort_unstable();
        println!("{took} slots taken; seats taken {SEATED:?}");
        assert_eq!((found, SEATED.load(Relaxed)), (slots, 0));
        assert!(took > 100_000);
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn no_slot_is_lost_or_held_twice() {
        all_slots_stay(3, 0, true);
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn a_list_that_runs_out_makes_them_wait_and_no_more() {
        all_slots_stay(5, 14, false);
    }

    /// The hook at the title's call, placed with everything else.
    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn it_goes_in_whole_or_not_at_all() {
        let at = retail::map();
        let byte = (at + MIXED[3].0 + 9) as *mut u8;
        // SAFETY: a copy of the image of this test's own, that nothing runs.
        unsafe {
            let before = std::slice::from_raw_parts((at + 0x1000) as *const u8, 0x5f3_fa00).to_vec();
            *byte ^= 1;
            assert_eq!(install(at, 0), Err(format!("other code at {:#x}", MIXED[3].0)));
            *byte ^= 1;
            assert!(before == std::slice::from_raw_parts((at + 0x1000) as *const u8, 0x5f3_fa00));
            assert_eq!(WORD.load(Relaxed), 0);
            install(at, 0).unwrap();
            assert_ne!(WORD.load(Relaxed), 0);
            // The update, in its place a function that gives its argument.
            std::ptr::copy_nonoverlapping([0x48u8, 0x89, 0xc8, 0xc3].as_ptr(), (at + UPDATE) as *mut u8, 4);
            retail::stop(at + CALL + 5);
            let mut frame = Frame::new();
            retail::run(at + CALL, &mut frame);
            assert_eq!(frame.regs[0], Frame::new().regs[1]);
        }
    }

    /// Links a place that takes and one that gives into a round, with `work`
    /// turns of a loop of one cycle behind each; how many rounds is in the
    /// frame at [`ROUNDS`]. Gives where to begin, and a round of the work
    /// alone.
    fn round(image: usize, work: u32) -> (usize, usize) {
        let ((take, _), (give, len, slot)) = (takes()[0], gives()[0]);
        assert!(![1, 2, 4].contains(&(slot as usize)));
        // mov ecx, work; dec ecx; jnz
        let mut busy = vec![0xb9];
        busy.extend(work.to_le_bytes());
        busy.extend([0xff, 0xc9, 0x75, 0xfc]);
        let mut at = image + 0x200;
        let mut write = |parts: &[&[u8]], to: usize| {
            let from = at;
            let mut code = parts.concat();
            code.extend(caipi_loader::transfer(0xe9, from + code.len(), 5, to).unwrap());
            at += code.len();
            assert!(at < image + 0x400);
            // SAFETY: a copy of the image of the test's own, where the file
            // has its headers.
            unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), from as *mut u8, code.len()) };
            from
        };
        // dec dword [rsp + ROUNDS]; jz +5: past the jump to the next round.
        let count = [0xff, 0x8c, 0x24, 0xf0, 0x01, 0, 0];
        let last = [0x0f, 0x84];
        let end = |write: &mut dyn FnMut(&[&[u8]], usize) -> usize, next: usize| {
            let done = write(&[], image + 0x100);
            let mut body = busy.clone();
            body.extend(count);
            body.extend(last);
            // From behind this jump, itself behind the body, back to `done`.
            let far = done as i64 - (done as i64 + 5 + body.len() as i64 + 4);
            body.extend((far as i32).to_le_bytes());
            write(&[&body], next)
        };
        let far = (slot as u8) >> 3;
        // movzx slot, dl
        let hand = [0x40 | far << 2, 0x0f, 0xb6, 0xc2 | (slot as u8 & 7) << 3];
        let given = end(&mut write, image + take);
        let taken = write(&[&hand, &busy], image + give);
        for (from, to) in [(image + take + TAKE_WITH_LINKS, taken), (image + give + len, given)] {
            let jump = caipi_loader::transfer(0xe9, from, 5, to).unwrap();
            // SAFETY: as above, where `stops` put a jump as long.
            unsafe { std::ptr::copy_nonoverlapping(jump.as_ptr(), from as *mut u8, 5) };
        }
        // The work alone: the first half goes to the second, that to the first.
        let half = image + 0x380;
        let second = end(&mut write, half);
        let mut first = busy.clone();
        first.extend(caipi_loader::transfer(0xe9, half + first.len(), 5, second).unwrap());
        assert!(half + first.len() < image + 0x400);
        // SAFETY: as above.
        unsafe { std::ptr::copy_nonoverlapping(first.as_ptr(), half as *mut u8, first.len()) };
        (image + take, half)
    }

    /// Where a round counts, in the frame's stack.
    const ROUNDS: usize = 0x1f0;

    #[test]
    #[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn times() {
        let theirs = retail::map();
        stops(theirs);
        let ours = image(|_| true);
        const N: u64 = 200_000;
        for (threads, work) in [(1, 1), (1, 400), (4, 1), (4, 400), (8, 1), (8, 400), (8, 2000)] {
            let places = [round(theirs, work), round(ours, work)];
            let measure = |what: u32| {
                let (image, at) = match what {
                    0 => (ours, places[1].1),
                    1 => (theirs, places[0].0),
                    _ => (ours, places[1].0),
                };
                set_pool(image, &made(&(0..64).collect::<Vec<_>>(), 0));
                BASE.store(image, Relaxed);
                let ready = std::sync::Barrier::new(threads);
                let times: Vec<f64> = std::thread::scope(|scope| {
                    let run = || {
                        settle(what == 2);
                        let mut frame = Frame::new();
                        frame.put(ROUNDS, N);
                        ready.wait();
                        let from = Instant::now();
                        // SAFETY: the rounds above, which end behind the last.
                        unsafe { retail::run(at, &mut frame) };
                        from.elapsed().as_nanos() as f64 / N as f64
                    };
                    let all: Vec<_> = (0..threads).map(|_| scope.spawn(run)).collect();
                    all.into_iter().map(|t| t.join().unwrap()).collect()
                });
                times.iter().sum::<f64>() / threads as f64
            };
            let [none, title, kept, shared] = [0, 1, 2, 3].map(|what| {
                let mut times: Vec<f64> = (0..9).map(|_| measure(what)).collect();
                times.sort_by(f64::total_cmp);
                times[4]
            });
            println!(
                "a slot taken and given, {threads} threads, with {none:.1} ns of other work in it: \
                 title {title:.1} ns, ours {kept:.1} ns, ours with none kept {shared:.1} ns",
            );
        }
    }
}
