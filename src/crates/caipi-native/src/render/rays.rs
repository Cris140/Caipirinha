//! Structures rays are traced through (`docs/PC_RENDER.md`, "Structures").
//!
//! The engine describes geometry, asks how big a structure of it gets, takes memory for it, and has it built, updated and made smaller by the
//! console's builder. Here the card's own builder does that, and the engine deals in the card's own addresses: the memory it takes for
//! structures is a [`Field`] of ours. So what it writes into its lists of instances, binds, compares and gives back is right as it stands, and
//! nothing is looked up or exchanged on the way.
//!
//! Three things a PC's builder does not know are done for it here and in the recorder's part ([`super::recorder`], `structures.rs`):
//!
//! * Triangles whose corners are packed in blocks and positions in 8 bytes are unpacked just before a build ([`Geometry`]).
//! * A structure that comes finished in one of the game's files is the console's own. The geometry it was made of comes with it, and it is
//!   built from that.
//! * A program that hit something reads the triangle's corners out of the console's structure. They are kept in a pool beside ours.
use std::collections::HashMap;
use std::hash::Hasher;
use std::ops::Not;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory4};
use windows::core::{Interface, w};

use super::fast::Sum;
use super::field::{ALIGN, Field};
use super::mapper::Mapper;
use super::relay::List;
use super::views::Mapped;
use crate::d3d::err;
use crate::title::get;

/// Addresses for structures; and for what is kept beside them, which programs reach by 32 bits.
const SPAN: u64 = 2 << 30;
const POOL: u64 = 4 << 30;
/// "Nowhere", where a program looks for the triangles it hit.
pub(super) const NOWHERE: u32 = u32::MAX;
/// What the list of places says of a structure whose triangles are not kept. (Of memory without one it says [`NOWHERE`].)
const UNKEPT: u32 = NOWHERE - 1;

/// Kinds of structures, as the API numbers them: one of instances, one of geometry.
pub(super) const TOP: u32 = 0;
const BOTTOM: u32 = 1;
pub(super) const ALLOW_UPDATE: u32 = 1;
pub(super) const ALLOW_COMPACTION: u32 = 2;
const FAST_TRACE: u32 = 4;
const FAST_BUILD: u32 = 8;
const PERFORM_UPDATE: u32 = 0x20;
/// The flags a PC has. (The engine's others are the console's own.)
const KNOWN: u32 = 0x3f;

/// Formats the console has and a PC does not: numbers of corners packed in blocks (a PC's "16 bits of any kind"), positions in 8 bytes (a
/// PC's two floats).
const PACKED: u32 = 53;
const SMALL: u32 = 16;
const NUMBERS_16: u32 = 57;
const NUMBERS_32: u32 = 42;
const FLOATS_3: u32 = 6;
/// The bytes in front of positions in 8 bytes that say how to read them.
pub(super) const SMALL_HEAD: u64 = 32;
/// Words before a packed buffer's blocks, and the least it has behind them.
pub(super) const PACKED_HEAD: u64 = 12;

/// What a structure is made of: the API's description of it, as the engine has written it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Inputs {
    pub(super) kind: u32,
    pub(super) flags: u32,
    /// Geometries, or instances.
    pub(super) count: u32,
    /// Geometries: one behind the other (0), or an address for each.
    layout: u32,
    /// Where they are.
    pub(super) at: u64,
}

/// Adaptive acceleration-structure build flag strategy (`CAIPI_RT_AS_FLAGS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AsFlagMode {
    /// Promote TLAS (`TOP`) from `FAST_BUILD` to `FAST_TRACE` (unless `CAIPI_PC_TOP_QUICK=1`); leave BLAS as-is.
    Default,
    /// `FAST_TRACE` on static BLASes, `FAST_BUILD` on TLASes and `ALLOW_UPDATE` dynamic BLASes.
    Hybrid,
    /// `FAST_TRACE` on TLASes (unless `CAIPI_PC_TOP_QUICK=1`) and static BLASes (no `ALLOW_UPDATE`).
    Trace,
    /// `FAST_BUILD` on TLASes and dynamic BLASes (`ALLOW_UPDATE`).
    Build,
    /// Keep BLAS flags untouched; switch TLAS (`TOP`) to `FAST_BUILD`.
    TlasBuild,
}

/// Dedicated VRAM threshold below which static BLASes keep the engine's own flags to save memory on <=16 GiB GPUs.
const STATIC_FAST_TRACE_MIN_VRAM: u64 = 17 << 30;

fn as_flag_mode() -> AsFlagMode {
    static MODE: LazyLock<AsFlagMode> = LazyLock::new(|| {
        let raw = std::env::var("CAIPI_RT_AS_FLAGS").ok();
        let vram = super::card::get().map_or(0, |c| c.memory);
        let mode = match raw.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("default") => AsFlagMode::Default,
            Some("hybrid") => AsFlagMode::Hybrid,
            Some("trace") => AsFlagMode::Trace,
            Some("build") => AsFlagMode::Build,
            Some("tlas-build") | Some("tlas_build") => AsFlagMode::TlasBuild,
            _ if vram > 0 && vram < STATIC_FAST_TRACE_MIN_VRAM => AsFlagMode::Default,
            _ => AsFlagMode::Trace,
        };
        tracing::info!(?mode, vram_mib = vram >> 20, "PC renderer: RT acceleration structure build flag mode");
        mode
    });
    *MODE
}

impl Inputs {
    /// A structure rays go through without hitting anything.
    pub(super) fn of_nothing() -> Inputs {
        Inputs { kind: BOTTOM, flags: FAST_TRACE, count: 0, layout: 0, at: 0 }
    }

    #[cfg(test)]
    pub(super) fn new(kind: u32, flags: u32, count: u32, at: u64) -> Inputs {
        Inputs { kind, flags, count, layout: 0, at }
    }

    /// The flags for the card's builder. Promotes static BLASes to `FAST_TRACE` on >=17 GiB GPUs
    /// for faster RT traversal, while honoring `CAIPI_PC_TOP_QUICK` and `CAIPI_RT_AS_FLAGS`.
    pub(super) fn wanted(&self) -> u32 {
        static QUICK: LazyLock<bool> = LazyLock::new(|| {
            let on = std::env::var("CAIPI_PC_TOP_QUICK").is_ok_and(|v| v.trim() == "1");
            tracing::info!(on, "PC renderer: structures of instances are built fast, as the engine asks (CAIPI_PC_TOP_QUICK)");
            on
        });
        let mut flags = self.wanted_with(as_flag_mode(), *QUICK);
        if self.kind == TOP && tlas_every() > 1 {
            flags |= ALLOW_UPDATE;
        }
        flags
    }

    #[cfg(test)]
    fn wanted_if(&self, quick: bool) -> u32 {
        self.wanted_with(AsFlagMode::Default, quick)
    }

    fn wanted_with(&self, mode: AsFlagMode, quick: bool) -> u32 {
        let flags = self.flags & KNOWN & !PERFORM_UPDATE;
        let dynamic = flags & ALLOW_UPDATE != 0;
        let top_fast_trace = |f: u32| if f & FAST_BUILD != 0 && !quick { (f & !FAST_BUILD) | FAST_TRACE } else { f };
        match mode {
            AsFlagMode::Default => {
                if self.kind == TOP { top_fast_trace(flags) } else { flags }
            }
            AsFlagMode::Hybrid => {
                if self.kind == TOP || dynamic {
                    (flags & !FAST_TRACE) | FAST_BUILD
                } else {
                    (flags & !FAST_BUILD) | FAST_TRACE
                }
            }
            AsFlagMode::Trace => {
                if self.kind == TOP {
                    top_fast_trace(flags)
                } else if !dynamic {
                    (flags & !FAST_BUILD) | FAST_TRACE
                } else {
                    flags
                }
            }
            AsFlagMode::Build => {
                if self.kind == TOP || dynamic {
                    (flags & !FAST_TRACE) | FAST_BUILD
                } else {
                    flags
                }
            }
            AsFlagMode::TlasBuild => {
                if self.kind == TOP { (flags & !FAST_TRACE) | FAST_BUILD } else { flags }
            }
        }
    }

