//! The two tables of the hair's colours, read when the title records their
//! copy (`CAIPI_HAIR_TABLES`, on; `=0` off). Without it hair and beards
//! flicker grey, most with the frame rate capped at 30.
//!
//! The title keeps the colours of the hair on screen in two small textures,
//! a row for each, and copies both whole from a buffer every frame. A hair's
//! entry names its rows, and the rows move as characters come and go. The
//! layer read the buffer when the list was submitted, and could find the next
//! frame's rows there: a hair whose entry still named the old row then took
//! another's colour for one frame.
//!
//! The hair resolve's own descriptor table names the two textures ([`note`]);
//! a copy into either is read at its recording (`crate::list`). Every other
//! copy is still read at the submission.
//!
//! With the title's list calls only written down (`CAIPI_DEFER_LISTS`), that
//! recording is itself later than the title's call; [`read_at_call`].

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use crate::descriptor::View;

/// The hair resolve's programs (`CS_ResolveToGBufferTiled_0` to `_7`).
const RESOLVE: [&str; 8] = [
    "1c8165626a581de4",
    "0ccc14877cbec21e",
    "a83a0864ccef9b67",
    "738350c1a01b713a",
    "d240837d597ce9d1",
    "f7fecc64e2b98ed5",
    "0c0380d9ec648626",
    "54bcc8478432ba15",
];

/// A hash's first eight digits as one word.
const fn head(hash: &[u8]) -> u64 {
    u64::from_le_bytes([hash[0], hash[1], hash[2], hash[3], hash[4], hash[5], hash[6], hash[7]])
}

/// [`RESOLVE`]'s first words: what a dispatch compares first ([`resolves`]).
const HEADS: [u64; 8] = {
    let mut heads = [0u64; 8];
    let mut i = 0;
    while i < RESOLVE.len() {
        heads[i] = head(RESOLVE[i].as_bytes());
        i += 1;
    }
    heads
};

/// Where the resolve's first table (root slot 0) holds their views, in bytes.
pub(crate) const VIEWS_AT: [u64; 2] = [31 * 32, 32 * 32];

/// `CAIPI_HAIR_TABLES` (on; `=0` or `=off` off: every copy read at the
/// submission, as before).
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "CAIPI_HAIR_TABLES", "hair colour tables: their copies read when recorded")
}

/// `CAIPI_HAIR_SNAPSHOT=1` (off by default): where the title's list calls are
/// only written down, a table's copy is read at the title's call, on its
/// thread, and the bytes go along with the call (`crate::list`, `HairCopy`).
/// Off, they are read when a thread of ours translates the call, by when the
/// title may have the next frame's rows there. Asked at
/// every texture copy of the title's: one load.
pub(crate) fn read_at_call() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_HAIR_SNAPSHOT");
        tracing::info!(on, "hair tables: their copies read at the title's call, not at its translation (CAIPI_HAIR_SNAPSHOT)");
        on
    })
}

/// The two textures, as the last resolve named them (0: none yet).
struct Tables([AtomicUsize; 2]);

static TABLES: Tables = Tables::new();

impl Tables {
    const fn new() -> Tables {
        Tables([const { AtomicUsize::new(0) }; 2])
    }

    fn note(&self, views: [Option<View>; 2]) {
        for (table, view) in self.0.iter().zip(views) {
            if let Some(View::Shader(resource, _)) = view {
                table.store(resource, Relaxed);
            }
        }
    }

    fn holds(&self, resource: usize) -> bool {
        resource != 0 && self.0.iter().any(|t| t.load(Relaxed) == resource)
    }

    /// The title released `resource`: a new object at its address is not a
    /// table until a resolve names it.
    fn forget(&self, resource: usize) {
        for table in &self.0 {
            let _ = table.compare_exchange(resource, 0, Relaxed, Relaxed);
        }
    }
}

/// Whether the program `hash` is one of the hair resolve's (none with the
/// switch off). A dispatch's check: one word compared before the names.
pub(crate) fn resolves(hash: &str) -> bool {
    on() && is_resolve(hash)
}

fn is_resolve(hash: &str) -> bool {
    let bytes = hash.as_bytes();
    bytes.len() >= 8 && HEADS.contains(&head(bytes)) && RESOLVE.contains(&hash)
}

