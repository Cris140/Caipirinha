//! Views, blocks of objects and scenes for the title's own test (0x96f50),
//! with the objects where its comparisons turn, and ours beside it.

use super::super::super::retail::{Aligned, Random, time};
use super::super::bench::{self, Tls, axes, between, one_of};
use super::super::grids::tests as grids;
use super::*;
use crate::title_opt::win32::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualProtect};

const PAGE: usize = 0x1000;
/// The columns of 32-bit and of 64-bit words, by their place in [`Rows`].
const WORDS: [usize; 17] =
    [0x10, 0x18, 0x20, 0x28, 0x30, 0x38, 0x40, 0x48, 0x50, 0x58, 0x60, 0x68, 0x88, 0x90, 0x98, 0xa0, 0xb8];
const LONGS: [usize; 3] = [0x08, 0xa8, 0xb0];

/// A column that ends where memory ends.
struct Column(usize);

impl Column {
    fn new() -> Column {
        // SAFETY: a fresh allocation, its last page closed.
        unsafe {
            let at = VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
            assert!(!at.is_null());
            let mut was = 0;
            assert_ne!(VirtualProtect(at.byte_add(PAGE), PAGE, 1, &mut was), 0);
            Column(at as usize + PAGE)
        }
    }

    /// Where a column of `count` values of `size` bytes starts, whose last
    /// is the last before a multiple of four.
    fn at(&self, count: usize, size: usize) -> usize {
        self.0 - count.next_multiple_of(4) * size
    }
}

/// Memory the title reads fields of.
struct Fields(Aligned<u32>);

impl Fields {
    fn new(len: usize) -> Fields {
        Fields(Aligned::new(vec![0; len.div_ceil(4)]))
    }

    fn at(&self) -> usize {
        self.0.as_ptr() as usize
    }

    fn put<T: Copy>(&mut self, offset: usize, value: T) {
        assert!(offset + size_of::<T>() <= self.0.len() * 4);
        // SAFETY: inside, as just asserted.
        unsafe { ((self.at() + offset) as *mut T).write_unaligned(value) };
    }

    fn get<T: Copy>(&self, offset: usize) -> T {
        assert!(offset + size_of::<T>() <= self.0.len() * 4);
        // SAFETY: as above.
        unsafe { read(self.at() + offset) }
    }

    /// The same number four times, as the title's lanes want it.
    fn four(&mut self, offset: usize, value: f32) {
        self.put(offset, [value; 4]);
    }
}

