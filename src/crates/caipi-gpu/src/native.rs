//! Under a renderer that is not the layer's (`caipi-native`, `CAIPI_NATIVE_RENDER`): it takes the place of the engine's own graphics functions and
//! draws straight with Direct3D 12, on the layer's device and its queue for graphics. What the layer does with a finished picture stays: the
//! upscalers, Ray Reconstruction, sharpening, frame generation, the overlay, captures and the present.
//!
//! In that mode there are none of the layer's lists and resources behind the title's pointers, and nothing may look for them: a title pointer is
//! an object of the engine's, which the renderer knows the texture of ([`Native::texture`]). The upscalers' passes record into a [`HostList`]
//! around a list the renderer lends ([`recorded`]). It submits that list itself, so none of what `Host::submit` does for a list of the layer's is
//! done for it, and it says when the card is through with it ([`Native::through`]): until then everything the list names is kept, in the order it
//! was recorded, and let go of at a present ([`release`]).
//!
//! With the mode off, which it is unless [`set`] was called, all of it is one load of [`ON`] where a path asks.
//!
//! The renderer it is made for came from another project; this side of it is the layer's own.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, ID3D12CommandQueue, ID3D12Device, ID3D12GraphicsCommandList7, ID3D12Resource};
use windows::core::Interface;

use crate::draw::State;
use crate::host::HostList;
use crate::object::This;
use crate::resource::HostTexture;

/// What the layer asks of the renderer. Each may be called on any thread that records or presents.
#[derive(Clone, Copy)]
pub struct Native {
    /// Runs the closure, once and before it returns, with a list of its own that stands where the engine's list `list` does, open, with the named
    /// textures (engine objects, and whether they are written) in the layout COMMON, in which they have to be again behind the closure. False:
    /// there is no such list, and the closure did not run.
    pub with_list: fn(list: usize, uses: &[(usize, bool)], f: &mut dyn FnMut(&ID3D12GraphicsCommandList7)) -> bool,
    /// The texture an engine object is, if it is one.
    pub texture: fn(object: usize, written: bool) -> Option<ID3D12Resource>,
    /// Whether the card is through with every list begun before then.
    pub through: fn(Instant) -> bool,
    /// What it counts, for the performance panel and the log. Asked a few times a second at most.
    pub figures: fn() -> Figures,
}

/// What the renderer counts ([`Native::figures`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Figures {
    /// Since the start.
    pub draws: u64,
    /// Pipelines made since the start, and those asked for and not made yet.
    pub pipelines: u64,
    pub waiting: u64,
    /// The card's memory by what lies in it, in bytes: streamed textures, texture objects, buffers in title memory, what a frame writes, ray tracing.
    pub streamed: u64,
    pub textures: u64,
    pub buffers: u64,
    pub frames: u64,
    pub rays: u64,
}

/// What the renderer counts; none when the layer draws itself.
pub(crate) fn figures() -> Option<Figures> {
    on().then(|| NATIVE.get().map(|n| (n.figures)())).flatten()
}

/// Whether the native renderer has pipelines asked for and not made yet. (Its draws wait for theirs, and the world's first frame wants some 800: where none
/// is on disk the title's watchdog would end the run meanwhile. `crate::pipeline` feeds it.)
pub(crate) fn makes_pipelines() -> bool {
    figures().is_some_and(|f| f.waiting != 0)
}

static ON: AtomicBool = AtomicBool::new(false);
static NATIVE: OnceLock<Native> = OnceLock::new();

/// The native renderer draws from here on. Before the title's code runs, once.
pub fn set(native: Native) {
    if NATIVE.set(native).is_err() {
        tracing::warn!("native renderer: set a second time; the first stays");
        return;
    }
    ON.store(true, Ordering::Release);
    tracing::info!("native renderer: the layer takes its pictures and lends it the device");
}

/// Whether the native renderer draws.
#[inline]
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

type BeforeAnything = fn(&ID3D12Device) -> Result<(), String>;
static BEFORE: OnceLock<BeforeAnything> = OnceLock::new();
/// The renderer cannot have the device: what it had to say to it was refused, or came too late.
static REFUSED: AtomicBool = AtomicBool::new(false);

