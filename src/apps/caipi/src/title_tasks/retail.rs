//! The original image for the tests: its own functions, and stretches inside
//! them, run on the tests' data beside ours.
//!
//! Every test that asks for it is `ignore`d and names the image by
//! `CAIPI_PREFETCH_TEST_IMAGE`, as `crate::title_prefetch`'s do.

use std::sync::OnceLock;

use crate::title_opt::{TITLE_IMAGE_BLAKE3, map_image_for_test, win32::*};

/// Memory code can be written to and run in, never freed.
pub(super) struct Page(usize);

impl Page {
    pub(super) fn new(len: usize) -> Page {
        // SAFETY: a fresh allocation.
        let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
        assert!(!at.is_null());
        let mut was = 0;
        // SAFETY: the allocation above.
        assert_ne!(unsafe { VirtualProtect(at, len, PAGE_EXECUTE_READWRITE, &mut was) }, 0);
        Page(at as usize)
    }

    pub(super) fn at(&self, offset: usize) -> usize {
        self.0 + offset
    }

    pub(super) fn write(&self, offset: usize, bytes: &[u8]) {
        // SAFETY: the tests write inside what they asked for, before running it.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.at(offset) as *mut u8, bytes.len());
            FlushInstructionCache(GetCurrentProcess(), self.at(offset) as *const _, bytes.len());
        }
    }
}

/// The image mapped as it is, once for all tests: nothing of it is changed
/// but what [`stop`] writes.
pub(super) fn title() -> usize {
    static AT: OnceLock<usize> = OnceLock::new();
    *AT.get_or_init(map)
}

/// Says where the title's code faulted, in the last image mapped, before the
/// test's process ends of it.
unsafe extern "system" fn fault(info: *const [*const u8; 2]) -> i32 {
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: Windows' EXCEPTION_POINTERS: the record and the CONTEXT.
    unsafe {
        let [record, context] = *info;
        // An access, or the `int3` between the title's functions.
        if matches!(record.cast::<u32>().read(), 0xc000_0005 | 0x8000_0003) {
            ONCE.call_once(|| {
                let word = |p: *const u8, at: usize| p.add(at).cast::<usize>().read_unaligned();
                let regs: Vec<String> = (0..16).map(|i| format!("{:x}", word(context, 0x78 + i * 8))).collect();
                let at = word(record, 0x10).wrapping_sub(LAST.load(std::sync::atomic::Ordering::Relaxed));
                // Past the capture of the tests' output, which ends with the process.
                let _ = std::io::Write::write_all(
                    &mut std::io::stderr(),
                    format!("fault at image+{at:#x}, of {:#x}; registers {regs:?}\n", word(record, 0x28)).as_bytes(),
                );
            });
        }
    }
    0
}

static LAST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Where the image has the hints and the names of its imports `memmove` and
/// `memcpy`.
const MOVES: [u64; 2] = [0x0679_7da0, 0x0679_7d96];

/// Another copy of the image, for a test to place our code in.
pub(crate) fn map() -> usize {
    let path = std::env::var_os("CAIPI_PREFETCH_TEST_IMAGE").expect("original image path");
    let raw = std::fs::read(path).expect("read original image");
    assert_eq!(blake3::hash(&raw).to_hex().as_str(), TITLE_IMAGE_BLAKE3);
    let (_, mut mapped) = map_image_for_test(&raw);
    // The imports the jobs' code calls, as the image names them: the title's
    // sort moves draws with one, its queues take entries with the other.
    for name in MOVES {
        let slots = mapped.chunks_exact_mut(8).filter(|slot| **slot == name.to_le_bytes());
        let slots = slots.map(|slot| slot.copy_from_slice(&(memmove as *const () as u64).to_le_bytes()));
        assert_eq!(slots.count(), 2, "the import and its name");
    }
    let page = Page::new(mapped.len());
    page.write(0, &mapped);
    LAST.store(page.at(0), std::sync::atomic::Ordering::Relaxed);
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler above only reads and prints.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, fault);
    });
    page.at(0)
}

/// Puts `function` in place of the title's at `at`, for a test to see what it
/// is called with.
pub(super) fn stand_in(at: usize, function: usize) {
    Page(at).write(0, &super::jump(function));
}

/// Memory of a test's own, from a 64 KiB boundary, for what the title's code
/// goes through by address: never freed, and put back between two runs.
pub(super) struct Memory {
    page: Page,
    len: usize,
}

impl Memory {
    pub(super) fn new(len: usize) -> Memory {
        Memory { page: Page::new(len), len }
    }

    pub(super) fn at(&self, offset: usize) -> usize {
        assert!(offset <= self.len);
        self.page.at(offset)
    }

