//! `views`: the test of a block's objects against one view (0x96f50).
//!
//! The title packs the objects that pass a view's first tests into arrays of
//! its own, goes over those once for each further test (planes, spheres,
//! lists, lamps, grids, occluders), four at a time, and puts the answers back
//! by index: the bit of the view in the words `hidden` and, behind an
//! occluder, `hits`. Ours computes the same comparisons where the objects
//! lie, eight at a time, and stops at a group when all of it is hidden.
//!
//! Which tests a view has is in its flags and the block's. Three kinds are
//! ours ([`plain`], [`camera`], [`distant`]); a view with a flag none of them
//! knows goes to the title's code, as do blocks of more than [`ROWS`].
//!
//! Every number is computed from the same fields in the same order as in the
//! title's code, so the rounding is the same too. The rows between the last
//! object and the next multiple of four get what the title gives them.
//!
//! Only the one call of the function is redirected: nothing inside it is
//! changed, so `objects`, which replaces three of its loops, may be placed
//! before or after this, or not at all. The code compared at the install
//! leaves those loops out.
//!
//! Adapted from GPL-3.0 code of another project.

use std::arch::x86_64::*;
use std::cell::UnsafeCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use caipi_gpu::title_tasks::{Check, Count};

use super::{Code, Item, Share, checked, read, same};

mod camera;
mod distant;
mod plain;

static ITEM: Item = Item::new("views");
static CHECK: Check = Check::new("views", 64);
static SHARE: Share = Share { ours: Count::new("views tested"), left: Count::new("views left to the title") };
/// Where the image is mapped.
static BASE: AtomicUsize = AtomicUsize::new(0);

const TEST: usize = 0x9_6f50;
const CALL: usize = 0x4f2_c80b;

/// More objects than this in a block are left to the title (it has at most
/// that many, 12/23).
const ROWS: usize = 320;

/// Fields of a view.
const PLANES: usize = 0x90;
const SIDES: usize = 0x80;
const SIGNS: usize = 0x290;
const NEAR: usize = 0x580;
const LIMIT: usize = 0x5d0;
const EYE: usize = 0x610;
const FLAGS: usize = 0x708;
const LISTS: usize = 0x710;
const ID: usize = 0x718;
const TAGGED: usize = 0x720;
const CLASS: usize = 0x722;
const TIERS: usize = 0x726;
const RANGES: usize = 0x72c;
const SHAPE: usize = 0x7e0;

/// Fields of the block's context.
const SCENE: usize = 0x8;
const BLOCK_EYE: usize = 0x240;
const BLOCK: usize = 0x264;
const DEPTHS: usize = 0x270;

type Test = unsafe extern "win64" fn(usize, usize, *const Rows, u32, usize, u32);

/// The objects of a block, an array an attribute, from 32-byte boundaries and
/// readable up to a multiple of four.
#[repr(C)]
#[derive(Clone, Copy)]
struct Rows {
    header: usize,
    handles: *const usize,
    links: *const f32,
    ranges: *const f32,
    shapes: *const u32,
    tags: *const u32,
    ids: *const u32,
    center: [*const f32; 3],
    extent: [*const f32; 3],
    radius: *const f32,
    rest: [usize; 3],
    near: *const f32,
    distance: *const f32,
    channels: *const u32,
    flags: *mut u32,
    hits: *mut u64,
    hidden: *mut u64,
    local: *const u32,
    indices: *const u32,
}

const _: () = {
    assert!(std::mem::offset_of!(Rows, shapes) == 0x20);
    assert!(std::mem::offset_of!(Rows, center) == 0x38);
    assert!(std::mem::offset_of!(Rows, radius) == 0x68);
    assert!(std::mem::offset_of!(Rows, near) == 0x88);
    assert!(std::mem::offset_of!(Rows, flags) == 0xa0);
    assert!(std::mem::offset_of!(Rows, local) == 0xb8);
    assert!(std::mem::size_of::<Rows>() == 0xc8);
};

