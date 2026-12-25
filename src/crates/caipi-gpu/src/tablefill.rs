//! Descriptor tables as the title describes them: what a table bound by
//! address holds, told where the title makes it.
//!
//! The title's unit is the fill. A flush that needs a table allocates it in
//! the context's transient page, fills it whole in one call
//! (`descriptor_table_fill`, `cctx_descriptor_table_fill_impl`: the table's
//! address and its layout) and binds it in the same call, on the same
//! thread. Nothing writes the table after the fill, and a table bound again
//! with no fill is the same table: the title forgets its cached tables at
//! every list begin and kick.
//! The front end detours both fill functions; after the
//! title's own fill each leaves a note for its thread ([`filled`]), which
//! the bind call of that very address takes ([`noted`]).
//!
//! The persistent tables of the title's global blocks are bound by address
//! with no fill before the bind. Each is a table object made once at the
//! title's init with its address and its layout (the same layout type), and
//! the objects stand in one array of the title's, read here once the title
//! has made them ([`persistent`]). Their entries are written only through
//! the device's `CopyDescriptorsSimple` (`crate::descriptor::copy_simple`),
//! which tells each write here ([`written`]): a table's count of writes is
//! what a list built from it stands under.
//!
//! A bind call's address is so described in one of two ways or not at all
//! ([`Described`]); the lists made from a description are `crate::draw`'s
//! (`State::table_lists`), which drops a draw that reads a table nothing
//! described: there is no derivation from title memory to fall back on.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// What describes a table bound by address.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Described {
    /// Nothing: not the table of the thread's last fill, not a persistent
    /// table.
    #[default]
    None,
    /// The table of a fill, with the layout the fill was given (title data,
    /// `title_desc_table_layout`).
    Transient(u64),
    /// Persistent table `i` of the title's array.
    Persistent(u32),
}

/// An entry's class in a layout: its run of words (shader resource views,
/// unordered access views, constant buffer views), in the order the title
/// lays them out. An entry of [`entries`] is its index in the table with
/// the class at [`CLASS_SHIFT`].
pub(crate) const SRV: u32 = 0;
pub(crate) const UAV: u32 = 1;
pub(crate) const CBV: u32 = 2;
pub(crate) const CLASS_SHIFT: u32 = 16;
/// The entry's index in the table.
pub(crate) const INDEX: u32 = 0xFFFF;

thread_local! {
    /// The thread's last fill no bind has taken: the table's address and
    /// its layout (0: none).
    static NOTE: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// The title has filled the table at `table` (its CPU address, which is the
/// address its bind passes: the layer's heaps have one address for the CPU
/// and the GPU) whole, as `layout` lays it out. Called by the front end's
/// detour of each fill function after the function returned, on the thread
/// that filled; a fill with no bind after it (a table of no slots on a
/// compute flush) leaves a note the next fill replaces.
///
/// The transient fill reads the shader resource views' words by the count
/// at +11 and the unordered access views' by +13; the persistent tables'
/// writer adds +10 and +12 to those runs. A transient layout with either
/// set would be read in the wrong words by the title's own fill: counted,
/// and the first said.
pub fn filled(table: u64, layout: u64) {
    add(N::Fills, 1);
    if layout != 0 {
        // SAFETY: the layout the title's fill has just read, title data.
        let [a, b] = unsafe { [((layout + 10) as *const u8).read(), ((layout + 12) as *const u8).read()] };
        if a | b != 0 {
            add(N::OddLayouts, 1);
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::warn!(
                    layout = format_args!("{layout:#x}"),
                    "descriptor tables: a transient table's layout has bytes +10 or +12 set, which its fill does not read \
                     (said once; counted)"
                )
            });
        }
    }
    NOTE.set((table, layout));
}

/// The layout of the calling thread's last fill, if it filled the table at
/// `table`, which the thread binds now: the note is taken. A table with a
/// note is a table just filled, whatever was bound at its address before.
pub(crate) fn noted(table: u64) -> Option<u64> {
    let (at, layout) = NOTE.get();
    (at == table && layout != 0).then(|| {
        NOTE.set((0, 0));
        layout
    })
}

