//! `spheres` and `buckets`: two short functions of the title.
//!
//! - `spheres` (0x54c03e0): of the spheres of some blocks of eight, those a
//!   point lies in, their indices and squared distances packed at the end of
//!   two arrays. The title does eight at a time too, and stores for every
//!   block; here a block none of whose spheres is picked stores nothing, and
//!   one or two blocks, the most frequent, have no loop.
//! - `buckets` (0x55ae100): every list of a table moved to the table's free
//!   list. The title looks at every slot; here empty ones go sixteen at a
//!   time, in the same order.
//!
//! Adapted from GPL-3.0 code of another project.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's arrays throughout, at the indices its own loops use

use std::arch::x86_64::*;
use std::sync::atomic::AtomicUsize;

use super::{Code, Item, over, same, title};

static SPHERES_ITEM: Item = Item::new("spheres");
static BUCKETS_ITEM: Item = Item::new("buckets");

#[derive(Clone, Copy)]
#[repr(C)]
struct Spheres {
    count: i32,
    x: *const f32,
    y: *const f32,
    z: *const f32,
    radius_squared: *const f32,
}

#[repr(align(64))]
struct Lookup([[u8; 8]; 256]);

static PACK: Lookup = {
    let mut rows = [[0; 8]; 256];
    let mut mask = 0usize;
    while mask < 256 {
        let mut bits = mask;
        let mut row = [mask.trailing_ones() as u8; 8];
        let mut i = 0;
        while bits != 0 {
            row[i] = bits.trailing_zeros() as u8;
            bits &= bits - 1;
            i += 1;
        }
        rows[mask] = row;
        mask += 1;
    }
    Lookup(rows)
};

#[target_feature(enable = "avx2,fma,popcnt")]
unsafe fn select(
    indices: *mut u32,
    distances: *mut f32,
    written: u32,
    spheres: *const Spheres,
    first: u32,
    end: u32,
    center: *const f32,
) -> u32 {
    match end.checked_sub(first) {
        None | Some(0) => written,
        Some(1) => unsafe { compact::<1>(indices, distances, written, spheres, first, end, center) },
        Some(2) => unsafe { compact::<2>(indices, distances, written, spheres, first, end, center) },
        _ => unsafe { compact::<0>(indices, distances, written, spheres, first, end, center) },
    }
}

#[inline(always)]
unsafe fn compact<const N: u32>(
    indices: *mut u32,
    distances: *mut f32,
    mut written: u32,
    spheres: *const Spheres,
    first: u32,
    end: u32,
    center: *const f32,
) -> u32 {
    unsafe {
        let spheres = *spheres;
        let count = _mm256_set1_epi32(spheres.count);
        let x = _mm256_set1_ps(*center);
        let y = _mm256_set1_ps(*center.add(1));
        let z = _mm256_set1_ps(*center.add(2));
        let lanes = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
        let mut ids = _mm256_or_si256(_mm256_set1_epi32((first << 3) as i32), lanes);
        let blocks = if N == 0 { end - first } else { N };
        for i in 0..blocks {
            let block = first + i;
            let start = block as usize * 8;
            let dx = _mm256_sub_ps(_mm256_loadu_ps(spheres.x.add(start)), x);
            let dy = _mm256_sub_ps(_mm256_loadu_ps(spheres.y.add(start)), y);
            let dz = _mm256_sub_ps(_mm256_loadu_ps(spheres.z.add(start)), z);
            let xy = _mm256_fmadd_ps(dy, dy, _mm256_mul_ps(dx, dx));
            let d2 = _mm256_fmadd_ps(dz, dz, xy);
            let radius = _mm256_loadu_ps(spheres.radius_squared.add(start));
            let inside = _mm256_cmp_ps::<_CMP_LE_OS>(d2, radius);
            let valid = _mm256_and_ps(inside, _mm256_castsi256_ps(_mm256_cmpgt_epi32(count, ids)));
            let mask = _mm256_movemask_ps(valid) as u8;
            if mask != 0 {
                let order = _mm256_cvtepu8_epi32(_mm_loadl_epi64(
                    PACK.0[usize::from(mask)].as_ptr().cast(),
                ));
                let positions = _mm256_and_si256(ids, _mm256_castps_si256(valid));
                let values = _mm256_and_ps(d2, valid);
                _mm256_storeu_si256(
                    indices.add(written as usize).cast(),
                    _mm256_permutevar8x32_epi32(positions, order),
                );
                _mm256_storeu_ps(
                    distances.add(written as usize),
                    _mm256_permutevar8x32_ps(values, order),
                );
                written = written.wrapping_add(mask.count_ones());
            }
            ids = _mm256_add_epi32(ids, _mm256_set1_epi32(8));
        }
    }
    written
}

