//! Mesh or vertex with optional pixel stage. The two stages have separate
//! constant blocks, view tables, direct-constant SRVs (`t128..t143`), and
//! static samplers. Only the system shift and stride buffers use shared
//! bindings. The PSO retains the host's root flags, shader bytecode, formats,
//! sample mask and fixed-function state.

use super::{
    cs_canon::{Counters, Layout, Refusal},
    host::Stage,
};
use caipi_shader::{
    HwStage,
    emit::{HostShader, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES, is_direct_constant_slot},
};
use std::sync::OnceLock;
use windows::Win32::Graphics::Direct3D12::*;

pub(crate) const GFX_UNIFIED_ROOT_ENV: &str = "CAIPI_GFX_UNIFIED_ROOT";

/// On by default. A changed layout gets a new PSO blob name. Replacements
/// and unsupported layouts continue to use the host's ordinary signature.
pub(crate) fn unified_root() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = unified_root_from(std::env::var(GFX_UNIFIED_ROOT_ENV).ok().as_deref());
        if on {
            tracing::info!("canonical graphics root signatures: on ({GFX_UNIFIED_ROOT_ENV})");
        }
        on
    })
}

fn unified_root_from(raw: Option<&str>) -> bool {
    !raw.map(str::trim)
        .is_some_and(|v| ["0", "off", "false", "no"].iter().any(|off| v.eq_ignore_ascii_case(off)))
}

static COUNTERS: Counters = Counters::new();

/// Logs how many graphics pipelines took a canonical root.
pub(crate) fn report() {
    if unified_root() {
        COUNTERS.report("graphics pipelines");
    }
}

/// The pipeline refused a canonical root at its creation: it is made again
/// with its own (counted as a failure).
pub(crate) fn pipeline_refused() {
    COUNTERS.failed();
}

fn direct_srv_count(t: &HostShader) -> u32 {
    t.root_srvs.iter().filter(|&&r| is_direct_constant_slot(r)).count() as u32
}

fn try_map(up: &HostShader, ps: Option<&HostShader>, stores: bool) -> Result<Layout, Refusal> {
    let (vis, limit, views): (_, _, &[u8]) = match up.stage {
        HwStage::Ms => (D3D12_SHADER_VISIBILITY_MESH, 4, &[2, 3]),
        HwStage::Vs => (D3D12_SHADER_VISIBILITY_VERTEX, 8, &[0, 2, 3]),
        _ => return Err(Refusal::Stages),
    };
    if ps.is_some_and(|p| p.stage != HwStage::Ps) {
        return Err(Refusal::Stages);
    }
    let pixel = D3D12_SHADER_VISIBILITY_PIXEL;
    let mut root = Layout::default();

    // Fixed canonical prefix cost: up_data + ps_data + tables + shared shifts/strides + fixed up views.
    let fixed_prefix_dwords = limit
        + ps.map_or(0, |_| 8)
        + if ps.is_some() { 2 } else { 1 }
        + 4
        + (views.len() as u32) * 2;
    let direct_dwords = (direct_srv_count(up) + ps.map_or(0, direct_srv_count)) * 2;
    let use_dense = up.user_data.iter().any(|u| u.index >= limit)
        || ps.is_some_and(|p| p.user_data.iter().any(|u| u.index >= 8))
        || fixed_prefix_dwords + direct_dwords > 64;

    if use_dense {
        // Canonicalize by actual sorted register set with no padding descriptors
        // when user data or direct constants exceed the fixed prefix budget.
        let mut system = Vec::new();
        for slot in [SLOT_SHIFTS, SLOT_STRIDES] {
            if up.root_srvs.contains(&slot) || ps.is_some_and(|p| p.root_srvs.contains(&slot)) {
                system.push((slot, root.srv(D3D12_SHADER_VISIBILITY_ALL, slot, stores)));
            }
        }
        for (t, visibility, allowed) in [(up, vis, views)].into_iter().chain(ps.map(|p| (p, pixel, &[][..]))) {
            if t.user_data.iter().any(|u| u.index >= 32) {
                return Err(Refusal::UserData);
            }
            let words = t.user_data_dwords();
            let constants = if words == 0 { (0, 0) } else { root.constants(visibility, words) };
            let mut srvs = system.clone();
            let mut regs = t.root_srvs.clone();
            regs.sort_unstable();
            regs.dedup();
            for reg in regs {
                let param = match reg {
                    SLOT_SHIFTS | SLOT_STRIDES => continue,
                    SLOT_TABLES => root.tables(visibility),
                    _ if allowed.contains(&reg) || is_direct_constant_slot(reg) => root.srv(visibility, reg, stores),
                    _ => return Err(Refusal::RootSrv),
                };
                srvs.push((reg, param));
            }
            root.map_stage(t, visibility, constants, &srvs, &[], false, stores)?;
        }
        return Ok(root);
    }

    let up_data = root.constants(vis, limit);
    let ps_data = ps.map(|_| root.constants(pixel, 8));
    let mut up_srvs = vec![(SLOT_TABLES, root.tables(vis))];
    let mut ps_srvs = Vec::new();
    if ps.is_some() {
        ps_srvs.push((SLOT_TABLES, root.tables(pixel)));
    }
    for slot in [SLOT_SHIFTS, SLOT_STRIDES] {
        let param = root.srv(D3D12_SHADER_VISIBILITY_ALL, slot, stores);
        up_srvs.push((slot, param));
        ps_srvs.push((slot, param));
    }
    for &slot in views {
        up_srvs.push((slot, root.srv(vis, slot, stores)));
    }
    root.map_stage(up, vis, up_data, &up_srvs, &[], true, stores)?;
    if let Some((ps, data)) = ps.zip(ps_data) {
        root.map_stage(ps, pixel, data, &ps_srvs, &[], true, stores)?;
    }
    Ok(root)
}