/// What describes `table`, bound with no fill of the calling thread's
/// before it: the persistent table at that address, else nothing.
pub(crate) fn unfilled(table: u64) -> Described {
    persistent().and_then(|p| p.at(table)).map_or(Described::None, Described::Persistent)
}

/// The size in slots of the table `described` describes, with its entries
/// put into `out` (each its index in the table, its class at
/// [`CLASS_SHIFT`]), read from its layout now. None for no description or
/// no layout. An entry at or past the table's size is left out (said once).
pub(crate) fn entries(described: Described, out: &mut Vec<u32>) -> Option<u32> {
    let (layout, persistent) = match described {
        Described::None => return None,
        Described::Transient(layout) => (layout, false),
        Described::Persistent(i) => (*persistent()?.layouts.get(i as usize)?, true),
    };
    if layout == 0 {
        return None;
    }
    let byte = |at: u64| -> u32 {
        // SAFETY: a layout the title's fill or table object names, title
        // data that lives as long as the program or the object using it.
        u32::from(unsafe { ((layout + at) as *const u8).read() })
    };
    // SAFETY: as above, its slot count.
    let count = u32::from(unsafe { ((layout + 8) as *const u16).read_unaligned() });
    // The runs as the title's code that fills such a table reads them.
    let runs = if persistent {
        [(SRV, byte(10) + byte(11)), (UAV, byte(12) + byte(13)), (CBV, byte(15))]
    } else {
        [(SRV, byte(11)), (UAV, byte(13)), (CBV, byte(15))]
    };
    let mut at = layout + 24;
    out.reserve(runs.iter().map(|r| r.1 as usize).sum());
    for (class, n) in runs {
        for _ in 0..n {
            // SAFETY: as above, the layout's words.
            let word = unsafe { (at as *const u32).read_unaligned() };
            at += 4;
            let k = word >> 16 & 0x3FF;
            if k >= count {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::warn!(
                        layout = format_args!("{layout:#x}"),
                        k,
                        count,
                        "descriptor tables: a layout names an entry past the table's size; left out (said once)"
                    )
                });
                continue;
            }
            out.push(k | class << CLASS_SHIFT);
        }
    }
    Some(count)
}

/// The front end's place of the title's array of persistent table objects
/// ([`persistent_tables`]): the array's address, its count, the address of
/// the byte that says they are made, and in an object the offsets of the
/// layout pointer and of the table's address.
static OBJECTS: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];

/// Where the title keeps its persistent tables: `count` pointers from
/// `array` to table objects, each with its layout pointer at `layout_at`
/// (the low two bits the table's root index) and its table's address at
/// `table_at`; an object is null for a block that has no layout. The title
/// makes them all in one call at its init and then sets the byte at `made`:
/// the array is read once that byte is set. Called by the front end before
/// the title runs.
pub fn persistent_tables(array: usize, count: usize, made: usize, layout_at: usize, table_at: usize) {
    for (slot, value) in OBJECTS.iter().zip([array, count, made, layout_at, table_at]) {
        slot.store(value, Relaxed);
    }
}

/// One persistent table.
struct Table {
    start: u64,
    end: u64,
    index: u32,
}

/// The persistent tables, by address, and by its index in the title's
/// array each one's layout (0: no table there) and count of writes.
struct Persistent {
    tables: Vec<Table>,
    layouts: Box<[u64]>,
    writes: Box<[AtomicU64]>,
    /// Per table, the title's rewrites of it as a global block's table
    /// under way (the low bits) and ended (in units of [`REWRITE_DONE`]):
    /// [`rewrite_writing`], [`rewrite_settled`].
    rewrites: Box<[AtomicU64]>,
    /// The first table's start and the last one's end.
    low: u64,
    high: u64,
}

impl Persistent {
    /// The index of the table that begins at `table`.
    fn at(&self, table: u64) -> Option<u32> {
        let i = self.tables.partition_point(|t| t.start < table);
        self.tables.get(i).filter(|t| t.start == table).map(|t| t.index)
    }
}

static PERSISTENT: OnceLock<Persistent> = OnceLock::new();

