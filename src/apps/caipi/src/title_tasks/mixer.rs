//! `mixer`: three functions of the title's sound mixer, with the title's own
//! operations in the title's own order.
//!
//! - `clear` (0x4d9f6c0): a buffer of 256 samples set to zero. The title
//!   writes it past the caches, and the mixing that comes next has to bring
//!   it back; here it stays in the cache.
//! - `place` (0x4da09d0): of the sets of three speakers of a layout, the one
//!   a direction lies between, and the gain of each speaker of it. Eight sets
//!   at a time where the title does one, and no branch for each of them.
//! - `band` (0x4dcd7d0): a filter of two poles and two zeros over 256
//!   samples, four at a time. The title makes its table with 32 calls to a
//!   function that reads one number; its loop moves every result between the
//!   halves of a register, on the path each step waits for.
//!
//! The title's code has fused operations too, at the same places, so the
//! results are the same bits (the tests below); of a NaN only that it is one
//! is the same.
//!
//! Adapted from GPL-3.0 code of another project, but for the search of `place`:
//! the original's follows the title's from set to set, and took longer than the
//! title's own here. Its fourth function, `spread` (0x4da0750, which adds up
//! the gains `place` gives), took as long as the title's own with this `place`
//! in it, and is left as it is.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's arrays throughout, at the indices its own loops use

use std::arch::x86_64::*;
use std::sync::atomic::AtomicUsize;

use caipi_gpu::title_tasks::{Count, checking};

use super::{Code, Item, over, same, title};

static ITEM: Item = Item::new("mixer");
/// Under `CAIPI_TITLE_TASKS_CHECK=1` alone: they are many. The one over the other
/// is how many sets a layout has.
static DIRECTIONS: Count = Count::new("directions placed between speakers");
static SEARCHED: Count = Count::new("sets of speakers searched for them");

/// The samples of a buffer.
const SAMPLES: usize = 256;

/// Three speakers: by rows of four, what each axis of a direction gives to
/// each of them, one speaker a row.
type Set = [[f32; 4]; 3];

/// `at` + 4: how many sets; + 8: the sets.
#[derive(Clone, Copy)]
#[repr(C)]
struct Layout {
    _0: u32,
    count: i32,
    sets: *const Set,
}

const _: () = {
    assert!(std::mem::offset_of!(Layout, count) == 4 && std::mem::offset_of!(Layout, sets) == 8);
};

type Clear = unsafe extern "win64" fn(*mut f32);
type Place = unsafe extern "win64" fn(u32, *const __m128, *const Layout, *mut __m128) -> u32;
type Band = unsafe extern "win64" fn(*mut __m128, f32, f32, f32, f32, f32, *mut __m128);

#[target_feature(enable = "avx2")]
unsafe fn clear(to: *mut f32) {
    unsafe {
        for i in 0..SAMPLES / 8 {
            _mm256_store_ps(to.add(8 * i), _mm256_setzero_ps());
        }
    }
}

/// What eight sets have in the first three columns of one speaker's row.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn columns(sets: *const Set, speaker: usize) -> [__m256; 3] {
    unsafe {
        let row = |i: usize| _mm_load_ps((*sets.add(i))[speaker].as_ptr());
        let two = |i: usize| _mm256_insertf128_ps::<1>(_mm256_castps128_ps256(row(i)), row(i + 4));
        let (a, b, c, d) = (two(0), two(1), two(2), two(3));
        let (ab, cd) = (_mm256_unpacklo_ps(a, b), _mm256_unpacklo_ps(c, d));
        [
            _mm256_shuffle_ps::<0x44>(ab, cd),
            _mm256_shuffle_ps::<0xee>(ab, cd),
            _mm256_shuffle_ps::<0x44>(_mm256_unpackhi_ps(a, b), _mm256_unpackhi_ps(c, d)),
        ]
    }
}

/// How many sets [`nearest`] looks at: with fewer the title's own takes no
/// longer.
const SETS: std::ops::RangeInclusive<usize> = 8..=MOST;
const MOST: usize = 64;

