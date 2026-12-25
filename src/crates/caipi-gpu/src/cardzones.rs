//! Where the card's time goes: as zones in the profiler (builds that are
//! its client, `caipi_tracy::ON`), and in any build with
//! `CAIPI_CARD_TIMES` set as sums by what ran, printed with the frame
//! line ([`report`]). Nothing otherwise.
//!
//! A host list recorded while a profiler is connected, or with the sums
//! on, takes a timestamp
//! of the card's clock at its start ([`START`]) and wherever the work
//! recorded into it becomes another kind ([`mark`]): draws into another set of targets, dispatches of
//! another program, work of the layer's own, the title's next render
//! phase ([`title_records`]). Each of these places ends the host's render
//! pass anyway, or follows a call that did. The list's close takes the last
//! one and copies them all into a buffer of the list's that stays mapped.
//!
//! Nothing waits for them. When the list's flight lands
//! ([`landed`], the thread that lands flights) the values are there, and
//! each stretch between two of them goes to the profiler as a zone on the
//! row of the host queue that ran the list, inside a zone for the title's
//! phase where one was named.
//!
//! What a zone's length is: the time between two timestamps on one queue.
//! The card runs both queues at once, so a zone holds whatever the other
//! queue's work took from it.
//! A list holds at most [`limit`] marks; what it records past them is in
//! the last zone.
//!
//! The layer's own lists, those no title list is recorded into, take
//! timestamps the same way ([`layer`]): each is one kind of work under a
//! name of its own, its first timestamp at its start, the last at its
//! close ([`layer_close`]). They are the sends ahead of a submission's
//! lists on the graphics queue (uploads into texture objects, the texture
//! events' uploads, readback objects' bytes,
//! card copies brought up to date, copies between card copies), and among
//! its lists on its queue the title's waits recorded again, the state
//! preludes, the copies back behind the lists, the compare of card copies,
//! and the present's copy. Their marks are kept on the thread that
//! prepares the submission ([`LAYERS`]) and go with its flight
//! ([`layers_sent`]), whose landing lands them in the order the queues ran
//! them ([`layers_landed`]). The time between two lists' zones on a queue
//! is the card idle, or lists that take no timestamps: the copy queue's
//! (below), those of the layer's that are no flight's (the relay's fetch of card
//! copies' pieces, frame generation's), and every list of a submission
//! that was waited for at once, which lands nothing.
//!
//! The copy queue's lists take none. Its timestamps are a query heap of
//! their own kind, and under vkd3d-proton the copy queue is the card's
//! transfer-only queue family where it has one (`device.c`,
//! `VKD3D_QUEUE_FAMILY_TRANSFER`), while the runtime resets and reads a
//! timestamp heap with `vkCmdResetQueryPool` and
//! `vkCmdCopyQueryPoolResults` in the list's own command buffer
//! (`command.c`, `d3d12_command_list_EndQuery`, `_ResolveQueryData`),
//! commands Vulkan allows on graphics and compute queues only. With them
//! on the copy queue's lists the card stopped at the third frame on the
//! NVIDIA driver. What the copy queue costs the host queues is in the time
//! their submissions stand behind a wait for it ([`behind`]).
//!
//! The sums (`CAIPI_CARD_TIMES`, [`times`]): each stretch between two
//! timestamps is added to its mark's name when the list lands, by queue, and
//! the frame line is followed by the heaviest forty. Dispatches go under
//! their program, and with the sums on so do draws, under their pipeline's
//! programs (not their set of targets, the profiler's coarser zones): a
//! timestamp wherever the draws change pipeline. Under vkd3d-proton that
//! does not end its render pass: a timestamp whose index the list has not
//! used yet is written inside the open pass, its reset moved to the list's
//! start (`d3d12_command_list_EndQuery`). A stretch runs to the
//! next mark, so it holds what the title recorded after the work it is
//! named for (clears, copies, barriers) and the layer's own work there.
//! The layer's upscaler is the exception: a mark behind it
//! ([`AFTER_UPSCALER`]) ends its stretch where its work ends.
//! Marks a full list could not take are counted ([`FULL`]): their work is
//! in the stretch of the list's last mark. With the sums on, the time
//! between the end of one list and the start of the next on a queue goes
//! there too ([`BETWEEN`], [`between`]): what no timestamp accounts for.
//! It is told apart by how the next list came to the queue ([`sending`]):
//! between two lists of one submission, which the queue had together;
//! before a submission's first list, the part before the submission was
//! sent, where the queue had nothing to run, and the part after, where it
//! had the list and did not begin it, by the waits the queue was told to
//! make ahead of the submission ([`behind`]: for the copy queue's fence,
//! the other queue's, the relay's fetch), with how long the submission
//! had been sent when the list ahead of it ended: one sent long before
//! did not stand for work that was sent just ahead of it. What else stands where the queue
//! had the list: lists that take no timestamps, the host's own step from
//! one list to the next, and the read-back of the list before, which is
//! behind its last timestamp. That last is measured: one
//! close in [`PROBE_EVERY`] reads its timestamps back twice with a
//! timestamp between, and the report scales what the first took.

use crate::host::HostList;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_READBACK, D3D12_QUERY_HEAP_DESC,
    D3D12_QUERY_HEAP_TYPE_TIMESTAMP, D3D12_QUERY_TYPE_TIMESTAMP, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12GraphicsCommandList, ID3D12QueryHeap,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

/// The mark at the start of a list ([`own`]): what the title records before
/// its first draw or dispatch there (clears, copies, barriers).
pub(crate) const START: &str = "list start, before a draw or dispatch";

/// The mark behind the layer's answer to the title's upscaler dispatch
/// ([`own`]; `crate::dlss`, `crate::fsr`): what the title records from
/// there to its next draw or dispatch (copies, clears, barriers), which
/// the stretches of the upscaler and of the layer's work with it would
/// hold otherwise.
pub(crate) const AFTER_UPSCALER: &str = "the title's work behind its upscaler dispatch";

/// Whether the card's time is summed by what ran (`CAIPI_CARD_TIMES`
/// set and not 0). Public for the title's render phases
/// (`caipi::hooks::render_phases`), named with the sums on too.
pub fn times() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("CAIPI_CARD_TIMES").is_ok_and(|value| !value.is_empty() && value != "0"))
}

/// Whether lists take timestamps at all in this run.
#[inline(always)]
fn on() -> bool {
    caipi_tracy::ON || times()
}

/// Whether a draw is marked by its pipeline and not by its targets.
#[inline(always)]
pub(crate) fn draws_by_pipeline() -> bool {
    times()
}

/// Marks a list keeps: one timestamp each and one at the close. By
/// pipeline a list marks far more often than for the profiler's zones.
fn limit() -> usize {
    if times() { 4095 } else { 255 }
}

/// Marks not taken since the last report because their list was full.
static FULL: AtomicU64 = AtomicU64::new(0);

/// Frames presented since the last report: what the sums are divided by.
/// (The frame line's own count is of its last second only, and the line
/// and the report come every five.)
static FRAMES: AtomicU64 = AtomicU64::new(0);

/// At each frame presented.
#[inline(always)]
pub(crate) fn frame() {
    if times() {
        FRAMES.fetch_add(1, Ordering::Relaxed);
    }
}

thread_local! {
    /// What the title is recording on this thread ([`title_records`]).
    static SCOPE: Cell<Option<&'static str>> = const { Cell::new(None) };
}

/// Says what the title records on this thread from here on (`None`:
/// nothing named), and what was said before: the name of a zone around
/// the work recorded meanwhile. For a hook around a stretch of the
/// title's recording, which puts back what it got.
pub fn title_records(what: Option<&'static str>) -> Option<&'static str> {
    crate::halfrate::scope(what);
    SCOPE.replace(what)
}

/// Whether lists carry the title's phase to the threads that translate
/// them: for the sums by what ran, or for the passes at half rate
/// (`crate::halfrate`), which read their plan from it.
#[inline]
pub(crate) fn scoped() -> bool {
    times() || crate::halfrate::on()
}

/// What the title records on this thread ([`title_records`]) as two words
/// for a list whose calls are written down and translated elsewhere
/// (`list::thin`): its text's address and length, 0 and 0 for nothing
/// named. The text is the title's phase name, made once and never freed.
pub(crate) fn recording_scope() -> (u64, u64) {
    SCOPE.get().map_or((0, 0), |s| (s.as_ptr() as u64, s.len() as u64))
}

/// On the thread that translates a written-down list: what the title
/// recorded there, from the words of [`recording_scope`].
///
/// # Safety
/// `at` and `len` are words [`recording_scope`] gave, or 0 and 0.
pub(crate) unsafe fn translating_scope(at: u64, len: u64) {
    let scope = (at != 0).then(|| {
        // SAFETY: the text of a `&'static str` (the caller's words), which
        // lives for the process and is never written.
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(at as *const u8, len as usize)) }
    });
    crate::halfrate::scope(scope);
    SCOPE.set(scope);
}

/// The timestamps of a list and where they are read.
struct Stamps {
    heap: ID3D12QueryHeap,
    /// Room for the heap's timestamps twice: a close reads them back into
    /// the first half, and a close that measures the read-back
    /// ([`PROBE_EVERY`]) into the second half first.
    back: ID3D12Resource,
    /// `back`, mapped for as long as it lives.
    at: *const u64,
    /// The heap's timestamps: the bytes of half of `back`, over 8.
    count: u32,
}

