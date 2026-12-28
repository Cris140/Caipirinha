//! What is changed in the engine itself for the renderer, apart from the functions that reached for the console (those are [`crate::render`]'s and
//! [`crate::system`]'s): the functions around the textures of the files, and which recording jobs its threads take first.
//!
//! All of it is of one build of the game. Every change compares the bytes it replaces first; one that does not fit stops the start, for then the
//! program is not the one these tables are of.
//!
//! (Two mistakes of the engine's own are mended by the program around, which needs that for its other renderer as well: the race in the allocator of
//! ranges, and the one in the tables of views that many threads share. Both have to be, with this one too.)
use std::sync::atomic::AtomicUsize;

use caipi_game::hooks::{Function, Hooks};

pub(crate) mod char_graph;
mod far_objects;
mod finer;
pub(crate) mod jobs;
pub(crate) mod object_room;
pub(crate) mod order;
mod ranks;
mod ring;
pub(crate) mod textures;

/// Where the engine has its functions and data.
fn places() -> Result<&'static Hooks, String> {
    caipi_game::hooks::hooks(crate::title::BUILD).ok_or_else(|| "the engine: no table for this build of the game".into())
}

/// What a table must have for this build.
fn known<T>(entry: Option<T>, what: &str) -> Result<T, String> {
    entry.ok_or_else(|| format!("the engine: {what} is not in the table for this build"))
}

/// Puts `ours` before a function of the engine's, which can be called through `original` from then on.
///
/// # Safety
/// `f` is of the program mapped at `base`, of which nothing runs yet, and `ours` has the function's signature.
unsafe fn before(base: usize, f: &Function, ours: usize, original: &AtomicUsize, what: &str) -> Result<(), String> {
    // SAFETY: by contract; the bytes are compared.
    unsafe { caipi_loader::detour(base + f.rva, f.entry, f.rip_relative, ours, original) }.map_err(|e| format!("the engine: {what} at +{:#x}: {e}", f.rva))
}

/// The calling thread's block of the program's thread-local data (nought: it has none).
pub(crate) fn thread_block() -> usize {
    let array: usize;
    // SAFETY: the thread's own pointer to its array of blocks.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    match caipi_loader::title_tls_index() {
        // SAFETY: the array has a place for every module with such data.
        Some(slot) if array != 0 => unsafe { ((array + slot as usize * 8) as *const usize).read() },
        _ => 0,
    }
}

/// Puts all of them in place.
///
/// # Safety
/// The program of this build ([`crate::title::BUILD`]) is mapped at `base` and nothing of it runs yet.
pub(crate) unsafe fn install(base: usize) -> Result<(), String> {
    let hooks = places()?;
    // SAFETY: by contract.
    unsafe {
        char_graph::set_base(base);
        textures::install(base)?;
        jobs::install(base)?;
        object_room::install(base)?;
        far_objects::install(base);
        finer::install(base);
        order::install(base, hooks)?;
    }
    tracing::info!("the engine: every change is in place");
    Ok(())
}