/// The hair resolve runs with these views at [`VIEWS_AT`].
pub(crate) fn note(views: [Option<View>; 2]) {
    TABLES.note(views);
}

/// The title released the object `resource` (`crate::resource`).
pub(crate) fn forget(resource: usize) {
    if resource != 0 {
        TABLES.forget(resource);
    }
}

/// Whether a texture copy into `resource` (`footprint`: into a buffer, by
/// its placed footprint) reads its source when it is recorded, not at the
/// submission (`crate::list`): a copy into one of the two tables. Said once.
pub(crate) fn read_at_recording(footprint: bool, resource: usize) -> bool {
    let read = !footprint && is_table(resource);
    if read && !SAID.swap(true, Relaxed) {
        tracing::info!("hair tables: their copies read when recorded, not at the submission");
    }
    read
}

static SAID: AtomicBool = AtomicBool::new(false);

/// Whether the texture object `resource` is one of the two tables.
pub(crate) fn is_table(resource: usize) -> bool {
    TABLES.holds(resource)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_textures_the_last_resolve_named_are_tables() {
        let tables = Tables::new();
        // Before the first resolve none is, the null object neither.
        assert!(!tables.holds(0) && !tables.holds(0x10));
        tables.note([Some(View::Shader(0x10, None)), Some(View::Shader(0x20, None))]);
        assert!(tables.holds(0x10) && tables.holds(0x20) && !tables.holds(0x30));
        // A view that is missing or of another kind leaves the one known.
        tables.note([None, Some(View::Constant(0x30, 256))]);
        assert!(tables.holds(0x10) && tables.holds(0x20) && !tables.holds(0x30));
        // Made again by the title: the new one, and no longer the old.
        tables.note([Some(View::Shader(0x40, None)), None]);
        assert!(tables.holds(0x40) && !tables.holds(0x10));
    }

    #[test]
    fn a_released_table_is_forgotten_and_only_it() {
        let tables = Tables::new();
        tables.note([Some(View::Shader(0x10, None)), Some(View::Shader(0x20, None))]);
        tables.forget(0x10);
        assert!(!tables.holds(0x10) && tables.holds(0x20));
        // Another object released: the tables stay.
        tables.forget(0x30);
        assert!(tables.holds(0x20));
        // Named again by a later resolve: a table again.
        tables.note([Some(View::Shader(0x10, None)), None]);
        assert!(tables.holds(0x10) && tables.holds(0x20));
    }

    #[test]
    fn only_a_copy_into_a_table_texture_is_read_at_recording() {
        TABLES.note([Some(View::Shader(0x7a10, None)), Some(View::Shader(0x7a20, None))]);
        assert!(read_at_recording(false, 0x7a10) && read_at_recording(false, 0x7a20));
        // Into a buffer by footprint, or into any other texture: at the submission.
        assert!(!read_at_recording(true, 0x7a10));
        assert!(!read_at_recording(false, 0x7a30) && !read_at_recording(false, 0));
        forget(0x7a10);
        assert!(!read_at_recording(false, 0x7a10) && read_at_recording(false, 0x7a20));
        forget(0x7a20);
    }

    #[test]
    fn a_table_copy_keeps_the_rows_it_had_when_recorded() {
        // The title's buffer of this frame's rows, copied into the list's upload memory.
        let mut rows = vec![0x11u8; 64 * 4 * 150];
        let mut upload = vec![0u8; rows.len()];
        crate::host::fill_at_recording(upload.as_mut_ptr(), rows.as_ptr(), rows.len());
        // The title writes the next frame's rows there before the submission.
        rows.fill(0x22);
        assert!(upload.iter().all(|&b| b == 0x11), "the copy took the next frame's rows");
    }

    #[test]
    fn the_resolve_is_told_by_its_whole_hash() {
        for hash in RESOLVE {
            assert!(is_resolve(hash), "{hash}");
        }
        assert!(!is_resolve("1c81") && !is_resolve(""));
        // The first word alone is not enough.
        assert!(!is_resolve("1c8165620000000") && !is_resolve("1c81656200000000"));
        assert!(!is_resolve("71883e40620a567a"));
    }
}
