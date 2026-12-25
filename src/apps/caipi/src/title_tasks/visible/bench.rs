//! What the tests of [`super`] share: the title's code made callable, and
//! scenes to ask it about.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::OnceLock;

use super::super::retail::{self, Aligned, Random};

thread_local! {
    /// What [`super::checked`] was told on this thread.
    pub(super) static TOLD: RefCell<Vec<bool>> = const { RefCell::new(Vec::new()) };

    /// Room in the block this program itself has on each thread. The title
    /// takes the first block for its own (it is, in the game) and reads a word
    /// at 0x1448 of it, which says whether to clear a buffer it then fills.
    static ROOM: [Cell<u64>; 0x400] = const { [const { Cell::new(0) }; 0x400] };
}

/// What was said to the checks since the last call.
pub(super) fn told() -> Vec<bool> {
    TOLD.take()
}

/// Turns the switch and the comparisons on, as the game's environment would.
pub(super) fn switch_on() {
    // SAFETY: each test runs in a process of its own, before any other thread
    // of it reads the environment.
    unsafe {
        std::env::set_var("CAIPI_TITLE_TASKS", "1");
        std::env::set_var("CAIPI_TITLE_TASKS_CHECK", "1");
    }
    caipi_gpu::pack::start();
    assert!(caipi_gpu::title_tasks::checking());
}

/// Where the image names what it imports, and what stands for it here
/// (`memcpy` has its place from [`retail::map`]).
const IMPORTS: [(usize, usize); 3] = [
    (0x679_4350, 0x679_7d8c),
    (0x679_4368, 0x679_7daa),
    (0x679_4620, 0x679_82b8),
];
/// Where the title keeps the number of its block of thread variables.
const TLS_INDEX: usize = 0x6e0_8b2c;
const SLOT: usize = 60;

unsafe extern "C" {
    fn memcmp(a: *const c_void, b: *const c_void, len: usize) -> i32;
    fn memset(to: *mut c_void, value: i32, len: usize) -> *mut c_void;
    fn atan2f(y: f32, x: f32) -> f32;
}

/// A copy of the image whose code can call the C library and, on a thread
/// that holds [`Tls`], reach thread variables.
pub(super) fn map() -> usize {
    let image = retail::map();
    let functions = [memcmp as *const () as usize, memset as *const () as usize, atan2f as *const () as usize];
    for ((slot, name), function) in IMPORTS.into_iter().zip(functions) {
        // SAFETY: a slot of the copy, by the name the image has in it.
        unsafe {
            let slot = (image + slot) as *mut usize;
            assert_eq!(slot.read(), name);
            slot.write(function);
        }
    }
    // SAFETY: as above.
    unsafe { ((image + TLS_INDEX) as *mut u32).write(SLOT as u32) };
    image
}

/// The same copy for all that change nothing in it.
pub(super) fn title() -> usize {
    static AT: OnceLock<usize> = OnceLock::new();
    *AT.get_or_init(map)
}

/// While it lives, this thread has a block of variables for the title, all
/// zero but the byte that says they are set up.
pub(super) struct Tls {
    was: usize,
    _table: Box<[usize; 64]>,
    _block: Aligned<u64>,
}

impl Tls {
    pub(super) fn new() -> Tls {
        // So that it is not left out of the program.
        ROOM.with(|room| std::hint::black_box(room)[0].set(0));
        let mut block = Aligned::new([0u64; 0x400]);
        block[1] = 1;
        let mut table = Box::new([0usize; 64]);
        let was: usize;
        // SAFETY: the thread's own table of blocks, whose first entries are
        // copied (there are fewer modules than that here); the new one stands
        // in until the drop puts the old one back.
        unsafe {
            std::arch::asm!("mov {}, gs:[0x58]", out(reg) was);
            std::ptr::copy_nonoverlapping(was as *const usize, table.as_mut_ptr(), 16);
            table[SLOT] = block.as_ptr() as usize;
            std::arch::asm!("mov gs:[0x58], {}", in(reg) table.as_ptr());
        }
        Tls { was, _table: table, _block: block }
    }
}

impl Drop for Tls {
    fn drop(&mut self) {
        // SAFETY: the thread's own table, as it was.
        unsafe { std::arch::asm!("mov gs:[0x58], {}", in(reg) self.was) };
    }
}

pub(super) fn between(random: &mut Random, from: f32, to: f32) -> f32 {
    from + (to - from) * (random.below(1 << 24) as f32 / (1 << 24) as f32)
}

/// One of `values`.
pub(super) fn one_of<T: Copy>(random: &mut Random, values: &[T]) -> T {
    values[random.below(values.len())]
}

/// Three axes at right angles, turned at random; most views are near level.
pub(super) fn axes(random: &mut Random) -> [[f32; 3]; 3] {
    let yaw = between(random, -3.2, 3.2);
    let pitch = if random.below(4) == 0 { between(random, -1.57, 1.57) } else { between(random, -0.3, 0.3) };
    let ((sy, cy), (sp, cp)) = (yaw.sin_cos(), pitch.sin_cos());
    // Right, up, ahead.
    [[cy, sy, 0.0], [-sy * -sp, cy * -sp, cp], [-sy * cp, cy * cp, sp]]
}

