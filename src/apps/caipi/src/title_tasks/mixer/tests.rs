//! Each function beside the title's own, on the same numbers, with the
//! processor's float mode as Windows starts a thread and as sound code sets
//! it (denormals taken and given as zero).

use super::super::retail::{self, Aligned, Random, time};
use super::*;

/// The title's function that calls `place` for each of some directions and
/// adds up the gains, by their weights.
const SPREAD: Code = Code(0x04da_0750, 0x04da_09c3, "80c12113684ece0a6c333f4c7c0fbd1e752bec8021ab8a819cc8e5b0a015e053");
type Spread = unsafe extern "win64" fn(
    u32,
    *const __m128,
    *const f32,
    u32,
    *const Speakers,
    *mut f32,
    *const u32,
    *const __m128,
);

#[repr(C)]
struct Speakers {
    _0: u64,
    /// Which output each speaker of each set is, three for a set.
    outputs: *const u16,
    _10: [u64; 2],
    layout: Layout,
}

const _: () = {
    assert!(std::mem::offset_of!(Speakers, outputs) == 8 && std::mem::offset_of!(Speakers, layout) == 0x20);
};

/// The title's functions, by their hashes.
fn theirs() -> (Clear, Place, Band) {
    let base = retail::title();
    // SAFETY: the functions of those types, by their hashes.
    unsafe {
        same(base, &[CLEAR, PLACE, BAND, ONE_OF_EIGHT]).unwrap();
        same(base, &NUMBERS).unwrap();
        (
            std::mem::transmute::<usize, Clear>(base + CLEAR.0),
            std::mem::transmute::<usize, Place>(base + PLACE.0),
            std::mem::transmute::<usize, Band>(base + BAND.0),
        )
    }
}

/// Every exception masked, to the nearest; then with denormals as zero.
const MODES: [u32; 2] = [0x1f80, 0x9fc0];

/// Runs `f` with the float mode `csr`.
#[inline(never)]
fn in_mode(csr: u32, f: &mut dyn FnMut()) {
    let mut was = 0u32;
    // SAFETY: the mode is put back; `f` does its floats behind a call the
    // compiler does not see through.
    unsafe {
        std::arch::asm!("stmxcsr [{}]", in(reg) &mut was);
        std::arch::asm!("ldmxcsr [{}]", in(reg) &csr);
    }
    std::hint::black_box(f)();
    // SAFETY: as above.
    unsafe { std::arch::asm!("ldmxcsr [{}]", in(reg) &was) };
}

/// A number's bits, all NaNs alike.
fn bits(f: f32) -> u32 {
    if f.is_nan() { 0x7fc0_0000 } else { f.to_bits() }
}

fn all_bits(of: &[f32]) -> Vec<u32> {
    of.iter().map(|&f| bits(f)).collect()
}

/// From -1 to 1.
fn small(random: &mut Random) -> f32 {
    (random.below(2_000_001) as f32 - 1e6) / 1e6
}

