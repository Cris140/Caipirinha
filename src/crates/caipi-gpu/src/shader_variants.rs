//! `CAIPI_SHADER_VARIANTS=<folder>`: programs whose translation runs in another form, made
//! offline by the same translator with other clean-up switches (or with one more pass) and
//! kept because the card runs it faster (`CAIPI_RECORD_READ`, `crate::recordread`).
//!
//! Not `crate::shader_replace`: a replacement is other code with an interface of its own, so
//! its pipelines leave the shared root signatures and its views are read as structures at
//! every entry. A variant is the translation's own code in another order: its interface (user
//! data, views, half-precision accesses, samplers) is the one the translation at hand
//! declares, so only the DXIL is taken, and everything the host knows of the program stays.
//!
//! The folder holds one `<hash>.twin` a program, the file `CAIPI_RECORD_READ` measured
//! (`CAIPTWN1`, the BLAKE3 of the translation it stands in for, dwords for the measuring host
//! alone, the code). A program whose translation is not that one, byte for byte, keeps it: a
//! new translator or another switch turns the folder off by itself. The pipelines that read
//! their constants through the lists and those with a quad mask keep the translation too.

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const MAGIC: &[u8] = b"CAIPTWN1";

struct Variant {
    base: [u8; 32],
    code: Vec<u8>,
}

#[derive(Default)]
struct Folder {
    files: HashMap<String, Variant>,
    identity: [u8; 32],
}

/// Programs that run a variant, and whose translation is not the one theirs was made from.
static TAKEN: AtomicU64 = AtomicU64::new(0);
static OTHER: AtomicU64 = AtomicU64::new(0);

fn folder() -> &'static Folder {
    static FOLDER: OnceLock<Folder> = OnceLock::new();
    FOLDER.get_or_init(|| {
        let Some(dir) = std::env::var_os("CAIPI_SHADER_VARIANTS").filter(|d| !d.is_empty() && d != "0") else {
            return Folder::default();
        };
        let made = read(Path::new(&dir));
        tracing::info!(folder = ?dir, programs = made.files.len(), "CAIPI_SHADER_VARIANTS: translations in another form");
        made
    })
}

fn read(dir: &Path) -> Folder {
    let mut names: Vec<_> = match std::fs::read_dir(dir) {
        Ok(entries) => entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "twin")).collect(),
        Err(e) => {
            tracing::warn!(folder = %dir.display(), error = %e, "CAIPI_SHADER_VARIANTS: not read, the translations stay");
            return Folder::default();
        }
    };
    names.sort();
    let mut files = HashMap::new();
    let mut hash = blake3::Hasher::new();
    for path in names {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else { continue };
        let Some((bytes, variant)) = std::fs::read(&path).ok().and_then(|b| parse(&b).map(|v| (b, v))) else {
            tracing::warn!(file = %path.display(), "CAIPI_SHADER_VARIANTS: not a variant's file, left out");
            continue;
        };
        hash.update(stem.as_bytes());
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);
        files.insert(stem, variant);
    }
    Folder { files, identity: *hash.finalize().as_bytes() }
}

/// A file whole, or none.
fn parse(b: &[u8]) -> Option<Variant> {
    let rest = b.strip_prefix(MAGIC)?;
    let (base, rest) = rest.split_first_chunk::<32>()?;
    let (extra, rest) = rest.split_first_chunk::<4>()?;
    let rest = rest.get((u32::from_le_bytes(*extra) as usize).checked_mul(16)?..)?;
    let (length, code) = rest.split_first_chunk::<4>()?;
    (u32::from_le_bytes(*length) as usize == code.len() && code.starts_with(b"DXBC"))
        .then(|| Variant { base: *base, code: code.to_vec() })
}

/// `others` (`crate::shader_replace::identity` and what lies over it) and what the folder holds,
/// for the pipelines' warm manifest (`pipeline::manifest`); `others` itself with no variants.
pub(crate) fn identity(others: [u8; 32]) -> [u8; 32] {
    let folder = folder();
    if folder.files.is_empty() { others } else { *blake3::hash(&[others, folder.identity].concat()).as_bytes() }
}

/// Puts the variant of program `hash` in place of `dxil`, the translation at hand, if the
/// folder has one made from it.
pub(crate) fn apply(hash: &str, dxil: &mut Vec<u8>) {
    let Some(variant) = folder().files.get(hash) else { return };
    let same = blake3::hash(dxil).as_bytes() == &variant.base;
    let (taken, other) = if same {
        dxil.clone_from(&variant.code);
        (TAKEN.fetch_add(1, Relaxed) + 1, OTHER.load(Relaxed))
    } else {
        (TAKEN.load(Relaxed), OTHER.fetch_add(1, Relaxed) + 1)
    };
    tracing::debug!(%hash, same, taken, other, "shader variant: put in the translation's place where it is made from it");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(base: [u8; 32], extra: u32, code: &[u8]) -> Vec<u8> {
        let mut b = MAGIC.to_vec();
        b.extend(base);
        b.extend(extra.to_le_bytes());
        b.extend(std::iter::repeat_n(0, extra as usize * 16));
        b.extend((code.len() as u32).to_le_bytes());
        b.extend(code);
        b
    }

    #[test]
    fn a_file_is_read_whole_or_not_at_all() {
        for extra in [0, 1, 2] {
            let b = file([3; 32], extra, b"DXBC code");
            let v = parse(&b).unwrap();
            assert_eq!((v.base, &v.code[..]), ([3; 32], &b"DXBC code"[..]));
            assert!((0..b.len()).all(|n| parse(&b[..n]).is_none()));
        }
        assert!(parse(&file([3; 32], 0, b"XBCD")).is_none());
        let mut huge = file([3; 32], 0, b"DXBC");
        huge[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse(&huge).is_none());
    }
}
