//! Indirect execution's arguments, bounded before the GPU reads them. The
//! title's own compute passes write most of them; a pass we drop or
//! translate wrongly leaves whatever the memory held, and a draw of four
//! billion vertices or a dispatch past the host's limits runs until the
//! host resets the display driver. So active records are copied and clamped
//! on the GPU into a device-local scratch buffer, just before execution, by a
//! compute shader of ours (HLSL compiled by the system's compiler; a 5.1
//! shader with its root signature inside), leaving the title's argument and
//! count buffers untouched.
//!
//! Each clamp of a recording writes a place of the list's scratch buffer
//! of its own (`HostList::indirect_slot`), which stays in the common state
//! as the host copies do: what orders the record's write before the
//! clamp's read is the title's barrier to execute-indirect, widened to the
//! clamp's compute read (`crate::barriers` `Read::widen`), and the clamp's
//! write before the fetch one global barrier after it
//! (`crate::barriers::Wait::ClampAfter`). The budget's words are touched
//! by atomics only (in the source below), between clamps unordered. The
//! executions that read the scratch record no barrier of their own.
//!
//! When a count buffer is given, threads at or past `min(max, count)` return
//! immediately without charging the list's budget or reading uninitialized
//! tail slots. Each list has a budget (2^27 vertex instances or threads,
//! groups counted as 64 threads, mesh groups as 128): active records past it
//! run empty, saturating without 32-bit wraparound so a list of thousands of
//! garbage records cannot run for seconds either.
//!
//! A draw record of 2^23 or more vertices or indices an instance, and a
//! mesh record over 65,535 groups, is a slot the title has not filled (it
//! leaves all ones there): such a record runs empty and charges nothing.
//!
//! shortcut: the bounds (below 2^23 vertices an instance, 2^26 vertex
//! instances, 65,535 groups per dimension and 2^20 per dispatch,
//! one-dimensional mesh dispatches, the budget) cut legitimate work beyond them; raise them if
//! the title needs more.

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, s};

use crate::host::{HostList, host};

// Written for both compilers `D3DCompile` may be: Microsoft's and, under
// Wine, vkd3d-shader's, which lacks `ByteAddressBuffer`/`RWByteAddressBuffer`
// methods, `[allow_uav_condition]`, and embedded `[RootSignature(...)]`.
// Root SRVs/UAVs take structured word buffers identically.
const SOURCE: &str = r#"
cbuffer Record : register(b0) {
    uint kind;
    uint stride;
    uint records;
    uint args_offset;
    // Bit 0: a count buffer bounds the records. Bit 2: one dispatch,
    // written as records of at most 65,535 groups in x each, as many as
    // bits 8-11 say (`parts`, below). Bit 3: the check below. Bit 4:
    // zero-GS TOPO(19) DRAW expansion (3 -> 6 vertices/rect). Bit 5:
    // zero-GS TOPO(19) DRAW_INDEXED -> packed 16-byte DRAW expansion.
    uint has_count;
    // (In the check: the program's tag.)
    uint count_offset;
};
StructuredBuffer<uint> src_args : register(t0);
StructuredBuffer<uint> count_buf : register(t1);
RWStructuredBuffer<uint> dst_args : register(u0);
// The list's work so far (vertex instances, threads): past the budget,
// records run empty.
RWStructuredBuffer<uint> budget : register(u1);
static const uint BUDGET = 1u << 27;
// The vertices or indices an instance from which a draw record runs empty.
static const uint MOST_DRAW = 1u << 23;
// Groups of one dispatch; more run empty.
static const uint GROUPS = 1u << 20;
// The most parts of a dispatch in parts (`SPLIT_MOST`).
static const uint SPLIT_MOST = 8u;
// Each group charges the budget once: the costs of its records go here,
// one thread charges their sum, saturating as each record would in lane
// order, and every thread then reads whether its own record fitted. A
// compare and swap per record, 64 threads racing for one word, cost a
// round for each record, and in memory the CPU maps (where the
// budget was) every atomic crosses the bus on a card of its own.
groupshared uint costs[64];
groupshared uint fits[64];
groupshared uint largest_asked;
groupshared uint all_asked;
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    uint eff_count = records;
    // Bit 3: the check of one dispatch record executed as made (one group,
    // diagnostics): budget word 7 counts a record that asks more than
    // 65,535 groups in a dimension, word 8 takes the largest x, word 9 the
    // tag of a program whose record did. No record is active then: nothing
    // else is charged or written.
    if ((has_count & 8u) != 0) {
        if (id.x == 0) {
            uint at = args_offset / 4u;
            uint3 given = uint3(src_args[at], src_args[at + 1u], src_args[at + 2u]);
            uint was;
            if (max(given.x, max(given.y, given.z)) > 65535u) {
                InterlockedAdd(budget[7], 1u, was);
                InterlockedMax(budget[9], count_offset, was);
            }
            InterlockedMax(budget[8], given.x, was);
        }
        eff_count = 0;
    }
    // Bits 4 and 5 (uniform across the dispatch): zero-GS TOPO(19)
    // rectangle-list indirect argument expansion (3 vertices/rect -> 6
    // triangle-list vertices/rect). No budget atomics or group sync.
    if ((has_count & 48u) != 0) {
        if ((has_count & 1u) != 0) {
            eff_count = min(eff_count, count_buf[count_offset / 4u]);
        }
        if (id.x < eff_count) {
            uint stride_words = stride / 4u;
            uint src_at = (args_offset / 4u) + id.x * stride_words;
            uint vcount = (src_args[src_at] / 3u) * 6u;
            uint icount = src_args[src_at + 1u];
            uint svert = (src_args[src_at + 2u] / 3u) * 6u;
            if ((has_count & 32u) != 0) {
                uint dst_at = id.x * 4u;
                dst_args[dst_at] = vcount;
                dst_args[dst_at + 1u] = icount;
                dst_args[dst_at + 2u] = svert;
                dst_args[dst_at + 3u] = src_args[src_at + 4u];
            } else {
                uint dst_at = id.x * stride_words;
                dst_args[dst_at] = vcount;
                dst_args[dst_at + 1u] = icount;
                dst_args[dst_at + 2u] = svert;
                dst_args[dst_at + 3u] = src_args[src_at + 3u];
                for (uint off = 4u; off < stride_words; off += 1u) {
                    dst_args[dst_at + off] = src_args[src_at + off];
                }
            }
        }
        return;
    }
    bool split = (has_count & 4u) != 0;
    // The parts the host executes this dispatch in (`parts`, by size).
    uint parts = clamp((has_count >> 8) & 15u, 1u, SPLIT_MOST);
    if ((has_count & 1u) != 0) {
        eff_count = min(eff_count, count_buf[count_offset / 4u]);
    }
    // Threads past the records take part in the group's charge (cost 0)
    // and store nothing.
    bool active = id.x < eff_count;
    uint stride_words = stride / 4u;
    uint src_at = (args_offset / 4u) + id.x * stride_words;
    uint dst_at = id.x * stride_words;
    uint rkind = kind;
    uint cost = 0;
    uint asked = 0;
    uint2 draw_counts = uint2(0, 0);
    uint3 groups = uint3(0, 0, 0);
    if (gi == 0) {
        largest_asked = 0;
        all_asked = 0;
    }
    if (active && rkind <= 1) {
        // Draws: vertex or index count, then instances.
        uint2 want = uint2(src_args[src_at], src_args[src_at + 1u]);
        // A record of MOST_DRAW vertices or indices an instance, or more, is
        // no draw of the title's (a slot it has not filled): it runs empty
        // and charges nothing (a window checker found 90 records of 2^24
        // vertices in one list).
        if (want.x >= MOST_DRAW) {
            want = uint2(0, 0);
        }
        uint count = want.x;
        uint instances = min(want.y, (1u << 26) / max(count, 1u));
        cost = count * instances;
        draw_counts = uint2(count, instances);
    } else if (active && rkind == 2) {
        uint3 given = uint3(src_args[src_at], src_args[src_at + 1u], src_args[src_at + 2u]);
        uint3 g = min(given, uint3(65535u, 65535u, 65535u));
        // In parts: one dimension, and not the garbage of an argument
        // nothing wrote.
        if (split && g.y <= 1u && g.z <= 1u && given.x <= parts * 65535u) {
            g.x = given.x;
        }
        // x * y fits 32 bits; the whole count may not.
        if (g.z != 0 && g.x * g.y > GROUPS / g.z) {
            g = uint3(0, 0, 0);
        }
        cost = g.x * g.y * g.z * 64u;
        groups = g;
    } else if (active) {
        // Mesh dispatches: the console's are one-dimensional.
        uint3 g = uint3(src_args[src_at], src_args[src_at + 1u], src_args[src_at + 2u]);
        // A record over the most a dispatch runs is a slot the title has
        // not filled (all ones): empty, and not counted as asked either.
        // As 65,535 groups, its meshlets would read through the garbage
        // beside it, past every buffer.
        if (g.x > 65535u) {
            g = uint3(0, 0, 0);
        }
        asked = g.x;
        g = uint3(g.x, min(g.y, 1u), min(g.z, 1u));
        cost = g.x * g.y * g.z * 128u;
        groups = g;
    }
    costs[gi] = cost;
    GroupMemoryBarrierWithGroupSync();
    if (active && rkind > 2) {
        // Diagnostics, in the budget buffer's next words (below): the
        // largest group count a mesh record asked for, and the groups
        // asked in all.
        uint was;
        InterlockedMax(largest_asked, asked, was);
        InterlockedAdd(all_asked, min(asked, 1u << 24), was);
    }
    // The group's own records: none for a group past a count buffer's
    // count (an execution may ask for thousands and count a few), which
    // touches the budget not at all, as its threads did not before.
    uint first = id.x - gi;
    uint n = eff_count > first ? min(64u, eff_count - first) : 0u;
    if (gi == 0 && n > 0) {
        // What the records charge, from `before` on, in lane order: a
        // record that does not fit whole runs empty and takes the rest.
        // Only the group's own records are walked.
        uint before;
        InterlockedOr(budget[0], 0, before);
        while (before < BUDGET) {
            uint next = before;
            for (uint j = 0; j < n; j++) {
                uint c = costs[j];
                if (c > 0 && next < BUDGET) {
                    next = (BUDGET - next <= c) ? BUDGET : (next + c);
                }
            }
            if (next == before) break;
            uint prev;
            InterlockedCompareExchange(budget[0], before, next, prev);
            if (prev == before) break;
            before = prev;
        }
        uint at = before;
        for (uint k = 0; k < n; k++) {
            uint c = costs[k];
            uint fit = 1;
            if (c > 0) {
                fit = (at < BUDGET && BUDGET - at >= c) ? 1u : 0u;
                at = (at >= BUDGET || BUDGET - at <= c) ? BUDGET : (at + c);
            }
            fits[k] = fit;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0 && n > 0) {
        uint was;
        InterlockedMax(budget[1], largest_asked, was);
        InterlockedAdd(budget[2], all_asked, was);
    }
    if (!active) {
        return;
    }
    bool over = fits[gi] == 0;
#ifdef CAIPI_INDIRECT_DIAG
    {
        // Diagnostics, budget words 5 and 6: the records whose counts
        // leave here other than the title wrote them (5), all (6).
        bool changed;
        if (rkind <= 1) {
            uint2 out2 = over ? uint2(0, 0) : draw_counts;
            changed = out2.x != src_args[src_at] || out2.y != src_args[src_at + 1u];
        } else {
            uint3 out3 = over ? uint3(0, 0, 0) : groups;
            changed = out3.x != src_args[src_at] || out3.y != src_args[src_at + 1u] || out3.z != src_args[src_at + 2u];
        }
        uint noted;
        InterlockedAdd(budget[6], 1u, noted);
        if (changed) {
            InterlockedAdd(budget[5], 1u, noted);
        }
    }
#endif
    if (rkind <= 1) {
        if (over) {
            draw_counts = uint2(0, 0);
        }
        dst_args[dst_at] = draw_counts.x;
        dst_args[dst_at + 1u] = draw_counts.y;
        for (uint off = 2u; off < stride_words; off += 1u) {
            dst_args[dst_at + off] = src_args[src_at + off];
        }
    } else {
        if (over) {
            groups = uint3(0, 0, 0);
        }
        if (split) {
            for (uint part = 0; part < parts; part++) {
                uint before = part * 65535u;
                uint x = groups.x > before ? min(groups.x - before, 65535u) : 0u;
                dst_args[dst_at + part * 3u] = x;
                dst_args[dst_at + part * 3u + 1u] = groups.y;
                dst_args[dst_at + part * 3u + 2u] = groups.z;
            }
            return;
        }
        dst_args[dst_at] = groups.x;
        dst_args[dst_at + 1u] = groups.y;
        dst_args[dst_at + 2u] = groups.z;
        for (uint off = 3u; off < stride_words; off += 1u) {
            dst_args[dst_at + off] = src_args[src_at + off];
        }
    }
}
"#;

