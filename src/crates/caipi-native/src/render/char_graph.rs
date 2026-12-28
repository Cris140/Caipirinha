//! Fused Character Animation Network (from Larp More Better v0.9.0):
//! collapses up to 184 stock character-graph compute dispatches into 2 native
//! compute passes (`trunk` + `wide`) when the model matches the recognized
//! topology. Any unrecognized model or unbacked range falls back cleanly to
//! the title's original `0x4e7_f410` path.

#[path = "char_graph/outcome.rs"]
mod outcome;
#[path = "char_graph/plan.rs"]
mod plan;

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use super::{frames, hooks, space::Space};

pub(crate) use outcome::{Outcome, count};

const TRUNK_CODE: &[u8] = include_bytes!("char_graph/trunk.dxil");
const WIDE_CODE: &[u8] = include_bytes!("char_graph/wide.dxil");
const WIDE_GROUP: u32 = 64;
const MODELS: usize = 16;
pub(crate) const JOBS: usize = 32;
const TRUNK_STRIDE: u64 = 4096;
const RETRY_AFTER: u32 = 60;
const UNSWEPT_MOST: u64 = 16;
const RETIRE_FRAMES: u64 = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Range {
    pub address: u64,
    pub bytes: u64,
}

impl Range {
    pub fn overlaps(&self, other: &Self) -> bool {
        let end = |range: &Self| range.address.saturating_add(range.bytes);
        self.address.max(other.address) < end(self).min(end(other))
    }
}

/// A place in the title's table of weight buffers and the asset it held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Slot {
    pub index: u32,
    pub asset: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Key {
    pub identity: u64,
    pub slots: [Slot; 2],
    pub weights: Range,
    pub table: Range,
}

pub(crate) struct Model {
    pub key: Key,
    pub features: Vec<u8>,
    pub program: Vec<u8>,
    pub scratch_halves: usize,
    pub inputs: u32,
    pub outputs: u32,
}

pub(crate) struct Job {
    pub model: Arc<Bound>,
    pub input: Range,
    pub output: Range,
}

pub(crate) enum Found {
    Ready(Arc<Bound>),
    Unknown,
    Left(Outcome),
}

/// A model whose plan is made and whose D3D12 buffers exist.
pub(crate) struct Bound {
    plan: ID3D12Resource,
    upload: ID3D12Resource,
    address: u64,
    bytes: u64,
    uploaded: AtomicBool,
    weights: Range,
    inputs: u32,
    outputs: u32,
}

// SAFETY: D3D12 resources are free-threaded; plan upload is serialized by `uploaded` and GPU barriers.
unsafe impl Send for Bound {}
unsafe impl Sync for Bound {}

impl Drop for Bound {
    fn drop(&mut self) {
        retire(self.plan.clone(), self.upload.clone());
    }
}

#[allow(dead_code)]
struct Retired(ID3D12Resource);
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Retired {}

static RETIRED: Mutex<VecDeque<(u64, Retired)>> = Mutex::new(VecDeque::new());

fn retire(plan: ID3D12Resource, upload: ID3D12Resource) {
    let until = frames::now().saturating_add(RETIRE_FRAMES);
    let mut q = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
    q.push_back((until, Retired(plan)));
    q.push_back((until, Retired(upload)));
}

fn sweep_retired() {
    let now = frames::now();
    if let Ok(mut q) = RETIRED.try_lock() {
        while q.front().is_some_and(|(until, _)| *until <= now) {
            q.pop_front();
        }
    }
}

type Made = OnceLock<Result<Arc<Bound>, Outcome>>;

enum Stage {
    Building(Arc<Made>),
    Ready(Arc<Bound>),
    CopyFailed { why: Outcome, asked: u32 },
    Refused(Outcome),
}

struct Entry {
    key: Key,
    used: u64,
    stage: Stage,
}

struct Models {
    entries: Vec<Entry>,
    clock: u64,
    swept: u64,
}

static KNOWN: Mutex<Models> = Mutex::new(Models::new());

impl Models {
    const fn new() -> Self {
        Self { entries: Vec::new(), clock: 0, swept: 0 }
    }

