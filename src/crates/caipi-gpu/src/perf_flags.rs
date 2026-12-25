//! Environment-variable feature flags for GPU CPU-overhead optimizations.
//! Every optimization defaults to ON; set `<FLAG>=0` or `<FLAG>=off` to
//! disable it for A/B testing without rebuilding.

use std::sync::OnceLock;

#[inline]
pub(crate) fn env_bool(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = flag_on(std::env::var_os(var).as_deref());
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

/// Whether a flag's value leaves its optimization on: unset, or anything but
/// `0` / `off`. The value is trimmed first: `set CAIPI_OPT_COPY_BATCH=0 ` in a
/// `.cmd` keeps the space, and the switch must still turn the path off.
fn flag_on(value: Option<&std::ffi::OsStr>) -> bool {
    value
        .and_then(|v| v.to_str())
        .map(str::trim)
        .is_none_or(|v| v != "0" && !v.eq_ignore_ascii_case("off"))
}

/// A whole number from `var`, clamped to `least..=most`; `default` when unset or not a number.
/// Logged once, like [`env_bool`]'s switches.
pub(crate) fn env_count(cell: &OnceLock<u64>, var: &str, label: &str, default: u64, least: u64, most: u64) -> u64 {
    *cell.get_or_init(|| {
        let asked = std::env::var(var).ok().and_then(|v| v.trim().parse::<u64>().ok());
        let n = asked.map_or(default, |n| n.clamp(least, most));
        tracing::info!(n, default, "perf: {label} ({var})");
        n
    })
}

#[inline]
pub(crate) fn fast_heap_tables() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_FAST_HEAP_TABLES", "fast heap table cache")
}

/// `CAIPI_SUBMIT_LEAN`: a submission makes fewer calls to the graphics queue:
/// the card's clock goes by the submission's own fence instead of a signal
/// of its own behind every send (`crate::host`'s `CARD_CLOCK_US`), and the
/// uploads into title texture objects go in the submission's call instead
/// of one of their own (`Host::object_send`).
#[inline]
pub(crate) fn submit_lean() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_SUBMIT_LEAN", "fewer queue calls a submission")
}

/// `CAIPI_COPY_HEAPS`: with `CAIPI_BUFOBJ_MAPPED`, the copies are cut from heaps
/// of ours (`crate::heaps`, `Kind::CardCopies`) instead of each a committed
/// buffer: making and letting go of one is no trip through the kernel.
#[inline]
pub(crate) fn copy_heaps() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_COPY_HEAPS", "buffer objects' copies cut from heaps")
}

/// `CAIPI_HEAP_HOLD`: the list that runs the frame's pass over the buffer
/// views shaders pick by index holds their copies all at once
/// (`crate::draw`'s `HeldCopies`) instead of one by one.
pub(crate) fn heap_hold() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_HEAP_HOLD", "copies picked by index held all at once")
}

#[inline]
pub(crate) fn opt_copy_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_OPT_COPY_BATCH", "copy-upload batching & coalescing")
}

/// `CAIPI_EARLY_UPLOADS`: a submission's copy-queue uploads and their signal
/// go ahead of the texture events' copies (`Host::submit`).
#[inline]
pub(crate) fn early_uploads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_EARLY_UPLOADS", "copy-queue uploads ahead of the texture events' copies")
}

/// `CAIPI_STAGING_GPU_UPLOAD`: the upload arenas (`crate::staging`) in card
/// memory the CPU maps, where the host has it.
#[inline]
pub(crate) fn staging_gpu_upload() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_STAGING_GPU_UPLOAD", "upload arenas in card memory the CPU maps (GPU_UPLOAD)")
}

/// `CAIPI_FED_MAPPED=1` (or `on`; opt-in, unlike the flags above): the fed
/// graphics heap's card buffer in card memory the CPU maps
/// (`D3D12_HEAP_TYPE_GPU_UPLOAD`, Resizable BAR; `Shadow::fed_copy`), and
/// each announcement's bytes written there by the announcing thread
/// (`crate::heapfeed`, `write_mapped`) instead of into upload memory and
/// then by a copy on the copy queue that the next submission's queue
/// waits for. Where the host has no such memory the copies stay. Read
/// once, said once.
#[inline]
pub(crate) fn fed_mapped() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_FED_MAPPED");
        tracing::info!(on, "perf: the fed graphics heap in card memory the CPU maps (CAIPI_FED_MAPPED)");
        on
    })
}

/// `CAIPI_BUFOBJ_MAPPED=1` (or `on`; opt-in): buffer objects' copies and
/// taken buffers' copies that are no readback objects in card memory the
/// CPU maps (`D3D12_HEAP_TYPE_GPU_UPLOAD`, Resizable BAR; `crate::shadow`'s
/// `upload_mapped_for`), each upload (first use, a write lock's close, a use
/// under an open lock at a submission) written there by the CPU at that
/// event instead of into upload memory and then by a copy on the copy queue
/// that the next submission's queue waits for. Where the host has no such
/// memory, past 1 GiB of such copies or without room by the layer's budget,
/// the copies stay. No packing into shared heaps. Read once, said once.
#[inline]
pub(crate) fn bufobj_mapped() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_BUFOBJ_MAPPED");
        tracing::info!(
            on,
            "perf: buffer objects' and taken buffers' copies in card memory the CPU maps (CAIPI_BUFOBJ_MAPPED)"
        );
        on
    })
}

/// `CAIPI_PIECES_ON_GRAPHICS`: the pieces' bytes (`crate::pieces`) go up on
/// the graphics queue behind their chunks' mappings instead of on the copy
/// queue behind a wait for those mappings (`Host::pieces_up`).
#[inline]
pub(crate) fn pieces_on_graphics() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_PIECES_ON_GRAPHICS", "pieces' bytes up on the graphics queue behind their mappings")
}

#[inline]
pub(crate) fn opt_view_mirror() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_OPT_VIEW_MIRROR", "descriptor view mirror fast path")
}

#[inline]
pub(crate) fn opt_list_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_OPT_LIST_REUSE", "command-list reset/recycle fast path")
}

#[inline]
pub(crate) fn opt_release_held() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "CAIPI_OPT_RELEASE_HELD",
        "non-blocking release_held + bounded COM reaper",
    )
}