/// A place in a list where its work became another kind.
struct Mark {
    scope: Option<&'static str>,
    name: Cow<'static, str>,
    /// Draws, dispatches and the layer's own work recorded in its stretch
    /// (with the sums on; [`OnList::calls`]).
    calls: u32,
    /// What those calls asked of the card ([`sized`], [`barrier`]).
    asked: Asked,
}

/// What a stretch's calls asked of the card beyond their count, with the
/// sums on: the dispatches and mesh draws whose size the layer knows (the
/// direct ones, [`sized`]), their thread groups, the threads of those whose
/// group size is known (compute programs), and the barrier calls recorded
/// in the stretch ([`barrier`]), the title's and the layer's waits.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
struct Asked {
    sized: u64,
    groups: u64,
    threads: u64,
    barriers: u64,
}

impl Asked {
    const NONE: Asked = Asked { sized: 0, groups: 0, threads: 0, barriers: 0 };

    fn add(&mut self, other: Asked) {
        self.sized += other.sized;
        self.groups += other.groups;
        self.threads += other.threads;
        self.barriers += other.barriers;
    }
}

#[derive(Default)]
struct Marks {
    stamps: Option<Stamps>,
    /// Mark `i` is at timestamp `i`.
    marks: Vec<Mark>,
    /// Whether this recording takes timestamps: a profiler was connected
    /// at its first mark.
    on: bool,
    /// Timestamps the close copied out (0: none): one for each mark and
    /// the close's.
    closed: usize,
    /// The close measured its read-back ([`PROBE_EVERY`]): one more
    /// timestamp is behind those, taken after a read-back.
    probed: bool,
}

// SAFETY: the pointer is into a mapped buffer the struct owns.
unsafe impl Send for Marks {}

/// A host list's marks.
#[derive(Default)]
pub(crate) struct OnList {
    /// What the last mark was for (0: none since the reset).
    key: AtomicU64,
    /// Calls of [`mark`] since the last mark was taken: the last mark's
    /// draws and dispatches so far (given to it at the next mark or close).
    calls: AtomicU32,
    /// [`Asked`] since the last mark was taken, as [`OnList::calls`].
    sized: AtomicU64,
    groups: AtomicU64,
    threads: AtomicU64,
    barriers: AtomicU64,
    marks: Mutex<Marks>,
}

impl OnList {
    fn marks(&self) -> std::sync::MutexGuard<'_, Marks> {
        self.marks.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// [`Asked`] since the last mark was taken, from here on the next's.
    fn take_asked(&self) -> Asked {
        Asked {
            sized: self.sized.swap(0, Ordering::Relaxed),
            groups: self.groups.swap(0, Ordering::Relaxed),
            threads: self.threads.swap(0, Ordering::Relaxed),
            barriers: self.barriers.swap(0, Ordering::Relaxed),
        }
    }

    /// For a list taken into use again.
    pub(crate) fn reset(&self) {
        if !on() {
            return;
        }
        self.key.store(0, Ordering::Relaxed);
        self.calls.store(0, Ordering::Relaxed);
        self.take_asked();
        let mut m = self.marks();
        m.marks.clear();
        (m.on, m.closed, m.probed) = (false, 0, false);
    }
}

/// A heap of `count` timestamps for a list and its read-back buffer: one
/// for each mark the list may take, the close's, and the one a close that
/// measures its read-back takes.
fn stamps(count: u32) -> Option<Stamps> {
    let device = &crate::host::host()?.device;
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut back: Option<ID3D12Resource> = None;
    let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(count) * 8 * 2,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut at = std::ptr::null_mut();
    // SAFETY: plain object creation; a read-back buffer may stay mapped.
    unsafe {
        device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: count, NodeMask: 0 },
                &mut heap,
            )
            .ok()?;
        device
            .CreateCommittedResource(&readback, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back)
            .ok()?;
        back.as_ref()?.Map(0, None, Some(&mut at)).ok()?;
    }
    crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &readback, back.as_ref()?);
    Some(Stamps { heap: heap?, back: back?, at: at.cast(), count })
}

/// Before work of kind `what` (not 0) is recorded into `list`: a mark
/// named by `name` if the last one was for another kind or under another
/// phase of the title's.
#[inline(always)]
pub(crate) fn mark(list: &HostList, what: u64, name: impl FnOnce() -> Cow<'static, str>) {
    list.mark_raw_cmd();
    if !on() {
        return;
    }
    let scope = SCOPE.get();
    let key = (what ^ scope.map_or(0, |s| (s.as_ptr() as u64).rotate_left(32))) | 1;
    // Stage 3 of the barrier census: a mark at every title barrier's
    // stretch boundary, even for the same kind of work.
    let raw = list.list.as_raw();
    let boundary = crate::audit::census::dag() && crate::audit::census::take_pending(raw);
    if boundary || list.zones.key.load(Ordering::Relaxed) != key {
        let at = marked(&list.list, &list.zones, key, scope, name());
        if let (true, Some(at)) = (boundary, at) {
            crate::audit::census::began(raw, at);
        }
    }
    if times() {
        list.zones.calls.fetch_add(1, Ordering::Relaxed);
    }
}

/// [`mark`] for work of the layer's own, by its name.
#[inline(always)]
pub(crate) fn own(list: &HostList, name: &'static str) {
    mark(list, name.as_ptr() as u64, || Cow::Borrowed(name));
}

/// With the sums on, a dispatch or mesh draw of `groups` thread groups
/// recorded into `list` behind its [`mark`], each group of `threads`
/// threads where the program's size is known: for the sums by program
/// ([`programs_line`]). Nothing otherwise.
#[inline(always)]
pub(crate) fn sized(list: &HostList, groups: [u32; 3], threads: Option<[u32; 3]>) {
    if !times() {
        return;
    }
    let count = |n: [u32; 3]| n.iter().map(|&n| u64::from(n)).product::<u64>();
    let groups = count(groups);
    let zones = &list.zones;
    zones.sized.fetch_add(1, Ordering::Relaxed);
    zones.groups.fetch_add(groups, Ordering::Relaxed);
    if let Some(threads) = threads {
        zones.threads.fetch_add(groups * count(threads), Ordering::Relaxed);
    }
}

/// With the sums on, a barrier call recorded into `list` (the title's
/// barriers and pipeline waits, the layer's waits among them): for the sums
/// by program ([`programs_line`]). Nothing otherwise.
#[inline(always)]
pub(crate) fn barrier(list: &HostList) {
    list.mark_raw_cmd();
    if times() {
        list.zones.barriers.fetch_add(1, Ordering::Relaxed);
    }
}