    fn find(&mut self, key: &Key) -> Found {
        self.clock += 1;
        let Some(at) = self.entries.iter().position(|entry| entry.key == *key) else {
            return Found::Unknown;
        };
        let entry = &mut self.entries[at];
        entry.used = self.clock;
        match &mut entry.stage {
            Stage::Ready(bound) => Found::Ready(bound.clone()),
            Stage::Refused(why) => Found::Left(*why),
            Stage::CopyFailed { asked, .. } if *asked == RETRY_AFTER => Found::Unknown,
            Stage::CopyFailed { why, asked } => {
                *asked += 1;
                Found::Left(*why)
            }
            Stage::Building(made) => match made.get().cloned() {
                Some(Ok(bound)) => {
                    entry.stage = Stage::Ready(bound.clone());
                    Found::Ready(bound)
                }
                Some(Err(why)) => {
                    entry.stage = Stage::Refused(why);
                    Found::Left(why)
                }
                None => Found::Left(Outcome::WaitingPlan),
            },
        }
    }

    fn add(&mut self, key: Key, stage: Stage) {
        if let Some(held) = self.entries.iter().position(|entry| entry.key == key) {
            self.entries.swap_remove(held);
        } else if self.entries.len() == MODELS
            && let Some(oldest) = (0..MODELS).min_by_key(|&at| self.entries[at].used)
        {
            self.entries.swap_remove(oldest);
        }
        self.clock += 1;
        self.entries.push(Entry { key, used: self.clock, stage });
    }

    fn copy_failed(&mut self, key: Key, why: Outcome) {
        let retried = self
            .entries
            .iter()
            .any(|entry| entry.key == key && matches!(entry.stage, Stage::CopyFailed { .. }));
        self.add(key, if retried { Stage::Refused(why) } else { Stage::CopyFailed { why, asked: 0 } });
    }

    fn keep_live(&mut self, frame: u64, asset: impl Fn(u32) -> u64) {
        let unwatched = frame.saturating_sub(self.swept) > UNSWEPT_MOST;
        self.swept = frame;
        self.entries
            .retain(|entry| !unwatched && entry.key.slots.iter().all(|slot| asset(slot.index) == slot.asset));
    }
}

pub(crate) fn find(key: &Key) -> Found {
    KNOWN.try_lock().map_or(Found::Left(Outcome::ModelLockContended), |mut known| known.find(key))
}

pub(crate) fn keep_live(asset: impl Fn(u32) -> u64) -> bool {
    sweep_retired();
    KNOWN.try_lock().map(|mut known| known.keep_live(frames::now(), asset)).is_ok()
}

struct Tables {
    table: usize,
    picks: usize,
}

impl Tables {
    fn of(network: &plan::Network, model: &Model) -> Option<Self> {
        let end = |at: u32, count: u32| at as usize + count as usize * 4;
        let picks = end(network.input_ids, network.gathered).max(end(network.output_ids, network.outputs));
        let table = usize::try_from(model.key.table.bytes).ok()?;
        (table <= 1 << 16 && table.is_multiple_of(4) && picks <= 1 << 20).then_some(Self { table, picks })
    }

    fn bytes(&self) -> usize {
        self.table + self.picks
    }
}

struct Pipelines {
    root: ID3D12RootSignature,
    trunk: ID3D12PipelineState,
    wide: ID3D12PipelineState,
}
// SAFETY: D3D12 root signatures and PSOs are immutable and free-threaded.
unsafe impl Send for Pipelines {}
unsafe impl Sync for Pipelines {}

impl Pipelines {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, TRUNK_CODE)? };
        let pipeline = |code: &'static [u8]| {
            let mut description = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(root.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let made = unsafe { device.CreateComputePipelineState(&description) };
            unsafe { ManuallyDrop::drop(&mut description.pRootSignature) };
            made
        };
        let (trunk, wide) = (pipeline(TRUNK_CODE)?, pipeline(WIDE_CODE)?);
        Ok(Self { root, trunk, wide })
    }
}

