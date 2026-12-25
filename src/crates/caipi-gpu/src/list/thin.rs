//! List calls that only write down their arguments (`CAIPI_DEFER_LISTS=1`);
//! what they mean is worked out by threads of ours, beside the title's.
//!
//! Why: the title's render workers spend most of their time inside our
//! translation of its list calls. An xperf at a heavy spot (12/07,
//! caipi-r4-720p): six recording threads about 55% busy each, 72% of their
//! time inside caipi and the driver below it, 28% in the title's own code;
//! the title's submitting thread hands them a phase of work and waits for
//! all of them (66% of its time), so the frame is that loop, while the rest
//! of a 36-thread processor sits idle. On the console such a call writes a
//! few words into the list's memory and the card reads them when the list
//! runs. So it is here now: a call appends its arguments (and copies of what
//! they point at) to a stream of words; threads of ours run the stream, call
//! by call and in order, through the list methods there were before, on a
//! list of ours ([`Recording::back`]) the title never sees. They begin while
//! the title still records (every [`chunk`] words are handed over), many
//! lists at a time. A submission waits until its lists are translated
//! (`crate::queue` takes the lists of ours in their place).
//!
//! The lists are thin, with no line of submissions of their own: the title's submitting
//! thread waits at its submission, and translates the list itself if no
//! thread of ours has begun it.
//!
//! What may be looked at later than before, and why that is all right: all
//! that the console's card looks at when the list runs (descriptor heaps,
//! tables, constants, upload memory, indirect arguments) must stay as it is
//! until the list has run. What D3D12 reads at the call is copied at the
//! call: the arrays and structures passed, and the render target, depth and
//! clear views, whose slots may be written again right after. What the
//! title's thread told us just before the call (a table it filled,
//! `crate::tablefill::noted`; a root view's size, `crate::rootsize`) is
//! taken at the call. A rewrite of a global block's table, once a frame,
//! first waits until what was handed over before it is translated
//! ([`drain`]): the rewrite puts a null entry there for a moment.
//!
//! A method not written down here still works: its function reaches the
//! list through `with_state` / `host_list`, which wait until the stream so
//! far is translated and give it the list of ours ([`for_external`]).
//!
//! `CAIPI_DEFER_THREADS=<n>`: translating threads (1 to 64; default the
//! logical processors less two, at most 8: the best of 4, 8, 16 and 32 at a
//! heavy spot, more contend inside translation; `auto`: half the
//! logical processors, 2 to 8, for processors of fewer than 16).

use super::*;
use std::collections::VecDeque;

mod ready;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// Words after which a stream is handed to the translating threads
/// (`CAIPI_DEFER_CHUNK`, default 384: the best of 128, 384, 1024 and 4096 at
/// a heavy spot, round 7). Read once.
#[inline]
fn chunk() -> usize {
    crate::perf_flags::defer_chunk()
}

/// Translating threads with a lock of their own ([`REWRITE`]); more share
/// the last.
const MOST_THREADS: usize = 32;

/// Whether list calls are only written down (`CAIPI_DEFER_LISTS=1`, with a
/// host device).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("CAIPI_DEFER_LISTS").is_some_and(|v| v == "1") && crate::host::host().is_some() && {
            start();
            true
        }
    })
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `CAIPI_DEFER_PIN=1` (or `on`; off by default): the title objects a call
/// written down names (its pipeline, resources, descriptor and query heaps,
/// command signature, the resource of a render target or depth view it
/// sets or clears) are held, an AddRef each, from the call until its
/// recording is translated to its close (or let go unsubmitted); then
/// released on the thread that finished it. Without it a translating
/// thread that runs behind the title can reach an object the title has
/// released in the meantime: the title releases pipelines before it submits
/// the list that binds them (`crate::draw`, `keep_two`), and only a
/// submission waits for translation. Such use-after-free showed as
/// 0xC0000005 in nvwgf2umx.dll on the list threads while minimized or in
/// the background. Read once.
fn pin_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_DEFER_PIN");
        tracing::info!(
            on,
            "deferred lists: the title objects a written-down call names are held until it is translated \
             (CAIPI_DEFER_PIN)"
        );
        on
    })
}

/// Places of a front's [`Front::pinned_here`].
const PINNED_HERE: usize = 64;

/// AddRef of title object `object`, through its own table (IUnknown's
/// slot 1).
fn add_ref(object: This) {
    // SAFETY: a live object of ours, which the title names in the call it
    // is making; every table starts with IUnknown's three slots.
    unsafe {
        let add: extern "system" fn(This) -> u32 = std::mem::transmute(*(*object).table().add(1));
        add(object);
    }
}

/// Release of each of `objects` (IUnknown's slot 2): the holds
/// [`Front::pin`] took. The last one frees its object, here.
fn let_go(objects: Vec<usize>) {
    for object in objects {
        let object = object as This;
        // SAFETY: held by an AddRef of [`Front::pin`], released once.
        unsafe {
            let release: extern "system" fn(This) -> u32 = std::mem::transmute(*(*object).table().add(2));
            release(object);
        }
    }
}

/// What a title list keeps: the recording being written and its words not
/// handed over yet.
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    closed: bool,
    submitted: bool,
    /// True once any side-effecting op (draw, dispatch, copy, barrier, clear,
    /// upload, query, RT, etc.) was written into this recording.
    has_action: bool,
    /// True once at least one chunk was already handed over to translators.
    handed_any: bool,
    /// The words end the recording: it is needed once they are handed over
    /// ([`Recording::heat`]).
    ending: bool,
    /// Blocks [`allocate_upload`] handed out while nothing was recorded (the
    /// list closed, or never reset): kept until the next reset, as without
    /// the deferral.
    unrecorded: Vec<Vec<u8>>,
    /// This recording holds the title objects its calls name
    /// ([`pin_on`]).
    pins: bool,
    /// Objects held for the words not handed over yet: they go to the
    /// recording with them ([`Inner::pinned`]).
    pinned: Vec<usize>,
    /// Objects this recording holds already, each at a place by its
    /// address (0: none): one hold each, however often it is named.
    pinned_here: [usize; PINNED_HERE],
    /// The title's render phase goes into the words ([`SCOPE`]): the card's
    /// time is summed by what ran (`CAIPI_CARD_TIMES`), or passes are at
    /// half rate (`crate::halfrate`), read at the reset.
    scopes: bool,
    /// The phase the words name last ([`crate::cardzones::recording_scope`]'s
    /// address; `u64::MAX`: none yet in these words).
    scope: u64,
    /// A table's list was told in this recording ([`Front::put_told`]).
    told: bool,
    /// The words of tables' lists among the words not handed over: they do
    /// not count to a chunk's, which stands for the calls in it.
    told_words: usize,
    /// The last ray tracing build call written down in this recording
    /// ([`last_build`]).
    last_build: Option<crate::rt::LastBuild>,
}

impl Default for Front {
    fn default() -> Self {
        Self {
            recording: None,
            words: Vec::new(),
            closed: false,
            submitted: false,
            has_action: false,
            handed_any: false,
            ending: false,
            unrecorded: Vec::new(),
            pins: false,
            pinned: Vec::new(),
            pinned_here: [0; PINNED_HERE],
            scopes: false,
            scope: u64::MAX,
            told: false,
            told_words: 0,
            last_build: None,
        }
    }
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    /// Holds title object `object` for this recording ([`pin_on`]), once.
    /// Called as its call is written down, with the same tests as
    /// [`Self::put`]: an object is held only for words that are.
    #[inline]
    fn pin(&mut self, object: This) {
        if !self.pins || object.is_null() || self.closed || self.recording.is_none() {
            return;
        }
        let at = object as usize;
        let place = ((at as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as usize & (PINNED_HERE - 1);
        // (Held until the recording ends, so no other object can be at its
        // address meanwhile.)
        if self.pinned_here[place] == at {
            return;
        }
        add_ref(object);
        self.pinned.push(at);
        self.pinned_here[place] = at;
    }

    /// Lets go of the recording there is: one never submitted is not run
    /// any further (its calls are passed over).
    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
        }
        // (Words never handed over: what the layer's calls among them hold goes now.)
        drop_externals(&self.words);
        self.words.clear();
        self.told_words = 0;
        self.last_build = None;
        // The words they were held for are gone (those handed over hold
        // theirs in the recording).
        if !self.pinned.is_empty() {
            let_go(std::mem::take(&mut self.pinned));
        }
        self.pinned_here = [0; PINNED_HERE];
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        let recording = Arc::new(Recording::new(kind));
        self.recording = Some(recording);
        self.unrecorded.clear();
        self.closed = false;
        self.submitted = false;
        self.has_action = false;
        self.handed_any = false;
        self.ending = false;
        self.pins = pin_on();
        self.scopes = crate::cardzones::scoped();
        self.scope = u64::MAX;
        self.told = false;
        self.pin(pipeline);
        self.put(RESET, &[pipeline as u64]);
    }

    /// With the sums by what ran on ([`Self::scopes`]): the title's render
    /// phase into the words ahead of a call, where it is not the one they
    /// name last, so that the thread that translates them marks the call's
    /// work under it as the title's thread would.
    #[cold]
    fn put_scope(&mut self) {
        let (at, len) = crate::cardzones::recording_scope();
        if at != self.scope {
            self.scope = at;
            self.words.extend_from_slice(&[SCOPE | 2 << 16, at, len]);
        }
    }

    #[inline]
    fn is_state_only(op: u64) -> bool {
        op <= Plain::SET_PIPELINE as u64
            || matches!(
                op,
                RESET
                    | CLOSE
                    | SCOPE
                    | VIEWPORTS
                    | SCISSORS
                    | BLEND_FACTOR
                    | HEAPS
                    | COMPUTE_CONSTANTS
                    | GRAPHICS_CONSTANTS
                    | INDEX_BUFFER
                    | VERTEX_BUFFERS
                    | TARGETS
                    | TABLE
                    | ROOT_VIEW
            )
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        if !Self::is_state_only(op) {
            self.has_action = true;
        }
        if self.scopes {
            self.put_scope();
        }
        self.words.push(op | (args.len() as u64) << 16);
        self.words.extend_from_slice(args);
        if self.full() {
            self.hand_over();
        }
    }

    /// Whether the words are a chunk's.
    #[inline]
    fn full(&self) -> bool {
        self.words.len() >= chunk() + self.told_words
    }

    /// A bind of the table at `handle`, which this thread has just filled as
    /// `layout` lays it out, with the table's list told now ([`crate::told`]):
    /// false, with nothing written down, if it is not to be told. The first of
    /// a recording makes the recording live in the order of lists before any
    /// slot is looked up, and what translates it takes that over
    /// (`crate::draw`, `State::adopt`) ahead of the bind.
    fn put_told(&mut self, compute: bool, slot: u32, handle: u64, layout: u64) -> bool {
        if self.closed || self.recording.is_none() {
            return false;
        }
        if self.scopes {
            self.put_scope();
        }
        if !self.told {
            self.told = true;
            let mut live = crate::descriptor::stage::Live::default();
            live.begin();
            // (Not through [`Self::put`]: it is no action of the title's.
            // Dropped unrun, it ends there.)
            let work: External = Box::new(move |list| super::with_state(list, |_, s| s.adopt(live)));
            self.words.extend_from_slice(&[EXTERNAL | 1 << 16, Box::into_raw(Box::new(work)) as u64]);
        }
        let from = self.words.len();
        self.words.extend_from_slice(&[TABLE, u64::from(compute) | 3 << 1 | u64::from(slot) << 32, handle, layout]);
        let told = self.words.len();
        if !crate::told::tell(handle, layout, &mut self.words) {
            self.words.truncate(from);
            return false;
        }
        self.told_words += self.words.len() - told;
        self.words[from] = TABLE | ((self.words.len() - from - 1) as u64) << 16;
        if self.full() {
            self.hand_over();
        }
        true
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    /// Room for the whole call is made once, and its length is known before
    /// its first word: the same words as when the head was
    /// written last.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        if !Self::is_state_only(op) {
            self.has_action = true;
        }
        if self.scopes {
            self.put_scope();
        }
        let len = args.len() + blobs.iter().map(|b| b.len().div_ceil(8)).sum::<usize>();
        self.words.reserve(1 + len);
        self.words.push(op | (len as u64) << 16);
        self.words.extend_from_slice(args);
        for blob in blobs {
            self.push_bytes(blob);
        }
        if self.full() {
            self.hand_over();
        }
    }

    /// The bytes of `blob` as words, the last one's unused bytes zero: only
    /// that word is zeroed before the copy (the others are all written by
    /// it). The room is made by the caller, or here if it did not.
    #[inline]
    fn push_bytes(&mut self, blob: &[u8]) {
        let words = blob.len().div_ceil(8);
        if words == 0 {
            return;
        }
        self.words.reserve(words);
        let from = self.words.len();
        // SAFETY: room for `words` more was made above; the last of them is
        // zeroed and then `blob.len()` bytes are copied from the first, so
        // all `words` are written before the length takes them in.
        unsafe {
            let to = self.words.as_mut_ptr().add(from);
            to.add(words - 1).write(0);
            std::ptr::copy_nonoverlapping(blob.as_ptr(), to.cast::<u8>(), blob.len());
            self.words.set_len(from + words);
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else { return };
        if self.words.is_empty() {
            return;
        }
        self.handed_any = true;
        self.told_words = 0;
        let words = std::mem::replace(&mut self.words, fresh_stream());
        // A chunk may be translated on another thread than the one before:
        // the next words name the phase again ([`SCOPE`]).
        self.scope = u64::MAX;
        let schedule = {
            let mut inner = held(&recording.inner);
            inner.chunks.push(words);
            inner.advance(&recording.handed);
            // The objects its words name, held until the recording ends.
            inner.pinned.append(&mut self.pinned);
            !std::mem::replace(&mut inner.scheduled, true)
        };
        if self.ending {
            recording.heat();
        } else if crate::urgency::ceding() && recording.behind() > CEDE_BEHIND {
            recording.hasten();
        }
        if schedule {
            if let Some(queue) = lockfree() {
                // (Only now: it is not scheduled before, so nothing takes it.)
                recording.queued.store(true, Release);
                queue.push(recording.clone());
            } else {
                held(&READY).push_back(recording.clone());
                WORK.notify_one();
            }
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        if !self.has_action && !self.handed_any && crate::perf_flags::skip_empty_lists() {
            self.leave();
            self.closed = true;
            return;
        }
        self.ending = true;
        self.put(CLOSE, &[]);
        self.closed = true;
        self.hand_over();
    }
}

/// Streams' memory to use again.
static WORDS: Mutex<Pool> = Mutex::new(Pool::new());

/// The most bytes of streams [`WORDS`] keeps. A stream is made with
/// `chunk() + 256` words (5 KiB at the default 384), so 1,024 of them are
/// 5 MiB; without a ceiling in bytes, 1,024 streams grown to the most one is
/// kept at (`16 * chunk()` words) would be kept for good: 48 MiB.
const POOL_BYTES: usize = 8 << 20;

/// Streams kept to use again: at most 1,024, and [`POOL_BYTES`].
struct Pool {
    streams: Vec<Vec<u64>>,
    /// Their capacity in bytes.
    bytes: usize,
}

impl Pool {
    const fn new() -> Self {
        Pool { streams: Vec::new(), bytes: 0 }
    }

    fn take(&mut self) -> Option<Vec<u64>> {
        let s = self.streams.pop()?;
        self.bytes -= s.capacity() * 8;
        Some(s)
    }

    /// Move a stream into the pool only if it fits; leave rejected buffers in
    /// the caller's vector so they are freed after unlocking the pool.
    fn keep(&mut self, s: &mut Vec<u64>) {
        let bytes = s.capacity() * 8;
        if self.streams.len() < 1024 && s.capacity() <= 16 * chunk() && self.bytes + bytes <= POOL_BYTES {
            s.clear();
            self.bytes += bytes;
            self.streams.push(std::mem::take(s));
        }
    }
}

/// `CAIPI_DEFER_LOCAL_STREAMS=1` (or `on`; off by default): each thread keeps
/// up to [`LOCAL_MOST`] streams of its own to use again before [`WORDS`],
/// and a thread with none takes [`LOCAL_BATCH`] from it at once, so most
/// hand-overs and give-backs take no lock shared by the title's recording
/// threads and ours. The same streams, kept in other places. Read once.
fn local_streams() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_DEFER_LOCAL_STREAMS");
        tracing::info!(on, "deferred lists: each thread keeps streams of its own (CAIPI_DEFER_LOCAL_STREAMS)");
        on
    })
}

/// Streams a thread keeps ([`local_streams`]).
const LOCAL_MOST: usize = 8;
/// Streams a thread with none takes from [`WORDS`] at once.
const LOCAL_BATCH: usize = 4;

thread_local! {
    /// This thread's streams to use again ([`local_streams`]).
    static LOCAL: std::cell::RefCell<Vec<Vec<u64>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A stream to write into: one kept to use again, else a new one.
fn fresh_stream() -> Vec<u64> {
    fresh_stream_with(local_streams())
}

/// [`fresh_stream`], the thread's own first with `local`.
fn fresh_stream_with(local: bool) -> Vec<u64> {
    if local {
        if let Ok(Some(s)) = LOCAL.try_with(|l| l.borrow_mut().pop()) {
            return s;
        }
        let mut pulled: [Option<Vec<u64>>; LOCAL_BATCH] = Default::default();
        {
            let mut pool = held(&WORDS);
            for p in &mut pulled {
                *p = pool.take();
                if p.is_none() {
                    break;
                }
            }
        }
        let mut pulled = pulled.into_iter().flatten();
        if let Some(first) = pulled.next() {
            // (The rest are freed if the thread's own are gone, at its end.)
            let _ = LOCAL.try_with(|l| l.borrow_mut().extend(pulled));
            return first;
        }
        return Vec::with_capacity(chunk() + 256);
    }
    held(&WORDS).take().unwrap_or_else(|| Vec::with_capacity(chunk() + 256))
}

fn give_back(streams: Vec<Vec<u64>>) {
    give_back_with(streams, local_streams());
}

/// [`give_back`], to the thread's own first with `local`.
fn give_back_with(streams: Vec<Vec<u64>>, local: bool) {
    if streams.is_empty() {
        return;
    }
    let mut streams = streams.into_iter();
    if local {
        let _ = LOCAL.try_with(|l| {
            let mut local = l.borrow_mut();
            while local.len() < LOCAL_MOST {
                let Some(mut s) = streams.next() else { break };
                if s.capacity() <= 16 * chunk() {
                    s.clear();
                    local.push(s);
                }
            }
        });
        if streams.len() == 0 {
            return;
        }
    }
    {
        let mut words = held(&WORDS);
        for s in streams.as_mut_slice() {
            words.keep(s);
        }
    }
    // Rejected buffers in `streams` are dropped here, outside `WORDS`'s lock.
}

/// `CAIPI_DEFER_LOCK_HOIST=1` (or `on`; off by default): a translating
/// thread takes the draw state's lock of the list of ours once and keeps it
/// across consecutive calls of a chunk that only set or use that state
/// ([`translate_hoisted`]), instead of a `for_external` look and a lock per
/// call. The same calls in the same order; off, every chunk is translated
/// as before ([`translate`]). Read once, at start.
fn hoist_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_DEFER_LOCK_HOIST");
        tracing::info!(
            on,
            "deferred lists: a translation keeps the draw state's lock across its state and draw calls \
             (CAIPI_DEFER_LOCK_HOIST)"
        );
        on
    })
}