/// The gains of a layout's sets, by speaker, and the least of each set's.
struct Gains {
    of: [[f32; MOST]; 3],
    least: [f32; MOST],
}

/// Where the eights that cover `count` sets, no fewer than eight, begin: the
/// last one goes back over some of the one before it.
#[inline(always)]
fn eights(count: usize) -> impl Iterator<Item = usize> {
    let last = count - 8;
    (0..last).step_by(8).chain([last])
}

/// Works out the gains of all sets, and finds the first set whose least gain
/// is the greatest, if that one is not below zero and no gain is a NaN. It is
/// where the title's search ends ([`in_order`]): the first set with no gain
/// below zero is taken whatever came before it, and after it only what has a
/// greater least gain, so none below zero either.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn inside(direction: __m128, sets: *const Set, count: usize, gains: *mut Gains) -> Option<usize> {
    unsafe {
        let (x, y, z) = (
            _mm256_broadcastss_ps(direction),
            _mm256_broadcastss_ps(_mm_shuffle_ps::<0x55>(direction, direction)),
            _mm256_broadcastss_ps(_mm_shuffle_ps::<0xaa>(direction, direction)),
        );
        let lanes = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
        let mut odd = _mm256_setzero_ps();
        let mut most = _mm256_set1_ps(-f32::MAX);
        let mut at = _mm256_set1_epi32(-1);
        for i in eights(count) {
            let g: [__m256; 3] = std::array::from_fn(|speaker| {
                let [a, b, c] = columns(sets.add(i), speaker);
                let g = _mm256_fmadd_ps(z, c, _mm256_fmadd_ps(y, b, _mm256_mul_ps(x, a)));
                _mm256_storeu_ps((&raw mut (*gains).of[speaker][i]).cast(), g);
                g
            });
            let least = _mm256_min_ps(_mm256_min_ps(g[0], g[1]), g[2]);
            _mm256_storeu_ps((&raw mut (*gains).least[i]).cast(), least);
            odd = _mm256_or_ps(odd, _mm256_cmp_ps::<_CMP_UNORD_Q>(g[0], g[1]));
            odd = _mm256_or_ps(odd, _mm256_cmp_ps::<_CMP_UNORD_Q>(g[2], g[2]));
            let more = _mm256_cmp_ps::<_CMP_LT_OQ>(most, least);
            let here = _mm256_add_epi32(_mm256_set1_epi32(i as i32), lanes);
            at = _mm256_blendv_epi8(at, here, _mm256_castps_si256(more));
            most = _mm256_blendv_ps(most, least, more);
        }
        let top = _mm_max_ps(_mm256_castps256_ps128(most), _mm256_extractf128_ps::<1>(most));
        let top = _mm_max_ps(top, _mm_movehl_ps(top, top));
        let top = _mm_max_ss(top, _mm_movehdup_ps(top));
        if _mm_comige_ss(top, _mm_setzero_ps()) == 0 || _mm256_movemask_ps(odd) != 0 {
            return None;
        }
        let equal = _mm256_cmp_ps::<_CMP_EQ_OQ>(most, _mm256_broadcastss_ps(top));
        let first = _mm256_blendv_epi8(_mm256_set1_epi32(i32::MAX), at, _mm256_castps_si256(equal));
        let first = _mm_min_epi32(_mm256_castsi256_si128(first), _mm256_extracti128_si256::<1>(first));
        let first = _mm_min_epi32(first, _mm_shuffle_epi32::<0x4e>(first));
        let first = _mm_min_epi32(first, _mm_shuffle_epi32::<0xb1>(first));
        Some(_mm_cvtsi128_si32(first) as usize)
    }
}

