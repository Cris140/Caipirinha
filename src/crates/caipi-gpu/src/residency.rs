//! Residency priorities (`ID3D12Device1::SetResidencyPriority`, `CAIPI_RESIDENCY_PRIORITY`): tiers
//! only, no asynchronous paging.
//!
//! Every heap and committed resource has the system's `NORMAL` priority by default. When a card's
//! own memory is full (6 and 8 GB cards at 4K or with frame generation), the system's memory
//! manager moves allocations to the PC's memory by its own choice, and a render target or depth
//! buffer the frame draws to then crosses the bus as often as a streamed texture nothing looks
//! at. With the tiers it moves the streamed textures first:
//!
//! - [`Priority::Critical`] (`HIGH`): committed render targets and depth buffers.
//! - [`Priority::Elevated`] (between `NORMAL` and `HIGH`): committed textures shaders write, the
//!   heaps of placed buffers in the card's memory, and the alias pool's heaps.
//! - streamed and sampled textures keep `NORMAL`.
//! - [`Priority::Low`] (`LOW`): heaps of upload, read-back and shared memory (the PC's).
//!
//! Only within the range D3D12 guarantees (`LOW` to `HIGH`). A priority changes nothing drawn and
//! nothing while the card has room; it is a hint for when it has none.
//!
//! Unset: on where the card is small (`crate::smallcard`); `0` off, `1` on on any card.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESIDENCY_PRIORITY, D3D12_RESIDENCY_PRIORITY_HIGH, D3D12_RESIDENCY_PRIORITY_LOW, ID3D12Device,
    ID3D12Device1, ID3D12Pageable,
};
use windows::core::Interface;

/// Between `NORMAL` (`0x7800_0000`) and `HIGH` (`0xA001_0000`).
const ELEVATED: D3D12_RESIDENCY_PRIORITY = D3D12_RESIDENCY_PRIORITY(0x9000_0000_u32 as i32);

/// A tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Priority {
    Critical,
    Elevated,
    Low,
}

impl Priority {
    const fn raw(self) -> D3D12_RESIDENCY_PRIORITY {
        match self {
            Self::Critical => D3D12_RESIDENCY_PRIORITY_HIGH,
            Self::Elevated => ELEVATED,
            Self::Low => D3D12_RESIDENCY_PRIORITY_LOW,
        }
    }
}

/// Priorities set by tier (critical, elevated, low) and calls refused.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Cleared when the device has no `ID3D12Device1`.
static SUPPORTED: AtomicBool = AtomicBool::new(true);

/// Whether priorities are set: asked once the card's class is known (before, not set).
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if let Some(&on) = ON.get() {
        return on;
    }
    if crate::host::host_if_initialized().is_none() {
        return false;
    }
    *ON.get_or_init(|| {
        let on = crate::smallcard::item_on("CAIPI_RESIDENCY_PRIORITY");
        tracing::info!(on, "residency priorities: targets kept on the card before streamed textures when it is full (CAIPI_RESIDENCY_PRIORITY)");
        on
    })
}

/// The tier of a committed texture by its flags (`D3D12_RESOURCE_FLAGS`): targets and depth
/// critical, those shaders write elevated, others none (`NORMAL`).
pub(crate) const fn for_texture_flags(flags: u32) -> Option<Priority> {
    const TARGET: u32 = 1;
    const DEPTH: u32 = 2;
    const UNORDERED: u32 = 4;
    if flags & (TARGET | DEPTH) != 0 {
        Some(Priority::Critical)
    } else if flags & UNORDERED != 0 {
        Some(Priority::Elevated)
    } else {
        None
    }
}

/// Sets the priority of a committed resource or a heap (never a placed resource: its heap's
/// is what counts).
pub(crate) fn set(device: &ID3D12Device, object: &impl Interface, priority: Priority) {
    if !SUPPORTED.load(Ordering::Relaxed) || !on() {
        return;
    }
    let Ok(pageable) = object.cast::<ID3D12Pageable>() else {
        return;
    };
    let Ok(device1) = device.cast::<ID3D12Device1>() else {
        if SUPPORTED.swap(false, Ordering::Relaxed) {
            tracing::info!("residency priorities: the device has no ID3D12Device1; left as they are");
        }
        return;
    };
    let objects = [Some(pageable)];
    let priorities = [priority.raw()];
    // SAFETY: arrays of one, a live pageable and its priority.
    match unsafe { device1.SetResidencyPriority(1, objects.as_ptr(), priorities.as_ptr()) } {
        Ok(()) => {
            COUNTS[priority as usize].fetch_add(1, Ordering::Relaxed);
        }
        Err(e) => {
            if COUNTS[3].fetch_add(1, Ordering::Relaxed) == 0 {
                tracing::debug!(error = %e, ?priority, "residency priorities: a priority refused (said once, counted)");
            }
        }
    }
}

/// For the log: priorities set by tier (critical, elevated, low) and refused.
#[allow(dead_code)]
pub(crate) fn counts() -> [u64; 4] {
    std::array::from_fn(|i| COUNTS[i].load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_by_texture_flags() {
        assert_eq!(for_texture_flags(0), None);
        assert_eq!(for_texture_flags(1), Some(Priority::Critical));
        assert_eq!(for_texture_flags(2), Some(Priority::Critical));
        assert_eq!(for_texture_flags(4), Some(Priority::Elevated));
        assert_eq!(for_texture_flags(5), Some(Priority::Critical));
        assert_eq!(for_texture_flags(8), None);
    }

    #[test]
    fn priorities_within_the_guaranteed_range() {
        let raw = |p: Priority| p.raw().0 as u32;
        assert!(raw(Priority::Low) < 0x7800_0000);
        assert!(raw(Priority::Elevated) > 0x7800_0000 && raw(Priority::Elevated) < raw(Priority::Critical));
        assert_eq!(raw(Priority::Critical), D3D12_RESIDENCY_PRIORITY_HIGH.0 as u32);
    }
}
