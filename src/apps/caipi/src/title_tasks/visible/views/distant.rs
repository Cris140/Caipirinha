//! The views of what is far away: ranges by tier and by the topmost bit of
//! an object's tags, one sphere, and how small an object looks.
//!
//! The title hides an object when the angle it fills, an arctangent it calls
//! the C library for, object by object, is not over the least one of its
//! kind. Ours compares the sides of the triangle with the tangent of that
//! angle, a ten-thousandth to each side of it, and calls for the arctangent
//! only between the two.

use super::*;

/// The import `atan2f`.
const ARCTANGENT: usize = 0x679_4620;
/// Settings of the title: how tall an object has to be, and from how far on,
/// squared, one of a group is hidden for being how narrow.
const LEAST_TALL: usize = 0x855_0ab0;
const LEAST_AWAY: usize = 0x855_0ac0;
const LEAST_WIDE: usize = 0x855_0ac4;

/// Of the context: over zero, the title asks how small each part of a block
/// that is not blended looks.
const SPREAD: usize = 0x250;
/// Of a view: how far the objects of each topmost bit are shown, and the
/// least angle of each, in degrees.
const REACHES: usize = 0x764;
const ANGLES: usize = 0x7a0;

/// Flags all of which such a view has, and those that change nothing here.
const WANTED: u64 = 1 << 1 | 1 << 12 | 1 << 13 | 1 << 18 | 1 << 40 | 1 << 41 | 1 << 44;
const IDLE: u64 = 1 << 3 | 1 << 4 | 1 << 7;

/// Flags of a block.
const BLENDED: u32 = 1;
const CHANNELS: u32 = 1 << 2;
const APART: u32 = 1 << 11;
const OPEN: u32 = 1 << 12;
const RANGED: u32 = 1 << 13;

const TIER: i32 = 0x70_0000;
const CLASS: i32 = 0xf_0000;
const GROUP: i32 = 0x3800_0000;
const TAGS: i32 = 0x07ff_f000;

const DEGREES: f32 = 57.295_776;
const AROUND: f32 = 6.283_185_5;

type Arctangent = unsafe extern "win64" fn(f32, f32) -> f32;

struct Distant<'a> {
    table: Table<'a>,
    view: usize,
    filter: Filter,
    tiers: Tiers,
    /// The two places the title measures from.
    eye: Lanes,
    from: Lanes,
    near: Ball,
    around: __m256,
    channels: Option<__m256i>,
    ranged: bool,
    tall: __m256,
    wide: __m256,
    away: __m256,
    /// Under the first the angle is less than the least for sure, over the
    /// second more.
    low: [__m256; 2],
    high: [__m256; 2],
}

/// The tangents of eight angles in degrees, less and more than which an angle
/// is surely less and more; none for those out of 0.001 to 89.
///
/// The polynomial is off by a few 1e-7 of the tangent. A ten-thousandth of
/// it is at 89 degrees still 1.1e-6 of the angle, four times what the title's
/// arctangent (a rounding or two) and its product with 57.29 can be off by,
/// and more for every smaller one.
#[inline(always)]
fn slopes(angles: __m256) -> (__m256, __m256) {
    unsafe {
        let steep = _mm256_cmp_ps::<_CMP_GT_OQ>(angles, all(45.0));
        let part = _mm256_blendv_ps(angles, _mm256_sub_ps(all(90.0), angles), steep);
        let x = _mm256_mul_ps(part, all(std::f32::consts::PI / 180.0));
        let z = _mm256_mul_ps(x, x);
        let sum = _mm256_fmadd_ps(all(9.385_402e-3), z, all(3.119_922_3e-3));
        let sum = _mm256_fmadd_ps(sum, z, all(2.443_013_5e-2));
        let sum = _mm256_fmadd_ps(sum, z, all(5.341_128e-2));
        let sum = _mm256_fmadd_ps(sum, z, all(1.333_879_9e-1));
        let sum = _mm256_fmadd_ps(sum, z, all(3.333_315_7e-1));
        let slope = _mm256_fmadd_ps(_mm256_mul_ps(sum, z), x, x);
        let slope = _mm256_blendv_ps(slope, _mm256_div_ps(all(1.0), slope), steep);
        let known = _mm256_and_ps(
            _mm256_cmp_ps::<_CMP_GT_OQ>(angles, all(0.001)),
            _mm256_cmp_ps::<_CMP_LT_OQ>(angles, all(89.0)),
        );
        let low = _mm256_and_ps(known, _mm256_mul_ps(slope, all(1.0 - 1e-4)));
        let high = _mm256_blendv_ps(all(f32::INFINITY), _mm256_mul_ps(slope, all(1.0 + 1e-4)), known);
        (low, high)
    }
}

