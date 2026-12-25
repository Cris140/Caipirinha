//! Our own compiled shaders in place of the translator's output, chosen by
//! the title program's hash (the binding contract: `shaders/replace/README.md`).
//!
//! The folder ([`folder`]) is `CAIPI_SHADER_REPLACE=<folder>` when that is
//! set, else the first that exists of `shader-replace` in the executable's
//! folder (a distribution's layout) and `..\..\shader-replace` from it (the
//! build tree: the executable is `target\<target>\<profile>\caipi.exe`,
//! and the build compiles the replacements into `target\shader-replace`).
//! `caipi run` and `translate` stop at their start, with the folders
//! they looked for, when none is found or it cannot be read ([`open`]):
//! the programs the layer runs are those with their replacements.
//!
//! The folder holds `<hash>.<stage>.dxil`: the 16 hex digits the layer
//! prints for a program, and `vertex`, `pixel`, `compute` or `mesh`. Only
//! the code is replaced: the translation still runs (or comes from the
//! shader cache, which therefore never holds a replacement) and its
//! [`HostShader`] is kept, its `dxil` swapped for the file's bytes. So a
//! replacement binds a subset of what the translation binds; that is
//! checked against the container's `PSV0` at the program's first use.
//!
//! The folder is read once per process, at [`open`]; every file is checked
//! then and a file that is not a usable container is refused with one
//! line. A refused file, or a replacement whose bindings the host does not
//! declare, leaves the translation in place.
//!
//! Beside a container, `<hash>.<stage>.views` declares the structure views
//! the replacement traces with ray queries ([`View`]): what the translation
//! of a program in `sites::TABLE` declares when its walk is substituted, for
//! a program whose walk is not. [`apply`] adds them to the translation's
//! interface. A view declared with `positions` also has its top level's
//! instance array and the pool of the triangles' positions (`crate::rt`) and
//! the counters (`u252`) bound, for the replacement's position reads. A
//! `heap` line says the replacement also traces structures it picks from the
//! view heap by index, which the layer shows in their slots (`crate::rt`
//! "heap slots").
//!
//! A program that does not translate has no interface to take. Its
//! replacement comes with `<hash>.<stage>.interface` ([`Interface`]): the
//! interface is made from the console's layout and that file
//! ([`without_translation`]).
//!
//! Beside a container, `<hash>.<stage>.direct` names the table constant
//! entries the replacement reads through root SRVs of their own
//! (`t128..t143 space1`, [`caipi_shader::emit::DirectConstant`]), as the
//! translator's direct constants read them: the host binds each at
//! the entry's bytes, and its list read is no longer the replacement's
//! ([`direct`]): promoted bindings, in this tree's terms. And
//! `<hash>.<stage>.user` names user-data dwords the replacement reads and
//! what the translation must put there ([`user_checks`]): where it puts
//! another thing, the translation is used.
//!
//! With `CAIPI_TITLE_TASKS` (item `shaders`) a second, small folder of the same
//! kind lies over the first ([`with_second`]): programs adapted
//! from GPL-3.0 code of another project, their sources in
//! `shaders/replace-tasks`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use caipi_shader::emit::sites::{RTAS_VIEWS, SLOT_RT_COUNTS, SLOT_RTAS, USER_RTAS, is_rtas_slot};

use crate::raw_shadows::Group;
use caipi_shader::emit::{
    HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES, StaticSampler, USER_DATA_SPACE,
    USER_GROUP_BASE, UserData,
};
use caipi_shader::{Container, DxilProgram, FourCC, HwStage, NativeProgram, ResourceType, RootType, ShaderKind};

/// The stages a replacement can be for, as the layer names them.
const STAGES: [(&str, ShaderKind); 4] = [
    ("vertex", ShaderKind::Vertex),
    ("pixel", ShaderKind::Pixel),
    ("compute", ShaderKind::Compute),
    ("mesh", ShaderKind::Mesh),
];

/// The layer's name of a translated program's stage.
pub fn stage_name(stage: HwStage) -> Option<&'static str> {
    match stage {
        HwStage::Vs => Some("vertex"),
        HwStage::Ps => Some("pixel"),
        HwStage::Cs => Some("compute"),
        HwStage::Ms => Some("mesh"),
        _ => None,
    }
}

/// A resource bound by register, as `PSV0` lists it.
#[derive(Debug, Clone, Copy)]
struct Binding {
    /// PSV resource type: 1 sampler, 2 CBV, 3 to 5 SRV (typed, raw,
    /// structured), 6 to 9 UAV (the same, and structured with a counter).
    kind: u32,
    space: u32,
    lower: u32,
    upper: u32,
    /// Whether the resource is a `RaytracingAccelerationStructure` (DXIL
    /// resource kind 16, in the records of `PSV0` version 1 and later; a raw
    /// SRV by its type).
    structure: bool,
}

/// DXIL's resource kind of a `RaytracingAccelerationStructure`.
const KIND_STRUCTURE: u32 = 16;

/// A structure view a replacement declares: the host top level bound at
/// `t<SLOT_RTAS + k> space1` is the one the title's view names that begins
/// at dword `dword` of the descriptor table at root parameter `slot`, as the
/// translation of a substituted walk declares it (`emit::sites`: root SRV
/// `SLOT_RTAS + k` and a user-data dword of kind `USER_RTAS + k` naming the
/// table and dword, which the shader does not read).
///
/// With `positions` (the word after the dword): also the root UAVs
/// `u<SLOT_INSTANCES + k> space1`, the instance array of that top level,
/// `u<SLOT_POOL> space1`, the pool of the bottom levels' copies of their
/// triangles' positions, and `u<SLOT_RT_COUNTS> space1`, the counters the
/// replacement adds to (`crate::rt::POSITION_COUNTS_AT`), all read only but
/// the counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct View {
    k: u8,
    slot: u8,
    dword: u32,
    positions: bool,
}

impl std::fmt::Display for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (class, what) = match self.kind {
            4 if self.structure => ('t', "ray-tracing structure"),
            1 => ('s', "sampler"),
            2 => ('b', "constant buffer"),
            3 => ('t', "typed SRV"),
            4 => ('t', "raw SRV"),
            5 => ('t', "structured SRV"),
            6 => ('u', "typed UAV"),
            7 => ('u', "raw UAV"),
            8 => ('u', "structured UAV"),
            9 => ('u', "structured UAV with a counter"),
            _ => ('?', "resource of unknown type"),
        };
        write!(f, "{what} {class}{}", self.lower)?;
        if self.upper != self.lower {
            write!(f, "..{}", self.upper)?;
        }
        write!(f, " space{}", self.space)
    }
}

/// A compact key for the replacement filename's 16 hexadecimal digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ReplacementHash(u64);

impl ReplacementHash {
    fn parse(hash: &str) -> Option<Self> {
        if hash.len() != 16 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        u64::from_str_radix(hash, 16).ok().map(Self)
    }
}

/// A usable file of the folder.
struct File {
    path: PathBuf,
    /// The container, its digest set if the file's did not match.
    bytes: Vec<u8>,
    /// Whether the file's digest was wrong (zero: compiled without
    /// validation) and was set.
    digest_set: bool,
    bindings: Vec<Binding>,
    /// The structure views its `.views` file declares (none without one).
    views: Vec<View>,
    /// Its `.views` file has a `heap` line: it picks structures from the view heap.
    heap: bool,
    /// Its `.interface` file, for a program that does not translate.
    interface: Option<Interface>,
    /// The table entries its `.direct` file reads through root SRVs (none without one).
    direct: Vec<caipi_shader::emit::DirectConstant>,
    /// The user-data dwords its `.user` file says it reads (none checked without one).
    user: Vec<UserCheck>,
    /// Same program and interface compiled for the 2M-slot descriptor heap.
    wide: Option<Box<File>>,
    /// Sidecar `-Od` build for drivers whose compiler OOMs on the `-O3` binary.
    od: Option<Box<File>>,
}

/// The usable files of the folder, or why the folder was not read.
static FOLDER: OnceLock<Result<HashMap<(ReplacementHash, &'static str), File>, String>> =
    OnceLock::new();

/// Programs replaced; files refused (when the folder was read, or at a
/// program's first use); files whose program does not translate.
static REPLACED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static UNTRANSLATED: AtomicU64 = AtomicU64::new(0);
/// Programs replaced without a translation (an interface from the layout and the file).
static WITHOUT: AtomicU64 = AtomicU64::new(0);

/// What the folder [`open`] read holds, taken just before [`read`]: its path
/// and every file of it and of its variant folders, by name and bytes
/// ([`folder_identity`]).
static READ_IDENTITY: OnceLock<[u8; 32]> = OnceLock::new();

/// What identifies the replacements this run uses, for the pipelines' warm
/// manifest (`pipeline::manifest`): whether they are switched off, whether
/// and why the folder was not read, and what it holds ([`READ_IDENTITY`]).
pub(crate) fn identity() -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&[u8::from(switched_off())]);
    match FOLDER.get() {
        None => {
            hash.update(b"unopened");
        }
        Some(Err(why)) => {
            hash.update(b"unread");
            hash.update(why.as_bytes());
        }
        Some(Ok(_)) => {
            hash.update(b"read");
            hash.update(READ_IDENTITY.get().map_or(&[0u8; 32][..], |id| &id[..]));
        }
    }
    *hash.finalize().as_bytes()
}

