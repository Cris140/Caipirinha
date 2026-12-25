//! The views of lamps and the like: the block's channels, a range by tier,
//! up to eight planes, a sphere that shows and one that hides, then for the
//! few objects left the view's list, its shape and the title's own test of
//! lamps.

use super::*;

pub(super) const LAMPS: usize = 0x23e_01c0;
pub(super) const PORTAL: usize = 0x4f3_2970;
const PORTALS: usize = 0x727;

/// Flags of a view that ask for a test this file does not have.
const APART: u64 = 1 << 2
    | 1 << 6
    | 1 << 15
    | 1 << 17
    | 1 << 18
    | 1 << 19
    | 1 << 21
    | 1 << 22
    | 1 << 32
    | 1 << 39
    | 1 << 40
    | 1 << 42
    | 1 << 45;
const SHAPED: u64 = 1;
const ROUND: u64 = 1 << 1;
const FRAMED: u64 = 1 << 16;
const LIMITED: u64 = 1 << 20;
const LIT: u64 = 1 << 33;
/// By whether the block is blended.
const RANGED: [u64; 2] = [1 << 12, 1 << 13];
/// One this file does not have, for a block that is.
const MIXED: u64 = 1 << 11;

/// Flags of a block.
const BLENDED: u32 = 1;
const CHANNELS: u32 = 1 << 2;
const PORTALED: u32 = 1 << 8;

const MOST_SIDES: usize = 8;
/// How many objects the lamps' test is given at once.
const BATCH: usize = 64;

type Lamps = unsafe extern "win64" fn(usize, *const Rows, u32, u32, u32, *const Setup);
type Portal = unsafe extern "win64" fn(usize, usize) -> bool;

/// What the lamps' test takes of the scene.
#[repr(C, align(32))]
struct Setup {
    matrix: [__m256; 2],
    wide: f32,
    tall: f32,
    depths: usize,
}

const _: () = {
    assert!(std::mem::offset_of!(Setup, wide) == 0x40);
    assert!(std::mem::offset_of!(Setup, depths) == 0x48);
};

#[repr(C, align(32))]
struct Column<T>([T; BATCH]);

struct Plain<'a> {
    table: Table<'a>,
    view: usize,
    filter: Filter,
    range: Option<(Tiers, Lanes)>,
    /// How many planes the view has, if it is tested against them.
    sides: Option<usize>,
    near: Option<Ball>,
    limit: Option<Ball>,
    channels: Option<__m256i>,
    /// The test that alone hid all of a group before, tried first on the
    /// next: most blocks out of a lamp's sight are so by one plane.
    alone: Alone,
    /// Whether tests one by one follow.
    listed: bool,
    list: List,
}

#[derive(Clone, Copy, PartialEq)]
enum Alone {
    None,
    Side(usize),
    Limit,
}

/// Which boxes lie beyond plane `i` of `view`: a multiple of 16 bytes for each
/// of its four numbers, and the signs the title keeps beside them.
#[inline(always)]
unsafe fn side(view: usize, i: usize, boxes: &Boxes) -> __m256 {
    unsafe {
        let plane = |part: usize| four(view + PLANES + i * 0x40 + part * 0x10);
        let turn = |part: usize| four(view + SIGNS + i * 0x30 + part * 0x10);
        beyond(boxes, &[plane(0), plane(1), plane(2)], &[turn(0), turn(1), turn(2)], plane(3))
    }
}

