//! Raises the title's dynamic RT BVH structure pool from 384 to 1,024 entries
//! on GPUs with >= 10 GiB VRAM (from LMB v0.9.0 `rt_scene::size_structures`).
//!
//! Lower BVH tiers default to 384 dynamic structures, which can silently drop
//! moving objects in busy scenes. Passing `LARGE_POOL_TIER` (`3`) to
//! `size_structures` allocates the 1,024-entry pool while restoring the exact
//! `ANIMATED_OBJECT_FILTER` byte for the originally requested tier.
//!
//! Opt out with `CAIPI_RT_LARGE_BVH_POOL=0`.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};

const RETAIL_HASH: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SIZE_STRUCTURES_CALL: usize = 0xbfb0d8;
const SIZE_STRUCTURES_CALL_BYTES: [u8; 5] = [0xe8, 0x63, 0x36, 0x66, 0x02];
const SIZE_STRUCTURES: usize = 0x325e740;
const ANIMATED_OBJECT_FILTER: usize = 0x840d8e2;
const LARGE_POOL_TIER: u32 = 3;
const HIGH_TIER: u32 = 2;
const ROOMY_CARD: u64 = 10_240 << 20;

static BASE: AtomicUsize = AtomicUsize::new(0);
static CARD_BYTES: AtomicU64 = AtomicU64::new(0);

fn enabled() -> bool {
    !matches!(
        std::env::var("CAIPI_RT_LARGE_BVH_POOL").ok().as_deref().map(str::trim),
        Some("0" | "off" | "OFF" | "false" | "FALSE" | "no" | "NO")
    )
}

fn wants_large_pool(tier: u32, card_bytes: u64) -> bool {
    tier >= HIGH_TIER || card_bytes >= ROOMY_CARD
}

unsafe extern "system" fn size_structures(tier: u32) {
    let base = BASE.load(Acquire);
    let large = wants_large_pool(tier, CARD_BYTES.load(Acquire));
    unsafe {
        let original: unsafe extern "system" fn(u32) = std::mem::transmute(base + SIZE_STRUCTURES);
        original(if large { LARGE_POOL_TIER } else { tier });
        ((base + ANIMATED_OBJECT_FILTER) as *mut u8).write(u8::from(tier == LARGE_POOL_TIER));
    }
    tracing::info!(tier, large, pool = if large { 1024 } else { 384 }, "RT scene: dynamic BVH pool sized");
}

pub(crate) fn install(hash: &str, base: usize, card_bytes: u64) {
    if !enabled() || !hash.eq_ignore_ascii_case(RETAIL_HASH) {
        return;
    }
    let at = base + SIZE_STRUCTURES_CALL;
    let found = unsafe { std::slice::from_raw_parts(at as *const u8, SIZE_STRUCTURES_CALL_BYTES.len()) };
    if found != SIZE_STRUCTURES_CALL_BYTES {
        tracing::warn!(rva = format_args!("{SIZE_STRUCTURES_CALL:#x}"), "RT scene: unexpected size_structures call bytes");
        return;
    }
    BASE.store(base, Release);
    CARD_BYTES.store(card_bytes, Release);
    // SAFETY: call site bytes verified above; replacement matches the exact ABI.
    match unsafe { caipi_loader::call_site(at, &SIZE_STRUCTURES_CALL_BYTES, size_structures as *const () as usize) } {
        Ok(()) => tracing::info!(card_mib = card_bytes >> 20, "RT scene: large dynamic BVH pool hook installed (384 -> 1024 on >=10 GiB cards)"),
        Err(error) => tracing::warn!(%error, "RT scene: size_structures hook failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_site_target_matches_size_structures() {
        let rel = i32::from_le_bytes(SIZE_STRUCTURES_CALL_BYTES[1..].try_into().unwrap());
        assert_eq!(SIZE_STRUCTURES_CALL_BYTES[0], 0xe8);
        assert_eq!((SIZE_STRUCTURES_CALL + 5).wrapping_add_signed(rel as isize), SIZE_STRUCTURES);
    }

    #[test]
    fn large_pool_triggers_on_roomy_cards_or_high_tiers() {
        assert!(!wants_large_pool(0, 8 << 30));
        assert!(!wants_large_pool(1, 8 << 30));
        assert!(wants_large_pool(2, 8 << 30));
        assert!(wants_large_pool(0, 12 << 30));
        assert!(wants_large_pool(1, 24 << 30));
    }
}