    pub(super) fn put<T: Copy>(&self, offset: usize, value: T) {
        assert!(offset + size_of::<T>() <= self.len);
        // SAFETY: inside the memory above.
        unsafe { (self.page.at(offset) as *mut T).write_unaligned(value) }
    }

    #[allow(clippy::mut_from_ref)] // the tests hold no two at once
    pub(super) fn bytes(&self) -> &mut [u8] {
        // SAFETY: the memory above.
        unsafe { std::slice::from_raw_parts_mut(self.page.at(0) as *mut u8, self.len) }
    }
}

/// The `len` bytes at `at` in an image of a test's own.
pub(super) fn bytes<'a>(at: usize, len: usize) -> &'a mut [u8] {
    // SAFETY: the callers name places inside the image, and hold no two at once.
    unsafe { std::slice::from_raw_parts_mut(at as *mut u8, len) }
}

/// Makes the title's code at `at` come back to [`run`] instead of going on.
pub(super) fn stop(at: usize) {
    Page(at).write(0, &super::jump(caipi_jobs_test_back as *const () as usize));
}

/// The general registers by number (RAX is 0, R15 is 15; RSP is not taken),
/// the stack from RSP up, and XMM7 on the way in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub(super) struct Frame {
    pub(super) regs: [u64; 16],
    pub(super) stack: [u64; 64],
    pub(super) xmm7: [u32; 4],
}

const _: () = assert!(std::mem::offset_of!(Frame, xmm7) == 0x280);

impl Frame {
    /// Registers no two of which are alike, and an empty stack.
    pub(super) fn new() -> Frame {
        Frame { regs: std::array::from_fn(|i| 0x1111_2222_3333_4400 + i as u64), stack: [0; 64], xmm7: [0; 4] }
    }

    pub(super) fn put(&mut self, offset: usize, value: u64) {
        assert_eq!(offset % 8, 0);
        self.stack[offset / 8] = value;
    }
}

/// Runs the code at `at`, inside a function of the title's, with `frame`'s
/// registers and stack, up to where [`stop`] was put.
///
/// # Safety
/// The code reaches that place, with RSP as it was, and touches only what
/// the test gave it.
pub(super) unsafe fn run(at: usize, frame: &mut Frame) {
    // SAFETY: by contract.
    unsafe { caipi_jobs_test_run(at, frame) }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn AddVectoredExceptionHandler(
        first: u32,
        handler: unsafe extern "system" fn(*const [*const u8; 2]) -> i32,
    ) -> *mut std::ffi::c_void;
}

unsafe extern "C" {
    fn memmove(to: *mut std::ffi::c_void, from: *const std::ffi::c_void, len: usize) -> *mut std::ffi::c_void;
    fn caipi_jobs_test_run(at: usize, frame: *mut Frame);
    fn caipi_jobs_test_back();
}

core::arch::global_asm!(
    r"
    .text
    .globl caipi_jobs_test_run
    .globl caipi_jobs_test_back
caipi_jobs_test_run:
    push rbx
    push rbp
    push rdi
    push rsi
    push r12
    push r13
    push r14
    push r15
    sub rsp, 0x408
    vmovaps [rsp + 0x300], xmm6
    vmovaps [rsp + 0x310], xmm7
    vmovaps [rsp + 0x320], xmm8
    vmovaps [rsp + 0x330], xmm9
    vmovaps [rsp + 0x340], xmm10
    vmovaps [rsp + 0x350], xmm11
    vmovaps [rsp + 0x360], xmm12
    vmovaps [rsp + 0x370], xmm13
    vmovaps [rsp + 0x380], xmm14
    vmovaps [rsp + 0x390], xmm15
    mov [rsp + 0x3f0], rdx
    mov [rsp + 0x3e8], rcx
    mov r15, rdx
    lea rsi, [rdx + 0x80]
    mov rdi, rsp
    mov ecx, 0x200
    rep movsb
    vmovdqu xmm7, [r15 + 0x280]
    mov rax, [r15]
    mov rcx, [r15 + 0x08]
    mov rdx, [r15 + 0x10]
    mov rbx, [r15 + 0x18]
    mov rbp, [r15 + 0x28]
    mov rsi, [r15 + 0x30]
    mov rdi, [r15 + 0x38]
    mov r8, [r15 + 0x40]
    mov r9, [r15 + 0x48]
    mov r10, [r15 + 0x50]
    mov r11, [r15 + 0x58]
    mov r12, [r15 + 0x60]
    mov r13, [r15 + 0x68]
    mov r14, [r15 + 0x70]
    mov r15, [r15 + 0x78]
    jmp qword ptr [rsp + 0x3e8]
caipi_jobs_test_back:
    mov [rsp + 0x3e0], r15
    mov r15, [rsp + 0x3f0]
    mov [r15], rax
    mov [r15 + 0x08], rcx
    mov [r15 + 0x10], rdx
    mov [r15 + 0x18], rbx
    mov [r15 + 0x28], rbp
    mov [r15 + 0x30], rsi
    mov [r15 + 0x38], rdi
    mov [r15 + 0x40], r8
    mov [r15 + 0x48], r9
    mov [r15 + 0x50], r10
    mov [r15 + 0x58], r11
    mov [r15 + 0x60], r12
    mov [r15 + 0x68], r13
    mov [r15 + 0x70], r14
    mov rax, [rsp + 0x3e0]
    mov [r15 + 0x78], rax
    vmovaps xmm6, [rsp + 0x300]
    vmovaps xmm7, [rsp + 0x310]
    vmovaps xmm8, [rsp + 0x320]
    vmovaps xmm9, [rsp + 0x330]
    vmovaps xmm10, [rsp + 0x340]
    vmovaps xmm11, [rsp + 0x350]
    vmovaps xmm12, [rsp + 0x360]
    vmovaps xmm13, [rsp + 0x370]
    vmovaps xmm14, [rsp + 0x380]
    vmovaps xmm15, [rsp + 0x390]
    add rsp, 0x408
    pop r15
    pop r14
    pop r13
    pop r12
    pop rsi
    pop rdi
    pop rbp
    pop rbx
    ret
    "
);