/// `f` is called with the device right after it was made, before anything is made with it (the driver takes some of what is said to it only then).
/// Before anything asks for the device. `f` may not ask for it either ([`device`]): it is still being made. An error of `f`'s leaves the layer its
/// device, and [`device`] has none for the renderer.
pub fn before_anything(f: BeforeAnything) {
    if crate::host::host_if_initialized().is_some() {
        REFUSED.store(true, Ordering::Release);
        tracing::error!("native renderer: asked to be told of the device after it was made; it cannot draw in this run");
        return;
    }
    let _ = BEFORE.set(f);
}

/// `host::create` has the device.
pub(crate) fn device_made(device: &ID3D12Device) {
    let Some(before) = BEFORE.get() else { return };
    if let Err(why) = before(device) {
        REFUSED.store(true, Ordering::Release);
        tracing::error!("native renderer: it cannot use the device: {why}");
    }
}

/// The layer's device and its queue for graphics, made now if they are not yet. None: there is no device, or the renderer cannot have it.
pub fn device() -> Option<(ID3D12Device, ID3D12CommandQueue)> {
    let host = crate::host::host()?;
    (!REFUSED.load(Ordering::Acquire)).then(|| (host.device.clone(), host.graphics_queue().clone()))
}

// ---- What the card may still read ----

/// Something kept until the card is through with every list of the renderer's begun before `since`, and with the layer's own submissions up to
/// `number`.
struct Kept {
    since: Instant,
    number: u64,
    what: What,
}

enum What {
    List(Box<Lent>),
    Other(#[allow(dead_code)] Box<dyn Send>),
}

static KEPT: Mutex<VecDeque<Kept>> = Mutex::new(VecDeque::new());

/// Lets go of `what` once nothing on the card can name it any more: neither a submission of the layer's up to `number` nor a list of the
/// renderer's of before now.
pub(crate) fn keep(number: u64, what: Box<dyn Send>) {
    lock(&KEPT).push_back(Kept { since: Instant::now(), number, what: What::Other(what) });
}

/// Lets go of what the card is through with. At every present, on the thread that presents, with no lock held.
fn release() {
    let Some(native) = NATIVE.get() else { return };
    loop {
        // (Asked with nothing locked, and only this thread takes any out.)
        let Some((since, number)) = lock(&KEPT).front().map(|k| (k.since, k.number)) else { return };
        if number > crate::host::finished() || !(native.through)(since) {
            return;
        }
        let Some(kept) = lock(&KEPT).pop_front() else { return };
        match kept.what {
            What::List(lent) => lent.give_back(),
            What::Other(what) => drop(what),
        }
    }
}

/// How many things wait for the card.
#[cfg(test)]
fn waiting() -> usize {
    lock(&KEPT).len()
}

// ---- Recording into the renderer's lists ----

/// A list of the renderer's as the layer's passes know lists, and what it was lent with.
struct Lent {
    list: HostList,
    state: State,
    textures: Vec<Texture>,
}
// SAFETY: as a title list's (`crate::list`): one thread at a time has it, and what it holds is free-threaded.
unsafe impl Send for Lent {}

/// A texture a list was lent with. (Behind an `Arc`: what [`resource`] hands out are borrows of it.)
#[derive(Clone)]
struct Texture {
    object: usize,
    written: bool,
    texture: Arc<ID3D12Resource>,
}

/// Those that were given back: each has heaps and tables of its own that the next use of it takes again.
#[allow(clippy::vec_box, reason = "each stays where it is: what it made was given its address")]
static POOL: Mutex<Vec<Box<Lent>>> = Mutex::new(Vec::new());
/// (One a frame, and the card is a few frames behind.)
const POOLED: usize = 8;

impl Lent {
    fn of(list: &ID3D12GraphicsCommandList7) -> windows::core::Result<Box<Lent>> {
        if let Some(mut lent) = lock(&POOL).pop() {
            lent.list.lend(list)?;
            return Ok(lent);
        }
        Ok(Box::new(Lent { list: HostList::lent(list)?, state: State::default(), textures: Vec::new() }))
    }

