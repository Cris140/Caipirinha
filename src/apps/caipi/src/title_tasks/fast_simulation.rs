//! Fast Simulation: the option `fast_simulation` of the menu
//! (`CAIPI_FAST_SIMULATION=off|hidden|full`, off unless chosen).
//!
//! It changes what the title does, which none of `CAIPI_TITLE_TASKS` may:
//! people and vehicles are updated less often than the title would, to spare
//! the processors in the city. How many there are stays the title's.
//!
//! - `Hidden`: only what no camera sees (none of the four views the title
//!   marks an entity for) and is far from the player and from the camera.
//! - `Full`: the whole set of the code this is adapted from, with what is seen
//!   but far, small or still.
//!
//! | part | Hidden | Full |
//! |---|---|---|
//! | `people` ([`levels`], [`crowd`], [`unwatched`]) | unseen for more than 8 frames, over 60 m, nobody who fights | unseen, over 25 m; seen, over 16 m |
//! | `effects` ([`effects`]) | of vehicles unseen and over 25 m | of vehicles the main camera does not see |
//! | `vehicles` ([`vehicles`]) | unseen and over 65 m | also still ones, seen or not |
//! | `drivers` ([`drivers`]) | of vehicles unseen and over 65 m | over 15 m |
//! | `parts` ([`parts`]) | | small or far objects, far vehicles |
//! | `distant` ([`distant`]) | | far vehicles' poses, far models' materials |
//! | `textures` ([`textures`]) | | "no" answers kept for 2 to 9 frames |
//! | `sound` ([`sound`]) | | the title's side of the sound at 30 Hz |
//!
//! The hooks go in before the title runs, whatever is chosen, as the choice
//! changes while it runs; with the option off each calls the title's own
//! function and nothing else. What they had changed of the title's state goes
//! back to it: see each file. `sound` alone is put in only when the run starts
//! with `Full`: it aims 77 reads inside the title's code at a clock of ours,
//! and they stay so to the end of the run.
//!
//! None of it is part of `CAIPI_TITLE_TASKS`. What each part skipped is said in the
//! log every ten seconds ([`count`]).
//!
//! Adapted from GPL-3.0 code that has it as one option set at the start; the
//! four views, the distances and the groups of `Hidden`, and turning it off,
//! are ours.

use std::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering::Relaxed};

use caipi_hle::fast_simulation::{self as option, Mode, mode};
use caipi_loader::{Change, patch_all, place_stub, transfer};

use super::{Code, TITLE_IMAGE_BLAKE3, jump, same};

mod count;
mod crowd;
mod distant;
mod drivers;
mod effects;
mod levels;
mod parts;
mod sound;
mod textures;
mod unwatched;
mod vehicles;

#[cfg(test)]
mod tests;

/// Kinds of entity, as the title numbers them.
const VEHICLE: u8 = 2;
const PED: u8 = 3;
/// Side of the cells an entity's place is counted from, in metres.
const SECTOR: f32 = 32.0;
/// The views an entity is marked for, one bit each; the first is the main
/// camera's.
const VIEWS: u32 = 0xf;
const CAMERA: u32 = 1;

/// Frames since the title started, and the same for its render side.
const FRAME: usize = 0x0abb_ef44;
const TURN: usize = 0x0a94_378c;
/// Seconds of the last frame, by the clock and by the game's.
const REAL_STEP: usize = 0x0a94_3774;
const GAME_STEP: usize = 0x0abb_ef4c;
const PLAYER: usize = 0x0ab5_6e38;
const VIEW: usize = 0x0a02_cf00;
const VIEWED: usize = 0x0ab7_5fb0;
/// Which of a director's rows of slots counts now.
const SLOTS_NOW: usize = 0x0abb_e8d0;
/// The slot of a director that holds nothing.
const NO_SLOT: u8 = 0x1e;

/// Where the title's image is mapped; set before a hook is placed.
static BASE: AtomicUsize = AtomicUsize::new(0);

/// The address of `rva` in the image.
#[inline(always)]
fn at(rva: usize) -> usize {
    BASE.load(Relaxed) + rva
}

