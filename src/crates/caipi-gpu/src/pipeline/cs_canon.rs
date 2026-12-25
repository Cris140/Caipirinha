//! Canonical compute root signatures and common graphics layout helpers. Keep
//! the host root cache (`host::cached_root`), sampler places, root flags and
//! full PSO blob key including DXIL. Only the binding layout is shared across
//! pipelines whose bindings fit. Direct constants (`t128..t143`) are appended
//! in canonical register order so shaders with identical register masks share
//! one root signature regardless of declaration order.

use caipi_shader::HwStage;
use caipi_shader::emit::{
    HostShader, MAX_DIRECT_SLOTS, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_DIRECT_BASE, SLOT_FAULTS,
    SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES, StaticSampler, USER_DATA_SPACE,
    is_direct_constant_slot, sites,
};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;

use super::host::{Stage, root_dwords};

pub(crate) const CS_CANON_ROOT_ENV: &str = "CAIPI_CS_CANON_ROOT";
/// The single compute root alias: enables the two canonical compute layouts
/// (`Standard` and `ExtendedRt`) just like [`CS_CANON_ROOT_ENV`].
pub(crate) const CS_SINGLE_ROOT_ENV: &str = "CAIPI_CS_SINGLE_ROOT";
const ROOT_SIGNATURE_DWORDS: u32 = 64;
const SAMPLER_CAP: usize = 2032;

fn parse_bool_env(raw: Option<&str>) -> bool {
    raw.is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

/// Opt-in (off by default): a compute
/// pipeline whose bindings fit takes a shared canonical root signature
/// instead of its own.
pub(crate) fn cs_canon_root_env_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_bool_env(std::env::var(CS_CANON_ROOT_ENV).ok().as_deref()))
}

/// Whether compute pipelines try the canonical roots: [`CS_CANON_ROOT_ENV`]
/// or [`CS_SINGLE_ROOT_ENV`]. Read and logged once.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let flag = |name: &str| parse_bool_env(std::env::var(name).ok().as_deref());
        let (canon, single) = (cs_canon_root_env_enabled(), flag(CS_SINGLE_ROOT_ENV));
        let on = canon || single;
        if on {
            tracing::info!(
                canon,
                single,
                "canonical compute root signatures: on ({CS_CANON_ROOT_ENV}/{CS_SINGLE_ROOT_ENV}); a pipeline \
                 whose bindings do not fit keeps its own"
            );
        }
        on
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CsCanonKind {
    Standard,
    ExtendedRt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    Stages,
    UserData,
    RootSrv,
    RootUav,
    RootCbv,
    StaticSamplers,
    Budget,
}

impl Refusal {
    const ALL: [Refusal; 7] = [
        Refusal::Stages,
        Refusal::UserData,
        Refusal::RootSrv,
        Refusal::RootUav,
        Refusal::RootCbv,
        Refusal::StaticSamplers,
        Refusal::Budget,
    ];
}

/// How often canonical roots were taken, refused (by reason) or failed to
/// be made: one set for compute, one for graphics (`super::gfx_canon`).
pub(super) struct Counters {
    taken: AtomicU64,
    refused: [AtomicU64; Refusal::ALL.len()],
    failed: AtomicU64,
}

impl Counters {
    pub(super) const fn new() -> Self {
        Self {
            taken: AtomicU64::new(0),
            refused: [const { AtomicU64::new(0) }; Refusal::ALL.len()],
            failed: AtomicU64::new(0),
        }
    }

    pub(super) fn taken(&self) {
        self.taken.fetch_add(1, Relaxed);
    }

    pub(super) fn refused(&self, reason: Refusal) {
        self.refused[reason as usize].fetch_add(1, Relaxed);
    }

    pub(super) fn failed(&self) {
        self.failed.fetch_add(1, Relaxed);
    }

    pub(super) fn report(&self, what: &str) {
        let taken = self.taken.load(Relaxed);
        let failed = self.failed.load(Relaxed);
        let refused: Vec<String> = Refusal::ALL
            .iter()
            .zip(&self.refused)
            .filter_map(|(r, n)| Some(n.load(Relaxed)).filter(|&n| n != 0).map(|n| format!("{r:?} {n}")))
            .collect();
        if taken != 0 || failed != 0 || !refused.is_empty() {
            tracing::info!(taken, failed, refused = %refused.join(", "), "{what}: canonical root signatures");
        }
    }
}

