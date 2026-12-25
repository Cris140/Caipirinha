//! `pose`: the bones of a skeleton put where an animation has them.
//!
//! The title does it in two passes. The first (0x4da5740) takes each bone's
//! own rotation, position and scale from the animation, or from its rest
//! where that has none, and puts them on top of its parent's. Where they
//! come out is what the second (0x4da4db0) works out once more, for every
//! bone from the one above it that is kept, with what the matrices of the
//! bones between the two say. Eight places run one right after the other.
//!
//! - In those eight the places of the first pass are read by nobody, so
//!   both are one pass here ([`settled`]): the second's places, from what
//!   the first would have kept.
//! - The first pass alone, where it stays alone, is the title's ([`posed`]),
//!   but for a parent that is not kept itself: its place is worked out once
//!   for all its children.
//! - The title writes the bones' own numbers past the processor's caches
//!   (`vmovntps`) and the second pass then waits for each to come back from
//!   memory. Here they are written as any other, and what the animation has
//!   for the bones to come is asked for ahead.
//!
//! The arithmetic is the title's, instruction by instruction, so what is left
//! in memory is the same to the bit. A skeleton whose bones are not in the
//! order the one pass goes by ([`Skeleton::regular`]) gets the two passes.
//!
//! `read_hook` decides for the pair and `settle_hook` goes by what was
//! done, whatever the switch says by then. `CAIPI_TITLE_TASKS_CHECK=1` has the
//! title do one skeleton in 256 again and compares.
//!
//! Adapted from GPL-3.0 code of another project.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's skeletons throughout, as its own code reads them

use std::arch::asm;
use std::arch::x86_64::*;
use std::cell::Cell;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use caipi_gpu::title_tasks::Check;
use caipi_loader::Change;

use super::{Code, Item, jump, same};

static ITEM: Item = Item::new("pose");
static POSES: Check = Check::new("poses", 256);
static PAIRS: Check = Check::new("poses read and settled", 256);

/// Where in the animation a bone's position, rotation and scale are.
type Tracks = [u16; 6];
type Pose = unsafe extern "win64" fn(*mut u8, *const u8, *const Tracks);
type Read = unsafe extern "win64" fn(*mut u8, *mut u8, usize, usize);
type Settle = unsafe extern "win64" fn(*mut u8);
type Between = unsafe extern "win64" fn(*const u8, *mut Bone, i32);

const POSE: usize = 0x04da_5740;
const READ: usize = 0x04da_5670;
const SETTLE: usize = 0x04da_4db0;
/// The place of a bone that is not kept, and what lies between a bone and
/// the kept one above it.
const PLACE: usize = 0x04da_5ae0;
const SKIPPED: usize = 0x04da_50b0;

/// The calls of the first pass: in `READ`, and three where it stays alone.
const POSE_IN_READ: usize = 0x04da_56c3;
const POSES_ALONE: [usize; 3] = [0x0032_9761, 0x02bb_4564, 0x048a_b436];
/// The calls of `READ` with one of `SETTLE` for the same skeleton behind
/// them: `mov rcx, reg` and nothing else in between.
const READS: [usize; 8] = [
    0x014d_2c57, 0x014d_2cb1, 0x018e_c59e, 0x035b_6a19, 0x0482_a8fe, 0x0483_07f9, 0x04da_4d92, 0x053d_d630,
];
const TO_SETTLE: usize = 8;

thread_local! {
    /// The skeleton of a pair, between its read and its first pass.
    static WANTED: Cell<*mut u8> = const { Cell::new(ptr::null_mut()) };
    /// The one that needs no second pass.
    static SETTLED: Cell<*mut u8> = const { Cell::new(ptr::null_mut()) };
}

/// Where the title's image is.
static BASE: AtomicUsize = AtomicUsize::new(0);

