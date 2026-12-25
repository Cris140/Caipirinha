//! `boxes`: whether a box is behind the occluders (0x4834f00, and 0x4835f10
//! which finds the corners of a box along the axes).
//!
//! The occluders are a picture of 64 by 36 cells of four samples, each one
//! over the distance to what hides there. The title takes the outline of the
//! box as the eye sees it, four or six corners by where the eye is, puts it
//! in the picture, cut at its borders if it leaves it, and asks whether any
//! sample the outline covers is farther than the nearest of its corners:
//! first at the corners, then, for an outline that fills most of the
//! rectangle around it, over the rectangle, else along its edges.
//!
//! Ours does the same steps on eight corners at a time and, on a line of
//! cells where no sample is far enough, does not look at the edges.
//!
//! Every number is computed as in the title's code, the same way and in the
//! same order, and so is the number it answers with: 0 behind, 1 or the
//! largest there is in sight, by how that was found.
//!
//! Adapted from GPL-3.0 code of another project. Its shortcuts for
//! boxes across the border, right but for a hundred-thousandth, and its
//! second picture of the nearest samples are left out.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's pictures and corners throughout, at the offsets its code reads

use std::arch::x86_64::*;
use std::mem::MaybeUninit;
use std::sync::atomic::AtomicUsize;

use caipi_gpu::title_tasks::Check;

use super::{Code, Item, checked, over, same, title};

static ITEM: Item = Item::new("boxes");
static CHECK: Check = Check::new("boxes", 256);

/// The picture: cells a line, lines, and the bytes of a line.
const WIDE: i32 = 64;
const TALL: i32 = 36;
const ROW: usize = 0x400;
/// The most points an outline can have after the cuts; the title leaves the
/// rest out.
const MOST: usize = 12;
/// The least the title takes a side of a box to be.
const THIN: f32 = 0.001;

type Hidden = unsafe extern "win64" fn(
    *mut __m128,
    *const __m128,
    *const __m128,
    f32,
    *const __m128,
    *const __m128,
    u16,
    *const __m128,
    *const __m128,
    *const __m128,
);
type Boxed = unsafe extern "win64" fn(
    *mut __m128,
    bool,
    *const __m128,
    *const __m128,
    f32,
    *const __m128,
    *const __m128,
    *const __m128,
    *const __m128,
    *const __m128,
    *const __m128,
    *const __m128,
);

/// How the title answers.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Answer {
    Behind,
    /// Found at the picture's border, too near, or at a corner.
    Seen,
    /// Found between the corners, or nothing is left of the outline.
    Through,
}

/// What the eye sees of a box from one of the 27 places around it.
#[derive(Clone, Copy)]
struct Shape {
    /// The corners of the outline, in turn; what is not one repeats the
    /// first, and the last is the nearest.
    order: [u8; 8],
    count: u8,
    faces: u8,
    /// The corners of each face, by their place in `order`.
    quads: [[u8; 4]; 3],
    /// For each of `order`, whether it is the high end of each axis.
    high: [[u32; 8]; 3],
}

const NEAREST: usize = 7;
const NO_SHAPE: Shape =
    Shape { order: [0; 8], count: 0, faces: 0, quads: [[0; 4]; 3], high: [[0; 8]; 3] };

/// The corners of the six faces of a box. Its corners go around the bottom,
/// then around the top.
const FACES: [[u8; 4]; 6] = [[0, 1, 2, 3], [1, 5, 6, 2], [3, 2, 6, 7], [4, 0, 3, 7], [7, 6, 5, 4], [4, 5, 1, 0]];

/// The outline from each place, as the title has them (0x6680960): how many
/// corners, which, how many faces, which, the nearest corner.
type Outline = (u8, [u8; 6], u8, [u8; 3], u8);
const OUTLINES: [(usize, Outline); 26] = [
    (1, (4, [0, 4, 7, 3, 0, 0], 1, [3, 0, 0], 0)),
    (2, (4, [1, 2, 6, 5, 0, 0], 1, [1, 0, 0], 1)),
    (4, (4, [0, 1, 5, 4, 0, 0], 1, [5, 0, 0], 0)),
    (5, (6, [0, 1, 5, 4, 7, 3], 2, [5, 3, 0], 0)),
    (6, (6, [0, 1, 2, 6, 5, 4], 2, [5, 1, 0], 0)),
    (8, (4, [2, 3, 7, 6, 0, 0], 1, [2, 0, 0], 2)),
    (9, (6, [4, 7, 6, 2, 3, 0], 2, [2, 3, 0], 4)),
    (10, (6, [2, 3, 7, 6, 5, 1], 2, [2, 1, 0], 2)),
    (16, (4, [0, 3, 2, 1, 0, 0], 1, [0, 0, 0], 0)),
    (17, (6, [0, 4, 7, 3, 2, 1], 2, [0, 3, 0], 0)),
    (18, (6, [0, 3, 2, 6, 5, 1], 2, [0, 1, 0], 0)),
    (20, (6, [0, 3, 2, 1, 5, 4], 2, [0, 5, 0], 0)),
    (21, (6, [2, 1, 5, 4, 7, 3], 3, [0, 5, 3], 0)),
    (22, (6, [0, 3, 2, 6, 5, 4], 3, [0, 5, 1], 1)),
    (24, (6, [0, 3, 7, 6, 2, 1], 2, [0, 2, 0], 0)),
    (25, (6, [0, 4, 7, 6, 2, 1], 3, [0, 2, 3], 3)),
    (26, (6, [0, 3, 7, 6, 5, 1], 3, [0, 2, 1], 2)),
    (32, (4, [4, 5, 6, 7, 0, 0], 1, [4, 0, 0], 4)),
    (33, (6, [4, 5, 6, 7, 3, 0], 2, [4, 3, 0], 4)),
    (34, (6, [1, 2, 6, 7, 4, 5], 2, [4, 1, 0], 1)),
    (36, (6, [0, 1, 5, 6, 7, 4], 2, [4, 5, 0], 0)),
    (37, (6, [0, 1, 5, 6, 7, 3], 3, [4, 5, 3], 4)),
    (38, (6, [0, 1, 2, 6, 7, 4], 3, [4, 5, 1], 5)),
    (40, (6, [2, 3, 7, 4, 5, 6], 2, [4, 2, 0], 2)),
    (41, (6, [0, 4, 5, 6, 2, 3], 3, [4, 2, 3], 7)),
    (42, (6, [1, 2, 3, 7, 4, 5], 3, [4, 2, 1], 6)),
];
const KINDS: usize = 43;
/// Where the title has them, and [`FACES`] (0x6680c40): compared at the
/// install.
const TABLES: usize = 0x668_0960;

static SHAPES: [Shape; KINDS] = {
    let mut shapes = [NO_SHAPE; KINDS];
    let mut i = 0;
    while i < OUTLINES.len() {
        let (kind, outline) = OUTLINES[i];
        shapes[kind] = shape(outline);
        i += 1;
    }
    shapes
};

const fn shape((count, corners, faces, sides, nearest): Outline) -> Shape {
    let mut shape = Shape { count, faces, ..NO_SHAPE };
    let mut i = 0;
    while i < 8 {
        shape.order[i] = if i == NEAREST {
            nearest
        } else if i < count as usize {
            corners[i]
        } else {
            corners[0]
        };
        // The corners go around, so each end of the first two axes is at two
        // of them in turn.
        let corner = shape.order[i];
        let ends = [matches!(corner & 3, 1 | 2), matches!(corner & 3, 2 | 3), corner >= 4];
        let mut axis = 0;
        while axis < 3 {
            shape.high[axis][i] = if ends[axis] { !0 } else { 0 };
            axis += 1;
        }
        i += 1;
    }
    let mut face = 0;
    while face < faces as usize {
        let mut at = 0;
        while at < 4 {
            let corner = FACES[sides[face] as usize][at];
            let mut lane = 0;
            while lane < NEAREST && shape.order[lane] != corner {
                lane += 1;
            }
            shape.quads[face][at] = lane as u8;
            at += 1;
        }
        face += 1;
    }
    shape
}

/// The scene a box is asked about in.
struct Sight {
    matrix: *const f32,
    /// What takes a depth to a distance; what is taken off it before it is
    /// compared.
    scale: __m128,
    shift: *const __m128,
    near: f32,
    depths: *const __m128,
    /// The part of the picture that has occluders, and the distance under
    /// which nothing hides.
    frame: *const __m128,
    least: *const __m128,
}

/// The points of an outline in the picture, eight at a time.
struct Points {
    x: [__m256; 2],
    y: [__m256; 2],
    count: usize,
    low: __m128,
    high: __m128,
}

/// The points of an outline before the division, and of each the borders it
/// lies beyond.
struct Ring {
    points: [MaybeUninit<__m128>; MOST],
    past: [u8; MOST],
    any: u8,
    /// Whether one is not a number.
    odd: bool,
    count: usize,
}