    /// The card is through with it.
    fn give_back(mut self: Box<Self>) {
        // What a submission's landing does for its lists: the profiler's times, then everything the list kept goes.
        crate::cardzones::landed(crate::queues::GRAPHICS, &self.list, Default::default());
        self.list.release();
        self.state.clear();
        self.textures.clear();
        let mut pool = lock(&POOL);
        if pool.len() < POOLED {
            pool.push(self);
        }
    }
}

thread_local! {
    /// What the list this thread records into was lent with.
    static TEXTURES: RefCell<Vec<Texture>> = const { RefCell::new(Vec::new()) };
}

/// Runs `f` with the host list and draw state to record into where the title's `list` stands: the title's list's own, or with the native renderer
/// one it lends, with the `uses` (title resources, and whether they are written; null ones are left out) in the layouts the title hands its
/// upscaler such in. Not run: there is no list.
#[track_caller]
pub(crate) fn recorded(list: This, uses: &[(This, bool)], f: impl FnOnce(&HostList, &mut State)) {
    if on() {
        lent(list as usize, uses, f);
    } else {
        crate::list::with_state(list, f);
    }
}

fn lent(list: usize, uses: &[(This, bool)], f: impl FnOnce(&HostList, &mut State)) {
    let Some(native) = NATIVE.get() else { return };
    let mut textures: Vec<Texture> = Vec::with_capacity(uses.len());
    for &(object, written) in uses {
        let object = object as usize;
        if let Some(there) = textures.iter_mut().find(|t| t.object == object) {
            there.written |= written;
        } else if object != 0
            && let Some(texture) = (native.texture)(object, written)
        {
            #[allow(clippy::arc_with_non_send_sync, reason = "a D3D12 resource is free-threaded")]
            textures.push(Texture { object, written, texture: Arc::new(texture) });
        }
    }
    let named: Vec<(usize, bool)> = textures.iter().map(|t| (t.object, t.written)).collect();
    let mut f = Some(f);
    (native.with_list)(list, &named, &mut |list| {
        if let Some(f) = f.take() {
            record(list, std::mem::take(&mut textures), f);
        }
    });
}

fn record(list: &ID3D12GraphicsCommandList7, textures: Vec<Texture>, f: impl FnOnce(&HostList, &mut State)) {
    let mut lent = match Lent::of(list) {
        Ok(lent) => lent,
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::error!("native renderer: its list cannot be recorded into: {e}");
            }
            return;
        }
    };
    let (there, back) = barriers(&textures);
    crate::barriers::record_textures7(list, &there);
    {
        // (Of this recording alone, however it ends.)
        struct Named;
        impl Drop for Named {
            fn drop(&mut self) {
                TEXTURES.with_borrow_mut(Vec::clear);
            }
        }
        TEXTURES.with_borrow_mut(|t| t.clone_from(&textures));
        let _named = Named;
        let Lent { list, state, .. } = &mut *lent;
        f(list, state);
    }
    crate::barriers::record_textures7(list, &back);
    lent.list.last_commands();
    lent.textures = textures;
    if let Some(owed) = lent.list.owed_at_submission() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::error!("native renderer: a pass left work for a submission of the layer's, which its lists have none of: {owed} (said once)");
        }
    }
    // (None of the layer's submissions runs it.)
    lock(&KEPT).push_back(Kept { since: Instant::now(), number: 0, what: What::List(lent) });
}

/// What takes the textures out of the layout they are lent in and what puts them back there, each once.
fn barriers(textures: &[Texture]) -> (Vec<crate::barriers::Texture>, Vec<crate::barriers::Texture>) {
    let of = |t: &Texture| t.texture.as_raw();
    let first = |i: usize| !textures[..i].iter().any(|t| of(t) == of(&textures[i]));
    (0..textures.len())
        .filter(|&i| first(i))
        .map(|i| {
            let written = textures.iter().any(|t| t.written && of(t) == of(&textures[i]));
            let [there, back] = crate::barriers::lent(&textures[i].texture, written);
            (there, back)
        })
        .unzip()
}

/// The texture a title resource is, in the list this thread records into ([`recorded`]): only one the list was lent with, for only that is in the
/// layout it is read or written in. The borrow holds until the card is through with that list, or for as long as it is recorded.
pub(crate) fn resource<'a>(object: This, written: bool) -> Option<&'a ID3D12Resource> {
    TEXTURES.with_borrow(|textures| {
        let found = textures.iter().find(|t| t.object == object as usize && t.written == written)?;
        // SAFETY: the list keeps the `Arc` until the card is through with it (`Lent::textures`).
        Some(unsafe { &*Arc::as_ptr(&found.texture) })
    })
}

/// The description of the texture a title resource is.
pub(crate) fn describe(object: usize) -> Option<D3D12_RESOURCE_DESC> {
    let texture = (NATIVE.get()?.texture)(object, false)?;
    // SAFETY: a plain query on a live resource.
    Some(unsafe { texture.GetDesc() })
}

