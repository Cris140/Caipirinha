//! `CAIPI_RECORD_READ=<folder>` (development, off unless set): what it would
//! cost the card if shaders read the title's own 32-byte record of a table's
//! entry beside the word of our lists (`t<SLOT_TABLES>`), measured inside one
//! run. Nothing the title draws changes.
//!
//! The folder holds one file a program (`<hash>.twin`, [`File`]), made
//! offline with a copy of the translator: the program's own translation, with
//! the title's record of every entry it takes raw bytes or constants from
//! loaded where the list's word is, taken apart as a shader that lived on it
//! would, ANDed with a dword the host sets to 0 and ORed into the word. The
//! word, and so every view, is the original's whatever the record holds, and
//! the driver cannot know it, so the loads stay. A file that adds no dword is
//! a control: the program's own code, made again and turned like the others.
//!
//! Two more kinds need no file made offline: an empty `<hash>.translation`
//! asks for a program that has a replacement (`crate::shader_replace`) to be
//! turned with its own translation, and an empty `<hash>.control` for the
//! program as it runs, replaced or not, made again ([`Kind`]). The
//! translation is the one that reads its views through the lists, as the
//! replacement does: only so has it the root signature of the original. The
//! twins that run a translation draw what the translation draws.
//!
//! A `<hash>.pack` file is one of a re-packed set ([`File::plan`]): mesh
//! programs whose outputs take fewer rows, and every pixel program they are
//! drawn with, whose inputs lie where those outputs do now. Such code fits its
//! own set only, so a pipeline gets a twin of all its programs or none
//! ([`chosen`]).
//!
//! A title pipeline with such a program gets a twin: the same description
//! under the same root signature with the file's code, made on a thread of its
//! own behind the drawing ([`kept`]), kept in memory for the run and in no
//! file ([`super::pipeline`]'s blobs, manifest and lists do not hear of it).
//! Binds take the originals and the twins in turns of [`TURN`] ([`pick`]).
//!
//! A twin has a name of its own in the card's times (`CAIPI_CARD_TIMES`, which
//! this needs), so a stretch says itself what ran in it however late its list
//! lands ([`stretch`]). A turn of twins is compared with the mean of the
//! turns of originals before and behind it, by thread or by call; the
//! controls say what the turns differ by for no reason ([`turns`]).

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, RwLock, mpsc};
use std::time::Duration;

use caipi_shader::RootType;
use caipi_shader::emit::UserData;
use windows::Win32::Graphics::Direct3D12::ID3D12RootSignature;

use crate::object::This;
use crate::pipeline::Shader;
use crate::pipeline::host::{GraphicsState, HostPipeline};

/// The user-data dword the host fills for a twin alone: where the table in
/// the root parameter begins in the heap view, in bytes ([`table_offset`]).
/// No kind of the translator's (`caipi_shader::emit`): all of those are low.
pub(crate) const USER_RECORDS: u32 = 0x7f00_0001;
const _: () = {
    use caipi_shader::emit::{USER_GROUP_BASE, USER_MEMORY_BASE, USER_QUAD_MASK, USER_VIEW_ADDRESS, USER_VIEW_BIAS, USER_ZERO, sites};
    let others = [
        USER_GROUP_BASE,
        USER_MEMORY_BASE,
        USER_QUAD_MASK,
        USER_VIEW_ADDRESS + 1,
        USER_VIEW_BIAS,
        USER_ZERO,
        sites::USER_RTAS + sites::RTAS_VIEWS as u32,
    ];
    let mut i = 0;
    while i < others.len() {
        assert!(others[i] < 0x1000 && USER_RECORDS > 0x1000);
        i += 1;
    }
};

/// Not the pack's 10 s (`crate::pack`): with both alternating, the turns of
/// one meet both of the other.
const TURN: Duration = Duration::from_secs(7);

/// A turn with fewer frames (a load, a menu) is no turn to compare.
const FRAMES_LEAST: u64 = 60;

/// The programs a run may compare (a re-packed pipeline goes under its mesh program's).
const PROGRAMS: usize = 128;
/// The files a run may have.
const FILES_MOST: usize = 1024;

/// Some twin is made: the only thing asked while the switch is off.
static ON: AtomicBool = AtomicBool::new(false);
/// This turn's binds take the twins.
static TWINS: AtomicBool = AtomicBool::new(false);
/// The turn under way: even ones are the originals'.
static TURN_NOW: AtomicU64 = AtomicU64::new(0);

/// Binds that took a twin; that took the original in a turn of twins, the
/// twin not made (yet, or refused), the heap view not made or raw shadows
/// asked for.
static TOOK: AtomicU64 = AtomicU64::new(0);
static LEFT: AtomicU64 = AtomicU64::new(0);
/// Tables asked for, and those of them that do not lie in the heap view.
static TABLES: AtomicU64 = AtomicU64::new(0);
static OUTSIDE: AtomicU64 = AtomicU64::new(0);
/// Twins asked for, made and refused.
static ASKED: AtomicU64 = AtomicU64::new(0);
static MADE: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

/// A pipeline's twin, once made: shared with the thread that makes it.
pub(crate) type Cell = OnceLock<Arc<OnceLock<HostPipeline>>>;

