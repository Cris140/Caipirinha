//! `CAIPI_OUTPUT_PACK=<folder>` (off unless set): mesh programs that hand
//! their pixel programs the same values in fewer output rows.
//!
//! The card reserves a mesh group's output space by the declared vertices
//! times the declared rows before the group runs, so a program that declares
//! rows its pixel programs never read, or packs them loosely, keeps fewer
//! groups in flight. The files are made offline from today's translations:
//! outputs no pixel program of the set reads are left out, the others lie
//! closer, and the inputs of those pixel programs lie where the outputs do
//! now. The rest of the code, and so what a program binds, is the
//! translation's.
//!
//! One file a program, `<hash>.pack`: `CAIPTWN2`, the BLAKE3 of the
//! translation it was made from, its set, no dwords, the code's length and
//! code (the same files `CAIPI_RECORD_READ` compares in turns,
//! `crate::recordread`). A pipeline takes the files of all its stages or of
//! none ([`all_of_one`]): a stage without a file, of another set, or with
//! other code than its file was made from (translated otherwise, replaced by
//! `crate::shader_replace` or by another file of it) leaves the whole pipeline
//! as it is without the switch.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::OnceLock;

struct File {
    base: [u8; 32],
    set: [u8; 16],
    code: Vec<u8>,
}

fn parse(bytes: &[u8]) -> Option<File> {
    let word = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    if bytes.get(..8)? != b"CAIPTWN2" || word(56)? != 0 {
        return None;
    }
    let code = bytes.get(64..)?;
    (code.len() == word(60)? as usize && code.starts_with(b"DXBC")).then(|| File {
        base: bytes[8..40].try_into().expect("32 bytes"),
        set: bytes[40..56].try_into().expect("16 bytes"),
        code: code.to_vec(),
    })
}

/// The files of the run by program hash, and their digest; none with the switch off.
fn files() -> Option<&'static (HashMap<String, File>, [u8; 32])> {
    static FILES: OnceLock<Option<(HashMap<String, File>, [u8; 32])>> = OnceLock::new();
    FILES
        .get_or_init(|| {
            let folder = std::env::var_os("CAIPI_OUTPUT_PACK").filter(|v| !v.is_empty() && v != "0")?;
            let read = read(Path::new(&folder));
            match &read {
                Some((files, _)) => tracing::info!(?folder, programs = files.len(), "CAIPI_OUTPUT_PACK: mesh outputs in fewer rows"),
                None => tracing::warn!(?folder, "CAIPI_OUTPUT_PACK: the folder cannot be read; every program as translated"),
            }
            read
        })
        .as_ref()
}

fn read(folder: &Path) -> Option<(HashMap<String, File>, [u8; 32])> {
    let mut paths: Vec<_> = std::fs::read_dir(folder).ok()?.flatten().map(|e| e.path()).collect();
    paths.retain(|p| p.extension().is_some_and(|e| e == "pack"));
    paths.sort();
    let mut digest = blake3::Hasher::new();
    let mut files = HashMap::new();
    for path in paths {
        let Some((bytes, hash)) = std::fs::read(&path).ok().zip(path.file_stem().and_then(|s| s.to_str())) else { continue };
        let Some(file) = parse(&bytes) else {
            tracing::warn!(?path, "CAIPI_OUTPUT_PACK: not a packed program's file; left out");
            continue;
        };
        digest.update(hash.as_bytes());
        digest.update(blake3::hash(&bytes).as_bytes());
        files.insert(hash.to_owned(), file);
    }
    Some((files, *digest.finalize().as_bytes()))
}

/// `replacements` (`crate::shader_replace::identity`) and the files here, for
/// the pipelines' warm manifest; `replacements` itself with the switch off.
pub(crate) fn identity(replacements: [u8; 32]) -> [u8; 32] {
    let Some((_, digest)) = files() else { return replacements };
    *blake3::Hasher::new().update(&replacements).update(digest).finalize().as_bytes()
}

/// A stage of a pipeline: its program's hash, the code it runs, and whether
/// that is the program's (not its quad mask variant).
pub(crate) struct Stage<'a> {
    pub(crate) hash: &'a str,
    pub(crate) dxil: &'a [u8],
    pub(crate) own: bool,
}