/// The folder's path and its files and those of its variant folders
/// ([`attach_variants`]), each by its path in the folder and its bytes, in
/// sorted order; a file that does not read counts by its error's kind.
fn folder_identity(dir: &Path) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    let mut part = |bytes: &[u8]| {
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    part(dir.as_os_str().as_encoded_bytes());
    for sub in ["", "heap-2097152", "nvidia-od", "nvidia-od/heap-2097152"] {
        let at = if sub.is_empty() { dir.to_path_buf() } else { dir.join(sub) };
        let Ok(entries) = std::fs::read_dir(&at) else {
            part(format!("{sub}: none").as_bytes());
            continue;
        };
        let mut names: Vec<_> =
            entries.flatten().filter(|e| e.path().is_file()).map(|e| e.file_name()).collect();
        names.sort();
        part(format!("{sub}: {}", names.len()).as_bytes());
        for name in names {
            part(name.as_encoded_bytes());
            match std::fs::read(at.join(&name)) {
                Ok(bytes) => part(&bytes),
                Err(e) => part(format!("unreadable: {:?}", e.kind()).as_bytes()),
            }
        }
    }
    *hash.finalize().as_bytes()
}

/// The programs whose replacement in use picks structures from the view heap, by hash.
static HEAP: std::sync::Mutex<Vec<ReplacementHash>> = std::sync::Mutex::new(Vec::new());

/// What `<hash>.<stage>.interface` declares, one per line (`#` begins a comment):
/// - `user <index> group-base`: user-data dword `index` is the number of the first thread
///   group in x (`USER_GROUP_BASE`), which a dispatch in parts sets;
/// - `strides`: the root SRV `t<SLOT_STRIDES> space1`, the stride table of the view heap's
///   buffer views, which also has those views made ready for the dispatch;
/// - `sampler <n> <w0> <w1> <w2> <w3> [compare]`: the immediate sampler `s<n> space0`, the
///   console's four sampler words in hex (a comparison sampler with `compare`), `n` from 0
///   without gaps.
///
/// The rest of the interface is the console layout's (see [`without_translation`]).
#[derive(Debug, Clone, Default)]
struct Interface {
    group_base: Option<u32>,
    strides: bool,
    samplers: Vec<([u32; 4], bool)>,
}

fn entry(hash: &str, stage: &str) -> Option<&'static File> {
    let stage = STAGES.iter().find(|s| s.0 == stage)?.0;
    let hash = ReplacementHash::parse(hash)?;
    files().get(&(hash, stage))
}

fn pick_heap_variant(file: &File) -> Option<&File> {
    if caipi_shader::emit::view_heap_limit() == (1 << 21) - 1 {
        return file.wide.as_deref();
    }
    Some(file)
}

/// Whether the folder has a replacement for program `hash` of `stage`, which
/// [`apply`] may put in place of its translation: its code reads the
/// translation's table constant views through the lists
/// (`caipi_shader::emit::translate_with_lists`).
pub(crate) fn has(hash: &str, stage: &str) -> bool {
    entry(hash, stage).is_some()
}

/// The usable file for program `hash` of `stage`.
fn file(hash: &str, stage: &str) -> Option<&'static File> {
    entry(hash, stage).and_then(pick_heap_variant)
}

/// Reads the folder, once. Called at the start of `caipi run` and
/// `translate`, before any program is translated; each stops on the error,
/// which names the folders looked for.
pub fn open() -> Result<(), String> {
    FOLDER
        .get_or_init(|| {
            if switched_off() {
                tracing::info!(
                    "shader replacements: off (CAIPI_SHADER_REPLACE=0), every shader is the translation's"
                );
                return Ok(HashMap::new());
            }
            folder().and_then(|dir| {
                // Before the files load: an edit while reading changes this, so it fails closed.
                let _ = READ_IDENTITY.set(folder_identity(&dir));
                read(&dir).map(compact).map(without_lighting).map(|files| with_second(files, &dir))
            })
        })
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
}

/// The programs of the deferred-lighting replacements
/// (`shaders/replace/deferred_lighting_common.hlsli`), by hash and stage;
/// each with its wide (`heap-2097152`) variant.
const LIGHTING: [(&str, &str); 2] = [("1cd9bc634417a981", "pixel"), ("78a7a69c077ecfdc", "pixel")];

