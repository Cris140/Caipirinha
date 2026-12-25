//! `occluders`: the triangles that hide things, made ready to be drawn into
//! the small picture of depths objects are tested against (0x4de9760).
//!
//! The picture is 128 by 72, in twelve tiles. For each triangle that faces
//! the camera the title works out its edges and its depth as steps across the
//! picture, puts them in a table, and puts the triangle's number in a list of
//! every tile it meets. It takes the triangles one by one, with a call each.
//! Here eight at a time are looked at for whether they face away or lie
//! beside the picture, as most do, and the rest is computed for the others,
//! again eight at a time.
//!
//! Every number that is kept is computed by the title's own operations in the
//! title's order, so the table and the lists are the same to the last bit,
//! the places behind the ends of the lists included.
//!
//! Triangles that cross the near plane go another way in the title, left to
//! it.
//!
//! Adapted from GPL-3.0 code that took them one by one.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's picture throughout, at the offsets its code uses

use std::arch::x86_64::*;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, TryLockError};

use caipi_gpu::title_tasks::Check;

use super::{Code, Item, checked, over, read, same, title};

static ITEM: Item = Item::new("occluders");
static CHECK: Check = Check::new("occluders", 64);

const DRAW: usize = 0x4de_9760;
const COVERS: usize = 0x4de_9f00;

/// The picture's parts: the ends of the tiles' lists (those of large
/// triangles grow from the front, of small ones from the back), the matrix
/// to it, what turns a depth into the title's, the depth nothing lies behind,
/// the rules for tiny triangles, their number, the lists, the table.
const MATRIX: usize = 0x60;
const DEPTH: usize = 0xcc;
const LIMIT: usize = 0xf0;
const RULES: usize = 0xf4;
const COUNT: usize = 0xf8;
const TILES: usize = 0xfc;
const TILE: usize = 0xe00;
const RECORDS: usize = 0xa900;
const SMALL: usize = 0x30;
const ROOM: usize = 0x700;
/// No more are begun past this many.
const FULL: i32 = 0x6fd;
const SIZE: usize = RECORDS + ROOM * size_of::<Triangle>();
/// As many as the title's own frame has room for: an index is a byte.
const VERTICES: usize = 256;

/// Rules for a triangle of two pixels at most: left out if it lies past the
/// limit; if its corners round to one pixel; if it covers no sample.
const PAST: i32 = 1;
const SNAPPED: i32 = 1 << 1;
const SAMPLED: i32 = 1 << 2;

/// A tile's size, and where the columns begin.
const WIDE: f32 = 32.0;
const TALL: f32 = 24.0;
const COLUMNS: [f32; 4] = [0.0, 32.0, 64.0, 96.0];
const ROWS: usize = 3;

type Draw = unsafe extern "win64" fn(usize, *const f32, *const u8, i32, i32, bool);
type Covers = unsafe extern "win64" fn(*const Triangle) -> bool;

#[derive(Clone, Copy)]
#[repr(C, align(16))]
struct Triangle([__m128; 4]);

const _: () = assert!(size_of::<Triangle>() == 0x40);

/// One number of each of eight triangles.
type Lanes = __m256;

#[inline(always)]
fn all(value: f32) -> Lanes {
    unsafe { _mm256_set1_ps(value) }
}

#[inline(always)]
fn less(a: Lanes, b: Lanes) -> Lanes {
    unsafe { _mm256_cmp_ps::<_CMP_LT_OS>(a, b) }
}

#[inline(always)]
fn and(a: Lanes, b: Lanes) -> Lanes {
    unsafe { _mm256_and_ps(a, b) }
}

/// `a * b - c * d`, the second product rounded first.
#[inline(always)]
fn cross(a: Lanes, b: Lanes, c: Lanes, d: Lanes) -> Lanes {
    unsafe { _mm256_fmsub_ps(a, b, _mm256_mul_ps(c, d)) }
}

/// One over `value` as the title has it: the processor's estimate, made
/// better twice.
#[inline(always)]
fn inverse(value: Lanes) -> Lanes {
    unsafe {
        let one = all(1.0);
        let near = _mm256_rcp_ps(value);
        let near = _mm256_fnmadd_ps(_mm256_fmsub_ps(near, value, one), near, near);
        _mm256_fnmadd_ps(_mm256_fmsub_ps(near, value, one), near, near)
    }
}

/// Four numbers of each of eight, turned into eight of four: the first and
/// the fifth, the second and the sixth, and so on.
#[inline(always)]
fn turned([a, b, c, d]: [Lanes; 4]) -> [Lanes; 4] {
    unsafe {
        let (ab, cd) = (_mm256_unpacklo_ps(a, b), _mm256_unpacklo_ps(c, d));
        let (abs, cds) = (_mm256_unpackhi_ps(a, b), _mm256_unpackhi_ps(c, d));
        [
            _mm256_shuffle_ps::<0x44>(ab, cd),
            _mm256_shuffle_ps::<0xee>(ab, cd),
            _mm256_shuffle_ps::<0x44>(abs, cds),
            _mm256_shuffle_ps::<0xee>(abs, cds),
        ]
    }
}

