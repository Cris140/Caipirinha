//! `lights`: the light set an object's model names, asked for once for each
//! object that is prepared to be drawn.
//!
//! The title (0x4e3eff0, then 0x37b90) goes through twelve small functions,
//! each waiting for the memory the one before it named: the model's number,
//! whether it is refused, whether its asset was ever loaded, whether it is in
//! memory now, a search for the store that holds it, the store's slot. Here
//! the store follows from the model's kind, checked against the title's table
//! of stores each time that changes, and the reads that do not hang on one
//! another go out together.
//!
//! Only what is common is answered here: anything else (another kind of
//! store, a light set seen for the first time, a slot the store calls empty)
//! goes to the title's own function, which starts afresh, for nothing was
//! written yet. What an answer writes is what the title writes, but that the
//! bit that says the asset is in use is not set again where it is.
//!
//! Under `CAIPI_TITLE_TASKS_CHECK=1` one call in 1024 asks the title as well.
//!
//! Adapted from GPL-3.0 code of another project.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's memory throughout, where its own code reads and writes it

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use caipi_gpu::title_tasks::Check;

use super::emit::{read, theirs};
use super::{Code, Item, same};

static ITEM: Item = Item::new("lights");
static CHECK: Check = Check::new("lights", 1024);

/// Kinds of actors that have no light of a model's: 0, 1 and 23.
const BARE: u32 = 0x80_0003;

/// A number no asset has: in a store, and among all assets.
const NONE: u32 = 0x3f_ffff;
const NOTHING: u32 = 0x0fff_ffff;
/// The assets' bits lie in this many shards, `SHARD` bytes apart.
const SHARDS: u32 = 503;
const SHARD: usize = 0xa0;
const STREAMER: usize = 0x0764_b240;
/// In the streamer: the bits of the assets in memory.
const RESIDENT: usize = 0x1_6850;
/// The assets used this frame, listed while the byte is 1.
const LISTED: usize = 0x0842_0878;
const LIST_ROOM: usize = 0x0842_0880;
const LIST_COUNT: usize = 0x0842_0884;
const LIST: usize = 0x0842_0888;
/// The title's table of stores, sorted: `{store, end of its numbers, ..}`.
const STORES: usize = 0x0abc_d200;
const STORES_COUNT: usize = 0x0abc_d208;
/// The stores by the kind of a model, less one.
const KINDS: usize = 0x0620_8618;
/// The function a store finds an asset with, the fourteenth of its methods.
const FIND: usize = 0x04da_2450;
const FIND_AT: usize = 0x68;

/// A store of light sets: itself, its methods, the bits of those refused, and
/// what was compared of the table when it was last found in place.
struct Store {
    at: usize,
    methods: usize,
    refused: usize,
    placed: [AtomicU64; 2],
}

static OURS: [Store; 2] = [
    Store {
        at: 0x0842_0980,
        methods: 0x061c_fb10,
        refused: 0x0842_0a30,
        placed: [const { AtomicU64::new(0) }; 2],
    },
    Store {
        at: 0x0842_08c0,
        methods: 0x061c_f8d0,
        refused: 0x0842_0970,
        placed: [const { AtomicU64::new(0) }; 2],
    },
];

/// What the title answers with: the light set, and whether there may be one
/// later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Answer {
    light: usize,
    asked: bool,
    /// For a light set found: its number, and the word and the bit that say it
    /// is in use.
    used: (u32, usize, u32),
}

const fn no_light(asked: bool) -> Option<Answer> {
    Some(Answer { light: 0, asked, used: (0, 0, 0) })
}

#[inline(always)]
unsafe fn bit(words: usize, at: u32) -> bool {
    unsafe { read::<u32>(words + (at >> 5) as usize * 4) >> (at & 31) & 1 != 0 }
}

impl Store {
    /// Whether the title's search for a number of this store ends at it: the
    /// table is looked through again only when it, or the store's numbers,
    /// changed.
    #[inline(always)]
    unsafe fn found_by_number(&self, base: usize) -> bool {
        unsafe {
            let at = base + self.at;
            let table = (read::<usize>(base + STORES) as u64) << 16 | u64::from(read::<u16>(base + STORES_COUNT));
            let numbers = u64::from(read::<u32>(at + 8)) << 32 | u64::from(read::<u32>(at + 0x48));
            let same = self.placed[0].load(Ordering::Relaxed) == table
                && self.placed[1].load(Ordering::Relaxed) == numbers;
            same || self.look(base, table, numbers)
        }
    }