/// The borders, by the bit of each.
const LEFT: u8 = 1;
const RIGHT: u8 = 2;
const TOP: u8 = 4;
const BOTTOM: u8 = 8;
const NEAR: u8 = 16;
const ANY: u8 = LEFT | RIGHT | TOP | BOTTOM | NEAR;

#[inline(always)]
fn all(value: f32) -> __m256 {
    unsafe { _mm256_set1_ps(value) }
}

/// One over each, as the title has it from the processor's estimate and one
/// step.
#[inline(always)]
fn inverse(value: __m128) -> __m128 {
    unsafe {
        let near = _mm_rcp_ps(value);
        _mm_fnmadd_ps(_mm_fmsub_ps(near, value, _mm_set1_ps(1.0)), near, near)
    }
}

/// The same with another step.
#[inline(always)]
fn inverses(value: __m256) -> __m256 {
    unsafe {
        let near = _mm256_rcp_ps(value);
        let near = _mm256_fnmadd_ps(_mm256_fmsub_ps(near, value, all(1.0)), near, near);
        _mm256_fnmadd_ps(_mm256_fmsub_ps(value, near, all(1.0)), near, near)
    }
}

#[inline(always)]
fn absolute(value: __m256) -> __m256 {
    unsafe { _mm256_andnot_ps(all(-0.0), value) }
}

#[inline(always)]
fn below(a: __m128, b: __m128) -> i32 {
    unsafe { _mm_movemask_ps(_mm_cmp_ps::<_CMP_LT_OS>(a, b)) }
}

#[inline(always)]
fn chop(value: __m128) -> __m128 {
    unsafe { _mm_round_ps::<{ _MM_FROUND_TO_ZERO | _MM_FROUND_NO_EXC }>(value) }
}

#[inline(always)]
fn both(value: __m128) -> __m256 {
    unsafe { _mm256_set_m128(value, value) }
}

#[inline(always)]
fn least(value: __m256) -> __m128 {
    unsafe {
        let value = _mm_min_ps(_mm256_castps256_ps128(value), _mm256_extractf128_ps::<1>(value));
        let value = _mm_min_ps(value, _mm_permute_ps::<0x4e>(value));
        _mm_min_ps(value, _mm_permute_ps::<0xb1>(value))
    }
}

#[inline(always)]
fn most(value: __m256) -> __m128 {
    unsafe {
        let value = _mm_max_ps(_mm256_castps256_ps128(value), _mm256_extractf128_ps::<1>(value));
        let value = _mm_max_ps(value, _mm_permute_ps::<0x4e>(value));
        _mm_max_ps(value, _mm_permute_ps::<0xb1>(value))
    }
}

/// How far `point` is inside a border, in all lanes.
#[inline(always)]
fn inside<const BORDER: u8>(point: __m128, near: f32) -> __m128 {
    unsafe {
        let w = _mm_permute_ps::<0xff>(point);
        match BORDER {
            LEFT => _mm_permute_ps::<0x00>(point),
            TOP => _mm_permute_ps::<0x55>(point),
            RIGHT => _mm_fmsub_ps(w, _mm_set1_ps(WIDE as f32), _mm_permute_ps::<0x00>(point)),
            BOTTOM => _mm_fmsub_ps(w, _mm_set1_ps(TALL as f32), _mm_permute_ps::<0x55>(point)),
            _ => _mm_sub_ps(_mm_permute_ps::<0xaa>(point), _mm_set1_ps(near)),
        }
    }
}

/// The borders `point` lies beyond, by the signs of [`inside`].
#[inline(always)]
fn past(point: __m128, near: f32) -> u8 {
    unsafe {
        let w = _mm_permute_ps::<0xff>(point);
        let ends = _mm_fmsub_ps(w, _mm_setr_ps(WIDE as f32, TALL as f32, 0.0, 0.0), point);
        let front = _mm_sub_ps(_mm_permute_ps::<0xaa>(point), _mm_set1_ps(near));
        let sides = _mm_movemask_ps(_mm_unpacklo_ps(point, ends));
        (sides | (_mm_movemask_ps(front) & 1) << 4) as u8
    }
}

impl Ring {
    #[inline(always)]
    const fn empty() -> Ring {
        Ring { points: [MaybeUninit::uninit(); MOST], past: [0; MOST], any: 0, odd: false, count: 0 }
    }

    #[inline(always)]
    fn add(&mut self, point: __m128, past: u8) {
        if self.count < MOST {
            self.points[self.count].write(point);
            self.past[self.count] = past;
            self.any |= past;
            self.count += 1;
        }
    }

    #[inline(always)]
    fn point(&self, i: usize) -> __m128 {
        debug_assert!(i < self.count);
        // SAFETY: `add` wrote those under the count.
        unsafe { self.points[i].assume_init() }
    }

    /// Makes `ring` what of this lies inside a border, with a point where a
    /// side crosses it.
    #[target_feature(enable = "avx2,fma")]
    fn cut<const BORDER: u8>(&self, ring: &mut Ring, near: f32) {
        (ring.count, ring.any, ring.odd) = (0, 0, self.odd);
        let mut last = self.count - 1;
        for i in 0..self.count {
            let point = self.point(i);
            if (self.past[i] ^ self.past[last]) & BORDER != 0 {
                let before = self.point(last);
                let (left, away) = (inside::<BORDER>(before, near), inside::<BORDER>(point, near));
                let at = _mm_fnmadd_ps(point, left, _mm_mul_ps(away, before));
                let at = _mm_mul_ps(inverse(_mm_sub_ps(away, left)), at);
                // Between 0 and -0 the title divides by zero. What comes of
                // it is not a number, and by its sign beyond every border;
                // a compiler is free to turn that sign.
                let none = _mm_movemask_ps(_mm_cmpunord_ps(at, at)) != 0;
                ring.odd |= none;
                ring.add(at, if none { ANY } else { past(at, near) });
            }
            if self.past[i] & BORDER == 0 {
                ring.add(point, self.past[i]);
            }
            last = i;
        }
    }

    /// The least of `from` and the distances of the points.
    #[inline(always)]
    fn nearest(&self, scale: __m128, from: f32) -> f32 {
        unsafe {
            let mut depth = _mm_set_ss(from);
            for i in 0..self.count {
                depth = _mm_min_ss(depth, _mm_mul_ss(_mm_permute_ps::<0xaa>(self.point(i)), scale));
            }
            _mm_cvtss_f32(depth)
        }
    }
}

/// Cuts a ring at each of the borders, in turn, that is one of `codes`, with
/// the other ring for room; `None` if less than three points are left. With no
/// point beyond a border the cut would change nothing.
macro_rules! within {
    ($ring:expr, $room:expr, $codes:expr, $near:expr, [$($border:expr),*]) => {
        'cut: {
            let (mut ring, mut room): (&mut Ring, &mut Ring) = ($ring, $room);
            $(
                if $codes & ring.any & $border != 0 {
                    ring.cut::<{ $border }>(room, $near);
                    std::mem::swap(&mut ring, &mut room);
                    if ring.count < 3 {
                        break 'cut None;
                    }
                }
            )*
            Some(&*ring)
        }
    };
}

impl Points {
    /// Four or six points, and after them others of the same outline.
    #[inline(always)]
    fn of(x: __m256, y: __m256, count: usize) -> Points {
        unsafe {
            // The last lane is a corner, but not always of the outline.
            let (a, b) = (_mm256_blend_ps::<0x80>(x, _mm256_permute_ps::<0xa4>(x)), {
                _mm256_blend_ps::<0x80>(y, _mm256_permute_ps::<0xa4>(y))
            });
            let zero = _mm256_setzero_ps();
            Points {
                x: [x, zero],
                y: [y, zero],
                count,
                low: _mm_unpacklo_ps(least(a), least(b)),
                high: _mm_unpacklo_ps(most(a), most(b)),
            }
        }
    }

