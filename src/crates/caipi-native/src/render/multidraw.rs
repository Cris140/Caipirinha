//! Native `ExecuteIndirect` mesh & draw multidraw batching for `caipi-native`.
//!
//! Consecutive graphics draws (`DispatchMesh`, `DrawIndexedInstanced`,
//! `DrawInstanced`) that share the same pipeline state, render targets, fixed
//! state, VRS state, and descriptor tables — changing only root constants and
//! root CBV/SRV/UAV virtual addresses — are packed into a single GPU upload
//! record array and submitted with one `ID3D12GraphicsCommandList::ExecuteIndirect`.
//!
//! Because `caipi-native` already uses bindless SM6.6 views where material
//! texture tables are passed as `u32` offsets inside root constants (`Words`),
//! consecutive draws across *different* materials using the same pipeline merge
//! directly into one multidraw batch without changing `render.pack`.
//!
//! Singletons (`count == 1`) emit normal direct draw calls with zero indirect
//! overhead. Opt out with `CAIPI_NATIVE_MULTIDRAW=0`.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use super::plan::{Plan, WordsAt};

/// Maximum indirect arguments inside one `ID3D12CommandSignature` (root updates + draw action).
const MAX_ARGS: usize = 32;
/// Maximum byte stride per draw record (guarantees >= 128 draws fit in one 64 KiB `PIECE`).
const MAX_STRIDE: usize = 512;
/// Maximum draws merged into a single `ExecuteIndirect` call.
pub(crate) const MAX_BATCH: u32 = 128;

/// Whether native `ExecuteIndirect` multidraw batching is enabled (`CAIPI_NATIVE_MULTIDRAW`, default on).
#[inline]
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !matches!(
            std::env::var("CAIPI_NATIVE_MULTIDRAW").ok().as_deref().map(str::trim),
            Some("0" | "off" | "OFF" | "false" | "FALSE" | "no" | "NO")
        );
        tracing::info!(on, "PC renderer: native ExecuteIndirect multidraw (CAIPI_NATIVE_MULTIDRAW)");
        on
    })
}

/// Graphics draw action supported by multidraw batching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum DrawKind {
    Vertices = 0,
    Indices = 1,
    Groups = 2,
}

impl DrawKind {
    #[inline]
    pub(crate) const fn arg_dwords(self) -> usize {
        match self {
            DrawKind::Vertices => 4,
            DrawKind::Indices => 5,
            DrawKind::Groups => 3,
        }
    }

    #[inline]
    const fn indirect_type(self) -> D3D12_INDIRECT_ARGUMENT_TYPE {
        match self {
            DrawKind::Vertices => D3D12_INDIRECT_ARGUMENT_TYPE_DRAW,
            DrawKind::Indices => D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED,
            DrawKind::Groups => D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH,
        }
    }
}

/// One root argument slot packed into every indirect record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    /// 8-byte GPU virtual address for a root CBV, SRV, or UAV parameter.
    View { param: u32, offset: usize },
    /// `count * 4` bytes of 32-bit root constants for a root constant parameter.
    Constants { param: u32, count: u32, offset: usize },
}

/// Compiled `ID3D12CommandSignature` and packing layout for one `(Made, DrawKind)` pair.
pub(crate) struct BatchSig {
    pub(crate) cmd_sig: ID3D12CommandSignature,
    pub(crate) stride: usize,
    pub(crate) draw_offset: usize,
    pub(crate) entries: Vec<Entry>,
    /// Bitmask of title table slots (`0..64`) referenced by any `srvs`/`uavs` descriptor table run.
    /// `0` for purely bindless pipelines (the common mesh case).
    pub(crate) table_slots_mask: u64,
}

// SAFETY: `ID3D12CommandSignature` is immutable and free-threaded.
unsafe impl Send for BatchSig {}
unsafe impl Sync for BatchSig {}