/// `CAIPI_LIGHTING_REPLACE=1` (or `on`/`true`/`yes`): the deferred-lighting
/// replacements ([`LIGHTING`]) are used. Off by default: with them on
/// NVIDIA the shadows flicker, and those two programs are then the
/// translation's. The variable takes part in the
/// pipelines' warm manifest as every `CAIPI_*` variable that is not a runtime
/// knob does (`pipeline::manifest`), as `CAIPI_NVIDIA_SHADOW_REPLACE` does.
fn lighting_replace(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// Whether the file for program `hash` of `stage` is one of the
/// deferred-lighting replacements left out ([`lighting_replace`]).
fn lighting_left_out(hash: ReplacementHash, stage: &str, lighting: bool) -> bool {
    !lighting && LIGHTING.iter().any(|&(h, s)| s == stage && ReplacementHash::parse(h) == Some(hash))
}

/// The folder's files without the deferred-lighting replacements unless
/// `CAIPI_LIGHTING_REPLACE` asks for them: a program left out is never
/// matched ([`apply`], [`untranslated`], [`without_translation`]) and its
/// translation is used.
fn without_lighting(
    mut files: HashMap<(ReplacementHash, &'static str), File>,
) -> HashMap<(ReplacementHash, &'static str), File> {
    let lighting = lighting_replace(std::env::var("CAIPI_LIGHTING_REPLACE").ok().as_deref());
    let before = files.len();
    files.retain(|&(hash, stage), _| !lighting_left_out(hash, stage, lighting));
    let left_out = before - files.len();
    if left_out > 0 {
        tracing::info!(
            left_out,
            "shader replacements: the deferred-lighting ones (1cd9bc634417a981, 78a7a69c077ecfdc) are off, their programs are the translation's (CAIPI_LIGHTING_REPLACE=1 uses them)"
        );
    } else if lighting {
        tracing::info!("shader replacements: the deferred-lighting ones are on (CAIPI_LIGHTING_REPLACE=1)");
    }
    files
}

/// The folder of the second set, beside the first or beside the executable.
const SECOND: &str = "shader-replace-tasks";

/// `files`, the set in use from the folder `dir`, with the files of the second
/// set over them if `CAIPI_TITLE_TASKS` asks for them (item `shaders`): chosen here,
/// once, for the whole run. Without the item, or without the folder, `files` as
/// they are.
///
/// The second set is no part of [`identity`], so that turning it on or off
/// keeps what the warm manifest knows of every other pipeline. That is sound
/// because it holds compute programs alone ([`lay_over`]): the manifest passes
/// over only graphics pipelines (`pipeline::make`, `needs_blob_only`), and a
/// compute pipeline is always described, its blob's name following from the
/// code it runs.
fn with_second(
    files: HashMap<(ReplacementHash, &'static str), File>,
    dir: &Path,
) -> HashMap<(ReplacementHash, &'static str), File> {
    if !crate::title_tasks::asked("shaders") {
        return files;
    }
    let exe = std::env::current_exe().ok();
    let looked: Vec<PathBuf> =
        [dir.parent(), exe.as_deref().and_then(Path::parent)].into_iter().flatten().map(|d| d.join(SECOND)).collect();
    let Some(second) = looked.iter().find(|d| d.is_dir()) else {
        tracing::warn!(?looked, "CAIPI_TITLE_TASKS: shaders: no second set of replacements, none of these folders exists");
        return files;
    };
    match read_files(second) {
        Ok(more) => {
            let (files, laid) = lay_over(files, compact(more));
            REFUSED.fetch_add(laid.refused.len() as u64, Relaxed);
            if !laid.refused.is_empty() {
                tracing::warn!(
                    refused = ?laid.refused,
                    "CAIPI_TITLE_TASKS: shaders: not used (only compute programs, each with its heap-2097152 variant)"
                );
            }
            tracing::info!(
                folder = %second.display(),
                new = laid.new,
                over_the_first_set = laid.over,
                "CAIPI_TITLE_TASKS: shaders: the second set of replacements is over the first"
            );
            files
        }
        Err(why) => {
            tracing::warn!("CAIPI_TITLE_TASKS: shaders: {why}; the first set alone is used");
            files
        }
    }
}

/// What [`lay_over`] did.
#[derive(Debug, Default, PartialEq, Eq)]
struct Laid {
    /// Programs the first set does not replace.
    new: usize,
    /// Programs it does, now with the second set's file.
    over: usize,
    /// Files not used.
    refused: Vec<PathBuf>,
}

/// `files` with those of `more` over them. Only compute programs
/// ([`with_second`] says why), and only with a wide variant: without one the
/// whole run would take the smaller view heap ([`missing_wide_variants`]), and
/// every translation with it.
fn lay_over(
    mut files: HashMap<(ReplacementHash, &'static str), File>,
    more: HashMap<(ReplacementHash, &'static str), File>,
) -> (HashMap<(ReplacementHash, &'static str), File>, Laid) {
    let mut laid = Laid::default();
    for (key, file) in more {
        if key.1 != "compute" || file.wide.is_none() {
            laid.refused.push(file.path);
        } else if files.insert(key, file).is_some() {
            laid.over += 1;
        } else {
            laid.new += 1;
        }
    }
    laid.refused.sort();
    (files, laid)
}

/// `CAIPI_SHADER_REPLACE=0` (or `off`): no replacement is read and every
/// shader is the translation's, to tell a fault that goes with a
/// replacement from one that does not without moving the folder.
fn switched_off() -> bool {
    std::env::var("CAIPI_SHADER_REPLACE").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "none"))
}

/// The usable files, read by [`open`] at the start.
fn files() -> &'static HashMap<(ReplacementHash, &'static str), File> {
    FOLDER.get().and_then(|f| f.as_ref().ok()).expect("shader_replace::open succeeded at the start")
}

/// Active replacements that cannot be used with the wide descriptor heap.
pub(super) fn missing_wide_variants() -> usize {
    FOLDER
        .get()
        .and_then(|folder| folder.as_ref().ok())
        .map_or(0, |files| files.values().filter(|file| file.wide.is_none()).count())
}

/// The replacements' folder: `CAIPI_SHADER_REPLACE` when set (and not
/// [`switched_off`]), else the
/// first that exists of `<executable's folder>\shader-replace` and
/// `<executable's folder>\..\..\shader-replace`.
fn folder() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("CAIPI_SHADER_REPLACE") {
        return Ok(PathBuf::from(dir));
    }
    let exe = std::env::current_exe()
        .map_err(|e| format!("no replacement shaders: the executable's folder is not known ({e})"))?;
    let at = exe.parent().unwrap_or(Path::new("."));
    let looked: Vec<PathBuf> =
        [Some(at), at.parent().and_then(Path::parent)].into_iter().flatten().map(|d| d.join("shader-replace")).collect();
    looked.iter().find(|d| d.is_dir()).cloned().ok_or_else(|| {
        let looked: Vec<String> = looked.iter().map(|d| d.display().to_string()).collect();
        format!(
            "no replacement shaders: none of these folders exists: {} (CAIPI_SHADER_REPLACE=<folder> names another)",
            looked.join(", ")
        )
    })
}

/// The files of the set in use, and the raw versions beside them.
fn read(dir: &Path) -> Result<HashMap<(String, &'static str), File>, String> {
    let files = read_files(dir)?;
    let mode = crate::raw_shadows::mode();
    let _ = RAW.set(raw_versions(dir, &files, |group| mode.covers(group)));
    Ok(files)
}

fn read_files(dir: &Path) -> Result<HashMap<(String, &'static str), File>, String> {
    let mut files = HashMap::new();
    let mut refused = 0u64;
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("the replacement shaders' folder {} cannot be read: {e}", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    paths.sort();
    let (declarations, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "views"));
    let (interfaces, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "interface"));
    let (directs, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "direct"));
    let (users, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "user"));
    for path in paths {
        match load(&path) {
            Ok((key, file)) => {
                files.insert(key, file);
            }
            Err(why) => {
                refused += 1;
                tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
            }
        }
    }
    for path in declarations {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".views").ok_or_else(|| {
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.views".to_owned()
        });
        let declared = declared.and_then(|(hash, stage, _)| {
            let key = (hash, stage);
            if !files.contains_key(&key) {
                return Err(format!(
                    "a declaration of structure views with no usable {}.{}.dxil beside it",
                    key.0, key.1
                ));
            }
            let views = views(&path);
            match views {
                Ok((views, heap)) => {
                    let file = files.get_mut(&key).expect("checked above");
                    file.views = views;
                    file.heap = heap;
                    Ok(())
                }
                Err(why) => {
                    // The container was written to trace these views: without them it is not used.
                    let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                    Err(format!("{why}; the replacement {name} beside it is not used"))
                }
            }
        });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    for path in interfaces {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".interface")
            .ok_or_else(|| "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.interface".to_owned())
            .and_then(|(hash, stage, _)| {
                let key = (hash, stage);
                if !files.contains_key(&key) {
                    return Err(format!("an interface with no usable {}.{}.dxil beside it", key.0, key.1));
                }
                let interface = read_interface(&path)?;
                files.get_mut(&key).expect("checked above").interface = Some(interface);
                Ok(())
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement interface refused: {why}");
        }
    }
    for path in directs {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".direct")
            .ok_or_else(|| "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.direct".to_owned())
            .and_then(|(hash, stage, _)| {
                let key = (hash, stage);
                if !files.contains_key(&key) {
                    return Err(format!("direct entries with no usable {}.{}.dxil beside them", key.0, key.1));
                }
                match direct(&path) {
                    Ok(direct) => {
                        files.get_mut(&key).expect("checked above").direct = direct;
                        Ok(())
                    }
                    Err(why) => {
                        // The container reads those entries only through its root SRVs: without them it
                        // is not used.
                        let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                        Err(format!("{why}; the replacement {name} beside it is not used"))
                    }
                }
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    for path in users {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".user")
            .ok_or_else(|| "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.user".to_owned())
            .and_then(|(hash, stage, _)| {
                let key = (hash, stage);
                if !files.contains_key(&key) {
                    return Err(format!("user-data checks with no usable {}.{}.dxil beside them", key.0, key.1));
                }
                match user_checks(&path) {
                    Ok(user) => {
                        files.get_mut(&key).expect("checked above").user = user;
                        Ok(())
                    }
                    Err(why) => {
                        // Unchecked, its dwords may be other values: it is not used.
                        let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                        Err(format!("{why}; the replacement {name} beside it is not used"))
                    }
                }
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    attach_variants(dir, &mut files, &mut refused);
    REFUSED.fetch_add(refused, Relaxed);
    tracing::info!(
        folder = %dir.display(),
        usable = files.len(),
        with_structure_views = files.values().filter(|f| !f.views.is_empty()).count(),
        with_interface = files.values().filter(|f| f.interface.is_some()).count(),
        refused,
        "shader replacements: folder read"
    );
    Ok(files)
}

/// A raw version of a shadow program (`crate::raw_shadows`) and whether a
/// replacement in the folder above stands for the same program.
struct RawVersion {
    file: File,
    replaced: bool,
}

/// The groups whose raw versions are all there, and those versions (by the
/// program they stand in for) where they are others than the replacement in use.
struct RawVersions {
    groups: Vec<Group>,
    versions: HashMap<(ReplacementHash, &'static str), RawVersion>,
}

/// Read by [`read`] at the start, with the folder.
static RAW: OnceLock<RawVersions> = OnceLock::new();

fn raw_versions(
    dir: &Path,
    files: &HashMap<(String, &'static str), File>,
    wanted: impl Fn(Group) -> bool,
) -> RawVersions {
    let folder = dir.join("raw");
    let wide_folder = dir.join("heap-2097152").join("raw");
    let mut groups = Vec::new();
    let mut versions = HashMap::new();
    for group in Group::ALL.into_iter().filter(|&group| wanted(group)) {
        let loaded = group
            .hashes()
            .map(|hash| {
                let path = folder.join(format!("{hash}.compute.dxil"));
                let ((h, stage), mut file) = load(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                let wide_path = wide_folder.join(format!("{hash}.compute.dxil"));
                if wide_path.is_file() {
                    match load(&wide_path) {
                        Ok((_, wide)) => file.wide = Some(Box::new(wide)),
                        Err(why) => {
                            tracing::warn!(file = %wide_path.display(), "2M raw shader replacement refused: {why}");
                        }
                    }
                }
                let parsed = ReplacementHash::parse(&h)
                    .ok_or_else(|| format!("{}: invalid hash {h}", path.display()))?;
                Ok(((h, parsed, stage), file))
            })
            .collect::<Result<Vec<((String, ReplacementHash, &'static str), File)>, String>>();
        match loaded {
            Ok(loaded) => {
                let programs = loaded.len();
                versions.extend(loaded.into_iter().filter_map(|((h, parsed, stage), file)| {
                    match files.get(&(h, stage)) {
                        Some(base) if base.bytes == file.bytes => None,
                        base => Some(((parsed, stage), RawVersion { file, replaced: base.is_some() })),
                    }
                }));
                groups.push(group);
                tracing::info!(
                    programs,
                    "{}: raw while Ray Reconstruction upscales, with the programs in {}",
                    group.name(),
                    folder.display()
                );
            }
            Err(why) => {
                tracing::warn!("{}: as before in this run, its raw versions are not all usable: {why}", group.name());
            }
        }
    }
    RawVersions { groups, versions }
}

/// Whether the raw versions of `group`'s programs are all there ([`raw_versions`]).
pub(crate) fn raw_ready(group: Group) -> bool {
    RAW.get().is_some_and(|raw| raw.groups.contains(&group))
}

/// The raw version of compute program `hash` (`crate::raw_shadows`), where that
/// is another than the program in use (`Ok(None)`: the same serves both ways).
pub(crate) fn raw_code(hash: &str, host: &HostShader, replaced: bool) -> Result<Option<&'static [u8]>, String> {
    let Some(raw) = RAW.get() else { return Ok(None) };
    let Some(key) = ReplacementHash::parse(hash).map(|hash| (hash, "compute")) else { return Ok(None) };
    raw_pick(raw.versions.get(&key), host, replaced)
}

fn raw_pick<'f>(version: Option<&'f RawVersion>, host: &HostShader, replaced: bool) -> Result<Option<&'f [u8]>, String> {
    let Some(version) = version else { return Ok(None) };
    if version.replaced != replaced {
        return Err(if version.replaced {
            "the translation runs in place of the replacement".to_owned()
        } else {
            "a replacement runs where the raw version was made for the translation".to_owned()
        });
    }
    let file = pick_heap_variant(&version.file).unwrap_or(&version.file);
    match undeclared(host, &file.bindings) {
        Some(b) => Err(format!(
            "{} binds {b}, which is not bound for it (the host declares: {})",
            file.path.display(),
            interface(host)
        )),
        None => Ok(Some(file.bytes.as_slice())),
    }
}

/// The first of `bindings` that `host` does not declare, or that is unbounded.
fn undeclared<'b>(host: &HostShader, bindings: &'b [Binding]) -> Option<&'b Binding> {
    bindings.iter().find(|b| {
        let unbounded = b.upper < b.lower || b.upper - b.lower >= 256;
        unbounded || (b.lower..=b.upper).any(|r| !declared(host, b, r))
    })
}

fn load_variant(path: &Path, base: &File, label: &str, refused: &mut u64) -> Option<File> {
    if !path.is_file() {
        return None;
    }
    match load(path) {
        Ok((_, mut variant)) => {
            variant.views.clone_from(&base.views);
            variant.interface.clone_from(&base.interface);
            variant.direct.clone_from(&base.direct);
            variant.user.clone_from(&base.user);
            variant.heap = base.heap;
            Some(variant)
        }
        Err(why) => {
            *refused += 1;
            tracing::warn!(file = %path.display(), "{label} shader replacement refused: {why}");
            None
        }
    }
}

fn compact(
    files: HashMap<(String, &'static str), File>,
) -> HashMap<(ReplacementHash, &'static str), File> {
    files
        .into_iter()
        .map(|((hash, stage), file)| {
            let hash =
                ReplacementHash::parse(&hash).expect("key() validated the replacement hash");
            ((hash, stage), file)
        })
        .collect()
}

/// A variant inherits the portable file's interface and structure views.
/// Only installed replacements qualify, so removing one also removes its variant.
fn attach_variants(dir: &Path, files: &mut HashMap<(String, &'static str), File>, refused: &mut u64) {
    for file in files.values_mut() {
        let fname = file
            .path
            .file_name()
            .expect("loaded from the folder")
            .to_owned();
        file.wide = load_variant(&dir.join("heap-2097152").join(&fname), file, "wide", refused).map(Box::new);
        if let Some(mut od) = load_variant(&dir.join("nvidia-od").join(&fname), file, "-Od", refused) {
            od.wide = load_variant(
                &dir.join("nvidia-od").join("heap-2097152").join(&fname),
                file,
                "-Od wide",
                refused,
            )
            .map(Box::new);
            file.od = Some(Box::new(od));
        }
    }
}

/// The (hash, stage name, stage) a file of the folder is for, by its name:
/// `<16 lower-case hex digits>.<stage><suffix>`.
fn key(name: &str, suffix: &str) -> Option<(String, &'static str, ShaderKind)> {
    name.strip_suffix(suffix)
        .and_then(|stem| stem.split_once('.'))
        .filter(|(hash, _)| ReplacementHash::parse(hash).is_some())
        .and_then(|(hash, stage)| STAGES.iter().find(|s| s.0 == stage).map(|s| (hash.to_owned(), s.0, s.1)))
}

/// The structure views a `.views` file declares: one per line, `<k> <root
/// parameter> <dword>` (decimal; `#` begins a comment), `k` below
/// `RTAS_VIEWS` and each at most once, the dword a multiple of 8 (a view
/// descriptor is 32 bytes), optionally followed by the word `positions`
/// ([`View`]); and a line `heap` for a replacement that also picks
/// structures from the view heap. Whether it has that line.
fn views(path: &Path) -> Result<(Vec<View>, bool), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let mut views: Vec<View> = Vec::new();
    let mut heap = false;
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if line == "heap" {
            heap = true;
            continue;
        }
        let bad =
            |what: &str| format!("line {}: {what} (a line is `<k> <root parameter> <dword>` [positions])", n + 1);
        let mut words: Vec<&str> = line.split_whitespace().collect();
        let positions = words.len() == 4 && words[3] == "positions";
        if positions {
            words.pop();
        }
        let words: Vec<u32> = words
            .into_iter()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| bad("not three decimal numbers"))?;
        let &[k, slot, dword] = words.as_slice() else {
            return Err(bad("not three numbers"));
        };
        if k >= u32::from(RTAS_VIEWS) {
            return Err(bad(&format!("structure view {k}: there are {RTAS_VIEWS} (t{SLOT_RTAS}..)")));
        }
        let slot = u8::try_from(slot).map_err(|_| bad(&format!("root parameter {slot}")))?;
        if dword % 8 != 0 {
            return Err(bad(&format!("dword {dword} is not the start of a descriptor (a multiple of 8)")));
        }
        if views.iter().any(|v| u32::from(v.k) == k) {
            return Err(bad(&format!("structure view {k} declared twice")));
        }
        views.push(View { k: k as u8, slot, dword, positions });
    }
    if views.is_empty() {
        return Err("it declares no structure view".to_owned());
    }
    Ok((views, heap))
}

/// The table entries a `.direct` file names: one per line, `<t> <root parameter>
/// <entry> <bytes>` (decimal; `#` begins a comment): root SRV `t<t> space1`
/// (`SLOT_DIRECT_BASE..`, each at most once) reads entry `entry` (a 32-byte
/// descriptor) of the table at root parameter `root parameter` from its view's
/// first byte, `bytes` of them (1..=65536), as the translator's direct
/// constants read (a constant view's constants, a buffer view's bytes; zeros
/// past the view's). The replacement reads them only at offsets below `bytes`.
fn direct(path: &Path) -> Result<Vec<caipi_shader::emit::DirectConstant>, String> {
    use caipi_shader::emit::{DirectConstant, MAX_DIRECT_SLOTS, SLOT_DIRECT_BASE, is_direct_constant_slot};
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let mut direct: Vec<DirectConstant> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| format!("line {}: {what} (a line is `<t> <root parameter> <entry> <bytes>`)", n + 1);
        let words: Vec<u32> = line
            .split_whitespace()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| bad("not four decimal numbers"))?;
        let &[t, param, entry, end] = words.as_slice() else {
            return Err(bad("not four numbers"));
        };
        let root_slot = u8::try_from(t).ok().filter(|&s| is_direct_constant_slot(s)).ok_or_else(|| {
            bad(&format!("t{t}: the direct slots are t{SLOT_DIRECT_BASE}..t{}", SLOT_DIRECT_BASE + MAX_DIRECT_SLOTS - 1))
        })?;
        let table_param = u8::try_from(param).ok().filter(|&p| p < 64).ok_or_else(|| bad(&format!("root parameter {param}")))?;
        if !(1..=1 << 16).contains(&end) {
            return Err(bad(&format!("{end} bytes: from 1 to 65536")));
        }
        if direct.iter().any(|d| d.root_slot == root_slot) {
            return Err(bad(&format!("t{t} declared twice")));
        }
        direct.push(DirectConstant { root_slot, table_param, entry, end });
    }
    if direct.is_empty() {
        return Err("it names no entry".to_owned());
    }
    Ok(direct)
}

