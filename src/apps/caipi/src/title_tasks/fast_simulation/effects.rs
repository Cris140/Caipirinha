//! `effects`: what a vehicle gives off (0x4ec11e0), one frame in four.
//!
//! The title runs the larger half of the work only in one frame of four, by
//! the vehicle's phase, but goes over the rest in every frame. For a vehicle
//! out of view all of it is left to that one frame.
//!
//! `Full` asks the main camera only, so that a mirror may show it;
//! `Hidden` asks all four views, and leaves what is within 25 metres of the
//! player or the camera alone, as smoke drifts into view.

use super::count::EFFECTS;
use super::*;

const TURNS: u32 = 4;
const NEAR: f32 = 25.0;

const EFFECTS_OF: usize = 0x04ec_11e0;
type Update = unsafe extern "win64" fn(*const u8);

/// Whether the effects of a vehicle wait: `turn` is the frame and its phase,
/// `views` see it, and it is `apart` metres away, squared.
fn waits(mode: Mode, turn: u32, views: u32, apart: impl FnOnce() -> f32) -> bool {
    !turn.is_multiple_of(TURNS)
        && match mode {
            Mode::Off => false,
            Mode::Hidden => views == 0 && apart() > NEAR * NEAR,
            Mode::Full => views & CAMERA == 0,
        }
}

unsafe extern "win64" fn update(effects: *const u8) {
    // SAFETY: the title's own call, of its function at `EFFECTS_OF`, for a
    // component of a vehicle.
    unsafe {
        let mode = mode();
        if mode != Mode::Off {
            let entity = entity_of(effects).cast_const();
            let player = player();
            if !entity.is_null() && !player.is_null() {
                let turn = global::<u32>(TURN).wrapping_add(read(entity, 0xf8));
                let views = seen_by(entity);
                if waits(mode, turn, views, || nearest_squared(entity, player)) {
                    return EFFECTS.skipped(views != 0);
                }
            }
            EFFECTS.ran();
        }
        own::<Update>(EFFECTS_OF)(effects);
    }
}

pub(super) const CODE: &[Code] =
    &[Code(0x04ec_12d0, 0x04ec_12fd, "da348628d61b4c6abcaa610928acaf4cbb2b429ff5996d3fe8a06710d11afaf0")];

/// # Safety
/// As [`redirect`]'s.
pub(super) unsafe fn place(base: usize) -> Result<(), String> {
    let calls = [0x03d9_0aa8, 0x03d9_0af9, 0x03d9_0c81, 0x03d9_0ccb, 0x03d9_0e2a, 0x03d9_0e7a]
        .map(|at| Call { at, to: EFFECTS_OF, with: update as *const () as usize });
    // SAFETY: by contract.
    unsafe { redirect(base, &calls) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effects_wait_out_of_view_three_frames_of_four() {
        let near = || 24.0 * 24.0;
        let far = || 26.0 * 26.0;
        for turn in 0..8 {
            let off_turn = turn % 4 != 0;
            assert!(!waits(Mode::Off, turn, 0, far));
            assert_eq!(waits(Mode::Hidden, turn, 0, far), off_turn);
            assert!(!waits(Mode::Hidden, turn, 0, near));
            // Any of the four views, a mirror's too.
            for views in 1..16 {
                assert!(!waits(Mode::Hidden, turn, views, far), "{views}");
                assert_eq!(waits(Mode::Full, turn, views, near), off_turn && views & 1 == 0, "{views}");
            }
        }
    }
}