/// The title's function at `rva`; `F` is its type.
#[inline(always)]
unsafe fn at<F: Copy>(rva: usize) -> F {
    const { assert!(size_of::<F>() == size_of::<usize>()) };
    // SAFETY: by contract; the install stored the base.
    unsafe { std::mem::transmute_copy(&(BASE.load(Ordering::Relaxed) + rva)) }
}

type Lanes = [__m256; 3];

#[inline(always)]
fn all(value: f32) -> __m256 {
    unsafe { _mm256_set1_ps(value) }
}

#[inline(always)]
fn or(a: __m256i, b: __m256i) -> __m256i {
    unsafe { _mm256_or_si256(a, b) }
}

/// Whether `value` has under `mask` the bits `wanted`, lane by lane.
#[inline(always)]
fn is(value: __m256i, mask: i32, wanted: i32) -> __m256i {
    unsafe {
        let part = _mm256_and_si256(value, _mm256_set1_epi32(mask));
        _mm256_cmpeq_epi32(part, _mm256_set1_epi32(wanted))
    }
}

/// Whether `value` has none of the bits `wanted`, lane by lane.
#[inline(always)]
fn lacks(value: __m256i, wanted: __m256i) -> __m256i {
    unsafe { _mm256_cmpeq_epi32(_mm256_and_si256(value, wanted), _mm256_setzero_si256()) }
}

#[inline(always)]
fn bits(mask: __m256i) -> u32 {
    unsafe { _mm256_movemask_ps(_mm256_castsi256_ps(mask)) as u32 }
}

/// `a > b`, true also where one is not a number, as the title compares.
#[inline(always)]
fn past(a: __m256, b: __m256) -> __m256 {
    unsafe { _mm256_cmp_ps::<_CMP_NLE_US>(a, b) }
}

/// The square of the length of `at`, in the title's order.
#[inline(always)]
fn square(at: Lanes) -> __m256 {
    unsafe {
        let sum = _mm256_mul_ps(at[0], at[0]);
        let sum = _mm256_fmadd_ps(at[1], at[1], sum);
        _mm256_fmadd_ps(at[2], at[2], sum)
    }
}

#[inline(always)]
fn less(a: &Lanes, b: &Lanes) -> Lanes {
    unsafe { [_mm256_sub_ps(a[0], b[0]), _mm256_sub_ps(a[1], b[1]), _mm256_sub_ps(a[2], b[2])] }
}

#[inline(always)]
fn absolute(value: __m256) -> __m256 {
    unsafe { _mm256_and_ps(_mm256_castsi256_ps(_mm256_set1_epi32(0x7fff_ffff)), value) }
}

/// How far `away` from the middle of a box is outside of it, an axis.
#[inline(always)]
fn outside(away: __m256, extent: __m256) -> __m256 {
    unsafe { _mm256_max_ps(_mm256_sub_ps(absolute(away), extent), _mm256_setzero_ps()) }
}

/// The four numbers the title takes for four objects at a time.
#[inline(always)]
unsafe fn four(at: usize) -> __m256 {
    unsafe { _mm256_broadcast_ps(&*(at as *const __m128)) }
}

#[inline(always)]
unsafe fn splats(at: usize) -> Lanes {
    unsafe {
        let one = |i: usize| _mm256_broadcast_ss(&*((at + i * 4) as *const f32));
        [one(0), one(1), one(2)]
    }
}

/// Eight values of a column, or, where it may end behind them, four.
#[inline(always)]
unsafe fn floats<const EIGHT: bool>(from: *const f32) -> __m256 {
    unsafe { if EIGHT { _mm256_loadu_ps(from) } else { _mm256_zextps128_ps256(_mm_loadu_ps(from)) } }
}

#[inline(always)]
unsafe fn words<const EIGHT: bool>(from: *const u32) -> __m256i {
    unsafe {
        if EIGHT { _mm256_loadu_si256(from.cast()) } else { _mm256_zextsi128_si256(_mm_loadu_si128(from.cast())) }
    }
}

struct Boxes {
    center: Lanes,
    extent: Lanes,
}