/// Of sixteen numbers those at `index`.
#[inline(always)]
fn pick(table: [__m256; 2], index: __m256i) -> __m256 {
    unsafe {
        let low = _mm256_permutevar8x32_ps(table[0], index);
        let high = _mm256_permutevar8x32_ps(table[1], index);
        _mm256_blendv_ps(low, high, _mm256_castsi256_ps(_mm256_slli_epi32::<28>(index)))
    }
}

/// Which of the fifteen tags is the topmost; there is one.
#[inline(always)]
fn topmost(tags: __m256i) -> __m256i {
    unsafe {
        let tags = _mm256_and_si256(tags, _mm256_set1_epi32(TAGS));
        let tags = _mm256_cvtepi32_ps(_mm256_srli_epi32::<12>(tags));
        _mm256_sub_epi32(_mm256_srli_epi32::<23>(_mm256_castps_si256(tags)), _mm256_set1_epi32(127))
    }
}

/// The title's square root.
#[inline(always)]
fn length(square: __m256) -> __m256 {
    unsafe {
        let half = all(-0.5);
        let near = _mm256_rsqrt_ps(square);
        let off = _mm256_mul_ps(_mm256_mul_ps(near, near), square);
        let off = _mm256_fmsub_ps(off, half, half);
        let near = _mm256_fmadd_ps(off, near, near);
        let some = _mm256_cmp_ps::<_CMP_LE_OS>(all(f32::MIN_POSITIVE), square);
        _mm256_and_ps(some, _mm256_mul_ps(near, square))
    }
}

/// Whether the title finds the angle not over `least`.
#[cold]
unsafe fn narrow(size: f32, away: f32, least: f32) -> bool {
    unsafe {
        let arctangent = read::<Arctangent>(BASE.load(Ordering::Relaxed) + ARCTANGENT);
        let turn = if 0.0 <= size { 0.0 } else { AROUND };
        least >= (arctangent(size, away) + turn) * DEGREES
    }
}

/// Objects at any tier but the first and the sixth, of class 4.
#[inline(always)]
fn fourth(shapes: __m256i) -> __m256i {
    unsafe {
        let judged = or(is(shapes, TIER, 0), is(shapes, TIER, 0x50_0000));
        _mm256_andnot_si256(judged, is(shapes, CLASS, 0x4_0000))
    }
}

