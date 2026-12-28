//! Opt-in on-the-fly compute shader retranslation via `caipi-shader` (`CAIPI_PC_RETRANSLATE`).
//!
//! Lets the PC native renderer override specific compute shaders from `render.pack` using the
//! workspace's `caipi-shader` translator (exact Wave64->Wave32 forms, `CAIPI_TILE_BALANCE_CLAMP`,
//! `R32_UINT` classifier UAVs, etc.) without rebuilding the 800 MiB `render.pack` or invalidating
//! the native pipeline cache.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use caipi_shader::emit::{
    EVERY_ENTRY, HostShader, SLOT_FAULTS, SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES,
    USER_GROUP_BASE, USER_QUAD_MASK, USER_VIEW_ADDRESS, USER_ZERO,
};
use caipi_shader::native::{HwStage, RootType};

use super::bindings::{Bindings, StaticSampler};
use super::desc::Stage;
use super::pack::{Code, Program};
use super::plan::Source;

/// The 6 tiled sun-shadow compute shaders where `render.pack` differs from `caipi-shader`'s
/// current fixes (`TileBalanceClamp`, non-`LanePairs` exact cascades, `R32_UINT` classifiers).
pub(crate) const SHADOW_HASHES: &[u64] = &[
    0x7b2c_3c1d_b229_8f44, // CS_ShadowTileBalanceRTCost
    0xbe6c_e5d8_49d5_1127, // CS_ShadowRenderTiledCascadesCB
    0x922e_1d0e_e1e1_9a85, // CS_ShadowRenderTiledCascadesAlphaCB
    0x9991_e29f_eaa2_6e3e, // CS_ShadowTileClassify
    0x6735_3810_417f_6c19, // CS_CalcRTClassificationListCounts
    0x4e9b_58cc_637d_9272, // CS_WriteRTClassificationResults
];

const TILE_BALANCE_HASHES: &[u64] = &[0x7b2c_3c1d_b229_8f44];
const CASCADE_HASHES: &[u64] = &[0xbe6c_e5d8_49d5_1127, 0x922e_1d0e_e1e1_9a85];

static TARGETS: OnceLock<HashSet<u64>> = OnceLock::new();

fn parse_targets(raw: &str) -> HashSet<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || matches!(trimmed.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
        return HashSet::new();
    }
    let mut set = HashSet::new();
    for tok in trimmed.split([',', ';', ' ', '\t']).map(str::trim).filter(|s| !s.is_empty()) {
        match tok.to_ascii_lowercase().as_str() {
            "shadows" => set.extend(SHADOW_HASHES.iter().copied()),
            "tile_balance" | "balance" => set.extend(TILE_BALANCE_HASHES.iter().copied()),
            "cascades" | "cascade" => set.extend(CASCADE_HASHES.iter().copied()),
            other => {
                let hex = other.strip_prefix("0x").unwrap_or(other);
                if let Ok(h) = u64::from_str_radix(hex, 16) {
                    set.insert(h);
                } else {
                    tracing::warn!(token = tok, "PC renderer: ignoring unknown CAIPI_PC_RETRANSLATE entry");
                }
            }
        }
    }
    set
}

fn targets() -> &'static HashSet<u64> {
    TARGETS.get_or_init(|| {
        std::env::var("CAIPI_PC_RETRANSLATE")
            .ok()
            .map(|v| parse_targets(&v))
            .unwrap_or_default()
    })
}

/// Initializes `caipi-shader` view heap limits to match `caipi-native`'s layout (`views::TITLE` / `views::SLOTS`)
/// when `CAIPI_PC_RETRANSLATE` or Soft RT mode is active.
pub(crate) fn init() {
    let set = targets();
    let soft = super::soft_rt::on();
    if set.is_empty() && !soft {
        return;
    }
    caipi_shader::emit::set_view_heap_limit(super::views::SLOTS - 1);
    caipi_shader::emit::set_view_title_limit(super::views::TITLE);
    let mut list: Vec<String> = set.iter().map(|h| format!("{h:016x}")).collect();
    list.sort();
    tracing::info!(
        count = set.len(),
        soft_rt = soft,
        hashes = %list.join(","),
        heap_limit = super::views::SLOTS - 1,
        title_limit = super::views::TITLE,
        "PC renderer: on-the-fly compute retranslation enabled"
    );
}

/// Returns true if `hash` is configured for on-the-fly retranslation via `caipi-shader`.
#[inline]
pub(crate) fn wants(hash: u64) -> bool {
    let set = targets();
    !set.is_empty() && set.contains(&hash)
}

/// Returns true if `hash` should be retranslated on the fly either because of
/// `CAIPI_PC_RETRANSLATE` or because Soft RT is active and `pack` holds a DXR 1.1 compute shader.
#[inline]
pub(crate) fn wants_or_soft_rt(pack: &super::pack::Pack, hash: u64) -> bool {
    wants(hash) || (super::soft_rt::on() && pack.uses_dxr11(hash, Stage::Compute))
}