impl Boxes {
    #[inline(always)]
    unsafe fn of<const EIGHT: bool>(rows: &Rows, at: usize) -> Boxes {
        unsafe {
            let part = |column: *const f32| floats::<EIGHT>(column.add(at));
            Boxes {
                center: [part(rows.center[0]), part(rows.center[1]), part(rows.center[2])],
                extent: [part(rows.extent[0]), part(rows.extent[1]), part(rows.extent[2])],
            }
        }
    }
}

/// A sphere, and the square of its radius.
struct Ball {
    center: Lanes,
    reach: __m256,
}

impl Ball {
    #[inline(always)]
    unsafe fn of(at: usize) -> Ball {
        unsafe {
            let radius = four(at + 0x30);
            Ball { center: [four(at), four(at + 0x10), four(at + 0x20)], reach: _mm256_mul_ps(radius, radius) }
        }
    }

    /// The square of the distance to each box.
    #[inline(always)]
    fn away(&self, boxes: &Boxes) -> __m256 {
        let away = less(&self.center, &boxes.center);
        square([
            outside(away[0], boxes.extent[0]),
            outside(away[1], boxes.extent[1]),
            outside(away[2], boxes.extent[2]),
        ])
    }
}

/// Which boxes lie wholly beyond a plane: `turn` has the signs that take the
/// middle of a box to its corner farthest back along `normal`.
#[inline(always)]
fn beyond(boxes: &Boxes, normal: &Lanes, turn: &Lanes, edge: __m256) -> __m256 {
    unsafe {
        let corner = |i: usize| _mm256_add_ps(boxes.center[i], _mm256_xor_ps(boxes.extent[i], turn[i]));
        let far = _mm256_mul_ps(corner(1), normal[1]);
        let far = _mm256_fmadd_ps(corner(0), normal[0], far);
        let far = _mm256_fmadd_ps(corner(2), normal[2], far);
        _mm256_cmp_ps::<_CMP_LT_OS>(_mm256_xor_ps(all(-0.0), edge), far)
    }
}

/// What a view wants of an object before all else.
struct Filter {
    tier: __m256i,
    class: __m256i,
    tag: __m256i,
}

impl Filter {
    #[inline(always)]
    unsafe fn of(view: usize) -> Filter {
        unsafe {
            Filter {
                tier: _mm256_set1_epi32(i32::from(read::<u8>(view + TIERS)) << 23),
                class: _mm256_set1_epi32(1 << (read::<u8>(view + CLASS) & 31)),
                tag: _mm256_set1_epi32(i32::from(read::<u16>(view + TAGGED)) << 12),
            }
        }
    }

    #[inline(always)]
    fn drops(&self, shapes: __m256i, tags: __m256i) -> __m256i {
        unsafe {
            let open = _mm256_cmpgt_epi32(tags, _mm256_set1_epi32(-1));
            or(or(open, lacks(shapes, self.tier)), or(lacks(tags, self.class), lacks(tags, self.tag)))
        }
    }
}

/// How near and how far a view shows objects, by their tier.
struct Tiers {
    near: __m256,
    far: __m256,
    /// Whether the view asks it of class 9 too.
    always: __m256i,
}

impl Tiers {
    #[inline(always)]
    unsafe fn of(view: usize) -> Tiers {
        unsafe {
            // Pairs of the least and the most; the seventh stands for the
            // eighth too.
            let low = _mm256_loadu_ps((view + RANGES) as *const f32);
            let last = _mm_castpd_ps(_mm_loaddup_pd((view + RANGES + 0x30) as *const f64));
            let high = _mm256_set_m128(last, _mm_loadu_ps((view + RANGES + 0x20) as *const f32));
            let order = _mm256_setr_epi32(0, 1, 4, 5, 2, 3, 6, 7);
            let even = _mm256_permutevar8x32_ps(_mm256_shuffle_ps::<0x88>(low, high), order);
            let odd = _mm256_permutevar8x32_ps(_mm256_shuffle_ps::<0xdd>(low, high), order);
            let tiers = i32::from(read::<u8>(view + TIERS)) << 23;
            let always = tiers == 0x7f80_0000 || tiers < 0x4000_0000;
            Tiers { near: even, far: odd, always: _mm256_set1_epi32(-i32::from(always)) }
        }
    }

