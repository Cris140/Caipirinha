//! The game's memory, as far as the card has to be shown it. (Of `system` in the project this is adapted from: its files, saves, window, threads and
//! the rest are with the program around.)
mod memory;
pub(crate) mod pieces;
mod streamed;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::core::HSTRING;

use crate::outside::outside;

pub(crate) use memory::{Allocate, Free, allocator, imports};

/// What the program asks another library for and gets from us: the library, the name, the address.
pub(crate) type Ours = (&'static str, &'static str, usize);

/// Where the game's program is mapped.
static BASE: AtomicUsize = AtomicUsize::new(0);
fn base() -> usize {
    BASE.load(Relaxed)
}

/// The game's program is mapped there.
pub(crate) fn is_at(base: usize) {
    BASE.store(base, Relaxed);
}

/// Puts our memory in the place of the console's: the heaps and the ranges of addresses.
///
/// # Safety
/// `base` is where the program of the build [`crate::title::BUILD`] is mapped, and none of its code has run.
pub(crate) unsafe fn memory(base: usize) -> Result<(), String> {
    // SAFETY: the caller's.
    unsafe { memory::install(base) }
}

/// And the pool of what is streamed. Behind [`memory`] and the renderer.
///
/// # Safety
/// As [`memory`].
pub(crate) unsafe fn streamed(base: usize) -> Result<(), String> {
    let target = outside().stream_budget.or_else(|| small_card(crate::render::card_memory()));
    // SAFETY: the caller's.
    unsafe { streamed::install(base, streamed::Asked { target, awaited: outside().awaited }) }
}

/// How much of the world the game should aim for with a card of so many bytes: for one with less than 10 GiB, a third of them.
fn small_card(bytes: u64) -> Option<u64> {
    (bytes != 0 && bytes < 10 << 30).then_some(bytes / 3)
}

/// How the game's memory stands, for the log; nothing if it is not ours.
pub(crate) fn line() -> Option<String> {
    (base() != 0).then(|| format!("system: {}; {}", streamed::line(), memory::line()))
}

/// How many bytes are left for us on the disk of a folder. (If Windows does not say: as many as anybody wants.)
fn free_on_disk(folder: &Path) -> u64 {
    let mut free = u64::MAX;
    // SAFETY: a path and a place of our own.
    if let Err(e) = unsafe { GetDiskFreeSpaceExW(&HSTRING::from(folder), Some(&mut free), None, None) } {
        tracing::warn!("the room left on {} is not known: {e}", folder.display());
        return u64::MAX;
    }
    free
}

/// Whether the disk of a folder has room for what is kept only to save time. The last of it belongs to the saves, and to Windows.
pub(crate) fn roomy(folder: &Path) -> bool {
    const STAYS: u64 = 4 << 30;
    free_on_disk(folder) >= STAYS
}