/// The vertices on the picture: across, down, depth.
#[inline(always)]
unsafe fn place(at: usize, from: *const f32, count: usize, to: *mut f32) {
    unsafe {
        let axis = |i: usize| _mm256_broadcast_ps(&*((at + MATRIX + i * 0x10) as *const __m128));
        let axes = [axis(0), axis(1), axis(2), axis(3)];
        let depth = all(read(at + DEPTH));
        for i in (0..count).step_by(2) {
            let low = _mm_loadu_ps(from.add(i * 4));
            let high = if i + 1 < count { _mm_loadu_ps(from.add(i * 4 + 4)) } else { low };
            let point = _mm256_set_m128(high, low);
            let clip = _mm256_fmadd_ps(axes[0], _mm256_permute_ps::<0x00>(point), axes[3]);
            let clip = _mm256_fmadd_ps(_mm256_permute_ps::<0x55>(point), axes[1], clip);
            let clip = _mm256_fmadd_ps(_mm256_permute_ps::<0xaa>(point), axes[2], clip);
            let near = inverse(_mm256_permute_ps::<0xff>(clip));
            let placed = _mm256_mul_ps(near, clip);
            let placed = _mm256_blend_ps::<0x44>(placed, _mm256_mul_ps(clip, depth));
            _mm256_store_ps(to.add(i * 4), placed);
        }
    }
}

/// A mesh on the picture.
struct Mesh {
    points: *const f32,
    /// Across, down and depth of all vertices, if there are eight at most.
    few: Option<[Lanes; 3]>,
}

/// Across, down and depth of the three corners of eight triangles.
type Corners = [[Lanes; 3]; 3];

/// Where the first, second and third corners' numbers are in a list of eight
/// triangles: in its first sixteen bytes, and in the eight behind them.
static LOW: [[i8; 8]; 3] = picked(0, 16);
static HIGH: [[i8; 8]; 3] = picked(16, 24);

const fn picked(from: i8, to: i8) -> [[i8; 8]; 3] {
    let mut table = [[-1; 8]; 3];
    let mut at = from;
    while at < to {
        table[at as usize % 3][at as usize / 3] = at - from;
        at += 1;
    }
    table
}

impl Mesh {
    /// `points` holds `used` vertices as [`place`] leaves them.
    #[inline(always)]
    unsafe fn of(points: *const f32, used: usize) -> Mesh {
        let few = (used <= 8).then(|| unsafe {
            let pair = |i: usize| _mm256_load_ps(points.add(i * 8));
            // Of the vertices 0 and 1, 2 and 3 and so on, in this order: 0, 2,
            // 1, 3; after the last turn 0, 2, 4, 6, 1, 3, 5, 7.
            let (a, b, c, d) = (pair(0), pair(1), pair(2), pair(3));
            let (ab, cd) = (_mm256_unpacklo_ps(a, b), _mm256_unpacklo_ps(c, d));
            let (abs, cds) = (_mm256_unpackhi_ps(a, b), _mm256_unpackhi_ps(c, d));
            let order = _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7);
            [
                _mm256_permutevar8x32_ps(_mm256_shuffle_ps::<0x44>(ab, cd), order),
                _mm256_permutevar8x32_ps(_mm256_shuffle_ps::<0xee>(ab, cd), order),
                _mm256_permutevar8x32_ps(_mm256_shuffle_ps::<0x44>(abs, cds), order),
            ]
        });
        Mesh { points, few }
    }

    #[inline(always)]
    unsafe fn corners(&self, list: &[u8; 24]) -> Corners {
        unsafe {
            if let Some(axes) = &self.few {
                let low = _mm_loadu_si128(list.as_ptr().cast());
                let high = _mm_loadl_epi64(list.as_ptr().add(16).cast());
                let corner = |k: usize| {
                    let part = |from: &[[i8; 8]; 3]| _mm_loadl_epi64(from[k].as_ptr().cast());
                    let index = _mm_or_si128(_mm_shuffle_epi8(low, part(&LOW)), _mm_shuffle_epi8(high, part(&HIGH)));
                    let index = _mm256_cvtepu8_epi32(index);
                    let [x, y, z] = *axes;
                    [
                        _mm256_permutevar8x32_ps(x, index),
                        _mm256_permutevar8x32_ps(y, index),
                        _mm256_permutevar8x32_ps(z, index),
                    ]
                };
                return [corner(0), corner(1), corner(2)];
            }
            let corner = |k: usize| {
                let point = |i: usize| _mm_load_ps(self.points.add(usize::from(list[i * 3 + k]) * 4));
                let pair = |i: usize| _mm256_insertf128_ps::<1>(_mm256_castps128_ps256(point(i)), point(i + 4));
                let [x, y, z, _] = turned([pair(0), pair(1), pair(2), pair(3)]);
                [x, y, z]
            };
            [corner(0), corner(1), corner(2)]
        }
    }
}

