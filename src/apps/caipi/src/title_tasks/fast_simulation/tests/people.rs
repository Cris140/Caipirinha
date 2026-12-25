//! `people` in the original image: the title's own levels, share and passes
//! run over people made up here, frame after frame, with the hooks and
//! without them.

use std::cell::Cell;
use std::ffi::c_void;

use caipi_hle::fast_simulation::set as choose;

use super::*;

const STEP: f32 = 0.02;
/// The longest period of the levels the test's manager has, in frames.
const PERIOD: u32 = 10;
/// The title's slowest rate, in the test.
const SLOWEST: f32 = 4.0;

struct Person {
    entity: Block,
    director: Block,
    rate: Block,
    part: Block,
    ped: Block,
    _mind: Block,
    metres: f32,
    views: Cell<u32>,
    grouped: bool,
    /// The frame of the last update, the longest wait for one, how many there
    /// were, and the seconds they made up for.
    last: Cell<u32>,
    longest: Cell<u32>,
    updates: Cell<u32>,
    seconds: Cell<f32>,
    /// How often each of the two passes ran.
    physics: Cell<u32>,
    camera: Cell<u32>,
    posed: Cell<bool>,
}

struct World {
    image: usize,
    manager: Block,
    list: Block,
    items: Block,
    _history: Block,
    people: Vec<Person>,
    frame: Cell<u32>,
}

/// The world the title's code runs over now.
static NOW: AtomicUsize = AtomicUsize::new(0);

fn now<'a>() -> &'a World {
    // SAFETY: set by `World::frame` for as long as the title's code runs.
    unsafe { &*(NOW.load(Relaxed) as *const World) }
}

fn person<'a>(id: u32) -> &'a Person {
    &now().people[id as usize & 0x1_ffff]
}

extern "win64" fn director_of(id: u32) -> usize {
    person(id).director.at()
}

extern "win64" fn ped_of(id: u32) -> usize {
    person(id).ped.at()
}

static GROUPS: [[u32; 2]; 2] = [[4, 1], [4, 2]];

extern "win64" fn group_of(_table: usize, id: u32) -> usize {
    GROUPS[usize::from(person(id).grouped)].as_ptr() as usize
}

extern "win64" fn physics_ran(part: usize) {
    let of = now().people.iter().find(|p| p.part.at() == part).unwrap();
    of.physics.set(of.physics.get() + 1);
}

extern "win64" fn camera_ran(rate: usize) {
    let of = now().people.iter().find(|p| p.rate.at() == rate).unwrap();
    of.camera.set(of.camera.get() + 1);
}

extern "win64" fn no_step() -> f32 {
    0.0
}

#[link(name = "ucrt")]
unsafe extern "C" {
    fn memset(to: *mut c_void, byte: i32, len: usize) -> *mut c_void;
    fn memmove(to: *mut c_void, from: *const c_void, len: usize) -> *mut c_void;
    fn fmodf(a: f32, b: f32) -> f32;
}

/// What the title's code calls outside of what is tested.
fn stand_in(image: usize) {
    instead(image, 0x04d9_fa40, director_of as *const () as usize);
    instead(image, 0x04da_6540, ped_of as *const () as usize);
    instead(image, 0x04ec_a8c0, group_of as *const () as usize);
    instead(image, 0x0506_5030, physics_ran as *const () as usize);
    instead(image, 0x04e7_4b90, camera_ran as *const () as usize);
    instead(image, 0x04f7_b570, no_step as *const () as usize);
    instead(image, 0x05f4_0560, memmove as *const () as usize);
    instead(image, 0x05f4_0570, memmove as *const () as usize);
    instead(image, 0x05f4_0580, memset as *const () as usize);
    instead(image, 0x05f4_0820, fmodf as *const () as usize);
    set(image, 0x0ab7_ef10, 0x1000usize);
    // By how much a period changes at an update, which code the image runs
    // when it starts sets.
    set(image, 0x0800_a1c0, 1.0f32 / 3.0);
    // Room for the title's sums over a list.
    set(image, 0x07bd_e628, 256u32);
}