fn pipelines(device: &ID3D12Device) -> Option<&'static Pipelines> {
    static PIPELINES: OnceLock<Option<Pipelines>> = OnceLock::new();
    PIPELINES
        .get_or_init(|| {
            Pipelines::new(device)
                .inspect_err(|error| tracing::warn!(%error, "character graph: no pipelines"))
                .ok()
        })
        .as_ref()
}

struct Trunk {
    _buffer: ID3D12Resource,
    address: u64,
}
// SAFETY: D3D12 buffer is immutable and accessed only inside synchronized compute passes.
unsafe impl Send for Trunk {}
unsafe impl Sync for Trunk {}

fn create_buffer(
    device: &ID3D12Device,
    heap_type: D3D12_HEAP_TYPE,
    bytes: u64,
    flags: D3D12_RESOURCE_FLAGS,
    initial_state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: heap_type, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes.max(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut out: Option<ID3D12Resource> = None;
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, initial_state, None, &mut out).ok()? };
    out
}

fn trunk_buffer(device: &ID3D12Device) -> Option<&'static Trunk> {
    static TRUNK: OnceLock<Option<Trunk>> = OnceLock::new();
    TRUNK
        .get_or_init(|| {
            let buffer = create_buffer(
                device,
                D3D12_HEAP_TYPE_DEFAULT,
                TRUNK_STRIDE * JOBS as u64,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COMMON,
            )?;
            let address = unsafe { buffer.GetGPUVirtualAddress() };
            Some(Trunk { _buffer: buffer, address })
        })
        .as_ref()
}

fn planned(model: &Model, network: &plan::Network, split: &Tables, bytes: &[u8]) -> Option<plan::Plan> {
    let (table, rest) = bytes.split_at(split.table);
    let table: Vec<u16> = table.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
    let header = plan::feature_table(&model.features)?;
    let features = plan::Features::read(&table, header, network.small as usize)?;
    let picks = |at: u32| rest.get(at as usize..);
    let plan = plan::plan(network, &features, picks(network.input_ids)?, picks(network.output_ids)?)?;
    tracing::info!(cells = plan.cells, trunk = plan.trunk_halves, outputs = plan.outputs, "character graph: plan made");
    let agreed = features.inputs == model.inputs && plan.outputs == model.outputs;
    (agreed && u64::from(plan.trunk_halves) * 2 <= TRUNK_STRIDE).then_some(plan)
}

fn build_bound(device: &ID3D12Device, model: Model, network: plan::Network, split: Tables, tables: Vec<u8>) -> Result<Arc<Bound>, Outcome> {
    pipelines(device).ok_or(Outcome::PipelineCreateFailed)?;
    trunk_buffer(device).ok_or(Outcome::GpuBufferAllocFailed)?;
    let plan = planned(&model, &network, &split, &tables).ok_or(Outcome::PlanValidationFailed)?;
    let bytes = plan.bytes.len() as u64;
    let upload = create_buffer(
        device,
        D3D12_HEAP_TYPE_UPLOAD,
        bytes,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
    )
    .ok_or(Outcome::GpuBufferAllocFailed)?;
    let mut mapped = std::ptr::null_mut();
    unsafe {
        upload
            .Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut mapped))
            .map_err(|_| Outcome::GpuBufferAllocFailed)?;
        if mapped.is_null() {
            upload.Unmap(0, None);
            return Err(Outcome::GpuBufferAllocFailed);
        }
        std::ptr::copy_nonoverlapping(plan.bytes.as_ptr(), mapped.cast::<u8>(), plan.bytes.len());
        upload.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: plan.bytes.len() }));
    }
    let held = create_buffer(
        device,
        D3D12_HEAP_TYPE_DEFAULT,
        bytes,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COMMON,
    )
    .ok_or(Outcome::GpuBufferAllocFailed)?;
    let address = unsafe { held.GetGPUVirtualAddress() };
    Ok(Arc::new(Bound {
        plan: held,
        upload,
        address,
        bytes,
        uploaded: AtomicBool::new(false),
        weights: model.key.weights,
        inputs: model.inputs,
        outputs: model.outputs,
    }))
}