/// The title's search, over the gains [`inside`] worked out: each set in its
/// turn is taken if its least gain is greater than that of the last one
/// taken, and no more of its gains are below zero. With no branch, since
/// which are taken cannot be foreseen.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn in_order(count: usize, gains: *const Gains) -> Option<usize> {
    unsafe {
        let mut unders = std::mem::MaybeUninit::<[i32; MOST]>::uninit();
        let unders = unders.as_mut_ptr().cast::<i32>();
        for i in eights(count) {
            let under = |speaker: usize| {
                let g = _mm256_loadu_ps((&raw const (*gains).of[speaker][i]).cast());
                let other = _mm256_cmp_ps::<_CMP_NEQ_UQ>(g, _mm256_setzero_ps());
                _mm256_srli_epi32::<31>(_mm256_castps_si256(_mm256_and_ps(g, other)))
            };
            let all = _mm256_add_epi32(_mm256_add_epi32(under(0), under(1)), under(2));
            _mm256_storeu_si256(unders.add(i).cast(), all);
        }
        let (mut least, mut below) = (_mm_set_ss(-f32::MAX), _mm_cvtsi32_si128(3));
        let mut at = _mm_set1_epi32(-1);
        for i in 0..count {
            let this = _mm_load_ss(&raw const (*gains).least[i]);
            let under = _mm_cvtsi32_si128(unders.add(i).read());
            let taken = _mm_andnot_ps(_mm_castsi128_ps(_mm_cmpgt_epi32(under, below)), _mm_cmplt_ss(least, this));
            least = _mm_blendv_ps(least, this, taken);
            below = _mm_blendv_epi8(below, under, _mm_castps_si128(taken));
            at = _mm_blendv_epi8(at, _mm_cvtsi32_si128(i as i32), _mm_castps_si128(taken));
        }
        usize::try_from(_mm_cvtsi128_si32(at)).ok()
    }
}

/// The gains `direction` gives the speakers of `set`, as the title works
/// them out: the fourth is a zero of some sign.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn gains_of(set: *const Set, direction: __m128) -> __m128 {
    unsafe {
        let row = |i: usize| _mm_load_ps((*set)[i].as_ptr());
        let none = _mm_setzero_ps();
        let (r0, r1, r2) = (row(0), row(1), row(2));
        let (near, middle) = (_mm_unpacklo_ps(r0, r2), _mm_unpacklo_ps(r1, none));
        let far = _mm_unpacklo_ps(_mm_unpackhi_ps(r0, r2), _mm_unpackhi_ps(r1, none));
        let x = _mm_mul_ps(_mm_shuffle_ps::<0x00>(direction, direction), _mm_unpacklo_ps(near, middle));
        let y = _mm_fmadd_ps(_mm_shuffle_ps::<0x55>(direction, direction), _mm_unpackhi_ps(near, middle), x);
        _mm_fmadd_ps(_mm_shuffle_ps::<0xaa>(direction, direction), far, y)
    }
}

/// `place` for the title's modes 0 and 2, or None if this call is one for the
/// title's own: another mode, a direction that is not finite (the fourth
/// gain counts then), a number of sets not in [`SETS`], or gains written over
/// what is read again after them. Nothing is written before that is known.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn nearest(mode: u32, to: *const __m128, layout: *const Layout, gains: *mut __m128) -> Option<u32> {
    unsafe {
        let over = |at: usize| (gains as usize).abs_diff(at) < 16;
        if mode & !2 != 0 || over(to as usize) || over(layout as usize) {
            return None;
        }
        let direction = to.read();
        let still = _mm_mul_ps(direction, _mm_setzero_ps());
        let Layout { count, sets, .. } = layout.read();
        let count = count as usize;
        if !SETS.contains(&count) {
            return None;
        }
        let beside = (gains as usize).wrapping_add(16).wrapping_sub(sets as usize);
        if _mm_movemask_ps(_mm_cmpunord_ps(still, still)) != 0
            || beside < count * size_of::<Set>() + 16
        {
            return None;
        }
        gains.write(_mm_setzero_ps());
        let mut all = std::mem::MaybeUninit::<Gains>::uninit();
        let all = all.as_mut_ptr();
        let found = inside(direction, sets, count, all).or_else(|| in_order(count, all));
        let Some(best) = found else { return Some(u32::MAX) };
        gains.write(gains_of(sets.add(best), direction));
        Some(best as u32 * 3)
    }
}

