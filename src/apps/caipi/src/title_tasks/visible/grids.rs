//! `grids`: the grids of cells objects are marked in.
//!
//! A grid is up to 1024 bits, 16, 32 or 64 a line, over a rectangle of the
//! world. The title asks two things of it:
//!
//! - the box around the filled cells a shape covers (0x4efde00). It copies
//!   the grid, clears in the copy the cells beyond each edge of the shape,
//!   four lines at a time, and measures what is left. Most often the shape,
//!   what a view sees from above, covers every filled cell and nothing is
//!   cleared: ours measures the grid as it is and asks only whether that is
//!   so.
//! - whether a sphere touches a filled cell (0x4e9a620). The title goes over
//!   the lines; ours sees when the sphere holds the whole grid.
//!
//! Both compute what they compare as the title does, from the same fields in
//! the same order. The one thing taken another way is where an edge of the
//! shape crosses a line of cells, which the title adds up line after line:
//! [`beyond`] allows for the rounding of that. When in doubt the title's code
//! answers.
//!
//! Adapted from GPL-3.0 code that allowed a cell to each side.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's grids and shapes throughout, at the offsets its code reads

use std::arch::x86_64::*;
use std::sync::atomic::AtomicUsize;

use caipi_gpu::title_tasks::{Check, Count};

use super::{Code, Item, Share, checked, over, read, same, title};

static ITEM: Item = Item::new("grids");
static BOUNDS_SHARE: Share =
    Share { ours: Count::new("grids, boxes known"), left: Count::new("grids, boxes left to the title") };
static BOUNDS_CHECK: Check = Check::new("grids, box around the cells", 16);
static TOUCHED_CHECK: Check = Check::new("grids, sphere", 16);

/// A grid: its bits, then where it lies.
const ORIGIN: usize = 0x80;
const CELL: usize = 0x90;
const COLUMNS: usize = 0xa0;
const LINES: usize = 0xa1;
const WIDTH: usize = 0xa2;
/// One over the side of a cell.
const SCALE: usize = 0xa4;
const TOP: usize = 0xa8;
const WORDS: usize = 16;

/// A shape: the rectangle around it, its edges to the left and to the right
/// (points and slope, four at most, and their number behind them), and how
/// far it reaches at the heights of a grid, for the columns and the lines.
const LEFT: usize = 0x10;
const LEFTS: usize = 0x90;
const RIGHT: usize = 0xa0;
const RIGHTS: usize = 0x120;
const EDGE: usize = 0x20;
const EDGES: u32 = 4;
const COLUMN_SPANS: [usize; 2] = [0x130, 0x190];
const LINE_SPANS: [usize; 2] = [0x1f0, 0x250];
const SPANNED: usize = 0x50;

/// Numbers up to here are far from where the title's conversions to 32-bit
/// integers fail.
const FAR: f32 = (1 << 20) as f32;

type Bounds = unsafe extern "win64" fn(usize, *mut [__m128; 2], usize);
type Touched = unsafe extern "win64" fn(usize, *const __m128) -> bool;

