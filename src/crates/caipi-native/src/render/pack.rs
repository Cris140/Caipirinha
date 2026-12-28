//! `native.pack`: the finished PC programs of the whole game in one file.
//!
//! The file, all numbers little endian: `CAIPIPK2`, the number of programs (u32), nought (u32); for each program 56 bytes, by rising key:
//! hash (u64), stage (u8, the order of [`Stage`]), form (u8), nought (u16), length of the code (u32), place in the file (u64), 24 bytes
//! that mark what it was made from, length of the binding data (u32), nought (u32); then for each its binding data and its code, a DXIL
//! container.
//!
//! It is mapped, not read: 800 MB of which a place of the game needs a few dozen, and the driver takes the code from where it lies.
//! A program's binding data is read when it is first asked for and kept.
//!
//! Of the forms two are of use here. [`USUAL`] is the program as it is. [`JOINED`] is one half of a pair of a mesh and a pixel program
//! whose values between them would not fit a mesh program's output if the mesh program handed on all it can: there the usual mesh program
//! hands on its positions alone (what the depth passes want), and the joined one the values the pixel program reads. A joined program
//! reads the same bindings as its usual form, so the file has none beside it. [`super::joined`] says which are whose.
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs::File;
use std::ops::Deref;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READONLY, PrefetchVirtualMemory, UnmapViewOfFile,
    WIN32_MEMORY_RANGE_ENTRY,
};
use windows::Win32::System::Threading::GetCurrentProcess;

use super::bindings::Bindings;
use super::desc::Stage;
use super::slim::Slim;

const TAG: &[u8; 8] = b"CAIPIPK2";
const HEAD: usize = 16;
const ENTRY: usize = 56;
const STAGES: [Stage; 5] = [Stage::Quad, Stage::Vertex, Stage::Pixel, Stage::Compute, Stage::Mesh];

/// A program as it is.
const USUAL: u8 = 0;
/// One half of a mesh and pixel pair joined with each other.
const JOINED: u8 = 2;

/// The file in memory, for as long as anything of it is in use.
pub(super) struct Map {
    at: *const u8,
    len: usize,
}
// SAFETY: a read-only view of a file, unmapped by the last owner.
unsafe impl Send for Map {}
// SAFETY: as above, nobody writes it.
unsafe impl Sync for Map {}

impl Map {
    pub(super) fn of(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let len = file.metadata().map_err(|e| format!("{}: {e}", path.display()))?.len();
        // (An empty file cannot be mapped.)
        if len < HEAD as u64 {
            return Err(format!("{}: {len} bytes are no pack of programs", path.display()));
        }
        // SAFETY: a read-only mapping of the whole open file. The view keeps the mapping and the file alive by itself, so both handles
        // may go. Opened as `File` opens it, others may still replace the file by renaming another over it, but not shorten it while it
        // is mapped.
        let at = unsafe {
            let mapping = CreateFileMappingW(HANDLE(file.as_raw_handle()), None, PAGE_READONLY, 0, 0, None).map_err(|e| format!("{}: {e}", path.display()))?;
            let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
            let why = windows::core::Error::from_thread();
            let _ = CloseHandle(mapping);
            if view.Value.is_null() {
                return Err(format!("{}: {why}", path.display()));
            }
            view.Value
        };
        Ok(Self { at: at.cast::<u8>(), len: len as usize })
    }

    pub(super) fn bytes(&self) -> &[u8] {
        // SAFETY: the view is `len` bytes and lives as long as this.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: the view made in `of`, unmapped once.
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at.cast_mut().cast() });
        }
    }
}

struct Entry {
    hash: u64,
    stage: Stage,
    form: u8,
    at: usize,
    bindings: usize,
    code: usize,
    read: OnceLock<Result<Arc<Bindings>, String>>,
}

impl Entry {
    fn key(&self) -> (u64, Stage, u8) {
        (self.hash, self.stage, self.form)
    }
}

/// The code of a program: a DXIL container in the mapped file, or one of ours ([`super::own`]).
#[derive(Clone)]
pub struct Code(In);

#[derive(Clone)]
enum In {
    File { map: Arc<Map>, at: usize, len: usize },
    Own(&'static [u8]),
    Owned(Arc<[u8]>),
}

impl Code {
    /// So many bytes from `at` on in a mapped file. (They have to be inside it.)
    pub(super) fn of(map: Arc<Map>, at: usize, len: usize) -> Code {
        Code(In::File { map, at, len })
    }