/// A program's file: `CAIPTWN1`, the BLAKE3 of the translation it was made
/// from, the dwords the host fills for it alone (count; index, root
/// parameter, kind, entries reached), its code's length and code. With
/// `CAIPTWN2` the set it was re-packed in (16 bytes) follows the BLAKE3.
struct File {
    kind: Kind,
    base: [u8; 32],
    /// The re-packed set it belongs to: its code goes with the others' of the
    /// same set and with no other.
    plan: Option<[u8; 16]>,
    extra: Vec<UserData>,
    code: Vec<u8>,
}

/// What a program's twins run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// The code of its `.twin` file.
    Code,
    /// The translation its replacement stands in for (`.translation`).
    Translation,
    /// What the original runs (`.control`).
    Same,
}

impl File {
    /// A program named by an empty file with the extension of `kind`.
    fn named(kind: Kind) -> File {
        File { kind, base: [0; 32], plan: None, extra: Vec::new(), code: Vec::new() }
    }

    /// Whether its twins do the work of the originals with the same code.
    fn control(&self) -> bool {
        self.kind == Kind::Same || (self.kind == Kind::Code && self.plan.is_none() && self.extra.is_empty())
    }

    /// What its twins' names end with in the card's times.
    fn name(&self) -> &'static str {
        match self.kind {
            Kind::Translation => "translation",
            _ if self.plan.is_some() => "packed",
            _ if self.control() => "control",
            _ => "record read",
        }
    }
}

/// The program's file at `path` by its extension: none for a file that is
/// not one of a twin's, `Err` for one that does not read.
fn file_at(path: &std::path::Path) -> Option<Result<File, ()>> {
    match path.extension()?.to_str()? {
        "twin" | "pack" => Some(std::fs::read(path).ok().as_deref().and_then(parse).ok_or(())),
        "translation" => Some(Ok(File::named(Kind::Translation))),
        "control" => Some(Ok(File::named(Kind::Same))),
        _ => None,
    }
}

fn parse(bytes: &[u8]) -> Option<File> {
    let word = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let (plan, start) = match bytes.get(..8)? {
        b"CAIPTWN1" => (None, 40),
        b"CAIPTWN2" => (Some(bytes.get(40..56)?.try_into().ok()?), 56),
        _ => return None,
    };
    let base = bytes.get(8..40)?.try_into().ok()?;
    let count = word(start)? as usize;
    if count > 16 {
        return None;
    }
    let mut extra = Vec::with_capacity(count);
    for i in 0..count {
        let at = start + 4 + 16 * i;
        let kind = word(at + 8)?;
        if kind != USER_RECORDS && kind != crate::tally::USER_TALLY && kind != caipi_shader::emit::USER_ZERO {
            return None;
        }
        extra.push(UserData {
            index: word(at)?,
            slot: u8::try_from(word(at + 4)?).ok()?,
            root: RootType::Other(kind),
            dword: word(at + 12)?,
        });
    }
    let at = start + 4 + 16 * count;
    let code = bytes.get(at + 4..)?;
    (code.len() == word(at)? as usize && code.starts_with(b"DXBC"))
        .then(|| File { kind: Kind::Code, base, plan, extra, code: code.to_vec() })
}

/// The files of the run by program hash; none with the switch off.
fn files() -> Option<&'static HashMap<String, File>> {
    static FILES: OnceLock<Option<HashMap<String, File>>> = OnceLock::new();
    FILES
        .get_or_init(|| {
            let folder = std::env::var_os("CAIPI_RECORD_READ").filter(|v| !v.is_empty() && v != "0")?;
            if !crate::cardzones::times() {
                tracing::warn!("CAIPI_RECORD_READ: nothing to measure with, CAIPI_CARD_TIMES is not set; no twins");
                return None;
            }
            let entries = std::fs::read_dir(&folder)
                .inspect_err(|e| tracing::warn!(error = %e, ?folder, "CAIPI_RECORD_READ: the folder cannot be read; no twins"))
                .ok()?;
            let mut files = HashMap::new();
            for path in entries.flatten().map(|e| e.path()) {
                let Some(file) = file_at(&path) else { continue };
                let hash = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_owned();
                match file {
                    Ok(file) if files.len() < FILES_MOST && !files.contains_key(&hash) => drop(files.insert(hash, file)),
                    _ => tracing::warn!(?path, "CAIPI_RECORD_READ: not a twin's file, or one too many; left out"),
                }
            }
            let controls = files.values().filter(|f| f.control()).count();
            let translations = files.values().filter(|f| f.kind == Kind::Translation).count();
            let packed = files.values().filter(|f| f.plan.is_some()).count();
            tracing::info!(
                ?folder,
                programs = files.len() - controls - translations - packed,
                packed,
                translations,
                controls,
                "CAIPI_RECORD_READ: programs that read the title's records beside our lists, and replaced ones that run \
                 their translation, in turns of {TURN:?} with the originals (measuring only)"
            );
            (!files.is_empty()).then_some(files)
        })
        .as_ref()
}

/// A program of the run's: its place is its place in [`SUMS`].
struct Program {
    hash: String,
    control: bool,
    /// The first turn it is compared from: all its pipelines made so far
    /// have twins, and those have had a turn (the driver's first use of new
    /// code is not what it costs).
    from: u64,
}

static RUN: Mutex<Vec<Program>> = Mutex::new(Vec::new());

/// What the names of the originals and the twins stand for, by the address
/// of the name: the program and whether it is the twin. Written by the thread
/// that makes the twins, read where lists land: no recording thread takes it.
static NAMES: RwLock<Option<HashMap<usize, (u8, bool)>>> = RwLock::new(None);