/// An array from a 32-byte boundary, as the title's own.
#[derive(Clone)]
pub(super) struct Aligned<T> {
    blocks: Vec<Block>,
    len: usize,
    of: std::marker::PhantomData<T>,
}

#[derive(Clone, Copy)]
#[repr(align(32))]
struct Block {
    _bytes: [u64; 4],
}

impl<T: Copy> Aligned<T> {
    pub(super) fn new(values: impl IntoIterator<Item = T>) -> Aligned<T> {
        const { assert!(align_of::<T>() <= 32 && !std::mem::needs_drop::<T>()) };
        let values: Vec<T> = values.into_iter().collect();
        let mut blocks = vec![Block { _bytes: [0; 4] }; size_of_val(&values[..]).div_ceil(32)];
        // SAFETY: as many bytes as the blocks were made for.
        unsafe { std::ptr::copy_nonoverlapping(values.as_ptr(), blocks.as_mut_ptr().cast(), values.len()) };
        Aligned { blocks, len: values.len(), of: std::marker::PhantomData }
    }
}

impl<T: Copy> std::ops::Deref for Aligned<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        // SAFETY: `new` put that many there.
        unsafe { std::slice::from_raw_parts(self.blocks.as_ptr().cast(), self.len) }
    }
}

impl<T: Copy> std::ops::DerefMut for Aligned<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: as above.
        unsafe { std::slice::from_raw_parts_mut(self.blocks.as_mut_ptr().cast(), self.len) }
    }
}

/// Runs `f` as it is, or with numbers next to nothing taken and left as zero,
/// a way of the processor a thread of the title's may be in.
pub(super) fn flushed<R>(on: bool, f: impl FnOnce() -> R) -> R {
    const ZEROS: u32 = 0x8040;
    let mut was = 0u32;
    // SAFETY: the thread's own way of rounding, put back below.
    unsafe {
        std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut was);
        let with = if on { was | ZEROS } else { was };
        std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const with);
    }
    let answer = f();
    // SAFETY: as above.
    unsafe { std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const was) };
    answer
}

/// Memory for all a test gives the title's code, to compare whole.
pub(super) struct Land {
    words: Vec<u64>,
    used: usize,
}

impl Land {
    pub(super) fn new(bytes: usize) -> Land {
        Land { words: vec![0; bytes / 8], used: 0 }
    }

    /// Room for `count` of `T`, at 16 bytes, all 0.
    pub(super) fn room<T>(&mut self, count: usize) -> *mut T {
        let start = self.words.as_mut_ptr() as usize;
        let at = (start + self.used).next_multiple_of(16);
        self.used = at - start + size_of::<T>() * count;
        assert!(self.used <= self.words.len() * 8, "the land is too small");
        at as *mut T
    }

    /// The first address and the one behind the last that is taken.
    pub(super) fn ends(&self) -> (usize, usize) {
        let start = self.words.as_ptr() as usize;
        (start, start + self.used)
    }

    pub(super) fn words(&self) -> Vec<u64> {
        let mut words = vec![0; self.used.div_ceil(8)];
        // (Through a pointer nothing is known of: the title's code wrote
        // there behind the compiler's back.)
        let from = std::hint::black_box(self.words.as_ptr());
        // SAFETY: as many as are taken, of those there are.
        unsafe { std::ptr::copy_nonoverlapping(from, words.as_mut_ptr(), words.len()) };
        words
    }