/// `CAIPI_DEFER_NOTIFY_WAITERS=1` (or `on`; off by default): a recording's
/// translation tells its condition ([`Recording::moved`]) only when a
/// thread waits on it ([`Recording::waiters`], counted and read under its
/// lock, so no wake is missed), instead of at every chunk; and the list of
/// ours it went to is read without its lock once set
/// ([`Recording::back_at`]). The same order and the same waits; most
/// chunks have no waiter, so most notifications were for nobody.
/// Read once.
fn notify_waiters() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_DEFER_NOTIFY_WAITERS");
        tracing::info!(
            on,
            "deferred lists: a translation tells only the threads that wait (CAIPI_DEFER_NOTIFY_WAITERS)"
        );
        on
    })
}

/// Recordings with words to translate, waiting for a thread.
static READY: Mutex<VecDeque<Arc<Recording>>> = Mutex::new(VecDeque::new());
static WORK: Condvar = Condvar::new();

/// With `CAIPI_THIN_READY=lockfree` (the default), the queue used in place of
/// [`READY`] and [`WORK`] ([`ready`]): its entries are tickets, and a
/// recording is taken by its own flag ([`Recording::take`]); a ticket whose
/// recording was taken already (by a waiting thread that translates it
/// itself, or by an earlier ticket) is passed over. None: the mutex.
fn lockfree() -> Option<&'static ready::Ready<Arc<Recording>>> {
    static QUEUE: OnceLock<ready::Ready<Arc<Recording>>> = OnceLock::new();
    crate::perf_flags::thin_ready_lockfree().then(|| QUEUE.get_or_init(|| ready::Ready::new(READY_RING)))
}

/// Tickets [`lockfree`]'s ring holds before it spills into a locked queue.
const READY_RING: usize = 4096;

/// A parked translating thread looks again after this long, woken or not: a
/// safety net, no push is meant to go unwoken ([`READY_RESCUES`]).
const PARK_MS: u32 = 4;

/// Parks that slept out [`PARK_MS`] with work waiting no push woke them for,
/// since the last frame-rate line ([`priority_line`]).
static READY_RESCUES: AtomicU64 = AtomicU64::new(0);


/// Lists of ours no recording uses.
static BACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// A title list's calls, handed over in chunks, and the list of ours they
/// are made on.
pub(crate) struct Recording {
    kind: u32,
    inner: Mutex<Inner>,
    /// Translated to its end.
    done: AtomicBool,
    /// Told when chunks are translated and when it is done.
    moved: Condvar,
    /// Threads waiting on [`Self::moved`]: changed and read under
    /// [`Self::inner`]'s lock ([`notify_waiters`]).
    waiters: std::sync::atomic::AtomicU32,
    /// [`Inner::back`], once set (0 before): read without the lock
    /// ([`notify_waiters`]).
    back_at: std::sync::atomic::AtomicUsize,
    abandoned: AtomicBool,
    /// Chunks handed over, and translated.
    handed: AtomicU64,
    translated: AtomicU64,
    /// With [`lockfree`]: scheduled and not taken by a thread yet (set as it
    /// is scheduled, cleared by the one thread that takes it).
    queued: AtomicBool,
    /// `CAIPI_DEFER_CEDE`: a submission needs it soon (its close was handed
    /// over) or a thread waits for it: its translation gives way to nothing.
    hot: AtomicBool,
    /// `CAIPI_DEFER_CEDE`: 1 while the thread that translates it has given its
    /// processor away ([`Recording::cede`]), and waits on this word.
    ceded: std::sync::atomic::AtomicU32,
}

/// Chunks handed over and not translated (the one in hand among them) past
/// which a recording's translation gives way to nothing.
const CEDE_BEHIND: u64 = 4;

#[derive(Default)]
struct Inner {
    /// Translated chunks (`0..finished`) followed by pending chunks (`finished..`).
    /// Commands can name places in translated buffers until CLOSE.
    chunks: Vec<Vec<u64>>,
    finished: usize,
    /// It is among [`READY`] or being translated.
    scheduled: bool,
    /// The list of ours (0: none yet).
    back: usize,
    /// That list was closed by the stream.
    closed: bool,
    /// The title objects the words handed over name, held ([`pin_on`]):
    /// let go once the close is translated, or when it is dropped.
    pinned: Vec<usize>,
    /// `CAIPI_DEFER_INHERIT`: the translating thread of ours running it now
    /// ([`TRANSLATORS`], its place plus one; 0: none, or a thread not ours).
    runner: usize,
    /// `CAIPI_DEFER_INHERIT`: threads waiting for it that ask its translating
    /// thread raised ([`Inherit`]), and the most they ask (meant only while
    /// one does).
    wanted: u32,
    asked: i32,
    /// Threads waiting for the chunks handed over so far, not only for the
    /// close ([`Recording::wait`] for `for_external`): with
    /// `CAIPI_DEFER_WAKE_CLOSE` a chunk wakes waiters only when one does, or
    /// at the close ([`Recording::tell`]).
    progress_waiters: u32,
}

impl Inner {
    /// Only advance these counters under the recording lock. With writers
    /// serialized, a release store publishes the new count to waiters.
    fn advance(&mut self, count: &AtomicU64) {
        count.store(count.load(Relaxed).wrapping_add(1), Release);
    }

    /// Takes the next pending chunk without moving translated chunks' storage.
    fn next_chunk(&mut self) -> Option<Vec<u64>> {
        self.chunks.get_mut(self.finished).map(std::mem::take)
    }

    fn finish_chunk(&mut self, words: Vec<u64>) {
        debug_assert!(self.chunks[self.finished].is_empty());
        self.chunks[self.finished] = words;
        self.finished += 1;
    }

    fn take_finished(&mut self) -> Vec<Vec<u64>> {
        let mut chunks = std::mem::take(&mut self.chunks);
        let finished = std::mem::take(&mut self.finished);
        if finished < chunks.len() {
            self.chunks = chunks.split_off(finished);
        }
        chunks
    }

    fn take_all(&mut self) -> Vec<Vec<u64>> {
        let mut chunks = std::mem::take(&mut self.chunks);
        let finished = std::mem::take(&mut self.finished);
        if finished < chunks.len() {
            chunks.rotate_left(finished);
            if chunks[0].is_empty() {
                chunks.remove(0);
            }
        }
        chunks
    }
}

impl Recording {
    fn new(kind: u32) -> Self {
        Recording {
            kind,
            inner: Mutex::default(),
            done: AtomicBool::new(false),
            moved: Condvar::new(),
            waiters: std::sync::atomic::AtomicU32::new(0),
            back_at: std::sync::atomic::AtomicUsize::new(0),
            abandoned: AtomicBool::new(false),
            handed: AtomicU64::new(0),
            translated: AtomicU64::new(0),
            queued: AtomicBool::new(false),
            hot: AtomicBool::new(false),
            ceded: std::sync::atomic::AtomicU32::new(0),
        }
    }

    fn behind(&self) -> u64 {
        self.handed.load(SeqCst).wrapping_sub(self.translated.load(Relaxed))
    }

    /// `CAIPI_DEFER_CEDE`, by a translating thread of ours before a chunk, with
    /// no lock held: if a job thread of the title's is woken and has no
    /// processor, this one's for it, until [`Self::hasten`] or the
    /// host's timer (a millisecond or so); unless this list is needed.
    fn cede(&self) {
        if !crate::urgency::ceding() || !on_translator() {
            return;
        }
        let needed = || self.hot.load(SeqCst) || self.behind() > CEDE_BEHIND;
        if needed() || !crate::urgency::starved() {
            return;
        }
        self.ceded.store(1, SeqCst);
        // (Asked again now that a thread that makes it needed sees the mark.)
        if !needed() {
            let from = std::time::Instant::now();
            ready::wait_on(&self.ceded, 1, 1);
            crate::urgency::ceded(from.elapsed());
        }
        self.ceded.store(0, SeqCst);
    }

    /// Takes the thread that translates it back from [`Self::cede`], if it
    /// is there. (After what makes it needed is stored.)
    fn hasten(&self) {
        if self.ceded.load(SeqCst) == 1 && self.ceded.swap(0, SeqCst) == 1 {
            ready::wake_single(&self.ceded);
        }
    }

    /// It is needed now ([`Self::hot`]).
    fn heat(&self) {
        if crate::urgency::cede_asked() && !self.hot.swap(true, SeqCst) {
            self.hasten();
        }
    }

    /// With [`lockfree`]: takes it to translate if it is scheduled and no
    /// thread has taken it yet (one thread wins).
    fn take(&self) -> bool {
        self.queued.load(Relaxed) && self.queued.compare_exchange(true, false, AcqRel, Relaxed).is_ok()
    }

    fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    /// The list of ours it went to (null: none yet).
    fn back(&self) -> This {
        if notify_waiters() {
            // (Set once, before any chunk is translated on it.)
            let back = self.back_at.load(Acquire);
            if back != 0 {
                return back as This;
            }
        }
        held(&self.inner).back as This
    }

    /// Whether to tell [`Self::moved`] now that a chunk is translated
    /// (`closed`: the close): always, or with [`notify_waiters`] only when a
    /// thread waits on it; with `CAIPI_DEFER_WAKE_CLOSE` only when a thread
    /// waits for the chunks so far, or at the close when any waits (the
    /// submitting thread waits for the close alone). Asked under
    /// [`Self::inner`]'s lock (`inner`), where a waiter counts itself before
    /// it waits ([`Self::wait`], [`submitted`]): one that has not counted
    /// itself yet looks at what was done under the lock before it waits.
    fn tell(&self, inner: &Inner, closed: bool) -> bool {
        if crate::perf_flags::defer_wake_close() {
            return inner.progress_waiters != 0 || (closed && self.waiters.load(Acquire) != 0);
        }
        !notify_waiters() || self.waiters.load(Acquire) != 0
    }

    /// Takes it out of [`READY`] if no thread has taken it yet: the caller
    /// translates it ([`Self::run`]).
    fn claim(self: &Arc<Self>) -> bool {
        if lockfree().is_some() {
            return self.take();
        }
        let mut ready = held(&READY);
        match ready.iter().position(|r| Arc::ptr_eq(r, self)) {
            Some(i) => {
                ready.remove(i);
                true
            }
            None => false,
        }
    }

    /// Waits until the chunks handed over so far are translated (and with
    /// `whole`, until it is done); translates it here if no thread of ours
    /// has taken it. Says how it waited: [`RAN_HERE`] and [`SLEPT`], or 0
    /// (spun at most).
    fn wait(self: &Arc<Self>, whole: bool) -> u8 {
        let target = self.handed.load(Acquire);
        // (Let go at every return, after the lock below is: it takes it.)
        let mut inherit = Inherit::default();
        let mut how = 0;
        loop {
            let finished = if whole { self.done() } else { self.translated.load(Acquire) >= target };
            if finished {
                return how;
            }
            self.heat();
            if self.claim() {
                how |= RAN_HERE;
                self.run_guarded();
                continue;
            }
            // Brief spin when a translator is already actively finishing this
            // recording so we avoid a 30-100 us OS condvar sleep/wake round-trip.
            for _ in 0..64 {
                std::hint::spin_loop();
                let finished = if whole { self.done() } else { self.translated.load(Acquire) >= target };
                if finished {
                    return how;
                }
            }
            let mut inner = held(&self.inner);
            let finished = if whole { self.done() } else { self.translated.load(Acquire) >= target };
            if finished {
                return how;
            }
            how |= SLEPT;
            inherit.ask(self, &mut inner);
            // (Timed: a chunk handed after the check is told too, but a
            // claim of ours races the thread that takes it.)
            // Counted under the lock, before the wait lets go of it, and
            // uncounted once it has it again.
            if !whole {
                inner.progress_waiters += 1;
            }
            self.waiters.fetch_add(1, AcqRel);
            let (mut inner, _) =
                self.moved.wait_timeout(inner, std::time::Duration::from_millis(2)).unwrap_or_else(|e| e.into_inner());
            self.waiters.fetch_sub(1, AcqRel);
            if !whole {
                inner.progress_waiters -= 1;
            }
            drop(inner);
        }
    }

    fn run_guarded(self: &Arc<Self>) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.run())).is_err() {
            crate::host::fail(format_args!("a thread that translates lists panicked"));
        }
    }

    /// Translates what there is, combining recording the previous chunk's
    /// completion with popping the next chunk under a single `self.inner` lock.
    fn run(self: &Arc<Self>) {
        // Set back at every return and in a panic (`CAIPI_DEFER_INHERIT`).
        let _running = Running::start(self);
        let mut prev: Option<(Vec<u64>, bool)> = None;
        let mut back: This = std::ptr::null();
        loop {
            let (chunk, tell) = {
                let mut inner = held(&self.inner);
                if let Some((done_chunk, closed)) = prev.take() {
                    inner.finish_chunk(done_chunk);
                    inner.advance(&self.translated);
                    let tell = self.tell(&inner, closed);
                    if closed {
                        inner.closed = true;
                        let kept = inner.take_finished();
                        let next_chunk = inner.next_chunk();
                        let pinned = if next_chunk.is_none() {
                            inner.scheduled = false;
                            std::mem::take(&mut inner.pinned)
                        } else {
                            Vec::new()
                        };
                        self.done.store(true, Release);
                        drop(inner);
                        // Wake waiting submit/title threads BEFORE returning
                        // chunks or dropping pinned COM refs.
                        if tell {
                            self.moved.notify_all();
                        }
                        if !kept.is_empty() {
                            give_back(kept);
                        }
                        if !pinned.is_empty() {
                            let_go(pinned);
                        }
                        let Some(next_chunk) = next_chunk else {
                            return;
                        };
                        (next_chunk, false)
                    } else {
                        let next_chunk = inner.next_chunk();
                        if next_chunk.is_none() {
                            inner.scheduled = false;
                            drop(inner);
                            if tell {
                                self.moved.notify_all();
                            }
                            return;
                        }
                        (next_chunk.unwrap(), tell)
                    }
                } else {
                    let Some(chunk) = inner.next_chunk() else {
                        inner.scheduled = false;
                        let tell = self.tell(&inner, false);
                        drop(inner);
                        if tell {
                            self.moved.notify_all();
                        }
                        return;
                    };
                    if inner.back == 0 {
                        inner.back = back_list(self.kind) as usize;
                        self.back_at.store(inner.back, Release);
                    }
                    back = inner.back as This;
                    (chunk, false)
                }
            };
            if tell {
                self.moved.notify_all();
            }
            crate::urgency::chunk();
            self.cede();
            // The phase the chunk's words name ([`SCOPE`]) is this thread's
            // while it translates them, and what this thread had before
            // after (the title's own, where it translates a list itself).
            let before = crate::cardzones::scoped().then(|| crate::cardzones::title_records(None));
            // (A global table is read under [`reading`], at each draw.)
            if crate::eimerge::census() {
                crate::eimerge::chunk_start();
            }
            let (_calls, closed) = if hoist_on() {
                translate_hoisted(back, &chunk, &self.abandoned)
            } else {
                translate(back, &chunk, &self.abandoned)
            };
            if let Some(before) = before {
                crate::cardzones::title_records(before);
            }
            prev = Some((chunk, closed));
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        // Chunks left pending (let go unsubmitted, before a thread reached them): the layer's
        // calls among them are dropped unrun.
        for pending in inner.chunks.iter().skip(inner.finished) {
            drop_externals(pending);
        }
        give_back(inner.take_all());
        if inner.back != 0 {
            if !inner.closed {
                // Left in the middle.
                super::close(inner.back as This);
            }
            // Let go unsubmitted: no card reads the slots its lists named, and
            // the list of ours may lie unused for long.
            if *self.abandoned.get_mut() {
                super::with_state(inner.back as This, |_, s| s.live_no_more());
            }
            const BACKS_MOST: usize = 256;
            let keep = {
                let mut backs = held(&BACKS);
                (backs.len() < BACKS_MOST).then(|| backs.push(inner.back)).is_some()
            };
            if !keep {
                // SAFETY: `back_list` made it with `Box::into_raw`; nobody uses it.
                unsafe { drop(Box::from_raw(inner.back as *mut List)) };
            }
        }
        // Not translated to its close (let go unsubmitted): nothing reads
        // what it held any more.
        if !inner.pinned.is_empty() {
            let_go(std::mem::take(&mut inner.pinned));
        }
    }
}

/// A list of ours, closed (opened by its stream's first call, a reset).
fn back_list(kind: u32) -> This {
    if let Some(back) = held(&BACKS).pop() {
        // SAFETY: a list of ours nobody uses.
        unsafe { (*(back as *mut List)).kind = kind };
        return back as This;
    }
    Box::into_raw(super::back_list_boxed(kind)).cast_const().cast()
}

thread_local! {
    /// This thread is one of ours that translates.
    static TRANSLATOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the calling thread is one of ours that translates written-down lists.
pub(super) fn on_translator() -> bool {
    TRANSLATOR.with(std::cell::Cell::get)
}

fn threads() -> usize {
    let cpus = std::thread::available_parallelism().map_or(8, |n| n.get());
    threads_for(std::env::var("CAIPI_DEFER_THREADS").ok().as_deref(), cpus)
}

/// [`threads`] for `CAIPI_DEFER_THREADS`'s `value` on `cpus` logical
/// processors. A number: that many (1 to 64). `auto`: half the logical
/// processors, 2 to 8 (a 6-core, 12-thread processor 6 instead of 8; 16
/// logical processors or more 8, as unset): the title keeps 14 job
/// threads and 8 recording threads of its own, and on a small processor
/// translators past half its processors only take turns with them. Unset
/// or anything else: the logical processors less two, 1 to 8.
fn threads_for(value: Option<&str>, cpus: usize) -> usize {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("auto") => (cpus / 2).clamp(2, 8),
        Some(v) => match v.parse::<usize>() {
            Ok(n) => n.clamp(1, 64),
            // (8: the best of 4, 8, 16 and 32 at a heavy spot, round 7; more
            // contend inside translation.)
            Err(_) => cpus.saturating_sub(2).clamp(1, 8),
        },
        None => cpus.saturating_sub(2).clamp(1, 8),
    }
}

/// `CAIPI_DEFER_PRIORITY`: the priority the translating threads run at.
/// Unset or `0`: as made (normal), as before. `1`, `on` or `highest`:
/// `THREAD_PRIORITY_HIGHEST`, that of the title's job threads, which go
/// first on a busy processor while a submission waits for a list to be
/// translated. `above`: `ABOVE_NORMAL`. `ab`: highest and normal in turn,
/// switched at each frame-rate line of the log, which then says which way
/// the frames above it ran ([`priority_line`]). `ababove`: the same with
/// highest and above normal, one step below the title's job threads (with
/// `CAIPI_OPT_RECORD_PRIORITY=0`, or its old way raises them again).
fn priority_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("CAIPI_DEFER_PRIORITY").as_deref().map(str::trim) {
            Ok("1" | "on" | "highest") => 1,
            Ok("above") => 2,
            Ok("ab") => 3,
            Ok("ababove") => 4,
            _ => 0,
        };
        if mode != 0 {
            tracing::info!(
                mode,
                "deferred lists: the translating threads run raised (CAIPI_DEFER_PRIORITY; 1 highest, 2 above normal, \
                 3 ab, 4 ab with above normal)"
            );
        }
        mode
    })
}

/// With `CAIPI_DEFER_PRIORITY=ab`: whether the translating threads run
/// raised until the next frame-rate line.
static PRIORITY_PHASE: AtomicBool = AtomicBool::new(true);