    /// The geometries of a structure (none of one of instances).
    ///
    /// # Safety
    /// The engine's own, alive for the call.
    pub(super) unsafe fn geometries(&self) -> Vec<Geometry> {
        if self.kind == TOP || self.at == 0 {
            return Vec::new();
        }
        // SAFETY: the caller's: so many descriptions, or addresses of them, of seven words each.
        (0..self.count as usize)
            .map(|i| unsafe { Geometry(if self.layout == 0 { get(self.at as usize + 56 * i) } else { get(get::<usize>(self.at as usize + 8 * i)) }) })
            .collect()
    }

    /// A number for all that must be the same for a structure to be brought up to date and not built anew.
    pub(super) fn sum(&self, geometries: &[Geometry]) -> u64 {
        let mut sum = Sum::default();
        sum.write_u32(self.kind);
        sum.write_u32(self.wanted());
        // (Instances come and go: a structure of them is always built.)
        sum.write_u32(if self.kind == TOP { 0 } else { self.count });
        for g in geometries {
            let [kind, transform, formats, counts, ..] = g.0;
            [kind, u64::from(transform != 0), formats, counts].iter().for_each(|&w| sum.write_u64(w));
        }
        sum.finish()
    }
}

/// One geometry of a structure: the API's description with the console's formats in it. In words of 8 bytes: what it is and its flags; where
/// it is moved to (an address of 3 rows of 4 floats, or 0); the formats of the corners' numbers and of the corners; how many of each; where the
/// numbers are; where the corners are; from one to the next. Boxes have how many, where, and from one to the next from the second word on.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Geometry(pub(super) [u64; 7]);

impl Geometry {
    /// (Everything else the API knows is boxes.)
    pub(super) fn of_triangles(&self) -> bool {
        self.0[0] as u32 == 0
    }
    pub(super) fn transform(&self) -> u64 {
        if self.of_triangles() { self.0[1] } else { 0 }
    }
    /// The formats of the corners' numbers and of the corners.
    fn formats(&self) -> (u32, u32) {
        (self.0[2] as u32, (self.0[2] >> 32) as u32)
    }
    /// How many numbers of corners and how many corners there are.
    pub(super) fn counts(&self) -> (u32, u32) {
        let (numbers, corners) = (self.0[3] as u32, (self.0[3] >> 32) as u32);
        (if self.formats().0 == 0 { 0 } else { numbers }, corners)
    }
    pub(super) fn numbers_at(&self) -> u64 {
        self.0[4]
    }
    /// Where the corners (or the boxes) are.
    pub(super) fn corners_at(&self) -> u64 {
        if self.of_triangles() { self.0[5] } else { self.0[2] }
    }
    /// Bytes from one corner (or box) to the next. (The highest of the 16 bits the console has for it says something else.)
    pub(super) fn stride(&self) -> u64 {
        if self.of_triangles() { self.0[6] & 0x7fff } else { self.0[3] }
    }
    /// A packed triangle's first and last corner change places.
    pub(super) fn turned(&self) -> bool {
        self.of_triangles() && self.0[6] & 0x8000 != 0
    }
    pub(super) fn packed(&self) -> bool {
        self.of_triangles() && self.formats().0 == PACKED
    }
    pub(super) fn small(&self) -> bool {
        self.of_triangles() && self.formats().1 == SMALL
    }

    pub(super) fn triangles(&self) -> u32 {
        if !self.of_triangles() {
            return 0;
        }
        let (numbers, corners) = self.counts();
        (if self.formats().0 == 0 { corners } else { numbers }) / 3
    }

    /// The bytes its corners' numbers take when they are unpacked (two triangles at a time), and its corners.
    pub(super) fn unpacked(&self) -> [u64; 2] {
        let numbers = if self.packed() { 12 * u64::from(self.triangles().div_ceil(2)) } else { 0 };
        let corners = if self.small() { 12 * u64::from(self.counts().1) } else { 0 };
        [numbers, corners].map(|n| n.next_multiple_of(ALIGN))
    }

    /// The bytes of its corners' numbers and of its corners, as the engine has them, at least.
    pub(super) fn bytes(&self) -> [u64; 2] {
        let (numbers, corners) = self.counts();
        let of_numbers = match self.formats().0 {
            0 => 0,
            PACKED => PACKED_HEAD + 4 * u64::from(self.triangles()),
            NUMBERS_32 => 4 * u64::from(numbers),
            _ => 2 * u64::from(numbers),
        };
        let all = if self.of_triangles() { u64::from(corners) } else { self.0[1] };
        [of_numbers, all * self.stride()]
    }

    /// For the card: `places` are where it is moved to, its corners' numbers and its corners (or boxes), the way the card takes them.
    pub(super) fn for_card(&self, places: [u64; 3]) -> D3D12_RAYTRACING_GEOMETRY_DESC {
        let [transform, numbers_at, corners_at] = places;
        let flags = D3D12_RAYTRACING_GEOMETRY_FLAGS((self.0[0] >> 32) as i32 & 3);
        if !self.of_triangles() {
            let boxes = D3D12_RAYTRACING_GEOMETRY_AABBS_DESC {
                AABBCount: self.0[1],
                AABBs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: corners_at, StrideInBytes: self.stride() },
            };
            return D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS,
                Flags: flags,
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 { AABBs: boxes },
            };
        }
        let (numbers, corners) = self.counts();
        let (of_numbers, of_corners) = self.formats();
        let triangles = D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
            Transform3x4: transform,
            IndexFormat: DXGI_FORMAT(if self.packed() { NUMBERS_16 } else { of_numbers } as i32),
            VertexFormat: DXGI_FORMAT(self.corners_format() as i32),
            IndexCount: if self.packed() { 3 * self.triangles() } else { numbers },
            VertexCount: corners,
            IndexBuffer: numbers_at,
            VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: corners_at, StrideInBytes: if of_corners == SMALL { 12 } else { self.stride() } },
        };
        D3D12_RAYTRACING_GEOMETRY_DESC { Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES, Flags: flags, Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 { Triangles: triangles } }
    }

    /// The format of its corners on the card.
    pub(super) fn corners_format(&self) -> u32 {
        if self.small() { FLOATS_3 } else { self.formats().1 }
    }
    /// The bytes of one of its corners' numbers on the card.
    pub(super) fn number_bytes(&self) -> u32 {
        match self.formats().0 {
            0 => 0,
            NUMBERS_32 => 4,
            _ => 2,
        }
    }
}

/// `CAIPI_PC_RT_UPDATE_EVERY`: BLAS refits run every N frames per structure (1 = every frame, default 1).
pub(super) fn update_every() -> u64 {
    static N: LazyLock<u64> = LazyLock::new(|| {
        let n = std::env::var("CAIPI_PC_RT_UPDATE_EVERY")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(1)
            .clamp(1, 4);
        tracing::info!(n, "PC renderer: ray-tracing BLAS refit cadence (CAIPI_PC_RT_UPDATE_EVERY)");
        n
    });
    *N
}

/// `CAIPI_PC_RT_INSTANCE_CULL`: world-radius / distance threshold below which small distant BLASes are culled from TLAS (0 = off, default 0).
pub(crate) fn instance_cull() -> f32 {
    static R: LazyLock<f32> = LazyLock::new(|| {
        let r = std::env::var("CAIPI_PC_RT_INSTANCE_CULL")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .unwrap_or(0.0)
            .clamp(0.0, 0.05);
        let r = if r > 0.0 { r.max(0.0005) } else { 0.0 };
        tracing::info!(ratio = r, "PC renderer: ray-tracing small/far instance culling (CAIPI_PC_RT_INSTANCE_CULL)");
        r
    });
    *R
}