/// `host` with the root SRVs of `direct` ([`fn@direct`]) declared and bound: each
/// at an entry of a table the translation reads.
fn with_direct(mut host: HostShader, direct: &[caipi_shader::emit::DirectConstant]) -> Result<HostShader, String> {
    for d in direct {
        if !host.user_data.iter().any(|u| u.root == RootType::Table && u.slot == d.table_param) {
            return Err(format!(
                "it reads t{} at root parameter {}, where the translation has no table",
                d.root_slot, d.table_param
            ));
        }
        if host.root_srvs.contains(&d.root_slot) || host.direct_constants.iter().any(|h| h.root_slot == d.root_slot) {
            return Err(format!("its t{} is the translation's already", d.root_slot));
        }
        host.root_srvs.push(d.root_slot);
        host.direct_constants.push(*d);
    }
    Ok(host)
}

/// A user-data dword a replacement reads, as its `.user` file names it ([`user_checks`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UserCheck {
    /// The dword of `b0 space0`.
    index: u32,
    /// What the translation must put there: the table at a root parameter, a root
    /// constant (parameter, dword), or the first group of a dispatch in parts.
    expect: UserExpect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UserExpect {
    Table(u8),
    Constants(u8, u32),
    /// A root constant of any parameter.
    AnyConstant,
    GroupBase,
}

