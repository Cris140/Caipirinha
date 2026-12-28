//! Software ray-tracing mode for GPUs with Mesh Shaders + SM 6.6 + Enhanced Barriers
//! but without DXR 1.1 inline ray tracing (e.g. NVIDIA GTX 1650 / 1650 Super / 1660 / 1660 Ti),
//! or when explicitly requested via `CAIPI_PC_SOFT_RT=1`.
//!
//! When active:
//! - Hardware acceleration structures (`rays.rs`) are disabled (zero VRAM allocated for BLAS/TLAS/pool).
//! - The 64 DXR 1.1 compute shaders in `render.pack` are skipped during pre-compilation and
//!   retranslated on the fly via `caipi-shader` with `soft_rt` + `soft_rt_miss` (no DXR 1.1,
//!   no `SLOT_MEMORY`/`SLOT_FAULTS`, and `OCCLUDED_WALKS` returns a hit for indoor sun occlusion).
//! - `ambient.rs` provides the interior indirect lighting / reflection-miss / fog-cap stand-in.
//!
//! On DXR 1.1 GPUs (RTX 20/30/40/50, RX 6000+), `on()` is always `false` unless `CAIPI_PC_SOFT_RT=1`
//! is set, guaranteeing zero overhead and zero behavioral change.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether the native renderer is running in Soft RT (non-DXR 1.1) mode.
#[inline]
pub(crate) fn on() -> bool {
    ACTIVE.load(Relaxed)
}

/// Whether `CAIPI_PC_SOFT_RT=1` explicitly requests Soft RT mode even on a DXR 1.1 GPU.
pub(crate) fn forced() -> bool {
    std::env::var("CAIPI_PC_SOFT_RT")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// Activates Soft RT mode for both `caipi-native` and `caipi-shader`.
pub(crate) fn enable(reason: &str) {
    let was = ACTIVE.swap(true, Relaxed);
    caipi_shader::set_soft_rt(true);
    caipi_shader::set_soft_rt_miss(true);
    if !was {
        tracing::info!(
            reason,
            "PC renderer: Soft RT mode active (no DXR 1.1; compute RT shaders retranslated to software miss + ambient stand-in)"
        );
    }
}
