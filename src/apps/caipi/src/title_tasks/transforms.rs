//! `transforms`: where a bone is in the world, kept from the last time it
//! was asked for.
//!
//! 0x4da5ae0 puts two of a skeleton's matrices and the place of a third bone
//! together: 290 instructions, always the same result for the same inputs. The
//! game asks for the same bones again and again while nothing moved, or only
//! their position did. Each thread keeps its last results in [`SLOTS`]
//! places, by skeleton and bone:
//!
//! - all inputs as they were, to the bit, and MXCSR set the same way: the
//!   result kept;
//! - the rotations and scales as they were, another position: the position
//!   worked out again as the title does ([`position`]), the rest kept;
//! - anything else: the title's code, and its result kept. A place that
//!   missed [`RETRY`] times is not looked at for [`BYPASS`] calls.
//!
//! A result kept leaves no flags in MXCSR, which nothing of the title's
//! reads.
//!
//! How often each happens in the game is not known (12/23) and is counted: at
//! few hits this costs more than it saves. `CAIPI_TITLE_TASKS_CHECK=1` compares
//! one kept result in 64 with the title's.
//!
//! Adapted from GPL-3.0 code that has it at 12 of the calls; here it is in
//! the function itself, the caches are not in every thread's memory but in
//! [`SEATS`] places, and what is kept is looked at once more after the
//! title's code ran.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's skeletons throughout, at the places its own code reads

use std::arch::asm;
use std::arch::x86_64::*;
use std::cell::{Cell, UnsafeCell};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use caipi_gpu::title_tasks::{Check, Count};

use super::{Code, Item, over, same, title};

static ITEM: Item = Item::new("transforms");
static KEPT: Count = Count::new("transforms kept");
static MOVED: Count = Count::new("transforms kept but for the position");
static MISSED: Count = Count::new("transforms not kept");
static PASSED: Count = Count::new("transforms not looked for");
static CHECK: Check = Check::new("transforms kept", 64);

/// Results a thread keeps.
const SLOTS: usize = 128;
/// Misses in a row after which a place is left alone, and for how many calls.
const RETRY: u8 = 4;
const BYPASS: u8 = 16;
/// Threads that may keep results at once.
const SEATS: usize = 24;
/// Calls of a thread between two times it says what it counted.
const SAY: u32 = 4096;

/// Of MXCSR: what decides results and faults, and that no fault is taken.
const CONTROL: u32 = 0xffc0;
const MASKED: u32 = 0x1f80;

type Transform = unsafe extern "win64" fn(*const u8, *mut Output, i32);
/// Rotation, position and scale, four each. Read and written by fours, as the
/// title does: a processor waits for its own store when a load takes more
/// than that one wrote.
type Output = [__m128i; 3];

/// What a result depends on: `turned` the rotation and scale, `placed` the
/// position too.
#[derive(Clone, Copy)]
struct Inputs {
    turned: [__m128i; 8],
    placed: [__m128i; 3],
}

#[derive(Clone, Copy)]
#[repr(C, align(64))]
struct Kept {
    inputs: Inputs,
    result: Output,
    /// The [`CONTROL`] of the result, 0 for none.
    control: u32,
}

const _: () = assert!(size_of::<Kept>() == 256);

#[repr(C, align(64))]
struct Cache {
    /// How often each place missed since it last did not.
    misses: [u8; SLOTS],
    calls: u32,
    kept: u32,
    moved: u32,
    missed: u32,
    slots: [Kept; SLOTS],
}

struct Seat {
    taken: AtomicBool,
    cache: UnsafeCell<Cache>,
}

// SAFETY: only the thread that took a seat touches its cache.
unsafe impl Sync for Seat {}

/// All 0, so no memory of the process until a thread sits down.
static CACHES: [Seat; SEATS] = [const { Seat { taken: AtomicBool::new(false), cache: UnsafeCell::new(EMPTY) } }; SEATS];
#[allow(clippy::large_const_arrays)] // only ever what a static starts as
const EMPTY: Cache = {
    let zero = unsafe { std::mem::zeroed::<__m128i>() };
    let none = Kept { inputs: Inputs { turned: [zero; 8], placed: [zero; 3] }, result: [zero; 3], control: 0 };
    Cache { misses: [0; SLOTS], calls: 0, kept: 0, moved: 0, missed: 0, slots: [none; SLOTS] }
};