/// Now and then one of the odd ones.
fn wild(random: &mut Random, one_in: usize) -> f32 {
    if random.below(one_in) != 0 {
        return small(random);
    }
    match random.below(12) {
        0 => 0.0,
        1 => -0.0,
        2 => f32::INFINITY,
        3 => f32::NEG_INFINITY,
        4 => f32::NAN,
        5 => f32::MAX,
        6 => -f32::MAX,
        7 => f32::MIN_POSITIVE,
        8 => small(random) * 1e-38,
        9 => f32::from_bits(1 + random.below(0x7f_ffff) as u32),
        10 => small(random) * 1e38,
        _ => f32::from_bits(random.next() as u32),
    }
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn a_buffer_is_cleared_and_nothing_beside_it() {
    let (theirs, ..) = theirs();
    let mut random = Random(0x4d9f);
    for case in 0..2000 {
        let before = Aligned::new((0..SAMPLES + 64).map(|_| random.next() as u32));
        let run = |ours: bool| {
            let mut buffer = before.clone();
            let to = buffer[32..].as_mut_ptr().cast();
            // SAFETY: 256 floats of the buffer, from a 32-byte boundary.
            unsafe { if ours { clear(to) } else { theirs(to) } };
            buffer.to_vec()
        };
        let expected = run(false);
        assert!(expected[32..][..SAMPLES].iter().all(|&b| b == 0));
        assert_eq!(run(true), expected, "case {case}");
    }
}

/// Sets of speakers: around the listener as a rule, now and then rounded so
/// that gains come out equal, or odd.
fn sets(random: &mut Random, count: usize, odd: usize) -> Aligned<Set> {
    let rounded = random.below(3) == 0;
    Aligned::new((0..count).map(|_| {
        std::array::from_fn(|_| {
            std::array::from_fn(|_| {
                let f = wild(random, odd) * 1.5;
                if rounded { (f * 2.0).round() / 2.0 } else { f }
            })
        })
    }))
}

/// `count` triangles of speakers all around a listener or above him: each
/// set gives how much of its three speakers a direction is made of.
fn around(random: &mut Random, count: usize) -> Aligned<Set> {
    type V = [f64; 3];
    let half = |a: V, b: V| {
        let m = [0, 1, 2].map(|i| a[i] + b[i]);
        let len = m.iter().map(|f| f * f).sum::<f64>().sqrt();
        m.map(|f| f / len)
    };
    let cross = |a: V, b: V| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let mut faces: Vec<[V; 3]> = (0..8)
        .map(|k| [0, 1, 2].map(|i| std::array::from_fn(|j| if i == j { 1.0 - (k >> i & 1) as f64 * 2.0 } else { 0.0 })))
        .collect();
    // The upper half first.
    faces.sort_by_key(|f| f[1][1] < 0.0);
    while faces.len() < count {
        faces = faces
            .iter()
            .flat_map(|&[a, b, c]| {
                let (ab, bc, ca) = (half(a, b), half(b, c), half(c, a));
                [[a, ab, ca], [ab, b, bc], [ca, bc, c], [ab, bc, ca]]
            })
            .collect();
    }
    faces.truncate(count);
    // Not in the order they lie in.
    for i in (1..faces.len()).rev() {
        faces.swap(i, random.below(i + 1));
    }
    Aligned::new(faces.iter().map(|&[a, b, c]| {
        let volume: f64 = cross(a, b).iter().zip(c).map(|(x, y)| x * y).sum();
        [cross(b, c), cross(c, a), cross(a, b)].map(|r| {
            let [x, y, z] = r.map(|f| (f / volume) as f32);
            [x, y, z, 0.0]
        })
    }))
}

fn direction(random: &mut Random, odd: usize) -> [f32; 4] {
    match random.below(8) {
        0 => std::array::from_fn(|_| (small(random) * 2.0).round()),
        1 => [0.0, -0.0, 0.0, 0.0],
        _ => std::array::from_fn(|_| wild(random, odd)),
    }
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn the_set_and_its_gains_are_the_titles() {
    let (_, theirs, _) = theirs();
    let mut random = Random(0x4da0);
    let (mut within, mut beside, mut none, mut left) = (0, 0, 0, 0);
    for case in 0..100_000 {
        let odd = [1_000_000, 200, 12, 1][random.below(4)];
        let count = [random.below(MOST + 3), 1 + random.below(24)][random.below(2)];
        // As speakers stand, or any numbers.
        let mut sets = if random.below(3) == 0 { around(&mut random, count) } else { sets(&mut random, count, odd) };
        if random.below(30) == 0 {
            // No set, or few, can be taken.
            let odd = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY][random.below(3)];
            sets.iter_mut().filter(|_| random.below(40) != 0).for_each(|set| set[2][0] = odd);
        }
        let layout = Layout {
            _0: 7,
            count: if random.below(30) == 0 { -(random.below(3) as i32) } else { count as i32 },
            sets: sets.as_ptr(),
        };
        let to = Aligned::new([direction(&mut random, odd * 4)]);
        let mode = [0, 2, 0, 2, 0, 2, 1, 3, random.next() as u32][random.below(9)];
        let mut results = [(0, vec![]), (0, vec![])];
        let mut taken = true;
        for (ours, result) in [false, true].into_iter().zip(&mut results) {
            let mut gains = Aligned::new([[7f32; 4]; 3]);
            let at = gains[1..].as_mut_ptr().cast();
            let mut set = 0;
            in_mode(MODES[case % 2], &mut || {
                let to = to.as_ptr().cast();
                // SAFETY: the arrays above.
                set = unsafe {
                    if ours {
                        nearest(mode, to, &layout, at).unwrap_or_else(|| {
                            taken = false;
                            u32::MAX - 1
                        })
                    } else {
                        theirs(mode, to, &layout, at)
                    }
                };
            });
            *result = (set, all_bits(gains.as_flattened()));
        }
        let [expected, got] = results;
        let usual = mode & !2 == 0 && to[0].iter().all(|f| f.is_finite()) && (8..=64).contains(&layout.count);
        assert_eq!(taken, usual, "case {case}");
        if taken {
            assert_eq!(got, expected, "case {case}: mode {mode}, {count} sets, {:?}", to[0]);
            if expected.0 == u32::MAX {
                none += 1;
            } else if expected.1[4..7].iter().all(|&g| f32::from_bits(g) >= 0.0) {
                within += 1;
            } else {
                beside += 1;
            }
        } else {
            // Left as it was for the title's own.
            assert_eq!(got.1, all_bits(&[7.0; 12]), "case {case}");
            left += 1;
        }
    }
    println!("{within} within a set, {beside} beside all, {none} with no set, {left} left to the title");
    assert!(within > 5000 && beside > 5000 && none > 500 && left > 5000);
}

/// Gains over the direction, the layout or the sets are the title's own to
/// do, with nothing written.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn gains_over_what_is_read_are_left_to_the_title() {
    let mut random = Random(5);
    let mut sets = sets(&mut random, 12, 1_000_000);
    let first = sets.as_mut_ptr().cast::<__m128>();
    let mut layout = Aligned::new([Layout { _0: 0, count: 12, sets: sets.as_ptr() }]);
    let mut to = Aligned::new([[0.5f32, 0.25, -0.5, 0.0]]);
    let (layout, to) = (layout.as_mut_ptr(), to.as_mut_ptr().cast::<__m128>());
    let mut apart = Aligned::new([[7f32; 4]]);
    // SAFETY: the arrays above.
    let ours = |gains: *mut __m128| unsafe { nearest(0, to, layout, gains) };
    assert_eq!(ours(to), None);
    assert_eq!(ours(layout.cast()), None);
    for row in 0..36 {
        assert_eq!(ours(first.wrapping_add(row)), None);
    }
    assert!(ours(apart.as_mut_ptr().cast()).is_some());
}

