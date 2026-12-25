use std::sync::Mutex;

use super::super::retail::{self, Aligned, Frame, Land, Random, time};
use super::*;

const TITLE: u8 = 0;
const OURS: u8 = 1;
const EITHER_WAY: u8 = 2;
const UNSAID: u8 = 3;

/// One test at a time: they run different images, and `BASE` is one.
static ONE: Mutex<()> = Mutex::new(());

thread_local! {
    /// Which way the hooks go in a test, and what the next says.
    static WAY: Cell<u8> = const { Cell::new(UNSAID) };
    static TURNS: Cell<u64> = const { Cell::new(0x7717) };
    /// Whose image runs, what the animation's lookup gives, and whether it
    /// reads the same skeleton once itself.
    static GIVEN: Cell<(usize, *const u8, *const u8)> = const { Cell::new((0, ptr::null(), ptr::null())) };
    static CALLS: Cell<[usize; 3]> = const { Cell::new([0; 3]) };
}

pub(super) fn way() -> Option<bool> {
    match WAY.get() {
        TITLE => Some(false),
        OURS => Some(true),
        EITHER_WAY => {
            let mut random = Random(TURNS.get());
            let next = random.next();
            TURNS.set(random.0);
            Some(next >> 40 & 1 == 0)
        }
        _ => None,
    }
}

/// A share of a rotation, or of a row of positions, or one of the worst.
fn number(random: &mut Random, far: bool, worst: usize) -> u32 {
    const WORST: [u32; 12] = [
        0, 0x8000_0000, 0x7f80_0000, 0x7fc0_1234, 0xffc0_4321, 0xff80_0001, 1, 0x7f7f_ffff, 0x0080_0000, 0x1f80_0000,
        0x5f80_0000, u32::MAX,
    ];
    if random.below(worst) == 0 {
        return WORST[random.below(WORST.len())];
    }
    let far = if far { 3000.0 } else { 2.0 };
    ((random.next() as u32 as f32 / u32::MAX as f32 - 0.5) * far).to_bits()
}

/// Numbers for all an animation's tracks can reach.
fn animation(random: &mut Random, worst: usize) -> Aligned<u32> {
    Aligned::new((0..0x8000 + 4).map(|i| if random.below(9) == 0 { u32::MAX } else { number(random, i / 4 % 3 == 0, worst) }))
}

/// A skeleton as the title's code reads one, all in one stretch.
struct Body {
    land: Land,
    at: *mut u8,
    bones: usize,
    parts: usize,
}

/// What is odd about a skeleton.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Odd {
    Nothing,
    /// Parents behind their children.
    Order,
    /// Kept elsewhere than in the bones' order.
    Links,
    /// The parts have other than all bones.
    Count,
    /// The one above is not kept.
    Above,
}

