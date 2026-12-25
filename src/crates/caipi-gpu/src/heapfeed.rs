//! The title's graphics heap as one buffer in the card's memory, fed from
//! title memory at the moments the title states a range of it written.
//!
//! Title memory stays what the title reads and writes. The heap's title
//! buffer (the title's resource over its transient pool, frame heaps and
//! pools) gets one buffer in the card's memory, which shaders bind and
//! which is the layer's only copy of it (`crate::shadow`, the fed heap).
//! Its whole range goes up once when it is made ([`fill`]). After that the
//! title-side hooks call [`written`] with each range the title announces:
//! the bytes are taken from title memory into upload memory at once, on the
//! caller's thread, and a copy of them into the card buffer is queued.
//! Ahead of every host submission the copies queued so far go to the copy
//! queue (`crate::host`, `Host::copy_send`), and the submission's queue
//! waits for them (`Host::behind_copies`). Nothing comes back from the card
//! and nothing is compared: the card's own writes live in the card buffer
//! alone, and the ranges the card alone writes (the title's frame heaps 4
//! and 5, [`cards_own`]) are never a copy's destination.
//!
//! The feed knows nothing of the title's structures: the hooks turn the
//! title's calls into byte ranges.
//!
//! The feed's lock protects what the feed holds; upload memory is made with
//! no lock held, since every submission takes the lock, and the range it
//! was made for is worked out again under the lock before it is cut
//! (`Feed`).
//!
//! `CAIPI_FED_MAPPED=1` (off by default): where the host
//! has card memory the CPU maps (`GPUUploadHeapSupported`, Resizable BAR),
//! the card buffer lies in it, mapped for the run, and an announcement's
//! bytes go from title memory straight into it on the announcing thread
//! ([`write_mapped`]): no upload memory, no copy queued, nothing on the
//! copy queue for the fed heap and no submission's queue waiting for it.
//! What today's copies guarantee and what this keeps:
//! - A later announcement of the same bytes lands later (copies: one
//!   number for all, [`SEQ`]). Mapped: the bytes are written 4 KiB at a
//!   time under a lock of that page's ([`STRIPES`]), title memory read
//!   under it, so of two writers of a page the last to write read title
//!   memory last: the card ends with bytes at least as new.
//! - A submission's lists see every announcement queued before it, whole
//!   (copies: [`take_all`] and [`writers_done`]). Mapped: a writer counts
//!   itself in a generation before it writes, and each host submission
//!   moves the generation on and waits for the writers of the old one
//!   ([`settle_mapped`]) before its lists are sent; the CPU's
//!   write-combined stores are drained (a store fence) before a writer
//!   counts itself out.
//! - Widened: bytes reach the card at the announcement, not at the next
//!   host submission's copies. Work already sent and still running (or
//!   still queued on the card) can read them from then on; with the
//!   copies it could only once the copy queue ran them, which it does as
//!   soon as that next submission sends them, unordered with that work
//!   too, except that a copy batch behind the pieces' tile mappings
//!   (`CAIPI_PIECES_ON_GRAPHICS=0`) waited for every list the graphics queue
//!   had first. As on the console, where the GPU reads the CPU's write-backs
//!   in place, the title keeps work still to run from depending on bytes it
//!   rewrites; a range the card is reading as it is rewritten can be read
//!   half old, half new, as a copy landing under it could.
//!
//! Without such memory, or with the switch off, the copies stay.
//!
//! Diagnostics builds, `CAIPI_HEAP_CHECK=1`: the feed keeps a model in
//! the PC's memory of every byte it queued, the first fill's included, and
//! at each flip ([`flipped`]) compares title memory with it over the heap's
//! range but the transient pool ([`transient_pool`]), whose pages of
//! contexts still recording differ rightly. A difference is a CPU write no
//! announcement carried; one in the card's own ranges is a CPU write where
//! the design has the CPU write nothing. And at each list's submission
//! ([`Reads`]) it compares title memory with the model over the ranges of
//! the heap the list's binds read, the transient pool's included: a
//! difference there is bytes a list is sent to read that had not gone up
//! as they are, announced after the list or written after their
//! announcement.
//!
//! Such a difference is one of three things, which the submission alone
//! cannot tell apart: bytes the title wrote for the list's frame and
//! announced only after the submission (the card is stale for the list);
//! bytes inside a wide view that no shader of the list reads; bytes the
//! title already wrote for a later frame, or a list submitted late (a part
//! a queue held behind a wait). So each differing range is said with the
//! list's host queue, whether it is a released part, how many frame-heap
//! flips lie between the recording of its binds and its submission, the
//! program whose bind asked and the runs of differing bytes in it (where in
//! a view they lie); and it is followed ([`Follow`]) to the announcements
//! that cover its runs afterwards: which announcement, before the list's
//! flight landed or by which flip, and whether it carried the bytes the
//! list was sent beside, or never within [`FOLLOW_FLIPS`] flips.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::{CopyClass, CopyUp};
use crate::shadow::Shadow;
use crate::staging::{Made, Piece, Staging, Want};

/// What the title's announcement was (for the counts only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A cache write-back of cached heap memory.
    WriteBack,
    /// The frame heaps' flip: what was allocated after the write-back job.
    Flip,
    /// A transient page released.
    TransientRelease,
    /// A kept transient page at a kick, up to its cursor.
    TransientKick,
    /// A transient page its context retired and still holds, at the enqueue
    /// of lists that read it.
    TransientRetired,
    /// The material constants pool.
    Material,
    /// The record pool.
    RecordPool,
    /// The instance lists a view's finish job fills (frame heap 5).
    InstanceLists,
    /// A write of the layer's own into title memory ([`layer_wrote`]).
    Layer,
}

#[cfg(feature = "diagnostics")]
impl Event {
    /// The announcement in words, for the check's lines.
    fn words(self) -> &'static str {
        match self {
            Event::WriteBack => "a cache write-back",
            Event::Flip => "the frame heaps' flip",
            Event::TransientRelease => "a transient release",
            Event::TransientKick => "a transient kick",
            Event::TransientRetired => "a retired transient page at an enqueue",
            Event::Material => "the material constants",
            Event::RecordPool => "the record pool",
            Event::InstanceLists => "a view's instance lists",
            Event::Layer => "a write of ours",
        }
    }
}

/// How many [`Event`]s there are.
const EVENTS: usize = 9;

/// Whether the title-side hooks are all in ([`hooked`]).
static HOOKED: AtomicBool = AtomicBool::new(false);

/// Whether the heap is not fed: said once, at the first ask for its title
/// buffer that finds it cannot be ([`feeding`], [`refused`]).
static NOT_FED: AtomicBool = AtomicBool::new(false);

/// The title-side hooks are all in: announcements will come. Without this
/// the heap is not fed.
pub fn hooked() {
    HOOKED.store(true, Ordering::Relaxed);
}

/// Whether the heap is fed here (or is to be, once its title buffer is
/// asked for): otherwise a hook has nothing to tell.
pub fn on() -> bool {
    HOOKED.load(Ordering::Relaxed) && !NOT_FED.load(Ordering::Acquire)
}

/// A title buffer `[start, start + len)` of the graphics heap is asked for
/// a copy (`crate::shadow`): whether the heap is fed. Says once why not.
pub(crate) fn feeding(start: u64, len: u64) -> bool {
    if NOT_FED.load(Ordering::Acquire) {
        return false;
    }
    if made() {
        return true;
    }
    if !HOOKED.load(Ordering::Relaxed) {
        refused(
            start,
            len,
            "the heap events' hooks, the title's statements that a range of the heap is written, are not all in \
             for this build (`apps/caipi` `heap_events`)",
        );
        return false;
    }
    if !crate::titleviews::shown(start as usize, len as usize) {
        refused(start, len, "the runtime's views do not show all of its memory");
        return false;
    }
    true
}

/// The heap is not fed from now on, for `why`: each title buffer in it has
/// a host copy of its own, as other title memory (said once).
pub(crate) fn refused(start: u64, len: u64, why: &str) {
    if !NOT_FED.swap(true, Ordering::AcqRel) {
        tracing::warn!("the title's graphics heap {start:#x}+{len:#x} is not fed, its buffers have host copies of their own: {why}");
    }
}

/// Whether the card buffer is made ([`fill`]).
pub(crate) fn made() -> bool {
    RANGE[1].load(Ordering::Acquire) != 0
}

/// A title buffer `[start, start + len)` of the graphics heap that the fed
/// heap does not hold has a host copy of its own beside it (said once: the
/// heap has one title buffer over all of it, and that is what is fed).
pub(crate) fn beside(start: u64, len: u64) {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::warn!(
            "the title's graphics heap: a title buffer {start:#x}+{len:#x} outside the fed heap's range has a host copy of its own (said once)"
        )
    });
}

/// A named part of the heap's title memory, `[from, to)`, for the check's
/// report ([`regions`]).
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub name: &'static str,
    pub from: usize,
    pub to: usize,
}

/// A copy queued: `len` bytes from `offset` of upload buffer `buffer` (cut
/// from arena `arena`, `crate::staging::Piece`), to offset `at` of the card
/// buffer.
pub(crate) struct Queued {
    /// Its place among all copies queued, whichever shard queued it
    /// ([`SEQ`]): copies go to the card in this order.
    pub(crate) seq: u64,
    pub(crate) buffer: ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) arena: Option<usize>,
    pub(crate) at: u64,
    pub(crate) len: u64,
}

/// The card buffer and what it is of.
struct Heap {
    /// Title memory `[start, end)`: the heap's title buffer.
    start: usize,
    end: usize,
    /// Its copy, the fed heap (`Shadow::fed`), which holds the card buffer.
    shadow: Arc<Shadow>,
}

/// What the feed holds, under one lock: an announcement takes its bytes and
/// queues its copy under it, so the copies are queued in the order the
/// bytes were taken, whatever threads announce.
///
/// The lock protects what the feed holds; the host's calls that make memory
/// (upload memory, `crate::staging`) are made with no lock held, since every
/// submission takes this lock ([`send`]). Where a range needs upload memory
/// not yet made, the announcement lets the lock go, has it made, takes the
/// lock again and goes on from that range ([`written`], [`fill`]).
struct Feed {
    heap: Option<Heap>,
    queued: Vec<Queued>,
    staging: Staging,
    /// The ranges the card alone writes, `[from, to)`, sorted and apart
    /// ([`cards_own`]).
    cards_own: Vec<(usize, usize)>,
    /// The heap's named parts ([`regions`]), for the check's report.
    #[cfg(feature = "diagnostics")]
    regions: Vec<Region>,
    /// With the check ([`check_on`]): the heap's bytes as the feed queued
    /// them, from the heap's start.
    #[cfg(feature = "diagnostics")]
    model: Option<Vec<u8>>,
    /// With the check: the differing ranges of lists' reads being followed
    /// to the announcements that cover them.
    #[cfg(feature = "diagnostics")]
    follow: Follow,
}

static FEED: Mutex<Feed> = Mutex::new(Feed {
    heap: None,
    queued: Vec::new(),
    staging: Staging::new("upload memory of the fed graphics heap", uploads_made),
    cards_own: Vec::new(),
    #[cfg(feature = "diagnostics")]
    regions: Vec::new(),
    #[cfg(feature = "diagnostics")]
    model: None,
    #[cfg(feature = "diagnostics")]
    follow: Follow::new(),
});

/// The transient pool's title range `[from, to)` ([`transient_pool`]).
static TRANSIENT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The title's transient pool is `[range.0, range.1)` of title memory: the
/// check leaves it out ([`flipped`]).
pub fn transient_pool(range: (usize, usize)) {
    TRANSIENT[0].store(range.0 as u64, Ordering::Relaxed);
    TRANSIENT[1].store(range.1 as u64, Ordering::Relaxed);
}

/// `CAIPI_HEAP_CHECK=1` (diagnostics builds): the check of what went up
/// against title memory, at each flip and at each list's submission.
#[cfg(feature = "diagnostics")]
pub(crate) fn check_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CAIPI_HEAP_CHECK").is_some_and(|v| v == "1"))
}

fn feed() -> std::sync::MutexGuard<'static, Feed> {
    FEED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Releases idle upload arenas of the feed and of its shards ([`shards`]).
pub(crate) fn trim_uploads(finished: u64, now: u64) {
    let mut released = match FEED.try_lock() {
        Ok(mut feed) => feed.staging.trim(finished, now).len(),
        Err(_) => return,
    };
    for shard in shards() {
        if let Ok(mut shard) = shard.try_lock() {
            released += shard.staging.trim(finished, now).len();
        }
    }
    if released != 0 {
        tracing::debug!(arenas = released, "fed graphics heap: released idle upload arenas");
    }
}

