//! `vehicles`: fifteen jobs the title does for every vehicle in every frame,
//! and the "mind" of those driven.
//!
//! Before the vehicles' jobs the title runs a pass over their drivers
//! (0x1032b10). The hook there looks every vehicle over once a frame, into
//! [`ROW`]; the jobs, each hooked at its entry, only read that.
//!
//! - *Away*: out of view and over 65 metres from the player and from the
//!   camera, whether it drives or stands. Its pose, its wheels, its hidden
//!   parts, its detail, its outline and its animations' rate are worked out in
//!   one frame of 8. Out of view is none of the four views in `Hidden`, and
//!   not the main camera's in `Full`.
//! - *Still* (`Full` alone, as it may be in view): parked, over 25 metres
//!   away and its own size (65, if nobody was ever in it), its place not
//!   changed by a bit for 40 frames. All its jobs are done in one frame of
//!   16, those that would show in one of 4.
//!
//! When the camera jumps everything is done in two frames running. When the
//! option is turned on or changed, every row starts afresh, so that nothing
//! that was found before counts; with it off no row is read or written.
//!
//! The detail is worked out in every frame for a vehicle that a scene plays
//! with: such a scene adds a point to it in each frame, and only that job
//! takes them away. It has room for 256 distances on its stack, one for each
//! point and camera, and does not look whether they fit ([`forget`]).
//!
//! The mind is told how much time went by: what it was not run for is added to
//! its next step. (The code this is adapted from multiplies the step by the
//! frames since the last run, also where the title itself did not run it.)

use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Acquire, Ordering::Release};

use caipi_loader::detour;

use super::count::VEHICLES as COUNT;
use super::*;

/// The pools of the vehicles' drivers, and of what stands for them in
/// vehicles nobody drives.
pub(super) const DRIVERS: usize = 0x0a21_b6a0;
pub(super) const BARE: usize = 0x099a_b2f0;
/// Metres a vehicle is away at least, and those more for its own size.
pub(super) const DISTANCE: f32 = 25.0;
pub(super) const REACH: f32 = 40.0;
/// Metres the camera moves in one frame when it jumps.
const JUMP: f32 = 4.0;

/// Bits of a driver: at 0x10 to be updated in every frame, at 0x14 parked, at
/// 0x28 left to the slices of the title's own.
const FORCED: u32 = 0x8;
const PARKED: u32 = 0x10;
const SLICED: u32 = 0x10;
/// A speed that is none, and a body the physics let sleep.
const STILL: f32 = 1e-8;
const ASLEEP: u8 = 2;

/// The points scenes gave a vehicle's detail: how many, where they are, and how
/// long one is.
pub(super) const POINTS: usize = 0x4cc;
pub(super) const POINTS_AT: usize = 0x4d0;
const POINT: usize = 32;
/// With the vehicle itself, seen from the main camera and six others, these
/// make 252 distances of 256.
const MOST_POINTS: usize = 35;

/// Frames without a move before a vehicle is still.
const SETTLED: u8 = 40;
const TURNS: u32 = 16;
const SEEN_TURNS: u32 = 4;
const AWAY_TURNS: u32 = 8;
const ROWS: usize = 1024;

pub(super) const POSE: usize = 0;
const WHEELS: usize = 1;
const HIDDEN: usize = 2;
pub(super) const DETAIL: usize = 3;
const BOUNDS: usize = 4;
const RATE: usize = 5;
const SOUND: usize = 6;
pub(super) const OUTLINE: usize = 7;
const STAND: usize = 8;
const SHOWN: usize = 9;
pub(super) const MIND: usize = 10;
const STANDSTILL: usize = 11;
const REGION: usize = 12;
const ANCHORS: usize = 13;
const CABIN: usize = 14;
const EMITTERS: usize = 15;
pub(super) const KINDS: usize = 16;