/// `CAIPI_PC_RT_INSTANCE_CULL_TRIS`: max triangle count of a BLAS inspected by instance culling (default 128, 1..=1024).
pub(super) fn instance_cull_tris() -> u32 {
    static N: LazyLock<u32> = LazyLock::new(|| {
        std::env::var("CAIPI_PC_RT_INSTANCE_CULL_TRIS")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(128)
            .clamp(1, 1024)
    });
    *N
}

/// Picks camera world position vs origin when a TLAS is in camera-relative space (matching `caipi-gpu/src/rt.rs`).
pub(super) fn eye_in_space(camera: [f32; 3], descs: &[[u32; 16]]) -> [f32; 3] {
    let mut named = 0usize;
    for d in descs {
        if d[14] != 0 || d[15] != 0 {
            named += 1;
        }
    }
    if named == 0 {
        return camera;
    }
    let step = descs.len().div_ceil(64).max(1);
    let (mut to_camera, mut to_origin, mut n) = (0.0f64, 0.0f64, 0u32);
    for d in descs.iter().step_by(step) {
        if d[14] == 0 && d[15] == 0 {
            continue;
        }
        let t = [d[3], d[7], d[11]].map(|w| f64::from(f32::from_bits(w)));
        if !t.iter().all(|v| v.is_finite()) {
            continue;
        }
        let c = [t[0] - f64::from(camera[0]), t[1] - f64::from(camera[1]), t[2] - f64::from(camera[2])];
        to_camera += (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt();
        to_origin += (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
        n += 1;
    }
    if n > 0 && to_origin < 0.5 * to_camera { [0.0; 3] } else { camera }
}

/// `CAIPI_PC_RT_TLAS_EVERY`: TLAS full rebuild cadence (1 = every frame, default 1; in-between frames skip or update in place only when every instance's BLAS/flags/mask match).
pub(super) fn tlas_every() -> u64 {
    static N: LazyLock<u64> = LazyLock::new(|| {
        let n = std::env::var("CAIPI_PC_RT_TLAS_EVERY")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(1)
            .clamp(1, 8);
        tracing::info!(n, "PC renderer: ray-tracing TLAS full-rebuild cadence (CAIPI_PC_RT_TLAS_EVERY)");
        n
    });
    *N
}

/// `CAIPI_PC_RT_SKIP_REFIT_POS`: skip re-running the positions copy compute shader on BLAS refits when the pool slice is reused (default on).
pub(super) fn skip_refit_pos() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let on = !std::env::var("CAIPI_PC_RT_SKIP_REFIT_POS").is_ok_and(|v| v.trim() == "0");
        tracing::info!(on, "PC renderer: skip positions pass on BLAS refits (CAIPI_PC_RT_SKIP_REFIT_POS)");
        on
    });
    *ON
}

/// What a structure was built as.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Built {
    pub(super) flags: u32,
    /// See [`Inputs::sum`].
    pub(super) sum: u64,
    /// Made smaller since.
    pub(super) small: bool,
    /// Instance count for TLAS (used to decide whether in-place update is valid).
    pub(super) count: u32,
}

/// A separate sparse field caps physical backing as well as live + retiring allocations.
/// As in the builder's update contract, index data at an unchanged address is immutable.
const INDEX_CAP: u64 = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IndexKey {
    numbers_at: u64,
    triangles: u32,
    vertex_count: u32,
    turned: bool,
    unpacked_bytes: u64,
}

impl IndexKey {
    fn of(g: &Geometry) -> Option<Self> {
        let unpacked_bytes = g.unpacked()[0];
        (unpacked_bytes != 0).then(|| Self {
            numbers_at: g.numbers_at(),
            triangles: g.triangles(),
            vertex_count: g.counts().1,
            turned: g.turned(),
            unpacked_bytes,
        })
    }
}

/// One allocation per BLAS. The ordered keys (including holes) identify each slice;
/// a mismatch replaces the allocation rather than rewriting any in-flight bytes.
pub(super) struct Indices {
    pool: Arc<Field>,
    keys: Box<[Option<IndexKey>]>,
    pub(super) va: u64,
    bytes: u64,
}

impl Indices {
    pub(super) fn base(&self) -> u64 {
        self.pool.va
    }
}

impl Drop for Indices {
    fn drop(&mut self) {
        // Each referencing Open holds an Arc through its submission fence. By the time
        // the last one drops the range is safe to return on the next field sweep.
        self.pool.leave(self.va - self.pool.va, self.bytes, 0);
    }
}

/// Memory of one structure.
#[derive(Clone, Default)]
struct Taken {
    len: u64,
    /// It lies in the stretch the engine deals out by itself.
    dealt: bool,
    built: Option<Built>,
    indices: Option<Arc<Indices>>,
    /// What is kept beside it, in the pool: where, and how much.
    beside: Option<(u64, u64)>,
}

/// Work recorded by one unpacking kernel. Bytes are aligned output slices, not GPU traffic.
#[derive(Clone, Copy, Default)]
struct DecodeWork {
    runs: u64,
    items: u64,
    groups: u64,
    bytes: u64,
}

impl DecodeWork {
    fn add(&mut self, work: Self) {
        self.runs += work.runs;
        self.items += work.items;
        self.groups += work.groups;
        self.bytes += work.bytes;
    }
}

#[derive(Default)]
struct DecodeCounts {
    packed: DecodeWork,
    on_update: DecodeWork,
    skipped: u64,
    dispatches: u64,
    vertices: DecodeWork,
    kernel_spans: u64,
    binding_spans: u64,
    equal_x_spans: u64,
    longest: u64,
}

/// Local to one recorder batch. Skips are not runs and do not break a span.
#[derive(Default)]
pub(super) struct DecodeBatch {
    counts: DecodeCounts,
    last: Option<(Program, Option<[u64; 2]>, u32)>,
    span: u64,
}

impl DecodeBatch {
    pub(super) fn skipped(&mut self) {
        self.counts.skipped += 1;
    }

    pub(super) fn dispatched(&mut self) {
        self.counts.dispatches += 1;
    }

    pub(super) fn record(&mut self, step: Program, source: Option<[u64; 2]>, items: u32, groups: u32, bytes: u64, again: bool) {
        let c = &mut self.counts;
        let work = DecodeWork { runs: 1, items: items.into(), groups: groups.into(), bytes };
        match step {
            Program::Triangles => {
                c.packed.add(work);
                if again {
                    c.on_update.add(work);
                }
            }
            Program::Corners => c.vertices.add(work),
            Program::Positions | Program::Instances => return,
        }
        let same_kernel = self.last.is_some_and(|(program, _, _)| program == step);
        let same_binding = same_kernel && source.is_some() && self.last.is_some_and(|(_, buffer, _)| buffer == source);
        let same_x = same_binding && self.last.is_some_and(|(_, _, x)| x == groups);
        c.kernel_spans += u64::from(!same_kernel);
        c.binding_spans += u64::from(!same_binding);
        c.equal_x_spans += u64::from(!same_x);
        self.span = if same_binding { self.span + 1 } else { 1 };
        c.longest = c.longest.max(self.span);
        self.last = Some((step, source, groups));
    }
}

/// One short merge per batch with geometry decodes, never a lock per dispatch.
#[derive(Default)]
pub(super) struct DecodeDiag(Mutex<DecodeWindow>);

#[derive(Default)]
struct DecodeWindow {
    start_frame: u64,
    batches: u64,
    counts: DecodeCounts,
}

impl DecodeDiag {
    pub(super) fn add(&self, batch: DecodeBatch) {
        let mut window = self.0.lock().unwrap_or_else(|e| e.into_inner());
        window.batches += 1;
        let (c, b) = (&mut window.counts, batch.counts);
        c.packed.add(b.packed);
        c.on_update.add(b.on_update);
        c.skipped += b.skipped;
        c.dispatches += b.dispatches;
        c.vertices.add(b.vertices);
        c.kernel_spans += b.kernel_spans;
        c.binding_spans += b.binding_spans;
        c.equal_x_spans += b.equal_x_spans;
        c.longest = c.longest.max(b.longest);
    }