/// The heap's title range `[start, end)` once its card buffer is made (0, 0
/// before): asked with no lock. Set once, under the feed's lock.
static RANGE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether copies are queued (asked at every submission).
static QUEUED: AtomicBool = AtomicBool::new(false);

/// Since the last frame line: per [`Event`], copies queued and their bytes;
/// then ranges refused (in the card's own memory) and their bytes; ranges
/// dropped before the card buffer was made and their bytes; reads of title
/// memory that faulted and went through the kernel; microseconds the
/// feed's lock was held by announcements.
static COUNTS: [AtomicU64; 2 * EVENTS + 6] = [const { AtomicU64::new(0) }; 2 * EVENTS + 6];
const REFUSED: usize = 2 * EVENTS;
const DROPPED: usize = 2 * EVENTS + 2;
const FAULTED: usize = 2 * EVENTS + 4;
const HELD_US: usize = 2 * EVENTS + 5;

fn count(at: usize, n: u64) {
    COUNTS[at].fetch_add(n, Ordering::Relaxed);
}

/// Upload buffers made for the feed since the start: arenas, buffers of
/// their own; and their bytes.
static MADE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// [`Staging`]'s note of an upload buffer made.
fn uploads_made(arena: bool, bytes: u64) {
    let i = usize::from(!arena);
    MADE[i].fetch_add(1, Ordering::Relaxed);
    MADE[2 + i].fetch_add(bytes, Ordering::Relaxed);
}

/// Copies `len` bytes of title memory at `src` into `dst` (upload memory
/// of ours). The source lies in the heap's range, which the runtime's views
/// showed whole when the card buffer was made and which stays reserved for
/// the run, so it is read where it is; a fault all the same goes to the
/// kernel's read, and a range the kernel cannot read either is zeros.
fn take(src: usize, dst: *mut u8, len: usize) {
    if crate::safecopy::copy_known(src as *const u8, dst, len) {
        return;
    }
    count(FAULTED, 1);
    // SAFETY: `dst` is mapped upload memory of `len` bytes, a piece cut
    // for this range alone, written only by this thread.
    let into = unsafe { std::slice::from_raw_parts_mut(dst, len) };
    if !crate::host::read_title(src as *const u8, into) {
        into.fill(0);
        LOST.store(true, Ordering::Relaxed);
    }
}

/// An announced range did not go up as it was ([`take`], [`no_upload_memory`]).
static LOST: AtomicBool = AtomicBool::new(false);

/// Whether any announced range did not go up as it was, since the start: an
/// announcement can then not be taken for its bytes being on the card, and
/// who leaves out a second one of the same bytes makes it again.
pub fn lost() -> bool {
    LOST.load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// CAIPI_FED_MAPPED: the card buffer in card memory the CPU maps, written by
// the announcing thread (see the module's docs for what is kept of the
// copies' order).
// ---------------------------------------------------------------------------

/// The card buffer's first byte as the CPU maps it (`Shadow::fed_mapped`),
/// where it lies in card memory the CPU maps; 0: fed by copies. Set once in
/// [`fill`], under the feed's lock and before [`RANGE`] is published.
static MAPPED: AtomicUsize = AtomicUsize::new(0);

/// [`MAPPED`].
fn mapped() -> usize {
    MAPPED.load(Ordering::Acquire)
}

/// Bytes of title memory a lock of [`STRIPES`] covers: a page.
const STRIPE_BITS: u32 = 12;
/// The locks pages are written under ([`write_mapped`]), page by page
/// hashed across 4096 stripes (reduces 43.5x collisions over the 174 MiB heap).
const STRIPES: usize = 4096;

/// A lock of [`STRIPE_LOCKS`], on a cache line of its own (neighbouring
/// pages are often written at once by different threads).
#[repr(align(64))]
struct Stripe(Mutex<()>);

static STRIPE_LOCKS: [Stripe; STRIPES] = [const { Stripe(Mutex::new(())) }; STRIPES];

/// The generation a mapped writer counts itself in: moved on by every host
/// submission ([`settle_mapped`]).
static MAPPED_GENERATION: AtomicUsize = AtomicUsize::new(0);

/// Mapped writers still writing, by the parity of their generation, per
/// writer slot (a shard's index; a cache line each, as [`SHARD_WRITING`]).
#[repr(align(128))]
struct MappedWriting([AtomicUsize; 2]);

static MAPPED_WRITING: [MappedWriting; MAX_SHARDS] = [const { MappedWriting([const { AtomicUsize::new(0) }; 2]) }; MAX_SHARDS];

/// Drains the CPU's write-combined stores: what was written into the mapped
/// card buffer before is in the card's memory before anything this thread
/// stores after (a lock's release, a writer's count).
fn store_fence() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: a plain store fence; SSE is in every x86-64 processor.
    unsafe {
        std::arch::x86_64::_mm_sfence()
    };
    #[cfg(not(target_arch = "x86_64"))]
    std::sync::atomic::fence(Ordering::SeqCst);
}

/// Title bytes `[from, to)` of the heap that starts at title address
/// `start` into the mapped card buffer at `base`, now, by `read` (title
/// memory into the card buffer: [`take`], or the check's model), page by
/// page under each page's lock ([`STRIPE_LOCKS`]) with the stores drained
/// before the lock is let go: of two writers of a page, the one that takes
/// its lock last reads title memory last and its bytes stay. Counted for the
/// whole time in the generation it began in, in slot `slot`, so that a host
/// submission that began after it waits for it ([`settle_mapped`]): the
/// generation is read again once counted, and if a submission moved it on
/// in between the count is taken back and made in the new one (counted in
/// one that had ended, the writer would be waited for by no submission
/// until the one after next).
fn write_mapped(base: usize, start: usize, from: usize, to: usize, slot: usize, mut read: impl FnMut(usize, *mut u8, usize)) {
    let slot = &MAPPED_WRITING[slot % MAX_SHARDS].0;
    let park = settle_park();
    let writing = loop {
        let generation = MAPPED_GENERATION.load(Ordering::SeqCst);
        let writing = &slot[generation & 1];
        writing.fetch_add(1, Ordering::SeqCst);
        if MAPPED_GENERATION.load(Ordering::SeqCst) == generation {
            break writing;
        }
        if park {
            MAPPED_WAITERS.finish(writing, crate::fence::wake_address);
        } else {
            writing.fetch_sub(1, Ordering::Release);
        }
    };
    if crate::perf_flags::fed_lockless() {
        read(from, (base + (from - start)) as *mut u8, to - from);
        store_fence();
    } else {
        let mut at = from;
        while at < to {
            let page = at >> STRIPE_BITS;
            let end = ((page + 1) << STRIPE_BITS).min(to);
            let stripe = ((page as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 52) as usize;
            let _turn = STRIPE_LOCKS[stripe].0.lock().unwrap_or_else(|e| e.into_inner());
            read(at, (base + (at - start)) as *mut u8, end - at);
            store_fence();
            at = end;
        }
    }
    if park {
        MAPPED_WAITERS.finish(writing, crate::fence::wake_address);
    } else {
        writing.fetch_sub(1, Ordering::Release);
    }
}

/// `CAIPI_FEED_SETTLE_PARK=1` (or `on`; off unless set): a host submission
/// that finds a mapped writer still writing ([`settle_writers`]) sleeps on
/// its count after 64 spins and 32 yields, and the writer wakes it
/// ([`MAPPED_WAITERS`]), as a submission waiting for writers of upload
/// memory does ([`writers_done`]). Unset: it yields until the writer is
/// done, as before. A writer is taken off its processor in the middle of
/// its page now and then when the processor is full (a small one, with the
/// title's threads all ready), and a submission that yields until it runs
/// again keeps a processor busy that the writer could have had. Read once.
fn settle_park() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("CAIPI_FEED_SETTLE_PARK").is_ok_and(|v| matches!(v.trim(), "1" | "on"));
        if on {
            tracing::info!("the fed graphics heap: a submission sleeps while a mapped writer finishes (CAIPI_FEED_SETTLE_PARK)");
        }
        on
    })
}

/// Submissions asleep in [`settle_writers`] ([`settle_park`]).
static MAPPED_WAITERS: WriterWaiters = WriterWaiters(std::sync::atomic::AtomicUsize::new(0));

/// Ahead of every host submission's lists (`Host::submit`), with the card
/// buffer mapped: the generation moves on, and this waits until every
/// writer counted in the one before has written its bytes ([`write_mapped`],
/// a page's memcpy each, a microsecond or so), so that the submission's
/// lists see every announcement begun before it whole, as the copies
/// [`take_all`] takes for a submission are whole ([`writers_done`]). A writer
/// counted as the submission moved the generation on finds it moved and
/// counts itself again in the new one ([`write_mapped`]): it began with the
/// submission, and the next one waits for it. Nothing without the mapping.
pub(crate) fn settle_mapped() {
    if mapped() != 0 {
        settle_writers();
    }
}

/// [`settle_mapped`]'s move of the generation and wait.
fn settle_writers() {
    let generation = MAPPED_GENERATION.fetch_add(1, Ordering::SeqCst) & 1;
    let park = settle_park();
    let mut spins = 0u32;
    while let Some(writing) = MAPPED_WRITING.iter().map(|w| &w.0[generation]).find(|w| w.load(Ordering::SeqCst) != 0) {
        spins += 1;
        if spins < 64 {
            std::hint::spin_loop();
        } else if !park || spins < 96 {
            std::thread::yield_now();
        } else {
            MAPPED_WAITERS.wait(writing);
        }
    }
}

impl Feed {
    /// Title bytes `[from, to)` of the heap into upload memory, and their
    /// copy queued, in this one section of the feed's lock. `made`: upload
    /// memory made for this range's [`Want`] with the lock let go, taken
    /// first; what of it is not used stays there for the caller to drop
    /// with the lock let go. `Err`: the range needs upload memory not yet
    /// made, and nothing was taken or queued.
    ///
    /// `defer`: where given, the bytes are not taken here but left for the
    /// caller to take with the lock let go ([`Pending::take`]), one writer
    /// counted in the queue's generation until then ([`WRITING`]); the
    /// submission that takes the copy waits for it ([`writers_done`]).
    fn queue(
        &mut self,
        start: usize,
        from: usize,
        to: usize,
        made: &mut Option<Made>,
        defer: Option<&mut Vec<Pending>>,
    ) -> Result<(), Want> {
        // The card buffer in card memory the CPU maps: written straight in,
        // nothing queued, no upload memory (`CAIPI_FED_MAPPED`).
        let base = mapped();
        if base != 0 {
            // With the check: taken into the model, and from there into the
            // card buffer (write-combined: not read back).
            #[cfg(feature = "diagnostics")]
            if let Some(model) = &mut self.model {
                let beside = &mut model[from - start..to - start];
                take(from, beside.as_mut_ptr(), to - from);
                let beside = beside.as_ptr();
                write_mapped(base, start, from, to, 0, |at, into, n| {
                    // SAFETY: `into` is the mapped card buffer's range for
                    // `[at, at + n)`, apart from the model, which holds it.
                    unsafe { std::ptr::copy_nonoverlapping(beside.add(at - from), into, n) }
                });
                return Ok(());
            }
            write_mapped(base, start, from, to, 0, take);
            return Ok(());
        }
        let len = (to - from) as u64;
        let Piece { buffer, offset, data, arena } = self.staging.cut_from(len, made)?;
        // With the check: taken into the model, and from there into the
        // upload memory (write-combined: not read back).
        #[cfg(feature = "diagnostics")]
        if let Some(model) = &mut self.model {
            let beside = &mut model[from - start..to - start];
            take(from, beside.as_mut_ptr(), to - from);
            // SAFETY: `data` is mapped upload memory of `to - from` bytes,
            // apart from the model.
            unsafe { std::ptr::copy_nonoverlapping(beside.as_ptr(), data, to - from) };
            self.queued.push(Queued { seq: next_seq(), buffer, offset, arena, at: (from - start) as u64, len });
            QUEUED.store(true, Ordering::Release);
            return Ok(());
        }
        match defer {
            Some(pending) if outside_lock() => {
                let generation = GENERATION.load(Ordering::Relaxed) & 1;
                WRITING[generation].fetch_add(1, Ordering::AcqRel);
                pending.push(Pending { src: from, dst: data, len: to - from, writer: &WRITING[generation] });
            }
            _ => take(from, data, to - from),
        }
        self.queued.push(Queued { seq: next_seq(), buffer, offset, arena, at: (from - start) as u64, len });
        QUEUED.store(true, Ordering::Release);
        Ok(())
    }
}

