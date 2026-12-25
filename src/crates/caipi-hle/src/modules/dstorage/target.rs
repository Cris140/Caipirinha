//! Where a read's bytes go, asked when the title enqueues it and kept with
//! it to its end.
//!
//! With the translation layer that is the layer's to say
//! (`caipi_gpu::mips::destination`). The native renderer
//! (`CAIPI_NATIVE_RENDER`, `caipi-native`) has the engine read its textures
//! into memory of the renderer's own and wants to hear when they are there:
//! it says so through [`native`].
use std::sync::OnceLock;

use caipi_gpu::mips::{self, Destination};

/// Where the native renderer has the bytes of a read go.
pub enum Place {
    /// To the address the title named: it is title memory.
    There,
    /// To the same address, which lies in a buffer of the renderer's; it is
    /// told that they landed (`true`), or will not (`false`).
    Buffer(Box<dyn FnOnce(bool) + Send>),
    /// Partly into such a buffer: no memory to write.
    Nowhere,
}

static NATIVE: OnceLock<fn(usize, usize) -> Place> = OnceLock::new();

/// From now on the native renderer says where reads go. Before the title's
/// first read.
pub fn native(place: fn(usize, usize) -> Place) {
    let _ = NATIVE.set(place);
}

pub(super) enum Target {
    Layer(Destination),
    Native(Place),
}

impl Target {
    /// The target of a read to `[at, at + len)`.
    pub(super) fn of(at: usize, len: usize) -> Target {
        match NATIVE.get() {
            Some(place) => Target::Native(place(at, len)),
            None => Target::Layer(mips::destination(at, len)),
        }
    }

    /// Whether its end lays out a texture, which takes a while.
    pub(super) fn in_buffer(&self) -> bool {
        matches!(self, Target::Layer(Destination::Buffer(_)) | Target::Native(Place::Buffer(_)))
    }

    pub(super) fn has_memory(&self) -> bool {
        !matches!(self, Target::Layer(Destination::Refused) | Target::Native(Place::Nowhere))
    }

    /// The read ended, `ok` or failed or dropped unrun.
    pub(super) fn landed(self, ok: bool) {
        match self {
            Target::Layer(into) => mips::landed(into, ok),
            Target::Native(Place::Buffer(tell)) => tell(ok),
            Target::Native(Place::There | Place::Nowhere) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    #[test]
    fn a_native_buffer_hears_of_its_end_once_and_only_a_split_read_has_no_memory() {
        let heard = Arc::new(AtomicU32::new(0));
        for (ok, more) in [(true, 1), (false, 0x100)] {
            let h = heard.clone();
            let target = Target::Native(Place::Buffer(Box::new(move |ok| {
                h.fetch_add(if ok { 1 } else { 0x100 }, Relaxed);
            })));
            assert!(target.in_buffer() && target.has_memory());
            let before = heard.load(Relaxed);
            target.landed(ok);
            assert_eq!(heard.load(Relaxed), before + more);
        }
        assert!(Target::Native(Place::There).has_memory() && !Target::Native(Place::There).in_buffer());
        assert!(!Target::Native(Place::Nowhere).has_memory());
        assert!(!Target::Layer(Destination::Refused).has_memory());
        assert!(Target::Layer(Destination::Title).has_memory());
    }
}
