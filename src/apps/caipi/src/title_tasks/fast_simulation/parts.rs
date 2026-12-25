//! `parts` (`Full` alone): the animations of vehicles and the title's loose
//! objects.
//!
//! Two passes of the title's choose, in every frame, which vehicles and which
//! objects are updated in it. The hooks let each pass choose, and then have
//! some that were chosen wait one frame more, until enough time has gone by:
//! vehicles past 25 metres, objects past 20 that are small in the picture, and
//! those neither the camera nor the fourth view shows. The title counts the
//! time they wait and gives it to their next update. What it updates in every
//! frame by its own marks, and vehicles somebody needs, are left alone.

use super::count::{OBJECTS, VEHICLE_PARTS};
use super::distant::FAR_AWAY;
use super::*;

/// Below this part of the picture's height an object is small, and below
/// this one it is faint.
const SMALL: f32 = 0.05;
const FAINT: f32 = 0.02;
/// Metres past which an object may be faint, at most, by its size.
const FAINT_RADIUS: f32 = 10.0;
const NEAR_OBJECT: f32 = 20.0;
const NEAR_VEHICLE: f32 = 25.0;
const DEGREES: f32 = 57.295_78;
/// Updates a second of what the title has at a lower level already, of the
/// same far away, and of what is faint.
const FAR_HERTZ: f32 = 20.0;
const FARTHER_HERTZ: f32 = 8.0;
const FAINT_HERTZ: f32 = 15.0;
/// The views an object that is not faint shows in.
const CAMERAS: u32 = 0b1001;

const VEHICLES: usize = 0x099a_ad80;
const LOOSE: usize = 0x099a_af30;

const VEHICLES_OF: usize = 0x003a_d8b0;
const OBJECTS_OF: usize = 0x003a_d9b0;
const PINNED_OF: usize = 0x04ed_a390;
type Pass = unsafe extern "win64" fn();
type Radius = unsafe extern "win64" fn(*const u8, *mut Centre) -> f32;
type Lookup = unsafe extern "win64" fn(u32) -> *const u8;

#[repr(C, align(16))]
struct Centre([f32; 4]);

static FRAMES: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

/// How the camera looks, and the seconds, by the game's clock, some must have
/// waited to be updated.
struct Look {
    zoom: f32,
    angle: f32,
    step: f32,
    every: u32,
    far: f32,
    farther: f32,
    faint: f32,
}

impl Look {
    /// `step` is the length of a frame, and `game` the same by the game's
    /// clock.
    fn new(step: f32, game: f32, angle: f32) -> Option<Look> {
        if step <= 0.0 || !(1.0..179.0).contains(&angle) {
            return None;
        }
        let whole = |hertz: f32| (1.0 / (step * hertz)).round() * game;
        Some(Look {
            zoom: zoom(angle),
            angle,
            step: game,
            every: u32::from(periods(step)[0]),
            far: whole(FAR_HERTZ),
            farther: whole(FARTHER_HERTZ),
            faint: whole(FAINT_HERTZ),
        })
    }

    /// # Safety
    /// As [`player`]'s.
    unsafe fn now() -> Option<Look> {
        let step = step();
        // SAFETY: by contract.
        unsafe { Look::new(step, scaled(step), angle()) }
    }

    /// Whether what waited `waited` seconds has not waited for `whole` yet.
    fn early(&self, waited: f32, whole: f32) -> bool {
        waited < whole - self.step * 0.5
    }

    /// Whether what is updated 30 times a second waits in the frame `turn`.
    fn waits(&self, turn: u32, waited: f32) -> bool {
        !turn.is_multiple_of(self.every) && waited < (self.every as f32 + 1.25) * self.step
    }

    /// The part of the picture's height something of `radius` metres takes,
    /// `apart` metres away.
    fn height(&self, radius: f32, apart: f32) -> f32 {
        2.0 * radius / apart * DEGREES / self.angle
    }
}

/// # Safety
/// It is an entity.
unsafe fn radius(entity: *const u8) -> f32 {
    // SAFETY: by contract: the method at 0x218, which also gives the centre.
    unsafe {
        let radius: Radius = read(read(entity, 0), 0x218);
        radius(entity, &mut Centre([0.0; 4])).max(0.0)
    }
}

/// Stands for the title's choice of the vehicles.
unsafe extern "win64" fn vehicles() {
    // SAFETY: the title's own call, of its function at `VEHICLES_OF`; the
    // pool's components, as that finds them.
    unsafe {
        own::<Pass>(VEHICLES_OF)();
        if mode() != Mode::Full {
            return;
        }
        let frame = FRAMES[0].fetch_add(1, Relaxed);
        let Some(look) = Look::now() else { return };
        each(VEHICLES, |slot, vehicle| {
            let entity = entity_of(vehicle).cast_const();
            let director: *const u8 = read(vehicle, 0x30);
            if entity.is_null() || director.is_null() {
                return;
            }
            let rate = rate_of(director);
            if rate.is_null()
                || read::<u8>(rate, 0x119) & 0x18 != 0
                || read::<u8>(rate, 0x116) != 0
                || read::<u8>(rate, 0x11a) & 8 == 0
            {
                return;
            }
            let waited: f32 = read(rate, 0x10c);
            let past = |metres: f32| {
                let metres = metres * look.zoom;
                distance_squared(entity, camera()) > metres * metres
            };
            let wait = if read::<u8>(rate, 0x114) > 1 {
                look.early(waited, look.far) || look.early(waited, look.farther) && past(FAR_AWAY)
            } else {
                look.waits(frame.wrapping_add(slot), waited) && past(NEAR_VEHICLE)
            };
            let wait = wait && {
                let pinned = own::<Lookup>(PINNED_OF)(read(entity, 0x9c));
                pinned.is_null() || read::<u32>(pinned, 0x24) == 0
            };
            if wait {
                rate.add(0x116).write(1);
                VEHICLE_PARTS.skipped(seen_by(entity) != 0);
            } else {
                VEHICLE_PARTS.ran();
            }
        });
    }
}