// ---- Ray Reconstruction's looks at the frame ----

/// Copies memory that may be gone by now into `to` ([`crate::safecopy::copy_known`]): `false`, and the renderer asks the system.
pub fn reads(from: *const u8, to: &mut [u8]) -> bool {
    crate::safecopy::copy_known(from, to.as_mut_ptr(), to.len())
}

/// Whether [`targets`] and [`camera`] are of any use now. For every change of targets and every dispatch: one load.
#[inline]
pub fn wants_rays() -> bool {
    crate::rr::watching()
}

/// The engine draws into these from here on: for each target the engine's texture and the format of its view ((0, 0): none in that place), and
/// the depth's.
pub fn targets(colours: &[(usize, u32)], depth: (usize, u32)) {
    if crate::rr::gbuffer::active(colours.len(), depth.0 != 0) {
        crate::rr::gbuffer::bound(colours, depth.0, depth.1, true);
    }
}

/// The constants the compute program `71883e40620a567a` is about to run with (table of root parameter 1, entry 19), from their start: 51 words of
/// them at least.
pub fn camera(words: &[u32]) {
    if crate::rr::ready() {
        crate::rr::note_view(words);
    }
}

/// Whether DLSS Ray Reconstruction is currently active and fresh enough for raw shadow chains
/// (`CAIPI_RAW_SHADOWS`).
#[inline]
pub fn raw_shadows_cleans() -> bool {
    crate::raw_shadows::cleans()
}

/// Quad sample mask override from `pontilhado-teste.txt` (`0=normal`, `1=inteiro`, `2=metade`, `3=fixo`).
#[inline]
pub fn quad_mode() -> u32 {
    crate::dither::quad_mode()
}

/// Whether [`water`] is of any use now (`CAIPI_RR_WATER=1` with Ray Reconstruction ready). One atomic load.
#[inline]
pub fn keeps_water() -> bool {
    crate::rr::keeps_water()
}

/// Right after the native renderer's water ray prepass: `surface` and `depth` are in `COMMON` layout on `list`
/// (lent via `Recorder::aside`) and are returned to `COMMON` before this returns.
pub fn water(list: &ID3D12GraphicsCommandList7, surface: &ID3D12Resource, depth: &ID3D12Resource) {
    if !crate::rr::keeps_water() {
        return;
    }
    #[allow(clippy::arc_with_non_send_sync, reason = "a D3D12 resource is free-threaded")]
    let textures = vec![
        Texture { object: 0, written: false, texture: Arc::new(surface.clone()) },
        Texture { object: 0, written: false, texture: Arc::new(depth.clone()) },
    ];
    let (s, d) = (surface.clone(), depth.clone());
    record(list, textures, move |host_list, _state| {
        crate::rr::water::keep_resources(host_list, &s, &d);
    });
}

// ---- Which frame it is ----

/// The frames between the thread that records them and the one that submits and presents them, which is a frame or two behind.
#[derive(Default)]
struct Frames {
    /// Those whose begin was posted and has not come to the presenting thread yet: the number, and whether it is a new one (else the last one's
    /// record, shown again).
    posted: VecDeque<(u64, bool)>,
    /// The frame that is submitted now, by the numbers of `posted`.
    now: u64,
    /// The last number [`frame`] was told (0: it is not called).
    told: u64,
}

static FRAMES: Mutex<Frames> = Mutex::new(Frames { posted: VecDeque::new(), now: 0, told: 0 });
/// The number of the frame the render thread records.
static RECORDS: AtomicU64 = AtomicU64::new(0);
/// The render thread is never so many frames ahead: what is older was never submitted.
const AHEAD: usize = 4;

impl Frames {
    fn post(&mut self, number: u64, new: bool) {
        self.posted.push_back((number, new));
        while self.posted.len() > AHEAD {
            if let Some((number, _)) = self.posted.pop_front() {
                self.now = number;
            }
        }
    }

    /// `frame` was told `number`: whether a frame begins with it.
    fn told(&mut self, number: u64) -> bool {
        if number <= self.told {
            return false;
        }
        let mut begun = number - std::mem::replace(&mut self.told, number);
        while begun > 0
            && let Some((number, new)) = self.posted.pop_front()
        {
            self.now = number;
            begun -= u64::from(new);
        }
        true
    }

