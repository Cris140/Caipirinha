//! What a context of the engine draws and dispatches, recorded into lists of ours (`docs/PC_RENDER.md`, "The recorder").
//!
//! One recorder for each context of the engine, used by the thread that has the context. At a draw it reads the state passes stored in the
//! context ([`super::engine`]), compares it with what its list has, and sets what differs. The engine's bits say only which of its tables
//! changed; everything else is read again each time, so nothing can be forgotten because a bit was missed.
//!
//! **Lists.** A list of ours is one of the things a list of the engine's has its queue do (its *token*: the engine goes on taking, closing and
//! publishing those; [`super::submit`]). Before the engine puts a wait or a write into its list, ours is ended ([`Recorder::end`]): what is
//! drawn then comes behind it, in the next one.
//!
//! **Tables.** A program's word for a table says where the words of its entries lie ([`super::views`]). A ready table of the engine's is a
//! run of persistent records, whose words are always there. One the engine would put together for the draw becomes a run of words of ours:
//! the slot of each persistent view, the short address of constants and raw bytes in the engine's arena, and a slot of the ring for the few
//! other views made for one draw.
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::apart::Apart;
use super::asked;
use super::behind::{Behind, Carry, Load};
use super::by_turns::ByTurns;
use super::ends::Ends;
use super::engine::{self, Engine, Pipe, Roots, at, block};
use super::fast::Map;
use super::kept::Kept;
use super::clock;
use super::crash;
use super::layouts::{Bound, Range, Tracker, done};
use super::listing;
use super::multidraw;
use super::pipelines::{Made, Rectangles};
use super::plan::{Plan, Run, Source, StagePlan, WordsAt};
use super::programs::{Program, Programs};
use super::rays::{self, Rays};
use super::records::Says;
use super::relay::{Closing, Held, List};
use super::resources::{self, Name, What};
use super::slow;
use super::space::{Space, Wants};
use super::targets::Targets;
use super::textures::{Shape, Tex, Textures};
use super::views::{BLOCK, BYTES, Blocks, Mapped, NULL, SYSTEM, TITLE, Views, WORDS, short_word};
use crate::d3d::err;
use crate::outside::outside;
use crate::title::get;

/// A piece of the tables' buffer a recorder writes words and constants to.
const PIECE: u64 = 64 << 10;
/// Zeros that stand for constants and raw bytes nobody bound.
const NOTHING: u64 = 1 << 20;
/// No slot, no place, no value.
const NONE: u32 = u32::MAX;
/// Bytes that are written down of what a program that is looked at reads.
const LOOKED: u64 = 4096;
/// Entries of a table whose layout does not say how many it has.
const UNSAID: u32 = 64;

/// Where the camera stands, for Ray Reconstruction ([`crate::outside::Outside::camera`]).
mod camera {
    /// The program whose constants have it (`CS_TemporalResolve2_Opaque`), and where: the root parameter of their table, and the entry. (An entry has
    /// 32 bytes.)
    pub(super) const PROGRAM: u64 = 0x7188_3e40_620a_567a;
    pub(super) const AT: (u8, u32) = (1, 19);
    /// So many of their words are read: the turn's rows from word 0 on, the projection's scales at 16 and 21, the turn's inverse from 32 on, the
    /// position at 48.
    pub(super) const WORDS: usize = 51;
}

/// Where the water ray prepass's surface and depth stand, for Ray Reconstruction ([`crate::outside::Outside::water`]).
mod water {
    /// The water ray prepass compute programs (without and with screen-space hits), matching `caipi-gpu`'s `keep_rr_water`.
    pub(super) const PROGRAMS: [u64; 2] = [0x0494_59e0_c78e_0d50, 0x1127_6d0c_8bbe_180a];
    /// Root parameter 1; surface at entry 9 (dword 72), depth at entry 3 (dword 24).
    pub(super) const ROOT: u8 = 1;
    pub(super) const SURFACE: u32 = 9;
    pub(super) const DEPTH: u32 = 3;
}

/// A list of ours that is being recorded.
pub(crate) struct Open {
    pub(crate) relay: Option<Held>,
    /// Another thread closes it ([`Self::is_closed`]).
    pub(crate) closing: Option<Closing>,
    pub(crate) list: ID3D12GraphicsCommandList7,
    /// Whatever the lists' keeper wants to know it by.
    pub(crate) number: usize,
    /// Its number in a frame that is written down ([`listing`]).
    pub(crate) name: u64,
    /// The kinds of its work, while the card's time is taken ([`clock`]).
    pub(crate) marks: Vec<u64>,
    /// What its markers stand for, while the runtime keeps its commands ([`crash`]).
    pub(crate) crumbs: Vec<String>,
    /// Fence-scoped resources (e.g. RT index slices and adaptive scratch benches) held until GPU completion.
    pub(crate) held: Vec<Arc<dyn Send + Sync>>,
}

impl Open {
    pub(crate) fn new(list: ID3D12GraphicsCommandList7, number: usize) -> Open {
        Open { relay: None, closing: None, list, number, name: 0, marks: Vec::new(), crumbs: Vec::new(), held: Vec::new() }
    }

    /// Waits until the list is closed, after it was ended. `false`: it could not be.
    pub(crate) fn is_closed(&mut self) -> bool {
        self.closing.take().is_none_or(Closing::wait)
    }

    /// What commands go to.
    pub(crate) fn commands(&self) -> List {
        List::new(&self.list, self.relay.as_ref())
    }
}

/// What the engine says of textures' states and of memory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Said {
    /// It wants a texture in a state for the first time in its segment (`written`: shaders write it).
    First { object: usize, range: [u16; 3], written: bool },
    /// A barrier: the layouts before and after, the texture, the part.
    Texture { layouts: [u32; 2], object: usize, sub: [u32; 6] },
    /// Buffers, or all memory: what was written must be seen.
    Memory,
}

/// What the engine says outside a draw or dispatch of ours, from inside functions of its own that a recorder calls or that call one: it is
/// written down here, and the recorder reads it before the next thing it records.
#[derive(Default)]
pub(crate) struct Inbox(Mutex<Vec<Said>>, AtomicBool);

impl Inbox {
    pub(crate) fn put(&self, said: impl IntoIterator<Item = Said>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).extend(said);
        self.1.store(true, Release);
    }
    #[inline]
    fn has(&self) -> bool {
        self.1.load(Relaxed)
    }
    fn take_into(&self, out: &mut Vec<Said>) {
        if self.1.swap(false, Acquire) {
            out.append(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }
}

/// The barriers that wait in the engine's block at `b`; they are taken out of it into `out`.
///
/// # Safety
/// `b` is a block of a context of the engine's, on the thread that records into it.
pub(crate) unsafe fn waiting_into(b: usize, out: &mut Vec<Said>) {
    // SAFETY: the caller's; groups and records as the engine wrote them ([`block`]).
    unsafe {
        let groups = get::<u32>(b + block::GROUP_COUNT);
        if groups == 0 {
            return;
        }
        for g in 0..groups as usize {
            let group = b + block::GROUPS + 16 * g;
            let (kind, count, records) = (get::<u32>(group), get::<u32>(group + 4), get::<usize>(group + 8));
            if asked::on() {
                asked::said(kind, count, records);
            }
            if kind != 1 {
                out.push(Said::Memory);
                continue;
            }
            out.reserve(count as usize);
            for i in 0..count as usize {
                let record = records + 64 * i;
                out.push(Said::Texture { layouts: get(record + 16), object: get(record + 24), sub: get(record + 32) });
            }
        }
        ((b + block::GROUP_COUNT) as *mut [u64; 2]).write([0; 2]);
        ((b + block::GROUP_ROOM) as *mut u64).write(0);
    }
}

/// The barriers that wait in the engine's block at `b`; they are taken out of it.
///
/// # Safety
/// `b` is a block of a context of the engine's, on the thread that records into it.
pub(crate) unsafe fn waiting(b: usize) -> Vec<Said> {
    let mut said = Vec::new();
    // SAFETY: the caller's.
    unsafe { waiting_into(b, &mut said) };
    said
}

/// Who keeps our lists and runs them in the engine's order ([`super::submit`]).
pub(crate) trait Lists: Send + Sync {
    /// `compute`: for the context of a compute queue.
    fn open(&self, compute: bool) -> Result<Open, String>;
    /// The list is closed and runs in front of the engine's list `token`.
    fn send(&self, open: Open, token: usize);
    /// Nothing in it is worth running.
    fn waste(&self, open: Open);
    /// Runs `f` when there is no list that was begun and that the card is not through with; none is begun meanwhile. An error: it did not come to
    /// that soon; so many were not sent yet, and so many the card had.
    fn still(&self, f: &mut dyn FnMut()) -> Result<(), [usize; 2]>;
    /// Whether the card is through with every list that was begun before `when`, and none of those is still being recorded.
    fn through(&self, when: Instant) -> bool;
    /// Who carries rows for the title's processor behind the frame, if anybody does.
    fn behind(&self) -> Option<&Behind> {
        None
    }
    /// They go when the lists are through that were sent so far, and those that go out with the engine's list `token`.
    fn after(&self, _: Carry, _: usize) {}
}

/// Everything recorders share.
pub(crate) struct Renderer {
    pub(crate) device: ID3D12Device,
    pub(crate) engine: Engine,
    pub(crate) space: Arc<Space>,
    pub(crate) textures: Arc<Textures>,
    pub(crate) views: Arc<Views>,
    /// Pieces of the tables' buffer behind the persistent words.
    pieces: Blocks,
    pub(crate) programs: Programs,
    pub(crate) lists: Arc<dyn Lists>,
    pub(crate) ends: Ends,
    uploads: Uploads,
    queries: Queries,
    /// Indirect arguments: draws, indexed draws, dispatches, mesh draws.
    signatures: [ID3D12CommandSignature; 4],
    nothing: Mapped,
    pub(crate) kept: Kept,
    pub(crate) rays: Rays,
    pub(crate) counts: Counts,
    /// Entries of ready tables the engine has written (cache-line separated across threads).
    pub(crate) ready_written: Apart,
    whys: Mutex<HashMap<String, u64>>,
    /// Whether arguments that come from what the last ones came from are left as they are ([`Last`]): `CAIPI_PC_SAME`.
    same: ByTurns,
    /// Whether barriers wait for what was done and nothing else ([`super::layouts::done`]): `CAIPI_PC_WAITS=1`.
    waits: ByTurns,
}

/// Makes the numbers since the start ([`Counts`], for all recorders) and those a recorder has counted since it gave its own in ([`Tally`]). A line
/// of the processor's cache that several threads write costs each of them more than the work that is counted there.
macro_rules! counts {
    ($($(#[$doc:meta])* $name:ident,)*) => {
        /// Since the start.
        #[derive(Default)]
        pub(crate) struct Counts {
            $($(#[$doc])* pub(crate) $name: AtomicU64,)*
        }

        #[derive(Default)]
        pub(crate) struct Tally {
            $($name: u64,)*
        }

        impl Counts {
            fn take(&self, tally: &mut Tally) {
                let t = std::mem::take(tally);
                $(if t.$name != 0 {
                    self.$name.fetch_add(t.$name, Relaxed);
                })*
            }
        }
    };
}

counts! {
    /// Calls with barriers, the layouts they change, and of those what a list began with and what copies did.
    barriers,
    changes,
    entered,
    handed,
    draws,
    dispatches,
    indirect,
    clears,
    /// Those of a depth or stencil through a view that only tests it: nothing is cleared.
    kept,
    copies,
    lists,
    wasted,
    /// Left out: no target or no program (those the engine has not made a pipeline for yet: it leaves them out too), a quad mask that
    /// leaves nothing.
    left_out,
    not_made,
    masked,
    /// Tables put together for a draw, their words, and ready ones that needed words of their own.
    tables,
    table_words,
    ready_copied,
    /// Tables the engine has made itself, bound anew.
    ready,
    runs,
    runs_kept,
    /// Those that lie in a row already, and those another draw of the frame had copied.
    runs_in_place,
    runs_again,
    /// Constants copied for a list, and their bytes.
    beside,
    beside_bytes,
    /// Draws and dispatches with the program of the one before them in the list, and those of them with all its tables too ([`Last`]).
    same,
    all_same,
}

impl Renderer {
    #[expect(clippy::too_many_arguments, reason = "the parts it is made of")]
    pub(crate) fn new(
        device: &ID3D12Device,
        engine: Engine,
        space: Arc<Space>,
        textures: Arc<Textures>,
        views: Arc<Views>,
        programs: Programs,
        lists: Arc<dyn Lists>,
    ) -> Result<Renderer, String> {
        let signature = |kind, stride| {
            let argument = D3D12_INDIRECT_ARGUMENT_DESC { Type: kind, ..Default::default() };
            let desc = D3D12_COMMAND_SIGNATURE_DESC { ByteStride: stride, NumArgumentDescs: 1, pArgumentDescs: &argument, NodeMask: 0 };
            let mut s: Option<ID3D12CommandSignature> = None;
            // SAFETY: the description lives for the call.
            unsafe { device.CreateCommandSignature(&desc, None, &mut s) }.map_err(err("an indirect signature"))?;
            s.ok_or_else(|| "no indirect signature".to_owned())
        };
        let of = Arc::downgrade(&views);
        textures.on_birth(Box::new(move |object| {
            if let Some(views) = of.upgrade() {
                views.born(object);
            }
        }));
        let of = Arc::downgrade(&space);
        textures.on_leaving(Box::new(move |address, len| {
            if let Some(space) = of.upgrade() {
                space.no_longer(address, len);
            }
        }));
        let (of, all) = (Arc::downgrade(&views), lists.clone());
        textures.on_want_of_room(Box::new(move |these| {
            all.still(&mut || {
                if let Some(views) = of.upgrade() {
                    views.let_go_of(these);
                }
            })
        }));
        Ok(Renderer {
            signatures: [
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW, 16)?,
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED, 20)?,
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, 12)?,
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH, 12)?,
            ],
            pieces: Blocks::new((views.tables.bytes - WORDS) / PIECE),
            nothing: Mapped::new(device, NOTHING)?,
            kept: Kept::new(space.clone()),
            rays: Rays::new(device, space.mapper())?,
            uploads: Uploads::new(device),
            queries: Queries::default(),
            device: device.clone(),
            engine,
            space,
            textures,
            views,
            programs,
            lists,
            ends: Ends::default(),
            counts: Counts::default(),
            ready_written: Apart::default(),
            whys: Mutex::default(),
            same: ByTurns::of("CAIPI_PC_SAME"),
            waits: ByTurns::says(Some(std::env::var("CAIPI_PC_WAITS").as_deref().unwrap_or("1"))),
        })
    }

    /// The texture of an object, if something was done with it so far or is now (`written`: shaders are to write it).
    pub(crate) fn texture(&self, object: usize, written: bool) -> Option<Arc<Tex>> {
        let there = self.textures.get(object);
        if there.is_some() || !written {
            return there;
        }
        match resources::what(object) {
            Some(What::Texture { desc, .. }) if Shape::of(&desc).drawn() => self.textures.of(object, &desc),
            _ => None,
        }
    }

    /// The texture of the API object `object` is one the card writes: what is in it is in ours, and not in the title's memory.
    pub(crate) fn draws(&self, object: usize) -> bool {
        let drawn = || matches!(resources::what(object), Some(What::Texture { desc, .. }) if Shape::of(&desc).drawn());
        match self.textures.get(object) {
            Some(t) => !t.depth() && t.title.samples == 1,
            None => drawn(),
        }
    }

    /// Counts why something was not drawn, or not as the engine wants it.
    pub(crate) fn why(&self, why: &str) {
        let mut n = self.whys.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = n.get_mut(why) {
            *c += 1;
        } else if n.len() < 200 {
            tracing::warn!(why, "PC renderer: something is not drawn as the engine wants it (counted from here on)");
            n.insert(why.to_owned(), 1);
        }
    }

    /// The same, and says the first few whole.
    pub(crate) fn why_of(&self, why: &str, what: impl FnOnce() -> String) {
        let first = self.whys.lock().unwrap_or_else(|e| e.into_inner()).get(why).is_none_or(|n| *n < 6);
        if first {
            tracing::info!(what = what(), why, "PC renderer: for example");
        }
        self.why(why);
    }

    /// The bytes at a title address as the card has them now, for people: 16 a line, as words and as numbers.
    fn bytes_at(&self, address: u64, len: u64) -> String {
        let len = len.min(LOOKED) & !3;
        let mut words = vec![0u32; (len / 4) as usize];
        // SAFETY: the room is that large. (Somebody may write the bytes meanwhile: they are for people to look at.)
        if !unsafe { self.space.read(address, words.as_mut_ptr().cast(), len) } {
            return "  no memory\n".into();
        }
        let mut text = String::new();
        for (i, row) in words.chunks(4).enumerate() {
            let hex: Vec<String> = row.iter().map(|w| format!("{w:08x}")).collect();
            let numbers: Vec<String> = row.iter().map(|&w| format!("{:.6e}", f32::from_bits(w))).collect();
            text.push_str(&format!("  {:4x}: {} | {}\n", 16 * i, hex.join(" "), numbers.join(" ")));
        }
        text
    }

    /// What a view's record says, for people.
    ///
    /// # Safety
    /// A record of the engine's, or 0.
    pub(crate) unsafe fn of_record(&self, record: u64) -> String {
        if record == 0 {
            return "-".into();
        }
        let of = |resource: Name| match resource.what() {
            Some(What::Buffer { address, bytes }) => format!("buffer {:#x}+{bytes:#x}", self.space.title_address(address)),
            Some(What::Texture { desc, .. }) => match self.textures.get(resource.object) {
                Some(t) => format!("tex{}", t.id),
                None => format!("file({}x{} format {})", desc[4], desc[6], desc[8]),
            },
            None => format!("nobody's {:#x}", resource.object),
        };
        // SAFETY: the caller's.
        unsafe {
            match self.views.read(record) {
                Some(Says::Constant { address, size }) => format!("{:#x}+{size:#x}", self.space.title_address(address)),
                Some(Says::Shader { resource, desc } | Says::Unordered { resource, desc }) => {
                    let words = desc.filter(|d| d[1] == 1 || self.textures.get(resource.object).is_none());
                    of(resource) + &words.map_or(String::new(), |d| format!("{d:x?}").replace(", ", ","))
                }
                Some(Says::Placed { resource, desc, .. }) => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    let ours = || {
                        let object = self.textures.target_at(address).or_else(|| self.textures.copied_at(address))?;
                        self.textures.get(object).map(|t| format!("tex{}", t.id))
                    };
                    match ours().filter(|_| resource[0] != D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32) {
                        Some(tex) => format!("{tex}@{address:#x}[{:x},{:x}]", desc[0], desc[1]),
                        None => format!("placed({}x{},f{},{address:#x})", resource[4], resource[6], desc[0]),
                    }
                }
                None => format!("nothing{:x?}", get::<[u32; 8]>(record as usize)).replace(", ", ","),
            }
        }
    }

    /// The engine ended a frame. What is given back by the number of frames goes on if it counts ([`super::ends`]).
    pub(crate) fn frame(&self) {
        super::card::look();
        if !self.ends.frame(Instant::now(), |when| self.lists.through(when)) {
            return;
        }
        self.pieces.frame();
        self.kept.frame();
        self.uploads.frame();
        self.space.frame();
        self.textures.frame();
        self.views.frame();
        self.rays.frame();
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let mut whys: Vec<(String, u64)> = self.whys.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(k, v)| (k.clone(), *v)).collect();
        whys.sort_by_key(|(_, c)| std::cmp::Reverse(*c));
        whys.truncate(16);
        format!(
            "recorded: {} draws, {} dispatches ({} of both with arguments of the card's), {} clears ({} of a depth that is only tested: kept), {} copies in {} lists ({} with nothing in them); left out {} ({} of them because the engine has no pipeline for them yet) and {} by \
             their quad mask; {} tables of {} words, {} ready ones ({} copied); {} runs of views copied, {} kept, {} in place, {} copied before in the frame; {} entries of ready tables written; {} constants copied for a list ({} KiB); pieces: at most {} a frame, {} too \
             many; {whys:?}",
            n(&c.draws),
            n(&c.dispatches),
            n(&c.indirect),
            n(&c.clears),
            n(&c.kept),
            n(&c.copies),
            n(&c.lists),
            n(&c.wasted),
            n(&c.left_out),
            n(&c.not_made),
            n(&c.masked),
            n(&c.tables),
            n(&c.table_words),
            n(&c.ready),
            n(&c.ready_copied),
            n(&c.runs),
            n(&c.runs_kept),
            n(&c.runs_in_place),
            n(&c.runs_again),
            self.ready_written.load(Relaxed),
            n(&c.beside),
            n(&c.beside_bytes) >> 10,
            n(&self.pieces.most),
            n(&self.pieces.over),
        ) + &format!(
            "; {} barriers with {} changes of layouts ({} at the beginning of a list, {} by a copy; they wait only for what was done: {})",
            n(&c.barriers),
            n(&c.changes),
            n(&c.entered),
            n(&c.handed),
            self.waits.next()
        ) + &format!(
            "; {} draws and dispatches with the program of the one before, {} of them with its tables (what stays as it was is left alone: {})",
            n(&c.same),
            n(&c.all_same),
            self.same.next()
        )
    }
}