    #[target_feature(enable = "avx2,fma")]
    fn cast(ring: &Ring) -> Points {
        if ring.odd {
            return Points::cast_one_by_one(ring);
        }
        let one = _mm_set1_ps(1.0);
        let zero = _mm_setzero_ps();
        let (mut x, mut y) = ([zero; 4], [zero; 4]);
        let (mut low, mut high) = (_mm_set1_ps(f32::MAX), _mm_set1_ps(f32::MIN));
        for four in 0..ring.count.div_ceil(4) {
            // Behind the last the first again.
            let point = |i: usize| {
                let at = four * 4 + i;
                ring.point(if at < ring.count { at } else { 0 })
            };
            let (a, b, c, d) = (point(0), point(1), point(2), point(3));
            let (ab, cd) = (_mm_unpacklo_ps(a, b), _mm_unpacklo_ps(c, d));
            let (tops, ends) = (_mm_unpackhi_ps(a, b), _mm_unpackhi_ps(c, d));
            let w = _mm_shuffle_ps::<0xee>(tops, ends);
            let near = inverse(w);
            let near = _mm_fnmadd_ps(_mm_fmsub_ps(w, near, one), near, near);
            let xs = _mm_mul_ps(near, _mm_shuffle_ps::<0x44>(ab, cd));
            let ys = _mm_mul_ps(near, _mm_shuffle_ps::<0xee>(ab, cd));
            (x[four], y[four]) = (xs, ys);
            // The least and the most of x in the even lanes, of y in the odd.
            let ends = |a: __m128, b: __m128| (_mm_unpacklo_ps(a, b), _mm_unpackhi_ps(a, b));
            let (first, second) = ends(xs, ys);
            low = _mm_min_ps(low, _mm_min_ps(first, second));
            high = _mm_max_ps(high, _mm_max_ps(first, second));
        }
        let two = |v: [__m128; 4]| [_mm256_set_m128(v[1], v[0]), _mm256_set_m128(v[3], v[2])];
        Points {
            x: two(x),
            y: two(y),
            count: ring.count,
            low: _mm_min_ps(low, _mm_movehl_ps(low, low)),
            high: _mm_max_ps(high, _mm_movehl_ps(high, high)),
        }
    }

    /// The same as the title does it: after a point that is not a number the
    /// least and the most start anew.
    #[cold]
    #[target_feature(enable = "avx2,fma")]
    fn cast_one_by_one(ring: &Ring) -> Points {
        let one = _mm_set1_ps(1.0);
        let (mut x, mut y) = ([0f32; 16], [0f32; 16]);
        let (mut low, mut high) = (_mm_set1_ps(f32::MAX), _mm_set1_ps(f32::MIN));
        for i in 0..ring.count {
            let point = ring.point(i);
            let w = _mm_permute_ps::<0xff>(point);
            let near = inverse(w);
            let near = _mm_fnmadd_ps(_mm_fmsub_ps(w, near, one), near, near);
            let at = _mm_mul_ps(near, point);
            low = _mm_min_ps(low, at);
            high = _mm_max_ps(high, at);
            x[i] = _mm_cvtss_f32(at);
            y[i] = _mm_cvtss_f32(_mm_movehdup_ps(at));
        }
        // SAFETY: sixteen numbers each.
        let two = |from: &[f32; 16]| unsafe {
            [_mm256_loadu_ps(from.as_ptr()), _mm256_loadu_ps(from.as_ptr().add(8))]
        };
        Points { x: two(&x), y: two(&y), count: ring.count, low, high }
    }

    /// The points as numbers.
    #[inline(always)]
    fn numbers(&self) -> [[f32; 16]; 2] {
        // SAFETY: as many numbers.
        unsafe { std::mem::transmute::<[[__m256; 2]; 2], [[f32; 16]; 2]>([self.x, self.y]) }
    }

    /// Whether the outline is as good as the rectangle around it.
    #[inline(always)]
    fn boxed(&self, [x, y]: &[[f32; 16]; 2]) -> bool {
        unsafe {
            let last = self.count - 1;
            let mut area = (x[last] - x[0]) * (y[0] + y[last]);
            for i in 1..self.count {
                area = (x[i - 1] - x[i]).mul_add(y[i] + y[i - 1], area);
            }
            let size = _mm_sub_ps(self.high, self.low);
            let (wide, tall) = (_mm_cvtss_f32(size), _mm_cvtss_f32(_mm_movehdup_ps(size)));
            let area = area * -0.5;
            wide < 1.0 || area < 4.0 || wide.mul_add(tall, -area) < 3.0 || tall < 1.0
        }
    }

    /// The first six sides: for each three the differences between its ends,
    /// and where the line through them is zero.
    #[inline(always)]
    fn sides(&self, [x, y]: &[[f32; 16]; 2]) -> [[__m128; 3]; 2] {
        unsafe {
            let count = self.count;
            let turn = |i: usize| if i < count { i } else if i - count < count { i - count } else { 0 };
            let (d, e, f, g) = (turn(3), turn(4), turn(5), turn(6));
            let of = |a: usize, b: usize, c: usize, d: usize| {
                let xs = _mm_setr_ps(x[a], x[b], x[c], x[d]);
                let ys = _mm_setr_ps(y[a], y[b], y[c], y[d]);
                let dx = _mm_sub_ps(xs, _mm_permute_ps::<0x39>(xs));
                let dy = _mm_sub_ps(ys, _mm_permute_ps::<0x39>(ys));
                [dx, dy, _mm_fnmadd_ps(dx, ys, _mm_mul_ps(dy, xs))]
            };
            [of(0, 1, 2, d), of(d, e, f, g)]
        }
    }
}

/// A side of an outline over the samples of two cells: a sample is inside
/// where the number is under `limit`.
#[derive(Clone, Copy)]
struct Side {
    limit: __m256,
    from: __m256,
    /// From two cells to the next two, and from a line to the next.
    step: __m256,
    line: __m256,
}

impl Side {
    /// The sides in `sides` for the cell at `left`, `top`.
    #[inline(always)]
    fn of(sides: &[__m128; 3], left: __m128, top: __m128) -> [Side; 3] {
        unsafe {
            let [dx, dy, base] = *sides;
            let half = _mm_set1_ps(0.5);
            let turn = |value: __m128| _mm_xor_ps(value, _mm_set1_ps(-0.0));
            let base = _mm_fnmadd_ps(dy, left, _mm_fmadd_ps(top, dx, base));
            // To the sample of each cell that is farthest inside.
            let over = _mm_and_ps(_mm_cmp_ps::<_CMP_LT_OS>(dx, _mm_setzero_ps()), half);
            let down = _mm_and_ps(_mm_cmp_ps::<_CMP_NLT_US>(turn(dy), dy), half);
            let limit = _mm_add_ps(base, _mm_fnmsub_ps(dy, down, _mm_mul_ps(over, dx)));
            let twice = _mm_mul_ps(_mm_set1_ps(-2.0), dy);
            let of = |limit: __m128, dx: __m128, dy: __m128, step: __m128| {
                let rows = _mm_setr_ps(0.0, 0.0, 0.5, 0.5);
                let cells = _mm_setr_ps(0.0, 0.5, 0.0, 0.5);
                let slope = _mm_fnmadd_ps(dy, cells, _mm_mul_ps(rows, dx));
                Side {
                    limit: both(limit),
                    from: _mm256_set_m128(_mm_sub_ps(dy, slope), turn(slope)),
                    step: both(step),
                    line: both(dx),
                }
            };
            let x = |v: __m128| _mm_permute_ps::<0x00>(v);
            let y = |v: __m128| _mm_permute_ps::<0x55>(v);
            let z = |v: __m128| _mm_permute_ps::<0xaa>(v);
            [
                of(x(limit), x(dx), x(dy), x(twice)),
                of(y(limit), y(dx), y(dy), y(twice)),
                of(z(limit), z(dx), z(dy), z(twice)),
            ]
        }
    }
}

/// Whether a sample in the cell of any of `points` is farther than `away`.
#[inline(always)]
unsafe fn corners(points: &Points, depths: *const __m128, away: __m128) -> bool {
    unsafe {
        let mut first = 0;
        while first < points.count {
            let cell = |at: __m256, last: i32| {
                let at = _mm256_max_epi32(_mm256_cvttps_epi32(at), _mm256_setzero_si256());
                _mm256_min_epi32(at, _mm256_set1_epi32(last))
            };
            let (x, y) = (cell(points.x[first / 8], WIDE - 1), cell(points.y[first / 8], TALL - 1));
            let cells = _mm256_add_epi32(x, _mm256_slli_epi32::<6>(y));
            let cells = std::mem::transmute::<__m256i, [u32; 8]>(cells);
            let mut seen = 0;
            for &at in &cells[..(points.count - first).min(8)] {
                seen |= below(depths.add(at as usize).read(), away);
            }
            if seen != 0 {
                return true;
            }
            first += 8;
        }
        false
    }
}