    /// A present with nobody who tells the numbers: each is of the oldest posted. Whether a frame begins with it.
    fn presents(&mut self) -> bool {
        if self.told != 0 {
            return false;
        }
        match self.posted.pop_front() {
            Some((number, new)) => {
                self.now = number;
                new
            }
            None => true,
        }
    }
}

/// The render thread begins to record a frame (`crate::reflex::frame_posted`): a `new` one, or the last one's record again.
pub(crate) fn posted(new: bool) {
    let number = RECORDS.fetch_add(u64::from(new), Ordering::Relaxed) + u64::from(new);
    lock(&FRAMES).post(number, new);
}

/// The number of the frame that is recorded now ([`crate::dlssfg`]'s inputs are of it).
pub(crate) fn records() -> u64 {
    RECORDS.load(Ordering::Relaxed)
}

/// The engine's frame `number` (from 1 on, one more with each frame that begins) begins on the thread that submits and presents: at its origin
/// event, or at the latest right before its present. The same number again, for a frame that is shown again, is nothing new.
///
/// It may be left out: a present then takes the oldest frame whose begin was posted, which is wrong for a while after one that was not presented.
pub fn frame(number: u64) {
    if on() && lock(&FRAMES).told(number) {
        crate::frame::begun();
    }
}

// ---- The present ----

/// A picture that is shown, as the present knows textures.
struct Picture {
    raw: usize,
    texture: Arc<HostTexture>,
    /// The last present it was in.
    last: u64,
}

static PICTURES: Mutex<Vec<Picture>> = Mutex::new(Vec::new());
/// One that was in none of the last so many presents is let go of: the engine shows a few in turn.
const SHOWN_AGAIN: u64 = 8;

/// The wrapper of `texture` for present `now`.
fn picture(pictures: &mut Vec<Picture>, texture: &ID3D12Resource, now: u64) -> Arc<HostTexture> {
    // (A wrapper holds its texture: no other can have its address.)
    let raw = texture.as_raw() as usize;
    if let Some(known) = pictures.iter_mut().find(|p| p.raw == raw) {
        known.last = now;
        return known.texture.clone();
    }
    let made = Arc::new(HostTexture::picture(texture.clone()));
    pictures.push(Picture { raw, texture: made.clone(), last: now });
    made
}

/// Lets go of the wrappers no present up to `now` used lately.
fn forget(pictures: &mut Vec<Picture>, now: u64) {
    pictures.retain(|p| {
        let used = p.last + SHOWN_AGAIN > now;
        if !used {
            keep(crate::host::started(), Box::new(p.texture.clone()));
        }
        used
    });
}

/// Shows `picture` with the planes `over` laid over it in their order, as the layer shows the title's planes: on the thread that submits the
/// title's work, once everything that draws them was given to the queue for graphics. All of them in the layout COMMON, and in it again behind
/// this. The objects are the engine's textures they are. `hdr10`: the title says the picture is one for an HDR10 screen (that it is the base of
/// the planes is the caller's to see to; the window's colours follow the picture's format, as they do for the title's own presents).
pub fn present(picture: &ID3D12Resource, picture_object: usize, over: &[(&ID3D12Resource, usize)], hdr10: bool) {
    if !on() {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        // SAFETY: a plain query on a live resource.
        let of = |t: &ID3D12Resource| unsafe { t.GetDesc() };
        let shown: Vec<_> = std::iter::once((picture, picture_object))
            .chain(over.iter().copied())
            .map(|(t, object)| (object, of(t).Width, of(t).Height, of(t).Format.0))
            .collect();
        tracing::info!(?shown, hdr10, "native renderer: its first picture (object, width, height, format) and what lies over it");
    }
    release();
    // Of which frame it is: its frame generation inputs are those of the present to come, and the driver's markers go with it.
    let (begins, now) = {
        let mut frames = lock(&FRAMES);
        (frames.presents(), frames.now)
    };
    if begins {
        crate::frame::begun();
    }
    crate::dlssfg::recorded_until(now);
    crate::queue::present_native(host, |number| {
        let mut pictures = lock(&PICTURES);
        let shown = self::picture(&mut pictures, picture, number);
        let over = over.iter().map(|(t, _)| self::picture(&mut pictures, t, number)).collect();
        forget(&mut pictures, number);
        (shown, over)
    });
}

#[cfg(test)]
#[path = "native_tests.rs"]
mod tests;
