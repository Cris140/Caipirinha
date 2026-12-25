//! `effects`, `vehicles` and `drivers` in the original image: the title's own
//! pass over the drivers runs over vehicles made up here, and every job is
//! called at its entry, where the hook is; behind it stands a function that
//! counts instead of the job's own code.

use caipi_hle::fast_simulation::set as choose;

use super::super::vehicles::{BARE, DETAIL, DRIVERS, KINDS, MIND, OUTLINE, POSE, POINTS, POINTS_AT, Tick, hooks};
use super::super::{advance, count};
use super::*;

const STEP: f32 = 0.02;
const VEHICLES: usize = 256;

/// How often each job of each vehicle ran, the frame it last did, the longest
/// it did not, and the seconds the minds were told of.
struct Done {
    runs: u32,
    last: u32,
    longest: u32,
    seconds: f32,
}

static DONE: std::sync::Mutex<Vec<Done>> = std::sync::Mutex::new(Vec::new());
static AT: AtomicU32 = AtomicU32::new(0);

fn forget() {
    let mut done = DONE.lock().unwrap();
    done.clear();
    let last = AT.load(Relaxed);
    done.extend((0..KINDS * VEHICLES).map(|_| Done { runs: 0, last, longest: 0, seconds: 0.0 }));
}

/// Of the job `kind` of `vehicle`: how often it ran, and the longest wait.
fn done(vehicle: usize, kind: usize) -> (u32, u32) {
    let done = DONE.lock().unwrap();
    let of = &done[vehicle * KINDS + kind];
    (of.runs, of.longest)
}

fn did(kind: usize, component: usize, step: f32) -> usize {
    let entity = peek::<usize>(component, 8) & !15;
    let vehicle = peek::<u32>(entity, 0x9c) as usize & 0x1_ffff;
    let mut done = DONE.lock().unwrap();
    let of = &mut done[vehicle * KINDS + kind];
    let now = AT.load(Relaxed);
    *of = Done { runs: of.runs + 1, last: now, longest: of.longest.max(now - of.last), seconds: of.seconds + step };
    0x77
}

/// Which job stands behind the hook is told by the register the code put
/// there loads: the jobs take two arguments at most.
extern "win64" fn job(component: usize, step: f32, kind: usize) -> usize {
    did(kind, component, step)
}

extern "win64" fn nothing() {}

/// Nothing plays on any vehicle.
extern "win64" fn plays_none(_entity: usize, _director: usize) -> u8 {
    0
}

static STIRRED: [u64; 5] = [0, 0, 0, 0, 1];
static RESTS: [u64; 5] = [0; 5];

extern "win64" fn skeleton(entity: usize) -> usize {
    (if peek::<u8>(entity, 0x1f0) != 0 { &STIRRED } else { &RESTS }).as_ptr() as usize
}

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    /// It drives.
    Drives,
    /// Parked, and nothing moves it.
    Parked,
    /// The same, but the title wants it updated in every frame.
    Forced,
    /// Nobody was ever in it.
    Bare,
    /// Parked, but something moves its skeleton.
    Stirred,
}
use Sort::*;

struct Vehicle {
    entity: Block,
    component: usize,
    metres: f32,
    views: u32,
    sort: Sort,
}

struct Street {
    image: usize,
    vehicles: Vec<Vehicle>,
    player: Block,
    marks: Marks,
    _methods: Block,
    _pools: [Components; 2],
    frame: std::cell::Cell<u32>,
}

