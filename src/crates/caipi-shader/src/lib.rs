//! Xbox Series shaders to host shaders.
//!
//! An Xbox Series shader is a standard DXBC container ([`dxbc`]). Its `DXIL`
//! part ([`dxil`]) may carry Xbox additions around the LLVM bitcode: an
//! `XDAT` table before it indexing blobs after it, among them `xbop`
//! (compiler options) and the zlib-compressed GFX10 code. The bitcode may use
//! console-only intrinsics, so the GFX10 code is translated in general.

pub mod bvh;
pub mod dxbc;
pub mod dxil;
pub mod emit;
pub mod gfx10;
pub mod io;
pub mod ir;
pub mod native;
pub mod resource;
pub mod spill;
pub mod structure;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};
pub use native::{
    HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource, native_programs,
};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("not a DXBC container")]
    NotDxbc,
    #[error("malformed shader: {0}")]
    Malformed(&'static str),
    #[error("GFX10 code at {offset:#x}: {reason}")]
    Isa { offset: usize, reason: &'static str },
    /// Valid code the translator cannot handle yet: an opcode name or a construct.
    #[error("GFX10 code at {offset:#x}: {what} is not supported")]
    Unsupported { offset: usize, what: &'static str },
}

/// Subsystem sources included per-program via [`emit::rules_for`] rather than
/// hashing them into every shader's global key (`emit/rayquery.rs` and
/// `emit/sites/plan.rs` for inline ray-query sites, `emit/alike.rs` for
/// `by_hash::ALIKE`, `emit/own_bits.rs` for wave64 CS > 32 threads on wave32
/// hosts, `emit/bitcode/pairs.rs` for `Rule::LanePairs`, `emit/intersect.rs`
/// for BVH ray-intersection opcodes, `emit/lower/perm.rs` for `v_perm_b32` /
/// `v_movrel*`, and `emit/counted.rs` for shaders with backward branches).
pub(crate) const SCOPED_ALIKE: &str = include_str!("emit/alike.rs");
pub(crate) const SCOPED_OWN_BITS: &str = include_str!("emit/own_bits.rs");
pub(crate) const SCOPED_RAYQUERY: &str = include_str!("emit/rayquery.rs");
pub(crate) const SCOPED_SITES_PLAN: &str = include_str!("emit/sites/plan.rs");
pub(crate) const SCOPED_PAIRS: &str = include_str!("emit/bitcode/pairs.rs");
pub(crate) const SCOPED_INTERSECT: &str = include_str!("emit/intersect.rs");
pub(crate) const SCOPED_PERM: &str = include_str!("emit/lower/perm.rs");
pub(crate) const SCOPED_COUNTED: &str = include_str!("emit/counted.rs");
pub(crate) const SCOPED_POSTFX: &str = include_str!("emit/postfx.rs");

/// The translator's core sources, by which translations kept on disk tell
/// whether this translator made them (`caipi-gpu` `shader_cache`): a
/// rebuild that changed no file here keeps them.
///
/// Excluded here (all verified in `tests/sources.rs`):
/// - Data files of rules by hash (`emit/by_hash/*.rs`, `emit/sites/table.rs`):
///   keyed per program via [`emit::rules_for`].
/// - Scoped subsystem implementations ([`scoped_sources`]): keyed per matching
///   program inside [`emit::rules_for`].
/// - Auxiliary/test/non-translator sources ([`aux_sources`]): never executed
///   by [`emit::translate`] or [`emit::translate_quad_masked`].
pub fn sources() -> &'static [&'static str] {
    &[
        include_str!("bvh.rs"),
        include_str!("dxbc.rs"),
        include_str!("dxil.rs"),
        include_str!("emit/bitcode.rs"),
        include_str!("emit/bitcode/guards.rs"),
        include_str!("emit/bitcode/hoist.rs"),
        include_str!("emit/bitcode/opt.rs"),
        include_str!("emit/bitcode/opt/bitcode_passes.rs"),
        include_str!("emit/by_hash.rs"),
        include_str!("emit/container.rs"),
        include_str!("emit/halves.rs"),
        include_str!("emit/lower.rs"),
        include_str!("emit/made.rs"),
        include_str!("emit/mod.rs"),
        include_str!("emit/sampler.rs"),
        include_str!("emit/shader.rs"),
        include_str!("emit/sites.rs"),
        include_str!("emit/threading.rs"),
        include_str!("emit/wave.rs"),
        include_str!("gfx10/fields.rs"),
        include_str!("gfx10/mod.rs"),
        include_str!("gfx10/opcodes.rs"),
        include_str!("gfx10/sp3.rs"),
        include_str!("io.rs"),
        include_str!("ir.rs"),
        include_str!("lib.rs"),
        include_str!("native.rs"),
        include_str!("resource.rs"),
        include_str!("spill.rs"),
        include_str!("structure.rs"),
    ]
}

/// Optional translation subsystems hashed per-program in [`emit::rules_for`]
/// rather than globally in [`sources`].
pub fn scoped_sources() -> &'static [&'static str] {
    &[
        SCOPED_ALIKE,
        SCOPED_OWN_BITS,
        SCOPED_RAYQUERY,
        SCOPED_SITES_PLAN,
        SCOPED_PAIRS,
        SCOPED_INTERSECT,
        SCOPED_PERM,
        SCOPED_COUNTED,
        SCOPED_POSTFX,
    ]
}