/// What was found of one vehicle.
struct Row {
    vehicle: AtomicU32,
    /// The frame it was looked over in, to do so once.
    looked: AtomicU32,
    still: AtomicU8,
    /// Whether its pose was worked out in this frame, which others go by.
    posed: AtomicBool,
    /// Whether nobody drives it.
    bare: AtomicBool,
    away: AtomicBool,
    views: AtomicU8,
    /// Seconds its mind was not run for.
    owed: AtomicU32,
    place: AtomicU64,
}

impl Row {
    const fn new() -> Row {
        Row {
            vehicle: AtomicU32::new(0),
            looked: AtomicU32::new(0),
            still: AtomicU8::new(0),
            posed: AtomicBool::new(true),
            bare: AtomicBool::new(false),
            away: AtomicBool::new(false),
            views: AtomicU8::new(0),
            owed: AtomicU32::new(0),
            place: AtomicU64::new(0),
        }
    }

    /// As if nothing had been found yet, of the vehicle `id`.
    fn start(&self, id: u32, driven: bool) {
        self.still.store(0, Release);
        self.away.store(false, Release);
        self.posed.store(true, Relaxed);
        self.bare.store(!driven, Relaxed);
        self.owed.store(0, Relaxed);
        self.vehicle.store(id, Release);
    }
}

static ROW: [Row; ROWS] = [const { Row::new() }; ROWS];
/// Frames looked over, by our own count, and the one everything is done up to.
static LOOKS: AtomicU32 = AtomicU32::new(0);
static FRESH: AtomicU32 = AtomicU32::new(0);
/// The choice the rows were made under.
static UNDER: AtomicU8 = AtomicU8::new(Mode::Off as u8);
/// Where the camera was, in metres, and its angle.
static LAST: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// The title's own jobs, behind the hooks at their entries.
static REAL: [AtomicUsize; KINDS] = [const { AtomicUsize::new(0) }; KINDS];

const PASS_OF: usize = 0x0103_2b10;
const PLAYS_OF: usize = 0x04da_4ae0;
type Pass = unsafe extern "win64" fn();
pub(super) type Tick = unsafe extern "win64" fn(*mut u8) -> usize;
type Mind = unsafe extern "win64" fn(*mut u8, f32) -> usize;
type Skeleton = unsafe extern "win64" fn(*mut u8) -> *const u8;
type Plays = unsafe extern "win64" fn(*mut u8, *mut u8) -> u8;

/// The title's own job of `KIND`.
///
/// # Safety
/// It was hooked, and `F` is its type.
#[inline(always)]
unsafe fn real<F: Copy>(kind: usize) -> F {
    const { assert!(size_of::<F>() == size_of::<usize>()) };
    // SAFETY: by contract; `detour` stores it before the hook can run.
    unsafe { std::mem::transmute_copy(&REAL[kind].load(Acquire)) }
}

/// Whether the jobs go by the rows: not before they were made under a choice,
/// and not from the moment the option is off.
#[inline]
fn on() -> bool {
    mode() != Mode::Off && UNDER.load(Acquire) != Mode::Off as u8
}

fn fetch(at: *const u8) {
    // SAFETY: a hint: it faults nowhere.
    unsafe { _mm_prefetch::<_MM_HINT_T0>(at.cast()) };
}

/// The place of an entity, how it is turned, and its cell, as one number.
///
/// # Safety
/// It is an entity.
unsafe fn fingerprint(entity: *const u8) -> u64 {
    // SAFETY: by contract.
    let words: [u64; 8] = unsafe { read(entity, 0x40) };
    words.into_iter().fold(0x9e37_79b9_7f4a_7c15, |sum: u64, word| {
        (sum ^ word).wrapping_mul(0xff51_afd7_ed55_8ccd).rotate_left(29)
    })
}

/// Whether the camera is somewhere else than in the last frame, or no number.
///
/// # Safety
/// As [`player`]'s.
unsafe fn jumped(angle: f32) -> bool {
    // SAFETY: by contract.
    let ([x, y, z], sector) = unsafe { (read::<[f32; 3]>(camera(), 0x70), read::<[i16; 2]>(camera(), 0x7c)) };
    let now = [x + f32::from(sector[0]) * SECTOR, y + f32::from(sector[1]) * SECTOR, z, angle];
    let mut apart = 0.0;
    for (last, now) in LAST.iter().zip(now) {
        let before = f32::from_bits(last.swap(now.to_bits(), Relaxed));
        apart += (now - before) * (now - before);
    }
    apart.is_nan() || apart >= JUMP * JUMP
}

