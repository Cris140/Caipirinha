//! Host views made once per record, for the lists of view slots a draw's
//! tables are read through (`crate::draw`, `table_lists`).
//!
//! The title makes a view once, when it makes the resource, and a draw
//! copies its 32-byte record into the draw's table. None of the making of
//! the record's host view depends on the draw: here a record's host view is
//! made once, in a slot of the staged region of the shader-visible view
//! heap made first ([`use_region`]), and a list names that slot itself.
//! The staged slot holds its host resource. A list takes no hold of the
//! staged views it names: a view that ends waits, its slot and its host
//! resource kept, until every list that could have named it has ended (the
//! order of lists, below).
//!
//! A staged view is the view [`super::host::make`] makes for its record
//! until one of these, which are all there is:
//! - the title releases the resource a table entry's view names
//!   ([`forgot`]): the entry's generation moves;
//! - the host copy a buffer view found by address stops being the answer
//!   for that address ([`changed`]: a title buffer registered or
//!   unregistered there, a taken copy let go, a window made).
//!   A window of memory outside buffers and a texture's host copy are let
//!   go only when nothing holds their host resource, and a staged view
//!   holds it: they do not change under one;
//! - with `crate::texevents` or `crate::formatviews` on, the texture a
//!   placed texture's view shows changes: its entry is made, replaced or
//!   removed at the title's events, or a texture object comes to lie or
//!   lies no more at its address ([`changed`] of the address, by
//!   `crate::texevents` and `crate::resource`).
//!
//! Each is told at its event, and the views it meets answer no more from
//! then on: a bind finds none and makes the view again, in another slot
//! (the old one ends, below, when it is let go). Nothing is checked at a
//! use.
//!
//! **The order of lists.** A draw state that names staged slots is *live*
//! ([`Live`]) from its first bind of tables through lists, with a serial of
//! a count that only grows, until its submission has run or it is reset or
//! dropped (`crate::draw`'s `State`: the title's list, with every host list
//! it was cut into). A staged view ends in one of these ways, which are all
//! there are: a kept view of a table's entry let go or replaced in its
//! entry ([`sweep`], a making); a view kept by address taken out of its map
//! (a change met it, [`sweep`]); a view made at a bind that a change met
//! while it was made (it was never put where another finds it); a set of
//! views of per-frame memory let go by its thread ([`FrameSet`]). Each first
//! makes the view answer no more (the entry's word cleared or replaced and
//! its place in the entry with it, the map's entry removed, the set's slots'
//! owners cleared), and only then reads the count as its stamp and waits
//! ([`retire`]); its slots go back and its host resources are let go when no
//! live list has a serial at or below the stamp. The serial is given and the
//! stamp read under one lock ([`ORDER`]): a list made live after the stamp
//! sees the view answer no more at its first look, and every list that may
//! have looked before is live with a serial at or below the stamp. So what a
//! live list found stands until it ends: a slot it named shows the same
//! view, and the view (its record, its resolved copy or texture) is read
//! through a plain reference, with no lock and no reference count taken for
//! the list ([`take`], [`find`]). A list that stays live holds back every view that
//! ends after it was made live (the report gives the age of the oldest).
//!
//! A view the title made of no resource (its own null views, shown where a
//! pass binds nothing) is staged as the host's null view of its kind.
//!
//! Views not staged, made at a single slot of the list's own: views whose
//! making is refused (they may be made later), and views when no staging
//! slot is free.
//!
//! **What a list does for a view it names** (its memory brought up to date
//! or held, its texture's use noted: `crate::draw`'s `readable`) is a
//! property of the view but for the list's own part, and is said as one word
//! beside the slot when the view is made ([`Needs`], [`meet`]; with
//! `CAIPI_CPU_PACK`): a list that has the slot reads that word in place of
//! the record, its entry, the view and what it shows. The word and what it
//! lends stand as the slot does, until the live lists end. Where the word
//! cannot say what a use does, it lends the view itself.
//!
//! **Views of resources** (records of a table entry, `super::Views`) are
//! kept in a table by the entry's index: one word answers the generation
//! it was made for and its slot ([`quick`]). A record's entry is locked
//! while its view is made, so it is made once.
//!
//! **Views of placed memory whose end the layer is told** are kept the
//! same way, in a table of their own ([`PLACED_TABLE`]): shader views of
//! placed textures and of mip handles, and views of the buffers of
//! streamed memory (`crate::pieces`: a view the title makes of a buffer
//! object placed in a streamed resource names the object's piece). Their
//! records name the view whole and have no index of `super::Views`; the
//! entry is given at the title's write of the view ([`carry`], [`named`])
//! and its number and generation ride in the record's carried words, which
//! the title's fills and copies take along. A record is not written again
//! when its view's slot changes (a change of what lies at the address, the
//! view let go as idle), so it cannot carry the slot: it carries the entry,
//! whose word gives the slot of the moment. An entry ends when what lies at
//! its address leaves ([`left`]: the registry's entry removed, a mip handle
//! released, `crate::texevents`; a piece released, `crate::pieces`), which
//! is what bounds the table: a title writes views of placed memory without
//! end, and nothing else says when the last record naming one is gone. A
//! view placed at the memory of a texture object ends so only where that
//! memory is released; elsewhere its entry stays, as its texture does
//! (`crate::resource` `PLACED_TEXTURES`). A record whose entry ended names
//! its view by the path below.
//!
//! Other views of placed memory that outlive a frame (placed buffers
//! outside the graphics heap and the pieces' range, whose end nothing
//! tells; a record that carries no entry, or one that ended) are kept in
//! maps by the record's words ([`SHARED`]), and a change finds those it
//! meets by their range ([`RANGED_PLACED`]) and says so on the view (a look
//! finds most of them with no lock, [`BY_WORDS`], with `CAIPI_CPU_PACK`). All
//! let a view go that no list used for [`IDLE_FRAMES`] frames ([`sweep`]).
//!
//! **Views of per-frame memory** are not kept so. A placed buffer view
//! whose memory lies in the title's graphics heap (the transient pool and
//! the frame heaps: memory the title hands out anew every frame, with a
//! view made over it by a device call at each use) is made when the title makes it ([`carry`]), by the
//! calling thread, in a staging slot of that thread's set for the frame
//! ([`FrameSet`]); the record carries the slot, the set and the view's
//! place in it, and a bind takes the slot, and the view there
//! ([`Heap::framed`]), while the set has it ([`Heap::owner`]). A record
//! without one (made before the staging region was, or met by a change
//! since) is made by the thread that binds it, in its set, and found again
//! by that thread in that frame only. A set ends when its thread has begun
//! another frame, and its slots wait together as a staged view's does.
//!
//! **Views of bytes of the fed heap** are not made at all: a placed shader
//! view the title describes as raw or structured, whose buffer and bytes
//! lie in the graphics heap fed in the card's memory (`crate::heapfeed`),
//! reads the fed heap's one copy at a place that stands for the run,
//! whatever the title registers or releases (`super::host::fed_bytes` says
//! why). Its record carries the bytes' address and length
//! ([`carried_bytes`]), and a table's list names them by their place in the
//! heap view (`crate::draw`'s `bytes_word`): no slot, no view, nothing to
//! end. Typed and unordered views, views outside the fed heap, and all of
//! them before the fed heap's card buffer is made keep the path above (counted by why,
//! [`ways`]); so does one whose bytes a list cannot name so, and one read
//! by a stage whose program takes its entry as a slot alone, made at a bind.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed};
use std::sync::atomic::{Ordering::Release, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

use super::{KIND_SHIFT, MIP, PLACED, Record, View, view_at};
use crate::object::This;

/// Slots a thread takes from the region at a time.
const BLOCK: u32 = 256;
/// Frames after its last use at which a kept view is let go, and how often
/// the submitting thread looks.
const IDLE_FRAMES: u64 = 32;
const SWEEP_FRAMES: u64 = 32;
/// The views of per-frame memory a thread has in one set at most: past it
/// the thread begins another set within the frame (a title that presents
/// nothing for a long time has no frames to end one).
const FRAMED_MOST: usize = 1 << 15;
/// Changes of host copies kept for those that ask what was told since a
/// count ([`met_since`], [`changes_in`]). Sized at 256K so streaming
/// bursts (aim/zoom, area cuts) do not overflow into a full 83k-slot view scan.
const LOG: usize = 262_144;
/// Maximum entries [`met_since`] inspects before conservatively assuming overlap.
const MET_LOOK: u64 = 4096;
const BUFFER: u32 = 1;

/// On lines of memory of its own (64 bytes each): what recording threads
/// write, kept off the lines of what every one of them reads at each view
/// it names (a write to a line sends it from the other processors' caches).
#[repr(align(64))]
struct Apart<T>(T);

impl<T> std::ops::Deref for Apart<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

struct Heap {
    /// Held for its slots.
    _heap: ID3D12DescriptorHeap,
    cpu: usize,
    step: usize,
    /// The heap's slot of staging slot 0 (the region's first slot in the
    /// shader-visible view heap), and how many staging slots there are.
    base: u32,
    slots: u32,
    /// Slots never handed out start here.
    next: Apart<AtomicU32>,
    /// The heap's table of raw view shifts (`super::host::write_shift`).
    shifts: Option<Arc<super::host::Shifts>>,
    /// Slots given back.
    free: Apart<Mutex<Vec<u32>>>,
    /// Of each staging slot, the serial of the set of views of per-frame
    /// memory ([`FrameSet`]) that has it while the view there stands; 0:
    /// none (a slot of a kept view, a free one, or a view a change met).
    owner: Box<[AtomicU64]>,
    /// Of each staging slot, the view of per-frame memory a set made there
    /// ([`FrameSet::add`], stored before the owner): what a record that
    /// carries the slot is found by while its owner is the record's set.
    /// Null once the slot went back.
    framed: Box<[AtomicPtr<Framed>]>,
    /// Of each staging slot, what a list that meets the view there reads
    /// ([`meet`]).
    met: Box<[Met]>,
}

/// Of a staging slot, what a list reads of the view it meets there
/// (`CAIPI_CPU_PACK`, `crate::pack::Part::Views`): one word, in place of the
/// record, its entry, the view and what the view shows, each on lines that
/// other processors write. A quarter of a line of memory.
#[derive(Default)]
struct Met {
    /// What a use of the view asks of a list ([`Needs`], as a word); 0: not
    /// known, or no view. Stored when the view is made, before the slot can
    /// be found, and cleared before the slot goes back.
    needs: AtomicU64,
    /// The frame of a use noted here plus one ([`meet`]), at most
    /// [`NOTED_EVERY`] frames behind the last; 0: none.
    used: AtomicU64,
}

impl Met {
    fn clear(&self) {
        self.needs.store(0, Release);
        self.used.store(0, Relaxed);
    }
}

/// How many frames apart the uses of a view met by its slot are noted: a line
/// of [`Heap::met`] is written that often, and stays with every processor that
/// reads it otherwise.
const NOTED_EVERY: u64 = 8;

/// What a view shows, lent to a list by where it lies: no count is taken.
pub(crate) struct Lent<T>(*const T);

impl<T> Clone for Lent<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Lent<T> {}

impl<T> Lent<T> {
    fn of(held: &Arc<T>) -> Self {
        Lent(Arc::as_ptr(held))
    }

    /// `f` with it. For a live list, of a slot it found while live: the view
    /// there holds what it shows, and is let go only after the list ends (the
    /// module notes, "The order of lists").
    pub(crate) fn with<R>(self, f: impl FnOnce(&Arc<T>) -> R) -> R {
        // SAFETY: the pointer is of an `Arc` the staged view holds
        // ([`Lent::of`]), alive as above; its count is left as it was.
        let held = std::mem::ManuallyDrop::new(unsafe { Arc::from_raw(self.0) });
        f(&held)
    }
}

/// What a use of a staged view asks of the list that names its slot, as
/// `crate::draw`'s `readable` finds it from the view: a property of the view,
/// worked out once when it is made ([`needs_of`]).
#[derive(Clone, Copy)]
pub(crate) enum Needs {
    /// To be found from the view.
    Unknown,
    /// Nothing, at any use of any kind: a view of nothing, and a texture of
    /// the registry's (`crate::texevents`: placed textures, streamed mips),
    /// which is in its resting state for every list and has no copy to note.
    Nothing,
    /// The list's hold of the fed heap's one copy, for any use (what shaders
    /// write stays in it).
    Fed,
    /// With `CAIPI_CPU_PACK`'s part `views2`: for any use, the list's hold of a
    /// copy of memory the GPU owns, of which what shaders write stays in the
    /// card and nobody is told (`Shadow::writes_only_held`).
    HeldAny(Lent<crate::shadow::Shadow>),
    /// For a read, the list's hold of a copy whose card buffer is the
    /// layer's (`Shadow::only_held`).
    Held(Lent<crate::shadow::Shadow>),
    /// As `Held`, of a buffer object's copy: and the use noted while a write
    /// lock on the object is open.
    Object(Lent<crate::shadow::Shadow>),
    /// For a shader's read, the list's note of the use of a texture's host
    /// copy, which stands until a texture of the list is written.
    Texture(Lent<crate::resource::HostTexture>),
    /// The same note, at every use: a depth texture's, and that of a view the
    /// title placed.
    TextureEach(Lent<crate::resource::HostTexture>),
    /// With the part `views2`: what `readable` finds from the view, which is
    /// lent itself, so that no record and no entry is looked at to have it.
    /// (Not of a view whose use looks at an object of the title's: that is
    /// `Unknown`, and found from the record as it is by then.)
    View(Lent<Kept>),
}

/// The tag of [`Needs`] in the low bits of its word, above them the address of
/// what is lent.
const TAG: u64 = 7;
const _: () = assert!(std::mem::align_of::<crate::shadow::Shadow>() > TAG as usize);
const _: () = assert!(std::mem::align_of::<crate::resource::HostTexture>() > TAG as usize);
const _: () = assert!(std::mem::align_of::<Kept>() > TAG as usize);
/// The word of [`Needs::Fed`]: the tag of [`Needs::Nothing`], which lends
/// nothing either, and a bit above it.
const FED: u64 = 1 | (TAG + 1);

impl Needs {
    fn word(self) -> u64 {
        match self {
            Needs::Unknown => 0,
            Needs::Nothing => 1,
            Needs::Fed => FED,
            Needs::HeldAny(copy) => copy.0 as u64 | 2,
            Needs::Held(copy) => copy.0 as u64 | 3,
            Needs::Object(copy) => copy.0 as u64 | 4,
            Needs::Texture(copy) => copy.0 as u64 | 5,
            Needs::TextureEach(copy) => copy.0 as u64 | 6,
            Needs::View(view) => view.0 as u64 | 7,
        }
    }

    #[inline]
    fn of_word(word: u64) -> Self {
        let at = word & !TAG;
        match word & TAG {
            1 if word == FED => Needs::Fed,
            1 => Needs::Nothing,
            2 => Needs::HeldAny(Lent(at as *const _)),
            3 => Needs::Held(Lent(at as *const _)),
            4 => Needs::Object(Lent(at as *const _)),
            5 => Needs::Texture(Lent(at as *const _)),
            6 => Needs::TextureEach(Lent(at as *const _)),
            7 => Needs::View(Lent(at as *const _)),
            _ => Needs::Unknown,
        }
    }
}

/// What a use of `view` asks of a list, `texture` and `copy` being what its
/// making found a use of it to be ([`Kept::texture`], [`Kept::resolved`]):
/// each case is the way `crate::draw`'s `readable` takes for it.
fn needs_of(view: &View, texture: Option<&super::host::TextureUse>, copy: Option<&Arc<crate::shadow::Shadow>>) -> Needs {
    const DEPTH_STENCIL: u32 = 0x2;
    if of_nothing(view) {
        return Needs::Nothing;
    }
    if let Some(used) = texture {
        // (An alias's texels are copied at every use; what a cast reads
        // depends on what the command writes.)
        if used.side.cast || used.side.alias.is_some() {
            return Needs::Unknown;
        }
        return match (used.placed.as_ref().unwrap_or(view), &used.side.copy) {
            // The registry's: no view of a texture object stands for it.
            (View::Placed(..), None) => Needs::Nothing,
            (View::Shader(..), Some(copy)) if used.placed.is_none() && copy.flags() & DEPTH_STENCIL == 0 => {
                Needs::Texture(Lent::of(copy))
            }
            (View::Shader(..), Some(copy)) => Needs::TextureEach(Lent::of(copy)),
            _ => Needs::Unknown,
        };
    }
    match copy {
        Some(copy) if copy.only_held() && !copy.is_window() => {
            if copy.uploaded() {
                Needs::Object(Lent::of(copy))
            } else if !copy.writes_stay() {
                Needs::Held(Lent::of(copy))
            } else if crate::heapfeed::copy().is_some_and(|fed| Arc::ptr_eq(fed, copy)) {
                Needs::Fed
            } else {
                Needs::Unknown
            }
        }
        _ => Needs::Unknown,
    }
}

/// `needs`, what a use of `view` asks as [`needs_of`] has it, with what more
/// the part `views2` says: a copy of which the list needs only its hold for a
/// write too (`copy`, the view's), and in place of what is not known, or known
/// of a read alone where shaders write through the view, the view itself
/// (`kept`, if a use of it reads nothing of the title's objects: a buffer's
/// copy was resolved, or a texture's use was found and copies no alias).
fn more_of(needs: Needs, view: &View, copy: Option<&Arc<crate::shadow::Shadow>>, kept: Option<Lent<Kept>>) -> Needs {
    let unordered = matches!(view, View::Unordered(..) | View::Placed(true, ..));
    match (needs, kept) {
        (Needs::Held(lent), _) if copy.is_some_and(|c| c.writes_only_held()) => Needs::HeldAny(lent),
        (Needs::Unknown, Some(kept)) => Needs::View(kept),
        (Needs::Held(_) | Needs::Object(_), Some(kept)) if unordered => Needs::View(kept),
        _ => needs,
    }
}

/// What a view asks of the lists that meet it, said beside its slot. (Not
/// asked for: the word stays 0 and every list finds it from the view.)
/// `kept`: the kept view, of one that is no view of per-frame memory.
fn say_needs(
    heap: &Heap,
    slot: u32,
    view: &View,
    texture: Option<&super::host::TextureUse>,
    resolved: Option<&Resolved>,
    kept: Option<&Arc<Kept>>,
) {
    if crate::pack::asked(crate::pack::Part::Views) {
        let copy = resolved.map(|r| &r.0);
        let mut needs = needs_of(view, texture, copy);
        if crate::pack::asked(crate::pack::Part::Views2) {
            let whole = resolved.is_some() || texture.is_some_and(|t| t.side.alias.is_none());
            needs = more_of(needs, view, copy, kept.filter(|_| whole).map(Lent::of));
        }
        heap.met[slot as usize].needs.store(needs.word(), Release);
    }
}

/// The frame number a use is noted at, for [`meet`].
#[inline]
pub(crate) fn use_now() -> u64 {
    now()
}

/// What the view in staging slot `n` ([`numbered`]) asks of a live list that
/// found the slot while live, or was told it (`crate::told`); the use noted
/// for [`sweep`] at `now` ([`use_now`]). Without `more` (the part `views2` off
/// now) as if what it says more were not said.
#[inline]
pub(crate) fn meet(n: usize, now: u64, more: bool) -> Needs {
    let Some(met) = heap().and_then(|h| h.met.get(n)) else { return Needs::Unknown };
    if met.used.load(Relaxed) + NOTED_EVERY <= now {
        met.used.store(now, Relaxed);
    }
    match Needs::of_word(met.needs.load(Acquire)) {
        Needs::HeldAny(copy) if !more => Needs::Held(copy),
        Needs::View(_) if !more => Needs::Unknown,
        needs => needs,
    }
}

/// Whether staging slot `n` lends another view than `taken`, which a live
/// list found there by its record: for the check of what is said by slot.
pub(crate) fn lends_another(n: usize, taken: &Taken) -> bool {
    let said = heap().and_then(|h| h.met.get(n)).map_or(Needs::Unknown, |met| Needs::of_word(met.needs.load(Acquire)));
    matches!(said, Needs::View(view) if !matches!(taken.shows, Shows::Kept(kept) if std::ptr::eq(kept, view.0)))
}

/// Asks the processor for what [`meet`] reads of staging slot `n`.
#[inline]
pub(crate) fn ask_met(n: usize) {
    if let Some(heap) = heap() {
        prefetch(heap.met.as_ptr().wrapping_add(n));
    }
}

/// Behind [`ask_met`], once what it asked for is there: asks for what the
/// view in slot `n` shows, where a use of it reads that.
#[inline]
pub(crate) fn ask_shown(n: usize) {
    let Some(met) = heap().and_then(|h| h.met.get(n)) else { return };
    let word = met.needs.load(Relaxed);
    let at = (word & !TAG) as *const u8;
    if !at.is_null() && word != FED {
        prefetch(at);
        prefetch(at.wrapping_add(64));
    }
}

/// Whether a use noted at `used` (0: none) keeps a view at frame `now`
/// ([`sweep`]): [`IDLE_FRAMES`] after its last use, which may be
/// [`NOTED_EVERY`] frames after that note.
fn noted_keeps(used: u64, now: u64) -> bool {
    used != 0 && used + NOTED_EVERY + IDLE_FRAMES >= now
}

/// Whether a list met the view at heap slot `index` by its slot lately.
fn met_lately(index: u32, now: u64) -> bool {
    heap().zip(numbered(index)).is_some_and(|(heap, n)| noted_keeps(heap.met[n].used.load(Relaxed), now))
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Heap {}
// SAFETY: as above.
unsafe impl Sync for Heap {}

/// The region of the shader-visible view heap made first
/// (`super::host::HostHeap::new`).
static REGION: Apart<OnceLock<Heap>> = Apart(OnceLock::new());

/// Staging slots `base..base + slots` of the
/// shader-visible view heap `heap` (its slot 0 at `cpu`, `step` bytes
/// apart) hold the staged views; its table of raw view shifts is
/// `shifts`. The first view heap made gives them; a later one is told
/// nothing.
pub(crate) fn use_region(
    heap: &ID3D12DescriptorHeap,
    cpu: usize,
    step: u32,
    base: u32,
    slots: u32,
    shifts: Option<Arc<super::host::Shifts>>,
) {
    let made = REGION.set(Heap {
        _heap: heap.clone(),
        cpu: cpu + base as usize * step as usize,
        step: step as usize,
        next: Apart(AtomicU32::new(0)),
        shifts,
        free: Apart(Mutex::new(Vec::new())),
        base,
        slots,
        owner: (0..slots).map(|_| AtomicU64::new(0)).collect(),
        framed: (0..slots).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect(),
        met: (0..slots).map(|_| Met::default()).collect(),
    });
    if made.is_err() {
        tracing::warn!("staged views: a second shader-visible view heap, the lists of its tables name single slots, not staged views");
    }
}

/// Whether `heap` is the view heap that holds the staged views.
pub(crate) fn region_in(heap: &ID3D12DescriptorHeap) -> bool {
    REGION.get().is_some_and(|r| windows::core::Interface::as_raw(&r._heap) == windows::core::Interface::as_raw(heap))
}

#[inline]
fn heap() -> Option<&'static Heap> {
    REGION.get()
}

/// The staging slot heap slot `index` is, numbered from 0 (`crate::draw`'s
/// bits per slot); none outside the region.
#[inline]
pub(crate) fn numbered(index: u32) -> Option<usize> {
    let heap = heap()?;
    index.checked_sub(heap.base).filter(|&n| n < heap.slots).map(|n| n as usize)
}

/// Where staging slot `slot` is.
fn cpu(heap: &Heap, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: heap.cpu + slot as usize * heap.step }
}