/// The persistent tables, read from the title's array once the title has
/// made its objects; none before (or without the front end's place of it).
fn persistent() -> Option<&'static Persistent> {
    if let Some(p) = PERSISTENT.get() {
        return Some(p);
    }
    let [array, count, made, layout_at, table_at] = OBJECTS.each_ref().map(|a| a.load(Relaxed));
    // SAFETY: a byte of the title's image, which the front end placed.
    if array == 0 || count == 0 || made == 0 || unsafe { (made as *const u8).read_volatile() } == 0 {
        return None;
    }
    let mut tables = Vec::with_capacity(count);
    let mut layouts = vec![0u64; count].into_boxed_slice();
    for i in 0..count {
        // SAFETY: the title's array of `count` pointers, in its image.
        let object = unsafe { ((array + 8 * i) as *const usize).read_volatile() };
        if object == 0 {
            continue;
        }
        // SAFETY: a table object the title made, which lives until its
        // shutdown.
        let (layout, start) = unsafe {
            (((object + layout_at) as *const u64).read() & !3, ((object + table_at) as *const u64).read())
        };
        if layout == 0 || start == 0 {
            continue;
        }
        // SAFETY: the object's layout, title data.
        let slots = u64::from(unsafe { ((layout + 8) as *const u16).read_unaligned() });
        layouts[i] = layout;
        tables.push(Table { start, end: start + 32 * slots, index: i as u32 });
    }
    tables.sort_by_key(|t| t.start);
    let (low, high) = (tables.first().map_or(0, |t| t.start), tables.iter().map(|t| t.end).max().unwrap_or(0));
    let writes = (0..count).map(|_| AtomicU64::new(0)).collect();
    let rewrites = (0..count).map(|_| AtomicU64::new(0)).collect();
    let p = PERSISTENT.get_or_init(|| Persistent { tables, layouts, writes, rewrites, low, high });
    tracing::debug!(
        tables = p.tables.len(),
        "descriptor tables: the persistent ones read from the title's table objects, {:#x} to {:#x}",
        p.low,
        p.high
    );
    Some(p)
}

/// The count of writes into persistent table `i` so far.
pub(crate) fn writes(i: u32) -> u64 {
    PERSISTENT.get().and_then(|p| p.writes.get(i as usize)).map_or(0, |w| w.load(Relaxed))
}

/// The device wrote the view descriptors `[dst, dst + len)` (bytes): each
/// persistent table it meets has its count of writes moved.
pub(crate) fn written(dst: u64, len: u64) {
    let Some(p) = PERSISTENT.get() else {
        return;
    };
    let end = dst + len;
    if end <= p.low || dst >= p.high {
        return;
    }
    // Tables are disjoint: from the last that begins at or before `dst`.
    let from = p.tables.partition_point(|t| t.start <= dst).saturating_sub(1);
    for t in p.tables[from..].iter().take_while(|t| t.start < end) {
        if t.end > dst {
            p.writes[t.index as usize].fetch_add(1, Relaxed);
            if REWRITING.get() == 0 {
                REWRITE_COUNTS[4].fetch_add(1, Relaxed);
            }
        }
    }
}

/// A rewrite in a table's word of [`Persistent::rewrites`]: the rewrites
/// under way count below this, those ended in units of it.
const REWRITE_DONE: u64 = 1 << 16;

/// Spins of a draw waiting out a rewrite of the table it reads before it
/// sleeps until the rewrite's end wakes it ([`rewrite_settled`]).
const REWRITE_SPINS: u32 = 1024;

/// Threads asleep in [`rewrite_settled`]: a rewrite's end wakes them only
/// when there are some.
static REWRITE_WAITERS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Rewrites ended, those of them that wrote no persistent table, draws that
/// waited for a rewrite of the table they read, tables counted as under a
/// rewrite, and writes into persistent tables outside any rewrite (no
/// reading is told of those) ([`rewrite_said`]).
static REWRITE_COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

