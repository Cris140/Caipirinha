//! `curves`: the three functions that follow a curve of a route piece by
//! piece.
//!
//! - `along` (0x4e2ce30): how long the curve is from one place to another.
//! - `reach` (0x51c19d0): the place a given length from its start.
//! - `nearest` (0x51bcd80): its place nearest to a point.
//!
//! The title calls a function for every place on the curve, which reads the
//! curve's points again and gives one place. Here the points stay in
//! registers and two places come out at once; every operation on each of
//! them is the title's, with its operands in the title's order (written as
//! `asm!` so that the compiler keeps both), so the bits are the title's too:
//! of what is not a number as well, and with whatever rounding is set.
//! Curves of another order than 3 or 4, which the title takes for a point at
//! 0, go to the title's own code.
//!
//! An odd number of pieces has one place worked out that nobody reads. It
//! can leave a flag in MXCSR that the title would not; nothing of the title's
//! reads those.
//!
//! Adapted from GPL-3.0 code of another project.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's curves throughout, as its own code reads them

use std::arch::asm;
use std::arch::x86_64::*;
use std::sync::atomic::AtomicUsize;

use super::{Code, Item, over, same, title};

static ITEM: Item = Item::new("curves");

type Along = unsafe extern "win64" fn(*const Curve, *mut __m128, *const __m128, *const __m128);
type Reach = unsafe extern "win64" fn(*const Curve, *const __m128, *mut __m128, *mut __m128) -> bool;
type Nearest = unsafe extern "win64" fn(*mut __m128, *const Curve, u32, i32, *const __m128, *mut __m128);

static ALONG: AtomicUsize = AtomicUsize::new(0);
static REACH: AtomicUsize = AtomicUsize::new(0);
static NEAREST: AtomicUsize = AtomicUsize::new(0);

/// The shortest pieces that count: in lengths, squared, and by the two that
/// look for a place.
const TINY: f32 = f32::MIN_POSITIVE;
const APART: f32 = f32::from_bits(0x2b8c_bccc);
const SHORT: f32 = f32::from_bits(0x3727_c5ac);

/// A curve of the title's: `order` points, taken in `pieces`.
#[repr(C, align(16))]
struct Curve {
    points: [__m128; 4],
    length: f32,
    step: f32,
    order: u8,
    pieces: u8,
}

/// A curve's points, twice each, and what else a place takes.
#[derive(Clone, Copy)]
struct Held {
    points: [__m256; 4],
    order: u8,
    one: __m256,
    three: __m256,
}

#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn hold(curve: *const Curve, order: u8) -> Held {
    unsafe {
        let points = (&raw const (*curve).points).cast::<__m128>();
        let at = |i: usize| _mm256_broadcast_ps(&*points.add(i));
        Held {
            points: [
                at(0),
                at(1),
                at(2),
                if order == 4 {
                    at(3)
                } else {
                    _mm256_setzero_ps()
                },
            ],
            order,
            one: _mm256_set1_ps(1.0),
            three: _mm256_set1_ps(3.0),
        }
    }
}