/// The dwords a `.user` file names, one per line (`#` begins a comment): `<dword> table
/// <root parameter>`, `<dword> constants <root parameter> <dword>`, `<dword> constants` (a
/// root constant of any parameter) or `<dword> group-base`.
/// For a replacement written against a layout the folder cannot see beforehand (a
/// translation's user data on another card or build): [`apply`] uses it only where the
/// translation's user data has each of them.
fn user_checks(path: &Path) -> Result<Vec<UserCheck>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let mut checks: Vec<UserCheck> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| {
            format!(
                "line {}: {what} (a line is `<dword> table <p>`, `<dword> constants <p> <dword>` or `<dword> group-base`)",
                n + 1
            )
        };
        let words: Vec<&str> = line.split_whitespace().collect();
        let number = |w: &str| w.parse::<u32>().map_err(|_| bad(&format!("{w} is not a decimal number")));
        let param = |w: &str| number(w).and_then(|p| u8::try_from(p).ok().filter(|&p| p < 64).ok_or_else(|| bad(&format!("root parameter {p}"))));
        let (index, expect) = match words.as_slice() {
            [i, "table", p] => (number(i)?, UserExpect::Table(param(p)?)),
            [i, "constants", p, d] => (number(i)?, UserExpect::Constants(param(p)?, number(d)?)),
            [i, "constants"] => (number(i)?, UserExpect::AnyConstant),
            [i, "group-base"] => (number(i)?, UserExpect::GroupBase),
            _ => return Err(bad("not a check")),
        };
        if checks.iter().any(|c| c.index == index) {
            return Err(bad(&format!("dword {index} named twice")));
        }
        checks.push(UserCheck { index, expect });
    }
    if checks.is_empty() {
        return Err("it names no dword".to_owned());
    }
    Ok(checks)
}

/// The first of `checks` the translation's user data does not have, said for the log.
fn user_mismatch(host: &HostShader, checks: &[UserCheck]) -> Option<String> {
    checks.iter().find_map(|c| {
        let has = host.user_data.iter().any(|u| {
            u.index == c.index
                && match c.expect {
                    UserExpect::Table(p) => u.root == RootType::Table && u.slot == p,
                    UserExpect::Constants(p, d) => u.root == RootType::Constants && u.slot == p && u.dword == d,
                    UserExpect::AnyConstant => u.root == RootType::Constants,
                    UserExpect::GroupBase => u.root == RootType::Other(USER_GROUP_BASE),
                }
        });
        (!has).then(|| format!("it reads user-data dword {} as {:?}, which the translation does not put there", c.index, c.expect))
    })
}

/// What an `.interface` file declares ([`Interface`]).
fn read_interface(path: &Path) -> Result<Interface, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let mut f = Interface::default();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| format!("line {}: {what}", n + 1);
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["user", index, "group-base"] => {
                let index = index.parse().map_err(|_| bad("not a decimal user-data dword"))?;
                if f.group_base.replace(index).is_some() {
                    return Err(bad("the group base declared twice"));
                }
            }
            ["strides"] => f.strides = true,
            ["sampler", at, w @ ..] if (4..=5).contains(&w.len()) => {
                let at: usize = at.parse().map_err(|_| bad("not a decimal sampler number"))?;
                if at != f.samplers.len() {
                    return Err(bad(&format!("sampler {at} where s{} comes next", f.samplers.len())));
                }
                let compare = match w.get(4) {
                    None => false,
                    Some(&"compare") => true,
                    Some(_) => return Err(bad("the word after the sampler's four is not `compare`")),
                };
                let mut words = [0u32; 4];
                for (k, word) in w[..4].iter().enumerate() {
                    words[k] = u32::from_str_radix(word.trim_start_matches("0x"), 16)
                        .map_err(|_| bad("a sampler word that is not hex"))?;
                }
                f.samplers.push((words, compare));
            }
            _ => {
                return Err(bad(
                    "not `user <index> group-base`, `strides` or `sampler <n> <four hex words> [compare]`",
                ));
            }
        }
    }
    Ok(f)
}

/// A file of the folder: its key (hash, stage) and contents, or why it is
/// refused.
fn load(path: &Path) -> Result<((String, &'static str), File), String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let Some((hash, stage, kind)) = key(name, ".dxil") else {
        return Err(
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.dxil (or .views, a declaration)".to_owned()
        );
    };
    let mut bytes = std::fs::read(path).map_err(|e| format!("unreadable: {e}"))?;
    let c = Container::parse(&bytes).map_err(|e| format!("its container does not parse ({e})"))?;
    if c.size != bytes.len() {
        return Err(format!("{} bytes, its container {}", bytes.len(), c.size));
    }
    let part = c.part(FourCC::DXIL).ok_or("a container without a DXIL part")?;
    let program = DxilProgram::parse(part.data).map_err(|e| format!("its DXIL part does not parse: {e}"))?;
    if program.kind != kind {
        return Err(format!("a {:?} program, named {stage}", program.kind));
    }
    if c.part(FourCC::RTS0).is_some() {
        return Err("it has a root signature of its own (RTS0); the host's is made from the translation".to_owned());
    }
    let bindings = bindings(&c)?;
    let digest = caipi_shader::emit::container_digest(&bytes);
    let digest_set = bytes[4..20] != digest;
    if digest_set {
        bytes[4..20].copy_from_slice(&digest);
    }
    let file = File {
        path: path.to_owned(),
        bytes,
        digest_set,
        bindings,
        views: Vec::new(),
        heap: false,
        interface: None,
        direct: Vec::new(),
        user: Vec::new(),
        wide: None,
        od: None,
    };
    Ok(((hash, stage), file))
}

/// The resources a container binds by register (`PSV0`: the runtime
/// info's size and the info, the resource count, the record size, the
/// records, each starting type, space, lower and upper register, from
/// version 1 (24-byte records) then the resource kind and flags).
fn bindings(c: &Container) -> Result<Vec<Binding>, String> {
    let psv = c.part(FourCC::PSV0).ok_or("no PSV0 part: its bindings cannot be checked")?.data;
    let word = |at: usize| {
        psv.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
            .ok_or_else(|| "a PSV0 part cut short".to_owned())
    };
    let info = word(0)? as usize;
    let count = word(4 + info)? as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    let stride = word(8 + info)? as usize;
    if stride < 16 {
        return Err(format!("PSV0 resource records of {stride} bytes"));
    }
    (0..count)
        .map(|i| {
            let at = 12 + info + i * stride;
            Ok(Binding {
                kind: word(at)?,
                space: word(at + 4)?,
                lower: word(at + 8)?,
                upper: word(at + 12)?,
                structure: stride >= 24 && word(at + 16)? == KIND_STRUCTURE,
            })
        })
        .collect()
}

/// Whether the host's root signature declares register `register` of
/// binding `b`'s kind for a stage translated as `host`
/// (`pipeline::host::HostPipeline::new`): user data as root constants at
/// `b0 space0`, root views at `b/t/u<root parameter> space1` (SRVs and UAVs
/// are raw views or, the layer's own, root descriptors), immediate samplers
/// at `s<n> space0`. A structure binds only at a host structure's slot
/// (`t<SLOT_RTAS + k>`), and nothing else does.
fn declared(host: &HostShader, b: &Binding, register: u32) -> bool {
    let root = |slots: &[u8]| b.space == ROOT_CBV_SPACE && u8::try_from(register).is_ok_and(|r| slots.contains(&r));
    match b.kind {
        2 => {
            (b.space == USER_DATA_SPACE && register == 0 && host.user_data_dwords() > 0) || root(&host.root_cbvs)
        }
        4 => root(&host.root_srvs) && u8::try_from(register).is_ok_and(is_rtas_slot) == b.structure,
        7 => root(&host.root_uavs),
        1 => b.space == SAMPLER_SPACE && (register as usize) < host.static_samplers.len(),
        _ => false,
    }
}