/// What a draw draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Work {
    Vertices { count: u32, instances: u32, first: u32 },
    Indices { count: u32, instances: u32, first: u32, base: i32 },
    Groups { count: u32 },
    /// Arguments the card reads at a title address: of [`Work::Vertices`], [`Work::Indices`] or [`Work::Groups`] (0, 1, 3).
    Indirect { kind: usize, address: u64 },
}

/// Where a table's entry leads.
#[derive(Clone, Copy, Debug)]
struct Cell {
    /// The engine's record (0: nobody bound anything and the layout does not say what stands for it).
    record: u64,
    /// Its slot in our heap, or [`NONE`]: a view made for one draw that none was made for yet.
    slot: u32,
    /// The word with its short address, 0 where it has none (persistent records: ask their slot).
    short: u32,
    /// The card's address of its bytes (0: no bytes).
    va: u64,
    /// Whether `slot`, `short` and `va` are found out.
    known: bool,
}

const EMPTY: Cell = Cell { record: 0, slot: NULL, short: 0, va: 0, known: true };

/// One of the engine's tables as it is bound now.
#[derive(Default)]
struct Table {
    /// What it was made from: the layout and the ready table's address.
    layout: usize,
    ready: u64,
    dirty: bool,
    /// The slot of the first record of a ready table; [`NONE`]: the cells say what is in it.
    run: u32,
    cells: Vec<Cell>,
    /// A number no other content has (0: there is no table).
    stamp: u64,
    /// Words written for it: whether with raw views' shifts, for whose special entries (a plan's address; 0: nobody's), and where.
    words: Vec<(bool, usize, u64)>,
}

/// The programs one pipeline has at most.
const STAGES: usize = 8;

/// What the arguments in a list were made of. Those of the next draw or dispatch that come from the same are the same, and most have the program and
/// some of the tables of the one before them: what stands in a table that is still bound was looked up for that one.
#[derive(Clone, Copy, Default)]
struct Last {
    /// The plan's address (0: there was none).
    plan: usize,
    roots: Roots,
    /// The tables' ([`Table::stamp`]).
    stamps: [u64; 4],
}

impl Last {
    /// The title's root parameters whose tables are others now, a bit for each; all bits: anything may be another.
    fn changed(&self, now: &Last) -> u64 {
        if self.plan != now.plan || self.roots != now.roots {
            return u64::MAX;
        }
        let mut changed = 0;
        for (i, &(layout, slot)) in now.roots.tables.iter().enumerate() {
            if layout != 0 && self.stamps[i] != now.stamps[i] {
                changed |= if slot < 64 { 1 << slot } else { u64::MAX };
            }
        }
        changed
    }
}

/// Whether the table at a root parameter of the title's is among those ([`Last::changed`]).
#[inline]
fn among(changed: u64, slot: u8) -> bool {
    changed >> (slot & 63) & 1 != 0
}

/// The bits of [`Source::RawShifts`] a raw view has.
#[inline]
fn shift_bits(index: u8) -> u32 {
    if index < 16 { 3 << (2 * index) } else { 0 }
}

/// What one kind of root arguments is set to in the list.
struct Set {
    last: Last,
    /// The shifts each program of the plan was given ([`Source::RawShifts`]).
    shifts: [u32; STAGES],
    signature: usize,
    system: bool,
    values: [u64; 64],
    /// The root constants: at which parameter and how many ([`NONE`]: none yet), and the words. (A stage has one block of them, and there are two at most.)
    blocks: [(u32, u32); 2],
    words: [[u32; 64]; 2],
}

impl Default for Set {
    fn default() -> Self {
        Set { last: Last::default(), shifts: [0; STAGES], signature: 0, system: false, values: [u64::MAX; 64], blocks: [(NONE, 0); 2], words: [[0; 64]; 2] }
    }
}

impl Set {
    /// Another root signature is set: nothing of its arguments is.
    fn anew(&mut self, signature: usize) {
        self.last = Last::default();
        (self.signature, self.system, self.blocks) = (signature, false, [(NONE, 0); 2]);
        self.values.fill(u64::MAX);
    }

    /// The words the constants at a parameter are.
    fn words_at(&self, param: u32) -> Option<[u32; 64]> {
        self.blocks.iter().position(|b| b.0 == param).map(|n| self.words[n])
    }

    /// The constants at a parameter are to be these. Whether they are already.
    fn has(&mut self, param: u32, words: &[u32]) -> bool {
        let Some(n) = self.blocks.iter().position(|b| b.0 == param).or_else(|| self.blocks.iter().position(|b| b.0 == NONE)) else { return false };
        let kept = &mut self.words[n][..words.len()];
        if self.blocks[n] == (param, words.len() as u32) && *kept == *words {
            return true;
        }
        self.blocks[n] = (param, words.len() as u32);
        kept.copy_from_slice(words);
        false
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Constants,
    Shader,
    Unordered,
    Views,
}

/// Cap on per-`Recorder` cached `Program` handles.
const MAX_PROGRAM_CACHE: usize = 4096;

/// The fixed state the list has.
#[derive(Default, PartialEq, Clone, Copy)]
struct Fixed {
    viewport: Option<[u32; 6]>,
    scissor: Option<[i32; 4]>,
    raw_scissor: Option<[i32; 4]>,
    blend: Option<[u32; 4]>,
    stencil: Option<u32>,
    bounds: Option<[u32; 2]>,
    topology: Option<i32>,
    index: Option<(u64, u32, bool)>,
    index_raw: Option<(u64, u32, u32)>,
    vrs: (u32, usize),
}

/// Zero-allocation per-frame cache of copied descriptor runs (reuses its flat arena across frames).
#[derive(Default)]
struct CopyCache {
    arena: Vec<u32>,
    /// `(hash, len) -> (offset_in_arena, first_ring_slot)`
    map: Map<(u64, u32), (u32, u32)>,
}

impl CopyCache {
    #[inline]
    fn hash(from: &[u32]) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &v in from {
            h ^= u64::from(v);
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
        h
    }

    #[inline]
    fn get(&self, from: &[u32]) -> Option<u32> {
        let h = Self::hash(from);
        let &(off, first) = self.map.get(&(h, from.len() as u32))?;
        let slice = self.arena.get(off as usize..off as usize + from.len())?;
        (slice == from).then_some(first)
    }

    #[inline]
    fn insert(&mut self, from: &[u32], first: u32) {
        let h = Self::hash(from);
        let off = self.arena.len() as u32;
        self.arena.extend_from_slice(from);
        self.map.insert((h, from.len() as u32), (off, first));
    }