/// `CAIPI_OPT_RECORD_PRIORITY` (opt-in, unlike the flags above): 1 (`1` or
/// `on`) raises the title's recording threads to `THREAD_PRIORITY_HIGHEST`
/// (`crate::list`'s `recording_priority`); 2 (`ab`) switches that at every
/// frame-rate line, for a measurement in one run; 0 (unset or anything
/// else) leaves them as the title made them.
pub(crate) fn opt_record_priority() -> u8 {
    *RECORD_PRIORITY.get_or_init(|| {
        let mode = record_priority_mode(std::env::var("CAIPI_OPT_RECORD_PRIORITY").ok().as_deref());
        tracing::info!(mode, "perf: title recording threads at HIGHEST priority (CAIPI_OPT_RECORD_PRIORITY)");
        mode
    })
}

/// `CAIPI_XESS_JITTER=negate` (off): XeSS is given the title's jitter flipped, to look for a sign
/// slip (`crate::xess`). Read only once XeSS dispatches.
pub(crate) fn xess_negate_jitter() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("CAIPI_XESS_JITTER").is_ok_and(|v| v.trim().eq_ignore_ascii_case("negate")))
}

/// A number from `var` within `least..=most`; `default` when unset, not a number or not finite.
fn env_f32(var: &str, default: f32, least: f32, most: f32) -> f32 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .map_or(default, |v| v.clamp(least, most))
}

/// `CAIPI_FRAME_WARP_MAX_DEG` (1.9, 0.5..=15): the most Reflex 2 Frame Warp turns the picture, in
/// degrees (`crate::framewarp`). Below 2 the warp stays on `nvngx_latewarp.dll`'s single-pass
/// gather kernel. Read only while Frame Warp is on.
pub(crate) fn frame_warp_max_deg() -> f32 {
    static V: OnceLock<f32> = OnceLock::new();
    *V.get_or_init(|| env_f32("CAIPI_FRAME_WARP_MAX_DEG", 1.9, 0.5, 15.0))
}

/// `CAIPI_FRAME_WARP_INPUT_DELAY_MS` (0, 0..=50): Frame Warp uses the mouse as it was this long
/// before the present (a calmer warp in third person).
pub(crate) fn frame_warp_input_delay_ms() -> f32 {
    static V: OnceLock<f32> = OnceLock::new();
    *V.get_or_init(|| env_f32("CAIPI_FRAME_WARP_INPUT_DELAY_MS", 0.0, 0.0, 50.0))
}

/// `CAIPI_FRAME_WARP_TRACE=1` (off): a log line per warped present with the camera's numbers.
pub(crate) fn frame_warp_trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| caipi_core::switch::on("CAIPI_FRAME_WARP_TRACE"))
}
/// `CAIPI_OPT_RECORD_PRIORITY_OLD=1` (off): with written-down lists, the raise of
/// `CAIPI_OPT_RECORD_PRIORITY` made where it was before, on the threads of ours that replay the
/// title's resets (our translating threads to HIGHEST, above DirectStorage) rather than on the
/// title's recording threads at their reset. Only to compare.
pub(crate) fn opt_record_priority_old() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_OPT_RECORD_PRIORITY_OLD");
        if on {
            tracing::info!("perf: CAIPI_OPT_RECORD_PRIORITY raises the translating threads as before (CAIPI_OPT_RECORD_PRIORITY_OLD)");
        }
        on
    })
}

/// [`opt_record_priority`]'s mode, read once.
static RECORD_PRIORITY: OnceLock<u8> = OnceLock::new();

/// [`opt_record_priority`]'s mode if it has been read (at the first reset of
/// a title list), else 0, without reading it: a report line asks this and
/// says nothing of the setting before the title has recorded anything.
pub(crate) fn record_priority_if_read() -> u8 {
    RECORD_PRIORITY.get().copied().unwrap_or(0)
}

/// The mode a value of `CAIPI_OPT_RECORD_PRIORITY` asks for: see
/// [`opt_record_priority`].
fn record_priority_mode(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some(v) if v == "1" || v.eq_ignore_ascii_case("on") => 1,
        Some(v) if v.eq_ignore_ascii_case("ab") => 2,
        _ => 0,
    }
}

/// `CAIPI_OPT_FENCE_WAIT` (opt-in here): the
/// title's busy-wait on a fence value (+0x4FB0AD0, build 1.0.2.1) spins a
/// little and then sleeps in `WaitOnAddress`, woken by `fence::set`, instead
/// of spinning a core. Words as `caipi_core::switch`; read once.
pub fn opt_fence_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_OPT_FENCE_WAIT");
        tracing::info!(on, "perf: title fence wait sleeps on the address (CAIPI_OPT_FENCE_WAIT)");
        on
    })
}

/// `CAIPI_PIECES_WHOLE=1` (or `on`; opt-in): the large buffers of streamed
/// geometry's pieces (`crate::pieces`, 256 MiB each) are committed whole in
/// card memory on a card with at least 14 GiB of its own, instead of
/// reserved buffers whose 4 MiB chunks are mapped on the graphics queue as
/// pieces come and go (`crate::sparse`, `Class::Geometry`). No tile
/// mappings for geometry, so nothing waits behind them; each large buffer
/// holds its 256 MiB for the run. Read once, said once.
pub(crate) fn pieces_whole() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_PIECES_WHOLE");
        tracing::info!(on, "perf: streamed geometry's large buffers committed whole on >= 14 GiB cards (CAIPI_PIECES_WHOLE)");
        on
    })
}

/// `CAIPI_PIECES_GPU_UPLOAD=1` (or `on`; opt-in): the pieces' upload memory
/// (`crate::pieces`, the 32 MiB buffers their bytes go up from) in card
/// memory the CPU maps (`D3D12_HEAP_TYPE_GPU_UPLOAD`, Resizable BAR;
/// `Host::card_mapped_upload_buffer`), so the copies into the pieces read
/// the card's memory instead of the PC's over the bus. Nothing on the CPU
/// reads that memory. Read once, said once.
pub(crate) fn pieces_gpu_upload() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_PIECES_GPU_UPLOAD");
        tracing::info!(on, "perf: the pieces' upload memory in card memory the CPU maps (CAIPI_PIECES_GPU_UPLOAD)");
        on
    })
}

/// `CAIPI_DETILE_DEFER=1` (or `on`; opt-in): a loaded texture's detile
/// (`crate::mips::hand_out_loaded`) runs on a thread of the layer's
/// (`caipi-detile`) from a snapshot of its bytes instead of on the title's
/// placing thread, within a snapshot budget (an eighth of the free RAM and
/// commit headroom, at most 256 MiB; past it, on the placing thread as
/// before). The texture is shown at once and its bytes land some
/// submissions later: until then it draws empty.
/// Read once, said once.
pub(crate) fn detile_defer() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_DETILE_DEFER");
        tracing::info!(on, "perf: loaded textures detiled on the layer's detile thread, not the placing thread (CAIPI_DETILE_DEFER)");
        on
    })
}