/// The order of every copy queued, across the feed and its shards.
static SEQ: AtomicU64 = AtomicU64::new(0);

fn next_seq() -> u64 {
    SEQ.fetch_add(1, Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// Shards. Each title thread announces through one shard of its own choosing
// (round robin at its first announcement): a lock, upload memory and a queue
// of its own, so ~14 title job threads announcing thousands of ranges a
// frame do not all take one lock (xperf, caipi 1.3.1 on an 18-core Xeon:
// 23,000-33,000 stacks a second waiting in `written`'s lock, half of the
// time inside `written` spent spinning in it). Copies carry a number from
// one counter ([`SEQ`]); a submission takes every shard's queue with all
// shards held and sends the copies in that number's order, so a later copy
// of the same bytes still lands later. The heap's range and the card's own
// ranges are read without the feed's lock ([`RANGE`], [`CARDS_OWN`]).
// `CAIPI_FEED_SHARDS` (default 8; 0 or 1: the one lock, as 1.3.1).
// ---------------------------------------------------------------------------

struct Shard {
    staging: Staging,
    queued: Vec<Queued>,
    /// [`COUNTS`] of this shard's announcements, counted under its lock
    /// (one shared array took two contended atomic adds a range) and taken
    /// into the frame line ([`line`]).
    counts: [u64; 2 * EVENTS + 6],
}

/// Writers of a shard still taking bytes, by the parity of their generation
/// ([`WRITING`] per shard, a cache line each: one shared pair took two
/// contended atomic operations a range from every title thread).
#[repr(align(128))]
struct ShardWriting([std::sync::atomic::AtomicUsize; 2]);

static SHARD_WRITING: [ShardWriting; MAX_SHARDS] =
    [const { ShardWriting([const { std::sync::atomic::AtomicUsize::new(0) }; 2]) }; MAX_SHARDS];
const MAX_SHARDS: usize = 32;

/// Whether [`CARDS_OWN`] holds any range: when not (the usual case), an
/// announcement does not take its lock (a read lock and an `Arc` clone a
/// range, four contended atomic operations, xperf 12/07).
static CARDS_OWN_ANY: AtomicBool = AtomicBool::new(false);

fn shards() -> &'static [Mutex<Shard>] {
    static SHARDS: OnceLock<Box<[Mutex<Shard>]>> = OnceLock::new();
    SHARDS.get_or_init(|| {
        let logical = std::thread::available_parallelism().map_or(16, |n| n.get());
        let n = shards_asked(std::env::var("CAIPI_FEED_SHARDS").ok().as_deref(), logical);
        let n = if n < 2 || !outside_lock() { 0 } else { n };
        tracing::info!(shards = n, "the fed graphics heap: announcements through shards of their own (CAIPI_FEED_SHARDS; 0: one lock)");
        (0..n)
            .map(|_| {
                Mutex::new(Shard {
                    staging: Staging::new("upload memory of the fed graphics heap", uploads_made),
                    queued: Vec::new(),
                    counts: [0; 2 * EVENTS + 6],
                })
            })
            .collect()
    })
}

/// The shards for `CAIPI_FEED_SHARDS`'s `value` on `logical` processors: a
/// number, that many (at most [`MAX_SHARDS`]); `auto`, half the logical
/// processors, 8 to [`MAX_SHARDS`] (8 up to 16 logical processors, as
/// unset; 24 on 48): where the title's threads all run at once, as on a
/// processor of many cores, fewer of them meet at a shard's lock and at its
/// writers' count (a slot of [`MAPPED_WRITING`] each, with
/// `CAIPI_FED_MAPPED`). Unset or anything else: 8.
fn shards_asked(value: Option<&str>, logical: usize) -> usize {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("auto") => (logical / 2).clamp(8, MAX_SHARDS),
        Some(v) => v.parse::<usize>().map_or(8, |n| n.min(MAX_SHARDS)),
        None => 8,
    }
}

/// This thread's shard, and its index.
fn my_shard(shards: &'static [Mutex<Shard>]) -> (usize, &'static Mutex<Shard>) {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    thread_local! {
        static MINE: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    }
    let i = MINE.with(|m| {
        if m.get() == usize::MAX {
            m.set(NEXT.fetch_add(1, Ordering::Relaxed));
        }
        m.get()
    });
    let i = i % shards.len();
    (i, &shards[i])
}

/// The card's own ranges as last told ([`cards_own`]), read without the feed's lock.
static CARDS_OWN: std::sync::RwLock<Option<Arc<Vec<(usize, usize)>>>> = std::sync::RwLock::new(None);

/// Moved each time [`CARDS_OWN`] changes (after it is written): an
/// announcement keeps the ranges per thread ([`cards_own_mine`]) and reads
/// only this, written once a change, where the read lock and the `Arc`
/// clone and drop were contended atomic operations at every announcement
/// (a fifth of a core at a heavy spot, xperf 12/07 caipi-r4-720p).
static CARDS_OWN_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `f` given [`CARDS_OWN`] as this thread last took it, refreshed when
/// [`CARDS_OWN_GEN`] has moved (not cloned: its count is shared too).
fn cards_own_mine<R>(f: impl FnOnce(Option<&[(usize, usize)]>) -> R) -> R {
    thread_local! {
        static MINE: std::cell::RefCell<(u64, Option<Arc<Vec<(usize, usize)>>>)> = const { std::cell::RefCell::new((0, None)) };
    }
    let generation = CARDS_OWN_GEN.load(Ordering::Acquire);
    MINE.with(|m| {
        let mut m = m.borrow_mut();
        if m.0 != generation {
            // Taken after the generation was read: no older than it (a newer
            // one is taken again at the next announcement).
            m.1 = CARDS_OWN.read().unwrap_or_else(|e| e.into_inner()).clone();
            m.0 = generation;
        }
        f(m.1.as_deref().map(Vec::as_slice))
    })
}

/// [`written`] through this thread's shard, the heap made: false when the
/// shards are off (the caller goes the feed's way).
fn written_sharded(address: usize, end: usize, len: usize, event: Event) -> bool {
    let shards = shards();
    if shards.is_empty() {
        return false;
    }
    #[cfg(feature = "diagnostics")]
    if check_on() {
        return false;
    }
    let (start, stop) = (RANGE[0].load(Ordering::Acquire) as usize, RANGE[1].load(Ordering::Acquire) as usize);
    if stop == 0 {
        return false;
    }
    let (from, to) = (address.max(start), end.min(stop));
    if from >= to {
        return true;
    }
    // The usual case, no card's own range met: one piece, nothing allocated.
    let split = if CARDS_OWN_ANY.load(Ordering::Acquire) {
        cards_own_mine(|own| {
            let own = own?;
            let i = own.partition_point(|&(_, b)| b <= from);
            own.get(i).is_some_and(|&(a, _)| a < to).then(|| outside(from, to, own))
        })
    } else {
        None
    };
    let single = [(from, to)];
    let pieces: &[(usize, usize)] = split.as_deref().unwrap_or(&single);
    let kept: usize = pieces.iter().map(|&(a, b)| b - a).sum();
    if kept < to - from {
        count(REFUSED, 1);
        count(REFUSED + 1, (to - from - kept) as u64);
    }
    let (index, shard) = my_shard(shards);
    // The card buffer in card memory the CPU maps (`CAIPI_FED_MAPPED`):
    // written straight in by this thread, no shard's lock, upload memory
    // or queue. (Counted by event in diagnostics builds only: the counts
    // are a debug line's, and a shared count was a contended atomic.)
    let base = mapped();
    if base != 0 {
        for &(a, b) in pieces {
            write_mapped(base, start, a, b, index, take);
            #[cfg(feature = "diagnostics")]
            {
                count(2 * event as usize, 1);
                count(2 * event as usize + 1, (b - a) as u64);
            }
        }
        return true;
    }
    let writing = &SHARD_WRITING[index].0;
    let mut made: Option<Made> = None;
    let mut pending: [Option<Pending>; 4] = [const { None }; 4];
    let mut i = 0;
    while i < pieces.len() {
        let mut want = None;
        let mut n = 0;
        {
            let mut s = shard.lock().unwrap_or_else(|e| e.into_inner());
            while i < pieces.len() && n < pending.len() {
                let (a, b) = pieces[i];
                match s.staging.cut_from((b - a) as u64, &mut made) {
                    Ok(Piece { buffer, offset, data, arena }) => {
                        let generation = GENERATION.load(Ordering::Relaxed) & 1;
                        writing[generation].fetch_add(1, Ordering::AcqRel);
                        s.queued.push(Queued { seq: next_seq(), buffer, offset, arena, at: (a - start) as u64, len: (b - a) as u64 });
                        pending[n] = Some(Pending { src: a, dst: data, len: b - a, writer: &writing[generation] });
                        n += 1;
                        i += 1;
                        s.counts[2 * event as usize] += 1;
                        s.counts[2 * event as usize + 1] += (b - a) as u64;
                    }
                    Err(w) => {
                        want = Some(w);
                        break;
                    }
                }
            }
            // Set under the shard's lock: a submission clears it before it
            // takes the shards' queues with their locks, so one seen set
            // here is not stale (and a line set already is not written).
            if !QUEUED.load(Ordering::Relaxed) {
                QUEUED.store(true, Ordering::Release);
            }
        }
        for p in pending.iter_mut().take(n) {
            if let Some(p) = p.take() {
                p.take();
            }
        }
        drop(made.take());
        if let Some(w) = want {
            match w.make() {
                Some(m) => made = Some(m),
                None => {
                    no_upload_memory();
                    return true;
                }
            }
        }
    }
    let _ = len;
    true
}

/// Every shard's queue, taken for submission `number` with all shards held,
/// the generation moved on under the same holds; with the feed's queue
/// (`feed_queued`, its staging told by the caller) merged in, in [`SEQ`]
/// order. Returns the generation taken.
fn take_all(number: u64, feed_queued: &mut Vec<Queued>) -> usize {
    let shards = shards();
    let mut held: Vec<std::sync::MutexGuard<'static, Shard>> = shards.iter().map(|m| m.lock().unwrap_or_else(|e| e.into_inner())).collect();
    let generation = next_generation();
    let mut queues = Vec::with_capacity(held.len());
    for s in held.iter_mut() {
        let q = std::mem::take(&mut s.queued);
        for x in &q {
            s.staging.taken(x.arena, number);
        }
        queues.push(q);
    }
    drop(held);
    merge_in_seq(feed_queued, queues, |q| q.seq);
    generation
}

/// The feed's queue (`into`) with the shards' queues merged in, in [`SEQ`]
/// order: the order the copies were numbered in, whichever queue holds them,
/// so a later copy of the same bytes lands later on the card. Each queue is
/// in that order already (numbered and pushed under its own lock); the
/// numbers are unique, so an unstable sort keeps no tie.
fn merge_in_seq<T>(into: &mut Vec<T>, queues: impl IntoIterator<Item = Vec<T>>, seq: impl Fn(&T) -> u64) {
    let mut any = false;
    for q in queues {
        any |= !q.is_empty();
        into.extend(q);
    }
    if any {
        into.sort_unstable_by_key(|x| seq(x));
    }
}

/// A range queued under the feed's lock whose bytes are taken with it let
/// go: all title threads announce ranges, and taking the bytes of each in
/// one section of one lock made them wait on one another (xperf, caipi 1.3.1
/// on an 18-core Xeon: ~14 title job threads at 2,000-4,300 switches a
/// second each, blocked in this lock).
struct Pending {
    src: usize,
    dst: *mut u8,
    len: usize,
    /// The writers' count (feed's or shard's, of its generation) it is counted in.
    writer: &'static std::sync::atomic::AtomicUsize,
}

impl Pending {
    /// The bytes as they are now into the piece cut for them; the writer
    /// counted for it let go.
    fn take(self) {
        take(self.src, self.dst, self.len);
        WRITER_WAITERS.finish(self.writer, crate::fence::wake_address);
    }
}

/// `CAIPI_FEED_OUTSIDE_LOCK=0`: the bytes are taken under the lock, as before.
fn outside_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("CAIPI_FEED_OUTSIDE_LOCK").map_or(true, |v| v.trim() != "0");
        tracing::info!(on, "the fed graphics heap: announced bytes taken with the feed's lock let go (CAIPI_FEED_OUTSIDE_LOCK)");
        on
    })
}

/// The queue's generation: moved on, under the feed's lock, by each
/// submission that takes the queue. A writer counted in a generation
/// belongs to the copies of that queue.
static GENERATION: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Writers still taking bytes, by the parity of their generation.
static WRITING: [std::sync::atomic::AtomicUsize; 2] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 2];