impl Body {
    unsafe fn new(random: &mut Random, bones: usize, odd: Odd, share: usize, worst: usize) -> Body {
        let mut land = Land::new(0x4000 + bones * 0x180);
        let at: *mut u8 = land.room(0x1e0);
        unsafe {
            // A tree, in an order with the parents before their children.
            let mut parents: Vec<isize> = (0..bones)
                .map(|bone| match random.below(30) {
                    0 => -1,
                    // Near ones: long chains, as limbs are.
                    n if bone > 0 && n < 20 => bone as isize - 1 - random.below(bone.min(3)) as isize,
                    _ if bone > 0 => random.below(bone) as isize,
                    _ => -1,
                })
                .collect();
            if odd == Odd::Order {
                let mut to: Vec<usize> = (0..bones).collect();
                for i in 0..bones {
                    to.swap(i, random.below(bones));
                }
                let mut moved = vec![-1; bones];
                for (bone, &parent) in parents.iter().enumerate() {
                    moved[to[bone]] = if parent == -1 { -1 } else { to[parent as usize] as isize };
                }
                parents = moved;
            }
            let keep: Vec<bool> = (0..bones).map(|_| random.below(100) < share).collect();
            let kept = keep.iter().filter(|&&keep| keep).count();
            let shared = if random.below(3) == 0 { random.below(bones + 1) } else { bones.div_ceil(2) };

            let count = 12 * (2 * kept + 1);
            let locals: *mut u32 = land.room::<Bone>(2 * kept + 1).cast();
            let links: *mut i16 = land.room(2 * bones);
            assert_eq!(locals.add(count).cast(), links);
            for i in 0..count {
                locals.add(i).write(number(random, i % 12 / 4 == 1, worst));
            }
            let mut order: Vec<i16> = (0..kept as i16).collect();
            if odd == Odd::Links {
                for i in 0..kept {
                    order.swap(i, random.below(kept));
                }
            }
            let mut order = order.into_iter();
            for bone in 0..bones {
                links.add(bone).write(if keep[bone] { order.next().unwrap() } else { -1 });
                let mut above = parents[bone];
                while above != -1 && !keep[above as usize] && !(odd == Odd::Above && random.below(4) == 0) {
                    above = parents[above as usize];
                }
                links.add(bones + bone).write(above as i16);
            }

            let tables = [(0, shared), (shared, bones)].map(|(from, to)| {
                let table: *mut i16 = land.room(to - from);
                let matrices: *mut u32 = land.room(16 * (to - from));
                for bone in from..to {
                    table.add(bone - from).write(parents[bone] as i16);
                    for i in 0..16 {
                        matrices.add(16 * (bone - from) + i).write(number(random, i / 4 == 3, worst));
                    }
                }
                (table, matrices)
            });

            // The bones over a few parts, some of which have none.
            let parts = 1 + random.below(6);
            let mut left = if odd == Odd::Count { random.below(bones) } else { bones };
            for part in 0..parts {
                let here = match random.below(5) {
                    _ if part == parts - 1 => left,
                    0 => 0,
                    _ => random.below(left + 1),
                };
                left -= here;
                let part_at: *mut u8 = land.room(0x70);
                let rest: *mut u32 = land.room(here * REST / 4);
                for i in 0..here * REST / 4 {
                    rest.add(i).write(number(random, i % 20 / 4 == 1, worst));
                }
                part_at.add(0x28).cast::<*mut u32>().write(rest);
                part_at.add(0x6c).cast::<u16>().write(here as u16);
                at.add(0x18 + 8 * part).cast::<*mut u8>().write(part_at);
                if part == 0 {
                    part_at.add(0x30).cast::<*mut u32>().write(tables[0].1);
                    part_at.add(0x40).cast::<*mut i16>().write(tables[0].0);
                }
            }
            at.cast::<*mut u32>().write(locals);
            at.add(0x14).cast::<u32>().write(parts as u32);
            at.add(0x198).cast::<*mut i16>().write(tables[1].0);
            at.add(0x1a0).cast::<*mut u32>().write(tables[1].1);
            at.add(0x1d0).cast::<i32>().write(shared as i32);
            at.add(0x1d4).cast::<i32>().write(bones as i32);
            at.add(0x1d8).cast::<i32>().write(kept as i32);
            Body { land, at, bones, parts }
        }
    }

    fn any(random: &mut Random) -> (Body, Odd) {
        let odd = match random.below(12) {
            0 => Odd::Order,
            1 => Odd::Links,
            2 => Odd::Count,
            3 => Odd::Above,
            _ => Odd::Nothing,
        };
        let most = [4, 30, 90][random.below(3)];
        let bones = 1 + random.below(most);
        let share = [100, 85, 60, 25][random.below(4)];
        let worst = [30, 400, 100_000][random.below(3)];
        (unsafe { Body::new(random, bones, odd, share, worst) }, odd)
    }
}

/// Where a bone's position, rotation and scale are, and what is read of none.
fn tracks(random: &mut Random, bones: usize) -> Aligned<Tracks> {
    Aligned::new((0..bones).map(|_| {
        std::array::from_fn(|i| if i < 3 { (random.below(0x2000) as u16 * 4) | (random.next() as u16 & 0x8000) } else { random.next() as u16 })
    }))
}

const CONTROLS: [u32; 8] = [0x9fc0, 0x1f80, 0x9fc0, 0x5f80, 0x3f80, 0x7f80, 0xffc0, 0x9f80];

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

