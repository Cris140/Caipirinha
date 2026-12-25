//! `emit`: what a job does with the objects it found visible.
//!
//! The title's function (0x4f2ab60) walks a list of lines twice. First it
//! drops the views an object is too far for, sets the object's bits in the
//! arrays of what is visible ("marks"), one atomic OR each, and hands some
//! objects on. Then (0x967e0) it ranks the objects that stream, and puts those
//! without a model, or without what is made of it, in two queues all jobs
//! share, a block of places for every 128 lines.
//!
//! Here the walks, their order and the blocks of places are the title's own,
//! so what one job writes is the same, in the same order, and a full queue
//! leaves out the same objects. What differs: the objects are asked for six
//! lines ahead (the title waits for each, 63% of the first walk's time); the
//! up to four ORs of an object, and those of neighbours in the same word, are
//! one; the box of an object and the common ranks are worked out in place.
//! The bits wait only while nothing else is called or published: they are out
//! before any call and before the second walk.
//!
//! Adapted from GPL-3.0 code that does both walks in one, 128 lines at a
//! time: an order of its own, left out.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's memory throughout, where its own code reads and writes it

use std::arch::x86_64::*;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use super::{Code, Item, over, same, title};

static ITEM: Item = Item::new("emit");

/// The title's globals, by their places in the image.
const POOLS: usize = 0x0abb_e7c0;
const MARKS: usize = 0x0ab7_5fb0;
/// The views of the main camera, in two words; the second alone decides for
/// the objects of class 3.
const MAIN: [usize; 2] = [0x08fd_c4e0, 0x098e_6410];
const LIT: [usize; 2] = [0x098e_6418, 0x098e_6420];
const DISTANT: usize = 0x098e_6428;
const CASCADES: usize = 0x08fd_c4e8;
const LOADERS: usize = 0x0765_f610;
const REACH: usize = 0x068b_9d64;
const CAMERA_INDEX: usize = 0x0a21_0d10;
const CAMERAS: usize = 0x0a94_bbb0;
const CAMERA_SIZE: isize = 0x730;
const PARTS: usize = 0x0abb_f3b0;
const PART_SIZE: usize = 0x238;
const SCRIPT: usize = 0x076d_5420;
const SOUGHT: usize = 0x098d_781d;
const WATCHED: usize = 0x098d_7814;
const VIEWER: usize = 0x09f3_6120;
const LIMITS: usize = 0x09f3_6104;
const LOADER: [usize; 2] = [0x076d_558c, 0x076d_5590];
/// The queue of objects whose model is to be loaded, and the array it names.
const ASKS: Queue = Queue { limit: 0x09f1_60c0, used: 0x09f1_60c4 };
const ASKED: usize = 0x09f1_60c8;
/// The queue of objects whose model is there and waits to be set up, and its
/// array, inside the image.
const MAKES: Queue = Queue { limit: 0x09f1_60f0, used: 0x09f1_60f4 };
const MADE: usize = 0x09f1_60f8;

/// The title's functions called here.
const BOUNDS: usize = 0x04f2_b110;
const BOX_OF_MODEL: usize = 0x04f2_b260;
const BOX_OF_PART: usize = 0x04f2_b280;
const OPTIONS: usize = 0x04f2_b4a0;
const TOO_FAR: usize = 0x04f2_b550;
const HOLD: usize = 0x04f2_b340;
const EYE: usize = 0x04f2_b0e0;
const NEAR: usize = 0x04f2_b390;
const PROXY: usize = 0x025e_64f0;
const RANK: usize = 0x04e7_cd20;
const SEEN: usize = 0x04e7_d1b0;

type Bounds = unsafe extern "win64" fn(usize, *mut [__m128; 2]) -> usize;
type Options = unsafe extern "win64" fn() -> usize;
type TooFar = unsafe extern "win64" fn(usize, bool, f32) -> bool;
type Hold = unsafe extern "win64" fn(u32, usize);
type Eye = unsafe extern "win64" fn(*mut __m128);
type Near = unsafe extern "win64" fn(*const __m128, usize, u32) -> bool;
type Proxy = unsafe extern "win64" fn(u32) -> usize;
type Seen = unsafe extern "win64" fn(usize, *const __m128, *const __m128, f32) -> bool;
type Rank = unsafe extern "win64" fn(
    *const Line,
    usize,
    *const u64,
    bool,
    u32,
    u32,
    *const __m128,
    *const __m128,
    f32,
    u32,
    u8,
    *mut u8,
) -> f32;