/// The filled cells: the first column and line, and those behind the last.
struct Cells {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

/// The least and the most a pair of spans reaches at the heights of the
/// grid, in cells; the title's own computation.
#[inline(always)]
unsafe fn span(grid: usize, at: usize, from: f32, scale: f32) -> (f32, f32) {
    unsafe {
        let part = |i: usize| _mm_load_ps((at + i * 0x10) as *const f32);
        let (base, first, last, slope) = (part(0), part(1), part(2), part(3));
        let low = _mm_broadcast_ss(&*((grid + ORIGIN + 8) as *const f32));
        let high = _mm_broadcast_ss(&*((grid + TOP) as *const f32));
        let meets = _mm_and_ps(_mm_cmple_ps(low, last), _mm_cmple_ps(first, high));
        let meets = _mm_and_ps(meets, part(4));
        let place = |at: __m128| {
            let at = _mm_min_ps(_mm_max_ps(at, low), high);
            _mm_fmadd_ps(_mm_sub_ps(at, first), slope, base)
        };
        let (a, b) = (place(first), place(last));
        let least = _mm_blendv_ps(_mm_set1_ps(f32::INFINITY), _mm_min_ps(a, b), meets);
        let least = _mm_min_ps(least, _mm_movehl_ps(least, least));
        let least = _mm_min_ss(least, _mm_movehdup_ps(least));
        let most = _mm_blendv_ps(_mm_set1_ps(f32::NEG_INFINITY), _mm_max_ps(a, b), meets);
        let most = _mm_max_ps(most, _mm_movehl_ps(most, most));
        let most = _mm_max_ss(most, _mm_movehdup_ps(most));
        ((_mm_cvtss_f32(least) - from) * scale, (_mm_cvtss_f32(most) - from) * scale)
    }
}

/// Whether an edge to the left ends in a column behind `cells`' first, or one
/// to the right before their last, in a line between their first and last;
/// true when the title's rounding could decide. `first` is the first line
/// the title computes.
///
/// The title starts an edge at the group of four lines it meets first, from
/// its two points, and goes on by adding its slope. Both slopes come of
/// differences of rounded numbers, so the error grows with the points'
/// distance over the edge's height. An edge that ends before the first line
/// is drawn out to it.
#[inline(always)]
unsafe fn beyond(grid: usize, shape: usize, cells: &Cells, first: f32) -> bool {
    unsafe {
        let (lefts, rights) = (read::<u32>(shape + LEFTS), read::<u32>(shape + RIGHTS));
        if lefts.wrapping_sub(1) >= EDGES || rights.wrapping_sub(1) >= EDGES {
            return true;
        }
        let listed = ((1i32 << lefts) - 1) | (((1 << rights) - 1) << EDGES);
        // The edges to the left in the low lanes, to the right in the high.
        let pair = |i: usize, part: usize| {
            let at = |side: usize| _mm_load_ps((shape + side + i * EDGE + part) as *const f32);
            _mm256_set_m128(at(RIGHT), at(LEFT))
        };
        let (a, b, c, d) = (pair(0, 0), pair(1, 0), pair(2, 0), pair(3, 0));
        let (ab, cd) = (_mm256_unpacklo_ps(a, b), _mm256_unpacklo_ps(c, d));
        let (x0, y0) = (_mm256_shuffle_ps::<0x44>(ab, cd), _mm256_shuffle_ps::<0xee>(ab, cd));
        let (ab, cd) = (_mm256_unpackhi_ps(a, b), _mm256_unpackhi_ps(c, d));
        let (x1, y1) = (_mm256_shuffle_ps::<0x44>(ab, cd), _mm256_shuffle_ps::<0xee>(ab, cd));
        let slopes = |i: usize| _mm256_unpacklo_ps(pair(i, 0x10), pair(i + 1, 0x10));
        let slope = _mm256_shuffle_ps::<0x44>(slopes(0), slopes(2));

        let all = |value: f32| _mm256_set1_ps(value);
        let scale = _mm256_broadcast_ss(&*((grid + SCALE) as *const f32));
        let from = |axis: usize| _mm256_broadcast_ss(&*((grid + ORIGIN + axis * 4) as *const f32));
        let (left, top) = (from(0), from(1));
        let x0 = _mm256_mul_ps(_mm256_sub_ps(x0, left), scale);
        let x1 = _mm256_mul_ps(_mm256_sub_ps(x1, left), scale);
        let y0 = _mm256_mul_ps(_mm256_sub_ps(y0, top), scale);
        let y1 = _mm256_mul_ps(_mm256_sub_ps(y1, top), scale);
        // The title leaves out an edge with no height left.
        let flat = _mm256_movemask_ps(_mm256_cmp_ps::<_CMP_EQ_OQ>(y0, y1));
        let edges = listed & !flat;
        if edges & 15 == 0 || edges >> EDGES == 0 {
            return true;
        }

        let zero = _mm256_setzero_ps();
        let plain = |value: __m256| _mm256_andnot_ps(all(-0.0), value);
        // Mirrored to the right, so that both sides ask the same.
        let turn = _mm256_set_m128(_mm_set1_ps(-0.0), _mm_setzero_ps());
        let (x, lean) = (_mm256_xor_ps(x0, turn), _mm256_xor_ps(slope, turn));
        let limit = _mm256_set_m128(
            _mm_set1_ps(1.0 - cells.right as f32),
            _mm_set1_ps(cells.left as f32 + 1.0),
        );
        // Of the two borders of a line the title takes the outer one: the
        // innermost of those is at the last line's upper border or at the
        // first one's lower.
        let line = _mm256_blendv_ps(all(cells.top as f32 + 1.0), all(cells.bottom as f32 - 1.0), {
            _mm256_cmp_ps::<_CMP_LT_OQ>(zero, lean)
        });
        let at = _mm256_fmadd_ps(lean, _mm256_sub_ps(line, y0), x);
        let tall = _mm256_sub_ps(y1, y0);
        let before = _mm256_cmp_ps::<_CMP_LT_OQ>(y1, all(first));
        let drawn = _mm256_blendv_ps(all(8.0), all(72.0), before);
        let far = _mm256_add_ps(_mm256_add_ps(plain(y0), plain(y1)), all(72.0));
        let size = _mm256_fmadd_ps(plain(slope), far, _mm256_add_ps(plain(x0), plain(x1)));
        let error = _mm256_mul_ps(size, all(ROUNDING));
        let error = _mm256_fmadd_ps(error, _mm256_div_ps(drawn, tall), error);
        let fits = _mm256_and_ps(
            _mm256_cmp_ps::<_CMP_LT_OQ>(_mm256_add_ps(at, error), limit),
            _mm256_cmp_ps::<_CMP_LT_OQ>(_mm256_add_ps(size, error), all(FAR * 256.0)),
        );
        // Those the title is past at the first filled line, or never comes to.
        let used = _mm256_or_ps(
            _mm256_cmp_ps::<_CMP_LT_OQ>(y1, zero),
            _mm256_cmp_ps::<_CMP_GT_OQ>(y0, all(cells.bottom as f32 + 5.0)),
        );
        let fits = _mm256_movemask_ps(_mm256_or_ps(fits, used));
        edges & !fits != 0
    }
}

/// Over the sum of what the title rounds in placing an edge: some eight times
/// the most it can be off by.
const ROUNDING: f32 = 1.0 / (1 << 20) as f32;

impl Cells {
    /// `None` if the grid is not one ours knows, `Some(None)` if it is empty.
    #[inline(always)]
    unsafe fn of(grid: usize) -> Option<Option<Cells>> {
        unsafe {
            let part = |i: usize| _mm256_loadu_si256((grid + i * 0x20) as *const __m256i);
            let parts = [part(0), part(1), part(2), part(3)];
            let zero = _mm256_setzero_si256();
            let filled = |part: __m256i| {
                let empty = _mm256_castsi256_pd(_mm256_cmpeq_epi64(part, zero));
                (_mm256_movemask_pd(empty) ^ 0xf) as u32
            };
            let used = filled(parts[0]) | filled(parts[1]) << 4 | filled(parts[2]) << 8 | filled(parts[3]) << 12;
            if used == 0 {
                return Some(None);
            }
            let any = _mm256_or_si256(_mm256_or_si256(parts[0], parts[1]), _mm256_or_si256(parts[2], parts[3]));
            let any = _mm_or_si128(_mm256_castsi256_si128(any), _mm256_extracti128_si256::<1>(any));
            let any = _mm_cvtsi128_si64(_mm_or_si128(any, _mm_unpackhi_epi64(any, any))) as u64;
            let width = u32::from(read::<u8>(grid + WIDTH));
            let any = match width {
                0x10 => {
                    let any = any | any >> 32;
                    (any | any >> 16) & 0xffff
                }
                0x20 => (any | any >> 32) & 0xffff_ffff,
                0x40 => any,
                _ => return None,
            };
            let (first, last) = (used.trailing_zeros(), 31 - used.leading_zeros());
            let word = |at: u32| read::<u64>(grid + at as usize * 8);
            let shift = width.trailing_zeros();
            let lines = 64 >> shift;
            let cells = Cells {
                left: any.trailing_zeros(),
                top: first * lines + (word(first).trailing_zeros() >> shift),
                right: 64 - any.leading_zeros(),
                bottom: (last + 1) * lines - (word(last).leading_zeros() >> shift),
            };
            let known = cells.right as i32 <= i32::from(read::<i8>(grid + COLUMNS))
                && cells.bottom as i32 <= i32::from(read::<i8>(grid + LINES));
            known.then_some(Some(cells))
        }
    }