/// A host view in a staging slot, with the host resource it shows. Its
/// slot is given back and its resource let go when its kept view is
/// dropped, which only the order of lists does ([`retire`]).
pub(crate) struct Staged {
    slot: u32,
    /// The slot's index in its heap.
    index: u32,
    resource: Option<ID3D12Resource>,
    /// Diagnostics: what its making noted (`crate::nullviews::last`), for
    /// the stages that read it.
    #[cfg(feature = "diagnostics")]
    why: u8,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Staged {}
// SAFETY: as above.
unsafe impl Sync for Staged {}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(heap) = heap() {
            heap.free.lock().unwrap_or_else(|e| e.into_inner()).push(self.slot);
        }
        // A running submission may still read it.
        if let Some(resource) = self.resource.take() {
            crate::host::retire_release(0, resource);
        }
    }
}

/// A superset of the memory a set's views cover, for [`changed`] to skip a
/// set (and its lock) that no view of it can meet: bounds, and the 64 KiB
/// blocks its views touch.
///
/// Written only by the set's [`FrameSet::add`], each record before the
/// view is pushed. One writer per set: its `Mine`, whose own mutex is held
/// around every `add` ([`Mine::frame`]) and so orders them; the set's
/// `inner` mutex is taken only after the record. Bounds and blocks are
/// written `SeqCst`, against [`changed`]'s `SEQ` stamp then
/// [`RangeFilter::may_meet`], as `FRAMED_FROM`/`FRAMED_TO` are
/// ([`Mine::frame`]).
struct RangeFilter {
    min: AtomicU64,
    max: AtomicU64,
    /// 256-bit bloom filter over 64 KiB aligned blocks (`addr >> 16`).
    bloom: [AtomicU64; 4],
    /// Set if any recorded view spans more than `BLOOM_MAX_BLOCKS` blocks,
    /// falling back to `(min, max)` bounds.
    wide: AtomicBool,
}

impl RangeFilter {
    const BLOCK_SHIFT: u32 = 16;
    const BLOOM_MAX_BLOCKS: u64 = 8;
    const QUERY_MAX_BLOCKS: u64 = 64;

    const fn new() -> Self {
        Self {
            min: AtomicU64::new(u64::MAX),
            max: AtomicU64::new(0),
            bloom: [const { AtomicU64::new(0) }; 4],
            wide: AtomicBool::new(false),
        }
    }

    #[inline]
    fn block_bit(block: u64) -> (usize, u64) {
        let h = block.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56;
        ((h >> 6) as usize, 1u64 << (h & 63))
    }

    fn record(&self, start: u64, end: u64) {
        if end <= start {
            return;
        }
        if start < self.min.load(SeqCst) {
            self.min.fetch_min(start, SeqCst);
        }
        if end > self.max.load(SeqCst) {
            self.max.fetch_max(end, SeqCst);
        }
        let first = start >> Self::BLOCK_SHIFT;
        let last = (end - 1) >> Self::BLOCK_SHIFT;
        if last - first >= Self::BLOOM_MAX_BLOCKS {
            if !self.wide.load(SeqCst) {
                self.wide.store(true, SeqCst);
                count(N::WideSets);
            }
            return;
        }
        // Relaxed: `wide` was set by an earlier add of this same set,
        // which happens-before this one (single writer, see the type).
        if self.wide.load(Relaxed) {
            return;
        }
        for b in first..=last {
            let (word, bit) = Self::block_bit(b);
            if self.bloom[word].load(SeqCst) & bit == 0 {
                self.bloom[word].fetch_or(bit, SeqCst);
            }
        }
    }

    fn may_meet(&self, start: u64, end: u64) -> bool {
        if self.min.load(SeqCst) >= end || self.max.load(SeqCst) <= start {
            return false;
        }
        if self.wide.load(SeqCst) {
            return true;
        }
        let first = start >> Self::BLOCK_SHIFT;
        let last = (end - 1) >> Self::BLOCK_SHIFT;
        if last - first >= Self::QUERY_MAX_BLOCKS {
            return true;
        }
        for b in first..=last {
            let (word, bit) = Self::block_bit(b);
            if self.bloom[word].load(SeqCst) & bit != 0 {
                return true;
            }
        }
        false
    }
}

/// The staging slots of the views one thread made of per-frame memory
/// while it had this set (one frame of its views, or [`FRAMED_MOST`]),
/// the views, and the host resources they show, each once. The thread
/// holds its current set (and a change looking through the sets, for the
/// while it looks): when it lets go, the set ends, its slots answering no
/// more, and its slots, views and resources wait together as a staged
/// view does ([`retire`]).
pub(crate) struct FrameSet {
    /// Its number, never 0 and never another set's: what a record that
    /// carries one of its slots names it by.
    serial: u64,
    filter: RangeFilter,
    inner: Mutex<SetInner>,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for FrameSet {}
// SAFETY: as above.
unsafe impl Sync for FrameSet {}

#[derive(Default)]
struct SetInner {
    slots: Vec<u32>,
    resources: Vec<ID3D12Resource>,
    /// Contiguous `(start, end, slot)` entries for cache-friendly scanning in
    /// [`changed`] without chasing `Arc<Framed>` pointers.
    ranges: Vec<(u64, u64, u32)>,
    /// Its views, by their place in the set (what a record carries).
    framed: Vec<Arc<Framed>>,
}

/// Sets not yet ended, now (the slots they hold are counted from
/// [`OPEN_SETS`] when asked, not at each view made); sets given back after
/// they ended and slots they held, since the start.
static SETS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static SERIALS: AtomicU64 = AtomicU64::new(1);
/// The sets not ended: what a change looks through ([`changed`]).
static OPEN_SETS: Mutex<Vec<Weak<FrameSet>>> = Mutex::new(Vec::new());
/// The memory every set's views lie in, since the start: from the lowest
/// start to the highest end. A change outside it looks through no set
/// ([`changed`]).
static FRAMED_FROM: AtomicU64 = AtomicU64::new(u64::MAX);
static FRAMED_TO: AtomicU64 = AtomicU64::new(0);

impl FrameSet {
    fn new() -> Arc<Self> {
        SETS[0].fetch_add(1, Relaxed);
        let set = Arc::new(FrameSet {
            serial: SERIALS.fetch_add(1, Relaxed),
            filter: RangeFilter::new(),
            inner: Mutex::default(),
        });
        let mut open = OPEN_SETS.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|s| s.strong_count() > 0);
        open.push(Arc::downgrade(&set));
        set
    }

    /// The set has `framed`, in its slot, showing `resource`: its place in
    /// the set. The slot is the set's from here on ([`Heap::owner`]), and
    /// the view is found there ([`Heap::framed`], stored first: a bind
    /// that finds the owner finds the view).
    fn add(&self, heap: &Heap, framed: Framed, resource: Option<ID3D12Resource>) -> (Arc<Framed>, u32) {
        use windows::core::Interface;
        let slot = framed.slot;
        let range = framed.range;
        // Before it is among the set's views: a change that does not find
        // it there, or that found its memory outside all the sets' views,
        // was told before the making's check ([`Mine::frame`]).
        // (Each only ever moves outward: one that holds the range already
        // is left unwritten, as nearly every view finds it.)
        if range.0 < FRAMED_FROM.load(SeqCst) {
            FRAMED_FROM.fetch_min(range.0, SeqCst);
        }
        if range.1 > FRAMED_TO.load(SeqCst) {
            FRAMED_TO.fetch_max(range.1, SeqCst);
        }
        self.filter.record(range.0, range.1);
        let framed = Arc::new(framed);
        say_needs(heap, slot, &framed.view, None, framed.resolved.as_ref(), None);
        heap.framed[slot as usize].store(Arc::as_ptr(&framed).cast_mut(), Release);
        heap.owner[slot as usize].store(self.serial, Release);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.slots.push(slot);
        if let Some(resource) = resource
            && !inner.resources.iter().any(|r| r.as_raw() == resource.as_raw())
        {
            inner.resources.push(resource);
        }
        // The filter holds the view before any change can find it here.
        debug_assert!(range.1 <= range.0 || self.filter.may_meet(range.0, range.1));
        inner.ranges.push((range.0, range.1, slot));
        inner.framed.push(framed.clone());
        (framed, inner.framed.len() as u32 - 1)
    }

    /// The slots it has.
    #[cfg(feature = "diagnostics")]
    fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).slots.len()
    }
}

impl Drop for FrameSet {
    /// The set ends: its slots answer no more (their owners cleared), and
    /// only then do they wait, with its views and resources ([`retire`]).
    fn drop(&mut self) {
        let mut inner = std::mem::take(self.inner.get_mut().unwrap_or_else(|e| e.into_inner()));
        // Only `changed` reads the ranges, and only while the set is open.
        inner.ranges = Vec::new();
        // How full its filter's blocks got (a full one rejects no change
        // within the bounds), in quarters of the 256 bits.
        #[cfg(feature = "diagnostics")]
        {
            let bits: u32 = self.filter.bloom.iter().map(|w| w.load(Relaxed).count_ones()).sum();
            count(N::BloomBits + (bits as usize / 64).min(3));
        }
        SETS[0].fetch_sub(1, Relaxed);
        if let Some(heap) = heap() {
            for &slot in &inner.slots {
                heap.owner[slot as usize].store(0, Release);
            }
        }
        retire(Ended::Set(inner));
    }
}

/// A view of per-frame memory in a slot of a set ([`FrameSet`]).
pub(crate) struct Framed {
    view: View,
    /// Its staging slot, and the slot's index in its heap.
    slot: u32,
    index: u32,
    /// The view's memory: a change told that meets it makes the view again.
    range: (u64, u64),
    /// [`SEQ`] when its making began.
    stamp: u64,
    /// The host copy it reads, resolved at its making after `stamp` was
    /// taken (as [`Kept::resolved`]).
    resolved: Option<Resolved>,
    /// As [`Kept::is_texture`].
    is_texture: bool,
    #[cfg(feature = "diagnostics")]
    why: u8,
}

/// The count of lists made live, the live lists, and what ended and waits
/// for them ([`Live`], [`retire`]; the module notes, "The order of lists").
/// The serial is given and the stamp read under this lock, which is what
/// orders a list made live against a view that ended: whichever took the
/// lock first, the other sees what it did. It is taken once per live list
/// at each end of its life, and once per staged view or set that ends;
/// what is given back is dropped after it is let go.
struct Order {
    /// The last serial given (0: none yet).
    serial: u64,
    /// The serials of the live lists.
    live: BTreeSet<u64>,
    /// What ended, with its stamp (`serial` when it ended), in the order of
    /// the stamps.
    ended: VecDeque<(u64, Ended)>,
}

static ORDER: Mutex<Order> = Mutex::new(Order { serial: 0, live: BTreeSet::new(), ended: VecDeque::new() });

impl Order {
    /// What may be given back now: what ended with a stamp below every
    /// live list's serial (no list that could have found it is live).
    fn ready(&mut self) -> Vec<Ended> {
        let oldest = self.live.first().copied().unwrap_or(u64::MAX);
        let mut ready = Vec::new();
        while self.ended.front().is_some_and(|(stamp, _)| *stamp < oldest) {
            if let Some((_, ended)) = self.ended.pop_front() {
                ready.push(ended);
            }
        }
        ready
    }
}

/// What ended and waits ([`retire`]): a kept view (its staged slot and host
/// resource go when it is dropped, [`Staged`]), or a set of views of
/// per-frame memory with its slots and resources. Dropped when the last
/// list that may name it has ended: the slots are given back and the
/// resources let go then.
enum Ended {
    Kept(#[allow(dead_code)] Arc<Kept>),
    Set(SetInner),
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Ended {}

impl Drop for Ended {
    fn drop(&mut self) {
        let Ended::Set(inner) = self else { return };
        let SetInner { slots, resources, framed, ranges: _ } = std::mem::take(inner);
        SETS[2].fetch_add(1, Relaxed);
        SETS[3].fetch_add(slots.len() as u64, Relaxed);
        if let Some(heap) = heap()
            && !slots.is_empty()
        {
            for f in &framed {
                // Per-frame views describe placed memory inline. Their title object is never needed.
                super::host::null_for(&f.view, cpu(heap, f.slot));
                super::host::write_shift(heap.shifts.as_deref(), f.index, 0);
                heap.framed[f.slot as usize].store(std::ptr::null_mut(), Relaxed);
                heap.met[f.slot as usize].clear();
            }
            heap.free.lock().unwrap_or_else(|e| e.into_inner()).extend(slots);
        }
        drop(framed);
        // A running submission may still read them.
        for resource in resources {
            crate::host::retire_release(0, resource);
        }
    }
}

/// `ended`, which answers no more to any look begun from now on (the
/// caller made it so before this call: the module notes, "The order of
/// lists"), waits from now on: stamped with the last serial given, it is
/// given back once no live list has a serial at or below the stamp (at
/// once if none has). An `Arc<Kept>` that leaves the last place a look
/// finds it is let go here and nowhere else.
fn retire(ended: Ended) {
    retire_all(std::iter::once(ended));
}

/// [`retire`] of each of `ended`, under one lock.
fn retire_all(ended: impl IntoIterator<Item = Ended>) {
    let ready = {
        let mut order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = order.serial;
        for ended in ended {
            count(match ended {
                Ended::Kept(_) => N::EndedViews,
                Ended::Set(_) => N::EndedSets,
            });
            order.ended.push_back((stamp, ended));
        }
        let ready = order.ready();
        // (A list that stays live holds back everything that ends after
        // it: said once.)
        if order.ended.len() > WAITING_MOST {
            static ONCE: std::sync::Once = std::sync::Once::new();
            let age = order.serial - order.live.first().copied().unwrap_or(order.serial);
            ONCE.call_once(|| {
                tracing::warn!(
                    waiting = order.ended.len(),
                    lists = age,
                    "staged views: ended views and sets wait for a list made live that many lists ago, their slots \
                     are not given back while it is live"
                )
            });
        }
        ready
    };
    let_go(ready);
}

/// Lets go the ended views and sets no live list can find any more: a
/// burst (a sweep's) on the releasing thread,
/// not on the thread that records or submits.
fn let_go(ready: Vec<Ended>) {
    // `Ended::Set` can hold thousands of framed views (`CreateShaderResourceView`
    // null writes + slot returns); always offload sets to the reaper thread.
    if ready.len() >= REAPED_FROM || ready.iter().any(|e| matches!(e, Ended::Set(_))) {
        crate::host::reap_now(0, ready);
    } else {
        drop(ready);
    }
}

/// From this many at once the ended are released by the reaper ([`let_go`]).
const REAPED_FROM: usize = 32;

/// Ended views and sets waiting past which [`retire`] says so once.
const WAITING_MOST: usize = 1 << 16;

/// A draw state's place in the order of lists (the module notes, "The
/// order of lists"): its serial while it is live, 0 otherwise. Made live
/// at its first bind of tables through lists ([`Live::begin`], before any
/// look at a staged view), it ends when its submission has run or it is
/// reset or dropped ([`Live::end`]). While it is live, what [`take`] and
/// [`find`] gave it stands: the slots stay with their views, and the
/// views' records may be read.
#[derive(Default)]
pub(crate) struct Live(u64);

impl Live {
    /// Its serial, given now if it is not live: the next of the count, its
    /// place among the live lists taken under the same lock.
    pub(crate) fn begin(&mut self) -> u64 {
        if self.0 == 0 {
            let mut order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
            order.serial += 1;
            self.0 = order.serial;
            let serial = self.0;
            order.live.insert(serial);
        }
        self.0
    }

    /// Its serial, 0 if it is not live.
    pub(crate) fn serial(&self) -> u64 {
        self.0
    }

    /// It is live no more: what ended and waited only for it is given back.
    pub(crate) fn end(&mut self) {
        if self.0 == 0 {
            return;
        }
        let ready = {
            let mut order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
            order.live.remove(&self.0);
            order.ready()
        };
        self.0 = 0;
        let_go(ready);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.end();
    }
}

/// Changes of the host copies buffer views find by address: a count, and
/// the last [`LOG`] of them as (count after it, start, end).
static SEQ: AtomicU64 = AtomicU64::new(0);
static CHANGES: Mutex<VecDeque<(u64, u64, u64)>> = Mutex::new(VecDeque::new());

/// Changes told by [`changed`] alone, not by [`texture_changed`]: what the
/// caches of buffer copies key on with `CAIPI_BUFFER_SEQ_ISOLATE` on
/// ([`buffer_seq`]).
static BUFFER_SEQ: Apart<AtomicU64> = Apart(AtomicU64::new(0));

/// `CAIPI_BUFFER_SEQ_ISOLATE` (off unless `1`/`on`): the draw states' memo of
/// buffer copies and their vertex and index buffers key on [`BUFFER_SEQ`],
/// so a texture's change at an address ([`texture_changed`]: streaming, a
/// placed texture made or let go) no longer drops them. Off, they key on
/// [`SEQ`], which every change moves.
fn buffer_seq_isolated() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_BUFFER_SEQ_ISOLATE");
        if on {
            tracing::info!("staged views: texture changes keep the draw states' buffer memos (CAIPI_BUFFER_SEQ_ISOLATE)");
        }
        on
    })
}