/// The title's function at `rva`.
///
/// # Safety
/// `F` is its type.
#[inline(always)]
unsafe fn call<F: Copy>(rva: usize) -> F {
    const { assert!(size_of::<F>() == size_of::<usize>()) };
    unsafe { std::mem::transmute_copy(&(BASE.load(Ordering::Relaxed) + rva)) }
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Bone {
    rotation: __m128,
    position: __m128,
    scale: __m128,
}

/// How many bones ahead the animation is asked for.
const AHEAD: usize = 12;
/// From one bone's rest to the next one's.
const REST: usize = 0x50;

#[inline(always)]
unsafe fn get<T: Copy>(at: *const u8, offset: usize) -> T {
    unsafe { at.add(offset).cast::<T>().read_unaligned() }
}

#[inline(always)]
unsafe fn track(data: *const u8, offset: u16) -> *const u8 {
    data.wrapping_add(usize::from(offset & 0x7fff) * 4)
}

#[inline(always)]
unsafe fn fetch_bone(data: *const u8, tracks: *const Tracks, rest: *const u8) {
    unsafe {
        let offsets = &*tracks;
        let fetch = |at: *const u8| _mm_prefetch::<_MM_HINT_T0>(at.cast());
        fetch(track(data, offsets[0]));
        fetch(track(data, offsets[1]));
        fetch(track(data, offsets[2]));
        fetch(rest);
        fetch(rest.wrapping_add(0x2f));
    }
}

/// What the animation has for a bone, or its rest where that is -1
/// (0x4da5a80).
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn local(data: *const u8, tracks: *const Tracks, rest: *const u8) -> Bone {
    unsafe {
        let pick = |offset: u16, at: usize| {
            let value = _mm_load_si128(track(data, offset).cast());
            let missing = _mm_cmpeq_epi32(value, _mm_set1_epi32(-1));
            _mm_blendv_ps(_mm_castsi128_ps(value), _mm_loadu_ps(rest.add(at).cast()), _mm_castsi128_ps(missing))
        };
        let offsets = &*tracks;
        Bone { rotation: pick(offsets[1], 0), position: pick(offsets[0], 0x10), scale: pick(offsets[2], 0x20) }
    }
}

/// A bone's numbers on top of the place `above` (0x4da5879..0x4da5916).
#[inline(always)]
unsafe fn compose(above: *const Bone, own: &Bone) -> Bone {
    unsafe {
        let (rotation, position, scale);
        asm!(
            "vshufps xmm7, xmm4, xmm4, 0xc9",
            "vmulps xmm3, xmm5, xmm2",
            "vmulps xmm5, xmm1, xmm5",
            "vshufps xmm4, xmm4, xmm4, 0xd2",
            "vshufps xmm8, xmm5, xmm5, 0xd2",
            "vshufps xmm9, xmm5, xmm5, 0xc9",
            "vaddps xmm5, xmm5, xmmword ptr [{above} + 0x10]",
            "vmulps xmm8, xmm8, xmm7",
            "vfnmadd231ps xmm8, xmm4, xmm9",
            "vaddps xmm8, xmm8, xmm8",
            "vshufps xmm9, xmm8, xmm8, 0xd2",
            "vshufps xmm10, xmm8, xmm8, 0xc9",
            "vmulps xmm7, xmm9, xmm7",
            "vbroadcastss xmm9, dword ptr [{above} + 4]",
            "vfnmadd231ps xmm7, xmm4, xmm10",
            "vbroadcastss xmm4, dword ptr [{above} + 12]",
            "vbroadcastss xmm10, dword ptr [{above} + 8]",
            "vfmadd231ps xmm5, xmm4, xmm8",
            "vbroadcastss xmm8, dword ptr [{above}]",
            "vmulps xmm4, xmm0, xmm4",
            "vaddps xmm5, xmm5, xmm7",
            "vxorps xmm7, xmm0, xmm6",
            "vblendps xmm11, xmm7, xmm0, 0xa",
            "vshufps xmm11, xmm11, xmm11, 0x1b",
            "vfmadd213ps xmm11, xmm8, xmm4",
            "vshufpd xmm4, xmm0, xmm7, 0x1",
            "vblendps xmm7, xmm7, xmm0, 0x9",
            "vshufps xmm7, xmm7, xmm7, 0xb1",
            "vfmadd213ps xmm4, xmm9, xmm11",
            "vfmadd213ps xmm7, xmm10, xmm4",
            above = in(reg) above,
            in("xmm0") own.rotation,
            in("xmm1") own.position,
            in("xmm2") own.scale,
            out("xmm3") scale,
            inout("xmm4") (*above).rotation => _,
            inout("xmm5") (*above).scale => position,
            in("xmm6") _mm_set1_ps(-0.0),
            out("xmm7") rotation,
            out("xmm8") _,
            out("xmm9") _,
            out("xmm10") _,
            out("xmm11") _,
            options(nostack, readonly, preserves_flags),
        );
        Bone { rotation, position, scale }
    }
}

/// The same with what was `skipped` between the two (0x4da4eec..0x4da507a).
#[inline(always)]
unsafe fn compose_past(above: *const Bone, skipped: &Bone, own: &Bone) -> Bone {
    unsafe {
        let (rotation, position, scale);
        asm!(
            "vshufps xmm13, xmm6, xmm6, 0xff",
            "vbroadcastss xmm12, xmm6",
            "vshufps xmm11, xmm6, xmm6, 0x55",
            "vmulps xmm5, xmm5, xmm3",
            "vshufps xmm9, xmm6, xmm6, 0xaa",
            "vmulps xmm2, xmm3, xmm2",
            "vaddps xmm4, xmm4, xmm5",
            "vmovaps xmm3, xmmword ptr [{above}]",
            "vxorps xmm7, xmm0, xmm1",
            "vblendps xmm8, xmm7, xmm0, 0x9",
            "vshufpd xmm10, xmm0, xmm7, 0x1",
            "vblendps xmm7, xmm7, xmm0, 0xa",
            "vmulps xmm0, xmm13, xmm0",
            "vshufps xmm7, xmm7, xmm7, 0x1b",
            "vshufps xmm8, xmm8, xmm8, 0xb1",
            "vfmadd231ps xmm0, xmm7, xmm12",
            "vshufps xmm7, xmm6, xmm6, 0xd2",
            "vshufps xmm6, xmm6, xmm6, 0xc9",
            "vfmadd231ps xmm0, xmm10, xmm11",
            "vfmadd231ps xmm0, xmm8, xmm9",
            "vshufps xmm9, xmm5, xmm5, 0xd2",
            "vshufps xmm8, xmm5, xmm5, 0xc9",
            "vmovaps xmm5, xmmword ptr [{above} + 0x20]",
            "vmulps xmm9, xmm9, xmm6",
            "vfnmadd231ps xmm9, xmm7, xmm8",
            "vxorps xmm1, xmm0, xmm1",
            "vmulps xmm2, xmm2, xmm5",
            "vaddps xmm8, xmm9, xmm9",
            "vshufps xmm10, xmm8, xmm8, 0xd2",
            "vshufps xmm9, xmm8, xmm8, 0xc9",
            "vfmadd231ps xmm4, xmm8, xmm13",
            "vmulps xmm6, xmm10, xmm6",
            "vfnmadd231ps xmm6, xmm7, xmm9",
            "vbroadcastss xmm9, dword ptr [{above}]",
            "vaddps xmm4, xmm4, xmm6",
            "vmulps xmm4, xmm5, xmm4",
            "vshufps xmm5, xmm3, xmm3, 0xc9",
            "vshufps xmm3, xmm3, xmm3, 0xd2",
            "vshufps xmm6, xmm4, xmm4, 0xd2",
            "vshufps xmm7, xmm4, xmm4, 0xc9",
            "vaddps xmm4, xmm4, xmmword ptr [{above} + 0x10]",
            "vmulps xmm6, xmm5, xmm6",
            "vfnmadd231ps xmm6, xmm3, xmm7",
            "vaddps xmm6, xmm6, xmm6",
            "vshufps xmm7, xmm6, xmm6, 0xd2",
            "vshufps xmm8, xmm6, xmm6, 0xc9",
            "vmulps xmm5, xmm7, xmm5",
            "vbroadcastss xmm7, dword ptr [{above} + 8]",
            "vfnmadd231ps xmm5, xmm3, xmm8",
            "vbroadcastss xmm3, dword ptr [{above} + 12]",
            "vblendps xmm8, xmm1, xmm0, 0xa",
            "vshufps xmm8, xmm8, xmm8, 0x1b",
            "vfmadd231ps xmm4, xmm3, xmm6",
            "vmulps xmm3, xmm3, xmm0",
            "vbroadcastss xmm6, dword ptr [{above} + 4]",
            "vfmadd213ps xmm8, xmm9, xmm3",
            "vshufpd xmm3, xmm0, xmm1, 0x1",
            "vblendps xmm0, xmm1, xmm0, 0x9",
            "vshufps xmm0, xmm0, xmm0, 0xb1",
            "vaddps xmm4, xmm4, xmm5",
            "vfmadd213ps xmm3, xmm6, xmm8",
            "vfmadd213ps xmm0, xmm7, xmm3",
            above = in(reg) above,
            inout("xmm0") own.rotation => rotation,
            inout("xmm1") _mm_set1_ps(-0.0) => _,
            inout("xmm2") own.scale => scale,
            inout("xmm3") skipped.scale => _,
            inout("xmm4") skipped.position => position,
            inout("xmm5") own.position => _,
            inout("xmm6") skipped.rotation => _,
            out("xmm7") _,
            out("xmm8") _,
            out("xmm9") _,
            out("xmm10") _,
            out("xmm11") _,
            out("xmm12") _,
            out("xmm13") _,
            options(nostack, readonly, preserves_flags),
        );
        Bone { rotation, position, scale }
    }
}

/// The parts of a skeleton both passes go by.
#[derive(Clone, Copy)]
struct Skeleton {
    at: *mut u8,
    /// Each kept bone's own numbers, then the place of the whole, then each
    /// one's place.
    locals: *mut Bone,
    root: *mut Bone,
    world: *mut Bone,
    /// Where a bone is kept, -1 for nowhere, and the kept one above it.
    links: *const i16,
    above: *const i16,
    /// The bones of the first part, whose parents are in its own table.
    shared: isize,
    first: *const i16,
    rest: *const i16,
}

impl Skeleton {
    /// Nothing for a skeleton of no parts: the title then reads no more.
    #[inline(always)]
    unsafe fn at(at: *mut u8) -> Option<Skeleton> {
        unsafe {
            if get::<u32>(at, 0x14) == 0 {
                return None;
            }
            let kept = get::<i32>(at, 0x1d8) as isize;
            let locals = get::<*mut Bone>(at, 0);
            let root = locals.offset(kept);
            let world = root.add(1);
            let links = world.offset(kept).cast::<i16>();
            Some(Skeleton {
                at,
                locals,
                root,
                world,
                links,
                above: links.add(get::<u32>(at, 0x1d4) as usize),
                shared: get::<i32>(at, 0x1d0) as isize,
                first: get(get::<*const u8>(at, 0x18), 0x40),
                rest: get(at, 0x198),
            })
        }
    }

    #[inline(always)]
    unsafe fn link(&self, bone: isize) -> isize {
        unsafe { self.links.offset(bone).read() as isize }
    }

    #[inline(always)]
    unsafe fn above(&self, bone: isize) -> isize {
        unsafe { self.above.offset(bone).read() as isize }
    }

    /// (0x4da5a50)
    #[inline(always)]
    unsafe fn parent(&self, bone: isize) -> isize {
        unsafe {
            let (row, at) = if bone < self.shared { (self.first, bone) } else { (self.rest, bone - self.shared) };
            row.offset(at).read() as isize
        }
    }

    /// Whether the two passes go over the same bones, each kept where the
    /// first writes it and behind the one above it.
    unsafe fn regular(&self) -> bool {
        unsafe {
            let bones = get::<i32>(self.at, 0x1d4) as isize;
            let parts = get::<u32>(self.at, 0x14) as usize;
            let held: isize = (0..parts).map(|part| get::<u16>(get(self.at, 0x18 + part * 8), 0x6c) as isize).sum();
            let mut written = 0;
            let mut odd = held != bones;
            for bone in 0..bones {
                let link = self.link(bone);
                if link == -1 {
                    continue;
                }
                odd |= link != written;
                written += 1;
                let next = self.above(bone);
                odd |= next >= bone || next < -1 || (next != -1 && self.link(next) == -1);
            }
            !odd
        }
    }

    /// Of all both passes write, for [`Check`].
    unsafe fn digest(&self) -> u64 {
        unsafe {
            let words = self.world.offset(get::<i32>(self.at, 0x1d8) as isize).cast::<u64>().offset_from(self.locals.cast());
            (0..words).fold(0, |sum: u64, i| {
                (sum.rotate_left(5) ^ self.locals.cast::<u64>().offset(i).read()).wrapping_mul(0x9e37_79b9_7f4a_7c15)
            })
        }
    }
}

const NONE: isize = isize::MIN;

/// The second pass's place of a bone.
struct Settling {
    skipped: Bone,
    /// The parent and the kept bone `skipped` lies between.
    from: (isize, isize),
}

impl Settling {
    #[inline(always)]
    unsafe fn world(&mut self, skeleton: &Skeleton, bone: isize, own: &Bone) -> Bone {
        unsafe {
            let next = skeleton.above(bone);
            let mut above = skeleton.root;
            if next != -1 {
                above = skeleton.world.offset(skeleton.link(next));
                let parent = skeleton.parent(bone);
                if parent != next {
                    if self.from != (parent, next) {
                        call::<Between>(SKIPPED)(skeleton.at, &mut self.skipped, bone as i32);
                        self.from = (parent, next);
                    }
                    return compose_past(above, &self.skipped, own);
                }
            }
            // Nothing between them, and the title multiplies by it.
            let same = Bone {
                rotation: _mm_setr_ps(0.0, 0.0, 0.0, 1.0),
                position: _mm_setzero_ps(),
                scale: _mm_set1_ps(1.0),
            };
            compose_past(above, &same, own)
        }
    }
}

/// The first pass's.
struct Posing {
    place: Bone,
    of: isize,
}

impl Posing {
    #[inline(always)]
    unsafe fn world(&mut self, skeleton: &Skeleton, bone: isize, written: isize, own: &Bone) -> Bone {
        unsafe {
            let parent = skeleton.parent(bone);
            if parent == -1 {
                return compose(skeleton.root, own);
            }
            let link = skeleton.link(parent);
            if link != -1 {
                return compose(skeleton.world.offset(link), own);
            }
            if self.of != parent {
                call::<Between>(PLACE)(skeleton.at, &mut self.place, parent as i32);
                // It holds for the next child if what it was made from is
                // written already.
                let next = skeleton.above(parent);
                let stays = next == -1 || skeleton.link(next) < written;
                self.of = if stays { parent } else { NONE };
            }
            compose(&self.place, own)
        }
    }
}

/// Goes over the kept bones in their order and writes what `world` makes of
/// each, and its own numbers.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn walk(
    skeleton: &Skeleton,
    data: *const u8,
    tracks: *const Tracks,
    mut world: impl FnMut(isize, isize, &Bone) -> Bone,
) {
    unsafe {
        let parts = get::<u32>(skeleton.at, 0x14) as usize;
        let mut bone = 0isize;
        let mut written = 0isize;
        for part in 0..parts {
            let part = get::<*const u8>(skeleton.at, 0x18 + part * 8);
            let count = usize::from(get::<u16>(part, 0x6c));
            if count == 0 {
                continue;
            }
            let rest = get::<*const u8>(part, 0x28);
            let tracks = tracks.wrapping_offset(bone);
            for early in 0..count.min(AHEAD) {
                if skeleton.link(bone + early as isize) != -1 {
                    fetch_bone(data, tracks.add(early), rest.add(early * REST));
                }
            }
            for index in 0..count {
                let later = index + AHEAD;
                if later < count && skeleton.link(bone + AHEAD as isize) != -1 {
                    fetch_bone(data, tracks.add(later), rest.add(later * REST));
                }
                if skeleton.link(bone) != -1 {
                    let own = local(data, tracks.add(index), rest.add(index * REST));
                    let place = world(bone, written, &own);
                    skeleton.world.offset(written).write(place);
                    skeleton.locals.offset(written).write(own);
                    written += 1;
                }
                bone += 1;
            }
        }
    }
}