/// What every vehicle is looked over against.
struct Scene {
    mode: Mode,
    player: *const u8,
    /// Metres from the camera within which nothing is far, for its angle.
    near: f32,
    marks: *const u32,
}

/// Whether a vehicle `views` see is out of view, for `mode`.
pub(super) fn unseen(mode: Mode, views: u32) -> bool {
    match mode {
        Mode::Off => false,
        Mode::Hidden => views == 0,
        Mode::Full => views & CAMERA == 0,
    }
}

/// How many frames a vehicle has been still now, `before` being how many it
/// had: who has just come into another view starts to count near the end, and
/// its jobs are done again.
fn stood(before: u8, moved: bool, settled: bool, turned: bool) -> u8 {
    if moved || !settled {
        return 0;
    }
    before.saturating_add(1).min(if turned { SETTLED - 1 } else { u8::MAX })
}

impl Scene {
    fn views(&self, id: u32) -> u32 {
        if self.marks.is_null() {
            return VIEWS;
        }
        // SAFETY: the table of the vehicles, from `look`.
        unsafe { marks_of(self.marks, id) }
    }

    /// # Safety
    /// `entity` is one.
    unsafe fn far(&self, entity: *const u8, reach: f32) -> bool {
        let clear = |near: f32, from: *const u8| {
            let apart = near + reach;
            // SAFETY: by contract.
            unsafe { distance_squared(entity, from) > apart * apart }
        };
        !self.player.is_null() && clear(DISTANCE, self.player) && clear(self.near, camera())
    }

    /// Whether what moves it, if anything does, lets it be.
    ///
    /// # Safety
    /// `driver` is a driver or null, of `entity`.
    unsafe fn settled(&self, driver: *const u8, entity: *const u8) -> bool {
        // SAFETY: by contract.
        unsafe {
            let body: *const u8 = read(entity, 0x38);
            if driver.is_null() {
                return body.is_null() && self.far(entity, REACH);
            }
            read::<u32>(driver, 0x10) & FORCED == 0
                && read::<u32>(driver, 0x14) & PARKED != 0
                && read::<u32>(driver, 0x28) & SLICED != 0
                && read::<f32>(driver, 0x64) < STILL
                && (body.is_null() || read::<u8>(body, 0x156) == ASLEEP)
                && self.far(entity, read::<f32>(driver, 0x4c).clamp(0.0, REACH))
        }
    }

    /// Looks over the vehicles of a pool of drivers, or of what stands for
    /// them (`driven`: not).
    ///
    /// # Safety
    /// As [`each`]'s.
    unsafe fn look(&self, pool: usize, driven: bool, frame: u32) {
        let mut found = [(ptr::null_mut::<u8>(), ptr::null_mut::<u8>()); ROWS];
        let mut count = 0;
        // SAFETY: by contract; the components of a pool belong to entities.
        unsafe {
            each(pool, |_, component| {
                let entity = entity_of(component);
                if !entity.is_null() && count < ROWS {
                    fetch(entity);
                    fetch(entity.wrapping_add(0x40));
                    fetch(entity.wrapping_add(0x80));
                    found[count] = (component, entity);
                    count += 1;
                }
            });
            let found = &found[..count];
            for (i, &(component, entity)) in found.iter().enumerate() {
                if let Some(&(_, next)) = found.get(i + 6) {
                    fetch(read::<*const u8>(next, 0x38).wrapping_add(0x156));
                }
                let id: u32 = read(entity, 0x9c);
                let Some(row) = row_of(id) else { continue };
                if row.looked.swap(frame, Relaxed) == frame {
                    continue;
                }
                if row.vehicle.load(Relaxed) != id || row.bare.load(Relaxed) == driven {
                    row.start(id, driven);
                }
                self.fill(row, id, if driven { component } else { ptr::null_mut() }, entity);
            }
        }
    }