/// Lockless 1-thread compute shader for [`bound_split`] (`records == 1`,
/// single indirect dispatch split into `parts` parts of at most 65,535 groups,
/// [`parts`]).
/// Eliminates 64-thread groupshared syncs and global `budget` atomic CAS loops.
const SPLIT_SOURCE: &str = r#"
cbuffer Params : register(b0) {
    uint args_offset;
    // The parts the host executes the dispatch in (`parts`).
    uint parts_asked;
};
StructuredBuffer<uint> src_args : register(t0);
RWStructuredBuffer<uint> dst_args : register(u0);
static const uint GROUPS = 1u << 20;
static const uint SPLIT_MOST = 8u;
[numthreads(1, 1, 1)]
void main() {
    uint parts = clamp(parts_asked, 1u, SPLIT_MOST);
    uint at = args_offset / 4u;
    uint3 given = uint3(src_args[at], src_args[at + 1u], src_args[at + 2u]);
    uint3 g = min(given, uint3(65535u, 65535u, 65535u));
    if (g.y <= 1u && g.z <= 1u && given.x <= parts * 65535u) {
        g.x = given.x;
    }
    if (g.z != 0u && g.x * g.y > GROUPS / g.z) {
        g = uint3(0u, 0u, 0u);
    }
    [loop]
    for (uint part = 0u; part < parts; part++) {
        uint before = part * 65535u;
        uint x = g.x > before ? min(g.x - before, 65535u) : 0u;
        dst_args[part * 3u] = x;
        dst_args[part * 3u + 1u] = g.y;
        dst_args[part * 3u + 2u] = g.z;
    }
}
"#;

struct Clamp {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Clamp {}
// SAFETY: as above.
unsafe impl Sync for Clamp {}

fn clamp() -> Option<&'static Clamp> {
    static CLAMP: std::sync::OnceLock<Option<Clamp>> = std::sync::OnceLock::new();
    CLAMP
        .get_or_init(|| match make() {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(error = %e, "no argument clamp: indirect execution dropped");
                None
            }
        })
        .as_ref()
}

fn split_clamp() -> Option<&'static Clamp> {
    static SPLIT_CLAMP: std::sync::OnceLock<Option<Clamp>> = std::sync::OnceLock::new();
    SPLIT_CLAMP
        .get_or_init(|| {
            let device = &host()?.device;
            match make_split_for(device) {
                Ok(c) => Some(c),
                Err(e) => {
                    tracing::warn!(error = %e, "no lockless split clamp: falling back to general clamp");
                    None
                }
            }
        })
        .as_ref()
}

fn make_split_for(device: &ID3D12Device) -> windows::core::Result<Clamp> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: static source & names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            SPLIT_SOURCE.as_ptr().cast(),
            SPLIT_SOURCE.len(),
            s!("clamp_split"),
            None,
            None,
            s!("main"),
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            let text = unsafe {
                std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                )
            };
            tracing::warn!("split clamp: shader did not compile: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    let root = crate::host::root_signature_from_params(
        device,
        &[
            crate::host::root_param_constants(0, 2),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
        ],
    )?;
    // SAFETY: the blob's own bytes.
    unsafe {
        let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        let pso = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
            ..Default::default()
        })?;
        Ok(Clamp { root, pso })
    }
}

/// The clamp's pipeline: one of our own that any run can make, for what
/// the host says of itself in a pipeline's cached blob
/// (`crate::pipeline::blobs`).
pub(crate) fn own_pipeline() -> Option<&'static ID3D12PipelineState> {
    clamp().map(|c| &c.pso)
}

fn make() -> windows::core::Result<Clamp> {
    let device = &host().ok_or_else(windows::core::Error::empty)?.device;
    make_for(device)
}

fn make_for(device: &ID3D12Device) -> windows::core::Result<Clamp> {
    make_from(device, SOURCE)
}

/// The clamp compiled from `source`.
fn make_from(device: &ID3D12Device, source: &str) -> windows::core::Result<Clamp> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    #[cfg(feature = "diagnostics")]
    let defines = [
        windows::Win32::Graphics::Direct3D::D3D_SHADER_MACRO {
            Name: s!("CAIPI_INDIRECT_DIAG"),
            Definition: s!("1"),
        },
        windows::Win32::Graphics::Direct3D::D3D_SHADER_MACRO {
            Name: windows::core::PCSTR::null(),
            Definition: windows::core::PCSTR::null(),
        },
    ];
    #[cfg(feature = "diagnostics")]
    let defines_ptr = Some(defines.as_ptr());
    #[cfg(not(feature = "diagnostics"))]
    let defines_ptr = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            s!("clamp"),
            defines_ptr,
            None,
            s!("main"),
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe {
                std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                )
            };
            tracing::warn!("argument clamp: its shader did not compile: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    let root = root_signature(device)?;
    // SAFETY: the blob's own bytes.
    unsafe {
        let bytes =
            std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        let pso = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
            ..Default::default()
        })?;
        Ok(Clamp { root, pso })
    }
}

/// Constants b0 (six words), SRVs t0..t1, and UAVs u0..u1.
fn root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    crate::host::root_signature_from_params(
        device,
        &[
            crate::host::root_param_constants(0, 6),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
        ],
    )
}