/// At each frame-rate line of the log: with `CAIPI_DEFER_PRIORITY=ab`, says
/// how the translating threads ran over its frames and switches for the
/// next ones (each thread follows at the next recording it takes).
pub(crate) fn priority_line() {
    if !on() {
        return;
    }
    if inherit_on() {
        let raises = INHERIT_RAISES.swap(0, Relaxed);
        tracing::info!(
            raises,
            "translating threads raised for a waiting thread over the line above (CAIPI_DEFER_INHERIT)"
        );
    }
    if lockfree().is_some() {
        let rescued = READY_RESCUES.swap(0, Relaxed);
        if rescued != 0 {
            tracing::info!(
                rescued,
                "translating threads that slept out their park with work no push woke them for, over the line above \
                 (CAIPI_THIN_READY=lockfree)"
            );
        }
    }
    let mode = priority_mode();
    if mode < 3 {
        return;
    }
    let low = if mode == 4 { "above normal" } else { "normal" };
    let was = PRIORITY_PHASE.fetch_xor(true, Relaxed);
    tracing::info!(
        "translating threads (CAIPI_DEFER_PRIORITY=ab): {} over the frames of the line above, {} from now",
        if was { "raised" } else { low },
        if was { low } else { "raised" },
    );
}

/// This translating thread put at the priority [`priority_mode`] asks for
/// now, if it is not there yet.
fn follow_priority() {
    let mode = priority_mode();
    if mode == 0 && !crate::urgency::cede_asked() {
        return;
    }
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY, THREAD_PRIORITY_ABOVE_NORMAL,
            THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
        };
        thread_local! {
            /// The priority this thread was last put at (MIN: none yet).
            static SET: std::cell::Cell<i32> = const { std::cell::Cell::new(i32::MIN) };
        }
        let want = match mode {
            // `CAIPI_DEFER_CEDE`: a thread that gives way by itself keeps its
            // processor the rest of the time (one woken by the timer has none
            // of the boost of one woken for work).
            _ if crate::urgency::ceding() => THREAD_PRIORITY(crate::urgency::TOP),
            // (In its turns off: as `CAIPI_OPT_RECORD_PRIORITY_OLD` puts them.)
            0 if crate::perf_flags::opt_record_priority_old() && crate::perf_flags::opt_record_priority() == 1 => {
                THREAD_PRIORITY_HIGHEST
            }
            0 => THREAD_PRIORITY_NORMAL,
            1 => THREAD_PRIORITY_HIGHEST,
            2 => THREAD_PRIORITY_ABOVE_NORMAL,
            _ if PRIORITY_PHASE.load(Relaxed) => THREAD_PRIORITY_HIGHEST,
            4 => THREAD_PRIORITY_ABOVE_NORMAL,
            _ => THREAD_PRIORITY_NORMAL,
        };
        SET.with(|set| {
            // SAFETY: the pseudo-handle of this thread.
            if set.get() != want.0 && unsafe { SetThreadPriority(GetCurrentThread(), want) }.is_ok() {
                set.set(want.0);
                // What a raise for a waiter sets it back to.
                if let Some(t) = INHERIT_SLOT.get().checked_sub(1).and_then(|i| TRANSLATORS.get(i)) {
                    t.base.store(want.0, Relaxed);
                }
            }
        });
    }
}

/// `CAIPI_DEFER_INHERIT=1` (opt-in): a thread that goes to sleep waiting for a
/// recording a translating thread of ours is running (the submitting thread in
/// [`submitted`], a title thread in [`Recording::wait`] through
/// [`for_external`]) raises that one thread to its own priority, at most
/// [`INHERIT_MOST`], until the recording stops running there or no thread
/// waits for it any more; then the thread is put back at the priority it had
/// ([`follow_priority`]). Only the translating thread of the recording waited
/// for moves, and only while it is waited for: the waiting thread, at a
/// priority above it, would otherwise sleep while the title's job threads,
/// also above it, take its processor (cpu.md item 4, 13/12).
///
/// `critical`: up to the waiter's own priority, whatever it is (the submitting
/// thread runs at `TIME_CRITICAL`), and every recording of the submission not
/// translated yet has its thread raised, not the first alone: the submission
/// needs them all. The city, 12/22 (xperf): the submission waits 4 to 5.8 ms a
/// frame for lists being translated, and 18 to 22% of that the translating
/// thread is ready with no processor, behind the title's job threads at its
/// own `HIGHEST`. `alternate`: `critical` on and off in turn every
/// [`INHERIT_TURN_S`], each turn said in the log, to measure it in one run at
/// one place.
fn inherit_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("CAIPI_DEFER_INHERIT").as_deref().map(str::trim) {
            Ok("critical") => INHERIT_CRITICAL,
            Ok("alternate") => INHERIT_ALTERNATE,
            _ if caipi_core::switch::on("CAIPI_DEFER_INHERIT") => 1,
            _ => 0,
        };
        if mode != 0 {
            tracing::info!(
                mode,
                most = inherit_most_of(mode),
                "deferred lists: a translating thread a waiting thread waits for is raised to its priority while it \
                 waits (CAIPI_DEFER_INHERIT; 1 at most above normal, 2 critical, 3 critical on and off in turn)"
            );
        }
        mode
    })
}

const INHERIT_CRITICAL: u8 = 2;
const INHERIT_ALTERNATE: u8 = 3;

fn inherit_on() -> bool {
    inherit_mode() != 0
}

/// The most a raise puts a translating thread at in `mode`.
const fn inherit_most_of(mode: u8) -> i32 {
    // `THREAD_PRIORITY_TIME_CRITICAL`.
    if mode >= INHERIT_CRITICAL { 15 } else { INHERIT_MOST }
}

/// `alternate`'s turns, in seconds.
const INHERIT_TURN_S: u64 = 20;

/// `alternate`: whether raises are made in this turn.
static INHERIT_TURN: AtomicBool = AtomicBool::new(true);

/// `alternate`: a turn on, a turn off, each said as it begins.
fn inherit_turns() {
    let turns = || loop {
        std::thread::sleep(std::time::Duration::from_secs(INHERIT_TURN_S));
        let on = !INHERIT_TURN.fetch_xor(true, Relaxed);
        tracing::info!("translator raise: turn {}", if on { "on" } else { "off" });
    };
    if let Err(error) = std::thread::Builder::new().name("caipi-inherit-turn".into()).spawn(turns) {
        tracing::warn!(%error, "translator raise: no thread for the turns, left on");
    }
}

/// The most a raise for a waiter puts a translating thread at (relative to
/// the process's class): `THREAD_PRIORITY_ABOVE_NORMAL`, one step above what
/// the translating threads ran at before Lote 7 (`CAIPI_DEFER_PRIORITY` unset:
/// normal). With the process ABOVE_NORMAL (`CAIPI_PROCESS_PRIORITY`, base 10):
/// translating threads 10, raised 11; DirectStorage's workers 10
/// (`CAIPI_DSTORAGE_PRIORITY=normal`) or 9 (below); the title's job threads 12,
/// its submitting thread 15. One thread at a time per recording waited for,
/// for the wait alone, never the whole pool (run 15: all of them above
/// streaming gave pop-in). A thread already at this or above
/// (`CAIPI_DEFER_PRIORITY=above` or highest) is never moved.
const INHERIT_MOST: i32 = 1;

/// No raise in place ([`Translator::raised`]).
const NOT_RAISED: i32 = i32::MIN;

/// A translating thread of ours, for a waiting thread to raise
/// (`CAIPI_DEFER_INHERIT`). `raised` and the thread's priority change only
/// under the lock of the recording the thread runs ([`Inner::runner`]): one
/// at a time, as the thread runs one recording at a time.
///
/// The priority a raise is taken back to is the one the thread had when it
/// was raised, asked of the host then ([`priority_of`]): `base` alone does not
/// know of the raise to `HIGHEST` a replayed reset gives our threads
/// (`CAIPI_OPT_RECORD_PRIORITY_OLD`), and put them back at normal.
struct Translator {
    /// Its thread's handle (0: none).
    handle: std::sync::atomic::AtomicUsize,
    /// The priority it was put at ([`follow_priority`]; normal: never moved).
    base: std::sync::atomic::AtomicI32,
    /// The priority a waiter raised it to, or [`NOT_RAISED`].
    raised: std::sync::atomic::AtomicI32,
}

/// Translating threads that can be raised: [`threads`]' most.
const INHERIT_SLOTS: usize = 64;

static TRANSLATORS: [Translator; INHERIT_SLOTS] = [const {
    Translator {
        handle: std::sync::atomic::AtomicUsize::new(0),
        base: std::sync::atomic::AtomicI32::new(0),
        raised: std::sync::atomic::AtomicI32::new(NOT_RAISED),
    }
}; INHERIT_SLOTS];

/// Raises for waiters since the last frame-rate line ([`priority_line`]).
static INHERIT_RAISES: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// This translating thread's place in [`TRANSLATORS`] plus one (0: not
    /// one, or `CAIPI_DEFER_INHERIT` off).
    static INHERIT_SLOT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// This thread runs a recording now ([`Running`]): one run inside
    /// another is not marked.
    static RUNNING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Keeps translating thread `i`'s handle (on its own thread).
fn register_translator(i: usize) {
    let Some(t) = TRANSLATORS.get(i) else {
        return;
    };
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE};
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, GetCurrentThread, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_LIMITED_INFORMATION,
        };
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: duplicates this thread's pseudo handle into a real one, for
        // this process, with no options. Kept for the process's life (the
        // thread never ends).
        let duplicated = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                GetCurrentThread(),
                GetCurrentProcess(),
                &mut handle,
                THREAD_SET_LIMITED_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION,
                0,
                0,
            )
        } != 0;
        if !duplicated {
            tracing::debug!(thread = i, "deferred lists: no handle to raise a translating thread by, not raised");
            return;
        }
        t.handle.store(handle as usize, Release);
    }
    #[cfg(not(windows))]
    let _ = t;
    INHERIT_SLOT.set(i + 1);
}

/// The calling thread's priority, as a waiter asks it of a translating
/// thread: at most [`INHERIT_MOST`].
fn waiter_priority() -> i32 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
        // SAFETY: the pseudo-handle of this thread.
        let now = unsafe { GetThreadPriority(GetCurrentThread()) };
        // (`THREAD_PRIORITY_ERROR_RETURN` is i32::MAX: read as the most.)
        now.min(inherit_most_of(inherit_mode()))
    }
    #[cfg(not(windows))]
    INHERIT_MOST
}

/// The priority translating thread `t` has now; `None` if it cannot be read.
fn priority_of(t: &Translator) -> Option<i32> {
    #[cfg(windows)]
    {
        let handle = t.handle.load(Acquire);
        if handle == 0 {
            return None;
        }
        // SAFETY: a thread handle of ours, kept open for the process's life.
        let now = unsafe { windows_sys::Win32::System::Threading::GetThreadPriority(handle as _) };
        // (`THREAD_PRIORITY_ERROR_RETURN`.)
        (now != i32::MAX).then_some(now)
    }
    #[cfg(not(windows))]
    {
        let _ = t;
        None
    }
}

/// Translating thread `t` put at `priority`; false if it could not be.
fn set_translator(t: &Translator, priority: i32) -> bool {
    #[cfg(windows)]
    {
        let handle = t.handle.load(Acquire);
        if handle == 0 {
            return false;
        }
        // SAFETY: a thread handle of ours, kept open for the process's life.
        unsafe { windows_sys::Win32::System::Threading::SetThreadPriority(handle as _, priority) != 0 }
    }
    #[cfg(not(windows))]
    {
        let _ = (t, priority);
        false
    }
}

/// Under the lock of the recording translating thread `slot` (its place plus
/// one) runs: raises it to `asked`, at most `most` ([`inherit_most_of`]), if
/// that is above the priority it has and no raise is in place.
fn raise(slot: usize, asked: i32, most: i32) {
    let Some(t) = slot.checked_sub(1).and_then(|i| TRANSLATORS.get(i)) else {
        return;
    };
    if t.raised.load(Relaxed) != NOT_RAISED || !INHERIT_TURN.load(Relaxed) {
        return;
    }
    let want = asked.min(most);
    let Some(now) = priority_of(t) else {
        return;
    };
    if want <= now {
        return;
    }
    if set_translator(t, want) {
        t.base.store(now, Relaxed);
        t.raised.store(want, Relaxed);
        INHERIT_RAISES.fetch_add(1, Relaxed);
    }
}

/// Under the lock of the recording translating thread `slot` runs (or ran,
/// for its last time): the raise in place, if any, taken back.
fn lower(slot: usize) {
    let Some(t) = slot.checked_sub(1).and_then(|i| TRANSLATORS.get(i)) else {
        return;
    };
    if t.raised.load(Relaxed) == NOT_RAISED {
        return;
    }
    // (If the host refuses, the mark goes all the same: a raise is never
    // tried twice on it, and the next follow_priority that changes it sets
    // it.)
    let _ = set_translator(t, t.base.load(Relaxed));
    t.raised.store(NOT_RAISED, Relaxed);
}

/// A translating thread of ours running a recording (`CAIPI_DEFER_INHERIT`):
/// marked as its runner, raised at once if a thread waits for it already, and
/// unmarked and put back when it stops running it: at every return of
/// [`Recording::run`] and in a panic (the guard goes).
struct Running<'a> {
    recording: &'a Recording,
    slot: usize,
}

impl<'a> Running<'a> {
    fn start(recording: &'a Recording) -> Option<Self> {
        if !inherit_on() {
            return None;
        }
        let slot = INHERIT_SLOT.get();
        // Not a translating thread of ours (a waiter translates it itself:
        // nothing to raise), or a run inside another.
        if slot == 0 || RUNNING.get() {
            return None;
        }
        RUNNING.set(true);
        let mut inner = held(&recording.inner);
        inner.runner = slot;
        if inner.wanted > 0 {
            raise(slot, inner.asked, inherit_most_of(inherit_mode()));
        }
        drop(inner);
        Some(Running { recording, slot })
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut inner = held(&self.recording.inner);
        if inner.runner == self.slot {
            inner.runner = 0;
        }
        lower(self.slot);
        drop(inner);
        RUNNING.set(false);
    }
}

/// A waiting thread's ask that the translating thread of the recording it
/// waits for be raised (`CAIPI_DEFER_INHERIT`): counted once per recording,
/// taken back when the guard goes (at every return of the wait) or when the
/// thread waits for another recording. The last ask taken back puts the
/// thread back.
#[derive(Default)]
struct Inherit {
    on: Option<Arc<Recording>>,
}

impl Inherit {
    /// Under `inner`, the lock of `recording`: counts this thread's ask, if it
    /// has not yet, and raises the translating thread running it, if one is.
    /// The guard asks for one recording at a time ([`Self::leave_other`]).
    fn ask(&mut self, recording: &Arc<Recording>, inner: &mut Inner) {
        if !inherit_on() {
            return;
        }
        if self.on.as_ref().is_some_and(|on| Arc::ptr_eq(on, recording)) {
            return;
        }
        debug_assert!(self.on.is_none(), "an ask for one recording at a time");
        if self.on.is_some() {
            return;
        }
        let priority = waiter_priority();
        inner.asked = if inner.wanted == 0 { priority } else { inner.asked.max(priority) };
        inner.wanted += 1;
        self.on = Some(recording.clone());
        if inner.runner != 0 && !recording.done() {
            raise(inner.runner, inner.asked, inherit_most_of(inherit_mode()));
        }
    }

    /// The ask for a recording other than `recording` taken back (with no lock
    /// of a recording held).
    fn leave_other(&mut self, recording: &Arc<Recording>) {
        if self.on.as_ref().is_some_and(|on| !Arc::ptr_eq(on, recording)) {
            self.leave();
        }
    }

    /// The ask taken back (with no lock of a recording held).
    fn leave(&mut self) {
        let Some(recording) = self.on.take() else {
            return;
        };
        let mut inner = held(&recording.inner);
        inner.wanted = inner.wanted.saturating_sub(1);
        if inner.wanted == 0 && inner.runner != 0 {
            lower(inner.runner);
        }
    }
}

impl Drop for Inherit {
    fn drop(&mut self) {
        self.leave();
    }
}

fn start() {
    // (Read here so that its line is at start.)
    hoist_on();
    crate::perf_flags::thin_external_stats();
    crate::perf_flags::defer_wake_close();
    chunk();
    let queue = lockfree();
    crate::urgency::start();
    crate::lean::start();
    let inherit = inherit_on();
    if inherit_mode() == INHERIT_ALTERNATE {
        inherit_turns();
    }
    let n = threads();
    for i in 0..n {
        let worker = move || {
            TRANSLATOR.set(true);
            SHARD.set(i.min(MOST_THREADS - 1));
            crate::lean::register(i);
            if inherit {
                // (The raise a replayed reset would give this thread is given
                // now: at its first reset it could be found raised for a
                // waiter, and left as it is for the run.)
                if crate::perf_flags::opt_record_priority_old() {
                    super::recording_priority();
                }
                register_translator(i);
            }
            loop {
                let recording = if let Some(queue) = queue {
                    loop {
                        match queue.pop() {
                            Some(r) if r.take() => break r,
                            // A ticket of a recording taken already.
                            Some(_) => {}
                            None => {
                                if queue.park(PARK_MS) {
                                    READY_RESCUES.fetch_add(1, Relaxed);
                                }
                            }
                        }
                    }
                } else {
                    let mut ready = held(&READY);
                    loop {
                        if let Some(r) = ready.pop_front() {
                            break r;
                        }
                        ready = WORK.wait(ready).unwrap_or_else(|e| e.into_inner());
                    }
                };
                follow_priority();
                recording.run_guarded();
            }
        };
        if let Err(e) = std::thread::Builder::new()
            .name(format!("caipi-list-{i}"))
            .stack_size(8 << 20)
            .spawn(worker)
        {
            tracing::warn!(error = %e, "deferred lists: a thread less to translate them");
        }
    }
    tracing::info!(threads = n, "deferred lists: list calls are written down and translated by threads of ours (CAIPI_DEFER_LISTS=1)");
}

/// The front of a title list whose calls are written down.
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time.
    unsafe { &mut (*this.cast_mut().cast::<List>()).thin }
}

/// Whether `this` is a title list whose calls are written down.
pub(crate) fn is_front(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    // SAFETY: an object whose first field is its function table.
    let table = unsafe { this.cast::<*const ()>().read() };
    table == super::THIN_FUNCTIONS.0.as_ptr().cast() || table == super::NEWER_THIN_FUNCTIONS.0.as_ptr().cast()
}

/// The list of ours to use for `this` now, for a call made outside the
/// stream (a method not written down, an upscaler's or a ray tracing
/// build's recording): what was handed over before is translated first, so
/// the call takes its place in order. `this` itself if it is not a title
/// list written down; null if it has no recording.
#[track_caller]
pub(crate) fn for_external(this: This) -> This {
    if !is_front(this) {
        return this;
    }
    let front = front(this);
    front.hand_over();
    let Some(recording) = front.recording.clone() else {
        return std::ptr::null();
    };
    if crate::perf_flags::thin_external_stats() {
        let at = std::panic::Location::caller();
        // (As `wait` looks: what was handed over, not translated yet.)
        let behind = recording.translated.load(Acquire) < recording.handed.load(Acquire);
        let started = behind.then(std::time::Instant::now);
        let how = recording.wait(false);
        external_counted(at, started.map(|s| s.elapsed().as_nanos() as u64), how);
    } else {
        recording.wait(false);
    }
    recording.back()
}

// ---------------------------------------------------------------------------
// The title's threads' waits in `for_external` (`CAIPI_THIN_EXTERNAL_STATS`).