fn all_of_one<'f>(files: &'f HashMap<String, File>, stages: &[Stage<'_>]) -> Option<Vec<&'f [u8]>> {
    let set = files.get(stages.first()?.hash)?.set;
    let found: Vec<&File> =
        stages.iter().map(|s| files.get(s.hash).filter(|f| s.own && f.set == set)).collect::<Option<_>>()?;
    // (Last: it reads the whole code.)
    let same = found.iter().zip(stages).all(|(f, s)| blake3::hash(s.dxil).as_bytes() == &f.base);
    if !same {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                program = stages[0].hash,
                "CAIPI_OUTPUT_PACK: a program is not translated as when its file was made; such pipelines stay as they are"
            );
        }
        return None;
    }
    Some(found.iter().map(|f| &f.code[..]).collect())
}

/// The host refused a pipeline of packed code: none is given out from then on.
static REFUSED: AtomicBool = AtomicBool::new(false);
static GIVEN: AtomicU64 = AtomicU64::new(0);

pub(crate) fn refused() {
    REFUSED.store(true, Relaxed);
}

/// The packed code of a mesh pipeline's `stages`, in their order; none where it runs its translations.
pub(crate) fn of(stages: &[Stage<'_>]) -> Option<Vec<&'static [u8]>> {
    let (files, _) = files()?;
    if REFUSED.load(Relaxed) {
        return None;
    }
    let code = all_of_one(files, stages)?;
    let n = GIVEN.fetch_add(1, Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::info!(pipelines = n, "CAIPI_OUTPUT_PACK: pipelines described with packed outputs so far");
    }
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(set: u8, dxil: &[u8]) -> Vec<u8> {
        let mut b = b"CAIPTWN2".to_vec();
        b.extend(blake3::hash(dxil).as_bytes());
        b.extend([set; 16]);
        b.extend(0u32.to_le_bytes());
        let code = [&b"DXBC packed "[..], dxil].concat();
        b.extend((code.len() as u32).to_le_bytes());
        b.extend(code);
        b
    }

    fn stage<'a>(hash: &'a str, dxil: &'a [u8]) -> Stage<'a> {
        Stage { hash, dxil, own: true }
    }

    #[test]
    fn a_file_is_read_whole_or_not_at_all() {
        let good = bytes(1, b"mesh");
        assert_eq!(parse(&good).unwrap().code, b"DXBC packed mesh");
        assert!(parse(&good[..good.len() - 1]).is_none() && parse(&good[..30]).is_none());
        let mut other = good.clone();
        other[7] = b'1';
        assert!(parse(&other).is_none(), "a twin's file");
    }

    #[test]
    fn a_pipeline_takes_all_its_files_or_none() {
        let files: HashMap<String, File> = [("m", bytes(1, b"mesh")), ("p", bytes(1, b"pixel")), ("q", bytes(2, b"other"))]
            .into_iter()
            .map(|(h, b)| (h.to_owned(), parse(&b).unwrap()))
            .collect();
        let of = |stages: &[Stage<'_>]| all_of_one(&files, stages).map(|c| c.len());
        assert_eq!(all_of_one(&files, &[stage("m", b"mesh"), stage("p", b"pixel")]).unwrap(), [&b"DXBC packed mesh"[..], b"DXBC packed pixel"]);
        assert_eq!(of(&[stage("m", b"mesh")]), Some(1), "no pixel stage");
        assert_eq!(of(&[stage("m", b"mesh"), stage("q", b"other")]), None, "another set");
        assert_eq!(of(&[stage("m", b"mesh"), stage("x", b"pixel")]), None, "a pixel program without a file");
        assert_eq!(of(&[stage("x", b"mesh"), stage("p", b"pixel")]), None);
        assert_eq!(of(&[stage("m", b"mesh"), stage("p", b"pixel today")]), None, "translated otherwise");
        assert_eq!(of(&[stage("m", b"mesh"), Stage { own: false, ..stage("p", b"pixel") }]), None, "a variant");
        assert_eq!(of(&[]), None);
    }

    #[test]
    fn off_nothing_changes() {
        // (The tests run without the switch.)
        assert_eq!(identity([9; 32]), [9; 32]);
        assert!(of(&[stage("m", b"mesh")]).is_none());
    }
}