impl Held {
    /// The places at two shares of the way.
    #[inline]
    #[target_feature(enable = "avx2,fma")]
    fn at(&self, t: __m256) -> __m256 {
        let [p0, p1, p2, p3] = self.points;
        let place;
        unsafe {
            if self.order == 4 {
                asm!(
                    "vsubps {a}, {one}, {t}",
                    "vmulps {d}, {a}, {p0}",
                    "vmulps {b}, {a}, {a}",
                    "vmulps {c}, {t}, {t}",
                    "vmulps {f}, {t}, {three}",
                    "vmulps {a}, {a}, {three}",
                    "vmulps {e}, {a}, {p2}",
                    "vfmadd132ps {f}, {d}, {p1}",
                    "vfmadd231ps {e}, {t}, {p3}",
                    "vmulps {a}, {b}, {f}",
                    "vfmadd231ps {a}, {c}, {e}",
                    t = in(ymm_reg) t,
                    one = in(ymm_reg) self.one,
                    three = in(ymm_reg) self.three,
                    p0 = in(ymm_reg) p0,
                    p1 = in(ymm_reg) p1,
                    p2 = in(ymm_reg) p2,
                    p3 = in(ymm_reg) p3,
                    a = out(ymm_reg) place,
                    b = out(ymm_reg) _,
                    c = out(ymm_reg) _,
                    d = out(ymm_reg) _,
                    e = out(ymm_reg) _,
                    f = out(ymm_reg) _,
                    options(pure, nomem, nostack, preserves_flags),
                );
            } else {
                asm!(
                    "vsubps {a}, {one}, {t}",
                    "vmulps {b}, {a}, {a}",
                    "vaddps {c}, {a}, {a}",
                    "vmulps {a}, {t}, {p2}",
                    "vmulps {b}, {b}, {p0}",
                    "vfmadd231ps {a}, {c}, {p1}",
                    "vfmadd213ps {a}, {t}, {b}",
                    t = in(ymm_reg) t,
                    one = in(ymm_reg) self.one,
                    p0 = in(ymm_reg) p0,
                    p1 = in(ymm_reg) p1,
                    p2 = in(ymm_reg) p2,
                    a = out(ymm_reg) place,
                    b = out(ymm_reg) _,
                    c = out(ymm_reg) _,
                    options(pure, nomem, nostack, preserves_flags),
                );
            }
        }
        place
    }
}

/// The lengths between two pairs of places, 0 for the shortest.
#[inline]
#[target_feature(enable = "avx2,fma")]
fn between(before: __m256, after: __m256) -> __m256 {
    let apart;
    unsafe {
        asm!(
            "vsubps {d}, {before}, {after}",
            "vmulps {d}, {d}, {d}",
            "vblendps {d}, {d}, {zero}, 0x88",
            "vhaddps {d}, {d}, {d}",
            "vhaddps {d}, {d}, {d}",
            "vrsqrtps {r}, {d}",
            "vmulps {m}, {r}, {r}",
            "vmulps {m}, {m}, {d}",
            "vfmsub213ps {m}, {half}, {half}",
            "vfmadd132ps {m}, {r}, {r}",
            "vmulps {m}, {m}, {d}",
            "vcmpleps {d}, {tiny}, {d}",
            "vandps {d}, {d}, {m}",
            before = in(ymm_reg) before,
            after = in(ymm_reg) after,
            zero = in(ymm_reg) _mm256_setzero_ps(),
            half = in(ymm_reg) _mm256_set1_ps(-0.5),
            tiny = in(ymm_reg) _mm256_set1_ps(TINY),
            d = out(ymm_reg) apart,
            r = out(ymm_reg) _,
            m = out(ymm_reg) _,
            options(pure, nomem, nostack, preserves_flags),
        );
    }
    apart
}

#[inline]
#[target_feature(enable = "avx2,fma")]
fn low(pair: __m256) -> __m128 {
    _mm256_castps256_ps128(pair)
}

#[inline]
#[target_feature(enable = "avx2,fma")]
fn high(pair: __m256) -> __m128 {
    _mm256_extractf128_ps::<1>(pair)
}

#[inline]
#[target_feature(enable = "avx2,fma")]
fn pair(first: __m128, second: __m128) -> __m256 {
    _mm256_set_m128(second, first)
}

#[inline]
#[target_feature(enable = "avx2,fma")]
fn plus(a: __m128, b: __m128) -> __m128 {
    let sum;
    unsafe {
        asm!(
            "vaddps {sum}, {a}, {b}",
            a = in(xmm_reg) a,
            b = in(xmm_reg) b,
            sum = out(xmm_reg) sum,
            options(pure, nomem, nostack, preserves_flags),
        );
    }
    sum
}

#[inline]
#[target_feature(enable = "avx2,fma")]
fn share(pieces: i32) -> __m128 {
    _mm_set1_ps(1.0 / pieces as f32)
}

