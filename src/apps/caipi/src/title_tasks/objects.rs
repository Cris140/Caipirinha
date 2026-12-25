//! `objects`: the objects of a view that pass its first tests, packed.
//!
//! The title's test of a view (0x96f50) reads its objects from arrays, one
//! an attribute, four at a time: it drops those of another category or
//! layer and those already hidden, packs what is left into arrays of its
//! own, and at the end puts the flags it found back by index. Here it is
//! eight at a time, a group that is all hidden is only looked at, and the
//! words that hide an object are written only where one changed.
//!
//! One oddity of the title is kept: for view 63 it takes the sign of a
//! 64-bit word for a comparison, so of a group of four with any object left
//! all four stay.
//!
//! Adapted from GPL-3.0 code of another project.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's arrays throughout, at the indices its own loops use

use std::arch::x86_64::*;

use super::{Code, call_then, either, same};

#[repr(C)]
struct Objects {
    _header: usize,
    handles: *mut u64,
    ids: *mut u32,
    distances: *mut u32,
    fields: [*mut u32; 10],
    _unused: [usize; 3],
    extra: *mut u32,
    _reserved: [usize; 2],
    flags: *mut u32,
    hits: *mut u64,
    hidden: *mut u64,
    _padding: usize,
    indices: *mut i32,
}

const _: () = {
    assert!(std::mem::offset_of!(Objects, fields) == 0x20);
    assert!(std::mem::offset_of!(Objects, extra) == 0x88);
    assert!(std::mem::offset_of!(Objects, flags) == 0xa0);
    assert!(std::mem::offset_of!(Objects, hidden) == 0xb0);
    assert!(std::mem::offset_of!(Objects, indices) == 0xc0);
};

const fn shuffles<const N: usize>(width: usize) -> [[u8; 16]; N] {
    let mut table = [[0x80; 16]; N];
    let mut i = 0;
    while i < N {
        let mut mask = i;
        let mut out = 0;
        while mask != 0 {
            let start = mask.trailing_zeros() as usize * width;
            let mut j = 0;
            while j < width {
                table[i][out] = (start + j) as u8;
                out += 1;
                j += 1;
            }
            mask &= mask - 1;
        }
        i += 1;
    }
    table
}

static WORDS: [[u8; 16]; 16] = shuffles(4);
static PAIRS: [[u8; 16]; 4] = shuffles(8);

#[inline(always)]
unsafe fn pack_pairs(dst: *mut u64, value: __m256i, mask: u32) {
    unsafe {
        let lo = (mask & 3) as usize;
        let hi = ((mask >> 2) & 3) as usize;
        let a = _mm_loadu_si128(PAIRS[lo].as_ptr().cast());
        let b = _mm_loadu_si128(PAIRS[hi].as_ptr().cast());
        let packed = _mm256_shuffle_epi8(value, _mm256_set_m128i(b, a));
        _mm_storeu_si128(dst.cast(), _mm256_castsi256_si128(packed));
        _mm_storeu_si128(
            dst.add(lo.count_ones() as usize).cast(),
            _mm256_extracti128_si256::<1>(packed),
        );
    }
}

#[inline(always)]
unsafe fn pack<const HANDLES: bool, const BOTH: bool>(
    dst: *mut Objects,
    src: *const Objects,
    i: usize,
    out: usize,
    mask: u32,
) {
    unsafe {
        let lo = (mask & 15) as usize;
        let next = out + lo.count_ones() as usize;
        let first = _mm_loadu_si128(WORDS[lo].as_ptr().cast());
        let last = _mm_loadu_si128(WORDS[((mask >> 4) & 15) as usize].as_ptr().cast());
        let order = _mm256_set_m128i(last, first);
        let store = |to: *mut u32, value: __m256i| {
            let packed = _mm256_shuffle_epi8(value, order);
            _mm_storeu_si128(to.add(out).cast(), _mm256_castsi256_si128(packed));
            if BOTH {
                _mm_storeu_si128(to.add(next).cast(), _mm256_extracti128_si256::<1>(packed));
            }
        };
        let copy = |to: *mut u32, from: *const u32| {
            let ptr = from.add(i);
            let value = if BOTH {
                _mm256_loadu_si256(ptr.cast())
            } else {
                _mm256_zextsi128_si256(_mm_loadu_si128(ptr.cast()))
            };
            store(to, value);
        };
        for field in 0..10 {
            copy((*dst).fields[field], (*src).fields[field]);
        }
        copy((*dst).extra, (*src).extra);
        if HANDLES {
            copy((*dst).ids, (*src).ids);
            if !(*src).distances.is_null() {
                copy((*dst).distances, (*src).distances);
            }
        }
        let lanes = _mm256_add_epi32(
            _mm256_set1_epi32(i as i32),
            _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7),
        );
        store((*dst).indices.cast(), lanes);
        let emit = |at: usize, to: usize, selected: u32| {
            let pairs = |target: *mut u64, source: *const u64| {
                pack_pairs(
                    target.add(to),
                    _mm256_loadu_si256(source.add(at).cast()),
                    selected,
                );
            };
            pairs((*dst).hidden, (*src).hidden);
            if HANDLES {
                pairs((*dst).handles, (*src).handles);
            }
        };
        emit(i, out, mask);
        if BOTH {
            emit(i + 4, next, mask >> 4);
        }
    }
}

