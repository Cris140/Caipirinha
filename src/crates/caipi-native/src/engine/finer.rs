//! Sharper textures (`CAIPI_SHARPER_TEXTURES=1`, opt-in, off by default).
//!
//! Which levels of a texture the engine loads goes by how large the thing is in the picture *as it is drawn*. Under an upscaler that is smaller than
//! the screen, while the samplers read finer levels for it: those are not there then. The engine has a scale for just that (`scales[2]`), but every
//! quality of its texture streaming turns it off and takes `1.0` in its place ([`SCALE`]). That `1.0` becomes a scale up to `2.0` (one finer mip level).
//!
//! Also from 28 m/s (~100 km/h) on, the engine holds back texture upgrades. The speed comparison ([`SPEED`]) reads an unreachable threshold so high-speed
//! driving keeps streaming sharp textures.
//!
//! Adapted from Tequila (recompdev/tequila, commit 50267a52) and Darner (b71ed85, GPL-3.0-or-later).

/// `vmovss xmm0, [1.0]` in what the engine does once a frame for its scales.
const SCALE: usize = 0xB1_8F8C;
const CODE: [u8; 8] = [0xc5, 0xfa, 0x10, 0x05, 0x44, 0xdf, 0x4a, 0x05];
/// `vucomiss xmm0, [the speed]` in the function that holds back a texture which would get finer.
const SPEED: usize = 0x4FC_AB68;
const SPEED_CODE: [u8; 8] = [0xc5, 0xf8, 0x2e, 0x05, 0xc0, 0xcc, 0x90, 0x04];
/// The engine's own speed threshold (28 m/s).
const ITS_SPEED: usize = 0x98D_7830;
const _: () = assert!(SPEED + 8 + 0x490_ccc0 == ITS_SPEED);
const NOBODY_S: f32 = 1.0e9;
const MOST: f32 = 2.0;

fn requested_scale() -> Option<f32> {
    let raw = std::env::var("CAIPI_SHARPER_TEXTURES").ok()?;
    let v = raw.trim().to_ascii_lowercase();
    match v.as_str() {
        "" | "0" | "off" | "false" | "no" => None,
        "1" | "on" | "true" | "yes" => Some(1.5),
        _ => v.parse::<f32>().ok().filter(|s| s.is_finite() && *s > 1.0).map(|s| s.min(MOST)),
    }
}

/// Has the 8-byte RIP-relative load at `at` read our own float `value` instead.
///
/// # Safety
/// `at` is mapped code and no title thread runs yet.
unsafe fn read_ours(at: usize, code: &[u8; 8], value: f32) -> Result<usize, caipi_loader::DetourError> {
    let number = caipi_loader::near_data(at, 4)?;
    // SAFETY: four bytes of ours, aligned and live forever.
    unsafe { (number as *mut f32).write(value) };
    let mut new = *code;
    new[4..].copy_from_slice(&(number.wrapping_sub(at + code.len()) as i32).to_le_bytes());
    // SAFETY: verified instruction bytes and target near enough for rel32.
    unsafe { caipi_loader::patch(at, code, &new) }?;
    Ok(number)
}

/// Installs sharper texture streaming when `CAIPI_SHARPER_TEXTURES` is enabled.
///
/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet.
pub(super) unsafe fn install(base: usize) {
    let Some(scale) = requested_scale() else { return };
    // SAFETY: retail build mapped at `base`.
    let match_scale = unsafe { std::slice::from_raw_parts((base + SCALE) as *const u8, CODE.len()) } == CODE;
    let match_speed = unsafe { std::slice::from_raw_parts((base + SPEED) as *const u8, SPEED_CODE.len()) } == SPEED_CODE;
    if !match_scale || !match_speed {
        tracing::warn!("Sharper textures: unexpected bytes at title+{SCALE:#x}/{SPEED:#x}, keeping engine defaults");
        return;
    }
    // SAFETY: both sites verified above, no title threads running.
    if let Err(e) = unsafe { read_ours(base + SCALE, &CODE, scale) } {
        tracing::warn!("Sharper textures: scale patch failed ({e})");
        return;
    }
    if let Err(e) = unsafe { read_ours(base + SPEED, &SPEED_CODE, NOBODY_S) } {
        tracing::warn!("Sharper textures: speed patch failed ({e})");
        return;
    }
    tracing::info!("the engine: Sharper textures active (CAIPI_SHARPER_TEXTURES): streaming scale {scale:.2}x, high-speed throttle disabled");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instruction_reads_our_number() {
        for code in [CODE, SPEED_CODE] {
            let place = Box::leak(Box::new([0u64; 1]));
            place[0] = u64::from_le_bytes(code);
            let at = place.as_ptr() as usize;
            // SAFETY: eight bytes nobody runs.
            let number = unsafe { read_ours(at, &code, 1.5) }.unwrap();
            // SAFETY: same.
            let (now, value) = unsafe { ((at as *const [u8; 8]).read_volatile(), (number as *const f32).read_volatile()) };
            assert_eq!(now[..4], code[..4]);
            let away = i32::from_le_bytes(now[4..].try_into().unwrap());
            assert_eq!((at + 8).wrapping_add_signed(away as isize), number);
            assert_eq!((value, number % 4), (1.5, 0));
            assert!(unsafe { read_ours(at, &code, 1.0) }.is_err());
        }
    }
}