/// A mark of `zones`, the marks of `list`, open: the mark's index, if one
/// was taken.
fn marked(
    list: &ID3D12GraphicsCommandList,
    zones: &OnList,
    key: u64,
    scope: Option<&'static str>,
    name: Cow<'static, str>,
) -> Option<usize> {
    zones.key.store(key, Ordering::Relaxed);
    let mut m = zones.marks();
    if m.marks.is_empty() {
        m.on = times() || caipi_tracy::connected();
        if m.on && m.stamps.is_none() {
            m.stamps = stamps(limit() as u32 + 2);
            m.on = m.stamps.is_some();
        }
    }
    if !m.on {
        return None;
    }
    if m.marks.len() == limit() {
        FULL.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let at = m.marks.len() as u32;
    if let Some(stamps) = &m.stamps {
        // SAFETY: an open list and its own heap.
        unsafe { list.EndQuery(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, at) };
    }
    // The last mark's stretch ends here: its calls are all counted.
    let calls = zones.calls.swap(0, Ordering::Relaxed);
    let asked = zones.take_asked();
    if let Some(last) = m.marks.last_mut() {
        (last.calls, last.asked) = (calls, asked);
    }
    m.marks.push(Mark { scope, name, calls: 0, asked: Asked::NONE });
    Some(at as usize)
}

/// At the close of `list`, behind everything recorded into it: the last
/// timestamp, and all of them into the list's buffer.
pub(crate) fn close(list: &HostList) {
    if !on() {
        return;
    }
    close_on(&list.list, &list.zones);
}

/// [`close`] of `list`, whose marks are `zones`.
fn close_on(list: &ID3D12GraphicsCommandList, zones: &OnList) {
    let mut m = zones.marks();
    let count = m.marks.len() as u32;
    if !m.on || count == 0 {
        return;
    }
    let calls = zones.calls.swap(0, Ordering::Relaxed);
    let asked = zones.take_asked();
    if let Some(last) = m.marks.last_mut() {
        (last.calls, last.asked) = (calls, asked);
    }
    let Some(stamps) = &m.stamps else {
        return;
    };
    // One close in so many measures what the read-back takes: the same
    // read-back first, into the buffer's second half, and a timestamp
    // behind it. The read-back that counts then takes that timestamp too.
    let probed = times() && PROBES.fetch_add(1, Ordering::Relaxed) % PROBE_EVERY == 0;
    // SAFETY: an open list, its own heap and read-back buffer.
    unsafe {
        list.EndQuery(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, count);
        if probed {
            let half = u64::from(stamps.count) * 8;
            list.ResolveQueryData(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, count + 1, &stamps.back, half);
            list.EndQuery(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, count + 1);
        }
        list.ResolveQueryData(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, count + 1 + u32::from(probed), &stamps.back, 0);
    }
    (m.closed, m.probed) = (count as usize + 1, probed);
}

/// A list's read-back of its timestamps is on the card behind its last
/// timestamp, in the time before the next list ([`between`]). One close in
/// this many measures it, on lists as they come.
const PROBE_EVERY: u64 = 8;

/// The closes since the start, for [`PROBE_EVERY`].
static PROBES: AtomicU64 = AtomicU64::new(0);

/// What the measured read-backs took since the last report, per host queue.
static READ_BACKS: [Mutex<Sum>; 2] =
    [const { Mutex::new(Sum { stretches: 0, ticks: 0, longest: 0, calls: 0, asked: Asked::NONE }) }; 2];

/// A list of the layer's own ([`layer`]), one recording of it: its one
/// mark, the host queue that runs it, and where among its submission's
/// lists it runs.
pub(crate) struct Layer {
    /// The list, for [`layer_close`] to find it by.
    list: usize,
    zones: OnList,
    queue: usize,
    /// Sent to the graphics queue at once, ahead of its submission's
    /// lists; else among them, on the submission's queue.
    ahead: bool,
    /// Among them: before the submission's title list of this place in
    /// the order they run (their number: behind all of them). Set by
    /// [`layers_before`].
    at: Option<usize>,
    /// Sent ahead: how it was sent, a submission of its own. Among the
    /// submission's lists, it is sent as they are.
    sent: Sending,
}

thread_local! {
    /// The layer's own lists recorded on this thread for the submission
    /// it prepares, in the order they were closed ([`layers_sent`] takes
    /// them).
    static LAYERS: RefCell<Vec<Layer>> = const { RefCell::new(Vec::new()) };
}

/// Layers whose runs were read, or will not be: their timestamps are
/// used again by the next [`layer`].
static SPARE: Mutex<Vec<Layer>> = Mutex::new(Vec::new());

/// At the start of `list`, a list of the layer's own, open and recorded
/// while a submission is prepared on this thread (or, the present's copy,
/// right before it): its first timestamp, under `name`. `ahead`: the list
/// goes to the graphics queue at once, ahead of the submission's lists;
/// else it runs among them. [`layer_close`] takes its last.
pub(crate) fn layer(list: &ID3D12GraphicsCommandList, ahead: bool, name: &'static str) {
    if !on() || !(times() || caipi_tracy::connected()) {
        return;
    }
    let spare = SPARE.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let mut layer = match spare {
        Some(layer) => layer,
        None => {
            // One mark, the close's, and a measured read-back's.
            let Some(stamps) = stamps(3) else {
                return;
            };
            let zones = OnList::default();
            zones.marks().stamps = Some(stamps);
            Layer { list: 0, zones, queue: 0, ahead: false, at: None, sent: Sending::default() }
        }
    };
    layer.zones.reset();
    (layer.list, layer.queue, layer.ahead, layer.at) = (list.as_raw() as usize, crate::queues::GRAPHICS, ahead, None);
    layer.sent = Sending::default();
    let _ = marked(list, &layer.zones, name.as_ptr() as u64 | 1, None, Cow::Borrowed(name));
    LAYERS.with(|l| l.borrow_mut().push(layer));
}

/// Before `list`, a list of the layer's own that [`layer`] began, is
/// closed: [`close`] for it.
pub(crate) fn layer_close(list: &ID3D12GraphicsCommandList) {
    if !on() {
        return;
    }
    let at = list.as_raw() as usize;
    LAYERS.with(|layers| {
        if let Some(layer) = layers.borrow_mut().iter_mut().rev().find(|x| x.list == at && x.zones.marks().closed == 0) {
            close_on(list, &layer.zones);
            // (A send ahead goes to its queue right after its close.)
            if layer.ahead
                && times()
                && let Some(host) = crate::host::host()
            {
                layer.sent = Sending::now(host, crate::queues::GRAPHICS);
            }
        }
    });
}

/// A wait a host queue was told to make before it runs what is sent to it
/// from then on ([`behind`]): for the copy queue's fence.
pub(crate) const WAIT_COPY: u8 = 1;
/// For the other host queue's fence.
pub(crate) const WAIT_OTHER: u8 = 2;
/// The compute queue's, for the relay's fetch of card copies.
pub(crate) const WAIT_FETCH: u8 = 4;

/// The waits (`WAIT_`) put on each host queue since a submission's first
/// lists were last sent to it.
static WAITS: [AtomicU8; 2] = [const { AtomicU8::new(0) }; 2];

/// Host queue `queue` was told to make the wait `what` (a `WAIT_`): the
/// next submission sent to it stands behind it. With the sums on only.
pub(crate) fn behind(queue: usize, what: u8) {
    if times() {
        WAITS[queue].fetch_or(what, Ordering::Relaxed);
    }
}

/// What a submission stood behind, for the report: the waits `behind`
/// (`WAIT_` bits) put on its queue ahead of it.
fn behind_name(behind: u8) -> &'static str {
    match behind {
        0 => "no wait put on the queue",
        WAIT_COPY => "behind a wait for the copy queue",
        WAIT_OTHER => "behind a wait for the other queue",
        WAIT_FETCH => "behind a wait for the relay's fetch",
        _ => "behind waits of several kinds",
    }
}

/// How lists came to their queue: the submission they were sent as, by a
/// number of its own (0: none taken); what the queue's clock read before
/// the call that sent its first lists (0: not read); and the waits put on
/// the queue ahead of them (`WAIT_` bits).
#[derive(Clone, Copy, Default)]
pub(crate) struct Sending {
    submission: u64,
    clock: u64,
    behind: u8,
}

impl Sending {
    /// A submission about to go to host queue `queue`.
    fn now(host: &crate::host::Host, queue: usize) -> Self {
        static SUBMISSIONS: AtomicU64 = AtomicU64::new(0);
        Sending {
            submission: SUBMISSIONS.fetch_add(1, Ordering::Relaxed) + 1,
            clock: host.queue_clock(queue).map_or(0, |(now, _)| now),
            behind: WAITS[queue].swap(0, Ordering::Relaxed),
        }
    }
}

thread_local! {
    /// How the submission this thread prepares was sent, from its first
    /// lists' send on.
    static SENT: Cell<Sending> = const { Cell::new(Sending { submission: 0, clock: 0, behind: 0 }) };
}

/// Before lists of the submission this thread prepares go to host queue
/// `queue`: noted at the first of them, for the time between lists
/// ([`between`]). With the sums on only.
pub(crate) fn sending(host: &crate::host::Host, queue: usize) {
    if !times() {
        return;
    }
    if SENT.get().submission == 0 {
        SENT.set(Sending::now(host, queue));
    } else {
        // A wait put between a submission's sends holds lists inside it,
        // not the next submission.
        WAITS[queue].store(0, Ordering::Relaxed);
    }
}

/// What [`sending`] noted for the submission this thread prepared, for its
/// flight, which lands its lists with it ([`landed`]).
pub(crate) fn sent_at() -> Sending {
    SENT.take()
}

/// In a submission's preparing on host queue `queue`, once the lists of
/// the layer's own that run before its title list of place `run` (in the
/// order they run) are recorded: those not placed yet are placed there.
pub(crate) fn layers_before(run: usize, queue: usize) {
    if !on() {
        return;
    }
    LAYERS.with(|layers| {
        for layer in layers.borrow_mut().iter_mut().filter(|x| !x.ahead && x.at.is_none()) {
            (layer.at, layer.queue) = (Some(run), queue);
        }
    });
}

/// At the end of a submission's preparing on host queue `queue`, with
/// `runs` title lists: the lists of the layer's own it recorded, those not
/// placed yet behind every title list, in the order the queues run them
/// (the sends ahead first). For its flight, which lands them
/// ([`layers_landed`]).
pub(crate) fn layers_sent(runs: usize, queue: usize) -> Vec<Layer> {
    if !on() {
        return Vec::new();
    }
    layers_before(runs, queue);
    let mut layers = LAYERS.with(|l| std::mem::take(&mut *l.borrow_mut()));
    layers.sort_by_key(|l| (l.at.unwrap_or(0), !l.ahead));
    layers
}

/// At the end of a submission waited for at once, once it has run: the
/// lists of the layer's own it recorded are not read, as its title lists
/// are not.
pub(crate) fn layers_unread() {
    if !on() {
        return;
    }
    SENT.take();
    let layers = LAYERS.with(|l| std::mem::take(&mut *l.borrow_mut()));
    SPARE.lock().unwrap_or_else(|e| e.into_inner()).extend(layers);
}

/// As a flight lands, before its title list of place `run` in the order
/// they ran (`usize::MAX`: behind the last): its lists of the layer's own
/// that ran before it ([`layers_sent`]), each as [`landed`] lands a list.
/// `sent`: the flight's [`sent_at`].
pub(crate) fn layers_landed(layers: &mut Vec<Layer>, run: usize, sent: Sending) {
    if layers.is_empty() {
        return;
    }
    let n = layers.iter().take_while(|l| l.at.unwrap_or(0) <= run).count();
    let done: Vec<Layer> = layers.drain(..n).collect();
    for layer in &done {
        landed_on(layer.queue, &layer.zones, if layer.ahead { layer.sent } else { sent }, None);
    }
    SPARE.lock().unwrap_or_else(|e| e.into_inner()).extend(done);
}

/// A host queue's row in the profiler, and when the profiler was last told
/// what the queue's clock reads.
struct Row {
    row: caipi_tracy::CardRow,
    synced: Mutex<std::time::Instant>,
}