/// Minimum record byte stride for a supported PC indirect argument `kind`.
fn min_stride(kind: u32) -> Option<u32> {
    match kind {
        0 => Some(16),
        1 => Some(20),
        2 | 10 => Some(12),
        _ => None,
    }
}

/// Validates record alignment and returns the scratch byte size `stride * records`.
fn validate_layout(
    (kind, stride, records): (u32, u32, u32),
    src_offset: u64,
    count_offset: Option<u64>,
) -> Option<u64> {
    let min = min_stride(kind)?;
    if stride < min || !stride.is_multiple_of(4) || !src_offset.is_multiple_of(4) {
        return None;
    }
    if count_offset.is_some_and(|off| !off.is_multiple_of(4)) {
        return None;
    }
    let bytes = u64::from(stride).checked_mul(u64::from(records))?;
    (bytes <= u64::from(u32::MAX)).then_some(bytes)
}

/// The parts [`bound_split`] makes of a dispatch, the most groups of each,
/// and the bytes between them. [`SPLIT`] is the least (and the only count
/// with `CAIPI_GATHER_PARTS=0`), [`SPLIT_MOST`] the most ([`parts`]).
pub(crate) const SPLIT: u32 = 2;
pub(crate) const SPLIT_MOST: u32 = 8;
pub(crate) const PART: u32 = 65_535;
pub(crate) const PART_BYTES: u64 = 12;

/// `CAIPI_GATHER_PARTS` (on; `=0` off: always [`SPLIT`]): a dispatch in parts
/// goes in as many parts as the render size needs ([`parts`]). With two, the
/// title's final gather of indirect light (8 groups for each 16x16 tile of
/// its render size) ran its first 65,535 groups only past 131,070 of them
/// (a render past ~2560x1600: 4K DLSS UQ, 3440x1440 and 4K DLAA, 5K), and
/// the tiles past those kept the light of earlier frames. Split in parts by
/// the size: each part is an execution of its own, even an empty
/// one (eight against two at 1440p cost an AMD card 2% of its frame rate).
fn gather_parts() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::env_bool(&ON, "CAIPI_GATHER_PARTS", "indirect dispatches in parts: as many as the render size needs")
}

/// The 16x16 tiles of a render of `size`, at most [`TILES_MOST`].
fn tiles_of([width, height]: [u32; 2]) -> u32 {
    (u64::from(width.div_ceil(16)) * u64::from(height.div_ceil(16))).min(u64::from(TILES_MOST)) as u32
}

/// Tiles as [`UPSCALED`] keeps them (a 65,536-pixel square).
const TILES_MOST: u32 = (1 << 24) - 1;

/// The groups a program of [`OVER`] asks for each 16x16 tile of the render:
/// 4 for the four the writer's arithmetic bounds at 129,600 groups at 2160p
/// (as many parts as before up to 4K: no empty part for them there), else 8,
/// the final gather's (those that pass [`PART`] by content included: as many
/// parts as the gather's, never fewer than before).
fn groups_per_tile(hash: &str) -> u32 {
    const FOUR: [&str; 4] = [
        "1f1fbd86759b3da2", // ProjDecalReduceClassification_Scalarized
        "34992f2b65a789a5", // TemporalResolve1_Alpha
        "71883e40620a567a", // TemporalResolve2_Opaque_FrameStatistics
        "cad2edef5ecea3ba", // Transmission
    ];
    if FOUR.contains(&hash) { 4 } else { 8 }
}

/// The parts a dispatch of `per_tile` groups a tile needs over `tiles`
/// tiles, [`PART`] a part: at least [`SPLIT`] (as before), at most
/// [`SPLIT_MOST`] (the final gather at 5120x2880).
fn parts_for_tiles(tiles: u32, per_tile: u32) -> u32 {
    let groups = u64::from(tiles) * u64::from(per_tile);
    u32::try_from(groups.div_ceil(u64::from(PART))).map_or(SPLIT_MOST, |n| n.clamp(SPLIT, SPLIT_MOST))
}

/// The upscaler's last dispatch: the frame it was in (frames presented,
/// `crate::queue::presented`) above 24 bits, the tiles of its render
/// ([`tiles_of`]) in them; 0 while none, or since its context went
/// ([`upscaled`]).
static UPSCALED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// The tiles of the presented picture ([`presented`]); 0 before the first
/// present.
static PRESENTED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Presents within which an upscaler dispatch still says the render size
/// (two frames at 2x frame generation).
const UPSCALED_FRESH: u64 = 4;

/// The title's upscaler dispatched a render of `size` at most (the larger of
/// its context's largest and the dispatch's), or (`None`) its context is
/// gone (`crate::dlss`). Once a frame.
pub(crate) fn upscaled(size: Option<[u32; 2]>) {
    use std::sync::atomic::Ordering::Relaxed;
    let packed = size.map_or(0, |size| (crate::queue::presented() << 24) | u64::from(tiles_of(size)));
    UPSCALED.store(packed, Relaxed);
}

/// A picture of `size` was presented (`crate::host`): the render size where
/// no upscaler runs. Once a present.
pub(crate) fn presented(size: [u32; 2]) {
    let tiles = tiles_of(size);
    if PRESENTED.load(std::sync::atomic::Ordering::Relaxed) != tiles {
        PRESENTED.store(tiles, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The parts [`bound_split`] makes of a dispatch of program `hash` now
/// ([`gather_parts`]): by its groups a tile ([`groups_per_tile`]) over the
/// upscaler's render where it dispatched within [`UPSCALED_FRESH`]
/// presents, else over the presented picture, else (nothing presented yet)
/// [`SPLIT_MOST`]. Two atomic loads, for the dispatches in parts only.
pub(crate) fn parts(hash: &str) -> u32 {
    use std::sync::atomic::Ordering::Relaxed;
    if !gather_parts() {
        return SPLIT;
    }
    match tiles_now(UPSCALED.load(Relaxed), PRESENTED.load(Relaxed), crate::queue::presented()) {
        Some(tiles) => parts_for_tiles(tiles, groups_per_tile(hash)),
        None => SPLIT_MOST,
    }
}

/// The render's tiles from what [`parts`] reads: [`UPSCALED`], [`PRESENTED`]
/// and the frame; none known yet.
fn tiles_now(upscaled: u64, presented: u32, frame: u64) -> Option<u32> {
    if upscaled != 0 && frame.saturating_sub(upscaled >> 24) <= UPSCALED_FRESH {
        Some((upscaled & u64::from(TILES_MOST)) as u32)
    } else {
        (presented != 0).then_some(presented)
    }
}

/// `CAIPI_INDIRECT_ADAPTIVE_SPLIT=1` (opt-in): run only as many of the split
/// parts as the live render grid needs for the tile lists whose layout is
/// known (`draw.rs` `State::split_groups`), skipping the clamp pass altogether
/// when 1 part suffices.
pub(crate) fn adaptive_split_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("CAIPI_INDIRECT_ADAPTIVE_SPLIT")
            .is_ok_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"));
        if on {
            tracing::info!("perf: adaptive indirect dispatch split active (CAIPI_INDIRECT_ADAPTIVE_SPLIT)");
        }
        on
    })
}

/// Only one-dimensional lists with a known entry layout. A texture by
/// itself says nothing about how many times the writer can append a tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TileList {
    Gather,
    DecalReduce,
    DecalResolve,
}

// Two equal lists, each one word per 16x16 tile. List 1 starts at
// tilesW * tilesH (940c2635dc1312f4). Both index within their list by
// group >> 3, or >> 2 for checkerboarding.
pub(crate) fn gather_groups((w, h): (u32, u32), mask: (u32, u32), list_bytes: u64) -> Option<u64> {
    let grid = (w.div_ceil(16), h.div_ceil(16));
    let tiles = u64::from(grid.0) * u64::from(grid.1);
    (tiles != 0 && mask == grid && list_bytes == tiles * 2 * 4).then_some(tiles * 8)
}

// One word and one four-word mask per 8x8 group. The two variants
// walk the same allocation from opposite ends. Allow 16x16 padding.
pub(crate) fn decal_groups((w, h): (u32, u32), list_bytes: u64, mask_bytes: u64) -> Option<u64> {
    let dense = u64::from(w.div_ceil(8)) * u64::from(h.div_ceil(8));
    let padded = u64::from(w.div_ceil(16)) * u64::from(h.div_ceil(16)) * 4;
    [dense, padded]
        .into_iter()
        .find(|&n| n != 0 && list_bytes == n * 4 && mask_bytes == n * 16)
}

fn parts_for_groups(groups: u64) -> u32 {
    let parts = groups.div_ceil(u64::from(PART));
    if parts == 0 {
        SPLIT_MOST
    } else {
        parts.min(u64::from(SPLIT_MOST)) as u32
    }
}