impl Distant<'_> {
    /// Out of the range of their tier, or of their topmost tag.
    #[inline(always)]
    unsafe fn out(&self, shapes: __m256i, tags: __m256i, ids: __m256i, boxes: &Boxes, radius: __m256) -> __m256i {
        unsafe {
            let zero = _mm256_setzero_ps();
            let (near, far) = self.tiers.pick(shapes);
            let away = square(less(&boxes.center, &self.eye));
            let reach = _mm256_add_ps(far, radius);
            let least = _mm256_sub_ps(near, radius);
            let unset = _mm256_or_ps(past(zero, near), past(zero, far));
            let within = _mm256_and_ps(
                _mm256_cmp_ps::<_CMP_LE_OS>(away, _mm256_mul_ps(least, least)),
                _mm256_cmp_ps::<_CMP_LE_OS>(zero, least),
            );
            let out = _mm256_or_ps(unset, past(away, _mm256_mul_ps(reach, reach)));
            let out = _mm256_castps_si256(_mm256_or_ps(out, within));
            let out = _mm256_and_si256(out, is(ids, 0x4000, 0));
            let out = _mm256_andnot_si256(self.tiers.spared(shapes), out);
            let reaches = |at: usize| _mm256_loadu_ps((self.view + REACHES + at) as *const f32);
            let reach = pick([reaches(0), reaches(0x20)], topmost(tags));
            let reach = _mm256_add_ps(reach, radius);
            let beyond = past(away, _mm256_mul_ps(reach, reach));
            _mm256_andnot_si256(fourth(shapes), or(out, _mm256_castps_si256(beyond)))
        }
    }

    /// Outside the view's sphere, or too low.
    #[inline(always)]
    unsafe fn far(&self, shapes: __m256i, tags: __m256i, boxes: &Boxes, radius: __m256) -> __m256i {
        unsafe {
            let far = past(self.near.away(boxes), self.near.reach);
            let away = square(less(&boxes.center, &self.near.center));
            let reach = _mm256_add_ps(radius, self.around);
            let round = past(away, _mm256_mul_ps(reach, reach));
            let far = _mm256_blendv_ps(far, round, _mm256_castsi256_ps(is(shapes, TIER, 0x40_0000)));
            let kept = _mm256_and_si256(tags, _mm256_set1_epi32(0x0401_e000));
            let kept = _mm256_cmpgt_epi32(kept, _mm256_setzero_si256());
            let kept = or(kept, or(is(tags, GROUP, 0x2000_0000), is(tags, GROUP, 0x1800_0000)));
            let least = _mm256_andnot_ps(_mm256_castsi256_ps(kept), self.tall);
            let tall = _mm256_add_ps(boxes.extent[2], boxes.extent[2]);
            let low = _mm256_cmp_ps::<_CMP_LT_OS>(tall, least);
            _mm256_castps_si256(_mm256_or_ps(far, low))
        }
    }

    /// Of one group of objects, those narrow and far.
    #[inline(always)]
    unsafe fn slight(&self, tags: __m256i, away: __m256, size: __m256) -> __m256i {
        unsafe {
            let small = _mm256_and_ps(
                _mm256_cmp_ps::<_CMP_LT_OS>(size, self.wide),
                _mm256_cmp_ps::<_CMP_LT_OS>(self.away, away),
            );
            _mm256_and_si256(is(tags, GROUP, 0x1000_0000), _mm256_castps_si256(small))
        }
    }

    /// Those of `left` that fill no more than the least angle at `index`.
    #[inline(always)]
    unsafe fn small(&self, left: u32, size: __m256, away: __m256, index: __m256i) -> __m256i {
        unsafe {
            let low = _mm256_mul_ps(away, pick(self.low, index));
            let high = _mm256_mul_ps(away, pick(self.high, index));
            let ahead = _mm256_cmp_ps::<_CMP_LE_OQ>(_mm256_setzero_ps(), _mm256_min_ps(size, away));
            let small = _mm256_and_ps(ahead, _mm256_cmp_ps::<_CMP_LT_OQ>(size, low));
            let large = _mm256_and_ps(ahead, _mm256_cmp_ps::<_CMP_GT_OQ>(size, high));
            let small = _mm256_castps_si256(small);
            let mut unsure = left & !bits(or(small, _mm256_castps_si256(large)));
            if unsure == 0 {
                return small;
            }
            let lanes = |value: __m256| std::mem::transmute::<__m256, [f32; 8]>(value);
            let (size, away) = (lanes(size), lanes(away));
            let index = std::mem::transmute::<__m256i, [i32; 8]>(index);
            let mut found = [0i32; 8];
            while unsure != 0 {
                let i = unsure.trailing_zeros() as usize;
                unsure &= unsure - 1;
                let least = read::<f32>(self.view + ANGLES + index[i] as usize * 4);
                found[i] = -i32::from(narrow(size[i], away[i], least));
            }
            or(small, _mm256_loadu_si256(found.as_ptr().cast()))
        }
    }
}

