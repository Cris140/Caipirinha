//! `CAIPI_TEX_FLAGS_CENSUS=1` (diagnostics, off by default): a count of the
//! host textures made for the title's textures by the flags the title asked
//! for and the flags the host texture got (`crate::resource::host_texture`),
//! with their bytes and how they are made (committed, placed in the alias
//! pool's heap, placed in a heap of the layer's for a texture the title
//! placed itself), and of the textures with unordered access that a view of
//! that access was ever made of (`crate::descriptor::host`). Said at INFO a
//! minute, three minutes and ten minutes after the first texture.
//!
//! It answers whether the host textures carry unordered access the title did
//! not ask for (they do not: `host_desc` keeps the title's own flags, and
//! takes the access away from depth textures), and how many render targets
//! the title itself asks unordered access for and never writes so.
//!
//! Off: one load of a set flag at each texture made and each unordered view
//! of a texture, nothing else.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

/// How the host texture was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Made {
    /// Committed, for a title texture object.
    Committed,
    /// Placed in the alias pool's heap (`crate::poolheap`).
    Pooled,
    /// Placed in a heap of the layer's, for a texture the title placed in
    /// its memory (`crate::texheap`).
    Placed,
}

const TARGET: u32 = 1;
const DEPTH: u32 = 2;
const UNORDERED: u32 = 4;

/// Entries of [`Census::unordered`] at most: a bound, not a count expected.
const MOST: usize = 1 << 16;
/// When the lines are said, in seconds after the first texture.
const AT: [u64; 3] = [60, 180, 600];

#[derive(Default, Clone, Copy)]
struct Count {
    textures: u64,
    bytes: u64,
    castable: u64,
}

#[derive(Default)]
struct Census {
    /// By (title flags, host flags, how made).
    by_flags: HashMap<(u32, u32, Made), Count>,
    /// Host textures with unordered access, by address: host flags, bytes,
    /// whether a view of that access was made of it. A texture made at an
    /// address of one let go takes its entry.
    unordered: HashMap<usize, (u32, u64, bool)>,
    /// Unordered views of textures with the render target or depth flag,
    /// and of others.
    views: [u64; 2],
    first: Option<Instant>,
    said: usize,
}

static CENSUS: Mutex<Option<Census>> = Mutex::new(None);

/// Whether `CAIPI_TEX_FLAGS_CENSUS` is on; read once.
#[inline]
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_TEX_FLAGS_CENSUS");
        if on {
            tracing::info!("texture flags census on (CAIPI_TEX_FLAGS_CENSUS): lines at 1, 3 and 10 minutes");
        }
        on
    })
}

/// A host texture `texture` made for a title texture the title described
/// with resource flags `title`, with `castable` formats or not.
pub(crate) fn made(title: u32, texture: &ID3D12Resource, how: Made, castable: bool) {
    // SAFETY: a plain query of a live texture.
    let desc = unsafe { texture.GetDesc() };
    let host = desc.Flags.0 as u32;
    let bytes = crate::hostmem::allocation_bytes(&desc).unwrap_or(0);
    let mut guard = CENSUS.lock().unwrap_or_else(|e| e.into_inner());
    let census = guard.get_or_insert_with(Census::default);
    census.first.get_or_insert_with(Instant::now);
    let count = census.by_flags.entry((title & 0xff, host, how)).or_default();
    count.textures += 1;
    count.bytes += bytes;
    count.castable += u64::from(castable);
    if host & UNORDERED != 0 && (census.unordered.len() < MOST || census.unordered.contains_key(&(texture.as_raw() as usize))) {
        census.unordered.insert(texture.as_raw() as usize, (host, bytes, false));
    }
    say(census);
}

/// An unordered access view made of host texture `texture`.
pub(crate) fn unordered_view(texture: &ID3D12Resource) {
    let mut guard = CENSUS.lock().unwrap_or_else(|e| e.into_inner());
    let census = guard.get_or_insert_with(Census::default);
    let shaped = match census.unordered.get_mut(&(texture.as_raw() as usize)) {
        Some(entry) => {
            entry.2 = true;
            entry.0 & (TARGET | DEPTH) != 0
        }
        None => {
            // SAFETY: a plain query of a live texture.
            let flags = unsafe { texture.GetDesc() }.Flags.0 as u32;
            flags & (TARGET | DEPTH) != 0
        }
    };
    census.views[usize::from(!shaped)] += 1;
    say(census);
}

fn say(census: &mut Census) {
    let Some(first) = census.first else { return };
    let Some(&at) = AT.get(census.said) else { return };
    let seconds = first.elapsed().as_secs();
    if seconds < at {
        return;
    }
    census.said += 1;
    let mut rows: Vec<_> = census.by_flags.iter().map(|(&k, &c)| (k, c)).collect();
    rows.sort_by(|a, b| b.1.bytes.cmp(&a.1.bytes));
    let mut added = [0u64; 2];
    let mut dropped = [0u64; 2];
    let mut lines = String::new();
    for ((title, host, how), c) in &rows {
        let (t, h) = (title & 0xf, host & 0xf);
        if h & !t != 0 {
            added[0] += c.textures;
            added[1] += c.bytes;
        }
        if t & !h != 0 {
            dropped[0] += c.textures;
            dropped[1] += c.bytes;
        }
        use std::fmt::Write;
        let _ = write!(
            lines,
            "\n  title {title:#04x} host {host:#04x} {how:?}: {} textures, {} MiB, {} castable",
            c.textures,
            c.bytes >> 20,
            c.castable
        );
    }
    // Render targets (and depth, which the host never gives unordered
    // access) with unordered access, written so or not.
    let (mut shaped, mut shaped_bytes, mut shaped_never, mut shaped_never_bytes) = (0u64, 0u64, 0u64, 0u64);
    let (mut plain, mut plain_never) = (0u64, 0u64);
    for &(flags, bytes, viewed) in census.unordered.values() {
        if flags & (TARGET | DEPTH) != 0 {
            shaped += 1;
            shaped_bytes += bytes;
            if !viewed {
                shaped_never += 1;
                shaped_never_bytes += bytes;
            }
        } else {
            plain += 1;
            plain_never += u64::from(!viewed);
        }
    }
    tracing::info!(
        seconds,
        added_textures = added[0],
        added_mib = added[1] >> 20,
        dropped_textures = dropped[0],
        dropped_mib = dropped[1] >> 20,
        target_unordered = shaped,
        target_unordered_mib = shaped_bytes >> 20,
        target_unordered_never_viewed = shaped_never,
        target_unordered_never_viewed_mib = shaped_never_bytes >> 20,
        unordered_only = plain,
        unordered_only_never_viewed = plain_never,
        unordered_views_of_targets = census.views[0],
        unordered_views_of_others = census.views[1],
        "texture flags census (CAIPI_TEX_FLAGS_CENSUS): host textures for the title's by title flags (0x1 target, \
         0x2 depth, 0x4 unordered, 0x8 no shader access) and host flags; added/dropped: host flags the title did \
         not ask for / asked for and did not get; target_unordered*: render targets with unordered access by \
         address (a texture let go stays counted until another takes its address), never_viewed: no unordered view \
         was ever made of it{lines}"
    );
}