/// Exact number of split parts (`1..=SPLIT_MOST`) required by the bound tile
/// list when `CAIPI_INDIRECT_ADAPTIVE_SPLIT=1`, or `None` to fall back to the
/// static render-size estimate (`parts(hash)`).
pub(crate) fn active_parts(
    enabled: bool,
    hash: &str,
    threads: Option<[u32; 3]>,
    inspect: impl FnOnce(TileList) -> Option<u64>,
) -> Option<u32> {
    if !enabled {
        return None;
    }
    let layout = match (hash, threads) {
        ("2dc364df5d3278b8" | "940c2635dc1312f4", Some([8, 4, 1])) => TileList::Gather,
        ("1f1fbd86759b3da2" | "b96880482a17f632", Some([64, 1, 1])) => TileList::DecalReduce,
        ("c4183d3cbee28e8e" | "e4a9f58e3acfcf7b", Some([64, 1, 1])) => TileList::DecalResolve,
        // Shadow counts depend on content; reflection/transmission views do
        // not establish the writer's grid. Leave them on the static estimate.
        _ => return None,
    };
    inspect(layout).map(parts_for_groups)
}

/// Records, in `list`, the non-destructive clamp of the record at `src` of
/// one dispatch that a program with a group base runs
/// (`caipi_shader::emit::USER_GROUP_BASE`), one of [`OVER`], into a
/// device-local scratch buffer ([`record_clamp_at`]): [`parts`] (or
/// `parts_override` when [`active_parts`] narrowed it)
/// records follow each
/// other in the scratch buffer, of which the first has the first [`PART`]
/// groups in x and the next the ones after (empty if there are none). The
/// console runs 115,200 groups in one dispatch (the title's final
/// gather of indirect light: 8 for each 16x16 tile of 2560x1440); clamped
/// to what the host runs, the tiles at the bottom of the screen kept what
/// they showed before. The scratch buffer, where in it the records are,
/// and how many there are (the executions the caller records): as many as
/// program `hash` needs at the render size ([`parts`]).
pub(crate) fn bound_split(
    list: &HostList,
    src: (&ID3D12Resource, u64),
    hash: &str,
    parts_override: Option<u32>,
) -> Option<(ID3D12Resource, u64, u32)> {
    let _site = crate::audit::Scope::new(crate::audit::Site::Clamp);
    let spec = (2, 12, 1);
    let record_bytes = validate_layout(spec, src.1, None)?;
    let parts = parts_override.map_or_else(|| parts(hash), |n| n.clamp(1, SPLIT_MOST));
    let bytes = u64::from(parts) * PART_BYTES;
    let (dst, at) = list.indirect_slot(bytes)?;
    if let Some(sc) = split_clamp() {
        // SAFETY: live D3D12 buffer resources.
        let (src_base, dst_gpu) = unsafe { (src.0.GetGPUVirtualAddress(), dst.GetGPUVirtualAddress() + at) };
        if src_base.is_multiple_of(4) && dst_gpu.is_multiple_of(4) {
            let (src_gpu, args_offset) = match src.1.checked_add(record_bytes).filter(|&end| end <= u64::from(u32::MAX)) {
                Some(_) => (src_base, src.1 as u32),
                None => (src_base.checked_add(src.1)?, 0u32),
            };
            if crate::perf_flags::narrow_indirect_barrier() {
                crate::barriers::wait(list, crate::barriers::Wait::ClampBefore);
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::IndirectBounded, 1);
            let constants = [args_offset, parts];
            // SAFETY: open list; lockless 1-thread split pipeline; live src/dst buffers.
            unsafe {
                list.list.SetComputeRootSignature(&sc.root);
                list.list.SetPipelineState(&sc.pso);
                list.list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
                list.list.SetComputeRootShaderResourceView(1, src_gpu);
                list.list.SetComputeRootUnorderedAccessView(2, dst_gpu);
                list.list.Dispatch(1, 1, 1);
            }
            crate::barriers::wait(list, crate::barriers::Wait::ClampAfter);
            return Some((dst, at, parts));
        }
    }
    let (c, budget) = (clamp()?, list.budget()?);
    clamp_into_at(list, c, (&dst, at), budget, src, None, spec, in_parts(parts)).then_some((dst, at, parts))
}

/// Bits of the clamp's `has_count`.
const IN_PARTS: u32 = 4;
/// Where in `has_count` the clamp reads the parts of a dispatch in parts.
const PARTS_SHIFT: u32 = 8;

/// The clamp's `has_count` bits for one dispatch in `parts` parts.
fn in_parts(parts: u32) -> u32 {
    IN_PARTS | (parts.clamp(1, SPLIT_MOST) << PARTS_SHIFT)
}
/// The check of a record executed as made ([`record_check`]).
#[cfg(feature = "diagnostics")]
const CHECK: u32 = 8;
/// Zero-GS `TOPO(19)` indirect `DRAW` expansion (`3 -> 6` vertices per rect).
const RECT_EXPAND_DRAW: u32 = 16;
/// Zero-GS `TOPO(19)` indirect `DRAW_INDEXED` -> packed 16-byte `DRAW` expansion.
const RECT_EXPAND_INDEXED: u32 = 32;

/// Scales a console `TOPO(19)` (`RECTANGLES`) vertex/index count or start offset
/// (3 vertices per rectangle) to a host `TRIANGLELIST` count (6 vertices per
/// rectangle, 2 triangles).
pub(crate) fn expand_rect_vertices(count: u32) -> u32 {
    (count / 3).saturating_mul(6)
}

/// Records, in `list`, a fast zero-GS compute pass that expands `TOPO(19)`
/// indirect `DRAW` (`kind == 0`) or `DRAW_INDEXED` (`kind == 1`) argument
/// records (`3 -> 6` vertices per rectangle) into device-local scratch memory
/// followed by [`crate::barriers::Wait::ClampAfter`]. Returns the scratch
/// buffer, byte offset, and resulting `DRAW` record stride, and whether a
/// pass was recorded.
///
/// The title's tiled lighting draws its rectangles one record a call, some
/// two hundred calls a frame with little but state between them. One pass
/// and one wait for each stops the card between every two draws, so for a
/// single record of a buffer whose bytes are the GPU's own (`ahead`) the
/// records around it are expanded with it ([`RectWindow`]), and the next
/// draws take theirs from there. A record is read early only within a
/// stretch without barriers: what writes it on the GPU needs one before a
/// draw may fetch it, and every barrier drops the window ([`rects_stale`]).
/// Bytes around it that are no records are expanded to nothing anyone reads.
pub(crate) fn expand_rect_draw(
    list: &HostList,
    src: (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    kind: u32,
    stride: u32,
    records: u32,
    ahead: Option<u64>,
) -> Option<(ID3D12Resource, u64, u32, bool)> {
    let (how, dst_stride) = match kind {
        0 => (RECT_EXPAND_DRAW, stride),
        1 => (RECT_EXPAND_INDEXED, 16),
        _ => return None,
    };
    let spec = (kind, stride, records);
    if records == 0 {
        validate_layout(spec, src.1, count.map(|(_, off)| off))?;
        return Some((src.0.clone(), src.1, dst_stride, false));
    }
    let ahead = ahead.filter(|_| records == 1 && count.is_none() && rect_window());
    let key = (src.0.as_raw() as usize, kind, stride);
    if ahead.is_some()
        && let Some(Some((dst, at))) = list.rects(|w| w.find(key, src.1).map(|at| (w.dst.clone(), at)))
    {
        rect_count(RectSeen::Taken);
        return Some((dst, at, dst_stride, false));
    }
    let (c, budget) = (clamp()?, list.budget()?);
    if let Some(width) = ahead
        && let Some((first, n)) = window_of(src.1, stride, width)
    {
        let (dst, at) = list.indirect_slot(u64::from(dst_stride) * u64::from(n))?;
        if clamp_into_at(list, c, (&dst, at), budget, (src.0, first), None, (kind, stride, n), how) {
            rect_count(RectSeen::Window);
            let window = RectWindow { key, first, records: n, dst, at, dst_stride };
            let mine = window.find(key, src.1)?;
            let dst = window.dst.clone();
            list.keep_rects(window);
            return Some((dst, mine, dst_stride, true));
        }
    }
    rect_count(RectSeen::Alone);
    let dst_bytes = u64::from(dst_stride).checked_mul(u64::from(records))?;
    let (dst, at) = list.indirect_slot(dst_bytes)?;
    clamp_into_at(list, c, (&dst, at), budget, src, count, spec, how).then_some((dst, at, dst_stride, true))
}

/// The records of a window, at most, and how many of them lie before the
/// one it is made for.
const WINDOW: u32 = 256;
const WINDOW_BEFORE: u64 = 128;

/// Rectangle records expanded ahead of their draws ([`expand_rect_draw`]),
/// good until the list's next barrier.
pub(crate) struct RectWindow {
    /// The records' buffer (held by the list while it records), their kind
    /// and their stride.
    key: (usize, u32, u32),
    /// Where the first is in it, and how many there are.
    first: u64,
    records: u32,
    /// Where they were expanded to.
    dst: ID3D12Resource,
    at: u64,
    dst_stride: u32,
}

impl RectWindow {
    /// Where the record at `offset` of the buffer `key` was expanded to.
    fn find(&self, key: (usize, u32, u32), offset: u64) -> Option<u64> {
        if key != self.key {
            return None;
        }
        window_index(self.first, self.records, key.2, offset).map(|i| self.at + i * u64::from(self.dst_stride))
    }
}

/// Which of `records` records of `stride` bytes from `first` on is at `offset`.
fn window_index(first: u64, records: u32, stride: u32, offset: u64) -> Option<u64> {
    let from = offset.checked_sub(first)?;
    let i = from / u64::from(stride);
    (from.is_multiple_of(u64::from(stride)) && i < u64::from(records)).then_some(i)
}

/// The window for a record at `offset` in a buffer of `width` bytes: its
/// first record's offset and its records, all inside the buffer.
fn window_of(offset: u64, stride: u32, width: u64) -> Option<(u64, u32)> {
    let step = u64::from(stride);
    if step == 0 || offset.checked_add(step)? > width {
        return None;
    }
    let first = offset - (offset / step).min(WINDOW_BEFORE) * step;
    let n = ((width - first) / step).min(u64::from(WINDOW)) as u32;
    Some((first, n))
}

/// `CAIPI_RECT_WINDOW` (on; `=0` off: one pass a draw). Read at record time
/// only: no pipeline or translation follows from it.
fn rect_window() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::env_bool(&ON, "CAIPI_RECT_WINDOW", "indirect rectangles expanded many at a time")
}