/// `CAIPI_DETILE_GPU=1` (or `on`; opt-in): a streamed mip change's big
/// levels (single-slice, non-XOR 2D BC, at least 64 KiB, no CPU read, no
/// kept-texture check) are detiled by a compute pass on the card
/// (`crate::detile_gpu`) instead of by CPU writes into write-combined
/// upload memory: the storage worker copies the tiled bytes in order and
/// the mip handles' list dispatches the swizzle before its copy. Loaded
/// textures keep the CPU detile.
/// Read once, said once.
pub(crate) fn detile_gpu() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_DETILE_GPU");
        tracing::info!(on, "perf: big 2D BC mip levels detiled by a compute pass on the card (CAIPI_DETILE_GPU)");
        on
    })
}

/// `CAIPI_DETILE_BANDS=1` (or `on`; opt-in): a CPU detile of 16 MiB or more
/// of macro-tiled rows is split into up to 4 row bands, run by the asking
/// thread and up to 3 parked helpers at its priority, never above normal
/// (`crate::detile_bands`). Same bytes. Read once, said once.
pub(crate) fn detile_bands() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_DETILE_BANDS");
        tracing::info!(on, "perf: large detiles split into row bands on helper threads (CAIPI_DETILE_BANDS)");
        on
    })
}

/// `CAIPI_MIPS_WAVES=1` (or `on`; opt-in): the mip handles' list
/// (`Host::mips_send`) finds each op's texture through a map once it has
/// 96 of them instead of a scan per op, and gathers the transitions of
/// textures no earlier copy of the wave uses into one barrier call per
/// wave instead of one per op (`crate::host::emit_mips_waves`). Each
/// texture's states and copies keep their order. Read once, said once.
pub(crate) fn mips_waves() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_MIPS_WAVES");
        tracing::info!(on, "perf: mip handles' copies found by a map and their barriers in waves (CAIPI_MIPS_WAVES)");
        on
    })
}

/// `CAIPI_BLOB_INDEX=1` (or `on`; opt-in): the native Windows pipeline
/// blobs' folder is listed once when the store opens (up to 8 threads, at
/// the opener's priority at most) and "is this blob on disk?" asks that
/// index instead of one `fs::metadata` call per pipeline
/// (`crate::pipeline::blobs`); the listing keeps sizes only. Read once,
/// said once.
pub(crate) fn blob_index() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_BLOB_INDEX");
        tracing::info!(on, "perf: pipeline blobs on disk looked up in an index read at start (CAIPI_BLOB_INDEX)");
        on
    })
}

/// `CAIPI_BLOB_WRITERS=<1..4>` or `auto` (opt-in; unset, `0` or anything
/// else: 1, as before): how many threads write the pipeline blobs
/// (`crate::pipeline::blobs`), all below normal priority, each blob name
/// always to the same one. `auto`: a quarter of the logical processors,
/// 2 to 4. No byte cap and no priority raise. Read once, said once.
pub(crate) fn blob_writers() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| {
        let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
        let count = blob_writers_asked(std::env::var("CAIPI_BLOB_WRITERS").ok().as_deref(), logical);
        tracing::info!(count, "perf: pipeline blob writer threads (CAIPI_BLOB_WRITERS)");
        count
    })
}

/// [`blob_writers`] for `value`, on `logical` processors.
fn blob_writers_asked(value: Option<&str>, logical: usize) -> usize {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("auto") || v.eq_ignore_ascii_case("on") => (logical / 4).clamp(2, 4),
        Some(v) => v.parse::<usize>().map_or(1, |n| n.clamp(1, 4)),
        None => 1,
    }
}

/// `CAIPI_SHADER_INDEX_PARALLEL=1` (or `on`; opt-in): at start, the stored
/// shader containers of the list of earlier creations are hashed on up to
/// 8 threads (at the reading thread's priority at most) instead of one
/// (`crate::pipeline::created::ListedShaders`). Same index. Read once,
/// said once.
pub(crate) fn shader_index_parallel() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_SHADER_INDEX_PARALLEL");
        tracing::info!(on, "perf: stored shaders hashed on several threads at start (CAIPI_SHADER_INDEX_PARALLEL)");
        on
    })
}

/// `CAIPI_MIPS_TRIM_ONCE`: the mip store's look at the card's memory
/// (`crate::mips::submission`) at the first submission of a title frame
/// only, not at every one; later ones in the frame skip the handles' lock.
/// Exact: the card is asked once a frame anyway and each keep trims at
/// once. On unless `0` / `off`.
pub(crate) fn mips_trim_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_MIPS_TRIM_ONCE", "mip store trimmed at the first submission of a frame only")
}

/// `CAIPI_MIN_CONSTANTS=1` (opt-in): in `Sent::constants`, emit only the
/// `[first_diff..=last_diff]` dword span when updating an already-bound root
/// constant block instead of re-sending every dword.
#[inline]
pub(crate) fn min_constants() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_MIN_CONSTANTS");
        tracing::info!(on, "perf: root constants sent as changed dword span only (CAIPI_MIN_CONSTANTS)");
        on
    })
}

/// `CAIPI_CLEAN_SYNC_COPY=1` (opt-in): strip `SYNC_COPY | ACCESS_COPY_SOURCE`
/// from `SHADER_RESOURCE` enhanced barriers on textures that the layer never
/// copies without explicit bracketing (multi-mip/array/static textures, and
/// non-depth targets when frame generation and neural rendering are off),
/// avoiding ~200 unnecessary copy-engine sync stalls per frame.
#[inline]
pub(crate) fn clean_sync_copy() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_CLEAN_SYNC_COPY");
        tracing::info!(on, "perf: strip unneeded SYNC_COPY from SHADER_RESOURCE barriers (CAIPI_CLEAN_SYNC_COPY)");
        on
    })
}

/// `CAIPI_RT_UPDATE_EVERY=<n>` (1..=4, default 1 = every frame): skip dynamic
/// bottom-level RT structure refits (and their decode/position copies) on
/// frames where `(frame ^ hash(dest)) % n != 0` when no compacted-size post-build
/// query is attached. `2` halves dynamic BLAS refit GPU/CPU cost at the expense
/// of 1-frame lag on animated characters/foliage in RT shadows & reflections.
#[inline]
pub(crate) fn rt_update_every() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    env_count(
        &N,
        "CAIPI_RT_UPDATE_EVERY",
        "dynamic BLAS refit interval in frames (1 = every frame)",
        1,
        1,
        4,
    )
}

