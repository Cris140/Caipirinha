//! `parts`, `distant`, `textures` and `sound` in the original image: the
//! calls that were changed run with functions of the tests' own in place of
//! the title's, which do what matters of theirs and count.

use std::cell::Cell;
use std::sync::Mutex;

use caipi_hle::fast_simulation::set as choose;

use super::super::{advance, count, sound};
use super::*;

const STEP: f32 = 0.02;

extern "win64" fn nothing() {}

/// The radius of an entity, as a test put it there.
extern "win64" fn radius(entity: usize, centre: usize) -> f32 {
    assert!(centre.is_multiple_of(16));
    peek(entity, 0x1e0)
}

static KNOWN: [u32; 10] = [0; 10];
static NEEDED: [u32; 10] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 7];

/// What the title knows of who needs a vehicle: nothing of the first hundred,
/// that nobody does of the next, and somebody the others.
extern "win64" fn pinned(id: u32) -> usize {
    match id & 0x1_ffff {
        0..100 => 0,
        100..200 => KNOWN.as_ptr() as usize,
        _ => NEEDED.as_ptr() as usize,
    }
}

/// One frame's clocks, as the hook on the levels leaves them too.
fn tick(image: usize, frame: u32) {
    clocks(image, frame, STEP);
    advance(STEP);
}

struct Part {
    entity: Block,
    rate: Block,
    _director: Block,
    component: usize,
    metres: f32,
    level: u8,
    /// Frames since it was updated, the longest, how often, and the seconds.
    waits: Cell<(u32, u32, u32, f32)>,
}