/// Runs `title` and `ours` on the same memory and compares all of it.
fn both(what: &str, body: &mut Body, title: impl FnOnce(), ours: impl FnOnce()) {
    let before = body.land.words();
    title();
    let theirs = body.land.words();
    body.land.put(&before);
    ours();
    let ours = body.land.words();
    if theirs != ours {
        let i = (0..theirs.len()).find(|&i| theirs[i] != ours[i]).unwrap();
        let at = body.land.ends().0 + 8 * i;
        let locals = unsafe { body.at.cast::<usize>().read() };
        panic!("{what}: locals+{:#x} is {:#x} the title's way, {:#x} ours", at.wrapping_sub(locals), theirs[i], ours[i]);
    }
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn the_bones_are_where_the_title_has_them() {
    let _one = ONE.lock().unwrap();
    let image = retail::title();
    BASE.store(image, Ordering::Relaxed);
    let pose: Pose = unsafe { std::mem::transmute(image + POSE) };
    let settle: Settle = unsafe { std::mem::transmute(image + SETTLE) };
    let mut random = Random(0x9053);
    let mut data = animation(&mut random, 400);
    let (mut bones, mut regular, mut odds) = (0, 0, 0);
    const CASES: usize = 40_000;
    for case in 0..CASES {
        if case % 500 == 0 {
            data = animation(&mut random, [30, 400, 100_000][case / 500 % 3]);
        }
        let (mut body, odd) = Body::any(&mut random);
        let tracks = tracks(&mut random, body.bones);
        let (at, data, tracks) = (body.at, data.as_ptr().cast::<u8>(), tracks.as_ptr());
        let control = CONTROLS[random.below(CONTROLS.len())];
        bones += body.bones;

        let what = format!("case {case}, {} bones in {} parts, {odd:?}, {control:#x}", body.bones, body.parts);
        let before = body.land.words();
        both(
            &format!("{what}, posed"),
            &mut body,
            || with(control, || unsafe { pose(at, data, tracks) }),
            || with(control, || unsafe { posed(at, data, tracks) }),
        );

        body.land.put(&before);
        let mut done = false;
        both(
            &format!("{what}, settled"),
            &mut body,
            || {
                with(control, || unsafe {
                    pose(at, data, tracks);
                    settle(at);
                });
            },
            || {
                with(control, || unsafe {
                    done = settled(at, data, tracks);
                    if !done {
                        pose(at, data, tracks);
                        settle(at);
                    }
                });
            },
        );
        assert!(done || odd != Odd::Nothing, "{what}: the one pass did not take it");
        regular += usize::from(done);
        odds += usize::from(!done);
        if !done {
            // It has touched nothing then.
            body.land.put(&before);
            assert!(!unsafe { settled(at, data, tracks) } && body.land.words() == before, "{what}");
        }
    }
    println!("{CASES} skeletons, {bones} bones: {regular} in one pass, {odds} in the title's two");
    assert!(regular > 25_000 && odds > 5_000);
}

/// As the title's lookup is called: with the animation, where to put what it
/// finds, the time and the skeleton.
unsafe extern "win64" fn find(_of: *mut u8, to: *mut *const u8, _time: usize, skeleton: *mut u8) {
    let (image, found, tree) = GIVEN.get();
    CALLS.set({
        let mut calls = CALLS.get();
        calls[0] += 1;
        calls
    });
    if !tree.is_null() {
        GIVEN.set((image, found, ptr::null()));
        unsafe { std::mem::transmute::<usize, Read>(image + READ)(tree.cast_mut(), skeleton, 0, 0) };
    }
    unsafe { to.write(found) };
}
unsafe extern "win64" fn done(_at: *mut *const u8) {
    CALLS.set({
        let mut calls = CALLS.get();
        calls[1] += 1;
        calls
    });
}
/// A part of a tree that is read the other way: a pose too, of one's own.
unsafe extern "win64" fn by_part(place: *const [usize; 2], _part: *mut u8, _given: usize, _more: usize) {
    CALLS.set({
        let mut calls = CALLS.get();
        calls[2] += 1;
        calls
    });
    let (image, found, _) = GIVEN.get();
    unsafe {
        let [tree, skeleton] = *place;
        let data = (tree as *const *const u8).read();
        std::mem::transmute::<usize, Pose>(image + POSE)(skeleton as *mut u8, data, found.add(0x20).cast());
    }
}

/// Every place the title calls these from, run from the call to behind it, in
/// an image with the hooks and one without; the switch turns in between.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn the_titles_calls_come_to_the_same() {
    let _one = ONE.lock().unwrap();
    let images = [retail::map(), retail::map()];
    unsafe { install(images[1], 0) }.unwrap();
    for image in images {
        let write = |at: usize, code: &[u8]| unsafe {
            ptr::copy_nonoverlapping(code.as_ptr(), (image + at) as *mut u8, code.len());
        };
        write(0x04e2_abb0, &jump(find as *const () as usize));
        write(0x04e2_aa90, &jump(done as *const () as usize));
        write(0x04a7_bd20, &jump(by_part as *const () as usize));
        POSES_ALONE.iter().for_each(|at| retail::stop(image + at + 5));
        READS.iter().for_each(|at| retail::stop(image + at + TO_SETTLE + 5));
    }
    let mut random = Random(0x5e771e);
    let data = animation(&mut random, 400);
    let mut tree = Aligned::new([0usize; 4]);
    let mut ran = [[0; 3]; 11];
    const CASES: usize = 60_000;
    for case in 0..CASES {
        let (mut body, _) = Body::any(&mut random);
        let nothing = random.below(200) == 0;
        if nothing {
            unsafe { body.at.add(0x14).cast::<u32>().write(0) };
        }
        let mut found = vec![[0u16; 6]; 3];
        found.extend(tracks(&mut random, body.bones).iter());
        // (The tracks lie 0x20 behind what is found.)
        let found = Aligned::new(found.concat().into_iter().skip(2));
        let site = random.below(11);
        let kind = random.below(8);
        // Read by its parts, for either reason; or once more on the way.
        let given = usize::from(kind == 0) * 0x77;
        tree.copy_from_slice(&[data.as_ptr() as usize, 1, usize::from(kind != 1), 0]);
        let again = if kind == 2 { tree.as_ptr().cast() } else { ptr::null() };
        let control = CONTROLS[random.below(CONTROLS.len())];
        let at = body.at;
        let run = |image: usize, way: u8| {
            WAY.set(way);
            GIVEN.set((image, found.as_ptr().cast(), again));
            CALLS.set([0; 3]);
            let mut frame = Frame::new();
            let (from, saved) = if let Some(&from) = POSES_ALONE.get(site) {
                frame.regs[2] = data.as_ptr() as u64;
                frame.regs[8] = found.as_ptr() as u64 + 0x20;
                frame.regs[1] = at as u64;
                (from, 3)
            } else {
                let from = READS[site - 3];
                // The register the settle's skeleton comes from.
                let code = unsafe { ((image + from + 5) as *const [u8; 3]).read() };
                let saved = usize::from(code[2] >> 3 & 7) + 8 * usize::from(code[0] == 0x4c);
                frame.regs[1] = tree.as_ptr() as u64;
                frame.regs[2] = at as u64;
                frame.regs[8] = given as u64;
                frame.regs[saved] = at as u64;
                (from, saved)
            };
            with(control, || unsafe { retail::run(image + from, &mut frame) });
            WAY.set(UNSAID);
            // Nothing is left behind for the next.
            assert!(WANTED.get().is_null() && SETTLED.get().is_null());
            let kept = [3, 5, 6, 7, 12, 13, 14, 15].map(|r| frame.regs[r]);
            (kept, saved, CALLS.get(), frame.stack)
        };
        let way = [OURS, OURS, EITHER_WAY, TITLE][random.below(4)];
        let mut seen = Vec::new();
        let what = format!("case {case}, place {site}, kind {kind}, way {way}, {} bones", body.bones);
        let seen_too = std::cell::RefCell::new(&mut seen);
        both(
            &what,
            &mut body,
            || seen_too.borrow_mut().push(run(images[0], TITLE)),
            || seen_too.borrow_mut().push(run(images[1], way)),
        );
        assert!(seen[0].0 == seen[1].0 && seen[0].1 == seen[1].1, "{what}: other registers");
        assert_eq!(seen[0].2, seen[1].2, "{what}: other calls");
        assert!(seen[0].3[4..] == seen[1].3[4..], "{what}: other stack");
        ran[site][match (site < 3, kind) {
            (true, _) => 0,
            (_, 0 | 1) => 1,
            _ => 2,
        }] += 1;
    }
    println!("{CASES} calls, by place [alone, by parts, whole]: {ran:?}");
    assert!(ran[..3].iter().all(|n| n[0] > 4000) && ran[3..].iter().all(|n| n[1] > 1000 && n[2] > 3000));
}