    /// An owned DXIL byte buffer (used by on-the-fly retranslation).
    pub(super) fn owned(bytes: Vec<u8>) -> Code {
        Code(In::Owned(bytes.into()))
    }
}

impl Deref for Code {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match &self.0 {
            In::File { map, at, len } => &map.bytes()[*at..at + len],
            In::Own(code) => code,
            In::Owned(code) => code,
        }
    }
}

/// A finished program.
#[derive(Clone)]
pub struct Program {
    pub code: Code,
    pub bindings: Arc<Bindings>,
}

pub struct Pack {
    map: Arc<Map>,
    /// The programs of the two forms, by rising key.
    programs: Vec<Entry>,
    /// See [`Self::with_others`].
    others: Option<PathBuf>,
    /// See [`Self::with_slim`].
    slim: Option<Slim>,
    /// See [`Self::with_narrow`].
    narrow: Option<Slim>,
    /// Compute programs retranslated on the fly via `caipi-shader` (`CAIPI_PC_RETRANSLATE`).
    retranslated: Mutex<HashMap<u64, Option<Program>>>,
}

impl Pack {
    /// Has Windows read all of the file, in order, while others go on. For whoever is about to look into every program: one by one, a hard disk
    /// takes ten times as long.
    pub fn read_ahead(&self) {
        let map = self.map.clone();
        let read = move || {
            let all = WIN32_MEMORY_RANGE_ENTRY { VirtualAddress: map.at.cast_mut().cast(), NumberOfBytes: map.len };
            // SAFETY: the view is there as long as this.
            if let Err(e) = unsafe { PrefetchVirtualMemory(GetCurrentProcess(), &[all], 0) } {
                tracing::debug!("the programs are read as they are needed: {e}");
            }
        };
        let _ = std::thread::Builder::new().name("pc-pack".into()).spawn(read);
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let map = Map::of(path)?;
        let programs = index(map.bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self { map: Arc::new(map), programs, others: None, slim: None, narrow: None, retranslated: Mutex::default() })
    }