/// Called under the feed's lock by a submission taking the queue: the
/// generation moves on; returns the one taken, to wait for.
fn next_generation() -> usize {
    GENERATION.fetch_add(1, Ordering::Relaxed) & 1
}

/// Only submissions past the spin and yield phases register here.
struct WriterWaiters(std::sync::atomic::AtomicUsize);

static WRITER_WAITERS: WriterWaiters = WriterWaiters(std::sync::atomic::AtomicUsize::new(0));

impl WriterWaiters {
    fn finish(&self, writing: &std::sync::atomic::AtomicUsize, wake: impl FnOnce(*const std::ffi::c_void)) {
        if writing.fetch_sub(1, Ordering::SeqCst) == 1 && self.0.load(Ordering::SeqCst) != 0 {
            wake(writing.as_ptr().cast());
        }
    }

    fn wait(&self, writing: &std::sync::atomic::AtomicUsize) {
        self.0.fetch_add(1, Ordering::SeqCst);
        loop {
            let count = writing.load(Ordering::SeqCst);
            if count == 0 {
                break;
            }
            // SAFETY: Both values are live, aligned and the same width for this call.
            unsafe {
                crate::fence::wait_on_address(
                    writing.as_ptr().cast(),
                    std::ptr::from_ref(&count).cast(),
                    size_of::<usize>(),
                    1,
                );
            }
        }
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// With the feed's lock let go: waits until every writer of `generation`
/// has taken its bytes (a memcpy each, under a microsecond to a few), so
/// that no copy goes to the card from upload memory still being written.
fn writers_done(generation: usize) {
    let mut spins = 0u32;
    let busy = || {
        WRITING[generation].load(Ordering::Acquire) != 0
            || SHARD_WRITING.iter().any(|w| w.0[generation].load(Ordering::Acquire) != 0)
    };
    while busy() {
        spins += 1;
        if spins < 64 {
            std::hint::spin_loop();
        } else if spins < 96 {
            std::thread::yield_now();
        } else if let Some(writing) = std::iter::once(&WRITING[generation])
            .chain(SHARD_WRITING.iter().map(|w| &w.0[generation]))
            .find(|w| w.load(Ordering::Acquire) != 0)
        {
            WRITER_WAITERS.wait(writing);
        }
    }
}

/// No upload memory could be made for a range of the heap: it did not go
/// up (said once).
fn no_upload_memory() {
    LOST.store(true, Ordering::Relaxed);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::warn!("the fed graphics heap: no upload memory; a range did not go up (said once)"));
}

/// The fed heap `shadow` (`Shadow::fed`) is made: it is registered, and its
/// whole range goes up from title memory, under the feed's lock (an
/// announcement is then either before it, and inside it, or after it, and
/// queued). Its upload memory is made first with no lock held
/// ([`Feed`]); the lock is then taken again, and if another fill came first
/// what was made is dropped with the lock let go. False if no upload memory
/// could be had for it (the heap is then not fed), or if another fill came
/// first.
pub(crate) fn fill(shadow: &Arc<Shadow>) -> bool {
    let (start, len) = shadow.span();
    let (start, end) = (start as usize, (start + len) as usize);
    let mut made: Option<Made> = None;
    loop {
        let mut feed = feed();
        if feed.heap.is_some() {
            drop(feed);
            drop(made);
            return false;
        }
        #[cfg(feature = "diagnostics")]
        if check_on() {
            feed.model = Some(vec![0; end - start]);
        }
        // Where the card buffer is mapped (`CAIPI_FED_MAPPED`): the first
        // fill and every announcement after it are written straight in.
        // Set before the range is published, under the feed's lock: an
        // announcement that finds the range finds this too.
        MAPPED.store(shadow.fed_mapped().map_or(0, |m| m as usize), Ordering::Release);
        if let Err(want) = feed.queue(start, start, end, &mut made, None) {
            #[cfg(feature = "diagnostics")]
            {
                feed.model = None;
            }
            drop(feed);
            drop(made.take());
            match want.make() {
                Some(m) => {
                    made = Some(m);
                    continue;
                }
                None => {
                    no_upload_memory();
                    return false;
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        if check_on() {
            tracing::debug!(
                "the fed graphics heap's check (CAIPI_HEAP_CHECK=1): title memory against what went up, at each flip and at \
                 each list's submission over the ranges its binds read"
            );
        }
        feed.heap = Some(Heap { start, end, shadow: shadow.clone() });
        // (Before the range: a caller that finds the range finds the copy.)
        let _ = FED.set(shadow.clone());
        RANGE[0].store(start as u64, Ordering::Release);
        RANGE[1].store(end as u64, Ordering::Release);
        drop(feed);
        drop(made);
        if mapped() != 0 {
            tracing::info!(
                "the title's graphics heap {start:#x}+{len:#x}: one buffer in card memory the CPU maps, written from title \
                 memory at the title's announcements (CAIPI_FED_MAPPED); no copies, nothing compared, nothing fetched back"
            );
        } else {
            tracing::info!(
                "the title's graphics heap {start:#x}+{len:#x}: one buffer in the card's memory, fed from title memory at the \
                 title's announcements through the copy queue; nothing compared, nothing fetched back, no guards"
            );
        }
        return true;
    }
}

/// The fed heap, if it holds title memory `[start, start + len)`: another
/// title buffer inside the heap's shares its copy.
pub(crate) fn holding(start: u64, len: u64) -> Option<Arc<Shadow>> {
    holds(start, len).then(|| feed().heap.as_ref().map(|h| h.shadow.clone())).flatten()
}

/// Whether title memory `[at, at + len)` lies in the fed heap (two loads).
pub(crate) fn holds(at: u64, len: u64) -> bool {
    let end = RANGE[1].load(Ordering::Acquire);
    end != 0 && at >= RANGE[0].load(Ordering::Acquire) && at.saturating_add(len) <= end
}

/// The fed heap's copy once its card buffer is made, with no lock: it is
/// made once and never let go (the feed holds it for the run), so what
/// is made on its buffer or answers with it needs no count of its own.
static FED: OnceLock<Arc<Shadow>> = OnceLock::new();

/// [`FED`], once it is made.
pub(crate) fn copy() -> Option<&'static Arc<Shadow>> {
    FED.get()
}

/// [`FED`], if title memory `[at, at + len)` lies in the fed heap.
pub(crate) fn copy_holding(at: u64, len: u64) -> Option<&'static Arc<Shadow>> {
    if !holds(at, len) {
        return None;
    }
    FED.get()
}

/// The card buffer's address on the card and its bytes, once it is made: for
/// a bind of bytes in it, with no lock taken and no call of the host's.
pub(crate) fn card_place() -> Option<(u64, u64)> {
    static PLACE: OnceLock<(u64, u64)> = OnceLock::new();
    if let Some(&at) = PLACE.get() {
        return Some(at);
    }
    let buffer = &FED.get()?.buffer;
    // SAFETY: a live buffer, which the feed holds for the run.
    let at = unsafe { (buffer.GetGPUVirtualAddress(), buffer.GetDesc().Width) };
    Some(*PLACE.get_or_init(|| at))
}

/// The card buffer, with the title range it is of (start, bytes), once it
/// is made.
pub(crate) fn card_buffer() -> Option<(ID3D12Resource, u64, u64)> {
    let feed = feed();
    let heap = feed.heap.as_ref()?;
    Some((heap.shadow.buffer.clone(), heap.start as u64, (heap.end - heap.start) as u64))
}

/// `[from, to)` without the ranges in `skip` (sorted and apart), in order.
fn outside(from: usize, to: usize, skip: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = from;
    for &(a, b) in skip.iter().filter(|&&(a, b)| a < to && b > from) {
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
    }
    if at < to {
        out.push((at, to));
    }
    out
}

/// These bytes of title memory, `[address, address + len)`, are final now
/// (`event`: what the title's announcement was). Cut to the heap's range:
/// their copy into the card buffer is queued, with the bytes as they are
/// now, ahead of the next host submission; what lies in the card's own
/// ranges ([`cards_own`]) is refused (counted). Before the card buffer is
/// made they are dropped (counted): its first fill carries them. Called
/// from any title thread.
///
/// Where a range needs upload memory not yet made, the feed's lock is let
/// go while it is made ([`Feed`]) and the announcement goes on from that
/// range with the lock taken again, the ranges worked out again with the
/// card's own ranges as they are then. Each range's bytes are taken and
/// its copy queued in one section of the lock, so a later copy of the same
/// bytes holds later bytes.
pub fn written(address: usize, len: usize, event: Event) {
    if len == 0 || !on() {
        return;
    }
    let end = address.saturating_add(len);
    // Outside the heap, once its range is known: no lock.
    let (start, stop) = (RANGE[0].load(Ordering::Acquire) as usize, RANGE[1].load(Ordering::Acquire) as usize);
    if stop != 0 && (address >= stop || end <= start) {
        return;
    }
    if written_sharded(address, end, len, event) {
        return;
    }
    // Where the bytes not yet queued begin, and upload memory made for the
    // range there.
    let mut at = address;
    let mut made: Option<Made> = None;
    // Whether this announcement is counted among those refused in part.
    let mut refused = false;
    // Ranges queued whose bytes are taken with the lock let go.
    let mut pending: Vec<Pending> = Vec::new();
    loop {
        let mut feed = feed();
        let held = std::time::Instant::now();
        let Some(heap) = &feed.heap else {
            drop(feed);
            drop(made);
            count(DROPPED, 1);
            count(DROPPED + 1, len as u64);
            return;
        };
        let (start, from, to) = (heap.start, at.max(heap.start), end.min(heap.end));
        // The range that wants upload memory, and where it begins.
        let mut wanted: Option<(Want, usize)> = None;
        if from < to {
            let pieces = outside(from, to, &feed.cards_own);
            let mut kept = 0;
            for (a, b) in pieces {
                match feed.queue(start, a, b, &mut made, Some(&mut pending)) {
                    Ok(()) => {
                        kept += b - a;
                        count(2 * event as usize, 1);
                        count(2 * event as usize + 1, (b - a) as u64);
                        // With the check: the differing runs this covers are stated.
                        #[cfg(feature = "diagnostics")]
                        if let Feed { follow, model: Some(model), .. } = &mut *feed {
                            follow.stated(a, b, event, model, start);
                        }
                    }
                    Err(want) => {
                        wanted = Some((want, a));
                        break;
                    }
                }
            }
            // The card's own bytes passed over in this section.
            let passed = wanted.as_ref().map_or(to, |w| w.1) - from;
            if kept < passed {
                if !refused {
                    count(REFUSED, 1);
                    refused = true;
                }
                count(REFUSED + 1, (passed - kept) as u64);
            }
        }
        drop(feed);
        count(HELD_US, held.elapsed().as_micros() as u64);
        for p in pending.drain(..) {
            p.take();
        }
        // Made for a range that came out otherwise: dropped unlocked.
        drop(made.take());
        let Some((want, a)) = wanted else { return };
        match want.make() {
            Some(m) => made = Some(m),
            None => {
                no_upload_memory();
                return;
            }
        }
        at = a;
    }
}

/// The layer itself wrote title memory `[at, at + len)` on the CPU (a value
/// a title list writes when it has run, what a card wrote put back, a title
/// copy carried out in memory: `crate::watch::our_write`,
/// `crate::queue::Written`): what of it lies in the fed heap goes up to the
/// card buffer as an announcement does, since title memory is the truth of
/// every byte the CPU writes there.
pub(crate) fn layer_wrote(at: usize, len: usize) {
    let (start, end) = (RANGE[0].load(Ordering::Acquire) as usize, RANGE[1].load(Ordering::Acquire) as usize);
    if end != 0 && at < end && at.saturating_add(len) > start {
        written(at, len, Event::Layer);
    }
}

/// The set of title address ranges `[from, to)` the card alone writes (the
/// title's frame heaps 4 and 5) is now `ranges`: what an announcement holds
/// there is refused ([`written`]). The hooks tell it at each frame flip.
pub fn cards_own(ranges: &[(usize, usize)]) {
    let mut own: Vec<(usize, usize)> = ranges.iter().copied().filter(|&(a, b)| a < b).collect();
    own.sort_unstable();
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(own.len());
    for (a, b) in own {
        match joined.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => joined.push((a, b)),
        }
    }
    {
        let mut shared = CARDS_OWN.write().unwrap_or_else(|e| e.into_inner());
        // Told at every frame flip, mostly the same: kept, so the threads' copies stay good.
        if shared.as_deref() != Some(&joined) {
            *shared = Some(Arc::new(joined.clone()));
            CARDS_OWN_GEN.fetch_add(1, Ordering::Release);
        }
    }
    CARDS_OWN_ANY.store(!joined.is_empty(), Ordering::Release);
    feed().cards_own = joined;
}

/// The heap's named parts are now `named` (the title's frame heaps' buffers
/// and pools, as the hooks know them): the check reports the bytes that
/// differ by them. The hooks tell it at each frame flip.
pub fn regions(named: &[Region]) {
    #[cfg(feature = "diagnostics")]
    if check_on() {
        let mut feed = feed();
        if feed.regions.len() != named.len() || feed.regions.iter().zip(named).any(|(a, b)| (a.from, a.to) != (b.from, b.to)) {
            feed.regions = named.to_vec();
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = named;
}

/// The title's frame heaps flipped (after the flip's own [`written`]
/// calls): with the check, title memory is compared with what went up, the
/// flip is counted ([`FLIPS`]), and the differing ranges of lists' reads
/// that are followed far enough are settled ([`Follow::flipped`]).
pub fn flipped() {
    #[cfg(feature = "diagnostics")]
    crate::passrec::flip();
    #[cfg(feature = "diagnostics")]
    if check_on() && on() {
        check();
        let flips = FLIPS.fetch_add(1, Ordering::Relaxed) + 1;
        let lines = feed().follow.flipped(flips);
        for line in lines {
            tracing::debug!("{line}");
        }
    }
}

/// The check's counts since the last report: flips checked, bytes that
/// differed, the 4 KiB pages they lay in, and of the bytes those in the
/// card's own ranges.
#[cfg(feature = "diagnostics")]
static CHECKED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// At a flip, with the check: title memory over the heap's range but the
/// transient pool against the model, under the feed's lock (no announcement
/// changes either meanwhile). One line when something differs: the bytes,
/// the 4 KiB pages they lie in, those in the card's own ranges, and the
/// first sixteen differing bytes with what went up and what is there now.
#[cfg(feature = "diagnostics")]
fn check() {
    const CHUNK: usize = 1 << 20;
    let feed = feed();
    let (Some(heap), Some(model)) = (&feed.heap, &feed.model) else { return };
    let transient = (TRANSIENT[0].load(Ordering::Relaxed) as usize, TRANSIENT[1].load(Ordering::Relaxed) as usize);
    // Not before the transient pool is known: its pages would be compared.
    if transient.0 >= transient.1 {
        return;
    }
    let skip = [transient];
    // The bytes that differ, by named part; the last count is of those in
    // none.
    let mut by_part = vec![0u64; feed.regions.len() + 1];
    let own = |at: usize| {
        let i = feed.cards_own.partition_point(|&(_, b)| b <= at);
        feed.cards_own.get(i).is_some_and(|&(a, _)| a <= at)
    };
    let mut now = vec![0u8; CHUNK];
    let (mut bytes, mut pages, mut in_own, mut unread) = (0u64, 0u64, 0u64, 0u64);
    let mut last_page = usize::MAX;
    // The first differing bytes: the address, what went up, what title
    // memory holds.
    let mut first: Vec<(usize, u8, u8)> = Vec::new();
    for (a, b) in outside(heap.start, heap.end, &skip) {
        let mut at = a;
        while at < b {
            let n = (b - at).min(CHUNK);
            let now = &mut now[..n];
            if !crate::safecopy::copy_known(at as *const u8, now.as_mut_ptr(), n) && !crate::host::read_title(at as *const u8, now) {
                unread += n as u64;
                at += n;
                continue;
            }
            let was = &model[at - heap.start..at - heap.start + n];
            if now != was {
                for (i, (&is, &went)) in now.iter().zip(was).enumerate().filter(|(_, (x, y))| x != y) {
                    let address = at + i;
                    bytes += 1;
                    if address >> 12 != last_page {
                        last_page = address >> 12;
                        pages += 1;
                    }
                    in_own += u64::from(own(address));
                    let part = feed.regions.iter().position(|r| (r.from..r.to).contains(&address));
                    by_part[part.unwrap_or(feed.regions.len())] += 1;
                    if first.len() < 16 {
                        first.push((address, went, is));
                    }
                }
            }
            at += n;
        }
    }
    let parts: Vec<String> = by_part
        .iter()
        .enumerate()
        .filter(|(_, n)| **n > 0)
        .map(|(i, n)| format!("{} {n}", feed.regions.get(i).map_or("elsewhere in the heap", |r| r.name)))
        .collect();
    drop(feed);
    for (c, v) in CHECKED.iter().zip([1, bytes, pages, in_own]) {
        c.fetch_add(v, Ordering::Relaxed);
    }
    if bytes > 0 || unread > 0 {
        let first: Vec<String> = first.iter().map(|(a, went, is)| format!("{a:#x} {went:02x}>{is:02x}")).collect();
        tracing::debug!(
            "the fed graphics heap at the flip: {bytes} bytes of title memory differ from what went up, in {pages} pages \
             of 4 KiB, {in_own} of them in the card's own ranges; by part: {}; the first (address, the byte that went \
             up > the byte there now) {}; {unread} bytes could not be read",
            parts.join(", "),
            first.join(", ")
        );
    }
}

/// The frame heaps' flips since the check began ([`flipped`]): the clock
/// the check measures lists and announcements by. The title records the
/// lists of frame k between the flip that begins k and the next one, and
/// states frame k's frame-heap bytes final at its write-back job (after
/// the first flip) and at the next flip's ranges.
#[cfg(feature = "diagnostics")]
static FLIPS: AtomicU64 = AtomicU64::new(0);

/// A program whose bind asked for a range: its stage and the first 8 bytes
/// of its hash, as other lines print programs.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Program {
    stage: &'static str,
    hash: u64,
}

#[cfg(feature = "diagnostics")]
fn program_words(program: Option<Program>) -> String {
    match program {
        Some(p) => format!("{} {:016x}", p.stage, p.hash),
        None => "no program (a bind outside a stage's roots and tables)".to_owned(),
    }
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// With the check: the program whose stage this thread binds
    /// ([`Binding`]).
    static PROGRAM: std::cell::Cell<Option<Program>> = const { std::cell::Cell::new(None) };
    /// With the check: the submission this thread prepares: its host
    /// queue ([`Submitting`], `usize::MAX` none), and whether its lists are
    /// a part a queue held behind a wait and released ([`Released`]).
    static SUBMITTING: std::cell::Cell<(usize, bool)> = const { std::cell::Cell::new((usize::MAX, false)) };
}

/// With the check, while a stage of a draw or dispatch is bound
/// (`crate::draw`, `State::bind`): the asks of the fed heap this thread
/// makes meanwhile are that stage's program's. Nothing without the check.
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Binding(Option<Option<Program>>);

#[cfg(feature = "diagnostics")]
impl Binding {
    /// The stage `stage` of the program whose hash is `hash` (as logged).
    pub(crate) fn stage(stage: &'static str, hash: &str) -> Binding {
        if !check_on() {
            return Binding(None);
        }
        let hash = hash.get(..16).and_then(|h| u64::from_str_radix(h, 16).ok()).unwrap_or(0);
        Binding(Some(PROGRAM.replace(Some(Program { stage, hash }))))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Binding {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            PROGRAM.set(before);
        }
    }
}

/// With the check, while `Host::submit` prepares a submission on this
/// thread: the host queue its lists go to (`crate::queues`).
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Submitting(Option<usize>);

#[cfg(feature = "diagnostics")]
impl Submitting {
    pub(crate) fn to(queue: usize) -> Submitting {
        if !check_on() {
            return Submitting(None);
        }
        let (before, held) = SUBMITTING.get();
        SUBMITTING.set((queue, held));
        Submitting(Some(before))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Submitting {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            SUBMITTING.set((before, SUBMITTING.get().1));
        }
    }
}

/// With the check, while a part a queue held behind a wait is submitted
/// (`crate::queue::release_held`): its lists are such a part.
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Released(Option<bool>);

#[cfg(feature = "diagnostics")]
impl Released {
    pub(crate) fn part() -> Released {
        if !check_on() {
            return Released(None);
        }
        let (queue, before) = SUBMITTING.get();
        SUBMITTING.set((queue, true));
        Released(Some(before))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Released {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            SUBMITTING.set((SUBMITTING.get().0, before));
        }
    }
}

/// Who asked for a range: the bind's kind (`crate::askwhy`), and the
/// program whose bind it was.
#[cfg(feature = "diagnostics")]
type Asker = (&'static str, Option<Program>);

/// With the check: the ranges of the fed heap a list's binds read (each
/// ask of the fed heap's copy, `Shadow::refresh`), each once, compared with
/// the model at the list's submission ([`Reads::check`]). Left out: asks
/// that declare no size, asks of what the card writes (unordered views, a
/// copy's destination), asks spanning a whole copy, and asks of more than
/// [`reads::WIDEST`] bytes (a view of a pool, a frame heap or the heap
/// itself that its stage reads a part of by an index: most of it is other
/// lists' memory, some still being written), each counted. A range asked
/// for twice in a list is its first asker's.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Reads {
    /// The first address, the bytes, and who asked.
    ranges: Vec<(u64, u64, Asker)>,
    seen: std::collections::HashSet<(u64, u64)>,
    /// [`FLIPS`] when the first range was noted: the frame the list's
    /// binds were recorded in.
    recorded: u64,
}

/// The reads' counts since the last report: ranges compared and their
/// bytes; ranges that differed, their differing bytes, and of the ranges
/// those in the transient pool; asks left out for no size, for their kind;
/// ranges cut for the card's own memory; ranges that could not be read;
/// asks left out for their width.
#[cfg(feature = "diagnostics")]
static READS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
#[cfg(feature = "diagnostics")]
mod reads {
    pub(super) const RANGES: usize = 0;
    pub(super) const BYTES: usize = 1;
    pub(super) const DIFFER: usize = 2;
    pub(super) const DIFFER_BYTES: usize = 3;
    pub(super) const DIFFER_TRANSIENT: usize = 4;
    pub(super) const NO_SIZE: usize = 5;
    pub(super) const KIND: usize = 6;
    pub(super) const OWN: usize = 7;
    pub(super) const UNREAD: usize = 8;
    pub(super) const WIDE: usize = 9;
    /// The bytes of the widest ask compared.
    pub(super) const WIDEST: u64 = 1 << 20;
    /// The differing ranges said in full between two reports, at most:
    /// this many for each part of the heap, none of them said before (the
    /// ranges of a run's start do not use up the world's).
    pub(super) const SAID_MOST: u32 = 8;
    /// And in a whole run, at most: each differing range is looked for
    /// among those said.
    pub(super) const SAID_IN_ALL: usize = 1024;
    /// The readers the report names, the most differing ranges first.
    pub(super) const READERS_SAID: usize = 16;
}

/// The list being submitted, for the check ([`Reads::check`]): its host
/// queue (`usize::MAX`: not known), whether it is a part a queue held and
/// released, its submission's number (`crate::host::started`), and
/// [`FLIPS`] when its binds were recorded.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Sent {
    queue: usize,
    held: bool,
    number: u64,
    recorded: u64,
}

/// A reader of a differing range in the tally: who asked, the heap's part,
/// the host queue, whether the list was a released part, and whether it was
/// submitted after a flip that followed the recording of its binds.
#[cfg(feature = "diagnostics")]
type ReaderKey = (Asker, &'static str, usize, bool, bool);

/// The differing ranges and their differing bytes since the last report, by
/// reader.
#[cfg(feature = "diagnostics")]
static READS_BY: Mutex<Vec<(ReaderKey, (u64, u64))>> = Mutex::new(Vec::new());

/// The differing ranges said in full so far (their first address and
/// bytes), and how many of each part of the heap since the last report
/// ([`reads::SAID_MOST`]).
#[cfg(feature = "diagnostics")]
type Said = (Vec<(usize, usize)>, Vec<(&'static str, u32)>);
#[cfg(feature = "diagnostics")]
static READS_SAID: Mutex<Said> = Mutex::new((Vec::new(), Vec::new()));

/// Whether the differing range `[a, b)` in `part` is to be said in full:
/// not said before, and its part's count not full.
#[cfg(feature = "diagnostics")]
fn say(a: usize, b: usize, part: &'static str) -> bool {
    let mut said = READS_SAID.lock().unwrap_or_else(|e| e.into_inner());
    let (ranges, parts) = &mut *said;
    if ranges.len() >= reads::SAID_IN_ALL || ranges.contains(&(a, b - a)) {
        return false;
    }
    let at = match parts.iter().position(|(p, _)| *p == part) {
        Some(at) => at,
        None => {
            parts.push((part, 0));
            parts.len() - 1
        }
    };
    if parts[at].1 >= reads::SAID_MOST {
        return false;
    }
    parts[at].1 += 1;
    ranges.push((a, b - a));
    true
}

#[cfg(feature = "diagnostics")]
impl Reads {
    /// A bind asks for `len` bytes at title address `address` of the fed
    /// heap (cut to the heap's end), by `ask`, for the program this thread
    /// binds ([`Binding`]).
    pub(crate) fn note(&mut self, address: u64, len: u64, ask: crate::askwhy::Ask) {
        use crate::askwhy::Who;
        if matches!(ask.who(), Who::RootUav | Who::TableUav | Who::CopyDest | Who::HeapViews | Who::RtWhole) {
            READS[reads::KIND].fetch_add(1, Ordering::Relaxed);
            return;
        }
        let Some(declared) = ask.declared() else {
            READS[reads::NO_SIZE].fetch_add(1, Ordering::Relaxed);
            return;
        };
        let len = len.min(declared);
        if len > reads::WIDEST {
            READS[reads::WIDE].fetch_add(1, Ordering::Relaxed);
            return;
        }
        if len != 0 && self.seen.insert((address, len)) {
            if self.ranges.is_empty() {
                self.recorded = FLIPS.load(Ordering::Relaxed);
            }
            self.ranges.push((address, len, (ask.who_words(), PROGRAM.get())));
        }
    }

    /// At the list's submission, before the copies queued are sent: each
    /// range's bytes in title memory against the model, the submission
    /// as this thread prepares it ([`Submitting`], [`Released`]).
    pub(crate) fn check(&mut self) {
        if !self.ranges.is_empty() {
            let (queue, held) = SUBMITTING.get();
            compare(&self.ranges, Sent { queue, held, number: crate::host::started(), recorded: self.recorded });
        }
        self.ranges.clear();
        self.seen.clear();
    }

    /// At the list's reset.
    pub(crate) fn reuse(&mut self) {
        use crate::host::Reuse;
        self.ranges.reuse();
        self.seen.reuse();
    }
}

/// Differing bytes less than this far apart are one run.
#[cfg(feature = "diagnostics")]
const RUN_GAP: usize = 16;
/// The runs of a differing range said and followed, at most: its first.
#[cfg(feature = "diagnostics")]
const RUNS: usize = 8;
/// The bytes of title memory kept from a run's start at the submission,
/// against which an announcement's are held ([`Stated::same`]).
#[cfg(feature = "diagnostics")]
const SAMPLE: usize = 16;
/// The flips after a submission over which its differing ranges are
/// followed: as many as a frame heap has buffers at most, so a range of a
/// frame heap is not followed into its buffer's next frame.
#[cfg(feature = "diagnostics")]
const FOLLOW_FLIPS: u64 = 3;
/// The differing ranges followed at once, at most; more are counted.
#[cfg(feature = "diagnostics")]
const FOLLOW_MOST: usize = 4096;

/// An announcement ([`written`]) that covered the first byte of a run of
/// differing bytes after the list's submission.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Stated {
    event: Event,
    /// Whether the list's flight had landed (`crate::host::finished`).
    landed: bool,
    /// Flips between the submission and the announcement.
    flips: u64,
    /// Whether the announcement carried, from the run's start, the bytes
    /// title memory held at the submission: the bytes the list was sent
    /// beside are the ones the title stated final then.
    same: bool,
}

/// A run of differing bytes of a followed range: title memory `[from, to)`,
/// the first [`SAMPLE`] bytes from `from` at the submission (`n` of them),
/// and the first announcement that covered `from`.
#[cfg(feature = "diagnostics")]
struct Run {
    from: usize,
    to: usize,
    now: [u8; SAMPLE],
    n: u8,
    stated: Option<Stated>,
}

/// A differing range of a list's reads, followed from the list's
/// submission until each of its runs is stated or [`FOLLOW_FLIPS`] flips
/// have passed.
#[cfg(feature = "diagnostics")]
struct Followed {
    /// Its number in the lines.
    id: u64,
    /// Whether the range was said in full: its outcome is said too.
    said: bool,
    /// Title memory `[at, at + len)`, in the heap's part `part`.
    at: usize,
    len: usize,
    part: &'static str,
    asker: Asker,
    sent: Sent,
    /// [`FLIPS`] at the submission.
    flip: u64,
    runs: Vec<Run>,
    /// The range's runs beyond those followed.
    more: u32,
}

#[cfg(feature = "diagnostics")]
impl Followed {
    /// The line said when a range said in full is settled.
    fn line(&self) -> String {
        let stated = self.runs.iter().filter(|r| r.stated.is_some()).count();
        let runs: Vec<String> = self
            .runs
            .iter()
            .map(|r| {
                let place = format!("+{:#x} ({} bytes)", r.from - self.at, r.to - r.from);
                match r.stated {
                    None => format!("{place}: not stated"),
                    Some(s) => format!(
                        "{place}: {} {} {} flips after the submission, {} bytes",
                        s.event.words(),
                        if s.landed { "after its flight landed," } else { "before its flight landed," },
                        s.flips,
                        if s.same { "the same" } else { "other" },
                    ),
                }
            })
            .collect();
        format!(
            "the fed graphics heap's range {} ({:#x} bytes at {:#x} in {}, read by a {} of {}, submission {}) followed to the \
             title's statements: {stated} of its first {} runs of differing bytes (of {}) stated by the flip {FOLLOW_FLIPS} \
             after the submission: {}",
            self.id,
            self.len,
            self.at,
            self.part,
            self.asker.0,
            program_words(self.asker.1),
            self.sent.number,
            self.runs.len(),
            self.runs.len() + self.more as usize,
            runs.join(", "),
        )
    }
}

/// The outcome of a settled range, by its first run: stated before the
/// list's flight landed (the same bytes, other bytes), after it landed and
/// before the next flip (same, other), by flip [`FOLLOW_FLIPS`] (same,
/// other), or not by then.
#[cfg(feature = "diagnostics")]
const OUTCOMES: usize = 7;

#[cfg(feature = "diagnostics")]
fn outcome(stated: Option<Stated>) -> usize {
    match stated {
        Some(s) if !s.landed => usize::from(!s.same),
        Some(s) if s.flips == 0 => 2 + usize::from(!s.same),
        Some(s) => 4 + usize::from(!s.same),
        None => 6,
    }
}

/// The ranges settled since the last report, by the heap's part, whether
/// the list was submitted after a flip that followed its recording, and
/// whether it was a released part ([`outcome`]); and the differing ranges
/// not followed ([`FOLLOW_MOST`]).
#[cfg(feature = "diagnostics")]
type OutcomeKey = (&'static str, bool, bool);
#[cfg(feature = "diagnostics")]
static SETTLED: Mutex<Vec<(OutcomeKey, [u64; OUTCOMES])>> = Mutex::new(Vec::new());
#[cfg(feature = "diagnostics")]
static UNFOLLOWED: AtomicU64 = AtomicU64::new(0);

/// The differing ranges being followed, under the feed's lock: a range is
/// added at its list's submission ([`compare`]), every announcement queued
/// marks the runs whose first byte it covers ([`Follow::stated`]), and at
/// each flip the ranges whose runs are all stated, or whose
/// [`FOLLOW_FLIPS`] flips have passed, are settled ([`Follow::flipped`]).
#[cfg(feature = "diagnostics")]
struct Follow {
    ranges: Vec<Followed>,
    /// Each followed run's first byte, its range's place in `ranges` and
    /// its place in that range's runs; sorted by the first byte when
    /// `sorted`.
    index: Vec<(usize, u32, u8)>,
    sorted: bool,
    next: u64,
}

#[cfg(feature = "diagnostics")]
impl Follow {
    const fn new() -> Follow {
        Follow { ranges: Vec::new(), index: Vec::new(), sorted: true, next: 0 }
    }

    /// A differing range `[at, at + now.len())` of a list's reads at its
    /// submission: `runs` its first runs of differing bytes (offsets from
    /// `at`), `more` the others, `now` title memory over it. Its number,
    /// unless [`FOLLOW_MOST`] are followed already.
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        at: usize,
        now: &[u8],
        part: &'static str,
        asker: Asker,
        sent: Sent,
        runs: &[(usize, usize)],
        more: u32,
        said: bool,
    ) -> Option<u64> {
        if self.ranges.len() >= FOLLOW_MOST {
            UNFOLLOWED.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let id = self.next;
        self.next += 1;
        let place = self.ranges.len() as u32;
        let index = &mut self.index;
        let runs = runs
            .iter()
            .enumerate()
            .map(|(k, &(from, to))| {
                let n = SAMPLE.min(now.len() - from);
                let mut sample = [0; SAMPLE];
                sample[..n].copy_from_slice(&now[from..from + n]);
                index.push((at + from, place, k as u8));
                Run { from: at + from, to: at + to, now: sample, n: n as u8, stated: None }
            })
            .collect();
        self.sorted = false;
        self.ranges.push(Followed {
            id,
            said,
            at,
            len: now.len(),
            part,
            asker,
            sent,
            flip: FLIPS.load(Ordering::Relaxed),
            runs,
            more,
        });
        Some(id)
    }

    /// An announcement `event` of `[from, to)` was queued, its bytes now in
    /// `model` (the heap's from `start`): each followed run whose first
    /// byte it covers and that nothing stated yet is stated by it.
    fn stated(&mut self, from: usize, to: usize, event: Event, model: &[u8], start: usize) {
        if self.index.is_empty() {
            return;
        }
        if !self.sorted {
            self.index.sort_unstable_by_key(|r| r.0);
            self.sorted = true;
        }
        let Follow { ranges, index, .. } = self;
        let (flips, finished) = (FLIPS.load(Ordering::Relaxed), crate::host::finished());
        let first = index.partition_point(|r| r.0 < from);
        for &(at, place, k) in index[first..].iter().take_while(|r| r.0 < to) {
            let range = &mut ranges[place as usize];
            let run = &mut range.runs[usize::from(k)];
            if run.stated.is_some() {
                continue;
            }
            let n = usize::from(run.n).min(to - at);
            run.stated = Some(Stated {
                event,
                landed: finished >= range.sent.number,
                flips: flips.saturating_sub(range.flip),
                same: model[at - start..at - start + n] == run.now[..n],
            });
        }
    }

    /// Flip `now` ([`FLIPS`]): the ranges whose runs are all stated, or
    /// whose [`FOLLOW_FLIPS`] flips have passed, are settled and counted;
    /// the lines of those said in full come back.
    fn flipped(&mut self, now: u64) -> Vec<String> {
        let mut lines = Vec::new();
        let before = self.ranges.len();
        let mut settled = SETTLED.lock().unwrap_or_else(|e| e.into_inner());
        self.ranges.retain(|r| {
            if now < r.flip + FOLLOW_FLIPS && r.runs.iter().any(|run| run.stated.is_none()) {
                return true;
            }
            let key = (r.part, r.flip > r.sent.recorded, r.sent.held);
            let at = match settled.iter().position(|(k, _)| *k == key) {
                Some(at) => at,
                None => {
                    settled.push((key, [0; OUTCOMES]));
                    settled.len() - 1
                }
            };
            settled[at].1[outcome(r.runs.first().and_then(|run| run.stated))] += 1;
            if r.said {
                lines.push(r.line());
            }
            false
        });
        if self.ranges.len() != before {
            self.index.clear();
            for (place, r) in self.ranges.iter().enumerate() {
                for (k, run) in r.runs.iter().enumerate() {
                    self.index.push((run.from, place as u32, k as u8));
                }
            }
            self.sorted = false;
        }
        lines
    }
}

/// The ranges a list being submitted reads in the fed heap (the first
/// address, the bytes, who asked), outside the card's own: title memory now
/// against the model, under the feed's lock (every announcement so far is
/// in the model, and its copy goes ahead of the submission). A range that
/// differs is counted by its reader ([`ReaderKey`]), followed ([`Follow`]),
/// and the first [`reads::SAID_MOST`] apart ones of each part since the
/// last report are said with
/// the list's submission, the runs of differing bytes, and sixteen bytes of
/// both from the first that differs.
#[cfg(feature = "diagnostics")]
fn compare(ranges: &[(u64, u64, Asker)], sent: Sent) {
    let add = |at: usize, n: u64| {
        READS[at].fetch_add(n, Ordering::Relaxed);
    };
    let mut feed = feed();
    let Feed { heap, model, follow, cards_own, regions, .. } = &mut *feed;
    let (Some(heap), Some(model)) = (heap.as_ref(), model.as_ref()) else { return };
    let transient = (TRANSIENT[0].load(Ordering::Relaxed) as usize, TRANSIENT[1].load(Ordering::Relaxed) as usize);
    let late = FLIPS.load(Ordering::Relaxed).saturating_sub(sent.recorded);
    let mut now: Vec<u8> = Vec::new();
    for &(address, len, asker) in ranges {
        let (from, to) = ((address as usize).max(heap.start), (address.saturating_add(len) as usize).min(heap.end));
        if from >= to {
            continue;
        }
        let pieces = outside(from, to, cards_own.as_slice());
        if pieces.iter().map(|&(a, b)| b - a).sum::<usize>() < to - from {
            add(reads::OWN, 1);
        }
        for (a, b) in pieces {
            now.resize(b - a, 0);
            if !crate::safecopy::copy_known(a as *const u8, now.as_mut_ptr(), b - a) && !crate::host::read_title(a as *const u8, &mut now) {
                add(reads::UNREAD, 1);
                continue;
            }
            add(reads::RANGES, 1);
            add(reads::BYTES, (b - a) as u64);
            let went = &model[a - heap.start..b - heap.start];
            if now.as_slice() == went {
                continue;
            }
            // The differing bytes, and their runs (offsets from `a`): the
            // first [`RUNS`] kept, the others counted.
            let mut runs: Vec<(usize, usize)> = Vec::new();
            let (mut differing, mut more, mut end, mut kept) = (0u64, 0u32, None::<usize>, false);
            for (i, _) in now.iter().zip(went).enumerate().filter(|(_, (x, y))| x != y) {
                differing += 1;
                if end.is_some_and(|e| i < e + RUN_GAP) {
                    if kept && let Some(run) = runs.last_mut() {
                        run.1 = i + 1;
                    }
                } else {
                    kept = runs.len() < RUNS;
                    if kept {
                        runs.push((i, i + 1));
                    } else {
                        more += 1;
                    }
                }
                end = Some(i + 1);
            }
            let first = runs.first().map_or(0, |r| r.0);
            let in_transient = (transient.0..transient.1).contains(&a);
            let part = if in_transient {
                "the transient pool"
            } else {
                regions.iter().find(|r| (r.from..r.to).contains(&a)).map_or("elsewhere in the heap", |r| r.name)
            };
            add(reads::DIFFER, 1);
            add(reads::DIFFER_BYTES, differing);
            add(reads::DIFFER_TRANSIENT, u64::from(in_transient));
            {
                let key = (asker, part, sent.queue, sent.held, late > 0);
                let mut by = READS_BY.lock().unwrap_or_else(|e| e.into_inner());
                match by.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, n)) => {
                        n.0 += 1;
                        n.1 += differing;
                    }
                    None => by.push((key, (1, differing))),
                }
            }
            let said = say(a, b, part);
            let id = follow.add(a, &now, part, asker, sent, &runs, more, said);
            if said {
                let hex = |bytes: &[u8]| bytes[first..bytes.len().min(first + 16)].iter().map(|b| format!("{b:02x}")).collect::<String>();
                let places: Vec<String> = runs.iter().map(|&(x, y)| format!("+{x:#x} ({} bytes)", y - x)).collect();
                tracing::warn!(
                    "the fed graphics heap at a list's submission (frame {}, submission {} to the {} queue{}, {late} flips after \
                     its binds were recorded): the {:#x} bytes at {a:#x} in {part} that a {} of {} reads differ from what \
                     went up in {differing} bytes, in {} runs (bytes under {RUN_GAP} apart are one run), the first {}; at \
                     +{first:#x}: went up {}, there now {}; the ask was {len:#x} bytes at {address:#x}; {}",
                    crate::frame::current(),
                    sent.number,
                    queue_words(sent.queue),
                    if sent.held { ", a part held behind a wait and released" } else { "" },
                    b - a,
                    asker.0,
                    program_words(asker.1),
                    runs.len() + more as usize,
                    places.join(", "),
                    hex(went),
                    hex(&now),
                    match id {
                        Some(id) => format!("followed as range {id}"),
                        None => format!("not followed ({FOLLOW_MOST} are)"),
                    },
                );
            }
        }
    }
}

/// A host queue's name for the check's lines.
#[cfg(feature = "diagnostics")]
fn queue_words(queue: usize) -> &'static str {
    if queue == usize::MAX { "unknown" } else { crate::queues::name(queue) }
}