#[target_feature(enable = "avx2,fma")]
unsafe fn band(samples: *mut __m128, b0: f32, b1: f32, b2: f32, a1: f32, a2: f32, state: *mut __m128) {
    unsafe {
        // What each of the four results of a step takes of the four samples,
        // the two before them and the two results before those.
        let (once, twice) = (_mm256_set1_ps(-a1), _mm256_set1_ps(-a2));
        let r0 = _mm256_setr_ps(0.0, 0.0, 0.0, b0, b1, b2, -a1, -a2);
        let r1 = _mm256_fmadd_ps(r0, once, _mm256_setr_ps(0.0, 0.0, b0, b1, b2, 0.0, -a2, 0.0));
        let r2 = _mm256_fmadd_ps(r1, once, _mm256_setr_ps(0.0, b0, b1, b2, 0.0, 0.0, 0.0, 0.0));
        let r2 = _mm256_fmadd_ps(r0, twice, r2);
        let r3 = _mm256_fmadd_ps(r2, once, _mm256_setr_ps(b0, b1, b2, 0.0, 0.0, 0.0, 0.0, 0.0));
        let r3 = _mm256_fmadd_ps(r1, twice, r3);
        let (low, high) = (_mm256_unpacklo_ps(r0, r1), _mm256_unpackhi_ps(r0, r1));
        let (low_after, high_after) = (_mm256_unpacklo_ps(r2, r3), _mm256_unpackhi_ps(r2, r3));
        let pairs = [
            _mm256_shuffle_ps::<0x44>(low, low_after),
            _mm256_shuffle_ps::<0xee>(low, low_after),
            _mm256_shuffle_ps::<0x44>(high, high_after),
            _mm256_shuffle_ps::<0xee>(high, high_after),
        ];
        let [k0, k1, k2, k3] = pairs.map(|pair| _mm256_castps256_ps128(pair));
        let [k4, k5, k6, k7] = pairs.map(|pair| _mm256_extractf128_ps::<1>(pair));
        let held = state.read();
        let mut y3 = _mm_shuffle_ps::<0x00>(held, held);
        let mut y2 = _mm_shuffle_ps::<0x55>(held, held);
        let mut x3 = _mm_shuffle_ps::<0xaa>(held, held);
        let mut x2 = _mm_shuffle_ps::<0xff>(held, held);
        let (mut x, mut y) = (held, held);
        for i in 0..SAMPLES / 4 {
            // The two halves of the title's sum, added at the end as there.
            let near = _mm_fmadd_ps(k6, y3, _mm_mul_ps(x3, k4));
            let far = _mm_fmadd_ps(k7, y2, _mm_mul_ps(x2, k5));
            x = samples.add(i).read();
            x3 = _mm_shuffle_ps::<0xff>(x, x);
            x2 = _mm_shuffle_ps::<0xaa>(x, x);
            let near = _mm_fmadd_ps(x3, k0, near);
            let far = _mm_fmadd_ps(x2, k1, far);
            let near = _mm_fmadd_ps(k2, _mm_shuffle_ps::<0x55>(x, x), near);
            let far = _mm_fmadd_ps(k3, _mm_shuffle_ps::<0x00>(x, x), far);
            y = _mm_add_ps(far, near);
            samples.add(i).write(y);
            y3 = _mm_shuffle_ps::<0xff>(y, y);
            y2 = _mm_shuffle_ps::<0xaa>(y, y);
        }
        // The last two results and the last two samples, the last one first.
        state.write(_mm_shuffle_ps::<0xbb>(y, x));
    }
}

const CLEAR: Code = Code(0x04d9_f6c0, 0x04d9_f7be, "e73a1d44facb6857e0cfa777ccdf416f69750973e83cc4b3f0b3bb6fcec47ede");
/// `vxorps xmm0, xmm0, xmm0; vmovntps [rcx], ymm0`.
const CLEAR_ENTRY: [u8; 8] = [0xc5, 0xf8, 0x57, 0xc0, 0xc5, 0xfc, 0x2b, 0x01];
static CLEAR_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