/// Computes the argument layout for `plan` + `kind` without creating a D3D12 object (unit-testable).
fn layout_of(plan: &Plan, kind: DrawKind) -> Option<(Vec<D3D12_INDIRECT_ARGUMENT_DESC>, Vec<Entry>, usize, usize, u64)> {
    let mut table_slots_mask = 0u64;
    let mut view_params: Vec<(u32, D3D12_INDIRECT_ARGUMENT_TYPE)> = Vec::new();
    let mut const_blocks: Vec<(u32, u32)> = Vec::new();

    for stage in &plan.stages {
        for run in stage.srvs.iter().chain(&stage.uavs) {
            for (_, v) in &run.views {
                if v.slot < 64 {
                    table_slots_mask |= 1u64 << v.slot;
                } else {
                    table_slots_mask = u64::MAX;
                }
            }
        }
        if let Some(w) = &stage.words {
            match w.at {
                WordsAt::Constants { param } if w.count > 0 && w.count <= 64 => {
                    const_blocks.push((param, w.count));
                }
                WordsAt::View { param } => {
                    view_params.push((param, D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT_BUFFER_VIEW));
                }
                _ => {}
            }
        }
        for v in &stage.cbvs {
            view_params.push((v.param, D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT_BUFFER_VIEW));
        }
        for v in &stage.root_cbvs {
            view_params.push((v.param, D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT_BUFFER_VIEW));
        }
        for v in &stage.raw_srvs {
            view_params.push((v.param, D3D12_INDIRECT_ARGUMENT_TYPE_SHADER_RESOURCE_VIEW));
        }
        for v in &stage.structures {
            view_params.push((v.param, D3D12_INDIRECT_ARGUMENT_TYPE_SHADER_RESOURCE_VIEW));
            if let Some(p) = v.places {
                view_params.push((p, D3D12_INDIRECT_ARGUMENT_TYPE_UNORDERED_ACCESS_VIEW));
            }
        }
        if let Some(p) = stage.pool {
            view_params.push((p, D3D12_INDIRECT_ARGUMENT_TYPE_UNORDERED_ACCESS_VIEW));
        }
        for v in &stage.root_srvs {
            view_params.push((v.param, D3D12_INDIRECT_ARGUMENT_TYPE_SHADER_RESOURCE_VIEW));
        }
        for v in &stage.root_uavs {
            view_params.push((v.param, D3D12_INDIRECT_ARGUMENT_TYPE_UNORDERED_ACCESS_VIEW));
        }
    }

    view_params.sort_unstable_by_key(|&(p, _)| p);
    view_params.dedup_by_key(|&mut (p, _)| p);
    const_blocks.sort_unstable_by_key(|&(p, _)| p);
    const_blocks.dedup_by_key(|&mut (p, _)| p);

    if view_params.len() + const_blocks.len() + 1 > MAX_ARGS || const_blocks.len() > 2 {
        return None;
    }

    let mut descs = Vec::with_capacity(view_params.len() + const_blocks.len() + 1);
    let mut entries = Vec::with_capacity(view_params.len() + const_blocks.len());
    let mut offset = 0usize;

    // Place all 8-byte GPU VAs first so every u64 is naturally 8-byte aligned.
    for (param, ty) in view_params {
        let mut desc = D3D12_INDIRECT_ARGUMENT_DESC { Type: ty, ..Default::default() };
        match ty {
            D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT_BUFFER_VIEW => {
                desc.Anonymous.ConstantBufferView = D3D12_INDIRECT_ARGUMENT_DESC_0_2 { RootParameterIndex: param };
            }
            D3D12_INDIRECT_ARGUMENT_TYPE_SHADER_RESOURCE_VIEW => {
                desc.Anonymous.ShaderResourceView = D3D12_INDIRECT_ARGUMENT_DESC_0_3 { RootParameterIndex: param };
            }
            D3D12_INDIRECT_ARGUMENT_TYPE_UNORDERED_ACCESS_VIEW => {
                desc.Anonymous.UnorderedAccessView = D3D12_INDIRECT_ARGUMENT_DESC_0_4 { RootParameterIndex: param };
            }
            _ => return None,
        }
        descs.push(desc);
        entries.push(Entry::View { param, offset });
        offset += 8;
    }

    for (param, count) in const_blocks {
        let mut desc = D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT,
            ..Default::default()
        };
        desc.Anonymous.Constant = D3D12_INDIRECT_ARGUMENT_DESC_0_1 {
            RootParameterIndex: param,
            DestOffsetIn32BitValues: 0,
            Num32BitValuesToSet: count,
        };
        descs.push(desc);
        entries.push(Entry::Constants { param, count, offset });
        offset += count as usize * 4;
    }

    let draw_offset = offset;
    descs.push(D3D12_INDIRECT_ARGUMENT_DESC { Type: kind.indirect_type(), ..Default::default() });
    offset += kind.arg_dwords() * 4;
    let stride = offset.next_multiple_of(8);
    if stride > MAX_STRIDE {
        return None;
    }
    Some((descs, entries, draw_offset, stride, table_slots_mask))
}