/// [`Recording::wait`] translated the recording on the waiting thread.
const RAN_HERE: u8 = 1;
/// [`Recording::wait`] slept on the recording's condition.
const SLEPT: u8 = 2;

/// Places in the code that call [`for_external`] counted apart; calls from
/// more go to [`EXTERNAL_UNPLACED`].
const EXTERNAL_SITES: usize = 64;

/// The counts of one place that calls [`for_external`] (through
/// `with_state`, `host_list` or `with_recording`, which pass their caller
/// on), since the last line.
#[repr(align(64))]
struct ExternalSite {
    /// Its `Location` (0: a free place).
    at: std::sync::atomic::AtomicUsize,
    calls: AtomicU64,
    /// Calls that found the stream not yet translated to them.
    behind: AtomicU64,
    /// Of those, the ones that translated it on the title's thread, and the
    /// ones that slept.
    here: AtomicU64,
    slept: AtomicU64,
    /// The time the calls behind waited, all of it and the longest one.
    ns: AtomicU64,
    most_ns: AtomicU64,
}

static EXTERNAL_WAITS: [ExternalSite; EXTERNAL_SITES] = [const {
    ExternalSite {
        at: std::sync::atomic::AtomicUsize::new(0),
        calls: AtomicU64::new(0),
        behind: AtomicU64::new(0),
        here: AtomicU64::new(0),
        slept: AtomicU64::new(0),
        ns: AtomicU64::new(0),
        most_ns: AtomicU64::new(0),
    }
}; EXTERNAL_SITES];

/// Calls from places there was no room for.
static EXTERNAL_UNPLACED: AtomicU64 = AtomicU64::new(0);

/// Submissions that found a list of theirs not translated yet, the time they
/// took to have them all ([`submitted`]), the longest, and the part of it the
/// submitting thread spent translating one itself; since the last line.
static SUBMIT_WAITS: AtomicU64 = AtomicU64::new(0);
static SUBMIT_WAIT_NS: AtomicU64 = AtomicU64::new(0);
static SUBMIT_WAIT_MOST: AtomicU64 = AtomicU64::new(0);
static SUBMIT_HERE_NS: AtomicU64 = AtomicU64::new(0);

/// The place of `at` in [`EXTERNAL_WAITS`], taken if it has none yet.
fn external_site(at: &'static std::panic::Location<'static>) -> Option<&'static ExternalSite> {
    let key = std::ptr::from_ref(at) as usize;
    let mut i = ((key as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as usize & (EXTERNAL_SITES - 1);
    for _ in 0..EXTERNAL_SITES {
        let site = &EXTERNAL_WAITS[i];
        match site.at.load(Acquire) {
            k if k == key => return Some(site),
            0 => match site.at.compare_exchange(0, key, AcqRel, Acquire) {
                Ok(_) => return Some(site),
                Err(k) if k == key => return Some(site),
                Err(_) => {}
            },
            _ => {}
        }
        i = (i + 1) & (EXTERNAL_SITES - 1);
    }
    None
}

/// A call of [`for_external`] from `at`: `waited` the time it waited if the
/// stream was behind, `how` as [`Recording::wait`] says.
fn external_counted(at: &'static std::panic::Location<'static>, waited: Option<u64>, how: u8) {
    let Some(site) = external_site(at) else {
        EXTERNAL_UNPLACED.fetch_add(1, Relaxed);
        return;
    };
    site.calls.fetch_add(1, Relaxed);
    if let Some(ns) = waited {
        site.behind.fetch_add(1, Relaxed);
        site.ns.fetch_add(ns, Relaxed);
        site.most_ns.fetch_max(ns, Relaxed);
        if how & RAN_HERE != 0 {
            site.here.fetch_add(1, Relaxed);
        }
        if how & SLEPT != 0 {
            site.slept.fetch_add(1, Relaxed);
        }
    }
}

/// What a call from `file` waits for: 0 a ray tracing build, 1 an upscaler,
/// 2 a list method not written down (or anything else).
fn external_cause(file: &str) -> usize {
    let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
    if name == "rt.rs" || file.contains("/rt/") || file.contains("\\rt\\") {
        0
    } else if ["dlss", "fsr", "xess", "upscal", "ffx"].iter().any(|u| name.contains(u)) {
        1
    } else {
        2
    }
}

/// At each frame-rate line of the log (`frames` since the last): the title's
/// threads' calls of [`for_external`] per frame, how many found the stream
/// behind, how long they waited, by cause and by the places that waited most
/// (`CAIPI_THIN_EXTERNAL_STATS`). Taken back to zero.
pub(crate) fn external_line(frames: f64) {
    if !on() || !crate::perf_flags::thin_external_stats() || frames <= 0.0 {
        return;
    }
    struct Sum {
        file: &'static str,
        line: u32,
        calls: u64,
        behind: u64,
        here: u64,
        slept: u64,
        ns: u64,
        most_ns: u64,
    }
    {
        let each = |n: &AtomicU64| n.swap(0, Relaxed) as f64;
        let (waits, ns, most, here) =
            (each(&SUBMIT_WAITS), each(&SUBMIT_WAIT_NS), each(&SUBMIT_WAIT_MOST), each(&SUBMIT_HERE_NS));
        tracing::info!(
            "submissions waiting for translation, per frame: {:.2} of them, {:.3} ms ({:.3} ms translating a list \
             itself), longest {:.2} ms",
            waits / frames,
            ns / 1e6 / frames,
            here / 1e6 / frames,
            most / 1e6,
        );
    }
    let mut sums: Vec<Sum> = Vec::new();
    for site in &EXTERNAL_WAITS {
        let key = site.at.load(Acquire);
        if key == 0 {
            continue;
        }
        let calls = site.calls.swap(0, Relaxed);
        let behind = site.behind.swap(0, Relaxed);
        let here = site.here.swap(0, Relaxed);
        let slept = site.slept.swap(0, Relaxed);
        let ns = site.ns.swap(0, Relaxed);
        let most_ns = site.most_ns.swap(0, Relaxed);
        if calls == 0 {
            continue;
        }
        // SAFETY: a `&'static Location` stored by `external_site`.
        let at = unsafe { &*(key as *const std::panic::Location<'static>) };
        let (file, line) = (at.file(), at.line());
        // (One place can have more than one `Location`.)
        match sums.iter_mut().find(|s| s.line == line && s.file == file) {
            Some(s) => {
                s.calls += calls;
                s.behind += behind;
                s.here += here;
                s.slept += slept;
                s.ns += ns;
                s.most_ns = s.most_ns.max(most_ns);
            }
            None => sums.push(Sum { file, line, calls, behind, here, slept, ns, most_ns }),
        }
    }
    let unplaced = EXTERNAL_UNPLACED.swap(0, Relaxed);
    let mut by_cause = [(0u64, 0u64, 0u64); 3];
    let (mut calls, mut behind, mut here, mut slept, mut ns, mut most_ns) = (unplaced, 0, 0, 0, 0, 0);
    for s in &sums {
        let c = &mut by_cause[external_cause(s.file)];
        c.0 += s.calls;
        c.1 += s.behind;
        c.2 += s.ns;
        calls += s.calls;
        behind += s.behind;
        here += s.here;
        slept += s.slept;
        ns += s.ns;
        most_ns = most_ns.max(s.most_ns);
    }
    sums.sort_by(|a, b| b.ns.cmp(&a.ns).then(b.calls.cmp(&a.calls)));
    let per = |n: u64| n as f64 / frames;
    let ms = |n: u64| n as f64 / 1e6 / frames;
    let mut top = String::new();
    for s in sums.iter().take(8) {
        use std::fmt::Write;
        let name = s.file.rsplit(['/', '\\']).next().unwrap_or(s.file);
        let _ = write!(
            top,
            "{}{name}:{} {:.1}/{:.1} {:.3} ms (longest {:.2})",
            if top.is_empty() { "" } else { ", " },
            s.line,
            per(s.calls),
            per(s.behind),
            ms(s.ns),
            s.most_ns as f64 / 1e6,
        );
    }
    let [rt, upscaler, methods] = by_cause;
    tracing::info!(
        "title threads waiting for translation (for_external), per frame: {:.1} calls, {:.1} behind ({:.1} translated \
         by the title's thread, {:.1} slept), {:.3} ms waiting (longest one {:.2} ms); ray tracing {:.1} calls {:.1} \
         behind {:.3} ms, upscalers {:.1}/{:.1} {:.3} ms, list methods {:.1}/{:.1} {:.3} ms; by place (calls/behind \
         per frame): {} (CAIPI_THIN_EXTERNAL_STATS)",
        per(calls),
        per(behind),
        per(here),
        per(slept),
        ms(ns),
        most_ns as f64 / 1e6,
        per(rt.0),
        per(rt.1),
        ms(rt.2),
        per(upscaler.0),
        per(upscaler.1),
        ms(upscaler.2),
        per(methods.0),
        per(methods.1),
        ms(methods.2),
        if top.is_empty() { "none" } else { &top },
    );
}

/// The list a submission of `this` will name in its place ([`submitted`]):
/// the list of ours of its recording so far (no wait), else `this`.
pub(crate) fn submitted_as(this: This) -> This {
    if !is_front(this) {
        return this;
    }
    match &front(this).recording {
        Some(recording) => recording.back(),
        None => this,
    }
}

/// The lists of ours for the title lists of a submission, in order, each
/// translated to its end (lists not written down as they are).
///
/// Batch-aware submission drain: closes and marks every front list in
/// the batch upfront, promotes still-queued recordings of this blocking
/// submission to the front of [`READY`] ahead of next-frame lists, and lets
/// the submitting thread steal & translate any queued recording in the batch
/// before ever sleeping on a condvar.
pub(crate) fn submitted(lists: &[This]) -> Vec<This> {
    enum Entry {
        Direct(This),
        Deferred(Arc<Recording>),
    }
    let mut entries = Vec::with_capacity(lists.len());
    let mut pending: Vec<Arc<Recording>> = Vec::new();
    for &l in lists {
        if !is_front(l) {
            entries.push(Entry::Direct(l));
            continue;
        }
        let front = front(l);
        front.close();
        front.submitted = true;
        if let Some(recording) = front.recording.clone() {
            if !recording.done() {
                recording.heat();
                pending.push(recording.clone());
            }
            entries.push(Entry::Deferred(recording));
        }
    }
    if !pending.is_empty() {
        let waiting = (crate::perf_flags::thin_external_stats() || crate::urgency::measured())
            .then(std::time::Instant::now);
        let mut here_ns = 0u64;
        // The translating thread of the recording waited for raised while
        // the wait lasts (`CAIPI_DEFER_INHERIT`).
        let mut inherit = Inherit::default();
        // `critical`: those of every recording of this submission.
        let mut all: Vec<Inherit> = Vec::new();
        let mut first_claimed: Option<Arc<Recording>> = None;
        if let Some(queue) = lockfree() {
            // The first waiting for a thread translated here, the others'
            // tickets put first (the order of the submission).
            for rec in &pending {
                if rec.done() || !rec.queued.load(Acquire) {
                    continue;
                }
                if first_claimed.is_some() {
                    queue.push_urgent(rec.clone());
                } else if rec.take() {
                    first_claimed = Some(rec.clone());
                }
            }
        } else {
            let mut ready = held(&READY);
            if !ready.is_empty() {
                let mut promoted: Vec<Arc<Recording>> = Vec::new();
                for rec in &pending {
                    if !rec.done()
                        && let Some(pos) = ready.iter().position(|r| Arc::ptr_eq(r, rec))
                        && let Some(r) = ready.remove(pos)
                    {
                        promoted.push(r);
                    }
                }
                if let Some((first, rest)) = promoted.split_first() {
                    first_claimed = Some(first.clone());
                    for r in rest.iter().rev() {
                        ready.push_front(r.clone());
                    }
                }
            }
        }
        if let Some(rec) = first_claimed {
            let started = waiting.map(|_| std::time::Instant::now());
            rec.run_guarded();
            here_ns += started.map_or(0, |s| s.elapsed().as_nanos() as u64);
        }
        loop {
            pending.retain(|r| !r.done());
            if pending.is_empty() {
                break;
            }
            let claimed = if lockfree().is_some() {
                pending.iter().find(|r| r.take()).cloned()
            } else {
                let mut ready = held(&READY);
                let mut found = None;
                for rec in &pending {
                    if let Some(pos) = ready.iter().position(|r| Arc::ptr_eq(r, rec)) {
                        found = ready.remove(pos);
                        break;
                    }
                }
                found
            };
            if let Some(rec) = claimed {
                let started = waiting.map(|_| std::time::Instant::now());
                rec.run_guarded();
                here_ns += started.map_or(0, |s| s.elapsed().as_nanos() as u64);
                continue;
            }
            let target = &pending[0];
            for _ in 0..64 {
                std::hint::spin_loop();
                if target.done() {
                    break;
                }
            }
            if !target.done() {
                let critical = inherit_mode() >= INHERIT_CRITICAL;
                if critical && all.is_empty() {
                    // (One recording's lock at a time.)
                    all.extend(pending.iter().map(|rec| {
                        let mut ask = Inherit::default();
                        let mut inner = held(&rec.inner);
                        if !rec.done() {
                            ask.ask(rec, &mut inner);
                        }
                        drop(inner);
                        ask
                    }));
                }
                // (Another recording's ask let go first, under no lock: one
                // recording's lock at a time.)
                inherit.leave_other(target);
                let mut inner = held(&target.inner);
                if !target.done() {
                    if !critical {
                        inherit.ask(target, &mut inner);
                    }
                    target.waiters.fetch_add(1, AcqRel);
                    let res = target.moved.wait_timeout(inner, std::time::Duration::from_millis(1));
                    target.waiters.fetch_sub(1, AcqRel);
                    drop(res);
                }
            }
        }
        drop(all);
        drop(inherit);
        if let Some(started) = waiting {
            let ns = started.elapsed().as_nanos() as u64;
            SUBMIT_WAITS.fetch_add(1, Relaxed);
            SUBMIT_WAIT_NS.fetch_add(ns, Relaxed);
            crate::urgency::submission_waited(ns);
            SUBMIT_WAIT_MOST.fetch_max(ns, Relaxed);
            SUBMIT_HERE_NS.fetch_add(here_ns, Relaxed);
        }
    }
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        match entry {
            Entry::Direct(l) => out.push(l),
            Entry::Deferred(recording) => {
                let back = recording.back();
                if !back.is_null() {
                    out.push(back);
                }
            }
        }
    }
    out
}

/// Before the title rewrites a global block's table (once a frame): the
/// rewrite is under way while the guard returned lives, and each persistent
/// table it writes meanwhile is under it (`crate::tablefill::rewrite_begin`):
/// a draw being translated that reads that table waits for the rewrite, or
/// reads it again if the rewrite met its reading ([`Reading`]). Draws that
/// read other tables go on. The rewrite does not wait for the draws being
/// translated. (Waiting first for everything handed over to be translated
/// cost the title's threads ~119 ms a frame at a heavy spot; the lock
/// alone, taken per draw, ~6 ms. With the locks of [`REWRITE`], an xperf in
/// the city at 720p, 12/22: the seven translating threads 12.7 s of every
/// 10 s waiting to read, the title's render workers 3.7 s waiting to
/// rewrite. Counting every rewrite against every reading instead, the
/// rewrites waited for nothing, but the translating threads, waiting any
/// rewrite out by giving their processor away, spent 16.6 s of every 10 s
/// queued for one, and frame pacing doubled.) `CAIPI_REWRITE_LOCK=1`: the
/// locks, as before.
pub(crate) fn drain() -> Option<Rewriting> {
    if !on() {
        return None;
    }
    if rewrite_lock() {
        return Some(rewriting());
    }
    crate::tablefill::rewrite_begin();
    Some(Rewriting::Tables)
}

/// `CAIPI_REWRITE_LOCK=1` (off by default): a rewrite of a global table takes
/// every translating thread's lock of [`REWRITE`] and waits for the draws
/// reading the tables to leave, as before per-table rewrites
/// (`crate::tablefill::rewrite_begin`). Read once.
fn rewrite_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_REWRITE_LOCK");
        tracing::info!(
            on,
            "deferred lists: a rewrite of a global table waits for the draws reading the tables (CAIPI_REWRITE_LOCK; \
             off: a draw waits only for a rewrite of the table it reads, and reads it again if one met it)"
        );
        on
    })
}

/// Reads again of the tables because a rewrite met them, and the most in
/// a row, since the last line about them ([`reread`]).
static REREAD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A draw read the tables again: `times` in a row so far for this table.
/// Counted, and said at the first, at powers of two and when a table needed
/// more reads than ever before.
pub(crate) fn reread(times: u32) {
    let n = REREAD[0].fetch_add(1, Relaxed) + 1;
    let most = REREAD[1].fetch_max(u64::from(times), Relaxed);
    if n.is_power_of_two() || u64::from(times) > most {
        tracing::info!(
            reads_again = n,
            most_in_a_row = most.max(u64::from(times)),
            "deferred lists: a draw read the global tables again, a rewrite met its reading (CAIPI_REWRITE_LOCK off)"
        );
    }
}

/// With `CAIPI_REWRITE_LOCK=1`: a lock per translating thread (and one for
/// the others), each on its own cache line: a draw being translated reads
/// the global tables under its thread's ([`reading`]); a rewrite takes them
/// all ([`rewriting`]). Round 7
/// held one lock for a whole chunk, and the title's render workers waited
/// ~40% of their time to rewrite (xperf r7-thr8).
#[repr(align(64))]
struct Shard(std::sync::RwLock<()>);
const SHARDS: usize = MOST_THREADS + 1;
static REWRITE: [Shard; SHARDS] = [const { Shard(std::sync::RwLock::new(())) }; SHARDS];

thread_local! {
    /// This thread's lock of [`REWRITE`].
    static SHARD: std::cell::Cell<usize> = const { std::cell::Cell::new(MOST_THREADS) };
}

