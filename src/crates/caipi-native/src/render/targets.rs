//! Views of the textures a recorder draws into.
//!
//! The engine's target and depth views are descriptors of its own heaps; a recorder has two small heaps of ours and makes a view the first
//! time it binds one. A command list takes a target's descriptor in when it is bound, so a slot is free for another as soon as the
//! heap is full: nothing reads it later.
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::*;

use super::fast::Map;
use super::layouts::{Bound, Layout, Range};
use super::resources::{Name, What};
use super::textures::{Tex, Textures, as_desc};
use crate::d3d::err;
use crate::title::get;

const COLOURS: u32 = 512;
const DEPTHS: u32 = 128;

/// What an engine's target view shows: the texture's object, its description and the view's words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shows {
    pub(crate) object: usize,
    pub(crate) shape: [u32; 14],
    pub(crate) words: Option<[u32; 6]>,
}

/// What the engine's device writes for such a view into the 128 bytes there are for it ([`super::device`]).
#[repr(C)]
struct Record {
    tag: u32,
    described: u32,
    object: Name,
    words: [u32; 6],
}

/// Of targets, and of depth.
const TAGS: [u32; 2] = [u32::from_le_bytes(*b"tgPC"), u32::from_le_bytes(*b"dpPC")];

/// Writes the view of an object for the engine (`depth`: as depth; `words`: the view's description, if it has one).
///
/// # Safety
/// `record`: 128 bytes of the engine's for the view.
pub(super) unsafe fn write(record: u64, depth: bool, object: usize, words: Option<&[u32; 6]>) {
    let r = Record { tag: TAGS[usize::from(depth)], described: words.is_some().into(), object: Name::of(object), words: words.copied().unwrap_or_default() };
    // SAFETY: the caller's.
    unsafe { (record as *mut Record).write_unaligned(r) };
}

/// What such a view shows. `None`: it is none, or of nothing.
///
/// # Safety
/// `record`: 128 bytes of the engine's for one, or 0.
unsafe fn read(record: u64, depth: bool) -> Option<Shows> {
    if record == 0 {
        return None;
    }
    // SAFETY: the caller's.
    let r = unsafe { (record as *const Record).read_unaligned() };
    if r.tag != TAGS[usize::from(depth)] {
        return None;
    }
    match r.object.what()? {
        What::Texture { desc, .. } => Some(Shows { object: r.object.object, shape: desc, words: (r.described != 0).then_some(r.words) }),
        What::Buffer { .. } => None,
    }
}

/// A target view of ours. (It does not keep its texture alive: every recorder has hundreds of these, for longer than the engine has the textures.)
pub(crate) struct Target {
    shows: Shows,
    /// The number of its texture.
    of: u32,
    pub(crate) at: D3D12_CPU_DESCRIPTOR_HANDLE,
    /// The D3D12 view description words (`D3D12_RENDER_TARGET_VIEW_DESC` / `D3D12_DEPTH_STENCIL_VIEW_DESC`).
    pub(crate) words: [u32; 6],
    /// The part and layout for each plane it is bound with.
    pub(crate) bound: Vec<(Range, Layout)>,
}

impl Target {
    /// The engine's texture it is of.
    pub(crate) fn object(&self) -> usize {
        self.shows.object
    }

    /// The format the engine's view has.
    pub(crate) fn format(&self) -> u32 {
        self.shows.words.map(|w| w[0]).filter(|&f| f != 0).unwrap_or(self.shows.shape[8])
    }

    /// Whether this view addresses array slices (`Texture2DArray`).
    pub(crate) fn is_array(&self, depth: bool) -> bool {
        self.words[1] == if depth { 4 } else { 5 }
    }

    /// `[mip, first_slice, slice_count]` of the first plane bound by this view.
    pub(crate) fn view_range(&self) -> [u32; 3] {
        self.bound.first().map_or([0, 0, 1], |(r, _)| [r.mips[0], r.slices[0], r.slices[1]])
    }

    /// What it is bound as, with its texture.
    pub(crate) fn with<'a>(&'a self, tex: &'a Arc<Tex>) -> impl Iterator<Item = Bound> + 'a {
        self.bound.iter().map(|&(range, layout)| Bound { tex: tex.clone(), range, layout })
    }
}

struct Small {
    heap: ID3D12DescriptorHeap,
    step: usize,
    count: u32,
    next: u32,
}

impl Small {
    fn new(device: &ID3D12Device, kind: D3D12_DESCRIPTOR_HEAP_TYPE, count: u32) -> Result<Small, String> {
        // SAFETY: plain creations and queries.
        unsafe {
            let heap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: kind, NumDescriptors: count, ..Default::default() })
                .map_err(err("a heap for targets"))?;
            Ok(Small { heap, step: device.GetDescriptorHandleIncrementSize(kind) as usize, count, next: 0 })
        }
    }
    fn at(&self, n: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        // SAFETY: a plain query.
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: unsafe { self.heap.GetCPUDescriptorHandleForHeapStart() }.ptr + n as usize * self.step }
    }
}