/// Pure record packer shared by [`BatchSig::pack`] and unit tests.
#[inline]
fn pack_record(
    dst: &mut Vec<u8>,
    stride: usize,
    draw_offset: usize,
    entries: &[Entry],
    values: &[u64; 64],
    blocks: &[(u32, u32); 2],
    words: &[[u32; 64]; 2],
    draw_args: &[u32],
) {
    let start = dst.len();
    dst.resize(start + stride, 0);
    let rec = &mut dst[start..start + stride];
    for &entry in entries {
        match entry {
            Entry::View { param, offset } => {
                let va = values[param as usize];
                let va = if va == u64::MAX { 0 } else { va };
                rec[offset..offset + 8].copy_from_slice(&va.to_le_bytes());
            }
            Entry::Constants { param, count, offset } => {
                if let Some(slot) = blocks.iter().position(|b| b.0 == param) {
                    let n = (count as usize).min(64);
                    for j in 0..n {
                        let at = offset + j * 4;
                        rec[at..at + 4].copy_from_slice(&words[slot][j].to_le_bytes());
                    }
                }
            }
        }
    }
    for (j, &arg) in draw_args.iter().enumerate() {
        let at = draw_offset + j * 4;
        rec[at..at + 4].copy_from_slice(&arg.to_le_bytes());
    }
}

impl BatchSig {
    pub(crate) fn build(device: &ID3D12Device, root_sig: &ID3D12RootSignature, plan: &Plan, kind: DrawKind) -> Option<Arc<BatchSig>> {
        let (descs, entries, draw_offset, stride, table_slots_mask) = layout_of(plan, kind)?;
        let sig_desc = D3D12_COMMAND_SIGNATURE_DESC {
            ByteStride: stride as u32,
            NumArgumentDescs: descs.len() as u32,
            pArgumentDescs: descs.as_ptr(),
            NodeMask: 0,
        };
        let rs = (!entries.is_empty()).then_some(root_sig);
        let mut cmd_sig: Option<ID3D12CommandSignature> = None;
        // SAFETY: `descs` lives across the call and `root_sig` matches `plan`.
        unsafe { device.CreateCommandSignature(&sig_desc, rs, &mut cmd_sig) }.ok()?;
        Some(Arc::new(BatchSig {
            cmd_sig: cmd_sig?,
            stride,
            draw_offset,
            entries,
            table_slots_mask,
        }))
    }

    /// Packs one draw's root values and draw action arguments into `dst`.
    #[inline]
    pub(crate) fn pack(
        &self,
        dst: &mut Vec<u8>,
        values: &[u64; 64],
        blocks: &[(u32, u32); 2],
        words: &[[u32; 64]; 2],
        draw_args: &[u32],
    ) {
        pack_record(dst, self.stride, self.draw_offset, &self.entries, values, blocks, words, draw_args);
    }
}

/// Per-recorder buffered multidraw batch state.
pub(crate) struct Batch {
    pub(crate) made: usize,
    pub(crate) sig: Option<Arc<BatchSig>>,
    pub(crate) kind: DrawKind,
    pub(crate) count: u32,
    pub(crate) first_args: [u32; 5],
    pub(crate) bytes: Vec<u8>,
}

impl Default for Batch {
    fn default() -> Self {
        Self {
            made: 0,
            sig: None,
            kind: DrawKind::Groups,
            count: 0,
            first_args: [0; 5],
            bytes: Vec::new(),
        }
    }
}

impl Batch {
    #[inline]
    pub(crate) fn active(&self) -> bool {
        self.count != 0
    }

    #[inline]
    pub(crate) fn matches(&self, made: usize, kind: DrawKind) -> bool {
        self.count != 0 && self.made == made && self.kind == kind
    }

    #[inline]
    pub(crate) fn is_full(&self, max_bytes: usize) -> bool {
        if self.count == 0 {
            return false;
        }
        let stride = self.sig.as_ref().map_or(MAX_STRIDE, |s| s.stride);
        self.count >= MAX_BATCH || self.bytes.len() + stride > max_bytes
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.count = 0;
        self.made = 0;
        self.sig = None;
        self.bytes.clear();
    }
}

static BATCHES: AtomicU64 = AtomicU64::new(0);
static BATCHED_DRAWS: AtomicU64 = AtomicU64::new(0);
static SINGLETONS: AtomicU64 = AtomicU64::new(0);
static MAX_SEEN: AtomicU32 = AtomicU32::new(0);

#[inline]
pub(crate) fn note_batch(draws: u32) {
    if draws >= 2 {
        BATCHES.fetch_add(1, Relaxed);
        BATCHED_DRAWS.fetch_add(u64::from(draws), Relaxed);
        MAX_SEEN.fetch_max(draws, Relaxed);
    } else if draws == 1 {
        SINGLETONS.fetch_add(1, Relaxed);
    }
}