#[test]
#[ignore = "a comparison of times, with the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn times() {
    let _one = ONE.lock().unwrap();
    let image = retail::title();
    BASE.store(image, Ordering::Relaxed);
    let pose: Pose = unsafe { std::mem::transmute(image + POSE) };
    let settle: Settle = unsafe { std::mem::transmute(image + SETTLE) };
    let mut random = Random(0x71e5);
    let data = animation(&mut random, 100_000_000);
    let data = data.as_ptr().cast::<u8>();
    for (bones, share, many) in [(20, 100, 1), (60, 100, 1), (60, 60, 1), (60, 100, 200), (60, 60, 200), (120, 80, 1)] {
        let bodies: Vec<(Body, Aligned<Tracks>)> = (0..many)
            .map(|_| (unsafe { Body::new(&mut random, bones, Odd::Nothing, share, 100_000_000) }, tracks(&mut random, bones)))
            .collect();
        let each = |f: &dyn Fn(*mut u8, *const Tracks)| {
            time(|| bodies.iter().for_each(|(body, tracks)| f(body.at, tracks.as_ptr()))) / f64::from(many)
        };
        let alone = [each(&|at, tracks| unsafe { pose(at, data, tracks) }), each(&|at, tracks| unsafe { posed(at, data, tracks) })];
        let pair = [
            each(&|at, tracks| unsafe {
                pose(at, data, tracks);
                settle(at);
            }),
            each(&|at, tracks| unsafe { assert!(settled(at, data, tracks)) }),
        ];
        println!(
            "{bones} bones, {share} in 100 kept, {many} skeletons: posed title {:.0} ns, ours {:.0} ns; settled title {:.0} ns, ours {:.0} ns",
            alone[0], alone[1], pair[0], pair[1],
        );
    }
}
