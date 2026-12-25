//! Buffers the engine writes in the card's memory itself, with no copy of ours at the unlock.
//!
//! An unlock names no part of a buffer, so [`super::buffers`] copies all of it to the card: some 40 buffers and 10 MiB in a frame in the city, most of it
//! as it was there already. But the card's copy lies in memory the processor writes in place, as all of the engine's buffers did on the console. So
//! a lock can hand that memory out, and then the unlock has nothing left to do.
//!
//! That is right where the engine only writes through a lock's pointer: reading there takes the processor 65 times as long, and what the title's memory
//! holds is old from then on. So only those buffers are taken whose lock ends at a place of the engine's code on a list ([`WRITERS`]). Of each of
//! those it was read in the code that it only writes there, and does not look into the buffer beside its locks; the translation has handed the
//! same ones out the same way for a day, once with the title's memory under them unreadable, and nobody missed it. Nobody of ours reads the title's
//! memory of a buffer either: what we want of it we take where the card has it ([`Space::read`]).
//!
//! A buffer is taken at such an unlock, when no other lock on it is open and its bytes have just gone to the card. From its next lock on the card's memory is
//! handed out ([`Straight::handed`]), if that is one piece for the processor: a granule's memory can lie anywhere ([`Space::one_piece`]).
//! Whoever locks it to read gets the title's memory, with the card's bytes in it, and the buffer is let alone from then on.
//!
//! What an unlock has to do follows from the lock's own pointer, not from our books: what was handed out is what was written.
//!
//! `CAIPI_PC_STRAIGHT=0`: none is ([`ByTurns`]).
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};

use super::by_turns::ByTurns;
use super::counted::Who;
use super::space::Space;

/// Where the engine ends a lock of a buffer that it has only written to (what the unlock returns to).
const WRITERS: [usize; 16] = [
    // Cloth: one lock is open nearly the whole frame.
    0x2bd_25ba, //
    0x16f_0426, 0x16f_0544, 0x16f_0668, 0x16f_1e59, //
    0xb5_c87a, 0xc1_6a7e, 0x3_848a, 0x27b_0487, 0x550_d138, 0x16c_8d62, 0x550_d08c, //
    0x39d_a399, 0x1c_cd87, 0xc4_4d52, 0x338_dbac,
];

/// The ways to lock a buffer (at 0x3c of the engine's lock) in which the title only writes: to write, to begin anew, to add.
const WRITES: [u8; 3] = [2, 4, 5];

#[derive(Default)]
struct Books {
    /// By object: the bytes of those that are taken.
    taken: HashMap<usize, (u64, u64)>,
    /// How many locks are open on an object.
    open: HashMap<usize, u32>,
    /// Somebody locked it to read: never again.
    never: HashSet<usize>,
    /// Since the last line, by who ended the lock: how often, and bytes that were copied.
    copied: HashMap<usize, (u64, u64)>,
    /// Since then: buffers handed out, their bytes; bytes left out that were not written; brought back to the title's memory; on the list, but not in one
    /// piece.
    handed: u64,
    spared: u64,
    left: u64,
    back: u64,
    pieces: u64,
}

pub(super) struct Straight {
    books: Mutex<Books>,
    turns: ByTurns,
}

impl Straight {
    pub(super) fn new() -> Straight {
        Straight::with(ByTurns::of("CAIPI_PC_STRAIGHT"))
    }

    pub(super) fn with(turns: ByTurns) -> Straight {
        Straight { books: Mutex::default(), turns }
    }

    fn books(&self) -> MutexGuard<'_, Books> {
        self.books.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The engine opened a lock on a buffer of `len` bytes at `address` and got `from` to write or read there. What it gets instead, if anything.
    ///
    /// # Safety
    /// The buffer is the title's own and alive, `from` lies in it.
    pub(super) unsafe fn opened(&self, space: &Space, object: usize, (address, len): (u64, u64), from: usize, mode: u8) -> Option<usize> {
        let b = &mut *self.books();
        let others = {
            let open = b.open.entry(object).or_default();
            *open += 1;
            *open - 1
        };
        let bytes = *b.taken.get(&object)?;
        let off = (from as u64).wrapping_sub(address);
        let same = bytes == (address, len) && off < len;
        let card = space.one_piece(bytes.0, bytes.1);
        // (Whoever locks it a second time gets what the first lock has, whatever is known by then.)
        let still = self.turns.on() && !b.never.contains(&object);
        if same && WRITES.contains(&mode) && (still || others != 0) && let Some(card) = card {
            b.handed += 1;
            b.spared += len;
            return Some(card + off as usize);
        }
        // The title's memory is what the engine sees from here on.
        if WRITES.contains(&mode) || others == 0 {
            b.taken.remove(&object);
        }
        if !WRITES.contains(&mode) {
            b.never.insert(object);
        }
        b.back += 1;
        // SAFETY: the caller's: the buffer's own memory. (Its bytes of now, whoever may still write the card's.)
        let there = same && unsafe { space.read(address, address as *mut u8, len) };
        if !there {
            tracing::warn!("PC renderer: a buffer written in the card's memory has another place now: {bytes:x?}, {len:#x} at {address:#x}");
        }
        None
    }

