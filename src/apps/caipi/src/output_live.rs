//! The output size changed while the title runs (`CAIPI_LIVE_RESOLUTION=1`),
//! among the 16:9 sizes on Series X.
//!
//! A changed output size already takes the title's frame reset, which makes
//! every target of the new size but the two back buffers. The title has the
//! code to make those again too (`0x248D810`, the reset's third callback),
//! and returns from it early because it only compares the interface flag
//! with whether an interface plane exists. Four checked patches close that:
//! the comparison may be told the size changed, the interface planes are
//! freed with the rest whatever the flag, the pool's size is read from a
//! word of ours, and the check of what the pool leaves over lets a larger
//! one pass.
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering};

use caipi_hle::settings::wider_than_16_9;

type Size = (u32, u32);

/// The image's base, once the patches are in.
static BASE: AtomicUsize = AtomicUsize::new(0);
/// The size of the back buffers' pool, read by the title's own code.
static POOL: AtomicU32 = AtomicU32::new(STOCK_POOL);
/// One rebuild asked for; the title's comparison takes it.
static REBUILD: AtomicU8 = AtomicU8::new(0);

const STOCK_POOL: u32 = 64 << 20;
/// The device config's output size: the settings' once the reset's first callback ran.
const CONFIG_SIZE: usize = 0x0a94_38cc;
/// The size the back buffers were last made at; the third callback copies the config's into it.
const MADE_SIZE: usize = 0x075e_6fe0;
const UI_FLAG: usize = 0x0a94_38f4;
/// The size the title lays its interface out at, set by the reset's second callback.
const INTERFACE_SIZE: usize = 0x092d_7924;
/// A change taken in this reset, for [`sizes_set`] to say what came of it.
static CHANGED: AtomicU8 = AtomicU8::new(0);

const COMPARE: (usize, [u8; 6]) = (0x0248_d829, [0x38, 0x05, 0xc5, 0x60, 0x4b, 0x08]);
/// `jne` past the freeing of the interface planes, with the flag still set.
pub const KEEP_UI: (usize, [u8; 2], [u8; 2]) = (0x0248_d8c8, [0x75, 0x61], [0x90, 0x90]);
const POOL_SIZE: (usize, [u8; 5]) = (0x0247_ad4a, [0xb9, 0, 0, 0, 4]);
const LEFT_OVER: (usize, [u8; 2], [u8; 2]) = (0x0247_af2b, [0x76, 0x01], [0xeb, 0x01]);

/// Whether the switch asks for it.
pub fn asked() -> bool {
    caipi_core::switch::on("CAIPI_LIVE_RESOLUTION")
}

/// The pool the title's back buffers need at the start: with the interface
/// planes at its own size too, as the title takes their flag at the start
/// only (`interface_apart` of `caipi_hle::settings`).
fn start_pool(size: Option<Size>) -> u32 {
    let (w, h) = size.unwrap_or((3840, 2160));
    crate::hooks::ui_pool_bytes_for(w, h)
}

/// Whether the back buffers are to be made again: both sizes known, not the same, 16:9.
fn due(wanted: Size, made: Size) -> bool {
    let known = |(w, h): Size| w != 0 && h != 0;
    known(wanted) && known(made) && wanted != made && !wider_than_16_9(wanted)
}

/// Places the patches, all of them or none; false leaves the start's own way
/// to the caller. Only before the title runs.
pub fn install(base: usize, hash: &str, start: Option<Size>) -> bool {
    if hash != crate::hooks::RETAIL_BUILD {
        println!("resolution     changes wait for the next start: this build is not the known one");
        return false;
    }
    POOL.store(start_pool(start), Ordering::Release);
    let compare = crate::hud_virtual::recreate_ui_compare_stub(&raw const REBUILD as usize, base + UI_FLAG);
    let pool = crate::hooks::ui_pool_load_stub(&raw const POOL as usize);
    let call = |(rva, stock): (usize, &[u8]), stub: &[u8]| {
        let at = base + rva;
        let new = caipi_loader::transfer(0xe8, at, stock.len(), caipi_loader::place_stub(at, stub)?)?;
        Ok(caipi_loader::Change { at, old: stock.to_vec(), new })
    };
    let bytes = |(rva, stock, new): (usize, [u8; 2], [u8; 2])| caipi_loader::Change {
        at: base + rva,
        old: stock.to_vec(),
        new: new.to_vec(),
    };
    let changes = call((POOL_SIZE.0, &POOL_SIZE.1), &pool)
        .and_then(|pool| Ok(vec![pool, bytes(LEFT_OVER), bytes(KEEP_UI), call((COMPARE.0, &COMPARE.1), &compare)?]));
    // SAFETY: whole instructions of the mapped retail image, identified by
    // its hash and compared with their stock bytes before the first is
    // written; no title thread runs yet.
    match changes.and_then(|changes| unsafe { caipi_loader::patch_all(&changes) }) {
        Ok(()) => {
            BASE.store(base, Ordering::Release);
            println!(
                "resolution     a change in the menu is taken while the title runs, among the 16:9 sizes (CAIPI_LIVE_RESOLUTION); pool {} MiB",
                POOL.load(Ordering::Relaxed) >> 20
            );
            true
        }
        Err(e) => {
            println!("resolution     a change waits for the next start: the title's code was not changed: {e}");
            false
        }
    }
}