/// The first pass.
#[target_feature(enable = "avx2,fma")]
unsafe fn posed(at: *mut u8, data: *const u8, tracks: *const Tracks) {
    unsafe {
        let Some(skeleton) = Skeleton::at(at) else {
            return;
        };
        let mut posing = Posing { place: std::mem::zeroed(), of: NONE };
        walk(&skeleton, data, tracks, |bone, written, own| posing.world(&skeleton, bone, written, own));
    }
}

/// Both passes in one, or nothing done: `false`.
#[target_feature(enable = "avx2,fma")]
unsafe fn settled(at: *mut u8, data: *const u8, tracks: *const Tracks) -> bool {
    unsafe {
        let Some(skeleton) = Skeleton::at(at).filter(|skeleton| skeleton.regular()) else {
            return false;
        };
        let mut settling = Settling { skipped: std::mem::zeroed(), from: (NONE, NONE) };
        walk(&skeleton, data, tracks, |bone, _, own| settling.world(&skeleton, bone, own));
        true
    }
}

/// Has the title do again what ours did, if it is one to compare.
unsafe fn check(check: &'static Check, at: *mut u8, again: impl FnOnce()) {
    unsafe {
        if check.due()
            && let Some(skeleton) = Skeleton::at(at)
        {
            let ours = skeleton.digest();
            again();
            let bones = get::<i32>(at, 0x1d4);
            check.found(ours == skeleton.digest(), || format!("a skeleton of {bones} bones"));
        }
    }
}