    fn clear(&mut self) {
        self.arena.clear();
        self.map.clear();
    }
}

/// See the module.
pub(crate) struct Recorder {
    r: Arc<Renderer>,
    ctx: usize,
    /// The engine's block of the context's queue.
    block: usize,
    compute_queue: bool,
    /// What goes to the title's processor behind the list that is open.
    pub(super) carry: Option<Carry>,
    open: Option<Open>,
    /// The engine's list that has ours run.
    token: usize,
    /// Our list's number and the calls written down of it ([`listing`]).
    number: u64,
    calls: u32,
    inbox: Arc<Inbox>,
    /// The last list of ours another thread closes.
    behind: Option<Closing>,
    /// Something was recorded that is worth running.
    worked: bool,
    pub(crate) tracker: Tracker,
    tally: Tally,
    /// Graphics, compute.
    sets: [Set; 2],
    /// Whether arguments that come from what the last ones came from are left as they are in this list ([`Renderer::same`]).
    same: bool,
    tables: [[Table; 4]; 2],
    stamps: u64,
    /// Cached `get::<u64>(r.engine.views)` base address (refreshed in `begin()`).
    views_first: u64,
    /// Room for the words of a table ([`Self::words`]) and barrier scratch ([`Self::barriers`]).
    scratch: Vec<u32>,
    said_buf: Vec<Said>,
    fixed: Fixed,
    vertices: Vec<D3D12_VERTEX_BUFFER_VIEW>,
    /// Raw `(title_addr, place, elements, stride)` cache for `vertex_buffers()` fast-skip.
    vb_raw: [(u64, u64, u32, u32); 16],
    vb_raw_count: usize,
    state: usize,
    targets: Targets,
    /// The targets bound in the list are the context's (views and depth's sampled byte).
    targets_of: Option<([usize; 9], u32)>,
    bound: Vec<Bound>,
    /// The engine's pipeline record of the last draw, and the program of the API object in use.
    object: usize,
    program: Option<(usize, Arc<Program>)>,
    /// Per-recorder lock-free cache of `object -> (words_ptr, Arc<Program>)`, bypassing
    /// `Programs::by_object`'s global `RwLock` and `Arc<[u8]>` clones on cache hits.
    program_cache: Map<usize, (usize, Arc<Program>)>,
    /// Runs of views put together in this list, with their raw views' shifts: by run and the tables' stamps.
    runs: Map<(usize, [u64; 4]), (u32, u32)>,
    /// The runs of views copied in a frame, by the slots they were copied from: most draws with other tables show the same ones.
    copies: CopyCache,
    /// Per-recorder cache of RT structure lookups, invalidated whenever `r.rays.generation()` advances.
    rays_gen: u64,
    rays_cache: Map<u64, Option<Option<u64>>>,
    /// How often textures went from under the views so far ([`Views::let_go_of`]): copies from before that may show one.
    went: u64,
    /// The frame in which the piece and the block of the ring were taken.
    frame: u64,
    /// Constants copied for this list, by the title's address and size: their places in the tables' buffer.
    beside: Map<(u64, u32), (u64, u64)>,
    /// Queries that have begun in this list.
    asking: Vec<Asking>,
    /// Our piece of the tables' buffer and our block of the ring, and what is used of them.
    piece: (u64, u64),
    ring: (u64, u32),
    /// What builds of structures work in.
    bench: Option<rays::Bench>,
    /// Parked bench slot registered with `Rays` for adaptive frame-end scratch trimming.
    parked: Option<rays::BenchSlot>,
    /// Buffered consecutive graphics draws to merge into one `ExecuteIndirect` call.
    batch: multidraw::Batch,
    /// When true, `arguments()` updates `self.sets[0]` in RAM without emitting `SetGraphicsRoot*` on `list`.
    batch_suppress: bool,
    /// Per-recorder raw shadow chain state (`CAIPI_RAW_SHADOWS`).
    raw_chains: super::raw_shadows::Chains,
}

/// Reads a `T` of the context.
macro_rules! ctx {
    ($s:expr, $at:expr) => {
        peek($s.ctx + $at)
    };
    ($s:expr, $at:expr, $t:ty) => {
        peek::<$t>($s.ctx + $at)
    };
}

/// See [`ctx`].
#[inline(always)]
fn peek<T: Copy>(place: usize) -> T {
    // SAFETY: a place in the context, whose thread we are on (every caller's promise).
    unsafe { get(place) }
}

#[path = "transfer.rs"]
mod transfer;
use transfer::{Asking, Queries, Uploads};
#[path = "structures.rs"]
mod structures;

impl Recorder {
    /// `compute_queue`: the context records for a compute queue.
    pub(crate) fn new(r: Arc<Renderer>, ctx: usize, compute_queue: bool, inbox: Arc<Inbox>) -> Result<Recorder, String> {
        let mut tracker = Tracker::default();
        tracker.compute = compute_queue;
        Ok(Recorder {
            targets: Targets::new(&r.device)?,
            r,
            ctx,
            block: ctx + if compute_queue { engine::COMPUTE_BLOCK } else { engine::GRAPHICS_BLOCK },
            compute_queue,
            carry: None,
            open: None,
            token: 0,
            number: 0,
            calls: 0,
            inbox,
            behind: None,
            worked: false,
            tracker,
            tally: Tally::default(),
            sets: Default::default(),
            same: true,
            tables: Default::default(),
            stamps: 0,
            views_first: 0,
            scratch: Vec::new(),
            said_buf: Vec::new(),
            fixed: Fixed::default(),
            vertices: Vec::new(),
            vb_raw: [(0, 0, 0, 0); 16],
            vb_raw_count: usize::MAX,
            state: 0,
            targets_of: None,
            bound: Vec::new(),
            object: 0,
            program: None,
            program_cache: Map::default(),
            runs: Map::default(),
            copies: CopyCache::default(),
            rays_gen: 0,
            rays_cache: Map::default(),
            went: 0,
            frame: 0,
            beside: Map::default(),
            asking: Vec::new(),
            piece: (0, PIECE),
            ring: (0, BLOCK),
            bench: None,
            parked: None,
            batch: multidraw::Batch::default(),
            batch_suppress: false,
            raw_chains: super::raw_shadows::Chains::default(),
        })
    }

    pub(crate) fn renderer(&self) -> Arc<Renderer> {
        self.r.clone()
    }

    /// The same for the time of a call, without another count of it: all threads that record would change that count, in one line of the
    /// processor's cache, dozens of times a draw.
    #[inline(always)]
    pub(super) fn shared<'a>(&self) -> &'a Renderer {
        // SAFETY: `self.r` is there until the recorder is gone and never becomes another; nobody keeps this longer than the call it is asked in.
        unsafe { &*Arc::as_ptr(&self.r) }
    }

    /// The work recorded from here on is of this kind ([`clock`], [`crash`]).
    #[inline]
    pub(super) fn mark(&mut self, kind: u64, name: impl Fn() -> String) {
        self.crumb(&name);
        if let Some(clock) = clock::running()
            && let Some(open) = &mut self.open
        {
            clock.mark(open, kind, name);
        }
    }

    /// Says of what comes next what it is, for when the card stops at it ([`crash`]).
    #[inline]
    pub(super) fn crumb(&mut self, name: impl Fn() -> String) {
        if crash::on()
            && let Some(open) = &mut self.open
        {
            crash::mark(open, name());
        }
    }

    /// Gives in what was counted here.
    pub(super) fn tell(&mut self) {
        let c = std::mem::take(&mut self.tracker.counts);
        self.tally.barriers += c.emitted;
        self.tally.changes += c.textures;
        self.tally.entered += c.entered;
        self.tally.handed += c.handed;
        self.r.counts.take(&mut self.tally);
    }

    fn put<T>(&self, at: usize, value: T) {
        // SAFETY: a place in the context, whose thread we are on (every caller's promise).
        unsafe { ((self.ctx + at) as *mut T).write(value) }
    }

    /// Where the arguments of an indirect draw or dispatch lie: `offset` bytes into a buffer of the engine's.
    ///
    /// # Safety
    /// `buffer` is a buffer object of the engine's, alive for the call.
    pub(crate) unsafe fn arguments_in(&self, buffer: usize, offset: u32) -> u64 {
        // SAFETY: the caller's.
        unsafe { (self.r.engine.address_of)(buffer) + transfer::within(buffer) + u64::from(offset) }
    }

    /// The list, as long as one is open.
    fn list(&self) -> List {
        self.open.as_ref().expect("a list is open").commands()
    }

    /// Opens a list of ours: the next thing the engine's list has its queue do ([`super::submit::Order`]). `false`: there is none to be had.
    ///
    /// # Safety
    /// This and every other `unsafe` function here: the recorder's context is one of the engine's, and this is the thread that records
    /// into it.
    pub(crate) unsafe fn begin(&mut self) -> bool {
        let r = self.shared();
        let list = self.block + block::LIST;
        let take = if self.compute_queue { r.engine.take_async } else { r.engine.take };
        // SAFETY: the caller's; the engine's own functions for a block of a context of its.
        unsafe {
            let token = get::<usize>(list);
            if self.open.is_some() {
                if token == self.token {
                    return true;
                }
                // (The engine closed its list without telling us: a way out we do not know.)
                r.why("a list of the engine's went before ours was ended");
                self.end();
            }
            if get::<usize>(list) == 0 {
                take(self.block);
            }
            self.token = get::<usize>(list);
        }
        if self.token == 0 {
            r.why("no list of the engine's to run ours in front of");
            return false;
        }
        match r.lists.open(self.compute_queue) {
            Ok(mut open) => {
                self.number = listing::number();
                open.name = self.number;
                // SAFETY: a fresh list of ours; heaps that live as long as we do.
                open.relay = Held::of_job();
                unsafe { open.commands().SetDescriptorHeaps(&r.views.heaps()) };
                self.open = Some(open);
            }
            Err(why) => {
                r.why(&why);
                return false;
            }
        }
        self.worked = false;
        self.calls = 0;
        self.batch.clear();
        self.batch_suppress = false;
        self.sets = Default::default();
        self.same = r.same.on();
        self.fixed = Fixed::default();
        self.vertices.clear();
        self.vb_raw_count = usize::MAX;
        self.state = 0;
        self.targets_of = None;
        self.runs.clear();
        self.beside.clear();
        if self.program_cache.len() > MAX_PROGRAM_CACHE {
            self.program_cache.clear();
        }
        // What is left of a piece or a block goes with its frame: some frames on it is another recorder's. (Each of the engine's: a copy shows what a
        // view was then.)
        let frame = r.ends.all();
        if self.frame != frame {
            (self.frame, self.piece.1, self.ring.1) = (frame, PIECE, BLOCK);
            self.copies.clear();
        }
        if std::mem::replace(&mut self.went, r.views.went()) != self.went {
            self.copies.clear();
        }
        self.tables.iter_mut().flatten().for_each(|t| t.dirty = true);
        // SAFETY: variable of the engine's.
        self.views_first = unsafe { get::<u64>(r.engine.views) };
        self.tracker.narrow = r.waits.on();
        self.tracker.enter();
        true
    }

    /// Emits any buffered graphics multidraw batch into the currently open list.
    /// Singletons emit a plain direct draw call; batches of 2+ draws emit one `ExecuteIndirect`.
    #[inline]
    pub(crate) fn flush_batch(&mut self) {
        if !self.batch.active() {
            return;
        }
        self.flush_batch_cold();
    }

    fn flush_batch_cold(&mut self) {
        let count = self.batch.count;
        let kind = self.batch.kind;
        let first = self.batch.first_args;
        let sig = self.batch.sig.take();
        self.batch.count = 0;
        self.batch.made = 0;

        if self.open.is_none() {
            self.batch.bytes.clear();
            return;
        }

        if count == 1 {
            let list = self.list();
            // Draw #1 already bound its root arguments directly on `list`.
            // SAFETY: open direct graphics list with matching PSO, targets, fixed state, and root args.
            unsafe {
                match kind {
                    multidraw::DrawKind::Vertices => list.DrawInstanced(first[0], first[1], first[2], 0),
                    multidraw::DrawKind::Indices => list.DrawIndexedInstanced(first[0], first[1], first[2], first[3] as i32, 0),
                    multidraw::DrawKind::Groups => list.DispatchMesh(first[0], 1, 1),
                }
            }
            self.batch.bytes.clear();
            multidraw::note_batch(1);
            return;
        }

        let Some(sig) = sig else {
            self.batch.bytes.clear();
            return;
        };
        let len = self.batch.bytes.len() as u64;
        let (at, to) = self.room(len, 16);
        let r = self.shared();
        let list = self.list();
        // SAFETY: `room` returned `len` bytes inside `r.views.tables`; `sig.cmd_sig` matches the bound root signature.
        unsafe {
            std::ptr::copy_nonoverlapping(self.batch.bytes.as_ptr(), to.cast::<u8>(), self.batch.bytes.len());
            list.ExecuteIndirectMany(&sig.cmd_sig, count, &r.views.tables.resource, at);
        }
        self.batch.bytes.clear();

        // Per D3D12 spec, root parameters mutated by `ExecuteIndirect` become undefined on `list`.
        for &entry in &sig.entries {
            match entry {
                multidraw::Entry::View { param, .. } => {
                    self.sets[0].values[param as usize] = u64::MAX;
                }
                multidraw::Entry::Constants { param, .. } => {
                    for b in &mut self.sets[0].blocks {
                        if b.0 == param {
                            *b = (NONE, 0);
                        }
                    }
                }
            }
        }
        self.sets[0].last = Last::default();
        multidraw::note_batch(count);
    }

    /// Our list ends here, if one is open: it runs in front of the engine's list it was begun for.
    pub(crate) fn end(&mut self) {
        self.flush_batch();
        let Some(mut open) = self.open.take() else { return };
        let r = self.shared();
        let list = open.commands();
        self.end_queries(&list);
        let read = self.tracker.leave();
        r.views.settle();
        if self.worked {
            if let Some(clock) = clock::running() {
                clock.mark(&mut open, clock::HOME, || "back to the layouts between lists".into());
            }
            self.tracker.emit(&list);
            if self.compute_queue {
                // (The frame's end is on the other queue, which this one need not have come to by then.)
                read.iter().for_each(|t| self.put_in_place(&list, t));
            } else {
                r.textures.wrote(read);
            }
            if listing::on() {
                // SAFETY: the list's end; everything went home.
                list.drained(|l| unsafe { listing::left(self.number, l, &r.device, self.tracker.seen()) });
            }
            if let Some(clock) = clock::running() {
                clock.close(&mut open);
            }
            match list.close() {
                Ok(None) => {}
                Ok(Some(closing)) => {
                    open.closing = Some(closing);
                    self.behind = Some(closing.after(self.behind));
                }
                Err(e) => {
                    r.why(&format!("a list that does not close: {e}"));
                    r.lists.waste(open);
                    return;
                }
            }
            open.relay = None;
            self.tally.lists += 1;
            crash::sent(&mut open);
            r.lists.send(open, self.token);
            if let Some(carry) = self.carry.take() {
                r.lists.after(carry, self.token);
            }
        } else {
            self.tracker.forget();
            self.tally.wasted += 1;
            open.closing = list.close().unwrap_or(None);
            open.relay = None;
            open.is_closed();
            r.lists.waste(open);
        }
        self.tell();
    }

    /// Records something of our own in a list by itself, with textures of ours at home for it. `false`: there is no list to be had.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn aside(&mut self, textures: &[Arc<Tex>], f: impl FnOnce(&ID3D12GraphicsCommandList7)) -> bool {
        self.end();
        // SAFETY: the caller's.
        if !unsafe { self.begin() } {
            return false;
        }
        textures.iter().for_each(|t| self.tracker.visit(t, Range::whole(t)));
        self.mark(clock::ASIDE, || "lists of our own".into());
        let list = self.list();
        // SAFETY: open direct list; reset VRS to 1x1 before external passes (upscalers, HDR, RR).
        unsafe { super::vrs::reset(&list, &mut self.fixed.vrs) };
        self.tracker.emit(&list);
        list.drained(f);
        textures.iter().for_each(|t| self.tracker.after_visit(t, Range::whole(t)));
        self.tracker.memory();
        self.worked = true;
        self.end();
        true
    }

    /// The engine's segment ended: what it said of textures is said anew.
    pub(crate) fn segment(&mut self) {
        self.end();
        self.tracker.segment();
        // (Between two segments a recorder keeps no texture alive.)
        self.bound.clear();
        self.program = None;
        self.object = 0;
        self.raw_chains.reset();
    }

    /// The bits raised for a draw or dispatch, after the passes that want to be called were; and those before that.
    ///
    /// The graphics context keeps two sets, one for its draws and one for its dispatches: what is raised counts for both, and each takes its
    /// own away. A compute queue's context has the raised bits alone.
    unsafe fn raised(&mut self, pipe: Pipe) -> (u64, u64) {
        const SETS: [(usize, u64); 2] = [(at::DRAW_BITS, engine::DRAW_MASK), (at::DISPATCH_BITS, engine::DISPATCH_MASK)];
        let pending: u64 = ctx!(self, at::PENDING);
        let own = usize::from(pipe == Pipe::Compute);
        let before = if pipe == Pipe::Async {
            pending
        } else {
            SETS.iter().for_each(|&(place, mask)| self.put(place, ctx!(self, place, u64) | pending & mask));
            self.put(at::PENDING, 0u64);
            ctx!(self, SETS[own].0)
        };
        let callback: usize = ctx!(self, at::CALLBACK);
        if before & engine::CALL_BACK != 0 && callback != 0 {
            let status: usize = ctx!(self, at::STATUS);
            // SAFETY: the context's status word, which the engine changes with locked instructions too; its callback, as it calls it.
            unsafe {
                let status = &*(status as *const std::sync::atomic::AtomicU32);
                status.fetch_add(0x400_0000, Relaxed);
                std::mem::transmute::<usize, extern "system" fn(usize, u64, usize)>(callback)(self.ctx, before, ctx!(self, at::CALLBACK_DATA));
                status.fetch_sub(0x400_0000, Relaxed);
            }
        }
        // With what the callback raised.
        let more: u64 = ctx!(self, at::PENDING);
        self.put(at::PENDING, 0u64);
        if pipe == Pipe::Async {
            return (before | more, before);
        }
        let ((mine, _), (others, mask)) = (SETS[own], SETS[1 - own]);
        let bits = ctx!(self, mine, u64) | more;
        self.put(mine, 0u64);
        self.put(others, ctx!(self, others, u64) | more & mask);
        (bits, before)
    }