thread_local! {
    /// The thread's rewrite of a global block's table under way (its depth,
    /// [`rewrite_begin`]) and the persistent tables it has written so far.
    static REWRITING: Cell<u32> = const { Cell::new(0) };
    static REWRITTEN: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The title begins rewriting a global block's table on this thread (its
/// bind function, the front end's `global_table_bound`, through
/// `crate::list::thin_drain`): each persistent table its writes meet from
/// now on ([`rewrite_writing`]) is under rewrite until [`rewrite_end`], and
/// a draw being translated that reads one waits for it or reads it again.
/// A table the rewrite does not write is read meanwhile as before it.
pub(crate) fn rewrite_begin() {
    REWRITING.set(REWRITING.get() + 1);
}

/// The rewrite begun on this thread ([`rewrite_begin`]) ended: each table
/// it wrote is no longer under it, and the draws waiting to read one go on.
pub(crate) fn rewrite_end() {
    use std::sync::atomic::Ordering::SeqCst;
    let depth = REWRITING.get().saturating_sub(1);
    REWRITING.set(depth);
    if depth != 0 {
        return;
    }
    let wrote = REWRITTEN.with(|r| {
        let mut r = r.borrow_mut();
        let wrote = !r.is_empty();
        REWRITE_COUNTS[3].fetch_add(r.len() as u64, Relaxed);
        if let Some(p) = PERSISTENT.get() {
            for i in r.drain(..) {
                let Some(w) = p.rewrites.get(i as usize) else {
                    continue;
                };
                // The table's words are stored before the rewrite counts ended.
                w.fetch_add(REWRITE_DONE - 1, SeqCst);
                if REWRITE_WAITERS.load(SeqCst) > 0 {
                    crate::fence::wake_address(std::ptr::from_ref(w).cast());
                }
            }
        }
        r.clear();
        wrote
    });
    let none = if wrote { 0 } else { REWRITE_COUNTS[1].fetch_add(1, Relaxed) + 1 };
    let ended = REWRITE_COUNTS[0].fetch_add(1, Relaxed) + 1;
    if ended.is_power_of_two() || none.is_power_of_two() {
        rewrite_said();
    }
}

/// The device is about to write the view descriptors `[dst, dst + len)`
/// (bytes; `crate::descriptor::copy_simple`, the only writer of the
/// persistent tables): on a thread rewriting a global block's table
/// ([`rewrite_begin`]), each persistent table they meet is counted as under
/// that rewrite before the first of its words is stored.
pub(crate) fn rewrite_writing(dst: u64, len: u64) {
    if REWRITING.get() == 0 {
        return;
    }
    let Some(p) = persistent() else {
        return;
    };
    let end = dst + len;
    if end <= p.low || dst >= p.high {
        return;
    }
    let from = p.tables.partition_point(|t| t.start <= dst).saturating_sub(1);
    REWRITTEN.with(|r| {
        let mut r = r.borrow_mut();
        for t in p.tables[from..].iter().take_while(|t| t.start < end) {
            if t.end > dst && !r.contains(&t.index) {
                p.rewrites[t.index as usize].fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                r.push(t.index);
            }
        }
    });
    // The counts are seen before any of the words that follow.
    std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
}

/// Before a draw reads persistent table `i`: once no rewrite of that table
/// is under way, the count of its rewrites ended, which [`rewrite_met`]
/// compares after the reading. A rewrite of another table is not waited
/// for. A rewrite is short (the title's bind function writing its table):
/// the draw spins, then sleeps until the rewrite's end wakes it (1 ms at
/// most a time), rather than giving its processor to the title's threads
/// and queueing behind them.
pub(crate) fn rewrite_settled(i: u32) -> u64 {
    use std::sync::atomic::Ordering::{Acquire, SeqCst};
    let Some(w) = PERSISTENT.get().and_then(|p| p.rewrites.get(i as usize)) else {
        return 0;
    };
    // A thread inside a rewrite of its own waits for none: it may be the
    // one that writes the table (what it reads counts as torn).
    if REWRITING.get() != 0 {
        return w.load(Acquire);
    }
    let mut spins = 0u32;
    let mut waited = false;
    loop {
        let v = w.load(Acquire);
        if v.is_multiple_of(REWRITE_DONE) {
            if waited {
                let n = REWRITE_COUNTS[2].fetch_add(1, Relaxed) + 1;
                if n.is_power_of_two() {
                    rewrite_said();
                }
            }
            return v;
        }
        waited = true;
        if spins < REWRITE_SPINS {
            spins += 1;
            std::hint::spin_loop();
            continue;
        }
        REWRITE_WAITERS.fetch_add(1, SeqCst);
        let cur = w.load(SeqCst);
        if !cur.is_multiple_of(REWRITE_DONE) {
            // SAFETY: `w` (a table's word, which lives as long as the
            // program) and `cur` are live, aligned 8-byte values.
            unsafe {
                crate::fence::wait_on_address(std::ptr::from_ref(w).cast(), std::ptr::from_ref(&cur).cast(), 8, 1);
            }
        }
        REWRITE_WAITERS.fetch_sub(1, SeqCst);
    }
}

/// Whether a rewrite of persistent table `i` was under way or ended since
/// [`rewrite_settled`] gave `at`: what the draw read of the table may be
/// torn, and it reads it again.
pub(crate) fn rewrite_met(i: u32, at: u64) -> bool {
    // The table's words are read before its count.
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    PERSISTENT
        .get()
        .and_then(|p| p.rewrites.get(i as usize))
        .is_some_and(|w| w.load(std::sync::atomic::Ordering::SeqCst) != at)
}

/// The counts of rewrites, said when one of them reaches a power of two.
fn rewrite_said() {
    let [ended, none, waits, tables, outside] = REWRITE_COUNTS.each_ref().map(|c| c.load(Relaxed));
    tracing::info!(
        ended,
        wrote_no_table = none,
        draws_waited = waits,
        tables_marked = tables,
        writes_outside = outside,
        "descriptor tables: rewrites of global blocks' tables so far, those that wrote no persistent table, draws \
         that waited for a rewrite of the table they read, tables marked as under one, and writes into persistent \
         tables outside any rewrite (CAIPI_REWRITE_LOCK off)"
    );
}

/// What is counted of tables' lists, since the start.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum N {
    /// Fills noted ([`filled`]).
    Fills,
    /// Lists built, of transient and of persistent tables, and the entries
    /// in them.
    BuiltTransient,
    BuiltPersistent,
    /// Of the transient ones, those made from what the thread that filled
    /// the table told of it (`crate::told`).
    Told,
    /// Of those, the ones whose staged views were looked up again, as a slot
    /// had moved since the fill.
    ToldMoved,
    Entries,
    /// Of those entries, the ones named by their bytes' place in the heap
    /// view (`crate::draw`'s `bytes_word`); and the views made of such
    /// bytes at a bind, for a stage whose program takes the entry's word as
    /// a slot alone, and those of them for a program that takes every entry
    /// of the table so (a replacement shader, a table reached at a place
    /// the code computes); and the views of such bytes whose slot the list
    /// had made already (`CAIPI_BYTE_VIEWS_CACHE`), made readable only.
    Bytes,
    ByteViews,
    ByteViewsEvery,
    ByteViewsReused,
    /// Binds that found their table's list standing with nothing owed by
    /// the entries their stage reads, and of them those with no entry of
    /// the list owed (no entry read).
    Found,
    Skipped,
    /// Binds that made entries their stage reads readable, and those
    /// entries.
    Worked,
    WorkedEntries,
    /// Standing lists whose entries were taken again (a record's staged
    /// slot may have moved), whose entries' work became owed again (the
    /// host list's bits of buffer views or of texture views emptied), and
    /// whose entries of buffer objects' copies' work did (a write lock on
    /// an object opened).
    Retaken,
    Emptied,
    Opened,
    /// Lists copied forward into the scratch chunk a bind reads.
    Copied,
    /// Transient lists built from the list of the fill before at their
    /// root slot (`crate::draw`'s `State::stand`): those lists, the entries
    /// they carried from it, and the lists that kept its place (no word
    /// changed).
    Carries,
    Carried,
    CarriesInPlace,
    /// Of the entries of the lists built, not carried: those the stage whose
    /// bind builds the list reads.
    EntriesRead,
    /// Views of per-frame memory made at a bind, and views of placed memory
    /// made at a bind and kept by address (`crate::descriptor::stage`).
    FrameViewsAtBind,
    PlacedViewsKept,
    /// Constants outside the fed heap named by a slot the list had made for
    /// them (`crate::draw`'s `ConstantViews`).
    ConstantsAgain,
    /// Diagnostics builds' check: carried entries
    /// whose word was found again as a build finds it, and those found
    /// another.
    #[cfg(feature = "diagnostics")]
    CarryCompared,
    #[cfg(feature = "diagnostics")]
    CarryDifferent,
    /// Of the carried words a build finds another for, not counted
    /// different: a slot of a set of views of per-frame memory that ended
    /// (the list's word shows the same view until the list ends).
    #[cfg(feature = "diagnostics")]
    CarrySetEnded,
    /// Root arguments at a bind (`crate::draw`'s `Sent`): tables, views and
    /// blocks of constants sent to the host list, and those not sent as the
    /// list had them.
    RootTables,
    RootTablesSame,
    RootViews,
    RootViewsSame,
    RootConstants,
    RootConstantsSame,
    /// Draws and dispatches dropped for a table nothing described.
    Dropped,
    /// Fills whose layout has +10 or +12 set.
    OddLayouts,
}