#[inline(always)]
unsafe fn dense<const HANDLES: bool>(dst: *mut Objects, src: *const Objects, i: usize, out: usize) {
    unsafe {
        let copy = |to: *mut u32, from: *const u32| {
            _mm256_storeu_si256(to.add(out).cast(), _mm256_loadu_si256(from.add(i).cast()));
        };
        for field in 0..10 {
            copy((*dst).fields[field], (*src).fields[field]);
        }
        copy((*dst).extra, (*src).extra);
        if HANDLES {
            copy((*dst).ids, (*src).ids);
            if !(*src).distances.is_null() {
                copy((*dst).distances, (*src).distances);
            }
        }
        let lanes = _mm256_add_epi32(
            _mm256_set1_epi32(i as i32),
            _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7),
        );
        _mm256_storeu_si256((*dst).indices.add(out).cast(), lanes);
        for j in [0, 4] {
            let pairs = |to: *mut u64, from: *const u64| {
                _mm256_storeu_si256(
                    to.add(out + j).cast(),
                    _mm256_loadu_si256(from.add(i + j).cast()),
                );
            };
            pairs((*dst).hidden, (*src).hidden);
            if HANDLES {
                pairs((*dst).handles, (*src).handles);
            }
        }
    }
}

#[target_feature(enable = "avx2,popcnt")]
unsafe extern "win64" fn select<const HANDLES: bool>(
    dst: *mut Objects,
    src: *mut Objects,
    count: u32,
    view: *const u8,
) -> u32 {
    unsafe {
        let bit = 1i64.wrapping_shl(*view.add(0x718) as u32);
        let view_bit = _mm256_set1_epi64x(bit);
        let category = _mm256_set1_epi32((*view.add(0x726) as i32) << 23);
        let layer =
            _mm256_set1_epi32(i32::from(view.add(0x720).cast::<u16>().read_unaligned()) << 12);
        let required = _mm256_set1_epi32(1i32.wrapping_shl(*view.add(0x722) as u32));
        let zero = _mm256_setzero_si256();
        let slots = (count as usize).next_multiple_of(4);
        let mut out = 0;
        let mut initialized = 0;
        let mut i = 0;
        while i < slots {
            let both = slots - i >= 8;
            let lower = _mm256_loadu_si256((*src).hidden.add(i).cast());
            let upper = if both {
                _mm256_loadu_si256((*src).hidden.add(i + 4).cast())
            } else {
                lower
            };
            if _mm256_testc_si256(_mm256_and_si256(lower, upper), view_bit) != 0 {
                i += 8;
                continue;
            }
            let load = |p: *const u32| {
                if both {
                    _mm256_loadu_si256(p.add(i).cast())
                } else {
                    _mm256_zextsi128_si256(_mm_loadu_si128(p.add(i).cast()))
                }
            };
            let missing = |v, bits| _mm256_cmpeq_epi32(_mm256_and_si256(v, bits), zero);
            let tags = load((*src).fields[1]);
            let category_miss = missing(load((*src).fields[0]), category);
            let disabled = _mm256_cmpgt_epi32(tags, _mm256_set1_epi32(-1));
            let reject = _mm256_or_si256(
                _mm256_or_si256(disabled, category_miss),
                _mm256_or_si256(missing(tags, layer), missing(tags, required)),
            );
            let visible = |bits| {
                let clear = _mm256_cmpeq_epi64(_mm256_and_si256(bits, view_bit), zero);
                _mm256_movemask_pd(_mm256_castsi256_pd(clear)) as u32
            };
            let open = visible(lower) | if both { visible(upper) << 4 } else { 0 };
            let hidden = _mm256_movemask_ps(_mm256_castsi256_ps(reject)) as u32;
            let changed = open & hidden;
            if changed != 0 {
                let mark = |at: usize, mask, prior| {
                    let p = (*src).hidden.add(at).cast();
                    let hide = _mm256_and_si256(_mm256_cvtepi32_epi64(mask), view_bit);
                    _mm256_storeu_si256(p, _mm256_or_si256(prior, hide));
                };
                if changed & 15 != 0 {
                    mark(i, _mm256_castsi256_si128(reject), lower);
                }
                if changed >> 4 != 0 {
                    mark(i + 4, _mm256_extracti128_si256::<1>(reject), upper);
                }
            }
            let selected = open & !hidden;
            let group = |bits| if bits != 0 && bit < 0 { 15 } else { bits };
            let lo = group(selected & 15);
            let hi = group(selected >> 4);
            let valid = (1u32 << (count as usize - i).min(8)) - 1;
            let mask = (lo | (hi << 4)) & valid;
            if mask == 255 {
                initialized = out + 8;
                dense::<HANDLES>(dst, src, i, out);
            } else if lo != 0 && hi != 0 {
                initialized = out + (mask & 15).count_ones() as usize + 4;
                pack::<HANDLES, true>(dst, src, i, out, mask);
            } else if lo != 0 {
                initialized = out + 4;
                pack::<HANDLES, false>(dst, src, i, out, mask);
            } else if hi != 0 {
                initialized = out + 4;
                pack::<HANDLES, false>(dst, src, i + 4, out, mask >> 4);
            }
            out += mask.count_ones() as usize;
            i += 8;
        }
        if initialized != 0 {
            let clear = |at: usize| {
                _mm_storeu_si128((*dst).flags.add(at).cast(), _mm_setzero_si128());
                _mm256_storeu_si256((*dst).hits.add(at).cast(), zero);
            };
            let mut start = 0;
            while start + 8 <= initialized {
                _mm256_storeu_si256((*dst).flags.add(start).cast(), zero);
                _mm256_storeu_si256((*dst).hits.add(start).cast(), zero);
                _mm256_storeu_si256((*dst).hits.add(start + 4).cast(), zero);
                start += 8;
            }
            if initialized - start > 4 {
                clear(start);
            }
            if start != initialized {
                clear(initialized - 4);
            }
        }
        out as u32
    }
}

