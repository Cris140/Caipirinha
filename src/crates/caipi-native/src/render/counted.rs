//! How much of a buffer the engine wrote, where it has counted that itself.
//!
//! An unlock names no part of a buffer, so all of it goes to the card ([`super::buffers`]), and what the engine makes anew for each frame has room for the
//! worst of them: in the city 8 MiB a frame were copied for some hundred KiB that were new. At some places the number of records is still at hand when the
//! unlock is called: in a register of the caller's, or in the engine's memory ([`PLACES`]; each was read in the code). There so many go to the card. What
//! lies behind them is there from the time before: a buffer goes to the card as a whole when it is made, and whatever was written since was counted.
//!
//! That is looked at: now and then a piece of what was left out is compared with the card's ([`Counted::rest_is_there`]). Should it ever not be the same
//! the place is not believed any more, and the log says so.
//!
//! Buffers written where the card has them have nothing to copy ([`super::straight`]). Some of the same places write to one that lies in pieces.
//!
//! `CAIPI_PC_COUNTED=0`: all is copied, but for the instances of a structure for rays ([`ByTurns`]).
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use super::by_turns::ByTurns;
use super::space::Space;

/// Who unlocked: what the call returns to, from the image's beginning, the caller's `rbx` and `rsi`, and where the image is.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Who {
    pub at: usize,
    pub rbx: u64,
    pub rsi: u64,
    pub base: usize,
}

/// Where the number is.
#[derive(Clone, Copy, Debug)]
enum Count {
    Rbx,
    /// The low half of `esi`.
    Si,
    /// 32 bits so far behind what `rsi` points to.
    BehindRsi(usize),
    /// 16 or 32 bits of the image's.
    Word(usize),
    Dword(usize),
}

/// The instances of a structure for rays. (These were never copied whole, whatever the switch says.)
const INSTANCES: usize = 0x7_58e8;

/// What an unlock returns to, where the number of records is that were written, from the first on, and the bytes of one.
///
/// (Not the one that returns to +0x384d3, though the count behind its `rsi` is where whoever writes a record takes its number from: jobs on other threads
/// write there, and in the game something was found behind so many.)
const PLACES: [(usize, Count, u64); 6] = [
    (INSTANCES, Count::Rbx, 64),
    // A list of numbers, mostly an empty one in a buffer of 2 MiB: what the function that fills it said it has written.
    (0xa0_5d85, Count::BehindRsi(0x24), 4),
    (0x16f_0426, Count::Word(0x840_d918), 116),
    // The same number the engine copied so many with, just before.
    (0x16f_0544, Count::Si, 68),
    (0x16f_0668, Count::Dword(0x840_644c), 48),
    (0x16f_1e59, Count::Dword(0x840_c804), 176),
];

impl Who {
    /// How many bytes from the first on were written into a buffer of `len`, if the place says so.
    ///
    /// # Safety
    /// A call of the engine's, whose registers and image these are.
    unsafe fn wrote(&self, len: u64) -> Option<u64> {
        let (_, count, each) = PLACES.iter().find(|(at, ..)| *at == self.at)?;
        // SAFETY: the caller's: at this place `rsi` points to a record of the engine's, and the image is there.
        let n = unsafe {
            match *count {
                Count::Rbx => self.rbx,
                Count::Si => self.rsi & 0xffff,
                Count::BehindRsi(off) => u64::from(((self.rsi as usize + off) as *const u32).read_unaligned()),
                Count::Word(at) => u64::from(((self.base + at) as *const u16).read_unaligned()),
                Count::Dword(at) => u64::from(((self.base + at) as *const u32).read_unaligned()),
            }
        };
        n.checked_mul(*each).filter(|bytes| *bytes <= len)
    }
}

/// Every how many times something is looked at, and how many bytes of it.
const LOOKS: u64 = 64;
const PIECE: u64 = 64 << 10;

#[derive(Default)]
struct Place {
    times: u64,
    looked: u64,
    /// Something was not there: all is copied from then on.
    wrong: bool,
    /// Bytes left out since the last line.
    left: u64,
}

pub(super) struct Counted {
    turns: ByTurns,
    places: Mutex<HashMap<usize, Place>>,
}

impl Counted {
    pub(super) fn new() -> Counted {
        Counted::with(ByTurns::of("CAIPI_PC_COUNTED"))
    }