const PLACE: Code = Code(0x04da_09d0, 0x04da_0c9b, "be60a2f151d0cfd3bbdac8f66a45df083689424829eeea72804f88672ad4e90b");
/// `push rsi; push rdi; sub rsp, 0x68`.
const PLACE_ENTRY: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x68];
static PLACE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

const BAND: Code = Code(0x04dc_d7d0, 0x04dc_dfbf, "5fb61ca9908acb931943628320002ff74b28bce180585d8e706d59272f053385");
/// `push rbp; push rsi; push rdi; push rbx; sub rsp, 0x5b8`.
const BAND_ENTRY: [u8; 11] = [0x55, 0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0xb8, 0x05, 0x00, 0x00];
static BAND_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// The numbers the title's code reads beside its own bytes: ones, signs,
/// halves and limits; the order of `band`'s state.
const NUMBERS: [Code; 4] = [
    Code(0x05fc_6ed8, 0x05fc_6f58, "9bb6763990f23ee5f18f148bd07ece0464243b87dae8ba7e1b27d8885814cfe0"),
    Code(0x0614_f808, 0x0614_f80c, "4017d0cfdb21d1c14a1036bf7b98b790006cf7d32ab7102c03118df13c92fe09"),
    Code(0x0615_9bfc, 0x0615_9c00, "a4cebe92113970af0337f448bb99385dedfee291367695478605e6ee82d41003"),
    Code(0x0618_3c60, 0x0618_3c78, "a166cd18230d34b9ae872dddff2ddfdb69a7d73d8d4a920761a4e08dc0ccc9c9"),
];
/// What `band` calls to read one number of eight.
const ONE_OF_EIGHT: Code = Code(0x04dc_dfc0, 0x04dc_dfe6, "456b6c1e1a07704a2cc2c294074709533ac30641a9015ac28a9d7292dca7f454");

unsafe extern "win64" fn clear_hook(to: *mut f32) {
    // SAFETY: the title's own call, for its function or ours.
    unsafe { if ITEM.on() { clear(to) } else { title::<Clear>(&CLEAR_ORIGINAL)(to) } }
}

unsafe extern "win64" fn place_hook(
    mode: u32,
    to: *const __m128,
    layout: *const Layout,
    gains: *mut __m128,
) -> u32 {
    // SAFETY: as above.
    unsafe {
        if checking() {
            DIRECTIONS.add(1);
            SEARCHED.add((*layout).count.max(0) as u64);
        }
        if ITEM.on()
            && let Some(set) = nearest(mode, to, layout, gains)
        {
            return set;
        }
        title::<Place>(&PLACE_ORIGINAL)(mode, to, layout, gains)
    }
}

unsafe extern "win64" fn band_hook(
    samples: *mut __m128,
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    state: *mut __m128,
) {
    // SAFETY: as above.
    unsafe {
        if ITEM.on() {
            band(samples, b0, b1, b2, a1, a2, state);
        } else {
            title::<Band>(&BAND_ORIGINAL)(samples, b0, b1, b2, a1, a2, state);
        }
    }
}

/// # Safety
/// `base` is where the original image is mapped, and no title code runs.
pub(super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    // SAFETY: by contract; the functions were compared, all before the first
    // is changed.
    unsafe {
        same(base, &[CLEAR, PLACE, BAND, ONE_OF_EIGHT])?;
        same(base, &NUMBERS)?;
        over(base, CLEAR.0, &CLEAR_ENTRY, clear_hook as *const () as usize, &CLEAR_ORIGINAL)?;
        over(base, PLACE.0, &PLACE_ENTRY, place_hook as *const () as usize, &PLACE_ORIGINAL)?;
        over(base, BAND.0, &BAND_ENTRY, band_hook as *const () as usize, &BAND_ORIGINAL)
    }
}

#[cfg(test)]
#[path = "mixer/tests.rs"]
mod tests;
