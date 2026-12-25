//! `dependencies`: how many jobs each job of a graph still waits for.
//!
//! The title keeps the counts of a graph's jobs (0x220 bytes of bits, one a
//! job) as seven planes of bits, the lowest first, and behind them a row of
//! the jobs whose count is not zero. When a job ends, one is taken from the
//! count of every job its row of the matrix at `[graph + 0x1aa0]` names;
//! when one starts to wait, one is added. The title does both 16 bytes at a
//! time; here it is 32, and planes no bit of the row touches are only read.
//!
//! Adapted from GPL-3.0 code of another project.

use std::arch::x86_64::*;
use std::sync::atomic::AtomicUsize;

use super::{Code, either, jump, Item, over, same, title};

static ITEM: Item = Item::new("dependencies");

/// Bytes of a plane and of a row of the matrix.
const STRIDE: usize = 0x220;
const MATRIX: usize = 0x1aa0;
const COUNTS: usize = 0x310;
/// Set when the counts changed.
const CHANGED: usize = 0x1850;

const RELEASE: usize = 0x04e5_3ad0;
const RELEASE_ENTRY: [u8; 11] = [
    0x48, 0x0f, 0xbf, 0xc2, // movsx rax, dx
    0x48, 0xc7, 0xc2, 0xe0, 0xfd, 0xff, 0xff, // mov rdx, -0x220
];
/// The loop that adds, inside the function at 0x4e53ef0, and where the
/// title's code goes on behind it: with RAX, the job, and RCX, the graph.
const ADD: usize = 0x04e5_4025;
const ADD_END: usize = 0x04e5_4135;
const ADD_OLD: [u8; 7] = [0x4c, 0x69, 0xd0, 0x20, 0x02, 0x00, 0x00]; // imul r10, rax, 0x220

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
type Release = unsafe extern "win64" fn(*mut u8, i16);

unsafe extern "win64" fn release(graph: *mut u8, job: i16) {
    // SAFETY: the title's own call, for its function or ours.
    unsafe {
        if ITEM.on() {
            ours::<false>(graph, job as u32);
        } else {
            title::<Release>(&ORIGINAL)(graph, job);
        }
    }
}

unsafe extern "win64" fn add(graph: *mut u8, job: u32) {
    // SAFETY: the title's own graph and job, from the registers of its loop.
    unsafe { ours::<true>(graph, job) }
}

/// Adds the row of `job` to the counts of `graph`, or takes it from them.
#[target_feature(enable = "avx2")]
unsafe fn ours<const ADD: bool>(graph: *mut u8, job: u32) {
    // SAFETY: `graph` is the title's, with the planes, the row behind them
    // and the matrix its own loops read and write at the same offsets.
    unsafe {
        let row = graph.add(MATRIX).cast::<*const u8>().read().add(job as usize * STRIDE);
        let counts = graph.add(COUNTS);
        let update = |offset: usize, half: bool| {
            let load = |p: *const u8| {
                if half {
                    _mm256_zextsi128_si256(_mm_loadu_si128(p.cast()))
                } else {
                    _mm256_loadu_si256(p.cast())
                }
            };
            let store = |p: *mut u8, value| {
                if half {
                    _mm_storeu_si128(p.cast(), _mm256_castsi256_si128(value));
                } else {
                    _mm256_storeu_si256(p.cast(), value);
                }
            };
            let mut carry = load(row.add(offset));
            let mut any = _mm256_setzero_si256();
            if _mm256_testz_si256(carry, carry) != 0 {
                for bit in 0..7 {
                    any = _mm256_or_si256(any, load(counts.add(bit * STRIDE + offset)));
                }
            } else {
                for bit in 0..7 {
                    let plane = counts.add(bit * STRIDE + offset);
                    let old = load(plane);
                    let new = _mm256_xor_si256(old, carry);
                    carry = if ADD { _mm256_and_si256(old, carry) } else { _mm256_andnot_si256(old, carry) };
                    any = _mm256_or_si256(any, new);
                    store(plane, new);
                }
            }
            store(counts.add(7 * STRIDE + offset), any);
        };
        // 0x220 is 32 * 17: whole loads, from a 32-byte boundary where the
        // graph lies on a 16-byte one.
        let head = counts.addr() & 16;
        if head != 0 {
            update(0, true);
        }
        for offset in (head..STRIDE - head).step_by(32) {
            update(offset, false);
        }
        if head != 0 {
            update(STRIDE - 16, true);
        }
        if !ADD {
            graph.add(CHANGED).write(1);
        }
    }
}

const CODE: [Code; 2] = [
    Code(RELEASE, 0x04e5_3b30, "cea652fbdda881b70ce43be5ee9f2fe4ff24dfbcbfd30c3e89191bdd2081914b"),
    Code(ADD, ADD_END, "3a4b78fb2563100f6be6e4e2d8270e01d4f676c85fb86f05776803399c2a5c70"),
];