/// Crate source files outside shader translation (`emit::translate` /
/// `emit::translate_quad_masked`): offline tests, host D3D12 test runner,
/// DXIL validator wrapper, the synthetic geometry shader `rect_list_gs`, and
/// `ir.rs`'s tests (`ir/tests.rs`, compiled by tests only).
pub fn aux_sources() -> &'static [&'static str] {
    &[
        include_str!("emit/buffer_tests.rs"),
        include_str!("emit/host.rs"),
        include_str!("emit/rect.rs"),
        include_str!("emit/tail_tests.rs"),
        include_str!("emit/tile_balance_tests.rs"),
        include_str!("emit/validator.rs"),
        include_str!("ir/tests.rs"),
    ]
}

/// The switches the translation of a shader reads (`CAIPI_...`): part of
/// what a kept translation was made with.
pub const SWITCHES: &[&str] = &[
    "CAIPI_BITCODE_PASSES",
    "CAIPI_COALESCE_ANY",
    "CAIPI_CSE_LOCAL",
    "CAIPI_CS_IMPLICIT_SAMPLE",
    "CAIPI_DIRECT_CONSTANTS",
    "CAIPI_DISCARD_ONCE",
    "CAIPI_DITHER_FIXED",
    "CAIPI_DITHER_FIXED_COVERAGE",
    "CAIPI_DITHER_FIXED_SELECT",
    "CAIPI_EXACT_FOLDS",
    "CAIPI_EXEC_LOAD_SKIPS",
    "CAIPI_F16_MORE",
    "CAIPI_F16_RTZ_NATIVE",
    "CAIPI_F16_SHORT",
    "CAIPI_FAST_MATH",
    "CAIPI_FAULT_COLD",
    "CAIPI_FIXED_CONSTANTS",
    "CAIPI_FLOAT_LITE",
    "CAIPI_FMAD",
    "CAIPI_GUARD_BRANCH",
    "CAIPI_HANDLE_HOIST",
    "CAIPI_HEAP_SLOT_GUARD",
    "CAIPI_IEEE_MUL",
    "CAIPI_LICM",
    "CAIPI_LINEAR_SHADOW_ATLAS",
    "CAIPI_LOOP_REPORT",
    "CAIPI_MESH_EARLY_STORES",
    "CAIPI_MESH_EDGE_FLAGS",
    "CAIPI_MESH_HOIST",
    "CAIPI_MESH_ONE_WAVE",
    "CAIPI_PACKED_STORES",
    "CAIPI_PAIR_BALLOT_FIX",
    "CAIPI_QUAD_ACROSS",
    "CAIPI_REFLECTION_SQUARES_FIX",
    "CAIPI_SHADER_LOOP_LIMIT",
    "CAIPI_SHADER_OPT",
    "CAIPI_SHADOW_PAIRS",
    "CAIPI_SHADOW_WAVE32",
    "CAIPI_SHIFT_BRANCH",
    "CAIPI_SOFT_RT",
    "CAIPI_SOFT_RT_MISS",
    "CAIPI_TILE_BALANCE_CLAMP",
    "CAIPI_TRAPPED_SKIPS",
    "CAIPI_USER_ZERO_PS_ONLY",
    "CAIPI_W32_BARRIER_SAFE",
    "CAIPI_WATERFALL_ONCE",
];

/// Software ray-tracing mode (`CAIPI_SOFT_RT=1`, or enabled at runtime on GPUs below DXR 1.1
/// such as GTX 16xx): keeps the title's BVH walks instead of substituting DXR 1.1 inline
/// `RayQuery` sites.
static SOFT_RT_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// Fast Soft RT miss mode (`CAIPI_SOFT_RT_MISS=1`, or enabled at runtime on GPUs below DXR 1.1):
/// every BVH node test answers an immediate miss (or a synthetic hit for `OCCLUDED_WALKS`),
/// emitting zero DXR 1.1 instructions and zero `SLOT_MEMORY`/`SLOT_FAULTS` accesses.
static SOFT_RT_MISS_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn set_soft_rt(on: bool) {
    SOFT_RT_OVERRIDE.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
}

pub fn set_soft_rt_miss(on: bool) {
    SOFT_RT_MISS_OVERRIDE.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
}

pub fn soft_rt() -> bool {
    match SOFT_RT_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENV.get_or_init(|| {
        std::env::var("CAIPI_SOFT_RT").is_ok_and(|v| {
            let v = v.trim();
            !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("off") && !v.eq_ignore_ascii_case("false")
        })
    })
}

pub fn soft_rt_miss() -> bool {
    match SOFT_RT_MISS_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENV.get_or_init(|| {
        std::env::var("CAIPI_SOFT_RT_MISS")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}