/// `CAIPI_RT_TLAS_EVERY=<n>` (1..=4, default 1 = off): a top level's instances are taken again
/// (the instances pass and a full build) only every `n` frames per structure, or sooner when
/// they name other bottom levels or other indices; in between the standing top level is kept,
/// updated in place over the instances it was built from where a bottom level was written
/// since (`crate::rt`, `tlas_plan`). Moving instances lag up to `n - 1` frames in RT.
#[inline]
pub(crate) fn rt_tlas_every() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    env_count(&N, "CAIPI_RT_TLAS_EVERY", "top-level instances taken again every n frames (1 = every build)", 1, 1, 4)
}

/// `CAIPI_RT_INSTANCE_CULL=<ratio>` (0 = off, else 0.0005..=0.05): an instance whose bounding
/// radius in the world is below `ratio` times its distance from the camera is left out of the
/// top level (inactive: mask 0 and no bottom level, its index kept), where the bottom level's
/// bounds are known (`crate::rt`, the culling instances pass).
#[inline]
pub(crate) fn rt_instance_cull() -> f32 {
    static V: OnceLock<f32> = OnceLock::new();
    *V.get_or_init(|| {
        let v = env_f32("CAIPI_RT_INSTANCE_CULL", 0.0, 0.0, 0.05);
        let v = if v > 0.0 { v.max(0.0005) } else { 0.0 };
        tracing::info!(ratio = v, "perf: small or far instances left out of top levels (CAIPI_RT_INSTANCE_CULL, 0 = off)");
        v
    })
}

/// `CAIPI_RT_INSTANCE_CULL_TRIS=<n>` (default 64, 1..=1024): the most triangles a bottom level may
/// have for [`rt_instance_cull`] to read its bounds (each instance of it reads 3n positions).
#[inline]
pub(crate) fn rt_instance_cull_tris() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    env_count(&N, "CAIPI_RT_INSTANCE_CULL_TRIS", "most triangles of a bottom level the instance cull reads", 64, 1, 1024)
}

/// `CAIPI_RT_FAST_BUILD=tlas` (or `1` / `on`, opt-in): swap `PREFER_FAST_TRACE`
/// for `PREFER_FAST_BUILD` on top-level RT acceleration structure (TLAS) builds.
#[inline]
pub(crate) fn rt_fast_build_tlas() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("CAIPI_RT_FAST_BUILD").ok().is_some_and(|v| {
            let t = v.trim();
            t.eq_ignore_ascii_case("tlas") || t == "1" || t.eq_ignore_ascii_case("on")
        });
        tracing::info!(on, "perf: TLAS builds prefer fast-build over fast-trace (CAIPI_RT_FAST_BUILD)");
        on
    })
}

/// `CAIPI_RT_PARALLEL=1` (opt-in): when consecutive BLAS builds in one
/// batch only conflict on overlapping title scratch memory (disjoint
/// destinations), give the conflicting build a private slice from host scratch
/// so the intra-batch UAV barrier is eliminated.
#[inline]
pub(crate) fn rt_parallel() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_RT_PARALLEL");
        tracing::info!(on, "perf: parallel BLAS builds via private host scratch slices (CAIPI_RT_PARALLEL)");
        on
    })
}

/// `CAIPI_SKIP_R2R_BARRIERS=1` (opt-in, NVIDIA risky): drop title global buffer
/// barriers where both before and after access masks are read-only and no
/// indirect argument is ordered. Risk: rare 1-frame flicker if a transitive
/// read chain was relying on an earlier flush.
#[inline]
pub(crate) fn skip_r2r_barriers() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_SKIP_R2R_BARRIERS");
        tracing::info!(on, "perf: skip read-to-read global buffer barriers (CAIPI_SKIP_R2R_BARRIERS)");
        on
    })
}

/// `CAIPI_TEX_GPU_UPLOAD=1` (opt-in): place texture/mip/video upload arenas in
/// CPU-mapped card memory (`D3D12_HEAP_TYPE_GPU_UPLOAD`, ReBAR) when available.
#[inline]
pub(crate) fn tex_gpu_upload() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_TEX_GPU_UPLOAD");
        tracing::info!(on, "perf: texture/mip/video upload arenas in card memory (CAIPI_TEX_GPU_UPLOAD)");
        on
    })
}

/// `CAIPI_VB_IB_DEDUP=1` (opt-in, CPU risky): skip invalidating bound vertex/index
/// input buffers when the title sets identical view descriptors again.
#[inline]
pub(crate) fn vb_ib_dedup() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_VB_IB_DEDUP");
        tracing::info!(on, "perf: deduplicate unchanged vertex/index buffer binds (CAIPI_VB_IB_DEDUP)");
        on
    })
}

/// `CAIPI_RTV_DEDUP=1` (opt-in, CPU risky): skip `targets_viewed` + `OMSetRenderTargets`
/// when render target & depth handles and resolved views match what is already bound.
#[inline]
pub(crate) fn rtv_dedup() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_RTV_DEDUP");
        tracing::info!(on, "perf: deduplicate unchanged OMSetRenderTargets calls (CAIPI_RTV_DEDUP)");
        on
    })
}

/// `CAIPI_RT_REUSE=1` (opt-in, GPU risky): promote same-shape full BLAS rebuilds
/// at the same address to in-place `PERFORM_UPDATE` refits (forcing a real full
/// rebuild every 240 frames).
#[inline]
pub(crate) fn rt_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_RT_REUSE");
        tracing::info!(on, "perf: promote same-shape full BLAS rebuilds to refits (CAIPI_RT_REUSE)");
        on
    })
}

/// `CAIPI_RT_SIG_FIX` (on unless `=0`): the update shortcut of `rt::built` takes the
/// geometry signature as `record_jobs` does (transforms placed), so compacted bottom levels
/// with transforms are updated in place again instead of being refused and dropped from
/// ray tracing; and an update sized by the shortcut is refused, not built in full, when it
/// can no longer be done in place. `=0` is Lote 8's behaviour.
#[inline]
pub(crate) fn rt_sig_fix() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("CAIPI_RT_SIG_FIX").is_none() || caipi_core::switch::on("CAIPI_RT_SIG_FIX");
        tracing::info!(on, "perf: ray tracing updates checked by the signature they are recorded with (CAIPI_RT_SIG_FIX)");
        on
    })
}