    /// # Safety
    /// As [`Self::settled`]'s; `row` is of `entity`, whose number is `id`.
    unsafe fn fill(&self, row: &Row, id: u32, driver: *const u8, entity: *const u8) {
        let views = self.views(id);
        let turned = u32::from(row.views.swap(views as u8, Relaxed)) != views;
        // SAFETY: by contract.
        unsafe {
            let still = if self.mode == Mode::Full {
                let place = fingerprint(entity);
                let moved = row.place.swap(place, Relaxed) != place;
                stood(row.still.load(Relaxed), moved, self.settled(driver, entity), turned)
            } else {
                0
            };
            let away = still < SETTLED
                && unseen(self.mode, views)
                && (driver.is_null() || read::<u32>(driver, 0x10) & FORCED == 0)
                && self.far(entity, REACH);
            if still < SETTLED && !away {
                // Nothing of it is left out now, whatever the last frame was.
                row.posed.store(true, Relaxed);
            }
            row.still.store(still, Release);
            row.away.store(away, Release);
        }
    }
}

/// Looks every vehicle over for the jobs of this frame.
///
/// # Safety
/// As [`player`]'s, and nothing changes the pools meanwhile.
unsafe fn look(mode: Mode) {
    let frame = LOOKS.fetch_add(1, Relaxed).wrapping_add(1);
    // SAFETY: by contract.
    unsafe {
        let player = player();
        let angle = angle();
        if UNDER.load(Relaxed) != mode as u8 {
            for row in &ROW {
                row.start(0, true);
                row.looked.store(frame.wrapping_sub(1), Relaxed);
            }
            FRESH.store(frame.wrapping_add(2), Release);
            UNDER.store(mode as u8, Release);
        }
        if jumped(angle) || player.is_null() || !(1.0..179.0).contains(&angle) {
            FRESH.store(frame.wrapping_add(2), Release);
        }
        let scene = Scene {
            mode,
            player,
            near: DISTANCE * zoom(angle.clamp(1.0, 179.0)),
            marks: global(VIEWED + usize::from(VEHICLE) * 16),
        };
        scene.look(DRIVERS, true, frame);
        scene.look(BARE, false, frame);
    }
}

/// Stands for the title's pass over the drivers.
unsafe extern "win64" fn pass() {
    // SAFETY: the title's own call, of its function at `PASS_OF`.
    unsafe {
        match mode() {
            Mode::Off => UNDER.store(Mode::Off as u8, Release),
            mode => look(mode),
        }
        own::<Pass>(PASS_OF)();
    }
}

fn row_of(id: u32) -> Option<&'static Row> {
    if id >> 17 & 0x1f != u32::from(VEHICLE) {
        return None;
    }
    ROW.get(id as usize & 0x1_ffff)
}

/// The row of the vehicle `component` belongs to, if it was looked over.
///
/// # Safety
/// It is a component of the title's.
unsafe fn row(component: *const u8) -> Option<(&'static Row, *mut u8, u32)> {
    // SAFETY: by contract.
    unsafe {
        let entity = entity_of(component);
        if entity.is_null() {
            return None;
        }
        let id: u32 = read(entity, 0x9c);
        let row = row_of(id)?;
        (row.vehicle.load(Acquire) == id).then_some((row, entity, id))
    }
}

/// Whether the vehicle `id` has its turn of `turns` in this frame.
fn turn(id: u32, turns: u32) -> bool {
    let frame = LOOKS.load(Acquire);
    frame.wrapping_add(id).is_multiple_of(turns) || FRESH.load(Acquire).wrapping_sub(frame) as i32 > 0
}

fn waits(row: &Row, id: u32, turns: u32) -> bool {
    row.still.load(Acquire) >= SETTLED && !turn(id, turns)
}

fn drifts(row: &Row, id: u32) -> bool {
    row.away.load(Acquire) && !turn(id, AWAY_TURNS)
}

