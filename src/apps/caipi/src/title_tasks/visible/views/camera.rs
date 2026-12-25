//! The views with a picture: the five planes of its frame, then, one by one,
//! the view's list, the grids near it and the occluders.

use super::*;

const FRUSTUM: usize = 0x724;
/// Of the context: the frames, eight planes of four by four numbers each,
/// and two bytes for each that say how it is tested.
const FRAMES: usize = 0x280;
const KINDS: usize = 0x288;
const FRAME: usize = 0x120;
const HIDING: usize = 0x230;
/// Of the world: what takes an object's word to the distance its grid is
/// asked about.
const REACH: usize = 0x2_861c;
const FRAME_SIDES: usize = 5;

const TOUCHED: usize = 0x4e9_a620;
const BOUNDS: usize = 0x4ef_de00;
const COVERED: usize = 0x483_5f10;

const FRAMED: u64 = 1 << 2;
const HIDDEN: u64 = 1 << 15;
const LOADED: u64 = 1 << 21;
const GRIDDED: u64 = 1 << 22;
/// Flags of a view that ask for a test this file does not have.
const APART: u64 = 1 << 6
    | 1 << 12
    | 1 << 13
    | 1 << 16
    | 1 << 17
    | 1 << 18
    | 1 << 19
    | 1 << 32
    | 1 << 33
    | 1 << 39
    | 1 << 40
    | 1 << 42
    | 1 << 45;

/// Flags of a block.
const TIERED: u32 = 1 << 1;
const CHANNELS: u32 = 1 << 2;
const NEARBY: u32 = 1 << 8;

type Touched = unsafe extern "win64" fn(usize, *const __m128) -> bool;
type Bounds = unsafe extern "win64" fn(usize, *mut [__m128; 2], usize);
type Covered = unsafe extern "win64" fn(
    *mut __m128,
    bool,
    *const __m128,
    *const __m128,
    f32,
    usize,
    *const __m128,
    *const __m128,
    *const __m128,
    *const __m128,
    *const __m128,
    *const __m128,
);

struct Camera<'a> {
    table: Table<'a>,
    filter: Filter,
    planes: [(Lanes, Lanes, __m256); FRAME_SIDES],
    tiered: bool,
    listed: bool,
    list: List,
}

/// One plane: its numbers four apart.
#[inline(always)]
unsafe fn plane(at: usize) -> (Lanes, Lanes, __m256) {
    unsafe {
        let part = |i: usize| _mm256_broadcast_ss(&*((at + i * 0x10) as *const f32));
        let turn = |i: usize| _mm256_andnot_ps(part(i), all(-0.0));
        ([part(0), part(1), part(2)], [turn(0), turn(1), turn(2)], part(3))
    }
}

impl Look for Camera<'_> {
    #[inline(always)]
    unsafe fn look<const EIGHT: bool>(&mut self, at: usize, valid: u32) {
        unsafe {
            let rows = self.table.rows;
            let Some(group) = self.table.group::<EIGHT>(at, valid) else {
                return;
            };
            let shapes = words::<EIGHT>(rows.shapes.add(at));
            let first = self.filter.drops(shapes, words::<EIGHT>(rows.tags.add(at)));
            let mut gone = first;
            if self.tiered {
                gone = or(gone, or(is(shapes, 0x70_0000, 0), is(shapes, 0x70_0000, 0x50_0000)));
            }
            if bits(gone) & group.open != group.open {
                let boxes = Boxes::of::<EIGHT>(rows, at);
                for (normal, turn, edge) in &self.planes {
                    gone = or(gone, _mm256_castps_si256(beyond(&boxes, normal, turn, *edge)));
                }
            }
            let left = self.table.hide::<EIGHT>(&group, first, gone);
            if self.listed {
                self.list.add(at, left);
            }
        }
    }
}

