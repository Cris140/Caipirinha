//! `records`: the objects a block's tests left, written into the list of what
//! is visible.
//!
//! The title has the same function twice, for blocks whose objects are listed
//! by their addresses (0x4f2da60) and for those packed 0x50 bytes apart
//! (0x4f2e420). Each takes the objects one at a time, out of arrays with one
//! entry an object: which views see it, whether it loads, how far it is faded
//! at its distance. Here the hidden ones are told eight at a time, and the
//! fades of a group are worked out together once one of it is written. The
//! lines, their order and the objects told as broken are the title's.
//!
//! Adapted from GPL-3.0 code that turns the fade into a 32-bit number; the
//! title goes by the low half of a 64-bit one, and so does this.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's arrays throughout, at the indices its own loops use

use std::arch::x86_64::*;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::emit::{Line, read, theirs};
use super::{Code, Item, same};

static ITEM: Item = Item::new("records");

/// What the title's stack has for the objects of a block: one array each.
#[repr(C)]
struct Rows {
    _tests: [usize; 4],
    /// How far it is seen (bits 0 to 15), its class (16 to 19), its tier (20
    /// to 22).
    shapes: *const u32,
    tags: *const u32,
    ids: *const u32,
    _places: [usize; 10],
    near: *const f32,
    distances: *const f32,
    _channels: usize,
    flags: *const u32,
    /// The views another object hides it from.
    hits: *const u64,
    /// The views it is out of.
    hidden: *const u64,
    /// Its number in the block.
    locals: *const u32,
}

const _: () = {
    assert!(std::mem::offset_of!(Rows, shapes) == 0x20);
    assert!(std::mem::offset_of!(Rows, ids) == 0x30);
    assert!(std::mem::offset_of!(Rows, near) == 0x88);
    assert!(std::mem::offset_of!(Rows, flags) == 0xa0);
    assert!(std::mem::offset_of!(Rows, hidden) == 0xb0);
    assert!(std::mem::offset_of!(Rows, locals) == 0xb8);
};

/// A list of lines: room, count, and the lines from 0x10.
#[repr(C)]
struct List {
    room: u32,
    count: u32,
    _rest: u64,
    lines: [Line; 0],
}

const _: () = assert!(std::mem::offset_of!(List, lines) == 0x10);

/// The objects found broken, for the function of the world that hears them.
#[repr(C)]
struct Broken {
    objects: *const usize,
    count: u32,
}

/// The most objects a call here takes; a call with more goes to the title,
/// whose array of the broken is longer. Its lists have this many lines.
const ROOM: usize = 320;
/// With fewer the title's own is as fast or faster.
const FEW: usize = 16;

/// Whether a call with `count` objects is done here.
fn ours(count: i32) -> bool {
    ITEM.on() && (FEW as i32..=ROOM as i32).contains(&count)
}

/// The bits of a tag that say what an object is, and those of a broken one.
const WHAT: i32 = 0x07ff_f000;
const BROKEN: i32 = 0x0008_0000;
/// The bits of a tag that choose how far it is seen.
const REACH: i32 = 0x3800_0000;
/// The classes written even when no view draws or loads them.
const ALWAYS: u32 = 1 << 2 | 1 << 3;
/// The views below the title's own eight.
const PLAIN: u64 = (1 << 56) - 1;

/// What the world says of distances, by tier where there are eight.
struct Scales {
    scales: [f32; 6],
    /// The scales of two kinds, the scale of all, the width of the fade.
    tiers: [__m256; 4],
    order: [u32; 8],
    asked: u64,
    open: u32,
}

#[repr(C, align(32))]
struct Lanes([f32; 8]);

impl Scales {
    #[target_feature(enable = "avx2,fma")]
    unsafe fn of(world: usize) -> Scales {
        unsafe {
            Scales {
                scales: read(world + 0x2_8624),
                tiers: [0x2_863c, 0x2_8658, 0x2_85c8, 0x2_85e4].map(|at| read(world + at)),
                order: read(world + 0x2_8600),
                asked: read(world + 0x2_8680),
                open: read(world + 0x2_8678),
            }
        }
    }