/// The diagnostics report's lines of the check ([`CHECKED`], [`READS`],
/// [`SETTLED`]), per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if !check_on() {
        return;
    }
    let [flips, bytes, pages, own] = CHECKED.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    tracing::debug!(
        "the fed graphics heap's check per frame: {flips:.2} flips checked, {bytes:.0} bytes of title memory differing \
         from what went up, in {pages:.1} pages of 4 KiB, {own:.0} of the bytes in the card's own ranges"
    );
    let r = READS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    let mut by = std::mem::take(&mut *READS_BY.lock().unwrap_or_else(|e| e.into_inner()));
    by.sort_unstable_by_key(|&(_, (ranges, _))| std::cmp::Reverse(ranges));
    let (named, rest) = by.split_at(by.len().min(reads::READERS_SAID));
    let mut readers: Vec<String> = named
        .iter()
        .map(|&(((who, program), part, queue, held, late), (ranges, bytes))| {
            format!(
                "a {who} of {} in {part}, {} queue{}{}: {ranges} ({bytes} bytes)",
                program_words(program),
                queue_words(queue),
                if held { ", released parts" } else { "" },
                if late { ", submitted after a flip since their recording" } else { "" },
            )
        })
        .collect();
    if !rest.is_empty() {
        readers.push(format!(
            "{} other readers: {} ({} bytes)",
            rest.len(),
            rest.iter().map(|(_, (n, _))| n).sum::<u64>(),
            rest.iter().map(|(_, (_, b))| b).sum::<u64>()
        ));
    }
    tracing::debug!(
        "the fed graphics heap's reads at lists' submissions per frame: {:.1} ranges ({:.2} MB) of binds compared with \
         what went up, {:.2} differing ({:.1} bytes), {:.2} of them in the transient pool; not compared: {:.1} asks with \
         no size, {:.1} of what the card writes or of a whole copy, {:.1} wider than {} bytes, {:.2} ranges cut for the \
         card's own memory, {:.2} not readable; differing since the last line, by reader (ranges, not per frame): [{}]; \
         said in full since the start {} (at most {} apart ones of each part between two lines)",
        r[reads::RANGES],
        r[reads::BYTES] / 1e6,
        r[reads::DIFFER],
        r[reads::DIFFER_BYTES],
        r[reads::DIFFER_TRANSIENT],
        r[reads::NO_SIZE],
        r[reads::KIND],
        r[reads::WIDE],
        reads::WIDEST,
        r[reads::OWN],
        r[reads::UNREAD],
        readers.join(", "),
        READS_SAID.lock().unwrap_or_else(|e| e.into_inner()).0.len(),
        reads::SAID_MOST,
    );
    READS_SAID.lock().unwrap_or_else(|e| e.into_inner()).1.clear();
    let settled = std::mem::take(&mut *SETTLED.lock().unwrap_or_else(|e| e.into_inner()));
    let settled: Vec<String> = settled
        .iter()
        .map(|&((part, late, held), n)| {
            format!(
                "{part}, lists submitted {}{}: before their flights landed {}/{}, after and before the next flip {}/{}, by \
                 flip {FOLLOW_FLIPS} {}/{}, not stated {}",
                if late { "after a flip since their recording" } else { "in the frame they were recorded in" },
                if held { ", released parts" } else { "" },
                n[0],
                n[1],
                n[2],
                n[3],
                n[4],
                n[5],
                n[6],
            )
        })
        .collect();
    tracing::debug!(
        "the fed graphics heap's differing ranges settled since the last line (ranges, not per frame), by the first \
         announcement after the submission that covered the first byte of their first run of differing bytes, the \
         same/other bytes as title memory held there at the submission: [{}]; {} differing ranges not followed",
        settled.join("; "),
        UNFOLLOWED.swap(0, Ordering::Relaxed),
    );
}