/// From corner to corner along an axis: the first less the second, and so
/// around.
#[inline(always)]
fn around([a, b, c]: &Corners, axis: usize) -> [Lanes; 3] {
    let from = |a: &[Lanes; 3], b: &[Lanes; 3]| unsafe { _mm256_sub_ps(a[axis], b[axis]) };
    [from(a, b), from(b, c), from(c, a)]
}

#[inline(always)]
fn bits(mask: Lanes) -> u32 {
    unsafe { _mm256_movemask_ps(mask) as u32 }
}

/// What a triangle spans: left, right, top, bottom.
#[inline(always)]
fn range([a, b, c]: &Corners) -> [Lanes; 4] {
    unsafe {
        let least = |i: usize| {
            let least = _mm256_min_ps(_mm256_min_ps(a[i], b[i]), c[i]);
            _mm256_round_ps::<{ _MM_FROUND_TO_NEG_INF | _MM_FROUND_NO_EXC }>(least)
        };
        let most = |i: usize| _mm256_max_ps(_mm256_max_ps(a[i], b[i]), c[i]);
        [least(0), most(0), least(1), most(1)]
    }
}

/// Of eight triangles those that do not face away and that a tile could meet.
#[inline(always)]
fn worth(corners: &Corners) -> u32 {
    unsafe {
        let zero = _mm256_setzero_ps();
        let (dx, dy) = (around(corners, 0), around(corners, 1));
        let area = cross(dx[0], dy[2], dy[0], dx[2]);
        let ahead = _mm256_cmp_ps::<_CMP_NLE_US>(area, zero);
        let [left, right, top, bottom] = range(corners);
        let across = and(less(zero, right), less(left, all(WIDE * 4.0)));
        let down = and(less(zero, bottom), less(top, all(TALL * 3.0)));
        bits(and(ahead, and(across, down)))
    }
}

/// What eight triangles need in the table and the tiles they meet.
struct Eight {
    /// Those to put in.
    kept: u32,
    small: u32,
    /// Those the third rule has still to pass.
    asked: u32,
    /// The triangles of each tile, a bit for each; a byte a tile.
    tiles: [u64; 2],
    rows: [[Lanes; 4]; 4],
}

impl Eight {
    #[inline(always)]
    unsafe fn of(corners: &Corners, valid: u32, rules: i32, limit: f32) -> Eight {
        unsafe {
            let zero = _mm256_setzero_ps();
            let [a, b, c] = corners;
            let (dx, dy) = (around(corners, 0), around(corners, 1));
            let area = cross(dx[0], dy[2], dy[0], dx[2]);
            let [left, right, top, bottom] = range(corners);
            let mut kept = valid;

            let size = _mm256_max_ps(_mm256_sub_ps(right, left), _mm256_sub_ps(bottom, top));
            let within = |most: f32| _mm256_cmp_ps::<_CMP_LE_OS>(size, all(most));
            let small = within(4.0);
            let tiny = within(2.0);
            let mut asked = 0;
            if rules & (PAST | SNAPPED | SAMPLED) != 0 && bits(tiny) & kept != 0 {
                if rules & PAST != 0 {
                    let deep = |z: Lanes| _mm256_cmp_ps::<_CMP_GT_OS>(z, all(limit));
                    kept &= !bits(and(tiny, and(and(deep(a[2]), deep(b[2])), deep(c[2]))));
                }
                if rules & SNAPPED != 0 {
                    let one = (0..2).fold(tiny, |one, i| {
                        let snap = |v: Lanes| {
                            _mm256_round_ps::<{ _MM_FROUND_TO_ZERO | _MM_FROUND_NO_EXC }>(_mm256_add_ps(all(0.5), v))
                        };
                        let (a, b, c) = (snap(a[i]), snap(b[i]), snap(c[i]));
                        let same = |a, b| _mm256_cmp_ps::<_CMP_EQ_OQ>(a, b);
                        and(one, and(same(a, b), same(c, b)))
                    });
                    kept &= !bits(one);
                }
                if rules & SAMPLED != 0 {
                    asked = bits(tiny);
                }
            }

            let edge = |a: &[Lanes; 3], i: usize| _mm256_fnmadd_ps(a[1], dx[i], _mm256_mul_ps(dy[i], a[0]));
            let edges = [edge(a, 0), edge(b, 1), edge(c, 2)];
            // The tiles: in one an edge leaves something inside if it does at
            // the corner of the tile farthest to the inside.
            let corner = |i: usize| {
                let far = and(_mm256_cmp_ps::<_CMP_NLT_US>(dx[i], zero), all(TALL));
                let near = and(less(dy[i], zero), all(WIDE));
                cross(dy[i], near, dx[i], far)
            };
            let first = [corner(0), corner(1), corner(2)];
            let below = |row: &[Lanes; 3]| {
                let next = |i: usize| _mm256_sub_ps(row[i], _mm256_mul_ps(dx[i], all(TALL)));
                [next(0), next(1), next(2)]
            };
            let second = below(&first);
            let third = below(&second);
            let positive = less(_mm256_xor_ps(area, all(-0.0)), area);
            let row = |row: usize| {
                let from = row as f32 * TALL;
                and(positive, and(less(top, all(from + TALL)), less(all(from), bottom)))
            };
            let lines = [(first, row(0)), (second, row(1)), (third, row(2))];
            let mut tiles = [0u64; 2];
            for (j, from) in COLUMNS.into_iter().enumerate() {
                let bound = |i: usize| _mm256_fnmadd_ps(all(from), dy[i], edges[i]);
                let bound = [bound(0), bound(1), bound(2)];
                let column = and(less(all(from), right), less(left, all(from + WIDE)));
                for (i, (at, line)) in lines.iter().enumerate() {
                    let inside = and(and(less(at[0], bound[0]), less(at[1], bound[1])), less(at[2], bound[2]));
                    let tile = i * 4 + j;
                    let met = bits(and(and(inside, column), *line));
                    tiles[tile / 8] |= u64::from(met) << (tile % 8 * 8);
                }
            }
            let any = tiles[0] | tiles[1];
            let any = any | any >> 32;
            let any = any | any >> 16;
            kept &= (any | any >> 8) as u32 & 0xff;

            let depths = [inverse(a[2]), inverse(b[2]), inverse(c[2])];
            let dz0 = _mm256_sub_ps(depths[0], depths[1]);
            let dz2 = _mm256_sub_ps(depths[2], depths[0]);
            let scale = inverse(area);
            let across = _mm256_mul_ps(scale, cross(dy[0], dz2, dy[2], dz0));
            let down = _mm256_mul_ps(scale, cross(dx[2], dz0, dz2, dx[0]));
            let start = _mm256_fmadd_ps(across, a[0], depths[0]);
            let start = _mm256_fmadd_ps(down, a[1], start);
            Eight {
                kept,
                small: bits(small),
                asked: asked & kept,
                tiles,
                rows: [
                    turned([edges[0], edges[1], edges[2], start]),
                    turned([dx[0], dx[1], dx[2], _mm256_xor_ps(all(-0.0), down)]),
                    turned([dy[0], dy[1], dy[2], across]),
                    turned([left, right, top, bottom]),
                ],
            }
        }
    }