    /// Notes which tables a pipe's bits say are others now.
    fn note_tables(&mut self, pipe: usize, bits: u64) {
        for (i, t) in self.tables[pipe].iter_mut().enumerate() {
            t.dirty |= bits & engine::table_bits(i) != 0;
        }
    }

    /// The engine's barriers that wait in the context: what they say of our textures.
    ///
    /// # Safety
    /// See [`Self::begin`].
    #[inline]
    pub(crate) unsafe fn barriers(&mut self) {
        // Fast path: 90%+ of draws/dispatches have no pending barriers or inbox entries.
        // SAFETY: `self.block` is a live block of this context.
        if !self.inbox.has() && unsafe { get::<u32>(self.block + block::GROUP_COUNT) } == 0 {
            return;
        }
        // (What was written down came before any barrier that waits now.)
        let mut said = std::mem::take(&mut self.said_buf);
        said.clear();
        self.inbox.take_into(&mut said);
        // SAFETY: the caller's.
        unsafe { waiting_into(self.block, &mut said) };
        for s in said.drain(..) {
            match s {
                Said::First { object, range, written } => self.first_use(object, range, written),
                Said::Texture { layouts, object, sub } => self.texture_barrier(layouts, object, sub),
                Said::Memory => self.tracker.memory_for(asked::SAID),
            }
        }
        self.said_buf = said;
    }

    /// One texture barrier of the engine's: its layouts before and after, the texture, the part.
    pub(crate) fn texture_barrier(&mut self, layouts: [u32; 2], object: usize, sub: [u32; 6]) {
        const WRITTEN: u32 = 3;
        let [before, after] = layouts;
        if let Some(tex) = self.r.texture(object, after == WRITTEN) {
            if after == WRITTEN {
                super::halfrate::note_uav(tex.id);
            }
            // (Targets become ones when they are bound.)
            let target = matches!(after, 2 | 4);
            let _ = self.tracker.state(&tex, Range::of_barrier(sub, &tex), after == WRITTEN, self.open.is_some() && !target);
        }
        // What a copy or shaders wrote, without a change of our layout to wait for it.
        if matches!(before, WRITTEN | 8 | 10) {
            self.tracker.memory_for(asked::AFTER_WRITES);
        }
    }

    /// The engine wants a texture in a state for the first time in its segment (`written`: shaders write it).
    pub(crate) fn first_use(&mut self, object: usize, range: [u16; 3], written: bool) {
        if let Some(tex) = self.r.texture(object, written) {
            if written {
                super::halfrate::note_uav(tex.id);
            }
            self.tracker.state(&tex, Range::of_engine(range, &tex), written, self.open.is_some());
        }
    }