/// What the host declares for a stage translated as `host`, for the log.
fn interface(host: &HostShader) -> String {
    let slots = |s: &[u8]| s.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    let user = host
        .user_data
        .iter()
        .map(|u| format!("{}:{}/{:?}/{}", u.index, u.slot, u.root, u.dword))
        .collect::<Vec<_>>()
        .join(" ");
    let (structures, raw): (Vec<u8>, Vec<u8>) = host.root_srvs.iter().partition(|&&s| is_rtas_slot(s));
    format!(
        "user data b0 space0 {} dwords [dword:root parameter/type/dword {user}]; root CBVs b space1 [{}]; raw SRVs t \
         space1 [{}]; structures t space1 [{}]; raw UAVs u space1 [{}]; immediate samplers s0..s{} space0",
        host.user_data_dwords(),
        slots(&host.root_cbvs),
        slots(&raw),
        slots(&structures),
        slots(&host.root_uavs),
        host.static_samplers.len() as i64 - 1,
    )
}

/// The declared structure views, for the log: `t<slot>=<root parameter>/<dword>`, and
/// `+positions` for one declared with them.
fn views_text(views: &[View]) -> String {
    if views.is_empty() {
        return "none declared".to_owned();
    }
    let positions = |v: &View| {
        if v.positions {
            format!("+positions(u{},u{})", crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL)
        } else {
            String::new()
        }
    };
    views
        .iter()
        .map(|v| format!("t{}={}/{}{}", SLOT_RTAS + v.k, v.slot, v.dword, positions(v)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a container binds the positions' pool (`u<SLOT_POOL> space1`).
fn reads_positions(file: &File) -> bool {
    file.bindings.iter().any(|b| {
        b.kind == 7 && b.space == ROOT_CBV_SPACE && (b.lower..=b.upper).contains(&u32::from(crate::rt::SLOT_POOL))
    })
}

/// vkd3d-proton's hash of a shader (`vkd3d_shader_hash`, FNV-1 over the
/// bytes): the name of its dumps (`VKD3D_SHADER_DUMP_PATH`).
fn fnv1(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| h.wrapping_mul(0x0000_0100_0000_01b3) ^ u64::from(b))
}

/// `host` with the structure views `views` declared as the translation of a
/// substituted walk declares them (`emit::sites`): root SRV `SLOT_RTAS + k`,
/// and a user-data dword of kind `USER_RTAS + k` naming the view's table and
/// dword, at the first dword after the translation's last (so the root
/// constants, `user_data_dwords`, cover it). A view the translation already
/// declares must be declared at the same place; why not otherwise.
fn with_views(host: &HostShader, views: &[View]) -> Result<HostShader, String> {
    let mut with = host.clone();
    for v in views {
        let root = RootType::Other(USER_RTAS + u32::from(v.k));
        if let Some(u) = host.user_data.iter().find(|u| u.root == root) {
            if (u.slot, u.dword) != (v.slot, v.dword) {
                return Err(format!(
                    "it declares structure view {} at root parameter {} dword {}, the translation at root parameter {} \
                     dword {}",
                    v.k, v.slot, v.dword, u.slot, u.dword
                ));
            }
        } else {
            let index = with.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0);
            with.user_data.push(UserData { index, slot: v.slot, root, dword: v.dword });
        }
        let slot = SLOT_RTAS + v.k;
        if !with.root_srvs.contains(&slot) {
            with.root_srvs.push(slot);
        }
        if v.positions {
            for slot in [crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL, SLOT_RT_COUNTS] {
                if !with.root_uavs.contains(&slot) {
                    with.root_uavs.push(slot);
                }
            }
        }
    }
    Ok(with)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NvidiaShadowPolicy {
    UseO3,
    UseOd,
    Skip,
}

/// Selects how `191ecaed66eea3b1` (`CS_ShadowRenderTiledCascades`) is loaded:
/// - Only NVIDIA Blackwell (`RTX 50xx`) on `616.00..621.00` triggers `ptxas` OOM;
///   it automatically selects the `-Od` sidecar (falling back to
///   `Skip` if `nvidia-od/` is absent).
/// - Ada/Ampere/Turing keep the `-O3` replacement so blocky shadows do not regress.
/// - `CAIPI_NVIDIA_SHADOW_REPLACE` overrides: `1`/`o3`/`on`, `od`, or `0`/`off`/`skip`.
fn nvidia_shadow_policy(
    hash: &str,
    stage: &str,
    env_override: Option<&str>,
    driver_version: Option<u32>,
    is_blackwell: bool,
    has_od: bool,
) -> NvidiaShadowPolicy {
    if stage != "compute" || hash != "191ecaed66eea3b1" {
        return NvidiaShadowPolicy::UseO3;
    }
    match env_override.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "o3" | "on") => return NvidiaShadowPolicy::UseO3,
        Some("od") => {
            return if has_od {
                NvidiaShadowPolicy::UseOd
            } else {
                NvidiaShadowPolicy::UseO3
            };
        }
        Some("0" | "off" | "skip") => return NvidiaShadowPolicy::Skip,
        _ => {}
    }
    if is_blackwell && driver_version.is_some_and(|v| (61600..62100).contains(&v)) {
        return if has_od {
            NvidiaShadowPolicy::UseOd
        } else {
            NvidiaShadowPolicy::Skip
        };
    }
    NvidiaShadowPolicy::UseO3
}

/// Puts the replacement for program `hash` of `stage`, if the folder has a
/// usable one, in place of `host`'s code, with the structure views it
/// declares added to the interface. The file's path when it did.
pub fn apply(hash: &str, stage: &str, host: &mut HostShader) -> Option<&'static Path> {
    let base = entry(hash, stage)?;
    let o3_variant = pick_heap_variant(base);
    let od_variant = base.od.as_deref().and_then(pick_heap_variant);
    let env = std::env::var("CAIPI_NVIDIA_SHADOW_REPLACE").ok();
    let file = if stage == "compute" && hash == "191ecaed66eea3b1" {
        let host_info = crate::host::host();
        let ver = host_info.and_then(|h| h.nvidia_driver_version());
        let blackwell = host_info.is_some_and(|h| h.is_nvidia_blackwell());
        match nvidia_shadow_policy(hash, stage, env.as_deref(), ver, blackwell, od_variant.is_some()) {
            NvidiaShadowPolicy::Skip => {
                if let Some(version) = ver {
                    tracing::warn!(
                        hash,
                        driver = format_args!("{}.{:02}", version / 100, version % 100),
                        "shader replacement skipped on NVIDIA Blackwell 616-620 driver (nvidia-od sidecar missing; set CAIPI_NVIDIA_SHADOW_REPLACE=1 to force)"
                    );
                } else {
                    tracing::warn!(hash, "shader replacement skipped (CAIPI_NVIDIA_SHADOW_REPLACE=0)");
                }
                return None;
            }
            NvidiaShadowPolicy::UseOd => {
                let driver = ver.map_or_else(|| "override".to_owned(), |v| format!("{}.{:02}", v / 100, v % 100));
                tracing::info!(
                    hash,
                    driver = %driver,
                    "shader replacement using -Od variant for 191ecaed66eea3b1 on NVIDIA Blackwell 616-620 driver to avoid compiler OOM while keeping shadow fixes"
                );
                od_variant?
            }
            NvidiaShadowPolicy::UseO3 => {
                if env
                    .as_deref()
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("od"))
                    && od_variant.is_none()
                {
                    tracing::warn!(
                        hash,
                        stage,
                        "CAIPI_NVIDIA_SHADOW_REPLACE=od requested, but nvidia-od variant is missing; falling back to default replacement"
                    );
                }
                o3_variant?
            }
        }
    } else {
        o3_variant?
    };
    let with = match with_views(host, &file.views)
        .and_then(|with| with_direct(with, &file.direct))
        .and_then(|with| user_mismatch(&with, &file.user).map_or(Ok(with), Err))
    {
        Ok(with) => with,
        Err(why) => {
            REFUSED.fetch_add(1, Relaxed);
            tracing::warn!(
                hash,
                stage,
                file = %file.path.display(),
                "shader replacement refused: {why}; the translation is used"
            );
            return None;
        }
    };
    let undeclared = file.bindings.iter().find_map(|b| {
        let unbounded = b.upper < b.lower || b.upper - b.lower >= 256;
        (unbounded || (b.lower..=b.upper).any(|r| !declared(&with, b, r))).then_some(b)
    });
    if let Some(b) = undeclared {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(
            hash,
            stage,
            file = %file.path.display(),
            "shader replacement refused: it binds {b}, which the host does not declare for this program (it \
             declares: {}); the translation is used",
            interface(&with)
        );
        return None;
    }
    *host = with;
    host.dxil = file.bytes.clone();
    // The replacement's own code says how it reads its views: no place is
    // shown an unsigned twin for it (`crate::halves`).
    host.half_views.clear();
    host.half_accesses = 0;
    // And it takes every entry of its tables as a view's slot alone: none
    // is named by its bytes' place for it
    // (`caipi_shader::emit::BYTES_IN_HEAP`).
    host.slot_views = host
        .user_data
        .iter()
        .filter(|u| u.root == RootType::Table)
        .map(|u| (u.slot, caipi_shader::emit::EVERY_ENTRY))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    // (nor are the translation's meetings its)
    host.lds_meetings = [0; 2];
    REPLACED.fetch_add(1, Relaxed);
    if file.heap {
        let mut heap = HEAP.lock().unwrap_or_else(|e| e.into_inner());
        let hash = ReplacementHash::parse(hash).expect("entry validated the replacement hash");
        if !heap.contains(&hash) {
            heap.push(hash);
        }
    }
    tracing::info!(
        hash,
        stage,
        file = %file.path.display(),
        size = file.bytes.len(),
        blake3 = %&blake3::hash(&file.bytes).to_hex()[..16],
        vkd3d_hash = format_args!("{:016x}", fnv1(&file.bytes)),
        digest = if file.digest_set { "set (the file's did not match)" } else { "kept" },
        structure_views = %views_text(&file.views),
        heap_structures = file.heap,
        positions = if reads_positions(file) { "read" } else { "not read" },
        direct_entries = file.direct.len(),
        interface = %interface(host),
        "shader replaced"
    );
    Some(&file.path)
}