pub(super) struct Stage {
    /// The copy of the image that makes grids, and another that gets the same
    /// settings.
    image: usize,
    other: usize,
    random: Random,
    columns: Vec<Column>,
    scratch: Vec<Aligned<u64>>,
    context: Fields,
    view: Fields,
    world: Fields,
    scene: Fields,
    depths: Aligned<f32>,
    frames: Fields,
    kinds: Fields,
    lists: Fields,
    entries: Fields,
    grids: Vec<Aligned<u32>>,
    count: usize,
    channels: u32,
    ranges: bool,
    handles: bool,
    /// Numbers on a lattice, so that sides and planes meet exactly.
    lattice: bool,
    middle: [f32; 3],
    /// What the next views have instead of any flags and any number.
    asked: Option<(u64, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    Plain,
    Camera,
    Distant,
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn unit(a: [f32; 3]) -> [f32; 3] {
    let size = dot(a, a).sqrt();
    a.map(|v| v / size)
}

fn nudge(random: &mut Random, value: f32) -> f32 {
    let steps = one_of(random, &[0i32, 0, 0, 1, -1, 2, -3, 9, -20]);
    let moved = f32::from_bits((value.to_bits() as i32).wrapping_add(steps) as u32);
    if moved.is_finite() { moved } else { value }
}

impl Stage {
    pub(super) fn new(image: usize, seed: u64) -> Stage {
        Stage {
            image,
            other: image,
            random: Random(seed),
            columns: (0..WORDS.len() + 2 * LONGS.len() + 1).map(|_| Column::new()).collect(),
            scratch: (0..25).map(|_| Aligned::new([0u64; ROWS + 16])).collect(),
            context: Fields::new(0x400),
            view: Fields::new(0xb00),
            world: Fields::new(0x2_9000),
            scene: Fields::new(0x200),
            depths: Aligned::new(vec![0f32; 64 * 36 * 4]),
            frames: Fields::new(0x120 * 4),
            kinds: Fields::new(0x40),
            lists: Fields::new(0x40),
            entries: Fields::new(0x200),
            grids: Vec::new(),
            count: 0,
            channels: 0,
            ranges: true,
            handles: true,
            lattice: false,
            middle: [0.0; 3],
            asked: None,
        }
    }

    fn number(&mut self, from: f32, to: f32) -> f32 {
        let value = between(&mut self.random, from, to);
        if self.lattice { (value * 2.0).round() / 2.0 } else { value }
    }

    /// Mostly within `reach` of the view.
    fn place(&mut self, reach: f32) -> [f32; 3] {
        let middle = self.middle;
        [0, 1, 2].map(|i| self.number(middle[i] - reach, middle[i] + reach))
    }

    fn flags(&mut self, often: u64, rarely: u64) -> u64 {
        let some = |random: &mut Random, mask: u64, one_in: usize| {
            (0..64).fold(0, |flags, bit| flags | u64::from(random.below(one_in) == 0) << bit) & mask
        };
        some(&mut self.random, often, 2) | some(&mut self.random, rarely, 24)
    }

    /// Another view, block and scene. What a kind asks for is mostly there.
    pub(super) fn turn(&mut self, kind: Kind) {
        self.lattice = self.random.below(2) == 0;
        let far_out = if self.lattice { 16.0 } else { one_of(&mut self.random, &[50.0, 900.0, 9000.0]) };
        self.middle = [0.0; 3];
        self.middle = self.place(far_out).map(|v| if v == 0.0 { 1.0 } else { v });
        let reach = if self.lattice { 12.0 } else { one_of(&mut self.random, &[5.0, 60.0, 700.0]) };
        self.block(kind);
        self.look(kind, reach);
        self.objects(kind, reach);
        if self.asked.is_none() && self.random.below(3) == 0 {
            self.crowd();
        }
    }

    /// Moves runs of objects far beyond a plane or out of the limit, all of a
    /// run or all but one.
    fn crowd(&mut self) {
        let mut row = 0;
        while row < self.count {
            let end = (row + 1 + self.random.below(40)).min(self.count);
            let i = self.random.below(12);
            let plane = |axis: usize| if i < 8 { self.view.get(PLANES + i * 0x40 + axis * 0x10) } else { [0.0, 1.0, 0.0f32][axis] };
            let normal = [plane(0), plane(1), plane(2)];
            let one = row + self.random.below(end - row);
            let all = i < 10 && self.random.below(2) == 0;
            for row in (row..end).filter(|&row| i < 10 && (all || row != one)) {
                for (axis, normal) in normal.into_iter().enumerate() {
                    // SAFETY: a row of a column.
                    unsafe { *self.column(0x38 + axis * 8).add(row).cast::<f32>() += normal * 1e5 };
                }
            }
            row = end;
        }
    }

    fn block(&mut self, kind: Kind) {
        let random = &mut self.random;
        let mut block = random.next() as u32 & random.next() as u32;
        match kind {
            Kind::Camera => block &= !(1 << 2),
            Kind::Distant if random.below(8) != 0 => block &= !(1 << 11),
            _ => {}
        }
        self.context = Fields::new(0x400);
        self.context.put(0, self.world.at());
        self.context.put(SCENE, self.scene.at());
        self.context.put(BLOCK, block);
        self.context.put(DEPTHS, self.depths.as_ptr() as usize);
        self.context.put(DEPTHS + 8, self.depths.as_ptr() as usize);
        self.context.put(0x280, self.frames.at() + 0x120);
        self.context.put(0x288, self.kinds.at() + 0x10);
        self.context.put(0x230, u8::from(self.random.below(4) != 0));
        // Over zero it asks more of the shape than there is here, but not of
        // a blended block.
        let most = if block & 1 != 0 { 2.0 } else { 0.0 };
        self.context.put(0x250, one_of(&mut self.random, &[0f32, 0.0, 0.0, -1.0, most, f32::NAN]));
        // The view the title takes for the main one: this one.
        self.context.put(0x1d8, self.view.at());
        self.context.put(0x210, self.random.next());
        self.context.put(0x1e0, 0x1234_5670usize);
        self.context.put(0x1ec, self.random.below(100) as u32);
        let eye = if self.random.below(3) == 0 { self.place(3.0) } else { self.middle };
        self.context.put(BLOCK_EYE, [eye[0], eye[1], eye[2], 0.0]);
        self.channels = self.random.next() as u32 & self.random.next() as u32 & self.random.next() as u32;
    }

    fn look(&mut self, kind: Kind, reach: f32) {
        self.view = Fields::new(0xb00);
        self.context.put(0x1d8, self.view.at());
        let known = match kind {
            // All but those both sides know nothing of, and those that make
            // the view one of another kind.
            Kind::Plain => {
                let flags = self.flags(0x0010_3003, !0x0000_a7c1_806e_8044) | u64::from(self.random.below(3) == 0) << 33;
                if flags >> 33 & 1 == 0 { flags } else { flags | self.random.next() & 0x5c_0000_0000 }
            }
            Kind::Camera => self.flags(0x0060_8000, !0x0000_a7c3_806f_7040) | 1 << 2,
            Kind::Distant => 1 << 1 | 1 << 12 | 1 << 13 | 1 << 18 | 1 << 40 | 1 << 41 | 1 << 44 | self.flags(0x98, 0),
        };
        let known = self.asked.map_or(known, |(flags, _)| flags);
        self.view.put(FLAGS, known);
        self.view.put(ID, self.random.below(63) as u8);
        self.view.put(TAGGED, one_of(&mut self.random, &[0x7fffu16, 0xffff, 0x0421, 0x2000, 0x7ffe]));
        self.view.put(CLASS, one_of(&mut self.random, &[0u8, 3, 7]));
        self.view.put(TIERS, one_of(&mut self.random, &[0xffu8, 0xff, 0x7f, 0x80, 0xc1, 0x55, 0xfe]));
        self.view.put(0x727, one_of(&mut self.random, &[2u8, 2, 3, 0]));
        self.view.put(0x71c, one_of(&mut self.random, &[0u32, 0, 1]));
        self.view.put(0x724, one_of(&mut self.random, &[-1i16, 0, 1, 2]));
        for tier in 0..7 {
            let near = one_of(&mut self.random, &[0.0, 0.0, 0.0, 0.25, 0.5, -1.0]) * reach;
            let far = one_of(&mut self.random, &[0.5, 1.0, 1.5, 3.0, 3.0, -1.0, 1e9]) * reach;
            self.view.put(RANGES + tier * 8, [near, far]);
        }
        for i in 0..15 {
            let far = one_of(&mut self.random, &[0.5, 1.0, 1.5, 3.0, 1e9]) * reach;
            self.view.put(0x764 + i * 4, far);
        }
        for i in 0..16 {
            let any = between(&mut self.random, 0.0, 12.0);
            self.view.put(0x7a0 + i * 4, one_of(&mut self.random, &[any, any, any, any, 0.0, -1.0, 45.0, 60.0, 88.0, 91.0, 0.0005]));
        }
        self.camera();
        let near = self.place(reach * 0.4);
        self.ball(NEAR, near, reach);
        let near = self.place(reach * 0.4);
        self.ball(LIMIT, near, reach);
        // The lamps' own planes.
        for i in 0..4 {
            let axis = one_of(&mut self.random, &[[1.0f32, 0.0, 0.0], [0.0, -1.0, 0.0], [0.6, 0.0, 0.8]]);
            let edge = if i == 3 { between(&mut self.random, -reach, reach) - dot(axis, self.middle) } else { axis[i] };
            self.view.four(0x4a0 + i * 0x10, edge);
        }
        self.view.put(LISTS, 0usize);
        if kind != Kind::Distant && self.random.below(4) == 0 {
            let len = self.random.below(12);
            for i in 0..len {
                let shape = if self.random.below(4) == 0 { 0x99usize } else { 0x1234_5670 };
                self.entries.put(i * 0x10, shape);
                self.entries.put(i * 0x10 + 8, self.random.below(400) as u32);
            }
            self.lists.put(0, self.entries.at());
            self.lists.put(8, len as u16);
            self.view.put(LISTS, self.lists.at());
        }
        // The frame's planes by the kind of the picture.
        self.kinds.put(0x0, [1u8, 0].repeat(16).try_into().map(|k: [u8; 32]| k).unwrap());
        let (shape, _) = grids::shape(&mut self.random, self.image);
        for (i, &word) in shape.iter().enumerate() {
            self.view.put(SHAPE + i * 4, word);
        }
        let settings = [0.0f32, 0.5, 1.5, 4.0];
        let (tall, away, wide) = (
            one_of(&mut self.random, &settings),
            one_of(&mut self.random, &[0.0, 0.5, 1.0]) * reach,
            one_of(&mut self.random, &settings),
        );
        for base in [self.image, self.other] {
            // SAFETY: the settings in this test's own copies of the image.
            unsafe {
                ((base + 0x855_0ab0) as *mut [f32; 4]).write([tall; 4]);
                ((base + 0x855_0ac0) as *mut [f32; 2]).write([away, wide]);
            }
        }
        self.ranges = self.random.below(3) != 0;
        self.handles = self.random.below(3) != 0;
        // Without handles the title leaves two columns out that these need.
        let block = self.context.get::<u32>(BLOCK);
        if kind == Kind::Camera && block >> 8 & 1 != 0 && known >> 21 & 1 != 0 || kind == Kind::Distant && (self.ranges || block >> 13 & 1 != 0) {
            self.handles = true;
        }
    }

    fn ball(&mut self, at: usize, center: [f32; 3], reach: f32) {
        let radius = self.number(0.0, reach * 1.5);
        for (i, value) in [center[0], center[1], center[2], radius].into_iter().enumerate() {
            self.view.four(at + i * 0x10, value);
        }
    }

    /// The planes of a view, its eye, the matrix of the scene and what
    /// occluders left in the depths.
    fn camera(&mut self) {
        let random = &mut self.random;
        let turned = axes(random);
        let (near, far) = (one_of(random, &[0.1f32, 0.5]), one_of(random, &[40.0f32, 600.0, 4000.0]));
        let tall = between(random, 0.2, 1.0);
        let wide = tall * one_of(random, &[1.0, 1.7777]);
        let [right, up, ahead] = turned;
        let eye = self.middle;
        let mut planes: Vec<[f32; 4]> = Vec::new();
        let mut plane = |normal: [f32; 3], point: [f32; 3]| {
            planes.push([normal[0], normal[1], normal[2], -dot(normal, point)]);
        };
        let mix = |a: [f32; 3], x: f32, b: [f32; 3], y: f32| -> [f32; 3] { std::array::from_fn(|i| a[i] * x + b[i] * y) };
        plane(unit(mix(right, 1.0, ahead, -wide)), eye);
        plane(unit(mix(right, -1.0, ahead, -wide)), eye);
        plane(unit(mix(up, 1.0, ahead, -tall)), eye);
        plane(unit(mix(up, -1.0, ahead, -tall)), eye);
        plane(ahead, mix(eye, 1.0, ahead, far));
        plane(ahead.map(|v| -v), mix(eye, 1.0, ahead, near));
        // Up to eight sides; on the lattice along the axes.
        let sides = one_of(&mut self.random, &[0usize, 4, 5, 6, 6, 6, 8, 9]);
        self.view.put(SIDES, sides as u32);
        for i in 0..8 {
            let mut plane = planes[i % 6];
            if self.lattice {
                let normal = one_of(
                    &mut self.random,
                    &[[1.0f32, 0.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, -1.0, -0.0], [0.0, 0.0, 1.0], [0.0, 0.0, -1.0], [0.5, 0.5, -0.0]],
                );
                let point = self.place(10.0);
                plane = [normal[0], normal[1], normal[2], -dot(normal, point) - self.random.below(12) as f32];
            }
            for (part, value) in plane.into_iter().enumerate() {
                if i < 8 {
                    self.view.four(PLANES + i * 0x40 + part * 0x10, value);
                    if part < 3 {
                        let turn = if value > 0.0 { -0.0 } else { 0.0 };
                        self.view.four(SIGNS + i * 0x30 + part * 0x10, turn);
                    }
                    for kind in 0..4 {
                        let at = kind * 0x120 + (i >> 2) * 0x40 + part * 0x10 + (i & 3) * 4;
                        self.frames.put(at, value);
                    }
                }
            }
        }
        self.view.put(EYE, [eye[0], eye[1], eye[2], eye[0]]);

        // Pixels of 64 by 36 times the depth, the depth, and the depth.
        let scale = one_of(&mut self.random, &[1.0f32, 0.5, 0.01]);
        let shift = one_of(&mut self.random, &[0.0f32, 0.0, 0.05]);
        let rows = [
            mix(right, 32.0 / wide, ahead, 32.0),
            mix(up, -18.0 / tall, ahead, 18.0),
            ahead,
            ahead,
        ];
        for (axis, row) in rows.into_iter().enumerate() {
            for i in 0..3 {
                self.scene.put(i * 0x10 + axis * 4, row[i]);
            }
            self.scene.put(0x30 + axis * 4, -dot(row, eye));
        }
        self.scene.put(0x80, one_of(&mut self.random, &[[0.0f32, 0.0, 64.0, 36.0], [0.0, 0.0, 64.0, 36.0], [2.0, 1.0, 60.0, 30.0]]));
        self.scene.put(0x90, [0.0f32, 0.0, 64.0, 36.0]);
        self.scene.four(0xa0, one_of(&mut self.random, &[0.0, 0.2, 2.0]) * scale);
        self.scene.four(0xb0, 0.0);
        self.scene.put(0xc0, [scale, scale, near, near, shift, shift]);
        self.world.put(0x2_861c, one_of(&mut self.random, &[1.0f32, 0.5, 2.0]));
        // Far away, but for some rectangles; four samples a cell.
        let random = &mut self.random;
        let back = one_of(random, &[0.0f32, 1.0 / (far * scale), 1.0 / (30.0 * scale)]);
        self.depths.fill(back);
        for _ in 0..random.below(8) {
            let (left, top) = (random.below(64), random.below(36));
            let (right, bottom) = (left + 1 + random.below(64 - left), top + 1 + random.below(36 - top));
            let depth = 1.0 / (between(random, near, far.min(200.0)) * scale);
            for y in top..bottom {
                for x in left..right {
                    for part in 0..4 {
                        let at = &mut self.depths[(y * 64 + x) * 4 + part];
                        *at = at.max(depth);
                    }
                }
            }
        }
    }

    fn column(&self, at: usize) -> *mut u32 {
        let i = WORDS.iter().position(|&w| w == at).unwrap();
        self.columns[i].at(self.count, 4) as *mut u32
    }

    /// The writable columns: the title's, or ours.
    fn long(&self, at: usize, ours: bool) -> *mut u64 {
        let i = LONGS.iter().position(|&w| w == at).unwrap() + usize::from(ours) * LONGS.len();
        self.columns[WORDS.len() + i].at(self.count, 8) as *mut u64
    }

    fn rows(&self, ours: bool) -> Rows {
        let mut rows = Fields::new(size_of::<Rows>());
        for at in WORDS {
            rows.put(at, self.column(at) as usize);
        }
        for at in LONGS {
            rows.put(at, self.long(at, ours && at != 0x08) as usize);
        }
        if ours {
            rows.put(0xa0, self.columns[WORDS.len() + 2 * LONGS.len()].at(self.count, 4));
        }
        if !self.ranges {
            rows.put(0x18, 0usize);
        }
        if !self.handles {
            rows.put(0x08, 0usize);
        }
        // SAFETY: made of as many addresses.
        unsafe { read(rows.at()) }
    }

    fn objects(&mut self, kind: Kind, reach: f32) {
        self.count = match self.random.below(12) {
            0 => ROWS,
            1..4 => 1 + self.random.below(9),
            _ => 1 + self.random.below(100),
        };
        if let Some((_, count)) = self.asked {
            self.count = count;
        }
        let all = self.count.next_multiple_of(4);
        self.grids.clear();
        let tags = self.view.get::<u16>(TAGGED);
        for row in 0..all {
            let mut size = one_of(&mut self.random, &[0.5f32, 2.0, 12.0]).min(reach);
            if self.random.below(20) == 0 {
                size *= 20.0;
            }
            let mut extent = [0; 3].map(|_| self.number(0.0, size));
            if self.random.below(10) == 0 {
                extent[self.random.below(3)] = 0.0;
            }
            let mut center = self.place(reach);
            self.touch(kind, &mut center, extent);
            let radius = dot(extent, extent).sqrt() * one_of(&mut self.random, &[1.0, 1.0, 0.5]);
            let eye: [f32; 3] = self.view.get(EYE);
            let off: [f32; 3] = std::array::from_fn(|i| center[i] - eye[i]);
            let mut away = dot(off, off).sqrt();
            let shapes = self.random.next() as u32 & 0x7f_ffff
                | one_of(&mut self.random, &[0xffu32, 0xff, 0xf0, 0x01, 0xff]) << 23;
            let shapes = shapes & !0xf_0000 | one_of(&mut self.random, &[0u32, 0x4_0000, 0x9_0000, 0xf_0000, 0x1_0000]);
            let shapes = if self.random.below(4) == 0 { shapes | 0x1f } else { shapes };
            let mut tag = (self.random.next() as u32 & self.random.next() as u32 & 0x7ff_f000) | 0x89;
            if self.random.below(12) != 0 {
                tag |= 1 << 31;
            }
            if self.random.below(6) == 0 {
                tag = tag & !0x7ff_f000 | 0x100_0000;
            }
            tag |= one_of(&mut self.random, &[0u32, 0x1000_0000, 0x1800_0000, 0x2000_0000, 0x4000_0000, 0x0800_0000]);
            tag |= one_of(&mut self.random, &[u32::from(tags) << 12, 0, 0]) & 0x7ff_f000;
            let mut ranges = radius * one_of(&mut self.random, &[1.0, 0.7, 2.0]);
            if kind == Kind::Distant {
                // About the least angle of what it is.
                let top = (31 - (tag >> 12 & 0x7fff).max(1).leading_zeros()) as usize;
                let index = one_of(&mut self.random, &[top, top, 10, 12, 15]);
                let least: f32 = self.view.get(0x7a0 + index * 4);
                let slope = f64::from(least).to_radians().tan() as f32;
                let near = one_of(&mut self.random, &[0.0f32, 1e-7, -1e-7, 1e-6, -1e-6, 1e-5, -1e-5, 1e-4, -1e-4, 2e-4, -2e-4, 0.3, -0.3]);
                if self.random.below(3) != 0 && slope > 0.0 {
                    away = radius / slope * (1.0 + near);
                    let gap: f32 = (0..3).map(|i| (off[i].abs() - extent[i]).max(0.0).powi(2)).sum::<f32>().sqrt();
                    ranges = gap * slope * (1.0 + near);
                }
                if self.random.below(40) == 0 {
                    away = one_of(&mut self.random, &[0.0f32, -1.0, 1e-30, 1e30]);
                }
                if self.random.below(40) == 0 {
                    ranges = one_of(&mut self.random, &[0.0f32, -1.0, 1e-30, 1e30]);
                }
            }
            let put = |at: usize, value: u32| {
                // SAFETY: a row of a column.
                unsafe { self.column(at).add(row).write(value) }
            };
            put(0x18, ranges.to_bits());
            put(0x20, shapes);
            put(0x28, tag);
            for i in 0..3 {
                put(0x38 + i * 8, center[i].to_bits());
                put(0x50 + i * 8, extent[i].to_bits());
            }
            put(0x68, radius.to_bits());
            put(0x90, away.to_bits());
            let words = [0; 4].map(|_| self.random.next() as u32);
            let put = |at: usize, value: u32| {
                // SAFETY: as above.
                unsafe { self.column(at).add(row).write(value) }
            };
            put(0x30, words[0]);
            put(0x88, away.to_bits());
            put(0x98, words[1] & words[2]);
            put(0xb8, (words[3] >> 8) % 330);
            let link = between(&mut self.random, 0.0, reach * 2.0);
            // SAFETY: as above.
            unsafe { self.column(0x10).add(row).write(link.to_bits()) };
            let handle = if self.handles && self.random.below(3) != 0 && self.grids.len() < 40 {
                self.grids.push(grids::grid(&mut self.random, center));
                self.grids.last().unwrap().as_ptr() as u64
            } else {
                0
            };
            // The view's own bit is mostly clear; those of others are not.
            let bit = 1u64 << self.view.get::<u8>(ID);
            let seen = |random: &mut Random| {
                let word = random.next() & random.next();
                if random.below(5) == 0 { word | bit } else { word & !bit }
            };
            let (hits, hidden, flags) = (seen(&mut self.random), seen(&mut self.random), self.random.next() as u32);
            // SAFETY: as above.
            unsafe {
                self.long(0x08, false).add(row).write(handle);
                for ours in [false, true] {
                    self.long(0xa8, ours).add(row).write(hits);
                    self.long(0xb0, ours).add(row).write(hidden);
                }
                self.column(0xa0).add(row).write(flags);
                (self.rows(true).flags).add(row).write(flags);
            }
        }
    }

    /// Moves a box, now and then, to where one of the view's comparisons
    /// turns.
    fn touch(&mut self, kind: Kind, center: &mut [f32; 3], extent: [f32; 3]) {
        match self.random.below(4) {
            0 => {
                // Its farthest corner back onto a plane.
                let i = self.random.below(8);
                let part = |p: usize| self.view.get::<f32>(PLANES + i * 0x40 + p * 0x10);
                let normal = [part(0), part(1), part(2)];
                let corner: [f32; 3] =
                    std::array::from_fn(|i| if normal[i] > 0.0 { center[i] - extent[i] } else { center[i] + extent[i] });
                let over = dot(normal, corner) + part(3);
                let along = dot(normal, normal);
                for i in 0..3 {
                    center[i] = nudge(&mut self.random, center[i] - normal[i] * over / along);
                }
            }
            1 => {
                // Its side onto a sphere, or a range.
                let axis = self.random.below(3);
                let at = one_of(&mut self.random, &[NEAR, LIMIT, 0, 0]);
                let (from, reach): ([f32; 3], f32) = if at == 0 {
                    let tier = self.random.below(7) * 8 + one_of(&mut self.random, &[0, 4]);
                    (self.context.get(BLOCK_EYE), self.view.get(RANGES + tier))
                } else {
                    let part = |p: usize| self.view.get::<f32>(at + p * 0x10);
                    ([part(0), part(1), part(2)], part(3))
                };
                let from_corner = self.random.below(2) == 0;
                if reach < 1e8 && from_corner {
                    // Some way off along every axis, where the order of the
                    // sums is in the last bit.
                    let way = unit([0; 3].map(|_| between(&mut self.random, -1.0, 1.0)));
                    let whole = kind == Kind::Distant && at == 0;
                    let reach = if whole { reach + dot(extent, extent).sqrt() } else { reach };
                    for i in 0..3 {
                        let side = if whole { 0.0 } else { extent[i].copysign(way[i]) };
                        center[i] = nudge(&mut self.random, from[i] + way[i] * reach + side);
                    }
                } else if reach < 1e8 {
                    let side = if self.random.below(2) == 0 { 1.0 } else { -1.0 };
                    let size = match kind {
                        Kind::Distant => dot(extent, extent).sqrt(),
                        _ => extent[axis] * one_of(&mut self.random, &[1.0, -1.0]),
                    };
                    *center = from;
                    center[axis] = nudge(&mut self.random, from[axis] + side * (reach + size));
                }
            }
            2 if kind == Kind::Distant => {
                // The distance from which the title hides what is narrow.
                // SAFETY: a setting, in this test's own copy of the image.
                let reach: f32 = unsafe { read(self.image + 0x855_0ac0) };
                let from: [f32; 3] = self.view.get(EYE);
                let way = unit([0; 3].map(|_| between(&mut self.random, -1.0, 1.0)));
                for i in 0..3 {
                    center[i] = nudge(&mut self.random, from[i] + way[i] * reach);
                }
            }
            _ => {}
        }
    }

    /// Moves all objects beyond the last plane of the view.
    fn away(&mut self) {
        self.view.put(SIDES, 6u32);
        for axis in 0..3 {
            let normal: f32 = self.view.get(PLANES + 5 * 0x40 + axis * 0x10);
            for row in 0..self.count {
                // SAFETY: a row of a column.
                unsafe { *self.column(0x38 + axis * 8).add(row).cast::<f32>() += normal * 1e5 };
            }
        }
    }

    fn out(&mut self) -> Rows {
        let mut rows = Fields::new(size_of::<Rows>());
        for (i, column) in self.scratch.iter_mut().enumerate().skip(1) {
            rows.put(i * 8, column.as_mut_ptr() as usize);
        }
        // SAFETY: made of as many addresses.
        unsafe { read(rows.at()) }
    }

    /// Has `test`, the title's function at an address, test the block.
    fn run(&mut self, test: usize, rows: &Rows) {
        let mut out = self.out();
        // SAFETY: the title's own function, or what stands for it, on the
        // memory above.
        unsafe {
            std::mem::transmute::<usize, Test>(test)(
                self.context.at(),
                &raw mut out as usize,
                rows,
                self.count as u32,
                self.view.at(),
                self.channels,
            );
        }
    }

    pub(super) fn title(&mut self) {
        let rows = self.rows(false);
        self.run(self.image + TEST, &rows);
    }

    pub(super) fn ours(&mut self) -> bool {
        let rows = self.rows(true);
        // SAFETY: as above.
        unsafe { test(self.context.at(), &rows, self.count, self.view.at(), self.channels) }
    }

    fn found(&self, ours: bool) -> (Vec<u64>, Vec<u64>, Vec<u32>) {
        let rows = self.rows(ours);
        let all = self.count.next_multiple_of(4);
        // SAFETY: the columns above.
        unsafe {
            (
                std::slice::from_raw_parts(rows.hidden, all).to_vec(),
                std::slice::from_raw_parts(rows.hits, all).to_vec(),
                std::slice::from_raw_parts(rows.flags, all).to_vec(),
            )
        }
    }
}

/// Turns `views` views of `kind` and compares every row of all three
/// columns, and how many objects were hidden, left and covered.
fn compare(kind: Kind, views: usize, seed: u64) {
    let image = bench::map();
    // SAFETY: this test's own copy of the image.
    unsafe { same(image, &CODE) }.unwrap();
    BASE.store(image, Ordering::Relaxed);
    let _tls = Tls::new();
    let mut stage = Stage::new(image, seed);
    let (mut objects, mut was, mut hidden, mut covered, mut refused) = (0, 0, 0, 0, 0);
    let mut differ: Vec<String> = Vec::new();
    for case in 0..views {
        stage.turn(kind);
        let (before, hits, _) = stage.found(true);
        if !stage.ours() {
            assert_eq!(before, stage.found(true).0, "refused, but something was written");
            refused += 1;
            continue;
        }
        stage.title();
        let (ours, theirs) = (stage.found(true), stage.found(false));
        let bit = 1u64 << stage.view.get::<u8>(ID);
        let count = |of: &[u64]| of[..stage.count].iter().filter(|&w| w & bit != 0).count();
        objects += stage.count;
        was += count(&before);
        hidden += count(&theirs.0) - count(&before);
        covered += count(&theirs.1) - count(&hits);
        if ours != theirs {
            let row = (0..ours.0.len())
                .find(|&i| (ours.0[i], ours.1[i], ours.2[i]) != (theirs.0[i], theirs.1[i], theirs.2[i]))
                .unwrap();
            differ.push(format!(
                "case {case}: row {row} of {}, before {}, ours {}/{}, the title's {}/{}, flags {:#x}, block {:#x}",
                stage.count,
                before[row] & bit != 0,
                ours.0[row] & bit != 0,
                ours.1[row] & bit != 0,
                theirs.0[row] & bit != 0,
                theirs.1[row] & bit != 0,
                stage.view.get::<u64>(FLAGS),
                stage.context.get::<u32>(BLOCK),
            ));
        }
    }
    println!(
        "{kind:?}: {views} views, {refused} left to the title, {objects} objects, {was} hidden before, {hidden} hidden, {covered} covered"
    );
    assert!(differ.is_empty(), "{} views differ:\n{}", differ.len(), differ[..differ.len().min(20)].join("\n"));
    assert!(hidden > objects / 20 && hidden + was < objects * 19 / 20);
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn plain_views_are_the_titles() {
    compare(Kind::Plain, 60_000, 0x9_6f50);
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn views_with_a_picture_are_the_titles() {
    compare(Kind::Camera, 60_000, 0x9_6f51);
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn distant_views_are_the_titles() {
    compare(Kind::Distant, 60_000, 0x9_6f52);
}

/// Where the one call of the function goes in `image`.
fn called(image: usize) -> usize {
    // SAFETY: a call in the test's copy, placed or not.
    unsafe {
        assert_eq!(read::<u8>(image + CALL), 0xe8);
        (image + CALL + 5).wrapping_add_signed(read::<i32>(image + CALL + 1) as isize)
    }
}

/// With `objects` and this placed, in any order, or either, or none: what
/// the call leaves is what the untouched function does, and the comparisons
/// made on the way say so.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn it_goes_with_the_objects_placed_or_not() {
    bench::switch_on();
    let untouched = bench::map();
    let _tls = Tls::new();
    let flag = Box::leak(Box::new(1u8)) as *mut u8;
    let objects = crate::title_tasks::objects::install as unsafe fn(usize, usize) -> Result<(), String>;
    let views = install as unsafe fn(usize, usize) -> Result<(), String>;
    // The boxes and the grids too, which this asks through the title's own.
    let (boxes, grids) = (
        super::super::boxes::install as unsafe fn(usize, usize) -> Result<(), String>,
        super::super::grids::install as unsafe fn(usize, usize) -> Result<(), String>,
    );
    let orders: [&[_]; 6] =
        [&[], &[objects], &[views], &[objects, views], &[views, objects], &[grids, boxes, views, objects]];
    for (i, order) in orders.into_iter().enumerate() {
        let image = bench::map();
        for &place in order {
            // SAFETY: this test's own copy, that nothing runs yet.
            unsafe { place(image, flag as usize) }.unwrap();
        }
        assert_eq!(called(image) == image + TEST, i < 2);
        let mut stage = Stage::new(untouched, 0x4f2_c80b + i as u64);
        stage.other = image;
        let mut compared = 0;
        for case in 0..18_000 {
            // SAFETY: read by the title's code of this thread alone.
            unsafe { flag.write_volatile(u8::from(case % 5 != 0)) };
            stage.turn([Kind::Plain, Kind::Camera, Kind::Distant][case % 3]);
            let rows = stage.rows(true);
            stage.run(called(image), &rows);
            stage.title();
            assert!(stage.found(true) == stage.found(false), "order {i}, case {case}");
            let told = bench::told();
            assert!(told.iter().all(|&same| same), "order {i}, case {case}");
            compared += told.len();
        }
        assert_eq!(compared > 200, i >= 2, "order {i}: {compared} compared");
    }
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn the_check_tells_a_wrong_answer() {
    bench::switch_on();
    let image = bench::map();
    BASE.store(image, Ordering::Relaxed);
    let _tls = Tls::new();
    let mut stage = Stage::new(image, 9);
    let mut wrong = 0;
    for case in 0..3_000 {
        stage.turn([Kind::Plain, Kind::Camera, Kind::Distant][case % 3]);
        let (ours, theirs, mut out) = (stage.rows(true), stage.rows(false), stage.out());
        let (context, view, count, channels) = (stage.context.at(), stage.view.at(), stage.count, stage.channels);
        let row = stage.random.below(count);
        let column = stage.random.below(3);
        let mut done = false;
        // One bit of one object, in ours alone.
        let spoiled = |rows: &Rows| {
            // SAFETY: the columns of the stage.
            unsafe {
                done = test(context, rows, count, view, channels);
                if done && case % 2 == 0 {
                    let bit = 1u64 << read::<u8>(view + ID);
                    match column {
                        0 => *rows.hidden.add(row) ^= bit,
                        1 => *rows.hits.add(row) ^= bit,
                        _ => *rows.flags.add(row) ^= 8,
                    }
                }
                done
            }
        };
        // SAFETY: as above.
        unsafe { check(context, &raw mut out as usize, &ours, count as u32, view, channels, spoiled) };
        stage.run(image + TEST, &theirs);
        let same = stage.found(true) == stage.found(false);
        assert_eq!(same, !done || case % 2 != 0, "case {case}");
        assert_eq!(bench::told(), if done { vec![same] } else { vec![] }, "case {case}");
        wrong += usize::from(!same);
    }
    assert!(wrong > 1_000, "{wrong}");
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn times() {
    let image = bench::map();
    BASE.store(image, Ordering::Relaxed);
    let _tls = Tls::new();
    const FAR: u64 = 1 << 1 | 1 << 12 | 1 << 13 | 1 << 18 | 1 << 40 | 1 << 41 | 1 << 44;
    let views = [
        ("sides", Kind::Plain, 1),
        ("sides, all beyond one", Kind::Plain, 1),
        ("sides, range and limit", Kind::Plain, 1 | 1 << 12 | 1 << 13 | 1 << 20),
        ("sphere and range", Kind::Plain, 2 | 1 << 12 | 1 << 13),
        ("sides and lamps", Kind::Plain, 1 | 1 << 33),
        ("picture", Kind::Camera, 1 << 2),
        ("picture, grids and occluders", Kind::Camera, 1 << 2 | 1 << 15 | 1 << 21 | 1 << 22),
        ("distant", Kind::Distant, FAR),
    ];
    for (name, kind, flags) in views {
        for count in [8, 40, 160, 320] {
            let mut stages: Vec<Stage> = (0..12)
                .map(|i| {
                    let mut stage = Stage::new(image, 0x9_6f50 + i);
                    stage.asked = Some((flags, count));
                    stage.turn(kind);
                    while !stage.ours() {
                        stage.turn(kind);
                    }
                    if name.ends_with("beyond one") {
                        stage.away();
                    }
                    stage
                })
                .collect();
            let mut stages: Vec<_> =
                stages.iter_mut().map(|s| (s.out(), s.rows(false), s.found(false).0, s)).collect();
            let mut run = |what: u8| {
                time(|| {
                    for (out, rows, before, stage) in &mut stages {
                        let (context, view) = (stage.context.at(), stage.view.at());
                        // SAFETY: the column, as it was, and the test of it.
                        unsafe {
                            std::ptr::copy_nonoverlapping(before.as_ptr(), rows.hidden, before.len());
                            if what == 0 {
                                let test = at::<Test>(TEST);
                                test(context, out as *mut Rows as usize, rows, count as u32, view, stage.channels);
                            } else if what == 1 {
                                std::hint::black_box(test(context, rows, count, view, stage.channels));
                            }
                        }
                    }
                }) / 12.0
            };
            let (copy, title, ours) = (run(2), run(0), run(1));
            println!("title {:.0} ns, ours {:.0} ns: {name}, {count} objects", title - copy, ours - copy);
        }
    }
}