pub(crate) struct Targets {
    device: ID3D12Device,
    colour: Small,
    depth: Small,
    /// By the handle of the engine's view.
    known: [Map<u64, Target>; 2],
}

impl Targets {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Targets, String> {
        Ok(Targets {
            device: device.clone(),
            colour: Small::new(device, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, COLOURS)?,
            depth: Small::new(device, D3D12_DESCRIPTOR_HEAP_TYPE_DSV, DEPTHS)?,
            known: Default::default(),
        })
    }

    /// Whether the targets of one draw may not find slots without going round. Then what was bound before is written over, which the driver must have
    /// read by then, and [`Self::round`] is next.
    pub(crate) fn room(&self) -> bool {
        [&self.colour, &self.depth].iter().any(|heap| heap.next + 16 > heap.count)
    }

    /// Begins at the first slots again where there is little room.
    pub(crate) fn round(&mut self) {
        for (heap, known) in [&mut self.colour, &mut self.depth].into_iter().zip(&mut self.known) {
            if heap.next + 16 > heap.count {
                heap.next = 0;
                known.clear();
            }
        }
    }

    /// Creates a one-shot view for a slice sub-range of an array target/depth view (for cut clears).
    pub(crate) fn slice_view(&mut self, tex: &Tex, mut words: [u32; 6], depth: bool, slices: [u32; 2]) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let heap = if depth { &mut self.depth } else { &mut self.colour };
        let slot = heap.next % heap.count;
        heap.next = (heap.next + 1).min(heap.count);
        let at = heap.at(slot);
        if depth {
            words[4] = slices[0];
            words[5] = slices[1];
            // SAFETY: valid array DSV words for a live texture in our heap slot.
            unsafe { self.device.CreateDepthStencilView(&tex.resource, Some(&as_desc::<D3D12_DEPTH_STENCIL_VIEW_DESC, 6>(&words)), at) };
        } else {
            words[3] = slices[0];
            words[4] = slices[1];
            // SAFETY: valid array RTV words for a live texture in our heap slot.
            unsafe { self.device.CreateRenderTargetView(&tex.resource, Some(&as_desc::<D3D12_RENDER_TARGET_VIEW_DESC, 6>(&words)), at) };
        }
        at
    }

    /// The texture of the engine's target view object `view`, and our view of it.
    ///
    /// # Safety
    /// `view` is a target (`depth`: depth) view of the engine's, alive.
    pub(crate) unsafe fn get(&mut self, textures: &Textures, view: usize, depth: bool) -> Result<(Arc<Tex>, &Target), String> {
        // SAFETY: the caller's.
        let handle = unsafe { get::<u64>(view + 0x20) };
        // SAFETY: as above.
        let shows = unsafe { read(handle, depth) }.ok_or("a target view of nothing")?;
        let tex = textures.of(shows.object, &shows.shape).ok_or("a target without a texture")?;
        let known = &mut self.known[usize::from(depth)];
        if known.get(&handle).is_none_or(|t| t.shows != shows || t.of != tex.id) {
            let heap = if depth { &mut self.depth } else { &mut self.colour };
            debug_assert!(heap.next < heap.count, "room() was not asked for");
            let at = heap.at(heap.next);
            let (words, part) = tex
                .target_view(shows.words.as_ref(), depth)
                .ok_or_else(|| format!("a target view the texture does not have: {:?} of {:?}", shows.words, tex.title))?;
            // SAFETY: a view of a live texture in a slot of ours.
            unsafe {
                if depth {
                    self.device.CreateDepthStencilView(&tex.resource, Some(&as_desc::<D3D12_DEPTH_STENCIL_VIEW_DESC, 6>(&words)), at);
                } else {
                    self.device.CreateRenderTargetView(&tex.resource, Some(&as_desc::<D3D12_RENDER_TARGET_VIEW_DESC, 6>(&words)), at);
                }
            }
            heap.next += 1;
            let bound = if depth {
                // The view says for each plane whether it is only tested against.
                (0..tex.planes.min(2))
                    .map(|p| (Range::of_part(&part, p), if words[2] >> p & 1 != 0 { Layout::DepthRead } else { Layout::Depth }))
                    .collect()
            } else {
                vec![(Range::of_part(&part, part.plane), Layout::Target)]
            };
            known.insert(handle, Target { shows, of: tex.id, at, words, bound });
        }
        Ok((tex, &known[&handle]))
    }
}