/// What lists met of staged views by their slots alone (`CAIPI_CPU_PACK`,
/// `crate::draw`'s `State::meet`), and what the entries told late were:
/// counted together by [`Met`], behind the counts of [`N`].
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum M {
    /// By what the view asks of a list (`crate::descriptor::stage::Needs`),
    /// answered with no look at its record: nothing; the fed heap held; a
    /// copy held; a buffer object's copy; a texture's use noted, for as long
    /// as it stands; noted at every use.
    Nothing,
    Fed,
    Held,
    Object,
    Texture,
    TextureEach,
    /// Of all of those, the ones answered for a later stage of the pipeline.
    Ahead,
    /// Left to the stage that reads them.
    Left,
    /// Refused: read by the stage, and the view is asked.
    Asked,
    /// Read by the stage, and the view the slot lends is asked; and of the
    /// copies held ([`M::Held`]), those of views shaders write through.
    Lent,
    HeldWritten,
    /// Entries told late: whole constants outside the fed heap; views of
    /// table entries, and of entries of placed memory, not made or ended;
    /// views named by their record's words alone, and those of them whose
    /// slot the list had; anything else.
    LateConstants,
    LateEntry,
    LatePlaced,
    LateWords,
    LateAgain,
    LateOther,
    /// The check: answers compared with what the way through the view does,
    /// those whose view answers no more, those whose record is shown by
    /// another slot by now, those that differ.
    Compared,
    Gone,
    Elsewhere,
    Different,
}