/// Whether the patches are in ([`install`]).
pub fn installed() -> bool {
    BASE.load(Ordering::Acquire) != 0
}

/// In the frame reset's second callback, on the title's thread at a frame
/// boundary: the config has the new size, the back buffers the old one.
pub fn resetting() {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    // SAFETY: aligned words of the mapped retail image, written on this thread.
    let pair = |at: usize| unsafe {
        (((base + at) as *const u32).read_volatile(), ((base + at + 4) as *const u32).read_volatile())
    };
    let (wanted, made) = (pair(CONFIG_SIZE), pair(MADE_SIZE));
    if !due(wanted, made) {
        return;
    }
    let pool = crate::hooks::ui_pool_bytes_for(wanted.0, wanted.1);
    POOL.store(pool, Ordering::Release);
    REBUILD.store(1, Ordering::Release);
    CHANGED.store(1, Ordering::Release);
    caipi_gpu::set_present_size(wanted.0, wanted.1);
    tracing::info!(from = ?made, to = ?wanted, pool_mb = pool >> 20, "resolution: the title's back buffers are made again at this reset");
}

/// After the title's own second callback: the size its interface has now,
/// which is to stay 3840x2160 whatever the output's.
pub fn sizes_set() {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || CHANGED.swap(0, Ordering::AcqRel) == 0 {
        return;
    }
    // SAFETY: aligned words of the mapped retail image, written on this thread.
    let (interface, planes) = unsafe {
        let at = (base + INTERFACE_SIZE) as *const u32;
        ((at.read_volatile(), at.add(1).read_volatile()), ((base + UI_FLAG) as *const u8).read_volatile())
    };
    if interface == (3840, 2160) {
        tracing::info!(?interface, planes, "resolution: the interface keeps its size");
    } else {
        tracing::warn!(?interface, planes, "resolution: the interface has another size: what the title draws in pixels changes size");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_new_16_9_size_makes_the_back_buffers_again() {
        assert!(due((1920, 1080), (2560, 1440)));
        assert!(due((3840, 2160), (1366, 768)));
        assert!(!due((2560, 1440), (2560, 1440)));
        assert!(!due((2560, 1440), (0, 0)));
        assert!(!due((0, 0), (2560, 1440)));
        assert!(!due((3440, 1440), (2560, 1440)));
    }

    #[test]
    fn the_pool_starts_as_the_title_has_it_and_grows_with_the_interface_planes() {
        assert_eq!(start_pool(None), 128 << 20);
        assert_eq!(start_pool(Some((3840, 2160))), 128 << 20);
        for (size, mb) in [((1280, 720), 72), ((2560, 1440), 94), ((3840, 2160), 128)] {
            assert_eq!(crate::hooks::ui_pool_bytes_for(size.0, size.1) >> 20, mb);
        }
        assert_eq!(start_pool(Some((2560, 1440))) >> 20, 94);
    }

    #[test]
    fn the_stubs_name_our_words() {
        let compare = crate::hud_virtual::recreate_ui_compare_stub(0x1122_3344_5566_7788, 0x99aa_bbcc_ddee_ff00);
        assert_eq!(compare[4..12], 0x1122_3344_5566_7788_u64.to_le_bytes());
        // The forced way skips the title's comparison: mov, cmp, pop, ret.
        assert_eq!((compare[19], usize::from(compare[20])), (0x75, compare.len() - 2 - 21));
        assert_eq!(compare[compare.len() - 2..], [0x5a, 0xc3]);
        let pool = crate::hooks::ui_pool_load_stub(0x1122_3344_5566_7788);
        assert_eq!(pool[2..10], 0x1122_3344_5566_7788_u64.to_le_bytes());
        assert_eq!(pool[10..], [0x8b, 0x09, 0xc3]);
    }
}