#[target_feature(enable = "avx2,fma")]
unsafe fn along(
    curve: *const Curve,
    order: u8,
    out: *mut __m128,
    from: *const __m128,
    to: *const __m128,
) {
    unsafe {
        let held = hold(curve, order);
        let mut left = i32::from((*curve).pieces);
        let mut t = *from;
        let mut length = _mm_setzero_ps();
        if left != 0 {
            let step: __m128;
            asm!(
                "vsubps {d}, {t}, xmmword ptr [{to}]",
                "vrcpps {r}, {n}",
                "vfmsub231ps {one}, {r}, {n}",
                "vfmsub132ps {one}, {r}, {r}",
                "vmulps {d}, {one}, {d}",
                t = in(xmm_reg) t,
                to = in(reg) to,
                n = in(xmm_reg) _mm_set1_ps(left as f32),
                one = inout(xmm_reg) _mm_set1_ps(1.0) => _,
                r = out(xmm_reg) _,
                d = out(xmm_reg) step,
                options(readonly, nostack, preserves_flags),
            );
            let second = plus(t, step);
            let mut places = held.at(pair(t, second));
            t = second;
            length = plus(
                length,
                high(between(
                    _mm256_permute2f128_ps::<0x00>(places, places),
                    places,
                )),
            );
            left -= 1;
            while left > 0 {
                let first = plus(t, step);
                t = plus(first, step);
                let next = held.at(pair(first, t));
                let apart = between(_mm256_permute2f128_ps::<0x21>(places, next), next);
                length = plus(length, low(apart));
                if left > 1 {
                    length = plus(length, high(apart));
                }
                places = next;
                left -= 2;
            }
        }
        *out = length;
    }
}

#[target_feature(enable = "avx2,fma")]
unsafe fn reach(
    curve: *const Curve,
    order: u8,
    wanted: *const __m128,
    place: *mut __m128,
    t: *mut __m128,
) -> bool {
    unsafe {
        let pieces = i32::from((*curve).pieces);
        if pieces != 0 {
            let held = hold(curve, order);
            let wanted = *wanted;
            let step = share(pieces);
            let mut before = _mm256_broadcast_ps(&(*curve).points[0]);
            let mut start = _mm_setzero_ps();
            let mut length = _mm_setzero_ps();
            let mut left = pieces;
            while left > 0 {
                let first = plus(start, step);
                let second = plus(first, step);
                let places = held.at(pair(first, second));
                before = _mm256_permute2f128_ps::<0x21>(before, places);
                let apart = between(before, places);
                let total = plus(length, low(apart));
                if _mm_testz_ps(_mm_cmp_ps::<_CMP_NLE_US>(wanted, total), _mm_set1_ps(-0.0)) != 0 {
                    stop(
                        low(before),
                        low(places),
                        wanted,
                        length,
                        low(apart),
                        start,
                        step,
                        place,
                        t,
                    );
                    return true;
                }
                if left == 1 {
                    break;
                }
                let next = plus(total, high(apart));
                if _mm_testz_ps(_mm_cmp_ps::<_CMP_NLE_US>(wanted, next), _mm_set1_ps(-0.0)) != 0 {
                    stop(
                        high(before),
                        high(places),
                        wanted,
                        total,
                        high(apart),
                        first,
                        step,
                        place,
                        t,
                    );
                    return true;
                }
                before = places;
                start = second;
                length = next;
                left -= 2;
            }
        }
        *place = (&raw const (*curve).points)
            .cast::<__m128>()
            .add(usize::from(order) - 1)
            .read();
        if !t.is_null() {
            *t = _mm_set1_ps(1.0);
        }
        false
    }
}