impl World {
    /// People by kind, metres, views and flags of their rate.
    fn new(image: usize, people: &[(u8, f32, u32, u8, &str)]) -> World {
        let people: Vec<Person> = people
            .iter()
            .enumerate()
            .map(|(i, &(kind, metres, views, flags, what))| {
                let entity = entity(kind, i as u32, metres);
                let (director, rate, part) = (Block::new(0x500), Block::new(0x200), Block::new(0x40));
                director.put(0, entity.at());
                director.put(0x18, [0u8, 0x1e, 0x1e, 0x1e, 0, 0x1e]);
                director.put(0xa0, rate.at());
                director.put(0x190, 1u32);
                director.put(0x198, 0xffu8);
                director.put(0x1bc, 4u32);
                rate.put(0xf0, 1.0f32 + i as f32 * 0.1);
                rate.put(0x115, 0xffu8);
                rate.put(0x119, flags);
                rate.put(0x11a, 8u8);
                part.put(0x30, director.at());
                let (ped, mind) = (Block::new(0x1100), Block::new(0x200));
                ped.put(0x1078, mind.at());
                mind.put(0x1a0, u32::from(what == "fights"));
                Person {
                    entity,
                    director,
                    rate,
                    part,
                    ped,
                    _mind: mind,
                    metres,
                    views: Cell::new(views),
                    grouped: what == "grouped",
                    last: Cell::new(0),
                    longest: Cell::new(0),
                    updates: Cell::new(0),
                    seconds: Cell::new(0.0),
                    physics: Cell::new(0),
                    camera: Cell::new(0),
                    posed: Cell::new(false),
                }
            })
            .collect();
        let (manager, list) = (Block::new(0x200), Block::new(0x10));
        let (items, history) = (Block::new(0x18 * people.len()), Block::new(0x400));
        manager.put(0x2c, STEP);
        manager.put(0x34, 30u32);
        manager.put(0x68, SLOWEST);
        manager.put(0x94, [60.0f32, 20.0, 10.0, 5.0]);
        manager.put(0xc0, 1.1f32);
        manager.put(0xe8, 1.0f32);
        manager.put(0xec, 1.5f32);
        manager.put(0xf0, 2.0f32);
        manager.put(0x100, [0.0f32, 20.0, 50.0, 100.0]);
        manager.put(0x130, 1.0f32);
        manager.put(0x148, 64u32);
        manager.put(0x150, history.at());
        manager.put(0x158, STEP);
        list.put(0, people.len() as u32);
        list.put(4, people.len() as u32);
        list.put(8, items.at());
        for (i, p) in people.iter().enumerate() {
            items.put(i * 0x18, p.entity.at());
        }
        World { image, manager, list, items, _history: history, people, frame: Cell::new(1000) }
    }

    /// One frame of the title's: the manager's, and the two passes after it.
    fn frame(&self) {
        NOW.store(self as *const World as usize, Relaxed);
        let frame = self.frame.get() + 1;
        self.frame.set(frame);
        clocks(self.image, frame, STEP);
        set(self.image, PLAYER, self.people[0].entity.at());
        for p in &self.people {
            p.rate.put(0xe8, p.views.get() as u8);
        }
        for i in 0..self.people.len() {
            // The title leaves the list in another order.
            let entity: usize = self.items.get(i * 0x18);
            let metres = self.people.iter().find(|p| p.entity.at() == entity).unwrap().metres;
            self.items.put(i * 0x18 + 0x10, metres * metres);
        }
        // SAFETY: the title's own code, over what it was given above.
        unsafe {
            // From its manager's list filled to who is due marked.
            stretch(self.image, 0x0500_77a0, 0x0500_786d, |f| {
                f.regs[7] = self.manager.at() as u64;
                f.regs[6] = self.list.at() as u64;
            });
        }
        for p in &self.people {
            let due = p.due();
            if due {
                if p.last.get() != 0 {
                    p.longest.set(p.longest.get().max(frame - p.last.get()));
                    p.seconds.set(p.seconds.get() + p.rate.get::<f32>(0x10c));
                }
                p.last.set(frame);
                p.updates.set(p.updates.get() + 1);
            }
            // SAFETY: as above: the calls of the two passes.
            unsafe {
                stretch(self.image, 0x0506_4f2a, 0x0506_4f35, |f| f.regs[7] = p.part.at() as u64);
                // The mark the title tells by that it was done, once for all.
                assert_eq!(p.rate.get::<u8>(0x119) & 4 != 0, p.last.get() != 0 || p.posed.get());
                p.posed.set(p.rate.get::<u8>(0x119) & 4 != 0);
                if due {
                    p.director.put(0x408, frame);
                    stretch(self.image, 0x0399_4583, 0x0399_4592, |f| f.regs[7] = p.director.at() as u64);
                    assert_eq!(p.director.get::<u32>(0x40c), frame);
                }
            }
        }
    }

