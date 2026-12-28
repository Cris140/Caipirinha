//! `CAIPI_RT_FAR_OBJECTS` (off by default; `1`: enabled): cars and people come into the ray-traced reflections from farther away.
//!
//! The engine takes a moving object into the ray-traced scene once its radius fills an angle from the camera, and all of it at once: its reflection
//! was not there, and in the next frame it is. The angle goes by the quality of the ray-tracing structures: 2 degrees at Low, 1.5
//! from Medium to Ultra. For a car that is about 75 and 100 m, where one sees it happen on a wet road. The engine has a fifth level with 1 degree,
//! which is about 150 m for a car; none of its settings leads there.
//!
//! Adapted from Tequila (recompdev/tequila, GPL-3.0-or-later), commit 7a1051a2.
use std::sync::atomic::{AtomicUsize, Ordering::*};

/// The jump to what fills the table, and that function: `(tier)`.
const JUMP: usize = 0x5C1_364D;
const JUMP_CODE: [u8; 5] = [0xe9, 0x5e, 0x01, 0x00, 0x00];
const FILL: usize = 0x5C1_37B0;
const _: () = assert!(JUMP + 5 + 0x15e == FILL);
/// Where the engine keeps the address of its scene, and the table in it.
const SCENE: usize = 0x852_7DC8;
const TABLE: usize = 0x140;
/// The moving objects' two in the table: those the engine marks as near and the others.
const MOVING: [usize; 2] = [9, 10];
/// The fifth level's, in degrees.
const ANGLE: f32 = 1.0;

/// What must be there as well: the function's start, the one that says where the table is, and the two places that read ours of the scene's copy.
const GUARDS: &[(usize, &[u8])] = &[
    (JUMP, &JUMP_CODE),
    (FILL, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x38, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x20]),
    (0x07B_5750, &[0x48, 0x8d, 0x81, 0x40, 0x01, 0x00, 0x00, 0xc3]),
    (0x326_208E, &[0xc5, 0x7a, 0x10, 0x86, 0xd4, 0x02, 0x00, 0x00]),
    (0x326_2126, &[0xc5, 0xfa, 0x10, 0x86, 0xd8, 0x02, 0x00, 0x00]),
];

static BASE: AtomicUsize = AtomicUsize::new(0);

/// The angle in the place of the engine's: never a larger one, and nothing that is no angle is touched.
fn farther(own: f32) -> f32 {
    if own > ANGLE { ANGLE } else { own }
}

fn enabled() -> bool {
    std::env::var("CAIPI_RT_FAR_OBJECTS")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

unsafe extern "system" fn fill(tier: u32) {
    let base = BASE.load(Acquire);
    // SAFETY: the function the jump went to, with its argument; then two numbers of the table it has just filled, on its own thread.
    unsafe {
        let original: unsafe extern "system" fn(u32) = std::mem::transmute(base + FILL);
        original(tier);
        let scene = ((base + SCENE) as *const usize).read();
        if scene == 0 {
            return;
        }
        for kind in MOVING {
            let at = (scene + TABLE + kind * 4) as *mut f32;
            at.write(farther(at.read()));
        }
    }
}

/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet.
pub(super) unsafe fn install(base: usize) {
    if !enabled() {
        return;
    }
    // SAFETY: retail build mapped at `base`.
    if let Some((rva, _)) = GUARDS
        .iter()
        .find(|(rva, code)| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) } != *code)
    {
        tracing::warn!("ray tracing: moving objects keep the engine's distance, other code at title+{rva:#x}");
        return;
    }
    BASE.store(base, Release);
    // SAFETY: by contract; a tail jump, and `fill` takes what the function it named takes.
    match unsafe { caipi_loader::jmp_site(base + JUMP, &JUMP_CODE, fill as *const () as usize) } {
        Ok(()) => tracing::info!("ray tracing: moving objects are taken in from {ANGLE} degree on, at every quality"),
        Err(why) => tracing::warn!("ray tracing: moving objects keep the engine's distance: {why}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_nearer_than_the_engine_has_it() {
        assert_eq!([2.0, 1.5, 1.0, 0.5, 0.0].map(farther), [1.0, 1.0, 1.0, 0.5, 0.0]);
        assert!(farther(f32::NAN).is_nan());
    }
}