/// The title's function at `rva`.
///
/// # Safety
/// `F` is its type.
#[inline(always)]
unsafe fn own<F: Copy>(rva: usize) -> F {
    const { assert!(size_of::<F>() == size_of::<usize>()) };
    // SAFETY: by contract; the image stays mapped.
    unsafe { std::mem::transmute_copy(&at(rva)) }
}

/// A global of the title's.
///
/// # Safety
/// It has one of `T` at `rva`.
#[inline(always)]
unsafe fn global<T: Copy>(rva: usize) -> T {
    // SAFETY: by contract.
    unsafe { (at(rva) as *const T).read_volatile() }
}

/// # Safety
/// There is a `T` `offset` bytes from `from`.
#[inline(always)]
unsafe fn read<T: Copy>(from: *const u8, offset: usize) -> T {
    // SAFETY: by contract.
    unsafe { from.add(offset).cast::<T>().read_unaligned() }
}

/// The entity a component belongs to (its low bits are flags).
///
/// # Safety
/// `component` is one of the title's.
#[inline(always)]
unsafe fn entity_of(component: *const u8) -> *mut u8 {
    // SAFETY: by contract.
    unsafe { (read::<usize>(component, 8) & !15) as *mut u8 }
}

/// The player's entity; null before there is one.
///
/// # Safety
/// The image is the title's.
unsafe fn player() -> *const u8 {
    // SAFETY: by contract.
    unsafe { global(PLAYER) }
}

/// The main camera, which holds its place where an entity does.
fn camera() -> *const u8 {
    at(VIEW) as *const u8
}

/// The main camera's angle, in degrees.
///
/// # Safety
/// As [`player`]'s.
unsafe fn angle() -> f32 {
    // SAFETY: by contract.
    unsafe { read(camera(), 0x90) }
}

/// How much closer the main camera brings things than the usual one does.
fn zoom(angle: f32) -> f32 {
    const WIDE: f32 = 50.0;
    (WIDE / angle).max(1.0)
}

/// # Safety
/// Both are entities, or the camera.
unsafe fn distance_squared(a: *const u8, b: *const u8) -> f32 {
    // SAFETY: by contract: a place in its cell, and the cell.
    unsafe {
        let within = [read::<[f32; 3]>(a, 0x70), read::<[f32; 3]>(b, 0x70)];
        let sector = [read::<[i16; 2]>(a, 0x7c), read::<[i16; 2]>(b, 0x7c)];
        let mut apart = 0.0;
        for i in 0..3 {
            let mut along = within[0][i] - within[1][i];
            if i < 2 {
                along += (f32::from(sector[0][i]) - f32::from(sector[1][i])) * SECTOR;
            }
            apart += along * along;
        }
        apart
    }
}

/// How far, squared, `entity` is from the player or from the main camera,
/// whichever is closer: a scripted camera may be far from the player.
///
/// # Safety
/// Both are entities.
unsafe fn nearest_squared(entity: *const u8, player: *const u8) -> f32 {
    // SAFETY: by contract.
    unsafe { distance_squared(entity, player).min(distance_squared(entity, camera())) }
}

/// The four marks of the entity `id` in the table of its kind.
///
/// # Safety
/// `marks` is that table.
unsafe fn marks_of(marks: *const u32, id: u32) -> u32 {
    let index = id as usize & 0x1_ffff;
    // SAFETY: the table has four bits for every entity of the kind.
    unsafe { marks.add(index / 8).read_volatile() >> (index % 8 * 4) & VIEWS }
}

/// Which of the four views see `entity`; all, if the title does not say.
///
/// # Safety
/// It is an entity.
unsafe fn seen_by(entity: *const u8) -> u32 {
    // SAFETY: by contract; a kind's table is null or whole.
    unsafe {
        let kind = usize::from(read::<u8>(entity, 0x30) & 31);
        let marks: *const u32 = global(VIEWED + kind * 16);
        if marks.is_null() { VIEWS } else { marks_of(marks, read(entity, 0x9c)) }
    }
}

/// Where the title keeps how often what `director` directs is updated, or
/// null.
///
/// # Safety
/// It is one of the title's directors.
unsafe fn rate_of(director: *const u8) -> *mut u8 {
    // SAFETY: by contract: six slots a row, of the objects from 0xa0 on.
    unsafe {
        let first = director.add(0x18 + usize::from(global::<u8>(SLOTS_NOW)) * 6);
        for i in 0..6 {
            let slot = first.add(i).read();
            if slot != NO_SLOT {
                return read(director, 0xa0 + usize::from(slot) * 8);
            }
        }
        std::ptr::null_mut()
    }
}