    #[inline(always)]
    unsafe fn triangle(&self, lane: usize) -> Triangle {
        let row = |row: usize| unsafe { (&raw const self.rows[row][lane & 3]).cast::<__m128>().add(lane >> 2).read() };
        Triangle([row(0), row(1), row(2), row(3)])
    }
}

/// Puts `triangle` in the table as number `index` and in the lists of its
/// `tiles` (a bit each). As the title, it writes the number behind the end
/// of every list and moves the ends of those that keep it.
#[inline(always)]
unsafe fn put(at: usize, triangle: Triangle, index: usize, tiles: u32, small: bool) {
    unsafe {
        ((at + RECORDS) as *mut Triangle).add(index).write(triangle);
        let ends = at + if small { SMALL } else { 0 };
        for tile in 0..ROWS * COLUMNS.len() {
            let end = read::<i32>(ends + tile * 4) as isize;
            let list = (at + TILES + tile * TILE) as *mut u16;
            list.wrapping_offset(end).write_unaligned(index as u16);
        }
        let bit = _mm256_setr_epi32(1, 2, 4, 8, 16, 32, 64, 128);
        let mine = |bits: u32| {
            let set = _mm256_and_si256(_mm256_set1_epi32(bits as i32), bit);
            _mm256_cmpeq_epi32(set, bit)
        };
        // One more, or in a list from the back one less: a mask is -1.
        let step = |set: __m256i| if small { set } else { _mm256_sub_epi32(_mm256_setzero_si256(), set) };
        let to = ends as *mut __m256i;
        _mm256_storeu_si256(to, _mm256_add_epi32(_mm256_loadu_si256(to), step(mine(tiles & 0xff))));
        let to = (ends + 0x20) as *mut __m128i;
        let last = _mm256_castsi256_si128(step(mine(tiles >> 8)));
        _mm_storeu_si128(to, _mm_add_epi32(_mm_loadu_si128(to), last));
    }
}

/// Triangles by their corners' numbers, up to eight.
struct Few {
    list: [u8; 24],
    count: usize,
}

/// Where the triangles of a call go.
struct Table {
    at: usize,
    rules: i32,
    limit: f32,
    /// The title's own test of the third rule.
    covers: Covers,
    next: usize,
}