/// The host copy that answers for addresses in `[start, end)` may be
/// another from now on (`crate::shadow`): the staged buffer views there
/// answer no more and are made again at their next use, and the answers
/// the draw states keep (`crate::draw`'s `Memo`) are dropped. Called with
/// the copies' table locked: it takes no lock a making holds while it
/// finds a copy.
pub(crate) fn changed(start: u64, end: u64) {
    invalidate(start, end, true);
}

/// What a texture lookup at `address` says may be another answer from now
/// on, and no buffer's host copy changed (`crate::resource` `object_changed`,
/// `crate::texevents` `told`): as [`changed`], but with
/// `CAIPI_BUFFER_SEQ_ISOLATE` on the draw states' buffer memos stand
/// (`crate::shadow::find` reads no texture).
pub(crate) fn texture_changed(address: u64) {
    invalidate(address, address.saturating_add(1), false);
}

fn invalidate(start: u64, end: u64, buffer: bool) {
    if end <= start {
        return;
    }
    {
        let mut log = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
        // Before the shared count: a bind that saw the new shared count sees
        // the buffer count it goes with.
        if buffer {
            BUFFER_SEQ.fetch_add(1, SeqCst);
        }
        // Under the lock: the log's counts are in order. (After the change
        // itself: a making that began after this count saw the change.)
        let seq = SEQ.fetch_add(1, SeqCst) + 1;
        if log.len() == LOG {
            log.pop_front();
        }
        log.push_back((seq, start, end));
    }
    // The kept views whose range it meets: their entries answer no more.
    // (After the count: a making that does not find this here sees it in
    // the log, [`take_kept`].)
    if let Some(ranged) = RANGED.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let (looked, searched) = ranged.meeting(start, end, |i, &generation| {
            if let Some(e) = entry_made(i) {
                let key = e.key.load(Acquire);
                if answers(key, generation) && e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_ok() {
                    moved_now();
                    count(N::Cleared);
                }
            }
        });
        count_n(N::Looked, looked);
        count_n(N::Searched, searched);
    }
    // The same for the entries of placed textures and mip handles.
    if let Some(ranged) = RANGED_ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let (looked, searched) = ranged.meeting(start, end, |i, &generation| {
            if let Some(e) = PLACED_TABLE.made(i) {
                let key = e.key.load(Acquire);
                if answers(key, generation) && e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_ok() {
                    moved_now();
                    count(N::Cleared);
                }
            }
        });
        count_n(N::LookedPlaced, looked);
        count_n(N::Searched, searched);
    }
    // The views kept by address whose range it meets: said on the view,
    // which answers no more ([`take_placed`] makes it again at its next
    // use), and counted after, as a cleared key is: a list whose word names
    // its slot is taken again at its next bind (`crate::draw`'s `Built`).
    // Once a view: one met already was counted by the change that met it.
    // (After the count, as above. Nothing is dropped here: the index lets
    // go of a view only where its map does.)
    if let Some(ranged) = RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let (looked, searched) = ranged.meeting(start, end, |_, kept| {
            if !kept.met.swap(true, AcqRel) {
                moved_now();
                count(N::MetPlaced);
            }
        });
        count_n(N::LookedPlaced, looked);
        count_n(N::Searched, searched);
    }
    // The views of per-frame memory it meets: their slots are their sets'
    // no more. None lies outside the memory the sets' views have lain in.
    // (Read after the count: a view made there meanwhile sees the change
    // in the log, [`FrameSet::add`].)
    if FRAMED_FROM.load(SeqCst) >= end || FRAMED_TO.load(SeqCst) <= start {
        count(N::PastFrames);
        return;
    }
    let Some(heap) = heap() else { return };
    let mut stack_sets: [Option<Arc<FrameSet>>; 16] = [const { None }; 16];
    let mut stack_len = 0usize;
    let mut spill: Vec<Arc<FrameSet>> = Vec::new();
    {
        let open = OPEN_SETS.lock().unwrap_or_else(|e| e.into_inner());
        for weak in open.iter() {
            if let Some(set) = weak.upgrade() {
                if stack_len < stack_sets.len() {
                    stack_sets[stack_len] = Some(set);
                    stack_len += 1;
                } else {
                    spill.push(set);
                }
            }
        }
    }
    for set in stack_sets[..stack_len].iter().flatten().chain(&spill) {
        if !set.filter.may_meet(start, end) {
            count(N::SkippedFramed);
            continue;
        }
        count(N::LookedSets);
        let inner = set.inner.lock().unwrap_or_else(|e| e.into_inner());
        count_n(N::LookedFramed, inner.ranges.len() as u64);
        for &(from, to, slot) in &inner.ranges {
            if from < to
                && from < end
                && start < to
                && heap.owner[slot as usize].compare_exchange(set.serial, 0, AcqRel, Relaxed).is_ok()
            {
                moved_now();
                count(N::Cleared);
            }
        }
    }
}

/// How often a record's staged slot as [`quick`] gives it, or as [`take`]
/// finds it by the record's words ([`SHARED`]), may have stopped being that
/// slot: an entry's key cleared or replaced, a slot's set owner cleared, a
/// view kept by address met by a change ([`changed`]), a view met by a
/// change while it was made (its bind's word), each counted after the
/// store. While the count is the same, a slot `quick` gave for a record
/// is the one it gives, and a view kept by address `take` found answers
/// still (`crate::draw`'s `Built`: a table's list walked again when it
/// moved). A set that ends clears its slots' owners uncounted, and a view
/// kept by address let go as idle ([`sweep`]) ends uncounted: a slot a live
/// list named shows the same view until the list ends ([`Live`]), and
/// nothing met it, so the list's word for it stands.
static MOVED: AtomicU64 = AtomicU64::new(0);

fn moved_now() {
    MOVED.fetch_add(1, Release);
}

/// [`MOVED`], read before the [`quick`] loads it is to stand for.
pub(crate) fn moved() -> u64 {
    MOVED.load(Acquire)
}

/// The count of changes told ([`changed`]): an answer of `crate::shadow`'s
/// `find` taken while it was this count is what `find` gives while it still
/// is.
pub(crate) fn seq() -> u64 {
    SEQ.load(SeqCst)
}

/// For caches of buffer copies only (`crate::draw`'s `Memo` and its vertex
/// and index buffers): [`BUFFER_SEQ`] with `CAIPI_BUFFER_SEQ_ISOLATE` on,
/// else [`seq`]. Not a cursor into [`changes_in`].
#[inline]
pub(crate) fn buffer_seq() -> u64 {
    if buffer_seq_isolated() { BUFFER_SEQ.load(SeqCst) } else { seq() }
}

/// The changes told with counts in `(after, upto]` as (start, end); `None`
/// if the log no longer has them all. With `upto` a count read before a
/// copy was found ([`seq`]), the changes that copy does not show are those
/// of later counts.
pub(crate) fn changes_in(after: u64, upto: u64) -> Option<Vec<(u64, u64)>> {
    if upto <= after {
        return Some(Vec::new());
    }
    let log = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    if log.front().is_none_or(|c| c.0 > after + 1) {
        return None;
    }
    let lo = log.partition_point(|c| c.0 <= after);
    let hi = log.partition_point(|c| c.0 <= upto);
    Some(log.range(lo..hi).rev().map(|c| (c.1, c.2)).collect())
}

/// A buffer view's host copy as `super::host::buffer_copy` resolved it: the
/// copy, and the title range (address, bytes) the view reads there.
pub(crate) type Resolved = (Arc<crate::shadow::Shadow>, u64, u64);

/// A staged view's resolved copy (as [`Resolved`]), with the [`SEQ`] of its
/// making and the range whose changes make it again: what `readable` uses
/// in place of resolving the view again (`crate::draw`). It stands while
/// the view answers: a change that meets the range is told at its event.
pub(crate) type Answer<'a> = ((&'a Arc<crate::shadow::Shadow>, u64, u64), u64, (u64, u64));

/// Whether a change told after `stamp` met `[start, end)`; true too if the
/// log no longer has them all.
pub(crate) fn met_since(stamp: u64, (start, end): (u64, u64)) -> bool {
    let log = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    if log.front().is_some_and(|c| c.0 > stamp + 1) {
        return true;
    }
    if log.back().is_some_and(|c| c.0.saturating_sub(stamp) > MET_LOOK) {
        return true;
    }
    log.iter().rev().take_while(|c| c.0 > stamp).any(|c| c.1 < end && start < c.2)
}

/// Hashes a record's two words; and the keys of the per-list maps
/// (`crate::host::FastMap`): pointers, addresses and small numbers, each
/// word mixed once (no SipHash).
#[derive(Default)]
pub(crate) struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }
    fn write_u64(&mut self, x: u64) {
        let h = (self.0 ^ x ^ (x >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = h ^ (h >> 29);
    }
    fn write_usize(&mut self, x: usize) {
        self.write_u64(x as u64);
    }
    fn write_u32(&mut self, x: u32) {
        self.write_u64(u64::from(x));
    }
    fn write_u8(&mut self, x: u8) {
        self.write_u64(u64::from(x));
    }
}

/// A kept view: a record's staged view, the one all threads name.
pub(crate) struct Kept {
    staged: Staged,
    view: View,
    /// The record's words (generation above, `i` below).
    key: u64,
    /// The addresses whose changes the view is made again for ([`range`]).
    range: Option<(u64, u64)>,
    /// [`SEQ`] when its making began: every change up to it was there for
    /// the making to see.
    stamp: u64,
    /// Kept by address ([`SHARED`]): a change told since its making met
    /// `range` ([`changed`], which finds the view in [`RANGED_PLACED`]). It
    /// answers no more.
    met: AtomicBool,
    /// Of a buffer view: the host copy it reads, resolved at its making
    /// after `stamp` was taken. It stands while the view answers. It holds
    /// the copy no longer than `staged` holds the copy's buffer (a window
    /// outside buffers goes only when nothing holds either,
    /// `crate::shadow::let_go_idle`).
    resolved: Option<Resolved>,
    /// Of a texture view: what a use of it finds it to be
    /// (`super::host::TextureUse`), found at its making after `stamp` was
    /// taken and after its host view was made. It stands while the view
    /// answers: each event that makes it another (`TextureUse` names them)
    /// makes the view again. It holds the host
    /// copy whose texture `staged` holds already, and no more: a view whose
    /// host side has a twin (an unordered view of a depth texture, whose
    /// host view is of the twin) keeps none, and its uses find it again.
    texture: Option<super::host::TextureUse>,
    /// It views a texture (`super::host::is_texture_view`), found at its
    /// making: a bind asks it of every entry it takes.
    is_texture: bool,
    /// Kept by address: the frame of its last use plus one.
    used: AtomicU64,
}

impl Drop for Kept {
    fn drop(&mut self) {
        // (Before the slot goes back, which `staged`'s own drop does.)
        if let Some(heap) = heap() {
            heap.met[self.staged.slot as usize].clear();
        }
        if let Some(resource) = &self.staged.resource
            && let Some(heap) = heap()
        {
            // Staged::drop publishes the slot to other threads and retires the resource.
            // Replace the descriptor while we still own both.
            super::host::null_for_retired(&self.view, cpu(heap, self.staged.slot), resource);
            super::host::write_shift(heap.shifts.as_deref(), self.staged.index, 0);
        }
    }
}

/// The kept views of table entries, by the entry's index, in pages made at
/// their first use.
#[derive(Default)]
struct Entry {
    /// The record words it answers and its slot: the generation (with
    /// [`TEXTURE`] for what it views) above, the heap slot below; 0 none.
    key: AtomicU64,
    /// The frame of its last use plus one (written at most once a frame,
    /// [`touch`]); 0: it holds no view.
    used: AtomicU64,
    /// Its kept view, made and let go under this lock.
    kept: Mutex<Option<Arc<Kept>>>,
    /// Where `kept` is, for a bind to read with no lock ([`kept_answering`]):
    /// stored before the key that names its slot, and cleared or replaced
    /// before the view is let go ([`retire`]); null none.
    view: AtomicPtr<Kept>,
    /// Of an entry of [`PLACED_TABLE`]: the generation it is given out at
    /// (0: never given), moved when it ends ([`left`]).
    generation: AtomicU32,
}
const PAGE: usize = 1 << 12;
const PAGES: usize = 1 << 10;

/// Entries by index, in pages made at their first use.
struct Table([OnceLock<Box<[Entry]>>; PAGES]);

impl Table {
    /// Entry `i`, its page made now if it is not yet; none past the table.
    fn entry(&self, i: u32) -> Option<&Entry> {
        let page = self.0.get(i as usize / PAGE)?.get_or_init(|| (0..PAGE).map(|_| Entry::default()).collect());
        page.get(i as usize % PAGE)
    }

    /// Entry `i`, if its page is made.
    #[inline]
    fn made(&self, i: u32) -> Option<&Entry> {
        self.0.get(i as usize / PAGE)?.get()?.get(i as usize % PAGE)
    }
}

static TABLE: Table = Table([const { OnceLock::new() }; PAGES]);
/// The entries of the views of placed memory whose end is told (shader
/// views of placed textures and of mip handles, views of the pieces of
/// streamed buffers), by the number their records carry ([`named`]).
static PLACED_TABLE: Table = Table([const { OnceLock::new() }; PAGES]);
/// The flag of [`Entry::key`] in the generation's kind bits (0 for a
/// table entry): the view is of a texture.
const TEXTURE: u32 = 1 << 31;

/// The table's entry `i`, its page made now if it is not yet; none past the
/// table.
fn entry(i: u32) -> Option<&'static Entry> {
    TABLE.entry(i)
}

/// The table's entry `i`, if its page is made.
#[inline]
fn entry_made(i: u32) -> Option<&'static Entry> {
    TABLE.made(i)
}

/// Whether the entry key `key` answers for records of `generation`.
#[inline]
fn answers(key: u64, generation: u32) -> bool {
    key != 0 && (key >> 32) as u32 & !TEXTURE == generation
}

/// The ranges of the kept views that have one, for [`changed`]: by the
/// view's id (`K`, whose default is its least value) what is kept with it
/// and the range, and by the bit length of the range's size the (start, id)
/// pairs in order, so a change looks in each size only at the starts that
/// can reach it.
struct Ranged<K, T> {
    by_id: HashMap<K, (T, u64, u64), BuildHasherDefault<KeyHasher>>,
    by_start: Vec<BTreeSet<(u64, K)>>,
    /// Per class, the blocks of 2^class bytes a range of the class touches
    /// (two at most: it is shorter than a block), each with the number of
    /// ranges that touch it. A change that touches none of them meets no
    /// range of the class, and the class's starts are not searched for it:
    /// most changes meet nothing, and a search of every class at each was
    /// what a change cost.
    near: HashMap<(usize, u64), u32, BuildHasherDefault<KeyHasher>>,
}

impl<K, T> Default for Ranged<K, T> {
    fn default() -> Self {
        Ranged { by_id: HashMap::default(), by_start: Vec::new(), near: HashMap::default() }
    }
}

impl<K: Copy + Ord + std::hash::Hash + Default, T> Ranged<K, T> {
    /// A range of this class is shorter than 2^class bytes.
    fn class(from: u64, to: u64) -> usize {
        (u64::BITS - to.saturating_sub(from).max(1).leading_zeros()) as usize
    }

    /// The first and the last of `class`'s blocks that `[from, to)` touches.
    fn blocks(class: usize, from: u64, to: u64) -> (u64, u64) {
        let block = |at: u64| at.checked_shr(class as u32).unwrap_or(0);
        (block(from), block(to.saturating_sub(1).max(from)))
    }

    /// What was kept with `id` before, if it had a range.
    fn insert(&mut self, id: K, with: T, from: u64, to: u64) -> Option<T> {
        let was = self.remove(id);
        let class = Self::class(from, to);
        if self.by_start.len() <= class {
            self.by_start.resize_with(class + 1, BTreeSet::new);
        }
        self.by_start[class].insert((from, id));
        let (first, last) = Self::blocks(class, from, to);
        for block in first..=last {
            *self.near.entry((class, block)).or_default() += 1;
        }
        self.by_id.insert(id, (with, from, to));
        was
    }

    /// What was kept with `id`, if it had a range.
    fn remove(&mut self, id: K) -> Option<T> {
        let (with, from, to) = self.by_id.remove(&id)?;
        let class = Self::class(from, to);
        self.by_start[class].remove(&(from, id));
        let (first, last) = Self::blocks(class, from, to);
        for block in first..=last {
            if let Some(n) = self.near.get_mut(&(class, block)) {
                *n -= 1;
                if *n == 0 {
                    self.near.remove(&(class, block));
                }
            }
        }
        Some(with)
    }

    /// `f` for the ids whose range meets `[start, end)`, with what is kept
    /// with them; the number of ids looked at, and of classes searched.
    fn meeting(&self, start: u64, end: u64, mut f: impl FnMut(K, &T)) -> (u64, u64) {
        /// A change over more of a class's blocks than this is not asked
        /// block by block: the class's starts are searched.
        const FEW: u64 = 4;
        let (mut looked, mut searched) = (0, 0);
        for (class, starts) in self.by_start.iter().enumerate() {
            if starts.is_empty() {
                continue;
            }
            // (A range that meets the change shares an address with it, so
            // a block of the class: one counted in `near`.)
            let (first, last) = Self::blocks(class, start, end);
            if last - first < FEW && (first..=last).all(|block| !self.near.contains_key(&(class, block))) {
                continue;
            }
            searched += 1;
            let reach = 1u64.checked_shl(class as u32).map_or(u64::MAX, |b| b - 1);
            for &(_, id) in starts.range((start.saturating_sub(reach), K::default())..(end, K::default())) {
                looked += 1;
                if let Some((with, _, to)) = self.by_id.get(&id)
                    && start < *to
                {
                    f(id, with);
                }
            }
        }
        (looked, searched)
    }