/// Whether a sample of the rectangle around `points` is farther than `away`.
/// It reads up to a cell to the right and a line under what it asks for: both
/// are in the picture, whose sides are even as the first cell and line are.
#[target_feature(enable = "avx2,fma")]
unsafe fn rectangle(points: &Points, depths: *const __m128, away: __m128) -> bool {
    unsafe {
        let half = _mm_set1_ps(0.5);
        let zero = _mm_setzero_ps();
        let from = chop(_mm_mul_ps(points.low, half));
        let range = _mm_unpacklo_ps(_mm_add_ps(from, from), _mm_ceil_ps(points.high));
        let range = _mm_min_ps(_mm_max_ps(range, zero), _mm_setr_ps(64.0, 64.0, 36.0, 36.0));
        let [left, right, top, bottom] = std::mem::transmute::<__m128i, [i32; 4]>(_mm_cvttps_epi32(range));
        if right <= left || bottom <= top {
            return false;
        }
        let end = _mm_setr_ps(64.0, 36.0, 36.0, 36.0);
        let (two, edge) = (_mm_set1_ps(2.0), _mm_set1_ps(-0.25));
        let first = _mm_min_ps(_mm_max_ps(points.low, zero), end);
        let last = _mm_min_ps(_mm_max_ps(points.high, zero), end);
        let first = _mm_mul_ps(chop(_mm_fmadd_ps(first, two, edge)), half);
        let last = _mm_mul_ps(_mm_ceil_ps(_mm_fmsub_ps(last, two, edge)), half);
        let middle = _mm_mul_ps(_mm_add_ps(last, first), half);
        let reach = _mm_mul_ps(_mm_sub_ps(last, first), half);
        let columns = _mm256_setr_ps(0.0, 0.5, 0.0, 0.5, 1.0, 1.5, 1.0, 1.5);
        let start = _mm256_sub_ps(_mm256_add_ps(all(left as f32), columns), _mm256_broadcastss_ps(middle));
        let rows = _mm256_setr_ps(0.0, 0.0, 0.5, 0.5, 0.0, 0.0, 0.5, 0.5);
        let mut y =
            _mm256_sub_ps(_mm256_add_ps(all(top as f32), rows), _mm256_broadcastss_ps(_mm_movehdup_ps(middle)));
        let (wide, tall) = (_mm256_broadcastss_ps(reach), _mm256_broadcastss_ps(_mm_movehdup_ps(reach)));
        let away = both(away);
        let within = |at: __m256, reach: __m256| _mm256_cmp_ps::<_CMP_LE_OS>(absolute(at), reach);
        let mut row = depths.add((top * WIDE + left) as usize).cast::<f32>();
        let mut line = top;
        while line < bottom {
            let first = within(y, tall);
            let second = within(_mm256_add_ps(y, all(1.0)), tall);
            let mut seen = _mm256_setzero_ps();
            let mut x = start;
            for pair in 0..(right - left + 1) as usize / 2 {
                let from = row.add(pair * 8);
                let far = |depth: *const f32, line: __m256| {
                    let far = _mm256_cmp_ps::<_CMP_LT_OS>(_mm256_loadu_ps(depth), away);
                    _mm256_and_ps(far, within(x, _mm256_and_ps(line, wide)))
                };
                // Of the second line the title does not ask that it is
                // within itself, only by the reach it then has: none, which
                // leaves the very middle.
                let near = _mm256_and_ps(far(from, first), first);
                seen = _mm256_or_ps(seen, _mm256_or_ps(near, far(from.byte_add(ROW), second)));
                x = _mm256_add_ps(x, all(2.0));
            }
            if _mm256_movemask_ps(seen) != 0 {
                return true;
            }
            y = _mm256_add_ps(y, all(2.0));
            row = row.byte_add(2 * ROW);
            line += 2;
        }
        false
    }
}

/// Whether a sample between the sides of `points` is farther than `away`.
#[target_feature(enable = "avx2,fma")]
unsafe fn outline(points: &Points, numbers: &[[f32; 16]; 2], depths: *const __m128, away: __m128) -> bool {
    unsafe {
        let half = _mm_set1_ps(0.5);
        let (low, high) = (points.low, points.high);
        let range = _mm_unpacklo_ps(chop(low), _mm_ceil_ps(high));
        let range = _mm_min_ps(_mm_max_ps(range, _mm_setzero_ps()), _mm_setr_ps(64.0, 64.0, 36.0, 36.0));
        let [left, right, top, bottom] = std::mem::transmute::<__m128i, [i32; 4]>(_mm_cvttps_epi32(range));
        if right <= left || bottom <= top {
            return false;
        }
        let first = _mm_mul_ps(chop(_mm_add_ps(low, low)), half);
        let last = _mm_mul_ps(_mm_ceil_ps(_mm_add_ps(high, high)), half);
        let middle = _mm_mul_ps(_mm_add_ps(last, first), half);
        let reach = _mm_mul_ps(_mm_sub_ps(last, first), half);
        let within = |at: __m256, reach: __m128| {
            _mm256_cmp_ps::<_CMP_LE_OS>(absolute(at), _mm256_broadcastss_ps(reach))
        };
        // Which samples of two cells lie between the first and last column.
        let wide = (right - left) as usize;
        let pairs = wide.div_ceil(2);
        let mut across = [MaybeUninit::<__m256>::uninit(); WIDE as usize / 2];
        for (pair, across) in across[..pairs].iter_mut().enumerate() {
            let cell = |i: usize| _mm_set1_ps((left as usize + pair * 2 + i) as f32);
            let at = _mm256_add_ps(_mm256_set_m128(cell(1), cell(0)), both(_mm_setr_ps(0.25, 0.75, 0.25, 0.75)));
            across.write(within(_mm256_sub_ps(at, _mm256_broadcastss_ps(middle)), reach));
        }
        if !wide.is_multiple_of(2) {
            // The last pair is one cell.
            let last = &mut across[pairs - 1];
            last.write(_mm256_blend_ps::<0xf0>(last.assume_init(), _mm256_setzero_ps()));
        }
        let away = both(away);
        let mut row = depths.add((top * WIDE + left) as usize).cast::<f32>();
        let mut sides: Option<[Side; 6]> = None;
        let mut behind = 0;
        for y in top..bottom {
            let at = _mm_add_ps(_mm_set1_ps(y as f32), _mm_setr_ps(0.25, 0.25, 0.75, 0.75));
            let at = _mm_sub_ps(at, _mm_permute_ps::<0x55>(middle));
            let reach = _mm_permute_ps::<0x55>(reach);
            let line = _mm_cmp_ps::<_CMP_LE_OS>(_mm_andnot_ps(_mm_set1_ps(-0.0), at), reach);
            // Where the title looks at a line at all it looks at all of it.
            let mut open = 0u32;
            if _mm_movemask_ps(line) != 0 {
                for (pair, across) in across[..pairs].iter().enumerate() {
                    let from = row.add(pair * 8);
                    let depth = if pair * 2 + 1 < wide {
                        _mm256_loadu_ps(from)
                    } else {
                        _mm256_zextps128_ps256(_mm_loadu_ps(from))
                    };
                    let far = _mm256_and_ps(_mm256_cmp_ps::<_CMP_LT_OS>(depth, away), across.assume_init());
                    open |= u32::from(_mm256_testz_ps(far, far) == 0) << pair;
                }
            }
            if open != 0 {
                if sides.is_none() {
                    let [a, b] = points.sides(numbers);
                    let (left, top) = (_mm_permute_ps::<0x00>(range), _mm_permute_ps::<0xaa>(range));
                    let ([a, c, e], [b, d, f]) = (Side::of(&a, left, top), Side::of(&b, left, top));
                    sides = Some([a, b, c, d, e, f]);
                }
                let sides = sides.as_mut().unwrap_unchecked();
                // Line by line, as the title does, for the same rounding.
                for side in sides.iter_mut() {
                    for _ in 0..behind {
                        side.from = _mm256_sub_ps(side.from, side.line);
                    }
                }
                behind = 0;
                let from = |i: usize| sides[i].from;
                let mut at = [from(0), from(1), from(2), from(3), from(4), from(5)];
                let mut pair = 0;
                loop {
                    if open & 1 != 0 {
                        let from = row.add(pair * 8);
                        let depth = if pair * 2 + 1 < wide {
                            _mm256_loadu_ps(from)
                        } else {
                            _mm256_zextps128_ps256(_mm_loadu_ps(from))
                        };
                        let mut seen =
                            _mm256_and_ps(_mm256_cmp_ps::<_CMP_LT_OS>(depth, away), across[pair].assume_init());
                        for (at, side) in at.iter().zip(sides.iter()) {
                            seen = _mm256_and_ps(seen, _mm256_cmp_ps::<_CMP_LT_OS>(*at, side.limit));
                        }
                        if _mm256_testz_ps(seen, seen) == 0 {
                            return true;
                        }
                    }
                    open >>= 1;
                    if open == 0 {
                        break;
                    }
                    for (at, side) in at.iter_mut().zip(sides.iter()) {
                        *at = _mm256_sub_ps(*at, side.step);
                    }
                    pair += 1;
                }
            }
            behind += 1;
            row = row.byte_add(ROW);
        }
        false
    }
}

/// By the signs of eight corners at each border, a byte a corner of those it
/// is beyond.
#[inline(always)]
fn borders([left, right, top, bottom, near]: [__m256; 5]) -> u64 {
    unsafe {
        // Of each byte the highest bit, then one a border.
        let pack = |a: __m256, b: __m256| _mm256_packs_epi32(_mm256_castps_si256(a), _mm256_castps_si256(b));
        let (sides, ends) = (pack(left, right), pack(top, bottom));
        let near = pack(near, _mm256_setzero_ps());
        let order = |v: __m256i| _mm256_permute4x64_epi64::<0xd8>(v);
        let bit = |v: __m256i, first: i16, second: i16| {
            let bits = _mm256_set_m128i(_mm_set1_epi16(second), _mm_set1_epi16(first));
            _mm256_and_si256(_mm256_srai_epi16::<15>(order(v)), bits)
        };
        let sides = _mm256_or_si256(bit(sides, 1, 2), bit(ends, 4, 8));
        let sides = _mm256_or_si256(sides, bit(near, 16, 0));
        let sides = _mm_or_si128(_mm256_castsi256_si128(sides), _mm256_extracti128_si256::<1>(sides));
        _mm_cvtsi128_si64(_mm_packus_epi16(sides, sides)) as u64
    }
}