impl Table {
    /// Puts in what the title keeps of `few`; false once the table is full.
    #[inline(always)]
    unsafe fn add(&mut self, mesh: &Mesh, few: &Few) -> bool {
        unsafe {
            let valid = (1u32 << few.count) - 1;
            let eight = Eight::of(&mesh.corners(&few.list), valid, self.rules, self.limit);
            let mut kept = eight.kept;
            while kept != 0 {
                let lane = kept.trailing_zeros() as usize;
                kept &= kept - 1;
                let triangle = eight.triangle(lane);
                if eight.asked >> lane & 1 != 0 && !(self.covers)(&triangle) {
                    continue;
                }
                let mine = 0x0101_0101_0101_0101 << lane;
                let tiles = _pext_u64(eight.tiles[0], mine) | _pext_u64(eight.tiles[1], mine) << 8;
                put(self.at, triangle, self.next, tiles as u32, eight.small >> lane & 1 != 0);
                self.next += 1;
                if self.next >= ROOM {
                    return false;
                }
            }
            true
        }
    }
}

/// `covers` is the title's own test of the third rule.
#[target_feature(enable = "avx2,fma,bmi1,bmi2")]
unsafe fn draw(at: usize, vertices: *const f32, indices: *const u8, count: i32, used: i32, covers: Covers) {
    unsafe {
        let first = read::<i32>(at + COUNT);
        if first > FULL {
            return;
        }
        #[repr(align(32))]
        struct Points([MaybeUninit<__m128>; VERTICES]);
        let mut points = Points([const { MaybeUninit::uninit() }; VERTICES]);
        let points = points.0.as_mut_ptr().cast::<f32>();
        let used = used.max(0) as usize;
        // Eight places at least are read, whatever stands in them.
        for i in used..8 {
            _mm_store_ps(points.add(i * 4), _mm_setzero_ps());
        }
        place(at, vertices, used, points);
        let mesh = Mesh::of(points, used);
        let mut table = Table { at, rules: read(at + RULES), limit: read(at + LIMIT), covers, next: first as usize };
        let mut few = Few { list: [0; 24], count: 0 };
        let mut full = false;
        let triangles = (count.max(0) as usize).div_ceil(3);
        'all: for from in (0..triangles).step_by(8) {
            let left = triangles - from;
            let list = indices.add(from * 3);
            let mut last;
            let (list, valid) = if left >= 8 {
                (&*list.cast::<[u8; 24]>(), 0xff)
            } else {
                // The first again behind the last: a vertex that is there.
                last = [list.read(); 24];
                std::ptr::copy_nonoverlapping(list, last.as_mut_ptr(), left * 3);
                (&last, (1u32 << left) - 1)
            };
            let mut worth = worth(&mesh.corners(list)) & valid;
            while worth != 0 {
                let i = worth.trailing_zeros() as usize * 3;
                worth &= worth - 1;
                let to = few.count * 3;
                few.list[to..to + 3].copy_from_slice(&list[i..i + 3]);
                few.count += 1;
                if few.count == 8 {
                    full = !table.add(&mesh, &few);
                    if full {
                        break 'all;
                    }
                    few.count = 0;
                }
            }
        }
        if few.count != 0 && !full {
            // Behind the last whatever was there: vertices of the mesh, or
            // the one of number 0.
            table.add(&mesh, &few);
        }
        ((at + COUNT) as *mut i32).write(table.next as i32);
    }
}

const CODE: [Code; 4] = [
    Code(DRAW, 0x4de_98ac, "9aa3fde8af3ee4078e61a9a4fcc93b40f03626511953e5289f3013a6c29a4d9a"),
    Code(0x4de_98b0, 0x4de_9efb, "6e1603a0c1ac700a31ffadc94a979ad812c18e33edf528c830f9dc290369f19d"),
    Code(COVERS, 0x4de_a0e1, "e01277960c17c8bb1276c31dbd3b81ef98dcd3c4557683a8175874934fc06a61"),
    Code(0x4de_a0f0, 0x4de_a189, "b396c535692eecc97a55be6a81deeb6eafe09a98f937b45b1daeeb2db579e617"),
];
/// `push r15; push r14; push r13`.
const ENTRY: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static COVERS_AT: AtomicUsize = AtomicUsize::new(0);

unsafe extern "win64" fn hook(
    at: usize,
    vertices: *const f32,
    indices: *const u8,
    count: i32,
    used: i32,
    clipped: bool,
) {
    unsafe {
        let theirs = title::<Draw>(&ORIGINAL);
        if clipped || !ITEM.on() {
            return theirs(at, vertices, indices, count, used, clipped);
        }
        let covers = title::<Covers>(&COVERS_AT);
        let ours = |at: usize| draw(at, vertices, indices, count, used, covers);
        if CHECK.due() {
            return check(at, ours, |at| theirs(at, vertices, indices, count, used, clipped));
        }
        ours(at);
    }
}

/// A picture's bytes. The copy the checks run on is one for all threads and
/// is there from the start: a title thread neither waits nor allocates here.
#[repr(C, align(64))]
struct Copied([u8; SIZE]);

