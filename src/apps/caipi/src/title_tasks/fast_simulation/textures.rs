//! `textures` (`Full` alone): what the title asks its streaming of textures.
//!
//! For each item it draws the title asks, in every frame, whether a finer
//! level of its textures is wanted (0x2202280), and mostly the answer is no.
//! A "no" is kept for 2 to 9 frames, by how far the item is, and given again
//! with the marks it left in the item, to one that came with the same.

use super::count::TEXTURES;
use super::*;
use std::sync::atomic::AtomicU64;

const POOLS: usize = 0x0abb_e7c0;
/// The index of no entity.
const NOBODY: u32 = 0x1_ffff;
/// The kinds of item whose answer depends on nothing else.
const KINDS: u32 = 1 << 1 | 1 << 4 | 1 << 9 | 1 << 10 | 1 << 12 | 1 << 13;
/// Frames an answer is kept close by and far off, and those more it is
/// spread over.
const NEAR: u32 = 2;
const FAR: u32 = 6;
const SPREAD: u32 = 4;
const METERS_A_FRAME: f32 = 25.0;
/// No answer outlives the item's own time, at so many milliseconds a frame.
const EXPIRY_A_FRAME_MS: u32 = 50;
const KEPT: usize = 1 << 15;

const ASK_OF: usize = 0x0220_2280;
type Ask = unsafe extern "win64" fn(*mut u8, *const u8) -> bool;

static ANSWERS: [AtomicU64; KEPT] = [const { AtomicU64::new(0) }; KEPT];

/// A "no": the frame it was given in last (12 bits), how often it may still
/// be, and the marks it left. Beside it in a place stands a tag of 24 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Answer {
    frame: u32,
    left: u32,
    marks: [u8; 3],
}

impl Answer {
    fn held(held: u64) -> Answer {
        let [_, level, finest, sized] = (held as u32).to_be_bytes();
        Answer { frame: (held >> 28) as u32 & 0xfff, left: (held >> 24) as u32 & 0xf, marks: [level, finest, sized] }
    }

    fn with(&self, tag: u64) -> u64 {
        let [level, finest, sized] = self.marks;
        let marks = u32::from_be_bytes([0, level, finest, sized]);
        tag << 40 | u64::from(self.frame & 0xfff) << 28 | u64::from(self.left) << 24 | u64::from(marks)
    }

    /// Whether it holds in `frame`: given in this one or the one before.
    fn holds(&self, frame: u32) -> bool {
        self.left != 0 && frame.wrapping_sub(self.frame) & 0xfff <= 1
    }
}