    pub(super) fn line(&self, frame: u64) -> String {
        let next = DecodeWindow { start_frame: frame, ..Default::default() };
        let window = std::mem::replace(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()), next);
        let c = window.counts;
        let (p, u, v) = (c.packed, c.on_update, c.vertices);
        format!(
            "rt decode: frame={frame} frames={} batches={} runs={} packed_runs={} triangles={} packed_groups={} index_bytes={} \
             update_packed_runs={} update_triangles={} update_groups={} update_index_bytes={} vertex_runs={} vertices={} vertex_groups={} vertex_bytes={} \
             kernel_spans={} binding_spans={} equal_x_spans={} longest_binding_span={} skipped_packed_runs={} dispatches={}",
            frame - window.start_frame, window.batches, p.runs + v.runs, p.runs, p.items, p.groups, p.bytes,
            u.runs, u.items, u.groups, u.bytes, v.runs, v.items, v.groups, v.bytes,
            c.kernel_spans, c.binding_spans, c.equal_x_spans, c.longest, c.skipped, c.dispatches,
        )
    }
}

/// A recorder parks its build scratch between calls. The frame sweep can reclaim a
/// dormant recorder's allocation without touching the recorder or a live batch.
pub(super) const BENCH: u64 = 32 << 20;
pub(super) type BenchSlot = Arc<Mutex<Option<Bench>>>;

pub(super) struct Bench {
    pub(super) buffer: Arc<ID3D12Resource>,
    pub(super) va: u64,
    pub(super) bytes: u64,
    pub(super) used: u64,
    last_use: u64,
    last_large: u64,
}

impl Bench {
    pub(super) fn new(device: &ID3D12Device, need: u64, now: u64) -> Result<Self, String> {
        let bytes = need.next_power_of_two().max(BENCH);
        let buffer = Arc::new(own_buffer(device, bytes)?);
        // SAFETY: a plain query of the committed buffer.
        let va = unsafe { buffer.GetGPUVirtualAddress() };
        Ok(Self { buffer, va, bytes, used: 0, last_use: now, last_large: now })
    }

    pub(super) fn used_at(&mut self, now: u64) {
        self.last_use = now;
        if self.used > self.bytes / 2 {
            self.last_large = now;
        }
    }

    fn cold(&self, now: u64, pressure: bool) -> bool {
        let idle = if pressure { 30 } else { 300 };
        (self.bytes > BENCH && now.saturating_sub(self.last_large) >= idle)
            || (pressure && now.saturating_sub(self.last_use) >= idle)
    }
}

/// Programs of ours that run for builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Program {
    Triangles,
    Corners,
    Positions,
    Instances,
}

const CODE: [&[u8]; 4] = [
    include_bytes!("../../shaders/rays_triangles.dxil"),
    include_bytes!("../../shaders/rays_corners.dxil"),
    include_bytes!("../../shaders/rays_positions.dxil"),
    include_bytes!("../../shaders/rays_instances.dxil"),
];

/// Since the start.
#[derive(Default)]
pub(crate) struct Counts {
    pub(super) built: AtomicU64,
    pub(super) updated: AtomicU64,
    /// Those the engine wanted brought up to date, but there was nothing the same to start from.
    pub(super) anew: AtomicU64,
    pub(super) of_files: AtomicU64,
    pub(super) of_instances: AtomicU64,
    pub(super) instances: AtomicU64,
    pub(super) made_small: AtomicU64,
    pub(super) unpacked: AtomicU64,
    pub(super) triangles: AtomicU64,
    pub(super) skipped_refits: AtomicU64,
    pub(super) tlas_updated: AtomicU64,
    pub(super) tlas_skipped: AtomicU64,
    pub(super) tlas_culled: AtomicU64,
    pub(super) skipped_positions: AtomicU64,
    /// Sizes the engine asked for; memory it took and gave back; what there was none for.
    asked: AtomicU64,
    taken: AtomicU64,
    given_back: AtomicU64,
    refused: AtomicU64,
    /// The engine's room for the corners of moving objects.
    pub(super) corners: super::rays_room::Fill,
}

/// What a top-level build does under `CAIPI_PC_RT_TLAS_EVERY`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TlasPlan {
    Build,
    Update,
    Skip,
}

struct KeptTlas {
    flags: u32,
    count: u32,
    built: u64,
    writes: u64,
    dirty: bool,
    xform_hash: u64,
    ids: Vec<[u32; 4]>,
    names: Vec<u64>,
}

/// Virtual base address for synthetic structure handles in Soft RT mode (never dereferenced by GPU).
const SOFT_BASE: u64 = 0x0000_7E00_0000_0000;

/// See the module.
pub(crate) struct Rays {
    device: Option<ID3D12Device5>,
    structures: Option<Field>,
    /// Where the triangles of a structure's geometry are kept, and for one of instances where each instance's are.
    pool: Option<Field>,
    /// PengVIn sparse 64 MiB cache of unpacked BLAS indices reused across in-place BLAS updates (`CAIPI_RT_KEEP_INDICES=0` disables).
    indices: Option<Arc<Field>>,
    /// For every [`ALIGN`] bytes of the structures' memory: where in the pool the triangles of the one that begins there are.
    places: Option<Mapped>,
    /// Bump cursor within [`SOFT_BASE`]..[`SOFT_BASE`]+[`SPAN`] used when running in Soft RT mode (zero VRAM).
    soft_next: AtomicU64,
    /// By their places. Each belongs to whoever took it, until it is given back.
    taken: Mutex<HashMap<u64, Taken>>,
    /// Kept TLAS instance identities for safe `Skip` / `PERFORM_UPDATE` decisions.
    kept_tlas: Mutex<HashMap<u64, KeptTlas>>,
    /// Incremented whenever any BLAS is refitted in place.
    bottom_writes: AtomicU64,
    /// Incremented whenever any structure is built, compacted, or freed (invalidates per-recorder lock-free lookup caches).
    generation: AtomicU64,
    /// Last camera world position and the frame it was captured on (for RT instance culling).
    camera: Mutex<Option<(u64, [f32; 3])>>,
    /// The stretch the engine deals out by itself.
    dealt: Mutex<Vec<(u64, u64)>>,
    signature: Option<ID3D12RootSignature>,
    programs: Option<[ID3D12PipelineState; 4]>,
    pub(super) batched: Option<[ID3D12PipelineState; 2]>,
    /// A structure with no instances, for programs whose own is not there.
    pub(super) nothing: u64,
    /// The bytes a structure without geometry takes.
    pub(super) least: u64,
    /// Structures are built (else rays hit nothing, for a comparison).
    on: bool,
    /// Flags a structure is not brought up to date with, though it was built with them.
    not_again: u32,
    frame: AtomicU64,
    old: Mutex<Vec<(u64, ID3D12Resource)>>,
    pub(super) adaptive: bool,
    benches: Mutex<Vec<Weak<Mutex<Option<Bench>>>>>,
    /// What became of each structure, if somebody looks at them ([`super::listing::follows_rays`]): when, what, its address, and a number.
    past: Mutex<Vec<(u64, &'static str, u64, u64)>>,
    pub(super) counts: Counts,
    pub(super) decode_diag: Option<Box<DecodeDiag>>,
}

// SAFETY: D3D12 objects are free-threaded; the rest is atomics and mutexes.
unsafe impl Send for Rays {}
// SAFETY: as above.
unsafe impl Sync for Rays {}

/// Between compute unpacking and RT structure builds / positions passes.
pub(super) fn barrier_unpack(list: impl Into<List>) {
    // SAFETY: a list of the caller's.
    unsafe { list.into().with::<u8>(&[], |l, _| barrier_unpack_in(l)) };
}

fn barrier_unpack_in(list: &ID3D12GraphicsCommandList7) {
    let g = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE.0),
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS(D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0),
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &g },
    };
    // SAFETY: a list of the caller's; the barrier lives for the call.
    unsafe { list.Barrier(&[group]) };
}