    /// How far the up to eight objects from `at` on are faded, before the
    /// title makes a whole number of it. `which` has the sign bit of the lanes
    /// there are.
    #[target_feature(enable = "avx2,fma")]
    unsafe fn left(&self, rows: &Rows, at: usize, which: __m256i) -> __m256 {
        unsafe {
            let words = |from: *const u32| _mm256_maskload_epi32(from.add(at).cast(), which);
            let floats = |from: *const f32| _mm256_maskload_ps(from.add(at), which);
            let all = |value: f32| _mm256_set1_ps(value);
            let is = |value: __m256i, wanted: i32| {
                _mm256_castsi256_ps(_mm256_cmpeq_epi32(value, _mm256_set1_epi32(wanted)))
            };
            let (shape, tags, ids) = (words(rows.shapes), words(rows.tags), words(rows.ids));
            let (near, distance) = (floats(rows.near), floats(rows.distances));
            let class = _mm256_and_si256(_mm256_srli_epi32::<16>(shape), _mm256_set1_epi32(15));
            let tier = _mm256_and_si256(_mm256_srli_epi32::<20>(shape), _mm256_set1_epi32(7));
            let whole = _mm256_and_si256(shape, _mm256_set1_epi32(0xffff));
            let reach = _mm256_cvtepi32_ps(whole);
            let kind = _mm256_and_si256(tags, _mm256_set1_epi32(REACH));
            let by = |i: usize| _mm256_permutevar8x32_ps(self.tiers[i], tier);
            let one = all(1.0);
            // Each of the title's tests in its order, the last one that holds
            // wins: bit 8 of the ids, bits 24 and 25 of the tags, then their
            // bits 27 to 29.
            let bit8 = _mm256_castsi256_ps(_mm256_slli_epi32::<23>(ids));
            let bit24 = _mm256_castsi256_ps(_mm256_slli_epi32::<7>(tags));
            let bit25 = _mm256_castsi256_ps(_mm256_slli_epi32::<6>(tags));
            let scale = _mm256_blendv_ps(one, _mm256_blendv_ps(all(self.scales[0]), one, bit8), is(class, 13));
            let scale = _mm256_blendv_ps(scale, all(self.scales[4]), bit24);
            let scale = _mm256_blendv_ps(scale, all(self.scales[5]), bit25);
            let scale = _mm256_blendv_ps(scale, all(self.scales[1]), is(kind, 0x1800_0000));
            let scale = _mm256_blendv_ps(scale, all(self.scales[2]), is(kind, 0x0800_0000));
            let scale = _mm256_blendv_ps(scale, all(self.scales[3]), is(kind, 0x1000_0000));
            let scale = _mm256_blendv_ps(scale, by(0), is(kind, 0x2000_0000));
            let scale = _mm256_blendv_ps(scale, by(1), is(kind, 0x2800_0000));
            let common = by(2);
            let common = _mm256_blendv_ps(common, _mm256_max_ps(one, common), is(class, 12));
            let scale = _mm256_mul_ps(scale, common);
            let short = _mm256_fmadd_ps(scale, _mm256_sub_ps(reach, near), near);
            let long = _mm256_mul_ps(scale, reach);
            let start = _mm256_blendv_ps(long, short, _mm256_cmp_ps::<_CMP_LT_OS>(scale, one));
            let few = _mm256_castsi256_ps(_mm256_cmpgt_epi32(_mm256_set1_epi32(0x15), whole));
            let width = _mm256_blendv_ps(by(3), all(5.0), _mm256_and_ps(is(tier, 5), few));
            let end = _mm256_add_ps(width, start);
            let inside = _mm256_cmp_ps::<_CMP_LT_OS>(distance, start);
            let place = _mm256_blendv_ps(_mm256_min_ps(end, distance), start, inside);
            let left = _mm256_mul_ps(_mm256_sub_ps(end, place), all(255.0));
            _mm256_add_ps(all(0.0255), _mm256_div_ps(left, width))
        }
    }
}