/// Whether the skeleton of a still vehicle was moved all the same.
///
/// # Safety
/// It is an entity.
unsafe fn stirred(entity: *mut u8) -> bool {
    // SAFETY: by contract: the title's own question, of the method at 0x98.
    unsafe {
        let methods: *const u8 = read(entity, 0);
        let skeleton: Skeleton = read(methods, 0x98);
        let held = skeleton(entity);
        if held.is_null() {
            return true;
        }
        let other: *const u8 = read(held, 0x18);
        if other.is_null() { read::<u8>(held, 0x20) != 0 } else { other.read() != 0 }
    }
}

/// Leaves a vehicle's detail the last [`MOST_POINTS`] points it was given. There
/// are more when the job did not run for long, as behind the pause menu.
///
/// # Safety
/// The component of a vehicle's detail, whose job is about to run.
unsafe fn forget(component: *mut u8) {
    // SAFETY: by contract.
    unsafe {
        let count = read::<u32>(component, POINTS) as usize;
        if count > MOST_POINTS {
            let points: *mut u8 = read(component, POINTS_AT);
            ptr::copy(points.add((count - MOST_POINTS) * POINT), points, MOST_POINTS * POINT);
            component.add(POINTS).cast::<u32>().write(MOST_POINTS as u32);
        }
    }
}

/// Whether the job `KIND` is left out for a vehicle in this frame.
///
/// # Safety
/// As [`row`]'s.
unsafe fn spared<const KIND: usize>(row: &Row, component: *mut u8, entity: *mut u8, id: u32) -> bool {
    // SAFETY: by contract.
    unsafe {
        match KIND {
            POSE => {
                if row.bare.load(Relaxed) {
                    row.still.store(0, Release);
                }
                let spared = (drifts(row, id) || waits(row, id, TURNS) && !stirred(entity))
                    && own::<Plays>(PLAYS_OF)(entity, read(component, 0x30)) & 1 == 0;
                row.posed.store(!spared, Release);
                spared
            }
            HIDDEN if row.bare.load(Relaxed) => drifts(row, id) || waits(row, id, TURNS),
            WHEELS | HIDDEN => !row.posed.load(Acquire),
            RATE => !row.posed.load(Acquire) && (drifts(row, id) || waits(row, id, SEEN_TURNS)),
            DETAIL => read::<u32>(component, POINTS) == 0 && (drifts(row, id) || waits(row, id, SEEN_TURNS)),
            OUTLINE => drifts(row, id) || waits(row, id, TURNS),
            SHOWN => waits(row, id, SEEN_TURNS),
            _ => waits(row, id, TURNS),
        }
    }
}

/// Stands for the job `KIND` over a component of a vehicle.
unsafe extern "win64" fn tick<const KIND: usize>(component: *mut u8) -> usize {
    // SAFETY: the title's own call, of the job hooked.
    unsafe {
        if on()
            && let Some((row, entity, id)) = row(component)
        {
            if spared::<KIND>(row, component, entity, id) {
                COUNT.skipped(row.views.load(Relaxed) != 0);
                return 1;
            }
            COUNT.ran();
        }
        if KIND == DETAIL {
            forget(component);
        }
        real::<Tick>(KIND)(component)
    }
}

/// Stands for the same jobs where the title wants them done at once: they
/// are, and the vehicle is not still.
unsafe extern "win64" fn straight<const KIND: usize>(component: *mut u8) -> usize {
    // SAFETY: as `tick`'s.
    unsafe {
        if on()
            && let Some((row, ..)) = row(component)
        {
            row.still.store(0, Release);
            row.posed.store(true, Release);
        }
        if KIND == DETAIL {
            forget(component);
        }
        real::<Tick>(KIND)(component)
    }
}

/// The step the mind takes: `None` if it is not run now, and `step` is owed.
fn thinks(row: &Row, waits: bool, step: f32) -> Option<f32> {
    let owed = f32::from_bits(row.owed.load(Relaxed));
    let (owes, takes) = if waits { (owed + step, None) } else { (0.0, Some(owed + step)) };
    row.owed.store(owes.to_bits(), Relaxed);
    takes
}