/// A barrier is recorded on `list`: records expanded before it are not
/// taken after it.
pub(crate) fn rects_stale(list: &HostList) {
    if list.drop_rects() {
        rect_count(RectSeen::Dropped);
    }
}

/// What became of the indirect rectangles.
#[derive(Clone, Copy)]
enum RectSeen {
    /// Taken from a window made for an earlier draw.
    Taken,
    /// A window was made.
    Window,
    /// Expanded alone.
    Alone,
    /// A window was dropped at a barrier.
    Dropped,
}

/// Counts `what`, and says the counts now and then.
fn rect_count(what: RectSeen) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static SEEN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    static DRAWS: AtomicU64 = AtomicU64::new(0);
    SEEN[what as usize].fetch_add(1, Relaxed);
    if matches!(what, RectSeen::Dropped) {
        return;
    }
    let n = DRAWS.fetch_add(1, Relaxed) + 1;
    if n == 1_000 || n.is_multiple_of(50_000) {
        let [taken, windows, alone, dropped] = SEEN.each_ref().map(|c| c.load(Relaxed));
        tracing::info!(
            taken,
            windows,
            alone,
            dropped,
            "indirect rectangles so far: draws whose record an earlier draw's pass had expanded, passes that expanded \
             the records around one, records expanded alone, and windows dropped at a barrier (CAIPI_RECT_WINDOW)"
        );
    }
}

/// Why an indirect dispatch of a program with a group base is executed as
/// the title made it, not in parts ([`bounded`]): what keeps its record at
/// or below [`PART`] groups in x at every render size the layer gives (at
/// most 3840x2160: 240 x 136 tiles of 16 pixels), or that nothing read
/// says it can pass them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Bound {
    /// The CPU writes the count and caps it: the batch cull's blocks
    /// (at most 17 and 1,024).
    Cpu = 0,
    /// The writer adds a fixed amount once per group of a dispatch of its
    /// own (the classified gathers, at most 9,180 at 2160p; the
    /// reconstruction, 1,170 at 1080p; the water simulation, 1,024).
    Writer = 1,
    /// The writer adds once per 16x16 tile of the screen (at most 32,640).
    Screen = 2,
    /// No bound is read for it, and nothing read says its record can pass
    /// the limit (it is not one of [`OVER`]); a diagnostics build checks
    /// every such record ([`record_check`]).
    Unread = 3,
}

/// The programs whose indirect dispatches are executed in parts
/// ([`bound_split`]): by their writer's arithmetic the record can pass
/// [`PART`] groups in x at a render size the layer gives.
/// By hash, in order.
const OVER: &[&str] = &[
    "0ea6fac38d096770", // DenoiseShadowMaskLDSPacked: by content
    "0f303afc7d91c03a", // CS_TrailMapBlitBlurCombineFade_indirect: 65,536 at 1440p, by content
    "1f1fbd86759b3da2", // ProjDecalReduceClassification_Scalarized: 129,600 at 2160p
    "2dc364df5d3278b8", // FinalGather_0_1_1_0: 115,200 at 1440p
    "34992f2b65a789a5", // TemporalResolve1_Alpha: 129,600 at 2160p
    "559d9f0184e15fe3", // TraceShadowRays_Checkerboard: by content
    "71883e40620a567a", // TemporalResolve2_Opaque_FrameStatistics: 129,600 at 2160p
    "940c2635dc1312f4", // FinalGather_1_1_1_0: 115,200 at 1440p
    "b96880482a17f632", // ProjDecalReduceClassification_Vectorized
    "c214b314ab910fcc", // CS_TrailMapDepthBlurMasked_Indirect: 65,536 at 1440p, by content
    "c4183d3cbee28e8e", // ProjDecalResolve_Vectorized
    "cad2edef5ecea3ba", // Transmission: 129,600 at 2160p
    "e4a9f58e3acfcf7b", // ProjDecalResolve_Scalarized
];