static COUNTERS: Counters = Counters::new();

/// Logs how many compute pipelines took a canonical root.
pub(crate) fn report() {
    if enabled() {
        COUNTERS.report("compute pipelines");
    }
}

/// The pipeline refused a canonical root at its creation: it is made again
/// with its own (counted as a failure).
pub(crate) fn pipeline_refused() {
    COUNTERS.failed();
}

/// Per-shader binding destinations, independent of the shared signature.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct MappedStage {
    pub(super) user_data: Option<(u32, u32)>,
    pub(super) root_srvs: Vec<(u8, u32)>,
    pub(super) root_uavs: Vec<(u8, u32)>,
}

impl MappedStage {
    /// Compare with the host's already built binding plan before replacing
    /// any parameter indices. Reject unmapped binding kinds until handled here.
    fn matches(&self, s: &Stage) -> bool {
        let slots = |a: &[(u8, u32)], b: &[(u8, u32)]| a.iter().map(|v| v.0).eq(b.iter().map(|v| v.0));
        s.root_cbvs.is_empty()
            && s.user_data.is_none_or(|(_, words)| self.user_data.is_some_and(|(_, n)| n >= words))
            && slots(&self.root_srvs, &s.root_srvs)
            && slots(&self.root_uavs, &s.root_uavs)
    }
}

/// Keep each descriptor range at a stable heap address while D3D12 borrows the
/// parameter array.
#[derive(Default)]
pub(super) struct Layout {
    params: Vec<D3D12_ROOT_PARAMETER1>,
    ranges: Vec<Box<D3D12_DESCRIPTOR_RANGE1>>,
    samplers: Vec<D3D12_STATIC_SAMPLER_DESC>,
    pub(super) stages: Vec<MappedStage>,
}

