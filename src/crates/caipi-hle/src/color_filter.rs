//! The game's warm yellow-green tint, as strong as asked (`yellow_filter` in the settings, `CAIPI_YELLOW_FILTER`): 1 is
//! the game's own look, 0 has none of it.
//!
//! Every frame the title mixes the weather's and the place's values into one array of floats. One function takes the
//! array's color temperature, target and tint, for the picture. Ours runs right before it and, while less than all of
//! the tint is asked for, leaves that share of the two values; 0 is neutral for both. With all of it nothing is
//! written, and the title's next frame has its own values again. The two are found by name in the title's own table.
//!
//! Adapted from Tequila (recompdev/tequila, commit 31c1a99d) and Beer 0.15.6 (Beer-XOF, GPL-3.0-or-later).

use std::sync::atomic::{
    AtomicU8, AtomicU32, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Copies title memory; false if any of it cannot be read.
fn read(at: usize, bytes: &mut [u8]) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut copied = 0;
    // SAFETY: Windows checks the source; `bytes` is as long as said.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const _, bytes.as_mut_ptr().cast(), bytes.len(), &mut copied) };
    ok != 0 && copied == bytes.len()
}

/// The function that takes the color temperature. It has no arguments.
const READER: usize = 0x49_6BF0;
/// The one call of it in the program.
const READ_CALL: (usize, [u8; 5]) = (0x52A_9BF6, [0xE8, 0xF5, 0xCF, 0x1E, 0xFB]);
/// The array of the frame's values, and the floats from there to the end of the program's data.
const FRAME: usize = 0xAB4_8D40;
const CELLS: u32 = 0x2_1596;
/// The table of names, filled once as the title starts: a pointer to pairs of (hash, place), how many (u16), and
/// whether it is whole (1; 0 while it is being filled).
const NAMES: usize = 0x764_B2C8;
const NAME_COUNT: usize = 0x764_B2D0;
const NAMES_WHOLE: usize = 0x764_B2C0;
/// More names than this is no table.
const MOST_NAMES: usize = 8192;

/// `joaat` of `color_temperature_target` and `color_temperature_tint`.
const WANTED: [u32; 2] = [0x9130_F059, 0x9C27_E2F7];

/// The share that stays (a float).
static SHARE: AtomicU32 = AtomicU32::new(1f32.to_bits());

const NOT_HOOKED: u8 = 0;
const HOOKED: u8 = 1;
const MISSING: u8 = 2;
static HOOK: AtomicU8 = AtomicU8::new(NOT_HOOKED);

static BASE: AtomicUsize = AtomicUsize::new(0);
/// Where the two values are, once found (0 until then). The first is stored last.
static FOUND: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
/// What was last written to them (at first no number).
static WROTE: [AtomicU32; 2] = [const { AtomicU32::new(f32::NAN.to_bits()) }; 2];

/// How much of the tint stays, 0 to 1; not chosen: all of it.
pub fn set(share: Option<f32>) {
    let share = share.filter(|s| s.is_finite()).map_or(1.0, |s| s.clamp(0.0, 1.0));
    SHARE.store(share.to_bits(), Relaxed);
}

/// The menu's line: empty while it works.
pub fn status() -> String {
    match HOOK.load(Acquire) {
        HOOKED => String::new(),
        MISSING => "Not active: the game has no such values.".into(),
        _ => "Not active: not for this version of the game.".into(),
    }
}

/// What to write in place of `found` so that `share` of it stays.
fn toned(found: f32, share: f32, wrote: u32) -> Option<f32> {
    (found.is_finite() && found.to_bits() != wrote).then_some(found * share)
}

/// The places of [`WANTED`] in the array, by the title's table.
fn places(table: impl IntoIterator<Item = (u32, u32)>) -> Option<[u32; 2]> {
    let mut found = [None; 2];
    for (hash, place) in table {
        if let Some(n) = WANTED.iter().position(|w| *w == hash) {
            found[n].get_or_insert(place);
        }
    }
    let [Some(a), Some(b)] = found else { return None };
    (a < CELLS && b < CELLS).then_some([a, b])
}

fn cells(base: usize) -> Option<[usize; 2]> {
    let first = FOUND[0].load(Acquire);
    if first != 0 {
        return Some([first, FOUND[1].load(Relaxed)]);
    }
    // SAFETY: globals of the program at `base`, which is this build's.
    let (whole, table, count) = unsafe {
        (
            ((base + NAMES_WHOLE) as *const u8).read_volatile(),
            ((base + NAMES) as *const usize).read_volatile(),
            usize::from(((base + NAME_COUNT) as *const u16).read_volatile()),
        )
    };
    if whole != 1 || table == 0 || count == 0 {
        return None;
    }
    let mut bytes = vec![0; count.min(MOST_NAMES) * 8];
    let u32_at = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let places = (count <= MOST_NAMES && read(table, &mut bytes))
        .then(|| places(bytes.chunks_exact(8).map(|pair| (u32_at(pair), u32_at(&pair[4..])))))
        .flatten();
    let Some(places) = places else {
        tracing::warn!("color filter: its values are not among the game's {count}, the tint stays as it is");
        HOOK.store(MISSING, Release);
        return None;
    };
    tracing::info!("color filter: found at places {} and {} of {count}", places[0], places[1]);
    let at = places.map(|place| base + FRAME + place as usize * 4);
    FOUND[1].store(at[1], Relaxed);
    FOUND[0].store(at[0], Release);
    Some(at)
}