    pub(super) fn with(turns: ByTurns) -> Counted {
        Counted { turns, places: Mutex::default() }
    }

    fn places(&self) -> MutexGuard<'_, HashMap<usize, Place>> {
        self.places.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// How many bytes from the first on were written into a buffer of `len`, if that is known and believed.
    ///
    /// # Safety
    /// As [`Who::wrote`].
    pub(super) unsafe fn wrote(&self, who: Who, len: u64) -> Option<u64> {
        // SAFETY: the caller's.
        let wrote = unsafe { who.wrote(len) }?;
        (who.at == INSTANCES || self.turns.on() && !self.places().get(&who.at).is_some_and(|p| p.wrong)).then_some(wrote)
    }

    /// Only the first `wrote` bytes of the buffer of `len` bytes at `address` went to the card. Whether the card has the others as the title has them, as
    /// far as it was looked at.
    ///
    /// # Safety
    /// The buffer is the title's and alive.
    pub(super) unsafe fn rest_is_there(&self, space: &Space, who: Who, (address, len): (u64, u64), wrote: u64) -> bool {
        if who.at == INSTANCES || wrote >= len {
            return true;
        }
        let piece = {
            let mut places = self.places();
            let p = places.entry(who.at).or_default();
            p.times += 1;
            p.left += len - wrote;
            if p.times % LOOKS != 1 {
                return true;
            }
            p.looked += 1;
            // (Another piece each time.)
            let from = wrote + (p.looked - 1) * PIECE % (len - wrote);
            from..(from + PIECE).min(len)
        };
        let mut there = vec![0u8; (piece.end - piece.start) as usize];
        // SAFETY: the caller's; room for so many.
        let same = unsafe {
            space.read(address + piece.start, there.as_mut_ptr(), there.len() as u64)
                && there == std::slice::from_raw_parts((address + piece.start) as *const u8, there.len())
        };
        if !same {
            self.places().entry(who.at).or_default().wrong = true;
            tracing::warn!("PC renderer: more was written than the {wrote} bytes counted at +{:#x}, in {piece:x?} of {len:#x}: from here on all is copied there", who.at);
        }
        same
    }

    /// For the log; the next turn begins.
    pub(super) fn line(&self) -> String {
        let on = self.turns.next();
        let mut places = self.places();
        let mut left = 0;
        let mut looked = 0;
        let mut wrong = Vec::new();
        for (at, p) in places.iter_mut() {
            left += std::mem::take(&mut p.left);
            looked += p.looked;
            if p.wrong {
                wrong.push(format!("+{at:#x}"));
            }
        }
        let wrong = if wrong.is_empty() { "all of it was there".into() } else { format!("NOT there at {}", wrong.join(", ")) };
        format!("counted {on}: {} MiB left out that nobody wrote; looked at {looked} times since the start: {wrong}", left >> 20)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engines_counts_say_what_was_written() {
        let wrote = |who: Who, len| unsafe { who.wrote(len) };
        let rays = |rbx| Who { at: INSTANCES, rbx, ..Who::default() };
        assert_eq!([0, 3, 64, 65, u64::MAX / 2].map(|n| wrote(rays(n), 4096)), [Some(0), Some(192), Some(4096), None, None]);
        assert_eq!(wrote(Who { at: 0x2bd_25ba, rbx: 3, ..Who::default() }, 4096), None, "a place that says nothing");
        assert_eq!(wrote(Who { at: 0x16f_0544, rsi: 0xffff_0002, ..Who::default() }, 4096), Some(136), "the low half");

        let mut record = [0u32; 10];
        record[9] = 7;
        let of = |at| Who { at, rsi: record.as_ptr() as u64, ..Who::default() };
        assert_eq!([0xa0_5d85, 0x3_84d3].map(|at| wrote(of(at), 4096)), [Some(28), None]);
        // An image that begins so that the number lies where ours does.
        let number = 0x0001_0003u32;
        let image = |at, count: usize| Who { at, base: (&raw const number as usize).wrapping_sub(count), ..Who::default() };
        assert_eq!(wrote(image(0x16f_0426, 0x840_d918), 4096), Some(3 * 116), "sixteen bits");
        assert_eq!(wrote(image(0x16f_0668, 0x840_644c), u64::MAX), Some(0x1_0003 * 48));
        assert_eq!(wrote(image(0x16f_1e59, 0x840_c804), 4096), None, "more than there is room for");
    }
}