impl Layout {
    fn push(
        &mut self,
        kind: D3D12_ROOT_PARAMETER_TYPE,
        visibility: D3D12_SHADER_VISIBILITY,
        data: D3D12_ROOT_PARAMETER1_0,
    ) -> u32 {
        let index = self.params.len() as u32;
        self.params.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: kind,
            Anonymous: data,
            ShaderVisibility: visibility,
        });
        index
    }

    pub(super) fn constants(&mut self, visibility: D3D12_SHADER_VISIBILITY, count: u32) -> (u32, u32) {
        let at = self.push(
            D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            visibility,
            D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: USER_DATA_SPACE,
                    Num32BitValues: count,
                },
            },
        );
        (at, count)
    }

    pub(super) fn tables(&mut self, visibility: D3D12_SHADER_VISIBILITY) -> u32 {
        let range = D3D12_DESCRIPTOR_RANGE1 {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: u32::from(SLOT_TABLES),
            RegisterSpace: ROOT_CBV_SPACE,
            Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                | if crate::perf_flags::root_static_flags() {
                    D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
                } else {
                    D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE
                },
            OffsetInDescriptorsFromTableStart: 0,
        };
        self.ranges.push(Box::new(range));
        let table = D3D12_ROOT_DESCRIPTOR_TABLE1 {
            NumDescriptorRanges: 1,
            pDescriptorRanges: &**self.ranges.last().unwrap(),
        };
        self.push(
            D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            visibility,
            D3D12_ROOT_PARAMETER1_0 { DescriptorTable: table },
        )
    }

    fn descriptor(
        &mut self,
        visibility: D3D12_SHADER_VISIBILITY,
        kind: D3D12_ROOT_PARAMETER_TYPE,
        reg: u8,
        flags: D3D12_ROOT_DESCRIPTOR_FLAGS,
    ) -> u32 {
        self.push(
            kind,
            visibility,
            D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: u32::from(reg),
                    RegisterSpace: ROOT_CBV_SPACE,
                    Flags: flags,
                },
            },
        )
    }

    pub(super) fn srv(&mut self, visibility: D3D12_SHADER_VISIBILITY, reg: u8, stores: bool) -> u32 {
        // Mirror host::bindings_as's volatile rules for system
        // tables (shifts/strides/memory can update asynchronously).
        let flags = if !crate::perf_flags::root_static_flags()
            || matches!(reg, SLOT_SHIFTS | SLOT_STRIDES | SLOT_MEMORY)
            || (stores && !sites::is_rtas_slot(reg) && !is_direct_constant_slot(reg))
        {
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
        } else {
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
        };
        self.descriptor(visibility, D3D12_ROOT_PARAMETER_TYPE_SRV, reg, flags)
    }

    /// Position is the shader register. Preserve visibility and filtering.
    fn samplers(
        &mut self,
        visibility: D3D12_SHADER_VISIBILITY,
        samplers: &[StaticSampler],
    ) -> Result<(), Refusal> {
        if samplers.len() > SAMPLER_CAP - self.samplers.len() {
            return Err(Refusal::StaticSamplers);
        }
        for (n, s) in samplers.iter().enumerate() {
            if ![s.mip_lod_bias, s.min_lod, s.max_lod].into_iter().all(f32::is_finite) {
                return Err(Refusal::StaticSamplers);
            }
            let zero = |v: f32| if v == 0.0 { 0.0 } else { v };
            self.samplers.push(D3D12_STATIC_SAMPLER_DESC {
                Filter: D3D12_FILTER(s.filter as i32),
                AddressU: D3D12_TEXTURE_ADDRESS_MODE(s.address[0] as i32),
                AddressV: D3D12_TEXTURE_ADDRESS_MODE(s.address[1] as i32),
                AddressW: D3D12_TEXTURE_ADDRESS_MODE(s.address[2] as i32),
                MipLODBias: zero(s.mip_lod_bias),
                MaxAnisotropy: s.max_anisotropy,
                ComparisonFunc: D3D12_COMPARISON_FUNC(s.comparison as i32),
                BorderColor: D3D12_STATIC_BORDER_COLOR(s.border as i32),
                MinLOD: zero(s.min_lod),
                MaxLOD: zero(s.max_lod),
                ShaderRegister: n as u32,
                RegisterSpace: SAMPLER_SPACE,
                ShaderVisibility: visibility,
            });
        }
        Ok(())
    }

    /// Maps one stage against the shared prefix bindings (`srvs`, `uavs`) and,
    /// when `append_direct` is true, appends any direct-constant SRVs
    /// (`t128..t143`) in canonical ascending register order so shaders with
    /// identical register masks share one root signature.
    pub(super) fn map_stage(
        &mut self,
        t: &HostShader,
        visibility: D3D12_SHADER_VISIBILITY,
        constants: (u32, u32),
        srvs: &[(u8, u32)],
        uavs: &[(u8, u32)],
        append_direct: bool,
        stores: bool,
    ) -> Result<(), Refusal> {
        if !t.root_cbvs.is_empty() {
            return Err(Refusal::RootCbv);
        }
        if t.user_data.iter().any(|u| u.index >= constants.1) {
            return Err(Refusal::UserData);
        }
        // draw.rs fills a zeroed slice of precisely this length, then patches
        // the live words. Even an empty stage must clear the previous PSO's
        // constants when the root signature stays bound.
        let user_data = (constants.1 != 0).then_some(constants);

        let mut available_srvs = srvs.to_vec();
        if append_direct {
            let mut mask = 0u16;
            for &reg in &t.root_srvs {
                if is_direct_constant_slot(reg) {
                    let idx = reg - SLOT_DIRECT_BASE;
                    if idx >= MAX_DIRECT_SLOTS || mask & (1u16 << idx) != 0 {
                        return Err(Refusal::RootSrv);
                    }
                    mask |= 1u16 << idx;
                }
            }
            for idx in 0..MAX_DIRECT_SLOTS {
                if mask & (1u16 << idx) != 0 {
                    let reg = SLOT_DIRECT_BASE + idx;
                    let param = self.srv(visibility, reg, stores);
                    available_srvs.push((reg, param));
                }
            }
        }

        let map = |slots: &[u8], available: &[(u8, u32)], err| {
            let mut result = Vec::with_capacity(slots.len());
            for &slot in slots {
                let binding = available.iter().find(|b| b.0 == slot).ok_or(err)?;
                if result.contains(binding) {
                    return Err(err);
                }
                result.push(*binding);
            }
            Ok(result)
        };
        let root_srvs = map(&t.root_srvs, &available_srvs, Refusal::RootSrv)?;
        let root_uavs = map(&t.root_uavs, uavs, Refusal::RootUav)?;
        self.samplers(visibility, &t.static_samplers)?;
        if root_dwords(&self.params) > ROOT_SIGNATURE_DWORDS {
            return Err(Refusal::Budget);
        }
        self.stages.push(MappedStage { user_data, root_srvs, root_uavs });
        Ok(())
    }

    /// Use the existing device-specific root cache. Commit the remap only
    /// after creation succeeds, leaving the ordinary layout intact on error.
    pub(super) fn create<T>(
        self,
        bound: &mut [Stage],
        create: impl FnOnce(&[D3D12_ROOT_PARAMETER1], &[D3D12_STATIC_SAMPLER_DESC]) -> Option<T>,
    ) -> Option<T> {
        if bound.len() != self.stages.len() || !bound.iter().zip(&self.stages).all(|(s, m)| m.matches(s)) {
            return None;
        }
        let root = create(&self.params, &self.samplers)?;
        for (stage, mapping) in bound.iter_mut().zip(self.stages) {
            debug_assert!(stage.root_cbvs.is_empty());
            stage.user_data = mapping.user_data;
            stage.root_srvs = mapping.root_srvs;
            stage.root_uavs = mapping.root_uavs;
        }
        Some(root)
    }

    #[cfg(test)]
    pub(super) fn cost(&self) -> u32 {
        root_dwords(&self.params)
    }

    #[cfg(test)]
    pub(super) fn check_bindings(&self, shaders: &[&HostShader]) {
        assert!(self.cost() <= ROOT_SIGNATURE_DWORDS);
        assert_eq!(self.stages.len(), shaders.len());
        for (stage, t) in self.stages.iter().zip(shaders) {
            let vis = match t.stage {
                HwStage::Vs => D3D12_SHADER_VISIBILITY_VERTEX,
                HwStage::Ms => D3D12_SHADER_VISIBILITY_MESH,
                HwStage::Ps => D3D12_SHADER_VISIBILITY_PIXEL,
                HwStage::Cs => D3D12_SHADER_VISIBILITY_ALL,
                _ => panic!("unexpected stage"),
            };
            if let Some((at, n)) = stage.user_data {
                let param = self.params[at as usize];
                assert_eq!(param.ShaderVisibility, vis);
                assert_eq!(param.ParameterType, D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS);
                // SAFETY: checked ParameterType above.
                let words = unsafe { param.Anonymous.Constants };
                assert_eq!((words.ShaderRegister, words.RegisterSpace, words.Num32BitValues), (0, USER_DATA_SPACE, n));
                assert!(n >= t.user_data_dwords());
            } else {
                assert!(t.user_data.is_empty());
            }
            for (slots, mapped, kind) in [
                (&t.root_srvs, &stage.root_srvs, D3D12_ROOT_PARAMETER_TYPE_SRV),
                (&t.root_uavs, &stage.root_uavs, D3D12_ROOT_PARAMETER_TYPE_UAV),
            ] {
                assert_eq!(slots.len(), mapped.len());
                for (&reg, &(slot, at)) in slots.iter().zip(mapped) {
                    assert_eq!(slot, reg);
                    let p = self.params[at as usize];
                    if slot == SLOT_TABLES && kind == D3D12_ROOT_PARAMETER_TYPE_SRV {
                        assert_eq!(p.ShaderVisibility, vis);
                        assert_eq!(p.ParameterType, D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE);
                        // SAFETY: the layout owns this boxed range.
                        let range = unsafe { *p.Anonymous.DescriptorTable.pDescriptorRanges };
                        assert_eq!(range.RangeType, D3D12_DESCRIPTOR_RANGE_TYPE_SRV);
                        assert_eq!(
                            (range.BaseShaderRegister, range.RegisterSpace, range.NumDescriptors),
                            (reg.into(), ROOT_CBV_SPACE, 1)
                        );
                    } else {
                        assert_eq!(p.ParameterType, kind);
                        assert_eq!(
                            p.ShaderVisibility,
                            if matches!(slot, SLOT_SHIFTS | SLOT_STRIDES) {
                                D3D12_SHADER_VISIBILITY_ALL
                            } else {
                                vis
                            }
                        );
                        // SAFETY: checked ParameterType above.
                        let desc = unsafe { p.Anonymous.Descriptor };
                        assert_eq!((desc.ShaderRegister, desc.RegisterSpace), (reg.into(), ROOT_CBV_SPACE));
                    }
                }
            }
        }
        assert_eq!(
            self.stages.iter().filter(|s| s.user_data.is_some()).count(),
            self.params
                .iter()
                .filter(|p| p.ParameterType == D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS)
                .count()
        );
    }

    #[cfg(test)]
    pub(super) fn serialize(&self) -> Vec<u8> {
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: self.params.len() as u32,
                    pParameters: self.params.as_ptr(),
                    NumStaticSamplers: self.samplers.len() as u32,
                    pStaticSamplers: self.samplers.as_ptr(),
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                        | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
                },
            },
        };
        // SAFETY: all parameters, boxed ranges and samplers outlive serialization.
        unsafe {
            let mut blob = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).unwrap();
            let b = blob.unwrap();
            std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize()).to_vec()
        }
    }
}