/// Supply host::root_signature with the original flags and device. On None
/// continue with the original signature and unmodified stage bindings.
pub(crate) fn try_create<T>(
    bound: &mut [Stage],
    create: impl FnOnce(&[D3D12_ROOT_PARAMETER1], &[D3D12_STATIC_SAMPLER_DESC]) -> Option<T>,
) -> Option<T> {
    if !unified_root() || bound.iter().any(|s| s.translated().replaced) {
        return None;
    }
    let (up, ps) = match &*bound {
        [up] => (up, None),
        [up, ps] => (up, Some(&ps.translated().host)),
        _ => return None,
    };
    let stores = up.translated().stores || bound.get(1).is_some_and(|s| s.translated().stores);
    let root = match try_map(&up.translated().host, ps, stores) {
        Ok(root) => root,
        Err(reason) => {
            COUNTERS.refused(reason);
            return None;
        }
    };
    let made = root.create(bound, create);
    if made.is_some() {
        COUNTERS.taken();
    } else {
        COUNTERS.failed();
    }
    made
}

#[cfg(test)]
mod tests {
    use super::super::cs_canon::shader;
    use super::*;
    use caipi_shader::emit::{SLOT_DIRECT_BASE, StaticSampler};

    #[test]
    fn mesh_and_vertex_share_system_srvs_and_direct_constants() {
        for (stage, limit, cost, base) in [(HwStage::Ms, 4, 24, 8), (HwStage::Vs, 8, 30, 9)] {
            let mut up = shader(stage, limit);
            let mut ps = shader(HwStage::Ps, 5);
            up.root_srvs = vec![SLOT_TABLES, SLOT_SHIFTS, 2];
            ps.root_srvs = vec![SLOT_SHIFTS, SLOT_DIRECT_BASE + 1, SLOT_TABLES];
            let mapped = try_map(&up, Some(&ps), false).unwrap();
            assert_eq!(mapped.cost(), cost);
            mapped.check_bindings(&[&up, &ps]);
            assert_eq!(mapped.stages[0].user_data, Some((0, limit)));
            assert_eq!(mapped.stages[1].user_data, Some((1, 8)));
            assert_eq!(mapped.stages[0].root_srvs, [(SLOT_TABLES, 2), (SLOT_SHIFTS, 4), (2, base - 2)]);
            assert_eq!(
                mapped.stages[1].root_srvs,
                [(SLOT_SHIFTS, 4), (SLOT_DIRECT_BASE + 1, base), (SLOT_TABLES, 3)]
            );
            let blob = mapped.serialize();
            let mut light_ps = shader(HwStage::Ps, 0);
            light_ps.root_srvs = vec![SLOT_DIRECT_BASE + 1];
            let light = try_map(&shader(stage, 0), Some(&light_ps), false).unwrap();
            assert_eq!(blob, light.serialize());
            if crate::perf_flags::root_static_flags() {
                assert_ne!(blob, try_map(&up, Some(&ps), true).unwrap().serialize());
            } else {
                assert_eq!(blob, try_map(&up, Some(&ps), true).unwrap().serialize());
            }
            assert!(!try_map(&up, None, false).unwrap().serialize().is_empty());
        }
    }