/// `count` is at most [`ROOM`]. An object's address lies at `objects`, `PITCH`
/// bytes from the one before.
#[target_feature(enable = "avx2,fma")]
unsafe fn record<const PITCH: usize>(context: usize, list: *mut List, rows: &Rows, count: usize, objects: usize) {
    unsafe {
        let world = read::<usize>(context);
        let scales = Scales::of(world);
        let seen = read::<u64>(context + 0x210);
        let loaders = read::<u64>(context + 0x218);
        let reserved = read::<u64>(context + 0x220);
        let answers = read::<u8>(context + 0x230) == 1;
        let flags = read::<u32>(context + 0x264);
        let main = 1u64 << (read::<u32>(read::<usize>(context + 0x1d8) + 0x718) & 63);
        let object = |at: usize| read::<usize>(objects + rows.locals.add(at).read() as usize * PITCH);
        let lines = (&raw mut (*list).lines).cast::<Line>();
        let mut made = (*list).count;
        let mut broken = [const { MaybeUninit::<usize>::uninit() }; ROOM];
        let mut lost = 0;
        let lanes = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
        for from in (0..count).step_by(8) {
            let here = (count - from).min(8);
            let which = _mm256_cmpgt_epi32(_mm256_set1_epi32(here as i32), lanes);
            let valid = (1u32 << here) - 1;
            let gone = {
                let all = _mm256_set1_epi64x(seen as i64);
                let half = |i: usize, which: __m128i| {
                    let row = _mm256_maskload_epi64(rows.hidden.add(from + i).cast(), _mm256_cvtepi32_epi64(which));
                    _mm256_movemask_pd(_mm256_castsi256_pd(_mm256_cmpeq_epi64(row, all))) as u32
                };
                (half(0, _mm256_castsi256_si128(which)) | half(4, _mm256_extracti128_si256::<1>(which)) << 4) & valid
            };
            if gone != 0 && flags & 1 != 0 {
                let tags = _mm256_maskload_epi32(rows.tags.add(from).cast(), which);
                let tags = _mm256_and_si256(tags, _mm256_set1_epi32(WHAT));
                let tags = _mm256_cmpeq_epi32(tags, _mm256_set1_epi32(BROKEN));
                let mut left = _mm256_movemask_ps(_mm256_castsi256_ps(tags)) as u32 & gone;
                while left != 0 {
                    let at = from + left.trailing_zeros() as usize;
                    left &= left - 1;
                    if f32::from(rows.shapes.add(at).read() as u16) > rows.distances.add(at).read() {
                        broken[lost].write(object(at));
                        lost += 1;
                    }
                }
            }
            let mut left = !gone & valid;
            let mut fades = Lanes([0.0; 8]);
            let mut known = false;
            while left != 0 {
                let lane = left.trailing_zeros() as usize;
                let at = from + lane;
                left &= left - 1;
                let hits = if answers { rows.hits.add(at).read() } else { 0 };
                let shown = seen & !rows.hidden.add(at).read();
                let clear = shown & !hits;
                let loads = loaders & shown;
                let draws = clear & !reserved;
                let shape = rows.shapes.add(at).read();
                let class = shape >> 16 & 15;
                if loads | draws == 0 && ALWAYS >> class & 1 == 0 {
                    continue;
                }
                let tier = shape >> 20 & 7;
                if scales.asked & clear & PLAIN == 0 && scales.open >> tier & 1 == 0 {
                    continue;
                }
                if !known {
                    _mm256_store_ps(fades.0.as_mut_ptr(), scales.left(rows, from, which));
                    known = true;
                }
                let fade = _mm_cvttss_si64(_mm_load_ss(&fades.0[lane]));
                let kind = u64::from(rows.flags.add(at).read() as u16) << 14
                    | u64::from(flags & 1)
                    | u64::from(loads != 0) << 1
                    | u64::from(draws == 0) << 2
                    | u64::from(flags & 2 != 0 && clear & PLAIN & main != 0) << 3
                    | u64::from(hits & shown & main != 0) << 8;
                let whole = (u64::from(rows.ids.add(at).read()) << 37 | kind) & 0xffff_ffe0_3fff_ffff
                    | u64::from(class) << 33
                    | u64::from(scales.order[tier as usize] & 7) << 30;
                let object = object(at);
                lines.add(made as usize).write(Line {
                    object,
                    distance: rows.distances.add(at).read(),
                    flags: u32::from(object != 0),
                    views: clear << 8 | u64::from(fade as u8),
                    // Faded out: it loads, and most of what it is of is not said.
                    kind: if fade as u32 != 0 { whole } else { (kind & 0x3ffb) + (whole & !0x3fff) + 4 },
                });
                made = made.wrapping_add(1);
            }
        }
        (*list).count = made;
        if lost != 0 {
            let tell: unsafe extern "win64" fn(*const Broken) = theirs(0, read(world + 0x2_8568));
            tell(&Broken { objects: broken.as_ptr().cast(), count: lost as u32 });
        }
    }
}