/// Translates console DXBC compute shader bytes via `caipi_shader::emit::translate_with_lists`
/// and adapts the resulting `HostShader` into a native `Pack` `Program`.
pub(crate) fn translate_compute(hash: u64, console_dxbc: &[u8]) -> Result<Program, String> {
    let host = caipi_shader::emit::translate_with_lists(console_dxbc)
        .map_err(|e| format!("caipi-shader translate_with_lists failed: {e}"))?;
    let bindings = host_to_bindings(&host)?;
    tracing::info!(
        hash = %format!("{hash:016x}"),
        dxil_bytes = host.dxil.len(),
        words = bindings.words.len(),
        static_samplers = bindings.static_samplers.len(),
        system = bindings.system,
        halves = bindings.halves.len(),
        slot_entries = bindings.slot_entries.len(),
        "PC renderer: retranslated compute shader via caipi-shader"
    );
    Ok(Program {
        code: Code::owned(host.dxil),
        bindings: Arc::new(bindings),
    })
}

fn host_to_bindings(host: &HostShader) -> Result<Bindings, String> {
    if host.stage != HwStage::Cs {
        return Err(format!("expected compute stage, got {:?}", host.stage));
    }
    if !host.direct_constants.is_empty() {
        return Err(format!("unexpected {} direct constants from translate_with_lists", host.direct_constants.len()));
    }
    if host.root_srvs.contains(&SLOT_MEMORY) {
        return Err("shader uses SLOT_MEMORY (t254), unsupported by native retranslate".to_owned());
    }
    if host.root_uavs.contains(&SLOT_FAULTS) {
        return Err("shader uses SLOT_FAULTS (u253), unsupported by native retranslate".to_owned());
    }

    let mut words = Vec::with_capacity(host.user_data.len());
    for u in &host.user_data {
        let source = match u.root {
            RootType::Constants => Source::Constant { slot: u.slot, dword: u.dword },
            RootType::Table if u.dword == 0 => Source::Table { slot: u.slot, packed: false },
            RootType::Other(USER_ZERO) => Source::Zero,
            RootType::Other(USER_QUAD_MASK) => Source::QuadMask,
            RootType::Other(USER_GROUP_BASE) => Source::FirstGroupX,
            RootType::Other(USER_VIEW_ADDRESS) if u.dword % 8 == 0 => {
                Source::Address { slot: u.slot, entry: u.dword / 8, high: false }
            }
            RootType::Other(x) if x == USER_VIEW_ADDRESS + 1 && u.dword % 8 == 0 => {
                Source::Address { slot: u.slot, entry: u.dword / 8, high: true }
            }
            other => {
                return Err(format!(
                    "unsupported user_data source {other:?} at index {} slot {} dword {}",
                    u.index, u.slot, u.dword
                ));
            }
        };
        if u.index >= 64 || words.iter().any(|&(idx, _)| idx == u.index) {
            return Err(format!("invalid or duplicate user_data index {}", u.index));
        }
        words.push((u.index, source));
    }

    let static_samplers = host
        .static_samplers
        .iter()
        .map(|s| StaticSampler {
            filter: s.filter,
            address: s.address,
            lod_bias: s.mip_lod_bias,
            max_anisotropy: s.max_anisotropy,
            comparison: s.comparison,
            border: s.border,
            min_lod: s.min_lod,
            max_lod: s.max_lod,
        })
        .collect();

    let mut system = false;
    let mut root_srvs = Vec::with_capacity(host.root_srvs.len());
    for &r in &host.root_srvs {
        if matches!(r, SLOT_TABLES | SLOT_SHIFTS | SLOT_STRIDES) {
            system = true;
        } else {
            root_srvs.push(r);
        }
    }
    root_srvs.sort_unstable();
    root_srvs.dedup();

    let mut root_cbvs = host.root_cbvs.clone();
    root_cbvs.sort_unstable();
    root_cbvs.dedup();

    let mut root_uavs = host.root_uavs.clone();
    root_uavs.sort_unstable();
    root_uavs.dedup();

    let mut halves = Vec::with_capacity(host.half_views.len());
    for &(slot, word) in &host.half_views {
        if word % 8 != 0 {
            return Err(format!("half view at unaligned word {word} in slot {slot}"));
        }
        halves.push((slot, word / 8));
    }
    halves.sort_unstable();
    halves.dedup();

    let mut slot_entries = Vec::with_capacity(host.slot_views.len());
    for &(slot, entry) in &host.slot_views {
        if entry == EVERY_ENTRY {
            return Err(format!("slot_views uses EVERY_ENTRY in slot {slot}"));
        }
        slot_entries.push((slot, entry));
    }
    slot_entries.sort_unstable();
    slot_entries.dedup();

    Ok(Bindings {
        stage: Stage::Compute,
        words,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        system,
        cbvs: Vec::new(),
        raw_srvs: Vec::new(),
        structures: Vec::new(),
        srvs: Vec::new(),
        bundle: 0,
        uavs: Vec::new(),
        samplers: Vec::new(),
        halves,
        slot_entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_presets_and_hex_hashes() {
        assert!(parse_targets("").is_empty());
        assert!(parse_targets("0").is_empty());
        assert!(parse_targets("off").is_empty());

        let shadows = parse_targets("shadows");
        assert_eq!(shadows.len(), SHADOW_HASHES.len());
        for &h in SHADOW_HASHES {
            assert!(shadows.contains(&h));
        }

        let custom = parse_targets("tile_balance, 0xbe6ce5d849d51127; 922e1d0ee1e19a85");
        assert_eq!(custom.len(), 3);
        assert!(custom.contains(&0x7b2c_3c1d_b229_8f44));
        assert!(custom.contains(&0xbe6c_e5d8_49d5_1127));
        assert!(custom.contains(&0x922e_1d0e_e1e1_9a85));
    }
}