fn map_compute_stage(t: &HostShader, stores: bool) -> Result<(CsCanonKind, Layout), Refusal> {
    if t.stage != HwStage::Cs {
        return Err(Refusal::Stages);
    }
    let (kind, limit) = if t.root_uavs.is_empty()
        && t.root_srvs
            .iter()
            .all(|&s| matches!(s, SLOT_TABLES | SLOT_SHIFTS | SLOT_STRIDES) || is_direct_constant_slot(s))
        && t.user_data.iter().all(|u| u.index < 20)
    {
        (CsCanonKind::Standard, 20)
    } else {
        (CsCanonKind::ExtendedRt, 28)
    };
    let mut layout = Layout::default();
    let vis = D3D12_SHADER_VISIBILITY_ALL;
    let constants = layout.constants(vis, limit);
    let mut srvs = vec![(SLOT_TABLES, layout.tables(vis))];
    for reg in [SLOT_SHIFTS, SLOT_STRIDES] {
        srvs.push((reg, layout.srv(vis, reg, true)));
    }
    let mut uavs = Vec::new();
    if kind == CsCanonKind::ExtendedRt {
        srvs.push((SLOT_MEMORY, layout.srv(vis, SLOT_MEMORY, true)));
        uavs.push((
            SLOT_FAULTS,
            layout.descriptor(
                vis,
                D3D12_ROOT_PARAMETER_TYPE_UAV,
                SLOT_FAULTS,
                D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
            ),
        ));
        for k in 0..sites::RTAS_VIEWS {
            let reg = sites::SLOT_RTAS + k;
            srvs.push((reg, layout.srv(vis, reg, true)));
        }
    }
    layout.map_stage(t, vis, constants, &srvs, &uavs, true, stores)?;
    Ok((kind, layout))
}

