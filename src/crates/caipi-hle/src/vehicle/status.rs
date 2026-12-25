//! What the local player is doing, for what is shown outside the game
//! (`apps/caipi/src/discord.rs`): only read from the title's memory of build
//! 1.0.2.1, none of its code is called.
//!
//! What is read: the position is the entity's (`+0x70`, as `0x4f93c60` returns
//! it), the wanted level is component `0x4a` of the ped (`0xd01e10` finds it)
//! at `+0x5f2c`, where the title's own setter (`0x2367480`) reads the level it
//! is to change.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

const ENTITY_POSITION_OFF: u64 = 0x70;
const PED_COMP_WANTED: usize = 0x4a;
const PED_WANTED_LEVEL_OFF: u64 = 0x5f2c;
pub const MOST_STARS: u32 = 5;

/// The image, known whether or not any control is hooked.
static IMAGE: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Play {
    /// No player yet, or the title's front end is up.
    Menu,
    Paused,
    Map,
    World,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ride {
    Car,
    Quad,
    Motorbike,
    Bicycle,
    Boat,
    Train,
    Plane,
    Helicopter,
    Blimp,
}

impl Ride {
    /// By `eVehicleType`; one we do not know is a car.
    fn of(veh_type: Option<u32>) -> Self {
        match veh_type {
            Some(1) => Self::Plane,
            Some(2) => Self::Quad,
            Some(5) => Self::Helicopter,
            Some(6) => Self::Blimp,
            Some(7) => Self::Motorbike,
            Some(8) => Self::Bicycle,
            Some(9..=11) => Self::Boat,
            Some(12 | 13) => Self::Train,
            _ => Self::Car,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Status {
    pub play: Play,
    /// What the player is in, and whether they drive it.
    pub ride: Option<(Ride, bool)>,
    /// 0 to [`MOST_STARS`].
    pub wanted: u32,
    pub position: Option<[f32; 3]>,
}

/// Notes where the image is mapped, if it is the build the offsets are of.
pub fn note_image(blake3_hex: &str, base: usize) {
    if blake3_hex.to_ascii_lowercase().starts_with(BUILD_1_0_2_1) {
        IMAGE.store(base, Ordering::Release);
    }
}

/// What the player is doing now; `None` before the image is known, or when it
/// is of another build.
pub fn status() -> Option<Status> {
    let base = IMAGE.load(Ordering::Acquire);
    // SAFETY: the image of the build the offsets are of, mapped until the
    // process ends.
    (base != 0).then(|| unsafe { status_in(base, map_open()) })
}

/// # Safety
/// `base` is the mapped image of build 1.0.2.1, or a test's own of the same
/// layout.
unsafe fn status_in(base: usize, map: bool) -> Status {
    // SAFETY: `.data` globals of the build, and pointers checked one by one.
    unsafe {
        let flag = |rva: usize| *((base + rva) as *const u8) != 0;
        let player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned();
        let nowhere = Status { play: Play::Menu, ride: None, wanted: 0, position: None };
        if flag(UI_FRONTEND_ACTIVE) || !ptr_ok(player) || ((player + 0x30) as *const u8).read() != ENTITY_TYPE_PED {
            return nowhere;
        }
        let play = if map {
            Play::Map
        } else if flag(USER_PAUSE) || flag(MENU_PAUSE) || flag(SYS_PAUSE) {
            Play::Paused
        } else {
            Play::World
        };
        let handle = ((player + 0x9c) as *const u32).read_unaligned();
        let ride = vehicle_ped_is_in(base, player, handle)
            .filter(|&veh| !is_wheelchair_veh(base, veh))
            .map(|veh| (Ride::of(vehicle_model_type(veh)), is_driver_of(base, veh, player)));
        let wanted = ped_comp_with_size(base, handle, PED_COMP_WANTED)
            .filter(|&(_, size)| size >= PED_WANTED_LEVEL_OFF + 4)
            .map_or(0, |(comp, _)| ((comp + PED_WANTED_LEVEL_OFF) as *const u32).read_unaligned());
        let position = ((player + ENTITY_POSITION_OFF) as *const [f32; 3]).read_unaligned();
        Status {
            play,
            ride,
            // Anything else is not a level: no stars rather than wrong ones.
            wanted: if wanted <= MOST_STARS { wanted } else { 0 },
            position: position.iter().all(|c| c.is_finite() && c.abs() < 1.0e6).then_some(position),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block of zeroed memory as large as the image, only a few pages of
    /// which are ever touched.
    fn image() -> usize {
        use std::alloc::{Layout, alloc_zeroed};
        // SAFETY: not of size zero.
        let at = unsafe { alloc_zeroed(Layout::from_size_align(0x0ad0_0000, 0x1_0000).unwrap()) };
        assert!(!at.is_null());
        at as usize
    }

    fn put<T>(at: usize, value: T) {
        // SAFETY: inside a block of the test's own.
        unsafe { (at as *mut T).write_unaligned(value) }
    }

    /// A player on foot at `position` with `wanted` stars, in memory of the
    /// test's own; gives the player.
    fn player_in(base: usize, position: [f32; 3], wanted: u32) -> usize {
        let player = Box::leak(vec![0u64; 0x100].into_boxed_slice()).as_mut_ptr() as usize;
        put(base + LOCAL_PLAYER, player as u64);
        put(player + 0x30, ENTITY_TYPE_PED);
        put(player + 0x9c, 0x0006_0002u32);
        put(player + 0x70, position);
        let stride = 0x50usize;
        let map = Box::leak(vec![0xffffu16; stride * 4].into_boxed_slice());
        map[2 * stride + PED_COMP_WANTED] = 1;
        let pools = Box::leak(vec![0u64; stride * 2].into_boxed_slice());
        let size = 0x6000usize;
        let comps = Box::leak(vec![0u64; size * 2 / 8].into_boxed_slice()).as_mut_ptr() as usize;
        pools[PED_COMP_WANTED * 2] = comps as u64;
        pools[PED_COMP_WANTED * 2 + 1] = size as u64;
        put(comps + size + PED_WANTED_LEVEL_OFF as usize, wanted);
        put(base + PED_COMP_STRIDE, stride as u32);
        put(base + PED_COMP_MAP, map.as_ptr() as u64);
        put(base + PED_COMP_POOLS, pools.as_ptr() as u64);
        player
    }

    #[test]
    fn the_state_is_read_where_the_title_keeps_it() {
        let base = image();
        // SAFETY: memory laid out as the title's.
        let read = |map| unsafe { status_in(base, map) };
        let nowhere = Status { play: Play::Menu, ride: None, wanted: 0, position: None };
        assert_eq!(read(false), nowhere);
        let player = player_in(base, [1740.5, -226.9, 8.9], 3);
        let world = Status { play: Play::World, ride: None, wanted: 3, position: Some([1740.5, -226.9, 8.9]) };
        assert_eq!(read(false), world);
        assert_eq!(read(true), Status { play: Play::Map, ..world });
        put(base + USER_PAUSE, 1u8);
        assert_eq!(read(false), Status { play: Play::Paused, ..world });
        put(base + UI_FRONTEND_ACTIVE, 1u8);
        assert_eq!(read(false), nowhere);
        put(base + UI_FRONTEND_ACTIVE, 0u8);
        put(base + USER_PAUSE, 0u8);
        put(player + 0x70, [f32::NAN, 0.0, 0.0]);
        assert_eq!(read(false).position, None);
    }

    #[test]
    fn a_level_there_is_not_shows_no_stars() {
        let base = image();
        player_in(base, [0.0; 3], 6);
        // SAFETY: memory laid out as the title's.
        assert_eq!(unsafe { status_in(base, false) }.wanted, 0);
    }

    #[test]
    fn another_build_is_not_read() {
        note_image("00ff", 0x1_0000);
        assert_eq!(IMAGE.load(Ordering::Acquire), 0);
    }

    #[test]
    fn rides_go_by_the_titles_types() {
        let of = |t| Ride::of(Some(t));
        assert_eq!([of(0), of(1), of(2), of(5), of(6)], [Ride::Car, Ride::Plane, Ride::Quad, Ride::Helicopter, Ride::Blimp]);
        assert_eq!([of(7), of(8), of(10), of(13), of(77)], [Ride::Motorbike, Ride::Bicycle, Ride::Boat, Ride::Train, Ride::Car]);
        assert_eq!(Ride::of(None), Ride::Car);
    }
}