/// What the stretches of one side of one program asked and took.
struct Sums {
    /// By host queue: each has a clock of its own.
    ticks: [AtomicU64; 2],
    calls: AtomicU64,
    threads: AtomicU64,
}

static SUMS: [[Sums; 2]; PROGRAMS] = [const {
    [const { Sums { ticks: [const { AtomicU64::new(0) }; 2], calls: AtomicU64::new(0), threads: AtomicU64::new(0) } }; 2]
}; PROGRAMS];
/// Every stretch's ticks, by queue.
static ALL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A pipeline to make a twin of.
struct Job {
    shaders: Vec<Arc<Shader>>,
    graphics: Option<Arc<GraphicsState>>,
    root: ID3D12RootSignature,
    /// The programs whose files its twin runs ([`chosen`]); it is compared under the first.
    hashes: Vec<String>,
    name: &'static str,
    cell: Arc<OnceLock<HostPipeline>>,
}

/// What [`HostPipeline::twin`] puts in place of a translation.
pub(crate) struct Code<'a> {
    /// By program; none where the twin runs the code of the shaders it is
    /// made of.
    pub(crate) instead: &'a [Instead<'a>],
    /// The original has a root signature of its own and not a shared one: a
    /// pipeline with a replaced program always does (`crate::pipeline`'s
    /// `cs_canon` and `gfx_canon`), and its translation alone would not.
    pub(crate) own_root: bool,
    /// The original's, which the twin's must be.
    pub(crate) root: &'a ID3D12RootSignature,
}

/// One program's code for a twin.
pub(crate) struct Instead<'a> {
    pub(crate) hash: &'a str,
    /// The BLAKE3 of the translation it stands in for.
    pub(crate) base: &'a [u8; 32],
    pub(crate) code: &'a [u8],
}

/// The programs, of a pipeline of `hashes`, whose files its twin runs: the
/// first that has one, or, where that is one of a re-packed set, all of them,
/// each with its file of the same set. Code of a set beside a program that is
/// not of it would find its values at other places: no twin then.
fn chosen(files: &HashMap<String, File>, hashes: &[&str]) -> Vec<String> {
    let Some((hash, file)) = hashes.iter().find_map(|h| Some((*h, files.get(*h)?))) else { return Vec::new() };
    if file.plan.is_none() {
        return vec![hash.to_owned()];
    }
    if hashes.iter().any(|h| files.get(*h).is_none_or(|f| f.plan != file.plan)) {
        return Vec::new();
    }
    hashes.iter().map(|h| (*h).to_owned()).collect()
}

/// `made`, a host pipeline just made and kept, gets a twin later if one of
/// its programs has a file (`crate::pipeline::make`; on a worker).
pub(crate) fn kept(shaders: &[Arc<Shader>], graphics: Option<&Arc<GraphicsState>>, made: &HostPipeline) {
    let Some(files) = files() else { return };
    let hashes = chosen(files, &made.stages.iter().map(|s| s.shader.hash.as_str()).collect::<Vec<_>>());
    if hashes.is_empty() {
        return;
    }
    if made.quad_stage || made.stages.iter().any(|s| s.quad) {
        return;
    }
    let Cow::Borrowed(name) = crate::cardzones::pipeline(made) else { return };
    let cell = Arc::new(OnceLock::new());
    if made.twin.set(cell.clone()).is_err() {
        return;
    }
    ASKED.fetch_add(1, Relaxed);
    let job = Job {
        shaders: shaders.to_vec(),
        graphics: graphics.cloned(),
        root: made.root.clone(),
        hashes,
        name,
        cell,
    };
    static MAKER: OnceLock<Option<mpsc::Sender<Job>>> = OnceLock::new();
    let maker = MAKER.get_or_init(|| {
        let (send, jobs) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("record twins".into())
            .spawn(move || {
                // SAFETY: this thread's own pseudo-handle; it draws nothing.
                unsafe {
                    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                jobs.iter().for_each(make);
            })
            .inspect_err(|e| tracing::warn!(error = %e, "CAIPI_RECORD_READ: no thread to make twins on"))
            .ok()
            .map(|_| send)
    });
    if maker.as_ref().is_none_or(|m| m.send(job).is_err()) {
        REFUSED.fetch_add(1, Relaxed);
    }
}

/// Makes the twin of `job` and lets the binds have it.
fn make(job: Job) {
    let Some(files) = files() else { return };
    let ran: Vec<(&str, &File)> = job.hashes.iter().filter_map(|h| Some((h.as_str(), files.get(h)?))).collect();
    let Some(&(hash, file)) = ran.first() else { return };
    let instead: Vec<Instead<'_>> = ran
        .iter()
        .filter(|(_, f)| f.kind == Kind::Code)
        .map(|(hash, f)| Instead { hash, base: &f.base, code: &f.code })
        .collect();
    let code = Code { instead: &instead, own_root: file.kind == Kind::Translation, root: &job.root };
    // The program with its own translation in place of the replaced one; the rest as they are.
    let shaders: Option<Vec<Arc<Shader>>> = job
        .shaders
        .iter()
        .map(|s| if file.kind == Kind::Translation && s.hash == hash { unreplaced(s) } else { Some(s.clone()) })
        .collect();
    let made = shaders.and_then(|shaders| HostPipeline::twin(&shaders, job.graphics.as_deref(), &code)).and_then(|mut twin| {
        for (hash, file) in &ran {
            let stage = twin.stages.iter_mut().find(|s| s.shader.hash == *hash)?;
            // The dwords must be the root signature's and none the program reads.
            if !free(&file.extra, &stage.plan.user_data, stage.user_data.map_or(0, |(_, dwords)| dwords)) {
                return None;
            }
            stage.plan.user_data.extend(&file.extra);
        }
        let name: &'static str = Box::leak(format!("{} ({})", job.name, file.name()).into_boxed_str());
        twin.card_name.set(name).ok()?;
        Some((twin, name))
    });
    let Some((twin, name)) = made else {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(pipeline = job.name, "CAIPI_RECORD_READ: no twin of this pipeline, its binds keep the original");
        return;
    };
    let place = {
        let mut run = RUN.lock().unwrap_or_else(|e| e.into_inner());
        let place = run.iter().position(|p| p.hash == hash).unwrap_or(run.len());
        if place == PROGRAMS {
            REFUSED.fetch_add(1, Relaxed);
            tracing::warn!(pipeline = job.name, "CAIPI_RECORD_READ: one program too many to compare, its binds keep the original");
            return;
        }
        if place == run.len() {
            run.push(Program { hash: hash.to_owned(), control: file.control(), from: 0 });
        }
        // (The turn under way has had it for a part only; two more hold one of twins.)
        run[place].from = TURN_NOW.load(Relaxed) + 3;
        place as u8
    };
    {
        let mut names = NAMES.write().unwrap_or_else(|e| e.into_inner());
        let names = names.get_or_insert_with(HashMap::new);
        names.insert(job.name.as_ptr() as usize, (place, false));
        names.insert(name.as_ptr() as usize, (place, true));
    }
    if job.cell.set(twin).is_ok() {
        MADE.fetch_add(1, Relaxed);
    }
    if !ON.swap(true, Relaxed) {
        let spawned = std::thread::Builder::new().name("record turns".into()).spawn(turns);
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "CAIPI_RECORD_READ: no thread to turn on, the originals stay");
        }
    }
}