impl Look for Plain<'_> {
    #[inline(always)]
    unsafe fn look<const EIGHT: bool>(&mut self, at: usize, valid: u32) {
        unsafe {
            let rows = self.table.rows;
            let Some(group) = self.table.group::<EIGHT>(at, valid) else {
                return;
            };
            let boxes = Boxes::of::<EIGHT>(rows, at);
            let every = _mm256_castsi256_ps(_mm256_set1_epi32(-1));
            // Rows behind the last object get what the first tests say.
            let full = valid == 0xff;
            let covers = |gone: __m256| full && _mm256_movemask_ps(gone) as u32 & group.open == group.open;
            let gone = match (self.alone, &self.limit) {
                (Alone::Side(i), _) => side(self.view, i, &boxes),
                (Alone::Limit, Some(limit)) => past(limit.away(&boxes), limit.reach),
                _ => _mm256_setzero_ps(),
            };
            if covers(gone) {
                let every = _mm256_castps_si256(every);
                self.table.hide::<EIGHT>(&group, every, every);
                return;
            }
            let shapes = words::<EIGHT>(rows.shapes.add(at));
            let mut first = self.filter.drops(shapes, words::<EIGHT>(rows.tags.add(at)));
            if bits(first) & group.open == group.open {
                self.table.hide::<EIGHT>(&group, first, first);
                return;
            }
            if let Some((tiers, eye)) = &self.range {
                first = or(first, range(tiers, eye, shapes, &boxes));
            }
            let mut shown = _mm256_setzero_ps();
            if let Some(count) = self.sides {
                let mut hidden = _mm256_setzero_ps();
                for i in 0..count {
                    let beyond = side(self.view, i, &boxes);
                    // A sphere could still show it.
                    if self.near.is_none() && covers(beyond) {
                        self.alone = Alone::Side(i);
                    }
                    hidden = _mm256_or_ps(hidden, beyond);
                }
                shown = _mm256_xor_ps(hidden, every);
            }
            if let Some(near) = &self.near {
                shown = _mm256_or_ps(shown, _mm256_cmp_ps::<_CMP_LE_OS>(near.away(&boxes), near.reach));
            }
            let mut gone = _mm256_xor_ps(shown, every);
            if let Some(limit) = &self.limit {
                let beyond = past(limit.away(&boxes), limit.reach);
                if covers(beyond) {
                    self.alone = Alone::Limit;
                }
                gone = _mm256_or_ps(gone, beyond);
            }
            let mut gone = or(first, _mm256_castps_si256(gone));
            if let Some(wanted) = self.channels {
                gone = or(gone, lacks(words::<EIGHT>(rows.channels.add(at)), wanted));
            }
            let left = self.table.hide::<EIGHT>(&group, first, gone);
            if self.listed {
                self.list.add(at, left);
            }
        }
    }
}

/// Those nearer to `eye` than their tier allows, with all of their box, or
/// farther, with any of it.
#[inline(always)]
fn range(tiers: &Tiers, eye: &Lanes, shapes: __m256i, boxes: &Boxes) -> __m256i {
    unsafe {
        let (near, far) = tiers.pick(shapes);
        let away = less(eye, &boxes.center);
        let extent = &boxes.extent;
        let least = square([outside(away[0], extent[0]), outside(away[1], extent[1]), outside(away[2], extent[2])]);
        let most = square([
            _mm256_add_ps(extent[0], away[0]),
            _mm256_add_ps(extent[1], away[1]),
            _mm256_add_ps(extent[2], away[2]),
        ]);
        let zero = _mm256_setzero_ps();
        let unset = _mm256_or_ps(past(zero, near), past(zero, far));
        let within = _mm256_cmp_ps::<_CMP_LE_OS>(most, _mm256_mul_ps(near, near));
        let beyond = past(least, _mm256_mul_ps(far, far));
        let out = _mm256_or_ps(_mm256_or_ps(unset, within), beyond);
        _mm256_andnot_si256(tiers.spared(shapes), _mm256_castps_si256(out))
    }
}