/// `CAIPI_RT_BUILD_BOUND` (on unless `=0`): a ray-tracing
/// build into a block is refused where it would write past the range the title gave its
/// destination, with or without a span (`crate::rt` `record_jobs`). With whole structure
/// memory (`CAIPI_RT_WHOLE`) there is no span, and an update made a full build wrote over the
/// structures packed after it (NVIDIA Xid 13/109, TDR). `=0`: the span alone bounds it, as
/// before.
#[inline]
pub(crate) fn rt_build_bound() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("CAIPI_RT_BUILD_BOUND").is_none() || caipi_core::switch::on("CAIPI_RT_BUILD_BOUND");
        tracing::info!(on, "perf: ray-tracing builds bounded by the range the title gave them (CAIPI_RT_BUILD_BOUND)");
        on
    })
}

/// `CAIPI_STREAM_ROOM` (on unless `=0`):
/// the automatic stream budget of a card under 10 GiB is the room (the smaller of the card's
/// budget and its memory) less 4 GiB, at least 2400 MiB, in place of a third of the room; and
/// a category budget of the title's under 64 MiB keeps the title's own when the pool's is
/// lowered (`crate::pager`). Cards of 10 GiB or more are not lowered either way. `=0`: the
/// third, every category lowered in the pool's ratio, as before.
#[inline]
pub(crate) fn stream_room() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("CAIPI_STREAM_ROOM").is_none() || caipi_core::switch::on("CAIPI_STREAM_ROOM");
        tracing::info!(on, "perf: stream budget of a small card from its room, small categories kept (CAIPI_STREAM_ROOM)");
        on
    })
}

/// `CAIPI_GEOMETRY_TILE_HEAPS` (on unless `=0`): the 4 MiB
/// chunks of streamed geometry's reserved buffers (`crate::sparse`) take their memory from
/// heaps of 4 MiB of their own (`crate::heaps` `Kind::CardGeometry`) instead of the 128 MiB
/// card heaps, which one surviving chunk kept whole. Only where geometry is reserved (cards
/// under 14 GiB, or without `CAIPI_PIECES_WHOLE`, with tiled resources tier 2). `=0`: the card
/// heaps, as before.
#[inline]
pub(crate) fn geometry_tile_heaps() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("CAIPI_GEOMETRY_TILE_HEAPS").is_none() || caipi_core::switch::on("CAIPI_GEOMETRY_TILE_HEAPS");
        tracing::info!(on, "perf: streamed geometry's chunks in 4 MiB heaps of their own (CAIPI_GEOMETRY_TILE_HEAPS)");
        on
    })
}

/// `CAIPI_ALIAS_ZERO` (on unless `=0`): where the alias
/// pool's host copies share memory (`crate::poolheap`, a card under 10 GiB), a pooled texture
/// the title takes out of the undefined layout with discard for its shaders is given zeros
/// (`crate::barriers` `zero_textures`): a clear for a render target, and one with unordered
/// access alone is made with the render target flag so that it is cleared too, not filled by a
/// copy of zeros. Fixes the green/red fringes along water and the coloured blocks in Focus.
/// `=0`: as before (nothing is given zeros, no flag added). Read only where the pool shares.
#[inline]
pub(crate) fn alias_zero() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("CAIPI_ALIAS_ZERO").is_none() || caipi_core::switch::on("CAIPI_ALIAS_ZERO");
        tracing::info!(on, "perf: pooled textures discarded for shaders given zeros (CAIPI_ALIAS_ZERO)");
        on
    })
}

/// `CAIPI_ALIAS_SHARE_BY_NEED` (on unless `=0`): on a
/// discrete NVIDIA card on Windows whose budget is from 10 to under 16 GiB, a placement of the
/// alias pool shares memory where its members would take over a fifth of the budget with
/// memory of their own each (`crate::cardmem::share_pool_of`). Needs `CAIPI_ALIAS_ZERO` on (the
/// zeros keep the fringes away). A card of 16 GiB or more of budget never shares by need. `=0`:
/// by the budget alone (under 10 GiB), as before.
#[inline]
pub(crate) fn alias_share_by_need() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("CAIPI_ALIAS_SHARE_BY_NEED").is_none() || caipi_core::switch::on("CAIPI_ALIAS_SHARE_BY_NEED");
        tracing::info!(on, "perf: the alias pool shared by its need on a 10-16 GiB NVIDIA card (CAIPI_ALIAS_SHARE_BY_NEED)");
        on
    })
}

/// `CAIPI_BYTE_VIEWS_CACHE` (on unless `=0`): a list makes the host slot of a view named by
/// its bytes' place (`draw`'s `view_entry`) once per view of a texture object and reuses it
/// at its later binds; what makes the view readable (`readable`: the use's note, an alias's
/// copy, the layer's texture state, the declaration of shader writes) still runs at every
/// use. `=0`: a slot made at every bind, as before the cache.
#[inline]
pub(crate) fn byte_views_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_BYTE_VIEWS_CACHE", "a list's slots of views named by their bytes reused, made readable at every use")
}

/// `CAIPI_RT_PREBUILD_MEMO` (on unless `=0`; `=check` verifies): the host device's
/// ray-tracing prebuilds (`rt::prebuild_info`, the title's prebuilds and the builds'
/// sizing) answered from a memo keyed on every input field but the GPU addresses
/// (only whether each is null), which D3D12's prebuild does not read. `=check` asks
/// the device again for the first 1000 answers from the memo and counts any that
/// differ. 0 off, 1 on, 2 check.
#[inline]
pub(crate) fn rt_prebuild_memo() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("CAIPI_RT_PREBUILD_MEMO").ok();
        let mode = match value.as_deref().map(str::trim) {
            None => 1,
            Some(v) if v.eq_ignore_ascii_case("check") => 2,
            Some(_) => u8::from(caipi_core::switch::on("CAIPI_RT_PREBUILD_MEMO")),
        };
        tracing::info!(mode, "perf: ray tracing prebuilds answered from a memo of their inputs (CAIPI_RT_PREBUILD_MEMO; 0 off, 1 on, 2 check)");
        mode
    })
}

/// `CAIPI_RT_MERGE_BARRIERS` (on unless `=0`): in a host ray-tracing build call
/// (`rt::record_jobs`) the pool's barrier before an instance pass is recorded once
/// per call (again only before a pass whose array overlaps one written since), the
/// passes' barriers go in one call with the builds' first, and the post-build
/// buffer's move to a copy source with the builds' last: the same barriers where
/// nothing is recorded between them.
#[inline]
pub(crate) fn rt_merge_barriers() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("CAIPI_RT_MERGE_BARRIERS").is_none() || caipi_core::switch::on("CAIPI_RT_MERGE_BARRIERS");
        tracing::info!(on, "perf: ray tracing build calls record their barriers merged (CAIPI_RT_MERGE_BARRIERS)");
        on
    })
}