    /// Whether the title would leave every filled cell of `grid` when it
    /// clears those outside `shape`.
    #[inline(always)]
    unsafe fn within(&self, grid: usize, shape: usize) -> bool {
        unsafe {
            let scale = read::<f32>(grid + SCALE);
            let (x, y) = (read::<f32>(grid + ORIGIN), read::<f32>(grid + ORIGIN + 4));
            // Up to these the title's own conversions give a column or line
            // that keeps the cells: it takes whole ones, towards zero.
            let least = |value: f32, cell: u32| value < cell as f32 + 1.0;
            let most = |value: f32, cell: u32| value >= cell as f32 - 1.0 && value < FAR;
            let [left, top, right, bottom] = {
                let from = _mm_setr_ps(x, y, x, y);
                let at = _mm_sub_ps(_mm_load_ps(shape as *const f32), from);
                std::mem::transmute::<__m128, [f32; 4]>(_mm_mul_ps(at, _mm_set1_ps(scale)))
            };
            if !(least(left, self.left) && least(top, self.top) && most(right, self.right) && most(bottom, self.bottom)) {
                return false;
            }
            let count = |[from, to]: [usize; 2]| {
                read::<i32>(shape + from + SPANNED).wrapping_add(read::<i32>(shape + to + SPANNED))
            };
            let mut first = top;
            if count(COLUMN_SPANS) > 0 && count(LINE_SPANS) > 0 {
                let spans = |[from, to]: [usize; 2], start: f32| {
                    let (least, _) = span(grid, shape + from, start, scale);
                    let (_, most) = span(grid, shape + to, start, scale);
                    (least, most)
                };
                let (left, right) = spans(COLUMN_SPANS, x);
                let (top, bottom) = spans(LINE_SPANS, y);
                if !(least(left, self.left)
                    && least(top, self.top)
                    && most(right, self.right)
                    && most(bottom, self.bottom))
                {
                    return false;
                }
                first = first.max(top);
            }
            !beyond(grid, shape, self, first)
        }
    }
}

/// The box around the cells of `grid` that `shape` covers, where that is all
/// of the filled ones.
#[target_feature(enable = "avx2,fma,bmi1,bmi2,lzcnt")]
unsafe fn bounds(grid: usize, shape: usize) -> Option<[__m128; 2]> {
    unsafe {
        let Some(cells) = Cells::of(grid)? else {
            return Some([_mm_set1_ps(f32::MAX), _mm_set1_ps(f32::MIN)]);
        };
        if !cells.within(grid, shape) {
            return None;
        }
        let corner = |x: u32, y: u32, z: f32| {
            let at = _mm_setr_ps(x as f32, y as f32, z, x as f32);
            _mm_fmadd_ps(at, read(grid + CELL), read(grid + ORIGIN))
        };
        Some([corner(cells.left, cells.top, 0.0), corner(cells.right, cells.bottom, 1.0)])
    }
}

/// Whether the sphere `around` holds every cell of `grid` and one is filled;
/// false also when that is not sure.
///
/// Along each border of lines the title marks the cells the circle spans,
/// from square roots that are off by less than a thousandth. With two cells
/// and a hundredth of the radius to spare at the grid's farthest corner,
/// every cell of every line is marked.
#[target_feature(enable = "avx2,fma,bmi1")]
unsafe fn holds(grid: usize, around: *const __m128) -> bool {
    unsafe {
        let around = around.read();
        let origin = read::<__m128>(grid + ORIGIN);
        let scale = _mm_set1_ps(read(grid + SCALE));
        let (columns, lines) = (read::<i8>(grid + COLUMNS), read::<i8>(grid + LINES));
        let count = _mm_setr_ps(f32::from(columns), f32::from(lines), 0.0, 0.0);
        let plain = |value: __m128| _mm_andnot_ps(_mm_set1_ps(-0.0), value);
        // Column, line, height above the grid's floor, radius: in cells.
        let at = _mm_mul_ps(_mm_sub_ps(around, origin), scale);
        let far = _mm_max_ps(plain(at), plain(_mm_sub_ps(count, at)));
        let far = _mm_add_ps(far, _mm_set1_ps(2.0));
        let radius = _mm_cvtss_f32(_mm_permute_ps::<0xff>(at));
        // Above the grid's top or below its floor the title shortens the
        // radius.
        let top = _mm_mul_ss(_mm_sub_ss(_mm_load_ss((grid + TOP) as *const f32), _mm_movehl_ps(around, around)), scale);
        let (over, height) = (_mm_cvtss_f32(top), _mm_cvtss_f32(_mm_movehl_ps(at, at)));
        let away = 0.0f32.max(-over).max(-height);
        let far = _mm_cvtss_f32(_mm_dp_ps::<0x31>(far, far));
        if !(away.mul_add(away, far) <= radius * radius * 0.99 && radius > 0.0 && radius < FAR)
            || read::<f32>(grid + ORIGIN + 12) != 0.0
        {
            return false;
        }
        let width = u32::from(read::<u8>(grid + WIDTH));
        if !matches!(width, 0x10 | 0x20 | 0x40) {
            return false;
        }
        for i in 0..WORDS {
            let word = read::<u64>(grid + i * 8);
            if word != 0 {
                let at = i as u32 * 64 + word.trailing_zeros();
                return ((at & (width - 1)) as i32) < i32::from(columns)
                    && ((at >> width.trailing_zeros()) as i32) < i32::from(lines);
            }
        }
        false
    }
}

const CODE: [Code; 5] = [
    Code(BOUNDS, 0x4ef_e183, "fffc4ecca06b13ccbb36b9834d6d332f441bc1a2766ec6619b24012ca0640100"),
    Code(0x4ef_e190, 0x4ef_ef30, "3cd79697a8e7ab7633b3d34c54b385e8572b6167887e6f3d2c449c996728bb29"),
    Code(0x4ef_ef30, 0x4ef_fcd9, "21e2e6068608d9471b66cf175ca1d18c339b91fd51b03927df5d6159fb564e63"),
    Code(0x4ef_fce0, 0x4f0_0b30, "4c4b2ca254a67aca7476c0136e2b2a5b4cd32c253373fca569fabcc648fbf378"),
    Code(TOUCHED, 0x4e9_ae8e, "30703959540dfe5d113ba2b4e05ea45cc3c2bfbb01e7c033ed409b4298930f42"),
];
const BOUNDS: usize = 0x4ef_de00;
const TOUCHED: usize = 0x4e9_a620;
/// `push rbp; push rsi; push rdi; push rbx; sub rsp, 0xb8`.
const BOUNDS_ENTRY: [u8; 11] = [0x55, 0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0xb8, 0x00, 0x00, 0x00];
/// `sub rsp, 0x48; vmovaps [rsp + 0x30], xmm6`.
const TOUCHED_ENTRY: [u8; 10] = [0x48, 0x83, 0xec, 0x48, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x30];
static BOUNDS_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static TOUCHED_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

unsafe extern "win64" fn bounds_hook(grid: usize, out: *mut [__m128; 2], shape: usize) {
    unsafe {
        if ITEM.on() {
            let found = bounds(grid, shape);
            BOUNDS_SHARE.add(found.is_some());
            if let Some(found) = found {
                if BOUNDS_CHECK.due() {
                    check_bounds(grid, shape, found);
                }
                return out.write(found);
            }
        }
        title::<Bounds>(&BOUNDS_ORIGINAL)(grid, out, shape)
    }
}

unsafe extern "win64" fn touched_hook(grid: usize, around: *const __m128) -> bool {
    unsafe {
        if ITEM.on() && holds(grid, around) {
            if TOUCHED_CHECK.due() {
                check_touched(grid, around, true);
            }
            return true;
        }
        title::<Touched>(&TOUCHED_ORIGINAL)(grid, around)
    }
}

fn bits(found: &[__m128; 2]) -> [u32; 8] {
    // SAFETY: as many bits, of numbers.
    unsafe { std::mem::transmute::<[__m128; 2], [u32; 8]>(*found) }
}

#[cold]
unsafe fn check_bounds(grid: usize, shape: usize, found: [__m128; 2]) {
    unsafe {
        let mut theirs = [_mm_setzero_ps(); 2];
        title::<Bounds>(&BOUNDS_ORIGINAL)(grid, &mut theirs, shape);
        checked(&BOUNDS_CHECK, bits(&found) == bits(&theirs), || {
            format!("(first: ours {found:?}, the title's {theirs:?}; {})", said(grid, shape, 0x2b0))
        });
    }
}

#[cold]
unsafe fn check_touched(grid: usize, around: *const __m128, found: bool) {
    unsafe {
        let theirs = title::<Touched>(&TOUCHED_ORIGINAL)(grid, around);
        checked(&TOUCHED_CHECK, found == theirs, || {
            format!("(first: ours {found}, the title's {theirs}; {})", said(grid, around as usize, 0x10))
        });
    }
}

/// A grid and what it was asked with, whole, to try again outside the game.
unsafe fn said(grid: usize, with: usize, len: usize) -> String {
    unsafe {
        let words = |at: usize, len: usize| {
            let words = std::slice::from_raw_parts(at as *const u32, len / 4);
            words.iter().map(|w| format!("{w:x}")).collect::<Vec<_>>().join(" ")
        };
        format!("grid {}; asked {}", words(grid, 0xb0), words(with, len))
    }
}

/// # Safety
/// `base` is where the original image is mapped, and no title code runs.
pub(in super::super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    // SAFETY: by contract; the functions were compared.
    unsafe {
        same(base, &CODE)?;
        over(base, TOUCHED, &TOUCHED_ENTRY, touched_hook as *const () as usize, &TOUCHED_ORIGINAL)?;
        over(base, BOUNDS, &BOUNDS_ENTRY, bounds_hook as *const () as usize, &BOUNDS_ORIGINAL)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::super::retail::{Aligned, Random, time};
    use super::super::bench::{self, Tls, between, frustum, one_of};
    use super::*;

    /// The title's functions that make a shape: from points once around, and
    /// from the corners of a frustum, with its reach by height.
    const FROM_POINTS: usize = 0x4f3_2b50;
    const FROM_CORNERS: usize = 0x267_b860;
    const COLUMN_REACH: usize = 0x267_c450;
    const LINE_REACH: usize = 0x267_d1a0;
    type Make = unsafe extern "win64" fn(*mut u32, *const f32);
    type Reach = unsafe extern "win64" fn(*mut u32, *const f32) -> bool;

    fn at<F: Copy>(image: usize, rva: usize) -> F {
        // SAFETY: the function's type, by the caller.
        unsafe { std::mem::transmute_copy(&(image + rva)) }
    }

    /// Points for the title: sixteen numbers and their count behind.
    fn points(from: &[[f32; 4]]) -> Aligned<f32> {
        let mut list = [0f32; 0x90 / 4];
        for (i, point) in from.iter().enumerate() {
            list[i * 4..i * 4 + 4].copy_from_slice(point);
        }
        list[0x20] = f32::from_bits(from.len() as u32);
        Aligned::new(list)
    }

    /// Those of `from` around all of them, seen from above, once around.
    fn hull(from: &[[f32; 4]]) -> Vec<[f32; 4]> {
        let mut sorted = from.to_vec();
        sorted.sort_by(|a, b| (a[0], a[1]).partial_cmp(&(b[0], b[1])).unwrap());
        let half = |points: &[[f32; 4]]| {
            let mut out: Vec<[f32; 4]> = Vec::new();
            for p in points {
                while let [.., a, b] = out[..] {
                    let cross = f64::from(b[0] - a[0]) * f64::from(p[1] - a[1]) - f64::from(b[1] - a[1]) * f64::from(p[0] - a[0]);
                    if cross > 0.0 { break }
                    out.pop();
                }
                out.push(*p);
            }
            out.pop();
            out
        };
        let mut around = half(&sorted);
        sorted.reverse();
        around.extend(half(&sorted));
        around
    }

    /// A shape as the title makes them, and points on its rim.
    pub(in super::super) fn shape(random: &mut Random, image: usize) -> (Aligned<u32>, Vec<[f32; 4]>) {
        loop {
            let mut shape = Aligned::new([0u32; 0x2b0 / 4]);
            let corners = frustum(random);
            let mut rim = hull(&corners);
            if random.below(2) == 0 {
                let list = points(&corners);
                // SAFETY: a shape and eight points of the test's.
                unsafe {
                    // A copy, as the title gives it: it flattens the points.
                    at::<Make>(image, FROM_CORNERS)(shape.as_mut_ptr(), list.clone().as_ptr());
                    if !(at::<Reach>(image, COLUMN_REACH)(shape.as_mut_ptr(), list.as_ptr())
                        && at::<Reach>(image, LINE_REACH)(shape.as_mut_ptr(), list.as_ptr()))
                    {
                        for count in [0x180, 0x1e0, 0x240, 0x2a0] {
                            shape[count / 4] = 0;
                        }
                    }
                }
            } else {
                if random.below(2) == 0 {
                    // Any points, some of them close together or in a line.
                    let (size, count) = (one_of(random, &[3.0, 40.0, 900.0]), 3 + random.below(4));
                    let from = corners[0];
                    let mut some: Vec<[f32; 4]> = Vec::new();
                    for _ in 0..count {
                        let near = some.last().copied().unwrap_or(from);
                        let size = if random.below(4) == 0 { one_of(random, &[0.001, 0.01, 0.2]) } else { size };
                        let point = [near[0] + between(random, -size, size), near[1] + between(random, -size, size), 0.0, 0.0];
                        some.push(if random.below(8) == 0 { [point[0], near[1], 0.0, 0.0] } else { point });
                    }
                    rim = hull(&some);
                }
                if rim.len() < 3 || rim.len() > 7 {
                    continue;
                }
                let list = points(&rim);
                // SAFETY: as above.
                unsafe { at::<Make>(image, FROM_POINTS)(shape.as_mut_ptr(), list.as_ptr()) };
            }
            // More edges to a side than there is room for: not the title's.
            if (1..=4).contains(&shape[LEFTS / 4]) && (1..=4).contains(&shape[RIGHTS / 4]) {
                return (shape, rim);
            }
        }
    }

    /// A grid near `around`, some of its cells filled.
    pub(in super::super) fn grid(random: &mut Random, around: [f32; 3]) -> Aligned<u32> {
        let mut grid = Aligned::new([0u32; 0xb0 / 4]);
        let width = one_of(random, &[0x10usize, 0x20, 0x40]);
        let cell = one_of(random, &[0.1f32, 0.25, 0.5, 1.0, 1.7, 4.0, 16.0]);
        let (most_columns, most_lines) = (width, (1024 / width).min(64));
        let (columns, lines) = (1 + random.below(most_columns), 1 + random.below(most_lines));
        let tall = between(random, 0.2, 60.0);
        let origin = [
            around[0] - cell * between(random, -2.0, columns as f32 + 2.0),
            around[1] - cell * between(random, -2.0, lines as f32 + 2.0),
            around[2] - between(random, -0.1, 1.1) * tall,
        ];
        // Filled in a part of it; now and then outside of it.
        let (c, l) = if random.below(30) == 0 { (width, 1024 / width) } else { (columns, lines) };
        let (from_c, from_l) = (random.below(c), random.below(l));
        let (span_c, span_l) = (1 + random.below(c - from_c), 1 + random.below(l - from_l));
        for _ in 0..random.below(3) * random.below(40) + random.below(3) {
            let bit = (from_l + random.below(span_l)) * width + from_c + random.below(span_c);
            grid[bit / 32] |= 1 << (bit % 32);
        }
        for (i, value) in [origin[0], origin[1], origin[2], 0.0, cell, cell, tall, cell].into_iter().enumerate() {
            grid[ORIGIN / 4 + i] = value.to_bits();
        }
        grid[COLUMNS / 4] = (columns | lines << 8 | width << 16) as u32;
        grid[SCALE / 4] = (1.0 / cell).to_bits();
        grid[TOP / 4] = (origin[2] + tall).to_bits();
        grid
    }

    /// A shape and grids at its rim, inside it and outside of it.
    fn cases(seed: u64, shapes: usize, mut run: impl FnMut(usize, &Aligned<u32>, &Aligned<u32>)) {
        let (image, _tls) = (bench::title(), Tls::new());
        let mut random = Random(seed);
        for _ in 0..shapes {
            let (shape, rim) = shape(&mut random, image);
            for _ in 0..16 {
                let (a, b) = (random.below(rim.len()), random.below(rim.len()));
                let (a, b) = (rim[a], if random.below(2) == 0 { rim[b] } else { rim[(a + 1) % rim.len()] });
                let along = between(&mut random, 0.0, 1.0);
                let around = std::array::from_fn(|i| a[i] + (b[i] - a[i]) * along);
                run(image, &shape, &grid(&mut random, around));
            }
        }
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn the_box_is_the_titles() {
        // SAFETY: the test's copy of the image.
        unsafe { same(bench::title(), &CODE) }.unwrap();
        let (mut empty, mut whole, mut cut, mut missed) = (0, 0, 0, 0);
        cases(0x4ef_de00, 60_000, |image, shape, grid| {
            let (grid, shape) = (grid.as_ptr() as usize, shape.as_ptr() as usize);
            let mut theirs = Aligned::new([7f32; 8]);
            // SAFETY: the grid and the shape above.
            let ours = unsafe {
                at::<Bounds>(image, BOUNDS)(grid, theirs.as_mut_ptr().cast(), shape);
                bounds(grid, shape)
            };
            // SAFETY: eight numbers from an aligned place.
            let theirs = unsafe { theirs.as_ptr().cast::<[__m128; 2]>().read() };
            let none = bits(&theirs)[0] == f32::MAX.to_bits();
            match ours {
                Some(found) => {
                    // SAFETY: as above.
                    assert_eq!(bits(&found), bits(&theirs), "{found:?} {theirs:?} {}", unsafe { said(grid, shape, 0x2b0) });
                    if none { empty += 1 } else { whole += 1 }
                }
                None => {
                    // What ours would have said, had it been sure.
                    // SAFETY: as above.
                    let cells = unsafe { Cells::of(grid) }.flatten();
                    let same = cells.is_some_and(|c| {
                        let theirs = bits(&theirs).map(f32::from_bits);
                        let number = |i: usize| unsafe { read::<f32>(grid + ORIGIN + i * 4) };
                        theirs[0] == (c.left as f32).mul_add(number(4), number(0))
                            && theirs[5] == (c.bottom as f32).mul_add(number(4), number(1))
                    });
                    if same { missed += 1 } else { cut += 1 }
                }
            }
        });
        println!("empty {empty}, whole {whole}, cut {cut}, whole but left to the title {missed}");
        assert!(empty > 10_000 && whole > 100_000 && cut > 100_000, "{empty} {whole} {cut}");
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn a_sphere_that_holds_the_grid_touches_it() {
        let image = bench::title();
        // SAFETY: the test's copy of the image.
        unsafe { same(image, &CODE) }.unwrap();
        let mut random = Random(0x4e9_a620);
        let mut counts = [0; 3];
        for case in 0..1_000_000 {
            let far_out = one_of(&mut random, &[1.0, 100.0, 9000.0]);
            let around = [0; 3].map(|_| between(&mut random, -far_out, far_out));
            let grid = grid(&mut random, around);
            let number = |i: usize| f32::from_bits(grid[ORIGIN / 4 + i]);
            let ([columns, lines, ..], cell) = (grid[COLUMNS / 4].to_le_bytes(), number(4));
            let size = f32::from(columns.max(lines)) * cell;
            let away = one_of(&mut random, &[0.6, 1.0, 5.0, 100.0]) * size;
            let center: [f32; 3] = std::array::from_fn(|i| around[i] + between(&mut random, -away, away));
            // As far as the farthest corner, about.
            let far = |i: usize, size: f32| (center[i] - number(i)).abs().max((number(i) + size - center[i]).abs());
            let reach = far(0, f32::from(columns) * cell).hypot(far(1, f32::from(lines) * cell)).hypot(far(2, number(6)));
            let radius = match random.below(8) {
                0 => one_of(&mut random, &[0.0, -1.0, 1e9, 1e30, f32::MAX]),
                1 => reach * between(&mut random, 0.0, 9.0),
                _ => reach * between(&mut random, 0.97, 1.1),
            };
            let sphere = Aligned::new([center[0], center[1], center[2], radius]);
            let (grid, sphere) = (grid.as_ptr() as usize, sphere.as_ptr().cast());
            // SAFETY: the grid and the sphere above.
            let (theirs, ours) = unsafe { (at::<Touched>(image, TOUCHED)(grid, sphere), holds(grid, sphere)) };
            // SAFETY: as above.
            assert!(theirs || !ours, "case {case}: {}", unsafe { said(grid, sphere as usize, 16) });
            counts[usize::from(theirs) + usize::from(ours)] += 1;
        }
        println!("not touched {}, touched {}, of them known at once {}", counts[0], counts[1] + counts[2], counts[2]);
        assert!(counts.iter().all(|&n| n > 50_000), "{counts:?}");
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn the_checks_tell_a_wrong_answer() {
        bench::switch_on();
        let image = bench::map();
        // SAFETY: this test's own copy of the image.
        unsafe { install(image, 0) }.unwrap();
        let mut told = Vec::new();
        cases(7, 400, |_, shape, grid| {
            let (grid, shape) = (grid.as_ptr() as usize, shape.as_ptr() as usize);
            // SAFETY: the title's functions with the hooks placed, and as they
            // were in the other copy.
            unsafe {
                let (mut hooked, mut theirs) = ([_mm_setzero_ps(); 2], [_mm_setzero_ps(); 2]);
                at::<Bounds>(image, BOUNDS)(grid, &mut hooked, shape);
                at::<Bounds>(bench::title(), BOUNDS)(grid, &mut theirs, shape);
                assert_eq!(bits(&hooked), bits(&theirs));
                let around = Aligned::new([read::<f32>(grid + ORIGIN), read(grid + ORIGIN + 4), read(grid + TOP), 1e4]);
                let around = around.as_ptr().cast();
                assert_eq!(at::<Touched>(image, TOUCHED)(grid, around), at::<Touched>(bench::title(), TOUCHED)(grid, around));
                told.extend(bench::told());
                // The least a wrong answer can be off by.
                let mut wrong = theirs;
                let lane = (&raw mut wrong).cast::<u32>().add(grid / 32 % 8);
                lane.write(lane.read() ^ 1);
                check_bounds(grid, shape, theirs);
                check_bounds(grid, shape, wrong);
                let touched = at::<Touched>(bench::title(), TOUCHED)(grid, around);
                check_touched(grid, around, touched);
                check_touched(grid, around, !touched);
                assert_eq!(bench::told(), [true, false, true, false]);
            }
        });
        assert!(told.len() > 400 && told.iter().all(|&same| same), "{}", told.len());
    }

    #[test]
    #[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn times() {
        let mut sure = Vec::new();
        let mut others = Vec::new();
        cases(3, 200, |_, shape, grid| {
            // SAFETY: the grid and the shape above.
            match unsafe { bounds(grid.as_ptr() as usize, shape.as_ptr() as usize) } {
                Some(_) => sure.push((grid.clone(), shape.clone())),
                None => others.push((grid.clone(), shape.clone())),
            }
        });
        let (image, _tls) = (bench::title(), Tls::new());
        for (what, cases) in [("whole", &sure[..400]), ("cut", &others[..400])] {
            // SAFETY: the processor has it.
            let mut out = [unsafe { _mm_setzero_ps() }; 2];
            // SAFETY: as above.
            let theirs = time(|| for (grid, shape) in cases {
                unsafe { at::<Bounds>(image, BOUNDS)(grid.as_ptr() as usize, &mut out, shape.as_ptr() as usize) }
            });
            // SAFETY: as above.
            let ours = time(|| for (grid, shape) in cases {
                _ = std::hint::black_box(unsafe { bounds(grid.as_ptr() as usize, shape.as_ptr() as usize) });
            });
            let n = cases.len() as f64;
            println!("grid bounds, {what}: title {:.1} ns, ours {:.1} ns", theirs / n, ours / n);
        }
        for (what, radius) in [("held", 2000.0), ("not held", 3.0)] {
            let around: Vec<_> = sure[..400].iter().map(|(grid, _)| {
                let number = |i: usize| f32::from_bits(grid[ORIGIN / 4 + i]);
                Aligned::new([number(0) + 1.0, number(1) + 1.0, number(2), radius])
            }).collect();
            let theirs = time(|| for ((grid, _), around) in sure.iter().zip(&around) {
                // SAFETY: as above.
                _ = std::hint::black_box(unsafe { at::<Touched>(image, TOUCHED)(grid.as_ptr() as usize, around.as_ptr().cast()) });
            });
            let ours = time(|| for ((grid, _), around) in sure.iter().zip(&around) {
                // SAFETY: as above.
                _ = std::hint::black_box(unsafe { holds(grid.as_ptr() as usize, around.as_ptr().cast()) });
            });
            println!("grid touched, {what}: title {:.1} ns, ours {:.1} ns", theirs / 400.0, ours / 400.0);
        }
    }
}