/// A rewrite of a global table under way.
/// - `Locks` (`CAIPI_REWRITE_LOCK=1`): no draw reads one. Locks only the
///   active translator shards `0..active` plus the shared non-translator
///   shard `MOST_THREADS` on the stack (no Vec allocation, skips locking
///   unused shards).
/// - `Tables`: each persistent table the rewrite writes is under it while
///   it lives (`crate::tablefill::rewrite_begin`, `rewrite_end`).
pub(crate) enum Rewriting {
    Locks(#[allow(dead_code)] [Option<std::sync::RwLockWriteGuard<'static, ()>>; SHARDS]),
    Tables,
}

impl Drop for Rewriting {
    fn drop(&mut self) {
        if matches!(self, Rewriting::Tables) {
            crate::tablefill::rewrite_end();
        }
    }
}

fn rewriting() -> Rewriting {
    let active = threads().min(MOST_THREADS);
    let mut guards: [Option<std::sync::RwLockWriteGuard<'static, ()>>; SHARDS] = [const { None }; SHARDS];
    for i in 0..active {
        guards[i] = Some(REWRITE[i].0.write().unwrap_or_else(|e| e.into_inner()));
    }
    guards[MOST_THREADS] = Some(REWRITE[MOST_THREADS].0.write().unwrap_or_else(|e| e.into_inner()));
    Rewriting::Locks(guards)
}

/// A draw's reading of the global tables (`crate::draw`), with calls
/// written down.
/// - `Lock` (`CAIPI_REWRITE_LOCK=1`): this thread's lock of [`REWRITE`]
///   held: no rewrite while it lives.
/// - `Table`: of persistent table `.0`, begun with no rewrite of it under
///   way, at the count of its rewrites ended (`.1`); a rewrite may write it
///   meanwhile, and then what was read may be torn ([`Reading::torn`]): the
///   draw reads it again ([`Reading::renew`]).
pub(crate) enum Reading {
    Lock(#[allow(dead_code)] std::sync::RwLockReadGuard<'static, ()>),
    Table(u32, u64),
}

impl Reading {
    /// Whether a rewrite of the table was under way or ended since the
    /// reading began (or was renewed): what the draw read of it may be torn.
    pub(crate) fn torn(&self) -> bool {
        match *self {
            Reading::Lock(_) => false,
            Reading::Table(i, at) => crate::tablefill::rewrite_met(i, at),
        }
    }

    /// Begins the reading again, once no rewrite of the table is under way.
    pub(crate) fn renew(&mut self) {
        if let Reading::Table(i, at) = self {
            *at = crate::tablefill::rewrite_settled(*i);
        }
    }
}

/// Around a draw's reading of persistent table `table` (a global block's,
/// `crate::draw`), with calls written down: begun when it is not being
/// rewritten ([`Reading`]).
pub(crate) fn reading(table: u32) -> Option<Reading> {
    if !on() {
        return None;
    }
    if rewrite_lock() {
        return Some(Reading::Lock(REWRITE[SHARD.get()].0.read().unwrap_or_else(|e| e.into_inner())));
    }
    Some(Reading::Table(table, crate::tablefill::rewrite_settled(table)))
}

// ---------------------------------------------------------------------------
// The words of a call.

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
    /// Holds the title object the argument is, if it is one
    /// ([`Front::pin`]).
    #[inline]
    fn pin(self, _front: &mut Front) {}
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64);
impl Word for This {
    #[inline]
    fn word(self) -> u64 {
        self as u64
    }
    #[inline]
    fn unword(w: u64) -> Self {
        w as This
    }
    #[inline]
    fn pin(self, front: &mut Front) {
        front.pin(self);
    }
}
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// The methods whose arguments are all plain values: the one the title
/// calls, and the call made of it later.
macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(extern "system" fn $name(this: This $(, $a: $t)*) {
            let f = front(this);
            $(Word::pin($a, f);)*
            let words: &[u64] = &[$(Word::word($a)),*];
            f.put(Plain::$op as u64, words);
            // (Folded away for every other method.)
            if Plain::$op as u64 == Plain::SET_PIPELINE as u64 {
                crate::taafg::title_bound(this, words.first().copied().unwrap_or(0) as This);
            }
        })*
        /// Whether `op` was one of them; made on `list`.
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    let _ = $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    QUAD_MASK quad_mask = state::quad_mask, (mask: u64);
    SHADING_RATE shading_rate_word = state::shading_rate_word, (word: u32);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE set_pipeline = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    BEGIN_QUERY begin_query = super::begin_query, (heap: This, kind: u32, index: u32);
    END_QUERY end_query = super::end_query, (heap: This, kind: u32, index: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u32, mask: u32, flags: u32);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64, flags: u32);
    SYNC_CACHE sync_cache = super::sync_cache, (flags: u32, control: u32, address: u64, size: u64);
    SYNC_WAIT sync_wait = super::sync_wait, (flags: u32, control: u32, address: u64, size: u64);
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);
const TABLE: u64 = after(17);
const ROOT_VIEW: u64 = after(18);
// after(19) .. after(21): UAV clears and discards, recorded where the list has them (not in this line:
// its list table leaves those methods unimplemented, so they are not written down).
/// A call of the layer's own made in the list's order by the thread that translates it
/// ([`write_external`]; `CAIPI_RT_DEFER_RECORD`), or a call of the title's that goes with bytes
/// read at the call (`CAIPI_HAIR_SNAPSHOT`): one word, a boxed [`External`].
const EXTERNAL: u64 = after(22);
/// The title's render phase from here on, for the card's time by what ran
/// (`CAIPI_CARD_TIMES`; [`Front::put_scope`]): two words, the phase name's
/// address and length (0 and 0: none named).
const SCOPE: u64 = after(23);

/// What [`EXTERNAL`] runs, on the list of ours, where its call was written down.
pub(crate) type External = Box<dyn FnOnce(This) + Send>;

/// Whether a call can be written down on the title list `this` now: one whose calls are
/// written down, recording, not closed ([`Front::put`] passes over any other call).
pub(crate) fn writable(this: This) -> bool {
    if !is_front(this) {
        return false;
    }
    let f = front(this);
    !f.closed && f.recording.is_some()
}

/// Writes `work` down on the title list `this`, to be run on the list of ours by the thread
/// that translates the stream, after everything written down before it and before everything
/// written after it; dropped unrun if the recording is let go unsubmitted. Given back where
/// nothing can be written down ([`writable`]): the caller does the work now.
pub(crate) fn write_external(this: This, work: External) -> Result<(), External> {
    if !writable(this) {
        return Err(work);
    }
    // (A box of the box: one word, a thin pointer.)
    let at = Box::into_raw(Box::new(work)) as u64;
    front(this).put(EXTERNAL, &[at]);
    Ok(())
}

/// Where a stream's words end: the chunks handed over, and the words since.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    handed: u64,
    words: usize,
}

/// What the title wrote down on a list between two calls ([`since`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Between {
    Nothing,
    /// Calls that only set state.
    State,
    /// Barriers, with or without state calls.
    Barrier,
    /// A dispatch among them, direct or not.
    Dispatch,
    /// Other work, and no dispatch.
    Other,
    /// Some of it was handed over: not looked at.
    HandedOver,
}

/// Where the words of the title list `this` end; none if it takes no call now.
pub(crate) fn place(this: This) -> Option<Place> {
    if !writable(this) {
        return None;
    }
    let f = front(this);
    let recording = f.recording.as_ref()?;
    Some(Place { handed: recording.handed.load(Relaxed), words: f.words.len() })
}

/// What was written down on the title list `this` after `from` in the same
/// recording.
pub(crate) fn since(this: This, from: Place) -> Between {
    match place(this) {
        Some(now) if now.handed == from.handed && from.words <= now.words => between(&front(this).words[from.words..]),
        _ => Between::HandedOver,
    }
}

fn between(stream: &[u64]) -> Between {
    const DISPATCHES: [u64; 3] =
        [Plain::DISPATCH as u64, Plain::DISPATCH_X as u64, Plain::EXECUTE_INDIRECT as u64];
    let mut found = Between::Nothing;
    let mut i = 0;
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        i += 1 + len;
        found = match (found, op) {
            (Between::Dispatch, _) => break,
            (_, op) if DISPATCHES.contains(&op) => Between::Dispatch,
            (Between::Other, _) => Between::Other,
            (was, op) if Front::is_state_only(op) => if was == Between::Nothing { Between::State } else { was },
            (_, BARRIER | BARRIER_GROUPS) => Between::Barrier,
            _ => Between::Other,
        };
    }
    found
}

/// Takes what is kept of the last ray tracing build call written down on the
/// title list `this` in this recording ([`keep_build`]).
pub(crate) fn last_build(this: This) -> Option<crate::rt::LastBuild> {
    if !writable(this) {
        return None;
    }
    front(this).last_build.take()
}

/// Keeps `last` for the next build call on the title list `this` (until its
/// recording ends).
pub(crate) fn keep_build(this: This, last: crate::rt::LastBuild) {
    if writable(this) {
        front(this).last_build = Some(last);
    }
}

/// The [`EXTERNAL`] call at `w` (its words): run on `list`, or with `skip` (the recording let
/// go) dropped unrun.
fn run_external(list: This, w: &[u64], skip: bool) {
    let Some(&at) = w.first() else { return };
    // SAFETY: made by `write_external`, named once in the stream and taken once here.
    let work = *unsafe { Box::from_raw(at as *mut External) };
    if !skip {
        work(list);
    }
}

/// Drops, unrun, the [`EXTERNAL`] calls of words that will not be translated (written down
/// and not handed over, or handed over and left pending when the recording ends): what they
/// hold goes with them.
fn drop_externals(stream: &[u64]) {
    let mut i = 0;
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..(i + 1 + len).min(stream.len())];
        i += 1 + len;
        if op == EXTERNAL {
            run_external(std::ptr::null(), w, true);
        }
    }
}

/// The table's list a [`TABLE`] call carries ([`Front::put_told`]), empty
/// where it carries none.
#[inline]
fn told_in(w: &[u64]) -> &[u64] {
    if w[0] & 4 != 0 { &w[3..] } else { &[] }
}

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A render target or depth view's record: as large as `RtvRecord` (the
/// title's view slots are 128 bytes apart).
const RECORD: usize = size_of::<crate::descriptor::RtvRecord>().div_ceil(8);
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a view slot the title passes (larger than a record).
        unsafe {
            std::ptr::copy_nonoverlapping(
                handle as *const u8,
                words.as_mut_ptr().cast(),
                size_of::<crate::descriptor::RtvRecord>(),
            )
        };
    }
    words
}

// ---------------------------------------------------------------------------
// The methods that write their calls down.

extern "system" fn list_close(this: This) -> HRESULT {
    front(this).close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // The title's recording thread, here at the reset it makes: raised as the setting asks
    // (`CAIPI_OPT_RECORD_PRIORITY`), not the thread of ours that replays the reset.
    super::recording_priority();
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}

/// A block handed out by [`allocate_upload`]: ours until the list of ours
/// takes it (its stream's `UPLOAD`).
struct Upload(Vec<u8>, u64, u64);

/// As [`super::allocate_upload`]: the block is made now (the title writes
/// it at once); the list of ours keeps it and its state is told its range
/// in order. A list with nothing recorded (closed, or never reset) still
/// gets one, kept until its next reset: the direct path hands a block out
/// whatever the list's state, and the title writes through what it is given
/// (null was a write to address 0 in the title's code).
extern "system" fn allocate_upload(this: This, size: u32, alignment: u32) -> *mut u8 {
    let (size, align) = (u64::from(size), (alignment as usize).max(16));
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let f = front(this);
    let mut block = vec![0u8; len];
    let start = block.as_mut_ptr();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    if f.closed || f.recording.is_none() {
        // (Moving the vector keeps its heap block where it is.)
        f.unrecorded.push(block);
        return place;
    }
    // (Moving the vector keeps its heap block where it is.)
    let upload = Box::new(Upload(block, place as u64, size));
    f.put(UPLOAD, &[Box::into_raw(upload) as u64]);
    place
}

extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        let f = front(this);
        if f.pins && count > 0 {
            // SAFETY: the title passes `count` barriers.
            for b in unsafe { std::slice::from_raw_parts(barriers, count as usize) } {
                // A transition's, an aliasing's or a UAV barrier's resource;
                // an aliasing barrier's second.
                if b.kind <= 2 {
                    f.pin(b.first);
                }
                if b.kind == 1 {
                    f.pin(b.second as This);
                }
            }
        }
        f.put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}

/// `D3D12_BARRIER_GROUP` as the title builds it (`crate::barriers`): its
/// records' size by kind (global, texture, buffer).
#[repr(C)]
#[derive(Clone, Copy)]
struct Group {
    kind: u32,
    count: u32,
    records: *const u8,
}
const _: () = assert!(size_of::<Group>() == 16);
fn group_record_size(kind: u32) -> Option<usize> {
    match kind {
        0 => Some(16),
        1 => Some(64),
        2 => Some(40),
        _ => None,
    }
}
/// The most groups and records a call has (as `crate::barriers` reads them).
const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

/// The groups and their records copied: `(count, carried)`, then per group
/// its kind and count, then the records. Not carried (a group of a kind
/// unknown, too many): null groups, which `crate::barriers` takes as a full
/// barrier.
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    let carried = !groups.is_null() && count > 0 && count <= MOST_GROUPS && {
        // SAFETY: the title passes `count` groups.
        let gs = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        gs.iter().all(|g| {
            group_record_size(g.kind).is_some() && (g.count == 0 || (!g.records.is_null() && g.count <= MOST_RECORDS))
        })
    };
    if !carried {
        front(this).put(BARRIER_GROUPS, &[u64::from(count), 0]);
        return;
    }
    // SAFETY: as above.
    let gs = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    let f = front(this);
    if f.closed || f.recording.is_none() {
        // (Nothing is written down, nor held: as `put_with` and `pin`.)
        return;
    }
    f.has_action = true;
    // The words `put_with` made of `[count, 1]`, the groups' heads and
    // their records, written straight into the stream: no lists made per
    // call.
    let len = 2
        + gs.len()
        + gs.iter().map(|g| (group_record_size(g.kind).unwrap_or(0) * g.count as usize).div_ceil(8)).sum::<usize>();
    f.words.reserve(1 + len);
    f.words.push(BARRIER_GROUPS | (len as u64) << 16);
    f.words.push(u64::from(count));
    f.words.push(1);
    f.words.extend(gs.iter().map(|g| u64::from(g.kind) | u64::from(g.count) << 32));
    for g in gs {
        let size = group_record_size(g.kind).unwrap_or(0);
        let records = bytes_of(g.records, size * g.count as usize);
        // The resource a texture record names (at +24) or a buffer
        // record (at +16), as `crate::barriers` reads them.
        let resource_at = match g.kind {
            1 => Some(24),
            2 => Some(16),
            _ => None,
        };
        if f.pins
            && let Some(at) = resource_at
        {
            for record in records.chunks_exact(size) {
                // SAFETY: a pointer's bytes inside the record.
                let resource = unsafe { record.as_ptr().add(at).cast::<This>().read_unaligned() };
                f.pin(resource);
            }
        }
        f.push_bytes(records);
    }
    if f.full() {
        f.hand_over();
    }
}

extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    let f = front(this);
    if f.pins && count > 0 {
        // SAFETY: the title passes `count` heaps.
        for &heap in unsafe { std::slice::from_raw_parts(items, count as usize) } {
            f.pin(heap);
        }
    }
    f.put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    front(this).put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}

/// A table bound: with the layout of the fill this thread made just before
/// (`crate::tablefill::noted`, taken now: it is this thread's), and with
/// `CAIPI_CPU_PACK` the table's list ([`Front::put_told`]).
fn bind_table(this: This, compute: bool, slot: u32, handle: u64) {
    let noted = crate::tablefill::noted(handle);
    if let Some(layout) = noted
        && crate::pack::on(crate::pack::Part::Tables)
        && front(this).put_told(compute, slot, handle, layout)
    {
        return;
    }
    front(this).put(
        TABLE,
        &[u64::from(compute) | u64::from(noted.is_some()) << 1 | u64::from(slot) << 32, handle, noted.unwrap_or(0)],
    );
}
extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
    bind_table(this, true, slot, handle);
}
extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
    bind_table(this, false, slot, handle);
}

/// A root shader resource or unordered access view: with the size the
/// engine's setter stored on this thread (`crate::rootsize`, taken now).
fn root_view(this: This, compute: bool, uav: bool, slot: u32, address: u64) {
    let size = state::root_size(compute, uav, slot, address);
    front(this).put(ROOT_VIEW, &[u64::from(compute) | u64::from(slot) << 32, address, size]);
}
extern "system" fn compute_srv(this: This, slot: u32, address: u64) {
    root_view(this, true, false, slot, address);
}
extern "system" fn graphics_srv(this: This, slot: u32, address: u64) {
    root_view(this, false, false, slot, address);
}
extern "system" fn compute_uav(this: This, slot: u32, address: u64) {
    root_view(this, true, true, slot, address);
}
extern "system" fn graphics_uav(this: This, slot: u32, address: u64) {
    root_view(this, false, true, slot, address);
}

extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    front(this).put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(this).put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, if given { count as usize } else { 0 })],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views 128 bytes apart.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    let f = front(this);
    if f.pins {
        for i in (0..count).filter(|i| present >> i & 1 != 0) {
            f.pin(view_resource(&records[i * RECORD..], false));
        }
        if depth != 0 {
            f.pin(view_resource(&records[count * RECORD..], true));
        }
    }
    f.put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
