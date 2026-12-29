//! The renderer: what draws the game's frame (`docs/PC_RENDER.md`).
//!
//! The engine's own graphics functions are replaced as a whole: what they would have written as console commands is read from the
//! engine's state and recorded into D3D12 command lists of ours. No console command, table or descriptor is made or read on the way.
//!
//! * [`desc`]: a pipeline as the engine describes it (programs by hash, fixed-function state).
//! * [`plan`]: what a pipeline of ours wants set before a draw or dispatch, in root parameter order.
//! * [`pack`]: the finished PC programs and their binding data ([`bindings`]). [`rootsig`]: a pipeline's root signature and its plan, made
//!   of that data. [`pipelines`]: all of it for a description, and the pipeline state from a thread of its own ([`values`] and [`joined`]: which
//!   programs fit each other; [`formats`]: the engine's formats as the card has them). [`programs`]: the engine's pipeline objects.
//! * [`card`]: which card, and its device. [`space`]: the title's memory on the card, [`buffers`]: what the engine puts into it. [`textures`], [`targets`], [`views`]: what is
//!   drawn into and read from. [`files`]: the textures of the game's files. [`rays`]: the structures rays are traced through.
//! * [`device`]: what the engine takes for the console's device; [`objects`], [`resources`], [`samplers`]: what that gives it; [`sizes`], [`pace`],
//!   [`met`]: what it answers and hears.
//! * [`engine`]: what is read of the engine's state. [`recorder`]: draws, dispatches, clears, copies and queries, made of it; [`layouts`]: the
//!   barriers between them. [`submit`]: the lists on the card's queues. [`present`]: the end of a frame. [`screen`]: what is shown of it.
//! * [`hooks`]: the engine's functions that all this takes the place of, [`on256`]: numbers changed in others; [`start`]: how it gets there. [`sheet`]: what is in our textures,
//!   [`listing`]: what was drawn, [`crash`]: what the card was at when it stopped, [`driver`]: what the driver does about pipelines.
use windows::Win32::Graphics::Direct3D12::{ID3D12CommandQueue, ID3D12Device, ID3D12GraphicsCommandList7, ID3D12Resource};

mod ahead;
pub(crate) mod ambient;
mod apart;
pub(crate) mod asked;
mod behind;
mod beside;
pub mod bindings;
mod broken;
pub(crate) mod buffers;
pub(crate) mod by_turns;
mod counted;
mod cached;
mod card;
pub(crate) mod char_graph;
pub(crate) mod clock;
pub(crate) mod compiled;
mod crash;
mod driver;
mod driver_profile;
pub(crate) mod created;
pub mod desc;
mod device;
pub mod formats;
pub mod joined;
pub(crate) mod multidraw;
mod native_overrides;
pub mod pack;
pub mod pipelines;
pub mod plan;
pub(crate) mod pool;
pub mod rootsig;
pub mod values;
pub(crate) mod decode;
mod ends;
pub(crate) mod engine;
mod fast;
mod field;
mod filling;
mod finished;
mod given_back;
pub(crate) mod files;
mod files_card;
mod files_tiles;
pub mod frames;
pub(crate) mod halfrate;
pub(crate) mod handles;
mod hooks;
pub(crate) mod kept;
pub(crate) mod labels;
mod layouts;
pub(crate) mod libraries;
pub(crate) mod mapper;
mod met;
mod objects;
mod on256;
mod own;
mod pace;
mod present;
mod listing;
mod screen;
mod sheet;
pub(crate) mod places;
mod prepare;
pub(crate) mod programs;
pub(crate) mod raw_shadows;
pub(crate) mod rays;
pub(crate) mod rays_room;
mod renewed;
pub(crate) mod retranslate;
pub(crate) mod read_back;
pub(crate) mod recorder;
mod rectangles;
pub(crate) mod relay;
pub(crate) mod records;
pub(crate) mod resources;
mod sampler_places;
mod samplers;
mod sizes;
pub(crate) mod slim;
pub(crate) mod slow;
pub(crate) mod soft_rt;
pub(crate) mod space;
mod start;
mod stock;
mod straight;
pub(crate) mod strayed;
pub(crate) mod submit;
pub(crate) mod targets;
pub(crate) mod textures;
mod tokens;
mod trial;
mod turns;
pub(crate) mod views;
pub(crate) mod vrs;
#[cfg(test)]
pub(crate) mod testgpu;
#[cfg(test)]
mod barriers_cost;

pub use files::{Inside, Landing};
pub use prepare::{compiled_alone, play_now};
pub use start::Places;
pub(crate) use driver_profile::ask_for_room;
pub(crate) use hooks::{figures, lines, pipelines_waiting, through};
pub(crate) use sheet::ask as contact_sheet;
pub(crate) use start::install;

/// Where so many bytes of the game's files go that somebody wants at this address.
pub(crate) fn landing(at: usize, bytes: usize) -> Landing {
    handles::files().map_or(Landing::There, |files| files.landing(at, bytes))
}

/// They are there, or (not `ok`) will not come.
pub(crate) fn landed(landing: Landing, bytes: usize, ok: bool) {
    if let (Landing::Texture(inside), Some(files)) = (landing, handles::files()) {
        files.bytes_landed(&inside, bytes, ok);
    }
}

/// See [`crate::with_list`].
pub(crate) fn with_list(list: usize, uses: &[(usize, bool)], f: &mut dyn FnMut(&ID3D12GraphicsCommandList7)) -> bool {
    let mut ran = false;
    hooks::for_list(list, |r| {
        r.end();
        // SAFETY: the engine's thread, which has the context the list is of and is in a call of its own to us.
        unsafe { r.barriers() };
        let renderer = r.renderer();
        let textures: Option<Vec<_>> = uses.iter().map(|&(object, written)| renderer.texture(object, written)).collect();
        // SAFETY: as above.
        ran = textures.is_some_and(|textures| unsafe { r.aside(&textures, |list| f(list)) });
    });
    ran
}

/// See [`crate::texture`].
pub(crate) fn texture(object: usize, written: bool) -> Option<ID3D12Resource> {
    hooks::texture(object, written).map(|t| t.resource.clone())
}

/// See [`card::born`].
pub(crate) fn device_born(device: &ID3D12Device) -> Result<(), String> {
    card::born(device).map_err(|e| format!("PC renderer: {e}"))
}

/// See [`card::set`].
pub(crate) fn draw_with(device: &ID3D12Device, graphics: &ID3D12CommandQueue) -> Result<(), String> {
    card::set(device, graphics).map_err(|e| format!("PC renderer: {e}"))
}

/// How many bytes of memory the card has (0: there is no card yet).
pub(crate) fn card_memory() -> u64 {
    card::get().map_or(0, |card| card.memory)
}

/// How many bytes of it Windows gives us just now; 0 if it does not say.
pub(crate) fn card_room() -> u64 {
    card::memory_used().map_or(0, |[_, room]| room)
}

/// Streamed memory goes back to its pool, and others get it: nothing of it may be seen any more.
pub(crate) fn memory_goes(address: usize, bytes: usize) {
    hooks::streamed_out(address, bytes);
}

pub(crate) fn set_status_hook(hook: fn() -> Option<String>) {
    hooks::set_status_hook(hook);
}