/// Host queue `queue`'s row, made at its first use; the profiler is told
/// the clock's reading again every second.
fn row(queue: usize) -> Option<&'static caipi_tracy::CardRow> {
    static ROWS: [OnceLock<Option<Row>>; 2] = [const { OnceLock::new() }; 2];
    let host = crate::host::host()?;
    let row = ROWS[queue]
        .get_or_init(|| {
            let made = host.queue_clock(queue).and_then(|(now, hz)| {
                let name = ["card: graphics queue", "card: compute queue"][queue];
                caipi_tracy::CardRow::new(name, now as i64, (1e9 / hz.max(1) as f64) as f32)
            });
            if made.is_none() {
                tracing::warn!(queue, "card time zones: none for this queue; its clock could not be read against ours");
            }
            made.map(|row| Row { row, synced: Mutex::new(std::time::Instant::now()) })
        })
        .as_ref()?;
    let mut synced = row.synced.lock().unwrap_or_else(|e| e.into_inner());
    if synced.elapsed().as_secs() >= 1
        && let Some((now, _)) = host.queue_clock(queue)
    {
        row.row.sync(now as i64);
        *synced = std::time::Instant::now();
    }
    Some(&row.row)
}

/// After the card ran `list` on host queue `queue`, lists in the order it
/// ran them: the list's zones, to the profiler. `sent`: how the list's
/// submission was sent ([`sent_at`]).
pub(crate) fn landed(queue: usize, list: &HostList, sent: Sending) {
    if !on() {
        return;
    }
    landed_on(queue, &list.zones, sent, Some(list.list.as_raw()));
}

/// [`landed`] for a list whose marks are `zones`; `title`: a title host
/// list's (for stage 3 of the barrier census), `None` the layer's own.
fn landed_on(queue: usize, zones: &OnList, sent: Sending, title: Option<*mut std::ffi::c_void>) {
    let m = zones.marks();
    let Some(stamps) = m.stamps.as_ref().filter(|_| m.closed == m.marks.len() + 1) else {
        return;
    };
    // SAFETY: the mapped buffer the list's run copied `closed` timestamps
    // into; the run is over.
    let t = unsafe { std::slice::from_raw_parts(stamps.at, m.closed + usize::from(m.probed)) };
    if crate::audit::census::dag() {
        match title {
            Some(list) => crate::audit::census::landed(queue, list, t, m.closed),
            None => crate::audit::census::landed_layer(queue, &m.marks[0].name, t[0], t[m.closed - 1]),
        }
    }
    if times() {
        sum(queue, &m.marks, t);
        traced(queue, &m.marks, t);
        // The list's end: its close, or behind the read-back a close that
        // measured it took first, so that the time to the next list holds
        // one read-back as any list's does.
        let mut end = t[m.closed - 1];
        if m.probed {
            READ_BACKS[queue].lock().unwrap_or_else(|e| e.into_inner()).add(t[m.closed].saturating_sub(end));
            end = end.max(t[m.closed]);
        }
        SPANS[queue].lock().unwrap_or_else(|e| e.into_inner()).spans.push(Span {
            start: t[0],
            end,
            sent,
            last: m.marks[m.marks.len() - 1].name.clone(),
        });
    }
    if !caipi_tracy::ON || !caipi_tracy::connected() {
        return;
    }
    let Some(row) = row(queue) else {
        return;
    };
    let same = |a: Option<&str>, b: Option<&str>| a.map(str::as_ptr) == b.map(str::as_ptr);
    let mut i = 0;
    while i < m.marks.len() {
        let scope = m.marks[i].scope;
        let end = (i + 1..m.marks.len()).find(|&j| !same(m.marks[j].scope, scope)).unwrap_or(m.marks.len());
        if let Some(scope) = scope {
            row.begin(scope, t[i] as i64);
        }
        for k in i..end {
            row.begin(&m.marks[k].name, t[k] as i64);
            row.end(t[k + 1] as i64);
        }
        if scope.is_some() {
            row.end(t[end] as i64);
        }
        i = end;
    }
}

/// What the card's time by what ran holds of one kind of work on one queue
/// since the last report: its stretches, their ticks, the longest one's.
#[derive(Default, Clone, Copy)]
struct Sum {
    stretches: u64,
    ticks: u64,
    longest: u64,
    /// Draws, dispatches and the layer's own work in the stretches.
    calls: u64,
    /// What those calls asked of the card ([`Asked`]).
    asked: Asked,
}

/// [`Sum`]s by mark name, per host queue.
static SUMS: [Mutex<Option<std::collections::HashMap<String, Sum>>>; 2] = [const { Mutex::new(None) }; 2];

/// [`Sum`]s by mark name under each of the title's render phases (`None`:
/// no phase named), per host queue: the programs of a phase
/// ([`programs_line`]).
type PhasePrograms = std::collections::HashMap<Option<&'static str>, std::collections::HashMap<String, Sum>>;
static PHASE_PROGRAMS: [Mutex<Option<PhasePrograms>>; 2] = [const { Mutex::new(None) }; 2];

/// What kind of work a mark's name is ([`kind_of`]), for the sums by kind
/// and by the title's phase ([`kinds_line`], [`phases_line`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// Draws of a pipeline with a mesh stage (the title's meshlets).
    MeshDraws,
    /// Draws of a pipeline with a vertex stage.
    VertexDraws,
    /// Dispatches.
    Dispatches,
    /// The layer's own work (`layer: ...`).
    Layer,
    /// What the title records outside draws and dispatches: before a
    /// list's first ([`START`]) and behind its upscaler ([`AFTER_UPSCALER`]).
    TitleOther,
}

impl Kind {
    const ALL: [Kind; 5] = [Kind::MeshDraws, Kind::VertexDraws, Kind::Dispatches, Kind::Layer, Kind::TitleOther];

    fn name(self) -> &'static str {
        match self {
            Kind::MeshDraws => "draws with a mesh stage",
            Kind::VertexDraws => "draws with a vertex stage",
            Kind::Dispatches => "dispatches",
            Kind::Layer => "the layer's own work",
            Kind::TitleOther => "the title's work outside draws and dispatches (clears, copies, barriers)",
        }
    }
}

/// The kind of work of a mark named `name` ([`pipeline`], [`own`]).
fn kind_of(name: &str) -> Kind {
    if let Some(programs) = name.strip_prefix(DRAWS) {
        // A program named by the names file is `name [stage hash]`.
        let mesh = programs.split(" + ").any(|p| p.starts_with("mesh ") || p.contains("[mesh "));
        return if mesh { Kind::MeshDraws } else { Kind::VertexDraws };
    }
    if name == "draws" {
        return Kind::VertexDraws;
    }
    if name.starts_with("layer: ") {
        return Kind::Layer;
    }
    if name == START || name == AFTER_UPSCALER {
        return Kind::TitleOther;
    }
    // A pipeline's work without a draws prefix is a dispatch's
    // (`compute <hash>`, `dispatches`).
    Kind::Dispatches
}

/// What the stretches under one of the title's render phases hold, by
/// [`Kind`]: ticks, stretches and calls.
#[derive(Default, Clone, Copy)]
struct PhaseSum {
    ticks: [u64; 5],
    stretches: [u64; 5],
    calls: [u64; 5],
}