    #[cold]
    unsafe fn look(&self, base: usize, table: u64, numbers: u64) -> bool {
        unsafe {
            let (rows, count) = (read::<usize>(base + STORES), (table & 0xffff) as usize);
            let (first, room) = (numbers >> 32, numbers & 0xffff_ffff);
            let mut before = 0;
            let mut right = false;
            for i in 0..count {
                let end = u64::from(read::<u32>(rows + i * 16 + 8));
                if end < before {
                    return false;
                }
                if read::<usize>(rows + i * 16) == base + self.at {
                    right = before <= first && first + room <= end;
                }
                before = end;
            }
            if right {
                self.placed[0].store(table, Ordering::Relaxed);
                self.placed[1].store(numbers, Ordering::Relaxed);
            }
            right
        }
    }
}

/// What the title would answer for `model`, writing nothing; `None` where it
/// has to be asked.
#[inline(always)]
unsafe fn find(base: usize, model: usize) -> Option<Answer> {
    unsafe {
        let local = read::<u32>(model + 0x78) & NONE;
        let [high, low] = read::<[u8; 2]>(model + 0x83);
        let kind = if high == 0xfd && low & 7 == 3 { 2 } else { low & 7 };
        if local == NONE || !(1..=3).contains(&kind) {
            return no_light(false);
        }
        let store = OURS.get(usize::from(kind) - 1)?;
        let at = base + store.at;
        let whole = read::<u32>(at + 8).wrapping_add(local) & NOTHING;
        if whole == NOTHING || local >= read::<u32>(at + 0x48) || read::<usize>(at) != base + store.methods {
            return None;
        }
        if bit(read(base + store.refused), local) {
            return no_light(false);
        }
        let streamer = read::<usize>(base + STREAMER);
        let row = whole / SHARDS;
        let shard = streamer + (whole % SHARDS) as usize * SHARD;
        if !bit(read(shard + 0x68), row) || !bit(read(streamer + RESIDENT), whole) {
            return no_light(true);
        }
        let held = read::<u8>(read::<usize>(at + 0x60) + local as usize / 8) >> (local & 7) & 1 != 0;
        if !held || !store.found_by_number(base) {
            return None;
        }
        let slot = local.wrapping_mul(read(at + 0x40)) as usize;
        let light = read::<usize>(read::<usize>(at + 0x38) + slot);
        if light == 0 || low & 8 == 0 {
            return no_light(true);
        }
        // Bits 1 and 2: whether it was looked at, and may be used.
        if read::<u16>(light + 0x12) & 6 != 2 {
            return None;
        }
        let word = read::<usize>(shard + 0x58) + (row >> 5) as usize * 4;
        Some(Answer { light, asked: true, used: (whole, word, 1 << (row & 31)) })
    }
}

/// Says a light set is in use, as the title does for each answer.
#[inline(always)]
unsafe fn mark(base: usize, (whole, word, bit): (u32, usize, u32)) {
    unsafe {
        let word = AtomicU32::from_ptr(word as *mut u32);
        if word.load(Ordering::Relaxed) & bit == 0 {
            word.fetch_or(bit, Ordering::SeqCst);
        }
        if read::<u8>(base + LISTED) != 1 {
            return;
        }
        let count = AtomicU32::from_ptr((base + LIST_COUNT) as *mut u32);
        let room = read::<u32>(base + LIST_ROOM);
        let mut now = count.load(Ordering::Relaxed);
        while now != room {
            match count.compare_exchange(now, now.wrapping_add(1), Ordering::SeqCst, Ordering::Relaxed) {
                Ok(_) => {
                    read::<*mut u32>(base + LIST).add(now as usize).write(whole);
                    return;
                }
                Err(other) => now = other,
            }
        }
    }
}

/// The title's 0x4e3eff0: `loaded` is left alone where the actor has no light
/// of a model's.
#[inline(always)]
unsafe fn light(base: usize, object: usize, loaded: *mut u8) -> usize {
    unsafe {
        let actor = read::<usize>(object + 0x28);
        if actor == 0 {
            return 0;
        }
        let kind = u32::from(read::<u8>(actor + 0x138));
        if kind <= 0x17 && BARE >> kind & 1 != 0 {
            return 0;
        }
        let model = read::<usize>(object + 0x20);
        let ours = find(base, model);
        let ask = || theirs::<Light>(base, LIGHT.0)(object, loaded);
        let Some(answer) = ours else {
            return ask();
        };
        if CHECK.due() {
            let light = ask();
            let same = |ours: Answer| ours.light == light && u8::from(ours.asked) == loaded.read();
            // An asset may have come or gone in between: then it is asked again.
            let right = same(answer) || find(base, model).is_none_or(same);
            CHECK.found(right, || format!("model {model:#x}: {answer:x?}, the title's {light:#x} {}", loaded.read()));
            return light;
        }
        loaded.write(u8::from(answer.asked));
        if answer.light != 0 {
            mark(base, answer.used);
        }
        answer.light
    }
}