#[repr(C)]
struct Buckets {
    slots: *mut *mut Node,
    capacity: u32,
    _reserved: u32,
    count: u32,
    _storage: [u8; 20],
    free: *mut Node,
}

#[repr(C)]
struct Node {
    free_next: *mut Node,
    _payload: [u8; 24],
    next: *mut Node,
}

const _: () = {
    assert!(std::mem::offset_of!(Buckets, count) == 0x10);
    assert!(std::mem::offset_of!(Buckets, free) == 0x28);
    assert!(std::mem::offset_of!(Node, next) == 0x20);
};

#[target_feature(enable = "avx2")]
unsafe fn recycle(owner: *mut u8) -> *mut Buckets {
    unsafe {
        let table = owner.add(0xf0010).cast::<*mut Buckets>().read();
        let capacity = (*table).capacity as usize;
        let mut left = (*table).count;
        if left != 0 && capacity != 0 {
            let slots = (*table).slots;
            let mut head = (*table).free;
            let mut i = 0;
            while left != 0 && capacity - i >= 16 {
                let mut used = 0;
                for j in (0..16).step_by(4) {
                    let row = _mm256_loadu_si256(slots.add(i + j).cast());
                    let empty = _mm256_cmpeq_epi64(row, _mm256_setzero_si256());
                    used |= (!(_mm256_movemask_pd(_mm256_castsi256_pd(empty)) as u32) & 15) << j;
                }
                while used != 0 && left != 0 {
                    let at = i + used.trailing_zeros() as usize;
                    used &= used - 1;
                    release_chain(slots.add(at), &mut head, &mut left);
                }
                i += 16;
            }
            while left != 0 && i < capacity {
                if !slots.add(i).read().is_null() {
                    release_chain(slots.add(i), &mut head, &mut left);
                }
                i += 1;
            }
            (*table).free = head;
        }
        (*table).count = 0;
        owner.add(0xf001c).cast::<u32>().write(0x3000);
        table
    }
}

#[inline(always)]
unsafe fn release_chain(slot: *mut *mut Node, head: &mut *mut Node, left: &mut u32) {
    unsafe {
        let mut node = slot.read();
        while !node.is_null() {
            let next = (*node).next;
            (*node).free_next = *head;
            *head = node;
            *left = left.wrapping_sub(1);
            node = next;
        }
        slot.write(std::ptr::null_mut());
    }
}

const SPHERES: Code = Code(0x054c_03e0, 0x054c_0527, "bdded1a826987723709702497ffe21d968cc6ca0d314df0a7274915fc8c48f83");
/// `push rsi; push rdi; sub rsp, 0x48`.
const SPHERES_ENTRY: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x48];
static SPHERES_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
type Select = unsafe extern "win64" fn(*mut u32, *mut f32, u32, *const Spheres, u32, u32, *const f32) -> u32;

unsafe extern "win64" fn select_hook(
    indices: *mut u32,
    distances: *mut f32,
    written: u32,
    spheres: *const Spheres,
    first: u32,
    end: u32,
    center: *const f32,
) -> u32 {
    // SAFETY: the title's own call, for its function or ours.
    unsafe {
        if SPHERES_ITEM.on() {
            select(indices, distances, written, spheres, first, end, center)
        } else {
            title::<Select>(&SPHERES_ORIGINAL)(indices, distances, written, spheres, first, end, center)
        }
    }
}

const BUCKETS: Code = Code(0x055a_e100, 0x055a_e182, "25f6fc87a2277f70ea5903ac70e3b89a26568a514d652401bfb125e6132be428");
/// `push rsi; mov rax, [rcx + 0xf0010]`.
const BUCKETS_ENTRY: [u8; 8] = [0x56, 0x48, 0x8b, 0x81, 0x10, 0x00, 0x0f, 0x00];
static BUCKETS_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
type Recycle = unsafe extern "win64" fn(*mut u8) -> *mut Buckets;