/// `CAIPI_RT_REHYDRATE_MINMEM` (off unless `=1`): host ray-tracing rehydrates keep the
/// title's `MINIMIZE_MEMORY` build flag (0x10; the log's rehydrate flags 0x14). Off,
/// the default, a rehydrate that takes no updates is built without it: faster builds
/// and traversal for more of the card's memory (the structure's range is the host's,
/// the title is told no size of it). `=1` is the title's flags as before.
#[inline]
pub(crate) fn rt_rehydrate_minmem() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_RT_REHYDRATE_MINMEM");
        tracing::info!(on, "perf: ray tracing rehydrates keep the title's minimize-memory flag (CAIPI_RT_REHYDRATE_MINMEM)");
        on
    })
}

/// `CAIPI_RT_TLAS_DEDUP=1` (opt-in): a top-level build provably identical to the last
/// at its destination (`rt::top_repeat`: the same instances' copy and address, count,
/// flags, bottom-level table and array, no bottom level written since, recorded on
/// the same list with no reset, title copy or host work between, no shader write of
/// the instances declared since nor in flight) is not recorded: the structure there
/// is its result. Off, such builds are only counted (the per-frame ray tracing line).
#[inline]
pub(crate) fn rt_tlas_dedup() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_RT_TLAS_DEDUP");
        tracing::info!(on, "perf: ray tracing top levels identical to the last at their destination not built again (CAIPI_RT_TLAS_DEDUP)");
        on
    })
}

/// `CAIPI_RT_DEFER_RECORD=1` (off by default; high risk): on a list whose calls are written
/// down (`CAIPI_DEFER_LISTS=1`), a ray tracing build call is planned on the title's thread at
/// the call, as before (the structure map, placement, sizes), and its recording (the passes'
/// dispatches, the barriers and the driver's builds) is written down in the list's stream, to
/// be made by the thread that translates it, in the list's order (`crate::rt`, `Rec`).
pub(crate) fn rt_defer_record() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_RT_DEFER_RECORD");
        tracing::info!(
            on,
            "perf: ray tracing build calls planned at the call, recorded by the thread that translates the list \
             (CAIPI_RT_DEFER_RECORD; only with CAIPI_DEFER_LISTS=1)"
        );
        on
    })
}

/// `CAIPI_RT_DEFER_COPY=1` (off by default): as [`rt_defer_record`] for the title's ray tracing
/// structure copies (compaction and clone): the map, positions and slots at the call, the
/// commands (barriers, the driver's copy, the position copy) written down in the list's stream,
/// made by the thread that translates it in the list's order (`crate::rt`, `plan_copy`). The
/// title's thread no longer waits for the list to be translated up to the copy.
pub(crate) fn rt_defer_copy() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_RT_DEFER_COPY");
        tracing::info!(
            on,
            "perf: ray tracing structure copies planned at the call, recorded by the thread that translates the list \
             (CAIPI_RT_DEFER_COPY; only with CAIPI_DEFER_LISTS=1)"
        );
        on
    })
}

/// `CAIPI_SKIP_UAV_BARRIERS=1` (opt-in, GPU high risk): drop non-indirect pure
/// UAV-to-UAV global barriers. High risk of tile corruption or flicker.
#[inline]
pub(crate) fn skip_uav_barriers() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_SKIP_UAV_BARRIERS");
        tracing::info!(on, "perf: skip non-indirect UAV-to-UAV global barriers (CAIPI_SKIP_UAV_BARRIERS)");
        on
    })
}

/// `CAIPI_COPYBACK_ONCE=1` (opt-in, GPU/CPU medium risk): run `copyback::behind`
/// at most once per title frame instead of behind every mid-frame submission.
#[inline]
pub(crate) fn copyback_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_COPYBACK_ONCE");
        tracing::info!(on, "perf: copy-backs run at most once per frame (CAIPI_COPYBACK_ONCE)");
        on
    })
}

/// `CAIPI_SKIP_TWIN_IN=1` (opt-in, GPU medium risk): skip depth->twin copy when
/// no depth write occurred on the list since the last twin->depth copy.
#[inline]
pub(crate) fn skip_twin_in() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_SKIP_TWIN_IN");
        tracing::info!(on, "perf: skip redundant depth-to-twin copies (CAIPI_SKIP_TWIN_IN)");
        on
    })
}

/// `CAIPI_SUBMIT_AHEAD=1` (opt-in, CPU high risk): offload detached late graphics
/// submissions onto a dedicated HIGHEST-priority worker thread (`caipi-submit`),
/// draining cleanly before presents and synchronous settles.
#[inline]
pub(crate) fn submit_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_SUBMIT_AHEAD");
        tracing::info!(on, "perf: async submit worker thread for late submissions (CAIPI_SUBMIT_AHEAD)");
        on
    })
}

/// `CAIPI_NARROW_INDIRECT_BARRIER=1` (opt-in): skip widening every
/// `SYNC_EXECUTE_INDIRECT` barrier to `SYNC_COMPUTE_SHADING` in `barriers::Read::widen`,
/// emitting a targeted `ClampBefore` barrier only when an indirect clamp/split
/// compute shader actually runs.
#[inline]
pub(crate) fn narrow_indirect_barrier() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_NARROW_INDIRECT_BARRIER");
        tracing::info!(on, "perf: narrow execute-indirect barriers to clamped dispatches only (CAIPI_NARROW_INDIRECT_BARRIER)");
        on
    })
}

/// `CAIPI_ASYNC_CARD=1` (opt-in): give Graphics and Compute queues separate
/// `CardInflight` ticket/slot rings so `meet()` only serializes them when
/// they touch the same card buffer, unlocking true async compute overlap.
#[inline]
pub(crate) fn async_card() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_ASYNC_CARD");
        tracing::info!(on, "perf: per-queue card-copy rings for async graphics/compute overlap (CAIPI_ASYNC_CARD)");
        on
    })
}

/// `CAIPI_RT_VRAM_TABLE` (default ON; `0`/`off` disables): keep the sorted BLAS
/// lookup table + offsets in persistent VRAM (`GPU_UPLOAD` ReBAR, with `UPLOAD`
/// fallback) per `Live` generation instead of copying into scratch per TLAS.
#[inline]
pub(crate) fn rt_vram_table() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_RT_VRAM_TABLE", "VRAM-cached RT BLAS lookup table per Live generation")
}