const METS: usize = M::Different as usize + 1;
/// Where [`M`]'s counts begin, behind [`N`]'s.
const MET: usize = N::OddLayouts as usize + 1;

const COUNTS: usize = MET + METS;

static TOTAL: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// A thread's counts not yet in [`TOTAL`], and how many were added since
/// they last went there.
struct Local {
    counts: [Cell<u64>; COUNTS],
    adds: Cell<u32>,
}

thread_local! {
    static LOCAL: Local = const { Local { counts: [const { Cell::new(0) }; COUNTS], adds: Cell::new(0) } };
}

/// A thread's counts go to the total after this many additions.
const TOGETHER: u32 = 256;

/// Counts of [`M`] of one table's bind, added together ([`met`]).
#[derive(Default)]
pub(crate) struct Met([u32; METS]);

impl Met {
    #[inline]
    pub(crate) fn add(&mut self, m: M) {
        self.0[m as usize] += 1;
    }
}

/// Counts what a table's bind met, as [`add`] does.
pub(crate) fn met(counts: &Met) {
    if !counted() {
        return;
    }
    LOCAL.with(|l| {
        for (c, &by) in l.counts[MET..].iter().zip(&counts.0) {
            if by != 0 {
                c.set(c.get() + u64::from(by));
            }
        }
        l.added();
    });
}