/// [`PhaseSum`]s by the phase's name (`None`: no phase named), per host queue.
static PHASES: [Mutex<Option<std::collections::HashMap<Option<&'static str>, PhaseSum>>>; 2] =
    [const { Mutex::new(None) }; 2];

/// Adds a landed list's stretches to the sums of `queue`.
fn sum(queue: usize, marks: &[Mark], t: &[u64]) {
    let mut sums = SUMS[queue].lock().unwrap_or_else(|e| e.into_inner());
    let sums = sums.get_or_insert_with(Default::default);
    let mut phases = PHASES[queue].lock().unwrap_or_else(|e| e.into_inner());
    let phases = phases.get_or_insert_with(Default::default);
    let mut programs = PHASE_PROGRAMS[queue].lock().unwrap_or_else(|e| e.into_inner());
    let programs = programs.get_or_insert_with(Default::default);
    for (k, mark) in marks.iter().enumerate() {
        let ticks = t[k + 1].saturating_sub(t[k]);
        let name = mark.name.as_ref();
        let s = match sums.get_mut(name) {
            Some(s) => s,
            None => sums.entry(name.to_owned()).or_default(),
        };
        s.stretch(ticks, mark);
        let of_phase = programs.entry(mark.scope).or_default();
        let s = match of_phase.get_mut(name) {
            Some(s) => s,
            None => of_phase.entry(name.to_owned()).or_default(),
        };
        s.stretch(ticks, mark);
        // (`CAIPI_RECORD_READ`; off, one load.)
        crate::recordread::stretch(queue, &mark.name, ticks, mark.calls, mark.asked.threads);
        let kind = kind_of(&mark.name) as usize;
        let p = phases.entry(mark.scope).or_default();
        p.ticks[kind] += ticks;
        p.stretches[kind] += 1;
        p.calls[kind] += u64::from(mark.calls);
    }
}

/// The file of `CAIPI_CARD_TRACE` ([`traced`]).
struct Trace {
    out: std::io::BufWriter<std::fs::File>,
    names: std::collections::HashMap<String, u16>,
}

/// With the sums on and `CAIPI_CARD_TRACE=<file>`: every stretch of every
/// landed list goes into the file with its place on the card's clock, for
/// questions a sum over seconds cannot answer (what a slow frame holds that
/// its neighbours do not). Little endian records, each behind a byte:
/// 1, a name: number `u16`, length `u16`, text; 2, a list: queue `u8`,
/// the clock's ticks a second `u64`, stretches `u16`, first timestamp
/// `u64`, then per stretch name `u16`, phase `u16` (0: none), calls `u16`,
/// barriers `u16`, thread groups `u32`, ticks `u32`.
fn traced(queue: usize, marks: &[Mark], t: &[u64]) {
    use std::io::Write;
    static TRACE: OnceLock<Option<Mutex<Trace>>> = OnceLock::new();
    let Some(trace) = TRACE.get_or_init(|| {
        let path = std::env::var_os("CAIPI_CARD_TRACE").filter(|p| !p.is_empty() && *p != *"0")?;
        let file = std::fs::File::create(&path)
            .inspect_err(|e| tracing::warn!("CAIPI_CARD_TRACE: {} not made: {e}", path.to_string_lossy()))
            .ok()?;
        tracing::info!("CAIPI_CARD_TRACE: every stretch of the card's work goes into {}", path.to_string_lossy());
        Some(Mutex::new(Trace { out: std::io::BufWriter::with_capacity(1 << 20, file), names: Default::default() }))
    }) else {
        return;
    };
    static HZ: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    if HZ[queue].load(Ordering::Relaxed) == 0 {
        let hz = crate::host::host_if_initialized().and_then(|h| h.queue_clock(queue)).map_or(0, |(_, hz)| hz);
        HZ[queue].store(hz, Ordering::Relaxed);
    }
    let mut trace = trace.lock().unwrap_or_else(|e| e.into_inner());
    let Trace { out, names } = &mut *trace;
    let mut rows = Vec::with_capacity(20 + marks.len() * 16);
    rows.push(2u8);
    rows.push(queue as u8);
    rows.extend(HZ[queue].load(Ordering::Relaxed).to_le_bytes());
    rows.extend((marks.len() as u16).to_le_bytes());
    rows.extend(t[0].to_le_bytes());
    let mut number = |name: &str| match names.get(name) {
        Some(&n) => n,
        None => {
            // (Past 65,535 names all others are the last.)
            let n = u16::try_from(names.len() + 1).unwrap_or(u16::MAX);
            names.insert(name.to_owned(), n);
            let _ = out
                .write_all(&[1])
                .and_then(|()| out.write_all(&n.to_le_bytes()))
                .and_then(|()| out.write_all(&(name.len() as u16).to_le_bytes()))
                .and_then(|()| out.write_all(name.as_bytes()));
            n
        }
    };
    for (k, mark) in marks.iter().enumerate() {
        rows.extend(number(&mark.name).to_le_bytes());
        rows.extend(mark.scope.map_or(0, &mut number).to_le_bytes());
        rows.extend((mark.calls.min(65535) as u16).to_le_bytes());
        rows.extend((mark.asked.barriers.min(65535) as u16).to_le_bytes());
        rows.extend((mark.asked.groups.min(u64::from(u32::MAX)) as u32).to_le_bytes());
        rows.extend((t[k + 1].saturating_sub(t[k]).min(u64::from(u32::MAX)) as u32).to_le_bytes());
    }
    let _ = out.write_all(&rows);
}

/// The bounds of the buckets of [`kinds_line`], by how long a kind's
/// stretch is on average, in microseconds: under the first, between
/// neighbours, over the last.
const STRETCH_US: [f64; 4] = [10.0, 50.0, 200.0, 1000.0];

/// The bucket of [`STRETCH_US`] a stretch of `us` on average is in.
fn bucket(us: f64) -> usize {
    STRETCH_US.iter().position(|&b| us < b).unwrap_or(STRETCH_US.len())
}

/// The names of the buckets of [`STRETCH_US`].
fn bucket_name(b: usize) -> String {
    match b {
        0 => format!("under {} µs", STRETCH_US[0]),
        b if b == STRETCH_US.len() => format!("over {} µs", STRETCH_US[b - 1]),
        b => format!("{}-{} µs", STRETCH_US[b - 1], STRETCH_US[b]),
    }
}

/// The line of all the kinds of work, by [`Kind`] and by how long their
/// stretches are on average ([`bucket`]): `sums` as (ms a frame, stretches
/// a frame, calls a frame, kind) over every mark name, not only the
/// heaviest forty.
fn kinds_line(sums: &[(f64, f64, f64, Kind)], frames: f64) -> String {
    let mut by_kind = [(0.0f64, 0usize, 0.0f64, 0.0f64); 5];
    let mut by_size = [(0.0f64, 0usize, 0.0f64); STRETCH_US.len() + 1];
    for &(ms, stretches, calls, kind) in sums {
        let k = &mut by_kind[kind as usize];
        (k.0, k.1, k.2, k.3) = (k.0 + ms, k.1 + 1, k.2 + stretches, k.3 + calls);
        let b = &mut by_size[bucket(if stretches > 0.0 { ms * 1000.0 / stretches } else { 0.0 })];
        (b.0, b.1, b.2) = (b.0 + ms, b.1 + 1, b.2 + stretches);
    }
    let kinds: Vec<String> = Kind::ALL
        .iter()
        .map(|&kind| {
            let (ms, n, stretches, calls) = by_kind[kind as usize];
            let each = if calls > 0.0 { ms * 1000.0 / calls } else { 0.0 };
            format!(
                "{} {ms:.2} ms in {n} kinds, {stretches:.0} stretches and {calls:.0} calls a frame ({each:.1} µs a call)",
                kind.name()
            )
        })
        .collect();
    let sizes: Vec<String> = by_size
        .iter()
        .enumerate()
        .map(|(b, &(ms, n, stretches))| format!("{} {ms:.2} ms in {n} kinds, {stretches:.0} stretches a frame", bucket_name(b)))
        .collect();
    format!(
        "the card's time by kind of work (CAIPI_CARD_TIMES), per frame over {frames:.0} frames, all the kinds of both queues: \
         {}; by a kind's stretch on average: {}",
        kinds.join("; "),
        sizes.join("; ")
    )
}

/// The line of the card's time by the title's render phase: `phases` as
/// (phase, ms a frame by [`Kind`], calls a frame by [`Kind`]), heaviest first.
fn phases_line(phases: &mut [(Option<&'static str>, [f64; 5], [f64; 5])], frames: f64) -> String {
    phases.sort_by(|a, b| b.1.iter().sum::<f64>().total_cmp(&a.1.iter().sum::<f64>()));
    let rows: Vec<String> = phases
        .iter()
        .map(|(phase, ms, calls)| {
            let parts: Vec<String> = Kind::ALL
                .iter()
                .filter(|&&k| ms[k as usize] >= 0.005)
                .map(|&k| {
                    let short = match k {
                        Kind::MeshDraws => "mesh draws",
                        Kind::VertexDraws => "vertex draws",
                        Kind::Dispatches => "dispatches",
                        Kind::Layer => "layer",
                        Kind::TitleOther => "other",
                    };
                    format!("{short} {:.2} ms in {:.0} calls", ms[k as usize], calls[k as usize])
                })
                .collect();
            format!("{} {:.2} ms ({})", phase.unwrap_or("no phase named"), ms.iter().sum::<f64>(), parts.join(", "))
        })
        .collect();
    format!(
        "the card's time by the title's render phase (CAIPI_CARD_TIMES), per frame over {frames:.0} frames, both queues: {}",
        rows.join("; ")
    )
}

/// A program's row in [`programs_line`] (a mark name's under one phase),
/// each a frame: its time in ms, its stretches and calls, and what they
/// asked ([`Asked`]).
#[derive(Default, Clone, Copy, Debug)]
struct ProgramRow {
    ms: f64,
    stretches: f64,
    calls: f64,
    sized: f64,
    groups: f64,
    threads: f64,
    barriers: f64,
}

impl ProgramRow {
    fn add(&mut self, other: ProgramRow) {
        self.ms += other.ms;
        self.stretches += other.stretches;
        self.calls += other.calls;
        self.sized += other.sized;
        self.groups += other.groups;
        self.threads += other.threads;
        self.barriers += other.barriers;
    }
}

/// The phases [`programs_line`] lists, heaviest first.
const PHASES_LISTED: usize = 8;

/// The programs it lists of a phase: the heaviest, at most this many, until
/// they hold [`PROGRAMS_SHARE`] of the phase's time.
const PROGRAMS_LISTED: usize = 40;

/// How many kinds the line by what ran names: forty, or six hundred, which
/// is all of them, with `CAIPI_CARD_TIMES=all`.
fn kinds_listed() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| if std::env::var("CAIPI_CARD_TIMES").is_ok_and(|v| v.trim().eq_ignore_ascii_case("all")) { 600 } else { 40 })
}
const PROGRAMS_SHARE: f64 = 0.9;

/// The bounds of [`programs_line`]'s buckets of a phase's dispatches, by
/// the threads of a direct call of their program on average: under the
/// first, between neighbours, over the last. (An RTX 3090 holds about
/// 126,000 threads at once; one of 2,048 fills under a fiftieth of it.)
const THREADS_A_CALL: [f64; 3] = [2048.0, 16384.0, 131072.0];

/// The line of the programs of the heaviest of the title's render phases
/// ([`PHASES_LISTED`]): `phases` as (phase, its programs as rows), each
/// phase with its barrier calls and its dispatches by threads a call
/// ([`THREADS_A_CALL`]), then its heaviest programs ([`PROGRAMS_LISTED`]).
fn programs_line(phases: &mut [(Option<&'static str>, Vec<(String, ProgramRow)>)], frames: f64) -> String {
    let total = |rows: &[(String, ProgramRow)]| rows.iter().map(|(_, r)| r.ms).sum::<f64>();
    phases.sort_by(|a, b| total(&b.1).total_cmp(&total(&a.1)));
    let listed: Vec<String> = phases
        .iter_mut()
        .take(PHASES_LISTED)
        .map(|(phase, rows)| {
            rows.sort_by(|a, b| b.1.ms.total_cmp(&a.1.ms));
            let ms = total(rows);
            let barriers: f64 = rows.iter().map(|(_, r)| r.barriers).sum();
            // Dispatches by threads a direct call, and those of no known size.
            let mut by_threads = [(0.0f64, 0.0f64); THREADS_A_CALL.len() + 1];
            let mut no_size = (0.0f64, 0.0f64);
            for (_, r) in rows.iter().filter(|(name, _)| kind_of(name) == Kind::Dispatches) {
                if r.sized > 0.0 && r.threads > 0.0 {
                    let each = r.threads / r.sized;
                    let b = &mut by_threads[THREADS_A_CALL.iter().position(|&t| each < t).unwrap_or(THREADS_A_CALL.len())];
                    (b.0, b.1) = (b.0 + r.ms, b.1 + r.calls);
                } else {
                    (no_size.0, no_size.1) = (no_size.0 + r.ms, no_size.1 + r.calls);
                }
            }
            let sizes: Vec<String> = by_threads
                .iter()
                .enumerate()
                .map(|(b, &(ms, calls))| {
                    let name = match b {
                        0 => format!("under {}", THREADS_A_CALL[0]),
                        b if b == THREADS_A_CALL.len() => format!("over {}", THREADS_A_CALL[b - 1]),
                        b => format!("{}-{}", THREADS_A_CALL[b - 1], THREADS_A_CALL[b]),
                    };
                    format!("{name} {ms:.2} ms in {calls:.0} calls")
                })
                .chain(std::iter::once(format!("size not known {:.2} ms in {:.0} calls", no_size.0, no_size.1)))
                .collect();
            let mut held = 0.0;
            let programs: Vec<String> = rows
                .iter()
                .take_while(|(_, r)| {
                    let take = held < ms * PROGRAMS_SHARE;
                    held += r.ms;
                    take
                })
                .take(PROGRAMS_LISTED)
                .map(|(name, r)| {
                    let each = if r.calls > 0.0 { r.ms * 1000.0 / r.calls } else { 0.0 };
                    let mut text = format!("{name} {:.3} ({:.1} stretches, {:.1} calls, {each:.1} µs a call", r.ms, r.stretches, r.calls);
                    if r.sized > 0.0 {
                        text += &format!(", {:.0} groups", r.groups / r.sized);
                        if r.threads > 0.0 {
                            text += &format!(" and {:.0} threads", r.threads / r.sized);
                        }
                        text += " a direct call";
                    }
                    if r.calls - r.sized >= 0.05 && kind_of(name) != Kind::Layer {
                        text += &format!(", {:.1} calls of no known size", r.calls - r.sized);
                    }
                    if r.barriers >= 0.05 {
                        text += &format!(", {:.1} barrier calls", r.barriers);
                    }
                    text + ")"
                })
                .collect();
            format!(
                "{} {ms:.2} ms in {} programs, {barriers:.1} barrier calls; its dispatches by threads a direct call on \
                 average: {}; its heaviest programs: {}",
                phase.unwrap_or("no phase named"),
                rows.len(),
                sizes.join(", "),
                programs.join("; ")
            )
        })
        .collect();
    format!(
        "the card's time by program in the title's heaviest render phases (CAIPI_CARD_TIMES), per frame over {frames:.0} \
         frames, both queues; a program as ms (stretches, calls, µs a call, thread groups and threads a direct call, \
         barrier calls): {}",
        listed.join(" || ")
    )
}

/// The name of the time on a queue between its lists ([`between`]).
const BETWEEN: &str = "between lists";

/// A list landed on a host queue: its first and last timestamp, how it was
/// sent, and the name of its last mark.
struct Span {
    start: u64,
    end: u64,
    sent: Sending,
    last: Cow<'static, str>,
}

/// A host queue's lists landed since the last report, and of those before
/// the one that reached furthest: its last timestamp, its last mark and
/// its submission.
struct Spans {
    spans: Vec<Span>,
    reach: u64,
    last: Cow<'static, str>,
    submission: u64,
}

/// [`Spans`] per host queue.
static SPANS: [Mutex<Spans>; 2] =
    [const { Mutex::new(Spans { spans: Vec::new(), reach: 0, last: Cow::Borrowed(""), submission: 0 }) }; 2];

/// The time on a host queue that no landed list's timestamps cover
/// ([`between`]).
#[derive(Default)]
struct Gaps {
    all: Sum,
    /// Between two lists of one submission.
    inside: Sum,
    /// Before a submission's first list, until the submission was sent:
    /// the queue had nothing to run.
    unsent: Sum,
    /// Before a submission's first list, from when it was sent; and by the
    /// waits put on the queue ahead of the submission (`WAIT_` bits).
    sent: Sum,
    sent_behind: [Sum; 8],
    /// Of `sent_behind`, the stretches before a submission sent less than
    /// [`SENT_LATE_MS`] before the list ahead of it ended, or after: what
    /// the queue was told to wait for may still have been running.
    sent_late: [Sum; 8],
    /// By the same waits: how long a submission had been sent when the
    /// list ahead of it ended, of those sent before that.
    sent_lead: [Sum; 8],
    /// Before a submission's first list, when it was sent not read.
    unknown: Sum,
    /// `inside` and `sent`, by the last kind of work before the stretch.
    after: std::collections::HashMap<String, Sum>,
}

impl Sum {
    fn add(&mut self, ticks: u64) {
        if ticks > 0 {
            self.stretches += 1;
            self.ticks += ticks;
            self.longest = self.longest.max(ticks);
        }
    }

    /// A stretch of `ticks` behind `mark`, with its calls ([`sum`]).
    fn stretch(&mut self, ticks: u64, mark: &Mark) {
        self.stretches += 1;
        self.ticks += ticks;
        self.longest = self.longest.max(ticks);
        self.calls += u64::from(mark.calls);
        self.asked.add(mark.asked);
    }
}

/// A submission sent less than this before the list ahead of it ended is
/// counted apart ([`Gaps`]): the copies and the other queue's work it was
/// put behind are sent just ahead of it, and take about this long or less.
const SENT_LATE_MS: u64 = 1;

/// The time on host queue `queue` since the last report that no landed
/// list's timestamps cover: each stretch from the end of one list to the
/// start of the next, in the order of their timestamps, by how the next
/// came to the queue ([`Gaps`]). The clock at a send is read on the
/// sending thread before the call that sends, so what the host's own
/// queueing of the call takes counts as time the queue had the list.
/// `late`: [`SENT_LATE_MS`] in the queue's ticks.
fn between(queue: usize, late: u64) -> Gaps {
    let mut spans = SPANS[queue].lock().unwrap_or_else(|e| e.into_inner());
    let mut landed = std::mem::take(&mut spans.spans);
    landed.sort_unstable_by_key(|s| s.start);
    let mut gaps = Gaps::default();
    for s in landed {
        if spans.reach != 0 && s.start > spans.reach {
            let gap = s.start - spans.reach;
            gaps.all.add(gap);
            let had = if s.sent.submission != 0 && s.sent.submission == spans.submission {
                gaps.inside.add(gap);
                gap
            } else if s.sent.clock == 0 {
                gaps.unknown.add(gap);
                0
            } else {
                let cut = s.sent.clock.clamp(spans.reach, s.start);
                gaps.unsent.add(cut - spans.reach);
                gaps.sent.add(s.start - cut);
                let behind = usize::from(s.sent.behind & 7);
                gaps.sent_behind[behind].add(s.start - cut);
                let lead = spans.reach.saturating_sub(s.sent.clock);
                gaps.sent_lead[behind].add(lead);
                if lead < late {
                    gaps.sent_late[behind].add(s.start - cut);
                }
                s.start - cut
            };
            if had > 0 {
                match gaps.after.get_mut(spans.last.as_ref()) {
                    Some(sum) => sum.add(had),
                    None => gaps.after.entry(spans.last.as_ref().to_owned()).or_default().add(had),
                }
            }
        }
        if s.end >= spans.reach {
            (spans.reach, spans.last, spans.submission) = (s.end, s.last, s.sent.submission);
        }
    }
    gaps
}

/// With `CAIPI_CARD_TIMES`, behind the frame line: the card's time since
/// the last report by what ran, over the frames presented since. Per queue the sum of all
/// stretches a frame and the marks full lists did not take; then the
/// heaviest forty kinds of both queues with their milliseconds a frame,
/// stretches a frame and longest stretch, the time between lists
/// ([`between`]) among them but not in the queue's sum (all of it, its
/// parts, what the lists' read-backs took by those measured, and on the
/// graphics queue the three heaviest kinds of work that the time a list
/// was the queue's and not begun followed); then the draws
/// summed over all pipelines by the program of their last stage, the
/// heaviest thirty.
pub(crate) fn report() {
    if !times() {
        return;
    }
    let frames = FRAMES.swap(0, Ordering::Relaxed).max(1) as f64;
    let mut all: Vec<(f64, f64, f64, String)> = Vec::new();
    let mut queues = [(0.0, 0); 2];
    // The draws again by the program of their last stage: one pixel
    // program is in many pipelines, each too light for the forty.
    let mut last_stage: std::collections::HashMap<String, f64> = Default::default();
    // Per queue, by the waits put on it: how its submissions stood.
    let mut stood: Vec<String> = Vec::new();
    // Every kind of both queues, by [`Kind`] ([`kinds_line`]), and the
    // phases' sums ([`phases_line`]).
    let mut every: Vec<(f64, f64, f64, Kind)> = Vec::new();
    let mut by_phase: std::collections::HashMap<Option<&'static str>, ([f64; 5], [f64; 5])> = Default::default();
    // The phases' programs ([`programs_line`]).
    let mut phase_programs: std::collections::HashMap<Option<&'static str>, std::collections::HashMap<String, ProgramRow>> =
        Default::default();
    for queue in 0..2 {
        let hz = crate::host::host_if_initialized()
            .and_then(|h| h.queue_clock(queue))
            .map(|(_, hz)| hz)
            .filter(|&hz| hz != 0);
        let gaps = between(queue, hz.map_or(0, |hz| hz * SENT_LATE_MS / 1000));
        let phases = PHASES[queue].lock().unwrap_or_else(|e| e.into_inner()).take();
        let programs = PHASE_PROGRAMS[queue].lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(hz) = hz {
            for (phase, of_phase) in programs.into_iter().flatten() {
                let rows = phase_programs.entry(phase).or_default();
                for (name, s) in of_phase {
                    let tag = ["", " (compute queue)"][queue];
                    rows.entry(format!("{name}{tag}")).or_default().add(ProgramRow {
                        ms: s.ticks as f64 * 1e3 / hz as f64 / frames,
                        stretches: s.stretches as f64 / frames,
                        calls: s.calls as f64 / frames,
                        sized: s.asked.sized as f64 / frames,
                        groups: s.asked.groups as f64 / frames,
                        threads: s.asked.threads as f64 / frames,
                        barriers: s.asked.barriers as f64 / frames,
                    });
                }
            }
        }
        let Some(sums) = SUMS[queue].lock().unwrap_or_else(|e| e.into_inner()).take() else {
            continue;
        };
        let Some(hz) = hz else {
            continue;
        };
        let ms = |ticks: u64| ticks as f64 * 1e3 / hz as f64;
        queues[queue] = (sums.values().map(|s| ms(s.ticks)).sum::<f64>() / frames, sums.len());
        every.extend(sums.iter().map(|(name, s)| {
            (ms(s.ticks) / frames, s.stretches as f64 / frames, s.calls as f64 / frames, kind_of(name))
        }));
        for (phase, p) in phases.into_iter().flatten() {
            let row = by_phase.entry(phase).or_default();
            for k in 0..5 {
                row.0[k] += ms(p.ticks[k]) / frames;
                row.1[k] += p.calls[k] as f64 / frames;
            }
        }
        let tag = ["", " (compute queue)"][queue];
        for (name, s) in &sums {
            if let Some(programs) = name.strip_prefix(DRAWS) {
                let last = programs.rsplit(" + ").next().unwrap_or(programs);
                *last_stage.entry(last.to_owned()).or_default() += ms(s.ticks) / frames;
            }
        }
        all.extend(
            sums.into_iter()
                .map(|(name, s)| (ms(s.ticks) / frames, s.stretches as f64 / frames, ms(s.longest), format!("{name}{tag}"))),
        );
        let mut gap = |s: Sum, name: String| {
            if s.stretches > 0 {
                all.push((ms(s.ticks) / frames, s.stretches as f64 / frames, ms(s.longest), name));
            }
        };
        gap(gaps.all, format!("{BETWEEN}{tag}"));
        gap(gaps.inside, format!("{BETWEEN}: lists of one submission{tag}"));
        gap(gaps.unsent, format!("{BETWEEN}: a submission not yet sent{tag}"));
        gap(gaps.sent, format!("{BETWEEN}: a submission sent and not begun{tag}"));
        for (behind, s) in gaps.sent_behind.into_iter().enumerate() {
            if s.stretches > 0 {
                let (late, lead) = (gaps.sent_late[behind], gaps.sent_lead[behind]);
                stood.push(format!(
                    "{}{tag} {:.3} ms in {:.1} stretches, of them {:.3} ms in {:.1} before a submission sent under \
                     {SENT_LATE_MS} ms before the list ahead of it ended or after; {:.1} were sent before that, by {:.2} \
                     ms on average and {:.2} at most",
                    behind_name(behind as u8),
                    ms(s.ticks) / frames,
                    s.stretches as f64 / frames,
                    ms(late.ticks) / frames,
                    late.stretches as f64 / frames,
                    lead.stretches as f64 / frames,
                    ms(lead.ticks) / lead.stretches.max(1) as f64,
                    ms(lead.longest),
                ));
            }
            gap(s, format!("{BETWEEN}: a submission sent and not begun, {}{tag}", behind_name(behind as u8)));
        }
        gap(gaps.unknown, format!("{BETWEEN}: when a submission was sent not read{tag}"));
        // What the read-backs of all the lists took, by those measured.
        let mut read = std::mem::take(&mut *READ_BACKS[queue].lock().unwrap_or_else(|e| e.into_inner()));
        (read.ticks, read.stretches) = (read.ticks * PROBE_EVERY, read.stretches * PROBE_EVERY);
        gap(read, format!("{BETWEEN}: the lists' read-backs of their timestamps, by one in {PROBE_EVERY} measured{tag}"));
        if queue == crate::queues::GRAPHICS {
            let mut after: Vec<(String, Sum)> = gaps.after.into_iter().collect();
            after.sort_by_key(|(_, s)| std::cmp::Reverse(s.ticks));
            for (name, s) in after.into_iter().take(3) {
                gap(s, format!("{BETWEEN}: a list the queue had and not begun, after {name}"));
            }
        }
    }
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    let heaviest: Vec<String> =
        all.iter().take(kinds_listed()).map(|(ms, n, longest, name)| format!("{name} {ms:.3} ({n:.1}, {longest:.3})")).collect();
    let mut last_stage: Vec<(String, f64)> = last_stage.into_iter().collect();
    last_stage.sort_by(|a, b| b.1.total_cmp(&a.1));
    let draws: Vec<String> = last_stage.iter().take(30).map(|(name, ms)| format!("{name} {ms:.3}")).collect();
    tracing::info!(
        "the card's time by what ran (CAIPI_CARD_TIMES), per frame over {frames:.0} frames: graphics queue {:.2} ms in {} kinds, compute \
         queue {:.2} ms in {} kinds, {:.1} marks not taken (list full); the heaviest as ms a frame (stretches a \
         frame, the longest stretch in ms): {}; the draws of all pipelines by their last stage's program (the pixel \
         program where there is one), the heaviest thirty of {} as ms a frame: {}",
        queues[0].0,
        queues[0].1,
        queues[1].0,
        queues[1].1,
        FULL.swap(0, Ordering::Relaxed) as f64 / frames,
        heaviest.join("; "),
        last_stage.len(),
        draws.join("; ")
    );
    if !every.is_empty() {
        tracing::info!("{}", kinds_line(&every, frames));
        let mut phases: Vec<(Option<&'static str>, [f64; 5], [f64; 5])> =
            by_phase.into_iter().map(|(phase, (ms, calls))| (phase, ms, calls)).collect();
        tracing::info!("{}", phases_line(&mut phases, frames));
        let mut programs: Vec<(Option<&'static str>, Vec<(String, ProgramRow)>)> =
            phase_programs.into_iter().map(|(phase, rows)| (phase, rows.into_iter().collect())).collect();
        tracing::info!("{}", programs_line(&mut programs, frames));
    }
    crate::framewaits::report(frames);
    crate::tablefill::report(frames);
    crate::descriptor::stage::ways::report(frames);
    if !stood.is_empty() {
        tracing::info!(
            "the time submissions stood sent and not begun (CAIPI_CARD_TIMES), per frame over {frames:.0} frames, by the \
             waits put on their queue ahead of them: {}",
            stood.join("; ")
        );
    }
}

/// What the name of a graphics pipeline's work starts with ([`pipeline`];
/// [`report`] finds the draws by it).
const DRAWS: &str = "draws: ";

/// What a pipeline's work goes under: its programs, each by [`program`]
/// and joined by " + ". Made once per pipeline and kept.
pub(crate) fn pipeline(p: &crate::pipeline::host::HostPipeline) -> Cow<'static, str> {
    Cow::Borrowed(p.card_name.get_or_init(|| {
        let programs: Vec<Cow<'static, str>> = p.stages.iter().map(|s| program(s.shader.stage, &s.shader.hash)).collect();
        let text = match (p.compute, programs.is_empty()) {
            (true, true) => "dispatches".to_owned(),
            (true, false) => programs.join(" + "),
            (false, true) => "draws".to_owned(),
            (false, false) => format!("{DRAWS}{}", programs.join(" + ")),
        };
        Box::leak(text.into_boxed_str())
    }))
}

/// A program's name in a mark: the name the names file gives its hash
/// (`CAIPI_SHADER_NAMES`: a file of lines `hash<TAB>name`, read once),
/// else its stage and hash. With the sums on, the stage and hash follow a
/// name: the sums are read to find a program by.
pub(crate) fn program(stage: &str, hash: &str) -> Cow<'static, str> {
    static NAMES: OnceLock<std::collections::HashMap<String, String>> = OnceLock::new();
    let names = NAMES.get_or_init(|| {
        let text = std::env::var_os("CAIPI_SHADER_NAMES").and_then(|path| std::fs::read_to_string(path).ok());
        text.iter()
            .flat_map(|t| t.lines())
            .filter_map(|line| {
                let mut columns = line.split('\t');
                let (hash, name) = (columns.next()?, columns.next()?);
                (!name.is_empty()).then(|| (hash.to_owned(), name.to_owned()))
            })
            .collect()
    });
    match names.get(hash) {
        Some(name) if times() => Cow::Owned(format!("{name} [{stage} {hash}]")),
        Some(name) => Cow::Owned(name.clone()),
        None => Cow::Owned(format!("{stage} {hash}")),
    }
}

#[cfg(test)]
mod name_tests {
    use super::{AFTER_UPSCALER, START};
    use crate::ffx::Library;

    /// The card's time is summed by a mark's name: two kinds of work under
    /// one name are one row, and a name changed changes the rows a report
    /// is read by.
    #[test]
    fn the_upscalers_and_the_work_around_them_have_card_names_of_their_own() {
        let names = [
            START,
            crate::dlss::CARD_UPSCALING,
            crate::fsr::card_name(Library::Amd),
            crate::fsr::card_name(Library::Ditto),
            crate::dlssfg::CARD_INPUTS,
            AFTER_UPSCALER,
            crate::hudless::CARD_COPY,
        ];
        let wanted = [
            "list start, before a draw or dispatch",
            "layer: DLSS upscaling",
            "layer: FSR upscaling",
            "layer: DittoSR upscaling",
            "layer: frame generation's copies of depth and motion vectors",
            "the title's work behind its upscaler dispatch",
            "layer: frame generation's copy of the colour without the interface",
        ];
        assert_eq!(names, wanted);
    }
}

#[cfg(test)]
mod kind_tests {
    use super::{AFTER_UPSCALER, Kind, ProgramRow, START, bucket, bucket_name, kind_of, kinds_line, phases_line, programs_line};

    /// Each mark name falls under the kind of work it is, by the names
    /// [`super::pipeline`] and the layer give, with or without a names file.
    #[test]
    fn mark_names_fall_under_their_kind_of_work() {
        assert_eq!(kind_of("draws: mesh adc5c689b0552cc2 + pixel 64ea0f3428db6a24"), Kind::MeshDraws);
        assert_eq!(kind_of("draws: amplification 1111111111111111 + mesh 2222222222222222"), Kind::MeshDraws);
        assert_eq!(kind_of("draws: Trees [mesh 2222222222222222] + pixel 3333333333333333"), Kind::MeshDraws);
        assert_eq!(kind_of("draws: vertex 7affbd5bbaa830f3 + pixel 7c649c422f6208e4"), Kind::VertexDraws);
        assert_eq!(kind_of("draws: vertex 7affbd5bbaa830f3"), Kind::VertexDraws);
        assert_eq!(kind_of("draws"), Kind::VertexDraws);
        assert_eq!(kind_of("compute be6ce5d849d51127"), Kind::Dispatches);
        assert_eq!(kind_of("Shadows [compute be6ce5d849d51127]"), Kind::Dispatches);
        assert_eq!(kind_of("dispatches"), Kind::Dispatches);
        assert_eq!(kind_of("layer: DLSS upscaling"), Kind::Layer);
        assert_eq!(kind_of(START), Kind::TitleOther);
        assert_eq!(kind_of(AFTER_UPSCALER), Kind::TitleOther);
    }

    /// The buckets by a stretch's length: bounds go to the bucket above.
    #[test]
    fn stretches_are_bucketed_by_their_length() {
        assert_eq!([bucket(0.0), bucket(9.9), bucket(10.0), bucket(49.0), bucket(200.0), bucket(999.0), bucket(1000.0)], [
            0, 0, 1, 1, 3, 3, 4
        ]);
        assert_eq!(bucket_name(0), "under 10 µs");
        assert_eq!(bucket_name(2), "50-200 µs");
        assert_eq!(bucket_name(4), "over 1000 µs");
    }

    /// The line by kind sums every kind given, with calls and µs a call,
    /// and the buckets by the kinds' average stretch.
    #[test]
    fn the_line_by_kind_sums_every_kind() {
        let sums = [
            (1.0, 100.0, 200.0, Kind::MeshDraws),
            (0.5, 10.0, 10.0, Kind::MeshDraws),
            (2.0, 1.0, 1.0, Kind::Dispatches),
        ];
        let line = kinds_line(&sums, 600.0);
        assert!(line.contains("draws with a mesh stage 1.50 ms in 2 kinds, 110 stretches and 210 calls a frame (7.1 µs a call)"), "{line}");
        assert!(line.contains("dispatches 2.00 ms in 1 kinds, 1 stretches and 1 calls a frame (2000.0 µs a call)"), "{line}");
        assert!(line.contains("draws with a vertex stage 0.00 ms in 0 kinds"), "{line}");
        // 10 µs a stretch, 50 µs a stretch, 2000 µs a stretch.
        assert!(line.contains("10-50 µs 1.00 ms in 1 kinds, 100 stretches a frame"), "{line}");
        assert!(line.contains("50-200 µs 0.50 ms in 1 kinds, 10 stretches a frame"), "{line}");
        assert!(line.contains("over 1000 µs 2.00 ms in 1 kinds, 1 stretches a frame"), "{line}");
    }

    /// The line by phase goes heaviest first and leaves out kinds of work a
    /// phase has none of.
    #[test]
    fn the_line_by_phase_goes_heaviest_first() {
        let mut phases = [
            (Some("phase 35: g-buffer"), [1.0, 0.0, 0.5, 0.0, 0.0], [900.0, 0.0, 3.0, 0.0, 0.0]),
            (None, [0.1, 0.0, 0.0, 0.0, 0.0], [10.0, 0.0, 0.0, 0.0, 0.0]),
            (Some("phase 22: cascade shadows"), [2.0, 0.0, 0.0, 0.0, 0.0], [1200.0, 0.0, 0.0, 0.0, 0.0]),
        ];
        let line = phases_line(&mut phases, 600.0);
        let shadows = line.find("phase 22: cascade shadows 2.00 ms (mesh draws 2.00 ms in 1200 calls)").expect(&line);
        let gbuffer = line.find("phase 35: g-buffer 1.50 ms (mesh draws 1.00 ms in 900 calls, dispatches 0.50 ms in 3 calls)").expect(&line);
        let none = line.find("no phase named 0.10 ms").expect(&line);
        assert!(shadows < gbuffer && gbuffer < none, "{line}");
    }

    /// The line by program lists the heaviest phases first, each phase's
    /// heaviest programs until they hold most of its time, with groups and
    /// threads a direct call and the dispatches bucketed by threads a call.
    #[test]
    fn the_line_by_program_goes_by_phase_and_program() {
        let row = |ms: f64, calls: f64, sized: f64, groups: f64, threads: f64, barriers: f64| ProgramRow {
            ms,
            stretches: calls,
            calls,
            sized,
            groups,
            threads,
            barriers,
        };
        let mut phases = vec![
            (Some("phase 35: g-buffer"), vec![("draws: mesh 2222222222222222".to_owned(), row(1.0, 100.0, 100.0, 300.0, 0.0, 0.0))]),
            (
                Some("phase 1: lighting"),
                vec![
                    ("compute aaaaaaaaaaaaaaaa".to_owned(), row(0.1, 10.0, 10.0, 10.0, 640.0, 10.0)),
                    ("compute bbbbbbbbbbbbbbbb".to_owned(), row(4.0, 2.0, 2.0, 2000.0, 128000.0, 1.0)),
                    ("compute cccccccccccccccc".to_owned(), row(0.2, 4.0, 0.0, 0.0, 0.0, 0.0)),
                ],
            ),
        ];
        let line = programs_line(&mut phases, 600.0);
        let lighting = line.find("phase 1: lighting 4.30 ms in 3 programs, 11.0 barrier calls").expect(&line);
        let gbuffer = line.find("phase 35: g-buffer 1.00 ms in 1 programs").expect(&line);
        assert!(lighting < gbuffer, "{line}");
        assert!(
            line.contains("under 2048 0.10 ms in 10 calls, 2048-16384 0.00 ms in 0 calls, 16384-131072 4.00 ms in 2 calls"),
            "{line}"
        );
        assert!(line.contains("size not known 0.20 ms in 4 calls"), "{line}");
        // The heaviest holds 93% of the phase: the others are left out.
        assert!(
            line.contains("compute bbbbbbbbbbbbbbbb 4.000 (2.0 stretches, 2.0 calls, 2000.0 µs a call, 1000 groups and 64000 threads a direct call, 1.0 barrier calls)"),
            "{line}"
        );
        assert!(!line.contains("compute aaaaaaaaaaaaaaaa"), "{line}");
        assert!(line.contains("draws: mesh 2222222222222222 1.000 (100.0 stretches, 100.0 calls, 10.0 µs a call, 3 groups a direct call)"), "{line}");
    }
}