/// Starts building a new model's fused plan on a background thread by reading
/// its static tables directly from `larp-native`'s mapped `Space`.
pub(crate) fn bind(model: Model) -> Outcome {
    let Ok(mut known) = KNOWN.try_lock() else {
        return Outcome::ModelLockContended;
    };
    let key = model.key;
    let Some(network) = plan::recognise(&model.program, model.scratch_halves, key.weights.bytes) else {
        tracing::info!(bytes = model.program.len(), "character graph: another program, left to the title");
        known.add(key, Stage::Refused(Outcome::UnrecognisedProgram));
        return Outcome::UnrecognisedProgram;
    };
    let Some(split) = Tables::of(&network, &model) else {
        known.add(key, Stage::Refused(Outcome::PlanValidationFailed));
        return Outcome::PlanValidationFailed;
    };
    let Some(r) = hooks::renderer() else {
        known.copy_failed(key, Outcome::FirstSightShadowMissing);
        return Outcome::FirstSightShadowMissing;
    };
    let mut tables = vec![0u8; split.bytes()];
    let ok = unsafe {
        r.space.read(key.table.address, tables.as_mut_ptr(), split.table as u64)
            && r.space.read(key.weights.address, tables.as_mut_ptr().add(split.table), split.picks as u64)
    };
    if !ok {
        known.copy_failed(key, Outcome::FirstSightShadowMissing);
        return Outcome::FirstSightShadowMissing;
    }
    let made = Arc::new(OnceLock::new());
    let into = made.clone();
    std::thread::spawn(move || {
        let bound = build_bound(&r.device, model, network, split, tables);
        tracing::info!(refused = ?bound.as_ref().err(), "character graph: model bound");
        let _ = into.set(bound);
    });
    known.add(key, Stage::Building(made));
    Outcome::FirstSightQueued
}

pub(crate) fn takes(list: usize) -> bool {
    hooks::has_list(list)
}

fn gpu_va(space: &Space, range: Range) -> Option<u64> {
    if range.bytes == 0 || !range.address.is_multiple_of(4) {
        return None;
    }
    if !space.backed(range.address, range.bytes) || space.run(range.address, range.bytes) < range.bytes {
        return None;
    }
    let va = space.va(range.address);
    (va != 0).then_some(va)
}

fn global_barrier(
    cmd: &ID3D12GraphicsCommandList7,
    sync_before: D3D12_BARRIER_SYNC,
    sync_after: D3D12_BARRIER_SYNC,
    access_before: D3D12_BARRIER_ACCESS,
    access_after: D3D12_BARRIER_ACCESS,
) {
    let barrier = D3D12_GLOBAL_BARRIER {
        SyncBefore: sync_before,
        SyncAfter: sync_after,
        AccessBefore: access_before,
        AccessAfter: access_after,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &barrier },
    };
    // SAFETY: `barrier` and `group` live across the call on an open Enhanced-Barriers command list.
    unsafe { cmd.Barrier(&[group]) };
}