    #[cfg(feature = "diagnostics")]
    fn len(&self) -> usize {
        self.by_id.len()
    }
}
/// The table's kept views with a range: by entry index, with the generation
/// the view answers.
static RANGED: Mutex<Option<Ranged<u32, u32>>> = Mutex::new(None);
/// The same of [`PLACED_TABLE`]'s.
static RANGED_ENTRIES: Mutex<Option<Ranged<u32, u32>>> = Mutex::new(None);

/// Which records name which entries of [`PLACED_TABLE`].
#[derive(Default)]
struct Named {
    /// By the record's words (generation above, `i` below): the entry and
    /// the generation it was given out at.
    by_record: Map<(u32, u32)>,
    /// By the address the view names (a mip handle's value, for a view of
    /// one): the entries given out there, with their records' words.
    by_place: std::collections::BTreeMap<u64, Vec<(u32, u64)>>,
    free: Vec<u32>,
    /// Entries never given out start here.
    next: u32,
}
static NAMED: Mutex<Option<Named>> = Mutex::new(None);

/// The entry of [`PLACED_TABLE`] for the record words `key` of a view of
/// what lies at `place` (a placed texture, a mip handle, a piece of a
/// streamed buffer), given now if the record has none: its number and
/// generation. Called at the title's write of the
/// view; none when the table is full.
fn named(key: u64, place: u64) -> Option<(u32, u32)> {
    let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
    let named = named.get_or_insert_with(Named::default);
    if let Some(&found) = named.by_record.get(&key) {
        count(N::NamedAgain);
        return Some(found);
    }
    let i = match named.free.pop() {
        Some(i) => i,
        None => {
            let i = named.next;
            PLACED_TABLE.entry(i)?;
            named.next += 1;
            i
        }
    };
    let e = PLACED_TABLE.entry(i)?;
    // (Moved under this lock alone, here and in [`left`]: 1 at the first.)
    let generation = e.generation.load(Acquire).max(1);
    e.generation.store(generation, Release);
    named.by_record.insert(key, (i, generation));
    named.by_place.entry(place).or_default().push((i, key));
    count(N::Named);
    Some((i, generation))
}

/// What lay in `[start, end)` lies there no more (`crate::texevents`: the
/// registry's entries there removed, a mip handle released;
/// `crate::pieces`: a piece released): the entries of [`PLACED_TABLE`]
/// given out for views that begin there end. Their numbers are given
/// out again at another generation, so a record that still carries one
/// finds it ended and names its view by its words ([`take_placed`]). Takes
/// no lock a making holds: the view an entry holds goes at the next
/// [`sweep`], or when the entry's next view is made.
pub(crate) fn left(start: u64, end: u64) {
    let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
    let Some(named) = named.as_mut() else { return };
    let places: Vec<u64> = named.by_place.range(start..end).map(|(place, _)| *place).collect();
    for place in places {
        for (i, key) in named.by_place.remove(&place).unwrap_or_default() {
            named.by_record.remove(&key);
            if let Some(e) = PLACED_TABLE.made(i) {
                // The generation first: a making that stores its view after
                // this looks at it again and clears what it stored
                // ([`take_entry`]).
                let generation = e.generation.load(Acquire);
                e.generation.store(if generation >= super::GENERATIONS { 1 } else { generation + 1 }, Release);
                if e.key.swap(0, AcqRel) != 0 {
                    moved_now();
                }
            }
            named.free.push(i);
            count(N::NamedEnded);
        }
    }
}

/// The kept views of placed memory, in [`SHARDS`] maps by the record's
/// hash. A record's map is locked while its view is made, so it is made
/// once.
const SHARDS: usize = 64;
type Map<T> = HashMap<u64, T, BuildHasherDefault<KeyHasher>>;
static SHARED: [Mutex<Option<Map<Arc<Kept>>>>; SHARDS] = [const { Mutex::new(None) }; SHARDS];
/// The views of [`SHARED`] with a range: by the record's words, with the
/// view. A view is put here and taken out with its map locked, where it is
/// put into and taken out of the map (the map's lock first, then this one;
/// [`changed`] takes this one alone). A view taken out is let go once this
/// lock is let go, after it ended out of its map ([`retire`]).
static RANGED_PLACED: Mutex<Option<Ranged<u64, Arc<Kept>>>> = Mutex::new(None);

/// Takes the view kept under record words `key` out of [`RANGED_PLACED`],
/// for the caller to let go. Called with the record's map locked.
fn unranged(key: u64) -> Option<Arc<Kept>> {
    RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner()).as_mut()?.remove(key)
}

/// The map of [`SHARED`] the record `key` is in.
fn shard(key: u64) -> &'static Mutex<Option<Map<Arc<Kept>>>> {
    let mut h = KeyHasher::default();
    h.write_u64(key);
    &SHARED[(h.finish() >> 40) as usize % SHARDS]
}

/// Views of [`SHARED`] a look finds with no lock, by their record's words
/// ([`quick_words`]; `CAIPI_CPU_PACK`, part `views2`): a view that is in its map
/// may be at its words' place here, put there by who found or made it in the
/// map, under the map's lock; another view of the same place takes it over (its
/// own is then found in the map). A view taken out of its map is taken out of
/// here ([`hide_by_words`]) before it ends ([`retire`]), so what is found here
/// stands as what is found there does.
static BY_WORDS: [AtomicPtr<Kept>; WORDS_PLACES] = [const { AtomicPtr::new(std::ptr::null_mut()) }; WORDS_PLACES];
const WORDS_PLACES: usize = 1 << 14;
/// The count of reservations told ([`Mine::heap_told`]) the views there were
/// found under: a view of the graphics heap is looked for in its map only where
/// [`take_placed`] says so, and which memory that heap is changes with these.
static WORDS_TOLD: AtomicU64 = AtomicU64::new(0);

fn words_place(key: u64) -> &'static AtomicPtr<Kept> {
    let mut h = KeyHasher::default();
    h.write_u64(key);
    &BY_WORDS[(h.finish() >> 32) as usize % WORDS_PLACES]
}

/// `kept` is found by [`quick_words`] from now on. Called with its map locked
/// and the view in it, by a thread that looked there under the reservations
/// `told`.
fn show_by_words(kept: &Arc<Kept>, told: u64) {
    let under = WORDS_TOLD.load(SeqCst);
    if under != told {
        // (Told since, or another thread empties it now ([`u64::MAX`]): the
        // view is found in its map.)
        if under > told || WORDS_TOLD.compare_exchange(under, u64::MAX, SeqCst, SeqCst).is_err() {
            return;
        }
        BY_WORDS.iter().for_each(|place| place.store(std::ptr::null_mut(), SeqCst));
        WORDS_TOLD.store(told, SeqCst);
    }
    let (place, at) = (words_place(kept.key), Arc::as_ptr(kept).cast_mut());
    if place.load(Relaxed) != at {
        place.store(at, SeqCst);
        // (Reservations told meanwhile: it may have been put there behind who
        // emptied the place.)
        if WORDS_TOLD.load(SeqCst) != told {
            hide_by_words(kept);
        }
    }
}

/// `kept`, taken out of its map, is found by [`quick_words`] no more. Called
/// before it ends.
fn hide_by_words(kept: &Arc<Kept>) {
    let at = Arc::as_ptr(kept).cast_mut();
    let _ = words_place(kept.key).compare_exchange(at, std::ptr::null_mut(), AcqRel, Relaxed);
}

/// The heap slot of the view of placed memory kept under the words of record
/// `r`, and whether it views a texture, if it is found with no lock and answers
/// still: what [`take`] gives where the record carries no slot that stands. For
/// a list that is live, as [`take`]. None with the part `views2` off.
#[inline]
pub(crate) fn quick_words(r: &Record) -> Option<(u32, bool)> {
    if !crate::pack::on(crate::pack::Part::Views2) || WORDS_TOLD.load(Acquire) != crate::regions::told() {
        return None;
    }
    words_answer(by_words(r)?)
}

fn words_answer(key: u64) -> Option<(u32, bool)> {
    let kept = words_place(key).load(Acquire).cast_const();
    if kept.is_null() {
        return None;
    }
    let kept: &Kept = live_ref(kept);
    (kept.key == key && !kept.met.load(Acquire)).then_some((kept.staged.index, kept.is_texture))
}

/// The record words of views of the fed heap's bytes that some thread made at
/// a bind in its set, each with the frame it did so last (`CAIPI_CPU_PACK`, part
/// `views2`). One made again in a later frame outlives its frame, and is kept
/// by address for every thread ([`take_placed`]). A thread's own memory of its
/// set before ([`Mine::before`]) misses what another thread made then, and
/// views the title makes one of for each frame it has in flight.
static MADE_AT_BIND: Mutex<Option<MadeAtBind>> = Mutex::new(None);

#[derive(Default)]
struct MadeAtBind(Map<u64>);

impl MadeAtBind {
    /// The frames a view's making is remembered for.
    const FRAMES: u64 = 8;
    /// The most views remembered.
    const MOST: usize = 1 << 13;

    /// Whether the view of record words `key` was made in one of the frames
    /// before `frame`.
    fn before(&self, key: u64, frame: u64) -> bool {
        self.0.get(&key).is_some_and(|&made| made < frame && frame - made <= Self::FRAMES)
    }

    fn made(&mut self, key: u64, frame: u64) {
        if self.0.len() >= Self::MOST {
            self.0.retain(|_, made| *made + Self::FRAMES > frame);
            if self.0.len() >= Self::MOST {
                self.0.clear();
            }
        }
        self.0.insert(key, frame);
    }
}

/// `f` with [`MADE_AT_BIND`]. (Asked with the thread's own [`Mine`] locked;
/// takes no other lock.)
fn made_at_bind<R>(f: impl FnOnce(&mut MadeAtBind) -> R) -> R {
    f(MADE_AT_BIND.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(MadeAtBind::default))
}

/// Diagnostics: where the memory `[start, end)` of a placed buffer view
/// lies, by whose lifetime it has in the title: 0 the transient pool (a
/// page is used again only once the GPU passed the submission that
/// released it), 1 elsewhere in the graphics heap (`heap`, its runs: the
/// frame heaps, dead at the flip that selects their buffer again, and the
/// pools and record regions beside them, which stay), 2 anywhere else
/// (buffer objects' memory, streamed data).
#[cfg(feature = "diagnostics")]
fn memory_class(heap: &[(u64, u64)], (start, end): (u64, u64)) -> usize {
    if crate::regions::in_execute_read(start as usize, (end - start) as usize) {
        0
    } else if within(heap, start, end) {
        1
    } else {
        2
    }
}

/// Whether `[start, end)` lies in one of `runs`.
fn within(runs: &[(u64, u64)], start: u64, end: u64) -> bool {
    runs.iter().any(|&(from, to)| start >= from && end <= to)
}

/// Decoded backing entry from [`quick`] so a subsequent [`take_hint`] or
/// [`find_hint`] call skips re-hashing `r.carried` (`carried` / `carried_entry`).
#[derive(Clone, Copy)]
pub(crate) enum QuickHint {
    Table(u32, u32),
    Placed(u32, u32),
    Carried {
        index: u32,
        slot: u32,
        serial: u64,
        position: u32,
    },
}

/// The entry of the kept views the record of `words` names, or the staging
/// slot it carries: where a look at the record goes next. Its generation is
/// not compared: for [`ask`] and [`ask_kept`], which only ask for memory.
enum Next {
    Entry(&'static Entry),
    Slot(u32),
}

#[inline]
fn next_of(words: [u32; 8]) -> Option<Next> {
    let [tag, i, generation, slot, _, _, position, check] = words;
    if tag != super::VIEW_TAG {
        return None;
    }
    match generation >> KIND_SHIFT {
        0 => entry_made(i).map(Next::Entry),
        PLACED | MIP if check != 0 => match position {
            ENTRY => PLACED_TABLE.made(slot).map(Next::Entry),
            BYTES => None,
            _ => Some(Next::Slot(slot)),
        },
        _ => None,
    }
}

/// Asks the processor for what [`quick`] and [`take_hint`] read first for the
/// record of `words` (`super::record_in_place`), a few records ahead of them:
/// other threads write it, and each look would wait for it in turn.
#[inline]
pub(crate) fn ask(words: [u32; 8]) {
    match next_of(words) {
        Some(Next::Entry(e)) => {
            prefetch(&raw const e.key);
            prefetch(&raw const e.view);
        }
        Some(Next::Slot(slot)) => {
            if let Some(heap) = heap() {
                prefetch(heap.owner.as_ptr().wrapping_add(slot as usize));
                prefetch(heap.framed.as_ptr().wrapping_add(slot as usize));
            }
        }
        None => {}
    }
}

/// Behind [`ask`], once what it asked for is there: asks for the view the
/// record of `words` is shown by, unless its slot is `named` by the list
/// already (then the view is not read).
#[inline]
pub(crate) fn ask_kept(words: [u32; 8], named: impl FnOnce(usize) -> bool) {
    let at: *const u8 = match next_of(words) {
        Some(Next::Entry(e)) => {
            if numbered(e.key.load(Relaxed) as u32).is_none_or(named) {
                return;
            }
            e.view.load(Relaxed).cast_const().cast()
        }
        Some(Next::Slot(slot)) => {
            let Some(framed) = heap().and_then(|h| h.framed.get(slot as usize)) else { return };
            if named(slot as usize) {
                return;
            }
            framed.load(Relaxed).cast_const().cast()
        }
        None => return,
    };
    if !at.is_null() {
        prefetch(at);
        prefetch(at.wrapping_add(64));
    }
}

/// Asks for the line at `at`: a hint, that faults on no address.
#[inline(always)]
fn prefetch<T>(at: *const T) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: a prefetch of any address is defined, mapped or not.
    unsafe {
        std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(at.cast());
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = at;
}

/// What a record's slot is, found with no lookup: its heap slot, whether
/// it views a texture, and the decoded hint for fast fallback.
#[derive(Clone, Copy)]
pub(crate) struct Quick {
    pub(crate) index: u32,
    pub(crate) texture: bool,
    /// The slot was carried in the record (else the table answered).
    pub(crate) carried: bool,
    pub(crate) hint: QuickHint,
}

/// The slot of the view record `r` names, if a kept view of the table
/// answers for it or it carries the slot of a view of per-frame memory
/// whose set still has it: one load each. (A bind whose list named the
/// slot already names it so; the first use in a list asks [`take`].)
pub(crate) fn quick(r: &Record) -> Option<Quick> {
    quick_here(r)
}

/// The heap slot [`quick`] finds, if it is a staging slot, and whether it
/// views a texture. For `crate::told`, whose loop asks for every record of
/// the title's tables on the title's own thread: compiled into it, so that
/// what else [`Quick`] says is not worked out.
#[inline(always)]
pub(crate) fn quick_slot(r: &Record) -> Option<(u32, bool)> {
    let q = quick_here(r)?;
    numbered(q.index).map(|_| (q.index, q.texture))
}

#[inline(always)]
fn quick_here(r: &Record) -> Option<Quick> {
    match r.generation >> KIND_SHIFT {
        0 => {
            let key = entry_made(r.i)?.key.load(Acquire);
            let flags = (key >> 32) as u32;
            answers(key, r.generation).then_some(Quick {
                index: key as u32,
                texture: flags & TEXTURE != 0,
                carried: false,
                hint: QuickHint::Table(r.i, r.generation),
            })
        }
        PLACED | MIP => {
            if r.generation >> KIND_SHIFT == PLACED
                && let Some(c) = carried(r)
            {
                return Some(Quick {
                    index: c.index,
                    texture: false,
                    carried: true,
                    hint: QuickHint::Carried {
                        index: c.index,
                        slot: c.slot,
                        serial: c.serial,
                        position: c.position,
                    },
                });
            }
            let (i, generation) = carried_entry(r)?;
            let key = PLACED_TABLE.made(i)?.key.load(Acquire);
            let flags = (key >> 32) as u32;
            answers(key, generation).then_some(Quick {
                index: key as u32,
                texture: flags & TEXTURE != 0,
                carried: false,
                hint: QuickHint::Placed(i, generation),
            })
        }
        _ => None,
    }
}

/// A slot carried in a record ([`carry`]).
struct Carried {
    index: u32,
    slot: u32,
    serial: u64,
    /// Its view's place in the set (below [`FRAMED_MOST`]).
    position: u32,
}

/// The words a record carries for a view of per-frame memory: its staging
/// slot, its set's serial (two words), its place in the set, and a check of
/// them all with the record's own.
#[inline]
fn carried_words(r: &Record, c: &Carried) -> [u32; 5] {
    let words = [c.slot, c.serial as u32, (c.serial >> 32) as u32, c.position];
    let a = u64::from(r.generation) << 32 | u64::from(r.i);
    let b = u64::from(words[0]) | u64::from(words[1]) << 32;
    let d = u64::from(words[2]) | u64::from(words[3]) << 32;
    let mut z = a.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ b.wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ d.wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 30;
    z = z.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z ^= z >> 27;
    [words[0], words[1], words[2], words[3], (z >> 32) as u32 | 1]
}

/// The place a record carries for an entry of [`PLACED_TABLE`] in place of
/// a slot: the words before it are the entry's number and its generation.
/// Above a set's places.
const ENTRY: u32 = 0xFFFF_FE00;

/// The words a record carries for entry `i` of [`PLACED_TABLE`] at
/// `generation`, in the form of [`carried_words`].
fn entry_words(r: &Record, i: u32, generation: u32) -> [u32; 5] {
    carried_words(r, &Carried { index: 0, slot: i, serial: u64::from(generation), position: ENTRY })
}

/// The entry of [`PLACED_TABLE`] record `r` carries and its generation, if
/// it carries one.
#[inline]
fn carried_entry(r: &Record) -> Option<(u32, u32)> {
    let [i, generation, hi, position, check] = r.carried;
    if check == 0 || position != ENTRY || hi != 0 {
        return None;
    }
    (entry_words(r, i, generation)[4] == check).then_some((i, generation))
}

/// The place a record carries for bytes of the fed heap in place of a
/// slot: the words before it are their length and their address.
const BYTES: u32 = 0xFFFF_FD00;

/// The words a record carries for a view of the `len` bytes at `at` of the
/// fed heap (`super::host::fed_bytes`), in the form of [`carried_words`].
pub(crate) fn bytes_words(r: &Record, at: u64, len: u32) -> [u32; 5] {
    carried_words(r, &Carried { index: 0, slot: len, serial: at, position: BYTES })
}

/// The bytes of the fed heap record `r` carries, their address and length,
/// if it carries any: a list names them by their place in the heap view
/// (`crate::draw`, `caipi_shader::emit::BYTES_IN_HEAP`).
#[inline]
pub(crate) fn carried_bytes(r: &Record) -> Option<(u64, u32)> {
    let [len, lo, hi, position, check] = r.carried;
    if check == 0 || position != BYTES {
        return None;
    }
    let at = u64::from(lo) | u64::from(hi) << 32;
    (bytes_words(r, at, len)[4] == check).then_some((at, len))
}

/// The slot record `r` carries, if it carries one whose set has it still.
#[inline]
fn carried(r: &Record) -> Option<Carried> {
    let [slot, lo, hi, position, check] = r.carried;
    if check == 0 || position == ENTRY || position == BYTES {
        return None;
    }
    let heap = heap()?;
    let c = Carried {
        index: heap.base.checked_add(slot)?,
        slot,
        serial: u64::from(lo) | u64::from(hi) << 32,
        position,
    };
    if carried_words(r, &c)[4] != check || c.serial == 0 {
        return None;
    }
    (heap.owner.get(slot as usize)?.load(Acquire) == c.serial).then_some(c)
}

/// Diagnostics: whether heap slot `index` is a slot of the sets' whose set
/// ended and which still waits with its view (its owner cleared by
/// [`FrameSet`]'s drop, its view not yet let go by [`Ended`]'s): it waits
/// until no list live at the end is live ([`retire`]), so a list live
/// since before reads the same view at it.
#[cfg(feature = "diagnostics")]
pub(crate) fn of_ended_set(index: u32) -> bool {
    let Some(heap) = heap() else { return false };
    let Some(slot) = index.checked_sub(heap.base).map(|s| s as usize).filter(|&s| s < heap.owner.len()) else {
        return false;
    };
    heap.owner[slot].load(Acquire) == 0 && !heap.framed[slot].load(Acquire).is_null()
}

/// Where a staged slot was found.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Found {
    /// The kept views of table entries.
    Table,
    /// The record carried it.
    Carried,
    /// The binding thread's own views of per-frame memory, or the kept
    /// views of placed memory.
    Fallback,
}