/// For the frame line, when the heap is fed: per frame, the copies queued
/// and their megabytes by [`Event`], the ranges refused and dropped, and
/// the microseconds announcements held the feed's lock. (What the copy
/// queue was sent, and the submissions put behind it: `crate::host`
/// `copy_line`.)
pub(crate) fn line(frames: f64) {
    let mut c: [u64; 2 * EVENTS + 6] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    for shard in shards() {
        let mut s = shard.lock().unwrap_or_else(|e| e.into_inner());
        for (sum, n) in c.iter_mut().zip(std::mem::replace(&mut s.counts, [0; 2 * EVENTS + 6])) {
            *sum += n;
        }
    }
    if !made() {
        return;
    }
    let n = |v: u64| v as f64 / frames;
    let mb = |v: u64| v as f64 / 1e6 / frames;
    let e = |event: Event| (n(c[2 * event as usize]), mb(c[2 * event as usize + 1]));
    let [w, f, r, k, t, m, p, i, l] = [
        Event::WriteBack,
        Event::Flip,
        Event::TransientRelease,
        Event::TransientKick,
        Event::TransientRetired,
        Event::Material,
        Event::RecordPool,
        Event::InstanceLists,
        Event::Layer,
    ]
    .map(e);
    tracing::debug!(
        "the fed graphics heap per frame: copies queued (MB) at cache write-backs {:.1} ({:.2}), the frame heaps' flip \
         {:.1} ({:.2}), transient releases {:.1} ({:.2}), transient kicks {:.1} ({:.2}), retired transient pages still held at an \
         enqueue {:.1} ({:.2}), the material constants {:.1} \
         ({:.2}), the record pool {:.1} ({:.2}), views' instance lists {:.1} ({:.2}), writes of ours {:.1} ({:.2}); ranges refused in the card's own \
         memory {:.2} ({:.3} MB), dropped before \
         the card buffer was made {:.2} ({:.3} MB); the feed's lock held by announcements {:.0} microseconds; reads of \
         title memory that faulted {:.2}",
        w.0,
        w.1,
        f.0,
        f.1,
        r.0,
        r.1,
        k.0,
        k.1,
        t.0,
        t.1,
        m.0,
        m.1,
        p.0,
        p.1,
        i.0,
        i.1,
        l.0,
        l.1,
        n(c[REFUSED]),
        mb(c[REFUSED + 1]),
        n(c[DROPPED]),
        mb(c[DROPPED + 1]),
        n(c[HELD_US]),
        n(c[FAULTED]),
    );
    lie_line(frames);
}