/// The corners of what a camera sees, near then far, each once around.
pub(super) fn frustum(random: &mut Random) -> [[f32; 4]; 8] {
    let axes = axes(random);
    let far_out = one_of(random, &[10.0, 500.0, 4000.0, 9000.0]);
    let eye: [f32; 3] = std::array::from_fn(|i| between(random, -far_out, far_out) * if i == 2 { 0.05 } else { 1.0 });
    let near = one_of(random, &[0.05, 0.1, 0.4, 2.0]);
    let far = one_of(random, &[30.0, 200.0, 1000.0, 8000.0]);
    let tall = between(random, 0.1, 1.2);
    let wide = tall * one_of(random, &[1.0, 1.7777, 2.4]);
    std::array::from_fn(|i| {
        let away = if i < 4 { near } else { far };
        let across = [-1.0, 1.0, 1.0, -1.0][i & 3] * wide * away;
        let up = [-1.0, -1.0, 1.0, 1.0][i & 3] * tall * away;
        std::array::from_fn(|k| {
            let k = if k == 3 { 0 } else { k };
            eye[k] + axes[0][k] * across + axes[1][k] * up + axes[2][k] * away
        })
    })
}

/// A camera and what the title keeps of it to see what occluders hide: the
/// numbers of its scene, and a picture of 64 by 36 cells of four samples,
/// each one over the distance of what is there.
pub(super) struct Picture {
    pub(super) eye: [f32; 3],
    /// Right, up, ahead.
    pub(super) axes: [[f32; 3]; 3],
    /// How far the picture reaches to a side and up, at a distance of one.
    pub(super) wide: f32,
    pub(super) tall: f32,
    pub(super) near: f32,
    pub(super) scale: f32,
    pub(super) scene: Aligned<f32>,
    pub(super) depths: Aligned<f32>,
}

impl Picture {
    pub(super) fn new(random: &mut Random, eye: [f32; 3], axes: [[f32; 3]; 3], wide: f32, tall: f32, near: f32) -> Picture {
        let mut scene = Aligned::new([0f32; 0x100 / 4]);
        let [right, up, ahead] = axes;
        // Cells times the distance, the distance, and the distance.
        let mix = |a: [f32; 3], x: f32, y: f32| -> [f32; 3] { std::array::from_fn(|i| a[i] * x + ahead[i] * y) };
        for (axis, row) in [mix(right, 32.0 / wide, 32.0), mix(up, -18.0 / tall, 18.0), ahead, ahead].into_iter().enumerate() {
            for i in 0..3 {
                scene[i * 4 + axis] = row[i];
            }
            scene[12 + axis] = -(row[0] * eye[0] + row[1] * eye[1] + row[2] * eye[2]);
        }
        let scale = one_of(random, &[1.0f32, 0.5, 0.01]);
        let shift = one_of(random, &[0.0f32, 0.0, 0.05]) * scale;
        let least = one_of(random, &[0.0f32, 0.2, 2.0]) * scale;
        let frame = one_of(random, &[[0.0f32, 0.0, 64.0, 36.0], [0.0, 0.0, 64.0, 36.0], [2.0, 1.0, 60.0, 30.0]]);
        scene[0x80 / 4..][..4].copy_from_slice(&frame);
        scene[0x90 / 4..][..4].copy_from_slice(&[0.0, 0.0, 64.0, 36.0]);
        scene[0xa0 / 4..][..4].fill(least);
        scene[0xc0 / 4..][..6].copy_from_slice(&[scale, scale, near, near, shift, shift]);
        Picture { eye, axes, wide, tall, near, scale, scene, depths: Aligned::new(vec![0f32; 64 * 36 * 4]) }
    }

    /// Fills the picture: `back` is behind all, or nothing if it is 0; before
    /// it some rectangles, at distances about `away`, and holes in what is
    /// there.
    pub(super) fn draw(&mut self, random: &mut Random, back: f32, rectangles: usize, away: impl Fn(&mut Random) -> f32) {
        let over = |distance: f32| if distance > 0.0 { 1.0 / (distance * self.scale) } else { 0.0 };
        self.depths.fill(over(back));
        for _ in 0..rectangles {
            let (left, top) = (random.below(64), random.below(36));
            let (right, bottom) = (left + 1 + random.below(64 - left), top + 1 + random.below(36 - top));
            let depth = over(away(random));
            let hole = random.below(3) == 0;
            for y in top..bottom {
                for x in left..right {
                    for sample in 0..4 {
                        // An edge now and then through a cell.
                        if (x == left || y == top) && random.below(4) == 0 {
                            continue;
                        }
                        let at = &mut self.depths[(y * 64 + x) * 4 + sample];
                        *at = if hole { depth } else { at.max(depth) };
                    }
                }
            }
        }
    }

    /// The place that is `away` ahead, in the picture at `x`, `y`.
    pub(super) fn place(&self, x: f32, y: f32, away: f32) -> [f32; 3] {
        let [right, up, ahead] = self.axes;
        let (across, high) = ((x / 32.0 - 1.0) * self.wide * away, (1.0 - y / 18.0) * self.tall * away);
        std::array::from_fn(|i| self.eye[i] + right[i] * across + up[i] * high + ahead[i] * away)
    }
}
