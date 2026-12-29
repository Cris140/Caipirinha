//! Programs of ours that were put right after packs with them were made.
//!
//! What was put right:
//! * `0e90505eff274aa4` (projected decals classifier): with waves of 32 on NVIDIA, a tile of two objects
//!   (upper 4 rows vs lower 4 rows) was treated as one object, causing 8x8 squares without decals/stains.
//! * `34fb51b8a0312e82` (Steady Indirect Light, opt-in via `CAIPI_STEADY_INDIRECT_LIGHT=1`, off by default):
//!   keeps indirect light history steadier on small surfaces with DLSS/RR while rejecting occluded history
//!   and releasing stale trails behind moving vehicles.
//!
//! Adapted from Tequila (recompdev/tequila, GPL-3.0-or-later, commits 54a1893c, b7653b5d, 0e13844f, 7a1051a2),
//! Darner (cd1ef4b, 637c992, f45d664), Beer 0.15.6 (Beer-XOF), and Fidelity (808squigg).
use std::sync::OnceLock;

use super::desc::Stage;

/// What the frames before leave of the light from other surfaces.
const LIGHT: u64 = 0x34fb_51b8_a031_2e82;

/// Pass 30 (Nerr): the 6 RT reflection V-buffer compute shaders rewritten with O(1) `WaveMatch`
/// ray-binning histograms (replacing 32-pass `WaveReadLaneFirst + WaveActiveBallot` loops).
const RAY_BIN: [u64; 6] = [
    0x08e5_0a38_1bf0_a55d,
    0x0fa0_a1fc_b90a_8d21,
    0x381e_f164_94cc_782d,
    0x41d9_4341_5588_0e8a,
    0x6d7f_e774_5ab9_c6d8,
    0x8e5d_070d_8d47_93ea,
];

/// Compute programs by hash, each in the forms a pack may have it in.
static RENEWED: [(u64, &[&[u8]]); 8] = [
    (0x0e90_505e_ff27_4aa4, &[include_bytes!("../../shaders/programs/0e90505eff274aa4.dxil")]),
    (LIGHT, &[include_bytes!("../../shaders/programs/34fb51b8a0312e82.dxil")]),
    (0x08e5_0a38_1bf0_a55d, &[include_bytes!("../../shaders/programs/08e50a381bf0a55d.dxil")]),
    (0x0fa0_a1fc_b90a_8d21, &[include_bytes!("../../shaders/programs/0fa0a1fcb90a8d21.dxil")]),
    (0x381e_f164_94cc_782d, &[include_bytes!("../../shaders/programs/381ef16494cc782d.dxil")]),
    (0x41d9_4341_5588_0e8a, &[include_bytes!("../../shaders/programs/41d9434155880e8a.dxil")]),
    (0x6d7f_e774_5ab9_c6d8, &[include_bytes!("../../shaders/programs/6d7fe7745ab9c6d8.dxil")]),
    (0x8e5d_070d_8d47_93ea, &[include_bytes!("../../shaders/programs/8e5d070d8d4793ea.dxil")]),
];

fn on(said: &str) -> bool {
    matches!(said.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
}

/// Whether the Pass 30 O(1) `WaveMatch` RT ray-binning shaders are active (`CAIPI_RAY_BIN_OPT=0` opts out).
fn ray_bin_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = !matches!(
            std::env::var("CAIPI_RAY_BIN_OPT").ok().as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref(),
            Some("0" | "off" | "false" | "no")
        );
        if enabled {
            tracing::info!("PC renderer: WaveMatch O(1) RT ray-binning shaders enabled (6 V-buffer passes; CAIPI_RAY_BIN_OPT=0 disables)");
        } else {
            tracing::info!("PC renderer: CAIPI_RAY_BIN_OPT=0: keeping pack RT ray-binning shaders");
        }
        enabled
    })
}

/// Whether the pack's own [`LIGHT`] runs (default: off unless `CAIPI_STEADY_INDIRECT_LIGHT=1`).
fn light_stays() -> bool {
    static STAYS: OnceLock<bool> = OnceLock::new();
    *STAYS.get_or_init(|| {
        let enabled = std::env::var("CAIPI_STEADY_INDIRECT_LIGHT").is_ok_and(|v| on(&v));
        if enabled {
            tracing::info!("PC renderer: CAIPI_STEADY_INDIRECT_LIGHT is on: using steady indirect light program");
        } else {
            tracing::info!("PC renderer: CAIPI_STEADY_INDIRECT_LIGHT is off: light from other surfaces keeps as few frames as the title does");
        }
        !enabled
    })
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// A part of a program's container.
fn part<'a>(code: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    let parts = word(code, 28)?.min(64) as usize;
    let part = (0..parts).filter_map(|i| word(code, 32 + 4 * i)).map(|at| at as usize).find(|&at| code.get(at..at + 4) == Some(name))?;
    code.get(part + 8..part + 8 + word(code, part + 4)? as usize)
}

/// Whether a program wants a card that traces rays out of it (`D3D_SHADER_REQUIRES_RAYTRACING_TIER_1_1`).
fn traces(code: &[u8]) -> bool {
    part(code, b"SFI0").and_then(|wants| word(wants, 0)).is_some_and(|wants| wants & 0x10_0000 != 0)
}