    /// The lock ends. Whether another is open on the object still.
    pub(super) fn closed(&self, object: usize) -> bool {
        let b = &mut *self.books();
        let left = b.open.get(&object).map_or(0, |n| n - 1);
        if left == 0 { b.open.remove(&object) } else { b.open.insert(object, left) };
        left != 0
    }

    /// Whether what the lock handed out was the card's memory: then all of it is there.
    pub(super) fn handed(&self, space: &Space, (address, len): (u64, u64), from: usize) -> bool {
        (from as u64).wrapping_sub(address) >= len && space.one_piece(address, len).is_some_and(|card| from.wrapping_sub(card) < len as usize)
    }

    /// Whether a buffer is taken as soon as all of its bytes went to the card at this unlock, if it is one that `may` be.
    pub(super) fn takes(&self, space: &Space, object: usize, bytes: (u64, u64), may: bool, who: Who) -> bool {
        may && self.turns.on() && WRITERS.contains(&who.at) && space.one_piece(bytes.0, bytes.1).is_some() && {
            let b = self.books();
            !b.never.contains(&object) && !b.open.contains_key(&object)
        }
    }

    /// At the end of a lock `copied` bytes of a buffer went to the card. If that is all of them the card has what the title's memory has, and the buffer is
    /// taken, if it is one that `may` be and whoever wrote there does nothing else.
    pub(super) fn copied(&self, space: &Space, object: usize, bytes: (u64, u64), copied: u64, may: bool, who: Who) {
        let b = &mut *self.books();
        let c = b.copied.entry(who.at).or_default();
        *c = (c.0 + 1, c.1 + copied);
        if b.taken.remove(&object).is_some() {
            // (Not one of those whose lock we saw: that would have handed out the card's memory, or taken the buffer out of the books.)
            b.never.insert(object);
            tracing::warn!("PC renderer: a buffer written in the card's memory was written in the title's at +{:#x}: {bytes:x?}", who.at);
        }
        if copied != bytes.1 {
            b.left += bytes.1 - copied;
        } else if may && self.turns.on() && WRITERS.contains(&who.at) && !b.never.contains(&object) && !b.open.contains_key(&object) {
            if space.one_piece(bytes.0, bytes.1).is_some() {
                b.taken.insert(object, bytes);
            } else {
                b.pieces += 1;
            }
        }
    }

    /// The engine wrote into the title's memory of a buffer without a lock: it does so with this one.
    pub(super) fn filled(&self, object: usize) {
        let b = &mut *self.books();
        b.never.insert(object);
        if b.taken.remove(&object).is_some() {
            tracing::warn!("PC renderer: a buffer written in the card's memory was written without a lock");
        }
    }

    /// The object is gone, or another now.
    pub(super) fn gone(&self, object: usize) {
        let b = &mut *self.books();
        b.taken.remove(&object);
        b.open.remove(&object);
        b.never.remove(&object);
    }

    /// For the log; the next turn begins.
    pub(super) fn line(&self) -> String {
        let on = self.turns.next();
        let b = &mut *self.books();
        let mut all: Vec<_> = std::mem::take(&mut b.copied).into_iter().collect();
        all.sort_by_key(|(_, (_, bytes))| std::cmp::Reverse(*bytes));
        let sum: u64 = all.iter().map(|(_, (_, bytes))| bytes).sum();
        let most: Vec<_> = all.iter().take(8).map(|(at, (n, bytes))| format!("+{at:#x} {n}x {} KiB", bytes >> 10)).collect();
        let [handed, spared, left, back, pieces] = [&mut b.handed, &mut b.spared, &mut b.left, &mut b.back, &mut b.pieces].map(std::mem::take);
        format!(
            "straight {}: {} buffers are written in the card's memory, {handed} times since the last line ({} MiB not copied), and {} MiB nobody had written; {back} back in the \
             title's, {pieces} times one was in pieces; {} MiB copied, for {}",
            on,
            b.taken.len(),
            spared >> 20,
            left >> 20,
            sum >> 20,
            most.join(", ")
        )
    }
}