/// `shader` with its own translation ([`Shader::unreplaced`]), made once for
/// all its pipelines.
fn unreplaced(shader: &Arc<Shader>) -> Option<Arc<Shader>> {
    static OWN: Mutex<Option<HashMap<String, Option<Arc<Shader>>>>> = Mutex::new(None);
    let mut own = OWN.lock().unwrap_or_else(|e| e.into_inner());
    own.get_or_insert_with(HashMap::new).entry(shader.hash.clone()).or_insert_with(|| shader.unreplaced()).clone()
}

/// Whether the `extra` dwords lie in the program's own block of `dwords` at
/// places it does not read.
fn free(extra: &[UserData], own: &[UserData], dwords: u32) -> bool {
    extra.iter().enumerate().all(|(i, u)| {
        u.index < dwords && !own.iter().chain(&extra[..i]).any(|o| o.index == u.index)
    })
}

/// The pipeline a bind of `p` runs: in a turn of twins its twin, once made,
/// where the bound view heap (`heap`, the title's) has the heap view the twin
/// reads through; else `p`. One load with the switch off.
#[inline(always)]
pub(crate) fn pick(p: &HostPipeline, heap: usize) -> &HostPipeline {
    if !ON.load(Relaxed) { p } else { picked(p, heap) }
}

#[inline(never)]
fn picked(p: &HostPipeline, heap: usize) -> &HostPipeline {
    let Some(cell) = p.twin.get() else { return p };
    if !TWINS.load(Relaxed) {
        return p;
    }
    match cell.get() {
        // (The lean way alone fills the twin's dwords, `Plan::user_data`; raw
        // shadows bind a pipeline of their own.)
        Some(twin) if crate::lean::on() && !crate::raw_shadows::armed() && heap != 0 && view_made(heap) => {
            TOOK.fetch_add(1, Relaxed);
            twin
        }
        _ => {
            LEFT.fetch_add(1, Relaxed);
            p
        }
    }
}

/// Whether title view heap `heap` has the raw view of the fed heap at the
/// slot shaders know. (It is made at the first ask, and stays.)
fn view_made(heap: usize) -> bool {
    FROM.get().is_some_and(|&from| {
        crate::descriptor::heap(heap as This).host().is_some_and(|h| h.heap_view(from, 16).is_some())
    })
}

/// Where the fed heap begins in title memory, once its card buffer is made
/// ([`turns`] asks, not the binds: it takes the feed's lock).
static FROM: OnceLock<u64> = OnceLock::new();

/// The value of [`USER_RECORDS`] for the table at `table` (0: none set) under
/// title view heap `heap`, of which the twin reads the records of `entries`
/// entries: the byte in the heap view at which it begins. It is asked at
/// every bind from the root the title set, and kept nowhere here. A table
/// that does not lie whole in the view has byte 0, which does, and is
/// counted: what the twin loads there is never used.
#[inline]
pub(crate) fn table_offset(table: u64, entries: u32, heap: usize) -> u32 {
    TABLES.fetch_add(1, Relaxed);
    let units = (table != 0 && heap != 0)
        .then(|| crate::descriptor::heap(heap as This).host()?.heap_view(table, entries.max(1).saturating_mul(32)))
        .flatten();
    if units.is_none() {
        OUTSIDE.fetch_add(1, Relaxed);
    }
    offset_of(units)
}

/// (The view shows at most `CONSTANTS_REACH` bytes, below 2^31.)
#[inline]
fn offset_of(units: Option<u32>) -> u32 {
    units.map_or(0, |u| u.wrapping_mul(16))
}