impl Part {
    /// One frame more: whether it was updated in it, and for how many seconds.
    fn went(&self, runs: bool, seconds: f32) {
        let (waits, longest, updates, whole) = self.waits.get();
        let waits = waits + 1;
        self.waits.set(if runs { (0, longest.max(waits), updates + 1, whole + seconds) } else { (waits, longest, updates, whole) });
    }
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn vehicles_animations_and_objects_wait_in_full_alone() {
    let _alone = alone();
    let image = image();
    // Where the two functions called go on.
    instead(image, 0x010a_c500, nothing as *const () as usize);
    instead(image, 0x0111_3390, nothing as *const () as usize);
    instead(image, 0x04ed_a390, pinned as *const () as usize);
    let methods = Block::new(0x300);
    methods.put(0x218, radius as *const () as usize);
    let _marks = [Marks::new(image, VEHICLE), Marks::new(image, 5)];
    let sorts: Vec<(f32, u8)> =
        [10.0, 24.0, 26.0, 119.0, 121.0, 500.0].into_iter().flat_map(|m| [(m, 1), (m, 3)]).collect();
    // Three times: by what `pinned` says of them.
    let (_vehicles, places) = pool(image, 0x099a_ad80, 0x100, sorts.len() * 3);
    let parts: Vec<Part> = places
        .into_iter()
        .enumerate()
        .map(|(i, component)| {
            let (metres, level) = sorts[i % sorts.len()];
            let entity = entity(VEHICLE, (i / sorts.len() * 100 + i % sorts.len()) as u32, metres);
            let (rate, director) = (Block::new(0x200), Block::new(0x200));
            director.put(0x18, [0u8, 0x1e, 0x1e, 0x1e, 0x1e, 0x1e]);
            director.put(0xa0, rate.at());
            rate.put(0x114, level);
            rate.put(0x11a, 8u8);
            poke(component, 8, entity.at());
            poke(component, 0x30, director.at());
            Part { entity, rate, _director: director, component, metres, level, waits: Cell::default() }
        })
        .collect();
    // Objects: 0.2 m and 3 m in radius.
    let sorts: Vec<(f32, u8, f32)> =
        [10.0, 19.0, 40.0, 300.0].into_iter().flat_map(|m| [(m, 1, 0.2), (m, 3, 0.2), (m, 1, 3.0), (m, 1, 30.0)]).collect();
    let (_objects, places) = pool(image, 0x099a_af30, 0x200, sorts.len());
    let objects: Vec<(Part, f32)> = places
        .into_iter()
        .zip(&sorts)
        .enumerate()
        .map(|(i, (component, &(metres, level, radius)))| {
            let entity = entity(5, i as u32, metres);
            entity.put(0, methods.at());
            entity.put(0x1e0, radius);
            poke(component, 8, entity.at());
            poke(component, 0x30, entity.at());
            poke(component, 0x1d8, level);
            poke(component, 0x1da, 2u8);
            let nothing = Block::new(8);
            (Part { entity, rate: Block::new(0x200), _director: nothing, component, metres, level, waits: Cell::default() }, radius)
        })
        .collect();
    let mut frame = 100;
    let mut run = |frames: u32| {
        for part in parts.iter().chain(objects.iter().map(|o| &o.0)) {
            part.waits.set((0, 0, 0, 0.0));
        }
        for _ in 0..frames {
            frame += 1;
            tick(image, frame);
            // What the title has chosen: all of them, and what they waited.
            for part in &parts {
                part.rate.put(0x116, 0u8);
                part.rate.put(0x10c, part.waits.get().0 as f32 * STEP + STEP);
            }
            for (object, _) in &objects {
                poke(object.component, 0x1d9, 0u8);
                poke(object.component, 0x1d4, object.waits.get().0 as f32 * STEP + STEP);
            }
            // The title's two functions around the calls, as they are called.
            for rva in [0x003a_d8a0, 0x003a_d9a0] {
                // SAFETY: they take nothing, and call functions of ours.
                let whole: extern "win64" fn() -> u8 = unsafe { std::mem::transmute(image + rva) };
                assert_eq!(whole(), 1);
            }
            for part in &parts {
                part.went(part.rate.get::<u8>(0x116) == 0, part.rate.get(0x10c));
            }
            for (object, _) in &objects {
                object.went(peek::<u8>(object.component, 0x1d9) == 0, peek(object.component, 0x1d4));
            }
        }
    };
    let counted = || (count::OBJECTS.all(), count::VEHICLE_PARTS.all());
    let before = counted();
    for choice in [None, Some(1.0)] {
        choose(choice);
        run(40);
        for part in parts.iter().chain(objects.iter().map(|o| &o.0)) {
            assert_eq!(part.waits.get().2, 40, "{choice:?}: {} m", part.metres);
        }
    }
    assert_eq!(counted(), before);

    choose(Some(2.0));
    run(20);
    run(240);
    let whole = |part: &Part, about: &str| {
        let seconds = part.waits.get().3;
        assert!((seconds - 240.0 * STEP).abs() < 13.0 * STEP, "{about}: {seconds} s");
    };
    for (i, part) in parts.iter().enumerate() {
        let (_, longest, ..) = part.waits.get();
        let about = format!("vehicle {i}: {} m, level {}: {longest}", part.metres, part.level);
        let needed = i >= parts.len() / 3 * 2;
        // 50 frames a second: 30 times are every 2nd (1.67), 20 every 3rd (2.5
        // rounds to it), 8 every 6th.
        let wants = match (part.level, part.metres) {
            _ if needed => 1..=1,
            (1, ..=25.0) => 1..=1,
            (1, _) => 2..=2,
            (_, ..=120.0) => 2..=3,
            _ => 6..=6,
        };
        assert!(wants.contains(&longest), "{about}");
        whole(part, &about);
    }
    for (i, (object, radius)) in objects.iter().enumerate() {
        let (_, longest, ..) = object.waits.get();
        let about = format!("object {i}: {} m, {radius} m, level {}: {longest}", object.metres, object.level);
        let near = object.metres < 20.0;
        let wants = match (object.level, *radius) {
            (3, _) => 2..=3,
            _ if near => 1..=1,
            (_, 0.2) => 2..=4,
            // None of the views marks any: what is not large is faint.
            (_, 3.0) => 2..=4,
            _ => 1..=1,
        };
        assert!(wants.contains(&longest), "{about}");
        whole(object, &about);
    }
    // The title's own marks are left alone: updated in every frame, or not
    // now.
    for (mark, value) in [(0x119, 0x10u8), (0x119, 8), (0x11a, 0)] {
        let was: u8 = parts[11].rate.get(mark);
        parts[11].rate.put(mark, value);
        run(20);
        assert_eq!(parts[11].waits.get().2, 20);
        parts[11].rate.put(mark, was);
    }
    choose(None);
    run(10);
    assert!(parts.iter().chain(objects.iter().map(|o| &o.0)).all(|p| p.waits.get().2 == 10));
    assert!(parts.iter().all(|p| p.entity.get::<u8>(0x30) == VEHICLE));
}

static CALLS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

extern "win64" fn material(model: usize, entity: usize) {
    CALLS.lock().unwrap().push((model, entity));
}

extern "win64" fn posed(part: usize) {
    CALLS.lock().unwrap().push((part, 0));
}

/// The title's own loop, and ours, over the same lists of what is seen.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn near_models_get_their_materials_as_the_title_does_and_far_ones_in_turns() {
    let _alone = alone();
    let image = image();
    instead(image, 0x04e6_6e10, material as *const () as usize);
    let mut random = crate::title_tasks::retail::Random(11);
    const MANY: usize = 700;
    let entities: Vec<Block> = (0..MANY)
        .map(|i| {
            // Up to 350 m away, in the order they are in.
            let entity = entity(5, i as u32, i as f32 * 0.5);
            entity.put(0x28, if i % 11 == 0 { 0 } else { 0x7000_0000usize + i * 0x100 });
            entity.put(0x33, u8::from(i % 5 != 0));
            entity
        })
        .collect();
    let list = Block::new(MANY * 32 + 32);
    let fill = |random: &mut crate::title_tasks::retail::Random, near: bool| {
        for (i, entity) in entities.iter().enumerate() {
            let at = i * 32;
            let metres = if near { random.below(60) as f32 } else { i as f32 * 0.5 };
            if near {
                move_to(entity, metres);
            }
            let odd = near && random.below(9) == 0;
            list.put(at, if odd && i % 2 == 0 { 0 } else { entity.at() });
            list.put(at + 8, metres);
            list.put(at + 0xc, u32::from(!(odd && i % 2 == 1)) | (random.next() as u32) << 1);
            list.put(at + 0x10, if near { random.next() } else { !0 });
            list.put(at + 0x18, if near { random.next() } else { 1u64 << 48 });
        }
    };
    let views = [0x08fd_c4e0, 0x08fd_c4e8, 0x098e_6410, 0x098e_6418, 0x098e_6420, 0x098e_6428];
    let span = Block::new(16);
    span.put(0, list.at());
    let run = |choice| {
        choose(choice);
        CALLS.lock().unwrap().clear();
        // SAFETY: the title's call, over a list made here.
        unsafe { call(image, 0x03d7_7295, [span.at(), 0, 0, 0]) };
        std::mem::take(&mut *CALLS.lock().unwrap())
    };
    let mut ran = 0;
    for case in 0..3000u32 {
        tick(image, case);
        span.put(8, [0, 1, 63, 64, 65, 128, 1 + random.below(MANY - 1)][random.below(7)] as u32);
        for view in views {
            set(image, view, if random.below(4) == 0 { random.next() & random.next() } else { 0u64 });
        }
        fill(&mut random, true);
        let title = run(None);
        assert!(run(Some(1.0)) == title);
        assert!(run(Some(2.0)) == title, "case {case}");
        ran += title.len();
    }
    assert!(ran > 100_000, "{ran}");
    // Far ones: each in its turns, from the first time on.
    span.put(8, MANY as u32);
    set(image, views[0], !0u64);
    fill(&mut random, false);
    let (mut last, mut longest, mut runs) = (vec![0; MANY], vec![0; MANY], vec![0; MANY]);
    for (i, entity) in entities.iter().enumerate() {
        move_to(entity, i as f32 * 0.5);
    }
    for frame in 0..600u32 {
        tick(image, 4000 + frame);
        for (_, entity) in run(Some(2.0)) {
            let i = entities.iter().position(|e| e.at() == entity).unwrap();
            longest[i] = longest[i].max(frame - last[i]);
            last[i] = frame;
            runs[i] += 1;
        }
    }
    let mut sharing = 0;
    for i in (0..MANY).filter(|i| i % 11 != 0) {
        let period = [1, 2, 3][usize::from(i > 120) + usize::from(i > 240)];
        assert!(longest[i] <= period, "{i}: {}", longest[i]);
        // Two in one place of the table are done in every frame.
        sharing += usize::from(period > 1 && runs[i] == 600);
    }
    assert!(sharing < 20, "{sharing}");
    assert!((0..MANY).filter(|i| i % 11 == 0).all(|i| runs[i] == 0));