unsafe extern "win64" fn recycle_hook(owner: *mut u8) -> *mut Buckets {
    // SAFETY: the title's own call, for its function or ours.
    unsafe { if BUCKETS_ITEM.on() { recycle(owner) } else { title::<Recycle>(&BUCKETS_ORIGINAL)(owner) } }
}

/// # Safety
/// `base` is where the original image is mapped, and no title code runs.
pub(super) unsafe fn install_spheres(base: usize, _flag: usize) -> Result<(), String> {
    // SAFETY: by contract; the function was compared.
    unsafe {
        same(base, &[SPHERES])?;
        over(base, SPHERES.0, &SPHERES_ENTRY, select_hook as *const () as usize, &SPHERES_ORIGINAL)
    }
}

/// # Safety
/// `base` is where the original image is mapped, and no title code runs.
pub(super) unsafe fn install_buckets(base: usize, _flag: usize) -> Result<(), String> {
    // SAFETY: by contract; the function was compared.
    unsafe {
        same(base, &[BUCKETS])?;
        over(base, BUCKETS.0, &BUCKETS_ENTRY, recycle_hook as *const () as usize, &BUCKETS_ORIGINAL)
    }
}

#[cfg(test)]
mod tests {
    use super::super::retail::{self, Aligned, Random, time};
    use super::*;

    struct Grid {
        rows: [Aligned<f32>; 4],
        count: i32,
    }

    impl Grid {
        fn new(random: &mut Random, blocks: usize) -> Grid {
            let mut value = |scale: f32| (random.below(2001) as f32 - 1000.0) / 1000.0 * scale;
            let rows = std::array::from_fn(|row| {
                Aligned::new((0..blocks * 8).map(|_| if row == 3 { value(30.0).powi(2) } else { value(40.0) }))
            });
            Grid { rows, count: (blocks * 8 - random.below(8)) as i32 }
        }
        fn spheres(&self) -> Spheres {
            let [x, y, z, radius_squared] = [0, 1, 2, 3].map(|i| self.rows[i].as_ptr());
            Spheres { count: self.count, x, y, z, radius_squared }
        }
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn spheres_are_those_the_title_picks() {
        let base = retail::title();
        // SAFETY: the title's function, by its hash.
        let theirs: Select = unsafe {
            same(base, &[SPHERES]).unwrap();
            std::mem::transmute::<usize, Select>(base + SPHERES.0)
        };
        let mut random = Random(0x54c0);
        let (mut picked, mut none) = (0, 0);
        for case in 0..6000 {
            let blocks = 1 + random.below(12);
            let mut grid = Grid::new(&mut random, blocks);
            if case % 5 == 0 {
                let at = random.below(blocks * 8);
                grid.rows[random.below(4)][at] = [f32::NAN, f32::INFINITY, -0.0, 0.0][random.below(4)];
            }
            let spheres = grid.spheres();
            let first = random.below(blocks) as u32;
            let end = first + random.below(blocks - first as usize + 1) as u32;
            let written = random.below(5) as u32;
            let center = [grid.rows[0][0], random.below(20) as f32 - 10.0, 0.5];
            let run = |ours: bool| {
                let (mut indices, mut distances) = (vec![7u32; 128], vec![7f32; 128]);
                let (i, d) = (indices.as_mut_ptr(), distances.as_mut_ptr());
                // SAFETY: the arrays above, long enough for every sphere.
                let n = unsafe {
                    if ours {
                        select(i, d, written, &spheres, first, end, center.as_ptr())
                    } else {
                        theirs(i, d, written, &spheres, first, end, center.as_ptr())
                    }
                } as usize;
                indices.truncate(n);
                distances.truncate(n);
                (n, indices, distances.iter().map(|d| d.to_bits()).collect::<Vec<_>>())
            };
            let expected = run(false);
            assert_eq!(run(true), expected, "case {case}");
            if expected.0 > written as usize { picked += 1 } else { none += 1 }
        }
        assert!(picked > 500 && none > 500, "{picked} {none}");
    }

    unsafe extern "win64" fn ours_recycle(owner: *mut u8) -> *mut Buckets {
        // SAFETY: the test's table.
        unsafe { recycle(owner) }
    }