/// A landed stretch of `ticks` on host queue `queue` under `name`
/// (`crate::cardzones`): added to the sums of what ran in it. One load with
/// the switch off.
#[inline(always)]
pub(crate) fn stretch(queue: usize, name: &Cow<'static, str>, ticks: u64, calls: u32, threads: u64) {
    if ON.load(Relaxed) {
        add(queue, name, ticks, calls, threads);
    }
}

#[inline(never)]
fn add(queue: usize, name: &Cow<'static, str>, ticks: u64, calls: u32, threads: u64) {
    ALL[queue].fetch_add(ticks, Relaxed);
    let Cow::Borrowed(name) = name else { return };
    let found = {
        let names = NAMES.read().unwrap_or_else(|e| e.into_inner());
        names.as_ref().and_then(|n| n.get(&(name.as_ptr() as usize)).copied())
    };
    let Some((place, twin)) = found else { return };
    let s = &SUMS[usize::from(place)][usize::from(twin)];
    s.ticks[queue].fetch_add(ticks, Relaxed);
    s.calls.fetch_add(u64::from(calls), Relaxed);
    s.threads.fetch_add(threads, Relaxed);
}

/// What one side of a program took in one turn.
#[derive(Clone, Copy, Default, Debug)]
struct Took {
    ms: f64,
    calls: f64,
    threads: f64,
}

/// A turn that has landed whole.
struct Row {
    turn: u64,
    frames: u64,
    programs: Vec<Took>,
}

/// A mean over turns, and what it is sure to.
#[derive(Clone, Copy, Default, Debug)]
struct Mean {
    n: f64,
    mean: f64,
    squares: f64,
}

impl Mean {
    fn add(&mut self, x: f64) {
        self.n += 1.0;
        let d = x - self.mean;
        self.mean += d / self.n;
        self.squares += d * (x - self.mean);
    }

    /// The standard error of the mean (infinite under two turns).
    fn error(&self) -> f64 {
        if self.n < 2.0 { f64::INFINITY } else { (self.squares / (self.n - 1.0) / self.n).sqrt() }
    }
}

/// A turn of twins beside the turns of originals around it ([`compare`]).
#[derive(Clone, Copy, Debug)]
struct Compared {
    /// What the originals took, and what the twins took more for the same
    /// work: ms a frame.
    base: f64,
    more: f64,
    /// ns a thread (else a call), of the originals and of the twins.
    each: [f64; 2],
    by_thread: bool,
}

/// What a program took in the turns of originals around a turn of twins and
/// in that turn, for the same threads (or calls, where a turn has work whose
/// threads are not known). None where a turn had none of its work.
fn compare(before: (Took, u64), twin: Took, behind: (Took, u64)) -> Option<Compared> {
    let all = [before.0, twin, behind.0];
    let by_thread = all.iter().all(|t| t.threads > 0.0);
    let work = |t: &Took| if by_thread { t.threads } else { t.calls };
    if all.iter().any(|t| work(t) <= 0.0 || t.ms <= 0.0) {
        return None;
    }
    let cost = |t: &Took| t.ms / work(t);
    let original = (cost(&before.0) + cost(&behind.0)) / 2.0;
    let frame = (work(&before.0) / before.1 as f64 + work(&behind.0) / behind.1 as f64) / 2.0;
    Some(Compared {
        base: original * frame,
        more: (cost(&twin) - original) * frame,
        each: [original * 1e6, cost(&twin) * 1e6],
        by_thread,
    })
}

/// The turns, for the run: at the end of each, what the turn before it ran
/// has landed (lists land frames after they are recorded, not seconds), under
/// the names of that turn's side, which this turn's binds did not take.
fn turns() {
    let hz: [f64; 2] = std::array::from_fn(|q| {
        crate::host::host().and_then(|h| h.queue_clock(q)).map_or(f64::INFINITY, |(_, hz)| hz.max(1) as f64)
    });
    let mut rows: VecDeque<Row> = VecDeque::new();
    let mut from = crate::frame::current();
    let mut frames_before = 0;
    let mut told = Told::default();
    let (mut all_ms, mut all_frames) = (0.0, 0u64);
    loop {
        std::thread::sleep(TURN);
        let turn = TURN_NOW.load(Relaxed);
        if turn > 0 {
            let side = usize::from((turn - 1) % 2 == 1);
            let programs = SUMS
                .iter()
                .map(|s| {
                    let s = &s[side];
                    let ms = (0..2).map(|q| s.ticks[q].swap(0, Relaxed) as f64 * 1e3 / hz[q]).sum();
                    Took { ms, calls: s.calls.swap(0, Relaxed) as f64, threads: s.threads.swap(0, Relaxed) as f64 }
                })
                .collect();
            rows.push_back(Row { turn: turn - 1, frames: frames_before, programs });
        }
        let now = crate::frame::current();
        frames_before = now.wrapping_sub(from);
        from = now;
        all_ms += (0..2).map(|q| ALL[q].swap(0, Relaxed) as f64 * 1e3 / hz[q]).sum::<f64>();
        all_frames += frames_before;
        if FROM.get().is_none()
            && let Some((_, from, _)) = crate::heapfeed::card_buffer()
        {
            let _ = FROM.set(from);
        }
        TURN_NOW.store(turn + 1, Relaxed);
        TWINS.store((turn + 1) % 2 == 1, Relaxed);
        while rows.len() > 3 {
            rows.pop_front();
        }
        if let [a, b, c] = rows.make_contiguous()
            && b.turn % 2 == 1
            && [&*a, &*b, &*c].iter().all(|r| r.frames >= FRAMES_LEAST)
        {
            let run: Vec<(String, bool, u64)> = {
                let run = RUN.lock().unwrap_or_else(|e| e.into_inner());
                run.iter().map(|p| (p.hash.clone(), p.control, p.from)).collect()
            };
            if told.add(&run, a, b, c) {
                told.say(&run, all_ms / all_frames.max(1) as f64);
            }
            (all_ms, all_frames) = (0.0, 0);
        }
        if turn % 4 == 3 {
            crate::tally::say();
        }
    }
}