impl Street {
    fn new(image: usize, vehicles: &[(f32, u32, Sort)]) -> Street {
        let bare = vehicles.iter().filter(|v| v.2 == Bare).count();
        let (drivers, driven) = pool(image, DRIVERS, 0x500, vehicles.len() - bare);
        let (bares, empty) = pool(image, BARE, 0x500, bare);
        let methods = Block::new(0x300);
        methods.put(0x98, skeleton as *const () as usize);
        let marks = Marks::new(image, VEHICLE);
        let (mut driven, mut empty) = (driven.into_iter(), empty.into_iter());
        let vehicles = vehicles
            .iter()
            .enumerate()
            .map(|(i, &(metres, views, sort))| {
                let entity = entity(VEHICLE, i as u32, metres);
                entity.put(0, methods.at());
                entity.put(0x1f0, u8::from(sort == Stirred));
                marks.put(i as u32, views);
                let component = if sort == Bare { empty.next() } else { driven.next() }.unwrap();
                // The low bits are flags of the title's.
                poke(component, 8, entity.at() | 5);
                if sort != Bare {
                    poke(component, 0x10, if sort == Forced { 8u32 } else { 0 });
                    poke(component, 0x14, if sort == Drives { 0u32 } else { 0x10 });
                    poke(component, 0x28, if sort == Drives { 4u32 } else { 0x10 });
                    poke(component, 0x4c, 2.5f32);
                    poke(component, 0x64, if sort == Drives { 12.0f32 } else { 0.0 });
                }
                Vehicle { entity, component, metres, views, sort }
            })
            .collect();
        let player = entity(PED, 0, 0.0);
        set(image, PLAYER, player.at());
        AT.store(5000, Relaxed);
        let street =
            Street { image, vehicles, player, marks, _methods: methods, _pools: [drivers, bares], frame: 5000.into() };
        forget();
        street
    }

    /// The title's own pass over the drivers.
    fn pass(&self) {
        let frame = self.frame.get() + 1;
        self.frame.set(frame);
        AT.store(frame, Relaxed);
        let camera: [f32; 3] = global_of(self.image, VIEW + 0x70);
        let sector: [i16; 2] = global_of(self.image, VIEW + 0x7c);
        clocks(self.image, frame, STEP);
        set(self.image, VIEW + 0x70, camera);
        set(self.image, VIEW + 0x7c, sector);
        // As the hook on the levels does in each frame.
        advance(STEP);
        // SAFETY: the title's own code, over the pools made above.
        unsafe { call(self.image, 0x02e2_7be4, [0; 4]) };
    }

    /// All jobs of every vehicle, in the order of their kinds.
    fn jobs(&self) {
        let jobs = hooks().map(|hook| self.image + hook.code.0);
        for vehicle in &self.vehicles {
            // Where it drives it is never at one place.
            if vehicle.sort == Drives {
                vehicle.entity.put(0x78, self.frame.get() as f32 * 0.001);
            }
            for (kind, job) in jobs.into_iter().enumerate() {
                // SAFETY: the hooks at the jobs' entries, over a component.
                let gave = unsafe {
                    if kind == MIND {
                        std::mem::transmute::<usize, extern "win64" fn(usize, f32) -> usize>(job)(vehicle.component, STEP)
                    } else {
                        std::mem::transmute::<usize, Tick>(job)(vehicle.component as *mut u8)
                    }
                };
                assert!(gave == 1 || gave == 0x77);
            }
        }
    }

    fn frame(&self) {
        self.pass();
        self.jobs();
    }

    fn frames(&self, count: u32) {
        for _ in 0..count {
            self.frame();
        }
    }
}

fn global_of<T: Copy>(image: usize, rva: usize) -> T {
    peek(image, rva)
}