/// `CAIPI_THIN_EXTERNAL_STATS` (on unless `=0`): with calls written down
/// (`CAIPI_DEFER_LISTS=1`), the title's threads' calls of `list::thin::for_external`
/// (a method not written down, an upscaler's evaluation, a ray tracing build) are
/// counted by the place that made them, with how often the stream was not yet
/// translated there and how long the thread waited for it: a line every ~5 s
/// (`list::thin::external_line`). A counter: nothing else changes.
#[inline]
pub(crate) fn thin_external_stats() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_THIN_EXTERNAL_STATS", "the title threads' waits for translation counted by call site, a line every ~5 s")
}

/// `CAIPI_DEFER_WAKE_CLOSE` (on unless `=0`): a translated chunk wakes the threads
/// waiting on its recording only when one of them waits for the stream so far (a
/// title thread in `for_external`), or when the chunk was the recording's close and
/// one waits for its end (the submitting thread): a submission no longer wakes at
/// every chunk of a list it waits for, only to look again and sleep. Waiters count
/// themselves under the recording's lock, and their waits stay timed (2 ms, 1 ms).
/// (`Inner::needs_wake`.) `=0`: as `CAIPI_DEFER_NOTIFY_WAITERS` says.
#[inline]
pub(crate) fn defer_wake_close() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_DEFER_WAKE_CLOSE", "a submission waiting for a translation is woken only at its close")
}

/// `CAIPI_DEFER_CHUNK=<words>`: the words after which a written-down list's stream is
/// handed to the translating threads (`list::thin`). Default 384, the best of 128,
/// 384, 1024 and 4096 at a heavy spot in round 7, before the pins, the threads' own
/// streams, the lock hoist and the LPT. Smaller: translation starts sooner and the
/// tail after a list's close is shorter, for more hand-overs (each a recording lock,
/// a look at the queue and a wake); larger: the other way. Anything outside
/// [`DEFER_CHUNK_LEAST`]..=[`DEFER_CHUNK_MOST`] is clamped, and what is not a number
/// is the default, each with a warning. Read once.
pub(crate) fn defer_chunk() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        let value = std::env::var("CAIPI_DEFER_CHUNK").ok();
        let (n, valid) = defer_chunk_asked(value.as_deref());
        if !valid {
            tracing::warn!(
                value = value.as_deref().unwrap_or(""),
                n,
                least = DEFER_CHUNK_LEAST,
                most = DEFER_CHUNK_MOST,
                "perf: CAIPI_DEFER_CHUNK is not a number of words in range; using n"
            );
        }
        tracing::info!(n, default = DEFER_CHUNK_DEFAULT, "perf: words after which a written-down list stream is handed over (CAIPI_DEFER_CHUNK)");
        n
    })
}

/// [`defer_chunk`]'s default, least and most.
pub(crate) const DEFER_CHUNK_DEFAULT: usize = 384;
pub(crate) const DEFER_CHUNK_LEAST: usize = 64;
pub(crate) const DEFER_CHUNK_MOST: usize = 8192;

/// The words `CAIPI_DEFER_CHUNK`'s `value` asks for, and whether it was a number in
/// range (else clamped, or the default).
fn defer_chunk_asked(value: Option<&str>) -> (usize, bool) {
    match value.map(str::trim) {
        None | Some("") => (DEFER_CHUNK_DEFAULT, true),
        Some(v) => match v.parse::<usize>() {
            Ok(n) if (DEFER_CHUNK_LEAST..=DEFER_CHUNK_MOST).contains(&n) => (n, true),
            Ok(n) => (n.clamp(DEFER_CHUNK_LEAST, DEFER_CHUNK_MOST), false),
            Err(_) => (DEFER_CHUNK_DEFAULT, false),
        },
    }
}

/// `CAIPI_THIN_READY` (default `lockfree`; `mutex`, `0` or `off`: as before): the
/// deferred lists' queue of recordings waiting for a translating thread
/// (`list::thin`) without its global `Mutex<VecDeque>` and `Condvar`: lock-free rings
/// (one for the recordings a blocked submission waits for, taken first), and parked
/// threads on `WaitOnAddress`, woken one per push only when one is parked, and timed
/// all the same. A waiting thread takes a recording by its own flag instead of a
/// look through the queue under the lock. Read once, at start.
pub(crate) fn thin_ready_lockfree() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = thin_ready_mode(std::env::var("CAIPI_THIN_READY").ok().as_deref());
        tracing::info!(on, "perf: the deferred lists' ready queue without its global lock (CAIPI_THIN_READY=lockfree; =mutex as before)");
        on
    })
}

/// Whether `CAIPI_THIN_READY`'s `value` leaves the queue lock-free: all but `mutex`,
/// `0` and `off`.
fn thin_ready_mode(value: Option<&str>) -> bool {
    value.map(str::trim).is_none_or(|v| !(v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("mutex")))
}

/// `CAIPI_XEFG_UI_COMPOSITION` (default on; `=0` off): with XeSS frame
/// generation (`crate::xefg`), the title's interface is laid over the
/// generated frames from the back buffer where the layer has the frame's
/// colour without it (`crate::hudless`), as the layer's own generators
/// keep it out; off, Intel's model generates the interface with the rest.
/// Read when Intel's swap chain is made.
pub(crate) fn xefg_ui_composition() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_XEFG_UI_COMPOSITION", "XeSS frame generation: interface laid over the generated frames")
}

/// `CAIPI_PRESENT_FIT_DIRECT` (default on; `=0` off): with `CAIPI_PRESENT_FIT`, a
/// picture larger than the monitor is no reason to keep the window from the
/// screen itself (tearing off, and a borderless window one line short so that
/// Windows composes it): its back buffers are the screen's size already.
pub(crate) fn present_fit_direct() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_PRESENT_FIT_DIRECT", "a picture shrunk to the screen goes to it directly, not by way of the desktop's compositor")
}

/// `CAIPI_COMPOSITOR_AWAKE` (default on; `=0` off): `crate::awake`.
pub(crate) fn compositor_awake() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_COMPOSITOR_AWAKE", "the desktop's compositor is kept awake while the window shows pictures")
}

