//! What the renderer wants of the program around it, as plain functions: this crate knows nobody it calls.
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::{ID3D12GraphicsCommandList7, ID3D12Resource};

/// What the renderer needs of the program around it. Each function can be called on any of the engine's threads and of the renderer's.
#[derive(Clone, Copy)]
pub struct Outside {
    /// Shows a frame. On the thread of the engine's that feeds the card's queues, with everything that draws the pictures given to the queue for
    /// graphics. The textures are in the layout COMMON, have to be in it again behind what is recorded here, and stay for the next frames.
    pub show: fn(&Shown<'_>),
    /// The engine's frame of this number (from 1 on) begins, on the thread that feeds the card's queues and shows it.
    pub begins: fn(frame: u64),
    /// Whether bytes of a file are still on their way into any of these.
    pub awaited: fn(at: usize, bytes: usize) -> bool,
    /// So many frames a second at the most (`None`: as many as the engine likes).
    pub most_frames: fn() -> Option<u32>,
    /// Whether the player wants HDR. (Nothing here asks: what makes a picture brighter is with who shows it, which is told by [`Shown::hdr10`].)
    pub hdr: fn() -> bool,
    /// Whether somebody wants to hear of [`Self::targets`] and [`Self::camera`]. Asked at every change of targets and every dispatch.
    pub wants_rays: fn() -> bool,
    /// The engine draws into these from here on: each the engine's texture and the format of its view, and the depth ((0, 0): none).
    pub targets: fn(colours: &[(usize, u32)], depth: (usize, u32)),
    /// The first 51 words of the camera's constants, as the program that has them is about to run.
    pub camera: fn(words: &[u32]),
    /// Whether somebody wants [`Self::water`] after the water ray prepass. Asked at every graphics-queue dispatch (one atomic load).
    pub wants_water: fn() -> bool,
    /// Right after the water ray prepass: `surface` and `depth` are in `COMMON` layout on `list` and must be returned to `COMMON`.
    pub water: fn(list: &ID3D12GraphicsCommandList7, surface: &ID3D12Resource, depth: &ID3D12Resource),
    /// Whether DLSS Ray Reconstruction is active and fresh enough for raw shadow chains (`CAIPI_RAW_SHADOWS`).
    pub raw_shadows_cleans: fn() -> bool,
    /// Quad sample mask override from `pontilhado-teste.txt` (`0=normal`, `1=inteiro`, `2=metade`, `3=fixo`).
    pub quad_mode: fn() -> u32,
    /// So many of the pipelines that have to be compiled before play are, and with them such a part of the work (0 to 1: the largest come first). Called
    /// again and again until that is over.
    pub preparing: fn(done: usize, total: usize, part: f64),
    /// Copies memory that may be gone by now into `to`. `false`: it is gone, or nobody can say (then some of `to` may be written).
    pub reads: fn(from: *const u8, to: &mut [u8]) -> bool,
    /// How many bytes of the world the engine should aim to have in memory (`None`: by the size of the card).
    pub stream_budget: Option<u64>,
}

/// A frame to show.
pub struct Shown<'a> {
    pub picture: &'a ID3D12Resource,
    /// The engine's texture that is.
    pub picture_object: usize,
    /// What lies over it, from the bottom up: the interface, in a size of its own, its colours multiplied by how much they cover.
    pub over: &'a [(&'a ID3D12Resource, usize)],
    /// The picture is one for a screen in HDR10 (the engine says colour space 12 of it).
    pub hdr10: bool,
    /// From 1 on.
    pub frame: u64,
}

impl Outside {
    /// Nobody is there.
    const NOBODY: Outside = Outside {
        show: |_| {},
        begins: |_| {},
        awaited: |_, _| false,
        most_frames: || None,
        hdr: || false,
        wants_rays: || false,
        targets: |_, _| {},
        camera: |_| {},
        wants_water: || false,
        water: |_, _, _| {},
        raw_shadows_cleans: || false,
        quad_mode: || 0,
        preparing: |_, _, _| {},
        reads: |_, _| false,
        stream_budget: None,
    };
}

static OUTSIDE: OnceLock<Outside> = OnceLock::new();

/// Who is there from here on. An error: somebody is already.
pub(crate) fn set(outside: Outside) -> Result<(), String> {
    OUTSIDE.set(outside).map_err(|_| "the renderer is installed already".to_owned())
}

#[cfg(not(test))]
#[inline]
pub(crate) fn outside() -> &'static Outside {
    OUTSIDE.get().unwrap_or(&Outside::NOBODY)
}

/// (Tests hear what is told, each thread by itself.)
#[cfg(test)]
pub(crate) fn outside() -> &'static Outside {
    &heard::TESTS
}

/// What the tests' renderers tell those around them.
#[cfg(test)]
pub(crate) mod heard {
    use std::cell::{Cell, RefCell};

    use super::Outside;

    /// One frame: the pictures' objects, whether they are for HDR10, its number.
    pub(crate) type Frame = (Vec<usize>, bool, u64);

    thread_local! {
        pub(crate) static RAYS: Cell<bool> = const { Cell::new(false) };
        /// Whether memory is read here (else it says that it cannot), and the lengths it was asked for.
        pub(crate) static READS: RefCell<(bool, Vec<usize>)> = const { RefCell::new((false, Vec::new())) };
        pub(crate) static CAMERA: RefCell<Option<Vec<u32>>> = const { RefCell::new(None) };
        pub(crate) static TARGETS: RefCell<Vec<(Vec<(usize, u32)>, (usize, u32))>> = const { RefCell::new(Vec::new()) };
        pub(crate) static SHOWN: RefCell<Vec<Frame>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) static TESTS: Outside = Outside {
        show: |s| {
            let objects = std::iter::once(s.picture_object).chain(s.over.iter().map(|o| o.1)).collect();
            SHOWN.with_borrow_mut(|all| all.push((objects, s.hdr10, s.frame)));
        },
        wants_rays: || RAYS.get(),
        targets: |colours, depth| TARGETS.with_borrow_mut(|all| all.push((colours.to_vec(), depth))),
        camera: |words| CAMERA.set(Some(words.to_vec())),
        reads: |from, to| {
            READS.with_borrow_mut(|(can, asked)| {
                asked.push(to.len());
                if *can {
                    // SAFETY: only tests come here, with memory that is there.
                    unsafe { from.copy_to_nonoverlapping(to.as_mut_ptr(), to.len()) };
                }
                *can
            })
        },
        ..Outside::NOBODY
    };
}