    #[test]
    fn dense_graphics_unifies_register_permutations_and_respects_budget() {
        let mut ms = shader(HwStage::Ms, 20);
        ms.root_srvs = vec![SLOT_DIRECT_BASE + 1, SLOT_TABLES, 3, SLOT_DIRECT_BASE];
        let mut ps = shader(HwStage::Ps, 20);
        ps.root_srvs = vec![SLOT_DIRECT_BASE + 3, SLOT_DIRECT_BASE + 2, SLOT_DIRECT_BASE + 1, SLOT_DIRECT_BASE];
        // ms: 20 + 1 (table) + 6 (3, t128, t129) = 27; ps: 20 + 8 (4 direct) = 28 -> 55.
        let layout = try_map(&ms, Some(&ps), false).unwrap();
        assert_eq!(layout.cost(), 55);
        layout.check_bindings(&[&ms, &ps]);
        ms.root_srvs.reverse();
        ps.root_srvs.reverse();
        let again = try_map(&ms, Some(&ps), false).unwrap();
        again.check_bindings(&[&ms, &ps]);
        assert_eq!(layout.serialize(), again.serialize());

        // Pushing over 64 dwords cleanly refuses with Budget.
        ps.root_srvs.extend(SLOT_DIRECT_BASE + 4..SLOT_DIRECT_BASE + 9);
        assert_eq!(try_map(&ms, Some(&ps), false).err(), Some(Refusal::Budget));
    }

    #[test]
    fn stage_local_samplers_cannot_alias() {
        let mut vs = shader(HwStage::Vs, 4);
        let mut ps = shader(HwStage::Ps, 4);
        let a = StaticSampler::from_words([0; 4]);
        let b = StaticSampler { filter: 0x15, ..a };
        vs.static_samplers.push(a);
        ps.static_samplers.push(b);
        let blob = try_map(&vs, Some(&ps), false).unwrap().serialize();
        std::mem::swap(&mut vs.static_samplers, &mut ps.static_samplers);
        assert_ne!(blob, try_map(&vs, Some(&ps), false).unwrap().serialize());
        vs.stage = HwStage::Ms;
        assert_ne!(blob, try_map(&vs, Some(&ps), false).unwrap().serialize());
    }

    #[test]
    fn unsupported_stage_pairs_and_views_keep_the_original_layout() {
        let mut ms = shader(HwStage::Ms, 4);
        let mut ps = shader(HwStage::Ps, 8);
        assert_eq!(try_map(&ps, None, false).err(), Some(Refusal::Stages));
        assert_eq!(try_map(&ms, Some(&ms), false).err(), Some(Refusal::Stages));
        assert_eq!(try_map(&shader(HwStage::Vs, 33), None, false).err(), Some(Refusal::UserData));
        ps.user_data[0].index = 32;
        assert_eq!(try_map(&ms, Some(&ps), false).err(), Some(Refusal::UserData));
        ps.user_data.clear();
        ps.root_srvs = vec![2];
        assert_eq!(try_map(&ms, Some(&ps), false).err(), Some(Refusal::RootSrv));
        ms.root_srvs = vec![0];
        assert_eq!(try_map(&ms, None, false).err(), Some(Refusal::RootSrv));
        ms.stage = HwStage::Vs;
        assert!(try_map(&ms, None, false).is_ok());
        ms.root_uavs.push(0);
        assert_eq!(try_map(&ms, None, false).err(), Some(Refusal::RootUav));
        ms.root_uavs.clear();
        ms.root_cbvs.push(0);
        assert_eq!(try_map(&ms, None, false).err(), Some(Refusal::RootCbv));
    }

    #[test]
    fn unified_root_defaults_on_with_explicit_opt_outs() {
        assert!(unified_root_from(None));
        assert!(unified_root_from(Some("")));
        assert_eq!(unified_root(), unified_root_from(std::env::var(GFX_UNIFIED_ROOT_ENV).ok().as_deref()));
        for s in ["0", "OFF", " false ", "No"] {
            assert!(!unified_root_from(Some(s)));
        }
        for s in ["1", " on ", "TRUE", "yes"] {
            assert!(unified_root_from(Some(s)));
        }
    }
}