/// The place where the wanted length is reached, between two.
#[inline]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)] // what the title's loop has in registers there
unsafe fn stop(
    before: __m128,
    after: __m128,
    wanted: __m128,
    length: __m128,
    apart: __m128,
    start: __m128,
    step: __m128,
    place: *mut __m128,
    t: *mut __m128,
) {
    unsafe {
        let past: __m128;
        let spot: __m128;
        asm!(
            "vsubps {d}, {after}, {before}",
            "vsubps {past}, {wanted}, {length}",
            "vmulps {s}, {d}, {d}",
            "vblendps {s}, {s}, {zero}, 8",
            "vhaddps {s}, {s}, {s}",
            "vhaddps {s}, {s}, {s}",
            "vrsqrtps {r}, {s}",
            "vmulps {m}, {r}, {r}",
            "vmulps {m}, {m}, {s}",
            "vfmsub213ps {half}, {m}, {half}",
            "vfmadd132ps {half}, {r}, {r}",
            "vmulps {d}, {half}, {d}",
            "vcmpltps {s}, {short}, {s}",
            "vandps {d}, {s}, {d}",
            "vfmadd213ps {d}, {past}, {before}",
            before = in(xmm_reg) before,
            after = in(xmm_reg) after,
            wanted = in(xmm_reg) wanted,
            length = in(xmm_reg) length,
            zero = in(xmm_reg) _mm_setzero_ps(),
            short = in(xmm_reg) _mm_set1_ps(SHORT),
            half = inout(xmm_reg) _mm_set1_ps(-0.5) => _,
            d = out(xmm_reg) spot,
            past = out(xmm_reg) past,
            s = out(xmm_reg) _,
            r = out(xmm_reg) _,
            m = out(xmm_reg) _,
            options(pure, nomem, nostack, preserves_flags),
        );
        *place = spot;
        if t.is_null() {
            return;
        }
        let mut end = start;
        if _mm_testz_ps(
            _mm_cmp_ps::<_CMP_NEQ_UQ>(apart, _mm_setzero_ps()),
            _mm_set1_ps(-0.0),
        ) == 0
        {
            asm!(
                "vrcpps {r}, {apart}",
                "vfmsub213ps {apart}, {r}, {one}",
                "vfnmadd132ps {apart}, {r}, {r}",
                "vmulps {r}, {past}, {step}",
                "vfmadd213ps {r}, {apart}, {start}",
                "vmaxps {r}, {r}, {zero}",
                "vminps {r}, {r}, {one}",
                apart = inout(xmm_reg) apart => _,
                past = in(xmm_reg) past,
                step = in(xmm_reg) step,
                start = in(xmm_reg) start,
                zero = in(xmm_reg) _mm_setzero_ps(),
                one = in(xmm_reg) _mm_set1_ps(1.0),
                r = out(xmm_reg) end,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        *t = end;
    }
}

#[target_feature(enable = "avx2,fma")]
unsafe fn nearest(
    out: *mut __m128,
    curve: *const Curve,
    order: u8,
    pieces: i32,
    from: *const __m128,
    place: *mut __m128,
) {
    unsafe {
        let held = hold(curve, order);
        let zero = _mm_setzero_ps();
        let one = _mm_set1_ps(1.0);
        let mut found = zero;
        if pieces > 0 {
            let wanted = _mm256_broadcast_ps(&*from);
            let step = share(pieces);
            let back = _mm_xor_ps(step, _mm_set1_ps(-0.0));
            let mut before = held.at(_mm256_setzero_ps());
            let mut t = zero;
            let mut least = _mm_set1_ps(f32::MAX);
            let mut left = pieces;
            while left > 0 {
                let first = plus(t, step);
                t = plus(first, step);
                let places = held.at(pair(first, t));
                before = _mm256_permute2f128_ps::<0x21>(before, places);
                let (along, spot, apart): (__m256, __m256, __m256);
                asm!(
                    "vsubps {d}, {after}, {before}",
                    "vsubps {g}, {wanted}, {before}",
                    "vmulps {s}, {d}, {d}",
                    "vmulps {g}, {g}, {d}",
                    "vblendps {s}, {s}, {zero}, 0x88",
                    "vblendps {g}, {g}, {zero}, 0x88",
                    "vhaddps {s}, {s}, {s}",
                    "vhaddps {g}, {g}, {g}",
                    "vhaddps {s}, {s}, {s}",
                    "vhaddps {g}, {g}, {g}",
                    "vrcpps {r}, {s}",
                    "vmovaps {q}, {r}",
                    "vfmsub213ps {q}, {s}, {one}",
                    "vcmpltps {s}, {far}, {s}",
                    "vfnmadd132ps {q}, {r}, {r}",
                    "vmulps {g}, {q}, {g}",
                    "vmaxps {g}, {g}, {zero}",
                    "vminps {g}, {g}, {one}",
                    "vandps {g}, {s}, {g}",
                    "vfmadd213ps {d}, {g}, {before}",
                    "vsubps {s}, {d}, {wanted}",
                    "vmulps {s}, {s}, {s}",
                    "vblendps {s}, {s}, {zero}, 0x88",
                    "vhaddps {s}, {s}, {s}",
                    "vhaddps {s}, {s}, {s}",
                    after = in(ymm_reg) places,
                    before = in(ymm_reg) before,
                    wanted = in(ymm_reg) wanted,
                    zero = in(ymm_reg) _mm256_setzero_ps(),
                    one = in(ymm_reg) held.one,
                    far = in(ymm_reg) _mm256_set1_ps(APART),
                    d = out(ymm_reg) spot,
                    g = out(ymm_reg) along,
                    s = out(ymm_reg) apart,
                    r = out(ymm_reg) _,
                    q = out(ymm_reg) _,
                    options(pure, nomem, nostack, preserves_flags),
                );
                let mut check = |end: __m128, along: __m128, spot: __m128, apart: __m128| {
                    if _mm_movemask_ps(_mm_cmp_ps::<_CMP_NLE_US>(apart, least)) != 0 {
                        return;
                    }
                    least = apart;
                    asm!(
                        "vsubps {f}, {one}, {along}",
                        "vfmadd213ps {f}, {back}, {end}",
                        one = in(xmm_reg) one,
                        along = in(xmm_reg) along,
                        back = in(xmm_reg) back,
                        end = in(xmm_reg) end,
                        f = out(xmm_reg) found,
                        options(pure, nomem, nostack, preserves_flags),
                    );
                    if !place.is_null() {
                        *place = spot;
                    }
                };
                check(first, low(along), low(spot), low(apart));
                if left > 1 {
                    check(t, high(along), high(spot), high(apart));
                }
                before = places;
                left -= 2;
            }
        }
        let end;
        asm!(
            "vmaxps {f}, {f}, {zero}",
            "vminps {f}, {f}, {one}",
            zero = in(xmm_reg) zero,
            one = in(xmm_reg) one,
            f = inout(xmm_reg) found => end,
            options(pure, nomem, nostack, preserves_flags),
        );
        *out = end;
    }
}

fn known(order: u32) -> bool {
    matches!(order, 3 | 4)
}

unsafe extern "win64" fn along_hook(curve: *const Curve, out: *mut __m128, from: *const __m128, to: *const __m128) {
    unsafe {
        let order = (*curve).order;
        if known(u32::from(order)) && ITEM.on() {
            along(curve, order, out, from, to)
        } else {
            title::<Along>(&ALONG)(curve, out, from, to)
        }
    }
}

unsafe extern "win64" fn reach_hook(
    curve: *const Curve,
    wanted: *const __m128,
    place: *mut __m128,
    t: *mut __m128,
) -> bool {
    unsafe {
        let order = (*curve).order;
        if known(u32::from(order)) && ITEM.on() {
            reach(curve, order, wanted, place, t)
        } else {
            title::<Reach>(&REACH)(curve, wanted, place, t)
        }
    }
}

unsafe extern "win64" fn nearest_hook(
    out: *mut __m128,
    curve: *const Curve,
    order: u32,
    pieces: i32,
    from: *const __m128,
    place: *mut __m128,
) {
    unsafe {
        if known(order) && apart(curve, from, place) && ITEM.on() {
            nearest(out, curve, order as u8, pieces, from, place)
        } else {
            title::<Nearest>(&NEAREST)(out, curve, order, pieces, from, place)
        }
    }
}

/// Whether what is written to `place` on the way changes neither the point
/// nor the curve, which the title reads again after it.
fn apart(curve: *const Curve, from: *const __m128, place: *mut __m128) -> bool {
    let off = |start: usize, len: usize| place.addr() + 16 <= start || start + len <= place.addr();
    place.is_null() || off(from.addr(), 16) && off(curve.addr(), size_of::<Curve>())
}

/// Places the three.
///
/// # Safety
/// `base` is where the original image is mapped, and nothing of it runs yet.
pub(super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    const CODE: [Code; 3] = [
        // With the two that work out a place, which the others call.
        Code(0x04e2_ce30, 0x04e2_d070, "5ef3e646113027b8ca7f34c26cbff1e9b5e1ad3cdb58d33d50b35dae75e844d6"),
        Code(0x051c_19d0, 0x051c_1c61, "2e9f12373931cdaf3d37c5bbf94e1a480ce7a00bcb47df8fad6ed82e8c0338de"),
        Code(0x051b_cd80, 0x051b_cff4, "c84128af8b092b8c2f9aca249d14a399a149e22bf6f817e1f65d873c1c36bbd1"),
    ];
    // push r15; push r14; push r13
    const ENTRY: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
    unsafe {
        same(base, &CODE)?;
        // push r14; push rsi; push rdi; push rbp; push rbx
        let entry = [0x41, 0x56, 0x56, 0x57, 0x55, 0x53];
        over(base, 0x04e2_ce30, &entry, along_hook as *const () as usize, &ALONG)?;
        over(base, 0x051c_19d0, &ENTRY, reach_hook as *const () as usize, &REACH)?;
        over(base, 0x051b_cd80, &ENTRY, nearest_hook as *const () as usize, &NEAREST)
    }
}

#[cfg(test)]
mod tests {
    use super::super::retail::{self, Random, time};
    use super::*;

    const AT: [usize; 3] = [0x04e2_ce30, 0x051c_19d0, 0x051b_cd80];

    fn bits(value: __m128) -> [u32; 4] {
        unsafe { std::mem::transmute(value) }
    }

    fn vector(bits: [u32; 4]) -> __m128 {
        unsafe { std::mem::transmute(bits) }
    }

    /// Runs `f` with MXCSR as given, and puts back what was there.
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

    /// A number as a route has it, or now and then one of the worst.
    fn number(random: &mut Random, worst: usize) -> u32 {
        const WORST: [u32; 14] = [
            0, 0x8000_0000, 0x7f80_0000, 0xff80_0000, 0x7fc0_0001, 0xffc1_2345, 0x7f80_0001, 1, 0x807f_ffff, 0x0080_0000,
            0x7f7f_ffff, 0xff7f_ffff, 0x1f80_0000, 0x5f80_0000,
        ];
        if random.below(1000) < worst {
            WORST[random.below(WORST.len())]
        } else {
            let far = [1.0, 1.0, 50.0, 4000.0][random.below(4)];
            ((random.next() as u32 as f32 / u32::MAX as f32 - 0.5) * far).to_bits()
        }
    }

    fn point(random: &mut Random, worst: usize) -> __m128 {
        vector(std::array::from_fn(|_| number(random, worst)))
    }

    fn curve(random: &mut Random, worst: usize, pieces: u8) -> Curve {
        let mut points: [__m128; 4] = std::array::from_fn(|_| point(random, worst));
        match random.below(8) {
            // Of no length, and with two points in one place.
            0 => points = [points[0]; 4],
            1 => points[1] = points[0],
            _ => {}
        }
        let order = [3, 4, 3, 4, 3, 4, 2, 0, 5][random.below(9)];
        // (0 would have the title read the point before the first.)
        let order = if order == 0 { 1 } else { order };
        Curve { points, length: 0.0, step: 0.0, order, pieces }
    }

    /// The same number in all four, as the title has lengths and shares.
    fn all(random: &mut Random, worst: usize, low: f32, high: f32) -> __m128 {
        if random.below(1000) < worst {
            return point(random, 300);
        }
        let share = random.next() as u32 as f32 / u32::MAX as f32;
        vector([(low + (high - low) * share).to_bits(); 4])
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn the_bits_are_the_titles() {
        let theirs = retail::title();
        let along_title: Along = unsafe { std::mem::transmute(theirs + AT[0]) };
        let reach_title: Reach = unsafe { std::mem::transmute(theirs + AT[1]) };
        let nearest_title: Nearest = unsafe { std::mem::transmute(theirs + AT[2]) };
        let mut random = Random(0x00c0_22e5);
        let (mut stopped, mut ended, mut unusual, mut found) = (0, 0, 0, 0);
        for round in 0..400_000 {
            let worst = [0, 0, 3, 40, 300, 300][random.below(6)];
            // Flushed to 0 or not, and every way to round.
            let control = [0x1f80, 0x9fc0, 0x1f80, 0x9fc0, 0x3f80, 0x5fc0, 0x7f80, 0x9f80][random.below(8)];
            let pieces = [0, 1, 2, 3, 4, 5, 7, 8, 10, 16, 31, 255][random.below(12)];
            let c = curve(&mut random, worst, pieces);
            let what = |name: &str| {
                let points = c.points.map(bits);
                format!("{name}, case {round}: order {}, {pieces} pieces, {control:#x}, {points:x?}", c.order)
            };
            let junk = vector([0xdead_beef; 4]);

            let (from, to) = (all(&mut random, worst, 0.0, 1.0), all(&mut random, worst, 0.0, 1.0));
            let [title, ours] = [false, true].map(|ours| {
                let mut out = junk;
                with(control, || unsafe {
                    if ours && known(c.order.into()) {
                        along(&c, c.order, &mut out, &from, &to)
                    } else {
                        along_title(&c, &mut out, &from, &to)
                    }
                });
                bits(out)
            });
            assert_eq!(title, ours, "{}", what("along"));
            unusual += usize::from(title.iter().any(|&b| !f32::from_bits(b).is_finite()));

            let whole = f32::from_bits(title[0]);
            let wanted = all(&mut random, worst, -0.1, if whole.is_finite() { whole.max(0.1) * 2.5 } else { 10.0 });
            let no_t = random.below(3) == 0;
            let [title, ours] = [false, true].map(|ours| {
                let (mut place, mut t) = (junk, junk);
                let at_t: *mut __m128 = if no_t { std::ptr::null_mut() } else { &mut t };
                let stops = with(control, || unsafe {
                    if ours && known(c.order.into()) {
                        reach(&c, c.order, &wanted, &mut place, at_t)
                    } else {
                        reach_title(&c, &wanted, &mut place, at_t)
                    }
                });
                (stops, bits(place), bits(t))
            });
            assert_eq!(title, ours, "{}", what("reach"));
            if title.0 { stopped += 1 } else { ended += 1 }

            let from = point(&mut random, worst);
            let count = [i32::from(pieces), i32::from(pieces), i32::from(pieces), -1][random.below(4)];
            let no_place = random.below(3) == 0;
            let [title, ours] = [false, true].map(|ours| {
                let (mut out, mut place) = (junk, junk);
                let at_place: *mut __m128 = if no_place { std::ptr::null_mut() } else { &mut place };
                with(control, || unsafe {
                    if ours && known(c.order.into()) {
                        nearest(&mut out, &c, c.order, count, &from, at_place)
                    } else {
                        nearest_title(&mut out, &c, c.order.into(), count, &from, at_place)
                    }
                });
                (bits(out), bits(place))
            });
            assert_eq!(title, ours, "{}", what("nearest"));
            found += usize::from(title.1 != bits(junk));
        }
        println!("400000 curves by three functions: {stopped} reached, {ended} not, {unusual} without a length, {found} nearest places");
        assert!(stopped > 50_000 && ended > 50_000 && unusual > 5_000 && found > 100_000);
    }

    /// The hooks as placed: `place` over the point or the curve is the
    /// title's, and so are the curves of no known order.
    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn what_ours_does_not_do_goes_to_the_title() {
        let c = Curve { points: [_mm_setzero(); 4], length: 0.0, step: 0.0, order: 4, pieces: 8 };
        let other = _mm_setzero();
        let at = |p: *const Curve, by: isize| p.cast::<u8>().wrapping_offset(by).cast_mut().cast::<__m128>();
        assert!(apart(&c, &other, std::ptr::null_mut()));
        assert!(!apart(&c, &other, (&raw const other).cast_mut()));
        for by in [-15, 0, 0x4f] {
            assert!(!apart(&c, std::ptr::null(), at(&c, by)), "{by}");
        }
        assert!(apart(&c, std::ptr::null(), at(&c, -16)) && apart(&c, std::ptr::null(), at(&c, 0x50)));
        assert!(!known(2) && !known(5) && !known(0x104));

        // Through the hooks, switched off here: the title's way comes back.
        let (image, theirs) = (retail::map(), retail::title());
        unsafe { install(image, 0) }.unwrap();
        let mut random = Random(5);
        for _ in 0..2000 {
            let c = curve(&mut random, 0, 9);
            let (from, to) = (all(&mut random, 0, 0.0, 1.0), all(&mut random, 0, 0.0, 1.0));
            let [a, b] = [theirs, image].map(|at| {
                let mut out = [_mm_setzero(); 5];
                unsafe {
                    std::mem::transmute::<usize, Along>(at + AT[0])(&c, &mut out[0], &from, &to);
                    let [_, place, t, end, spot] = &mut out;
                    let stops = std::mem::transmute::<usize, Reach>(at + AT[1])(&c, &to, place, t);
                    std::mem::transmute::<usize, Nearest>(at + AT[2])(end, &c, c.order.into(), 9, &from, spot);
                    (stops, out.map(bits))
                }
            });
            assert_eq!(a, b);
        }
    }

    fn _mm_setzero() -> __m128 {
        vector([0; 4])
    }

    #[test]
    #[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn times() {
        let theirs = retail::title();
        let along_title: Along = unsafe { std::mem::transmute(theirs + AT[0]) };
        let reach_title: Reach = unsafe { std::mem::transmute(theirs + AT[1]) };
        let nearest_title: Nearest = unsafe { std::mem::transmute(theirs + AT[2]) };
        let mut random = Random(99);
        for pieces in [1, 4, 10, 16] {
            let curves: Vec<Curve> = (0..64)
                .map(|i| Curve {
                    points: std::array::from_fn(|_| point(&mut random, 0)),
                    length: 0.0,
                    step: 0.0,
                    order: 3 + (i & 1) as u8,
                    pieces,
                })
                .collect();
            let (zero, one) = (vector([0; 4]), vector([1f32.to_bits(); 4]));
            let far: Vec<__m128> = curves
                .iter()
                .map(|c| {
                    let mut length = zero;
                    unsafe { along_title(c, &mut length, &zero, &one) };
                    vector([(f32::from_bits(bits(length)[0]) * 0.7).to_bits(); 4])
                })
                .collect();
            let from: Vec<__m128> = (0..64).map(|_| point(&mut random, 0)).collect();
            let mut out = [zero; 2];
            let mut each = |f: &mut dyn FnMut(usize, &mut [__m128; 2])| {
                time(|| (0..64).for_each(|i| f(std::hint::black_box(i), &mut out))) / 64.0
            };
            let title = [
                each(&mut |i, o| unsafe { along_title(&curves[i], &mut o[0], &zero, &one) }),
                each(&mut |i, o| unsafe {
                    let [place, t] = o;
                    reach_title(&curves[i], &far[i], place, t);
                }),
                each(&mut |i, o| unsafe {
                    let [end, spot] = o;
                    nearest_title(end, &curves[i], curves[i].order.into(), pieces.into(), &from[i], spot)
                }),
            ];
            let ours = [
                each(&mut |i, o| unsafe { along(&curves[i], curves[i].order, &mut o[0], &zero, &one) }),
                each(&mut |i, o| unsafe {
                    let [place, t] = o;
                    reach(&curves[i], curves[i].order, &far[i], place, t);
                }),
                each(&mut |i, o| unsafe {
                    let [end, spot] = o;
                    nearest(end, &curves[i], curves[i].order, pieces.into(), &from[i], spot)
                }),
            ];
            for (name, i) in [("along", 0), ("reach", 1), ("nearest", 2)] {
                println!("{name}, {pieces} pieces: title {:.1} ns, ours {:.1} ns", title[i], ours[i]);
            }
        }
    }
}