const LISTED: Code = Code(0x04f2_da60, 0x04f2_e41b, "aec78c734ee6ceee0ddae03449208eb5d51cfec7ca6666a8b3c95bd87e9ecd51");
const PACKED: Code = Code(0x04f2_e420, 0x04f2_ea38, "7e258a7cae587aa70dedbe04b07dd19885667d18c7803e18baad807a4a948765");
/// The one call of each, with what is made ready for it.
const CALLS: [Code; 2] = [
    Code(0x04f2_c82d, 0x04f2_c871, "d8c5d444de6a2e3fb1a0d8265415e2bb2011725e0b436704c65931efd875156c"),
    Code(0x04f2_c885, 0x04f2_c8b4, "40228d99db8daf7e85c58be1a8650b88ea451f7a0f1588a9e5986017f0fc5bdb"),
];
/// Where the fifth argument of each says the objects are.
const PLACES: [Code; 2] = [
    Code(0x04f2_ea40, 0x04f2_ea4f, "319e719a08c8c0ff5c166399fd65a5a737442b2366af37f7565e40cb05791587"),
    Code(0x04f4_5f20, 0x04f4_5f35, "e1755d70660d5311a6fa5bb8ad58c947019278ef8b008de908d0a315f71932bc"),
];
static BASE: AtomicUsize = AtomicUsize::new(0);
type Record = unsafe extern "win64" fn(usize, *mut List, *const Rows, i32, usize);

unsafe extern "win64" fn listed_hook(context: usize, list: *mut List, rows: *const Rows, count: i32, objects: usize) {
    // SAFETY: the title's own call, for its function or ours.
    unsafe {
        if ours(count) {
            record::<8>(context, list, &*rows, count as usize, read(objects));
        } else {
            theirs::<Record>(BASE.load(Ordering::Relaxed), LISTED.0)(context, list, rows, count, objects);
        }
    }
}

unsafe extern "win64" fn packed_hook(context: usize, list: *mut List, rows: *const Rows, count: i32, objects: usize) {
    // SAFETY: as above.
    unsafe {
        if ours(count) {
            record::<0x50>(context, list, &*rows, count as usize, objects);
        } else {
            theirs::<Record>(BASE.load(Ordering::Relaxed), PACKED.0)(context, list, rows, count, objects);
        }
    }
}

/// # Safety
/// `base` is where the original image is mapped, and no title code runs.
pub(super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    // SAFETY: by contract; the functions and both calls were compared.
    unsafe {
        same(base, &[LISTED, PACKED])?;
        same(base, &CALLS)?;
        same(base, &PLACES)?;
        BASE.store(base, Ordering::Relaxed);
        let sites = [
            (0x04f2_c86b, [0xe8, 0xf0, 0x11, 0x00, 0x00], listed_hook as *const () as usize),
            (0x04f2_c8ad, [0xe8, 0x6e, 0x1b, 0x00, 0x00], packed_hook as *const () as usize),
        ];
        for (at, old, hook) in sites {
            // Either may go in without the other.
            caipi_loader::call_site(base + at, &old, hook).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
