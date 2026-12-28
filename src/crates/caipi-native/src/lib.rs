//! The title's graphics drawn straight with Direct3D 12: the engine's own graphics functions are replaced, instead of having each of their console
//! calls translated.
//!
//! From CoinTosser's Hustler (`hustler-pc`, GPL-3.0-or-later): its renderer, the parts of the game's memory and of the engine that the renderer needs,
//! and nothing else of it. The device and its queue for graphics, the window, the upscalers, the files and the settings belong to the program around;
//! what is wanted of that comes and goes through [`Outside`].
//!
//! In this order: [`before_device`], the device, [`device_born`] before anything else is made with it, [`install`] while the title's image is mapped and
//! none of its code has run. [`imports`] can be asked at any time. A program that wants pipelines compiled before play begins with [`compiled_alone`].
//!
//! * [`render`]: everything that is drawn. [`engine`]: what is changed in the engine for it: textures of the files, the order of the recording jobs.
//! * [`system`]: the game's memory, as the card has to be shown it.
mod d3d;
mod engine;
mod outside;
mod patience;
mod render;
mod system;
mod threads;
mod title;

use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::{ID3D12CommandQueue, ID3D12Device, ID3D12GraphicsCommandList7, ID3D12Resource};

pub use outside::{Outside, Shown};
pub use render::{Inside, Landing, Places, compiled_alone, play_now};
/// The build of the title all of this is for (the BLAKE3 of its program).
pub use title::BUILD;

/// Before there is a device: NVIDIA's driver is asked to have more room for this program's programs on the card, which it keeps with its settings for
/// good. If it cannot be, the log says so and what to do.
pub fn before_device() {
    render::ask_for_room();
}

/// The device is new, and nothing else has been made with it: says what it lacks, and makes the samplers that have to have the first places in the
/// driver's table from run to run, for the pipelines kept on disk were compiled with those. Once in a process.
pub fn device_born(device: &ID3D12Device) -> Result<(), String> {
    render::device_born(device)
}

/// Puts everything in place: the game's memory, the engine's textures and jobs, its graphics functions, what is read back of the card, the pool of what is
/// streamed. The renderer draws with `device`, on its queue for graphics `graphics` and on queues for dispatches of its own. With [`compiled_alone`]
/// asked before, this has the pipelines compiled that are missing, which can take many minutes. On an error the title must not be started: it would draw
/// with half of each.
///
/// # Safety
/// The title's program of the build [`BUILD`] is mapped at `base` for good, and none of its code has run. `graphics` is a queue of `device`, which
/// [`device_born`] got.
pub unsafe fn install(base: usize, device: &ID3D12Device, graphics: &ID3D12CommandQueue, places: &Places, outside: Outside) -> Result<(), String> {
    outside::set(outside)?;
    render::draw_with(device, graphics)?;
    system::is_at(base);
    // SAFETY: the caller's, all the way down.
    unsafe {
        system::memory(base)?;
        engine::install(base)?;
        render::install(base, places)?;
        render::read_back::install(base)?;
        system::streamed(base)
    }
}

/// What the title asks other libraries for and gets from us: the library, the name, the address. (A table and nothing else: at any time, on any thread,
/// also before [`install`]. What is in it may be called once [`install`] is through.)
pub fn imports(base: usize) -> Vec<(&'static str, &'static str, usize)> {
    [system::imports(base), render::libraries::imports()].concat()
}

/// Where so many bytes of the title's files go that it wants at an address. To be asked when it asks for them.
pub fn landing(at: usize, bytes: usize) -> Landing {
    render::landing(at, bytes)
}

/// The bytes of a [`landing`] are there; or (not `ok`) they will not come, and nothing shows what is there instead. On any thread.
pub fn landed(landing: Landing, bytes: usize, ok: bool) {
    render::landed(landing, bytes, ok);
}

/// Records something of somebody else's between what the engine has recorded into its open list on the queue for graphics, `list`, and what it will:
/// `f` gets a list of its own that runs there. `uses`: the engine's textures it reads or (`true`) writes. They are in the layout COMMON for it, and have
/// to be in it again when it returns; what else `f` changed in the list nobody sees. To be called on the thread that has the engine's list.
/// `false`: `f` was not called, for nobody knows the list or one of the textures.
pub fn with_list(list: usize, uses: &[(usize, bool)], f: &mut dyn FnMut(&ID3D12GraphicsCommandList7)) -> bool {
    render::with_list(list, uses, f)
}

/// The texture behind one of the engine's. `None`: it is not one that is drawn into or computed (those of the files are not named this way), or nothing
/// was done with it so far; if it is to be `written` it is made then.
pub fn texture(object: usize, written: bool) -> Option<ID3D12Resource> {
    render::texture(object, written)
}

/// Whether the card is through with every list that was begun before `when`.
pub fn through(when: Instant) -> bool {
    render::through(when)
}

/// The number of the frame the engine is at.
pub fn frames_now() -> u64 {
    render::frames::now()
}

/// How everything stands, a line for each part. The renderer writes them to the log by itself every so many frames (`CAIPI_PC_RENDER_EVERY`); some of
/// their numbers count from the last time somebody asked.
pub fn lines() -> Vec<String> {
    render::lines()
}

/// How many bytes of memory the card has (0 before the renderer is installed).
pub fn card_memory() -> u64 {
    render::card_memory()
}

/// What is counted of the renderer, for a panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Figures {
    /// Since the start.
    pub draws: u64,
    pub dispatches: u64,
    /// Pipelines made since the start, and those asked for and not made yet.
    pub pipelines: u64,
    pub waiting: u64,
    /// The card's memory by what lies in it, in bytes: textures of the game's files, those it draws into, the title's memory for shaders (vertices,
    /// constants and all other buffers), the frames' data, and structures for rays with what is kept for them.
    pub files: u64,
    pub textures: u64,
    pub buffers: u64,
    pub frames: u64,
    pub rays: u64,
}

/// (It takes a few locks for a moment: not for every frame.) All noughts before the renderer is in the engine's place.
pub fn figures() -> Figures {
    render::figures()
}

/// How many of the engine's pipelines are asked for and not made yet.
pub fn pipelines_waiting() -> u64 {
    render::pipelines_waiting()
}

/// Wants pictures of everything the renderer draws into, at the end of the next frame: files whose names begin with `path`.
pub fn contact_sheet(path: &std::path::Path) {
    render::contact_sheet(path);
}

/// Registers an optional hook run inside the subrender worker pop lock (`0x43C42AC`) after `order::State::take`.
/// Return `true` if the hook modified the ring head or dropped/re-locked the queue mutex.
pub fn set_pop_hook(hook: fn(usize) -> bool) {
    engine::order::set_pop_hook(hook);
}

/// Registers an optional periodic telemetry line emitted alongside `PC renderer:` logs.
pub fn set_status_hook(hook: fn() -> Option<String>) {
    render::set_status_hook(hook);
}