/// A staged view's slot as a live list takes it ([`take`], [`find`]), and
/// what the view is. It is used within the bind that took it.
pub(crate) struct Taken {
    shows: Shows,
    /// Where it was found ([`Found`]); whether it was made now.
    pub(crate) found: Found,
    pub(crate) made: bool,
}

/// What a taken slot shows: a kept view or a view of per-frame memory by
/// where it lies, with no reference count taken. What a live list took is
/// let go only after the list ends ([`Live`]).
enum Shows {
    Kept(*const Kept),
    Framed(*const Framed),
}

/// The view at `p`, which a live list took ([`Shows`]).
fn live_ref<'a, T>(p: *const T) -> &'a T {
    // SAFETY: what a live list found is let go only after the list ends
    // (the module notes, "The order of lists"), and a [`Taken`] is used
    // within the bind that took it, while its list is live.
    unsafe { &*p }
}

impl Taken {
    fn kept(kept: &Arc<Kept>, found: Found, made: bool) -> Self {
        Taken { shows: Shows::Kept(Arc::as_ptr(kept)), found, made }
    }

    fn framed(framed: *const Framed, found: Found, made: bool) -> Self {
        Taken { shows: Shows::Framed(framed), found, made }
    }

    /// The view the slot a live list met lends it ([`Needs::View`]).
    #[inline]
    pub(crate) fn lent(view: Lent<Kept>) -> Self {
        Taken { shows: Shows::Kept(view.0), found: Found::Table, made: false }
    }

    /// The slot's index in the shader-visible view heap, which a list
    /// names.
    pub(crate) fn index(&self) -> u32 {
        match &self.shows {
            Shows::Kept(k) => live_ref(*k).staged.index,
            Shows::Framed(f) => live_ref(*f).index,
        }
    }

    pub(crate) fn view(&self) -> &View {
        match &self.shows {
            Shows::Kept(k) => &live_ref(*k).view,
            Shows::Framed(f) => &live_ref(*f).view,
        }
    }

    /// Whether its view is of a texture (`super::host::is_texture_view`),
    /// as found at its making: with no look at the title's resource.
    pub(crate) fn is_texture(&self) -> bool {
        match &self.shows {
            Shows::Kept(k) => live_ref(*k).is_texture,
            Shows::Framed(f) => live_ref(*f).is_texture,
        }
    }

    /// Its resolved copy, if it has one.
    pub(crate) fn answer(&self) -> Option<Answer<'_>> {
        fn r((copy, at, len): &Resolved) -> (&Arc<crate::shadow::Shadow>, u64, u64) {
            (copy, *at, *len)
        }
        match &self.shows {
            Shows::Kept(k) => {
                let k: &Kept = live_ref(*k);
                k.resolved.as_ref().zip(k.range).map(|(c, range)| (r(c), k.stamp, range))
            }
            Shows::Framed(f) => {
                let f: &Framed = live_ref(*f);
                f.resolved.as_ref().map(|c| (r(c), f.stamp, f.range))
            }
        }
    }

    /// Of a texture view, what a use of it finds it to be, if its making
    /// kept that ([`Kept::texture`]).
    pub(crate) fn texture(&self) -> Option<&super::host::TextureUse> {
        match &self.shows {
            Shows::Kept(k) => live_ref(*k).texture.as_ref(),
            Shows::Framed(_) => None,
        }
    }

    /// Diagnostics: what the making of the view noted
    /// (`crate::nullviews::last`; 0: nothing).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn why(&self) -> u8 {
        match &self.shows {
            Shows::Kept(k) => live_ref(*k).staged.why,
            Shows::Framed(f) => live_ref(*f).why,
        }
    }
}

/// What a record's entry of a table's list is.
pub(crate) enum Got {
    /// A staged view.
    Staged(Taken),
    /// A view to make at a single slot of the list's (no staging slot).
    Direct(View),
    /// A view the host refused: a null view of its kind at a single slot.
    Refused(View),
    /// No view: the null slot.
    Gone,
    /// A view the list makes itself: a constant buffer view (its memory is
    /// the draw's own), or a sampler.
    Other(View),
}

/// The entry of a table's list for record `r` (no constant buffer view:
/// those are the draw's): its staged view, found or made now, for the list
/// `live`, which is live ([`Live::begin`]): what it gives stands until that
/// list ends. Nothing is taken for the list: no lock of what is found, no
/// reference count.
pub(crate) fn take(r: &Record, live: &Live) -> Got {
    take_hint(r, live, None)
}

/// Like [`take`], reusing the decoded [`QuickHint`] from a preceding [`quick`]
/// call on the same record to skip re-hashing `r.carried`.
pub(crate) fn take_hint(r: &Record, live: &Live, hint: Option<QuickHint>) -> Got {
    debug_assert!(live.serial() != 0, "a staged view taken for a list not live");
    if let Some(h) = hint {
        return match h {
            QuickHint::Table(i, generation) => take_kept(i, generation),
            QuickHint::Placed(i, generation) => take_entry_known(r, i, generation, true),
            QuickHint::Carried { index, slot, serial, position } => {
                let c = Carried { index, slot, serial, position };
                if let Some(taken) = take_carried(&c) {
                    Got::Staged(taken)
                } else {
                    take_entry(r, true)
                }
            }
        };
    }
    match r.generation >> KIND_SHIFT {
        0 => take_kept(r.i, r.generation),
        PLACED => {
            if let Some(c) = carried(r)
                && let Some(taken) = take_carried(&c)
            {
                return Got::Staged(taken);
            }
            take_entry(r, true)
        }
        MIP => take_entry(r, true),
        _ => Got::Gone,
    }
}

/// The staged view record `r` names, if there is one now; none made. For
/// the list `live`, as [`take`].
pub(crate) fn find(r: &Record, live: &Live) -> Option<Taken> {
    find_hint(r, live, None)
}

/// Like [`find`], reusing a preceding [`QuickHint`] from [`quick`].
pub(crate) fn find_hint(r: &Record, live: &Live, hint: Option<QuickHint>) -> Option<Taken> {
    debug_assert!(live.serial() != 0, "a staged view found for a list not live");
    if let Some(h) = hint {
        return match h {
            QuickHint::Table(i, generation) => {
                let e = entry_made(i)?;
                let kept = kept_answering(e, e.key.load(Acquire), generation, None)?;
                Some(Taken { shows: Shows::Kept(kept), found: Found::Table, made: false })
            }
            QuickHint::Placed(i, generation) => match take_entry_known(r, i, generation, false) {
                Got::Staged(taken) => Some(taken),
                _ => None,
            },
            QuickHint::Carried { index, slot, serial, position } => {
                let c = Carried { index, slot, serial, position };
                match take_carried(&c) {
                    Some(taken) => Some(taken),
                    None => match take_entry(r, false) {
                        Got::Staged(taken) => Some(taken),
                        _ => None,
                    },
                }
            }
        };
    }
    match r.generation >> KIND_SHIFT {
        0 => {
            let e = entry_made(r.i)?;
            let kept = kept_answering(e, e.key.load(Acquire), r.generation, None)?;
            Some(Taken { shows: Shows::Kept(kept), found: Found::Table, made: false })
        }
        PLACED => match carried(r).and_then(|c| take_carried(&c)) {
            Some(taken) => Some(taken),
            None => match take_entry(r, false) {
                Got::Staged(taken) => Some(taken),
                _ => None,
            },
        },
        MIP => match take_entry(r, false) {
            Got::Staged(taken) => Some(taken),
            _ => None,
        },
        _ => None,
    }
}

/// The view of per-frame memory in carried slot `c` of a record, whose
/// set had it at [`carried`]'s look. That look was a live list's: the slot
/// and the view there stay until the list ends ([`Live`]), so the view
/// found by the slot ([`Heap::framed`], stored before the owner) is the
/// set's.
fn take_carried(c: &Carried) -> Option<Taken> {
    let heap = heap()?;
    let framed = heap.framed.get(c.slot as usize)?.load(Acquire).cast_const();
    (!framed.is_null() && live_ref(framed).slot == c.slot).then(|| Taken::framed(framed, Found::Carried, false))
}

/// The frame number a use is noted at.
fn now() -> u64 {
    crate::frame::current() + 1
}

/// A use at frame `now` noted in `used`: written only if it is another
/// frame's, so a view's word is written once a frame, not at every use.
fn touch(used: &AtomicU64, now: u64) {
    if used.load(Relaxed) != now {
        used.store(now, Relaxed);
    }
}

/// Whether kept view `k` is the one an entry whose key is `key` answers
/// with for records of `generation` (`words`: of an entry of
/// [`PLACED_TABLE`], the record's words, whose view it must be).
fn kept_answers(k: &Kept, key: u64, generation: u32, words: Option<u64>) -> bool {
    answers(key, generation)
        && k.staged.index == key as u32
        && match words {
            Some(words) => k.key == words,
            None => (k.key >> 32) as u32 == generation,
        }
}

/// The kept view entry `e` answers with, its key being `key`, as
/// [`kept_answers`]: read from the entry's place for it ([`Entry::view`])
/// with no lock. For a live list's look ([`take`], [`find`]): a view whose
/// place it read is let go only after it ends.
fn kept_answering(e: &Entry, key: u64, generation: u32, words: Option<u64>) -> Option<*const Kept> {
    if !answers(key, generation) {
        return None;
    }
    let kept = e.view.load(Acquire).cast_const();
    (!kept.is_null() && kept_answers(live_ref(kept), key, generation, words)).then_some(kept)
}

/// Puts `kept`, made under entry `e`'s lock (`held`), in the entry under
/// key `new`: its place first, then the key, so a bind that reads the key
/// finds the place. The view it replaces, if any: it answers no more once
/// this returns, and the caller retires it ([`retire`]).
fn put_kept(e: &Entry, held: &mut Option<Arc<Kept>>, kept: &Arc<Kept>, new: u64, now: u64) -> Option<Arc<Kept>> {
    let old = held.replace(kept.clone());
    e.view.store(Arc::as_ptr(kept).cast_mut(), Release);
    e.used.store(now, Relaxed);
    let was = e.key.swap(new, AcqRel);
    if was != 0 && was != new {
        moved_now();
    }
    old
}

/// The kept view of table entry `i` at `generation`, found or made now.
fn take_kept(i: u32, generation: u32) -> Got {
    let now = now();
    let Some(e) = entry(i) else {
        // Past the table: made at a single slot of the list's.
        return match view_at(i, generation) {
            Some(view) if is_other(&view) => Got::Other(view),
            Some(view) => {
                count(N::Direct);
                Got::Direct(view)
            }
            None => Got::Gone,
        };
    };
    if let Some(kept) = kept_answering(e, e.key.load(Acquire), generation, None) {
        touch(&e.used, now);
        return Got::Staged(Taken { shows: Shows::Kept(kept), found: Found::Table, made: false });
    }
    // Made here, under the entry's lock (once, whoever asks meanwhile).
    let mut held = e.kept.lock().unwrap_or_else(|e| e.into_inner());
    let key = e.key.load(Acquire);
    if let Some(kept) = held.as_ref().filter(|k| kept_answers(k, key, generation, None)) {
        touch(&e.used, now);
        return Got::Staged(Taken::kept(kept, Found::Table, false));
    }
    let Some(view) = view_at(i, generation) else {
        count(N::Gone);
        return Got::Gone;
    };
    if is_other(&view) {
        return Got::Other(view);
    }
    let kept = match make_kept(view, u64::from(generation) << 32 | u64::from(i)) {
        Ok(kept) => kept,
        Err(got) => return got,
    };
    let mut flags = 0;
    if kept.is_texture {
        flags |= TEXTURE;
    }
    let new = u64::from(generation | flags) << 32 | u64::from(kept.staged.index);
    let old = {
        let mut ranged = RANGED.lock().unwrap_or_else(|e| e.into_inner());
        let ranged = ranged.get_or_insert_with(Ranged::default);
        // A change told while it was made (after the stamp) that meets it:
        // this bind uses it, no other finds it, and it ends now, counted as
        // moved ([`MOVED`]: the list that takes its word is taken again at
        // its next bind). (A change told after this look finds it in
        // `ranged` and clears the key.)
        if kept.range.is_some_and(|range| SEQ.load(SeqCst) != kept.stamp && met_since(kept.stamp, range)) {
            moved_now();
            count(N::MetWhileMade);
            retire(Ended::Kept(kept.clone()));
            return Got::Staged(Taken::kept(&kept, Found::Table, true));
        }
        match kept.range {
            Some((start, end)) => ranged.insert(i, generation, start, end),
            None => ranged.remove(i),
        };
        put_kept(e, &mut held, &kept, new, now)
    };
    drop(held);
    if let Some(old) = old {
        retire(Ended::Kept(old));
    }
    // Its resource released while it was made (`forgot` found its key
    // not yet there): forgotten here.
    if view_at(i, generation).is_none() && e.key.compare_exchange(new, 0, AcqRel, Relaxed).is_ok() {
        moved_now();
    }
    Got::Staged(Taken::kept(&kept, Found::Table, true))
}

/// The staged view of placed record `r`, which carries no slot of a view of
/// per-frame memory: the kept view of the entry it carries
/// ([`PLACED_TABLE`]), found, or with `make` made now, as [`take_kept`]
/// does a table entry's; by the record's words ([`take_placed`]) if it
/// carries no entry or one that ended.
fn take_entry(r: &Record, make: bool) -> Got {
    let Some((i, generation)) = carried_entry(r) else {
        return take_placed(r.i, r.generation, make);
    };
    take_entry_known(r, i, generation, make)
}

fn take_entry_known(r: &Record, i: u32, generation: u32, make: bool) -> Got {
    let Some(e) = PLACED_TABLE.made(i) else {
        return take_placed(r.i, r.generation, make);
    };
    let words = u64::from(r.generation) << 32 | u64::from(r.i);
    let now = now();
    if let Some(kept) = kept_answering(e, e.key.load(Acquire), generation, Some(words)) {
        touch(&e.used, now);
        return Got::Staged(Taken { shows: Shows::Kept(kept), found: Found::Table, made: false });
    }
    // Made here, under the entry's lock (once, whoever asks meanwhile).
    let mut held = e.kept.lock().unwrap_or_else(|e| e.into_inner());
    let key = e.key.load(Acquire);
    if let Some(kept) = held.as_ref().filter(|k| kept_answers(k, key, generation, Some(words))) {
        touch(&e.used, now);
        return Got::Staged(Taken::kept(kept, Found::Table, false));
    }
    // The entry ended since the record was written ([`left`]): the record
    // names its view by its words.
    if e.generation.load(Acquire) != generation {
        drop(held);
        count(N::NamedGone);
        return take_placed(r.i, r.generation, make);
    }
    if !make {
        return Got::Gone;
    }
    let Some(view) = view_at(r.i, r.generation) else {
        count(N::Gone);
        return Got::Gone;
    };
    let kept = match make_kept(view, words) {
        Ok(kept) => kept,
        Err(got) => return got,
    };
    let mut flags = 0;
    if kept.is_texture {
        flags |= TEXTURE;
    }
    let new = u64::from(generation | flags) << 32 | u64::from(kept.staged.index);
    let old = {
        let mut ranged = RANGED_ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
        let ranged = ranged.get_or_insert_with(Ranged::default);
        // A change told while it was made (after the stamp) that meets it:
        // this bind uses it, no other finds it, and it ends now, counted as
        // moved ([`MOVED`]: the list that takes its word is taken again at
        // its next bind). (A change told after this look finds it in
        // `ranged` and clears the key.)
        if kept.range.is_some_and(|range| SEQ.load(SeqCst) != kept.stamp && met_since(kept.stamp, range)) {
            moved_now();
            count(N::MetWhileMade);
            retire(Ended::Kept(kept.clone()));
            return Got::Staged(Taken::kept(&kept, Found::Table, true));
        }
        match kept.range {
            Some((start, end)) => ranged.insert(i, generation, start, end),
            None => ranged.remove(i),
        };
        put_kept(e, &mut held, &kept, new, now)
    };
    drop(held);
    if let Some(old) = old {
        retire(Ended::Kept(old));
    }
    // The entry ended while its view was made ([`left`] found its key not
    // yet there): forgotten here.
    if e.generation.load(Acquire) != generation && e.key.compare_exchange(new, 0, AcqRel, Relaxed).is_ok() {
        moved_now();
    }
    Got::Staged(Taken::kept(&kept, Found::Table, true))
}

/// Whether `view` is one the list makes itself ([`Got::Other`]).
fn is_other(view: &View) -> bool {
    matches!(view, View::Constant(..) | View::Sampler(_) | View::ConsoleSampler(_))
}