pub(crate) fn line() -> Option<String> {
    let batches = BATCHES.load(Relaxed);
    let batched = BATCHED_DRAWS.load(Relaxed);
    let singletons = SINGLETONS.load(Relaxed);
    if batches == 0 && singletons == 0 {
        return None;
    }
    let avg = if batches > 0 { batched as f64 / batches as f64 } else { 0.0 };
    let saved = batched.saturating_sub(batches);
    let max = MAX_SEEN.swap(0, Relaxed);
    Some(format!(
        "multidraw: {batched} draws in {batches} ExecuteIndirect batches (avg {avg:.1}, max {max}, {saved} draw calls eliminated, {singletons} singletons)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::desc::Stage;
    use crate::render::plan::{Run, StagePlan, TableCbv, TableRawSrv, TableView, Words};

    #[test]
    fn layout_packs_views_before_constants_and_aligns_stride_to_8() {
        let plan = Plan {
            slot_entries: Vec::new(),
            system: Some(4),
            dwords: 14,
            stages: vec![StagePlan {
                stage: Stage::Mesh,
                words: Some(Words { at: WordsAt::Constants { param: 0 }, count: 3, from: Vec::new() }),
                root_srvs: Vec::new(),
                root_uavs: Vec::new(),
                root_cbvs: Vec::new(),
                cbvs: vec![TableCbv { slot: 0, entry: 0, param: 1 }],
                raw_srvs: vec![TableRawSrv { shift_index: 0, slot: 0, entry: 1, max_bytes: 0, param: 2 }],
                structures: Vec::new(),
                pool: None,
                srvs: vec![Run {
                    param: 3,
                    count: 1,
                    slot_mask: 1u64 << 2,
                    views: vec![(0, TableView { slot: 2, entry: 0, shift_index: 0, shape: 2 })],
                }],
                uavs: Vec::new(),
                samplers: Vec::new(),
                halves: Vec::new(),
            }],
        };
        let (descs, entries, draw_offset, stride, table_mask) =
            layout_of(&plan, DrawKind::Groups).expect("valid layout");
        assert_eq!(descs.len(), 4);
        assert_eq!(entries, vec![
            Entry::View { param: 1, offset: 0 },
            Entry::View { param: 2, offset: 8 },
            Entry::Constants { param: 0, count: 3, offset: 16 },
        ]);
        assert_eq!(draw_offset, 28);
        assert_eq!(stride, 40); // 28 + 12 = 40 (multiple of 8)
        assert_eq!(table_mask, 1u64 << 2);

        // Verify byte-exact packing of two consecutive mesh draws.
        let mut values = [u64::MAX; 64];
        values[1] = 0x1122_3344_5566_7700;
        values[2] = 0x8899_aabb_ccdd_ee00;
        let blocks = [(0, 3), (u32::MAX, 0)];
        let mut words = [[0u32; 64]; 2];
        words[0][0] = 0xdead_beef;
        words[0][1] = 0xcafe_babe;
        words[0][2] = 0x0000_0042;
        let mut buf = Vec::new();
        pack_record(&mut buf, stride, draw_offset, &entries, &values, &blocks, &words, &[17, 1, 1]);
        assert_eq!(buf.len(), 40);
        assert_eq!(u64::from_le_bytes(buf[0..8].try_into().unwrap()), 0x1122_3344_5566_7700);
        assert_eq!(u64::from_le_bytes(buf[8..16].try_into().unwrap()), 0x8899_aabb_ccdd_ee00);
        assert_eq!(u32::from_le_bytes(buf[16..20].try_into().unwrap()), 0xdead_beef);
        assert_eq!(u32::from_le_bytes(buf[20..24].try_into().unwrap()), 0xcafe_babe);
        assert_eq!(u32::from_le_bytes(buf[24..28].try_into().unwrap()), 0x0000_0042);
        assert_eq!(u32::from_le_bytes(buf[28..32].try_into().unwrap()), 17);
        assert_eq!(u32::from_le_bytes(buf[32..36].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(buf[36..40].try_into().unwrap()), 1);
    }

    #[test]
    fn batch_is_full_respects_count_and_byte_limits() {
        let mut b = Batch::default();
        assert!(!b.is_full(65536));
        b.count = MAX_BATCH;
        assert!(b.is_full(65536));
        b.count = 1;
        b.bytes.resize(65536 - 100, 0);
        assert!(b.is_full(65536)); // default fallback stride = MAX_STRIDE (512) > 100
    }
}