    pub(super) fn put(&mut self, words: &[u64]) {
        self.words[..words.len()].copy_from_slice(words);
    }
}

/// Numbers that follow from a seed.
pub(super) struct Random(pub(super) u64);

impl Random {
    pub(super) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// Below `end`.
    pub(super) fn below(&mut self, end: usize) -> usize {
        (self.next() >> 16) as usize % end
    }
}

/// The least of the times of some runs of `f`, in nanoseconds a run.
pub(super) fn time(mut f: impl FnMut()) -> f64 {
    (0..30)
        .map(|_| {
            let from = std::time::Instant::now();
            for _ in 0..50 {
                f();
            }
            from.elapsed().as_nanos() as f64 / 50.0
        })
        .fold(f64::MAX, f64::min)
}

/// The hashes of the stretches the jobs compare, to write into their tables.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn hashes() {
    let drawing = [
        (0x04f2_b4a0, 0x04f2_b4b8),
        (0x04f2_b4c0, 0x04f2_b4d3),
        (0x04f2_c82d, 0x04f2_c871),
        (0x04f2_c885, 0x04f2_c8b4),
        (0x04f2_ea40, 0x04f2_ea4f),
        (0x04f4_5f20, 0x04f4_5f35),
    ];
    let sound = [
        (0x04d9_f6c0, 0x04d9_f7be),
        (0x04da_09d0, 0x04da_0c9b),
        (0x04da_0750, 0x04da_09c3),
        (0x04dc_d7d0, 0x04dc_dfbf),
        (0x04dc_dfc0, 0x04dc_dfe6),
        (0x05fc_6ed8, 0x05fc_6f58),
        (0x0614_f808, 0x0614_f80c),
        (0x0615_9bfc, 0x0615_9c00),
        (0x0618_3c60, 0x0618_3c78),
    ];
    let jobs = [(0x04e5_3ad0, 0x04e5_3b30), (0x04e5_4025, 0x04e5_4135), (0x054c_03e0, 0x054c_0527), (0x055a_e100, 0x055a_e182)];
    for (from, to) in jobs.into_iter().chain(drawing).chain(sound) {
        // SAFETY: inside the mapped image.
        let code = unsafe { std::slice::from_raw_parts((title() + from) as *const u8, to - from) };
        println!("{from:#x}..{to:#x} {}", blake3::hash(code).to_hex());
    }
}

/// Every job is placed in the image, and refused where a byte differs.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn the_original_image_takes_every_job() {
    type Place = unsafe fn(usize, usize) -> Result<(), String>;
    let jobs: &[(&str, Place, usize)] = &[
        ("dependencies", super::deps::install, 0x04e5_4120),
        ("objects", super::objects::install, 0x9_7000),
        ("spheres", super::small::install_spheres, 0x054c_0500),
        ("buckets", super::small::install_buckets, 0x055a_e170),
        ("sort", super::sort::install, 0x050a_1170),
        ("emit", super::emit::install, 0x9_6900),
        ("records", super::records::install, 0x04f2_e000),
        ("lights", super::lights::install, 0x04da_2500),
        ("keep", super::keep::install, 0x0546_c7ee),
        ("mixer", super::mixer::install, 0x04dc_dfc4),
        ("grids", super::visible::install_grids, 0x04ef_e200),
        ("occluders", super::visible::install_occluders, 0x04de_9800),
        ("views", super::visible::install_views, 0x9_8200),
        ("boxes", super::visible::install_boxes, 0x0668_0a00),
        ("wake", super::wake::install, 0x0221_c390),
        ("locks", super::locks::install, 0x0086_0e20),
        ("waiters", super::waiters::install, 0x0503_6f00),
        ("curves", super::curves::install, 0x051b_cff0),
        ("transforms", super::transforms::install, 0x04da_5fc0),
        ("slots", super::slots::install, 0x04da_2f90),
        ("pose", super::pose::install, 0x04da_5ad0),
    ];
    let image = map();
    super::lights::relocate(image);
    let flag = Box::leak(Box::new(0u8)) as *const u8 as usize;
    for &(name, place, inside) in jobs {
        let byte = (image + inside) as *mut u8;
        // SAFETY: a copy of the image of this test's own, that nothing runs.
        unsafe {
            *byte ^= 0xff;
            assert!(place(image, flag).is_err(), "{name}");
            *byte ^= 0xff;
            assert_eq!(place(image, flag), Ok(()), "{name}");
            // It is no longer the title's code: never placed twice.
            assert!(place(image, flag).is_err(), "{name}");
        }
    }
}