/// `CAIPI_XEFG_FRAME_TIME` (default on; `=0` off): XeSS frame generation
/// (`crate::xefg`) is told the time between the title's presents
/// (`frameRenderTime`, smoothed), which Intel's pacer on cards other than
/// Intel's checks its pacing against; off, 0 ("not available").
pub(crate) fn xefg_frame_time() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "CAIPI_XEFG_FRAME_TIME", "XeSS frame generation: told the title's frame time")
}

/// `CAIPI_SKIP_EMPTY_LISTS=1` (opt-in): skip empty/state-only thin lists before translation
/// and skip truly empty `HostList`s before `ExecuteCommandLists`.
#[inline]
pub(crate) fn skip_empty_lists() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_SKIP_EMPTY_LISTS");
        tracing::info!(on, "perf: skip empty/state-only command lists (CAIPI_SKIP_EMPTY_LISTS)");
        on
    })
}

/// `CAIPI_FED_LOCKLESS=1` (opt-in): lockless `heapfeed::write_mapped` without per-4KiB stripe locks.
#[inline]
pub(crate) fn fed_lockless() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_FED_LOCKLESS");
        tracing::info!(on, "perf: lockless heapfeed::write_mapped without per-page mutexes (CAIPI_FED_LOCKLESS)");
        on
    })
}

/// `CAIPI_HEAP_NOT_ZEROED=1` (opt-in): pass `D3D12_HEAP_FLAG_CREATE_NOT_ZEROED` to layer heaps.
#[inline]
pub(crate) fn heap_not_zeroed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_HEAP_NOT_ZEROED");
        tracing::info!(on, "perf: D3D12_HEAP_FLAG_CREATE_NOT_ZEROED on layer heaps (CAIPI_HEAP_NOT_ZEROED)");
        on
    })
}

/// `CAIPI_ROOT_STATIC_FLAGS=1` (opt-in): stage DENY_* flags and drop IA flag on Mesh root signatures.
#[inline]
pub(crate) fn root_static_flags() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_ROOT_STATIC_FLAGS");
        tracing::info!(on, "perf: root signature stage DENY flags + Mesh IA omission (CAIPI_ROOT_STATIC_FLAGS)");
        on
    })
}

/// `CAIPI_RT_TIERED_REFIT=1` (opt-in): size-tiered dynamic BLAS refit cadence.
#[inline]
pub(crate) fn rt_tiered_refit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_RT_TIERED_REFIT");
        tracing::info!(on, "perf: size-tiered dynamic BLAS refit cadence (CAIPI_RT_TIERED_REFIT)");
        on
    })
}

/// `CAIPI_RT_SKIP_REFIT_POS=1` (opt-in): skip `rt_pool` position copies on BLAS refits.
#[inline]
pub(crate) fn rt_skip_refit_pos() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_RT_SKIP_REFIT_POS");
        tracing::info!(on, "perf: skip rt_pool position copies on BLAS refit jobs (CAIPI_RT_SKIP_REFIT_POS)");
        on
    })
}

/// `CAIPI_GI_PROBE_THROTTLE=N` (opt-in, >=2): skip every Nth frame of the 3 GI probe-shading kernels.
#[inline]
pub(crate) fn gi_probe_throttle() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| {
        let n = std::env::var("CAIPI_GI_PROBE_THROTTLE")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&n| n >= 2)
            .unwrap_or(0);
        if n >= 2 {
            tracing::info!(n, "perf: GI probe shading throttled to 1/{n} frames (CAIPI_GI_PROBE_THROTTLE)");
        }
        n
    })
}
#[cfg(test)]
mod tests {
    use super::flag_on;
    use std::ffi::OsStr;

    #[test]
    fn unset_or_other_values_leave_the_optimization_on() {
        assert!(flag_on(None));
        assert!(flag_on(Some(OsStr::new("1"))));
        assert!(flag_on(Some(OsStr::new("on"))));
        assert!(flag_on(Some(OsStr::new(""))));
    }

    #[test]
    fn zero_or_off_turn_it_off_even_with_spaces() {
        for v in ["0", "off", "OFF", "Off", "0 ", " 0", "off ", "\t0\r\n"] {
            assert!(
                !flag_on(Some(OsStr::new(v))),
                "{v:?} should turn the flag off"
            );
        }
    }

    #[test]
    fn one_blob_writer_unless_more_are_asked_for() {
        use super::blob_writers_asked;
        for (value, logical, count) in [
            (None, 16, 1),
            (Some(""), 16, 1),
            (Some("0"), 16, 1),
            (Some("off"), 16, 1),
            (Some("1"), 16, 1),
            (Some(" 3 "), 16, 3),
            (Some("4"), 16, 4),
            (Some("9"), 16, 4),
            (Some("auto"), 16, 4),
            (Some("ON"), 12, 3),
            (Some("auto"), 4, 2),
            (Some("auto"), 64, 4),
        ] {
            assert_eq!(blob_writers_asked(value, logical), count, "{value:?} on {logical}");
        }
    }

    #[test]
    fn a_chunk_out_of_range_is_clamped_and_a_word_is_the_default() {
        use super::defer_chunk_asked;
        for (value, words, valid) in [
            (None, 384, true),
            (Some(""), 384, true),
            (Some(" 256 "), 256, true),
            (Some("768\r\n"), 768, true),
            (Some("64"), 64, true),
            (Some("8192"), 8192, true),
            (Some("0"), 64, false),
            (Some("16"), 64, false),
            (Some("100000"), 8192, false),
            (Some("-1"), 384, false),
            (Some("big"), 384, false),
        ] {
            assert_eq!(defer_chunk_asked(value), (words, valid), "{value:?}");
        }
    }

    #[test]
    fn the_ready_queue_is_lock_free_unless_asked_for_the_mutex() {
        use super::thin_ready_mode;
        for (v, lockfree) in [
            (None, true),
            (Some(""), true),
            (Some("lockfree"), true),
            (Some("1"), true),
            (Some("mutex"), false),
            (Some(" MUTEX\r\n"), false),
            (Some("0"), false),
            (Some("off"), false),
        ] {
            assert_eq!(thin_ready_mode(v), lockfree, "{v:?}");
        }
    }

    #[test]
    fn record_priority_is_opt_in() {
        use super::record_priority_mode;
        for (v, mode) in [
            (None, 0),
            (Some(""), 0),
            (Some("0"), 0),
            (Some("off"), 0),
            (Some("yes"), 0),
            (Some("1"), 1),
            (Some(" on "), 1),
            (Some("ON"), 1),
            (Some("ab"), 2),
            (Some("AB\r\n"), 2),
        ] {
            assert_eq!(record_priority_mode(v), mode, "{v:?}");
        }
    }
}