#[target_feature(enable = "avx2")]
unsafe extern "win64" fn scatter(dst: *mut Objects, src: *const Objects, count: usize) {
    unsafe {
        let lanes = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
        let mut i = 0;
        while i < count {
            let indices = (*src).indices.add(i);
            let first = indices.read();
            if count - i >= 8 {
                let expected = _mm256_add_epi32(lanes, _mm256_set1_epi32(first));
                let actual = _mm256_loadu_si256(indices.cast());
                let diff = _mm256_xor_si256(expected, actual);
                if _mm256_testz_si256(diff, diff) != 0 {
                    let at = first as isize;
                    let merge = |to: *mut __m256i, from: *const __m256i| {
                        _mm256_storeu_si256(
                            to,
                            _mm256_or_si256(_mm256_loadu_si256(to), _mm256_loadu_si256(from)),
                        );
                    };
                    merge((*dst).flags.offset(at).cast(), (*src).flags.add(i).cast());
                    for j in [0, 4] {
                        merge(
                            (*dst).hidden.offset(at + j).cast(),
                            (*src).hidden.add(i + j as usize).cast(),
                        );
                        merge(
                            (*dst).hits.offset(at + j).cast(),
                            (*src).hits.add(i + j as usize).cast(),
                        );
                    }
                    i += 8;
                    continue;
                }
            }
            let end = (i + 8).min(count);
            while i < end {
                if i + 16 < count {
                    let ahead = (*src).indices.add(i + 16).read() as isize;
                    _mm_prefetch::<_MM_HINT_T0>((*dst).hidden.wrapping_offset(ahead).cast());
                    _mm_prefetch::<_MM_HINT_T0>((*dst).hits.wrapping_offset(ahead).cast());
                    _mm_prefetch::<_MM_HINT_T0>((*dst).flags.wrapping_offset(ahead).cast());
                }
                let at = (*src).indices.add(i).read() as isize;
                *(*dst).hidden.offset(at) |= *(*src).hidden.add(i);
                *(*dst).flags.offset(at) |= *(*src).flags.add(i);
                *(*dst).hits.offset(at) |= *(*src).hits.add(i);
                i += 1;
            }
        }
    }
}