/// Stands for the mind of a driven vehicle.
unsafe extern "win64" fn think(component: *mut u8, step: f32) -> usize {
    // SAFETY: the title's own call, of the job hooked.
    unsafe {
        let mut step = step;
        if on()
            && let Some((row, _, id)) = row(component)
        {
            match thinks(row, waits(row, id, TURNS), step) {
                Some(whole) => step = whole,
                None => {
                    COUNT.skipped(row.views.load(Relaxed) != 0);
                    return 1;
                }
            }
            COUNT.ran();
        }
        real::<Mind>(MIND)(component, step)
    }
}

/// A job, its code, its first whole instructions, and what stands for it.
pub(super) struct Hook {
    kind: usize,
    pub(super) code: &'static Code,
    pub(super) displaced: &'static [u8],
    with: usize,
}

/// The code of each job, by its kind.
pub(super) const JOBS: &[Code; KINDS] = &[
    Code(0x04da_45d0, 0x04da_4a19, "ee740db118de212a64f1c2d1f688c8ced8d4b88704267a9d496dcb419ce06004"),
    Code(0x04e2_a0d0, 0x04e2_a2bc, "ec93074477723e055263121b9bf8cf58b925595175a28d0cbc426e595b450498"),
    Code(0x04ec_e550, 0x04ec_e580, "fe70a5cf47b3a2b39488bd2e7c4cee2eeafd18b238d343922aa6482da78afd06"),
    Code(0x03d4_3bd0, 0x03d4_4c75, "39c03405c61bceddbd420094f4005e9ee63d355edfa8a9b424236cbdaec7642a"),
    Code(0x037e_be40, 0x037e_c112, "37d1ac4ec855de78951cf19d2f40196a6a1dbe54793dc692457b1abaa33cc286"),
    Code(0x03d1_6d00, 0x03d1_6f2f, "76d92c99b1f660cac66669448311644a64fae5a76c82f6a72969ed453d809cd5"),
    Code(0x03d1_9df0, 0x03d1_9fc0, "c8e6a37c5e2bf35b54bfd81c05271f5a8380a5194b0412fd1616394b76905e2b"),
    Code(0x04ee_6e90, 0x04ee_70f6, "2e80404dfdda72238ef26b7778bb28645e286627793577ad2a431a754045f0dc"),
    Code(0x0528_e1d0, 0x0528_e7eb, "99154a3a9e8f2bbb5f4dcce280e7badf145f04ee1b80056db594e92774dd94ed"),
    Code(0x04eb_bd20, 0x04eb_beae, "e1fe08a3b300042f050c6eeaf7e25c6436587a341afc9333b0b4cfcd57af4fa0"),
    Code(0x0518_c6d0, 0x0518_cc98, "6b894b9e1a7ad0670fe6fd9378fc7d1523e5a2aaaee191379edf44d8ae719f07"),
    Code(0x0086_0bd0, 0x0086_1dfd, "052d4bad7c3410137032d580bbd4bd8e528ddb7e4b7dbf3caff78959766d0156"),
    Code(0x037e_7d00, 0x037e_7d50, "5d0136dd5df7430f48419275e997f43b8b69e86cbce376f050c21c6b2a02ea42"),
    Code(0x03d5_8d40, 0x03d5_8f04, "531996c733458c3c3823b7556cf72031a54c1db298a364c47ddc45b7fc9ed8b2"),
    Code(0x04fd_ad60, 0x04fd_ada9, "276bf7ca442e507b30744bf21ac1e7fefd6e2033b4fae7d5b6501221978370f3"),
    Code(0x050e_68a0, 0x050e_68ed, "a9bf5a8e093af496d594e900780def128ff8fc726b3a12c7b1ea1e45b24dc610"),
];