/// How many lines the title takes to the queues at once.
const CHUNK: usize = 128;
/// How far ahead the first walk asks for the objects.
const AHEAD: usize = 6;
/// How far ahead the second does, as the title.
const AGAIN: usize = 8;
/// The bits of an object's number in its handle.
const LOCAL: u32 = 0x1_ffff;
/// The classes whose rank is kept, and those that stream at all.
const RANKED: u32 = 0x101e;
const STREAMED: u32 = 0x759e;

/// Bits of [`Line::flags`] and [`Line::kind`].
const LIVE: u32 = 1;
const PLACED: u64 = 1;
const LOADING: u64 = 1 << 2;
const SETTLED: u64 = 1 << 2 | 1 << 8;
const HELD: u64 = 1 << 37;
const URGENT: u64 = 1 << 40;
const PROXIED: u64 = 1 << 46;

/// One visible object, as the lists of objects have it.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub(super) struct Line {
    pub(super) object: usize,
    pub(super) distance: f32,
    pub(super) flags: u32,
    /// How far it is faded in the low byte, the views that show it above.
    pub(super) views: u64,
    /// Its class (bits 33 to 36), its tier (30 to 32) and what is known of it.
    pub(super) kind: u64,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Ask {
    object: usize,
    id: u32,
    rank: f32,
    main: u8,
    /// What lay on the stack, in the title's.
    rest: [u8; 7],
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Make {
    object: usize,
    rank: f32,
    /// What lay on the stack, in the title's.
    rest: u32,
}

const _: () = {
    assert!(size_of::<Line>() == 0x20);
    assert!(size_of::<Ask>() == 0x18);
    assert!(size_of::<Make>() == 0x10);
};

struct Queue {
    limit: usize,
    used: usize,
}

#[inline(always)]
pub(super) unsafe fn read<T: Copy>(at: usize) -> T {
    unsafe { (at as *const T).read_unaligned() }
}

#[inline(always)]
pub(super) unsafe fn write<T: Copy>(at: usize, value: T) {
    unsafe { (at as *mut T).write_unaligned(value) }
}

#[inline(always)]
fn hint(at: usize) {
    unsafe { _mm_prefetch::<_MM_HINT_T0>(at as *const i8) };
}

/// The title's function at `rva`.
#[inline(always)]
pub(super) unsafe fn theirs<F: Copy>(base: usize, rva: usize) -> F {
    const { assert!(size_of::<F>() == size_of::<usize>()) };
    unsafe { std::mem::transmute_copy(&(base + rva)) }
}

impl Line {
    #[inline(always)]
    fn class(&self) -> usize {
        (self.kind >> 33 & 15) as usize
    }

    #[inline(always)]
    fn tier(&self) -> u64 {
        self.kind >> 30 & 7
    }

    /// The object, null once the line is dropped.
    #[inline(always)]
    fn live(&self) -> usize {
        if self.flags & LIVE != 0 { self.object } else { 0 }
    }
}

impl Queue {
    /// Takes up to `wanted` places: the first, and how many.
    unsafe fn reserve(&self, base: usize, wanted: usize) -> Option<(usize, usize)> {
        unsafe {
            let used = AtomicU32::from_ptr((base + self.used) as *mut u32);
            let limit = read::<u32>(base + self.limit);
            let mut now = used.load(Ordering::Relaxed);
            loop {
                let room = limit.wrapping_sub(now).min(wanted as u32);
                if room == 0 {
                    return None;
                }
                match used.compare_exchange(now, now.wrapping_add(room), Ordering::SeqCst, Ordering::Relaxed) {
                    Ok(_) => return Some((now as usize, room as usize)),
                    Err(other) => now = other,
                }
            }
        }
    }
}

/// The bits not yet set of one word of what is visible.
struct Marks {
    base: usize,
    class: usize,
    word: usize,
    bits: u32,
}

impl Marks {
    #[inline(always)]
    unsafe fn add(&mut self, class: usize, index: u32, bits: u32) {
        let word = (index << 2 >> 5) as usize;
        if word != self.word || class != self.class {
            unsafe { self.out() };
            self.word = word;
            self.class = class;
        }
        self.bits |= bits << ((index & 7) * 4);
    }

    #[inline(always)]
    unsafe fn out(&mut self) {
        if self.bits != 0 {
            unsafe {
                let words = read::<usize>(self.base + MARKS + self.class * 16);
                AtomicU32::from_ptr((words + self.word * 4) as *mut u32).fetch_or(self.bits, Ordering::SeqCst);
            }
            self.bits = 0;
        }
    }
}

/// The box of the part of a model an object stands for, null if it is none
/// (the title's 0x4f2b2d0).
unsafe fn part(base: usize, id: u32) -> usize {
    unsafe {
        let parts = base + PARTS + (id >> 17 & 31) as usize * PART_SIZE;
        let width = read::<u32>(parts + 0x14);
        if width == 0 {
            return 0;
        }
        let kind = read::<u8>(parts + 0x4a);
        if kind == 0xff {
            return 0;
        }
        let row = width.wrapping_mul(id & LOCAL).wrapping_add(u32::from(kind));
        let index = read::<u16>(read::<usize>(parts + 0x20) + row as usize * 2);
        if index == 0xffff {
            return 0;
        }
        let list = read::<usize>(parts + 0x30) + usize::from(kind) * 16;
        usize::from(index).wrapping_mul(read(list + 8)).wrapping_add(read(list))
    }
}

/// The box of an object in the world, by its own function unless that is the
/// common one (0x4f2b110), done here.
#[target_feature(enable = "avx2,fma")]
unsafe fn bounds(base: usize, object: usize) -> [__m128; 2] {
    unsafe {
        let mut out = [_mm_setzero_ps(); 2];
        let methods = read::<usize>(object);
        let whole = read::<usize>(methods + 0x238);
        if whole != base + BOUNDS {
            std::mem::transmute::<usize, Bounds>(whole)(object, &mut out);
            return out;
        }
        let of = read::<usize>(methods + 0x230);
        let of_model = || read::<usize>(object + 0x20) + 0x30;
        let local = if of == base + BOX_OF_MODEL {
            of_model()
        } else if of == base + BOX_OF_PART {
            match part(base, read(object + 0x9c)) {
                0 => of_model(),
                part => part + 0x20,
            }
        } else {
            std::mem::transmute::<usize, Bounds>(of)(object, &mut out);
            out.as_ptr().addr()
        };
        let (low, high) = (read::<__m128>(local), read::<__m128>(local + 0x10));
        let half = _mm_set1_ps(0.5);
        let axes = [0x40, 0x50, 0x60].map(|at| read::<__m128>(object + at));
        let middle = _mm_mul_ps(_mm_add_ps(high, low), half);
        let size = _mm_mul_ps(_mm_sub_ps(high, low), half);
        // Its place: the sector's number in the two high words, 32 a sector.
        let place = read::<__m128i>(object + 0x70);
        let sector = _mm_cvtepi32_ps(_mm_srai_epi32::<16>(_mm_unpackhi_epi16(place, place)));
        let sector = _mm_castpd_ps(_mm_permute_pd::<3>(_mm_castps_pd(sector)));
        let place = _mm_fmadd_ps(sector, _mm_setr_ps(32.0, 32.0, 0.0, 0.0), _mm_castsi128_ps(place));
        let center = _mm_fmadd_ps(_mm_permute_ps::<0x00>(middle), axes[0], place);
        let center = _mm_fmadd_ps(axes[1], _mm_permute_ps::<0x55>(middle), center);
        let center = _mm_fmadd_ps(axes[2], _mm_permute_ps::<0xaa>(middle), center);
        let plain = _mm_castsi128_ps(_mm_set1_epi32(0x7fff_ffff));
        let steep = axes.map(|axis| _mm_and_ps(axis, plain));
        let extent = _mm_mul_ps(_mm_permute_ps::<0x00>(size), steep[0]);
        let extent = _mm_fmadd_ps(_mm_permute_ps::<0x55>(size), steep[1], extent);
        let extent = _mm_fmadd_ps(_mm_permute_ps::<0xaa>(size), steep[2], extent);
        [_mm_sub_ps(center, extent), _mm_add_ps(center, extent)]
    }
}

/// What the first walk goes by, read once a call as the title does.
struct Walk {
    base: usize,
    main: u64,
    lit: u64,
    distant: u64,
    rest: u64,
    loaders: u64,
    /// The main camera's place, with the square root of how far an object may
    /// be in the last lane: for bit 0 of `object + 0x94` clear, and set.
    eye: [__m128; 2],
}

impl Walk {
    #[target_feature(enable = "avx2,fma")]
    unsafe fn now(base: usize) -> Walk {
        unsafe {
            let camera = read::<i32>(base + CAMERA_INDEX) as isize * CAMERA_SIZE;
            let at = read::<__m128>((base + CAMERAS + 0xf0).wrapping_add_signed(camera));
            let options = theirs::<Options>(base, OPTIONS)();
            let eye = |reach: usize| _mm_insert_ps::<0x30>(at, _mm_load_ss((options + reach) as *const f32));
            let distant = read(base + DISTANT);
            Walk {
                base,
                main: read::<u64>(base + MAIN[0]) | read::<u64>(base + MAIN[1]),
                lit: read::<u64>(base + LIT[0]) | read::<u64>(base + LIT[1]),
                distant,
                rest: distant | read::<u64>(base + CASCADES),
                loaders: read(base + LOADERS),
                eye: [eye(0xe4), eye(0x11c)],
            }
        }
    }

    /// Whether the distant views leave the line's object out.
    #[target_feature(enable = "avx2,fma")]
    unsafe fn drops(&self, line: &Line, object: usize) -> bool {
        unsafe {
            let class = line.class();
            if class == 3 {
                let main = read::<u64>(self.base + MAIN[1]) & line.views >> 8 != 0;
                if theirs::<TooFar>(self.base, TOO_FAR)(object, main, read(self.base + REACH)) {
                    return true;
                }
            }
            if line.tier() != 4
                || class == 4
                || class == 12 && read::<u8>(object + 0x95) & 0x20 != 0
                || read::<u8>(object + 0xb3) & 2 != 0
            {
                return false;
            }
            let [low, high] = bounds(self.base, object);
            let eye = self.eye[usize::from(read::<u8>(object + 0x94) & 1)];
            let half = _mm_set1_ps(0.5);
            let zero = _mm_setzero_ps();
            let plain = _mm_castsi128_ps(_mm_set1_epi32(0x7fff_ffff));
            let away = _mm_and_ps(plain, _mm_fnmadd_ps(_mm_add_ps(high, low), half, eye));
            let away = _mm_fmadd_ps(half, _mm_sub_ps(low, high), away);
            let away = _mm_max_ps(zero, away);
            let away = _mm_blend_ps::<8>(_mm_mul_ps(away, away), zero);
            let away = _mm_hadd_ps(away, away);
            let away = _mm_hadd_ps(away, away);
            let reach = _mm_permute_ps::<0xff>(_mm_mul_ps(eye, eye));
            _mm_movemask_ps(_mm_cmp_ps::<_CMP_NLE_US>(away, reach)) != 0
        }
    }

    #[target_feature(enable = "avx2,fma")]
    unsafe fn all(&self, lines: *mut Line, count: usize) {
        unsafe {
            let base = self.base;
            let mut marks = Marks { base, class: 0, word: 0, bits: 0 };
            for i in 0..count {
                if i + AHEAD < count {
                    let next = (*lines.add(i + AHEAD)).object;
                    for at in [0x20, 0x90, 0xc8] {
                        hint(next.wrapping_add(at));
                    }
                }
                let line = &mut *lines.add(i);
                let object = line.live();
                if line.views >> 8 & self.distant != 0 {
                    // Calls: nothing waits meanwhile.
                    marks.out();
                    if self.drops(line, object) {
                        line.views &= !(self.distant << 8);
                        if line.views >> 8 & !self.loaders == 0 {
                            line.kind |= LOADING;
                        }
                    }
                }
                let shown = line.views >> 8;
                if object != 0 && line.kind & LOADING != 0 {
                    // The title writes both every time. A write of what is
                    // there is none, but takes the line from who reads it.
                    let fade = line.views as u8;
                    if read::<u8>(object + 0x90) != fade {
                        write(object + 0x90, fade);
                    }
                    let state = read::<u8>(object + 0x94);
                    if state & 0x40 != 0 {
                        write(object + 0x94, state & 0xbf);
                    }
                }
                let main = shown & self.main != 0;
                if main && line.kind & PROXIED != 0 {
                    if object != 0 {
                        let found = theirs::<Proxy>(base, PROXY)(read(object + 0x9c));
                        if found != 0 {
                            write(found + 0x2c, read::<u8>(found + 0x2c) | 4);
                        }
                    }
                    line.flags &= !LIVE;
                    continue;
                }
                let class = line.class();
                let lit = shown & self.lit != 0;
                if object != 0 {
                    let pool = read::<usize>(base + POOLS + class * 8);
                    let index = (object.wrapping_sub(read(pool)) as u64 / u64::from(read::<u32>(pool + 8))) as u32;
                    let rest = shown & self.rest != 0;
                    marks.add(class, index, 8 | u32::from(main) | u32::from(lit) << 1 | u32::from(rest) << 2);
                }
                if line.kind & HELD != 0 {
                    marks.out();
                    let mut held = main || lit;
                    if !held {
                        let mut at = _mm_setzero_ps();
                        theirs::<Eye>(base, EYE)(&mut at);
                        held = theirs::<Near>(base, NEAR)(&at, line.object, line.flags);
                    }
                    if held && object != 0 {
                        theirs::<Hold>(base, HOLD)(line.class() as u32, object);
                    }
                }
            }
            marks.out();
        }
    }
}

/// How much a line's object matters: the title's 0x4e7cd20, called for the
/// cases not worth doing here. The globals are read for each as it does.
#[inline(always)]
unsafe fn rank(base: usize, line: &Line, object: usize, main: bool, urgent: u32, skip: *mut u8) -> f32 {
    unsafe {
        let viewer = base + VIEWER;
        let flags = read::<u32>(viewer + 4) | urgent;
        let at = read::<__m128>(viewer + 0x10);
        let toward = read::<__m128>(viewer + 0x20);
        let lens = read::<f32>(viewer + 0x30);
        let near = 1.0 / (line.distance + 1e-6);
        let near = if 0.95 > near { near } else { 0.95 };
        let common = read::<usize>(base + SCRIPT) == 0 && line.kind & PLACED == 0;
        if common && main && flags & 1 == 0 {
            let ahead = flags & 2 != 0 || theirs::<Seen>(base, SEEN)(object, &at, &toward, lens);
            return near + if ahead { 7.0 } else { 6.0 };
        }
        if common && !main && read::<u8>(base + SOUGHT) != 1 {
            if line.kind & SETTLED == SETTLED && !matches!(read::<u8>(object + 0x96) & 15, 0 | 5) {
                return near + 5.0;
            }
            if line.tier() != 5 || read::<u8>(base + WATCHED) & 1 == 0 {
                return near + 1.0;
            }
        }
        let (place, room) = (read(viewer + 8), read(viewer + 0xc));
        theirs::<Rank>(base, RANK)(line, object, &line.views, main, place, room, &at, &toward, lens, flags, 0, skip)
    }
}

/// The second walk (the title's 0x967e0) over up to [`CHUNK`] lines.
#[target_feature(enable = "avx2,fma")]
unsafe fn stream(base: usize, main: u64, lines: *mut Line, count: usize) {
    unsafe {
        let mut asks = [const { MaybeUninit::<Ask>::uninit() }; CHUNK];
        let mut makes = [const { MaybeUninit::<Make>::uninit() }; CHUNK];
        let (mut asked, mut made) = (0, 0);
        for i in 0..count {
            if i + AGAIN < count {
                hint((*lines.add(i + AGAIN)).object.wrapping_add(0x28));
            }
            let line = &*lines.add(i);
            let object = line.live();
            let class = line.class();
            if object == 0 || STREAMED >> class & 1 == 0 {
                continue;
            }
            let main = line.views >> 8 & main != 0;
            if read::<usize>(object + 0x28) != 0 {
                if RANKED >> class & 1 != 0 {
                    let rank = rank(base, line, object, main, 0, std::ptr::null_mut());
                    write(object + 0xc8, rank);
                }
                continue;
            }
            let model = read::<usize>(object + 0x20);
            if model == 0 || class == 2 && read::<u32>(object + 0xb4) & 0x3e != 0x18 {
                continue;
            }
            let state = read::<u8>(model + 0x84);
            let ready = state & 8 != 0;
            if !ready && state & 0x40 != 0 {
                continue;
            }
            let urgent = if ready || line.kind & URGENT == 0 { 0 } else { 2 };
            let mut skip = 0;
            let rank = rank(base, line, object, main, urgent, &mut skip);
            let rank = if rank > 0.0 { rank } else { 0.0 };
            let least: f32 = read(base + LIMITS + usize::from(read::<u8>(object + 0x96) & 15) * 4);
            if least > rank || skip != 0 {
                continue;
            }
            if ready {
                makes[made].write(Make { object, rank, rest: 0 });
                made += 1;
                continue;
            }
            let owner = usize::from(read::<u8>(object + 0x30));
            let pool = read::<usize>(base + POOLS + owner * 8);
            let index = object.wrapping_sub(read(pool)) as u64 / u64::from(read::<u32>(pool + 8));
            let index = index as u32 & LOCAL;
            let turn = read::<u32>(read::<usize>(pool + 0x28) + index as usize * 4) << 5;
            let loads = LOADER.map(|at| 1u64 << (read::<u8>(base + at) & 63));
            asks[asked].write(Ask {
                object,
                id: (owner as u32 & 31) << 17 | index | turn & 0xffc0_0000,
                rank,
                main: u8::from(line.views >> 8 & (loads[0] | loads[1]) != 0),
                rest: [0; 7],
            });
            asked += 1;
        }
        if asked != 0
            && let Some((at, room)) = ASKS.reserve(base, asked)
        {
            let to = read::<usize>(base + ASKED) as *mut Ask;
            std::ptr::copy_nonoverlapping(asks.as_ptr().cast(), to.add(at), room);
        }
        if made != 0
            && let Some((at, room)) = MAKES.reserve(base, made)
        {
            let to = (base + MADE) as *mut Make;
            std::ptr::copy_nonoverlapping(makes.as_ptr().cast(), to.add(at), room);
        }
    }
}

#[target_feature(enable = "avx2,fma")]
unsafe fn emit(base: usize, lines: *mut Line, count: u32) {
    let count = count as usize;
    if count == 0 {
        return;
    }
    unsafe {
        Walk::now(base).all(lines, count);
        let main = read::<u64>(base + MAIN[0]) | read::<u64>(base + MAIN[1]);
        for from in (0..count).step_by(CHUNK) {
            stream(base, main, lines.add(from), (count - from).min(CHUNK));
        }
    }
}

const EMIT: Code = Code(0x04f2_ab60, 0x04f2_b0e0, "935e87b164d31fa67b1ec00c98ffaf5eec7f2b9ff86df002bc7d723006cf5e31");
/// All else whose work is done here or relied on.
const ALSO: [Code; 5] = [
    // The second walk.
    Code(0x9_67e0, 0x9_6e5d, "0d48643d9c923f40f1dcd8f6ec0d061240b2cc2d7a90255942821031fcc662bc"),
    // The rank.
    Code(0x04e7_cd20, 0x04e7_d1a8, "2068ba20404fe9275593d9ca65d73cf8789ddeb400837c0535e9cbbecd9f1afd"),
    // The box in the world, of the model, of the part.
    Code(0x04f2_b110, 0x04f2_b335, "73388558a467bff72e66ae4cb8895abdb76f92d37a9ed92039641d5d65f56b33"),
    // The options, the word of the views that load, the first lines of what
    // is too far.
    Code(0x04f2_b4a0, 0x04f2_b4b8, "9b0d5093004f8c405e3ae548b35700dfe05d4f66ba12f059a946e9f0cf80200b"),
    Code(0x04f2_b4c0, 0x04f2_b4d3, "36f4629662cf422469dfea82b900d1057b029a0f6c985d9002aedf35c29d48c4"),
];
/// `push r15; push r14; push r13`.
const ENTRY: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static BASE: AtomicUsize = AtomicUsize::new(0);
type Emit = unsafe extern "win64" fn(*mut Line, u32);

unsafe extern "win64" fn emit_hook(lines: *mut Line, count: u32) {
    // SAFETY: the title's own call, for its function or ours.
    unsafe {
        if ITEM.on() {
            emit(BASE.load(Ordering::Relaxed), lines, count)
        } else {
            title::<Emit>(&ORIGINAL)(lines, count)
        }
    }
}

/// The hint of `marks` (`crate::title_prefetch`) goes into the same function
/// after this, past the bytes changed here, and serves while this is off.
///
/// # Safety
/// `base` is where the original image is mapped, and no title code runs.
pub(super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    // SAFETY: by contract; the functions were compared.
    unsafe {
        same(base, &[EMIT])?;
        same(base, &ALSO)?;
        BASE.store(base, Ordering::Relaxed);
        over(base, EMIT.0, &ENTRY, emit_hook as *const () as usize, &ORIGINAL)
    }
}

#[cfg(test)]
mod tests;
