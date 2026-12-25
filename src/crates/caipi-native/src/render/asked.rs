//! What the engine asks to be waited for, and what we have the card wait for (`CAIPI_PC_ASKED=1`).
//!
//! The engine's barriers say who waits for whom: what work comes before, what comes after, and what each does. We have everything wait for everything
//! ([`super::layouts`]), and every wait leaves the card empty for some microseconds. This counts both, for the log: barriers of the engine's by what they say,
//! and ours by why they are there and by how much was recorded since the one before.
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

/// Why ours are there.
pub(crate) const ENTER: u8 = 1;
pub(crate) const LEAVE: u8 = 2;
pub(crate) const SAID: u8 = 4;
pub(crate) const AFTER_WRITES: u8 = 8;
pub(crate) const OWN: u8 = 16;

#[derive(Default)]
struct Counts {
    /// The kind (0: all memory, 1: a texture, 2: a buffer), work before and after, what each does, the layouts.
    said: HashMap<(u32, [u32; 6]), u64>,
    /// Why, which layouts changed (a bit for each pair), what was done before and what comes ([`super::layouts::done`]), and how much was recorded since
    /// the last (up to 4).
    put: HashMap<(u8, u32, [u8; 2], u32), u64>,
    /// Textures whose rows went to the title's processor: width, height, format, bytes, and where.
    rows: HashMap<(u64, u32, u32, u64, u64), u64>,
}

static COUNTS: LazyLock<Mutex<Counts>> = LazyLock::new(Mutex::default);

pub(crate) fn on() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("CAIPI_PC_ASKED").is_some_and(|v| v == "1"));
    *ON
}

fn counts() -> MutexGuard<'static, Counts> {
    COUNTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A group of the engine's: its kind and its records, each `bytes` long, of which the first words say who and what (and for a texture the layouts).
///
/// # Safety
/// `records` holds `count` of them.
pub(crate) unsafe fn said(kind: u32, count: u32, records: usize) {
    let (bytes, words) = match kind {
        0 => (16, 4),
        1 => (64, 6),
        _ => (40, 4),
    };
    let mut c = counts();
    for i in 0..count as usize {
        let mut says = [0u32; 6];
        // SAFETY: the caller's.
        (0..words).for_each(|w| says[w] = unsafe { ((records + i * bytes + 4 * w) as *const u32).read_unaligned() });
        *c.said.entry((kind, says)).or_default() += 1;
    }
}

/// One of ours goes into a list.
pub(crate) fn put(why: u8, changes: u32, done: [u8; 2], since: u32) {
    *counts().put.entry((why, changes, done, since.min(4))).or_default() += 1;
}

/// The rows of a texture go to `address`, for the title's processor.
pub(crate) fn rows([width, height, format]: [u64; 3], bytes: u64, address: u64) {
    if on() {
        *counts().rows.entry((width, height as u32, format as u32, bytes, address)).or_default() += 1;
    }
}

pub(crate) fn lines() -> Vec<String> {
    if !on() {
        return Vec::new();
    }
    let c = counts();
    let mut said: Vec<_> = c.said.iter().map(|(k, n)| (*n, format!("{}:{:x?}", k.0, k.1))).collect();
    let mut put: Vec<_> = c.put.iter().map(|(k, n)| (*n, format!("{:x}/{:x}/{:x}>{:x}/{}", k.0, k.1, k.2[0], k.2[1], k.3))).collect();
    let mut rows: Vec<_> = c.rows.iter().map(|(k, n)| (*n, format!("{}x{} f{} {} KiB @{:x}", k.0, k.1, k.2, k.3 >> 10, k.4))).collect();
    drop(c);
    let of = |name: &str, all: &mut Vec<(u64, String)>| {
        all.sort_unstable_by(|a, b| b.cmp(a));
        let sum: u64 = all.iter().map(|a| a.0).sum();
        let first: Vec<_> = all.iter().take(160).map(|(n, k)| format!("{k}={n}")).collect();
        format!("PC renderer: {name} {sum} in {} kinds: {}", all.len(), first.join(" | "))
    };
    vec![of("asked by the engine:", &mut said), of("waits of ours:", &mut put), of("rows for the title's processor:", &mut rows)]
}