/// Stands for the title's choice of the objects.
unsafe extern "win64" fn objects() {
    // SAFETY: as `vehicles`', of the function at `OBJECTS_OF`.
    unsafe {
        own::<Pass>(OBJECTS_OF)();
        if mode() != Mode::Full {
            return;
        }
        let frame = FRAMES[1].fetch_add(1, Relaxed);
        let Some(look) = Look::now() else { return };
        each(LOOSE, |slot, object| {
            let entity = entity_of(object).cast_const();
            if entity.is_null() || read::<*const u8>(object, 0x30).is_null() {
                return;
            }
            let flags = read::<u8>(object, 0x1da);
            if flags & 1 != 0 || flags & 2 == 0 || read::<u8>(object, 0x1d9) != 0 {
                return;
            }
            let waited: f32 = read(object, 0x1d4);
            let apart = || distance_squared(entity, camera()).sqrt();
            let small = || {
                let apart = apart();
                apart > NEAR_OBJECT * look.zoom && look.height(radius(entity), apart) < SMALL
            };
            let faint = || {
                let apart = apart();
                apart > NEAR_OBJECT * look.zoom && {
                    let radius = radius(entity);
                    radius < FAINT_RADIUS && (look.height(radius, apart) < FAINT || seen_by(entity) & CAMERAS == 0)
                }
            };
            let wait = if read::<u8>(object, 0x1d8) > 1 {
                look.early(waited, look.far)
            } else {
                look.waits(frame.wrapping_add(slot), waited) && small()
            };
            if wait || look.early(waited, look.faint) && faint() {
                object.add(0x1d9).write(1);
                OBJECTS.skipped(seen_by(entity) != 0);
            } else {
                OBJECTS.ran();
            }
        });
    }
}

pub(super) const CODE: &[Code] = &[
    Code(0x010a_c500, 0x010a_c9e7, "d230a080de39253e63de6532bab9b8ebf8b68d735335a03c63f1f10b1bdb6c76"),
    Code(0x0111_3390, 0x0111_3931, "d7985feb4b042b90a9262d723f6d70906abe84a2d5bdcae0c8e8cca96cfc9391"),
    Code(0x03d1_5bc0, 0x03d1_5ea4, "701edd2bf93b21ca820d28ce28a9eaf58e1b0534ced78fcbd39efdd25067097d"),
    Code(0x03ae_2100, 0x03ae_21be, "3a782dea38146bdcc716947db29d5d64259335bc5b79d882cfbfeef911b4ce90"),
    Code(0x04f2_b0e0, 0x04f2_b108, "0931422d6b9f09d049373fe8e4e6cfa1a709e1ee2ec6af0dd9a76892c15c9ca0"),
    Code(0x053d_3cd0, 0x053d_3cd9, "5a3c06e3b463f7655f7562e2fdf18c37ab396c467e94b7c45ebd6fd80ffc6ec6"),
    Code(PINNED_OF, 0x04ed_a3f5, "f8a4238d592edcc798a054f67caaf713cafbe3e866defca44b9e58bd58219e6a"),
];

/// # Safety
/// As [`redirect`]'s.
pub(super) unsafe fn place(base: usize) -> Result<(), String> {
    let calls = [
        Call { at: 0x003a_d8a4, to: VEHICLES_OF, with: vehicles as *const () as usize },
        Call { at: 0x003a_d9a4, to: OBJECTS_OF, with: objects as *const () as usize },
    ];
    // SAFETY: by contract.
    unsafe { redirect(base, &calls) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_waits_is_updated_in_its_time() {
        assert!(Look::new(0.0, 0.0, 50.0).is_none());
        assert!(Look::new(0.02, 0.02, 0.5).is_none() && Look::new(0.02, 0.02, f32::NAN).is_none());
        let look = Look::new(0.01, 0.01, 50.0).unwrap();
        assert_eq!(look.every, 3);
        // At 100 frames a second: 5 frames of 20 a second, 13 of 8, 7 of 15.
        assert!(look.early(0.04, look.far) && !look.early(0.05, look.far));
        assert!(look.early(0.12, look.farther) && !look.early(0.13, look.farther));
        assert!(look.early(0.06, look.faint) && !look.early(0.07, look.faint));
        for turn in 0..9 {
            assert_eq!(look.waits(turn, 0.01), turn % 3 != 0);
            assert!(!look.waits(turn, 0.05), "waited for longer already");
        }
        // When the game's clock runs at half speed the waits are as many frames.
        let slow = Look::new(0.01, 0.005, 50.0).unwrap();
        assert!(slow.early(0.02, slow.far) && !slow.early(0.025, slow.far));
    }

    #[test]
    fn size_goes_by_distance_and_angle() {
        let wide = Look::new(0.02, 0.02, 50.0).unwrap();
        let narrow = Look::new(0.02, 0.02, 10.0).unwrap();
        assert!(wide.height(0.3, 20.0) < SMALL && wide.height(0.3, 10.0) > SMALL);
        assert!((narrow.height(0.3, 100.0) - wide.height(0.3, 20.0)).abs() < 1e-6);
        assert_eq!((wide.zoom, narrow.zoom), (1.0, 5.0));
    }
}