unsafe fn hold(cells: [usize; 2], share: f32) {
    for (at, wrote) in cells.into_iter().zip(&WROTE) {
        // SAFETY: by contract.
        let found = unsafe { (at as *const f32).read_volatile() };
        if let Some(toned) = toned(found, share, wrote.load(Relaxed)) {
            wrote.store(toned.to_bits(), Relaxed);
            // SAFETY: by contract.
            unsafe { (at as *mut f32).write_volatile(toned) };
        }
    }
}

extern "system" fn before_reader() -> u64 {
    let (base, share) = (BASE.load(Acquire), f32::from_bits(SHARE.load(Relaxed)));
    if share < 1.0
        && HOOK.load(Acquire) == HOOKED
        && let Some(cells) = cells(base)
    {
        // SAFETY: floats in the title's array (their places are checked), which this thread fills.
        unsafe { hold(cells, share) };
    }
    // SAFETY: the function the call named, which takes nothing.
    let reader: extern "system" fn() -> u64 = unsafe { std::mem::transmute(base + READER) };
    reader()
}

/// Puts [`before_reader`] in. Another build, or other bytes there: the tint stays as it is.
///
/// # Safety
/// The program whose hash is `hash` is mapped at `base`, and nothing of it runs yet.
pub unsafe fn install(hash: &str, base: usize) {
    if hash != BUILD {
        tracing::warn!("color filter: not for this build of the game, the tint stays as it is");
        return;
    }
    BASE.store(base, Release);
    let (rva, bytes) = READ_CALL;
    // SAFETY: by contract; the bytes are compared, and ours goes on to the function the call named.
    match unsafe { caipi_loader::call_site(base + rva, &bytes, before_reader as *const () as usize) } {
        Ok(()) => HOOK.store(HOOKED, Release),
        Err(e) => tracing::warn!("color filter: title+{rva:#x} not changed ({e}), the tint stays as it is"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joaat(name: &str) -> u32 {
        let mut h = 0u32;
        for b in name.bytes() {
            h = h.wrapping_add(u32::from(b));
            h = h.wrapping_add(h << 10);
            h ^= h >> 6;
        }
        h = h.wrapping_add(h << 3);
        h ^= h >> 11;
        h.wrapping_add(h << 15)
    }

    #[test]
    fn the_places_belong_together() {
        assert_eq!(WANTED, ["color_temperature_target", "color_temperature_tint"].map(joaat));
        let (rva, bytes) = READ_CALL;
        let rel = i32::from_le_bytes(bytes[1..].try_into().unwrap()) as isize;
        assert_eq!((bytes[0], (rva + 5).wrapping_add_signed(rel)), (0xE8, READER));
        let data = 0x67E_2000..0x67E_2000 + 0x43E_C398;
        assert_eq!(FRAME + CELLS as usize * 4, data.end);
        assert!([FRAME, NAMES, NAME_COUNT, NAMES_WHOLE].iter().all(|at| data.contains(at)));
    }

    #[test]
    fn both_values_are_found_by_name_and_inside_the_array() {
        let [target, tint] = WANTED;
        assert_eq!(places([(1, 0), (tint, 7), (2, 8), (target, 3), (target, 9)]), Some([3, 7]));
        assert_eq!(places([(target, 3)]), None);
        assert_eq!(places([(target, 3), (tint, CELLS)]), None);
        assert_eq!(places([]), None);
    }

    #[test]
    fn a_share_is_taken_once_of_each_value_the_title_writes() {
        let mut array = [-8.0f32, 5.0];
        let at = [0, 1].map(|n| &raw mut array[n] as usize);
        let now = || at.map(|a| unsafe { (a as *const f32).read_volatile() });
        let hold = |share| unsafe { hold(at, share) };
        hold(0.5);
        assert_eq!(now(), [-4.0, 2.5]);
        hold(0.5);
        assert_eq!(now(), [-4.0, 2.5]);
        for (n, v) in [-8.0f32, f32::NAN].into_iter().enumerate() {
            unsafe { (at[n] as *mut f32).write_volatile(v) };
        }
        hold(0.0);
        assert!(now()[0] == 0.0 && now()[1].is_nan());

        for (asked, want) in [(None, 1.0), (Some(0.0), 0.0), (Some(0.35), 0.35), (Some(7.0), 1.0), (Some(f32::NAN), 1.0)] {
            set(asked);
            assert_eq!(f32::from_bits(SHARE.load(Relaxed)), want, "{asked:?}");
        }
        set(None);
    }
}