    /// A table of `capacity` slots with lists of nodes in some, in one piece
    /// of memory: `(owner, memory)`.
    fn table(random: &mut Random, capacity: usize, filled: usize) -> (usize, Vec<u64>) {
        let mut memory = vec![0u64; (0xf_0100 + 0x100 + capacity * 8 + (filled * 4 + 4) * 0x40) / 8];
        let owner = memory.as_mut_ptr() as usize;
        let (head, slots) = (owner + 0xf_0100, owner + 0xf_0200);
        let mut node = (slots + capacity * 8).next_multiple_of(0x40);
        let mut count = 0u32;
        // SAFETY: all inside the memory above.
        unsafe {
            ((owner + 0xf_0010) as *mut usize).write(head);
            (head as *mut usize).write(slots);
            ((head + 8) as *mut u32).write(capacity as u32);
            for _ in 0..if capacity == 0 { 0 } else { filled } {
                let slot = (slots + random.below(capacity) * 8) as *mut usize;
                if slot.read() != 0 {
                    continue;
                }
                for _ in 0..1 + random.below(3) {
                    ((node + 0x20) as *mut usize).write(slot.read());
                    slot.write(node);
                    node += 0x40;
                    count += 1;
                }
            }
            ((head + 0x10) as *mut u32).write(count);
            ((head + 0x28) as *mut usize).write(if random.below(2) == 0 { 0 } else { node });
        }
        (owner, memory)
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn buckets_are_emptied_in_the_titles_order() {
        let base = retail::title();
        // SAFETY: the title's function, by its hash.
        let theirs: Recycle = unsafe {
            same(base, &[BUCKETS]).unwrap();
            std::mem::transmute::<usize, Recycle>(base + BUCKETS.0)
        };
        let mut random = Random(0x55ae);
        for case in 0..300 {
            let (capacity, filled) = (random.below(300), random.below(200));
            let (owner, mut memory) = table(&mut random, capacity, filled);
            let before = memory.clone();
            // SAFETY: the table above.
            let expected = unsafe { theirs(owner as *mut u8) };
            let result = memory.clone();
            // The same addresses again, as they were.
            memory.copy_from_slice(&before);
            // SAFETY: as above.
            assert_eq!(unsafe { recycle(owner as *mut u8) }, expected, "case {case}");
            assert!(memory == result, "case {case}: {capacity} slots");
        }
    }

    #[test]
    #[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn times() {
        let base = retail::title();
        // SAFETY: the title's functions, by their hashes.
        let theirs: Select = unsafe {
            same(base, &[SPHERES, BUCKETS]).unwrap();
            std::mem::transmute::<usize, Select>(base + SPHERES.0)
        };
        let grid = Grid::new(&mut Random(3), 40);
        let spheres = grid.spheres();
        let (mut i, mut d) = (vec![0u32; 400], vec![0f32; 400]);
        let (i, d) = (i.as_mut_ptr(), d.as_mut_ptr());
        let center = [0f32; 3];
        for end in [1, 2, 8, 40] {
            // SAFETY: the arrays above.
            let (a, b) = unsafe {
                (
                    time(|| _ = theirs(i, d, 0, &spheres, 0, end, center.as_ptr())),
                    time(|| _ = select(i, d, 0, &spheres, 0, end, center.as_ptr())),
                )
            };
            println!("spheres, {end} blocks: title {a:.1} ns, ours {b:.1} ns");
        }
        // SAFETY: the title's function, by its hash above.
        let theirs = unsafe { std::mem::transmute::<usize, Recycle>(base + BUCKETS.0) };
        for (capacity, filled) in [(64, 4), (256, 16), (1024, 200)] {
            let (owner, mut memory) = table(&mut Random(9), capacity, filled);
            let owner = owner as *mut u8;
            // What a call changes, after the megabyte before it.
            let changed = 0xf_0000 / 8;
            let before = memory[changed..].to_vec();
            let mut restore = || memory[changed..].copy_from_slice(&before);
            // The lists are linked anew each time: that alone is taken off.
            let copy = time(&mut restore);
            // SAFETY: the table above.
            let [a, b] = [theirs, ours_recycle as Recycle].map(|f| {
                time(|| {
                    restore();
                    unsafe { f(owner) };
                })
            });
            println!("buckets, {capacity} slots: title {:.0} ns, ours {:.0} ns", a - copy, b - copy);
        }
    }
}