/// Gives the thread's seat back when it ends. What is kept there stays true
/// for the next one.
struct Sitting(usize);

impl Drop for Sitting {
    fn drop(&mut self) {
        MINE.set(NOWHERE);
        CACHES[self.0].taken.store(false, Ordering::Release);
    }
}

/// The thread's cache; null before it asked for one.
const NOWHERE: *mut Cache = ptr::dangling_mut();
thread_local! {
    static MINE: Cell<*mut Cache> = const { Cell::new(ptr::null_mut()) };
    static SITTING: Cell<Option<Sitting>> = const { Cell::new(None) };
}

#[inline(always)]
fn mine() -> Option<*mut Cache> {
    match MINE.get() {
        NOWHERE => None,
        at if at.is_null() => sit(),
        at => Some(at),
    }
}

#[cold]
fn sit() -> Option<*mut Cache> {
    MINE.set(NOWHERE);
    let free = |seat: &Seat| !seat.taken.load(Ordering::Relaxed) && !seat.taken.swap(true, Ordering::Acquire);
    let at = CACHES.iter().position(free)?;
    let sitting = Sitting(at);
    // (A thread that is ending keeps nothing any more: the seat is free
    // again at once.)
    SITTING.try_with(|kept| kept.set(Some(sitting))).ok()?;
    MINE.set(CACHES[at].cache.get());
    Some(MINE.get())
}

#[inline(always)]
fn control() -> u32 {
    let mut value = 0u32;
    // SAFETY: writes the word given.
    unsafe { asm!("stmxcsr [{}]", in(reg) &mut value, options(nostack, preserves_flags)) };
    value & CONTROL
}

/// What the title's code reads for `index`, or nothing if the bone has none
/// above it.
#[inline(always)]
unsafe fn inputs(context: *const u8, index: i32) -> Option<Inputs> {
    unsafe {
        let bones = context.cast::<*const u8>().read();
        let count = context.add(0x1d8).cast::<i32>().read() as isize;
        let above = context.add(0x1d4).cast::<u32>().read() as usize;
        let split = context.add(0x1d0).cast::<i32>().read();
        let links = bones.offset(96 * count + 0x30).cast::<i16>();
        let next = i32::from(links.add(above).offset(index as isize).read());
        if next == -1 {
            return None;
        }
        let matrix = |bone: i32| -> *const __m128i {
            let (row, at) = if bone < split {
                (context.add(0x18).cast::<*const u8>().read().add(0x30), bone)
            } else {
                (context.add(0x1a0), bone.wrapping_sub(split))
            };
            row.cast::<*const u8>().read().offset(64 * at as isize).cast()
        };
        let (first, second) = (matrix(index), matrix(next));
        let parent = isize::from(links.offset(next as isize).read());
        let basis = bones.offset(48 * (count + parent + 1)).cast::<__m128i>();
        let read = |at: *const __m128i, i: usize| _mm_loadu_si128(at.add(i));
        Some(Inputs {
            turned: [
                read(first, 0),
                read(first, 1),
                read(first, 2),
                read(second, 0),
                read(second, 1),
                read(second, 2),
                read(basis, 0),
                read(basis, 2),
            ],
            // (The last number of the first matrix is never read.)
            placed: [_mm_and_si128(read(first, 3), _mm_setr_epi32(-1, -1, -1, 0)), read(second, 3), read(basis, 1)],
        })
    }
}

#[inline(always)]
unsafe fn equal<const N: usize>(a: &[__m128i; N], b: &[__m128i; N]) -> bool {
    unsafe {
        let mut differ = _mm_setzero_si128();
        for i in 0..N {
            differ = _mm_or_si128(differ, _mm_xor_si128(a[i], b[i]));
        }
        _mm_movemask_epi8(_mm_cmpeq_epi8(differ, _mm_setzero_si128())) == 0xffff
    }
}