/// Puts [`job`] behind the hook of each job, and stubs what the pass calls.
fn stand_in(image: usize) {
    instead(image, 0x054e_7c90, nothing as *const () as usize);
    instead(image, 0x04da_4ae0, plays_none as *const () as usize);
    for (kind, hook) in hooks().iter().enumerate() {
        // What the displaced instructions took of the stack.
        let taken = |code: &[u8]| -> usize {
            let mut at = 0;
            let mut taken = 0;
            while at < code.len() {
                match code[at..] {
                    [0x41, 0x54..=0x57, ..] => (at, taken) = (at + 2, taken + 8),
                    [0x50..=0x57, ..] => (at, taken) = (at + 1, taken + 8),
                    [0x48, 0x83, 0xec, room, ..] => (at, taken) = (at + 4, taken + usize::from(room)),
                    // mov eax, imm32; mov rax, [rcx + 8]; and rax, -16
                    [0xb8, ..] => at += 5,
                    [0x48, 0x8b, 0x41, 0x08, ..] | [0x48, 0x83, 0xe0, 0xf0, ..] => at += 4,
                    _ => panic!("{code:x?}"),
                }
            }
            taken
        };
        // add rsp, taken; mov r8d, kind; jmp job
        let mut code = vec![0x48, 0x81, 0xc4];
        code.extend((taken(hook.displaced) as u32).to_le_bytes());
        code.extend([0x41, 0xb8]);
        code.extend((kind as u32).to_le_bytes());
        code.extend(jump(job as *const () as usize));
        let at = hook.code.0 + hook.displaced.len();
        assert!(at + code.len() <= hook.code.1);
        for (i, byte) in code.into_iter().enumerate() {
            set(image, at + i, byte);
        }
    }
}

/// Vehicles of every sort for the jobs, which need no more of the title's
/// pass over the drivers than that it is called.
fn street(image: usize) -> Street {
    instead(image, 0x0103_2b10, nothing as *const () as usize);
    let mut all = Vec::new();
    for sort in [Drives, Parked, Forced, Bare, Stirred] {
        for (metres, views) in [(10.0, 1), (100.0, 1), (100.0, 8), (30.0, 0), (64.0, 0), (68.0, 0), (400.0, 0), (400.0, 2)] {
            all.push((metres, views, sort));
        }
    }
    Street::new(image, &all)
}