/// The title resource of a render target (or with `depth`, a depth) view
/// record copied at `words`, as the translation reads the copy
/// (`crate::descriptor`'s tagged records); null for none.
fn view_resource(words: &[u64], depth: bool) -> This {
    if words.len() < RECORD {
        return std::ptr::null();
    }
    let at = words.as_ptr() as u64;
    let record = if depth { crate::descriptor::dsv_record(at) } else { crate::descriptor::rtv_record(at) };
    record.map_or(std::ptr::null(), |r| r.resource)
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    let f = front(this);
    if f.pins {
        f.pin(view_resource(&view, false));
    }
    f.put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    let f = front(this);
    if f.pins {
        f.pin(view_resource(&view, true));
    }
    f.put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let boxed = !source_box.is_null();
    let f = front(this);
    if f.pins {
        // SAFETY: checked non-null; the title passes two copy locations.
        unsafe {
            f.pin((*dst).resource);
            f.pin((*src).resource);
        }
    }
    if crate::hairtables::read_at_call()
        && !f.closed
        && f.recording.is_some()
        // SAFETY: checked non-null; the box is the title's or null.
        && let Some(copy) = unsafe { HairCopy::read(&*dst, [x, y, z], &*src, source_box.as_ref().copied()) }
    {
        // What owns the bytes is an [`EXTERNAL`] call: run once, or dropped
        // unrun with the words. (Never given back: the list records.)
        let _ = write_external(this, Box::new(move |list| copy.record(list)));
        return;
    }
    f.put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

// ---------------------------------------------------------------------------
// The title's indirect executions, counted (`CAIPI_EI_CENSUS`) and, back to
// back, run as one (`CAIPI_EI_MERGE`): `crate::eimerge`.

/// The words of the EXECUTE_INDIRECT call at `stream[at]`, if one is there.
#[inline]
fn indirect_at(stream: &[u64], at: usize) -> Option<crate::eimerge::Words> {
    let head = *stream.get(at)?;
    if head & 0xffff != Plain::EXECUTE_INDIRECT as u64 || head >> 16 != 6 {
        return None;
    }
    stream.get(at + 1..at + 7)?.try_into().ok()
}

/// With `CAIPI_EI_MERGE`: the run of EXECUTE_INDIRECT calls from
/// `stream[at]` that runs as one, if more than one call makes it: each
/// right after the one before, nothing between, continuing it
/// ([`crate::eimerge::follows`]). Its end (a word index), records and calls.
fn indirect_run(stream: &[u64], at: usize) -> Option<(usize, u64, u32)> {
    if !crate::eimerge::merge() {
        return None;
    }
    run_from(stream, at)
}

/// [`indirect_run`], the switch aside.
fn run_from(stream: &[u64], at: usize) -> Option<(usize, u64, u32)> {
    let first = indirect_at(stream, at)?;
    let stride = crate::eimerge::mergeable(&first)?;
    let (mut end, mut last, mut records, mut calls) = (at + 7, first, u64::from(first[1] as u32), 1u32);
    while let Some(next) = indirect_at(stream, end)
        && crate::eimerge::follows(&last, &next, stride)
        && crate::eimerge::fits(records, calls, &next)
    {
        records += u64::from(next[1] as u32);
        calls += 1;
        end += 7;
        last = next;
    }
    (calls >= 2).then_some((end, records, calls))
}

/// Makes the run `stream[at..end]` of [`indirect_run`] (`calls` calls,
/// `records` records) on `list`: as one host execution if it can, else its
/// calls one by one, as without the switch.
fn run_indirect_run(list: This, stream: &[u64], (at, end): (usize, usize), records: u64, calls: u32) {
    if crate::eimerge::census() {
        for k in (at..end).step_by(7) {
            if let Some(words) = indirect_at(stream, k) {
                crate::eimerge::seen(list as usize, &words);
            }
        }
        crate::eimerge::merging();
    }
    let Some(first) = indirect_at(stream, at) else { return };
    let ran = super::execute_indirect_run(list, first[0] as This, records as u32, first[2] as This, first[3], calls);
    crate::eimerge::merged(calls, ran);
    if !ran {
        for k in (at..end).step_by(7) {
            run_plain(Plain::EXECUTE_INDIRECT as u64, list, &stream[k + 1..k + 7]);
        }
    }
}

/// `CAIPI_EI_CENSUS`: the call `op` (words `w`, not an indirect execution)
/// noted between the indirect calls of the chunk, by its class; a set of
/// root state with what it sets (`crate::eimerge::between`).
fn census_between(op: u64, w: &[u64]) {
    use crate::eimerge::{class as c, hash};
    let arg = |k: usize| w.get(k).copied().unwrap_or(0);
    let plain = |p: Plain| op == p as u64;
    let (class, set) = if op == SCOPE {
        return;
    } else if plain(Plain::SET_PIPELINE) {
        (c::PIPELINE, Some((hash(&[op]), arg(0))))
    } else if plain(Plain::GRAPHICS_CONSTANT) || plain(Plain::COMPUTE_CONSTANT) {
        // (slot, value, offset)
        let class = if plain(Plain::GRAPHICS_CONSTANT) { c::GRAPHICS_CONSTANTS } else { c::COMPUTE_CONSTANTS };
        (class, Some((hash(&[op, arg(0), arg(2)]), arg(1))))
    } else if op == GRAPHICS_CONSTANTS || op == COMPUTE_CONSTANTS {
        // (slot and offset, count, the values)
        let class = if op == GRAPHICS_CONSTANTS { c::GRAPHICS_CONSTANTS } else { c::COMPUTE_CONSTANTS };
        (class, Some((hash(&[op, arg(0), arg(1)]), hash(w.get(2..).unwrap_or(&[])))))
    } else if plain(Plain::GRAPHICS_VIEW) || plain(Plain::COMPUTE_VIEW) {
        (c::ROOT_VIEWS, Some((hash(&[op, arg(0)]), arg(1))))
    } else if op == ROOT_VIEW {
        (c::ROOT_VIEWS, Some((hash(&[op, arg(0)]), hash(&[arg(1), arg(2)]))))
    } else if op == TABLE {
        // (A table the title just filled is never a repeat.)
        (c::TABLES, (arg(0) & 2 == 0).then(|| (hash(&[op, arg(0)]), arg(1))))
    } else if op == HEAPS {
        (c::HEAPS, Some((hash(&[op]), hash(w))))
    } else if op == UPLOAD {
        (c::UPLOAD, None)
    } else if op == BARRIER || op == BARRIER_GROUPS {
        (c::BARRIERS, None)
    } else if op == INDEX_BUFFER || op == VERTEX_BUFFERS {
        (c::INPUTS, None)
    } else if matches!(op, VIEWPORTS | SCISSORS | BLEND_FACTOR | TARGETS)
        || plain(Plain::TOPOLOGY)
        || plain(Plain::STENCIL_REF)
        || plain(Plain::DEPTH_BOUNDS)
        || plain(Plain::QUAD_MASK)
    {
        (c::FIXED, None)
    } else if plain(Plain::DRAW)
        || plain(Plain::DRAW_INDEXED)
        || plain(Plain::DISPATCH)
        || plain(Plain::DISPATCH_X)
        || plain(Plain::DISPATCH_MESH)
        || plain(Plain::DISPATCH_MESH_X)
    {
        (c::WORK, None)
    } else {
        (c::OTHER, None)
    };
    crate::eimerge::between(class, set);
}

// ---------------------------------------------------------------------------
// The calls made of the words.

/// Makes the calls of a stream on `list`: how many, and whether the last
/// one closed it. A recording let go of passes its calls over (all but
/// its reset and close, and the upload blocks it took).
fn translate(list: This, stream: &[u64], abandoned: &AtomicBool) -> (u64, bool) {
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut skip = abandoned.load(Acquire);
    let census = crate::eimerge::census();
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let from = i;
        let w = &stream[i + 1..(i + 1 + len).min(stream.len())];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = abandoned.load(Acquire);
        }
        if census && op != Plain::EXECUTE_INDIRECT as u64 {
            census_between(op, w);
        }
        if op == UPLOAD {
            // SAFETY: made by `allocate_upload`, named once.
            let Upload(block, place, size) = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            // SAFETY: a list of ours, which this thread translates.
            let back = unsafe { &mut *list.cast_mut().cast::<List>() };
            back.uploads.lock().unwrap_or_else(|e| e.into_inner()).push(block);
            if back.host.is_some() && !skip {
                back.state.lock().unwrap_or_else(|e| e.into_inner()).upload_block(place, size);
            }
            continue;
        }
        if op == EXTERNAL {
            run_external(list, w, skip);
            continue;
        }
        if op == SCOPE {
            // SAFETY: the words `Front::put_scope` wrote.
            unsafe { crate::cardzones::translating_scope(w.first().copied().unwrap_or(0), w.get(1).copied().unwrap_or(0)) };
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        if op == Plain::EXECUTE_INDIRECT as u64 && crate::eimerge::wanted() {
            if let Some((end, records, n)) = indirect_run(stream, from) {
                run_indirect_run(list, stream, (from, end), records, n);
                calls += u64::from(n) - 1;
                i = end;
                continue;
            }
            if census && let Some(words) = indirect_at(stream, from) {
                crate::eimerge::seen(list as usize, &words);
            }
        }
        if run_plain(op, list, w) {
            continue;
        }
        let n = w.first().map_or(0, |&n| n as usize);
        match op {
            RESET => {
                // (Only whether there is an allocator is looked at.)
                let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                super::reset(list, allocator, w[0] as This);
            }
            CLOSE => {
                super::close(list);
                closed = true;
            }
            BARRIER => {
                super::barrier(list, n as u32, at_or(w, 1));
            }
            BARRIER_GROUPS => {
                let carried = w.get(1) == Some(&1);
                if !carried {
                    super::barrier_groups(list, n as u32, std::ptr::null());
                    continue;
                }
                // On the stack up to 16 groups; more in a list.
                const ON_STACK: usize = 16;
                let none = Group { kind: 0, count: 0, records: std::ptr::null() };
                let mut stack = [none; ON_STACK];
                let mut more: Vec<Group>;
                let groups: &mut [Group] = if n <= ON_STACK {
                    &mut stack[..n]
                } else {
                    more = vec![none; n];
                    &mut more
                };
                let mut from = 2 + n;
                for (k, group) in groups.iter_mut().enumerate() {
                    let head = w[2 + k];
                    let (kind, count) = (head as u32, (head >> 32) as u32);
                    let bytes = group_record_size(kind).unwrap_or(0) * count as usize;
                    *group = Group { kind, count, records: at(w, from, bytes) };
                    from += bytes.div_ceil(8);
                }
                super::barrier_groups(list, n as u32, groups.as_ptr().cast());
            }
            VIEWPORTS => state::viewports(list, n as u32, at(w, 1, n)),
            SCISSORS => state::scissors(list, n as u32, at(w, 1, n)),
            BLEND_FACTOR => state::blend_factor(list, at(w, 1, n)),
            HEAPS => state::heaps(list, n as u32, at(w, 1, n)),
            COMPUTE_CONSTANTS => {
                state::compute_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            GRAPHICS_CONSTANTS => {
                state::graphics_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            TABLE => {
                let (compute, noted, slot) = (w[0] & 1 != 0, w[0] & 2 != 0, (w[0] >> 32) as u32);
                let (handle, layout) = (w[1], noted.then_some(w[2]));
                with_state(list, |_, s| s.set_table_noted(compute, slot, handle, layout, told_in(w)));
            }
            ROOT_VIEW => {
                let (compute, slot) = (w[0] & 1 != 0, (w[0] >> 32) as u32);
                let (address, size) = (w[1], w[2]);
                with_state(list, |_, s| s.set_view(compute, slot, address, size));
            }
            INDEX_BUFFER => state::index_buffer(list, at(w, 1, n)),
            VERTEX_BUFFERS => {
                let views = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
                state::vertex_buffers(list, w[0] as u32, (w[0] >> 32) as u32, views);
            }
            TARGETS => {
                let mut handles = [0u64; 8];
                let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                for (k, h) in handles.iter_mut().enumerate().take(n) {
                    if w[1] >> k & 1 != 0 {
                        *h = place(k);
                    }
                }
                let depth = if w[2] != 0 { place(n) } else { 0 };
                state::targets(list, n as u32, handles.as_ptr(), 0, &depth);
            }
            CLEAR_RTV => {
                super::clear_rtv(list, w[1..].as_ptr() as u64, at_or(w, 1 + RECORD), n as u32, at(w, 1 + RECORD + 2, n));
            }
            CLEAR_DSV => {
                super::clear_dsv(
                    list,
                    w[3..].as_ptr() as u64,
                    w[1] as u32,
                    Word::unword(w[2]),
                    (w[1] >> 32) as u8,
                    n as u32,
                    at(w, 3 + RECORD, n),
                );
            }
            COPY_TEXTURE => {
                let step = size_of::<CopyLocation>().div_ceil(8);
                let boxed = (w[1] >> 32) as usize;
                super::copy_texture_region(
                    list,
                    at_or(w, 2),
                    w[0] as u32,
                    (w[0] >> 32) as u32,
                    w[1] as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {}
        }
    }
    (calls, closed)
}

/// [`translate`] with the draw state's lock of `list` taken at the first
/// call that only sets or uses that state, and kept across the ones that
/// follow ([`hoist_on`]): those calls are made here ([`hoisted_call`]),
/// as the functions they went through made them (`state::*`,
/// `super::set_pipeline`, `super::dispatch_x`, `with_state`), less the
/// `for_external` look and the lock per call. Any other call lets the lock
/// go first and is made by [`translate`] itself, one call at a time: the
/// same calls in the same order with the same words.
///
/// Why the lock can be kept: while a chunk is translated, only this thread
/// makes calls on `list` (a list of ours, never a title list). A call from
/// outside (`with_state` / `with_recording` on the title's list) waits in
/// `for_external` until the chunks handed over are translated, which is
/// after this has returned and let the lock go; a submission takes the
/// list once it is translated to its close. Between two calls with the
/// lock kept, nothing takes a lock but the list's own `uploads` (an
/// UPLOAD), which nothing takes with the state's.
fn translate_hoisted(list: This, stream: &[u64], abandoned: &AtomicBool) -> (u64, bool) {
    /// A call handed to [`translate`] is made: whether it is passed over
    /// is decided here, as there.
    static MADE: AtomicBool = AtomicBool::new(false);
    let back = list.cast::<List>();
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut skip = abandoned.load(Acquire);
    let mut kept: Option<std::sync::MutexGuard<'_, crate::draw::State>> = None;
    let census = crate::eimerge::census();
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let (from, end) = (i, (i + 1 + len).min(stream.len()));
        let w = &stream[i + 1..end];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = abandoned.load(Acquire);
        }
        // (The census notes the calls made here; [`translate`] those it makes.)
        if census && matches!(op, UPLOAD | EXTERNAL) {
            census_between(op, w);
        }
        if op == UPLOAD {
            // SAFETY: made by `allocate_upload`, named once.
            let Upload(block, place, size) = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            // SAFETY: a list of ours, which this thread translates; its
            // `uploads` is a field apart from the `state` that `kept` holds
            // (only shared borrows of the list while it is kept).
            unsafe { &(*back).uploads }.lock().unwrap_or_else(|e| e.into_inner()).push(block);
            // SAFETY: as above.
            if unsafe { (*back).host.is_some() } && !skip {
                // SAFETY: as above.
                kept.get_or_insert_with(|| held(unsafe { &(*back).state })).upload_block(place, size);
            }
            continue;
        }
        if op == EXTERNAL {
            // (It takes the state's lock itself: let go first.)
            kept = None;
            run_external(list, w, skip);
            continue;
        }
        if op == SCOPE {
            // SAFETY: the words `Front::put_scope` wrote.
            unsafe { crate::cardzones::translating_scope(w.first().copied().unwrap_or(0), w.get(1).copied().unwrap_or(0)) };
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        if hoisted_call(op, list, w, &mut kept) {
            if census {
                census_between(op, w);
            }
            continue;
        }
        // Any other call may take the state's lock itself, or change the
        // list (its host list, its parts): let go first.
        kept = None;
        // A run of indirect executions `CAIPI_EI_MERGE` runs as one goes to
        // [`translate`] whole.
        let end = match op == Plain::EXECUTE_INDIRECT as u64 && crate::eimerge::merge() {
            true => indirect_run(stream, from).map_or(end, |(run_end, _, n)| {
                calls += u64::from(n) - 1;
                run_end
            }),
            false => end,
        };
        i = i.max(end);
        let (_, c) = translate(list, &stream[from..end], &MADE);
        closed |= c;
    }
    (calls, closed)
}

/// `count` items at `items`, or none (as `state::items`).
fn items<'a, T>(items: *const T, count: u32) -> &'a [T] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the stream holds `count` items there.
    unsafe { std::slice::from_raw_parts(items, count as usize) }
}

/// `with_state` on `list`, a list of ours which this thread translates,
/// with the state's lock kept in `kept` (taken if it is not yet): the
/// host list there is, else nothing (and no lock), as `with_state`.
#[inline]
fn kept_state<'s>(
    list: This,
    kept: &mut Option<std::sync::MutexGuard<'s, crate::draw::State>>,
    f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State),
) {
    let back = list.cast::<List>();
    // SAFETY: a list of ours, which this thread translates; `host` and
    // `state` are disjoint fields (as in `with_state`), and the list is
    // only borrowed shared while the lock is kept.
    let Some(host) = (unsafe { (*back).host.as_ref() }) else { return };
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // SAFETY: as above.
    let state = kept.get_or_insert_with(|| held(unsafe { &(*back).state }));
    f(host, state);
    #[cfg(feature = "diagnostics")]
    crate::copystat::recorded(started);
}

/// Makes `op` on `list` with the state's lock kept ([`kept_state`]) if it
/// is a call that only sets or uses the draw state: true if it was. Each
/// arm does what the call did through `run_plain` or [`translate`]'s arm
/// (the function named beside it), with the same words read the same way.
/// ExecuteIndirect is left to [`translate`] (its dropped-signature report
/// is that function's own).
fn hoisted_call<'s>(
    op: u64,
    list: This,
    w: &[u64],
    kept: &mut Option<std::sync::MutexGuard<'s, crate::draw::State>>,
) -> bool {
    // A plain call's argument `k`, as `run_plain` reads it (0 past the end).
    let arg = |k: usize| w.get(k).copied().unwrap_or(0);
    let n = w.first().map_or(0, |&n| n as usize);
    match op {
        // state::topology
        p if p == Plain::TOPOLOGY as u64 => {
            let topology: u32 = Word::unword(arg(0));
            kept_state(list, kept, |l, s| s.set_topology(l, topology));
        }
        // state::stencil_ref
        p if p == Plain::STENCIL_REF as u64 => {
            let reference: u32 = Word::unword(arg(0));
            kept_state(list, kept, |l, s| s.set_stencil_ref(l, reference));
        }
        // state::depth_bounds
        p if p == Plain::DEPTH_BOUNDS as u64 => {
            let (min, max): (f32, f32) = (Word::unword(arg(0)), Word::unword(arg(1)));
            kept_state(list, kept, |l, s| s.set_depth_bounds(l, min, max));
        }
        // state::quad_mask
        p if p == Plain::QUAD_MASK as u64 => {
            let mask: u64 = Word::unword(arg(0));
            kept_state(list, kept, |_, s| s.set_quad_mask(mask));
        }
        // state::shading_rate_word
        p if p == Plain::SHADING_RATE as u64 => {
            let word: u32 = Word::unword(arg(0));
            kept_state(list, kept, |_, s| s.set_shading_rate(word));
        }
        // state::compute_constant, state::graphics_constant
        p if p == Plain::COMPUTE_CONSTANT as u64 || p == Plain::GRAPHICS_CONSTANT as u64 => {
            let compute = p == Plain::COMPUTE_CONSTANT as u64;
            let (slot, value, offset): (u32, u32, u32) =
                (Word::unword(arg(0)), Word::unword(arg(1)), Word::unword(arg(2)));
            kept_state(list, kept, |_, s| s.set_constants(compute, slot, &[value], offset));
        }
        // state::compute_view, state::graphics_view
        p if p == Plain::COMPUTE_VIEW as u64 || p == Plain::GRAPHICS_VIEW as u64 => {
            let compute = p == Plain::COMPUTE_VIEW as u64;
            let (slot, address): (u32, u64) = (Word::unword(arg(0)), Word::unword(arg(1)));
            let _zone = caipi_tracy::zone_fine!("list: root view");
            #[cfg(feature = "diagnostics")]
            crate::writers::view(compute, slot, address, false);
            kept_state(list, kept, |_, s| s.set_view(compute, slot, address, 0));
        }
        // super::set_pipeline
        p if p == Plain::SET_PIPELINE as u64 => {
            let pipeline: This = Word::unword(arg(0));
            let _zone = caipi_tracy::zone_fine!("list: set pipeline");
            crate::pipeline::bound(pipeline);
            kept_state(list, kept, |_, s| s.set_pipeline(pipeline));
        }
        // state::draw
        p if p == Plain::DRAW as u64 => {
            let (vertices, instances, first, first_instance): (u32, u32, u32, u32) =
                (Word::unword(arg(0)), Word::unword(arg(1)), Word::unword(arg(2)), Word::unword(arg(3)));
            let _zone = caipi_tracy::zone_fine!("list: draw");
            super::count_draw();
            kept_state(list, kept, |l, s| s.draw(l, vertices, instances, first, first_instance));
        }
        // state::draw_indexed
        p if p == Plain::DRAW_INDEXED as u64 => {
            let (indices, instances, first, base, first_instance): (u32, u32, u32, i32, u32) = (
                Word::unword(arg(0)),
                Word::unword(arg(1)),
                Word::unword(arg(2)),
                Word::unword(arg(3)),
                Word::unword(arg(4)),
            );
            let _zone = caipi_tracy::zone_fine!("list: draw");
            super::count_draw();
            kept_state(list, kept, |l, s| s.draw_indexed(l, indices, instances, first, base, first_instance));
        }
        // state::dispatch
        p if p == Plain::DISPATCH as u64 => {
            let (x, y, z): (u32, u32, u32) = (Word::unword(arg(0)), Word::unword(arg(1)), Word::unword(arg(2)));
            let _zone = caipi_tracy::zone_fine!("list: dispatch");
            super::count_dispatch();
            kept_state(list, kept, |l, s| {
                s.fg_taa(list, l);
                s.dispatch(l, x, y, z, false)
            });
        }
        // super::dispatch_x, then state::dispatch_x
        p if p == Plain::DISPATCH_X as u64 => {
            let (x, y, z, flags): (u32, u32, u32, u32) =
                (Word::unword(arg(0)), Word::unword(arg(1)), Word::unword(arg(2)), Word::unword(arg(3)));
            let _zone = caipi_tracy::zone_fine!("list: dispatch");
            #[cfg(feature = "diagnostics")]
            {
                *super::DISPATCH_X.lock().unwrap_or_else(|e| e.into_inner()).entry(flags).or_default() += 1;
            }
            let threads = flags & super::USE_THREAD_DIMENSIONS != 0;
            super::count_dispatch();
            kept_state(list, kept, |l, s| {
                s.fg_taa(list, l);
                s.dispatch(l, x, y, z, threads)
            });
        }
        // state::dispatch_mesh
        p if p == Plain::DISPATCH_MESH as u64 => {
            let (x, y, z): (u32, u32, u32) = (Word::unword(arg(0)), Word::unword(arg(1)), Word::unword(arg(2)));
            let _zone = caipi_tracy::zone_fine!("list: mesh dispatch");
            super::count_draw();
            if y * z != 1 {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!(x, y, z, "mesh dispatches: one with y or z groups; only x is run (said once)"));
            }
            kept_state(list, kept, |l, s| s.dispatch_mesh(l, x));
        }
        // state::dispatch_mesh_x
        p if p == Plain::DISPATCH_MESH_X as u64 => {
            let (x, indirect): (u32, u64) = (Word::unword(arg(0)), Word::unword(arg(2)));
            let _zone = caipi_tracy::zone_fine!("list: mesh dispatch");
            super::count_draw();
            if indirect != 0 {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!("mesh dispatches: an indirect one dropped (said once)"));
                return true;
            }
            kept_state(list, kept, |l, s| s.dispatch_mesh(l, x));
        }
        // translate: state::viewports
        VIEWPORTS => {
            let viewports = items(at::<D3D12_VIEWPORT>(w, 1, n), n as u32);
            kept_state(list, kept, |l, s| s.set_viewports(l, viewports));
        }
        // translate: state::scissors
        SCISSORS => {
            let rects = items(at::<RECT>(w, 1, n), n as u32);
            kept_state(list, kept, |l, s| s.set_scissors(l, rects));
        }
        // translate: state::blend_factor
        BLEND_FACTOR => {
            // SAFETY: four floats in the stream, or null.
            let factor = unsafe { at::<[f32; 4]>(w, 1, n).as_ref() };
            kept_state(list, kept, |l, s| s.set_blend_factor(l, factor));
        }
        // translate: state::heaps
        HEAPS => {
            let heaps = items(at::<This>(w, 1, n), n as u32);
            kept_state(list, kept, |_, s| s.set_heaps(heaps));
        }
        // translate: state::compute_constants, state::graphics_constants
        COMPUTE_CONSTANTS | GRAPHICS_CONSTANTS => {
            let (slot, count, offset) = (w[0] as u32, w[1] as u32, (w[0] >> 32) as u32);
            let values = items(at::<u32>(w, 2, w[1] as usize), count);
            let _zone = caipi_tracy::zone_fine!("list: constants");
            kept_state(list, kept, |_, s| s.set_constants(op == COMPUTE_CONSTANTS, slot, values, offset));
        }
        // translate: with_state
        TABLE => {
            let (compute, noted, slot) = (w[0] & 1 != 0, w[0] & 2 != 0, (w[0] >> 32) as u32);
            let (handle, layout) = (w[1], noted.then_some(w[2]));
            kept_state(list, kept, |_, s| s.set_table_noted(compute, slot, handle, layout, told_in(w)));
        }
        // translate: with_state
        ROOT_VIEW => {
            let (compute, slot) = (w[0] & 1 != 0, (w[0] >> 32) as u32);
            let (address, size) = (w[1], w[2]);
            kept_state(list, kept, |_, s| s.set_view(compute, slot, address, size));
        }
        // translate: state::index_buffer
        INDEX_BUFFER => {
            // SAFETY: an index view in the stream, or null.
            let view = unsafe { at::<IndexView>(w, 1, n).as_ref() };
            let _zone = caipi_tracy::zone_fine!("list: index buffer");
            kept_state(list, kept, |_, s| s.set_index_buffer(view));
        }
        // translate: state::vertex_buffers
        VERTEX_BUFFERS => {
            let views: *const VertexView = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
            let (start, count) = (w[0] as u32, (w[0] >> 32) as u32);
            let _zone = caipi_tracy::zone_fine!("list: vertex buffers");
            kept_state(list, kept, |_, s| {
                if views.is_null() {
                    s.clear_vertex_buffers(start, count);
                } else {
                    s.set_vertex_buffers(start, items(views, count));
                }
            });
        }
        // translate: state::targets (handles one by one: not a range)
        TARGETS => {
            let mut handles = [0u64; 8];
            let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
            for (k, h) in handles.iter_mut().enumerate().take(n) {
                if w[1] >> k & 1 != 0 {
                    *h = place(k);
                }
            }
            let depth = if w[2] != 0 { place(n) } else { 0 };
            // (At most 8: as the call wrote them down.)
            let handles = &handles[..n];
            let _zone = caipi_tracy::zone_fine!("list: targets");
            kept_state(list, kept, |l, s| s.set_targets(l, handles, depth));
        }
        _ => return false,
    }
    true
}