/// The position alone, by the title's operations in its order.
#[inline]
#[target_feature(enable = "avx,fma")]
unsafe fn position(inputs: &Inputs) -> __m128 {
    let number = _mm_castsi128_ps;
    let [x, y, z, x2, y2, z2, rotation, scale] = &inputs.turned;
    let (x, y, z) = (number(*x), number(*y), number(*z));
    let (x2, y2, z2) = (number(*x2), number(*y2), number(*z2));
    let (rotation, scale) = (number(*rotation), number(*scale));
    let [moved, moved2, origin] = &inputs.placed;
    let (moved, moved2, origin) = (number(*moved), number(*moved2), number(*origin));
    let zero = _mm_setzero_ps();
    let (xz, y0) = (_mm_unpacklo_ps(x, z), _mm_unpacklo_ps(y, zero));
    let row0 = _mm_unpacklo_ps(xz, y0);
    let row1 = _mm_unpackhi_ps(xz, y0);
    let row2 = _mm_unpacklo_ps(_mm_unpackhi_ps(x, z), _mm_unpackhi_ps(y, zero));
    let t = _mm_mul_ps(row0, _mm_permute_ps::<0x00>(moved));
    let t = _mm_fmadd_ps(_mm_permute_ps::<0x55>(moved), row1, t);
    let t = _mm_fnmsub_ps(_mm_permute_ps::<0xaa>(moved), row2, t);
    let point = _mm_fmadd_ps(_mm_permute_ps::<0x00>(t), x2, moved2);
    let point = _mm_fmadd_ps(y2, _mm_permute_ps::<0x55>(t), point);
    let point = _mm_fmadd_ps(z2, _mm_permute_ps::<0xaa>(t), point);
    let point = _mm_mul_ps(scale, point);
    let yzx = _mm_permute_ps::<0xc9>(rotation);
    let zxy = _mm_permute_ps::<0xd2>(rotation);
    let cross = |v| _mm_fnmadd_ps(zxy, _mm_permute_ps::<0xc9>(v), _mm_mul_ps(yzx, _mm_permute_ps::<0xd2>(v)));
    let axis = cross(point);
    let axis = _mm_add_ps(axis, axis);
    let sum = _mm_fmadd_ps(_mm_permute_ps::<0xff>(rotation), axis, _mm_add_ps(point, origin));
    _mm_add_ps(sum, cross(axis))
}

/// Whether none of the four is endless or no number: of those the title's
/// code may keep other bits.
#[inline(always)]
unsafe fn plain(v: __m128i) -> bool {
    unsafe {
        let endless = _mm_set1_epi32(0x7f80_0000);
        let off = _mm_cmpeq_epi32(_mm_and_si128(v, endless), endless);
        _mm_movemask_epi8(off) == 0
    }
}

#[target_feature(enable = "avx,fma")]
unsafe fn transform(theirs: Transform, cache: *mut Cache, context: *const u8, out: *mut Output, index: i32) {
    unsafe {
        let cache = &mut *cache;
        cache.calls += 1;
        if cache.calls >= SAY {
            say(cache);
        }
        let slot = (context.addr() >> 6 ^ index as usize) % SLOTS;
        let misses = cache.misses[slot];
        if misses > RETRY {
            cache.misses[slot] = misses - 1;
            return theirs(context, out, index);
        }
        let Some(now) = inputs(context, index) else {
            return theirs(context, out, index);
        };
        let control = control();
        let kept = &mut cache.slots[slot];
        if kept.control == control && equal(&kept.inputs.turned, &now.turned) {
            let stayed = equal(&kept.inputs.placed, &now.placed);
            let place = if stayed { kept.result[1] } else { _mm_castps_si128(position(&now)) };
            if stayed || plain(place) {
                if misses != 0 {
                    cache.misses[slot] = 0;
                }
                cache.kept += u32::from(stayed);
                cache.moved += u32::from(!stayed);
                let result = [kept.result[0], place, kept.result[2]];
                if CHECK.due() {
                    theirs(context, out, index);
                    let title = (&raw const *out).read_unaligned();
                    CHECK.found(equal(&title, &result), || format!("bone {index}, moved {}: {title:x?} for {result:x?}", !stayed));
                } else {
                    for (i, part) in result.into_iter().enumerate() {
                        _mm_storeu_si128(out.cast::<__m128i>().add(i), part);
                    }
                }
                return;
            }
        }
        cache.missed += 1;
        cache.misses[slot] = if misses + 1 >= RETRY { RETRY + BYPASS } else { misses + 1 };
        theirs(context, out, index);
        // Kept only if no other thread changed the skeleton meanwhile: the
        // title would be wrong once, and this for as long as it is kept.
        let still = control & MASKED == MASKED
            && inputs(context, index).is_some_and(|then| equal(&then.turned, &now.turned) && equal(&then.placed, &now.placed));
        kept.control = if still { control } else { 0 };
        if still {
            kept.inputs = now;
            for (i, part) in kept.result.iter_mut().enumerate() {
                *part = _mm_loadu_si128(out.cast::<__m128i>().add(i));
            }
        }
    }
}