/// Call before the ordinary root is created, passing a closure over the
/// original device and flags. On None, use the unmodified pipeline path.
pub(crate) fn try_create<T>(
    bound: &mut [Stage],
    create: impl FnOnce(&[D3D12_ROOT_PARAMETER1], &[D3D12_STATIC_SAMPLER_DESC]) -> Option<T>,
) -> Option<T> {
    if !enabled() {
        return None;
    }
    let [stage] = bound else {
        return None;
    };
    let t = stage.translated();
    if t.replaced {
        return None;
    }
    let layout = match map_compute_stage(&t.host, t.stores) {
        Ok((_, layout)) => layout,
        Err(reason) => {
            COUNTERS.refused(reason);
            return None;
        }
    };
    let made = layout.create(bound, create);
    if made.is_some() {
        COUNTERS.taken();
    } else {
        COUNTERS.failed();
    }
    made
}

#[cfg(test)]
pub(crate) fn shader(stage: HwStage, dwords: u32) -> HostShader {
    HostShader {
        stage,
        dxil: Vec::new(),
        user_data: dwords
            .checked_sub(1)
            .map(|index| caipi_shader::emit::UserData {
                index,
                slot: 0,
                root: caipi_shader::RootType::Constants,
                dword: 0,
            })
            .into_iter()
            .collect(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0; 2],
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        direct_constants: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_roots_share_bytes_and_canonicalize_direct_constants() {
        let empty = shader(HwStage::Cs, 0);
        let (kind, standard) = map_compute_stage(&empty, true).unwrap();
        assert_eq!(kind, CsCanonKind::Standard);
        assert_eq!(standard.cost(), 25);
        assert_eq!(standard.stages[0].user_data, Some((0, 20)));

        let mut t = shader(HwStage::Cs, 19);
        t.root_srvs = vec![SLOT_STRIDES, SLOT_DIRECT_BASE + 3, SLOT_TABLES, SLOT_DIRECT_BASE, SLOT_SHIFTS];
        let (_, mapped) = map_compute_stage(&t, true).unwrap();
        mapped.check_bindings(&[&t]);
        assert_eq!(mapped.cost(), 29);
        assert_ne!(standard.serialize(), mapped.serialize());

        t.root_srvs.reverse();
        let (_, rev) = map_compute_stage(&t, true).unwrap();
        rev.check_bindings(&[&t]);
        assert_eq!(rev.serialize(), mapped.serialize());
    }

    #[test]
    fn extended_layout_covers_all_acceleration_structures_and_faults() {
        let mut t = shader(HwStage::Cs, 28);
        t.root_srvs = vec![SLOT_MEMORY, SLOT_SHIFTS, SLOT_DIRECT_BASE];
        t.root_srvs.extend(sites::SLOT_RTAS..sites::SLOT_RTAS + sites::RTAS_VIEWS);
        t.root_uavs.push(SLOT_FAULTS);
        let (kind, root) = map_compute_stage(&t, true).unwrap();
        assert_eq!(kind, CsCanonKind::ExtendedRt);
        assert_eq!(root.cost(), 47);
        root.check_bindings(&[&t]);
        assert_eq!(root.stages[0].root_uavs, [(SLOT_FAULTS, 5)]);
        assert_eq!(
            map_compute_stage(&shader(HwStage::Cs, 21), true).unwrap().1.serialize(),
            map_compute_stage(&shader(HwStage::Cs, 28), true).unwrap().1.serialize(),
        );
        assert_ne!(
            map_compute_stage(&shader(HwStage::Cs, 21), true).unwrap().1.serialize(),
            map_compute_stage(&shader(HwStage::Cs, 20), true).unwrap().1.serialize(),
        );
    }

    #[test]
    fn sampler_order_filter_lod_and_anisotropy_are_part_of_the_signature() {
        let mut t = shader(HwStage::Cs, 12);
        let mut a = StaticSampler::from_words([0; 4]);
        a.max_lod = 12.0;
        let b = StaticSampler { filter: 0x55, max_anisotropy: 4, ..a };
        let blob = |samplers| {
            let mut t = t.clone();
            t.static_samplers = samplers;
            map_compute_stage(&t, true).unwrap().1.serialize()
        };
        let base = blob(vec![a, b]);
        assert_eq!(base, blob(vec![StaticSampler { min_lod: -0.0, mip_lod_bias: -0.0, ..a }, b]));
        assert_ne!(base, blob(vec![b, a]));
        t.static_samplers = vec![a; SAMPLER_CAP + 1];
        assert_eq!(map_compute_stage(&t, true).err(), Some(Refusal::StaticSamplers));
        t.static_samplers = vec![StaticSampler { min_lod: f32::NAN, ..a }];
        assert_eq!(map_compute_stage(&t, true).err(), Some(Refusal::StaticSamplers));
    }

    #[test]
    fn canonical_roots_are_opt_in() {
        assert!(!parse_bool_env(None));
        assert!(!parse_bool_env(Some("")));
        assert!(!parse_bool_env(Some("0")));
        for on in ["1", " ON ", "true", "yes"] {
            assert!(parse_bool_env(Some(on)), "{on}");
        }
    }

    #[test]
    fn refuse_unmapped_ambiguous_or_oversize_bindings() {
        let refused = |t: &HostShader, reason| assert_eq!(map_compute_stage(t, true).err(), Some(reason));
        refused(&shader(HwStage::Ps, 4), Refusal::Stages);
        refused(&shader(HwStage::Cs, 29), Refusal::UserData);
        let mut t = shader(HwStage::Cs, 4);
        t.root_srvs = vec![7];
        refused(&t, Refusal::RootSrv);
        t.root_srvs = vec![SLOT_TABLES; 2];
        refused(&t, Refusal::RootSrv);
        t.root_srvs.clear();
        t.root_uavs = vec![7];
        refused(&t, Refusal::RootUav);
        t.root_uavs.clear();
        t.root_cbvs = vec![0];
        refused(&t, Refusal::RootCbv);
        // ExtendedRt prefix (45) + 10 direct constants (20) = 65 > 64 -> Budget.
        let mut big = shader(HwStage::Cs, 28);
        big.root_srvs.extend(SLOT_DIRECT_BASE..SLOT_DIRECT_BASE + 10);
        refused(&big, Refusal::Budget);
    }
}