    /// Records a draw with the state in the context.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn draw(&mut self, work: Work) {
        // SAFETY: the caller's, all the way down.
        unsafe {
            if !self.begin() {
                return;
            }
            let (bits, before) = self.raised(Pipe::Graphics);
            if before & engine::SHARED != 0 {
                self.put(at::DISPATCH_BITS, ctx!(self, at::DISPATCH_BITS, u64) | engine::SHARED);
            }
            self.note_tables(0, bits);
            if bits & engine::TARGETS != 0 {
                self.targets_of = None;
            }
            self.put(at::WORKED, 1u8);
            self.barriers();
            if matches!(
                work,
                Work::Vertices { count: 0, .. }
                    | Work::Vertices { instances: 0, .. }
                    | Work::Indices { count: 0, .. }
                    | Work::Indices { instances: 0, .. }
                    | Work::Groups { count: 0 }
            ) {
                return;
            }
            if super::halfrate::skip_draw() {
                return;
            }
            let r = self.shared();
            let list = self.list();
            let Some(made) = self.graphics_program(bits) else {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (no pipeline)", None, None, None);
                return;
            };
            if let Err(why) = self.bind_targets(&list) {
                r.why(&why);
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (targets)", None, None, None);
                return;
            }
            let (made, quad) = made;
            self.mark_draw();
            let Some(work) = self.fixed_state(&list, made, work) else {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (state)", None, None, None);
                return;
            };
            super::halfrate::note_draw(&self.bound, self.fixed.viewport);
            if super::vrs::active() {
                let vrs_flags = self.program.as_ref().map_or(0, |(_, p)| p.vrs_flags);
                let colours = self.targets_of.map_or(0, |(_, c)| c);
                let vp = self.fixed.viewport.map_or([0.0, 0.0], |v| [f32::from_bits(v[2]), f32::from_bits(v[3])]);
                if let Some(want) = super::vrs::want(&r.device, vrs_flags, colours, vp)
                    && want != self.fixed.vrs
                {
                    self.flush_batch();
                    super::vrs::apply_want(&list, want, &mut self.fixed.vrs);
                }
            }
            let draw_kind = match work {
                Work::Vertices { .. } => Some(multidraw::DrawKind::Vertices),
                Work::Indices { .. } => Some(multidraw::DrawKind::Indices),
                Work::Groups { .. } => Some(multidraw::DrawKind::Groups),
                Work::Indirect { .. } => None,
            };
            let made_ptr = std::ptr::from_ref(made) as usize;
            let batchable = !self.compute_queue
                && multidraw::on()
                && !listing::on()
                && !listing::watches()
                && clock::running().is_none()
                && draw_kind.is_some();
            if self.batch.active()
                && (!batchable
                    || self.tracker.has_pending()
                    || self.batch.is_full(PIECE as usize)
                    || !draw_kind.is_some_and(|k| self.batch.matches(made_ptr, k)))
            {
                self.flush_batch();
            }
            if !self.arguments(&list, Pipe::Graphics, made, quad) {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (arguments)", None, None, None);
                return;
            }
            if self.tracker.has_pending() {
                self.flush_batch();
            }
            self.tracker.emit_for(&list, done::DRAWS);
            if batchable
                && let Some(kind) = draw_kind
                && let Some(sig) = if self.batch.active() {
                    self.batch.sig.clone()
                } else {
                    made.multidraw_sig(&r.device, kind)
                }
            {
                let (args_arr, args_len) = match work {
                    Work::Vertices { count, instances, first } => ([count, instances, first, 0, 0], 4),
                    Work::Indices { count, instances, first, base } => ([count, instances, first, base as u32, 0], 5),
                    Work::Groups { count } => ([count, 1, 1, 0, 0], 3),
                    Work::Indirect { .. } => unreachable!(),
                };
                if !self.batch.active() {
                    self.batch.made = made_ptr;
                    self.batch.kind = kind;
                    self.batch.first_args = args_arr;
                    self.batch.bytes.clear();
                    self.batch.sig = Some(sig.clone());
                }
                sig.pack(
                    &mut self.batch.bytes,
                    &self.sets[0].values,
                    &self.sets[0].blocks,
                    &self.sets[0].words,
                    &args_arr[..args_len],
                );
                self.batch.count += 1;
                self.worked = true;
                self.tally.draws += 1;
                return;
            }
            self.flush_batch();
            let counted = if listing::on() { list.drained(|l| listing::count(l)) } else { None };
            let mut drawn = true;
            let began = slow::begins();
            match work {
                Work::Vertices { count, instances, first } => list.DrawInstanced(count, instances, first, 0),
                Work::Indices { count, instances, first, base } => list.DrawIndexedInstanced(count, instances, first, base, 0),
                Work::Groups { count } => list.DispatchMesh(count, 1, 1),
                Work::Indirect { kind, address } => drawn = self.indirect(&list, kind, address),
            }
            slow::is_over(began, || format!("to draw with {} ({work:?})", made.past()));
            if let Some(n) = counted {
                list.drained(|l| listing::counted(l, n));
            }
            if !drawn {
                return;
            }
            if listing::on() {
                let (what, from) = match work {
                    Work::Vertices { count, instances, first } => (format!("draw {count} x {instances} from {first}"), None),
                    Work::Indices { count, instances, first, base } => (format!("indexed {count} x {instances} from {first} base {base}"), None),
                    Work::Groups { count } => (format!("mesh {count}"), None),
                    Work::Indirect { kind, address } => (format!("{} at {address:#x}", ["draw", "indexed", "", "mesh"][kind]), Some((kind, address))),
                };
                self.write_down(Pipe::Graphics, &what, from, Some((made, quad)), counted);
            }
            if listing::watches() {
                self.tell_of_writes(Pipe::Graphics, made, &format!("{work:?}"));
            }
            self.worked = true;
            self.tally.draws += 1;
        }
    }

    /// Records a dispatch with the state in the context; `indirect`: the card reads the numbers of groups at a title address.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn dispatch(&mut self, groups: [u32; 3], indirect: Option<u64>) {
        // SAFETY: the caller's, all the way down.
        unsafe {
            if !self.begin() {
                return;
            }
            self.flush_batch();
            let pipe = if self.compute_queue { Pipe::Async } else { Pipe::Compute };
            let (bits, before) = self.raised(pipe);
            if pipe == Pipe::Compute && before & engine::SHARED != 0 {
                self.put(at::DRAW_BITS, ctx!(self, at::DRAW_BITS, u64) | engine::SHARED);
            }
            self.note_tables(1, bits);
            self.put(at::WORKED, 1u8);
            self.barriers();
            if indirect.is_none() && (groups[0] == 0 || groups[1] == 0 || groups[2] == 0) {
                return;
            }
            let r = self.shared();
            let program: usize = ctx!(self, at::PROGRAM);
            // (A program whose pipeline the engine has not made yet has another number there.)
            let object = if program == 0 || get::<u64>(program + 0x50) & 0x300_0000_0000_0000 == 0x200_0000_0000_0000 { 0 } else { get::<usize>(program + 0x120) };
            let Some(prog) = self.program_of(object) else {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (no pipeline)", None, None, None);
                return;
            };
            let (hr_kind, hr_hash, raw_shadow, ambient_role) = (prog.half_rate, prog.compute_hash, prog.raw_shadow, prog.ambient_role);
            if ambient_role == super::ambient::Role::Miss as u8 && super::ambient::skip_opaque_sky_miss() {
                let (_, constants, _, _) = pipe.values();
                if ctx!(self, constants, u32) == super::ambient::MISS_OPAQUE {
                    return;
                }
            }
            let raw_override = if raw_shadow != 0 && super::raw_shadows::enabled() {
                match self.raw_chains.decide(hr_hash, &r.programs.pipelines, (outside().raw_shadows_cleans)()) {
                    super::raw_shadows::Action::Skip => return,
                    super::raw_shadows::Action::Raw(raw_made) => Some(raw_made),
                    super::raw_shadows::Action::Normal => None,
                }
            } else {
                None
            };
            let made: &Made = match &raw_override {
                Some(raw_made) => raw_made,
                None => {
                    let Some(m) = r.programs.ready(prog, false) else {
                        r.counts.left_out.fetch_add(1, Relaxed);
                        self.write_down(pipe, "LEFT OUT (no pipeline)", None, None, None);
                        return;
                    };
                    m
                }
            };
            if super::halfrate::need_dispatch_check(hr_kind) {
                let uavs = self.dispatch_uav_keys(pipe, made);
                if super::halfrate::check_dispatch(hr_kind, hr_hash, &uavs) {
                    return;
                }
            }
            let list = self.list();
            if clock::running().is_some() || crash::on() {
                let names = self.program.as_ref().map(|(_, p)| p.names()).unwrap_or_default();
                self.mark(object as u64, || names.clone());
            }
            if !self.arguments(&list, pipe, made, 0) {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (arguments)", None, None, None);
                return;
            }
            if ((outside().wants_rays)() || super::rays::instance_cull() > 0.0)
                && self.program.as_ref().is_some_and(|(_, p)| p.is_compute(camera::PROGRAM))
            {
                self.tell_camera(pipe);
            }
            let water_prepass = !self.compute_queue
                && (outside().wants_water)()
                && self.program.as_ref().is_some_and(|(_, p)| water::PROGRAMS.iter().any(|&h| p.is_compute(h)));
            self.tracker.emit_for(&list, done::DISPATCHES);
            let began = slow::begins();
            match indirect {
                None => list.Dispatch(groups[0], groups[1], groups[2]),
                Some(address) => {
                    if !self.indirect(&list, 2, address) {
                        return;
                    }
                }
            }
            slow::is_over(began, || format!("to dispatch {} ({pipe:?}, {indirect:x?})", made.past()));
            if listing::on() {
                let what = indirect.map_or_else(|| format!("dispatch {} {} {}", groups[0], groups[1], groups[2]), |a| format!("dispatch at {a:#x}"));
                self.write_down(pipe, &what, indirect.map(|a| (2, a)), Some((made, 0)), None);
            }
            if listing::watches() {
                self.tell_of_writes(pipe, made, &format!("{groups:?} {indirect:x?}"));
            }
            self.worked = true;
            self.tally.dispatches += 1;
            if ambient_role != 0 && !self.compute_queue && super::ambient::enabled() {
                self.after_ambient(&list, pipe, ambient_role);
            }
            if water_prepass {
                self.tell_water(pipe);
            }
        }
    }

    /// Runs the Soft RT indirect lighting stand-in immediately after a `Resolve`, `Radiance`,
    /// `Air`, or `Alpha` compute dispatch (`super::ambient`). Never runs when DXR 1.1 is active.
    ///
    /// # Safety
    /// As [`Self::dispatch`].
    #[cold]
    unsafe fn after_ambient(&mut self, list: &List, pipe: Pipe, role_raw: u8) {
        let Some(role) = super::ambient::Role::from_u8(role_raw) else { return };
        if role == super::ambient::Role::Miss {
            return;
        }
        let r = self.shared();
        // SAFETY: the caller's: tables and records bound in this context.
        unsafe {
            let Some(roots) = pipe.roots(self.ctx) else { return };
            let lookup = |rec_self: &mut Self, slot_num: u8, entry: u32| -> Option<(D3D12_GPU_DESCRIPTOR_HANDLE, super::textures::Shape, u32)> {
                let i = roots.table_at(slot_num)?;
                let c = rec_self.cell(1, i, entry);
                if c.record == 0 {
                    return None;
                }
                let tex = match r.views.read(c.record)? {
                    Says::Shader { resource, .. } | Says::Unordered { resource, .. } => r.textures.get(resource.object)?,
                    Says::Placed { desc, .. } => {
                        let addr = u64::from(desc[10]) | (u64::from(desc[11]) << 32);
                        let obj = r.textures.target_at(addr).or_else(|| r.textures.copied_at(addr))?;
                        r.textures.get(obj)?
                    }
                    _ => return None,
                };
                let slot = rec_self.slot_of(1, i, entry);
                let handle = r.views.card(slot);
                Some((handle, tex.title, tex.format))
            };
            let (img_slot, img_entry) = match role {
                super::ambient::Role::Resolve => super::ambient::LIGHT,
                super::ambient::Role::Radiance => super::ambient::RADIANCE,
                super::ambient::Role::Air => super::ambient::AIR,
                super::ambient::Role::Alpha => super::ambient::ALPHA,
                super::ambient::Role::Miss => return,
            };
            let Some((image, img_shape, img_fmt)) = lookup(self, img_slot, img_entry) else {
                return;
            };
            // Match the expected texture dimension & format before touching it.
            let ok = match role {
                super::ambient::Role::Resolve => !img_shape.volume() && (img_fmt == 42 || img_shape.format == 42),
                super::ambient::Role::Radiance => !img_shape.volume() && (img_fmt == 26 || img_shape.format == 26),
                super::ambient::Role::Air | super::ambient::Role::Alpha => img_shape.volume() && (img_fmt == 26 || img_shape.format == 26),
                super::ambient::Role::Miss => false,
            };
            if !ok || img_shape.width == 0 || img_shape.height == 0 {
                return;
            }
            let (depth, depth_size) = if role == super::ambient::Role::Resolve {
                let Some((dh, ds, _)) = lookup(self, super::ambient::DEPTH.0, super::ambient::DEPTH.1) else {
                    return;
                };
                if ds.volume() || ds.width != img_shape.width || ds.height != img_shape.height {
                    return;
                }
                (dh, [ds.width as u32, ds.height])
            } else {
                (image, [img_shape.width as u32, img_shape.height])
            };
            let views = super::ambient::Views {
                image,
                depth,
                size: [img_shape.width as u32, img_shape.height],
                slices: if img_shape.volume() { img_shape.depth.max(1) } else { 1 },
                depth_size,
            };
            if super::ambient::after(&r.device, list, role, &views) {
                self.state = 0;
                self.sets[1] = Set::default();
            }
        }
    }

    /// Collects unique resource keys for every UAV bound to a compute dispatch (for half-rate probation & conflict detection).
    ///
    /// # Safety
    /// As [`Self::dispatch`].
    #[cold]
    unsafe fn dispatch_uav_keys(&mut self, pipe: Pipe, made: &Made) -> Vec<u64> {
        let mut keys = Vec::new();
        let r = self.shared();
        // SAFETY: the caller's: tables and records bound in this context.
        unsafe {
            let Some(roots) = pipe.roots(self.ctx) else { return keys };
            for i in 0..4 {
                self.table(pipe, 1, i, &roots);
            }
            let (_, _, _, unordered) = pipe.values();
            let push_record = |keys: &mut Vec<u64>, record: u64| {
                if record == 0 {
                    return;
                }
                match r.views.read(record) {
                    Some(Says::Unordered { resource, .. }) => {
                        let key = match r.textures.get(resource.object) {
                            Some(t) => super::halfrate::tex_key(t.id),
                            None => super::halfrate::obj_key(resource.object),
                        };
                        if !keys.contains(&key) {
                            keys.push(key);
                        }
                    }
                    Some(Says::Placed { unordered: true, desc, .. }) => {
                        let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                        let key = r
                            .textures
                            .target_at(address)
                            .or_else(|| r.textures.copied_at(address))
                            .and_then(|obj| r.textures.get(obj))
                            .map_or_else(|| super::halfrate::addr_key(address), |t| super::halfrate::tex_key(t.id));
                        if !keys.contains(&key) {
                            keys.push(key);
                        }
                    }
                    _ => {}
                }
            };
            let plan = made.plan.clone();
            let views_base = if self.views_first != 0 { self.views_first } else { get::<u64>(r.engine.views) };
            let record_at = |tables: &[Table; 4], i: usize, entry: u32| -> u64 {
                let t = &tables[i];
                if t.run != NONE {
                    let place = t.run + entry;
                    if place >= TITLE { 0 } else { views_base + 32 * u64::from(place) }
                } else {
                    t.cells.get(entry as usize).map_or(0, |c| c.record)
                }
            };
            let mut scanned_tables = 0u8;
            for &(slot, entry) in &plan.slot_entries {
                if let Some(i) = roots.table_at(slot) {
                    let record = record_at(&self.tables[1], i, entry);
                    push_record(&mut keys, record);
                }
            }
            for stage in &plan.stages {
                for (_, v) in stage.uavs.iter().flat_map(|run| &run.views) {
                    if let Some(i) = roots.table_at(v.slot) {
                        let record = record_at(&self.tables[1], i, v.entry);
                        push_record(&mut keys, record);
                    }
                }
                if let Some(words) = &stage.words {
                    for &(_, src) in &words.from {
                        if let Source::Table { slot, .. } = src
                            && let Some(i) = roots.table_at(slot)
                            && scanned_tables & (1u8 << i) == 0
                        {
                            scanned_tables |= 1u8 << i;
                            let count = if self.tables[1][i].run == NONE {
                                self.tables[1][i].cells.len() as u32
                            } else {
                                roots.layout(i).map_or(0, |l| l.size()).min(256)
                            };
                            for entry in 0..count {
                                let record = record_at(&self.tables[1], i, entry);
                                push_record(&mut keys, record);
                            }
                        }
                    }
                }
                let (first, count) = roots.unordered;
                for v in &stage.root_uavs {
                    let i = v.slot.wrapping_sub(first);
                    if i < count {
                        let address = r.space.title_address(ctx!(self, unordered + 8 * usize::from(i)));
                        if address != 0 {
                            let key = super::halfrate::addr_key(address);
                            if !keys.contains(&key) {
                                keys.push(key);
                            }
                        }
                    }
                }
            }
        }
        keys
    }

    /// Tells those outside of the camera, which stands in the constants of the program that is about to run.
    ///
    /// # Safety
    /// As [`Self::dispatch`].
    #[cold]
    unsafe fn tell_camera(&mut self, pipe: Pipe) {
        let (root, entry) = camera::AT;
        let mut words = [0u32; camera::WORDS];
        let bytes = size_of_val(&words) as u64;
        // SAFETY: the caller's: tables and records the engine has bound; the room is that large.
        unsafe {
            let Some(i) = pipe.roots(self.ctx).and_then(|roots| roots.table_at(root)) else { return };
            let record = self.cell(1, i, entry).record;
            // (An entry nothing is bound to has no record.)
            if record != 0
                && let Some((address, len)) = self.r.views.bytes_shown(record)
                && len >= bytes
                && self.r.space.read(address, words.as_mut_ptr().cast(), bytes)
            {
                let eye = [f32::from_bits(words[48]), f32::from_bits(words[49]), f32::from_bits(words[50])];
                self.r.rays.set_camera(eye);
                if (outside().wants_rays)() {
                    (outside().camera)(&words);
                }
            }
        }
    }

    /// Copies the water ray prepass's surface and depth textures to Ray Reconstruction's water guides
    /// ([`crate::outside::Outside::water`]), using [`Self::aside`] so layouts and list state stay clean.
    ///
    /// # Safety
    /// As [`Self::dispatch`].
    #[cold]
    unsafe fn tell_water(&mut self, pipe: Pipe) {
        const TEXTURE_2D: u32 = 4;
        // SAFETY: the caller's: tables and records bound for the dispatch that just ran.
        let (surface, depth) = unsafe {
            let Some(i) = pipe.roots(self.ctx).and_then(|roots| roots.table_at(water::ROOT)) else { return };
            let r = self.shared();
            let mut resolve = |entry: u32| -> Option<Arc<Tex>> {
                let record = self.cell(1, i, entry).record;
                if record == 0 {
                    return None;
                }
                match r.views.read(record)? {
                    Says::Shader { resource, desc }
                        if desc.is_none_or(|d| d[1] == TEXTURE_2D && d[4] == 0 && d[6] == 0) =>
                    {
                        r.texture(resource.object, false)
                    }
                    Says::Placed { unordered: false, desc, .. } => {
                        let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                        r.textures
                            .target_at(address)
                            .or_else(|| r.textures.copied_at(address))
                            .and_then(|obj| r.textures.get(obj))
                    }
                    _ => None,
                }
            };
            let (Some(surface), Some(depth)) = (resolve(water::SURFACE), resolve(water::DEPTH)) else {
                static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !SAID.swap(true, Relaxed) {
                    tracing::warn!("PC renderer: water ray prepass surface or depth texture could not be resolved for RR water guides");
                }
                return;
            };
            (surface, depth)
        };
        let both = [surface.clone(), depth.clone()];
        // SAFETY: open engine context on graphics queue; `aside` ends the current list, transitions both
        // textures to COMMON, runs the copy, and restores tracking.
        let _ = unsafe {
            self.aside(&both, |list| {
                (outside().water)(list, &surface.resource, &depth.resource);
            })
        };
    }

    /// The work of a draw begins: into these targets, and by these programs if that is asked for.
    fn mark_draw(&mut self) {
        if crash::on() {
            let names = self.program.as_ref().map(|(_, p)| p.names()).unwrap_or_default();
            self.crumb(|| format!("draw {names}"));
        }
        if let Some(clock) = clock::running()
            && let Some(open) = &mut self.open
        {
            let mut kind = DefaultHasher::new();
            let by_program = clock::wanted() > 1;
            (self.targets_of, by_program.then_some(self.object)).hash(&mut kind);
            let (bound, program) = (&self.bound, &self.program);
            clock.mark(open, kind.finish() | 1 << 63, || {
                let to: Vec<String> = bound.iter().map(|b| b.says()).collect();
                let names = program.as_ref().filter(|_| by_program).map(|(_, p)| p.names()).unwrap_or_default();
                format!("draws {names} to [{}]", to.join(" "))
            });
        }
    }

    unsafe fn indirect(&mut self, list: &List, kind: usize, address: u64) -> bool {
        let r = self.shared();
        let address = r.space.title_address(address);
        self.reach("arguments of the card's", address, 20);
        let Some((buffer, at)) = r.space.place(address) else {
            r.why("arguments of the card's outside the space");
            return false;
        };
        // SAFETY: a live buffer, a signature of ours; the caller's list.
        unsafe { list.ExecuteIndirect(&r.signatures[kind], buffer, at) };
        self.tally.indirect += 1;
        true
    }

    /// Sees to it that memory stands behind bytes named by an address alone.
    fn reach(&self, who: &'static str, address: u64, len: u64) {
        if address != 0 && !self.r.space.backed(address, len) {
            if let Err(why) = self.r.space.show(address, len, Wants::Always(who)) {
                self.r.why_of(&format!("an address without memory: {}", why.split(" at ").next().unwrap_or(&why)), || why.clone());
            }
        }
    }

    /// The program of an API object.
    /// Writes a call down, if the frame is ([`listing`]): just behind the call.
    ///
    /// # Safety
    /// As [`Self::draw`].
    unsafe fn write_down(&mut self, pipe: Pipe, call: &str, from: Option<(usize, u64)>, made: Option<(&Made, u32)>, counted: Option<u32>) {
        if !listing::on() {
            return;
        }
        let r = self.shared();
        let list = self.list();
        let mut what = format!(
            "{} {:x} {} {call}",
            match pipe {
                Pipe::Graphics => "G",
                Pipe::Compute => "C",
                Pipe::Async => "A",
            },
            self.ctx,
            self.program.as_ref().map_or_else(|| "?".to_owned(), |(_, p)| p.names()),
        );
        if pipe == Pipe::Graphics {
            let to: Vec<String> = self.bound.iter().map(|b| b.says()).collect();
            what.push_str(&format!(" TO [{}]", to.join(" ")));
        }
        // SAFETY: the caller's.
        unsafe {
            if let (Some((made, quad)), Some(roots)) = (made, pipe.roots(self.ctx)) {
                if pipe == Pipe::Graphics && quad != 0xf {
                    what.push_str(&format!(" QUAD {quad:x}"));
                }
                let n = usize::from(pipe != Pipe::Graphics);
                let (_, _, shader, unordered) = pipe.values();
                let plan = made.plan.clone();
                let looked = self.program.as_ref().is_some_and(|(_, p)| listing::wanted(&p.names()));
                let mut bytes = String::new();
                if looked {
                    for stage in &plan.stages {
                        let views = [("t", &stage.srvs), ("u", &stage.uavs)];
                        let views = views.iter().flat_map(|(l, runs)| runs.iter().flat_map(|run| &run.views).map(move |(_, v)| (*l, v.slot, v.entry)));
                        let plain = stage.cbvs.iter().map(|v| ("b", v.slot, v.entry)).chain(stage.raw_srvs.iter().map(|v| ("r", v.slot, v.entry)));
                        for (letter, slot, entry) in plain.chain(views) {
                            let Some(i) = roots.table_at(slot) else { continue };
                            let record = self.cell(n, i, entry).record;
                            if let Some((address, len)) = r.views.bytes_shown(record) {
                                bytes.push_str(&format!("{letter}{slot}.{entry} at {address:#x}, {len:#x} bytes\n"));
                                bytes.push_str(&r.bytes_at(address, len));
                            }
                        }
                        for (letter, all, (first, count), values) in [("T", &stage.root_srvs, roots.shader, shader), ("U", &stage.root_uavs, roots.unordered, unordered)] {
                            for v in all {
                                let i = v.slot.wrapping_sub(first);
                                let address = if i < count { r.space.title_address(ctx!(self, values + 8 * usize::from(i))) } else { 0 };
                                bytes.push_str(&format!("{letter}{} at {address:#x}\n", v.slot));
                                bytes.push_str(&r.bytes_at(address, LOOKED));
                            }
                        }
                    }
                }
                for stage in &plan.stages {
                    for v in &stage.cbvs {
                        what.push_str(&format!(" b{}.{}={}", v.slot, v.entry, self.of_entry(n, &roots, v.slot, v.entry)));
                    }
                    for v in &stage.raw_srvs {
                        what.push_str(&format!(" r{}.{}={}", v.slot, v.entry, self.of_entry(n, &roots, v.slot, v.entry)));
                    }
                    for (letter, runs) in [("t", &stage.srvs), ("u", &stage.uavs)] {
                        for (_, v) in runs.iter().flat_map(|run| &run.views) {
                            what.push_str(&format!(" {letter}{}.{}={}", v.slot, v.entry, self.of_entry(n, &roots, v.slot, v.entry)));
                        }
                    }
                    for (letter, all, (first, count), values) in [("T", &stage.root_srvs, roots.shader, shader), ("U", &stage.root_uavs, roots.unordered, unordered)] {
                        for v in all {
                            let i = v.slot.wrapping_sub(first);
                            let address = if i < count { r.space.title_address(ctx!(self, values + 8 * usize::from(i))) } else { 0 };
                            what.push_str(&format!(" {letter}{}={address:#x}", v.slot));
                        }
                    }
                    for s in &stage.structures {
                        let at = roots.table_at(s.slot).and_then(|i| self.structure_named(n, i, s.entry)).unwrap_or(0);
                        what.push_str(&format!(" S{}.{}={at:#x}", s.slot, s.entry));
                    }
                }
                // (What a program takes by its number alone, which hand-written ones do: whether it reads or writes there only it knows.)
                for &(slot, entry) in &plan.slot_entries {
                    what.push_str(&format!(" n{slot}.{entry}={}", self.of_entry(n, &roots, slot, entry)));
                }
                if looked {
                    let from: Vec<String> = super::hooks::base().map(engine::callers).unwrap_or_default().iter().map(|at| format!("+{at:x}")).collect();
                    listing::look(&format!("{}.{} {what}\ncalled from {}", self.number, self.calls, from.join(" < ")), &bytes);
                    // Its buffers whole, as they are behind it.
                    let names: String = self.program.as_ref().map(|(_, p)| p.names()).unwrap_or_default().split_whitespace().collect::<Vec<_>>().join("+");
                    for stage in &plan.stages {
                        for (letter, runs) in [("t", &stage.srvs), ("u", &stage.uavs)] {
                            for (_, v) in runs.iter().flat_map(|run| &run.views) {
                                let Some(i) = roots.table_at(v.slot) else { continue };
                                let record = self.cell(n, i, v.entry).record;
                                if let Some((address, len)) = r.views.bytes_shown(record)
                                    && let Some((buffer, at)) = r.space.place(address)
                                {
                                    list.drained(|l| listing::keep(l, &r.device, format!("-{names}-{letter}{}.{}.buf", v.slot, v.entry), buffer, at, len));
                                }
                            }
                        }
                    }
                }
            }
            let place = from.and_then(|(kind, address)| r.space.place(r.space.title_address(address)).map(|(b, at)| (kind, b, at)));
            list.drained(|l| listing::say(self.number, self.calls, what, l, place, counted));
        }
        self.calls += 1;
    }

    /// Writes down what is neither a draw nor a dispatch.
    fn note(&mut self, what: impl FnOnce() -> String) {
        if listing::on() {
            let list = self.list();
            // SAFETY: the list that is open.
            list.drained(|l| unsafe { listing::say(self.number, self.calls, format!("- {:x} {}", self.ctx, what()), l, None, None) });
            self.calls += 1;
        }
    }

    /// Has it logged when the call just recorded writes a texture somebody watches ([`listing::watches`]), or names one by its number alone.
    ///
    /// # Safety
    /// As [`Self::draw`].
    unsafe fn tell_of_writes(&mut self, pipe: Pipe, made: &Made, call: &str) {
        let mut all: Vec<(u32, String)> = Vec::new();
        if pipe == Pipe::Graphics {
            all.extend(self.bound.iter().map(|b| (b.tex.id, "drawn into".to_owned())));
        }
        // SAFETY: the caller's.
        unsafe {
            let Some(roots) = pipe.roots(self.ctx) else { return };
            let n = usize::from(pipe != Pipe::Graphics);
            let plan = made.plan.clone();
            let views = plan.stages.iter().flat_map(|s| &s.uavs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry, "u"));
            for (slot, entry, how) in views.chain(plan.slot_entries.iter().map(|&(slot, entry)| (slot, entry, "n"))) {
                let says = self.of_entry(n, &roots, slot, entry);
                let number = says.strip_prefix("tex").and_then(|t| t.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok());
                all.extend(number.map(|id| (id, format!("{how}{slot}.{entry}"))));
            }
        }
        let names = || self.program.as_ref().map_or_else(|| "?".to_owned(), |(_, p)| p.names());
        for (id, how) in all.iter().filter(|(id, _)| listing::watched(*id)) {
            tracing::info!("PC renderer: watched: tex{id} {how} in frame {} by {} {call} (list {})", self.r.space.frames(), names(), self.number);
        }
    }

    /// What an entry of a table shows, for people.
    unsafe fn of_entry(&mut self, n: usize, roots: &Roots, slot: u8, entry: u32) -> String {
        let Some(i) = roots.table_at(slot) else { return "no table".into() };
        // SAFETY: the caller's: the record is the engine's, bound now.
        unsafe {
            let c = self.cell(n, i, entry);
            let mut says = self.r.of_record(c.record);
            // (What our slot really shows, where that is not what the record says.)
            if let Some(shown) = self.r.views.shown(c.slot)
                && !says.starts_with(&shown)
            {
                says.push_str(&format!("~{shown}"));
            }
            says
        }
    }

    /// The program of an object of the engine's API. The recorder holds it until the next one is asked for or the segment ends; nobody keeps what
    /// this gives longer than that (another count of it would be another line the threads fight over, see [`Self::shared`]).
    fn program_of<'a>(&mut self, object: usize) -> Option<&'a Program> {
        // SAFETY: as said: `self.program` holds it meanwhile.
        let of = |p: &Arc<Program>| unsafe { &*Arc::as_ptr(p) };
        if object == 0 {
            self.r.counts.not_made.fetch_add(1, Relaxed);
            return None;
        }
        if let Some((o, p)) = &self.program
            && *o == object
        {
            return Some(of(p));
        }
        if let Some(wptr) = self.r.programs.fast_ptr(object)
            && let Some(&(cached_wptr, ref prog)) = self.program_cache.get(&object)
            && cached_wptr == wptr
        {
            let (_, p) = self.program.insert((object, prog.clone()));
            return Some(of(p));
        }
        match self.r.programs.of(object) {
            Some(p) => {
                let wptr = p.words_ptr();
                self.program_cache.insert(object, (wptr, p.clone()));
                let (_, p) = self.program.insert((object, p));
                Some(of(p))
            }
            None => {
                self.r.why("a pipeline object nobody described");
                None
            }
        }
    }

    /// The pipeline of the next draw, and its quad mask. (For how long: see [`Self::program_of`].)
    unsafe fn graphics_program<'a>(&mut self, bits: u64) -> Option<(&'a Made, u32)> {
        // SAFETY: the caller's.
        unsafe {
            let r = self.shared();
            let object = r.engine.graphics_pipeline(self.ctx, bits, self.object);
            self.object = object;
            if object == 0 {
                self.program_of(0)?;
            }
            if ctx!(self, at::PIPELINE_WAIT, u8) == 1 {
                // The engine waits here for its own thread that makes the object.
                while get::<i8>(object + 0x1d) >= 0 && ctx!(self, at::PIPELINE_WAIT, u8) != 0 {
                    std::thread::yield_now();
                }
            }
            let p = self.program_of(get::<usize>(object + 0x38))?;
            let quad = match engine::quad_pixels(ctx!(self, at::QUAD_MASK), p.samples, p.sample_mask) {
                None => None,
                Some(0) => {
                    r.counts.masked.fetch_add(1, Relaxed);
                    return None;
                }
                Some(pixels) => match (outside().quad_mode)() {
                    1 => None,
                    2 => {
                        if pixels.count_ones() >= 2 {
                            None
                        } else {
                            r.counts.masked.fetch_add(1, Relaxed);
                            return None;
                        }
                    }
                    3 => {
                        let fixed = [0, 0b0001, 0b1001, 0b0111, 0b1111][pixels.count_ones() as usize];
                        if fixed == 0b1111 { None } else { Some(fixed) }
                    }
                    _ => Some(pixels),
                },
            };
            let made = r.programs.ready(p, quad.is_some())?;
            Some((made, quad.unwrap_or(0xf)))
        }
    }

    /// Binds the context's targets, in their layouts.
    pub(crate) unsafe fn bind_targets(&mut self, list: &List) -> Result<(), String> {
        let r = self.shared();
        let count = ctx!(self, at::TARGET_COUNT, u32).min(8);
        let mut views = [0usize; 9];
        let mut colours = 0;
        for (i, v) in views.iter_mut().enumerate().take(count as usize) {
            *v = ctx!(self, at::TARGETS + 8 * i);
            if *v == 0 {
                break;
            }
            colours += 1;
        }
        views[8] = ctx!(self, at::DEPTH);
        if self.targets_of != Some((views, colours)) {
            self.flush_batch();
            self.targets_of = None;
            if self.targets.room() {
                list.settle();
                // (Another thread may still be at the list before this one.)
                self.behind.take().map(Closing::wait);
                self.targets.round();
            }
            self.bound.clear();
            let mut handles = [D3D12_CPU_DESCRIPTOR_HANDLE::default(); 8];
            // (Ray Reconstruction wants to know which ones surfaces are drawn into: it is with those outside.)
            let mut surfaces = (outside().wants_rays)().then_some([(0usize, 0u32); 8]);
            for (i, h) in handles.iter_mut().enumerate().take(colours as usize) {
                // SAFETY: a target view the engine has bound.
                let (tex, t) = unsafe { self.targets.get(&r.textures, views[i], false) }?;
                *h = t.at;
                self.bound.extend(t.with(&tex));
                if let Some(surfaces) = &mut surfaces {
                    surfaces[i] = (t.object(), t.format());
                }
            }
            let mut deep = (0, 0);
            let depth = match views[8] {
                0 => None,
                v => {
                    // SAFETY: as above.
                    let (tex, t) = unsafe { self.targets.get(&r.textures, v, true) }?;
                    self.bound.extend(t.with(&tex));
                    deep = (t.object(), t.format());
                    Some(t.at)
                }
            };
            if let Some(surfaces) = &surfaces {
                (outside().targets)(&surfaces[..colours as usize], deep);
            }
            // SAFETY: descriptors of our own heaps, which stay as they are until the list has settled.
            unsafe { list.OMSetRenderTargets(&handles[..colours as usize], depth) };
            self.targets_of = Some((views, colours));
            self.tracker.bind(&self.bound);
        } else if !self.tracker.is_settled() {
            self.tracker.bind(&self.bound);
        }
        Ok(())
    }

    /// The viewport, scissor, factors, vertex and index buffers and the topology of a draw; the draw as the card has to make it.
    unsafe fn fixed_state(&mut self, list: &List, made: &Made, work: Work) -> Option<Work> {
        let r = self.shared();
        // SAFETY: the caller's; plain settings on a list of ours, with values on our stack.
        unsafe {
            let viewport: [u32; 6] = ctx!(self, at::VIEWPORT);
            let vp_changed = self.fixed.viewport != Some(viewport);
            if vp_changed {
                self.flush_batch();
                self.fixed.viewport = Some(viewport);
                let [x, y, w, h, from, to] = viewport.map(f32::from_bits);
                list.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: x, TopLeftY: y, Width: w, Height: h, MinDepth: from, MaxDepth: to }]);
            }
            let raw_scissor: [i32; 4] = ctx!(self, at::SCISSOR);
            if vp_changed || self.fixed.raw_scissor != Some(raw_scissor) {
                self.fixed.raw_scissor = Some(raw_scissor);
                let [x, y, w, h, ..] = viewport.map(f32::from_bits);
                let scissor = engine::scissor(raw_scissor, [x, y, w, h]);
                if self.fixed.scissor != Some(scissor) {
                    self.flush_batch();
                    self.fixed.scissor = Some(scissor);
                    let [left, top, right, bottom] = scissor;
                    list.RSSetScissorRects(&[RECT { left, top, right, bottom }]);
                }
            }
            let blend: [u32; 4] = ctx!(self, at::BLEND_FACTOR);
            if self.fixed.blend != Some(blend) {
                self.flush_batch();
                self.fixed.blend = Some(blend);
                list.OMSetBlendFactor(blend.map(f32::from_bits));
            }
            let stencil: u32 = ctx!(self, at::STENCIL);
            if self.fixed.stencil != Some(stencil) {
                self.flush_batch();
                self.fixed.stencil = Some(stencil);
                list.OMSetStencilRef(stencil & 0xff);
            }
            let bounds = r.engine.depth_bounds(self.ctx).map(f32::to_bits);
            if self.fixed.bounds != Some(bounds) {
                self.flush_batch();
                self.fixed.bounds = Some(bounds);
                list.OMSetDepthBounds(f32::from_bits(bounds[0]), f32::from_bits(bounds[1]));
            }
            if let Work::Groups { .. } | Work::Indirect { kind: 3, .. } = work {
                return Some(work);
            }
            self.vertex_buffers(list);
            let topology: u8 = ctx!(self, at::TOPOLOGY);
            let (card, work) = match (topology, work) {
                (engine::RECTANGLES, w) => (4, rectangles(made.rectangles, w).or_else(|| why(&r, "rectangles drawn in a way we cannot"))?),
                (engine::FAN | engine::QUADS, Work::Vertices { count, instances, first }) => {
                    let (object, count) =
                        if topology == engine::FAN { (r.engine.fan_indices, (count * 3).saturating_sub(6)) } else { (r.engine.quad_indices, count * 6 / 4) };
                    self.index_buffer(list, get::<usize>(object));
                    (4, Work::Indices { count, instances, first: 0, base: first as i32 })
                }
                (engine::FAN | engine::QUADS, _) => why(&r, "fans or quads with indices of their own")?,
                (1..=5, w) => (i32::from(topology), w),
                _ => why(&r, &format!("topology {topology}"))?,
            };
            if self.fixed.topology != Some(card) {
                self.flush_batch();
                self.fixed.topology = Some(card);
                list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(card));
            }
            if matches!(work, Work::Indices { .. } | Work::Indirect { kind: 1, .. }) && !matches!(topology, engine::FAN | engine::QUADS) {
                self.index_buffer(list, ctx!(self, at::INDEX));
            }
            Some(work)
        }
    }

    unsafe fn index_buffer(&mut self, list: &List, object: usize) {
        // SAFETY: the caller's: an index buffer object of the engine's, or none.
        unsafe {
            let set = if object == 0 {
                if self.fixed.index == Some((0, 0, false)) {
                    return;
                }
                self.fixed.index_raw = None;
                (0, 0, false)
            } else {
                let (raw_addr, count, stride) = (get::<u64>(object + 0x38), get::<u32>(object + 8), u32::from(get::<u16>(object + 0xc)) & 0xfff);
                if self.fixed.index_raw == Some((raw_addr, count, stride)) {
                    return;
                }
                let address = self.r.space.title_address(raw_addr);
                self.reach("indices", address, u64::from(count) * u64::from(stride));
                let va = self.r.space.va(address);
                self.fixed.index_raw = (va != 0).then_some((raw_addr, count, stride));
                (va, count * stride, stride == 4)
            };
            if self.fixed.index != Some(set) {
                self.flush_batch();
                self.fixed.index = Some(set);
                let view = D3D12_INDEX_BUFFER_VIEW {
                    BufferLocation: set.0,
                    SizeInBytes: set.1,
                    Format: if set.2 { DXGI_FORMAT_R32_UINT } else { DXGI_FORMAT_R16_UINT },
                };
                list.IASetIndexBuffer((set.0 != 0).then_some(view));
            }
        }
    }

    unsafe fn vertex_buffers(&mut self, list: &List) {
        let count = ctx!(self, at::VERTEX_COUNT, u32).min(16) as usize;
        let mut raw = [(0u64, 0u64, 0u32, 0u32); 16];
        let mut n = 0;
        for i in 0..count {
            let object: usize = ctx!(self, at::VERTEX + 8 * i);
            // (Places with nothing in them are left out and the rest moves up, as the engine does it.)
            if object == 0 {
                continue;
            }
            let place: u64 = ctx!(self, at::VERTEX_PLACE + 8 * i);
            // SAFETY: the caller's: a vertex buffer object of the engine's.
            let (raw_addr, elements, stride) =
                unsafe { (get::<u64>(object + 0x38), get::<u32>(object + 8), u32::from(get::<u16>(object + 0xc)) & 0xfff) };
            raw[n] = (raw_addr, place, elements, stride);
            n += 1;
        }
        if n == self.vb_raw_count && raw[..n] == self.vb_raw[..n] {
            return;
        }
        let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 16];
        let mut all_valid = true;
        for i in 0..n {
            let (raw_addr, place, elements, stride) = raw[i];
            let (offset, step) = (place >> 32, place as u32);
            let bytes = u64::from(stride) * u64::from(elements);
            let address = self.r.space.title_address(raw_addr) + offset;
            self.reach("vertices", address, bytes.saturating_sub(offset).max(1));
            let va = self.r.space.va(address);
            if va == 0 {
                all_valid = false;
            }
            views[i] = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: va,
                SizeInBytes: bytes.saturating_sub(offset) as u32,
                StrideInBytes: step,
            };
        }
        if all_valid {
            self.vb_raw[..n].copy_from_slice(&raw[..n]);
            self.vb_raw_count = n;
        } else {
            self.vb_raw_count = usize::MAX;
        }
        if self.vertices != views[..n] {
            self.flush_batch();
            self.vertices.clear();
            self.vertices.extend_from_slice(&views[..n]);
            // (What lies in places behind them is not read.)
            if n != 0 {
                // SAFETY: views on our stack.
                unsafe { list.IASetVertexBuffers(&views[..n]) };
            }
        }
    }

    /// Sets a pipeline, its root signature and everything its plan names. `false`: it cannot run.
    unsafe fn arguments(&mut self, list: &List, pipe: Pipe, made: &Made, quad: u32) -> bool {
        let (Some(state), Some(signature)) = (made.state(), made.signature.as_ref()) else { return false };
        let n = usize::from(pipe != Pipe::Graphics);
        // SAFETY: the caller's.
        let Some(roots) = (unsafe { pipe.roots(self.ctx) }) else {
            self.r.why("a draw or dispatch without the engine's layout");
            return false;
        };
        for i in 0..4 {
            // SAFETY: the caller's.
            unsafe { self.table(pipe, n, i, &roots) };
        }
        // SAFETY: objects that live as long as the pipelines do; a list of ours.
        unsafe {
            if self.state != state.as_raw() as usize {
                if n == 0 {
                    self.flush_batch();
                }
                self.state = state.as_raw() as usize;
                made.set_in(list);
            }
            if self.sets[n].signature != signature.as_raw() as usize {
                if n == 0 {
                    self.flush_batch();
                }
                self.sets[n].anew(signature.as_raw() as usize);
                if n == 0 { list.SetGraphicsRootSignature(signature) } else { list.SetComputeRootSignature(signature) }
            }
        }
        let plan = &made.plan;
        if let Some(param) = plan.system
            && !self.sets[n].system
        {
            if n == 0 {
                self.flush_batch();
            }
            self.sets[n].system = true;
            let value = self.r.views.card(SYSTEM).ptr;
            self.set(list, n, param, Kind::Views, value);
        }
        let now = Last { plan: std::ptr::from_ref(plan) as usize, roots, stamps: [0, 1, 2, 3].map(|i| self.tables[n][i].stamp) };
        let changed = std::mem::replace(&mut self.sets[n].last, now).changed(&now);
        self.tally.same += u64::from(changed != u64::MAX);
        self.tally.all_same += u64::from(changed == 0);
        let mut changed = if self.same && plan.stages.len() <= STAGES { changed } else { u64::MAX };
        if n == 0 && self.batch.active() {
            let table_changed = changed == u64::MAX
                || self.batch.sig.as_ref().is_none_or(|s| changed & s.table_slots_mask != 0);
            if table_changed {
                self.flush_batch();
                // If `ExecuteIndirect` ran, `sets[0]` was invalidated: force full rebind for this draw.
                if self.sets[0].last.plan == 0 {
                    self.sets[0].last = now;
                    changed = u64::MAX;
                }
            }
        }
        self.batch_suppress = n == 0 && self.batch.active();
        for (k, stage) in plan.stages.iter().enumerate() {
            // SAFETY: the caller's.
            unsafe { self.stage(list, pipe, n, &roots, plan, (k, stage), quad, changed) };
        }
        self.batch_suppress = false;
        true
    }

    #[inline]
    fn set(&mut self, list: &List, n: usize, param: u32, kind: Kind, value: u64) {
        let was = &mut self.sets[n].values[param as usize];
        if *was == value {
            return;
        }
        *was = value;
        if n == 0 && self.batch_suppress {
            debug_assert!(!matches!(kind, Kind::Views), "descriptor table changed while multidraw batch is active");
            if !matches!(kind, Kind::Views) {
                return;
            }
        }
        let handle = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value };
        // SAFETY: a parameter of the root signature in place, of this kind (the plan is made with it), and a value for it.
        unsafe {
            match (n, kind) {
                (0, Kind::Constants) => list.SetGraphicsRootConstantBufferView(param, value),
                (0, Kind::Shader) => list.SetGraphicsRootShaderResourceView(param, value),
                (0, Kind::Unordered) => list.SetGraphicsRootUnorderedAccessView(param, value),
                (0, Kind::Views) => list.SetGraphicsRootDescriptorTable(param, handle),
                (_, Kind::Constants) => list.SetComputeRootConstantBufferView(param, value),
                (_, Kind::Shader) => list.SetComputeRootShaderResourceView(param, value),
                (_, Kind::Unordered) => list.SetComputeRootUnorderedAccessView(param, value),
                (_, Kind::Views) => list.SetComputeRootDescriptorTable(param, handle),
            }
        }
    }

    /// Brings table `i` of a pipe up to date: a ready one of the engine's, or the entries of what is bound to the engine's slots now.
    unsafe fn table(&mut self, pipe: Pipe, n: usize, i: usize, roots: &Roots) {
        let Some(layout) = roots.layout(i) else {
            self.tables[n][i] = Table { dirty: true, run: NONE, ..Default::default() };
            return;
        };
        let ready: u64 = ctx!(self, pipe.values().0 + 8 * i);
        let r = self.shared();
        let t = &mut self.tables[n][i];
        if !t.dirty && t.stamp != 0 && t.layout == layout.address() && t.ready == ready {
            return;
        }
        (t.dirty, t.layout, t.ready) = (false, layout.address(), ready);
        t.words.clear();
        t.cells.clear();
        if ready != 0 {
            // SAFETY: variables of the engine's.
            let (first, delta) = unsafe { (get::<u64>(r.engine.views), get::<u64>(r.engine.views_delta)) };
            let slot = ready.wrapping_sub(delta).wrapping_sub(first) / 32;
            if slot < u64::from(TITLE) {
                (t.run, t.stamp) = (slot as u32, 1 << 40 | slot);
                self.tally.ready += 1;
                return;
            }
            r.why("a ready table outside the engine's heap");
        }
        self.stamps += 1;
        (t.run, t.stamp) = (NONE, 2 << 40 | self.stamps);
        // SAFETY: the caller's; a layout of the engine's.
        unsafe {
            let size = layout.size();
            t.cells.resize(size as usize, EMPTY);
            if ready != 0 {
                return;
            }
            // (A variable of the engine's.)
            let first = get::<u64>(r.engine.views);
            let (counts, mut lines) = layout.lines();
            for (kind, count) in counts.into_iter().enumerate() {
                for line in lines.by_ref().take(count) {
                    let record = r.engine.record(self.ctx, pipe, kind, line);
                    if let Some(c) = t.cells.get_mut(line.entry as usize) {
                        *c = Cell { record, known: false, ..EMPTY };
                        // (What is known of it lies anywhere in 10 MiB. It is on its way while the rest is written down.)
                        if let Ok(place) = u32::try_from(record.wrapping_sub(first) / 32) {
                            r.views.soon(place);
                        }
                    }
                }
            }
        }
        self.tally.tables += 1;
    }

    /// The persistent place of a record of the engine's, if it has one.
    fn persistent(&self, record: u64) -> Option<u32> {
        // SAFETY: a variable of the engine's.
        let first = if self.views_first != 0 { self.views_first } else { unsafe { get::<u64>(self.r.engine.views) } };
        let place = record.wrapping_sub(first) / 32;
        (place < u64::from(TITLE)).then_some(place as u32)
    }

    /// The entry of a table, looked up.
    unsafe fn cell(&mut self, n: usize, i: usize, entry: u32) -> Cell {
        let t = &self.tables[n][i];
        if t.run != NONE {
            let place = t.run + entry;
            if place >= TITLE {
                return EMPTY;
            }
            // SAFETY: a variable of the engine's.
            let first = if self.views_first != 0 { self.views_first } else { unsafe { get::<u64>(self.r.engine.views) } };
            let record = first + 32 * u64::from(place);
            let (slot, va) = self.r.views.told(place);
            return Cell { record, slot, short: 0, va, known: true };
        }
        let Some(&c) = t.cells.get(entry as usize) else { return EMPTY };
        if c.known {
            return c;
        }
        // SAFETY: the caller's: a record the engine wrote.
        let c = unsafe { self.look_up(c.record) };
        self.tables[n][i].cells[entry as usize] = c;
        c
    }

    unsafe fn look_up(&mut self, record: u64) -> Cell {
        if record == 0 {
            return EMPTY;
        }
        let r = self.shared();
        if let Some(place) = self.persistent(record) {
            let (slot, va) = r.views.told(place);
            return Cell { record, slot, short: 0, va, known: true };
        }
        // Made for this draw. Constants stand whole in their record.
        // SAFETY: the caller's: 32 bytes the engine wrote.
        let constants = unsafe { Views::constants_at(record) };
        let bytes = match constants {
            Some((address, size)) => Some((address, u64::from(size))),
            // SAFETY: as above.
            None => unsafe { r.views.raw_bytes(record) },
        };
        match bytes {
            Some((address, len)) => {
                let address = r.space.title_address(address);
                // Pass 28B: fused `backed()` + `va()` + `short()` lookup avoids 3-4 separate Space traversals.
                let (va, short_opt) = match r.space.va_and_short_if_backed(address, len) {
                    Some(hit) => hit,
                    None => {
                        self.reach("a view of bytes", address, len);
                        let short = if address % 16 == 0 { r.space.short(address, len) } else { None };
                        (r.space.va(address), short)
                    }
                };
                let short = short_opt.map_or(0, short_word);
                if short == 0 && constants.is_some() {
                    // SAFETY: bytes the card would read.
                    if let Some((va, short)) = unsafe { self.copy_constants(address, len as u32) } {
                        return Cell { record, slot: NONE, short: short_word(short), va, known: true };
                    }
                    r.why_of("constants of a draw the programs cannot name", || format!("{len} bytes at {address:#x}"));
                }
                Cell { record, slot: NONE, short, va, known: true }
            }
            None => Cell { record, slot: NONE, short: 0, va: 0, known: true },
        }
    }

    /// The view in the slot is about to be read, by work that may be done only once: a texture that is on its way is waited for ([`Views::bring`]).
    /// (Entries a program names itself, nearly all of them the engine's own. What it looks up by numbers of its material comes when it comes.)
    #[inline]
    fn bring(&self, slot: u32) {
        if self.r.views.is_coming(slot) {
            self.r.views.bring(slot);
        }
    }

    /// The slot with the view of an entry, made now if it is a draw's own.
    unsafe fn slot_of(&mut self, n: usize, i: usize, entry: u32) -> u32 {
        // SAFETY: the caller's.
        let c = unsafe { self.cell(n, i, entry) };
        if c.slot != NONE {
            return c.slot;
        }
        let slot = self.ring_slots(1);
        // SAFETY: the engine's record of this draw.
        unsafe {
            match if c.record != 0 && c.va != 0 { Views::constants_at(c.record) } else { None } {
                Some((_, size)) => {
                    let va = if c.va % 256 == 0 { c.va } else { self.beside(n, i, entry).map_or(0, |(va, _)| va) };
                    self.r.views.copied(slot, va, size);
                }
                None => {
                    self.r.views.transient(slot, c.record);
                }
            }
        }
        if let Some(cell) = self.tables[n][i].cells.get_mut(entry as usize) {
            cell.slot = slot;
            if cell.va == 0 {
                cell.va = self.r.views.va(slot);
            }
        }
        slot
    }

    /// The card's address of an entry's bytes (0: it has none).
    unsafe fn bytes_of(&mut self, n: usize, i: usize, entry: u32) -> u64 {
        // SAFETY: the caller's.
        unsafe {
            let c = self.cell(n, i, entry);
            if c.va == 0 && c.slot == NONE {
                let slot = self.slot_of(n, i, entry);
                return self.r.views.va(slot);
            }
            c.va
        }
    }

    /// The card's address of a copy of an entry's constants that begins on 256 bytes, made once a list, and their size. (Blocks of constants in
    /// the game's files begin on 16 bytes, which a card of a PC does not take as constants.) `None`: they are no constants, or have no memory.
    unsafe fn beside(&mut self, n: usize, i: usize, entry: u32) -> Option<(u64, u32)> {
        // SAFETY: the caller's: a record the engine wrote, and bytes the card would read.
        unsafe {
            let record = self.cell(n, i, entry).record;
            if record == 0 {
                return None;
            }
            let (address, size) = Views::constants_at(record)?;
            let (va, _) = self.copy_constants(self.r.space.title_address(address), size)?;
            Some((va, size.min(65536)))
        }
    }

    /// A copy of constants of the title's on a multiple of 256 bytes: its address on the card, and the short one. It serves until their memory
    /// is written again ([`Kept`]); where nobody sees that it is one of this list's, in the tables' buffer. `None`: they have no memory.
    unsafe fn copy_constants(&mut self, address: u64, size: u32) -> Option<(u64, u64)> {
        let size = size.min(65536);
        if let Some(&found) = self.beside.get(&(address, size)) {
            return Some(found);
        }
        // SAFETY: the caller's: bytes the card would read.
        if let Some(found) = unsafe { self.r.kept.get(address, size) } {
            self.beside.insert((address, size), found);
            return Some(found);
        }
        let (at, to) = self.room(u64::from(size), 256);
        // SAFETY: the caller's: bytes the card would read; the room is this long.
        if !unsafe { self.r.space.read(address, to.cast(), u64::from(size)) } {
            return None;
        }
        self.tally.beside += 1;
        self.tally.beside_bytes += u64::from(size);
        let t = &self.r.views.tables;
        let found = (t.va + at, t.short + at);
        self.beside.insert((address, size), found);
        Some(found)
    }

    /// `count` slots of the ring in a row.
    fn ring_slots(&mut self, count: u32) -> u32 {
        debug_assert!(count <= BLOCK);
        if self.ring.1 + count > BLOCK {
            self.ring = (self.r.views.blocks.take(), 0);
        }
        let slot = Views::ring_slot(self.ring.0, self.ring.1);
        self.ring.1 += count;
        slot
    }

    /// Room in the tables' buffer: its place there and where to write.
    fn room(&mut self, bytes: u64, align: u64) -> (u64, *mut u32) {
        debug_assert!(bytes <= PIECE);
        let mut at = self.piece.1.next_multiple_of(align);
        if at + bytes > PIECE {
            self.piece.0 = WORDS + self.r.pieces.take() * PIECE;
            at = 0;
        }
        self.piece.1 = at + bytes;
        let place = self.piece.0 + at;
        (place, (self.r.views.tables.cpu + place as usize) as *mut u32)
    }

    /// Where the words of table `i` lie in the tables' buffer, for a program that wants them so.
    ///
    /// Most programs take a word with a short address as well as a slot's number. `plan` names the entries it takes as a number only, and
    /// `halves` those it wants shown another way: a table with such an entry gets words of its own.
    unsafe fn words(&mut self, n: usize, i: usize, title_slot: u8, packed: bool, plan: &Plan, halves: &[(u8, u32)]) -> u64 {
        let r = self.shared();
        let of_table = |all: &[(u8, u32)]| -> (usize, usize) {
            let from = all.partition_point(|&(s, _)| s < title_slot);
            (from, all[from..].partition_point(|&(s, _)| s == title_slot) + from)
        };
        let ((s0, s1), (h0, h1)) = (of_table(&plan.slot_entries), of_table(halves));
        let (numbers, halves) = (&plan.slot_entries[s0..s1], &halves[h0..h1]);
        if n == 1 {
            for &(_, e) in numbers {
                // SAFETY: the caller's.
                let slot = unsafe { self.slot_of(n, i, e) };
                self.bring(slot);
            }
        }
        let run = self.tables[n][i].run;
        let special = if run != NONE {
            !halves.is_empty() || numbers.iter().any(|&(_, e)| run + e < TITLE && r.views.told_word(run + e, false) & BYTES != 0)
        } else {
            !halves.is_empty() || !numbers.is_empty()
        };
        if run != NONE && !special {
            return Views::table(run, packed);
        }
        let whose = if special { std::ptr::from_ref(plan) as usize ^ halves.as_ptr() as usize } else { 0 };
        if let Some(&(.., at)) = self.tables[n][i].words.iter().find(|w| w.0 == packed && w.1 == whose) {
            return at;
        }
        // SAFETY: the caller's.
        unsafe {
            let last = numbers.last().into_iter().chain(halves.last()).map(|e| e.1 + 1).max().unwrap_or(0);
            let count = if run != NONE {
                self.tally.ready_copied += 1;
                let said = u32::from(get::<u16>(self.tables[n][i].layout + 8));
                if said == 0 { UNSAID.max(last) } else { said.max(last) }
            } else {
                self.tables[n][i].cells.len() as u32
            };
            // (Looked up first: a view made on the way takes room of the ring, not of the words.)
            // (Its memory stays for the next table: there are some 16,000 in a frame.)
            let mut words = std::mem::take(&mut self.scratch);
            words.clear();
            words.reserve(count as usize);
            let views_base = if self.views_first != 0 { self.views_first } else { get::<u64>(r.engine.views) };
            if !special && run == NONE {
                let cells_len = self.tables[n][i].cells.len();
                for e in 0..count {
                    if (e as usize) < cells_len {
                        let cell = self.tables[n][i].cells[e as usize];
                        if !cell.known {
                            let place = cell.record.wrapping_sub(views_base) / 32;
                            if place < u64::from(TITLE) {
                                words.push(r.views.told_word(place as u32, packed));
                                continue;
                            }
                        }
                    }
                    let c = self.cell(n, i, e);
                    let word = if c.short != 0 {
                        c.short
                    } else {
                        let slot = self.slot_of(n, i, e);
                        r.views.word(slot, packed)
                    };
                    words.push(word);
                }
            } else {
                for e in 0..count {
                    let is_half = !halves.is_empty() && halves.binary_search(&(title_slot, e)).is_ok();
                    let is_num = !is_half && !numbers.is_empty() && numbers.binary_search(&(title_slot, e)).is_ok();
                    // Nearly all entries even in a `special` table are plain persistent records: avoid full cell lookup.
                    if !is_half
                        && !is_num
                        && run == NONE
                        && let Some(&Cell { record, known: false, .. }) = self.tables[n][i].cells.get(e as usize)
                    {
                        let place = record.wrapping_sub(views_base) / 32;
                        if place < u64::from(TITLE) {
                            words.push(r.views.told_word(place as u32, packed));
                            continue;
                        }
                    }
                    let c = self.cell(n, i, e);
                    let word = if is_half {
                        let twin = self.ring_slots(1);
                        if c.record != 0 && r.views.twin(twin, c.record) { r.views.slot_word(twin, packed) } else { r.views.slot_word(self.slot_of(n, i, e), packed) }
                    } else if is_num {
                        let copy = if c.va % 256 != 0 { self.beside(n, i, e) } else { None };
                        if let Some((va, size)) = copy {
                            let slot = self.ring_slots(1);
                            r.views.copied(slot, va, size);
                            slot
                        } else {
                            r.views.slot_word(self.slot_of(n, i, e), packed)
                        }
                    } else if c.short != 0 {
                        c.short
                    } else {
                        let slot = self.slot_of(n, i, e);
                        r.views.word(slot, packed)
                    };
                    words.push(word);
                }
            }
            let (at, to) = self.room(u64::from(count.max(1)) * 4, 16);
            std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len());
            self.tally.table_words += u64::from(count);
            self.scratch = words;
            self.tables[n][i].words.push((packed, whose, at));
            at
        }
    }

    /// Sets what one program of a pipeline wants, of what comes out of tables only what comes out of those that `changed`. (The title's own root
    /// arguments and the structures for rays are looked at every time: nothing says whether they are others.)
    #[expect(clippy::too_many_arguments, reason = "all of it is the draw's")]
    unsafe fn stage(&mut self, list: &List, pipe: Pipe, n: usize, roots: &Roots, plan: &Plan, (k, stage): (usize, &StagePlan), quad: u32, changed: u64) {
        let r = self.shared();
        let nothing = r.nothing.va;
        let (_, constants, shader, unordered) = pipe.values();
        // SAFETY: the caller's, all the way down.
        unsafe {
            let all = changed == u64::MAX;
            let mut shifts = if all { 0 } else { self.sets[n].shifts[k] };
            for v in stage.raw_srvs.iter().filter(|v| among(changed, v.slot)) {
                let va = match roots.table_at(v.slot) {
                    Some(i) => self.bytes_of(n, i, v.entry),
                    None => 0,
                };
                shifts = shifts & !shift_bits(v.shift_index) | ((va % 16 / 4) as u32) << (2 * v.shift_index);
                self.set(list, n, v.param, Kind::Shader, if va == 0 { nothing } else { va & !15 });
            }
            for v in &stage.structures {
                let (at, beside) = if r.rays.on() {
                    roots.table_at(v.slot).map_or((r.rays.nothing, None), |i| self.structure_and_beside(n, i, v.entry))
                } else {
                    (nothing, None)
                };
                self.set(list, n, v.param, Kind::Shader, at);
                if let Some(param) = v.places {
                    let places = beside.map_or(nothing, |place| r.rays.pool() + place);
                    self.set(list, n, param, Kind::Unordered, places);
                }
            }
            if let Some(param) = stage.pool.filter(|_| all) {
                self.set(list, n, param, Kind::Unordered, if r.rays.on() { r.rays.pool() } else { nothing });
            }
            for v in stage.cbvs.iter().filter(|v| among(changed, v.slot)) {
                let va = match roots.table_at(v.slot) {
                    Some(i) => match self.bytes_of(n, i, v.entry) {
                        va if va % 256 == 0 => va,
                        _ => self.beside(n, i, v.entry).map_or(0, |(va, _)| va),
                    },
                    None => 0,
                };
                if va == 0 {
                    let c = roots.table_at(v.slot).map(|i| self.cell(n, i, v.entry)).filter(|c| c.record != 0);
                    let says = c.and_then(|c| Views::constants_at(c.record));
                    // (The engine has records that say there are none.)
                    if !matches!(says, Some((0, _) | (_, 0))) && !c.is_some_and(|c| r.engine.no_constants(c.record as usize)) {
                        r.why_of("a program's constants that are nowhere", || format!("entry {} of table {}: {:?} says {}", v.entry, v.slot, c.map(|c| (c.slot, c.short)), r.of_record(c.map_or(0, |c| c.record))));
                    }
                }
                self.set(list, n, v.param, Kind::Constants, if va == 0 { nothing } else { va });
            }
            for (views, (first, count), values, kind) in
                [(&stage.root_srvs, roots.shader, shader, Kind::Shader), (&stage.root_uavs, roots.unordered, unordered, Kind::Unordered)]
            {
                for v in views {
                    let i = v.slot.wrapping_sub(first);
                    let mut va = 0;
                    if i < count {
                        let address = r.space.title_address(ctx!(self, values + 8 * usize::from(i)));
                        self.reach("a root address", address, 4);
                        va = r.space.va(address);
                    }
                    self.set(list, n, v.param, kind, if va == 0 { nothing } else { va });
                }
            }
            if all && !stage.root_cbvs.is_empty() {
                r.why("a root constant view of the title's");
                stage.root_cbvs.iter().for_each(|v| self.set(list, n, v.param, Kind::Constants, nothing));
            }
            for run in stage.srvs.iter().chain(&stage.uavs) {
                if !all && run.slot_mask != u64::MAX && (changed & run.slot_mask) == 0 {
                    continue;
                }
                let (slot, of_run) = self.run(n, roots, run, &stage.halves);
                if !all {
                    shifts &= !run.views.iter().fold(0, |bits, (_, v)| bits | shift_bits(v.shift_index));
                }
                shifts |= of_run;
                self.set(list, n, run.param, Kind::Views, r.views.card(slot).ptr);
            }
            if let Some(kept) = self.sets[n].shifts.get_mut(k) {
                *kept = shifts;
            }
            for s in stage.samplers.iter().filter(|_| all) {
                // (All of them name the engine's sampler heap itself, by number.)
                if s.slot != 0xff {
                    r.why("samplers out of a table");
                }
                self.set(list, n, s.param, Kind::Views, r.views.sampler_card(s.first).ptr);
            }
            let Some(w) = &stage.words else { return };
            let set = match w.at {
                WordsAt::Constants { param } if !all => self.sets[n].words_at(param),
                _ => None,
            };
            let kept = set.is_some();
            let mut words = set.unwrap_or([0; 64]);
            for &(i, from) in &w.from {
                let word = match from {
                    Source::Constant { dword, .. } => ctx!(self, constants + 4 * dword as usize),
                    // (It is still there from the last time.)
                    Source::Table { slot, .. } if kept && !among(changed, slot) => continue,
                    Source::Table { slot, packed } => match roots.table_at(slot) {
                        Some(i) => (self.words(n, i, slot, packed, plan, &stage.halves) * 8) as u32,
                        None => {
                            r.why("a program wants a table the engine's layout does not have");
                            0
                        }
                    },
                    Source::Zero | Source::FirstGroupX => 0,
                    Source::One => 1,
                    Source::Address { slot, entry, high } => {
                        let at = roots.table_at(slot).and_then(|i| self.structure_named(n, i, entry)).unwrap_or(0);
                        if high { (at >> 32) as u32 } else { at as u32 }
                    }
                    Source::QuadMask => quad,
                    Source::RawShifts => shifts,
                    Source::Other(what) => {
                        r.why(&format!("a program wants a word of kind {what:#x}"));
                        0
                    }
                };
                if let Some(to) = words.get_mut(i as usize) {
                    *to = word;
                }
            }
            let words = &words[..(w.count as usize).min(64)];
            match w.at {
                WordsAt::Constants { param } => {
                    if self.sets[n].has(param, words) {
                        return;
                    }
                    if n == 0 {
                        if !self.batch_suppress {
                            list.SetGraphicsRoot32BitConstants(param, words);
                        }
                    } else {
                        list.SetComputeRoot32BitConstants(param, words);
                    }
                }
                WordsAt::View { param } => {
                    let was_bound = self.sets[n].values[param as usize] != u64::MAX;
                    if self.sets[n].has(param, words) && was_bound {
                        return;
                    }
                    let (at, to) = self.room(256, 256);
                    std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len());
                    self.set(list, n, param, Kind::Constants, r.views.tables.va + at);
                }
            }
        }
    }

    /// The first of the slots with a run of views: the view's own where it is one, else copies in the ring. And the bits of
    /// [`Source::RawShifts`] that belong to the raw views among them: their descriptors begin on 16 bytes, the program adds the rest.
    unsafe fn run(&mut self, n: usize, roots: &Roots, run: &Run, halves: &[(u8, u32)]) -> (u32, u32) {
        let r = self.shared();
        let shift = |v: &super::plan::TableView, slot: u32| if v.shift_index < 16 { r.views.shift(slot) << (2 * v.shift_index) } else { 0 };
        // SAFETY: the caller's.
        unsafe {
            if let (1, [(0, v)]) = (run.count, &run.views[..])
                && halves.binary_search(&(v.slot, v.entry)).is_err()
            {
                return match roots.table_at(v.slot) {
                    Some(i) => {
                        let slot = self.slot_of(n, i, v.entry);
                        self.bring(slot);
                        (slot, shift(v, slot))
                    }
                    None => (NULL, 0),
                };
            }
            let stamps = [0, 1, 2, 3].map(|i| self.tables[n][i].stamp);
            let key = (std::ptr::from_ref(run) as usize, stamps);
            if let Some(&known) = self.runs.get(&key) {
                self.tally.runs_kept += 1;
                return known;
            }
            /// Nearly all runs are shorter: those take no memory of the heap's.
            const SHORT: usize = 64;
            let (mut few, mut many);
            let from: &mut [u32] = if run.count as usize <= SHORT {
                few = [NULL; SHORT];
                &mut few[..run.count as usize]
            } else {
                many = vec![NULL; run.count as usize];
                &mut many
            };
            let mut shifts = 0;
            for (place, v) in &run.views {
                let Some(i) = roots.table_at(v.slot) else { continue };
                let mut slot = self.slot_of(n, i, v.entry);
                self.bring(slot);
                if halves.binary_search(&(v.slot, v.entry)).is_ok() {
                    let (twin, record) = (self.ring_slots(1), self.cell(n, i, v.entry).record);
                    if record != 0 && r.views.twin(twin, record) {
                        slot = twin;
                    }
                }
                if let Some(f) = from.get_mut(*place as usize) {
                    *f = slot;
                }
                shifts |= shift(v, slot);
            }
            if from.windows(2).all(|w| w[1] == w[0] + 1) {
                self.tally.runs_in_place += 1;
                self.runs.insert(key, (from[0], shifts));
                return (from[0], shifts);
            }
            if let Some(first) = self.copies.get(from) {
                self.tally.runs_again += 1;
                self.runs.insert(key, (first, shifts));
                return (first, shifts);
            }
            let first = self.ring_slots(run.count);
            // Collect contiguous source sub-runs and copy them in a single batched CopyDescriptors call.
            let mut sub_stack = [(0u32, 0u32); SHORT];
            let mut sub_heap = Vec::new();
            let mut n_sub = 0usize;
            let mut at = 0usize;
            while at < from.len() {
                let same = (1..from.len() - at).take_while(|&k| from[at + k] == from[at] + k as u32).count() + 1;
                if n_sub < SHORT {
                    sub_stack[n_sub] = (from[at], same as u32);
                } else {
                    if sub_heap.is_empty() {
                        sub_heap.extend_from_slice(&sub_stack);
                    }
                    sub_heap.push((from[at], same as u32));
                }
                n_sub += 1;
                at += same;
            }
            let sub_slice = if sub_heap.is_empty() { &sub_stack[..n_sub] } else { &sub_heap };
            r.views.copy_runs(first, sub_slice, run.count);
            self.tally.runs += 1;
            self.copies.insert(from, first);
            self.runs.insert(key, (first, shifts));
            (first, shifts)
        }
    }
}

/// Counts why and gives nothing.
fn why<T>(r: &Renderer, why: &str) -> Option<T> {
    r.why(why);
    None
}

/// A list of rectangles as the pipeline draws them.
fn rectangles(how: Rectangles, work: Work) -> Option<Work> {
    match (how, work) {
        (Rectangles::GeometryStage, w) => Some(w),
        _ => None,
    }
}

#[cfg(test)]
#[path = "recorder_tests.rs"]
mod tests;