pub(super) fn hooks() -> [Hook; KINDS] {
    let hook = |kind: usize, displaced, with| Hook { kind, code: &JOBS[kind], displaced, with };
    // push r15; push r14; push r13, and the like.
    const FTD: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
    const FTB: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54];
    const SIP: &[u8] = &[0x41, 0x56, 0x56, 0x57, 0x55];
    const ONE: &[u8] = &[0x56, 0x48, 0x83, 0xec, 0x20];
    [
        hook(POSE, &[0x41, 0x56, 0x56, 0x57, 0x53], tick::<POSE> as *const () as usize),
        hook(WHEELS, FTB, tick::<WHEELS> as *const () as usize),
        hook(HIDDEN, ONE, tick::<HIDDEN> as *const () as usize),
        hook(DETAIL, FTD, tick::<DETAIL> as *const () as usize),
        hook(BOUNDS, FTD, tick::<BOUNDS> as *const () as usize),
        hook(RATE, SIP, tick::<RATE> as *const () as usize),
        hook(
            SOUND,
            &[0x56, 0x57, 0x53, 0xb8, 0x80, 0x10, 0, 0],
            tick::<SOUND> as *const () as usize,
        ),
        hook(OUTLINE, FTB, tick::<OUTLINE> as *const () as usize),
        hook(STAND, SIP, tick::<STAND> as *const () as usize),
        hook(
            SHOWN,
            &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40],
            tick::<SHOWN> as *const () as usize,
        ),
        hook(MIND, &[0x48, 0x8b, 0x41, 0x08, 0x48, 0x83, 0xe0, 0xf0], think as *const () as usize),
        hook(STANDSTILL, FTD, tick::<STANDSTILL> as *const () as usize),
        hook(REGION, ONE, tick::<REGION> as *const () as usize),
        hook(ANCHORS, FTD, tick::<ANCHORS> as *const () as usize),
        hook(CABIN, ONE, tick::<CABIN> as *const () as usize),
        hook(
            EMITTERS,
            &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20],
            tick::<EMITTERS> as *const () as usize,
        ),
    ]
}

pub(super) const CODE: &[Code] = &[
    Code(PASS_OF, 0x0103_3245, "72c3218feb0a63736e4b2cf6a6cf618062c4679a5afade03222a3158b3783e9e"),
    Code(PLAYS_OF, 0x04da_4c52, "caf0d72891db5e6a26c00f212a924c3cf4cbbb3715b49722544f91648063a189"),
];