static COPY: Mutex<Copied> = Mutex::new(Copied([0; SIZE]));

/// Runs `ours` on the picture at `at` and `theirs` on a copy of it; ours
/// alone if another thread compares at the moment.
#[cold]
unsafe fn check(at: usize, ours: impl FnOnce(usize), theirs: impl FnOnce(usize)) {
    let mut copy = match COPY.try_lock() {
        Ok(copy) => copy,
        Err(TryLockError::Poisoned(copy)) => copy.into_inner(),
        Err(TryLockError::WouldBlock) => return ours(at),
    };
    // SAFETY: the title's picture, that long.
    copy.0.copy_from_slice(unsafe { std::slice::from_raw_parts(at as *const u8, SIZE) });
    theirs(copy.0.as_mut_ptr() as usize);
    ours(at);
    // SAFETY: as above.
    let mine = unsafe { std::slice::from_raw_parts(at as *const u8, SIZE) };
    checked(&CHECK, mine == copy.0, || differ(mine, &copy.0));
}

/// Where two pictures first differ.
fn differ(mine: &[u8], theirs: &[u8]) -> String {
    let first = mine.iter().zip(theirs).position(|(a, b)| a != b).unwrap_or(0) & !3;
    let word = |of: &[u8], at: usize| u32::from_le_bytes(std::array::from_fn(|i| of[at + i]));
    format!(
        "(first: at {first:#x} ours {:#x}, the title's {:#x}; triangles {} and {})",
        word(mine, first), word(theirs, first), word(mine, COUNT), word(theirs, COUNT)
    )
}