impl Sight {
    /// The outline `shape` of the box whose corners, in its order, are at
    /// `x`, `y` and `z`.
    #[inline(always)]
    unsafe fn answer(&self, shape: &Shape, [x, y, z]: [__m256; 3]) -> Answer {
        unsafe {
            let clip = |axis: usize| {
                let part = |row: usize| _mm256_broadcast_ss(&*self.matrix.add(row * 4 + axis));
                let at = _mm256_fmadd_ps(x, part(0), part(3));
                let at = _mm256_fmadd_ps(y, part(1), at);
                _mm256_fmadd_ps(z, part(2), at)
            };
            let (x, y, z, w) = (clip(0), clip(1), clip(2), clip(3));
            let turn = |value: __m256| _mm256_xor_ps(value, all(-0.0));
            let beyond = |edge: f32, value: __m256| {
                _mm256_cmp_ps::<_CMP_LE_OS>(_mm256_mul_ps(w, all(edge)), value)
            };
            let left = beyond(0.0, turn(x));
            let right = beyond(WIDE as f32, x);
            let top = beyond(0.0, turn(y));
            let bottom = beyond(TALL as f32, y);
            let near = _mm256_cmp_ps::<_CMP_GE_OS>(all(self.near), z);
            let any = _mm256_or_ps(_mm256_or_ps(left, right), _mm256_or_ps(_mm256_or_ps(top, bottom), near));
            let depths = _mm256_mul_ps(z, _mm256_broadcastss_ps(self.scale));
            if _mm256_testz_ps(any, any) == 0 {
                return self.across(shape, [x, y, z, w], depths, borders([left, right, top, bottom, near]));
            }
            let near = inverses(w);
            let points = Points::of(_mm256_mul_ps(near, x), _mm256_mul_ps(near, y), usize::from(shape.count));
            self.judge(&points, least(depths))
        }
    }

    /// For a box some of whose corners lie beyond a border: `codes` has which,
    /// a byte a corner.
    #[target_feature(enable = "avx2,fma")]
    unsafe fn across(&self, shape: &Shape, [x, y, z, w]: [__m256; 4], depths: __m256, codes: u64) -> Answer {
        unsafe {
            let count = usize::from(shape.count);
            // The nearest corner is one of the outline, unless three faces
            // are in sight: then the title leaves it out here.
            let listed = !0u64 >> (64 - count * 8);
            let common = codes | !listed;
            let common = common & common >> 32;
            let common = common & common >> 16;
            let common = (common & common >> 8) as u8;
            if common != 0 {
                return if common == NEAR { Answer::Through } else { Answer::Behind };
            }
            let any = codes & listed;
            let any = any | any >> 32;
            let any = any | any >> 16;
            let any = (any | any >> 8) as u8;
            let codes = codes.to_le_bytes();
            // The same by the signs of what the cuts compute.
            let beyond = {
                let less = |edge: f32, value: __m256| _mm256_fmsub_ps(w, all(edge), value);
                let front = _mm256_sub_ps(z, all(self.near));
                borders([x, less(WIDE as f32, x), y, less(TALL as f32, y), front]).to_le_bytes()
            };
            let (xy, zw) = (_mm256_unpacklo_ps(x, y), _mm256_unpacklo_ps(z, w));
            let (xys, zws) = (_mm256_unpackhi_ps(x, y), _mm256_unpackhi_ps(z, w));
            let (a, b) = (_mm256_shuffle_ps::<0x44>(xy, zw), _mm256_shuffle_ps::<0xee>(xy, zw));
            let (c, d) = (_mm256_shuffle_ps::<0x44>(xys, zws), _mm256_shuffle_ps::<0xee>(xys, zws));
            let low = |v: __m256| _mm256_castps256_ps128(v);
            let high = |v: __m256| _mm256_extractf128_ps::<1>(v);
            let corners = [low(a), low(b), low(c), low(d), high(a), high(b), high(c), high(d)];
            let (mut ring, mut room) = (Ring::empty(), Ring::empty());
            for i in 0..count {
                ring.add(corners[i], beyond[i]);
            }
            let Some(ring) = within!(&mut ring, &mut room, any, self.near, [NEAR, LEFT, RIGHT, TOP, BOTTOM]) else {
                return Answer::Through;
            };
            let points = Points::cast(ring);
            let distances = std::mem::transmute::<__m256, [f32; 8]>(depths);
            let mut nearest = NEAREST;
            for i in 0..count {
                if distances[i] < distances[nearest] {
                    nearest = i;
                }
            }
            let depth = if codes[nearest] == 0 {
                distances[nearest]
            } else if shape.faces == 1 {
                ring.nearest(self.scale, f32::MAX)
            } else {
                // One border to the side, and no corner right on it.
                let one = any & NEAR == 0 && any.is_power_of_two();
                let clear = (u64::from_le_bytes(codes) ^ u64::from_le_bytes(beyond)) & listed == 0;
                if one
                    && clear
                    && let Some(answer) = self.soon(&points, &codes[..count], &distances, distances[nearest])
                {
                    return answer;
                }
                self.front(shape, &corners, &codes, &beyond)
            };
            self.judge(&points, _mm_set1_ps(depth))
        }
    }

    /// The answer where any distance [`Sight::front`] can find gives it, for
    /// a box across one border to the side.
    ///
    /// The nearer the box the more samples are farther than it, so what is
    /// seen from the most the distance can be, or not from the least, is so
    /// from the distance itself. Each face is cut once: what is left of it
    /// has its corners inside the border, so the distance is not over that
    /// of the nearest of them, and points between two corners, both before
    /// the eye, so but for some roundings of its own size it is not under
    /// that of the nearest corner of all. A ten-thousandth is taken to both
    /// sides, a hundred times what those and the estimate in [`inverse`] are
    /// off by.
    ///
    /// With two cuts a point could come to be no number, after which the
    /// title forgets the points before it; with one that takes a corner right
    /// on the border.
    #[inline(always)]
    unsafe fn soon(
        &self,
        points: &Points,
        codes: &[u8],
        distances: &[f32; 8],
        nearest: f32,
    ) -> Option<Answer> {
        unsafe {
            let mut most = f32::INFINITY;
            for (&code, &distance) in codes.iter().zip(distances) {
                if code == 0 {
                    most = most.min(distance);
                }
            }
            // A shift under zero would leave less than that between them.
            let shifted = _mm_movemask_ps(_mm_cmp_ps::<_CMP_NGE_UQ>(self.shift.read(), _mm_setzero_ps())) != 0;
            if most == f32::INFINITY || shifted {
                return None;
            }
            if self.framed(points) || corners(points, self.depths, self.over(_mm_set1_ps(most * (1.0 + 1e-4)))) {
                return Some(Answer::Seen);
            }
            let least = _mm_set1_ps(nearest * (1.0 - 1e-4));
            (self.judge(points, least) == Answer::Behind).then_some(Answer::Behind)
        }
    }

    /// The nearest point in sight of the faces towards the eye; 0 if there
    /// is none.
    #[target_feature(enable = "avx2,fma")]
    fn front(&self, shape: &Shape, corners: &[__m128; 8], codes: &[u8; 8], beyond: &[u8; 8]) -> f32 {
        let mut depth = None;
        for quad in &shape.quads[..usize::from(shape.faces)] {
            let [a, b, c, d] = quad.map(|at| codes[usize::from(at)]);
            if a & b & c & d != 0 {
                continue;
            }
            let (mut face, mut room) = (Ring::empty(), Ring::empty());
            for &at in quad {
                face.add(corners[usize::from(at)], beyond[usize::from(at)]);
            }
            let any = a | b | c | d;
            if let Some(face) = within!(&mut face, &mut room, any, self.near, [NEAR, LEFT, RIGHT, BOTTOM, TOP]) {
                depth = Some(face.nearest(self.scale, depth.unwrap_or(f32::MAX)));
            }
        }
        depth.unwrap_or(0.0)
    }

    /// Whether the outline leaves the part of the picture that has
    /// occluders.
    #[inline(always)]
    unsafe fn framed(&self, points: &Points) -> bool {
        unsafe {
            let (zero, end) = (_mm_setzero_ps(), _mm_setr_ps(64.0, 36.0, 64.0, 64.0));
            let first = _mm_min_ps(_mm_max_ps(points.low, zero), end);
            let last = _mm_min_ps(_mm_max_ps(points.high, zero), end);
            let frame = self.frame.read();
            (below(first, frame) | below(_mm_permute_ps::<0xfe>(frame), last)) & 3 != 0
        }
    }