/// Resource binding signature of everything a program declares to bind (the `PSV0` part of its container).
fn declared(code: &[u8]) -> Option<Vec<[u32; 6]>> {
    let data = part(code, b"PSV0")?;
    let list = 4 + word(data, 0)? as usize;
    let count = word(data, list)? as usize;
    if count == 0 {
        return Some(Vec::new());
    }
    let size = word(data, list + 4)? as usize;
    if size < 16 || count > data.len().saturating_sub(list + 8) / size {
        return None;
    }
    let mut all = (0..count)
        .map(|n| {
            let at = list + 8 + n * size;
            let kind = if size >= 20 { word(data, at + 16)? } else { 0 };
            let flags = if size >= 24 { word(data, at + 20)? } else { 0 };
            Some([word(data, at)?, word(data, at + 4)?, word(data, at + 8)?, word(data, at + 12)?, kind, flags])
        })
        .collect::<Option<Vec<_>>>()?;
    all.sort_unstable();
    Some(all)
}

/// Parses a DXBC signature chunk (`ISG1`, `OSG1`, `PSG1`) into sorted semantic tuples
/// `(name, semantic_index, system_value, component_type, register, mask)` so byte-offset differences
/// in the string table don't cause false mismatches.
#[cfg(test)]
fn signature_elements(code: &[u8], tag: &[u8; 4]) -> Option<Vec<(String, u32, u32, u32, u32, u8)>> {
    let data = part(code, tag)?;
    let count = word(data, 0)? as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = 8 + i * 32;
        // ISG1/OSG1/PSG1 entry (32 bytes): stream(0), name_off(4), sem_idx(8), sys_val(12), comp_type(16), reg(20), mask(24, u8), rw_mask(25, u8)
        let name_off = word(data, base + 4)? as usize;
        let tail = data.get(name_off..)?;
        let nul = tail.iter().position(|&b| b == 0)?;
        let name = String::from_utf8_lossy(&tail[..nul]).to_ascii_uppercase();
        out.push((
            name,
            word(data, base + 8)?,
            word(data, base + 12)?,
            word(data, base + 16)?,
            word(data, base + 20)?,
            *data.get(base + 24)?,
        ));
    }
    out.sort();
    Some(out)
}

/// Returns true when `old` and `new` have identical stage I/O signatures (`ISG1`, `OSG1`, `PSG1`).
#[cfg(test)]
pub(super) fn same_stage_io(old: &[u8], new: &[u8]) -> bool {
    [b"ISG1", b"OSG1", b"PSG1"].iter().all(|tag| signature_elements(old, tag) == signature_elements(new, tag))
}

/// Returns true when two DXIL containers declare the exact same `PSV0` resource binding signature
/// and `new` does not add a DXR 1.1 requirement absent from `old`.
#[cfg(test)]
pub(super) fn same_interface(old: &[u8], new: &[u8]) -> bool {
    let Some(there) = declared(old) else { return false };
    declared(new).as_ref() == Some(&there) && (traces(old) || !traces(new))
}

/// The newer code for program `hash`, of which a pack has `code`.
pub(super) fn of(hash: u64, stage: Stage, code: &[u8]) -> Option<&'static [u8]> {
    of_with(hash, stage, code, light_stays(), ray_bin_on())
}

fn of_with(hash: u64, stage: Stage, code: &[u8], stays: bool, ray_bin: bool) -> Option<&'static [u8]> {
    if stage != Stage::Compute || (hash == LIGHT && stays) || (!ray_bin && RAY_BIN.contains(&hash)) {
        return None;
    }
    let forms = RENEWED.iter().find(|r| r.0 == hash)?.1;
    let there = declared(code)?;
    forms.iter().copied().find(|new| declared(new).as_ref() == Some(&there) && (traces(code) || !traces(new)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_program_takes_the_place_of_one_that_binds_the_same() {
        for (hash, forms) in RENEWED {
            for (n, form) in forms.iter().enumerate() {
                assert!(form.starts_with(b"DXBC") && u32::from_le_bytes(form[24..28].try_into().unwrap()) as usize == form.len(), "{hash:016x}");
                assert!(!declared(form).unwrap().is_empty());
                assert_eq!(of_with(hash, Stage::Compute, form, false, true).unwrap().as_ptr(), forms[n].as_ptr(), "{hash:016x}");
            }
            assert!(of_with(hash, Stage::Pixel, forms[0], false, true).is_none());
        }
        let light_form = RENEWED.iter().find(|r| r.0 == LIGHT).unwrap().1[0];
        assert!(of_with(LIGHT, Stage::Compute, light_form, true, true).is_none());
        let ray_bin_form = RENEWED.iter().find(|r| r.0 == RAY_BIN[0]).unwrap().1[0];
        assert!(of_with(RAY_BIN[0], Stage::Compute, ray_bin_form, false, false).is_none());
    }

    #[test]
    fn the_light_is_left_to_the_pack_only_where_that_is_asked_for() {
        assert!(["1", " on ", "ON", "true", "yes"].iter().all(|said| on(said)));
        assert!(!["", "0", "off", "false", "10"].iter().any(|said| on(said)));
    }
}
