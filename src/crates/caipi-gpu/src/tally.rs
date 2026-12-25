//! Counts a twin's shader keeps while it runs (development; only with
//! `CAIPI_RECORD_READ`): a raw buffer such a program writes, to learn how many
//! vertices and triangles the title's mesh groups really have. What a program
//! declares at most, and not what a group uses, is what the card reserves for
//! the group, so a program whose groups never fill it could declare less.
//!
//! The file of a twin (`crate::recordread`) asks for the slot of the buffer's
//! view in the view heap with a dword of kind [`USER_TALLY`]; 0 says there is
//! none, and the program must then count nothing. A program has a row of
//! [`ROW`] dwords, at the place written into its code: the groups, the most
//! vertices, the most triangles, one unused, then groups by vertices in
//! eights ([`VERTICES`]) and by triangles ([`TRIANGLES`]).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::descriptor::host::HostHeap;
use crate::object::This;

/// The user-data dword that is the slot of the buffer's view.
pub(crate) const USER_TALLY: u32 = 0x7f00_0002;

const ROW: usize = 128;
const ROWS: usize = 128;
/// Where a row's counts by vertices begin: 0, 1 to 8, 9 to 16, … 121 to 128.
const VERTICES: usize = 4;
const TRIANGLES: usize = 24;
const STEPS: usize = 17;

struct Tally {
    buffer: ID3D12Resource,
    counts: *const u32,
}
// SAFETY: a mapping kept for the run, read only here, whatever the card writes meanwhile.
unsafe impl Send for Tally {}
// SAFETY: as above.
unsafe impl Sync for Tally {}

static TALLY: OnceLock<Option<Tally>> = OnceLock::new();
/// The view's slot by view heap.
static SLOTS: Mutex<Option<HashMap<usize, u32>>> = Mutex::new(None);

fn slots() -> std::sync::MutexGuard<'static, Option<HashMap<usize, u32>>> {
    SLOTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The slot of the buffer's view under title view heap `heap`; 0 without one.
pub(crate) fn slot(heap: usize) -> u32 {
    if heap == 0 {
        return 0;
    }
    let made = TALLY.get_or_init(|| {
        let size = (ROW * ROWS * 4) as u64;
        let (buffer, data) = crate::host::host()?.shared_buffer(crate::hostmem::Pool::Diagnostics, size)?;
        // SAFETY: a fresh mapping of that many bytes.
        unsafe { std::ptr::write_bytes(data, 0, size as usize) };
        Some(Tally { buffer, counts: data.cast() })
    });
    let (Some(tally), Some(host)) = (made, crate::descriptor::heap(heap as This).host()) else { return 0 };
    let mut slots = slots();
    let slots = slots.get_or_insert_default();
    *slots.entry(std::ptr::from_ref(host) as usize).or_insert_with(|| {
        let Some(at) = host.dynamic(1) else { return 0 };
        host.raw_uav_at(at, &tally.buffer, 0, (ROW * ROWS * 4) as u64);
        tracing::info!(slot = at, "tally: a view of the counts in this view heap");
        at
    })
}

/// `host` is being destroyed.
pub(crate) fn forget(host: &HostHeap) {
    if let Some(slots) = slots().as_mut() {
        slots.remove(&(std::ptr::from_ref(host) as usize));
    }
}

/// The rows with groups in them, for the log.
pub(crate) fn say() {
    let Some(Some(tally)) = TALLY.get() else { return };
    // SAFETY: inside the mapping.
    let rows: Vec<String> = (0..ROWS)
        .filter_map(|row| line(row, &std::array::from_fn(|i| unsafe { tally.counts.add(row * ROW + i).read_volatile() })))
        .collect();
    if !rows.is_empty() {
        tracing::info!("tally: {}", rows.join("; "));
    }
}

fn line(row: usize, counts: &[u32; ROW]) -> Option<String> {
    let [groups, vertices, triangles, ..] = *counts;
    let by = |from: usize| counts[from..from + STEPS].iter().map(u32::to_string).collect::<Vec<_>>().join(" ");
    (groups > 0).then(|| {
        format!(
            "row {row}: {groups} groups, at most {vertices} vertices and {triangles} triangles, by 8 vertices [{}], by 8 triangles [{}]",
            by(VERTICES),
            by(TRIANGLES)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_is_told_when_it_has_groups() {
        let mut counts = [0; ROW];
        assert_eq!(line(3, &counts), None);
        (counts[0], counts[1], counts[2]) = (5, 96, 128);
        (counts[VERTICES + 12], counts[TRIANGLES + 16]) = (5, 4);
        let told = line(3, &counts).unwrap();
        assert!(told.starts_with("row 3: 5 groups, at most 96 vertices and 128 triangles"), "{told}");
        assert!(told.contains("[0 0 0 0 0 0 0 0 0 0 0 0 5 0 0 0 0]") && told.ends_with("0 4]"), "{told}");
        const { assert!(TRIANGLES >= VERTICES + STEPS && TRIANGLES + STEPS <= ROW) };
    }
}