/// The programs whose record's bound is read ([`Bound`]), by hash, in
/// order.
const BOUNDED: &[(&str, Bound)] = &[
    ("0184869d6e47e5fa", Bound::Writer), // Gather_Classified_8
    ("037ba4fa5aecbf89", Bound::Writer), // Gather_Classified_15
    ("06796b9a23b4a7b1", Bound::Writer), // GatherRaymarchedLocalLightsClassified13
    ("0a4eca09cad151c0", Bound::Writer), // Gather_Classified_31
    ("0d6e8ac93ccea91b", Bound::Writer), // GatherRaymarchedLocalLightsClassified6
    ("13f18b271bfdaca6", Bound::Writer), // GatherRaymarchedLocalLightsClassified28
    ("1ac5f63486c4698b", Bound::Writer), // GatherRaymarchedLocalLightsClassified30
    ("20ab5ea44cad8dca", Bound::Writer), // GatherRaymarchedLocalLightsClassified3
    ("26cf79a814c4a7c8", Bound::Writer), // Gather_Classified_25
    ("2854b7f2e22168ed", Bound::Screen), // NearPlaneTileClassificationSingleRender_UseEarlyOut
    ("2862e80ae0bfbd1f", Bound::Writer), // Gather_Classified_5
    ("2d1a812e23c2b70f", Bound::Writer), // GatherRaymarchedLocalLightsClassified11
    ("2dc1a06791036e46", Bound::Writer), // GatherRaymarchedLocalLightsClassified8
    ("374e035a642e7955", Bound::Screen), // NearPlaneTileClassificationSingleRender_BoundsCheck_UseEarlyOut
    ("38c735dff962d023", Bound::Writer), // Sweep
    ("3b471c122be79b3e", Bound::Cpu), // BatchCullMeshlets
    ("481d8caa494c661c", Bound::Writer), // Gather_Classified_22
    ("4a88a9732b2f30c4", Bound::Writer), // GatherRaymarchedLocalLightsClassified10
    ("4c97c2ac777ebc3c", Bound::Writer), // GatherRaymarchedLocalLightsClassified5
    ("4c9cd93d98b9347f", Bound::Writer), // GatherRaymarchedLocalLightsClassified15
    ("4fed4bf6248dbea2", Bound::Writer), // GatherRaymarchedLocalLightsClassified29
    ("542917a7b1af4dcd", Bound::Writer), // GatherRaymarchedLocalLightsClassified21
    ("5b919f378a79b1a1", Bound::Writer), // GatherRaymarchedLocalLightsClassified19
    ("5d31643ffcd84085", Bound::Writer), // Gather_Classified_27
    ("5d6ccbb896943e8f", Bound::Screen), // NearPlaneTileClassificationSingleRender
    ("5e197ce95da2d6ad", Bound::Writer), // GatherRaymarchedLocalLightsClassified22
    ("63381c3250b287fa", Bound::Screen), // SpatialFilter_Std
    ("6697dff15287e544", Bound::Writer), // GatherRaymarchedLocalLightsClassified16
    ("6f47c21364591991", Bound::Screen), // NearPlaneTileClassificationSingleRender_BoundsCheck
    ("7398df71d31fc190", Bound::Writer), // GatherRaymarchedLocalLightsClassified4
    ("756fa3f4e4b4e935", Bound::Writer), // Gather_Classified_29
    ("764ca63daec9c616", Bound::Cpu), // BatchCullMeshlets_ParaboloidShadows
    ("776d835da5ffa646", Bound::Writer), // Gather_Classified_18
    ("782e8e19cfa21ce1", Bound::Writer), // GatherRaymarchedLocalLightsClassified12
    ("7a071f906f98311b", Bound::Writer), // GatherRaymarchedLocalLightsClassified20
    ("7c1419b5888b6d38", Bound::Writer), // Gather_Classified_4
    ("7cd148448c6f5f5e", Bound::Screen), // ClearTileSingleRender
    ("84eafa50504bc9ef", Bound::Writer), // Gather_Classified_16
    ("85f8e9aba7fde2a6", Bound::Writer), // Gather_Classified_20
    ("87df99711607dd60", Bound::Writer), // Gather_Classified_19
    ("8a7b68076089f7a8", Bound::Writer), // Gather_Classified_17
    ("8bbcbda6008eaa37", Bound::Writer), // Gather_Classified_2
    ("8d0899ce5fcf72a7", Bound::Writer), // GatherRaymarchedLocalLightsClassified9
    ("90f66a7ce8cd6085", Bound::Writer), // Gather_Classified_7
    ("9146291b38ea9ce1", Bound::Cpu), // BatchCullInitArgs
    ("915ed81ea580a276", Bound::Writer), // Gather_Classified_3
    ("919bafe017d59512", Bound::Writer), // Gather_Classified_11
    ("95233550c259a69e", Bound::Writer), // GatherRaymarchedLocalLightsClassified31
    ("962a7cfc5520cf4f", Bound::Writer), // GatherRaymarchedLocalLightsClassified7
    ("982f3cccd5c04294", Bound::Writer), // ReconstructRaymarchClassifiedNoAlpha
    ("9c15f00bc28065f6", Bound::Writer), // GatherRaymarchedLocalLightsClassified0
    ("9c6637ef8c1f1d96", Bound::Writer), // Gather_Classified_13
    ("a76402b7158613cf", Bound::Writer), // Gather_Classified_23
    ("a9983f75e1e974a1", Bound::Writer), // GatherRaymarchedLocalLightsClassified14
    ("aa1b3f9d32f16240", Bound::Screen), // FillTileSingleRender
    ("ab8bd5a9904baf76", Bound::Writer), // GatherRaymarchedLocalLightsClassified2
    ("b3077d23eaff71b8", Bound::Writer), // Gather_Classified_14
    ("b461734931c923ed", Bound::Writer), // GatherRaymarchedLocalLightsClassified18
    ("b4939788e50c1ed7", Bound::Writer), // Gather_Classified_12
    ("b90ad53ea8b086b0", Bound::Writer), // GatherRaymarchedLocalLightsClassified26
    ("bba90b2f0ff2eada", Bound::Writer), // Gather_Classified_9
    ("bc6ca78d5425c179", Bound::Writer), // Gather_Classified_1
    ("c33149466b5352ed", Bound::Writer), // Gather_Classified_28
    ("c5c4a7e31b5aa399", Bound::Writer), // GatherRaymarchedLocalLightsClassified27
    ("c7feccae4e01e454", Bound::Writer), // Gather_Classified_0
    ("ce30cb330ef34306", Bound::Writer), // Gather_Classified_10
    ("d1934235b4c1a802", Bound::Writer), // GatherRaymarchedLocalLightsClassified17
    ("d6328cc01ebc6026", Bound::Screen), // FillTileSingleRender_BoundsCheck
    ("d650520811a54b13", Bound::Screen), // ClearTileSingleRender_BoundsCheck
    ("d9978c76c746d809", Bound::Writer), // ReconstructRaymarchClassifiedFull
    ("dafaedf3b3cf3c09", Bound::Writer), // GatherRaymarchedLocalLightsClassified1
    ("db18772fff8e2c62", Bound::Writer), // Gather_Classified_21
    ("dd1a1a8167ae636e", Bound::Writer), // Gather_Classified_24
    ("df3aef23e6df0b24", Bound::Writer), // Gather_Classified_6
    ("e1efefa86dc88889", Bound::Writer), // ComputeTimestep
    ("e5008781a83e9e6d", Bound::Writer), // Gather_Classified_26
    ("e510f34f4e2abadb", Bound::Writer), // GatherRaymarchedLocalLightsClassified23
    ("e71c92f2a86c8760", Bound::Writer), // GatherRaymarchedLocalLightsClassified24
    ("e8dae012dd07a9ba", Bound::Cpu), // BatchCullMeshlets_ParaboloidShadows_Prev
    ("ede59e0c382bd4d9", Bound::Writer), // Gather_Classified_30
    ("fb251bdc3c450bd3", Bound::Writer), // GatherRaymarchedLocalLightsClassified25
    ("fc5e66f8f873d3bb", Bound::Cpu), // BatchCullMeshlets_Prev
    ("ff6fdf23ce0b9048", Bound::Screen), // SpatialFilter
];

/// The scattering pair whose indirect dispatches go in parts with
/// `CAIPI_SPLIT_SCATTERING` on ([`split_scattering`]), by hash, in order: one
/// group per 8x8 pixels of a target 32 pixels wider than the render, so past
/// [`PART`] in x from a 2160p DLSS Quality render up (58,320 there, ~130,000
/// at native 4K; wet weather only). Without it a 5070 Ti hung at 4K with
/// 731a in flight.
const OVER_SCATTERING: &[&str] = &[
    "1a90e86251be0059", // CS_IndirectApplyDiffusionInScattering
    "731a39171b568298", // CS_IndirectApplyDiffusionInScattering_HeatHaze
];

/// `CAIPI_SPLIT_SCATTERING` (off unless `1`/`on`): the programs of
/// [`OVER_SCATTERING`] are executed in parts as those of [`OVER`] are. Off,
/// they run as the title made them (the record passes the host's limit past
/// a 2160p Quality render). Read at record time only: no pipeline or
/// translation follows from it.
fn split_scattering() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_SPLIT_SCATTERING");
        if on {
            tracing::info!("indirect: the scattering pair's dispatches go in parts (CAIPI_SPLIT_SCATTERING)");
        }
        on
    })
}

/// Whether an indirect dispatch of program `hash` is executed as the title
/// made it, and why: every program but those of [`OVER`] (and of
/// [`OVER_SCATTERING`] with `CAIPI_SPLIT_SCATTERING` on).
pub(crate) fn bounded(hash: &str) -> Option<Bound> {
    bounded_with(hash, split_scattering())
}

/// [`bounded`], with `CAIPI_SPLIT_SCATTERING` as `scattering`.
fn bounded_with(hash: &str, scattering: bool) -> Option<Bound> {
    if OVER.binary_search(&hash).is_ok() || (scattering && OVER_SCATTERING.binary_search(&hash).is_ok()) {
        return None;
    }
    Some(BOUNDED.binary_search_by(|(h, _)| (*h).cmp(hash)).map_or(Bound::Unread, |i| BOUNDED[i].1))
}

/// Diagnostics: in `list`, before the execution of the record at `src` of a
/// program [`bounded`] exempts, one group of the clamp's pipeline that reads
/// the record and notes in the list's budget words whether a dimension
/// passes [`PART`] (word 7) and the largest x (word 8). It writes no record
/// and charges no budget: no barrier after it. The title's barrier that
/// orders the clamp's read of a record (`crate::barriers` `Read::widen`)
/// orders it. Replaces the list's compute root signature and pipeline
/// (callers bind theirs after). False, with nothing recorded, if the
/// record or the clamp is not there.
#[cfg(feature = "diagnostics")]
pub(crate) fn record_check(list: &HostList, (src, src_offset): (&ID3D12Resource, u64), tag: u32) -> bool {
    let _site = crate::audit::Scope::new(crate::audit::Site::Clamp);
    let Some(bytes) = validate_layout((2, 12, 1), src_offset, None) else { return false };
    let (Some(c), Some(budget)) = (clamp(), list.budget()) else { return false };
    // SAFETY: a live D3D12 buffer resource.
    let base = unsafe { src.GetGPUVirtualAddress() };
    let (src_gpu, args_offset) = match src_offset.checked_add(bytes).filter(|&end| end <= u64::from(u32::MAX)) {
        Some(_) => (base, src_offset as u32),
        None => (base + src_offset, 0),
    };
    if !src_gpu.is_multiple_of(4) || !budget.is_multiple_of(4) {
        return false;
    }
    list.note_op(|| "check (ours, the group counts of a record executed as made by its count's bound)".to_owned());
    let constants = [2u32, 12, 1, args_offset, CHECK, tag];
    // SAFETY: an open list; our root signature and pipeline; the record's
    // buffer and the list's budget words, live. Nothing is written but the
    // budget's words 7 and 8, by atomics.
    unsafe {
        let l = &list.list;
        l.SetComputeRootSignature(&c.root);
        l.SetPipelineState(&c.pso);
        l.SetComputeRootUnorderedAccessView(4, budget);
        l.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
        l.SetComputeRootShaderResourceView(1, src_gpu);
        l.SetComputeRootShaderResourceView(2, src_gpu);
        // Not written in the check mode.
        l.SetComputeRootUnorderedAccessView(3, budget);
        l.Dispatch(1, 1, 1);
    }
    crate::switches::compute(&list.list7);
    true
}