/// Whether the job is one that a vehicle away is spared.
fn of_the_away(kind: usize) -> bool {
    [0, 1, 2, 3, 5, OUTLINE].contains(&kind)
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn with_the_option_off_every_job_runs() {
    let _alone = alone();
    let image = image();
    stand_in(image);
    choose(None);
    let before = count::VEHICLES.all();
    let street = street(image);
    street.frames(200);
    for vehicle in 0..street.vehicles.len() {
        for kind in 0..KINDS {
            assert_eq!(done(vehicle, kind), (200, 1), "{vehicle} {kind}");
        }
    }
    assert_eq!(count::VEHICLES.all(), before);
}

/// The job has room for so many points on its stack and no more, and none but it
/// takes them away.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn a_vehicle_a_scene_plays_with_has_its_detail_in_every_frame() {
    let _alone = alone();
    let image = image();
    stand_in(image);
    for mode in [None, Some(1.0), Some(2.0)] {
        choose(mode);
        let street = street(image);
        street.frames(100);
        for vehicle in &street.vehicles {
            poke(vehicle.component, POINTS, 1u32);
        }
        forget();
        street.frames(32);
        assert!((0..street.vehicles.len()).all(|i| done(i, DETAIL) == (32, 1)));
        let mut points = vec![[7u64; 4]; 300];
        points[265..].fill([9; 4]);
        for vehicle in &street.vehicles {
            let mut points = points.clone();
            poke(vehicle.component, POINTS, 300u32);
            poke(vehicle.component, POINTS_AT, points.as_mut_ptr() as usize);
            street.jobs();
            assert_eq!(peek::<u32>(vehicle.component, POINTS), 35);
            assert_eq!(points[..35], [[9; 4]; 35]);
            poke(vehicle.component, POINTS, 0u32);
        }
        // With none it waits for its turn again.
        forget();
        street.frames(32);
        assert_eq!((0..street.vehicles.len()).any(|i| done(i, DETAIL).0 < 32), mode.is_some());
    }
    choose(None);
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn hidden_spares_only_vehicles_out_of_every_view_and_far() {
    let _alone = alone();
    let image = image();
    stand_in(image);
    choose(Some(1.0));
    let street = street(image);
    let [_, seen, before] = count::VEHICLES.all();
    street.frames(100);
    forget();
    street.frames(160);
    let mut spared = 0;
    for (i, vehicle) in street.vehicles.iter().enumerate() {
        let away = vehicle.views == 0 && vehicle.metres > 65.0 && vehicle.sort != Forced;
        for kind in 0..KINDS {
            let about = format!("{i}: {} m, views {}, job {kind}", vehicle.metres, vehicle.views);
            if away && of_the_away(kind) {
                assert_eq!(done(i, kind), (20, 8), "{about}");
                spared += 140;
            } else {
                assert_eq!(done(i, kind), (160, 1), "{about}");
            }
        }
    }
    let [_, seen_now, hidden] = count::VEHICLES.all();
    assert_eq!(seen_now, seen, "nothing seen was spared");
    assert!(hidden - before >= spared, "{hidden} {before}");

    // Come into any view: everything is done in that very frame.
    for view in [1, 2, 4, 8] {
        for i in 0..street.vehicles.len() {
            street.marks.put(i as u32, view);
        }
        street.frame();
        forget();
        street.frame();
        for i in 0..street.vehicles.len() {
            assert!((0..KINDS).all(|kind| done(i, kind).0 == 1));
        }
        for (i, vehicle) in street.vehicles.iter().enumerate() {
            street.marks.put(i as u32, vehicle.views);
        }
        street.frames(20);
    }
    // In the first such frame, too, and whichever its turn is.
    for _ in 0..8 {
        street.frames(3);
        for i in 0..street.vehicles.len() {
            street.marks.put(i as u32, 1);
        }
        forget();
        street.frame();
        for i in 0..street.vehicles.len() {
            assert!((0..KINDS).all(|kind| done(i, kind).0 == 1), "{i}");
        }
        for (i, vehicle) in street.vehicles.iter().enumerate() {
            street.marks.put(i as u32, vehicle.views);
        }
    }
    street.frames(20);
    // The camera jumps, not the player: two frames of everything.
    set(image, VIEW + 0x70, [5.0f32, 0.0, 0.0]);
    forget();
    street.frames(2);
    assert!((0..street.vehicles.len()).all(|i| (0..KINDS).all(|kind| done(i, kind).0 == 2)));
    // The camera near who is far from the player: not spared.
    let far = street.vehicles.iter().position(|v| v.metres == 400.0 && v.views == 0).unwrap();
    set(image, VIEW + 0x7c, [12i16, 0]);
    street.frames(20);
    forget();
    street.frames(32);
    assert_eq!(done(far, POSE), (32, 1));

    // Off: from that frame on, also between the pass and the jobs.
    set(image, VIEW + 0x7c, [0i16, 0]);
    street.frames(20);
    street.pass();
    choose(None);
    forget();
    let counted = count::VEHICLES.all();
    street.jobs();
    street.frames(9);
    for i in 0..street.vehicles.len() {
        assert!((0..KINDS).all(|kind| done(i, kind).0 == 10), "{i}");
    }
    assert_eq!(count::VEHICLES.all(), counted);
    // And on again: nothing is left out before the rows are made anew.
    choose(Some(1.0));
    forget();
    street.jobs();
    assert!((0..street.vehicles.len()).all(|i| (0..KINDS).all(|kind| done(i, kind).0 == 1)));
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn full_spares_still_vehicles_and_their_minds_lose_no_time() {
    let _alone = alone();
    let image = image();
    stand_in(image);
    choose(Some(2.0));
    let street = street(image);
    street.frames(160);
    forget();
    street.frames(160);
    for (i, vehicle) in street.vehicles.iter().enumerate() {
        let about = format!("{i}: {} m, views {}", vehicle.metres, vehicle.views);
        let far = vehicle.metres > 65.0;
        // Past 25 metres and what it reaches itself.
        let stands = vehicle.metres > 27.5;
        let mind = done(i, MIND);
        let pose = done(i, POSE);
        match vehicle.sort {
            Parked if stands => assert_eq!((mind, pose), ((10, 16), (10, 16)), "{about}"),
            // Its skeleton moves: the pose is worked out all the same.
            Stirred if stands => assert_eq!((mind, pose), ((10, 16), (160, 1)), "{about}"),
            // Its pose is, and then it is not still any more.
            Bare if far && vehicle.views & 1 != 0 => assert_eq!(pose, (160, 1), "{about}"),
            _ if far && vehicle.views & 1 == 0 && vehicle.sort != Forced => {
                assert_eq!((mind.0, pose), (160, (20, 8)), "{about}");
            }
            _ => assert_eq!((mind, pose), ((160, 1), (160, 1)), "{about}"),
        }
        let seconds = DONE.lock().unwrap()[i * KINDS + MIND].seconds;
        assert!((seconds - 160.0 * STEP).abs() < 16.5 * STEP, "{about}: {seconds} s");
    }
    // One moves: it is all done from that frame on, and its mind is told of
    // all it missed.
    let parked = street.vehicles.iter().position(|v| v.sort == Parked && v.metres == 100.0).unwrap();
    street.frames(7);
    street.vehicles[parked].entity.put(0x74, 0.01f32);
    forget();
    street.frame();
    assert!((0..KINDS).all(|kind| done(parked, kind).0 == 1));
    let held = DONE.lock().unwrap()[parked * KINDS + MIND].seconds;
    assert!((STEP * 0.99..16.5 * STEP).contains(&held), "{held}");
    // From Full to Hidden: a still one that shows is not spared any more.
    choose(Some(1.0));
    street.frames(100);
    forget();
    street.frames(32);
    let seen = street.vehicles.iter().position(|v| v.sort == Parked && v.metres == 100.0 && v.views == 1).unwrap();
    assert!((0..KINDS).all(|kind| done(seen, kind) == (32, 1)));
}

/// The title's clock of what drivers waited, and how long each did.
struct Turns {
    runs: Vec<u32>,
    waits: Vec<u32>,
    longest: Vec<u32>,
    seconds: Vec<f32>,
}

/// Runs the title's pass over the drivers and its count of what they waited.
fn drive(street: &Street, frames: u32) -> Turns {
    let len = street.vehicles.len();
    let mut turns = Turns { runs: vec![0; len], waits: vec![0; len], longest: vec![0; len], seconds: vec![0.0; len] };
    for _ in 0..frames {
        // SAFETY: the title's own functions of one driver: its time goes on,
        // and starts again once it had its turn.
        let [goes_on, starts]: [extern "win64" fn(usize); 2] =
            [0x055c_5ef0, 0x055c_5f20].map(|rva| unsafe { std::mem::transmute(street.image + rva) });
        for vehicle in street.vehicles.iter().filter(|v| v.sort != Bare) {
            goes_on(vehicle.component);
        }
        street.pass();
        for (i, vehicle) in street.vehicles.iter().enumerate().filter(|(_, v)| v.sort != Bare) {
            turns.waits[i] += 1;
            if peek::<u8>(vehicle.component, 0x60) == 1 {
                turns.runs[i] += 1;
                turns.longest[i] = turns.longest[i].max(turns.waits[i]);
                turns.waits[i] = 0;
                turns.seconds[i] += peek::<f32>(vehicle.component, 0x68);
                assert_eq!(peek::<u32>(vehicle.component, 0x84), street.frame.get());
            }
            starts(vehicle.component);
        }
    }
    turns
}

fn drivers(image: usize) -> Street {
    // Nobody has looked at any for long.
    set(image, 0x0abb_ef40, 1_000_000u32);
    let mut all = Vec::new();
    for (metres, views) in [
        (10.0, 1), (10.0, 0), (30.0, 1), (30.0, 0), (60.0, 0), (64.0, 0), (68.0, 0), (68.0, 1), (68.0, 2), (68.0, 4),
        (68.0, 8), (200.0, 0), (400.0, 0), (400.0, 1),
    ] {
        for sort in [Drives, Drives, Bare] {
            all.push((metres, views, sort));
        }
    }
    Street::new(image, &all)
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn drivers_wait_by_the_choice_and_their_time_is_made_up_for() {
    let _alone = alone();
    let image = image();
    stand_in(image);
    let street = drivers(image);
    choose(None);
    let off = drive(&street, 100);
    for (i, vehicle) in street.vehicles.iter().enumerate().filter(|(_, v)| v.sort != Bare) {
        assert_eq!((off.runs[i], off.longest[i]), (100, 1), "{i}: {} m", vehicle.metres);
    }
    for (choice, hidden) in [(1.0, true), (2.0, false)] {
        choose(Some(choice));
        drive(&street, 10);
        let before = count::DRIVERS.all();
        let turns = drive(&street, 200);
        let [_, seen, unseen] = std::array::from_fn(|i| count::DRIVERS.all()[i] - before[i]);
        assert_eq!(seen == 0, hidden, "{seen}");
        assert!(unseen > 100);
        for (i, vehicle) in street.vehicles.iter().enumerate().filter(|(_, v)| v.sort != Bare) {
            let about = format!("{choice}, {i}: {} m, views {}", vehicle.metres, vehicle.views);
            let waits = if hidden {
                vehicle.views == 0 && vehicle.metres > 65.0
            } else {
                vehicle.metres > 17.5
            };
            if waits {
                // 15 times a second, of 50.
                assert_eq!(turns.longest[i], 3, "{about}");
                assert!((66..=68).contains(&turns.runs[i]), "{about}: {}", turns.runs[i]);
            } else {
                assert_eq!((turns.runs[i], turns.longest[i]), (200, 1), "{about}");
            }
            assert!((turns.seconds[i] - 200.0 * STEP).abs() < 3.5 * STEP, "{about}: {} s", turns.seconds[i]);
        }
        // One the title wants in every frame, or does not run, is left alone.
        let far = street.vehicles.iter().position(|v| v.metres == 400.0 && v.views == 0 && v.sort == Drives).unwrap();
        let component = street.vehicles[far].component;
        for _ in 0..10 {
            // The title's pass takes the mark away.
            poke(component, 0x10, 8u32);
            assert_eq!(drive(&street, 1).runs[far], 1);
        }
        poke(component, 0x10, 0u32);
        poke(component, 0x63, 1u8);
        poke(component, 0x60, 0u8);
        assert_eq!(drive(&street, 10).runs[far], 0);
        poke(component, 0x63, 0u8);
        // Off: all of them in the very next frame.
        choose(None);
        let off = drive(&street, 1);
        assert!(street.vehicles.iter().zip(&off.runs).all(|(v, runs)| v.sort == Bare || *runs == 1));
    }
    assert!(street.player.get::<u32>(0x9c) != 0);
}

/// What the pass leaves of the drivers with the option off is what it leaves
/// without the hooks.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn the_pass_over_the_drivers_is_the_titles_with_the_option_off() {
    let _alone = alone();
    let (hooked, original) = (image(), map());
    choose(None);
    let mut states = Vec::new();
    for image in [hooked, original] {
        instead(image, 0x054e_7c90, nothing as *const () as usize);
        let street = drivers(image);
        drive(&street, 50);
        let state: Vec<[u8; 0xf0]> = street.vehicles.iter().map(|v| peek(v.component, 0x10)).collect();
        states.push(state);
    }
    assert!(states[0] == states[1]);
}

static EFFECTS_RAN: AtomicU32 = AtomicU32::new(0);

extern "win64" fn effects_ran(_effects: usize) {
    EFFECTS_RAN.fetch_add(1, Relaxed);
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn effects_run_as_chosen_from_each_of_the_six_calls() {
    let _alone = alone();
    let image = image();
    instead(image, 0x04ec_11e0, effects_ran as *const () as usize);
    clocks(image, 0, STEP);
    let player = entity(PED, 0, 0.0);
    set(image, PLAYER, player.at());
    let marks = Marks::new(image, VEHICLE);
    let sites = [0x03d9_0aa8, 0x03d9_0af9, 0x03d9_0c81, 0x03d9_0ccb, 0x03d9_0e2a, 0x03d9_0e7a];
    for (metres, views) in [(10.0, 0), (10.0, 1), (24.0, 0), (26.0, 0), (26.0, 1), (26.0, 4), (300.0, 0), (300.0, 8)] {
        let vehicle = entity(VEHICLE, 77, metres);
        let phase = 3u32;
        vehicle.put(0xf8, phase);
        marks.put(77, views);
        let component = Block::new(0x40);
        component.put(8, vehicle.at() | 1);
        for (choice, waits) in [
            (None, false),
            (Some(1.0), views == 0 && metres > 25.0),
            (Some(2.0), views & 1 == 0),
        ] {
            choose(choice);
            for site in sites {
                EFFECTS_RAN.store(0, Relaxed);
                for frame in 0..16u32 {
                    set(image, TURN, frame);
                    let before = EFFECTS_RAN.load(Relaxed);
                    // SAFETY: the title's own call, of a function of ours.
                    unsafe { call(image, site, [component.at(), 0, 0, 0]) };
                    let ran = EFFECTS_RAN.load(Relaxed) != before;
                    // Never the frame the title does the larger half in.
                    assert!(ran || !(frame + phase).is_multiple_of(4));
                }
                let runs = if waits { 4 } else { 16 };
                assert_eq!(EFFECTS_RAN.load(Relaxed), runs, "{metres} m, views {views}, {choice:?}, {site:#x}");
            }
        }
    }
}

/// What the hooks themselves take: the look over 160 vehicles once a frame,
/// and one job's entry. What the jobs left out would have taken is not in it.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn times() {
    let _alone = alone();
    use crate::title_tasks::retail::time;
    use std::hint::black_box;
    let sorts = [(10.0, 1, Drives), (100.0, 1, Parked), (100.0, 0, Drives), (300.0, 0, Parked), (300.0, 1, Bare)];
    let all: Vec<_> = sorts.into_iter().cycle().take(160).collect();
    let measure = |image: usize, choice| {
        instead(image, 0x0103_2b10, nothing as *const () as usize);
        choose(choice);
        let street = Street::new(image, &all);
        street.frames(100);
        // SAFETY: the title's function around the call of the pass, and the
        // entry of a job, over the components made above.
        unsafe {
            let pass: extern "win64" fn() -> u8 = std::mem::transmute(image + 0x02e2_7be0);
            let job: Tick = std::mem::transmute(image + hooks()[POSE].code.0);
            let pass = time(|| _ = black_box(pass()));
            let of = |i: usize| time(|| _ = black_box(job(street.vehicles[i].component as *mut u8)));
            [pass, of(0), of(3)]
        }
    };
    let hooked = image();
    stand_in(hooked);
    let original = map();
    stand_in(original);
    // Without its own code behind the entry, which only the hook leaves out.
    let title = measure(original, None);
    let [off, hidden, full] = [None, Some(1.0), Some(2.0)].map(|choice| measure(hooked, choice));
    for (i, what) in ["160 vehicles looked over", "a job, near", "a job, away"].into_iter().enumerate() {
        let [a, b, c, d] = [title, off, hidden, full].map(|of| of[i]);
        println!("{what}: title {a:.0} ns, off {b:.0} ns, hidden {c:.0} ns, full {d:.0} ns");
    }
}