    // The poses, one call each.
    instead(image, 0x04ec_8c90, posed as *const () as usize);
    let parts: Vec<(Block, u32)> = [(30.0, 1), (59.0, 1), (61.0, 2), (119.0, 2), (121.0, 3), (400.0, 3)]
        .into_iter()
        .map(|(metres, period)| {
            let part = Block::new(0x80);
            let entity = entity(VEHICLE, 1, metres);
            part.put(8, entity.at() | 3);
            part.put(0x10, entity.at());
            std::mem::forget(entity);
            (part, period)
        })
        .collect();
    for (choice, waits) in [(None, false), (Some(1.0), false), (Some(2.0), true)] {
        choose(choice);
        for (part, period) in &parts {
            let mut runs = 0;
            for frame in 0..60 {
                tick(image, 9000 + frame);
                CALLS.lock().unwrap().clear();
                // SAFETY: the title's call, of a function of ours.
                unsafe { call(image, 0x04ec_8c0c, [part.at(), 0, 0, 0]) };
                runs += CALLS.lock().unwrap().len() as u32;
            }
            let wants = if waits { 60 / period } else { 60 };
            assert!((wants..=wants + 1).contains(&runs), "{choice:?} {period}: {runs}");
        }
    }
}

static ASKS: AtomicU32 = AtomicU32::new(0);
static YES: AtomicU32 = AtomicU32::new(0);