#[inline(always)]
fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = tests::way() {
        return on;
    }
    ITEM.on()
}

unsafe extern "win64" fn pose_hook(at: *mut u8, data: *const u8, tracks: *const Tracks) {
    unsafe {
        let theirs = call::<Pose>(POSE);
        if !on() {
            return theirs(at, data, tracks);
        }
        posed(at, data, tracks);
        check(&POSES, at, || theirs(at, data, tracks));
    }
}

/// The first pass inside `READ`: the only one a pair's read comes to.
unsafe extern "win64" fn pose_in_read_hook(at: *mut u8, data: *const u8, tracks: *const Tracks) {
    unsafe {
        if WANTED.replace(ptr::null_mut()) == at && settled(at, data, tracks) {
            SETTLED.set(at);
            return check(&PAIRS, at, || {
                call::<Pose>(POSE)(at, data, tracks);
                call::<Settle>(SETTLE)(at);
            });
        }
        // (Never behind one that was settled, or its places would stay.)
        SETTLED.set(ptr::null_mut());
        pose_hook(at, data, tracks);
    }
}

unsafe extern "win64" fn read_hook(tree: *mut u8, at: *mut u8, given: usize, more: usize) {
    unsafe {
        // The read that ends in the pose, not the one that goes by parts.
        let direct = given == 0 && !get::<*const u8>(tree, 0x10).is_null();
        if direct && on() {
            WANTED.set(at);
        }
        call::<Read>(READ)(tree, at, given, more);
        WANTED.set(ptr::null_mut());
    }
}

