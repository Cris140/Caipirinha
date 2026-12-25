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
use streamed::Aim;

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
    // (What the player chose says nothing of what the engine cannot do without.)
    let chosen = outside().stream_budget.map(|bytes| Aim { bytes, least: &streamed::SAME_FOR_ALL });
    let aim = chosen.or_else(|| small_card(crate::render::card_memory(), crate::render::card_room()));
    // SAFETY: the caller's.
    unsafe { streamed::install(base, streamed::Asked { aim, awaited: outside().awaited }) }
}

/// How much of the world the game should aim for with a card of so many bytes, of which Windows gives us `room` (0: nobody knows). One with 10 GiB
/// and more takes it as it is. Of a smaller one, all but 4 GiB: so much goes to pictures, structures of the rays and all else; and no kind gets less
/// than the smaller console has of it, which the game was made to look right with. (It was a third of the card, and the same part of every kind: of
/// some kinds 34 MiB, where the game never has less than 80. What lies in the streets went to its coarsest levels then.) With less than 7 GiB there
/// is no room for that: a third of it, but nothing off the kinds that are the same for every console.
fn small_card(bytes: u64, room: u64) -> Option<Aim> {
    const REST: u64 = 4 << 30;
    if bytes == 0 || bytes >= 10 << 30 {
        return None;
    }
    let third = bytes / 3;
    if bytes < 7 << 30 {
        return Some(Aim { bytes: third, least: &streamed::SAME_FOR_ALL });
    }
    let room = if room == 0 { bytes } else { room.min(bytes) };
    Some(Aim { bytes: room.saturating_sub(REST).max(third), least: &streamed::SMALLER_CONSOLE })
}

#[cfg(test)]
#[test]
fn small_cards_aim_for_what_they_have_room_for() {
    let mb = |n: u64| n << 20;
    let aim = |bytes, room| small_card(mb(bytes), mb(room)).map(|a| (a.bytes >> 20, a.least[3] >> 20, a.least[0] >> 20));
    assert_eq!((aim(0, 0), aim(24_348, 23_554), aim(10_240, 9_400)), (None, None, None));
    // A card of 8 GB, with the room Windows gives, with little of it, and with nobody to ask.
    assert_eq!((aim(7_895, 7_127), aim(7_895, 5_000), aim(7_895, 0)), (Some((3_031, 80, 1_029)), Some((2_631, 80, 1_029)), Some((3_799, 80, 1_029))));
    // One of 6 GB.
    assert_eq!(aim(5_955, 5_200), Some((1_985, 80, 0)));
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