    fn frames(&self, count: u32) {
        for _ in 0..count {
            self.frame();
        }
    }

    /// Starts to count anew.
    fn forget(&self) {
        for p in &self.people {
            for count in [&p.last, &p.longest, &p.updates, &p.physics, &p.camera] {
                count.set(0);
            }
            p.seconds.set(0.0);
        }
    }

    /// All the title keeps of its people, but for addresses.
    fn state(&self) -> Vec<Vec<u8>> {
        let mut state = vec![
            self.manager.get::<[u8; 0x150]>(0).to_vec(),
            self.manager.get::<[u8; 4]>(0x158).to_vec(),
        ];
        for (i, p) in self.people.iter().enumerate() {
            state.push(p.rate.get::<[u8; 0x40]>(0xe0).to_vec());
            state.push(p.director.get::<[u8; 0x20]>(0x400).to_vec());
            let entity: usize = self.items.get(i * 0x18);
            let index = self.people.iter().position(|p| p.entity.at() == entity).unwrap();
            state.push(vec![index as u8, p.physics.get() as u8, p.camera.get() as u8]);
        }
        state
    }
}

impl Person {
    fn due(&self) -> bool {
        let [waits, _, _, flags, on]: [u8; 5] = self.rate.get(0x116);
        flags & 0x10 == 0 && (waits == 0 && on & 8 != 0 || flags & 8 != 0)
    }
}