/// The table of a list whose calls are written down: that of the others
/// with the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[142] = quad_mask as *const ();
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

/// `RSSetShadingRate(rate, combiners)`: written down packed, only with
/// `CAIPI_VRS` on (`crate::vrs::title_rate`); off, nothing, as before.
extern "system" fn shading_rate(this: This, rate: u32, combiners: *const [u32; 2]) {
    if let Some(word) = crate::vrs::title_rate(rate, combiners) {
        shading_rate_word(this, word);
    }
}

const MINE: [(usize, *const ()); 57] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (28, begin_query as *const ()),
    (29, end_query as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_srv as *const ()),
    (44, graphics_srv as *const ()),
    (45, compute_uav as *const ()),
    (46, graphics_uav as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (124, shading_rate as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync_cache as *const ()),
    (130, sync_wait as *const ()),
    (137, list_reset_x as *const ()),
    // (Kept as they are, written here so the table says so: they do not
    // touch the list.)
    (33, super::ignored_state as *const ()),
    (34, super::ignored_state as *const ()),
    (73, super::ignored_state as *const ()),
    (125, state::shading_rate_image as *const ()),
];

#[cfg(all(test, windows))]
mod inherit_tests {
    use super::*;

    fn priority_of(t: &Translator) -> i32 {
        super::priority_of(t).expect("the test's thread registered its handle")
    }

    /// `CAIPI_DEFER_INHERIT`: a raise for a waiter puts the translating thread
    /// at most above normal, whatever the waiter's priority; a raise in place
    /// is not done again; a normal waiter or a thread already above normal
    /// moves nothing; and the raise is taken back to the priority it had.
    #[test]
    fn a_raise_is_capped_and_taken_back() {
        const I: usize = INHERIT_SLOTS - 1;
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (registered, is_registered) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            register_translator(I);
            registered.send(()).unwrap();
            let _ = wait.recv();
        });
        is_registered.recv().unwrap();
        let t = &TRANSLATORS[I];
        assert_eq!(priority_of(t), 0);
        // A time-critical waiter (the submitting thread): above normal.
        raise(I + 1, 15, INHERIT_MOST);
        assert_eq!(priority_of(t), INHERIT_MOST);
        raise(I + 1, 2, INHERIT_MOST);
        assert_eq!(t.raised.load(Relaxed), INHERIT_MOST);
        lower(I + 1);
        assert_eq!(priority_of(t), 0);
        assert_eq!(t.raised.load(Relaxed), NOT_RAISED);
        lower(I + 1);
        assert_eq!(priority_of(t), 0);
        // A normal waiter: nothing.
        raise(I + 1, 0, INHERIT_MOST);
        assert_eq!(t.raised.load(Relaxed), NOT_RAISED);
        // A thread above normal already, whoever put it there (a replayed
        // reset, which `base` does not hear of): not lowered to the cap.
        assert!(set_translator(t, 2));
        raise(I + 1, 15, INHERIT_MOST);
        assert_eq!((priority_of(t), t.raised.load(Relaxed)), (2, NOT_RAISED));
        // `critical`: to the waiter's own, and back to what it had.
        raise(I + 1, 15, inherit_most_of(INHERIT_CRITICAL));
        assert_eq!((priority_of(t), t.raised.load(Relaxed)), (15, 15));
        lower(I + 1);
        assert_eq!((priority_of(t), t.raised.load(Relaxed)), (2, NOT_RAISED));
        // One of the title's threads waits, at the thread's own priority: nothing.
        raise(I + 1, 2, inherit_most_of(INHERIT_CRITICAL));
        assert_eq!((priority_of(t), t.raised.load(Relaxed)), (2, NOT_RAISED));
        go.send(()).unwrap();
        thread.join().unwrap();
    }
}

#[cfg(test)]
mod wake_tests {
    use super::*;

    /// `CAIPI_DEFER_WAKE_CLOSE`: a thread waiting for the close alone (the
    /// submitting thread) is told only at the close; one waiting for the
    /// chunks so far (`for_external`) at every chunk; nobody, never.
    #[test]
    fn a_submission_is_told_at_the_close_and_an_external_wait_at_each_chunk() {
        if !crate::perf_flags::defer_wake_close() {
            return;
        }
        let rec = Recording::new(0);
        let mut inner = held(&rec.inner);
        assert!(!rec.tell(&inner, false));
        assert!(!rec.tell(&inner, true));
        // The submitting thread.
        rec.waiters.store(1, Release);
        assert!(!rec.tell(&inner, false));
        assert!(rec.tell(&inner, true));
        // And a title thread in `for_external`.
        inner.progress_waiters += 1;
        rec.waiters.fetch_add(1, AcqRel);
        assert!(rec.tell(&inner, false));
        assert!(rec.tell(&inner, true));
        inner.progress_waiters -= 1;
        rec.waiters.fetch_sub(1, AcqRel);
        assert!(!rec.tell(&inner, false));
        assert!(rec.tell(&inner, true));
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    /// Streams grown to the most a stream is kept at stop at the ceiling
    /// in bytes; taking one gives its bytes back.
    #[test]
    fn the_pool_keeps_at_most_its_bytes() {
        let mut pool = Pool::new();
        for _ in 0..1024 {
            pool.keep(&mut Vec::with_capacity(16 * chunk()));
        }
        assert!(pool.bytes <= POOL_BYTES, "{} bytes kept", pool.bytes);
        assert_eq!(pool.bytes, pool.streams.iter().map(|s| s.capacity() * 8).sum::<usize>());
        let kept = pool.streams.len();
        let mut s = pool.take().expect("a stream kept");
        assert!(s.is_empty());
        assert_eq!(pool.bytes, pool.streams.iter().map(|s| s.capacity() * 8).sum::<usize>());
        pool.keep(&mut s);
        assert_eq!(pool.streams.len(), kept);
        // Larger than a stream is kept at: freed.
        let mut other = Pool::new();
        other.keep(&mut Vec::with_capacity(16 * chunk() + 1));
        assert!(other.streams.is_empty() && other.bytes == 0);
    }

    /// Streams of the usual size are kept as before: 1,024 of them.
    #[test]
    fn streams_of_the_usual_size_are_kept_as_before() {
        let mut pool = Pool::new();
        for _ in 0..2000 {
            pool.keep(&mut Vec::with_capacity(chunk() + 256));
        }
        assert_eq!(pool.streams.len(), 1024);
        assert!(pool.bytes <= POOL_BYTES);
        while pool.take().is_some() {}
        assert_eq!(pool.bytes, 0);
    }
}

#[cfg(test)]
mod local_tests {
    use super::*;

    /// With `CAIPI_DEFER_LOCAL_STREAMS`, streams given back are kept by the
    /// thread, up to its most (the rest go to the pool), and taken from
    /// there first.
    #[test]
    fn a_thread_keeps_streams_of_its_own() {
        let mine = || LOCAL.with(|l| l.borrow().len());
        LOCAL.with(|l| l.borrow_mut().clear());
        let streams = (0..LOCAL_MOST + 2).map(|_| vec![7u64; chunk()]).collect();
        give_back_with(streams, true);
        assert_eq!(mine(), LOCAL_MOST);
        assert!(LOCAL.with(|l| l.borrow().iter().all(Vec::is_empty)), "kept empty");
        let s = fresh_stream_with(true);
        assert!(s.is_empty() && s.capacity() >= chunk());
        assert_eq!(mine(), LOCAL_MOST - 1);
        // Off: the thread's own are left alone.
        give_back_with(vec![s], false);
        assert_eq!(mine(), LOCAL_MOST - 1);
        let _ = fresh_stream_with(false);
        assert_eq!(mine(), LOCAL_MOST - 1);
    }
}

#[cfg(test)]
mod upload_tests {
    use super::*;

    /// A title list whose calls are written down, with nothing recorded.
    fn front_list() -> Box<List> {
        super::super::boxed(0, std::ptr::null(), super::super::Made::Front)
    }

    /// A list closed, or never reset, still gets a block, aligned and kept
    /// until its next reset, as without the deferral: the title writes
    /// through the pointer it is given.
    #[test]
    fn a_list_with_nothing_recorded_still_gets_an_upload_block() {
        let mut list = front_list();
        let this: This = std::ptr::from_ref::<List>(&list).cast();
        for closed in [false, true] {
            list.thin.closed = closed;
            let place = allocate_upload(this, 100, 256);
            assert!(!place.is_null());
            assert_eq!(place as usize % 256, 0);
            // SAFETY: 100 bytes were handed out.
            unsafe { std::ptr::write_bytes(place, 0xab, 100) };
            assert!(list.thin.words.is_empty(), "nothing is written down");
        }
        assert_eq!(list.thin.unrecorded.len(), 2);
        // The next reset lets them go.
        list.thin.begin(0, std::ptr::null());
        assert!(list.thin.unrecorded.is_empty());
    }

    #[repr(C)]
    struct Dummy {
        #[allow(dead_code)] // read through the object's address
        object: crate::object::Object,
        dropped: *const std::sync::atomic::AtomicBool,
    }
    impl Drop for Dummy {
        fn drop(&mut self) {
            // SAFETY: the test's flag outlives the object.
            unsafe { (*self.dropped).store(true, SeqCst) };
        }
    }
    extern "system" fn dummy_release(this: This) -> u32 {
        crate::object::release_boxed::<Dummy>(this)
    }
    static DUMMY_TABLE: crate::object::Table<8> = {
        let mut f = crate::object::missing_table::<{ crate::object::PIPELINE }, 8>();
        f[2] = dummy_release as *const ();
        crate::object::Table(f)
    };