#[cold]
fn say(cache: &mut Cache) {
    let looked = cache.kept + cache.moved + cache.missed;
    KEPT.add(cache.kept.into());
    MOVED.add(cache.moved.into());
    MISSED.add(cache.missed.into());
    PASSED.add((cache.calls - looked).into());
    (cache.calls, cache.kept, cache.moved, cache.missed) = (0, 0, 0, 0);
}

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

unsafe extern "win64" fn hook(context: *const u8, out: *mut Output, index: i32) {
    unsafe {
        let theirs: Transform = title(&ORIGINAL);
        match if ITEM.on() { mine() } else { None } {
            Some(cache) => transform(theirs, cache, context, out, index),
            None => theirs(context, out, index),
        }
    }
}

/// # Safety
/// `base` is where the original image is mapped, and nothing of it runs yet.
pub(super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    const AT: usize = 0x04da_5ae0;
    const CODE: [Code; 1] = [Code(AT, 0x04da_5fca, "f7ba9666bdb1cc244c5e841c2093ab9c3d16b1926ce26a8939f883fe44f7fb8a")];
    unsafe {
        same(base, &CODE)?;
        // push rsi; push rdi; sub rsp, 0xa8
        over(base, AT, &[0x56, 0x57, 0x48, 0x81, 0xec, 0xa8, 0, 0, 0], hook as *const () as usize, &ORIGINAL)
    }
}

#[cfg(test)]
mod tests {
    use super::super::retail::{self, Aligned, Random, time};
    use super::*;

    const AT: usize = 0x04da_5ae0;
    const BONES: usize = 24;
    /// The first of the skeleton's bones whose matrix is in its own row.
    const SPLIT: usize = 14;

    /// A skeleton as 0x4da5ae0 reads one.
    struct Skeleton {
        context: Aligned<u64>,
        /// The places, `BONES` twice and one, and behind them the links.
        bones: Aligned<u32>,
        shared: Box<Aligned<u32>>,
        own: Box<Aligned<u32>>,
        _part: Aligned<u64>,
    }

    impl Skeleton {
        fn new(random: &mut Random) -> Skeleton {
            let mut bones = Aligned::new(vec![0u32; 12 * (2 * BONES + 1) + BONES]);
            let shared = Box::new(Aligned::new(vec![0u32; 16 * BONES]));
            let own = Box::new(Aligned::new(vec![0u32; 16 * BONES]));
            let mut part = Aligned::new(vec![0u64; 16]);
            part[6] = shared.as_ptr() as u64;
            let mut context = Aligned::new(vec![0u64; 0x200 / 8]);
            context[0] = bones.as_ptr() as u64;
            context[3] = part.as_ptr() as u64;
            context[0x1a0 / 8] = own.as_ptr() as u64;
            unsafe {
                let at = context.as_mut_ptr().cast::<u8>();
                at.add(0x1d0).cast::<i32>().write(SPLIT as i32);
                at.add(0x1d4).cast::<u32>().write(BONES as u32);
                at.add(0x1d8).cast::<i32>().write(BONES as i32);
                // Which place a bone has, -1 for the one before the first,
                // and which bone is above it.
                let links = bones.as_mut_ptr().add(12 * (2 * BONES + 1)).cast::<i16>();
                for bone in 0..BONES {
                    links.add(bone).write(random.below(BONES + 1) as i16 - 1);
                    links.add(BONES + bone).write(if bone == 0 { -1 } else { random.below(bone) as i16 });
                }
            }
            let mut skeleton = Skeleton { context, bones, shared, own, _part: part };
            for i in 0..12 * (2 * BONES + 1) {
                skeleton.bones[i] = number(random, i % 12 / 4);
            }
            for bone in 0..BONES {
                skeleton.turn(random, bone);
            }
            skeleton
        }

        fn matrix(&mut self, bone: usize) -> &mut [u32] {
            if bone < SPLIT { &mut self.shared[16 * bone..][..16] } else { &mut self.own[16 * (bone - SPLIT)..][..16] }
        }