    /// Retranslates a compute program from its original console DXBC once via `caipi-shader`
    /// and caches the override in memory so `program(hash, Stage::Compute)` returns it instead
    /// of `render.pack`'s entry.
    pub(super) fn retranslate_compute(&self, hash: u64, console_dxbc: &[u8]) {
        if self.retranslated.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&hash) {
            return;
        }
        let result = match super::retranslate::translate_compute(hash, console_dxbc) {
            Ok(prog) => Some(prog),
            Err(why) => {
                tracing::warn!(hash = %format!("{hash:016x}"), why, "PC renderer: retranslate failed; keeping render.pack");
                None
            }
        };
        self.retranslated.lock().unwrap_or_else(|e| e.into_inner()).entry(hash).or_insert(result);
    }

    /// Programs of a folder run in the place of the pack's, for tests: the code of `<hash>.<stage>.dxil`, with the bindings of the one it
    /// stands in for.
    pub(crate) fn with_others(self, folder: Option<PathBuf>) -> Self {
        Self { others: folder, ..self }
    }

    /// With the programs of the file `slim` ([`super::slim`]) for the pairs it has. One that does not read is said and left out.
    pub(crate) fn with_slim(self, file: Option<PathBuf>) -> Self {
        let Some(file) = file else { return self };
        let slim = Slim::open(&file).inspect_err(|why| tracing::warn!(why, "PC renderer: no slim mesh programs")).ok();
        if let Some(slim) = &slim {
            tracing::info!("PC renderer: {} pairs of a mesh and a pixel program hand on only what is taken (CAIPI_PC_SLIM)", slim.pairs());
        }
        Self { slim, ..self }
    }

    /// With the pairs of another such file, that have values of sixteen bits side by side: they go before those of [`Self::with_slim`].
    pub(crate) fn with_narrow(self, file: Option<PathBuf>) -> Self {
        let Some(file) = file else { return self };
        let narrow = Slim::open(&file).inspect_err(|why| tracing::warn!(why, "PC renderer: no mesh programs with values of sixteen bits")).ok();
        if let Some(narrow) = &narrow {
            tracing::info!("PC renderer: {} pairs of a mesh and a pixel program have values of sixteen bits side by side (CAIPI_PC_SLIM16)", narrow.pairs());
        }
        Self { narrow, ..self }
    }

    pub(super) fn narrow(&self) -> Option<&Slim> {
        self.narrow.as_ref()
    }

    pub(super) fn slim(&self) -> Option<&Slim> {
        self.slim.as_ref()
    }

    fn other(&self, hash: u64, stage: Stage) -> Option<Code> {
        let file = self.others.as_ref()?.join(format!("{hash:016x}.{}.dxil", name(stage).replace(' ', "-")));
        let map = Map::of(&file).ok()?;
        tracing::warn!(file = %file.display(), "PC renderer: a program of a folder runs in the place of the pack's");
        Some(Code(In::File { at: 0, len: map.len, map: Arc::new(map) }))
    }

    /// Whether it has a finished program `hash` of `stage`.
    pub(super) fn has(&self, hash: u64, stage: Stage) -> bool {
        self.entry((hash, stage, USUAL)).is_some() || super::own::program(hash, stage).is_some()
    }

    /// Whether the packed DXIL for `(hash, stage)` sets `SHADER_FEATURE_RAYTRACING_TIER_1_1`
    /// (`0x100000`) in its `SFI0` chunk.
    pub(crate) fn uses_dxr11(&self, hash: u64, stage: Stage) -> bool {
        self.entry((hash, stage, USUAL)).is_some_and(|e| dxil_uses_dxr11(&self.code(e)))
    }

    fn entry(&self, key: (u64, Stage, u8)) -> Option<&Entry> {
        self.programs.binary_search_by(|e| e.key().cmp(&key)).ok().map(|i| &self.programs[i])
    }

    /// Program `hash` of `stage`; none where the pack does not have it or its binding data does not read ([`Self::program`] says which).
    pub fn find(&self, hash: u64, stage: Stage) -> Option<Program> {
        self.program(hash, stage).ok()
    }

    /// [`Self::find`] with the reason.
    pub fn program(&self, hash: u64, stage: Stage) -> Result<Program, String> {
        if stage == Stage::Compute
            && let Some(Some(prog)) = self.retranslated.lock().unwrap_or_else(|e| e.into_inner()).get(&hash)
        {
            return Ok(prog.clone());
        }
        let Some(entry) = self.entry((hash, stage, USUAL)) else {
            let (code, bindings) = super::own::program(hash, stage).ok_or_else(|| format!("no finished {} program {hash:016x} in the pack", name(stage)))?;
            return Ok(Program { code: Code(In::Own(code)), bindings: Arc::new(bindings) });
        };
        if stage == Stage::Compute && super::soft_rt::on() && dxil_uses_dxr11(&self.code(entry)) {
            return Err(format!("compute program {hash:016x} requires DXR 1.1 (unavailable in Soft RT mode)"));
        }
        let bindings = entry.read.get_or_init(|| {
            let mut read = Bindings::read(&self.map.bytes()[entry.at..entry.at + entry.bindings])?;
            if (entry.hash, stage, entry.form) == (FOG_WHOLE, Stage::Compute, USUAL) && fog_targets_mended() && mend_fog_targets(&mut read) {
                tracing::info!("PC renderer: fog program {FOG_WHOLE:016x} had swapped output targets in render.pack: mended");
            }
            let of = if stage == Stage::Quad { Stage::Pixel } else { stage };
            if read.stage == of { Ok(Arc::new(read)) } else { Err(format!("its binding data is that of a {} program", name(read.stage))) }
        });
        let bindings = bindings.clone().map_err(|e| format!("{} program {hash:016x}: {e}", name(stage)))?;
        let code = self.other(hash, stage).unwrap_or_else(|| {
            let bbytes = &self.map.bytes()[entry.at..entry.at + entry.bindings];
            let packed = self.code(entry);
            if let Some(code) = super::native_overrides::lookup(hash, stage, bbytes, &packed) {
                return Code(In::Own(code));
            }
            super::renewed::of(hash, stage, &packed).map_or(packed, |code| Code(In::Own(code)))
        });
        Ok(Program { code, bindings })
    }

    #[cfg(test)]
    pub(super) fn raw_usual(&self, hash: u64, stage: Stage) -> Option<(&[u8], &[u8])> {
        let entry = self.entry((hash, stage, USUAL))?;
        let bbytes = &self.map.bytes()[entry.at..entry.at + entry.bindings];
        let code = &self.map.bytes()[entry.at + entry.bindings..entry.at + entry.bindings + entry.code];
        Some((bbytes, code))
    }

    /// The code of a joined program: of `stage` `Mesh` under a key of [`super::joined`], of `Pixel` or `Quad` under the program's hash.
    /// What it reads stands with the usual form.
    pub fn joined(&self, key: u64, stage: Stage) -> Option<Code> {
        self.entry((key, stage, JOINED)).map(|e| self.code(e))
    }

    fn code(&self, entry: &Entry) -> Code {
        Code(In::File { map: self.map.clone(), at: entry.at + entry.bindings, len: entry.code })
    }

    /// The keys of its joined programs of `stage`, rising.
    #[cfg(test)]
    pub(crate) fn joined_keys(&self, stage: Stage) -> impl Iterator<Item = u64> + '_ {
        self.programs.iter().filter(move |e| e.form == JOINED && e.stage == stage).map(|e| e.hash)
    }

    /// The programs it has as they are.
    #[cfg(test)]
    pub(crate) fn programs(&self) -> impl Iterator<Item = (u64, Stage)> + '_ {
        self.programs.iter().filter(|e| e.form == USUAL).map(|e| (e.hash, e.stage))
    }
}