    /// With pinning on (`CAIPI_DEFER_PIN`), an object a written-down call
    /// names outlives the title's release of it until the recording lets it
    /// go, held once however often it is named; with it off, none is held.
    #[test]
    fn a_written_down_recording_holds_the_objects_it_names() {
        let _queue = super::QUEUE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        use std::sync::atomic::AtomicBool;
        let dropped = AtomicBool::new(false);
        let dummy: This = Box::into_raw(Box::new(Dummy {
            object: crate::object::Object::new(&DUMMY_TABLE),
            dropped: &raw const dropped,
        }))
        .cast_const()
        .cast();
        // The title's reference.
        crate::object::add_ref(dummy);
        let mut list = front_list();
        let this: This = std::ptr::from_ref::<List>(&list).cast();
        // Off: nothing held.
        list.thin.begin(0, std::ptr::null());
        list.thin.pins = false;
        super::set_pipeline(this, dummy);
        assert!(list.thin.pinned.is_empty());
        // On: held once, however often it is named.
        list.thin.begin(0, std::ptr::null());
        list.thin.pins = true;
        super::set_pipeline(this, dummy);
        super::set_pipeline(this, dummy);
        assert_eq!(list.thin.pinned.len(), 1);
        // Handed over with its words: the recording holds it now.
        list.thin.hand_over();
        assert!(list.thin.pinned.is_empty());
        let recording = list.thin.recording.clone().expect("a recording");
        assert!(recording.claim(), "no thread of ours runs in a test");
        assert_eq!(held(&recording.inner).pinned.len(), 1);
        super::set_pipeline(this, dummy);
        assert!(list.thin.pinned.is_empty(), "held already by this recording");
        // The title lets go of it: the recording keeps it alive.
        assert_eq!(dummy_release(dummy), 1);
        assert!(!dropped.load(SeqCst));
        // The recording let go (the next reset): so is the object. (A
        // recording taken by its flag leaves its ticket in the lock-free
        // queue, which a thread of ours would pass over: none runs here.)
        drop(recording);
        if let Some(queue) = lockfree() {
            while queue.pop().is_some() {}
        }
        list.thin.begin(0, std::ptr::null());
        assert!(dropped.load(SeqCst));
    }
}

/// The tests that hand a recording to the shared ready queue, one at a time: with no thread of
/// ours in a test, each claims its own recording back and drains the queue at its end.
#[cfg(test)]
static QUEUE_TESTS: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod record_tests {
    use super::*;

    /// A title list whose calls are written down, recording, its stream
    /// empty and its spare room dirty (a byte left unwritten shows).
    fn recording_list() -> Box<List> {
        let mut list = super::super::boxed(0, std::ptr::null(), super::super::Made::Front);
        list.thin.begin(0, std::ptr::null());
        list.thin.pins = false;
        list.thin.words.clear();
        list.thin.words.resize(256, 0xAAAA_AAAA_AAAA_AAAA);
        list.thin.words.clear();
        list
    }

    /// The words `put_with` wrote before (head written last, every word of
    /// a blob zeroed before its copy).
    fn put_with_before(words: &mut Vec<u64>, op: u64, args: &[u64], blobs: &[&[u8]]) {
        let at = words.len();
        words.push(0);
        words.extend_from_slice(args);
        for blob in blobs {
            let from = words.len();
            words.resize(from + blob.len().div_ceil(8), 0);
            // SAFETY: the words just made hold the bytes; plain data.
            unsafe { std::ptr::copy_nonoverlapping(blob.as_ptr(), words.as_mut_ptr().add(from).cast(), blob.len()) };
        }
        let len = (words.len() - at - 1) as u64;
        words[at] = op | len << 16;
    }

    /// `put_with` writes the same words as before, the unused bytes of a
    /// blob's last word zero.
    #[test]
    fn put_with_writes_the_words_it_wrote_before() {
        let lengths = [0usize, 1, 3, 7, 8, 9, 13, 16, 25, 40, 64];
        let blobs: Vec<Vec<u8>> = lengths
            .iter()
            .enumerate()
            .map(|(k, &len)| (0..len).map(|i| (k * 31 + i + 1) as u8).collect())
            .collect();
        let blobs: Vec<&[u8]> = blobs.iter().map(Vec::as_slice).collect();
        for args in [&[][..], &[0x1111_2222_3333_4444, 7][..]] {
            for take in [0, 1, 3, blobs.len()] {
                let mut list = recording_list();
                list.thin.put_with(VIEWPORTS, args, &blobs[..take]);
                let mut want = Vec::new();
                put_with_before(&mut want, VIEWPORTS, args, &blobs[..take]);
                assert_eq!(list.thin.words, want, "args {args:?}, {take} blobs");
            }
        }
    }

    /// A barrier-groups call writes down the words `put_with` made of it
    /// before: `[count, 1]`, the groups' heads, their records.
    #[test]
    fn barrier_groups_writes_the_words_it_wrote_before() {
        let global = [0x11u8; 16];
        let textures = [0x22u8; 128];
        let buffer = [0x33u8; 40];
        let groups = [
            Group { kind: 0, count: 1, records: global.as_ptr() },
            Group { kind: 1, count: 2, records: textures.as_ptr() },
            Group { kind: 2, count: 0, records: std::ptr::null() },
            Group { kind: 2, count: 1, records: buffer.as_ptr() },
        ];
        let mut list = recording_list();
        let this: This = std::ptr::from_ref::<List>(&list).cast();
        super::barrier_groups(this, groups.len() as u32, groups.as_ptr().cast());
        let mut args = vec![groups.len() as u64, 1];
        args.extend(groups.iter().map(|g| u64::from(g.kind) | u64::from(g.count) << 32));
        let mut want = Vec::new();
        put_with_before(&mut want, BARRIER_GROUPS, &args, &[&global, &textures, &[], &buffer]);
        assert_eq!(list.thin.words, want);
        // Not carried (a kind unknown): `[count, 0]`, as before.
        list.thin.words.clear();
        let unknown = [Group { kind: 9, count: 1, records: global.as_ptr() }];
        super::barrier_groups(this, 1, unknown.as_ptr().cast());
        assert_eq!(list.thin.words, [BARRIER_GROUPS | 2 << 16, 1, 0]);
        // Closed: nothing written down.
        list.thin.words.clear();
        list.thin.closed = true;
        super::barrier_groups(this, groups.len() as u32, groups.as_ptr().cast());
        assert!(list.thin.words.is_empty());
    }

    /// A call of the layer's own that marks `seen` with `k` when it runs and
    /// `dropped` with `k` when what it holds goes.
    fn marking(seen: &Arc<Mutex<Vec<u32>>>, dropped: &Arc<Mutex<Vec<u32>>>, k: u32) -> External {
        struct Held(Arc<Mutex<Vec<u32>>>, u32);
        impl Drop for Held {
            fn drop(&mut self) {
                held(&self.0).push(self.1);
            }
        }
        let (seen, held_by) = (seen.clone(), Held(dropped.clone(), k));
        Box::new(move |_| {
            let _keep = &held_by;
            held(&seen).push(k);
        })
    }

    /// `CAIPI_RT_DEFER_RECORD`: a layer's call written down runs at its place
    /// among the others, in order; on a closed list or one not recording it
    /// is given back to be done at once; let go unsubmitted, it is dropped
    /// unrun, whether handed over (translated as passed over) or not.
    #[test]
    fn a_written_down_layer_call_runs_in_order_or_is_dropped_unrun() {
        let _queue = super::QUEUE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let (seen, dropped) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
        let mut list = recording_list();
        let this: This = std::ptr::from_ref::<List>(&list).cast();
        assert!(writable(this));
        assert!(write_external(this, marking(&seen, &dropped, 1)).is_ok());
        list.thin.put(Plain::TOPOLOGY as u64, &[4]);
        assert!(write_external(this, marking(&seen, &dropped, 2)).is_ok());
        assert_eq!(list.thin.words.len(), 2 + 2 + 2);
        assert_eq!(list.thin.words[0] & 0xffff, EXTERNAL);
        assert_eq!(list.thin.words[2] & 0xffff, Plain::TOPOLOGY as u64);
        // Translated: run in order (the topology call between them goes to
        // a list with no host side; only the stream's two are looked at).
        let stream = std::mem::take(&mut list.thin.words);
        let only_ours: Vec<u64> = [&stream[0..2], &stream[4..6]].concat();
        let (calls, closed) = translate(std::ptr::null(), &only_ours, &AtomicBool::new(false));
        assert_eq!((calls, closed), (2, false));
        assert_eq!(*held(&seen), [1, 2]);
        assert_eq!(*held(&dropped), [1, 2]);
        // Abandoned: passed over, dropped unrun.
        assert!(write_external(this, marking(&seen, &dropped, 3)).is_ok());
        let stream = std::mem::take(&mut list.thin.words);
        translate(std::ptr::null(), &stream, &AtomicBool::new(true));
        assert_eq!(*held(&seen), [1, 2]);
        assert_eq!(*held(&dropped), [1, 2, 3]);
        // Written down and never handed over: dropped at the next reset.
        assert!(write_external(this, marking(&seen, &dropped, 4)).is_ok());
        list.thin.begin(0, std::ptr::null());
        assert_eq!(*held(&dropped), [1, 2, 3, 4]);
        // Handed over and left pending: dropped with the recording.
        list.thin.pins = false;
        assert!(write_external(this, marking(&seen, &dropped, 5)).is_ok());
        list.thin.hand_over();
        let recording = list.thin.recording.clone().expect("a recording");
        assert!(recording.claim(), "no thread of ours runs in a test");
        list.thin.begin(0, std::ptr::null());
        drop(recording);
        // (Its ticket in the lock-free queue holds it too; a thread of ours
        // would pass over it, none runs here. The queue is shared: a test
        // run beside this one may hold the ticket for a moment as it drains.)
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while held(&dropped).len() < 5 && std::time::Instant::now() < until {
            if let Some(queue) = lockfree() {
                while queue.pop().is_some() {}
            }
            std::thread::yield_now();
        }
        assert_eq!(*held(&dropped), [1, 2, 3, 4, 5]);
        // Closed: given back, nothing written down.
        list.thin.closed = true;
        assert!(!writable(this));
        let words = list.thin.words.len();
        let back = write_external(this, marking(&seen, &dropped, 6));
        assert!(back.is_err());
        assert_eq!(list.thin.words.len(), words);
        drop(back);
        assert_eq!(*held(&seen), [1, 2]);
        assert_eq!(*held(&dropped), [1, 2, 3, 4, 5, 6]);
    }

    /// What is between two ray tracing build calls (`crate::rt`): told from the words since
    /// the first, and not told once some were handed over.
    #[test]
    fn what_is_written_down_since_a_place_is_told() {
        let _queue = super::QUEUE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let list = recording_list();
        let this: This = std::ptr::from_ref::<List>(&list).cast();
        let nothing: fn(&mut Front) = |_| {};
        let state: fn(&mut Front) = |f| f.put(ROOT_VIEW, &[0, 1, 2]);
        let barrier: fn(&mut Front) = |f| f.put_with(BARRIER, &[1], &[&[0u8; 32]]);
        let groups: fn(&mut Front) = |f| f.put(BARRIER_GROUPS, &[1, 0]);
        let dispatch: fn(&mut Front) = |f| f.put(Plain::DISPATCH as u64, &[1, 1, 1]);
        let indirect: fn(&mut Front) = |f| f.put(Plain::EXECUTE_INDIRECT as u64, &[0; 6]);
        let copy: fn(&mut Front) = |f| f.put(Plain::COPY_BUFFER as u64, &[0; 5]);
        let of = |calls: &[fn(&mut Front)]| {
            let from = place(this).expect("a recording");
            calls.iter().for_each(|call| call(front(this)));
            since(this, from)
        };
        assert_eq!(of(&[nothing]), Between::Nothing);
        assert_eq!(of(&[state, state]), Between::State);
        assert_eq!(of(&[state, barrier, state]), Between::Barrier);
        assert_eq!(of(&[groups]), Between::Barrier);
        assert_eq!(of(&[barrier, copy, barrier]), Between::Other);
        assert_eq!(of(&[barrier, dispatch, copy]), Between::Dispatch);
        assert_eq!(of(&[copy, indirect]), Between::Dispatch);
        assert_eq!(of(&[|f| f.hand_over()]), Between::HandedOver);
        // (Handed over with nothing since: still nothing between.)
        assert_eq!(of(&[|f| f.hand_over()]), Between::Nothing);
        let from = place(this).expect("a recording");
        front(this).closed = true;
        assert_eq!(place(this), None);
        assert_eq!(since(this, from), Between::HandedOver);
        if let Some(queue) = lockfree() {
            while queue.pop().is_some() {}
        }
    }

    /// With the sums by what ran on (`CAIPI_CARD_TIMES`), the title's render
    /// phase goes into the words ahead of the first call under it, once
    /// while it stays and again where it changes; both translations take it.
    /// With them off nothing more is written.
    #[test]
    fn the_titles_render_phase_is_written_down_and_taken_where_translated() {
        const PHASE: &str = "phase 22: cascade shadows";
        let head = |words: &[u64], at: usize| words[at] & 0xffff;
        let mut list = recording_list();
        list.thin.scopes = true;
        let before = crate::cardzones::title_records(Some(PHASE));
        list.thin.put(Plain::TOPOLOGY as u64, &[4]);
        list.thin.put(Plain::TOPOLOGY as u64, &[5]);
        crate::cardzones::title_records(None);
        list.thin.put(Plain::TOPOLOGY as u64, &[6]);
        let words = std::mem::take(&mut list.thin.words);
        assert_eq!(words.len(), 3 + 2 + 2 + 3 + 2);
        assert_eq!(words[0..3], [SCOPE | 2 << 16, PHASE.as_ptr() as u64, PHASE.len() as u64]);
        assert_eq!((head(&words, 3), head(&words, 5)), (Plain::TOPOLOGY as u64, Plain::TOPOLOGY as u64));
        assert_eq!(words[7..10], [SCOPE | 2 << 16, 0, 0]);
        assert_eq!(head(&words, 10), Plain::TOPOLOGY as u64);
        // Taken where translated (only the phase's words: the calls would go
        // to a list with no host side), by either translation.
        for hoisted in [false, true] {
            crate::cardzones::title_records(None);
            let (calls, _) = if hoisted {
                translate_hoisted(std::ptr::null(), &words[0..3], &AtomicBool::new(false))
            } else {
                translate(std::ptr::null(), &words[0..3], &AtomicBool::new(false))
            };
            assert_eq!(calls, 1);
            assert_eq!(crate::cardzones::title_records(None), Some(PHASE), "hoisted {hoisted}");
            translate(std::ptr::null(), &words[7..10], &AtomicBool::new(false));
            assert_eq!(crate::cardzones::title_records(None), None);
        }
        // Off: the words are as before.
        let mut off = recording_list();
        off.thin.scopes = false;
        crate::cardzones::title_records(Some(PHASE));
        off.thin.put(Plain::TOPOLOGY as u64, &[4]);
        assert_eq!((off.thin.words.len(), head(&off.thin.words, 0)), (2, Plain::TOPOLOGY as u64));
        crate::cardzones::title_records(before);
    }
}

#[cfg(test)]
mod hoist_tests {
    use super::*;

    /// A list of ours as a recording is made on, with no host list: made as
    /// a title list written down (`back_list_boxed` would ask for a device),
    /// then given the table of the others.
    fn back() -> Box<List> {
        let mut list = super::super::boxed(0, std::ptr::null(), super::super::Made::Front);
        list.object = crate::object::Object::new(&super::super::LIST_FUNCTIONS);
        assert!(!is_front(std::ptr::from_ref::<List>(&list).cast()));
        list
    }

    /// The calls [`hoisted_call`] makes itself with the state's lock kept:
    /// those that only set or use the draw state, and no other.
    #[test]
    fn only_state_calls_are_made_with_the_lock_kept() {
        let state = [
            Plain::TOPOLOGY as u64,
            Plain::STENCIL_REF as u64,
            Plain::DEPTH_BOUNDS as u64,
            Plain::QUAD_MASK as u64,
            Plain::SHADING_RATE as u64,
            Plain::COMPUTE_CONSTANT as u64,
            Plain::GRAPHICS_CONSTANT as u64,
            Plain::COMPUTE_VIEW as u64,
            Plain::GRAPHICS_VIEW as u64,
            Plain::SET_PIPELINE as u64,
            Plain::DRAW as u64,
            Plain::DRAW_INDEXED as u64,
            Plain::DISPATCH as u64,
            Plain::DISPATCH_X as u64,
            Plain::DISPATCH_MESH as u64,
            Plain::DISPATCH_MESH_X as u64,
            VIEWPORTS,
            SCISSORS,
            BLEND_FACTOR,
            HEAPS,
            COMPUTE_CONSTANTS,
            GRAPHICS_CONSTANTS,
            TABLE,
            ROOT_VIEW,
            INDEX_BUFFER,
            VERTEX_BUFFERS,
            TARGETS,
        ];
        // A list of ours with no host list: a state call makes nothing, and
        // takes no lock.
        let back = back();
        let list: This = std::ptr::from_ref::<List>(&back).cast();
        let words = [0u64; 64];
        for op in 0..after(24) {
            let mut kept = None;
            assert_eq!(hoisted_call(op, list, &words, &mut kept), state.contains(&op), "op {op}");
            assert!(kept.is_none());
        }
        for op in [RESET, CLOSE, UPLOAD, BARRIER, BARRIER_GROUPS, CLEAR_RTV, CLEAR_DSV, COPY_TEXTURE] {
            assert!(!state.contains(&op));
        }
        assert!(!state.contains(&(Plain::EXECUTE_INDIRECT as u64)));
        assert!(!state.contains(&(Plain::COPY_BUFFER as u64)));
        assert!(!state.contains(&(Plain::WRITE32 as u64)));
        assert!(!state.contains(&(Plain::WAIT_VALUE as u64)));
    }

    /// A stream of state calls, an upload block, calls that are not state
    /// calls and a close, written down on a title list (holds off).
    fn written_down() -> Vec<u64> {
        let mut list = super::super::boxed(0, std::ptr::null(), super::super::Made::Front);
        let this: This = std::ptr::from_ref::<List>(&list).cast();
        list.thin.begin(0, std::ptr::null());
        list.thin.pins = false;
        // (Without the reset: a list of ours with no host list is not reset.)
        list.thin.words.clear();
        let viewport = D3D12_VIEWPORT { Width: 64.0, Height: 32.0, MaxDepth: 1.0, ..Default::default() };
        let values = [1u32, 2, 3];
        super::topology(this, 4);
        let _ = allocate_upload(this, 64, 16);
        super::draw(this, 3, 1, 0, 0);
        super::viewports(this, 1, &viewport);
        super::compute_constants(this, 0, 3, values.as_ptr(), 1);
        super::barrier_groups(this, 0, std::ptr::null());
        super::graphics_table(this, 2, 0);
        super::draw_indexed(this, 6, 1, 0, -2, 0);
        super::dispatch_x(this, 8, 1, 1, 1 << 5);
        let _ = allocate_upload(this, 32, 16);
        super::end_query(this, std::ptr::null(), 0, 0);
        super::dispatch(this, 1, 1, 1);
        list.thin.put(CLOSE, &[]);
        std::mem::take(&mut list.thin.words)
    }

    /// The hoisted translation makes as many calls as [`translate`], ends
    /// at the same close, keeps the same upload blocks, passes over the
    /// same calls when let go of, and keeps no lock once it returns.
    #[test]
    fn a_hoisted_translation_counts_closes_and_keeps_as_before() {
        for abandoned in [false, true] {
            let (a, b) = (back(), back());
            let (this_a, this_b): (This, This) =
                (std::ptr::from_ref::<List>(&a).cast(), std::ptr::from_ref::<List>(&b).cast());
            let gone = AtomicBool::new(abandoned);
            let before = translate(this_a, &written_down(), &gone);
            let hoisted = translate_hoisted(this_b, &written_down(), &gone);
            assert_eq!(before, hoisted, "abandoned {abandoned}");
            assert_eq!(before, (13, true));
            let kept = |l: &List| l.uploads.lock().unwrap().iter().map(Vec::len).collect::<Vec<_>>();
            assert_eq!(kept(&a), kept(&b));
            assert_eq!(kept(&b).len(), 2);
            assert!(b.state.try_lock().is_ok(), "the state's lock is let go");
        }
    }
}

#[cfg(test)]
mod indirect_run_tests {
    use super::*;

    /// A written-down ExecuteIndirect.
    fn ei(stream: &mut Vec<u64>, signature: This, max: u64, buffer: u64, offset: u64, count: u64) {
        stream.push(Plain::EXECUTE_INDIRECT as u64 | 6 << 16);
        stream.extend_from_slice(&[signature as u64, max, buffer, offset, count, 0]);
    }

    #[test]
    fn back_to_back_contiguous_calls_make_a_run() {
        let mesh = crate::signature::for_tests(12, 10);
        let dispatch = crate::signature::for_tests(12, 2);
        let mut s = Vec::new();
        ei(&mut s, mesh, 1, 0x100, 0, 0);
        ei(&mut s, mesh, 1, 0x100, 12, 0);
        ei(&mut s, mesh, 2, 0x100, 24, 0);
        // (Not contiguous: a run of its own.)
        ei(&mut s, mesh, 1, 0x100, 120, 0);
        ei(&mut s, mesh, 1, 0x100, 132, 0);
        // (Something between.)
        s.push(Plain::GRAPHICS_CONSTANT as u64 | 3 << 16);
        s.extend_from_slice(&[0, 7, 0]);
        ei(&mut s, mesh, 1, 0x100, 144, 0);
        // (Another buffer.)
        ei(&mut s, mesh, 1, 0x200, 156, 0);
        // (Counted, and dispatches: never.)
        ei(&mut s, mesh, 1, 0x100, 0, 0x300);
        ei(&mut s, mesh, 1, 0x100, 12, 0);
        ei(&mut s, dispatch, 1, 0x100, 0, 0);
        ei(&mut s, dispatch, 1, 0x100, 12, 0);
        assert_eq!(run_from(&s, 0), Some((21, 4, 3)));
        assert_eq!(run_from(&s, 7), Some((21, 3, 2)));
        assert_eq!(run_from(&s, 14), None);
        assert_eq!(run_from(&s, 21), Some((35, 2, 2)));
        // (The constant, then one call, then one of another buffer.)
        assert_eq!(run_from(&s, 35), None);
        assert_eq!(run_from(&s, 39), None);
        assert_eq!(run_from(&s, 46), None);
        assert_eq!(run_from(&s, 53), None);
        assert_eq!(run_from(&s, 67), None);
        // (Cut where the slice ends.)
        assert_eq!(run_from(&s[..14], 0), Some((14, 2, 2)));
        assert_eq!(run_from(&s[..13], 0), None);
    }
}

#[cfg(test)]
mod threads_tests {
    use super::threads_for;

    #[test]
    fn auto_is_half_the_processors_and_unset_is_as_before() {
        // (logical processors, unset, auto)
        for (cpus, unset, auto) in [(4, 2, 2), (6, 4, 3), (8, 6, 4), (12, 8, 6), (16, 8, 8), (32, 8, 8), (64, 8, 8)] {
            assert_eq!(threads_for(None, cpus), unset, "{cpus} unset");
            assert_eq!(threads_for(Some("auto"), cpus), auto, "{cpus} auto");
            assert_eq!(threads_for(Some(" AUTO "), cpus), auto);
            assert_eq!(threads_for(Some("bogus"), cpus), unset);
        }
        // 16 logical processors: auto is the default's eight.
        assert_eq!(threads_for(Some("auto"), 16), threads_for(None, 16));
        assert_eq!(threads_for(Some("7"), 16), 7);
        assert_eq!(threads_for(Some("0"), 16), 1);
        assert_eq!(threads_for(Some("100"), 16), 64);
    }
}

#[cfg(test)]
mod cede_tests {
    use super::*;

    #[test]
    fn a_translation_that_gave_way_comes_back_when_its_list_is_needed() {
        let recording = Arc::new(Recording::new(0));
        let waiter = recording.clone();
        // (As `cede` waits, but for up to 5 s: only a wake ends it soon.)
        let thread = std::thread::spawn(move || {
            waiter.ceded.store(1, SeqCst);
            let from = std::time::Instant::now();
            while waiter.ceded.load(SeqCst) == 1 && from.elapsed().as_secs() < 5 {
                ready::wait_on(&waiter.ceded, 1, 5000);
            }
            from.elapsed()
        });
        while recording.ceded.load(SeqCst) == 0 {
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        recording.hasten();
        assert!(thread.join().unwrap().as_millis() < 2000);
        assert_eq!(recording.ceded.load(SeqCst), 0);
        // One not waiting is left as it is.
        recording.hasten();
        assert_eq!(recording.ceded.load(SeqCst), 0);
        // The chunk in hand and those behind it.
        recording.handed.store(6, SeqCst);
        recording.translated.store(1, SeqCst);
        assert_eq!(recording.behind(), 5);
        assert!(recording.behind() > CEDE_BEHIND);
    }
}