/// The comparisons so far.
#[derive(Default)]
struct Told {
    /// The programs compared ([`Program::from`]): more of them, or one with a
    /// new pipeline, begin the means again.
    set: Vec<usize>,
    /// By kind (programs that read the records, controls): what the originals
    /// took a frame and what the twins took more.
    kinds: [[Mean; 2]; 2],
    /// The twins' surplus over what the controls' would make of it.
    net: Mean,
    /// By program the same two, then the ns of a thread or call, original's
    /// and twin's; and whether that is a thread's.
    programs: HashMap<usize, ([Mean; 4], bool)>,
    /// Turns compared, whatever began again.
    turns: u64,
}

impl Told {
    /// Adds the twins of `b` between the originals of `a` and `c`: false if
    /// no program had work in all three. (One that had none in a turn adds
    /// nothing to this comparison and stays in the others.)
    fn add(&mut self, run: &[(String, bool, u64)], a: &Row, b: &Row, c: &Row) -> bool {
        let mut sums = [[0.0f64; 2]; 2];
        let mut set = Vec::new();
        let mut each = Vec::new();
        for (i, (_, control, from)) in run.iter().enumerate() {
            if *from > a.turn {
                continue;
            }
            set.push(i);
            let Some(x) = compare((a.programs[i], a.frames), b.programs[i], (c.programs[i], c.frames)) else {
                continue;
            };
            each.push((i, x));
            let sum = &mut sums[usize::from(*control)];
            (sum[0], sum[1]) = (sum[0] + x.base, sum[1] + x.more);
        }
        if set != self.set {
            // The sums over programs begin again. A program's own means go on: each comparison
            // is of its own three turns, and with many programs some set is always changing.
            let programs = std::mem::take(&mut self.programs);
            *self = Told { set, programs, turns: self.turns, ..Told::default() };
        }
        if each.is_empty() {
            return false;
        }
        for (i, x) in each {
            let (means, by_thread) = self.programs.entry(i).or_default();
            means.iter_mut().zip([x.base, x.more, x.each[0], x.each[1]]).for_each(|(m, v)| m.add(v));
            *by_thread = x.by_thread;
        }
        self.turns += 1;
        for (kind, sum) in self.kinds.iter_mut().zip(sums) {
            kind[0].add(sum[0]);
            kind[1].add(sum[1]);
        }
        let [records, controls] = sums;
        self.net.add(records[1] - if controls[0] > 0.0 { records[0] * controls[1] / controls[0] } else { 0.0 });
        true
    }