/// The title's test of lamps, on the rows of `list` alone, packed.
#[target_feature(enable = "avx2,fma")]
unsafe fn lamps(context: usize, table: &Table, view: usize, channels: u32, block: u32, list: &List) {
    unsafe {
        let rows = table.rows;
        let scene = read::<usize>(context + SCENE);
        let setup = Setup {
            matrix: [read(scene), read(scene + 0x20)],
            wide: read(scene + 0xc0),
            tall: read(scene + 0xc8),
            depths: read(context + DEPTHS),
        };
        let from = [
            rows.center[0],
            rows.center[1],
            rows.center[2],
            rows.extent[0],
            rows.extent[1],
            rows.extent[2],
            rows.radius,
        ];
        for part in list.rows[..list.len].chunks(BATCH) {
            let mut tags = Column([0u32; BATCH]);
            let mut ids = Column([0u32; BATCH]);
            let mut space = [const { Column([0f32; BATCH]) }; 7];
            let mut local = Column([0u32; BATCH]);
            // What no object is in is hidden.
            let mut hidden = Column([!0u64; BATCH]);
            for (i, &row) in part.iter().enumerate() {
                let row = usize::from(row);
                tags.0[i] = rows.tags.add(row).read();
                ids.0[i] = rows.ids.add(row).read();
                for (to, from) in space.iter_mut().zip(from) {
                    to.0[i] = from.add(row).read();
                }
                if block & CHANNELS != 0 {
                    local.0[i] = rows.channels.add(row).read();
                }
                hidden.0[i] = rows.hidden.add(row).read();
            }
            let axis = |i: usize| space[i].0.as_ptr();
            let packed = Rows {
                tags: tags.0.as_ptr(),
                ids: ids.0.as_ptr(),
                center: [axis(0), axis(1), axis(2)],
                extent: [axis(3), axis(4), axis(5)],
                radius: axis(6),
                channels: local.0.as_ptr(),
                hidden: hidden.0.as_mut_ptr(),
                ..*rows
            };
            let groups = part.len().div_ceil(4) as u32;
            super::at::<Lamps>(LAMPS)(view, &packed, groups, channels, block, &setup);
            for (i, &row) in part.iter().enumerate() {
                // Written behind the compiler's back.
                if std::ptr::read_volatile(&hidden.0[i]) & table.bit != 0 {
                    table.hide_one(usize::from(row));
                }
            }
        }
    }
}

#[inline(always)]
pub(super) unsafe fn test(context: usize, rows: &Rows, count: usize, view: usize, channels: u32) -> bool {
    unsafe {
        let flags = read::<u64>(view + FLAGS);
        let block = read::<u32>(context + BLOCK);
        let blended = block & BLENDED != 0;
        let framed = block & PORTALED != 0 && flags & FRAMED != 0;
        let count_sides = read::<u32>(view + SIDES) as usize;
        if flags & APART != 0
            || blended && flags & MIXED != 0
            || framed && (flags & SHAPED == 0 || read::<u8>(view + PORTALS) & 2 == 0)
            || count_sides > MOST_SIDES
        {
            return false;
        }
        let framed = framed && !rows.handles.is_null();
        let mut plain = Plain {
            table: Table::of(rows, view),
            view,
            filter: Filter::of(view),
            range: (flags & RANGED[usize::from(blended)] != 0)
                .then(|| (Tiers::of(view), splats(context + BLOCK_EYE))),
            sides: (flags & SHAPED != 0).then_some(count_sides),
            near: (flags & ROUND != 0).then(|| Ball::of(view + NEAR)),
            limit: (flags & LIMITED != 0).then(|| Ball::of(view + LIMIT)),
            channels: (block & CHANNELS != 0).then(|| _mm256_set1_epi32(channels as i32)),
            alone: Alone::None,
            listed: framed || flags & LIT != 0 || read::<usize>(view + LISTS) != 0,
            list: List::new(),
        };
        over_rows(count, &mut plain);
        let Plain { table, list, .. } = &mut plain;
        let table = &*table;
        if list.len == 0 {
            return true;
        }
        list.exclude(table, context, view);
        if framed {
            let mut left = 0;
            for i in 0..list.len {
                let row = usize::from(list.rows[i]);
                let handle = rows.handles.add(row).read();
                if handle != 0 && !super::at::<Portal>(PORTAL)(handle, view + SHAPE) {
                    table.hide_one(row);
                } else {
                    list.rows[left] = row as u16;
                    left += 1;
                }
            }
            list.len = left;
        }
        if flags & LIT != 0 {
            lamps(context, table, view, channels, block, list);
        }
        true
    }
}