/// What reads and writes structures, and what builds them, waits for what did before.
pub(super) fn barrier(list: impl Into<List>, compute: bool) {
    // SAFETY: a list of the caller's.
    unsafe { list.into().with::<u8>(&[], move |l, _| barrier_in(l, compute)) };
}

fn barrier_in(list: &ID3D12GraphicsCommandList7, compute: bool) {
    let shading = if compute { D3D12_BARRIER_SYNC_COMPUTE_SHADING } else { D3D12_BARRIER_SYNC_ALL_SHADING };
    let structures = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC(
            D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE.0
                | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE.0
                | D3D12_BARRIER_SYNC_COMPUTE_SHADING.0,
        ),
        SyncAfter: D3D12_BARRIER_SYNC(
            shading.0
                | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE.0
                | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE.0
                | D3D12_BARRIER_SYNC_COPY.0,
        ),
        AccessBefore: D3D12_BARRIER_ACCESS(
            D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE.0
                | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0,
        ),
        AccessAfter: D3D12_BARRIER_ACCESS(
            D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ.0
                | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE.0
                | D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0
                | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0
                | D3D12_BARRIER_ACCESS_COPY_SOURCE.0,
        ),
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &structures },
    };
    // SAFETY: a list of the caller's; the barrier lives for the call.
    unsafe { list.Barrier(&[group]) };
}

/// The API's description of a build's inputs. (`descriptions` has to live as long as it is used.)
pub(super) fn inputs(kind: u32, flags: u32, count: u32, instances: u64, descriptions: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE(kind as i32),
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(flags as i32),
        NumDescs: count,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: if kind == TOP {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: instances }
        } else {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: descriptions.as_ptr() }
        },
    }
}

/// How much a structure takes, a build's own notes, and an update's.
fn ask(device: &ID3D12Device5, inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS) -> [u64; 3] {
    let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: a description that lives for the call, and our own answer.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(inputs, &mut info) };
    [info.ResultDataMaxSizeInBytes, info.ScratchDataSizeInBytes, info.UpdateScratchDataSizeInBytes].map(|n| n.max(1).next_multiple_of(ALIGN))
}

/// A buffer of the card's own memory that builds work in: programs of ours and the builder read some of it and write some at the same time.
/// (It is made without a state for the whole of it, which would be one or the other.)
pub(super) fn own_buffer(device: &ID3D12Device, bytes: u64) -> Result<ID3D12Resource, String> {
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let properties = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let device: ID3D12Device10 = device.cast().map_err(err("the device is no ID3D12Device10"))?;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation.
    unsafe { device.CreateCommittedResource3(&properties, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_UNDEFINED, None, None, None, &mut made) }
        .map_err(err("a buffer for builds"))?;
    let made = made.ok_or("no buffer for builds")?;
    // SAFETY: a name for whoever looks at a capture.
    let _ = unsafe { made.SetName(w!("the builds' bench")) };
    Ok(made)
}