/// People of every sort, the player first.
fn crowd() -> Vec<(u8, f32, u32, u8, &'static str)> {
    let mut people = vec![(PED, 0.0, 1, 0, "")];
    people.extend((0..12).map(|i| (PED, 5.0 + 17.0 * i as f32, [1, 2, 8, 3][i % 4], 0, "")));
    people.extend((0..12).map(|i| (PED, 5.0 + 4.5 * i as f32, 0, 0, "")));
    people.extend((0..12).map(|i| (PED, 62.0 + 4.5 * i as f32, 0, 0, "far")));
    people.extend((0..12).map(|i| (PED, 125.0 + 20.0 * i as f32, 0, 0, "farther")));
    people.extend([
        (PED, 90.0, 0, 0, "grouped"),
        (PED, 190.0, 0, 0, "grouped"),
        (PED, 90.0, 0, 0, "fights"),
        (PED, 190.0, 0, 0, "fights"),
        (PED, 90.0, 0, 0x40, "forced"),
        (PED, 90.0, 0, 0x10, "left out"),
        (VEHICLE, 90.0, 0, 0, ""),
        // Only the view the title's own test of what shows does not ask.
        (PED, 90.0, 4, 0, ""),
    ]);
    people
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn off_is_the_title_bit_for_bit() {
    let _alone = alone();
    let (hooked, original) = (image(), map());
    stand_in(hooked);
    stand_in(original);
    choose(None);
    let counted = || (count::PEOPLE.all(), count::PHYSICS.all());
    let before = counted();
    let mut random = crate::title_tasks::retail::Random(7);
    let worlds = [World::new(hooked, &crowd()), World::new(original, &crowd())];
    for frame in 0..600 {
        for i in 1..worlds[0].people.len() {
            if random.below(40) == 0 {
                let views = random.below(16) as u32 & random.below(16) as u32;
                for world in &worlds {
                    world.people[i].views.set(views);
                }
            }
        }
        for world in &worlds {
            world.frame();
        }
        assert!(worlds[0].state() == worlds[1].state(), "frame {frame}");
    }
    assert!(worlds[0].people.iter().skip(1).filter(|p| p.updates.get() > 0).count() > 50, "the title did something");
    assert_eq!(counted(), before);
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn hidden_lets_only_who_is_hidden_and_far_rest_and_off_wakes_them() {
    let _alone = alone();
    let image = image();
    stand_in(image);
    choose(Some(1.0));
    let crowd = crowd();
    let world = World::new(image, &crowd);
    let [_, seen_before, hidden_before] = count::PEOPLE.all();
    // The marks of the turns settle first.
    world.frames(100);
    world.forget();
    world.frames(400);
    for (i, (p, &(_, metres, _, flags, what))) in world.people.iter().zip(&crowd).enumerate() {
        let (longest, updates) = (p.longest.get(), p.updates.get());
        let about = format!("{i}: {what} {metres} m, {updates} updates, {longest} frames at most");
        match what {
            "left out" => {
                assert_eq!(updates, 0, "{about}");
                continue;
            }
            "far" => assert!((15..=20).contains(&longest) && updates >= 20, "{about}"),
            "farther" => assert!((30..=40).contains(&longest) && updates >= 10, "{about}"),
            _ => assert!(longest <= PERIOD, "{about}"),
        }
        if flags == 0 {
            // No time is lost: what the updates made up for is what went by.
            let whole = (p.last.get() - (world.frame.get() - 400)) as f32 * STEP;
            assert!((p.seconds.get() - whole).abs() <= (longest + 1) as f32 * STEP, "{about}: {} s", p.seconds.get());
        }
        let rests = what.starts_with("far");
        let ran = if rests { 0 } else { updates };
        assert_eq!((p.physics.get(), p.camera.get()), (ran, ran), "{about}");
    }
    assert_eq!(world.manager.get::<f32>(0x68), 0.9 / 0.8);
    assert_eq!(crowd::slowest(), SLOWEST);
    let [_, seen, hidden] = count::PEOPLE.all();
    assert!(seen == seen_before && hidden > hidden_before + 100, "{seen} {hidden}");

    // Who is seen again is updated in that frame, and in the next.
    let back: Vec<&Person> = world.people.iter().zip(&crowd).filter(|(_, c)| c.4 == "farther").map(|(p, _)| p).collect();
    assert!(back.iter().any(|p| p.rate.get::<u8>(0x116) > 10));
    for p in &back {
        p.views.set(1);
    }
    for _ in 0..2 {
        world.frame();
        assert!(back.iter().all(|p| p.last.get() == world.frame.get()));
    }
    // And rests again only when hidden for more than eight frames.
    for p in &back {
        p.views.set(0);
    }
    world.forget();
    world.frames(8);
    assert!(back.iter().all(|p| p.physics.get() == p.updates.get()));
    world.frames(60);
    assert!(back.iter().all(|p| p.physics.get() < p.updates.get() + 1 && p.longest.get() > PERIOD));

    // A camera far from the player keeps awake who is near it.
    let near = world.people.iter().position(|p| p.metres == 125.0).unwrap();
    move_camera(image, 130.0);
    world.frames(100);
    world.forget();
    world.frames(200);
    assert!(world.people[near].longest.get() <= PERIOD);
    assert_eq!(world.people[near].physics.get(), world.people[near].updates.get());
    move_camera(image, 0.0);
    world.frames(100);

    // Off: everybody has had a turn within the longest period.
    choose(None);
    world.forget();
    world.frames(PERIOD);
    for (p, c) in world.people.iter().zip(&crowd) {
        assert!(p.updates.get() > 0 || c.4 == "left out", "{} m still rests", c.1);
        assert_eq!((p.physics.get(), p.camera.get()), (p.updates.get(), p.updates.get()));
    }
    // The slowest rate goes back once nobody can have waited for longer.
    assert_eq!(world.manager.get::<f32>(0x68), 0.9 / 0.8);
    world.frames(130);
    assert_eq!(world.manager.get::<f32>(0x68), SLOWEST);
    let counted = count::PEOPLE.all();
    world.forget();
    world.frames(200);
    assert!(world.people.iter().all(|p| p.longest.get() <= PERIOD));
    assert_eq!(count::PEOPLE.all(), counted, "nothing is counted while off");
}

fn move_camera(image: usize, metres: f32) {
    let cell = (metres / SECTOR).round();
    set(image, VIEW + 0x70, [metres - cell * SECTOR, 0.0f32, 0.0]);
    set(image, VIEW + 0x7c, [cell as i16, 0]);
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn full_has_its_own_levels_and_gives_the_manager_its_own_back() {
    let _alone = alone();
    let image = image();
    stand_in(image);
    choose(Some(2.0));
    let crowd = crowd();
    let world = World::new(image, &crowd);
    let kept = |world: &World| world.manager.get::<([f32; 4], f32, [f32; 4])>(0x94).0;
    let (rates, growth, distances) = (kept(&world), world.manager.get::<f32>(0xec), world.manager.get::<[f32; 4]>(0x100));
    world.frames(100);
    world.forget();
    world.frames(400);
    assert_eq!(kept(&world), rates);
    assert_eq!((world.manager.get::<f32>(0xec), world.manager.get::<[f32; 4]>(0x100)), (growth, distances));
    for (i, (p, &(kind, metres, views, flags, what))) in world.people.iter().zip(&crowd).enumerate() {
        let longest = p.longest.get();
        let about = format!("{i}: {what} {metres} m, {longest} frames at most");
        if views & 0xb != 0 {
            // 50 frames a second: 20, 12 and 7.5 updates are every 3rd, 4th
            // and 7th.
            let most = if metres < 16.0 { 1 } else if metres < 40.0 { 3 } else if metres < 100.0 { 4 } else { 7 };
            assert_eq!(longest, most, "{about}");
            assert_eq!(p.physics.get(), p.updates.get(), "{about}");
        } else if what.is_empty() && kind == PED && views == 0 && metres > 25.0 {
            assert!((8..=10).contains(&longest), "{about}");
            assert_eq!(p.physics.get(), 0, "{about}");
        } else if matches!(what, "grouped" | "") && flags == 0 {
            assert!(longest <= 7, "{about}");
        }
    }
    // Full to Hidden: who is seen has the title's rates again. What those are
    // the same people have with the option off.
    let seen = |world: &World| -> Vec<u32> {
        world.forget();
        world.frames(300);
        world.people.iter().zip(&crowd).filter(|(_, c)| c.2 & 0xb != 0).map(|(p, _)| p.longest.get()).collect()
    };
    choose(Some(1.0));
    world.frames(200);
    let hidden = seen(&world);
    choose(None);
    let title = World::new(image, &crowd);
    title.frames(400);
    assert_eq!(hidden, seen(&title));
}

/// The manager's pass over 280 people: the title's alone, and with the hooks
/// in each mode. What the updates left out would have taken is not in it.
#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn times() {
    let _alone = alone();
    let people: Vec<_> = crowd().into_iter().cycle().take(280).collect();
    let (hooked, original) = (image(), map());
    stand_in(hooked);
    stand_in(original);
    // The same people for all, by turns.
    let mut world = World::new(original, &people);
    let mut least = [f64::MAX; 4];
    for _ in 0..5 {
        for (least, (image, choice)) in least.iter_mut().zip([
            (original, None),
            (hooked, None),
            (hooked, Some(1.0)),
            (hooked, Some(2.0)),
        ]) {
            choose(choice);
            world.image = image;
            world.frames(150);
            let mut frame = Frame::new();
            (frame.regs[7], frame.regs[6]) = (world.manager.at() as u64, world.list.at() as u64);
            let end = image + 0x0500_786d;
            // SAFETY: mapped code, put back below.
            let behind = unsafe { (end as *const [u8; 14]).read_unaligned() };
            stop(end);
            let time = crate::title_tasks::retail::time(|| {
                world.frame.set(world.frame.get() + 1);
                set(image, FRAME, world.frame.get());
                // SAFETY: as in `World::frame`.
                unsafe { run(image + 0x0500_77a0, &mut Frame { ..frame }) };
            });
            set(image, 0x0500_786d, behind);
            *least = least.min(time);
        }
    }
    let [title, off, hidden, full] = least;
    println!("280 people: title {title:.0} ns, off {off:.0} ns, hidden {hidden:.0} ns, full {full:.0} ns");
}