/// The staged view of placed record `i`, `generation` that carries no slot
/// (or one its set has no more): of per-frame memory, the binding thread's
/// own view in its set, else a kept view of placed memory; found, or with
/// `make` made now.
fn take_placed(i: u32, generation: u32, make: bool) -> Got {
    let key = u64::from(generation) << 32 | u64::from(i);
    let mut told = 0;
    let framed = with_mine(|m| {
        m.begin();
        told = m.heap_told;
        let address = super::placed_address(i, generation)?;
        if !within(&m.heap, address, address + 1) {
            return None;
        }
        let heap = heap()?;
        if let Some(f) = m.fallback.get(&key)
            && heap.owner[f.slot as usize].load(Acquire) == m.set.serial
        {
            count(N::FallbackFound);
            return Some(Got::Staged(Taken::framed(Arc::as_ptr(f), Found::Fallback, false)));
        }
        // (`CAIPI_CPU_PACK`) Bytes of the fed heap whose view this thread made
        // at a bind in its set before this one too, or that is kept already:
        // the record outlives its frame (its own view's set ended), and each
        // thread made the view again at every frame. It is kept by address,
        // below, for every thread; what the fed heap's bytes show stands for
        // the run, and a change that meets them is told as any other's.
        let more = crate::pack::on(crate::pack::Part::Views2);
        if crate::pack::on(crate::pack::Part::Views)
            && crate::heapfeed::holds(address, 1)
            && (m.before.contains(&key) || kept_by_address(key) || more && made_at_bind(|made| made.before(key, m.framed_in)))
        {
            return None;
        }
        if !make {
            return Some(Got::Gone);
        }
        // Made again in another slot if a change met it (the old one stays
        // its set's until the set goes).
        let view = view_at(i, generation)?;
        let range = range(&view).filter(|r| within(&m.heap, r.0, r.1))?;
        if !matches!(&view, View::Placed(_, resource, _) if resource[0] == BUFFER) {
            return None;
        }
        Some(match m.frame(heap, view, range) {
            Ok((framed, _)) => {
                count(N::FallbackMade);
                crate::tablefill::add(crate::tablefill::N::FrameViewsAtBind, 1);
                // (Only of the fed heap's bytes to their end, as `before`.)
                if more && crate::heapfeed::holds(range.0, range.1 - range.0) {
                    made_at_bind(|made| made.made(key, m.framed_in));
                }
                let taken = Taken::framed(Arc::as_ptr(&framed), Found::Fallback, true);
                m.fallback.insert(key, framed);
                Got::Staged(taken)
            }
            Err(got) => got,
        })
    });
    if let Some(got) = framed {
        return got;
    }
    // (A placed texture, or a view that runs past the heap: kept across
    // frames, by address.)
    let now = now();
    let mut shared = shard(key).lock().unwrap_or_else(|e| e.into_inner());
    let shared = shared.get_or_insert_with(Map::default);
    if let Some(found) = shared.get(&key) {
        // (A change that met its range said so on it, [`changed`].)
        if !found.met.load(Acquire) {
            touch(&found.used, now);
            if crate::pack::on(crate::pack::Part::Views2) {
                show_by_words(found, told);
            }
            return Got::Staged(Taken::kept(found, Found::Fallback, false));
        }
        // Out of its map and its index, it ends.
        let stale = shared.remove(&key);
        let ranged = unranged(key);
        if let Some(stale) = stale {
            hide_by_words(&stale);
            retire(Ended::Kept(stale));
        }
        drop(ranged);
        count(N::Stale);
    }
    if !make {
        return Got::Gone;
    }
    let Some(view) = view_at(i, generation) else {
        count(N::Gone);
        return Got::Gone;
    };
    match make_kept(view, key) {
        Ok(kept) => {
            crate::tablefill::add(crate::tablefill::N::PlacedViewsKept, 1);
            if let Some((start, end)) = kept.range {
                let mut ranged = RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner());
                // A change told while it was made (after the stamp) that
                // meets it: this bind uses it, no other finds it, and it
                // ends now, counted as moved ([`MOVED`]: the list that takes
                // its word is taken again at its next bind). (A change told
                // after this look finds it in `ranged` and says so on it.)
                if SEQ.load(SeqCst) != kept.stamp && met_since(kept.stamp, (start, end)) {
                    moved_now();
                    count(N::MetWhileMade);
                    retire(Ended::Kept(kept.clone()));
                    return Got::Staged(Taken::kept(&kept, Found::Fallback, true));
                }
                // (One left in the index under the record's words is in no
                // map: no look finds it.)
                let was = ranged.get_or_insert_with(Ranged::default).insert(key, kept.clone(), start, end);
                drop(ranged);
                if let Some(was) = was {
                    retire(Ended::Kept(was));
                }
            }
            kept.used.store(now, Relaxed);
            // (None is there: the map was found without one, under its lock.)
            if let Some(was) = shared.insert(key, kept.clone()) {
                hide_by_words(&was);
                retire(Ended::Kept(was));
            }
            if crate::pack::on(crate::pack::Part::Views2) {
                show_by_words(&kept, told);
            }
            Got::Staged(Taken::kept(&kept, Found::Fallback, true))
        }
        Err(got) => got,
    }
}

/// Whether a view of record words `key` is kept by address ([`SHARED`]) and
/// answers still.
fn kept_by_address(key: u64) -> bool {
    let shared = shard(key).lock().unwrap_or_else(|e| e.into_inner());
    shared.as_ref().and_then(|s| s.get(&key)).is_some_and(|kept| !kept.met.load(Acquire))
}

/// The words by which record `r` names a view of placed memory, if it names
/// it by them alone: it carries no entry of [`PLACED_TABLE`] (the slot it may
/// carry is another place of the same view).
#[inline]
pub(crate) fn by_words(r: &Record) -> Option<u64> {
    (r.generation >> KIND_SHIFT == PLACED && r.carried[3] != ENTRY).then(|| u64::from(r.generation) << 32 | u64::from(r.i))
}

/// What a record is whose view a thread that fills tables found no slot for
/// (`crate::told`), for the counts.
pub(crate) enum Unsaid {
    /// A table entry's view: not made yet, or met by a change.
    Entry,
    /// The same, of an entry of placed memory.
    Placed,
    /// A view of placed memory named by its record's words alone.
    Words,
}

pub(crate) fn unsaid(r: &Record) -> Unsaid {
    match r.generation >> KIND_SHIFT {
        0 => Unsaid::Entry,
        _ if r.carried[3] == ENTRY => Unsaid::Placed,
        _ => Unsaid::Words,
    }
}

/// Makes `view`'s host view in a staging slot, as a kept view of record
/// words `key`; what the list's entry is instead if it cannot.
fn make_kept(view: View, key: u64) -> Result<Arc<Kept>, Got> {
    let Some(heap) = heap() else {
        count(N::Direct);
        return Err(Got::Direct(view));
    };
    let Some(slot) = with_mine(|m| m.slot(heap)) else {
        count(N::Direct);
        return Err(Got::Direct(view));
    };
    let at = cpu(heap, slot);
    // Before the making: a change it does not see comes after.
    let stamp = SEQ.load(SeqCst);
    let null = of_nothing(&view);
    #[cfg(feature = "diagnostics")]
    {
        crate::nullviews::clear();
        crate::nullviews::path(crate::nullviews::PATH_LIST);
    }
    // With the bytes its raw view begins early by, for the slot's entry in
    // the heap's table of shifts.
    let resource = match super::host::make(&view, at) {
        Some((resource, shift)) => {
            super::host::write_shift(heap.shifts.as_deref(), heap.base + slot, shift);
            #[cfg(feature = "diagnostics")]
            if let Some(resource) = &resource {
                crate::host::shown_after_let_go(resource, heap.base + slot, "a staged view");
            }
            resource
        }
        // The title's own null view: the host's null view of its kind,
        // staged like any other.
        None if null => {
            super::host::null_for(&view, at);
            super::host::write_shift(heap.shifts.as_deref(), heap.base + slot, 0);
            None
        }
        None => {
            with_mine(|m| m.slots.push(slot));
            count(N::Refused + refused_kind(&view));
            return Err(Got::Refused(view));
        }
    };
    let range = range(&view);
    let placed = matches!(view, View::Placed(..));
    let buffer = range.is_some() && !matches!(&view, View::Placed(false, resource, _) if resource[0] != BUFFER);
    if null {
        count(N::Nulls);
    } else {
        count(N::Made + usize::from(placed) * 2 + usize::from(!buffer));
    }
    #[cfg(feature = "diagnostics")]
    if let Some(range) = range
        && placed
        && buffer
        && !null
    {
        let class = with_mine(|m| memory_class(&m.heap, range));
        count(N::PlacedClass + class);
    }
    // The bind path's finds (`drawstat::FINDS`): a buffer view's making
    // finds its copy, and resolving it below again.
    #[cfg(feature = "diagnostics")]
    if buffer {
        use super::host::drawstat;
        drawstat::add(drawstat::FINDS + drawstat::FIND_KINDS - 1, 1);
    }
    // The copy the view reads, as `readable` would resolve it now (after
    // `stamp`: a change it does not see comes after), if the memory it was
    // found by lies in `range`, whose changes make the view again (not so
    // for a view that begins past its buffer's end, found by its own
    // range).
    let resolved = match range {
        Some((start, end)) if buffer => super::host::buffer_copy_by(&view)
            .filter(|(_, (at, len))| *at >= start && at.saturating_add((*len).max(1)) <= end)
            .map(|((copy, at, len), _)| (copy.shared(), at, len)),
        _ => None,
    };
    // Of a texture view, what a use of it finds it to be, as `readable`
    // would find it now (after `stamp`, and after its host view made its
    // host copy): kept if it holds no host resource but the one the view's
    // own holds.
    let shows = resource.as_ref().map(windows::core::Interface::as_raw);
    let texture = if buffer || null { None } else { super::host::texture_use(&view) };
    let texture = texture.filter(|t| {
        t.side.twin.is_none()
            && t.side.copy.as_ref().is_none_or(|c| Some(windows::core::Interface::as_raw(&c.texture)) == shows)
    });
    let staged = Staged {
        slot,
        index: heap.base + slot,
        resource,
        #[cfg(feature = "diagnostics")]
        why: crate::nullviews::last(),
    };
    let is_texture = super::host::is_texture_view(&view);
    let kept = Arc::new(Kept {
        staged,
        view,
        is_texture,
        key,
        range,
        stamp,
        met: AtomicBool::new(false),
        resolved,
        texture,
        used: AtomicU64::new(0),
    });
    // (Nobody finds the slot yet: the caller puts the view where it is found.)
    say_needs(heap, slot, &kept.view, kept.texture.as_ref(), kept.resolved.as_ref(), Some(&kept));
    Ok(kept)
}

/// At the title's making of `view`, a placed view whose record words are
/// `i`, `generation`: a view of per-frame memory (a placed buffer view
/// whose memory lies in the graphics heap) is made now, by the calling
/// thread, in a slot of its set, unless it reads bytes of the fed heap,
/// of which none is made ([`bytes_words`]); the words its record carries
/// for either ([`super::Record::carried`]). A
/// shader view of a placed texture or of a mip handle, and a view of a
/// piece of a streamed buffer (`crate::pieces`), is given its entry of
/// [`PLACED_TABLE`], and its record carries that ([`named`]; its host view
/// is made at its first use). Zero words for any other view, or one not
/// made (no staging region yet, no slot free, refused).
pub(crate) fn carry(view: &View, i: u32, generation: u32) -> [u32; 5] {
    let View::Placed(unordered, resource, desc) = view else { return [0; 5] };
    let entry = |place: u64| {
        let r = Record { i, generation, carried: [0; 5] };
        match named(u64::from(generation) << 32 | u64::from(i), place) {
            Some((entry, at)) => entry_words(&r, entry, at),
            None => [0; 5],
        }
    };
    if resource[0] != BUFFER {
        let kind = generation >> KIND_SHIFT;
        return match range(view).filter(|_| !*unordered && (kind == PLACED || kind == MIP)) {
            Some((place, _)) => entry(place),
            None => [0; 5],
        };
    }
    if generation >> KIND_SHIFT != PLACED {
        return [0; 5];
    }
    let Some(range) = range(view) else { return [0; 5] };
    // A view of a piece: the piece's release ends it (`crate::pieces`).
    if crate::pieces::holds(range.0, 1) {
        count(N::NamedPieces);
        return entry(range.0);
    }
    // A view of bytes of the fed heap: the record carries where they lie,
    // and no view of them is made here.
    let way = if *unordered {
        Way::Unordered
    } else {
        match super::host::fed_bytes(resource, desc) {
            Ok((at, len)) => {
                ways::add(Way::Bytes);
                return bytes_words(&Record { i, generation, carried: [0; 5] }, at, len);
            }
            Err(super::host::NotFed::Typed) => Way::Typed,
            Err(super::host::NotFed::Outside) => Way::Outside,
        }
    };
    ways::add(way);
    let Some(heap) = heap() else { return [0; 5] };
    with_mine(|m| {
        m.begin();
        if !within(&m.heap, range.0, range.1) {
            return [0; 5];
        }
        let Ok((framed, position)) = m.frame(heap, view.clone(), range) else {
            return [0; 5];
        };
        count(N::Carried);
        #[cfg(feature = "diagnostics")]
        count(N::CarriedClass + memory_class(&m.heap, range));
        let r = Record { i, generation, carried: [0; 5] };
        carried_words(
            &r,
            &Carried { index: framed.index, slot: framed.slot, serial: m.set.serial, position },
        )
    })
}

/// A thread's own: the staging slots it took and has not used, its set of
/// views of per-frame memory, and the views it made at a bind in that set.
struct Mine {
    slots: Vec<u32>,
    set: Arc<FrameSet>,
    /// The frame it began `set` in.
    framed_in: u64,
    /// The views of per-frame memory it made at a bind since it began
    /// `set`, by record words.
    fallback: Map<Arc<Framed>>,
    /// The record words of those it made so in the set before it, of bytes
    /// all in the fed heap (with `CAIPI_CPU_PACK`; [`take_placed`]).
    before: std::collections::HashSet<u64, BuildHasherDefault<KeyHasher>>,
    /// The views it made in `set`.
    made: usize,
    /// The graphics heap's runs (`crate::regions::graphics_heap`), as of
    /// `heap_told` reservations told.
    heap: Vec<(u64, u64)>,
    heap_told: u64,
}

static MINES: Mutex<Vec<Arc<Mutex<Mine>>>> = Mutex::new(Vec::new());

thread_local! {
    static MINE: Arc<Mutex<Mine>> = {
        let mine = Arc::new(Mutex::new(Mine {
            slots: Vec::new(),
            set: FrameSet::new(),
            framed_in: 0,
            fallback: Map::default(),
            before: Default::default(),
            made: 0,
            heap: Vec::new(),
            heap_told: u64::MAX,
        }));
        MINES.lock().unwrap_or_else(|e| e.into_inner()).push(mine.clone());
        mine
    };
}

/// `f` with the calling thread's own locked (by that thread, and by the
/// submitting thread's sweep, which only tries).
fn with_mine<R>(f: impl FnOnce(&mut Mine) -> R) -> R {
    MINE.with(|m| f(&mut m.lock().unwrap_or_else(|e| e.into_inner())))
}

impl Mine {
    /// Before a view of per-frame memory is made or looked for: another set
    /// at a new frame, and the graphics heap's runs as told.
    fn begin(&mut self) {
        let frame = crate::frame::current();
        if frame != self.framed_in || self.made >= FRAMED_MOST {
            self.next_set(frame);
        }
        let told = crate::regions::told();
        if told != self.heap_told {
            self.heap_told = told;
            self.heap = crate::regions::graphics_heap();
        }
    }

    /// Ends the thread's set of views of per-frame memory and begins
    /// another: the old set ends when the thread lets go of it (its slots
    /// wait for the lists that may name them, [`retire`]), and a record that
    /// carries none of the new set's is made again in it.
    fn next_set(&mut self, frame: u64) {
        self.framed_in = frame;
        if self.made == 0 {
            return;
        }
        self.made = 0;
        self.before.clear();
        if crate::pack::asked(crate::pack::Part::Views) {
            // (Only of the fed heap's bytes to their end: what else a view
            // shows may change with nothing told.)
            let fed = self.fallback.iter().filter(|(_, f)| crate::heapfeed::holds(f.range.0, f.range.1 - f.range.0));
            self.before.extend(fed.map(|(key, _)| *key));
        }
        self.fallback.clear();
        self.set = FrameSet::new();
        count(N::Sets);
    }

    /// Makes `view`, a placed buffer view of per-frame memory `range`, in a
    /// slot of the thread's set: it and its place in the set; what the
    /// list's entry is instead if it cannot.
    fn frame(&mut self, heap: &Heap, view: View, range: (u64, u64)) -> Result<(Arc<Framed>, u32), Got> {
        let Some(slot) = self.slot(heap) else {
            count(N::Direct);
            return Err(Got::Direct(view));
        };
        // Before the making: a change it does not see comes after.
        let stamp = SEQ.load(SeqCst);
        #[cfg(feature = "diagnostics")]
        {
            crate::nullviews::clear();
            crate::nullviews::path(crate::nullviews::PATH_LIST);
        }
        let Some((resource, shift)) = super::host::make(&view, cpu(heap, slot)) else {
            self.slots.push(slot);
            count(N::Refused + refused_kind(&view));
            return Err(Got::Refused(view));
        };
        super::host::write_shift(heap.shifts.as_deref(), heap.base + slot, shift);
        #[cfg(feature = "diagnostics")]
        if let Some(resource) = &resource {
            crate::host::shown_after_let_go(resource, heap.base + slot, "a staged view");
        }
        #[cfg(feature = "diagnostics")]
        {
            use super::host::drawstat;
            drawstat::add(drawstat::FINDS + drawstat::FIND_KINDS - 1, 1);
        }
        // As for a kept view ([`make_kept`]).
        let resolved = super::host::buffer_copy_by(&view)
            .filter(|(_, (at, len))| *at >= range.0 && at.saturating_add((*len).max(1)) <= range.1)
            .map(|((copy, at, len), _)| (copy.shared(), at, len));
        let framed = Framed {
            is_texture: super::host::is_texture_view(&view),
            view,
            slot,
            index: heap.base + slot,
            range,
            stamp,
            resolved,
            #[cfg(feature = "diagnostics")]
            why: crate::nullviews::last(),
        };
        let (framed, position) = self.set.add(heap, framed, resource);
        self.made += 1;
        // A change told while it was made that meets it: its slot is not
        // its set's. (A change told after this look finds it in its set.)
        if SEQ.load(SeqCst) != stamp && met_since(stamp, range) {
            if heap.owner[slot as usize].compare_exchange(self.set.serial, 0, AcqRel, Relaxed).is_ok() {
                moved_now();
            }
            count(N::MetWhileMade);
        }
        Ok((framed, position))
    }

    /// A staging slot: one of the thread's, or of a block newly taken.
    fn slot(&mut self, heap: &Heap) -> Option<u32> {
        if let Some(slot) = self.slots.pop() {
            return Some(slot);
        }
        {
            let mut free = heap.free.lock().unwrap_or_else(|e| e.into_inner());
            let n = free.len().min(BLOCK as usize);
            let at = free.len() - n;
            self.slots.extend(free.drain(at..));
        }
        if self.slots.is_empty() {
            let first = heap.next.fetch_add(BLOCK, Relaxed);
            if first.checked_add(BLOCK).is_none_or(|end| end > heap.slots) {
                heap.next.fetch_sub(BLOCK, Relaxed);
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::warn!(
                        slots = heap.slots,
                        "staged views: the staged region is full; views are made at single slots of their lists"
                    )
                });
                return None;
            }
            self.slots.extend(first..first + BLOCK);
        }
        self.slots.pop()
    }
}

/// The title released a resource whose views were table entries
/// (`super::forget`): entry `i`'s view of `generation` answers no more.
/// Called with the view table locked.
pub(crate) fn forgot(i: u32, generation: u32) {
    count(N::Releases);
    if let Some(e) = entry_made(i) {
        let key = e.key.load(Acquire);
        if answers(key, generation) && e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_ok() {
            moved_now();
            count(N::Cleared);
        }
    }
}

/// Whether `view` is one the title made of no resource: a null view of its
/// own. It keeps one for each kind of view a shader declares (shader and
/// unordered views of 1D, 2D, cube or 2D array, and 3D textures and of
/// buffers), and its tables show them where a pass binds nothing.
pub(crate) fn of_nothing(view: &View) -> bool {
    matches!(view, View::Shader(0, _) | View::Unordered(0, ..))
}

/// What a view whose making was refused views, for the report: a shader
/// view of a texture (0) or of a buffer (1), an unordered view of a texture
/// (2) or of a buffer (3), a placed buffer view (4), a placed texture view
/// (5).
fn refused_kind(view: &View) -> usize {
    let buffer = |r: &usize| usize::from(crate::resource::buffer_bytes(*r as This).is_some());
    match view {
        View::Shader(r, _) => buffer(r),
        View::Unordered(r, ..) => 2 + buffer(r),
        View::Placed(_, resource, _) if resource[0] == BUFFER => 4,
        _ => 5,
    }
}