    /// What a sample is compared with for a distance.
    #[inline(always)]
    unsafe fn over(&self, depth: __m128) -> __m128 {
        unsafe { inverse(_mm_max_ps(_mm_sub_ps(depth, self.shift.read()), _mm_set1_ps(f32::MIN_POSITIVE))) }
    }

    /// The outline in the picture, and the distance of its nearest corner.
    #[inline(always)]
    unsafe fn judge(&self, points: &Points, depth: __m128) -> Answer {
        unsafe {
            if self.framed(points) || below(depth, self.least.read()) == 0xf {
                return Answer::Seen;
            }
            let away = self.over(depth);
            if corners(points, self.depths, away) {
                return Answer::Seen;
            }
            let numbers = points.numbers();
            let seen = if points.boxed(&numbers) {
                rectangle(points, self.depths, away)
            } else {
                outline(points, &numbers, self.depths, away)
            };
            if seen { Answer::Through } else { Answer::Behind }
        }
    }
}

/// Of three bits every other one of six: 1, 4 and 16.
const SPREAD: [u8; 8] = [0, 1, 4, 5, 16, 17, 20, 21];

/// The box from `low` to `high` along the axes, from an eye at `eye`, or, if
/// `along`, from far away in the direction `eye`.
#[target_feature(enable = "avx2,fma")]
unsafe fn along_axes(sight: &Sight, along: bool, eye: __m128, low: __m128, high: __m128) -> Answer {
    unsafe {
        let high = _mm_max_ps(high, _mm_add_ps(low, _mm_set1_ps(THIN)));
        let sides = |a: __m128, b: __m128| (_mm_movemask_ps(_mm_cmplt_ps(a, b)) & 7) as usize;
        let kind = if along {
            let (before, after) = (sides(_mm_set1_ps(THIN), eye), sides(eye, _mm_set1_ps(-THIN)));
            SPREAD[before] | SPREAD[after] << 1
        } else {
            let (before, after) = (sides(eye, low), sides(high, eye));
            SPREAD[before] | SPREAD[after] << 1
        };
        let shape = SHAPES.get(usize::from(kind)).unwrap_or(&NO_SHAPE);
        if shape.count == 0 {
            // From inside.
            return Answer::Seen;
        }
        let high_at = |axis: usize| _mm256_loadu_ps(shape.high[axis].as_ptr().cast());
        let x = _mm256_blendv_ps(_mm256_broadcastss_ps(low), _mm256_broadcastss_ps(high), high_at(0));
        let y = |v: __m128| _mm256_broadcastss_ps(_mm_movehdup_ps(v));
        let y = _mm256_blendv_ps(y(low), y(high), high_at(1));
        let z = |v: __m128| _mm256_broadcastss_ps(_mm_movehl_ps(v, v));
        let z = _mm256_blendv_ps(z(low), z(high), high_at(2));
        sight.answer(shape, [x, y, z])
    }
}

/// The box with eight corners at `at`, seen as `kind` says; `None` if the
/// title's code has to say.
#[target_feature(enable = "avx2,fma")]
unsafe fn anyhow(sight: &Sight, at: *const __m128, kind: u16) -> Option<Answer> {
    unsafe {
        let shape = SHAPES.get(usize::from(kind & 0xff))?;
        if shape.count == 0 || kind >> 8 != u16::from(shape.count) {
            return None;
        }
        let corner = |i: usize| at.add(usize::from(shape.order[i])).read();
        let pair = |i: usize| _mm256_set_m128(corner(i + 4), corner(i));
        let (a, b, c, d) = (pair(0), pair(1), pair(2), pair(3));
        let (ab, cd) = (_mm256_unpacklo_ps(a, b), _mm256_unpacklo_ps(c, d));
        let (tops, ends) = (_mm256_unpackhi_ps(a, b), _mm256_unpackhi_ps(c, d));
        let x = _mm256_shuffle_ps::<0x44>(ab, cd);
        let y = _mm256_shuffle_ps::<0xee>(ab, cd);
        let z = _mm256_shuffle_ps::<0x44>(tops, ends);
        Some(sight.answer(shape, [x, y, z]))
    }
}

/// What the title writes for an answer.
#[inline(always)]
fn told(answer: Answer) -> __m128 {
    let value = match answer {
        Answer::Behind => 0.0,
        Answer::Seen => 1.0,
        Answer::Through => f32::MAX,
    };
    unsafe { _mm_set1_ps(value) }
}

const BOX: usize = 0x483_5f10;
/// `push rsi; push rdi; sub rsp, 0x118`.
const BOX_ENTRY: [u8; 9] = [0x56, 0x57, 0x48, 0x81, 0xec, 0x18, 0x01, 0x00, 0x00];
const HIDDEN: usize = 0x483_4f00;
/// Where a box along any axes asks; the other call is in [`BOX`].
const TILTED: usize = 0x483_6388;

const CODE: [Code; 8] = [
    Code(HIDDEN, 0x483_55a7, "c4ad39f38037d90e02699ef3fcc7133695dd8374c0cd57f2c5b7e7fb1d2317df"),
    Code(0x483_55b0, 0x483_5f01, "210a7ea6e9534cdc33c9dc0ab97ac07aacbea288a35bda9890f4d4383081913d"),
    Code(BOX, 0x483_6116, "e3b6b7c513b4f820478876dd5fef96016bb5c1c05d5f2779cb5b4dd56003fee3"),
    Code(0x4e9_4350, 0x4e9_4aac, "357286fd67b2927410b9903cf959ef94cfc266870f61d723ab49101f1dd5eec3"),
    Code(0x4e9_4ab0, 0x4e9_4fcc, "d67dce81610addac9de95c1a4210e13d315bf80a0abac78d43cd89f2045d8272"),
    Code(0x55d_3d30, 0x55d_3e08, "d37e2940e451929ce5fe892c596d5bf667e87af9023ba48cbdd06d0620507675"),
    Code(0x55d_3e10, 0x55d_3eb9, "8c527885157b8e9f85f0556cf07e2d8aed5b59a0514c7157aba5c8483db5feca"),
    // The outlines, the faces and the sides in turn.
    Code(TABLES, 0x668_0e34, "a1a5450175eb504f6c87a87edb9d4f5857990eab6fa94834a6dac2127568ce3b"),
];

static BOX_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static HIDDEN_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

unsafe extern "win64" fn box_hook(
    out: *mut __m128,
    along: bool,
    matrix: *const __m128,
    scale: *const __m128,
    near: f32,
    depths: *const __m128,
    eye: *const __m128,
    low: *const __m128,
    high: *const __m128,
    shift: *const __m128,
    frame: *const __m128,
    least: *const __m128,
) {
    unsafe {
        let theirs = |out: *mut __m128| {
            let original = title::<Boxed>(&BOX_ORIGINAL);
            original(out, along, matrix, scale, near, depths, eye, low, high, shift, frame, least);
        };
        let Some(scale) = whole(scale).filter(|_| ITEM.on()) else {
            return theirs(out);
        };
        let sight = Sight { matrix: matrix.cast(), scale, shift, near, depths, frame, least };
        let answer = along_axes(&sight, along, eye.read(), low.read(), high.read());
        if CHECK.due() {
            check(answer, theirs, || {
                format!("eye {:?} (along {along}), low {:?}, high {:?}", eye.read(), low.read(), high.read())
            });
        }
        out.write(told(answer));
    }
}

unsafe extern "win64" fn tilted_hook(
    out: *mut __m128,
    matrix: *const __m128,
    scale: *const __m128,
    near: f32,
    depths: *const __m128,
    corners: *const __m128,
    kind: u16,
    shift: *const __m128,
    frame: *const __m128,
    least: *const __m128,
) {
    unsafe {
        let theirs = |out: *mut __m128| {
            let original = title::<Hidden>(&HIDDEN_ORIGINAL);
            original(out, matrix, scale, near, depths, corners, kind, shift, frame, least);
        };
        let Some(scale) = whole(scale).filter(|_| ITEM.on()) else {
            return theirs(out);
        };
        let sight = Sight { matrix: matrix.cast(), scale, shift, near, depths, frame, least };
        let Some(answer) = anyhow(&sight, corners, kind) else {
            return theirs(out);
        };
        if CHECK.due() {
            check(answer, theirs, || {
                format!("kind {kind:#x}, corners {:?}", corners.cast::<[__m128; 8]>().read())
            });
        }
        out.write(told(answer));
    }
}

/// The scale, if it is one number, as in all of the title's calls.
#[inline(always)]
unsafe fn whole(at: *const __m128) -> Option<__m128> {
    unsafe {
        let scale = at.read();
        let one = _mm_permute_ps::<0xaa>(scale);
        (_mm_movemask_ps(_mm_cmpeq_ps(scale, one)) == 0xf).then_some(one)
    }
}