/// Validates every job's buffers in `Space` and records the two fused compute
/// passes (`trunk` then `wide`) inline on the engine's direct command list.
pub(crate) fn record(list: usize, jobs: [Option<Job>; JOBS]) -> Result<(), Outcome> {
    let mut prepared: Vec<(Arc<Bound>, u64, u64, u64)> = Vec::new();
    let Some(r) = hooks::renderer() else {
        return Err(Outcome::NoDirectList);
    };
    let (Some(pipes), Some(trunk)) = (pipelines(&r.device), trunk_buffer(&r.device)) else {
        return Err(Outcome::PipelineCreateFailed);
    };
    for job in jobs.into_iter().flatten() {
        let (in_bytes, out_bytes) = (u64::from(job.model.inputs) * 2, u64::from(job.model.outputs) * 2);
        let weights = job.model.weights;
        let aligned = [job.input.address, job.output.address, weights.address]
            .iter()
            .all(|address| address.is_multiple_of(4));
        if job.input.bytes < in_bytes || job.output.bytes < out_bytes || !aligned {
            return Err(Outcome::BufferTooShortOrMisaligned);
        }
        let in_range = Range { address: job.input.address, bytes: in_bytes.next_multiple_of(4).min(job.input.bytes) };
        let out_range = Range { address: job.output.address, bytes: out_bytes };
        let Some(w_va) = gpu_va(&r.space, weights) else {
            return Err(Outcome::ShadowLookupFailed);
        };
        let Some(i_va) = gpu_va(&r.space, in_range) else {
            return Err(Outcome::ShadowLookupFailed);
        };
        let Some(o_va) = gpu_va(&r.space, out_range) else {
            return Err(Outcome::ShadowLookupFailed);
        };
        prepared.push((job.model, w_va, i_va, o_va));
    }
    if prepared.is_empty() {
        return Err(Outcome::NoModel);
    }
    let mut ran = false;
    hooks::for_list(list, |rec| {
        rec.end();
        // SAFETY: current thread owns the engine's context for `list`.
        unsafe { rec.barriers() };
        ran = unsafe {
            rec.aside(&[], |cmd| {
                // Upload any freshly built plan buffer once on the GPU.
                let mut uploaded_any = false;
                for (i, (model, ..)) in prepared.iter().enumerate() {
                    let first = !prepared[..i].iter().any(|(prev, ..)| Arc::ptr_eq(prev, model));
                    if first && !model.uploaded.swap(true, Ordering::AcqRel) {
                        cmd.CopyBufferRegion(&model.plan, 0, &model.upload, 0, model.bytes);
                        uploaded_any = true;
                    }
                }
                let before_access = if uploaded_any {
                    D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_COPY_DEST
                } else {
                    D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
                };
                global_barrier(
                    cmd,
                    D3D12_BARRIER_SYNC_ALL,
                    D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                    before_access,
                    D3D12_BARRIER_ACCESS_CONSTANT_BUFFER | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                );
                let bind = |plan_va: u64, weights_va: u64, input_va: u64, trunk_va: u64, output_va: u64| {
                    cmd.SetComputeRootConstantBufferView(0, plan_va);
                    cmd.SetComputeRootShaderResourceView(1, plan_va);
                    cmd.SetComputeRootShaderResourceView(2, weights_va);
                    cmd.SetComputeRootShaderResourceView(3, input_va);
                    cmd.SetComputeRootUnorderedAccessView(4, trunk_va);
                    cmd.SetComputeRootUnorderedAccessView(5, output_va);
                };
                cmd.SetComputeRootSignature(&pipes.root);
                cmd.SetPipelineState(&pipes.trunk);
                for (at, (model, w_va, i_va, o_va)) in prepared.iter().enumerate() {
                    bind(model.address, *w_va, *i_va, trunk.address + TRUNK_STRIDE * at as u64, *o_va);
                    cmd.Dispatch(1, 1, 1);
                }
                global_barrier(
                    cmd,
                    D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                    D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                    D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                    D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                );
                cmd.SetPipelineState(&pipes.wide);
                for (at, (model, w_va, i_va, o_va)) in prepared.iter().enumerate() {
                    bind(model.address, *w_va, *i_va, trunk.address + TRUNK_STRIDE * at as u64, *o_va);
                    cmd.Dispatch(model.outputs.div_ceil(WIDE_GROUP), 1, 1);
                }
                global_barrier(
                    cmd,
                    D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                    D3D12_BARRIER_SYNC_ALL,
                    D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                    D3D12_BARRIER_ACCESS_COMMON,
                );
            })
        };
    });
    if ran {
        outcome::DISPATCHED.add(prepared.len() as u32);
        Ok(())
    } else {
        Err(Outcome::ListClosed)
    }
}

/// Summary line for the periodic native renderer log.
pub(crate) fn line() -> Option<String> {
    let [passes, jobs] = outcome::DISPATCHED.read();
    if passes == 0 && jobs == 0 {
        return None;
    }
    Some(format!("character graph fused: {jobs} jobs in {passes} passes (2 dispatches/job instead of 184)"))
}