    /// The least and the most of each object.
    #[inline(always)]
    fn pick(&self, shapes: __m256i) -> (__m256, __m256) {
        unsafe {
            let tier = _mm256_srli_epi32::<20>(shapes);
            (_mm256_permutevar8x32_ps(self.near, tier), _mm256_permutevar8x32_ps(self.far, tier))
        }
    }

    /// Those it is not asked of.
    #[inline(always)]
    fn spared(&self, shapes: __m256i) -> __m256i {
        unsafe { _mm256_andnot_si256(self.always, is(shapes, 0xf_0000, 0x9_0000)) }
    }
}

/// A group of rows to look at: eight, or four at the end of the columns.
struct Group {
    at: usize,
    /// The lanes that are objects.
    valid: u32,
    /// The lanes not hidden from the view yet, objects or not.
    open: u32,
    was: [__m256i; 2],
}

/// The rows of a block and the bit of the view.
struct Table<'a> {
    rows: &'a Rows,
    bit: u64,
    wide: __m256i,
}

impl<'a> Table<'a> {
    #[inline(always)]
    unsafe fn of(rows: &'a Rows, view: usize) -> Table<'a> {
        let bit = 1u64 << (unsafe { read::<u8>(view + ID) } & 63);
        Table { rows, bit, wide: unsafe { _mm256_set1_epi64x(bit as i64) } }
    }

    /// `None` where all is hidden already.
    #[inline(always)]
    unsafe fn group<const EIGHT: bool>(&self, at: usize, valid: u32) -> Option<Group> {
        unsafe {
            let hidden = self.rows.hidden.add(at).cast::<__m256i>();
            let open = |was: __m256i| {
                let clear = _mm256_cmpeq_epi64(_mm256_and_si256(was, self.wide), _mm256_setzero_si256());
                _mm256_movemask_pd(_mm256_castsi256_pd(clear)) as u32
            };
            let first = _mm256_loadu_si256(hidden);
            let (second, open) = if EIGHT {
                let second = _mm256_loadu_si256(hidden.add(1));
                (second, open(first) | open(second) << 4)
            } else {
                (first, open(first))
            };
            (open != 0).then_some(Group { at, valid, open, was: [first, second] })
        }
    }

    /// Hides the objects of `gone`, and of the other lanes those of `first`,
    /// which is what the title's first tests say, of any row. The objects
    /// left.
    #[inline(always)]
    unsafe fn hide<const EIGHT: bool>(&self, group: &Group, first: __m256i, gone: __m256i) -> u32 {
        unsafe {
            let mut mask = gone;
            if group.valid != 0xff {
                let lanes = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
                let valid = _mm256_cmpgt_epi32(_mm256_set1_epi32(group.valid.trailing_ones() as i32), lanes);
                mask = _mm256_blendv_epi8(first, gone, valid);
            }
            let hidden = self.rows.hidden.add(group.at).cast::<__m256i>();
            let with = |was: __m256i, mask: __m128i| or(was, _mm256_and_si256(_mm256_cvtepi32_epi64(mask), self.wide));
            _mm256_storeu_si256(hidden, with(group.was[0], _mm256_castsi256_si128(mask)));
            if EIGHT {
                _mm256_storeu_si256(hidden.add(1), with(group.was[1], _mm256_extracti128_si256::<1>(mask)));
            }
            group.open & group.valid & !bits(gone)
        }
    }

    #[inline(always)]
    unsafe fn hide_one(&self, row: usize) {
        unsafe { *self.rows.hidden.add(row) |= self.bit };
    }
}

/// A test of a group of rows.
trait Look {
    unsafe fn look<const EIGHT: bool>(&mut self, at: usize, valid: u32);
}

/// Goes over `count` rows. No column is read behind a multiple of four.
#[inline(always)]
unsafe fn over_rows(count: usize, look: &mut impl Look) {
    unsafe {
        let mut at = 0;
        while at + 8 <= count {
            look.look::<true>(at, 0xff);
            at += 8;
        }
        let valid = (1 << (count - at)) - 1;
        match count - at {
            0 => {}
            1..=4 => look.look::<false>(at, valid),
            _ => look.look::<true>(at, valid),
        }
    }
}

/// The rows left for the tests that go one by one.
struct List {
    rows: [u16; ROWS],
    len: usize,
}

impl List {
    /// Its rows are written before they are read: `len` says how many are.
    #[inline(always)]
    fn new() -> List {
        List { rows: [0; ROWS], len: 0 }
    }