/// The addresses whose changes ([`changed`]) `view` is made again for: the
/// title memory a buffer view's host copy is found by; the address of a
/// placed texture (for the title's texture events, and for
/// `crate::formatviews`: a view in another format there is a view of the
/// texture the host writes there, while one does); none for another view
/// of a texture.
fn range(view: &View) -> Option<(u64, u64)> {
    match view {
        View::Placed(false, resource, desc) if resource[0] != BUFFER => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            Some((address, address.saturating_add(1)))
        }
        View::Placed(_, resource, desc) if resource[0] == BUFFER => {
            let len = u64::from(resource[4]) | u64::from(resource[5]) << 32;
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            Some((address, address.saturating_add(len.max(1))))
        }
        View::Shader(r, _) | View::Unordered(r, _, _) => {
            let (data, len) = crate::resource::buffer_bytes(*r as This)?;
            Some((data as u64, (data as u64).saturating_add(len.max(1))))
        }
        _ => None,
    }
}

/// Every [`SWEEP_FRAMES`] frames, or in as many parts, one each frame (the item
/// `sweep` of `CAIPI_TITLE_TASKS`: all at once takes the thread that submits
/// 2.6 ms, 12/23): lets go of the kept views no list used for [`IDLE_FRAMES`]
/// frames and of those that answer no more, and ends the sets of threads that
/// make views no more. Called before a submission starts, by the thread that
/// submits.
pub(crate) fn sweep() {
    static SWEPT: AtomicU64 = AtomicU64::new(0);
    let frame = crate::frame::current();
    let last = SWEPT.load(Relaxed);
    static SPREAD: crate::title_tasks::Item = crate::title_tasks::Item::new("sweep");
    static PARTS: AtomicUsize = AtomicUsize::new(0);
    let spread = SPREAD.on();
    let every = if spread { 1 } else { SWEEP_FRAMES };
    if frame < last + every || SWEPT.compare_exchange(last, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    let now = frame + 1;
    // The pages and maps of this part: each comes by once in its frames.
    let part = PARTS.fetch_add(1, Relaxed) % SWEEP_FRAMES as usize;
    let looked = |n: usize| !spread || n % SWEEP_FRAMES as usize == part;
    use crate::title_tasks::Count;
    static SWEEPS: [Count; 2] = [Count::new("sweeps of the staged views"), Count::new("their microseconds")];
    let started = std::time::Instant::now();
    for (table, ranged, let_go) in [(&TABLE, &RANGED, N::LetGo), (&PLACED_TABLE, &RANGED_ENTRIES, N::LetGoPlaced)] {
        let mut gone: Vec<Ended> = Vec::new();
        for (p, page) in table.0.iter().enumerate().filter(|(p, _)| looked(*p)) {
            let Some(page) = page.get() else { continue };
            for (n, e) in page.iter().enumerate() {
                let used = e.used.load(Relaxed);
                if used == 0 {
                    continue;
                }
                let key = e.key.load(Acquire);
                if key != 0
                    && (used + IDLE_FRAMES >= now
                        || met_lately(key as u32, now)
                        || e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_err())
                {
                    continue;
                }
                // Idle eviction does not call `moved_now()`: any live list
                // that already named this slot keeps it valid until `Live::end`
                // via `retire_all` below, and nothing changed the underlying
                // memory. Skipping `moved_now()` prevents invalidating every
                // recording thread's `Built` table cache on periodic sweeps.
                // (Busy: a making; looked at again next time.)
                let Ok(mut held) = e.kept.try_lock() else { continue };
                if e.key.load(Acquire) != 0 {
                    continue;
                }
                e.used.store(0, Relaxed);
                // Its key cleared, then its place: it answers no more, and
                // ends.
                e.view.store(std::ptr::null_mut(), Release);
                if let Some(kept) = held.take() {
                    count(let_go);
                    gone.push(Ended::Kept(kept));
                }
                // Under the entry's lock: a making of it inserts its range so.
                if let Some(ranged) = ranged.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    ranged.remove((p * PAGE + n) as u32);
                }
            }
        }
        if !gone.is_empty() {
            retire_all(gone);
        }
    }
    for (_, shared) in SHARED.iter().enumerate().filter(|(n, _)| looked(*n)) {
        // (Retired and let go after the locks.)
        let mut gone: Vec<Arc<Kept>> = Vec::new();
        let mut unindexed: Vec<Arc<Kept>> = Vec::new();
        if let Some(shared) = shared.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let idle: Vec<u64> = shared
                .iter()
                .filter(|(_, view)| view.used.load(Relaxed) + IDLE_FRAMES < now && !met_lately(view.staged.index, now))
                .map(|(key, _)| *key)
                .collect();
            gone.extend(idle.iter().filter_map(|key| shared.remove(key)));
            gone.iter().for_each(hide_by_words);
            if gone.iter().any(|view| view.range.is_some())
                && let Some(ranged) = RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
            {
                unindexed.extend(gone.iter().filter(|view| view.range.is_some()).filter_map(|view| ranged.remove(view.key)));
            }
            count_n(N::LetGoPlaced, gone.len() as u64);
        }
        // Out of their map and its index, they end.
        retire_all(gone.into_iter().map(Ended::Kept));
        drop(unindexed);
    }
    // Threads that make views of per-frame memory no more: their sets end.
    let mines: Vec<Arc<Mutex<Mine>>> = MINES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for mine in mines {
        let Ok(mut mine) = mine.try_lock() else { continue };
        if frame >= mine.framed_in + 16 {
            mine.next_set(frame);
        }
    }
    SWEEPS[0].add(1);
    SWEEPS[1].add(started.elapsed().as_micros() as u64);
}

/// What [`carry`] made of a placed buffer view named whole in its record,
/// at the title's call: bytes of the fed heap, or why not.
#[derive(Clone, Copy)]
pub(crate) enum Way {
    /// Bytes of the fed heap: the record carries their place and no view
    /// is made.
    Bytes,
    /// Made as a view: typed; unordered access; its buffer or bytes not
    /// wholly in the fed heap (outside the graphics heap, or no heap fed).
    Typed,
    Unordered,
    Outside,
}

/// The counts of [`Way`]. The title's recording threads make tens of
/// thousands of these views a frame: each thread counts for itself and adds
/// to the totals [`ways::TOGETHER`] at a time (a report is short of what
/// threads still hold), and only where a report is printed (a diagnostics
/// build, or with the card's time, `crate::cardzones::times`), as
/// `crate::tablefill` counts.
pub(crate) mod ways {
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::Way;

    const N: usize = Way::Outside as usize + 1;
    static TOTAL: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

    struct Local {
        counts: [Cell<u64>; N],
        adds: Cell<u32>,
    }

    thread_local! {
        static LOCAL: Local = const { Local { counts: [const { Cell::new(0) }; N], adds: Cell::new(0) } };
    }

    /// A thread's counts go to the totals after this many.
    pub(crate) const TOGETHER: u32 = 256;

    pub(crate) fn add(way: Way) {
        if !(cfg!(feature = "diagnostics") || crate::cardzones::times()) {
            return;
        }
        LOCAL.with(|l| {
            let c = &l.counts[way as usize];
            c.set(c.get() + 1);
            l.adds.set(l.adds.get() + 1);
            if l.adds.get() == TOGETHER {
                l.adds.set(0);
                for (total, mine) in TOTAL.iter().zip(&l.counts) {
                    match mine.replace(0) {
                        0 => {}
                        v => {
                            total.fetch_add(v, Relaxed);
                        }
                    }
                }
            }
        });
    }

    /// The counts since the last call with `seen`, per frame, as text.
    fn text(seen: &Mutex<[u64; N]>, frames: f64) -> String {
        let v: [f64; N] = {
            let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
            std::array::from_fn(|i| {
                let now = TOTAL[i].load(Relaxed);
                let n = now.wrapping_sub(seen[i]);
                seen[i] = now;
                n as f64 / frames.max(1.0)
            })
        };
        let at = |w: Way| v[w as usize];
        format!(
            "{:.0} of bytes of the fed heap, no view made (their records carry the bytes' place); made as views: {:.0} \
             typed, {:.0} unordered, {:.0} outside the fed heap",
            at(Way::Bytes),
            at(Way::Typed),
            at(Way::Unordered),
            at(Way::Outside),
        )
    }

    /// The diagnostics report's line.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn line(frames: f64) {
        static SEEN: Mutex<[u64; N]> = Mutex::new([0; N]);
        tracing::debug!("  placed buffer views at the title's making per frame: {}", text(&SEEN, frames));
    }

    /// Behind the report of the card's time (`CAIPI_CARD_TIMES`): the
    /// counts since the last report, `frames` being the frames of that time.
    pub(crate) fn report(frames: f64) {
        static SEEN: Mutex<[u64; N]> = Mutex::new([0; N]);
        tracing::info!(
            "placed buffer views at the title's making (CAIPI_CARD_TIMES), per frame over {frames:.0} frames: {}",
            text(&SEEN, frames)
        );
    }
}

/// Counts for the report (diagnostics builds; nothing otherwise).
#[derive(Clone, Copy)]
#[allow(dead_code)]
enum N {
    /// Kept views made: table entries' buffer views, their texture views,
    /// placed buffer views, placed texture views (kept by address); the
    /// title's null views.
    Made = 0,
    Nulls = 4,
    /// Not staged: no staging slot free; the view's making refused, by
    /// what it views ([`refused_kind`]).
    Direct = 5,
    Refused = 6,
    /// The record names no view (any more); a kept view of placed memory
    /// found at a use with a change having met it.
    Gone = 12,
    Stale = 13,
    /// Changes and releases told; views they cleared; views met by a
    /// change while they were made.
    Releases = 14,
    Cleared = 15,
    MetWhileMade = 16,
    /// Let go by the sweep: kept views of the table, of placed memory.
    LetGo = 17,
    LetGoPlaced = 18,
    /// Views of per-frame memory: made at the title's making, its record
    /// carrying the slot; found and made at a bind (none carried); sets
    /// begun.
    Carried = 19,
    FallbackFound = 20,
    FallbackMade = 21,
    Sets = 22,
    /// Placed buffer views made, by [`memory_class`]: kept, carried.
    PlacedClass = 23,
    CarriedClass = 26,
    /// What the changes told looked at: kept views of the table with a
    /// range, views of per-frame memory; changes outside the memory of
    /// every view of per-frame memory; views kept by address and entries
    /// of placed textures with a range; the size classes of the range
    /// indexes searched (a class none of
    /// whose blocks a change touches is not).
    Looked = 29,
    LookedFramed = 30,
    PastFrames = 31,
    LookedPlaced = 32,
    Searched = 33,
    /// Entries of [`PLACED_TABLE`]: given at a view's write, a write of a
    /// record that had one, ended at their texture's leaving; binds of a
    /// record whose entry had ended.
    Named = 34,
    NamedAgain = 35,
    NamedEnded = 36,
    NamedGone = 37,
    /// Of those given or written again: views of pieces of streamed
    /// buffers.
    NamedPieces = 38,
    /// Ended and waiting for the lists that may name them ([`retire`]):
    /// kept views, sets of views of per-frame memory.
    EndedViews = 39,
    EndedSets = 40,
    /// Views kept by address a change met at its event ([`changed`]): each
    /// moved [`MOVED`].
    MetPlaced = 41,
    /// Sets of views of per-frame memory a change skipped by their
    /// [`RangeFilter`]; sets whose filter fell back to its bounds (`wide`).
    SkippedFramed = 42,
    WideSets = 43,
    /// Sets of views of per-frame memory a change looked through (not
    /// skipped); sets ended by how many of their filter's 256 block bits
    /// were set: under 64, under 128, under 192, the rest.
    LookedSets = 44,
    BloomBits = 45,
    End = 49,
}

#[cfg(feature = "diagnostics")]
static COUNTS: [AtomicU64; N::End as usize] = [const { AtomicU64::new(0) }; N::End as usize];

fn count(n: impl Into<usize>) {
    count_n(n, 1);
}

#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
fn count_n(n: impl Into<usize>, by: u64) {
    #[cfg(feature = "diagnostics")]
    COUNTS[n.into()].fetch_add(by, Relaxed);
}

impl From<N> for usize {
    fn from(n: N) -> usize {
        n as usize
    }
}

impl std::ops::Add<usize> for N {
    type Output = usize;
    fn add(self, k: usize) -> usize {
        self as usize + k
    }
}