#[cold]
unsafe fn check(answer: Answer, theirs: impl Fn(*mut __m128), how: impl Fn() -> String) {
    unsafe {
        let mut found = _mm_setzero_ps();
        theirs(&mut found);
        let bits = |value: __m128| std::mem::transmute::<__m128, [u32; 4]>(value);
        checked(&CHECK, bits(found) == bits(told(answer)), || {
            format!("(first: ours {answer:?}, the title's {found:?}; {})", how())
        });
    }
}

/// Places the item.
///
/// # Safety
/// `base` is the title's image, mapped; no title thread runs yet.
pub(in super::super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    unsafe {
        same(base, &CODE)?;
        HIDDEN_ORIGINAL.store(base + HIDDEN, std::sync::atomic::Ordering::Release);
        let [a, b, c, d] = (HIDDEN as i32 - TILTED as i32 - 5).to_le_bytes();
        caipi_loader::call_site(base + TILTED, &[0xe8, a, b, c, d], tilted_hook as *const () as usize)
            .map_err(|e| format!("{TILTED:#x}: {e}"))?;
        over(base, BOX, &BOX_ENTRY, box_hook as *const () as usize, &BOX_ORIGINAL)
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::retail::{Aligned, Random, time};
    use super::super::bench::{self, Picture, axes, between, one_of};
    use super::*;

    fn at<F: Copy>(image: usize, rva: usize) -> F {
        // SAFETY: the function's type, by the caller.
        unsafe { std::mem::transmute_copy(&(image + rva)) }
    }

    /// What the title is asked with, in its own places.
    struct Asked {
        picture: Picture,
        splats: Aligned<f32>,
        /// The eye, or the direction to it, then the low end and the high.
        ends: Aligned<f32>,
        corners: Aligned<f32>,
        along: bool,
        kind: u16,
    }

    impl Asked {
        fn part(&self, offset: usize) -> *const __m128 {
            self.picture.scene.as_ptr().wrapping_add(offset / 4).cast()
        }

        fn end(&self, i: usize) -> *const __m128 {
            self.ends.as_ptr().wrapping_add(i * 4).cast()
        }

        unsafe fn title(&self, boxed: Boxed) -> __m128 {
            unsafe {
                let mut out = _mm_setzero_ps();
                let scene = &self.picture.scene;
                boxed(
                    &mut out,
                    self.along,
                    self.part(0),
                    self.splats.as_ptr().cast(),
                    scene[0xc8 / 4],
                    self.picture.depths.as_ptr().cast(),
                    self.end(0),
                    self.end(1),
                    self.end(2),
                    self.splats.as_ptr().add(4).cast(),
                    self.part(0x80),
                    self.part(0xa0),
                );
                out
            }
        }

        unsafe fn title_tilted(&self, hidden: Hidden) -> __m128 {
            unsafe {
                let mut out = _mm_setzero_ps();
                hidden(
                    &mut out,
                    self.part(0),
                    self.splats.as_ptr().cast(),
                    self.picture.scene[0xc8 / 4],
                    self.picture.depths.as_ptr().cast(),
                    self.corners.as_ptr().cast(),
                    self.kind,
                    self.splats.as_ptr().add(4).cast(),
                    self.part(0x80),
                    self.part(0xa0),
                );
                out
            }
        }

        fn sight(&self) -> Sight {
            Sight {
                matrix: self.picture.scene.as_ptr(),
                // SAFETY: the processor has it.
                scale: unsafe { _mm_set1_ps(self.splats[0]) },
                shift: self.splats.as_ptr().wrapping_add(4).cast(),
                near: self.picture.scene[0xc8 / 4],
                depths: self.picture.depths.as_ptr().cast(),
                frame: self.part(0x80),
                least: self.part(0xa0),
            }
        }

        fn ours(&self) -> Answer {
            // SAFETY: the numbers above.
            unsafe { along_axes(&self.sight(), self.along, self.end(0).read(), self.end(1).read(), self.end(2).read()) }
        }

        fn ours_tilted(&self) -> Answer {
            // SAFETY: as above.
            unsafe { anyhow(&self.sight(), self.corners.as_ptr().cast(), self.kind) }.unwrap()
        }

        fn said(&self) -> String {
            format!(
                "along {}, kind {:#x}, ends {:?}, corners {:?}, scene {:?}",
                self.along,
                self.kind,
                &self.ends[..],
                &self.corners[..],
                &self.picture.scene[..]
            )
        }
    }

    fn numbers(value: __m128) -> [u32; 4] {
        // SAFETY: as many bits.
        unsafe { std::mem::transmute(value) }
    }

    /// Scenes, and boxes in each: where they cover a few cells or many, on
    /// the lines of cells, across the borders, before the near end, around
    /// the eye and flat, about as far as what is drawn there.
    fn cases(seed: u64, scenes: usize, boxes: usize, mut run: impl FnMut(&Asked)) {
        let mut random = Random(seed);
        for _ in 0..scenes {
            let random = &mut random;
            // On the lattice what is computed is exact and meets exactly.
            let lattice = random.below(3) == 0;
            let far_out = one_of(random, &[10.0f32, 900.0, 9000.0]);
            let eye = [0; 3].map(|_| between(random, -far_out, far_out));
            let (eye, turned, wide, tall) = if lattice {
                (eye.map(f32::round), [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]], 1.0, 1.0)
            } else {
                let tall = between(random, 0.2, 1.0);
                (eye, axes(random), tall * one_of(random, &[1.0, 1.7777, 2.4]), tall)
            };
            let near = one_of(random, &[0.1f32, 0.5]);
            let mut picture = Picture::new(random, eye, turned, wide, tall, near);
            let away = one_of(random, &[2.0f32, 8.0, 64.0, 512.0]);
            let back = one_of(random, &[0.0f32, 0.25, 1.0, 4.0, 30.0]) * away;
            let rectangles = random.below(9);
            picture.draw(random, back, rectangles, |random| away * one_of(random, &[0.25, 0.5, 1.0, 1.0, 1.5, 2.0]));
            let (scale, shift) = (picture.scene[0xc0 / 4], picture.scene[0xd0 / 4]);
            let mut asked = Asked {
                picture,
                splats: Aligned::new([scale, scale, scale, scale, shift, shift, shift, shift]),
                ends: Aligned::new([0f32; 12]),
                corners: Aligned::new([0f32; 32]),
                along: false,
                kind: 0,
            };
            for _ in 0..boxes {
                let away = away * one_of(random, &[0.125, 0.5, 1.0, 1.0, 1.0, 2.0, 4.0, -0.5]);
                let (x, y) = (between(random, -6.0, 70.0), between(random, -4.0, 40.0));
                let (x, y) = if lattice { ((x * 2.0).round() / 2.0, (y * 2.0).round() / 2.0) } else { (x, y) };
                let mut middle = asked.picture.place(x, y, away);
                // Some cells, or a part of one.
                let size = away.abs() / 32.0 * one_of(random, &[0.2f32, 1.0, 1.0, 4.0, 4.0, 12.0, 60.0]);
                let mut half = [0; 3].map(|_| {
                    let size = between(random, 0.0, size) * one_of(random, &[1.0, 1.0, 1.0, 0.1]);
                    if lattice { (size * 32.0 / away.abs() * 2.0).ceil() / 2.0 * away.abs() / 32.0 } else { size }
                });
                if random.below(12) == 0 {
                    half[random.below(3)] = 0.0;
                }
                // Around the eye, where on the lattice sides lie on borders
                // and meet them where they meet the near end.
                let snapped = lattice && random.below(2) == 0;
                if snapped {
                    let size = one_of(random, &[1.0f32, 1.0, 4.0]);
                    for i in 0..3 {
                        let mut end = || size * one_of(random, &[-8.0f32, -4.0, -2.0, -1.0, -0.5, 0.0, 0.5, 1.0, 2.0, 4.0, 8.0, 16.0]);
                        let (a, b) = (end(), end());
                        middle[i] = eye[i] + (a + b) * 0.5;
                        half[i] = (a - b).abs() * 0.5;
                    }
                }
                asked.along = random.below(4) == 0;
                let eye = if asked.along {
                    let mut way = eye.map(|_| between(random, -1.0, 1.0));
                    way[random.below(3)] *= one_of(random, &[0.0, 0.001, 0.002]);
                    way
                } else {
                    asked.picture.eye
                };
                for i in 0..4 {
                    let i3 = if i == 3 { 0 } else { i };
                    asked.ends[i] = eye[i3];
                    asked.ends[4 + i] = middle[i3] - half[i3];
                    asked.ends[8 + i] = middle[i3] + half[i3];
                }
                // The same box turned, and where the eye is around it.
                let turned = if snapped { [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]] } else { axes(random) };
                let off: [f32; 3] = std::array::from_fn(|i| asked.picture.eye[i] - middle[i]);
                let mut kind = 0;
                for axis in 0..3 {
                    let along = off[0] * turned[axis][0] + off[1] * turned[axis][1] + off[2] * turned[axis][2];
                    kind |= usize::from(along < -half[axis]) << (axis * 2) | usize::from(along > half[axis]) << (axis * 2 + 1);
                }
                if SHAPES[kind].count == 0 || random.below(8) == 0 {
                    kind = OUTLINES[random.below(OUTLINES.len())].0;
                }
                asked.kind = u16::from(SHAPES[kind].count) << 8 | kind as u16;
                for corner in 0..8 {
                    let side = |high: bool, axis: usize| if high { half[axis] } else { -half[axis] };
                    let (a, b, c) =
                        (side(matches!(corner & 3, 1 | 2), 0), side(matches!(corner & 3, 2 | 3), 1), side(corner >= 4, 2));
                    for i in 0..3 {
                        asked.corners[corner * 4 + i] =
                            middle[i] + turned[0][i] * a + turned[1][i] * b + turned[2][i] * c;
                    }
                }
                run(&asked);
            }
        }
    }

    fn compare(seed: u64, scenes: usize) {
        let image = bench::title();
        // SAFETY: the test's copy of the image.
        unsafe { same(image, &CODE) }.unwrap();
        let (mut counts, mut differ, mut first, mut n) = ([[0usize; 3]; 2], 0, String::new(), 0);
        cases(seed, scenes, 60, |asked| {
            // SAFETY: the title's functions on the numbers of the test.
            let theirs = unsafe {
                [asked.title(at(image, BOX)), asked.title_tilted(at(image, HIDDEN))]
            };
            let ours = [asked.ours(), asked.ours_tilted()];
            for i in 0..2 {
                n += 1;
                counts[i][ours[i] as usize] += 1;
                if numbers(told(ours[i])) != numbers(theirs[i]) {
                    differ += 1;
                    if first.is_empty() {
                        first = format!("{}: ours {:?}, the title's {:?}; {}", ["along the axes", "tilted"][i], ours[i], theirs[i], asked.said());
                    }
                }
            }
        });
        println!("{n} boxes: behind, seen at a corner or border, seen between them: along the axes {:?}, tilted {:?}", counts[0], counts[1]);
        assert_eq!(differ, 0, "{first}");
        assert!(counts.iter().flatten().all(|&c| c > n / 100), "{counts:?}");
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn a_box_is_hidden_where_the_title_hides_it() {
        compare(0x483_5f10, 40_000);
    }

    /// On half cells, where the areas meet the title's limits exactly.
    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn an_outline_is_as_good_as_its_rectangle_where_the_title_says() {
        type Judged = unsafe extern "win64" fn(*const __m128, u32, *const __m128, *const __m128, *const __m128) -> bool;
        let judged: Judged = at(bench::title(), 0x55d_3d30);
        let random = &mut Random(4);
        let mut counts = [0; 2];
        for case in 0..400_000 {
            let mut ring = Ring::empty();
            let most = 1 + random.below(12);
            let mut half = |least: usize| (least + random.below(most)) as f32 * 0.5;
            // Any points, or a rectangle without its corners.
            let (wide, tall, a, b, c, d) = (half(1), half(1), half(0), half(0), half(0), half(0));
            let points = if case % 2 == 0 {
                [half(0); 6].map(|_| (half(0), half(0)))
            } else {
                [(a, 0.0), (0.0, b), (0.0, tall), (wide - c, tall), (wide, tall - d), (wide, 0.0)]
            };
            for (x, y) in points {
                // SAFETY: the processor has it.
                ring.add(unsafe { _mm_setr_ps(x, y, 1.0, 1.0) }, 0);
            }
            // SAFETY: the title's function on those points; it reads as many.
            let (points, theirs) = unsafe {
                let points = Points::cast(&ring);
                let limit = _mm_set1_ps(3.0);
                let theirs = judged(ring.points.as_ptr().cast(), ring.count as u32, &points.low, &points.high, &limit);
                (points, theirs)
            };
            assert_eq!(points.boxed(&points.numbers()), theirs, "case {case}");
            counts[usize::from(theirs)] += 1;
        }
        println!("{counts:?}");
        assert!(counts.iter().all(|&c| c > 25_000));
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn the_outlines_are_the_titles() {
        let read = |rva: usize, len: usize| {
            // SAFETY: the tables, in the test's copy of the image.
            unsafe { std::slice::from_raw_parts((bench::title() + rva) as *const u8, len) }
        };
        for kind in 0..KINDS {
            let theirs = read(TABLES + kind * 17, 12);
            let (count, corners, faces, sides, nearest) =
                OUTLINES.iter().find(|o| o.0 == kind).map_or((0, [0; 6], 0, [0; 3], 0), |o| o.1);
            let mut ours = vec![count];
            ours.extend(corners);
            ours.push(faces);
            ours.extend(sides);
            ours.push(nearest);
            assert_eq!(ours, theirs, "{kind}");
        }
        assert_eq!(read(0x668_0c40, 24), FACES.concat());
        for count in 3..=11usize {
            // SAFETY: as above.
            let turns: [i32; 13] = unsafe { super::super::read(bench::title() + 0x668_0c60 + (count - 3) * 0x34) };
            for (i, &turn) in turns[..7].iter().enumerate() {
                assert_eq!(turn as usize, i % count);
            }
        }
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn the_check_tells_a_wrong_answer() {
        bench::switch_on();
        let image = bench::map();
        // SAFETY: this test's own copy of the image.
        unsafe { install(image, 0) }.unwrap();
        // The call the install sent to ours: its thunk, or ours itself.
        // SAFETY: a call, as the install found it.
        let tilted = unsafe {
            (image + TILTED + 5).wrapping_add_signed(super::super::read::<i32>(image + TILTED + 1) as isize)
        };
        let mut placed = Vec::new();
        cases(3, 100, 60, |asked| {
            // SAFETY: the title's functions with ours in their place, and as
            // they were in the other copy.
            unsafe {
                let theirs = asked.title(at(bench::title(), BOX));
                assert_eq!(numbers(asked.title(at(image, BOX))), numbers(theirs), "{}", asked.said());
                assert_eq!(
                    numbers(asked.title_tilted(at(tilted, 0))),
                    numbers(asked.title_tilted(at(bench::title(), HIDDEN))),
                    "{}",
                    asked.said()
                );
                placed.extend(bench::told());
                let right = asked.ours();
                for answer in [Answer::Behind, Answer::Seen, Answer::Through] {
                    check(answer, |out| out.write(asked.title(at(bench::title(), BOX))), String::new);
                    assert_eq!(bench::told(), [answer == right]);
                }
            }
        });
        assert!(placed.len() > 40 && placed.iter().all(|&same| same), "{}", placed.len());
    }

    #[test]
    #[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn times() {
        let image = bench::title();
        let boxed: Boxed = at(image, BOX);
        let mut kinds: [Vec<Asked>; 5] = Default::default();
        cases(7, 4_000, 6, |asked| {
            // Of its corners, how many lie beyond each border.
            let beyond = |axis: usize, edge: f32, over: bool| {
                (0..8)
                    .filter(|corner| {
                        let at = |k: usize| asked.ends[4 + (corner >> k & 1) * 4 + k];
                        let sum = |axis: usize| {
                            let part = |k: usize| asked.picture.scene[k * 4 + axis];
                            at(0) * part(0) + at(1) * part(1) + at(2) * part(2) + part(3)
                        };
                        if over { sum(axis) > edge * sum(3) } else { sum(axis) < edge }
                    })
                    .count()
            };
            let near = asked.picture.near;
            let beyond =
                [beyond(0, 0.0, false), beyond(0, 64.0, true), beyond(1, 0.0, false), beyond(1, 36.0, true), beyond(2, near, false)];
            let to = if beyond.contains(&8) {
                3
            } else if beyond != [0; 5] {
                4
            } else {
                asked.ours() as usize
            };
            if kinds[to].len() < 200 {
                kinds[to].push(Asked {
                    picture: Picture { scene: asked.picture.scene.clone(), depths: asked.picture.depths.clone(), ..asked.picture },
                    splats: asked.splats.clone(),
                    ends: asked.ends.clone(),
                    corners: asked.corners.clone(),
                    ..*asked
                });
            }
        });
        for (what, asked) in ["behind", "seen at a corner", "seen between them", "beyond a border", "across a border"].into_iter().zip(&kinds) {
            // SAFETY: the title's function and ours on the numbers above.
            let theirs = time(|| for asked in asked {
                _ = std::hint::black_box(unsafe { asked.title(boxed) });
            });
            let ours = time(|| for asked in asked {
                _ = std::hint::black_box(told(asked.ours()));
            });
            let n = asked.len() as f64;
            println!("box {what}: title {:.0} ns, ours {:.0} ns ({n})", theirs / n, ours / n);
        }
    }
}