const LIGHT: Code = Code(0x04e3_eff0, 0x04e3_f01d, "6cd45d6e471530cefe9fc3a93c1adfb962409173bc40a06efd1574651700cc2e");
/// Everything the title's answer goes through, and the call.
const ALSO: [Code; 17] = [
    Code(0x8_fbec, 0x8_fc14, "f422e6731afdf5326259f17165b54883ca717e2497331187e3771ac5bac013eb"),
    Code(0x3_7b90, 0x3_7dd6, "abb348f510f5c98e5733010d3549dfcab6e5c298a96bfeada7896dd9f1c952ad"),
    Code(0x0556_5e70, 0x0556_5ed2, "a98eafef29daa438829665e807b5ff50891bba11444d5a92107df11552c7545c"),
    Code(0x0556_5ee0, 0x0556_5f89, "4e99241b6453796e1e8cf334ac0068429c6173b4dd7bac70f7436be54ad6e675"),
    Code(0x04e5_1f40, 0x04e5_1fb3, "171fbe7611452907320763b9684063d2986274e6ea60e0feb8c268d5a303f1a6"),
    Code(0x04d9_ed20, 0x04d9_ed39, "e04ef57e72be6f45ac7288b6b024f7e22618077de0acc15f7f5c2c235802b60f"),
    Code(0x04d9_ed60, 0x04d9_ed95, "f1b4627b5218832acd0cbb5b18ced464fd5654a5f7902ecbbbe067b63ae63356"),
    Code(0x04d9_eda0, 0x04d9_eda8, "dede96f6887ce1083ee36fd98133b5bd5635a3101fc0f8a5c63232e3294b536f"),
    Code(0x04d9_edb0, 0x04d9_edd6, "15806a433f9c49052e6a537e6ad4dd9a33559563e7e31fd892c35f33383c2ad6"),
    Code(0x04d9_edf0, 0x04d9_ee4d, "6f2079516f4cdbce24defac0ef3a1e0c3eb8c98bc6509cc78f8ef6ef486a09a2"),
    Code(0x04d9_ede0, 0x04d9_ede9, "3ef63405013ad310c2128319cab9ed1df835a29676172fcafd2f31ae7d2b95f0"),
    Code(0x04da_2360, 0x04da_242e, "b2e976863734aeebdad70936c0c1eb4d6858be455c8bc5f75276c82b98a1caca"),
    Code(0x04da_2430, 0x04da_2441, "35d9105aa11298593221d9c70dacdde54f96773cb27c57eb9a6937ad98d18a76"),
    Code(0x04da_2450, 0x04da_2461, "4eb564c37a8fd08b4d34ec57aaaf1c3b30932753bca994c6f2f66b6f0d3f2845"),
    Code(0x04da_2470, 0x04da_249b, "0ae0b95967b1726efbe4e29b7bc50f19c64c3f5480a986aedfb3dbe02d087c11"),
    Code(0x04da_24a0, 0x04da_24de, "fd4ab6234b7b1d95a4f7e80f6ebab9776b6c4f30c3d919cb5a33df74e99bc7b2"),
    Code(0x04da_24e0, 0x04da_2566, "590ef72e70e3ed1b58fe30bf87400f67f2ddb477039d52b04a52f8539935d75e"),
];
const CALL: usize = 0x8_fbf3;
static BASE: AtomicUsize = AtomicUsize::new(0);
type Light = unsafe extern "win64" fn(usize, *mut u8) -> usize;

unsafe extern "win64" fn light_hook(object: usize, loaded: *mut u8) -> usize {
    // SAFETY: the title's own call, for its function or ours.
    unsafe {
        let base = BASE.load(Ordering::Relaxed);
        if ITEM.on() { light(base, object, loaded) } else { theirs::<Light>(base, LIGHT.0)(object, loaded) }
    }
}

/// # Safety
/// `base` is where the original image is mapped and relocated, and no title
/// code runs.
pub(super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    // SAFETY: by contract; the functions and the call were compared.
    unsafe {
        same(base, &[LIGHT])?;
        same(base, &ALSO)?;
        for (kind, store) in OURS.iter().enumerate() {
            if read::<usize>(base + KINDS + kind * 8) != base + store.at
                || read::<usize>(base + store.methods + FIND_AT) != base + FIND
            {
                return Err(format!("the stores of light sets are elsewhere ({kind})"));
            }
        }
        BASE.store(base, Ordering::Relaxed);
        caipi_loader::call_site(base + CALL, &[0xe8, 0xf8, 0xf3, 0xda, 0x04], light_hook as *const () as usize)
            .map_err(|e| e.to_string())
    }
}

/// The addresses compared above, as the loader leaves them, in an image mapped
/// for a test: it has none applied.
#[cfg(test)]
pub(super) fn relocate(base: usize) {
    for at in [KINDS, KINDS + 8, OURS[0].methods + FIND_AT, OURS[1].methods + FIND_AT] {
        let slot = (base + at) as *mut usize;
        // SAFETY: inside the test's copy of the image.
        unsafe { slot.write(slot.read() - 0x1_4000_0000 + base) };
    }
}

#[cfg(test)]
mod tests;