/// The title's function; the three loops inside it, and where its code goes on.
const CODE: Code = Code(0x9_6f50, 0xa_dbb1, "c261c088340a81ee9a1b547a828b7da3fb6f7c4d16984b075d6c964fd4332e06");
const SELECT: (usize, usize) = (0x9_7daf, 0x9_8126);
const SELECT_BARE: (usize, usize) = (0x9_88a8, 0x9_8ba7);
const SCATTER: (usize, usize) = (0xa_5a2d, 0xa_5a8e);
const SELECT_OLD: [u8; 7] = [0x41, 0x8a, 0x89, 0x18, 0x07, 0x00, 0x00]; // mov cl, [r9 + 0x718]
const SCATTER_OLD: [u8; 5] = [0x4c, 0x8b, 0x54, 0x24, 0x68]; // mov r10, [rsp + 0x68]
/// `mov rcx, r12; mov rdx, r13; mov r8d, [rsp + 0x74]`; R9 is the view.
const SELECT_ARGUMENTS: [u8; 11] = [0x4c, 0x89, 0xe1, 0x4c, 0x89, 0xea, 0x44, 0x8b, 0x44, 0x24, 0x74];
/// `mov rcx, [rsp + 0x78]; mov rdx, [rsp + 0x68]; mov r8, rax`.
const SCATTER_ARGUMENTS: [u8; 13] =
    [0x48, 0x8b, 0x4c, 0x24, 0x78, 0x48, 0x8b, 0x54, 0x24, 0x68, 0x49, 0x89, 0xc0];