/// How the copies of the sends since the last line lie in the card buffer
/// ([`lie`]): sends, their copies; of the copies, sorted by where they go
/// in their send and each held against the furthest byte those before it
/// reach, those that begin before it, at it (and of these, those whose
/// upload piece also begins where that copy's ends), within [`LIE_NEAR`]
/// bytes behind it and those bytes, within [`LIE_CLOSE`] and those bytes,
/// and further.
static LIE: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
const LIE_NEAR: u64 = 64;
const LIE_CLOSE: u64 = 4096;

/// Counts how the copies of one send lie in the card buffer ([`LIE`]), for
/// what fewer and larger copies could be: copies that touch are one copy
/// if their upload pieces touch as well; copies with a gap between are one
/// only by a copy that writes the gap too.
fn lie(queued: &[Queued]) {
    let mut order: Vec<&Queued> = queued.iter().collect();
    order.sort_unstable_by_key(|q| q.at);
    let mut counts = [0u64; 10];
    (counts[0], counts[1]) = (1, order.len() as u64);
    // The copy before that reaches furthest.
    let mut reach: Option<&Queued> = None;
    for q in order {
        if let Some(r) = reach {
            let end = r.at + r.len;
            match q.at.checked_sub(end) {
                None => counts[2] += 1,
                Some(0) => {
                    counts[3] += 1;
                    counts[4] += u64::from(q.buffer == r.buffer && q.offset == r.offset + r.len);
                }
                Some(gap) if gap <= LIE_NEAR => (counts[5], counts[6]) = (counts[5] + 1, counts[6] + gap),
                Some(gap) if gap <= LIE_CLOSE => (counts[7], counts[8]) = (counts[7] + 1, counts[8] + gap),
                Some(_) => counts[9] += 1,
            }
            if q.at + q.len <= end {
                continue;
            }
        }
        reach = Some(q);
    }
    for (sum, n) in LIE.iter().zip(counts) {
        sum.fetch_add(n, Ordering::Relaxed);
    }
}