/// The length of a frame, smoothed; 0 while the option is off.
static STEP: AtomicU32 = AtomicU32::new(0);
static PERIODS: [AtomicU8; 2] = [const { AtomicU8::new(1) }; 2];

/// Takes the length of one more frame into [`step`].
fn advance(step: f32) -> f32 {
    let step = step.clamp(0.002, 0.1);
    let held = f32::from_bits(STEP.load(Relaxed));
    let smooth = if held > 0.0 { held + (step - held) * 0.05 } else { step };
    STEP.store(smooth.to_bits(), Relaxed);
    smooth
}

fn step() -> f32 {
    f32::from_bits(STEP.load(Relaxed))
}

/// Forgets the smoothed length: the next frame starts it again.
fn forget_step() {
    if STEP.load(Relaxed) != 0 {
        STEP.store(0, Relaxed);
    }
}

/// `step` seconds by the game's clock, which may run slower.
///
/// # Safety
/// As [`player`]'s.
unsafe fn scaled(step: f32) -> f32 {
    // SAFETY: by contract.
    let (game, real) = unsafe { (global::<f32>(GAME_STEP), global::<f32>(REAL_STEP)) };
    if real > 0.0 { step * (game / real).clamp(0.02, 1.0) } else { step }
}

/// Every how many frames of `step` seconds 30 and 15 times a second are.
fn periods(step: f32) -> [u8; 2] {
    steady(&PERIODS, [30.0, 15.0], step)
}

/// Every how many frames each of `hertz` is; `held` keeps the last answer
/// until the right one is well past it, as each change of it moves everybody.
fn steady<const N: usize>(held: &[AtomicU8; N], hertz: [f32; N], step: f32) -> [u8; N] {
    std::array::from_fn(|i| {
        let wanted = 1.0 / (step * hertz[i]);
        let kept = held[i].load(Relaxed);
        if (wanted - f32::from(kept)).abs() <= 0.65 {
            return kept;
        }
        let period = wanted.round().clamp(1.0, 63.0) as u8;
        held[i].store(period, Relaxed);
        period
    })
}

/// A pool of components: which of its places are taken stands beside it.
#[repr(C)]
struct Pool {
    items: *mut u8,
    stride: u32,
    capacity: u32,
    _used: [u8; 0x18],
    states: *const u32,
    live: u32,
}

const _: () = {
    assert!(std::mem::offset_of!(Pool, capacity) == 0xc);
    assert!(std::mem::offset_of!(Pool, states) == 0x28);
    assert!(std::mem::offset_of!(Pool, live) == 0x30);
};

/// Visits every component in the pool the global at `rva` points to.
///
/// # Safety
/// There is one, or null.
unsafe fn each(rva: usize, mut visit: impl FnMut(u32, *mut u8)) {
    // SAFETY: by contract.
    unsafe {
        let pool: *const Pool = global(rva);
        if pool.is_null() || (*pool).items.is_null() || (*pool).states.is_null() {
            return;
        }
        let pool = &*pool;
        for slot in 0..pool.capacity.min(0x1_ffff) {
            if !pool.states.add(slot as usize).read() & pool.live == 0 {
                visit(slot, pool.items.add(slot as usize * pool.stride as usize));
            }
        }
    }
}

/// A direct call at `at` of the title's function at `to`, which shall be of
/// `with`.
struct Call {
    at: usize,
    to: usize,
    with: usize,
}

/// Changes for [`patch_all`] that make `calls` call what they name.
fn redirected(base: usize, calls: &[Call]) -> Result<Vec<Change>, String> {
    calls
        .iter()
        .map(|call| {
            let at = base + call.at;
            let relay = place_stub(at, &jump(call.with))?;
            Ok(Change { at, old: transfer(0xe8, at, 5, base + call.to)?, new: transfer(0xe8, at, 5, relay)? })
        })
        .collect::<Result<_, caipi_loader::DetourError>>()
        .map_err(|e| e.to_string())
}