impl Rays {
    /// `mapper`: who puts memory behind the structures' addresses.
    pub(crate) fn new(device: &ID3D12Device, mapper: &Arc<Mapper>) -> Result<Rays, String> {
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        // SAFETY: a plain query into our own structure.
        let _ = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut options).cast(), size_of_val(&options) as u32) };
        if super::soft_rt::on() || options.RaytracingTier.0 < D3D12_RAYTRACING_TIER_1_1.0 {
            tracing::info!("PC renderer: ray-tracing structures disabled (Soft RT mode, 0 MiB allocated)");
            return Ok(Rays {
                device: None,
                structures: None,
                pool: None,
                indices: None,
                places: None,
                soft_next: AtomicU64::new(ALIGN),
                nothing: 0,
                least: ALIGN,
                on: false,
                not_again: 0,
                taken: Mutex::default(),
                kept_tlas: Mutex::default(),
                bottom_writes: AtomicU64::new(0),
                generation: AtomicU64::new(1),
                camera: Mutex::default(),
                dealt: Mutex::default(),
                signature: None,
                programs: None,
                batched: None,
                frame: AtomicU64::new(0),
                old: Mutex::default(),
                adaptive: false,
                benches: Mutex::default(),
                past: Mutex::default(),
                counts: Counts::default(),
                decode_diag: None,
            });
        }
        let own: ID3D12Device5 = device.cast().map_err(err("the device's ray tracing"))?;
        // SAFETY: plain creations; programs of ours, whose root signature stands in each of them.
        let (queue, signature, programs, batched) = unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .map_err(err("the structures' queue"))?;
            let signature: ID3D12RootSignature = device.CreateRootSignature(0, CODE[0]).map_err(err("the builds' root signature"))?;
            let make = |code: &[u8]| {
                let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                };
                let made = device.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
                std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
                made.map_err(err("a program for builds"))
            };
            let batched = if std::env::var("CAIPI_RT_BATCH_DECODE").is_ok_and(|v| v.trim() == "0") {
                None
            } else {
                let pair = || -> Result<_, String> {
                    Ok([make(include_bytes!("../../shaders/rays_triangles_batch.dxil"))?, make(include_bytes!("../../shaders/rays_corners_batch.dxil"))?])
                };
                pair().inspect_err(|why| tracing::warn!(%why, "PC renderer: RT decode batch tables unavailable; using individual dispatches")).ok()
            };
            (queue, signature.clone(), [make(CODE[0])?, make(CODE[1])?, make(CODE[2])?, make(CODE[3])?], batched)
        };
        let structures = Field::new(device, mapper, SPAN, true)?;
        let pool = Field::new(device, mapper, POOL, false)?;
        let indices = if std::env::var("CAIPI_RT_KEEP_INDICES").is_ok_and(|v| v.trim() == "0") {
            None
        } else {
            Field::new(device, mapper, INDEX_CAP, false).ok().map(Arc::new)
        };
        let places = Mapped::new(device, SPAN / ALIGN * 4)?;
        // SAFETY: the whole mapping, which is ours.
        unsafe { std::ptr::write_bytes(places.cpu as *mut u8, 0xff, places.bytes as usize) };
        let least = ask(&own, &inputs(BOTTOM, FAST_TRACE, 0, 0, &[]))[0];
        let nothing = empty(device, &own, &queue, &structures, mapper)?;
        // (The first of the pool is nobody's and stays noughts: where a program is led there, no triangle is found.)
        pool.take(ALIGN)?;
        Ok(Rays {
            device: Some(own),
            nothing,
            least,
            on: std::env::var("CAIPI_PC_RENDER_RAYS").is_ok_and(|v| v.trim() == "0").not(),
            not_again: if of_nvidia(device) { ALLOW_COMPACTION } else { 0 },
            structures: Some(structures),
            pool: Some(pool),
            indices,
            places: Some(places),
            soft_next: AtomicU64::new(ALIGN),
            taken: Mutex::default(),
            kept_tlas: Mutex::default(),
            bottom_writes: AtomicU64::new(0),
            generation: AtomicU64::new(1),
            camera: Mutex::default(),
            dealt: Mutex::default(),
            signature: Some(signature),
            programs: Some(programs),
            batched,
            frame: AtomicU64::new(0),
            old: Mutex::default(),
            adaptive: !std::env::var("CAIPI_RT_ADAPTIVE_MEM").is_ok_and(|v| v.trim() == "0"),
            benches: Mutex::default(),
            past: Mutex::default(),
            counts: Counts::default(),
            decode_diag: std::env::var("CAIPI_RT_DECODE_DIAG").is_ok_and(|v| v.trim() == "1").then(Box::default),
        })
    }

    #[inline]
    fn va_base(&self) -> u64 {
        self.structures.as_ref().map_or(SOFT_BASE, |s| s.va)
    }

    fn soft_alloc(&self, bytes: u64) -> u64 {
        let step = bytes.max(ALIGN).next_multiple_of(ALIGN);
        let prev = self.soft_next.fetch_add(step, Relaxed);
        let limit = SPAN - (1 << 20);
        if prev + step < limit {
            prev
        } else {
            self.soft_next.store(ALIGN + step, Relaxed);
            ALIGN
        }
    }

    /// Structures are built.
    pub(super) fn on(&self) -> bool {
        self.on
    }

    /// The flags a structure built with `flags` is brought up to date with.
    pub(super) fn again(&self, flags: u32) -> u32 {
        flags & !self.not_again | PERFORM_UPDATE
    }

    pub(super) fn signature(&self) -> &ID3D12RootSignature {
        self.signature.as_ref().expect("rays signature only used when rays.on()")
    }

    pub(super) fn program(&self, which: Program) -> &ID3D12PipelineState {
        &self.programs.as_ref().expect("rays programs only used when rays.on()")[which as usize]
    }

    fn taken(&self) -> MutexGuard<'_, HashMap<u64, Taken>> {
        self.taken.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The card's address of the pool, and what programs that look instances up in it want to know of the structures' memory.
    pub(super) fn pool(&self) -> u64 {
        self.pool.as_ref().map_or(0, |p| p.va)
    }
    pub(super) fn pool_end(&self) -> u32 {
        self.pool.as_ref().map_or(0, |p| p.end().min(u64::from(u32::MAX)) as u32)
    }
    pub(crate) fn set_camera(&self, eye: [f32; 3]) {
        if eye.iter().all(|v| v.is_finite()) {
            *self.camera.lock().unwrap_or_else(|e| e.into_inner()) = Some((self.frame.load(Relaxed), eye));
        }
    }
    pub(super) fn camera_eye(&self) -> Option<[f32; 3]> {
        let now = self.frame.load(Relaxed);
        self.camera
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .filter(|&(at, _)| now.saturating_sub(at) <= 8)
            .map(|(_, eye)| eye)
    }
    pub(super) fn places(&self) -> (u64, [u32; 3]) {
        let base = self.va_base();
        let places_va = self.places.as_ref().map_or(0, |p| p.va);
        (places_va, [base as u32, (base >> 32) as u32, (SPAN / ALIGN) as u32])
    }

    /// An address lies in the structures' memory.
    pub(crate) fn holds(&self, at: u64) -> bool {
        at.wrapping_sub(self.va_base()) < SPAN
    }

    // -----------------------------------------------------------------------
    // What the engine asks.
    // -----------------------------------------------------------------------

    /// How big a structure gets.
    pub(super) fn sizes(&self, of: &Inputs, geometries: &[Geometry]) -> [u64; 3] {
        self.counts.asked.fetch_add(1, Relaxed);
        let Some(device) = &self.device else {
            return [ALIGN, ALIGN, ALIGN];
        };
        // (The builder looks whether an address is there, not where it is.)
        let there = |address: u64| if address != 0 { ALIGN } else { 0 };
        let all: Vec<_> = geometries.iter().map(|g| g.for_card([there(g.transform()), if g.counts().0 != 0 { ALIGN } else { 0 }, ALIGN])).collect();
        ask(device, &inputs(of.kind, of.wanted(), if of.kind == TOP { of.count } else { all.len() as u32 }, ALIGN, &all))
    }

    /// The same for a description of the engine's.
    ///
    /// # Safety
    /// It and its geometries are alive for the call.
    pub(crate) unsafe fn sizes_of(&self, description: usize) -> [u64; 3] {
        if self.device.is_none() {
            self.counts.asked.fetch_add(1, Relaxed);
            return [ALIGN, ALIGN, ALIGN];
        }
        // SAFETY: the caller's.
        unsafe {
            let of = get::<Inputs>(description);
            self.sizes(&of, &of.geometries())
        }
    }

    /// Memory for a structure: its address.
    pub(crate) fn take(&self, bytes: u64) -> Option<u64> {
        let Some(structures) = &self.structures else {
            let at = self.soft_alloc(bytes);
            self.counts.taken.fetch_add(1, Relaxed);
            self.taken().insert(at, Taken { len: bytes.max(ALIGN), ..Default::default() });
            return Some(SOFT_BASE + at);
        };
        match structures.take(bytes) {
            Ok(at) => {
                self.counts.taken.fetch_add(1, Relaxed);
                self.notes("taken", at, bytes);
                self.taken().insert(at, Taken { len: bytes, ..Default::default() });
                Some(structures.va + at)
            }
            Err(_) => {
                self.counts.refused.fetch_add(1, Relaxed);
                None
            }
        }
    }

    /// A stretch the engine deals out by itself: memory comes behind the pieces.
    pub(crate) fn take_stretch(&self, bytes: u64) -> Option<u64> {
        let Some(structures) = &self.structures else {
            let at = self.soft_alloc(bytes);
            self.dealt.lock().unwrap_or_else(|e| e.into_inner()).push((at, bytes));
            return Some(SOFT_BASE + at);
        };
        let at = structures.take_bare(bytes)?;
        self.dealt.lock().unwrap_or_else(|e| e.into_inner()).push((at, bytes));
        Some(structures.va + at)
    }

    /// The engine dealt out a piece of its stretch. `false`: there is no memory for it.
    pub(crate) fn piece(&self, address: u64, bytes: u64) -> bool {
        if !self.holds(address) || bytes == 0 {
            return false;
        }
        let at = address - self.va_base();
        if let Some(structures) = &self.structures
            && structures.back(at, bytes).is_err()
        {
            self.counts.refused.fetch_add(1, Relaxed);
            return false;
        }
        self.counts.taken.fetch_add(1, Relaxed);
        self.notes("dealt out", at, bytes);
        let before = self.taken().insert(at, Taken { len: bytes, dealt: true, ..Default::default() });
        // (One that began there and that nobody told us the end of.)
        if let Some(t) = before {
            self.leaves(at, &t, self.frame.load(Relaxed));
        }
        true
    }

    /// The engine gives an address back (`why`: for whoever looks at it later). `true`: it was ours to deal out, and nobody else has to hear
    /// of it.
    pub(crate) fn given_back(&self, address: u64, why: &'static str) -> bool {
        if !self.holds(address) {
            return false;
        }
        let at = address - self.va_base();
        self.notes(why, at, 0);
        let now = self.frame.load(Relaxed);
        // (The first piece of a stretch begins where the stretch does. The engine gives the stretch back when nothing of it is used.)
        let gone = self.taken().remove(&at);
        if let Some(t) = gone {
            self.leaves(at, &t, now);
            return !t.dealt;
        }
        let mut stretches = self.dealt.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = stretches.iter().position(|s| s.0 == at) {
            let (at, bytes) = stretches.swap_remove(i);
            let left: Vec<_> = self.taken().extract_if(|a, _| (at..at + bytes).contains(a)).collect();
            left.iter().for_each(|(at, t)| self.leaves(*at, t, now));
            if let Some(structures) = &self.structures {
                structures.leave_bare(at, bytes, now);
            }
            return true;
        }
        // (A piece nobody told us of is the engine's own to give back.)
        !stretches.iter().any(|&(from, bytes)| (from..from + bytes).contains(&at))
    }

    fn notes(&self, what: &'static str, at: u64, number: u64) {
        if super::listing::follows_rays() {
            self.past.lock().unwrap_or_else(|e| e.into_inner()).push((self.frame.load(Relaxed), what, at, number));
        }
    }

    /// What became of each structure, a line each: the frame, what, its address, and a number (bytes, an entry, flags, or another address).
    pub(super) fn past(&self) -> String {
        let base = self.va_base();
        let all = self.past.lock().unwrap_or_else(|e| e.into_inner());
        let mut text = format!("now {}\n", self.frame.load(Relaxed));
        all.iter().for_each(|(frame, what, at, number)| text.push_str(&format!("{frame} {what} {:#x} {number:#x}\n", base + at)));
        text
    }

    fn leaves(&self, at: u64, t: &Taken, now: u64) {
        self.counts.given_back.fetch_add(1, Relaxed);
        self.generation.fetch_add(1, std::sync::atomic::Ordering::Release);
        let addr = self.va_base() + at;
        self.invalidate_tlas_for(addr);
        // (From here on no structure of instances is built with it.)
        if let Some(places) = &self.places {
            places.put((at / ALIGN) as u32, NOWHERE);
        }
        if let Some((place, bytes)) = t.beside
            && let Some(pool) = &self.pool
        {
            pool.leave(place, bytes, now);
        }
        if let Some(structures) = &self.structures {
            if t.dealt {
                structures.leave_memory(at, t.len, now);
            } else {
                structures.leave(at, t.len, now);
            }
        }
    }

    // -----------------------------------------------------------------------
    // What the recorder does.
    // -----------------------------------------------------------------------

    /// Generation counter for per-recorder lock-free lookup caches.
    #[inline]
    pub(super) fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Single-lock lookup of whether a structure is built at `address` and its pool offset (`beside`).
    pub(super) fn lookup(&self, address: u64) -> Option<Option<u64>> {
        if !self.holds(address) {
            return None;
        }
        let taken = self.taken();
        let t = taken.get(&(address - self.va_base()))?;
        t.built.is_some().then(|| t.beside.map(|(place, _)| place))
    }

    /// How much memory a structure's address has, and what was built there.
    pub(super) fn at(&self, address: u64) -> Option<(u64, Option<Built>)> {
        if !self.holds(address) {
            return None;
        }
        self.taken().get(&(address - self.va_base())).map(|t| (t.len, t.built))
    }

    /// For diagnostics: what lies at an address where no structure's memory begins.
    pub(super) fn whereabouts(&self, address: u64) -> String {
        if !self.holds(address) {
            return format!("{address:#x}, not among the structures");
        }
        let at = address - self.va_base();
        if let Some((from, len)) = self
            .taken()
            .iter()
            .map(|(from, t)| (*from, t.len))
            .find(|&(from, len)| (from..from + len).contains(&at))
        {
            return format!("{address:#x}, {} bytes into one of {len}", at - from);
        }
        let dealt = self
            .dealt
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|&(from, len)| (from..from + len).contains(&at));
        format!(
            "{address:#x}, {}",
            if dealt {
                "in a stretch of the engine's, dealt out to nobody"
            } else {
                "given back or never dealt out"
            }
        )
    }

    /// Current frame number.
    pub(super) fn now_frame(&self) -> u64 {
        self.frame.load(Relaxed)
    }

    /// Notes that a BLAS was refitted in place (TLASes must at least update, not skip).
    pub(super) fn note_blas_refit(&self) {
        self.bottom_writes.fetch_add(1, Relaxed);
    }

    /// Marks any kept TLAS referencing `address` (or living at `address`) dirty so it does a full rebuild next.
    pub(super) fn invalidate_tlas_for(&self, address: u64) {
        let mut kept = self.kept_tlas.lock().unwrap_or_else(|e| e.into_inner());
        kept.remove(&address);
        for k in kept.values_mut() {
            if k.names.binary_search(&address).is_ok() {
                k.dirty = true;
            }
        }
    }

    /// Decides whether a TLAS build at `to` can safely be skipped, updated in place (`PERFORM_UPDATE`), or must be rebuilt in full.
    pub(super) fn plan_tlas(&self, to: u64, flags: u32, count: u32, descs: &[[u32; 16]], frame: u64, every: u64) -> TlasPlan {
        let mut ids: Vec<[u32; 4]> = Vec::with_capacity(descs.len());
        let mut names: Vec<u64> = Vec::with_capacity(descs.len());
        let mut xform_hash: u64 = 0xcbf2_9ce4_8422_2325;
        for d in descs {
            for &w in &d[..12] {
                xform_hash ^= u64::from(w);
                xform_hash = xform_hash.wrapping_mul(0x0000_0100_0000_01B3);
            }
            let id = [d[12], d[13], d[14], d[15]];
            ids.push(id);
            let addr = u64::from(id[2]) | (u64::from(id[3]) << 32);
            if addr != 0 {
                names.push(addr);
            }
        }
        names.sort_unstable();
        names.dedup();
        let writes = self.bottom_writes.load(Relaxed);
        let mut kept = self.kept_tlas.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(k) = kept.get_mut(&to)
            && !k.dirty
            && k.count == count
            && k.flags == flags
            && k.ids == ids
        {
            let age = frame.saturating_sub(k.built);
            let phase = frame.wrapping_add((to >> 8).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)) % every.max(1) == 0;
            if age < every && (age == 0 || !phase) {
                if writes == k.writes && xform_hash == k.xform_hash {
                    return TlasPlan::Skip;
                }
                k.writes = writes;
                k.xform_hash = xform_hash;
                return TlasPlan::Update;
            }
        }
        kept.insert(to, KeptTlas { flags, count, built: frame, writes, dirty: false, xform_hash, ids, names });
        TlasPlan::Build
    }

    /// Prepare, but don't publish until scratch reservation also succeeds. A rebuild,
    /// including a failed update request, never inherits the old contents.
    pub(super) fn indices_for(&self, address: u64, built: Built, again: bool, gs: &[Geometry]) -> (Option<Arc<Indices>>, bool) {
        let Some(pool) = &self.indices else { return (None, false) };
        if built.flags & ALLOW_UPDATE == 0 || gs.is_empty() {
            return (None, false);
        }
        if again
            && let Some(t) = self.taken().get(&address.wrapping_sub(self.va_base()))
            && t.built == Some(built)
            && let Some(old) = &t.indices
            && old.keys.iter().copied().eq(gs.iter().map(IndexKey::of))
        {
            return (Some(old.clone()), true);
        }
        let bytes: u64 = gs.iter().map(|g| g.unpacked()[0]).sum();
        if bytes == 0 || bytes > INDEX_CAP {
            return (None, false);
        }
        let Ok(at) = pool.take(bytes) else { return (None, false) };
        let keys = gs.iter().map(IndexKey::of).collect();
        (Some(Arc::new(Indices { pool: pool.clone(), keys, va: pool.va + at, bytes })), false)
    }

    /// A structure is built at an address from here on. `beside`: the bytes that are kept beside it, `varies`: it is one of instances, next time it may be some more.
    /// Where they go (the same place as before if it serves), or [`NOWHERE`], and whether an existing pool slice was reused.
    pub(super) fn built_reused(&self, address: u64, built: Built, beside: u64, varies: bool, indices: Option<Arc<Indices>>) -> (u32, bool) {
        let (Some(pool), Some(places)) = (&self.pool, &self.places) else {
            return (NOWHERE, false);
        };
        let at = address.wrapping_sub(self.va_base());
        let now = self.frame.load(Relaxed);
        self.notes("built", at, built.flags.into());
        let mut taken = self.taken();
        let Some(t) = taken.get_mut(&at) else { return (NOWHERE, false) };
        let serves = |have: u64| have >= beside && have <= 2 * beside.next_multiple_of(4096);
        let had = t.beside.is_some();
        if let Some((place, bytes)) = t.beside.filter(|&(_, bytes)| beside == 0 || !serves(bytes)) {
            pool.leave(place, bytes, now);
            t.beside = None;
        }
        let reused = had && t.beside.is_some() && beside != 0;
        if t.beside.is_none() && beside != 0 {
            let bytes = if varies { beside + beside / 4 } else { beside };
            t.beside = pool.take(bytes).ok().map(|place| (place, bytes));
        }
        t.built = Some(built);
        t.indices = indices;
        let place = t.beside.map(|(place, _)| place as u32);
        // (A structure of instances is none an instance may name: one that still names what lay here before it would have the card build a
        // structure of instances within another, and find nothing in it at all.)
        places.put((at / ALIGN) as u32, if varies { NOWHERE } else { place.unwrap_or(UNKEPT) });
        self.generation.fetch_add(1, std::sync::atomic::Ordering::Release);
        (place.unwrap_or(NOWHERE), reused)
    }

    #[cfg(test)]
    pub(super) fn built(&self, address: u64, built: Built, beside: u64, varies: bool) -> u32 {
        self.built_reused(address, built, beside, varies, None).0
    }

    /// A structure was made smaller: what is kept beside it goes along. (The first one's lists still find it where it was.)
    pub(super) fn made_small(&self, from: u64, to: u64) {
        let (Some(pool), Some(places)) = (&self.pool, &self.places) else { return };
        self.invalidate_tlas_for(from);
        self.invalidate_tlas_for(to);
        let base = self.va_base();
        let [from, to] = [from, to].map(|a| a.wrapping_sub(base));
        self.notes("made smaller at", from, base + to);
        let mut taken = self.taken();
        if !taken.contains_key(&to) {
            return;
        }
        let Some(source) = taken.get_mut(&from) else { return };
        source.indices = None;
        let (built, beside) = (source.built, source.beside.take());
        if let Some(t) = taken.get_mut(&to) {
            t.indices = None;
            if let Some((place, bytes)) = t.beside.take() {
                pool.leave(place, bytes, self.frame.load(Relaxed));
            }
            (t.built, t.beside) = (built.map(|b| Built { small: true, ..b }), beside);
        }
        places.put((to / ALIGN) as u32, beside.map_or(UNKEPT, |(place, _)| place as u32));
        self.generation.fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    /// For a structure of instances: where in the pool it is said where each one's triangles are.
    #[cfg(test)]
    pub(super) fn beside(&self, address: u64) -> Option<u64> {
        self.taken().get(&address.wrapping_sub(self.va_base()))?.beside.map(|(place, _)| place)
    }

    /// A buffer the lists recorded so far still use.
    pub(super) fn no_longer(&self, buffer: ID3D12Resource) {
        self.old.lock().unwrap_or_else(|e| e.into_inner()).push((self.frame.load(Relaxed), buffer));
    }

    pub(super) fn bench_slot(&self) -> BenchSlot {
        let slot = Arc::new(Mutex::new(None));
        self.benches.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::downgrade(&slot));
        slot
    }

    fn trim_benches(&self, now: u64, pressure: bool) {
        self.benches.lock().unwrap_or_else(|e| e.into_inner()).retain(|weak| {
            let Some(slot) = weak.upgrade() else { return false };
            if let Ok(mut parked) = slot.try_lock()
                && parked.as_ref().is_some_and(|b| b.cold(now, pressure))
            {
                *parked = None;
            }
            true
        });
    }

    pub(super) fn frame(&self) {
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        let pressure = self.adaptive && (super::card::short() || super::card::near_budget());
        if self.adaptive {
            self.trim_benches(now, pressure);
        }
        for field in [self.structures.as_ref(), self.indices.as_deref(), self.pool.as_ref()].into_iter().flatten() {
            if pressure { field.frame_with_retention(now, 30) } else { field.frame(now) }
        }
        self.old.lock().unwrap_or_else(|e| e.into_inner()).retain(|(since, _)| since + super::field::FRAMES > now);
    }

    /// The buffers programs look a hit's triangle up in, for files: what their names end in, and the bytes that are used.
    pub(super) fn all(&self) -> Vec<(&'static str, &ID3D12Resource, u64)> {
        match (&self.pool, &self.places) {
            (Some(pool), Some(places)) => vec![("-corners.bin", pool.resource(), pool.end()), ("-places.bin", &places.resource, places.bytes)],
            _ => Vec::new(),
        }
    }

    /// Every structure in a line: its address, how much memory it has, what it was built as, and what is kept beside it.
    pub(super) fn text(&self) -> String {
        let base = self.va_base();
        let mut lines: Vec<(u64, Taken)> = self.taken().iter().map(|(&at, t)| (at, t.clone())).collect();
        lines.sort_unstable_by_key(|(at, _)| *at);
        let mut text = format!("from {base:#x}\n");
        for (at, t) in lines {
            let built = t.built.map_or("not built".into(), |b| format!("flags {:#x}{}", b.flags, if b.small { " made smaller" } else { "" }));
            let beside = t.beside.map_or("nothing beside".into(), |(place, bytes)| format!("beside {place:#x}+{bytes:#x}"));
            text.push_str(&format!("{:#x} {:#x} {built} {beside}\n", base + at, t.len));
        }
        text
    }

    /// The bytes behind the structures and behind what is kept beside them.
    pub(crate) fn on_card(&self) -> u64 {
        self.structures.as_ref().map_or(0, |s| s.bytes().1)
            + self.indices.as_ref().map_or(0, |i| i.bytes().1)
            + self.pool.as_ref().map_or(0, |p| p.bytes().1)
    }

    /// The counters in one line.
    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let (mut alive, mut pieces, mut built) = (0u64, 0u64, 0u64);
        for t in self.taken().values() {
            alive += 1;
            pieces += if t.dealt { t.len } else { 0 };
            built += u64::from(t.built.is_some());
        }
        let stretch: u64 = self.dealt.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|s| s.1).sum();
        let (taken, memory) = self.structures.as_ref().map_or((0, 0), Field::bytes);
        let (kept, pool) = self.pool.as_ref().map_or((0, 0), Field::bytes);
        format!(
            "structures: {} built ({} of the game's files, {} in place of an update), {} brought up to date, {} of instances ({} instances), {} made smaller; {} buffers unpacked, \
             {} triangles kept; {alive} there ({built} built), {} MiB in pieces of the engine's {} MiB, {} MiB in all with {} MiB of memory, triangles beside them {} of {} MiB; \
             {} sizes asked, {} taken, {} given back, {} without memory; skipped {} refits and {} positions, {} top updated / {} top skipped / {} top culled{}",
            n(&c.built),
            n(&c.of_files),
            n(&c.anew),
            n(&c.updated),
            n(&c.of_instances),
            n(&c.instances),
            n(&c.made_small),
            n(&c.unpacked),
            n(&c.triangles),
            pieces >> 20,
            stretch >> 20,
            taken >> 20,
            memory >> 20,
            kept >> 20,
            pool >> 20,
            n(&c.asked),
            n(&c.taken),
            n(&c.given_back),
            n(&c.refused),
            n(&c.skipped_refits),
            n(&c.skipped_positions),
            n(&c.tlas_updated),
            n(&c.tlas_skipped),
            n(&c.tlas_culled),
            c.corners.line(),
        )
    }
}