/// What an answer is kept by: whose the item is and its kind (`item`), the
/// view, and the `marks` it came with, as the title leaves some of them where
/// it says no early.
fn key(item: u64, view: u64, marks: u32) -> u64 {
    let whose = (item ^ view.rotate_right(20)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (whose ^ whose >> 32 ^ u64::from(marks)).wrapping_mul(0xd6e8_feb8_6659_fd93)
}

/// How often a "no" may be given again to an item `apart` metres away whose
/// own time is `expiry` milliseconds.
fn times(apart: f32, seed: u32, expiry: u16) -> u32 {
    let calm = (apart / METERS_A_FRAME) as u32;
    (NEAR + calm.min(FAR - NEAR) + seed % SPREAD).min(u32::from(expiry) / EXPIRY_A_FRAME_MS)
}

/// # Safety
/// `item` is one of the title's.
unsafe fn settles(item: *const u8) -> bool {
    // SAFETY: by contract.
    unsafe {
        let (kind, part) = (read::<u8>(item, 0x76), read::<u8>(item, 0x77));
        KINDS >> (kind & 31) & 1 != 0
            && !(kind == 4 && matches!(part, 0x15 | 0x19))
            && read::<u32>(item, 0x1c) == 0
    }
}

/// Metres from the eye of `view` to the entity of `item`; 0 if it has none.
///
/// # Safety
/// They are the title's.
unsafe fn distance(item: *const u8, view: *const u8) -> f32 {
    // SAFETY: by contract; a kind's pool is null or whole.
    unsafe {
        let id = read::<u32>(item, 0x70);
        let pool: *const u8 = global(POOLS + (id >> 17 & 31) as usize * 8);
        if id & NOBODY == NOBODY || pool.is_null() {
            return 0.0;
        }
        let first = read::<*const u8>(pool, 0);
        if first.is_null() {
            return 0.0;
        }
        let entity = first.add((id & NOBODY) as usize * read::<u32>(pool, 8) as usize);
        let [x, y, z] = read::<[f32; 3]>(entity, 0x70);
        let sector = read::<[i16; 2]>(entity, 0x7c).map(|cells| f32::from(cells) * SECTOR);
        let eye = read::<[f32; 3]>(view, 0xbe0);
        let away = [x + sector[0] - eye[0], y + sector[1] - eye[1], z - eye[2]];
        away.iter().map(|axis| axis * axis).sum::<f32>().sqrt()
    }
}

/// Stands for the title's question.
unsafe extern "win64" fn ask(item: *mut u8, view: *const u8) -> bool {
    // SAFETY: the title's own call, of its function at `ASK_OF`.
    unsafe {
        let title = own::<Ask>(ASK_OF);
        if mode() != Mode::Full || !settles(item) {
            return title(item, view);
        }
        let frame: u32 = global(FRAME);
        let key = key(read(item, 0x70), view.addr() as u64, read(item, 0x79));
        let slot = &ANSWERS[(key >> 49) as usize];
        let tag = key >> 25 & 0xff_ffff;
        let held = slot.load(Relaxed);
        let same = held >> 40 == tag;
        let last = Answer::held(held);
        if same && last.holds(frame) {
            let [level, finest, sized] = last.marks;
            item.add(0x79).cast::<[u8; 4]>().write([level, finest, 0, sized]);
            slot.store(Answer { frame, left: last.left - 1, ..last }.with(tag), Relaxed);
            // Asked only of what is drawn.
            TEXTURES.skipped(true);
            return false;
        }
        TEXTURES.ran();
        if title(item, view) {
            if same {
                slot.store(0, Relaxed);
            }
            return true;
        }
        if read::<u8>(item, 0x7b) != 0 {
            // The title said no before it had looked, which costs it nothing.
            return false;
        }
        let answer = Answer {
            frame,
            left: times(distance(item, view), (key >> 8) as u32, read(item, 0x74)),
            marks: [read(item, 0x79), read(item, 0x7a), read(item, 0x7c)],
        };
        slot.store(answer.with(tag), Relaxed);
        false
    }
}

pub(super) const CODE: &[Code] = &[
    Code(ASK_OF, 0x0220_234b, "ce8724059a4834547af8fc7d1dca1c97765249ae9ba26a7354ccf7a5c132b69d"),
    Code(0x0062_b9e0, 0x0062_bccc, "11c53692356b74572bf21159da089023c7dd6d780eda3a949fdebbf185a3eda5"),
];

/// # Safety
/// As [`redirect`]'s.
pub(super) unsafe fn place(base: usize) -> Result<(), String> {
    let calls = [Call { at: 0x0220_2174, to: ASK_OF, with: ask as *const () as usize }];
    // SAFETY: by contract.
    unsafe { redirect(base, &calls) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_kept_as_it_was() {
        for (frame, left, marks) in [(0, 0, [0; 3]), (0xfff, 9, [1, 2, 3]), (0x123, 15, [255; 3])] {
            let answer = Answer { frame, left, marks };
            let held = answer.with(0xab_cdef);
            assert_eq!(held >> 40, 0xab_cdef);
            assert_eq!(Answer::held(held), answer);
        }
    }

    #[test]
    fn an_answer_holds_for_nine_frames_at_most() {
        for seed in 0..8 {
            assert!((2..=5).contains(&times(0.0, seed, u16::MAX)));
            assert!((6..=9).contains(&times(5000.0, seed, u16::MAX)));
            assert_eq!(times(5000.0, seed, 49), 0, "the item's own time is over");
            assert!((2..=5).contains(&times(f32::NAN, seed, u16::MAX)));
        }
        let answer = Answer { frame: 0xfff, left: 1, marks: [0; 3] };
        assert!(answer.holds(0x1fff) && answer.holds(0x2000), "the frame's low bits run over");
        assert!(!answer.holds(0x2001));
        assert!(!Answer { left: 0, ..answer }.holds(0x1fff));
    }
}