    fn say(&self, run: &[(String, bool, u64)], all: f64) {
        let kind = |k: &[Mean]| {
            let base = k[0].mean;
            format!(
                "{base:.3} ms a frame, twins {:+.4} ± {:.4} ms ({:+.2}%)",
                k[1].mean,
                k[1].error(),
                if base > 0.0 { k[1].mean * 100.0 / base } else { 0.0 }
            )
        };
        let load = |a: &AtomicU64| a.load(Relaxed);
        let outside = load(&OUTSIDE) as f64 * 100.0 / load(&TABLES).max(1) as f64;
        tracing::info!(
            "record read (CAIPI_RECORD_READ) over {:.0} turns of twins between originals: programs that read the records \
             or run their translation {}; controls {}; the twins' own cost {:+.4} ± {:.4} ms a frame, of {all:.2} ms the card's stretches take; \
             twins {} made, {} refused of {}; binds {} with a twin, {} left to the original; tables outside the heap \
             view {outside:.2}%{}",
            self.net.n,
            kind(&self.kinds[0]),
            kind(&self.kinds[1]),
            self.net.mean,
            self.net.error(),
            load(&MADE),
            load(&REFUSED),
            load(&ASKED),
            load(&TOOK),
            load(&LEFT),
            if outside > 1.0 { " (over 1%: NOT VALID)" } else { "" },
        );
        if self.turns % 5 == 0 {
            let mut rows: Vec<_> = self.programs.iter().collect();
            rows.sort_by(|a, b| b.1.0[0].mean.total_cmp(&a.1.0[0].mean));
            let rows: Vec<String> = rows
                .iter()
                .map(|(i, (p, by_thread))| {
                    format!(
                        "{}{} {}, {:.2} and {:.2} ns a {}, {:.0} turns",
                        run[**i].0,
                        if run[**i].1 { " (control)" } else { "" },
                        kind(&p[..2]),
                        p[2].mean,
                        p[3].mean,
                        if *by_thread { "thread" } else { "call" },
                        p[1].n
                    )
                })
                .collect();
            tracing::info!("record read by program: {}", rows.join("; "));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dword(index: u32, slot: u8, kind: u32) -> UserData {
        UserData { index, slot, root: RootType::Other(kind), dword: 3 }
    }

    fn file(extra: &[UserData], code: &[u8]) -> Vec<u8> {
        let mut b = b"CAIPTWN1".to_vec();
        b.extend([7u8; 32]);
        b.extend((extra.len() as u32).to_le_bytes());
        for u in extra {
            let RootType::Other(kind) = u.root else { unreachable!() };
            for v in [u.index, u32::from(u.slot), kind, u.dword] {
                b.extend(v.to_le_bytes());
            }
        }
        b.extend((code.len() as u32).to_le_bytes());
        b.extend(code);
        b
    }

    #[test]
    fn a_file_is_read_whole_or_not_at_all() {
        let extra = [dword(0, 1, USER_RECORDS), dword(1, 0, caipi_shader::emit::USER_ZERO)];
        let good = file(&extra, b"DXBCcode");
        let f = parse(&good).unwrap();
        assert_eq!((f.base, &f.extra[..], &f.code[..]), ([7; 32], &extra[..], &b"DXBCcode"[..]));
        assert!(parse(&good[..good.len() - 1]).is_none());
        assert!(parse(&file(&extra, b"none")).is_none());
        assert!(parse(&file(&[dword(0, 0, 0x101)], b"DXBCcode")).is_none(), "a kind of the translator's");
        assert!(parse(&file(&[], b"DXBCcode")).unwrap().extra.is_empty());
    }

    /// The file of a program of the re-packed set `plan`, as `pack.py` writes it.
    fn packed(plan: [u8; 16], code: &[u8]) -> Vec<u8> {
        let mut b = b"CAIPTWN2".to_vec();
        b.extend([7u8; 32]);
        b.extend(plan);
        b.extend(0u32.to_le_bytes());
        b.extend((code.len() as u32).to_le_bytes());
        b.extend(code);
        b
    }

    #[test]
    fn a_packed_file_names_its_set() {
        let good = packed([5; 16], b"DXBCcode");
        let f = parse(&good).unwrap();
        assert_eq!((f.base, f.plan, f.extra.len(), &f.code[..]), ([7; 32], Some([5; 16]), 0, &b"DXBCcode"[..]));
        assert!(parse(&good[..good.len() - 1]).is_none());
        assert!(parse(&good[..50]).is_none());
        assert_eq!(parse(&file(&[], b"DXBCcode")).unwrap().plan, None);
    }

    #[test]
    fn packed_code_runs_with_its_own_set_only() {
        let of = |set: u8| parse(&packed([set; 16], b"DXBCcode")).unwrap();
        let files: HashMap<String, File> = [
            ("mesh", of(1)),
            ("pixel", of(1)),
            ("other set", of(2)),
            ("alone", parse(&file(&[], b"DXBCcode")).unwrap()),
        ]
        .into_iter()
        .map(|(h, f)| (h.to_owned(), f))
        .collect();
        assert_eq!(chosen(&files, &["mesh", "pixel"]), ["mesh", "pixel"]);
        assert_eq!(chosen(&files, &["mesh"]), ["mesh"], "no pixel stage: nothing reads the outputs");
        let none: [&[&str]; 5] = [&["mesh", "no file"], &["no file", "pixel"], &["mesh", "other set"], &["mesh", "alone"], &["no file"]];
        assert!(none.iter().all(|h| chosen(&files, h).is_empty()));
        // One program's own twin goes with any partner, as before.
        assert_eq!(chosen(&files, &["alone", "no file"]), ["alone"]);
        assert_eq!(chosen(&files, &["no file", "alone"]), ["alone"]);
        assert_eq!(chosen(&files, &["alone", "pixel"]), ["alone"], "the first alone, the pixel program its original");
    }

    #[test]
    fn a_translation_is_no_control_and_a_same_program_is() {
        let with = parse(&file(&[dword(0, 1, USER_RECORDS)], b"DXBCcode")).unwrap();
        let without = parse(&file(&[], b"DXBCcode")).unwrap();
        let at = |name: &str| file_at(std::path::Path::new(name)).and_then(Result::ok).unwrap();
        let (translation, same) = (at("0123456789abcdef.translation"), at("0123456789abcdef.control"));
        let told = [&with, &without, &translation, &same].map(|f| (f.control(), f.name()));
        assert_eq!(told, [(false, "record read"), (true, "control"), (false, "translation"), (true, "control")]);
        assert_eq!([with.kind, without.kind], [Kind::Code; 2]);
        assert!(file_at(std::path::Path::new("0123456789abcdef.txt")).is_none());
        let mut packed = parse(&packed([5; 16], b"DXBCcode")).unwrap();
        assert_eq!((packed.control(), packed.name()), (false, "packed"), "no dword of its own, and no control");
        packed.plan = None;
        assert!(packed.control());
        assert!(file_at(std::path::Path::new("leiame")).is_none());
    }

    #[test]
    fn the_twins_dwords_are_free_ones_of_the_same_block() {
        let own = [UserData { index: 8, slot: 0, root: RootType::Table, dword: 0 }];
        assert!(free(&[dword(0, 0, USER_RECORDS), dword(7, 1, USER_RECORDS)], &own, 9));
        assert!(!free(&[dword(8, 0, USER_RECORDS)], &own, 9), "the program's own");
        assert!(!free(&[dword(9, 0, USER_RECORDS)], &own, 9), "past the root signature's block");
        assert!(!free(&[dword(1, 0, USER_RECORDS), dword(1, 1, USER_RECORDS)], &own, 9));
    }

    /// The block of root constants a bind makes (`State::bind`: zeros, then a
    /// word for each user-data dword of the pipeline bound, every bind).
    fn block(user_data: &[UserData], tables: [u32; 2]) -> [u32; 10] {
        let mut values = [0; 10];
        for u in user_data {
            values[u.index as usize] = match u.root {
                RootType::Other(USER_RECORDS) => offset_of(Some(tables[usize::from(u.slot)])),
                RootType::Table => 0x40 + u32::from(u.slot),
                _ => 0,
            };
        }
        values
    }

    fn sides() -> (Vec<UserData>, Vec<UserData>) {
        let own = vec![
            UserData { index: 8, slot: 0, root: RootType::Table, dword: 0 },
            UserData { index: 9, slot: 1, root: RootType::Table, dword: 0 },
        ];
        let twin = [&own[..], &[dword(0, 0, USER_RECORDS), dword(1, 1, USER_RECORDS)]].concat();
        (own, twin)
    }

    /// `Sent::constants` sends a block that differs in any dword from the
    /// list's: a table that changes makes one, though the list's word of it
    /// stays.
    #[test]
    fn the_table_changes_and_the_pipeline_stays() {
        let (_, twin) = sides();
        let (a, b) = (block(&twin, [10, 20]), block(&twin, [10, 21]));
        assert_ne!(a, b);
        assert_eq!((b[0], b[1]), (160, 336));
        assert_eq!(a[8..], b[8..]);
    }

    /// The original's block has zeros where the twin's has its dwords: each
    /// is sent anew when the binds go from one to the other, and the program
    /// that does not read them finds what it does today.
    #[test]
    fn the_pipeline_changes_and_the_table_stays() {
        let (own, twin) = sides();
        let (a, b) = (block(&own, [10, 20]), block(&twin, [10, 20]));
        assert_ne!(a, b);
        assert_eq!(a[..8], [0; 8]);
        assert_eq!(a[8..], b[8..]);
        assert_eq!(block(&twin, [10, 20]), b, "nothing is kept from the bind before");
    }

    #[test]
    fn a_table_outside_the_view_reads_its_first_bytes() {
        assert_eq!(offset_of(None), 0);
        assert_eq!(offset_of(Some(0x7ff_f000)), 0x7fff_0000);
        let before = OUTSIDE.load(Relaxed);
        assert_eq!(table_offset(0, 90, 0), 0);
        assert!(OUTSIDE.load(Relaxed) > before);
    }

    fn took(ms: f64, calls: f64, threads: f64) -> Took {
        Took { ms, calls, threads }
    }

    #[test]
    fn twins_are_compared_by_their_work_with_the_turns_around_them() {
        // Twice the frames, half the work a frame, a drift from 1 to 3: the mean is the twins' own.
        let x = compare((took(10.0, 10.0, 0.0), 10), took(40.0, 20.0, 0.0), (took(30.0, 10.0, 0.0), 10)).unwrap();
        assert!((x.base - 2.0).abs() < 1e-9 && x.more.abs() < 1e-9 && !x.by_thread);
        // By thread where every turn's are known.
        let x = compare((took(10.0, 1.0, 100.0), 10), took(22.0, 9.0, 200.0), (took(10.0, 5.0, 100.0), 10)).unwrap();
        assert!((x.base - 1.0).abs() < 1e-9 && (x.more - 0.1).abs() < 1e-9 && x.by_thread);
        assert!((x.each[0] - 1e5).abs() < 1e-3 && (x.each[1] - 1.1e5).abs() < 1e-3);
        assert!(compare((took(0.0, 0.0, 0.0), 10), took(1.0, 1.0, 0.0), (took(1.0, 1.0, 0.0), 10)).is_none());
    }

    #[test]
    fn the_controls_surplus_is_taken_off() {
        let run = vec![("a".to_owned(), false, 0), ("b".to_owned(), true, 0), ("late".to_owned(), false, 9)];
        let row = |turn, a, b| Row { turn, frames: 100, programs: vec![took(a, 100.0, 0.0), took(b, 100.0, 0.0), took(1.0, 1.0, 0.0)] };
        let mut told = Told::default();
        for k in 0..3 {
            told.add(&run, &row(2 * k, 100.0, 100.0), &row(2 * k + 1, 105.0, 102.0), &row(2 * k + 2, 100.0, 100.0));
        }
        assert_eq!(told.set, [0, 1]);
        assert!((told.net.mean - 0.03).abs() < 1e-9 && told.net.error() < 1e-9);
        // A turn with none of the control's work keeps the means; no work at all is not compared.
        let none = |turn, a| Row { turn, frames: 100, programs: vec![took(a, a, 0.0), took(0.0, 0.0, 0.0), took(0.0, 0.0, 0.0)] };
        assert!(told.add(&run, &none(6, 100.0), &none(7, 100.0), &none(8, 100.0)));
        assert_eq!(told.net.n, 4.0);
        assert!(!told.add(&run, &none(6, 0.0), &none(7, 0.0), &none(8, 0.0)));
        // Another program's twins, had by all three turns, begin them again.
        assert!(told.add(&run, &row(10, 1.0, 1.0), &row(11, 1.0, 1.0), &row(12, 1.0, 1.0)));
        assert_eq!((told.set.len(), told.net.n), (3, 1.0));
        assert!(Mean::default().error().is_infinite());
    }
}