/// Program `hash` of `stage` does not translate: said if the folder has a
/// replacement for it, which then is not used.
pub fn untranslated(hash: &str, stage: &str) {
    let Some(file) = file(hash, stage) else {
        return;
    };
    if file.interface.is_some() {
        // Its interface from the layout was refused: said there.
        return;
    }
    UNTRANSLATED.fetch_add(1, Relaxed);
    tracing::warn!(
        hash,
        stage,
        file = %file.path.display(),
        "shader replacement not used: the program does not translate, and its binding interface comes from the \
         translation"
    );
}

/// For program `hash` of `stage`, which does not translate, the interface
/// its replacement's `.interface` file asks for, if the folder has both: what
/// [`apply`] then puts the replacement in. Made from the console layout
/// `native`, as the translation binds the same parameters:
/// - user data for each `Constants` and `Table` parameter: dword `d` of the
///   parameter at index `user_data + d` (a parameter's ranges share it);
/// - the table lists `t<SLOT_TABLES>` when a table holds views;
/// - root descriptors (`Descriptor` parameters) as root views `b`, `t` or
///   `u<root parameter> space1` by the kind the used-resource list gives (a
///   root UAV gets no bias dword: the replacement reads it from its start);
/// - what the file adds ([`Interface`]).
///
/// A program with a spilled user-data table is refused (its parameters'
/// dwords are not where the layout says), as is a layout parameter of another
/// kind.
pub fn without_translation(hash: &str, stage: &str, native: &NativeProgram) -> Option<HostShader> {
    let file = file(hash, stage)?;
    let f = file.interface.as_ref()?;
    let refuse = |why: String| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(hash, stage, file = %file.path.display(), "shader replacement refused: {why}");
        None
    };
    if caipi_shader::spill::is_spilled(native) {
        return refuse("the program does not translate and has a spilled user-data table".to_owned());
    }
    let mut host = HostShader {
        stage: native.stage,
        dxil: Vec::new(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0; 2],
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        direct_constants: Vec::new(),
    };
    for p in &native.layout {
        match p.root {
            RootType::Constants | RootType::Table => {
                for dword in 0..p.sgprs.max(1) {
                    let index = u32::from(p.user_data) + dword;
                    if !host.user_data.iter().any(|u| u.index == index) {
                        host.user_data.push(UserData { index, slot: p.slot, root: p.root, dword });
                    }
                }
            }
            RootType::Descriptor => {
                let kinds: Vec<ResourceType> =
                    native.used.iter().filter(|u| u.slot == p.slot && u.root == p.root).map(|u| u.kind).collect();
                let list = match kinds.first() {
                    Some(ResourceType::Cbv) => &mut host.root_cbvs,
                    Some(ResourceType::Srv) => &mut host.root_srvs,
                    Some(ResourceType::Uav) => &mut host.root_uavs,
                    _ => return refuse(format!("root descriptor parameter {} is read as {kinds:?}", p.slot)),
                };
                if !list.contains(&p.slot) {
                    list.push(p.slot);
                }
            }
            RootType::ImmediateSampler | RootType::ResourceHeap | RootType::SamplerHeap => {}
            RootType::Other(n) => return refuse(format!("a layout parameter of kind {n}")),
        }
    }
    let views_in_tables =
        native.used.iter().any(|u| u.root == RootType::Table && !matches!(u.kind, ResourceType::Sampler));
    if views_in_tables {
        host.root_srvs.push(SLOT_TABLES);
    }
    if f.strides {
        host.root_srvs.push(SLOT_STRIDES);
    }
    // The bytes each raw buffer view of the heap begins early by, as the
    // translation binds them for a program that reads views from tables or
    // the heap.
    if views_in_tables || f.strides {
        host.root_srvs.push(SLOT_SHIFTS);
    }
    if let Some(index) = f.group_base {
        if host.user_data.iter().any(|u| u.index == index) {
            return refuse(format!("user-data dword {index} is the layout's and the group base's"));
        }
        host.user_data.push(UserData { index, slot: 0, root: RootType::Other(USER_GROUP_BASE), dword: 0 });
    }
    for &(words, compare) in &f.samplers {
        let mut s = StaticSampler::from_words(words);
        if compare {
            s.filter |= 0x80;
        }
        host.samplers.push(words);
        host.static_samplers.push(s);
    }
    host.user_data.sort_by_key(|u| u.index);
    WITHOUT.fetch_add(1, Relaxed);
    tracing::debug!(
        hash,
        stage,
        file = %file.path.display(),
        interface = %interface(&host),
        "shader replacement: the program does not translate, the replacement's interface is made from the console \
         layout and its .interface file"
    );
    Some(host)
}

/// Whether the replacement in use for program `hash` picks structures from
/// the view heap (its `.views` file's `heap` line).
pub fn heap_structures(hash: &str) -> bool {
    ReplacementHash::parse(hash).is_some_and(|hash| {
        HEAP.lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&hash)
    })
}

/// Programs replaced, files refused and files for programs that do not
/// translate (and have no interface of their own), since the start.
pub fn counts() -> [u64; 3] {
    [REPLACED.load(Relaxed), REFUSED.load(Relaxed), UNTRANSLATED.load(Relaxed)]
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let [replaced, refused, untranslated] = counts();
    let without_translation = WITHOUT.load(Relaxed);
    tracing::debug!(
        replaced,
        without_translation,
        refused,
        untranslated,
        "shader replacements since the start: programs replaced, of which without a translation (an interface \
         from the layout), files refused (when the folder was read or at the program's first use), files for \
         programs that do not translate"
    );
}

#[cfg(test)]
mod tests {
    use super::{NvidiaShadowPolicy, nvidia_shadow_policy};

    #[test]
    fn replacement_hash_uses_inline_u64_and_preserves_filename_format() {
        assert_eq!(
            std::mem::size_of::<super::ReplacementHash>(),
            std::mem::size_of::<u64>()
        );
        let hash = super::ReplacementHash::parse("191ecaed66eea3b1").unwrap();
        assert_eq!(hash.0, 0x191ecaed66eea3b1);

        assert!(super::ReplacementHash::parse("191ECAED66EEA3B1").is_none());
        assert!(super::ReplacementHash::parse("191ecaed66eea3").is_none());
        assert!(super::ReplacementHash::parse("191ecaed66eea3bZ").is_none());
        let (parsed, stage, _) = super::key("191ecaed66eea3b1.compute.dxil", ".dxil").unwrap();
        assert_eq!(super::ReplacementHash::parse(&parsed), Some(hash));
        assert_eq!(stage, "compute");
        assert!(super::key("191ECAED66EEA3B1.compute.dxil", ".dxil").is_none());
    }

    #[test]
    fn lighting_replacements_are_off_unless_asked_for() {
        use super::{ReplacementHash, lighting_left_out, lighting_replace};
        for off in [None, Some(""), Some("0"), Some("off"), Some("no"), Some("2")] {
            assert!(!lighting_replace(off), "{off:?}");
        }
        for on in [Some("1"), Some(" 1 "), Some("on"), Some("TRUE"), Some("yes")] {
            assert!(lighting_replace(on), "{on:?}");
        }
        let a = ReplacementHash::parse("1cd9bc634417a981").unwrap();
        let b = ReplacementHash::parse("78a7a69c077ecfdc").unwrap();
        let shadow = ReplacementHash::parse("191ecaed66eea3b1").unwrap();
        assert!(lighting_left_out(a, "pixel", false));
        assert!(lighting_left_out(b, "pixel", false));
        assert!(!lighting_left_out(a, "pixel", true));
        assert!(!lighting_left_out(b, "pixel", true));
        assert!(!lighting_left_out(a, "compute", false), "only the pixel programs");
        assert!(!lighting_left_out(shadow, "compute", false), "other replacements stay");
    }