/// Returns true if a DXBC/DXIL container's `SFI0` feature flags require DXR 1.1
/// (`SHADER_FEATURE_RAYTRACING_TIER_1_1`, bit `0x0010_0000`).
pub(crate) fn dxil_uses_dxr11(bytes: &[u8]) -> bool {
    const DXR_1_1: u64 = 0x0010_0000;
    if bytes.len() < 32 || &bytes[0..4] != b"DXBC" {
        return false;
    }
    let count = u32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]) as usize;
    if 32 + count.saturating_mul(4) > bytes.len() {
        return false;
    }
    for i in 0..count {
        let base = 32 + 4 * i;
        let off = u32::from_le_bytes([bytes[base], bytes[base + 1], bytes[base + 2], bytes[base + 3]]) as usize;
        if off + 16 > bytes.len() {
            continue;
        }
        if &bytes[off..off + 4] == b"SFI0" {
            let size = u32::from_le_bytes([bytes[off + 4], bytes[off + 5], bytes[off + 6], bytes[off + 7]]) as usize;
            if size >= 8 {
                let flags = u64::from_le_bytes([
                    bytes[off + 8],
                    bytes[off + 9],
                    bytes[off + 10],
                    bytes[off + 11],
                    bytes[off + 12],
                    bytes[off + 13],
                    bytes[off + 14],
                    bytes[off + 15],
                ]);
                return flags & DXR_1_1 != 0;
            }
        }
    }
    false
}

/// The stage's name in a message.
pub(super) fn name(stage: Stage) -> &'static str {
    match stage {
        Stage::Quad => "quad mask pixel",
        Stage::Vertex => "vertex",
        Stage::Pixel => "pixel",
        Stage::Compute => "compute",
        Stage::Mesh => "mesh",
    }
}

/// `ReconstructRaymarchClassifiedFull`: fixes swapped `.tuavs` entries in older packs (Tequila #91 / 25316b75, GPL-3.0-or-later).
const FOG_WHOLE: u64 = 0xd997_8c76_c746_d809;
const FOG_TARGETS: [u32; 9] = [17, 18, 19, 20, 21, 22, 23, 24, 25];
const FOG_TARGETS_BEFORE: [u32; 9] = [17, 21, 22, 20, 18, 19, 24, 23, 25];

/// `CAIPI_FOG_TARGETS=0` leaves an older pack as it is.
fn fog_targets_mended() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("CAIPI_FOG_TARGETS").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")))
}

fn mend_fog_targets(read: &mut Bindings) -> bool {
    let is_before = read.uavs.len() == FOG_TARGETS.len()
        && read.uavs.iter().zip(FOG_TARGETS_BEFORE).enumerate().all(|(i, ((register, view), entry))| usize::from(*register) == i && (view.slot, view.entry) == (1, entry));
    if is_before {
        read.uavs.iter_mut().zip(FOG_TARGETS).for_each(|((_, view), entry)| view.entry = entry);
    }
    is_before
}