/// # Safety
/// `base` is where the original image is mapped, and no title code runs.
pub(in super::super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    // SAFETY: by contract; the functions were compared.
    unsafe {
        same(base, &CODE)?;
        COVERS_AT.store(base + COVERS, Ordering::Release);
        over(base, DRAW, &ENTRY, hook as *const () as usize, &ORIGINAL)
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::retail::{Aligned, Random, time};
    use super::super::bench::{self, between, one_of};
    use super::*;

    fn at<F: Copy>(image: usize, rva: usize) -> F {
        // SAFETY: the function's type, by the caller.
        unsafe { std::mem::transmute_copy(&(image + rva)) }
    }

    /// What one call is given.
    struct Case {
        vertices: Aligned<f32>,
        indices: Vec<u8>,
    }

    /// An empty picture with a matrix, or one that hands points through.
    fn picture(random: &mut Random, through: bool) -> Aligned<u32> {
        let mut picture = Aligned::new([0u32; SIZE / 4]);
        for word in picture.iter_mut() {
            *word = random.next() as u32;
        }
        let matrix: [[f32; 4]; 4] = if through {
            [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]
        } else {
            // A camera at the origin: right, up and ahead by columns.
            let axes = bench::axes(random);
            let zoom = between(random, 0.7, 3.0);
            let to: [[f32; 3]; 4] = [
                std::array::from_fn(|i| axes[0][i] * 64.0 * zoom + axes[2][i] * 64.0),
                std::array::from_fn(|i| axes[1][i] * -64.0 * zoom + axes[2][i] * 36.0),
                axes[2],
                axes[2],
            ];
            std::array::from_fn(|i| if i == 3 { [0.0, 0.0, 0.1, 0.0] } else { std::array::from_fn(|k| to[k][i]) })
        };
        for (i, value) in matrix.into_iter().flatten().enumerate() {
            picture[MATRIX / 4 + i] = value.to_bits();
        }
        let depth = if through { 1.0f32 } else { one_of(random, &[1.0, 0.001, 0.37]) };
        picture[DEPTH / 4] = depth.to_bits();
        picture[LIMIT / 4] = one_of(random, &[0.5f32, 30.0, 400.0, f32::MAX]).to_bits();
        picture[RULES / 4] = random.below(8) as u32;
        let first = one_of(random, &[0, 0, 5, 0x600, 0x6f0, 0x6fc, 0x6fd, 0x6fe, 0x700]) as u32;
        picture[COUNT / 4] = first;
        for tile in 0..12 {
            // As if some of the triangles there had gone to each list.
            let large = random.below(first as usize / 2 + 1) as u32;
            picture[tile] = large;
            picture[SMALL / 4 + tile] = 0x6ff - random.below(first as usize / 2 + 1) as u32;
        }
        picture
    }

    /// Triangles before a camera of [`picture`]'s, or right on the picture.
    fn case(random: &mut Random, picture: &[u32], through: bool) -> Case {
        let most = one_of(random, &[30, 30, 30, 30, 30, 30, 30, 254]);
        let count = 3 + random.below(most);
        let row = |i: usize| -> [f32; 3] { std::array::from_fn(|k| f32::from_bits(picture[MATRIX / 4 + k * 4 + i])) };
        let (ahead, across, down) = (row(3), row(0), row(1));
        let size = one_of(random, &[0.3f32, 1.0, 2.0, 4.0, 20.0, 90.0, 400.0]);
        let mut points: Vec<[f32; 4]> = Vec::new();
        let middle = [between(random, -20.0, 148.0), between(random, -20.0, 92.0)];
        let away = one_of(random, &[0.3f32, 3.0, 50.0, 900.0, 6000.0]);
        while points.len() < count {
            let near = points.last().copied();
            let mut on: [f32; 2] = std::array::from_fn(|i| middle[i] + between(random, -size, size));
            if random.below(4) == 0 {
                // Borders of tiles, of pixels and their middles.
                let step = one_of(random, &[0.5f32, 1.0, 8.0, 24.0, 32.0]);
                on = on.map(|v| (v / step).round() * step);
            }
            let away = away * between(random, 0.6, 1.6);
            let point = if through {
                [on[0], on[1], away, 1.0]
            } else {
                // The point of the world that falls there, near enough.
                let part = |of: &[f32; 3], less: f32| -> [f32; 3] { std::array::from_fn(|i| of[i] - ahead[i] * less) };
                let (right, low) = (part(&across, 64.0), part(&down, 36.0));
                let long = |v: &[f32; 3]| v.iter().map(|v| v * v).sum::<f32>();
                let (x, y) = ((on[0] - 64.0) * away / long(&right), (on[1] - 36.0) * away / long(&low));
                let at: [f32; 3] = std::array::from_fn(|i| ahead[i] * away + right[i] * x + low[i] * y);
                [at[0], at[1], at[2], 1.0]
            };
            points.push(match (random.below(12), near) {
                // The same again, or in a line with the last.
                (0, Some(near)) => near,
                (1, Some(near)) => [near[0], point[1], near[2], 1.0],
                _ => point,
            });
        }
        let triangles = one_of(random, &[1, 2, 7, 8, 9, 12, 12, 12, 16, 40, 200]);
        let mut indices: Vec<u8> = (0..triangles * 3).map(|_| random.below(count) as u8).collect();
        if random.below(6) == 0 {
            // Not a whole number of triangles: what the title makes of it.
            indices.extend([0, 1, 2]);
        }
        Case { vertices: Aligned::new(points.into_iter().flatten()), indices }
    }

    /// Runs both over the same calls, a few to a picture, and compares all
    /// of the picture.
    fn cases(seed: u64, pictures: usize, mut run: impl FnMut(&mut Aligned<u32>, &mut Aligned<u32>, &Case, i32)) {
        let mut random = Random(seed);
        for _ in 0..pictures {
            let through = random.below(3) == 0;
            let mut mine = picture(&mut random, through);
            let mut theirs = mine.clone();
            for _ in 0..4 {
                let case = case(&mut random, &mine, through);
                let count = case.indices.len() as i32 - random.below(3) as i32;
                run(&mut mine, &mut theirs, &case, count);
            }
        }
    }

    fn bytes(picture: &Aligned<u32>) -> &[u8] {
        // SAFETY: the same memory as bytes.
        unsafe { std::slice::from_raw_parts(picture.as_ptr().cast(), SIZE) }
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn the_picture_is_the_titles() {
        let image = bench::title();
        // SAFETY: the test's copy of the image.
        unsafe { same(image, &CODE) }.unwrap();
        let covers = at::<Covers>(image, COVERS);
        let (mut tried, mut kept, mut small, mut full) = (0, 0, 0, 0);
        cases(0x4de_9760, 40_000, |mine, theirs, case, count| {
            let used = (case.vertices.len() / 4) as i32;
            let before = (mine[COUNT / 4], mine[SMALL / 4..SMALL / 4 + 12].to_vec());
            // SAFETY: a picture and a mesh of the test's.
            unsafe {
                at::<Draw>(image, DRAW)(theirs.as_mut_ptr() as usize, case.vertices.as_ptr(), case.indices.as_ptr(), count, used, false);
                draw(mine.as_mut_ptr() as usize, case.vertices.as_ptr(), case.indices.as_ptr(), count, used, covers);
            }
            assert!(bytes(mine) == bytes(theirs), "{}", differ(bytes(mine), bytes(theirs)));
            tried += count as usize / 3;
            kept += (mine[COUNT / 4] - before.0) as usize;
            small += usize::from(mine[SMALL / 4..SMALL / 4 + 12] != before.1[..]);
            full += usize::from(mine[COUNT / 4] >= 0x6fe);
        });
        println!("triangles {tried}, kept {kept}; calls with small ones {small}, on a full picture {full}");
        assert!(tried > 1_000_000 && kept > 200_000 && small > 5_000 && full > 5_000, "{tried} {kept} {small} {full}");
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn the_check_tells_a_wrong_answer() {
        bench::switch_on();
        let image = bench::map();
        // SAFETY: this test's own copy of the image.
        unsafe { install(image, 0) }.unwrap();
        let mut told = Vec::new();
        let mut wrong = 0;
        cases(5, 300, |mine, theirs, case, count| {
            let used = (case.vertices.len() / 4) as i32;
            let (vertices, indices) = (case.vertices.as_ptr(), case.indices.as_ptr());
            // SAFETY: as above; one image has the hook, the other is as it was.
            unsafe {
                at::<Draw>(bench::title(), DRAW)(theirs.as_mut_ptr() as usize, vertices, indices, count, used, false);
                at::<Draw>(image, DRAW)(mine.as_mut_ptr() as usize, vertices, indices, count, used, false);
                assert!(bytes(mine) == bytes(theirs), "{}", differ(bytes(mine), bytes(theirs)));
                told.extend(bench::told());
                // One bit of the last thing written, wherever the title wrote.
                let before = theirs.clone();
                let run = |at_: usize| at::<Draw>(bench::title(), DRAW)(at_, vertices, indices, count, used, false);
                let place = COUNT / 4 + wrong % 2 * (RECORDS - COUNT) / 4;
                let mut theirs = before;
                check(theirs.as_mut_ptr() as usize, |at| { run(at); *((at + place * 4) as *mut u32) ^= 1; }, run);
                assert_eq!(bench::told(), [false]);
                wrong += 1;
            }
        });
        assert!(told.len() >= 15 && told.iter().all(|&same| same), "{}", told.len());
    }

    #[test]
    #[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn times() {
        let image = bench::title();
        let covers = at::<Covers>(image, COVERS);
        let mut random = Random(11);
        // The boxes the title draws: eight corners, twelve triangles, before
        // a camera; and shapes of many triangles.
        const BOX: [u8; 36] = [
            0, 1, 2, 0, 2, 3, 4, 6, 5, 4, 7, 6, 0, 4, 5, 0, 5, 1, 1, 5, 6, 1, 6, 2, 2, 6, 7, 2, 7, 3, 3, 7, 4, 3, 4, 0,
        ];
        for (what, size) in [("boxes, large", 30.0f32), ("boxes, small", 2.0), ("boxes, beside the picture", 8.0)] {
            let mut empty = picture(&mut random, false);
            empty[COUNT / 4] = 0;
            empty[RULES / 4] = 7;
            for tile in 0..12 {
                empty[tile] = 0;
                empty[SMALL / 4 + tile] = 0x6ff;
            }
            let row = |i: usize| -> [f32; 3] { std::array::from_fn(|k| f32::from_bits(empty[MATRIX / 4 + k * 4 + i])) };
            let (ahead, across, down) = (row(3), row(0), row(1));
            let boxes: Vec<Aligned<f32>> = (0..100)
                .map(|_| {
                    let away = between(&mut random, 40.0, 60.0);
                    let beside = if what.ends_with("picture") { 2.6 } else { 0.0 };
                    let (x, y) = (between(&mut random, -0.8, 0.8) + beside, between(&mut random, -0.5, 0.5));
                    let unit = |v: [f32; 3], less: f32| -> [f32; 3] {
                        let v: [f32; 3] = std::array::from_fn(|i| v[i] - ahead[i] * less);
                        let long = v.iter().map(|v| v * v).sum::<f32>().sqrt();
                        v.map(|v| v / long)
                    };
                    let (right, low) = (unit(across, 64.0), unit(down, 36.0));
                    let middle: [f32; 3] = std::array::from_fn(|i| (ahead[i] + right[i] * x + low[i] * y) * away);
                    let half: [f32; 3] = std::array::from_fn(|_| between(&mut random, 0.3, 1.0) * size * away / 200.0);
                    Aligned::new((0..8).flat_map(|i| {
                        let side = |k: usize, on: bool| if on { half[k] } else { -half[k] };
                        let corner = [side(0, matches!(i & 3, 1 | 2)), side(1, i & 3 >= 2), side(2, i >= 4)];
                        [middle[0] + corner[0], middle[1] + corner[1], middle[2] + corner[2], 1.0]
                    }).collect::<Vec<f32>>())
                })
                .collect();
            let mut on = empty.clone();
            let mut run = |f: &dyn Fn(usize, *const f32)| {
                time(|| {
                    // Only the ends of the lists have to be put back.
                    on[..0x40].copy_from_slice(&empty[..0x40]);
                    boxes.iter().for_each(|b| f(on.as_mut_ptr() as usize, b.as_ptr()));
                }) / 100.0
            };
            // SAFETY: as above.
            let theirs = run(&|at_, v| unsafe { at::<Draw>(image, DRAW)(at_, v, BOX.as_ptr(), 36, 8, false) });
            // SAFETY: as above.
            let ours = run(&|at_, v| unsafe { draw(at_, v, BOX.as_ptr(), 36, 8, covers) });
            println!("occluders, {what}: title {theirs:.0} ns a box, ours {ours:.0} ns; {} kept of 1200", on[COUNT / 4]);
        }
    }
}