/// Places the jobs' hooks, and last the one that fills the rows. If there is
/// no room for a later one, those before it stay, find no row and run the
/// title's jobs.
///
/// # Safety
/// As [`redirect`]'s.
pub(super) unsafe fn place(base: usize) -> Result<(), String> {
    let hooks = hooks();
    // SAFETY: by contract.
    unsafe {
        let calls = redirected(
            base,
            &[
                Call { at: 0x0103_2af4, to: PASS_OF, with: pass as *const () as usize },
                Call { at: 0x03d6_cd18, to: hooks[POSE].code.0, with: straight::<POSE> as *const () as usize },
                Call { at: 0x038d_8d24, to: hooks[DETAIL].code.0, with: straight::<DETAIL> as *const () as usize },
            ],
        )?;
        let differs = |at: usize, len: usize, old: &[u8]| std::slice::from_raw_parts(at as *const u8, len) != old;
        // All is compared before the first is changed.
        let entries = hooks.iter().map(|hook| (base + hook.code.0, hook.displaced));
        for (at, old) in calls.iter().map(|call| (call.at, &call.old[..])).chain(entries) {
            if differs(at, old.len(), old) {
                return Err(format!("other code at {:#x}", at - base));
            }
        }
        for hook in &hooks {
            detour(base + hook.code.0, hook.displaced, &[], hook.with, &REAL[hook.kind])
                .map_err(|e| e.to_string())?;
        }
        patch_all(&calls).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hooks_are_in_the_order_of_their_kinds() {
        for (i, hook) in hooks().iter().enumerate() {
            assert_eq!(hook.kind, i);
            assert!(hook.code.0 < hook.code.1);
        }
    }

    #[test]
    fn a_vehicle_keeps_the_last_points_it_was_given() {
        for (count, first) in [(0, 0), (1, 0), (35, 0), (36, 1), (71, 36), (4000, 3965)] {
            let mut points: Vec<[u32; POINT / 4]> = (0..4000).map(|i| [i; POINT / 4]).collect();
            let mut component = vec![0u32; 0x500 / 4];
            component[POINTS / 4] = count;
            // SAFETY: both are ours, and as large as is said.
            unsafe {
                let component = component.as_mut_ptr().cast::<u8>();
                component.add(POINTS_AT).cast::<usize>().write_unaligned(points.as_mut_ptr() as usize);
                forget(component);
            }
            let kept = count.min(MOST_POINTS as u32);
            assert_eq!(component[POINTS / 4], kept);
            assert!((0..kept).all(|i| points[i as usize] == [first + i; POINT / 4]), "{count}");
            assert!((kept.max(35)..4000).all(|i| points[i as usize] == [i; POINT / 4]), "the rest is as it was");
        }
        // With as many cameras as there can be it fits.
        assert!((1 + MOST_POINTS) * (1 + 6) <= 256);
    }

    #[test]
    fn a_vehicle_any_view_shows_is_never_away_in_hidden() {
        assert!(unseen(Mode::Hidden, 0) && unseen(Mode::Full, 0) && !unseen(Mode::Off, 0));
        for views in 1..16 {
            assert!(!unseen(Mode::Hidden, views));
            assert_eq!(unseen(Mode::Full, views), views & 1 == 0);
        }
    }

    #[test]
    fn a_vehicle_is_still_after_forty_frames() {
        let mut still = 0;
        for frame in 1..300 {
            still = stood(still, false, true, false);
            assert_eq!(still >= SETTLED, frame >= 40);
        }
        assert_eq!(stood(still, false, true, true), 39, "shown in another view");
        assert_eq!(stood(still, true, true, false), 0);
        assert_eq!(stood(still, false, false, false), 0);
    }

    #[test]
    fn a_mind_makes_up_for_what_it_missed() {
        let row = Row::new();
        assert_eq!(thinks(&row, false, 0.02), Some(0.02), "nothing missed, whatever went by");
        for _ in 0..15 {
            assert_eq!(thinks(&row, true, 0.02), None);
        }
        assert!((thinks(&row, false, 0.02).unwrap() - 0.32).abs() < 1e-5);
        assert_eq!(thinks(&row, false, 0.02), Some(0.02));
        thinks(&row, true, 0.02);
        row.start(1, true);
        assert_eq!(thinks(&row, false, 0.02), Some(0.02), "nothing is owed from before a start");
    }

    /// One test for all that goes by the statics.
    #[test]
    fn turns_come_round_and_a_change_of_the_choice_starts_afresh() {
        let _alone = super::super::tests::alone();
        let id = 2 << 17 | 3;
        LOOKS.store(1000, Relaxed);
        FRESH.store(0, Relaxed);
        let row = row_of(id).unwrap();
        row.start(id, true);
        assert!(!drifts(row, id) && !waits(row, id, TURNS));
        row.away.store(true, Relaxed);
        row.still.store(SETTLED, Relaxed);
        let mut turns = [0; 2];
        for frame in 1000..1064 {
            LOOKS.store(frame, Relaxed);
            turns[0] += u32::from(!drifts(row, id));
            turns[1] += u32::from(!waits(row, id, TURNS));
        }
        assert_eq!(turns, [8, 4]);
        // After a jump all is done for two frames.
        FRESH.store(1066, Relaxed);
        for frame in 1064..1070 {
            LOOKS.store(frame, Relaxed);
            let fresh = frame < 1066;
            assert_eq!(waits(row, id, 1 << 30), !fresh, "{frame}");
        }
        assert!(row_of(3 << 17 | 3).is_none(), "no vehicle");
        assert!(row_of(2 << 17 | 1024).is_none(), "more than we have rows for");

        caipi_hle::fast_simulation::set(Some(2.0));
        assert!(!on(), "not looked over yet");
        UNDER.store(2, Relaxed);
        assert!(on());
        caipi_hle::fast_simulation::set(None);
        assert!(!on(), "from that moment, not from the next pass");
    }
}