/// Directions, their weights and what they are added to.
struct Sound {
    sets: Aligned<Set>,
    outputs: Vec<u16>,
    to: Aligned<[f32; 4]>,
    weights: Vec<f32>,
    out: Vec<f32>,
}

impl Sound {
    fn new(random: &mut Random, sets_: usize, count: usize, odd: usize) -> Sound {
        let ends = 1 + random.below(24);
        Sound {
            sets: if random.below(2) == 0 { around(random, sets_) } else { sets(random, sets_, odd) },
            outputs: (0..3 * sets_ + 3).map(|_| random.below(ends) as u16).collect(),
            to: Aligned::new((0..count).map(|_| direction(random, odd * 4))),
            weights: (0..count).map(|_| wild(random, odd)).collect(),
            out: (0..32).map(|_| wild(random, odd)).collect(),
        }
    }

    fn speakers(&self) -> Speakers {
        let layout = Layout { _0: 7, count: self.sets.len() as i32, sets: self.sets.as_ptr() };
        Speakers { _0: 0, outputs: self.outputs.as_ptr(), _10: [0; 2], layout }
    }
}

/// The coefficients of a filter: those a mixer has, or any.
fn filter(random: &mut Random) -> [f32; 5] {
    let any = |random: &mut Random, one_in| std::array::from_fn(|_| wild(random, one_in) * 2.0);
    match random.below(6) {
        0 => any(random, 1_000_000),
        1 => any(random, 6),
        _ => {
            // Low, high and band pass, a peak, from a frequency and a width.
            let w = std::f64::consts::TAU * (20.0 + random.below(20_000) as f64) / 48_000.0;
            let alpha = w.sin() / (2.0 * (0.1 + random.below(100) as f64 * 0.1));
            let (cos, a0) = (w.cos(), 1.0 + alpha);
            let [b0, b1, b2] = match random.below(4) {
                0 => [(1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0],
                1 => [(1.0 + cos) / 2.0, -1.0 - cos, (1.0 + cos) / 2.0],
                2 => [alpha, 0.0, -alpha],
                _ => [1.0 + alpha * 2.0, -2.0 * cos, 1.0 - alpha * 2.0],
            };
            [b0, b1, b2, -2.0 * cos, 1.0 - alpha].map(|f| (f / a0) as f32)
        }
    }
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn a_filter_goes_on_as_the_titles() {
    let (.., theirs) = theirs();
    let mut random = Random(0x4dcd);
    let (mut denormal, mut odd) = (0, 0);
    for case in 0..20_000 {
        let [b0, b1, b2, a1, a2] = filter(&mut random);
        let one_in = [1_000_000, 1_000_000, 300][random.below(3)];
        let scale = [1.0, 1.0, 32_768.0, 1e-30, 1e-38, 1e38][random.below(6)];
        let state: [f32; 4] = std::array::from_fn(|_| if random.below(3) == 0 { 0.0 } else { wild(&mut random, one_in) });
        // The state goes on from each buffer to the next: sound, then
        // silence, in which it dies away.
        let buffers: Vec<Aligned<f32>> = (0..4)
            .map(|k| {
                let quiet = k >= 1 && case % 4 == 0;
                Aligned::new((0..SAMPLES).map(|_| if quiet { 0.0 } else { wild(&mut random, one_in) * scale }))
            })
            .collect();
        let [expected, got] = [false, true].map(|ours| {
            let mut state = Aligned::new([state]);
            let mut all = Vec::new();
            for buffer in &buffers {
                let mut samples = buffer.clone();
                in_mode(MODES[case / 4 % 2], &mut || {
                    let (samples, state) = (samples.as_mut_ptr().cast(), state.as_mut_ptr().cast());
                    // SAFETY: the arrays above.
                    unsafe {
                        if ours {
                            band(samples, b0, b1, b2, a1, a2, state);
                        } else {
                            theirs(samples, b0, b1, b2, a1, a2, state);
                        }
                    }
                });
                all.extend_from_slice(&samples);
                all.extend_from_slice(&state[0]);
            }
            all
        });
        denormal += usize::from(expected.iter().any(|f| f.is_subnormal()));
        odd += usize::from(expected.iter().any(|f| !f.is_finite()));
        let (expected, got) = (all_bits(&expected), all_bits(&got));
        let differ = expected.iter().zip(&got).position(|(a, b)| a != b);
        assert_eq!(differ, None, "case {case}: {:?}", [b0, b1, b2, a1, a2]);
    }
    println!("{denormal} of 20000 with denormals, {odd} with infinities or NaN");
    assert!(denormal > 500 && odd > 500);
}

/// The functions called where the title calls them, in an image ours were
/// placed in: with the switch off, then on.
#[test]
#[ignore = "sets the process' switch: run it alone, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn what_was_placed_goes_by_the_switch() {
    let (clear, place, band) = theirs();
    // SAFETY: the title's function, by its hash.
    let spread = unsafe {
        same(retail::title(), &[SPREAD]).unwrap();
        std::mem::transmute::<usize, Spread>(retail::title() + SPREAD.0)
    };
    let plain = (clear, place, spread, band);
    let image = retail::map();
    // SAFETY: a copy of this test's own that nothing runs yet; then the
    // functions of those types, with our hooks before them.
    let placed = unsafe {
        install(image, 0).unwrap();
        (
            std::mem::transmute::<usize, Clear>(image + CLEAR.0),
            std::mem::transmute::<usize, Place>(image + PLACE.0),
            std::mem::transmute::<usize, Spread>(image + SPREAD.0),
            std::mem::transmute::<usize, Band>(image + BAND.0),
        )
    };
    let mut random = Random(0x5057);
    for on in [false, true] {
        if on {
            // SAFETY: no other test runs in this process.
            unsafe { std::env::set_var("CAIPI_TITLE_TASKS", "1") };
            caipi_gpu::pack::start();
        }
        assert_eq!(ITEM.on(), on);
        for case in 0..10_000 {
            let (sets, count) = (random.below(40), 1 + random.below(20));
            let sound = Sound::new(&mut random, sets, count, 30);
            let speakers = sound.speakers();
            let (to, weights) = (sound.to.as_ptr().cast(), sound.weights.as_ptr());
            let mode = [0, 2, 0, 2, 1, 3][random.below(6)];
            let [b0, b1, b2, a1, a2] = filter(&mut random);
            let before = Aligned::new((0..SAMPLES + 8).map(|_| small(&mut random)));
            let null = (std::ptr::null(), std::ptr::null());
            let run = |(clear, place, spread, band): (Clear, Place, Spread, Band)| {
                let (mut samples, mut gains, mut out) = (before.clone(), Aligned::new([[7f32; 4]]), sound.out.clone());
                let (state, sample) = (gains.as_mut_ptr().cast(), samples.as_mut_ptr());
                // SAFETY: the arrays above.
                unsafe {
                    let set = place(mode, to, &speakers.layout, state);
                    let mut all = all_bits(std::slice::from_raw_parts(state.cast(), 4));
                    spread(mode, to, weights, count as u32, &speakers, out.as_mut_ptr(), null.0, null.1);
                    band(sample.cast(), b0, b1, b2, a1, a2, state);
                    all.extend(all_bits(&samples));
                    all.extend(all_bits(&gains[0]));
                    clear(samples.as_mut_ptr());
                    all.extend(all_bits(&samples));
                    all.extend(all_bits(&out));
                    (set, all)
                }
            };
            assert_eq!(run(placed), run(plain), "on {on}, case {case}");
        }
    }
}

#[test]
#[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn times() {
    let theirs = theirs();
    let mut random = Random(3);
    let mix = |to: *mut f32, from: &[f32]| {
        // SAFETY: 256 samples each.
        let to = unsafe { std::slice::from_raw_parts_mut(to, SAMPLES) };
        to.iter_mut().zip(from).for_each(|(to, from)| *to += from * 0.5);
        std::hint::black_box(to);
    };
    let sound = vec![0.25f32; SAMPLES];
    // One buffer again and again, and one after another of more than the
    // second cache holds, then more than the third.
    for (many, what) in [(1, "one buffer"), (2048, "2 MiB of buffers"), (65_536, "64 MiB of buffers")] {
        let mut buffers = Aligned::new((0..many * SAMPLES).map(|_| 1f32));
        let all = buffers.as_mut_ptr();
        for mixed in [false, true] {
            let mut next = 0;
            let mut each = |f: &dyn Fn(*mut f32)| {
                time(|| {
                    // SAFETY: one of the buffers.
                    let to = unsafe { all.add(next * SAMPLES) };
                    next = (next + 1) % many;
                    f(to);
                    if mixed {
                        mix(to, &sound);
                    }
                })
            };
            // SAFETY: a buffer as above.
            let (a, b) = (each(&|to| unsafe { (theirs.0)(to) }), each(&|to| unsafe { clear(to) }));
            let mixed = if mixed { ", with a sound mixed in after" } else { "" };
            println!("clear, {what}{mixed}: title {a:.1} ns, ours {b:.1} ns");
        }
    }
    // More directions than the processor learns the branches of.
    const MANY: usize = 4096;
    let to = Aligned::new((0..MANY).map(|_| -> [f32; 4] { std::array::from_fn(|_| small(&mut random)) }));
    // 8 and 32 are all around, 16 and 64 all above: half of the directions
    // lie in none of those.
    for count in [2, 4, 8, 12, 16, 20, 32, 64] {
        let sets = around(&mut random, count);
        let layout = Layout { _0: 0, count: count as i32, sets: sets.as_ptr() };
        let mut gains = Aligned::new([[0f32; 4]]);
        let gains = gains.as_mut_ptr().cast();
        let each = |f: &dyn Fn(*const __m128)| time(|| to.iter().for_each(|to| f(to.as_ptr().cast()))) / MANY as f64;
        // SAFETY: the arrays above.
        let a = each(&|to| _ = std::hint::black_box(unsafe { (theirs.1)(0, to, &layout, gains) }));
        // As the hook does it: with too few sets the title's own, after ours.
        // SAFETY: as above.
        let ours = |to| unsafe { nearest(0, to, &layout, gains).unwrap_or_else(|| (theirs.1)(0, to, &layout, gains)) };
        let b = each(&|to| _ = std::hint::black_box(ours(to)));
        println!("place, {count} sets: title {a:.1} ns, ours {b:.1} ns");
    }
    let mut samples = Aligned::new((0..SAMPLES).map(|_| small(&mut random)));
    let mut state = Aligned::new([[0f32; 4]]);
    let (samples, state) = (samples.as_mut_ptr().cast(), state.as_mut_ptr().cast());
    // A filter that neither grows nor dies away to denormals: it lets all by
    // in size, and moves the phase.
    let [b0, b1, b2, a1, a2] = [0.5, -0.75, 1.0, -0.75, 0.5];
    // SAFETY: the arrays above.
    let a = time(|| unsafe { (theirs.2)(samples, b0, b1, b2, a1, a2, state) });
    // SAFETY: as above.
    let b = time(|| unsafe { band(samples, b0, b1, b2, a1, a2, state) });
    println!("band: title {a:.1} ns, ours {b:.1} ns");
}