/// # Safety
/// `base` is where the original image is mapped, and no title code runs.
pub(super) unsafe fn install(base: usize, flag: usize) -> Result<(), String> {
    // The loop leaves RAX and RCX as they were, and the title's code behind
    // it reads R8 and R9 it set before; ours may lose all of them, and RDX.
    let mut ours = vec![
        0x50, 0x51, 0x52, 0x41, 0x50, 0x41, 0x51, // push rax, rcx, rdx, r8, r9
        0x48, 0x83, 0xec, 0x28, // sub rsp, 0x28
        0x89, 0xc2, // mov edx, eax
        0x48, 0xb8, // mov rax, add
    ];
    ours.extend((add as *const () as u64).to_le_bytes());
    ours.extend([
        0xff, 0xd0, // call rax
        0x48, 0x83, 0xc4, 0x28, // add rsp, 0x28
        0x41, 0x59, 0x41, 0x58, 0x5a, 0x59, 0x58, // pop r9, r8, rdx, rcx, rax
    ]);
    ours.extend(jump(base + ADD_END));
    // SAFETY: by contract; the code was compared, no branch of the function
    // enters the covered instruction but at its first byte (12/23).
    unsafe {
        same(base, &CODE)?;
        over(base, RELEASE, &RELEASE_ENTRY, release as *const () as usize, &ORIGINAL)?;
        caipi_loader::jump_stub(base + ADD, &ADD_OLD, &either(flag, base + ADD, &ADD_OLD, &ours))
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::super::retail::{self, Frame, Random, time};
    use super::*;

    const JOBS: usize = 40;

    /// A graph at 16 or 32 bytes, its counts and its matrix at random.
    struct Graph {
        memory: Vec<u128>,
        matrix: Vec<u128>,
        at: usize,
    }

    impl Graph {
        fn new(random: &mut Random, odd: bool) -> Graph {
            let mut graph = Graph { memory: vec![0; 0x2000 / 16 + 4], matrix: vec![0; JOBS * STRIDE / 16], at: 0 };
            let start = graph.memory.as_ptr() as usize;
            graph.at = start.next_multiple_of(32) + if odd { 16 } else { 0 };
            let mut word = || u128::from(random.next()) << 64 | u128::from(random.next());
            graph.memory.iter_mut().for_each(|w| *w = word());
            for (at, w) in graph.matrix.iter_mut().enumerate() {
                // Rows from empty to full, most with few bits.
                *w = match at / (STRIDE / 16) % 5 {
                    0 => 0,
                    1 => word(),
                    _ if word() % 7 == 0 => 1 << (word() % 128),
                    _ => 0,
                };
            }
            let matrix = graph.matrix.as_ptr() as u64;
            // SAFETY: inside the memory above.
            unsafe { ((graph.at + MATRIX) as *mut u64).write(matrix) };
            graph
        }
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn counts_change_as_the_title_changes_them() {
        let base = retail::title();
        retail::stop(base + ADD_END);
        // SAFETY: the title's function, by its hash.
        let theirs: Release = unsafe {
            same(base, &CODE[..1]).unwrap();
            std::mem::transmute::<usize, Release>(base + RELEASE)
        };
        let mut random = Random(0x4e53);
        for case in 0..4000 {
            let mut graph = Graph::new(&mut random, case % 2 != 0);
            let job = random.below(JOBS) as u32;
            let before = graph.memory.clone();
            for adds in [false, true] {
                graph.memory.copy_from_slice(&before);
                let at = graph.at as *mut u8;
                let mut frame = Frame::new();
                frame.regs[0] = u64::from(job);
                frame.regs[1] = at as u64;
                // SAFETY: the graph above, for the title's code and ours.
                unsafe {
                    if adds {
                        retail::run(base + ADD, &mut frame);
                        assert_eq!((frame.regs[0], frame.regs[1]), (u64::from(job), at as u64));
                    } else {
                        theirs(at, job as i16);
                    }
                }
                let expected = graph.memory.clone();
                graph.memory.copy_from_slice(&before);
                // SAFETY: as above.
                unsafe { if adds { ours::<true>(at, job) } else { ours::<false>(at, job) } };
                assert!(graph.memory == expected, "case {case}, adds {adds}");
            }
        }
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn the_loop_goes_by_the_flag_and_keeps_its_registers() {
        let image = retail::map();
        let flag = Box::leak(Box::new(std::sync::atomic::AtomicU8::new(0)));
        // SAFETY: this test's own copy of the image.
        unsafe { install(image, flag.as_ptr() as usize) }.unwrap();
        retail::stop(image + ADD_END);
        let mut random = Random(0x5402);
        for case in 0..200 {
            let mut graph = Graph::new(&mut random, case % 2 != 0);
            let before = graph.memory.clone();
            let mut left = Vec::new();
            for on in [0, 1] {
                flag.store(on, std::sync::atomic::Ordering::Relaxed);
                graph.memory.copy_from_slice(&before);
                let mut frame = Frame::new();
                frame.regs[0] = (case % JOBS) as u64;
                frame.regs[1] = graph.at as u64;
                // SAFETY: the graph above.
                unsafe { retail::run(image + ADD, &mut frame) };
                // R10 and R11 the title sets again behind the loop.
                (frame.regs[10], frame.regs[11]) = (0, 0);
                left.push((frame, graph.memory.clone()));
            }
            assert!(left[0] == left[1], "case {case}");
        }
    }

    #[test]
    #[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn times() {
        let base = retail::title();
        // SAFETY: the title's function, by its hash.
        let theirs: Release = unsafe {
            same(base, &CODE[..1]).unwrap();
            std::mem::transmute::<usize, Release>(base + RELEASE)
        };
        let graph = Graph::new(&mut Random(7), true);
        let at = graph.at as *mut u8;
        for job in [0u32, 1, 2] {
            // SAFETY: the graph above.
            let (a, b) = unsafe { (time(|| theirs(at, job as i16)), time(|| ours::<false>(at, job))) };
            println!("release, row kind {job}: title {a:.1} ns, ours {b:.1} ns");
        }
    }
}