/// Makes all of `calls`, or none, call what they name.
///
/// # Safety
/// `base` is where the title's image is mapped, it held the code the calls
/// are of, no thread of its runs, and each `with` has the type of the function
/// it stands for.
unsafe fn redirect(base: usize, calls: &[Call]) -> Result<(), String> {
    // SAFETY: by contract; what stands at each place is compared before.
    unsafe { patch_all(&redirected(base, calls)?).map_err(|e| e.to_string()) }
}

/// What is slowed, on its own: one is left out where its code is not the
/// title's as we know it.
struct Part {
    name: &'static str,
    /// Whether it needs the first part, which measures the frames.
    needs: bool,
    /// The code it goes by.
    code: &'static [&'static [Code]],
    /// Changes the calls, or entries, once the image is known to hold it.
    place: unsafe fn(usize) -> Result<(), String>,
}

const PARTS: [Part; 8] = [
    Part { name: "people", needs: false, code: &[crowd::CODE, unwatched::CODE], place: crowd::place },
    Part { name: "effects", needs: false, code: &[effects::CODE], place: effects::place },
    Part { name: "vehicles", needs: false, code: &[vehicles::CODE, vehicles::JOBS], place: vehicles::place },
    Part { name: "drivers", needs: true, code: &[drivers::CODE], place: drivers::place },
    Part { name: "parts", needs: true, code: &[parts::CODE], place: parts::place },
    Part { name: "distant", needs: false, code: &[distant::CODE], place: distant::place },
    Part { name: "textures", needs: false, code: &[textures::CODE], place: textures::place },
    Part { name: SOUND, needs: true, code: &[sound::CODE], place: sound::place },
];
const SOUND: &str = "sound";

impl Part {
    /// Whether the image holds the code it goes by.
    ///
    /// # Safety
    /// As [`same`]'s.
    unsafe fn holds(&self, base: usize) -> Result<(), String> {
        // SAFETY: by contract.
        self.code.iter().try_for_each(|code| unsafe { same(base, code) })
    }
}

/// The parts, and whether the image held the code of each: found before
/// anything else changes the title's code, as others change some of it too.
pub struct Compared {
    base: usize,
    held: Option<[Result<(), String>; PARTS.len()]>,
}

/// Compares the title's code with what the parts go by. Call before anything
/// of `CAIPI_TITLE_TASKS` and `title_prefetch` is placed; it changes nothing.
pub fn compare(blake3_hex: &str, base: usize) -> Compared {
    // SAFETY: the original image, by its hash.
    let held = (blake3_hex == TITLE_IMAGE_BLAKE3).then(|| PARTS.each_ref().map(|part| unsafe { part.holds(base) }));
    Compared { base, held }
}

impl Compared {
    /// Places the hooks. Call once, before any title thread runs, and after
    /// what else compares the title's code by hash.
    pub fn install(self) {
        let Some(held) = self.held else {
            option::placed(false, Vec::new(), false);
            if mode() != Mode::Off {
                tracing::warn!("Fast Simulation: unknown title hash, everything stays the title's");
            }
            return;
        };
        BASE.store(self.base, Relaxed);
        let (mut ours, mut missing) = (Vec::new(), Vec::new());
        for (part, held) in PARTS.iter().zip(held) {
            // What aims the title's code at a clock of ours goes in only where
            // asked for from the start, so that a run with the option off is
            // the title's.
            if part.name == SOUND && mode() != Mode::Full {
                continue;
            }
            let ready = held.and_then(|()| {
                let measured = !part.needs || ours.contains(&PARTS[0].name);
                measured.then_some(()).ok_or_else(|| "it needs people".to_owned())
            });
            // SAFETY: the original image held the code; no title thread runs
            // yet.
            match ready.and_then(|()| unsafe { (part.place)(self.base) }) {
                Ok(()) => ours.push(part.name),
                Err(error) => {
                    tracing::warn!(error, "Fast Simulation: {} stays the title's", part.name);
                    missing.push(part.name);
                }
            }
        }
        tracing::info!(
            now = ?mode(),
            parts = ours.join(","),
            "Fast Simulation: the title's updates can be spared (CAIPI_FAST_SIMULATION)"
        );
        option::placed(!ours.is_empty(), missing, ours.contains(&SOUND));
        count::start();
    }
}