/// Whether anything prints the counts.
#[inline]
fn counted() -> bool {
    cfg!(feature = "diagnostics") || crate::cardzones::times() || crate::lean::measured() || crate::pack::measured()
}

impl Local {
    /// Counts were added: the thread's go to the total once in [`TOGETHER`].
    fn added(&self) {
        self.adds.set(self.adds.get() + 1);
        if self.adds.get() == TOGETHER {
            self.adds.set(0);
            for (total, mine) in TOTAL.iter().zip(&self.counts) {
                match mine.replace(0) {
                    0 => {}
                    v => {
                        total.fetch_add(v, Relaxed);
                    }
                }
            }
        }
    }
}

/// Counts `by` of `n`. The recording threads count at every bind of every
/// table, so each counts for itself and adds to the total [`TOGETHER`] at a
/// time (a report is short of what its threads still hold: under that many
/// additions each); and only where a report is printed (a diagnostics
/// build, or with the card's time). What is rare and says a premise is
/// wrong is counted at once, always.
pub(crate) fn add(n: N, by: u64) {
    if matches!(n, N::Dropped | N::OddLayouts) {
        TOTAL[n as usize].fetch_add(by, Relaxed);
        return;
    }
    if !counted() {
        return;
    }
    LOCAL.with(|l| {
        let c = &l.counts[n as usize];
        c.set(c.get() + by);
        l.added();
    });
}

/// The counts since the last call with `seen`, per frame.
fn since(seen: &Mutex<[u64; COUNTS]>, frames: f64) -> [f64; COUNTS] {
    let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
    std::array::from_fn(|i| {
        let now = TOTAL[i].load(Relaxed);
        let n = now.wrapping_sub(seen[i]);
        seen[i] = now;
        n as f64 / frames
    })
}

/// The counts as a report's text.
fn text(v: &[f64; COUNTS]) -> String {
    let at = |n: N| v[n as usize];
    format!(
        "{:.0} fills noted; lists built {:.0} of transient tables, {:.0} of persistent ones ({:.0} entries, {:.0} of \
         them views named by their bytes' place in the heap view; {:.1} views made of such bytes for a stage whose program \
         takes the entry as a slot alone, {:.1} of them for a program that takes every entry of the table so, {:.1} more \
         whose slot the list had made already); binds of a standing list: {:.0} with nothing owed by the entries their stage reads ({:.0} of them with no entry of the \
         list owed: none read), {:.0} that made {:.0} entries readable; {:.0} standing lists taken again (a staged slot \
         may have moved), {:.0} with their entries' work owed again (bits emptied), {:.0} with their buffer objects' \
         entries' work owed again (a write lock on an object opened); {:.1} lists copied forward into a bind's scratch \
         chunk; {:.1} draws or dispatches dropped for a table nothing described; {:.1} fills whose layout has +10 or +12 \
         set; {:.0} transient lists built from the list of the fill before at their root slot, {:.0} entries carried \
         from it, {:.0} of those lists in its place (no word changed); root arguments at a bind, sent and not sent as \
         the host list had them: tables {:.0} and {:.0}, views {:.0} and {:.0}, blocks of constants {:.0} and {:.0}{}",
        at(N::Fills),
        at(N::BuiltTransient),
        at(N::BuiltPersistent),
        at(N::Entries),
        at(N::Bytes),
        at(N::ByteViews),
        at(N::ByteViewsEvery),
        at(N::ByteViewsReused),
        at(N::Found),
        at(N::Skipped),
        at(N::Worked),
        at(N::WorkedEntries),
        at(N::Retaken),
        at(N::Emptied),
        at(N::Opened),
        at(N::Copied),
        at(N::Dropped),
        at(N::OddLayouts),
        at(N::Carries),
        at(N::Carried),
        at(N::CarriesInPlace),
        at(N::RootTables),
        at(N::RootTablesSame),
        at(N::RootViews),
        at(N::RootViewsSame),
        at(N::RootConstants),
        at(N::RootConstantsSame),
        carry_check_text(v),
    )
}