impl Look for Distant<'_> {
    #[inline(always)]
    unsafe fn look<const EIGHT: bool>(&mut self, at: usize, valid: u32) {
        unsafe {
            let rows = self.table.rows;
            let Some(group) = self.table.group::<EIGHT>(at, valid) else {
                return;
            };
            let shapes = words::<EIGHT>(rows.shapes.add(at));
            let tags = words::<EIGHT>(rows.tags.add(at));
            let mut first = self.filter.drops(shapes, tags);
            if bits(first) & group.open == group.open {
                self.table.hide::<EIGHT>(&group, first, first);
                return;
            }
            let boxes = Boxes::of::<EIGHT>(rows, at);
            let radius = floats::<EIGHT>(rows.radius.add(at));
            let ids = words::<EIGHT>(rows.ids.add(at));
            first = or(first, self.out(shapes, tags, ids, &boxes, radius));
            let mut gone = or(first, self.far(shapes, tags, &boxes, radius));
            if let Some(wanted) = self.channels {
                gone = or(gone, lacks(words::<EIGHT>(rows.channels.add(at)), wanted));
            }
            let left = group.open & group.valid;
            if bits(gone) & left != left {
                let away = less(&self.from, &boxes.center);
                let gap = square([
                    outside(away[0], boxes.extent[0]),
                    outside(away[1], boxes.extent[1]),
                    outside(away[2], boxes.extent[2]),
                ]);
                let ranges = if rows.ranges.is_null() {
                    // From the middle, the axes the other way around.
                    let away = square([away[2], away[1], away[0]]);
                    gone = or(gone, self.slight(tags, away, radius));
                    radius
                } else {
                    let ranges = floats::<EIGHT>(rows.ranges.add(at));
                    gone = or(gone, self.slight(tags, gap, ranges));
                    ranges
                };
                let small = if self.ranged {
                    let index = _mm256_blendv_epi8(
                        _mm256_set1_epi32(10),
                        _mm256_set1_epi32(12),
                        is(tags, TAGS, 0x0100_0000),
                    );
                    let index = _mm256_blendv_epi8(index, _mm256_set1_epi32(15), is(shapes, 0x1f, 0x1f));
                    self.small(left & !bits(gone), ranges, length(gap), index)
                } else {
                    let spared = fourth(shapes);
                    let away = floats::<EIGHT>(rows.distance.add(at));
                    let left = left & !bits(or(gone, spared));
                    _mm256_andnot_si256(spared, self.small(left, radius, away, topmost(tags)))
                };
                gone = or(gone, small);
            }
            self.table.hide::<EIGHT>(&group, first, gone);
        }
    }
}

#[inline(always)]
pub(super) unsafe fn test(context: usize, rows: &Rows, count: usize, view: usize, channels: u32) -> bool {
    unsafe {
        let flags = read::<u64>(view + FLAGS);
        let block = read::<u32>(context + BLOCK);
        if flags & !IDLE != WANTED
            || block & APART != 0
            || read::<usize>(view + LISTS) != 0
            || block & BLENDED == 0 && read::<f32>(context + SPREAD) > 0.0
            || block & RANGED != 0 && rows.ranges.is_null()
            // Then an object may have none of the tags `topmost` looks for,
            // of which the title makes one thing in the first of four lanes
            // and another in the rest.
            || read::<u16>(view + TAGGED) >> 15 != 0
        {
            return false;
        }
        let base = BASE.load(Ordering::Relaxed);
        let away = read::<f32>(base + LEAST_AWAY);
        let angles = |at: usize| slopes(_mm256_loadu_ps((view + ANGLES + at) as *const f32));
        let ((low, high), (lower, higher)) = (angles(0), angles(0x20));
        let mut distant = Distant {
            table: Table::of(rows, view),
            view,
            filter: Filter::of(view),
            tiers: Tiers::of(view),
            eye: splats(context + BLOCK_EYE),
            from: splats(view + EYE),
            near: Ball::of(view + NEAR),
            around: four(view + NEAR + 0x30),
            channels: (block & (CHANNELS | OPEN) == CHANNELS).then(|| _mm256_set1_epi32(channels as i32)),
            ranged: block & RANGED != 0,
            tall: four(base + LEAST_TALL),
            wide: all(read(base + LEAST_WIDE)),
            away: all(away * away),
            low: [low, lower],
            high: [high, higher],
        };
        over_rows(count, &mut distant);
        true
    }
}