/// # Safety
/// `base` is where the original image is mapped, and no title code runs.
pub(super) unsafe fn install(base: usize, flag: usize) -> Result<(), String> {
    let loops: [(_, &[u8], &[u8], usize); 3] = [
        (SELECT, &SELECT_OLD, &SELECT_ARGUMENTS, select::<true> as *const () as usize),
        (SELECT_BARE, &SELECT_OLD, &SELECT_ARGUMENTS, select::<false> as *const () as usize),
        (SCATTER, &SCATTER_OLD, &SCATTER_ARGUMENTS, scatter as *const () as usize),
    ];
    unsafe { same(base, &[CODE])? };
    for ((at, end), old, arguments, function) in loops {
        let stub = either(flag, base + at, old, &call_then(arguments, function, base + end));
        // SAFETY: by contract; the code was compared and no branch enters the
        // covered instruction but at its first byte (12/23). What the title's
        // code reads behind each loop of what the loop set is the count in
        // EAX alone (a data-flow pass over the function, 12/23), and ours
        // returns it.
        unsafe { caipi_loader::jump_stub(base + at, old, &stub) }.map_err(|e| format!("{at:#x}: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::retail::{self, Aligned, Frame, Random, time};
    use super::*;

    const MOST: usize = 320;
    /// The arrays of 32-bit words by their place in [`Objects`], and those of
    /// 64-bit ones.
    const WORDS: usize = 15;
    const LONGS: usize = 3;

    /// Objects and the arrays they lie in.
    struct Set {
        objects: Box<Objects>,
        words: Vec<Aligned<u32>>,
        longs: Vec<Aligned<u64>>,
    }

    impl Set {
        fn new(random: &mut Random, distances: bool) -> Set {
            let mut words: Vec<Aligned<u32>> =
                (0..WORDS).map(|_| Aligned::new((0..MOST + 16).map(|_| random.next() as u32))).collect();
            let mut longs: Vec<Aligned<u64>> =
                (0..LONGS).map(|_| Aligned::new((0..MOST + 16).map(|_| random.next()))).collect();
            let w: Vec<*mut u32> = words.iter_mut().map(|a| a.as_mut_ptr()).collect();
            let l: Vec<*mut u64> = longs.iter_mut().map(|a| a.as_mut_ptr()).collect();
            let objects = Box::new(Objects {
                _header: 0,
                handles: l[0],
                ids: w[0],
                distances: if distances { w[1] } else { std::ptr::null_mut() },
                fields: std::array::from_fn(|i| w[2 + i]),
                _unused: [0; 3],
                extra: w[12],
                _reserved: [0; 2],
                flags: w[13],
                hits: l[1],
                hidden: l[2],
                _padding: 0,
                indices: w[14].cast(),
            });
            Set { objects, words, longs }
        }
        fn at(&self) -> u64 {
            &raw const *self.objects as u64
        }
        fn content(&self) -> (Vec<Vec<u32>>, Vec<Vec<u64>>) {
            (self.words.iter().map(|a| a.to_vec()).collect(), self.longs.iter().map(|a| a.to_vec()).collect())
        }
        fn put(&mut self, content: &(Vec<Vec<u32>>, Vec<Vec<u64>>)) {
            self.words.iter_mut().zip(&content.0).for_each(|(to, from)| to.copy_from_slice(from));
            self.longs.iter_mut().zip(&content.1).for_each(|(to, from)| to.copy_from_slice(from));
        }
    }

    /// Makes a view and objects of which `most` in 8 pass its tests.
    fn scene(random: &mut Random, source: &mut Set, number: u8, most: usize) -> Vec<u8> {
        let mut view = vec![0u8; 0x800];
        let (category, layer, required) = (1u8 << random.below(7), 1u16 << random.below(12), 24 + random.below(3) as u8);
        view[0x718] = number;
        view[0x726] = category;
        view[0x720..0x722].copy_from_slice(&layer.to_le_bytes());
        view[0x722] = required;
        let bit = 1u64 << (number & 63);
        for i in 0..MOST + 16 {
            if i % 8 == 0 && random.below(4) == 0 {
                // A whole group hidden.
                for j in i..(i + 8).min(MOST + 16) {
                    source.longs[2][j] |= bit;
                }
            } else if random.below(8) < most {
                source.longs[2][i] &= !bit;
                source.words[2][i] |= u32::from(category) << 23;
                source.words[3][i] |= 1 << 31 | u32::from(layer) << 12 | 1 << required;
            }
        }
        view
    }

    fn select_frame(to: &Set, from: &Set, view: &[u8], count: usize) -> Frame {
        let mut frame = Frame::new();
        frame.regs[9] = view.as_ptr() as u64;
        frame.regs[12] = to.at();
        frame.regs[13] = from.at();
        // The groups of 4 and the count, as the head of the function leaves them.
        let groups = count.div_ceil(4) as u64;
        frame.regs[0] = groups;
        frame.xmm7[0] = count as u32;
        frame.put(0x70, groups | (count as u64) << 32);
        frame
    }

    fn picked(set: &Set, count: usize, handles: bool, distances: bool) -> Vec<Vec<u64>> {
        // Without handles the title leaves the handles, ids and distances of
        // the packed set as they were.
        let mut out: Vec<Vec<u64>> = set
            .words
            .iter()
            .enumerate()
            .filter(|(i, _)| match i {
                0 => handles,
                1 => handles && distances,
                _ => true,
            })
            .map(|(_, a)| a[..count].iter().map(|&w| u64::from(w)).collect())
            .collect();
        out.extend(set.longs.iter().enumerate().filter(|(i, _)| *i != 0 || handles).map(|(_, a)| a[..count].to_vec()));
        out
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn objects_are_those_the_title_packs() {
        let theirs = retail::title();
        let placed = retail::map();
        let flag = Box::leak(Box::new(std::sync::atomic::AtomicU8::new(0)));
        // SAFETY: this test's own copy of the image.
        unsafe { install(placed, flag.as_ptr() as usize) }.unwrap();
        for (_, end) in [SELECT, SELECT_BARE] {
            retail::stop(theirs + end);
            retail::stop(placed + end);
        }
        let mut random = Random(0x9_6f50);
        let mut sizes = [0usize; 3];
        for case in 0..6000 {
            let distances = random.below(2) == 0;
            let (mut from, mut to) = (Set::new(&mut random, distances), Set::new(&mut random, true));
            let number = if case % 9 == 0 { 63 } else { random.below(63) as u8 };
            let most = random.below(9);
            let view = scene(&mut random, &mut from, number, most);
            let count = 1 + random.below(MOST);
            let (source, target) = (from.content(), to.content());
            for ((at, _), handles) in [(SELECT, true), (SELECT_BARE, false)] {
                let mut results = Vec::new();
                // The title's own image, then ours with the byte 0 and 1.
                for (image, on) in [(theirs, 0), (placed, 0), (placed, 1)] {
                    flag.store(on, std::sync::atomic::Ordering::Relaxed);
                    from.put(&source);
                    to.put(&target);
                    let mut frame = select_frame(&to, &from, &view, count);
                    // SAFETY: the sets above, each longer than any count.
                    unsafe { retail::run(image + at, &mut frame) };
                    let packed = frame.regs[0] as u32 as usize;
                    assert!(packed <= count);
                    // Nothing past the last group of 4, where an array may end.
                    let slots = count.next_multiple_of(4);
                    let past = |a: &(Vec<Vec<u32>>, Vec<Vec<u64>>)| {
                        let words: Vec<_> = a.0.iter().map(|a| a[slots..].to_vec()).collect();
                        (words, a.1.iter().map(|a| a[slots..].to_vec()).collect::<Vec<_>>())
                    };
                    assert!(past(&to.content()) == past(&target), "case {case}: stored past {slots}");
                    results.push((
                        packed,
                        picked(&to, packed, handles, distances),
                        from.content(),
                        [frame.regs[12], frame.regs[13]],
                    ));
                }
                assert!(results[0] == results[1], "case {case}, handles {handles}: the title's code with the byte 0");
                for (a, b) in results[0].1.iter().zip(&results[2].1) {
                    assert_eq!(a, b, "case {case}, handles {handles}");
                }
                assert!(results[0] == results[2], "case {case}, handles {handles}: {} {}", results[0].0, results[2].0);
                sizes[if results[0].0 == 0 { 0 } else if results[0].0 == count { 1 } else { 2 }] += 1;
            }
        }
        assert!(sizes.iter().all(|&n| n > 50), "{sizes:?}");
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn what_was_found_goes_back_where_the_title_puts_it() {
        let theirs = retail::title();
        let placed = retail::map();
        let flag = Box::leak(Box::new(std::sync::atomic::AtomicU8::new(1)));
        // SAFETY: this test's own copy of the image.
        unsafe { install(placed, flag.as_ptr() as usize) }.unwrap();
        retail::stop(theirs + SCATTER.1);
        retail::stop(placed + SCATTER.1);
        let mut random = Random(0xa_5a2d);
        for case in 0..3000 {
            let (mut from, mut to) = (Set::new(&mut random, true), Set::new(&mut random, true));
            let gaps = random.below(4);
            let (mut at, mut count) = (0, 0);
            while at < MOST {
                from.words[14][count] = at as u32;
                count += 1;
                at += 1 + if gaps == 0 { 0 } else { random.below(gaps * 3 + 1) * random.below(2) };
            }
            let count = 1 + random.below(count);
            let target = to.content();
            let mut results = Vec::new();
            for image in [theirs, placed] {
                to.put(&target);
                let mut frame = Frame::new();
                frame.regs[0] = count as u64;
                frame.put(0x68, from.at());
                frame.put(0x78, to.at());
                // SAFETY: the sets above; every index lies inside them.
                unsafe { retail::run(image + SCATTER.0, &mut frame) };
                results.push(to.content());
            }
            assert!(results[0] == results[1], "case {case}: {count}");
        }
    }

    #[test]
    #[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn times() {
        let theirs = retail::title();
        let placed = retail::map();
        let flag = Box::leak(Box::new(std::sync::atomic::AtomicU8::new(1)));
        // SAFETY: this test's own copy of the image.
        unsafe { install(placed, flag.as_ptr() as usize) }.unwrap();
        let mut random = Random(11);
        for (at, end) in [SELECT, SELECT_BARE] {
            retail::stop(theirs + end);
            retail::stop(placed + end);
            for most in [0, 2, 6] {
                let (mut from, to) = (Set::new(&mut random, true), Set::new(&mut random, true));
                let view = scene(&mut random, &mut from, 5, most);
                let frame = select_frame(&to, &from, &view, 256);
                // SAFETY: the sets above.
                let [a, b] = [theirs, placed]
                    .map(|image| time(|| unsafe { retail::run(image + at, &mut { frame }) }));
                println!("select {at:#x}, {most}/8 pass: title {a:.0} ns, ours {b:.0} ns");
            }
        }
    }
}