        fn turn(&mut self, random: &mut Random, bone: usize) {
            for i in 0..16 {
                self.matrix(bone)[i] = number(random, i / 4);
            }
        }

        fn at(&self) -> *const u8 {
            self.context.as_ptr().cast()
        }
    }

    /// A share of a rotation, or of a row of positions, or one of the worst.
    fn number(random: &mut Random, row: usize) -> u32 {
        const WORST: [u32; 10] =
            [0, 0x8000_0000, 0x7f80_0000, 0x7fc0_1234, 0xff80_0001, 1, 0x7f7f_ffff, 0x0080_0000, 0x1f80_0000, 0x5f80_0000];
        if random.below(400) == 0 {
            return WORST[random.below(WORST.len())];
        }
        let far = if row == 3 || row == 1 { 3000.0 } else { 2.0 };
        ((random.next() as u32 as f32 / u32::MAX as f32 - 0.5) * far).to_bits()
    }

    fn bits(result: Output) -> [u32; 12] {
        unsafe { std::mem::transmute(result) }
    }

    fn with<T>(control: u32, f: impl FnOnce() -> T) -> T {
        let mut before = 0u32;
        unsafe {
            asm!("stmxcsr [{}]", in(reg) &mut before, options(nostack));
            asm!("ldmxcsr [{}]", in(reg) &control, options(nostack));
        }
        let got = f();
        unsafe { asm!("ldmxcsr [{}]", in(reg) &before, options(nostack)) };
        got
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn what_is_kept_is_what_the_title_works_out() {
        let theirs: Transform = unsafe { std::mem::transmute(retail::title() + AT) };
        let cache = mine().unwrap();
        let mut random = Random(0x7a45);
        let (mut kept, mut moved, mut missed, mut calls) = (0, 0, 0, 0);
        for world in 0..400 {
            let mut skeletons: Vec<Skeleton> = (0..3).map(|_| Skeleton::new(&mut random)).collect();
            let mut control = 0x9fc0;
            for step in 0..2_500 {
                // Between two calls nothing, or a position, or any one bit of
                // what the function reads, or a flag.
                let (s, bone) = (random.below(3), [1, 5, 15, 20][random.below(4)]);
                let skeleton = &mut skeletons[s];
                match random.below(24) {
                    0..4 => {
                        let row = skeleton.matrix(bone);
                        (12..16).for_each(|i| row[i] = number(&mut random, 3));
                    }
                    4 => skeleton.turn(&mut random, bone),
                    5 | 6 => skeleton.matrix(bone)[random.below(16)] ^= 1 << random.below(32),
                    7 => {
                        let i = random.below(12 * (2 * BONES + 1));
                        skeleton.bones[i] ^= 1 << random.below(32);
                    }
                    8 if step % 5 == 0 => control = [0x9fc0, 0x1f80, 0x5f80, 0x9fe1][random.below(4)],
                    9 => {
                        let bone = random.below(bone);
                        skeleton.matrix(bone)[random.below(16)] ^= 1 << random.below(32);
                    }
                    _ => {}
                }
                let at = skeleton.at();
                let junk = unsafe { _mm_set1_epi32(0xdead_beef_u32 as i32) };
                let (mut title, mut ours): (Output, Output) = ([junk; 3], [junk; 3]);
                unsafe {
                    let before = ((*cache).kept, (*cache).moved, (*cache).missed);
                    with(control, || {
                        theirs(at, &mut title, bone as i32);
                        transform(theirs, cache, at, &mut ours, bone as i32);
                    });
                    calls += 1;
                    // (Now and then what was counted has been said.)
                    kept += u32::from((*cache).kept > before.0);
                    moved += u32::from((*cache).moved > before.1);
                    missed += u32::from((*cache).missed > before.2);
                }
                assert_eq!(bits(title), bits(ours), "world {world}, step {step}, bone {bone}, {control:#x}");
            }
        }
        println!("{calls} calls: {kept} kept, {moved} but for the position, {missed} missed");
        assert!(kept > 100_000 && moved > 50_000 && missed > 50_000 && calls > kept + moved + missed + 50_000);
    }

    /// Every bit of what the title reads counts, and no other does.
    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn each_bit_the_title_reads_is_seen() {
        let mut random = Random(0xb175);
        let mut skeleton = Skeleton::new(&mut random);
        let bone = 20;
        let read = |s: &Skeleton| unsafe { inputs(s.at(), bone as i32) }.unwrap();
        let first = read(&skeleton);
        let mut seen = 0;
        for word in 0..16 {
            for bit in 0..32 {
                skeleton.matrix(bone)[word] ^= 1 << bit;
                let now = read(&skeleton);
                let same = unsafe { (equal(&first.turned, &now.turned), equal(&first.placed, &now.placed)) };
                assert_eq!(same, (word >= 12, word < 12 || word == 15), "{word}, {bit}");
                skeleton.matrix(bone)[word] ^= 1 << bit;
                seen += 1;
            }
        }
        assert_eq!(seen, 512);
    }

    /// A seat for each thread, given back when it ends, and none for more
    /// threads than there are.
    #[test]
    fn threads_sit_apart() {
        let barrier = std::sync::Barrier::new(SEATS + 4);
        for _ in 0..3 {
            let mut at: Vec<usize> = std::thread::scope(|scope| {
                let sit = || {
                    let at = mine().map_or(0, |cache| cache.addr());
                    barrier.wait();
                    assert_eq!(mine().map_or(0, |cache| cache.addr()), at);
                    barrier.wait();
                    at
                };
                let all: Vec<_> = (0..SEATS + 4).map(|_| scope.spawn(sit)).collect();
                all.into_iter().map(|t| t.join().unwrap()).collect()
            });
            at.sort_unstable();
            let none = at.iter().filter(|&&at| at == 0).count();
            at.dedup();
            // (Another test's thread may have one.)
            assert!((4..=6).contains(&none) && at.len() == SEATS + 4 - none + 1, "{none} without, {} seats", at.len());
            // Threads give their seats back after they were joined.
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[test]
    #[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn times() {
        let theirs: Transform = unsafe { std::mem::transmute(retail::title() + AT) };
        let cache = mine().unwrap();
        let mut random = Random(4242);
        let mut skeletons: Vec<Skeleton> = (0..6).map(|_| Skeleton::new(&mut random)).collect();
        let mut out = unsafe { [_mm_setzero_si128(); 3] };
        let bones = 1..BONES as i32;
        let n = (skeletons.len() * bones.len()) as f64;
        let mut all = |skeletons: &[Skeleton], f: &mut dyn FnMut(*const u8, i32, &mut Output)| {
            for skeleton in skeletons {
                for bone in bones.clone() {
                    f(skeleton.at(), std::hint::black_box(bone), &mut out);
                }
            }
        };
        let mut title = |at: *const u8, bone: i32, out: &mut Output| unsafe { theirs(at, out, bone) };
        let mut ours = |at: *const u8, bone: i32, out: &mut Output| unsafe { transform(theirs, cache, at, out, bone) };
        type Way<'a> = &'a mut dyn FnMut(*const u8, i32, &mut Output);
        let ways: [Way; 2] = [&mut title, &mut ours];
        let [title, ours] = ways.map(|way| {
            // One skeleton, whose bones all have places of their own; more
            // than there are places; another position at every call; another
            // rotation.
            let one = time(|| all(&skeletons[..1], way)) / bones.len() as f64;
            let many = time(|| all(&skeletons, way)) / n;
            let mut turn = 0;
            let mut change = |word: usize| {
                let mut times: Vec<f64> = (0..3000)
                    .map(|_| {
                        turn += 1;
                        for bone in 1..BONES {
                            // (Whole rows, long before they are read: as the
                            // title writes them.)
                            let row = &mut skeletons[0].matrix(bone)[word & !3..][..4];
                            let mut new: [u32; 4] = (&*row).try_into().unwrap();
                            new[word & 3] = (turn as f32).to_bits();
                            unsafe { _mm_storeu_ps(row.as_mut_ptr().cast(), std::mem::transmute::<[u32; 4], __m128>(new)) };
                        }
                        std::thread::sleep(std::time::Duration::ZERO);
                        let from = std::time::Instant::now();
                        all(&skeletons[..1], way);
                        from.elapsed().as_nanos() as f64 / bones.len() as f64
                    })
                    .collect();
                times.sort_by(f64::total_cmp);
                times[times.len() / 2]
            };
            [one, many, change(12), change(1)]
        });
        for (i, name) in ["the same", "of six skeletons in turn", "moved", "turned"].into_iter().enumerate() {
            println!("a transform, {name}: title {:.1} ns, ours {:.1} ns", title[i], ours[i]);
        }
    }
}