    #[test]
    fn nvidia_shadow_policy_scopes_oom_workaround_to_blackwell_and_selects_od() {
        const H: &str = "191ecaed66eea3b1";
        assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(61742), false, true), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(61692), false, false), NvidiaShadowPolicy::UseO3);

        for drv in [61656, 61664, 61692, 61714] {
            assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(drv), true, true), NvidiaShadowPolicy::UseOd);
            assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(drv), true, false), NvidiaShadowPolicy::Skip);
        }

        assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(62147), true, true), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", None, None, true, true), NvidiaShadowPolicy::UseO3);

        assert_eq!(nvidia_shadow_policy(H, "compute", Some("1"), Some(61664), true, true), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("o3"), Some(61664), true, true), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("od"), Some(61742), false, true), NvidiaShadowPolicy::UseOd);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("od"), Some(61742), false, false), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("0"), Some(61742), false, true), NvidiaShadowPolicy::Skip);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("off"), Some(62147), true, true), NvidiaShadowPolicy::Skip);
        assert_eq!(nvidia_shadow_policy("07c93bfb77fecebb", "compute", Some("0"), Some(61664), true, true), NvidiaShadowPolicy::UseO3);
    }

    #[test]
    fn direct_entries_read_and_bind_at_translated_tables_only() {
        use caipi_shader::emit::{DirectConstant, SLOT_TABLES};
        use caipi_shader::{RootType, emit::UserData};
        let dir = std::env::temp_dir().join(format!("caipi-direct-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let read = |text: &str| {
            let path = dir.join("a.compute.direct");
            std::fs::write(&path, text).unwrap();
            super::direct(&path)
        };
        let good = read("# cbMain\n128 1 18 512\n129 0 123 2896 # tile\r\n").unwrap();
        assert_eq!(
            good,
            [
                DirectConstant { root_slot: 128, table_param: 1, entry: 18, end: 512 },
                DirectConstant { root_slot: 129, table_param: 0, entry: 123, end: 2896 },
            ]
        );
        assert!(read("127 0 1 16").is_err(), "below the direct slots");
        assert!(read("144 0 1 16").is_err(), "past them");
        assert!(read("128 0 1 0").is_err(), "no bytes");
        assert!(read("128 0 1 65537").is_err(), "past 64 KiB");
        assert!(read("128 0 1 16\n128 1 2 16").is_err(), "a slot twice");
        assert!(read("128 0 1").is_err(), "three numbers");
        assert!(read("# none\n").is_err(), "no entry");
        let _ = std::fs::remove_dir_all(&dir);

        let mut host = caipi_shader::emit::host::stub_ps();
        host.root_srvs = vec![SLOT_TABLES];
        host.user_data = vec![
            UserData { index: 4, slot: 0, root: RootType::Table, dword: 0 },
            UserData { index: 5, slot: 1, root: RootType::Table, dword: 0 },
        ];
        let with = super::with_direct(host.clone(), &good).unwrap();
        assert_eq!(with.root_srvs, [SLOT_TABLES, 128, 129]);
        assert_eq!(with.direct_constants, good);
        let elsewhere = [DirectConstant { root_slot: 130, table_param: 2, entry: 0, end: 16 }];
        assert!(super::with_direct(host.clone(), &elsewhere).is_err(), "no table at root parameter 2");
        assert!(super::with_direct(with, &good).is_err(), "slots taken");
    }

    #[test]
    fn user_checks_read_and_refuse_another_layout() {
        use super::{UserCheck, UserExpect};
        use caipi_shader::emit::{USER_GROUP_BASE, UserData};
        use caipi_shader::RootType;
        let dir = std::env::temp_dir().join(format!("caipi-user-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let read = |text: &str| {
            let path = dir.join("a.compute.user");
            std::fs::write(&path, text).unwrap();
            super::user_checks(&path)
        };
        assert_eq!(read("6 constants").unwrap(), [UserCheck { index: 6, expect: UserExpect::AnyConstant }]);
        let checks = read("4 table 0\r\n5 table 1\n6 constants 2 0 # side\n8 group-base\n").unwrap();
        assert_eq!(
            checks,
            [
                UserCheck { index: 4, expect: UserExpect::Table(0) },
                UserCheck { index: 5, expect: UserExpect::Table(1) },
                UserCheck { index: 6, expect: UserExpect::Constants(2, 0) },
                UserCheck { index: 8, expect: UserExpect::GroupBase },
            ]
        );
        assert!(read("4 table 64").is_err());
        assert!(read("4 table 0\n4 table 1").is_err());
        assert!(read("4 tables 0").is_err());
        assert!(read("").is_err());
        let _ = std::fs::remove_dir_all(&dir);

        let mut host = caipi_shader::emit::host::stub_ps();
        host.user_data = vec![
            UserData { index: 4, slot: 0, root: RootType::Table, dword: 0 },
            UserData { index: 5, slot: 1, root: RootType::Table, dword: 0 },
            UserData { index: 6, slot: 2, root: RootType::Constants, dword: 0 },
            UserData { index: 8, slot: 0, root: RootType::Other(USER_GROUP_BASE), dword: 0 },
        ];
        assert_eq!(super::user_mismatch(&host, &checks), None);
        host.user_data[3].index = 7;
        assert!(super::user_mismatch(&host, &checks).is_some(), "the group base elsewhere");
    }

    /// A file of the folder `from`, with a wide variant or not.
    fn file(from: &str, name: &str, wide: bool) -> super::File {
        let one = |path: String| super::File {
            path: path.into(),
            bytes: Vec::new(),
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            interface: None,
            direct: Vec::new(),
            user: Vec::new(),
            wide: None,
            od: None,
        };
        let mut file = one(format!("{from}/{name}"));
        file.wide = wide.then(|| Box::new(one(format!("{from}/heap-2097152/{name}"))));
        file
    }

    #[test]
    fn a_second_set_lies_over_the_first_with_compute_programs_alone() {
        use super::{Laid, ReplacementHash, lay_over};
        let key = |hash: u64, stage: &'static str| (ReplacementHash(hash), stage);
        let first = || {
            [(1, "compute", true), (2, "compute", false), (3, "pixel", true), (4, "mesh", true)]
                .into_iter()
                .map(|(h, stage, wide)| (key(h, stage), file("first", &format!("{h}.{stage}"), wide)))
                .collect::<std::collections::HashMap<_, _>>()
        };
        let paths = |files: &std::collections::HashMap<_, super::File>| {
            let mut paths: Vec<String> = files.values().map(|f| f.path.display().to_string()).collect();
            paths.sort();
            paths
        };
        let (none, laid) = lay_over(first(), Default::default());
        assert_eq!((paths(&none), laid), (paths(&first()), Laid::default()));

        let more = [(1, "compute", true), (3, "pixel", true), (5, "compute", true), (6, "compute", false), (3, "compute", true)]
            .into_iter()
            .map(|(h, stage, wide)| (key(h, stage), file("second", &format!("{h}.{stage}"), wide)))
            .collect();
        let missing = |files: &std::collections::HashMap<_, super::File>| files.values().filter(|f| f.wide.is_none()).count();
        let (both, laid) = lay_over(first(), more);
        assert_eq!(
            paths(&both),
            ["first/2.compute", "first/3.pixel", "first/4.mesh", "second/1.compute", "second/3.compute", "second/5.compute"]
        );
        let refused = ["second/3.pixel", "second/6.compute"].map(std::path::PathBuf::from).to_vec();
        assert_eq!(laid, Laid { new: 2, over: 1, refused });
        assert_eq!(missing(&both), missing(&first()), "the view heap's size does not follow from the second set");
    }

    /// The second set as built: `CAIPI_TITLE_TASKS_SHADERS_TEST=<folder>` names it.
    #[test]
    fn the_second_set_as_built_is_usable_whole() {
        let Some(dir) = std::env::var_os("CAIPI_TITLE_TASKS_SHADERS_TEST") else { return };
        let dir = std::path::PathBuf::from(dir);
        let named = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|e| e == "dxil"))
            .count();
        assert!(named > 0, "no container in {}", dir.display());
        let files = super::compact(super::read_files(&dir).unwrap());
        let (files, laid) = super::lay_over(Default::default(), files);
        assert_eq!(laid, super::Laid { new: named, ..Default::default() });
        for file in files.values() {
            let wide = file.wide.as_deref().unwrap();
            assert_ne!(file.bytes, wide.bytes, "{}: one code for both heaps", file.path.display());
            for file in [file, wide] {
                assert!(!file.digest_set, "{}: not validated", file.path.display());
                assert!(!file.user.is_empty(), "{}: its user data is not checked", file.path.display());
            }
        }
    }
}