#[inline(always)]
pub(super) unsafe fn test(context: usize, rows: &Rows, count: usize, view: usize) -> bool {
    unsafe {
        let flags = read::<u64>(view + FLAGS);
        let block = read::<u32>(context + BLOCK);
        if flags & (APART | FRAMED) != FRAMED || block & CHANNELS != 0 {
            return false;
        }
        let kind = isize::from(read::<i16>(view + FRUSTUM));
        if read::<[u8; 2]>(read::<usize>(context + KINDS).wrapping_add_signed(kind * 2)) != [1, 0] {
            return false;
        }
        let frame = read::<usize>(context + FRAMES).wrapping_add_signed(kind * FRAME as isize);
        let nearby = !rows.handles.is_null() && block & NEARBY != 0 && flags & LOADED != 0;
        let hiding = read::<u8>(context + HIDING) == 1 && flags & HIDDEN != 0;
        let mut camera = Camera {
            table: Table::of(rows, view),
            filter: Filter::of(view),
            planes: [plane(frame), plane(frame + 4), plane(frame + 8), plane(frame + 0xc), plane(frame + 0x40)],
            tiered: block & TIERED != 0,
            listed: nearby || hiding || read::<usize>(view + LISTS) != 0,
            list: List::new(),
        };
        over_rows(count, &mut camera);
        let Camera { table, list, .. } = &mut camera;
        let table = &*table;
        if list.len == 0 {
            return true;
        }
        list.exclude(table, context, view);
        if nearby {
            touched(context, view, table, list);
        }
        if hiding {
            covered(context, view, flags, table, list);
        }
        true
    }
}

/// Hides those whose grid the sphere around the eye does not touch.
#[target_feature(enable = "avx2,fma")]
unsafe fn touched(context: usize, view: usize, table: &Table, list: &mut List) {
    unsafe {
        let eye = read::<__m128>(view + EYE);
        let scale = read::<f32>(read::<usize>(context) + REACH);
        let mut left = 0;
        for i in 0..list.len {
            let row = usize::from(list.rows[i]);
            let grid = table.rows.handles.add(row).read();
            if grid != 0 {
                let reach = table.rows.links.add(row).read() * scale;
                let around = _mm_insert_ps::<0x30>(eye, _mm_set_ss(reach));
                if !super::at::<Touched>(TOUCHED)(grid, &around) {
                    table.hide_one(row);
                    continue;
                }
            }
            list.rows[left] = row as u16;
            left += 1;
        }
        list.len = left;
    }
}

/// Marks those behind an occluder.
#[target_feature(enable = "avx2,fma")]
unsafe fn covered(context: usize, view: usize, flags: u64, table: &Table, list: &List) {
    unsafe {
        let rows = table.rows;
        let scene = read::<usize>(context + SCENE);
        let splat = |at: usize| _mm_set1_ps(read(scene + at));
        let (scale, shift) = (splat(0xc0), splat(0xd0));
        let (near, depths) = (read::<f32>(scene + 0xc8), read::<usize>(context + DEPTHS));
        let eye = read::<__m128>(view + EYE);
        let gridded = flags & GRIDDED != 0 && !rows.handles.is_null();
        for &row in &list.rows[..list.len] {
            let row = usize::from(row);
            let grid = if gridded { rows.handles.add(row).read() } else { 0 };
            let mut bounds = [_mm_setzero_ps(); 2];
            if grid != 0 {
                super::at::<Bounds>(BOUNDS)(grid, &mut bounds, view + SHAPE);
            } else {
                let part = |axes: &[*const f32; 3]| {
                    let at = |i: usize| axes[i].add(row).read();
                    _mm_setr_ps(at(0), at(1), at(2), at(0))
                };
                let (center, extent) = (part(&rows.center), part(&rows.extent));
                bounds = [_mm_sub_ps(center, extent), _mm_add_ps(extent, center)];
            }
            let [low, high] = bounds;
            let covered = gridded && _mm_movemask_ps(_mm_cmpeq_ps(low, high)) & 7 == 7 || {
                let mut found = _mm_setzero_ps();
                super::at::<Covered>(COVERED)(
                    &mut found,
                    false,
                    scene as *const __m128,
                    &scale,
                    near,
                    depths,
                    &eye,
                    &low,
                    &high,
                    &shift,
                    (scene + 0x80) as *const __m128,
                    (scene + 0xa0) as *const __m128,
                );
                _mm_movemask_ps(_mm_cmpnlt_ps(_mm_setzero_ps(), found)) != 0
            };
            if covered {
                *rows.hits.add(row) |= table.bit;
            }
        }
    }
}