unsafe extern "win64" fn settle_hook(at: *mut u8) {
    unsafe {
        if SETTLED.replace(ptr::null_mut()) != at {
            call::<Settle>(SETTLE)(at);
        }
    }
}

/// Aims the title's calls at the hooks, all or none.
///
/// # Safety
/// `base` is where the original image is mapped, and nothing of it runs yet.
pub(super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    const CODE: [Code; 5] = [
        // The last of the pairs, and the second pass.
        Code(0x04da_4d50, 0x04da_50af, "6592a22eb3f80753f49a9a5135dc5819c170ae1d871b5c09058b4160a54794b6"),
        Code(SKIPPED, 0x04da_54e1, "51685a51719b1fbf6b01857f3eb621a3c2fb5787336941bab3cd9250dcb47cd0"),
        Code(READ, 0x04da_5735, "6d4603294515c9fd4156ec87748b82dff7c9a5b70d1080e434997acff1df4adc"),
        Code(POSE, 0x04da_5a4e, "d5088927b2f12c5dcd55fb0ee556e424b0b0097f41f9a36a5de443abaf4722c2"),
        // A bone's parent, and its own numbers.
        Code(0x04da_5a50, 0x04da_5adf, "d00ef722b4e39a1f3d624555dc8f21243ba6e8123a1cb045dc6d1ac36d786b91"),
    ];
    let hooks = [
        pose_hook as *const () as usize,
        pose_in_read_hook as *const () as usize,
        read_hook as *const () as usize,
        settle_hook as *const () as usize,
    ];
    let mut sites = vec![(POSE_IN_READ, POSE, 1)];
    sites.extend(POSES_ALONE.map(|at| (at, POSE, 0)));
    for at in READS {
        // What the settle is given is what the read was: `mov rcx, reg`.
        let between = unsafe { std::slice::from_raw_parts((base + at + 5) as *const u8, 3) };
        if !matches!(between, [0x48 | 0x4c, 0x89, to] if to & 0xc7 == 0xc1) {
            return Err(format!("other code at {:#x}", at + 5));
        }
        sites.extend([(at, READ, 2), (at + TO_SETTLE, SETTLE, 3)]);
    }
    unsafe { same(base, &CODE) }?;
    BASE.store(base, Ordering::Relaxed);
    let text = |e: caipi_loader::DetourError| e.to_string();
    let mut relays = [0; 4];
    for (relay, hook) in relays.iter_mut().zip(hooks) {
        *relay = caipi_loader::place_stub(base + POSE, &jump(hook)).map_err(text)?;
    }
    let mut changes = Vec::new();
    for (at, was, hook) in sites {
        let call = |to| caipi_loader::transfer(0xe8, base + at, 5, to).map_err(text);
        changes.push(Change { at: base + at, old: call(base + was)?, new: call(relays[hook])? });
    }
    unsafe { caipi_loader::patch_all(&changes) }.map_err(text)
}

#[cfg(test)]
mod tests;