/// The entries of the forms we use, sorted, every one inside the file and every code a container of its length.
fn index(file: &[u8]) -> Result<Vec<Entry>, String> {
    let u32_at = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().expect("four bytes"));
    let u64_at = |at: usize| u64::from_le_bytes(file[at..at + 8].try_into().expect("eight bytes"));
    if file.len() < HEAD || !file.starts_with(TAG) {
        return Err("not a pack of programs".to_owned());
    }
    let count = u32_at(8) as usize;
    let data = HEAD + count * ENTRY;
    if data > file.len() {
        return Err(format!("a list of {count} programs in {} bytes", file.len()));
    }
    let mut out = Vec::with_capacity(count);
    for e in (HEAD..data).step_by(ENTRY) {
        let (hash, stage, form) = (u64_at(e), file[e + 8], file[e + 9]);
        let (code, at, bindings) = (u32_at(e + 12) as usize, u64_at(e + 16), u32_at(e + 48) as usize);
        let end = at.checked_add((bindings + code) as u64);
        if at < data as u64 || end.is_none_or(|end| end > file.len() as u64) {
            return Err(format!("program {hash:016x} lies outside the file"));
        }
        let Some(&stage) = STAGES.get(usize::from(stage)) else {
            return Err(format!("program {hash:016x} of stage number {stage}"));
        };
        if form == USUAL || form == JOINED {
            out.push(Entry { hash, stage, form, at: at as usize, bindings, code, read: OnceLock::new() });
        }
    }
    // (Written in this order; what a search depends on is not taken on trust.)
    out.sort_by_key(Entry::key);
    match out.windows(2).find(|p| p[0].key().cmp(&p[1].key()) == Ordering::Equal) {
        Some(twice) => Err(format!("program {:016x} stands in it twice", twice[0].hash)),
        None => Ok(out),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::bindings::tests::{Data, MESH, PIXEL, VERTEX};
    use super::*;

    /// The pack of this PC, for the tests that go through all of it (another one: `CAIPI_NATIVE_TEST_PACK=<file>`).
    pub(crate) fn real() -> PathBuf {
        std::env::var_os("CAIPI_NATIVE_TEST_PACK").map_or_else(|| PathBuf::from(r"WORK\Caipi\bin-htest\shader-replace\native.pack"), PathBuf::from)
    }

    /// A pack to write: hash, stage, form, binding data, code.
    pub(crate) fn written(programs: &[(u64, u8, u8, Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        let mut at = (HEAD + ENTRY * programs.len()) as u64;
        let mut out = TAG.to_vec();
        out.extend((programs.len() as u32).to_le_bytes());
        out.extend([0; 4]);
        for (hash, stage, form, bindings, code) in programs {
            out.extend(hash.to_le_bytes());
            out.extend([*stage, *form, 0, 0]);
            out.extend((code.len() as u32).to_le_bytes());
            out.extend(at.to_le_bytes());
            out.extend([0xee; 24]);
            out.extend((bindings.len() as u32).to_le_bytes());
            out.extend([0; 4]);
            at += (bindings.len() + code.len()) as u64;
        }
        for (.., bindings, code) in programs {
            out.extend(bindings);
            out.extend(code);
        }
        out
    }

    /// A pack of these programs from a file of its own.
    pub(crate) fn pack(name: &str, programs: &[(u64, u8, u8, Vec<u8>, Vec<u8>)]) -> Pack {
        let dir = std::env::temp_dir().join("caipi_native_render_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}-{}.pack", std::process::id()));
        std::fs::write(&path, written(programs)).unwrap();
        let pack = Pack::open(&path).unwrap();
        // (Mapped, it cannot go: the next run of the test writes over it.)
        let _ = std::fs::remove_file(&path);
        pack
    }

    #[test]
    fn a_program_is_found_by_hash_and_stage_with_its_bindings() {
        let pixel = Data::of(PIXEL).with_words(3).written();
        let pack = pack(
            "found",
            &[
                (7, 0, 0, Data::of(PIXEL).with_words(6).written(), b"the quad one".to_vec()),
                (7, 2, 0, pixel, b"the pixel one".to_vec()),
                (7, 2, 1, vec![1], b"another form".to_vec()),
                (7, 2, 2, vec![], b"joined".to_vec()),
                (3, 4, 0, Data::of(MESH).written(), b"a mesh".to_vec()),
                (4, 1, 0, Data::of(PIXEL).written(), b"says pixel".to_vec()),
                (5, 1, 0, b"VSH5 and nonsense".to_vec(), b"x".to_vec()),
            ],
        );
        let found = pack.find(7, Stage::Pixel).unwrap();
        assert_eq!((&found.code[..], found.bindings.word_count()), (&b"the pixel one"[..], 4));
        assert_eq!(pack.find(7, Stage::Quad).unwrap().bindings.word_count(), 8);
        assert_eq!(&pack.find(3, Stage::Mesh).unwrap().code[..], b"a mesh");
        assert_eq!(&pack.joined(7, Stage::Pixel).unwrap()[..], b"joined");
        assert!(pack.joined(3, Stage::Mesh).is_none() && pack.find(3, Stage::Vertex).is_none());
        assert_eq!(pack.program(3, Stage::Vertex).err().unwrap(), "no finished vertex program 0000000000000003 in the pack");
        assert!(pack.program(4, Stage::Vertex).err().unwrap().contains("that of a pixel program"));
        assert!(pack.program(5, Stage::Vertex).err().unwrap().contains("digest"));
        assert_eq!(pack.programs().count(), 5);
        // Read once, the binding data is the same one for everybody; the code outlives the pack.
        assert!(Arc::ptr_eq(&found.bindings, &pack.find(7, Stage::Pixel).unwrap().bindings));
        drop(pack);
        assert_eq!(&found.code[..], b"the pixel one");
    }

    #[test]
    fn a_program_of_a_folder_runs_in_the_place_of_the_packs() {
        let folder = std::env::temp_dir().join(format!("caipi_native_render_others_{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let code = b"another program of the same bindings";
        std::fs::write(folder.join("0000000000000007.quad-mask-pixel.dxil"), code).unwrap();
        let words = |n| Data::of(PIXEL).with_words(n).written();
        let programs = [(7, 0, 0, words(6), b"the quad one".to_vec()), (7, 2, 0, words(3), b"the pixel one".to_vec())];
        let pack = pack("others", &programs).with_others(Some(folder.clone()));
        let quad = pack.find(7, Stage::Quad).unwrap();
        assert_eq!((&quad.code[..], quad.bindings.word_count()), (&code[..], 8));
        assert_eq!(&pack.find(7, Stage::Pixel).unwrap().code[..], b"the pixel one");
        drop((quad, pack));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_file_that_is_no_pack_is_refused() {
        let good = written(&[(1, 2, 0, vec![1, 2], vec![3])]);
        assert_eq!(index(&good).unwrap().len(), 1);
        for n in 0..good.len() {
            assert!(index(&good[..n]).is_err(), "cut at {n}");
        }
        let mut huge = good.clone();
        huge[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(index(&huge).err().unwrap().contains("4294967295 programs"));
        let mut far = good.clone();
        far[HEAD + 16..HEAD + 24].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(index(&far).err().unwrap().contains("outside"));
        let mut stage = good;
        stage[HEAD + 8] = 5;
        assert!(index(&stage).err().unwrap().contains("stage number 5"));
        assert!(index(&written(&[(1, 2, 0, vec![], vec![]), (1, 2, 0, vec![], vec![])])).err().unwrap().contains("twice"));
        assert!(Pack::open(Path::new(r"C:\there is no such pack")).is_err());
    }

    /// The order the file is written in is not what the search depends on.
    #[test]
    fn a_pack_in_another_order_is_searched_as_well() {
        let programs: Vec<_> = [9u64, 2, 5, 7, 1].iter().map(|&h| (h, 1, 0, Data::of(VERTEX).written(), h.to_le_bytes().to_vec())).collect();
        let pack = pack("order", &programs);
        for h in [9u64, 2, 5, 7, 1] {
            assert_eq!(&pack.find(h, Stage::Vertex).unwrap().code[..], h.to_le_bytes());
        }
    }

    /// (a) Every program of the real pack reads, as a program of its stage, and its code is one whole container.
    #[test]
    #[ignore = "needs the pack of the game's programs"]
    fn every_finished_program_reads() {
        let began = std::time::Instant::now();
        let pack = Pack::open(&real()).unwrap();
        let opened = began.elapsed();
        let mut count = std::collections::BTreeMap::new();
        let mut refused = Vec::new();
        for (hash, stage) in pack.programs() {
            match pack.program(hash, stage) {
                Ok(p) => {
                    let len = u32::from_le_bytes(p.code[24..28].try_into().unwrap()) as usize;
                    assert!(p.code.starts_with(b"DXBC") && len == p.code.len(), "{hash:016x}");
                    *count.entry(stage).or_insert(0) += 1;
                }
                Err(e) => refused.push(e),
            }
        }
        println!("opened in {opened:?}, all read after {:?}: {count:?}; refused: {refused:?}", began.elapsed());
        assert!(refused.is_empty());
        assert_eq!(count.values().sum::<usize>(), pack.programs().count());
    }
}