/// The check's counts, for [`text`].
fn carry_check_text(_v: &[f64; COUNTS]) -> String {
    #[cfg(feature = "diagnostics")]
    return format!(
        "; check: {:.0} carried words compared with the word a build finds, {:.3} different, {:.3} more a slot of \
         an ended set of views of per-frame memory",
        _v[N::CarryCompared as usize],
        _v[N::CarryDifferent as usize],
        _v[N::CarrySetEnded as usize],
    );
    #[cfg(not(feature = "diagnostics"))]
    String::new()
}

/// The diagnostics report's line (`crate::descriptor::host::drawstat`).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    static SEEN: Mutex<[u64; COUNTS]> = Mutex::new([0; COUNTS]);
    tracing::debug!("  descriptor tables from the title's fills per frame: {}", text(&since(&SEEN, frames)));
}

/// The counts of a turn of `CAIPI_TRANSLATOR_LEAN=alternate` (`crate::lean`).
pub(crate) struct Turn([f64; COUNTS]);

/// The counts since the last call.
pub(crate) fn turn() -> Turn {
    static SEEN: Mutex<[u64; COUNTS]> = Mutex::new([0; COUNTS]);
    Turn(since(&SEEN, 1.0))
}

impl Turn {
    /// The turn's counts a frame, `frames` being its frames.
    pub(crate) fn text(&self, frames: f64) -> String {
        let at = |n: N| self.0[n as usize] / frames;
        let met = |m: M| self.0[MET + m as usize] / frames;
        format!(
            "{:.0} lists built ({:.0} told, {:.0} of them looked up again) with {:.0} entries, {:.0} carried, {:.0} named by their bytes' place, {:.0} found \
             anew that the stage reads; {:.0} entries made readable later; {:.0} views of bytes made for a stage that \
             takes a slot alone, {:.0} more whose slot the list had; staged views met by their slot: {:.0} ask nothing, {:.0} the \
             fed heap held, {:.0} a copy held, {:.0} a buffer object's, {:.0} a texture's use noted, {:.0} noted at every use ({:.0} \
             of these for a later stage), {:.0} left to the stage that reads them, {:.0} refused and looked up; found late: {:.0} \
             constants, {:.0} views of table entries, {:.0} of entries of placed memory, {:.0} named by their words ({:.0} of \
             them met again), {:.0} other; made at a bind: {:.0} views of per-frame memory, {:.0} of placed memory kept; the \
             check: {:.0} compared, {:.3} different, {:.2} gone since, {:.3} in another slot by now; by the part views2: {:.0} asked of the view their slot lends, {:.0} of \
             the copies held written through, {:.0} constants whose slot the list had",
            at(N::BuiltTransient) + at(N::BuiltPersistent),
            at(N::Told),
            at(N::ToldMoved),
            at(N::Entries),
            at(N::Carried),
            at(N::Bytes),
            at(N::EntriesRead),
            at(N::WorkedEntries),
            at(N::ByteViews),
            at(N::ByteViewsReused),
            met(M::Nothing),
            met(M::Fed),
            met(M::Held),
            met(M::Object),
            met(M::Texture),
            met(M::TextureEach),
            met(M::Ahead),
            met(M::Left),
            met(M::Asked),
            met(M::LateConstants),
            met(M::LateEntry),
            met(M::LatePlaced),
            met(M::LateWords),
            met(M::LateAgain),
            met(M::LateOther),
            at(N::FrameViewsAtBind),
            at(N::PlacedViewsKept),
            met(M::Compared),
            met(M::Different),
            met(M::Gone),
            met(M::Elsewhere),
            met(M::Lent),
            met(M::HeldWritten),
            at(N::ConstantsAgain),
        )
    }
}

/// Behind the report of the card's time (`CAIPI_CARD_TIMES`): the counts
/// since the last report, `frames` being the frames of that time.
pub(crate) fn report(frames: f64) {
    static SEEN: Mutex<[u64; COUNTS]> = Mutex::new([0; COUNTS]);
    tracing::info!(
        "descriptor tables from the title's fills (CAIPI_CARD_TIMES), per frame over {frames:.0} frames: {}",
        text(&since(&SEEN, frames))
    );
}