/// The report's lines (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    super::host::shifts_line(frames);
    super::shapes_line(frames);
    super::records_line(frames);
    let c: Vec<u64> = COUNTS.iter().map(|c| c.swap(0, Relaxed)).collect();
    let per = |n: usize| c[n] as f64 / frames;
    static SEEN: AtomicU64 = AtomicU64::new(0);
    let changes = SEQ.load(Relaxed);
    let changes = changes - SEEN.swap(changes, Relaxed);
    let mut kept = 0;
    for page in TABLE.0.iter().filter_map(OnceLock::get) {
        kept += page.iter().filter(|e| e.key.load(Relaxed) != 0).count();
    }
    let mut kept_named = 0;
    for page in PLACED_TABLE.0.iter().filter_map(OnceLock::get) {
        kept_named += page.iter().filter(|e| e.key.load(Relaxed) != 0).count();
    }
    let named = NAMED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |n| n.by_record.len());
    tracing::debug!(
        "  entries of views of placed memory whose end is told (placed textures, mip handles, pieces of streamed \
         buffers) per frame: {:.1} given at a view's write and {:.1} writes of a record that had one ({:.1} of both \
         views of pieces), {:.1} ended at the leaving of what they view, {:.1} binds of a record whose entry had \
         ended (named by its words); now {named} entries, {kept_named} with a kept view",
        per(N::Named.into()),
        per(N::NamedAgain.into()),
        per(N::NamedPieces.into()),
        per(N::NamedEnded.into()),
        per(N::NamedGone.into()),
    );
    // The views kept by address, by what they view and where: these are
    // the ones a bind still searches for ([`take_placed`]).
    {
        let mut views: Vec<(bool, bool, Option<u64>, [bool; 3])> = Vec::new();
        let mut in_pieces = 0u32;
        for shared in &SHARED {
            if let Some(shared) = shared.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                views.extend(shared.values().map(|k| {
                    let texture = super::host::is_texture_view(&k.view);
                    let unordered = matches!(k.view, View::Placed(true, ..));
                    let copy = k.resolved.as_ref().map(|(copy, ..)| [copy.window(), copy.owned(), copy.fed()]);
                    (texture, unordered, k.range.map(|r| r.0), copy.unwrap_or([false; 3]))
                }));
            }
        }
        let [mut textures, mut unordered, mut in_buffer, mut window, mut owned, mut fed, mut unresolved] = [0u32; 7];
        for (texture, is_unordered, at, [is_window, is_owned, is_fed]) in &views {
            textures += u32::from(*texture);
            unordered += u32::from(*is_unordered);
            in_buffer += u32::from(at.is_some_and(|at| crate::shadow::extent(at).is_some()));
            in_pieces += u32::from(at.is_some_and(|at| crate::pieces::holds(at, 1)));
            window += u32::from(*is_window);
            owned += u32::from(*is_owned);
            fed += u32::from(*is_fed);
            unresolved += u32::from(!(*is_window || *is_owned || *is_fed) && !*texture);
        }
        tracing::debug!(
            "  views kept by address now (a bind searches for each): {} in all, {textures} of textures, {unordered} \
             unordered; {in_buffer} begin inside a title buffer registered at its address, {in_pieces} in the range of \
             the streamed buffers' pieces; by their host copy: \
             {window} a window of memory outside buffers, {owned} a buffer the GPU owns, {fed} the fed heap's, \
             {unresolved} of buffers with another copy or none resolved",
            views.len()
        );
    }
    let ranged = RANGED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, Ranged::len);
    let ranged_placed = RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, Ranged::len);
    let placed: usize =
        SHARED.iter().map(|m| m.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, HashMap::len)).sum();
    let (taken, back, slots) = heap().map_or((0, 0, 0), |h| {
        (h.next.load(Relaxed), h.free.lock().unwrap_or_else(|e| e.into_inner()).len(), h.slots)
    });
    let refused: u64 = c[N::Refused as usize..N::Refused as usize + 6].iter().sum();
    tracing::debug!(
        "  staged views per frame: {:.0} kept views made (table entries' buffer views {:.0} and texture views {:.0}, \
         placed buffer views {:.0} and placed texture views {:.0} kept by address, the title's null views {:.0}), {:.0} \
         made at a single slot (no staging slot), {:.0} refused by their making (shader views of textures {:.0} and of \
         buffers {:.0}, unordered views of textures {:.0} and of buffers {:.0}, placed buffer views {:.0}, placed \
         texture views {:.0}), {:.0} records naming no view; {:.1} changes and {:.1} releases of resources with views \
         told ({:.1} of the changes outside the memory of all views of per-frame memory; the changes searched {:.1} size \
         classes of the kept views' ranges and looked at {:.1} \
         kept views of table entries, {:.1} kept by address and {:.1} views of per-frame memory, looking through {:.1} sets of them and \
         skipping {:.1} by their range filter; {:.1} sets went wide; sets ended with their filter's bits set \
         under a quarter, a half, three quarters, more: {:.1}/{:.1}/{:.1}/{:.1}), {:.1} staged views \
         they cleared at the event and {:.1} kept by address they met at the event, {:.1} met by one while made, {:.1} \
         kept by address found met at a use; let go {:.1} \
         kept views of table entries and {:.1} kept by address (idle {IDLE_FRAMES} frames, or cleared); now {kept} kept \
         views of table entries ({ranged} with a range), {placed} kept by address ({ranged_placed} with a range), {taken} of \
         {slots} staging slots handed out ({back} given back)",
        per(N::Made + 0) + per(N::Made + 1) + per(N::Made + 2) + per(N::Made + 3) + per(N::Nulls.into()),
        per(N::Made + 0),
        per(N::Made + 1),
        per(N::Made + 2),
        per(N::Made + 3),
        per(N::Nulls.into()),
        per(N::Direct.into()),
        refused as f64 / frames,
        per(N::Refused + 0),
        per(N::Refused + 1),
        per(N::Refused + 2),
        per(N::Refused + 3),
        per(N::Refused + 4),
        per(N::Refused + 5),
        per(N::Gone.into()),
        changes as f64 / frames,
        per(N::Releases.into()),
        per(N::PastFrames.into()),
        per(N::Searched.into()),
        per(N::Looked.into()),
        per(N::LookedPlaced.into()),
        per(N::LookedFramed.into()),
        per(N::LookedSets.into()),
        per(N::SkippedFramed.into()),
        per(N::WideSets.into()),
        per(N::BloomBits + 0),
        per(N::BloomBits + 1),
        per(N::BloomBits + 2),
        per(N::BloomBits + 3),
        per(N::Cleared.into()),
        per(N::MetPlaced.into()),
        per(N::MetWhileMade.into()),
        per(N::Stale.into()),
        per(N::LetGo.into()),
        per(N::LetGoPlaced.into()),
    );
    let [alive, _, given_back, given] = SETS.each_ref().map(|n| n.load(Relaxed));
    let held: usize = {
        let open: Vec<Arc<FrameSet>> =
            OPEN_SETS.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
        open.iter().map(|set| set.len()).sum()
    };
    tracing::debug!(
        "  views of per-frame memory per frame (placed buffer views in the title's graphics heap, in a slot of a \
         thread's set for the frame): {:.0} made at the title's making of the view, its record carrying the slot (in \
         the transient pool {:.0}, elsewhere in the graphics heap {:.0}); {:.0} made at a bind (no slot carried, or one \
         a change met) and {:.0} found again so; placed buffer views kept by address, by where their memory lies: \
         transient pool {:.0}, elsewhere in the graphics heap {:.0}, anywhere else {:.0}; {:.1} sets begun; now \
         {alive} sets not ended with {held} slots; since the start {given_back} sets given back with {given} slots",
        per(N::Carried.into()),
        per(N::CarriedClass + 0),
        per(N::CarriedClass + 1),
        per(N::FallbackMade.into()),
        per(N::FallbackFound.into()),
        per(N::PlacedClass + 0),
        per(N::PlacedClass + 1),
        per(N::PlacedClass + 2),
        per(N::Sets.into()),
    );
    let (waiting, live, oldest, serial) = {
        let order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
        (order.ended.len(), order.live.len(), order.live.first().copied(), order.serial)
    };
    let oldest = oldest.map_or_else(|| "none".to_owned(), |first| format!("made live {} lists ago", serial - first));
    static SERIAL_SEEN: AtomicU64 = AtomicU64::new(0);
    let made_live = serial - SERIAL_SEEN.swap(serial, Relaxed);
    tracing::debug!(
        "  the order of lists (staged views are given back only when no list that may name them is live) per frame: \
         {:.0} lists made live, {:.0} kept views and {:.1} sets of views of per-frame memory ended; now {waiting} \
         wait, {live} lists are live, the oldest {oldest}",
        made_live as f64 / frames,
        per(N::EndedViews.into()),
        per(N::EndedSets.into()),
    );
    ways::line(frames);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a view asks of a list keeps its kind and what it lends as one
    /// word; an empty word says nothing is known.
    #[test]
    fn what_a_view_asks_is_one_word() {
        let copy = Lent(0x7ff6_1234_5670 as *const crate::shadow::Shadow);
        let texture = Lent(0x0123_4567_89a8 as *const crate::resource::HostTexture);
        assert!(matches!(Needs::of_word(0), Needs::Unknown));
        assert_eq!(Needs::Unknown.word(), 0);
        assert!(matches!(Needs::of_word(Needs::Nothing.word()), Needs::Nothing));
        assert!(matches!(Needs::of_word(Needs::Fed.word()), Needs::Fed));
        assert!(matches!(Needs::of_word(Needs::Held(copy).word()), Needs::Held(c) if c.0 == copy.0));
        assert!(matches!(Needs::of_word(Needs::Object(copy).word()), Needs::Object(c) if c.0 == copy.0));
        assert!(matches!(Needs::of_word(Needs::Texture(texture).word()), Needs::Texture(t) if t.0 == texture.0));
        assert!(matches!(Needs::of_word(Needs::TextureEach(texture).word()), Needs::TextureEach(t) if t.0 == texture.0));
        assert!(matches!(Needs::of_word(Needs::HeldAny(copy).word()), Needs::HeldAny(c) if c.0 == copy.0));
        let view = Lent(0x0222_3334_4450 as *const Kept);
        assert!(matches!(Needs::of_word(Needs::View(view).word()), Needs::View(v) if v.0 == view.0));
    }

    /// The view itself is lent where its use is not known, or known of a read
    /// alone and shaders write through it; never where it may not be.
    #[test]
    fn a_view_is_lent_where_its_word_does_not_do() {
        let (read, write) = (View::Placed(false, [1; 14], [0; 16]), View::Placed(true, [1; 14], [0; 16]));
        let copy = Lent(0x7ff6_1234_5670 as *const crate::shadow::Shadow);
        let kept = Some(Lent(0x0222_3334_4450 as *const Kept));
        for view in [&read, &write] {
            assert!(matches!(more_of(Needs::Unknown, view, None, kept), Needs::View(v) if v.0 == kept.unwrap().0));
            assert!(matches!(more_of(Needs::Unknown, view, None, None), Needs::Unknown));
            assert!(matches!(more_of(Needs::Nothing, view, None, kept), Needs::Nothing));
            assert!(matches!(more_of(Needs::Fed, view, None, kept), Needs::Fed));
            assert!(matches!(more_of(Needs::Held(copy), view, None, None), Needs::Held(_)));
        }
        assert!(matches!(more_of(Needs::Held(copy), &read, None, kept), Needs::Held(_)));
        assert!(matches!(more_of(Needs::Object(copy), &read, None, kept), Needs::Object(_)));
        assert!(matches!(more_of(Needs::Held(copy), &write, None, kept), Needs::View(_)));
        assert!(matches!(more_of(Needs::Object(copy), &write, None, kept), Needs::View(_)));
        assert!(matches!(more_of(Needs::Held(copy), &View::Unordered(0x1000, 0, None), None, kept), Needs::View(_)));
    }

    /// A view kept by address is found by its words with no lock while it is in
    /// its map and no change met it; another at its place takes it over.
    #[test]
    fn a_view_is_found_by_its_words_until_it_is_hidden() {
        let kept = |key: u64, index: u32| {
            Arc::new(Kept {
                staged: Staged {
                    slot: 0,
                    index,
                    resource: None,
                    #[cfg(feature = "diagnostics")]
                    why: 0,
                },
                view: View::Placed(false, [1; 14], [0; 16]),
                key,
                range: None,
                stamp: 0,
                met: AtomicBool::new(false),
                resolved: None,
                texture: None,
                is_texture: false,
                used: AtomicU64::new(0),
            })
        };
        let key = u64::from(PLACED << KIND_SHIFT | 5) << 32 | 0x0077_7777;
        let first = kept(key, 41);
        assert_eq!(words_answer(key), None);
        show_by_words(&first, 0);
        assert_eq!(words_answer(key), Some((41, false)));
        // A change that met it: it answers no more, though it is there still.
        first.met.store(true, Release);
        assert_eq!(words_answer(key), None);
        hide_by_words(&first);
        let second = kept(key, 42);
        show_by_words(&second, 0);
        // (The one before, hidden late, does not hide the new one.)
        hide_by_words(&first);
        assert_eq!(words_answer(key), Some((42, false)));
        // Another view's words at the same place are not answered for.
        let other = (1..).map(|n| key + n).find(|&k| std::ptr::eq(words_place(k), words_place(key))).unwrap();
        assert_eq!(words_answer(other), None);
        let third = kept(other, 43);
        show_by_words(&third, 0);
        assert_eq!((words_answer(key), words_answer(other)), (None, Some((43, false))));
        hide_by_words(&second);
        assert_eq!(words_answer(other), Some((43, false)));
        // Reservations told since: what was found before them is not kept.
        show_by_words(&second, 1);
        assert_eq!((words_answer(key), words_answer(other)), (Some((42, false)), None));
        show_by_words(&third, 1);
        hide_by_words(&third);
        assert_eq!((words_answer(key), words_answer(other)), (None, None));
    }

    /// A view made at a bind in a frame, by whichever thread, is known for some
    /// frames after it, and not within it.
    #[test]
    fn a_view_made_at_a_bind_is_known_in_later_frames() {
        let mut made = MadeAtBind::default();
        made.made(7, 100);
        assert!(!made.before(7, 100) && made.before(7, 101) && made.before(7, 100 + MadeAtBind::FRAMES));
        assert!(!made.before(7, 101 + MadeAtBind::FRAMES) && !made.before(8, 101) && !made.before(7, 99));
        // Old ones make room, and a frame of too many does not grow it.
        for key in 0..3 * MadeAtBind::MOST as u64 {
            made.made(1000 + key, 200);
            assert!(made.0.len() <= MadeAtBind::MOST);
        }
        assert!(!made.before(7, 201));
    }

    /// Only a view of nothing and a texture of the registry's ask nothing of
    /// a list; what the view alone cannot tell is found from it at each use.
    #[test]
    fn a_view_asks_nothing_only_where_a_use_finds_nothing() {
        use crate::descriptor::host::{TextureSide, TextureUse};
        let placed = View::Placed(false, [2; 14], [0; 16]);
        let object = View::Shader(0x1000, None);
        let of = |placed: Option<View>, side: TextureSide| Some(TextureUse { placed, side });
        let asks = |view: &View, used: Option<TextureUse>| needs_of(view, used.as_ref(), None);
        assert!(matches!(asks(&View::Shader(0, None), None), Needs::Nothing));
        assert!(matches!(asks(&View::Unordered(0, 0, None), None), Needs::Nothing));
        assert!(matches!(asks(&placed, of(None, TextureSide::default())), Needs::Nothing));
        // Not one whose use was not found at its making, one over a texture
        // object, one with an alias, a cast, or an unordered one.
        assert!(matches!(asks(&placed, None), Needs::Unknown));
        assert!(matches!(asks(&placed, of(Some(object.clone()), TextureSide::default())), Needs::Unknown));
        let alias = TextureSide { alias: Some(0x2000), ..TextureSide::default() };
        assert!(matches!(asks(&placed, of(Some(object.clone()), alias)), Needs::Unknown));
        let cast = TextureSide { cast: true, ..TextureSide::default() };
        assert!(matches!(asks(&placed, of(Some(object.clone()), cast)), Needs::Unknown));
        assert!(matches!(asks(&object, of(None, TextureSide::default())), Needs::Unknown));
        assert!(matches!(asks(&View::Unordered(0x1000, 0, None), of(None, TextureSide::default())), Needs::Unknown));
        // A buffer with no copy found.
        assert!(matches!(asks(&View::Placed(false, [1; 14], [0; 16]), None), Needs::Unknown));
    }

    /// A buffer's copy the list only holds is lent with its count as it was.
    #[test]
    #[ignore = "requires D3D12; one small buffer, no title"]
    fn a_copy_lent_keeps_its_count() {
        let host = crate::host::host().unwrap();
        let buffer = host.uav_buffer(crate::hostmem::Pool::Copies, 1 << 16).unwrap();
        let copy = Arc::new(crate::shadow::Shadow::pieces(buffer, 0x7000_0000, 1 << 16));
        let view = View::Placed(false, [1; 14], [0; 16]);
        let Needs::Held(lent) = Needs::of_word(needs_of(&view, None, Some(&copy)).word()) else { panic!("not held") };
        let held = lent.with(|lent| {
            assert!(Arc::ptr_eq(lent, &copy) && Arc::strong_count(&copy) == 1);
            lent.clone()
        });
        assert_eq!(Arc::strong_count(&copy), 2);
        drop(held);
        assert_eq!(Arc::strong_count(&copy), 1);
    }

    /// A use noted by its slot, up to [`NOTED_EVERY`] frames late, keeps a
    /// view as long as one noted at every frame, and none noted does not.
    #[test]
    fn a_use_noted_late_keeps_a_view_as_long() {
        assert!(!noted_keeps(0, 1));
        for last in 100..100 + NOTED_EVERY {
            // (The note stands from 100: the next is at 100 + NOTED_EVERY.)
            assert!(noted_keeps(100, last + IDLE_FRAMES));
        }
        assert!(!noted_keeps(100, 100 + NOTED_EVERY + IDLE_FRAMES + 1));
    }

    /// Only a record that carries no entry of placed memory is named by its
    /// words, whatever slot it carries.
    #[test]
    fn records_named_by_their_words() {
        let r = |kind: u32, carried| Record { i: 7, generation: kind << KIND_SHIFT | 5, carried };
        let key = u64::from(PLACED << KIND_SHIFT | 5) << 32 | 7;
        assert_eq!(by_words(&r(PLACED, [0; 5])), Some(key));
        let slot = carried_words(&r(PLACED, [0; 5]), &Carried { index: 0, slot: 3, serial: 9, position: 2 });
        assert_eq!(by_words(&r(PLACED, slot)), Some(key));
        assert_eq!(by_words(&r(PLACED, entry_words(&r(PLACED, [0; 5]), 3, 1))), None);
        assert_eq!(by_words(&r(MIP, [0; 5])), None);
        assert_eq!(by_words(&r(0, [0; 5])), None);
        assert!(matches!(unsaid(&r(0, [0; 5])), Unsaid::Entry));
        assert!(matches!(unsaid(&r(PLACED, entry_words(&r(PLACED, [0; 5]), 3, 1))), Unsaid::Placed));
        assert!(matches!(unsaid(&r(PLACED, [0; 5])), Unsaid::Words));
    }

    #[test]
    fn range_filter_never_has_false_negatives_across_edges_and_wide_ranges() {
        let filter = RangeFilter::new();
        assert!(!filter.may_meet(0, u64::MAX));

        // Single-block and multi-block views (up to BLOOM_MAX_BLOCKS = 8).
        let recorded = [
            (0x10_0000u64, 0x10_0400u64),
            (0x20_F000, 0x22_1000), // spans 3 blocks
            (0x50_0000, 0x57_FFFF), // spans 8 blocks (max bloom)
        ];
        for &(a, b) in &recorded {
            filter.record(a, b);
        }
        assert!(!filter.wide.load(Relaxed));

        // Exact non-overlapping boundaries below min / above max must reject.
        assert!(!filter.may_meet(0x0F_0000, 0x10_0000));
        assert!(!filter.may_meet(0x57_FFFF, 0x60_0000));
        // Every recorded range and sub-range/overlap must match.
        for &(a, b) in &recorded {
            assert!(filter.may_meet(a, b));
            assert!(filter.may_meet(a.saturating_sub(16), a + 1));
            assert!(filter.may_meet(b - 1, b + 16));
            assert!(filter.may_meet((a + b) / 2, (a + b) / 2 + 1));
        }
        // Very wide query (> QUERY_MAX_BLOCKS) inside [min, max) must match.
        assert!(filter.may_meet(0x10_0000, 0x58_0000));

        // Disjoint hole in the middle that hashes to unset bloom bits should reject.
        let rejected = (0x30u64..0x4Fu64)
            .filter(|&blk| !filter.may_meet(blk << 16, (blk + 1) << 16))
            .count();
        assert!(rejected > 20, "expected bloom filter to reject most disjoint interior blocks, rejected {rejected}");

        // Adding a >8-block view triggers `wide` fallback while preserving zero false negatives.
        filter.record(0x80_0000, 0x90_0000);
        assert!(filter.wide.load(Relaxed));
        assert!(filter.may_meet(0x85_0000, 0x85_0100));
        assert!(!filter.may_meet(0x90_0000, 0xA0_0000));
    }

    #[test]
    fn range_filter_matches_linear_oracle_under_random_queries() {
        let mut seed = 0x1234_5678_9ABC_DEF0u64;
        let mut next = || {
            seed ^= seed >> 12;
            seed ^= seed << 25;
            seed ^= seed >> 27;
            seed.wrapping_mul(0x2545_f491_4f6c_dd1d)
        };
        for _ in 0..16 {
            let filter = RangeFilter::new();
            let mut ranges = Vec::new();
            for _ in 0..64 {
                let start = (next() & 0x0FFF_FFF0) + 0x1_0000_0000;
                let len = (next() % (256 * 1024)) + 1;
                let end = start + len;
                filter.record(start, end);
                ranges.push((start, end));
            }
            for _ in 0..500 {
                let q0 = (next() & 0x0FFF_FFF0) + 0x1_0000_0000;
                let q1 = q0 + (next() % (128 * 1024)) + 1;
                let overlaps = ranges.iter().any(|&(a, b)| a < q1 && q0 < b);
                if overlaps {
                    assert!(filter.may_meet(q0, q1), "false negative for {q0:#x}..{q1:#x}");
                }
            }
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_frameset_changed_scan_vs_filter() {
        use std::hint::black_box;
        use std::time::Instant;

        // Simulate 8 recording threads, each with 16,384 framed views in distinct 4 MiB transient arenas.
        let sets = 8usize;
        let per_set = 16_384usize;
        let boxed: Vec<Vec<Arc<(u64, u64, u32)>>> = (0..sets)
            .map(|t| {
                let base = 0x1_0000_0000u64 + (t as u64) * 0x1000_0000;
                (0..per_set)
                    .map(|i| {
                        let a = base + (i as u64) * 256;
                        Arc::new((a, a + 256, i as u32))
                    })
                    .collect()
            })
            .collect();
        let filters_and_ranges: Vec<(RangeFilter, Vec<(u64, u64, u32)>)> = boxed
            .iter()
            .map(|v| {
                let f = RangeFilter::new();
                let mut r = Vec::with_capacity(v.len());
                for item in v {
                    f.record(item.0, item.1);
                    r.push(**item);
                }
                (f, r)
            })
            .collect();

        let iters = 2_000usize;
        // 1. Disjoint change inside global [FRAMED_FROM, FRAMED_TO) (between arena 3 and arena 4).
        let (q_disjoint_a, q_disjoint_b) = (0x1_3800_0000u64, 0x1_3801_0000u64);
        let t0 = Instant::now();
        let mut hits_old = 0usize;
        for _ in 0..iters {
            for v in &boxed {
                for f in v {
                    if f.0 < q_disjoint_b && q_disjoint_a < f.1 {
                        hits_old += 1;
                    }
                }
            }
        }
        let dt_old_disjoint = t0.elapsed();

        let t1 = Instant::now();
        let mut hits_new = 0usize;
        for _ in 0..iters {
            for (filter, ranges) in &filters_and_ranges {
                if !filter.may_meet(q_disjoint_a, q_disjoint_b) {
                    continue;
                }
                for &(a, b, _) in ranges {
                    if a < q_disjoint_b && q_disjoint_a < b {
                        hits_new += 1;
                    }
                }
            }
        }
        let dt_new_disjoint = t1.elapsed();
        assert_eq!(black_box(hits_old), black_box(hits_new));

        // 2. Overlapping change hitting 1 of 8 arenas.
        let (q_hit_a, q_hit_b) = (0x1_2000_4000u64, 0x1_2000_5000u64);
        let t2 = Instant::now();
        let mut hits_old2 = 0usize;
        for _ in 0..iters {
            for v in &boxed {
                for f in v {
                    if f.0 < q_hit_b && q_hit_a < f.1 {
                        hits_old2 += 1;
                    }
                }
            }
        }
        let dt_old_hit = t2.elapsed();

        let t3 = Instant::now();
        let mut hits_new2 = 0usize;
        for _ in 0..iters {
            for (filter, ranges) in &filters_and_ranges {
                if !filter.may_meet(q_hit_a, q_hit_b) {
                    continue;
                }
                for &(a, b, _) in ranges {
                    if a < q_hit_b && q_hit_a < b {
                        hits_new2 += 1;
                    }
                }
            }
        }
        let dt_new_hit = t3.elapsed();
        assert_eq!(black_box(hits_old2), black_box(hits_new2));

        eprintln!(
            "stage::changed (8 sets x 16k): disjoint {:.1} us -> {:.3} us ({:.0}x) | 1-set hit {:.1} us -> {:.1} us ({:.1}x)",
            dt_old_disjoint.as_secs_f64() * 1e6 / iters as f64,
            dt_new_disjoint.as_secs_f64() * 1e6 / iters as f64,
            dt_old_disjoint.as_secs_f64() / dt_new_disjoint.as_secs_f64(),
            dt_old_hit.as_secs_f64() * 1e6 / iters as f64,
            dt_new_hit.as_secs_f64() * 1e6 / iters as f64,
            dt_old_hit.as_secs_f64() / dt_new_hit.as_secs_f64(),
        );
    }
}