/// Whether the card is one of NVIDIA's. (Its driver may stop for good where a structure that can be made smaller is brought up to date as one.)
fn of_nvidia(device: &ID3D12Device) -> bool {
    // SAFETY: plain queries.
    unsafe {
        let of = |f: IDXGIFactory4| f.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid())?.GetDesc1();
        CreateDXGIFactory1().and_then(of).is_ok_and(|d| d.VendorId == 0x10DE)
    }
}

/// Builds a structure without instances, and waits for it: its address.
fn empty(device: &ID3D12Device, own: &ID3D12Device5, queue: &ID3D12CommandQueue, structures: &Field, mapper: &Mapper) -> Result<u64, String> {
    let of = inputs(TOP, FAST_TRACE, 0, 0, &[]);
    let [bytes, notes, _] = ask(own, &of);
    let at = structures.va + structures.take(bytes)?;
    let scratch = own_buffer(device, notes)?;
    // SAFETY: a list of our own with one build into memory of ours, run to its end before anything of it goes.
    unsafe {
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(err("an allocator"))?;
        let list: ID3D12GraphicsCommandList7 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(err("a list"))?;
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: at,
            Inputs: of,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
        };
        list.BuildRaytracingAccelerationStructure(&desc, None);
        list.Close().map_err(err("the empty structure's list"))?;
        mapper.before(queue)?;
        queue.ExecuteCommandLists(&[Some(list.cast().map_err(err("a list"))?)]);
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("a fence"))?;
        queue.Signal(&fence, 1).map_err(err("a signal"))?;
        fence.SetEventOnCompletion(1, Default::default()).map_err(err("a wait"))?;
        device.GetDeviceRemovedReason().map_err(err("the card, after an empty structure"))?;
    }
    Ok(at)
}

#[cfg(test)]
#[path = "rays_tests.rs"]
mod tests;
