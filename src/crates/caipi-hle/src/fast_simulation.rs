//! The choice of the option `fast_simulation`
//! (`CAIPI_FAST_SIMULATION=off|hidden|full`): what the title may update less
//! often than it does. What does it is in `apps/caipi` (`fast_simulation`);
//! here is only what the menu, the settings file and the hooks share.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

/// How much of the simulation is slowed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    /// Everything as the title does it.
    #[default]
    Off = 0,
    /// Only what is neither seen nor close.
    Hidden = 1,
    /// Also what is seen but far, small or still.
    Full = 2,
}

impl Mode {
    fn of(value: Option<f64>) -> Mode {
        match value {
            Some(1.0) => Mode::Hidden,
            Some(2.0) => Mode::Full,
            _ => Mode::Off,
        }
    }
}

/// What the player chose, whether or not the hooks are there to do it.
static ASKED: AtomicU8 = AtomicU8::new(Mode::Off as u8);
static PLACED: AtomicBool = AtomicBool::new(false);
/// Whether the sound pass was given a clock of its own, which is done only
/// before the title runs.
static SOUND: AtomicBool = AtomicBool::new(false);
static MISSING: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Sets the choice, from the next call of each hook on (`None`: off).
pub fn set(value: Option<f64>) {
    ASKED.store(Mode::of(value) as u8, Relaxed);
}

/// The choice now.
#[inline]
pub fn mode() -> Mode {
    match ASKED.load(Relaxed) {
        1 => Mode::Hidden,
        2 => Mode::Full,
        _ => Mode::Off,
    }
}

/// Tells the menu what was put into the title: `any` of the parts, the parts
/// `missing`, and whether the `sound` pass can be slowed in this run.
pub fn placed(any: bool, missing: Vec<&'static str>, sound: bool) {
    PLACED.store(any, Relaxed);
    SOUND.store(sound, Relaxed);
    *MISSING.lock().unwrap_or_else(|e| e.into_inner()) = missing;
}

/// What the menu says under the option, empty with nothing to say.
pub fn status() -> String {
    let missing = MISSING.lock().unwrap_or_else(|e| e.into_inner()).join(", ");
    told(mode(), PLACED.load(Relaxed), &missing, SOUND.load(Relaxed))
}

fn told(mode: Mode, placed: bool, missing: &str, sound: bool) -> String {
    if !placed {
        return "Fast Simulation hooks are unavailable for this build.".to_owned();
    }
    if !missing.is_empty() {
        return format!("Left as the title has them: {missing}.");
    }
    if mode == Mode::Full && !sound {
        return "On now; the sound pass is slowed only when the game starts with Full.".to_owned();
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_of_the_menu_is_one_of_three_modes() {
        for (value, mode) in [
            (None, Mode::Off),
            (Some(0.0), Mode::Off),
            (Some(1.0), Mode::Hidden),
            (Some(2.0), Mode::Full),
            (Some(3.0), Mode::Off),
            (Some(f64::NAN), Mode::Off),
        ] {
            assert_eq!(Mode::of(value), mode, "{value:?}");
        }
    }

    #[test]
    fn the_menu_says_what_does_not_work() {
        assert!(told(Mode::Off, false, "", false).contains("unavailable"));
        assert!(told(Mode::Hidden, true, "effects", true).contains("effects"));
        assert!(told(Mode::Full, true, "", false).contains("sound"));
        assert_eq!(told(Mode::Full, true, "", true), "");
        assert_eq!(told(Mode::Hidden, true, "", false), "");
        assert_eq!(told(Mode::Off, true, "", false), "");
    }
}