/// Behind [`line`], where sends were counted ([`lie`]).
fn lie_line(frames: f64) {
    let c = LIE.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    if c[0] == 0.0 {
        return;
    }
    tracing::info!(
        "the fed graphics heap's copies by where they lie (CAIPI_CARD_TIMES), per frame: {:.1} sends of {:.1} copies; sorted by where they go in their send, each against the furthest byte those before it reach: {:.1} begin          before it, {:.1} at it ({:.1} of them with their upload pieces touching too), {:.1} within {LIE_NEAR} bytes          behind it ({:.0} bytes between), {:.1} within {LIE_CLOSE} ({:.1} KB between), {:.1} further; the first of          each send and those further make {:.1} blocks",
        c[0],
        c[1],
        c[2],
        c[3],
        c[4],
        c[5],
        c[6],
        c[7],
        c[8] / 1e3,
        c[9],
        c[0] + c[9],
    );
}

/// Whether copies wait for a submission ([`send`]).
pub(crate) fn queued() -> bool {
    QUEUED.load(Ordering::Acquire)
}

/// Drains queued fed-heap copies for submission `number` so `Host::submit`
/// can batch them with disjoint `small_send` copies in one `copy_send` call.
pub(crate) fn take_for_send(number: u64) -> Option<(Vec<Queued>, ID3D12Resource)> {
    let generation;
    let (queued, buffer) = {
        let mut feed = feed();
        QUEUED.store(false, Ordering::Release);
        let mut queued = std::mem::take(&mut feed.queued);
        for q in &queued {
            feed.staging.taken(q.arena, number);
        }
        // The shards' queues too, the generation moved on with them all held
        // (the feed's lock held as well: no announcement of either way is
        // between its count and its queueing).
        generation = take_all(number, &mut queued);
        let heap = feed.heap.as_ref()?;
        (queued, heap.shadow.buffer.clone())
    };
    writers_done(generation);
    if queued.is_empty() {
        return None;
    }
    if crate::cardzones::times() {
        lie(&queued);
    }
    Some((queued, buffer))
}

/// Ahead of host submission `number`'s lists: every copy queued so far goes
/// to the copy queue (`Host::copy_send`), in the order queued, the staging
/// pieces taken by `number`. The submission's queue goes behind them where
/// its lists are sent (`Host::behind_copies`).
pub(crate) fn send(host: &crate::host::Host, number: u64) {
    let generation;
    let (queued, buffer) = {
        let mut feed = feed();
        QUEUED.store(false, Ordering::Release);
        let mut queued = std::mem::take(&mut feed.queued);
        for q in &queued {
            feed.staging.taken(q.arena, number);
        }
        // The shards' queues too, the generation moved on with them all held
        // (the feed's lock held as well: no announcement of either way is
        // between its count and its queueing).
        generation = take_all(number, &mut queued);
        let Some(heap) = &feed.heap else { return };
        (queued, heap.shadow.buffer.clone())
    };
    writers_done(generation);
    if queued.is_empty() {
        return;
    }
    if crate::cardzones::times() {
        lie(&queued);
    }
    let copies: Vec<CopyUp> = queued
        .iter()
        .map(|q| CopyUp {
            class: CopyClass::Heap,
            to: buffer.clone(),
            from: q.buffer.clone(),
            offset: q.offset,
            at: q.at,
            len: q.len,
        })
        .collect();
    host.copy_send(number, &copies);
    // A buffer of its own is kept until this submission has finished (its
    // queue ran behind the copy); an arena's piece by its arena.
    for q in queued {
        if q.arena.is_none() {
            crate::host::retire(q.buffer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_shards_are_half_the_processors_from_eight() {
        assert_eq!(shards_asked(None, 64), 8);
        assert_eq!(shards_asked(Some("x"), 64), 8);
        assert_eq!(shards_asked(Some("0"), 64), 0);
        assert_eq!(shards_asked(Some("12"), 4), 12);
        assert_eq!(shards_asked(Some("99"), 4), MAX_SHARDS);
        for (logical, n) in [(4, 8), (12, 8), (16, 8), (24, 12), (48, 24), (64, 32), (128, 32)] {
            assert_eq!(shards_asked(Some("auto"), logical), n, "{logical} logical processors");
        }
    }

    /// A waiter asleep on a writers' count (as a submission in
    /// [`settle_writers`] with `CAIPI_FEED_SETTLE_PARK`) comes back once
    /// the last writer has finished, and leaves no waiter counted.
    #[test]
    fn a_parked_waiter_is_woken_by_the_last_writer() {
        static WAITERS: WriterWaiters = WriterWaiters(std::sync::atomic::AtomicUsize::new(0));
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        for _ in 0..200 {
            COUNT.store(2, Ordering::SeqCst);
            let writers: Vec<_> = (0..2)
                .map(|_| {
                    std::thread::spawn(|| {
                        std::thread::yield_now();
                        WAITERS.finish(&COUNT, crate::fence::wake_address);
                    })
                })
                .collect();
            WAITERS.wait(&COUNT);
            assert_eq!(COUNT.load(Ordering::SeqCst), 0);
            for w in writers {
                w.join().unwrap();
            }
        }
        assert_eq!(WAITERS.0.load(Ordering::SeqCst), 0);
    }

    /// A mapped write puts each byte at its place in the card buffer, page
    /// by page (no piece read crosses a page), and nothing outside its range.
    #[test]
    fn a_mapped_write_lands_each_byte_at_its_place_page_by_page() {
        let start = 0x7_0000_0000usize;
        let mut card = vec![0u8; 5 << STRIPE_BITS];
        let base = card.as_mut_ptr() as usize;
        let (from, to) = (start + 0x0ff0, start + 3 * 0x1000 + 0x20);
        let mut pieces = Vec::new();
        write_mapped(base, start, from, to, 3, |at, into, n| {
            assert_eq!(at >> STRIPE_BITS, (at + n - 1) >> STRIPE_BITS, "a piece crosses a page");
            assert_eq!(into as usize, base + (at - start));
            pieces.push((at, n));
            for i in 0..n {
                // SAFETY: `into` is the test buffer's range for `[at, at + n)`.
                unsafe { *into.add(i) = ((at + i) % 251) as u8 + 1 };
            }
        });
        assert_eq!(pieces.first().map(|p| p.0), Some(from));
        assert_eq!(pieces.iter().map(|p| p.1).sum::<usize>(), to - from);
        assert_eq!(pieces.len(), 4);
        for (i, &b) in card.iter().enumerate() {
            let at = start + i;
            let want = if (from..to).contains(&at) { (at % 251) as u8 + 1 } else { 0 };
            assert_eq!(b, want, "byte {i:#x}");
        }
    }

    /// A submission's settle waits for a mapped writer that began before
    /// it, and only until that writer has written.
    #[test]
    fn a_submission_waits_for_a_mapped_writer_begun_before_it() {
        use std::sync::mpsc;
        // Another page lock than the test above takes.
        let start = 0x9_0020_0000usize;
        let card = Box::leak(vec![0u8; 1 << STRIPE_BITS].into_boxed_slice());
        let base = card.as_mut_ptr() as usize;
        let (began_tx, began_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let writer = std::thread::spawn(move || {
            write_mapped(base, start, start, start + 64, 5, |_, into, n| {
                began_tx.send(()).unwrap();
                go_rx.recv().unwrap();
                // SAFETY: `into` is the leaked test buffer's range of `n` bytes.
                unsafe { std::ptr::write_bytes(into, 0xab, n) };
            });
        });
        began_rx.recv().unwrap();
        let settled = Arc::new(AtomicBool::new(false));
        let settle = {
            let settled = settled.clone();
            std::thread::spawn(move || {
                settle_writers();
                settled.store(true, Ordering::SeqCst);
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!settled.load(Ordering::SeqCst), "the settle went on with a writer still writing");
        go_tx.send(()).unwrap();
        writer.join().unwrap();
        settle.join().unwrap();
        assert!(settled.load(Ordering::SeqCst));
        // SAFETY: the leaked test buffer, written and no longer shared.
        assert!(unsafe { std::slice::from_raw_parts(base as *const u8, 64) }.iter().all(|&b| b == 0xab));
    }

    /// A queued copy as the order sees it: its number, where it lands on the
    /// card, and the byte it writes (its step, to tell the writes apart).
    #[derive(Clone, Copy, Debug)]
    struct Card {
        seq: u64,
        at: usize,
        len: usize,
        value: u8,
    }

    fn apply(card: &mut [u8], copies: &[Card]) {
        for c in copies {
            card[c.at..c.at + c.len].fill(c.value);
        }
    }

    /// Copies numbered across the feed and three shards in one fixed
    /// interleaving, with overlapping card ranges: the merged queue gives the
    /// card the bytes of the interleaving applied in order, where the queues
    /// taken one after the other (no merge by number) would not.
    #[test]
    fn copies_from_separate_shards_reach_the_card_in_the_order_they_were_numbered() {
        // (queue: 0 the feed, 1..=3 shards; card offset; length)
        let steps: [(usize, usize, usize); 12] = [
            (1, 0, 32),
            (2, 8, 16),
            (0, 4, 8),
            (3, 0, 4),
            (1, 12, 8),
            (2, 0, 64),
            (3, 30, 10),
            (0, 16, 16),
            (1, 31, 1),
            (3, 2, 4),
            (2, 40, 8),
            (1, 44, 20),
        ];
        let mut queues: [Vec<Card>; 4] = Default::default();
        let mut in_order = Vec::new();
        for (step, &(queue, at, len)) in steps.iter().enumerate() {
            let c = Card { seq: next_seq(), at, len, value: step as u8 + 1 };
            queues[queue].push(c);
            in_order.push(c);
        }

        let mut expected = [0u8; 64];
        apply(&mut expected, &in_order);

        let [feed, a, b, c] = queues;
        let mut unmerged = feed.clone();
        unmerged.extend(a.iter().chain(&b).chain(&c).copied());
        let mut naive = [0u8; 64];
        apply(&mut naive, &unmerged);
        assert_ne!(naive, expected, "the steps must overlap so that the order shows");

        let mut drained = feed;
        merge_in_seq(&mut drained, [a, b, c], |c| c.seq);
        assert_eq!(drained.len(), steps.len());
        assert!(drained.windows(2).all(|w| w[0].seq < w[1].seq));
        let values: Vec<u8> = drained.iter().map(|c| c.value).collect();
        assert_eq!(values, (1..=steps.len() as u8).collect::<Vec<_>>());
        let mut card = [0u8; 64];
        apply(&mut card, &drained);
        assert_eq!(card, expected);
    }

    /// Threads numbering their copies under their own shard's lock, as
    /// `written_sharded` does, all to one overlapping range: the merged queue
    /// is in one strictly rising order, keeps each thread's own order, loses
    /// nothing, and leaves on the card the copy numbered last.
    #[test]
    fn copies_numbered_under_shard_locks_on_many_threads_merge_into_one_order() {
        const THREADS: usize = 8;
        const EACH: usize = 2_000;
        let shards: Vec<Mutex<Vec<(Card, usize, usize)>>> = (0..THREADS / 2).map(|_| Mutex::new(Vec::new())).collect();
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let shard = &shards[t % shards.len()];
                s.spawn(move || {
                    for i in 0..EACH {
                        let mut q = shard.lock().unwrap();
                        let c = Card { seq: next_seq(), at: (i % 7) * 2, len: 8, value: (t * 31 + i) as u8 };
                        q.push((c, t, i));
                    }
                });
            }
        });
        let mut queues: Vec<Vec<(Card, usize, usize)>> = shards.into_iter().map(|m| m.into_inner().unwrap()).collect();
        let mut drained = queues.remove(0);
        merge_in_seq(&mut drained, queues, |x| x.0.seq);

        assert_eq!(drained.len(), THREADS * EACH);
        assert!(drained.windows(2).all(|w| w[0].0.seq < w[1].0.seq));
        let mut next = [0usize; THREADS];
        for &(_, t, i) in &drained {
            assert_eq!(i, next[t], "thread {t}'s copies out of its own order");
            next[t] += 1;
        }
        let copies: Vec<Card> = drained.iter().map(|x| x.0).collect();
        let mut card = [0u8; 24];
        apply(&mut card, &copies);
        for (byte, &got) in card.iter().enumerate() {
            let last = copies.iter().filter(|c| (c.at..c.at + c.len).contains(&byte)).max_by_key(|c| c.seq);
            assert_eq!(got, last.map_or(0, |c| c.value), "byte {byte}");
        }
    }
}