/// Diagnostics, from the budget words of a list's last run (word 7: exempt
/// records that asked more than [`PART`] groups in a dimension; word 8: the
/// largest x one asked; word 9: the tag of a program one of them was of,
/// its hash's first eight digits), since the last report.
#[cfg(feature = "diagnostics")]
pub(crate) static EXEMPT_ASKED: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The clamp into `list`'s scratch buffer `dst` from `at` bytes on, a place
/// no earlier clamp of the recording wrote (`HostList::indirect_slot`):
/// the scratch stays common, nothing orders the clamp's write after earlier
/// work (the title's barrier, widened, orders the record it reads), and one
/// global barrier orders it before the fetch.
#[allow(clippy::too_many_arguments)]
fn clamp_into_at(
    list: &HostList,
    c: &Clamp,
    (dst, at): (&ID3D12Resource, u64),
    budget: u64,
    src: (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    spec: (u32, u32, u32),
    how: u32,
) -> bool {
    if crate::perf_flags::narrow_indirect_barrier() {
        crate::barriers::wait(list, crate::barriers::Wait::ClampBefore);
    }
    let recorded = record_clamp_at(c, &list.list, (dst, at), budget, src, count, spec, how);
    if recorded {
        crate::switches::compute(&list.list7);
        crate::barriers::wait(list, crate::barriers::Wait::ClampAfter);
    }
    recorded
}

/// Records the clamp, the records written from `dst_at` bytes into `dst`,
/// with no barrier and no transition ([`record_passes`]). `how`:
/// [`IN_PARTS`], one dispatch in parts ([`bound_split`]); 0, not. False,
/// with nothing recorded, if the layout or the addresses do not fit the
/// clamp.
#[allow(clippy::too_many_arguments)]
fn record_clamp_at(
    c: &Clamp,
    l: &ID3D12GraphicsCommandList,
    (dst, dst_at): (&ID3D12Resource, u64),
    budget: u64,
    (src, src_offset): (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    (kind, stride, records): (u32, u32, u32),
    how: u32,
) -> bool {
    let _site = crate::audit::Scope::new(crate::audit::Site::Clamp);
    let Some(bytes) = validate_layout(
        (kind, stride, records),
        src_offset,
        count.map(|(_, off)| off),
    ) else {
        return false;
    };
    // SAFETY: live D3D12 buffer resources.
    let (src_base, dst_gpu) = unsafe { (src.GetGPUVirtualAddress(), dst.GetGPUVirtualAddress() + dst_at) };
    if !src_base.is_multiple_of(4) || !dst_gpu.is_multiple_of(4) || !budget.is_multiple_of(4) {
        return false;
    }
    let (src_gpu, args_offset) = match src_offset
        .checked_add(bytes)
        .filter(|&end| end <= u64::from(u32::MAX))
    {
        Some(_) => (src_base, src_offset as u32),
        None => {
            let Some(rebased) = src_base.checked_add(src_offset) else {
                return false;
            };
            (rebased, 0)
        }
    };
    let (count_gpu, has_count, count_offset) = match count {
        Some((buf, off)) => {
            // SAFETY: a live D3D12 buffer resource.
            let base = unsafe { buf.GetGPUVirtualAddress() };
            if !base.is_multiple_of(4) {
                return false;
            }
            match off.checked_add(4).filter(|&end| end <= u64::from(u32::MAX)) {
                Some(_) => (base, 1u32, off as u32),
                None => {
                    let Some(rebased) = base.checked_add(off) else {
                        return false;
                    };
                    (rebased, 1u32, 0u32)
                }
            }
        }
        None => (src_gpu, 0u32, 0u32),
    };
    let constants = [kind, stride, records, args_offset, has_count | how, count_offset];
    record_passes(c, l, budget, &[(src_gpu, count_gpu, dst_gpu, constants, records)]);
    true
}

/// One pass of the clamp: the source, count (or table) and destination
/// GPU addresses, its constants, and its records.
type Pass = (u64, u64, u64, [u32; 6], u32);

/// Records `passes` into `l`, the passes alone (the caller orders them,
/// [`clamp_into_at`]).
fn record_passes(c: &Clamp, l: &ID3D12GraphicsCommandList, budget: u64, passes: &[Pass]) {
    let _site = crate::audit::Scope::new(crate::audit::Site::Clamp);
    // Diagnostics: counted.
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::IndirectBounded, 1);
    // SAFETY: an open list; our root signature and pipeline; live source,
    // count, scratch destination, and budget buffers. `src` and `count` stay
    // in `COMMON` / `GENERIC_READ` via implicit buffer promotion, and the
    // scratch destination stays `COMMON`, as the host copies do.
    unsafe {
        let mut bound = false;
        for &(src_gpu, count_gpu, dst_gpu, constants, records) in passes {
            if records == 0 {
                continue;
            }
            if !bound {
                l.SetComputeRootSignature(&c.root);
                l.SetPipelineState(&c.pso);
                l.SetComputeRootUnorderedAccessView(4, budget);
                bound = true;
            }
            l.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
            l.SetComputeRootShaderResourceView(1, src_gpu);
            l.SetComputeRootShaderResourceView(2, count_gpu);
            l.SetComputeRootUnorderedAccessView(3, dst_gpu);
            l.Dispatch(records.div_ceil(64), 1, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_rect_window_holds_its_record_inside_the_buffer() {
        for stride in [16u32, 20] {
            for width in [16u64, 20, 64, 4096, 65_536] {
                for offset in (0..width).step_by(4) {
                    let Some((first, n)) = super::window_of(offset, stride, width) else {
                        assert!(offset + u64::from(stride) > width);
                        continue;
                    };
                    assert!(first + u64::from(n) * u64::from(stride) <= width);
                    let i = super::window_index(first, n, stride, offset).unwrap();
                    assert_eq!(first + i * u64::from(stride), offset);
                    assert_eq!(super::window_index(first, n, stride, offset + 4), None);
                    assert_eq!(super::window_index(first, n, stride, first + u64::from(n) * u64::from(stride)), None);
                }
            }
        }
    }

    use super::*;

    #[test]
    fn over_and_bounded_are_sorted_hashes_and_disjoint() {
        // [`bounded`] finds them by binary search: in order, each once.
        assert!(
            OVER.windows(2).all(|w| w[0] < w[1]),
            "OVER is out of order or holds a hash twice"
        );
        assert!(
            BOUNDED.windows(2).all(|w| w[0].0 < w[1].0),
            "BOUNDED is out of order or holds a hash twice"
        );
        // As the pipeline logs them: 16 lowercase hex digits.
        for hash in OVER.iter().chain(BOUNDED.iter().map(|(h, _)| h)) {
            assert!(
                hash.len() == 16 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "{hash}: not 16 lowercase hex digits"
            );
        }
        for hash in OVER {
            assert!(
                BOUNDED.binary_search_by(|(h, _)| (*h).cmp(hash)).is_err(),
                "{hash} is in both OVER and BOUNDED"
            );
        }
    }

    #[test]
    fn listed_programs_are_found() {
        for hash in OVER {
            assert_eq!(bounded(hash), None, "{hash}");
        }
        for &(hash, bound) in BOUNDED {
            assert_eq!(bounded(hash), Some(bound), "{hash}");
        }
        // 65,536 groups in x at 1440p, executed in parts.
        assert_eq!(bounded("0f303afc7d91c03a"), None);
        assert_eq!(bounded("c214b314ab910fcc"), None);
        assert_eq!(bounded("0000000000000000"), Some(Bound::Unread));
    }

    #[test]
    fn the_scattering_pair_goes_in_parts_only_with_its_switch() {
        assert!(OVER_SCATTERING.windows(2).all(|w| w[0] < w[1]));
        for hash in OVER_SCATTERING {
            assert!(OVER.binary_search(hash).is_err(), "{hash} is in OVER");
            assert!(BOUNDED.binary_search_by(|(h, _)| (*h).cmp(hash)).is_err(), "{hash} is in BOUNDED");
            assert_eq!(bounded_with(hash, false), Some(Bound::Unread), "{hash}");
            assert_eq!(bounded_with(hash, true), None, "{hash}");
            // As many parts as the final gather's (8 groups a tile): never fewer than before.
            assert_eq!(groups_per_tile(hash), 8);
        }
        // The switch changes nothing else.
        for hash in OVER {
            assert_eq!(bounded_with(hash, false), None);
        }
        for &(hash, bound) in BOUNDED {
            assert_eq!(bounded_with(hash, true), Some(bound));
        }
    }

    /// The final gather's parts over a render of `size`.
    fn gather(size: [u32; 2]) -> u32 {
        parts_for_tiles(tiles_of(size), groups_per_tile("940c2635dc1312f4"))
    }

    #[test]
    fn the_parts_follow_the_render_size() {
        // Up to 2560x1440 as before; past it, as many as the gather needs.
        assert_eq!(gather([1280, 720]), SPLIT);
        assert_eq!(gather([1920, 1080]), SPLIT);
        assert_eq!(gather([2560, 1440]), SPLIT);
        assert_eq!(gather([2960, 1664]), 3); // 4K DLSS UQ: 153,920 groups
        assert_eq!(gather([3440, 1440]), 3);
        assert_eq!(gather([3840, 2160]), 4); // 259,200
        assert_eq!(gather([5120, 2160]), 6); // 345,600
        assert_eq!(gather([5120, 2880]), SPLIT_MOST); // 460,800
        assert_eq!(gather([7680, 4320]), SPLIT_MOST);
        assert_eq!(gather([0, 0]), SPLIT);
        assert_eq!(gather([u32::MAX, u32::MAX]), SPLIT_MOST);
        // Each size's gather fits its parts.
        for size in [[2560u32, 1440], [2960, 1664], [3440, 1440], [3840, 2160], [5120, 2160], [5120, 2880]] {
            let groups = 8 * size[0].div_ceil(16) * size[1].div_ceil(16);
            assert!(groups <= gather(size) * PART, "{size:?}");
        }
    }

    #[test]
    fn the_parts_follow_each_programs_groups() {
        // The four of 129,600 groups at 2160p: two up to 4K, no empty part.
        for hash in ["1f1fbd86759b3da2", "34992f2b65a789a5", "71883e40620a567a", "cad2edef5ecea3ba"] {
            assert!(OVER.contains(&hash), "{hash}");
            assert_eq!(groups_per_tile(hash), 4);
            assert_eq!(parts_for_tiles(tiles_of([3840, 2160]), groups_per_tile(hash)), SPLIT);
            assert_eq!(parts_for_tiles(tiles_of([5120, 2880]), groups_per_tile(hash)), 4);
        }
        // The rest of OVER (the gathers, those by content): the gather's.
        for hash in OVER {
            assert!(groups_per_tile(hash) <= 8);
        }
        assert_eq!(groups_per_tile("2dc364df5d3278b8"), 8);
        assert_eq!(groups_per_tile("0f303afc7d91c03a"), 8);
    }

    #[test]
    fn the_upscalers_render_is_taken_while_it_dispatches() {
        let at = |frame: u64, size: [u32; 2]| (frame << 24) | u64::from(tiles_of(size));
        let native_4k = tiles_of([3840, 2160]);
        let parts = |tiles: Option<u32>| tiles.map_or(SPLIT_MOST, |t| parts_for_tiles(t, 8));
        // 4K output, DLSS Quality's 2560x1440 render: two, as before.
        assert_eq!(parts(tiles_now(at(100, [2560, 1440]), native_4k, 101)), SPLIT);
        assert_eq!(parts(tiles_now(at(100, [2960, 1664]), native_4k, 100 + UPSCALED_FRESH)), 3);
        // No dispatch for a while (the title's own TAA), or its context gone:
        // the presented picture's size.
        assert_eq!(parts(tiles_now(at(100, [2560, 1440]), native_4k, 101 + UPSCALED_FRESH)), 4);
        assert_eq!(parts(tiles_now(0, native_4k, 5)), 4);
        // Nothing known yet: the most.
        assert_eq!(tiles_now(0, 0, 0), None);
        assert_eq!(parts(None), SPLIT_MOST);
        // The first frame counts; a frame number past 40 bits keeps its tiles.
        assert_eq!(tiles_now(at(0, [1920, 1080]), 0, 0), Some(tiles_of([1920, 1080])));
        assert_eq!(tiles_now(at(1 << 39, [5120, 2880]), 0, 1 << 39), Some(tiles_of([5120, 2880])));
    }

    #[test]
    fn the_parts_go_to_the_clamp_in_its_bits() {
        for parts in SPLIT..=SPLIT_MOST {
            let bits = in_parts(parts);
            assert_eq!(bits & 0xF, IN_PARTS, "{parts}");
            assert_eq!((bits >> PARTS_SHIFT) & 15, parts);
        }
        // The shader reads four bits: the most fits them.
        assert!(SPLIT_MOST <= 15);
        assert_eq!((in_parts(99) >> PARTS_SHIFT) & 15, SPLIT_MOST);
        // The shaders' own most is this one.
        for src in [SOURCE, SPLIT_SOURCE] {
            assert!(src.contains(&format!("static const uint SPLIT_MOST = {SPLIT_MOST}u;")));
        }
    }

    #[test]
    fn split_and_clamp_shaders_compile_cleanly() {
        for (name, src) in [("SOURCE", SOURCE), ("SPLIT_SOURCE", SPLIT_SOURCE)] {
            let mut code: Option<ID3DBlob> = None;
            let mut errors: Option<ID3DBlob> = None;
            let res = unsafe {
                D3DCompile(
                    src.as_ptr().cast(),
                    src.len(),
                    s!("indirect_test"),
                    None,
                    None,
                    s!("main"),
                    s!("cs_5_1"),
                    0,
                    0,
                    &mut code,
                    Some(&mut errors),
                )
            };
            if let Err(e) = res {
                let msg = errors
                    .map(|b| unsafe {
                        String::from_utf8_lossy(std::slice::from_raw_parts(
                            b.GetBufferPointer().cast::<u8>(),
                            b.GetBufferSize(),
                        ))
                        .into_owned()
                    })
                    .unwrap_or_default();
                panic!("{name} failed to compile ({e}): {msg}");
            }
            assert!(code.is_some(), "{name} produced no bytecode");
        }
    }

    #[test]
    fn expand_rect_vertices_scales_three_to_six() {
        assert_eq!(expand_rect_vertices(0), 0);
        assert_eq!(expand_rect_vertices(1), 0);
        assert_eq!(expand_rect_vertices(2), 0);
        assert_eq!(expand_rect_vertices(3), 6);
        assert_eq!(expand_rect_vertices(6), 12);
        assert_eq!(expand_rect_vertices(9), 18);
        assert_eq!(expand_rect_vertices(300), 600);
        assert_eq!(expand_rect_vertices(u32::MAX), u32::MAX);
    }

    #[test]
    fn adaptive_lists_match_render_grid_capacities() {
        for (w, h, gather, decal) in [
            (1280u32, 720u32, 1u32, 1u32),
            (1920, 1080, 1, 1),
            (2560, 1440, 2, 1),
            (3840, 2160, 4, 2),
        ] {
            let (x, y) = (w.div_ceil(16), h.div_ceil(16));
            let tiles = u64::from(x) * u64::from(y);
            let groups = gather_groups((w, h), (x, y), tiles * 8).unwrap();
            assert_eq!(groups, tiles * 8);
            assert_eq!(parts_for_groups(groups), gather, "{w}x{h}");
            let groups = decal_groups((w, h), tiles * 16, tiles * 64).unwrap();
            assert_eq!(groups, tiles * 4);
            assert_eq!(parts_for_groups(groups), decal, "{w}x{h}");
        }
        assert_eq!(decal_groups((1920, 1080), 32_400 * 4, 32_400 * 16), Some(32_400));
        assert_eq!(decal_groups((2048, 2048), 65_536 * 4, 65_536 * 16), Some(65_536));
    }

    #[test]
    fn adaptive_lists_require_matching_capacities() {
        assert_eq!(gather_groups((0, 720), (0, 45), 0), None);
        assert_eq!(gather_groups((1280, 720), (45, 80), 28_800), None);
        assert_eq!(gather_groups((1280, 720), (80, 45), 65_280), None);
        assert_eq!(gather_groups((1280, 720), (80, 45), 14_400), None);
        assert_eq!(decal_groups((1280, 0), 0, 0), None);
        assert_eq!(decal_groups((1280, 720), 14_400 * 4, 14_399 * 16), None);
        assert_eq!(decal_groups((1280, 720), 14_400 * 4 + 1, 14_400 * 16), None);
        assert_eq!(decal_groups((u32::MAX, u32::MAX), 4, 16), None);
    }

    #[test]
    fn adaptive_split_is_opt_in_and_requires_a_known_one_dimensional_list() {
        for &hash in OVER {
            let (shape, layout) = match hash {
                "2dc364df5d3278b8" | "940c2635dc1312f4" => ([8, 4, 1], TileList::Gather),
                "1f1fbd86759b3da2" | "b96880482a17f632" => ([64, 1, 1], TileList::DecalReduce),
                "c4183d3cbee28e8e" | "e4a9f58e3acfcf7b" => ([64, 1, 1], TileList::DecalResolve),
                _ => {
                    for shape in [[8, 4, 1], [64, 1, 1], [8, 8, 1]] {
                        assert_eq!(active_parts(true, hash, Some(shape), |_| unreachable!()), None);
                    }
                    continue;
                }
            };
            assert_eq!(active_parts(false, hash, Some(shape), |_| unreachable!()), None);
            assert_eq!(active_parts(true, hash, Some(shape), |_| None), None);
            for other in [None, Some([8, 4, 2]), Some([1, 64, 1])] {
                assert_eq!(active_parts(true, hash, other, |_| unreachable!()), None);
            }
            for (groups, expected) in [(65_280, 1), (115_200, 2), (600_000, SPLIT_MOST)] {
                let n = active_parts(true, hash, Some(shape), |actual| {
                    assert_eq!(actual, layout);
                    Some(groups)
                });
                assert_eq!(n, Some(expected), "{hash}");
            }
        }
        for hash in ["9a33a94e28209a2f", "unknown"] {
            assert_eq!(active_parts(true, hash, Some([8, 4, 1]), |_| unreachable!()), None);
        }
    }
}