/// Marks the item as the title's question does, by whose it is and by what it
/// came with, and says no but where a test wants a yes. Of some it says no
/// before it looks.
extern "win64" fn asked(item: usize, _view: usize) -> u8 {
    ASKS.fetch_add(1, Relaxed);
    let id: u32 = peek(item, 0x70);
    if id % 7 == 3 {
        return 0;
    }
    poke(item, 0x7b, 0u8);
    if id % 7 == 4 {
        return 0;
    }
    let came: u8 = peek(item, 0x79);
    poke(item, 0x79, [(id * 3) as u8, (id >> 3) as u8 ^ came]);
    poke(item, 0x7c, (id * 5) as u8);
    u8::from(id & 0x1_ffff == YES.load(Relaxed))
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn texture_answers_are_the_titles_and_kept_for_nine_frames_at_most() {
    let _alone = alone();
    let image = image();
    const ITEMS: usize = 300;
    let (_entities, _) = pool(image, 0x0abb_e7c0 + 5 * 8, 0x200, ITEMS);
    YES.store(u32::MAX, Relaxed);
    let view = Block::new(0x1000);
    let items = [Block::new(ITEMS * 0x80), Block::new(ITEMS * 0x80)];
    let mut random = crate::title_tasks::retail::Random(3);
    let mut last = vec![0u32; ITEMS];
    instead(image, 0x0220_2280, asked as *const () as usize);
    let mut run = |choice, frame: u32, random: &mut crate::title_tasks::retail::Random| {
        choose(choice);
        tick(image, frame);
        let mut asks = 0;
        for i in 0..ITEMS {
            // The item is made anew in each frame, with some marks it may have.
            let came = [0, 0, 0, 0xff00_0000u32, 0x0100_0009, 0x0033_0000][random.below(6)];
            for of in &items {
                let at = i * 0x80;
                of.put(at + 0x1c, 0u32);
                of.put(at + 0x70, 5u32 << 17 | i as u32);
                of.put(at + 0x74, 60_000u16);
                of.put(at + 0x76, [1u8, 4, 9, 10, 12, 13, 2, 3][i % 8]);
                of.put(at + 0x77, 0u8);
                of.put(at + 0x79, came);
            }
            let before = ASKS.load(Relaxed);
            let item = items[0].at() + i * 0x80;
            // SAFETY: the title's call, of a function of ours.
            let gave = unsafe { call(image, 0x0220_2174, [item, view.at(), 0, 0]) } as u8 != 0;
            let ran = ASKS.load(Relaxed) != before;
            assert_eq!(gave, asked(items[1].at() + i * 0x80, 0) != 0, "{i}");
            assert!(items[0].get::<[u8; 0x80]>(i * 0x80) == items[1].get::<[u8; 0x80]>(i * 0x80), "{i}: other marks");
            if ran {
                last[i] = frame;
                asks += 1;
            } else {
                assert!(frame - last[i] <= 9, "{i}");
                assert!(choice == Some(2.0) && i % 8 < 6 && i as u32 != YES.load(Relaxed));
            }
        }
        asks
    };
    let before = count::TEXTURES.all();
    for frame in 1000..1040 {
        assert_eq!(run(None, frame, &mut random), ITEMS);
        assert_eq!(run(Some(1.0), frame, &mut random), ITEMS);
    }
    assert_eq!(count::TEXTURES.all(), before);
    let mut asks = 0;
    for frame in 2000..2200 {
        asks += run(Some(2.0), frame, &mut random);
    }
    assert!(asks < ITEMS * 200 * 8 / 10, "{asks} asked");
    // A yes is never kept: with a gap before, for the noes held to end.
    let may = (0..ITEMS as u32).step_by(8).filter(|i| !matches!((5 << 17 | i) % 7, 3 | 4));
    for (i, frame) in may.zip((2300..).step_by(20)) {
        YES.store(i, Relaxed);
        for frame in frame..frame + 10 {
            run(Some(2.0), frame, &mut random);
        }
    }
    // An entity that moves on for a while and comes back is asked anew.
    assert_eq!(run(Some(2.0), 3000, &mut random), ITEMS);
}

static STARTS: AtomicU32 = AtomicU32::new(0);
static SIGNALS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

extern "win64" fn started() {
    STARTS.fetch_add(1, Relaxed);
}

extern "win64" fn signalled<const S: usize>(pass: usize) {
    assert_eq!(pass, 0x1230);
    SIGNALS[S].fetch_add(1, Relaxed);
}

extern "win64" fn direct(whole: u32) {
    assert_eq!(whole, 1);
}

/// The title's: this frame's time, on both.
extern "win64" fn state(machine: usize) {
    for time in [8, 0xc] {
        poke(machine, time, peek::<f32>(machine, time) + STEP);
    }
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn the_sound_pass_reads_our_clock_which_loses_no_time() {
    let _alone = alone();
    let image = image();
    let reads = sound::aimed(image);
    assert_eq!(reads.len(), 77);
    assert!(reads.iter().all(|(field, aims)| field == aims), "{reads:x?}");
    instead(image, 0x0274_1fe0, started as *const () as usize);
    instead(image, 0x0242_fbf0, direct as *const () as usize);
    instead(image, 0x053e_bea0, state as *const () as usize);
    instead(image, 0x0054_7b00, signalled::<0> as *const () as usize);
    instead(image, 0x0274_2050, signalled::<1> as *const () as usize);
    instead(image, 0x0067_ec50, signalled::<2> as *const () as usize);
    let machine = Block::new(0x20);
    let mut frame = 100u32;
    // Frames, and what the pass saw of the time in those it ran in.
    let mut run = |choice, frames: u32, step: f32| {
        choose(choice);
        let before = STARTS.load(Relaxed);
        let signals = SIGNALS.each_ref().map(|s| s.load(Relaxed));
        let (mut seconds, mut milliseconds) = (0.0, 0);
        machine.put(8, [0.0f32; 2]);
        for _ in 0..frames {
            frame += 1;
            tick(image, frame);
            set(image, GAME_STEP, step);
            set(image, 0x0abb_ef50, (step * 1000.0) as u32);
            set(image, 0x0abb_ef54, 1.0 / step);
            set(image, 0x0a94_3794, STEP);
            let started = STARTS.load(Relaxed);
            // SAFETY: the title's calls, of functions of ours.
            unsafe {
                call(image, 0x021d_0444, [0; 4]);
                let ran = STARTS.load(Relaxed) != started;
                if ran {
                    let [step, _, rate, unpaused] = sound::times();
                    seconds += f32::from_bits(step);
                    milliseconds += sound::times()[1];
                    if choice != Some(2.0) {
                        // The very bits of the title's own.
                        let own = [GAME_STEP, 0x0abb_ef50, 0x0abb_ef54, 0x0a94_3794].map(|rva| peek::<u32>(image, rva));
                        assert_eq!(sound::times(), own);
                    } else if f32::from_bits(step) > 0.0 {
                        assert!((f32::from_bits(rate) * f32::from_bits(step) - 1.0).abs() < 1e-4);
                    }
                    assert!(f32::from_bits(unpaused) >= STEP);
                    call(image, 0x00b4_3ddc, [machine.at(), 0, 0, 0]);
                }
                for site in [0x0054_7aeb, 0x03d7_70eb, 0x0067_ec3b] {
                    call(image, site, [0x1230, 0, 0, 0]);
                }
            }
        }
        let runs = STARTS.load(Relaxed) - before;
        for (signal, before) in SIGNALS.iter().zip(signals) {
            assert_eq!(signal.load(Relaxed) - before, runs, "one of each for each run");
        }
        (runs, seconds, milliseconds, machine.get::<[f32; 2]>(8))
    };
    let before = count::SOUND.all();
    for choice in [None, Some(1.0)] {
        assert_eq!(run(choice, 50, STEP).0, 50);
    }
    assert_eq!(count::SOUND.all(), before);
    run(Some(2.0), 5, STEP);
    let (runs, seconds, milliseconds, machine) = run(Some(2.0), 200, STEP);
    assert_eq!(runs, 100, "every other frame, at 50 a second");
    let whole = 200.0 * STEP;
    assert!((seconds - whole).abs() <= STEP * 1.01, "{seconds}");
    assert!(milliseconds.abs_diff(4000) <= 20 || milliseconds.abs_diff(200 * 19) <= 20, "{milliseconds}");
    for time in machine {
        assert!((time - whole).abs() <= STEP * 2.01, "{time}");
    }
    // Paused, or the picture black: in every frame.
    assert_eq!(run(Some(2.0), 20, 0.0).0, 20);
    set(image, 0x0745_3ed0, 1u32);
    assert_eq!(run(Some(2.0), 20, STEP).0, 20);
    set(image, 0x0745_3ed0, 0u32);
    // Off again, in the middle of a wait: every frame, with nothing owed
    // after the first.
    run(Some(2.0), 7, STEP);
    choose(None);
    // SAFETY: as above.
    unsafe { call(image, 0x021d_0444, [0; 4]) };
    assert_eq!(run(None, 30, STEP).0, 30);
    // SAFETY: as above, of the other call.
    unsafe { call(image, 0x01d2_9081, [1, 0, 0, 0]) };
}