    #[inline(always)]
    fn add(&mut self, at: usize, mut left: u32) {
        while left != 0 {
            self.rows[self.len] = (at + left.trailing_zeros() as usize) as u16;
            self.len += 1;
            left &= left - 1;
        }
    }

    /// Hides those the view's list names: objects of a shape by their
    /// number in it.
    #[inline(always)]
    unsafe fn exclude(&mut self, table: &Table, context: usize, view: usize) {
        unsafe {
            let lists = read::<usize>(view + LISTS);
            if lists == 0 {
                return;
            }
            let shape = read::<usize>(context + 0x1e0);
            let first = read::<u32>(context + 0x1ec);
            let entries = read::<usize>(lists);
            for i in 0..usize::from(read::<u16>(lists + 8)) {
                let entry = entries + i * 0x10;
                let index = read::<u32>(entry + 8);
                if read::<usize>(entry) != shape || index < first {
                    continue;
                }
                let mut left = 0;
                for at in 0..self.len {
                    let row = self.rows[at];
                    if table.rows.local.add(usize::from(row)).read() == index - first {
                        table.hide_one(usize::from(row));
                    } else {
                        self.rows[left] = row;
                        left += 1;
                    }
                }
                self.len = left;
            }
        }
    }
}

/// Tests the block against the view, if it is of a kind that is ours; else
/// nothing is changed and the answer is false.
#[target_feature(enable = "avx2,fma,bmi1,bmi2,lzcnt,popcnt")]
unsafe fn test(context: usize, rows: &Rows, count: usize, view: usize, channels: u32) -> bool {
    unsafe {
        // For view 63 the title takes a sign for a comparison: see `objects`.
        if count == 0 || count > ROWS || read::<u8>(view + ID) & 63 == 63 {
            return false;
        }
        plain::test(context, rows, count, view, channels)
            || camera::test(context, rows, count, view)
            || distant::test(context, rows, count, view, channels)
    }
}

unsafe extern "win64" fn hook(
    context: usize,
    out: usize,
    rows: *const Rows,
    count: u32,
    view: usize,
    channels: u32,
) {
    unsafe {
        if ITEM.on() {
            if CHECK.due() {
                return check(context, out, &*rows, count, view, channels, |rows| {
                    test(context, rows, count as usize, view, channels)
                });
            }
            let done = test(context, &*rows, count as usize, view, channels);
            SHARE.add(done);
            if done {
                return;
            }
        }
        at::<Test>(TEST)(context, out, rows, count, view, channels);
    }
}

/// The columns a test writes, as they were before it.
#[repr(C, align(32))]
struct Written {
    hidden: [u64; ROWS],
    hits: [u64; ROWS],
    flags: [u32; ROWS],
}

struct Shelf(UnsafeCell<Written>);
// SAFETY: used under `LOCK` only.
unsafe impl Sync for Shelf {}
static SHELF: Shelf = Shelf(UnsafeCell::new(Written { hidden: [0; ROWS], hits: [0; ROWS], flags: [0; ROWS] }));
static LOCK: Mutex<()> = Mutex::new(());

/// `ours` where the title's would write, and the title's into a copy of the
/// three columns made before; what else it writes is its own scratch.
/// Neither waits nor allocates: while another thread compares, ours goes
/// without.
#[cold]
unsafe fn check(
    context: usize,
    out: usize,
    rows: &Rows,
    count: u32,
    view: usize,
    channels: u32,
    ours: impl FnOnce(&Rows) -> bool,
) {
    unsafe {
        let theirs = || at::<Test>(TEST)(context, out, rows, count, view, channels);
        // The title's four at a time.
        let all = (count as usize).next_multiple_of(4);
        let (true, Ok(_held)) = (all <= ROWS, LOCK.try_lock()) else {
            if !ours(rows) {
                theirs();
            }
            return;
        };
        let shelf = &mut *SHELF.0.get();
        std::ptr::copy_nonoverlapping(rows.hidden, shelf.hidden.as_mut_ptr(), all);
        std::ptr::copy_nonoverlapping(rows.hits, shelf.hits.as_mut_ptr(), all);
        std::ptr::copy_nonoverlapping(rows.flags, shelf.flags.as_mut_ptr(), all);
        if !ours(rows) {
            return theirs();
        }
        let copy = Rows {
            hidden: shelf.hidden.as_mut_ptr(),
            hits: shelf.hits.as_mut_ptr(),
            flags: shelf.flags.as_mut_ptr(),
            ..*rows
        };
        at::<Test>(TEST)(context, out, &copy, count, view, channels);
        let longs = |ours: *mut u64, theirs: &[u64; ROWS]| {
            std::slice::from_raw_parts(ours, all).iter().zip(theirs).position(|(a, b)| a != b)
        };
        let hidden = longs(rows.hidden, &shelf.hidden);
        let hits = longs(rows.hits, &shelf.hits);
        let flags = std::slice::from_raw_parts(rows.flags, all).iter().zip(&shelf.flags).position(|(a, b)| a != b);
        checked(&CHECK, (hidden, hits, flags) == (None, None, None), || {
            let row = hidden.or(hits).or(flags).unwrap_or(0);
            let place = |at: [*const f32; 3]| at.map(|column| column.add(row).read());
            format!(
                "(first: view flags {:#x}, id {}, block flags {:#x}, row {row} of {count}; hidden {:#x}, the title's {:#x}; \
                 hits {:#x}, the title's {:#x}; middle {:?}, extent {:?}, shape {:#x}, tags {:#x})",
                read::<u64>(view + FLAGS),
                read::<u8>(view + ID) & 63,
                read::<u32>(context + BLOCK),
                rows.hidden.add(row).read(),
                shelf.hidden[row],
                rows.hits.add(row).read(),
                shelf.hits[row],
                place(rows.center),
                place(rows.extent),
                rows.shapes.add(row).read(),
                rows.tags.add(row).read(),
            )
        });
    }
}

/// The function but for the three loops `objects` replaces, and what ours
/// calls of the title's or stands for.
const CODE: [Code; 6] = [
    Code(TEST, 0x9_7daf, "416bcb71259a46367ac0ce9dd9a0cafbdc42546152c59f475d37d6e64664e2f3"),
    Code(0x9_8126, 0x9_88a8, "260053f212891022e356d00f8aaee187d0e4b6fcfcfc2e733f255903191b2817"),
    Code(0x9_8ba7, 0xa_5a2d, "04f2b339d333b255e0194d6f438e03934009e641386d56a021036792412bf3ce"),
    Code(0xa_5a8e, 0xa_dbb1, "44dfbd5a58d0470f95f3166c04047e9c2c9c111f18bf839eda055007f6882b9e"),
    Code(plain::LAMPS, 0x23e_5b5f, "ef04aff0464d0a4d76d88fc8b1d32abfcc0fa3734809e204dd1863a27db5d796"),
    Code(plain::PORTAL, 0x4f3_29a5, "70e149f0fd1eb37ab320d459d5fa64802293cf32cc88d1ad385646db853a04d3"),
];

/// Places the item.
///
/// # Safety
/// `base` is the title's image, mapped; no title thread runs yet.
pub(in super::super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    unsafe {
        same(base, &CODE)?;
        BASE.store(base, Ordering::Relaxed);
        let [a, b, c, d] = (TEST as i32 - CALL as i32 - 5).to_le_bytes();
        caipi_loader::call_site(base + CALL, &[0xe8, a, b, c, d], hook as *const () as usize)
            .map_err(|e| format!("{CALL:#x}: {e}"))
    }
}

#[cfg(test)]
mod tests;
