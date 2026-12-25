//! The warm manifest: for each title pipeline made in an earlier run of the
//! same build, the name of its blob on disk (`super::blobs::name`), so that a
//! start after the first passes over a pipeline made only for its blob
//! (`super::make`, `Pending::make`) without translating its shaders or
//! describing its host pipeline (`HostPipeline::new`) to learn that name.
//!
//! A blob's name is a hash of the host description, which follows from the
//! title pipeline's key only for one build of everything between them: the
//! executable (translator, root signatures, the host's description of the
//! state), the translation's settings ([`translation_settings`]), the
//! shader replacements, the driver, the static samplers' places
//! (`super::samplers`), the host's D3D12 runtime and the environment's
//! switches. The file holds a hash of all of them ([`Parts`]); a file of
//! another identity is not read, and the next save writes it anew. A name
//! with this run's own sampler places is never kept ([`note`]). A pipeline
//! passed over by the manifest still has its blob checked on disk
//! (`super::blobs::on_disk`), so a missing or deleted blob is made as before.
//!
//! The file, `warm-manifest-v1.bin` beside the blobs: [`MAGIC`], the
//! identity (32 bytes), then records of 32 bytes: the title pipeline's key
//! and its blob's name, 16 bytes each (both are 32 hex digits). A torn last
//! record is ignored; of two records of one key the later wins. It is written
//! whole, to a temporary name renamed over it, by whoever saves the list of
//! creations (`super::blobs::save_created`), when something changed.
//!
//! `CAIPI_WARM_MANIFEST` (read as `caipi_core::switch::word_in` reads a word):
//! unset, empty, `1`, `on`, `true` or `yes` on; `0`, `off`, `false` or `no`
//! off; `verify` makes each pipeline the manifest would pass over anyway and
//! warns of an entry whose name differs. Any other value warns and is on. Off
//! with the blobs off (`CAIPI_PIPELINE_BLOBS=0`) or kept in process.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

const FILE: &str = "warm-manifest-v1.bin";
const MAGIC: &[u8; 8] = b"VICMAN01";
/// The first of the identity's parts: a change of the format or of what a
/// name follows from changes it.
const VERSION: &[u8] = b"warm-manifest-v1";
const IDENTITY: usize = 32;
const HEADER: usize = MAGIC.len() + IDENTITY;
const RECORD: usize = 32;

/// Variables of these names change nothing a blob's name follows from:
/// runtime knobs, logging and this switch itself.
const RUNTIME_ONLY: &[&str] = &[
    // The title's weather fixed in its code (`apps/caipi` weather.rs): nothing a blob follows from.
    "CAIPI_WEATHER_FIX",
    // Free-roam rain (`apps/caipi` rain.rs): title data, not how a pipeline is described or translated.
    "CAIPI_RAIN_FIX",
    // Where some render targets' memory comes from (`placedrt`): no
    // pipeline's description or translation follows from it.
    "CAIPI_COMMITTED_RT_PLACED_TEST",
    // All runtime only (no pipeline's description or translation follows
    // from them): indirect dispatch splitting, the title's frame record pool,
    // the pager's shared slots, the draw memos' buffer stamp, CPU mip-0 detiling
    // and the ray-tracing slab size.
    "CAIPI_SPLIT_SCATTERING",
    "CAIPI_RECORD_POOL",
    "CAIPI_PAGER_SLOT_REST",
    "CAIPI_BUFFER_SEQ_ISOLATE",
    "CAIPI_CPU_MIP0_ONCE",
    "CAIPI_RT_SLAB_2MB",
    "CAIPI_PRESENT_FIT",
    "CAIPI_SMALL_CARD",
    "CAIPI_SMALL_CARD_HEAPS",
    "CAIPI_CARD_POOL",
    "CAIPI_RESIDENCY_PRIORITY",
    "CAIPI_PRELOAD",
    "CAIPI_KEEP_GRAPHICS_PIPELINES",
    "CAIPI_KEEP_DRAWN_PIPELINES",
    "CAIPI_KEEP_WORLD_LOAD",
    "CAIPI_QUAD_PREWARM",
    "CAIPI_QUAD_VARIANT_WAIT",
    "CAIPI_PIPELINE_WAIT_MS",
    "CAIPI_PIPELINE_HOLD_PRIORITY",
    "CAIPI_PIPELINE_BLOBS_MEMORY_MB",
    "CAIPI_WORKER_STACK_MB",
    "CAIPI_LOG",
    "CAIPI_CARD_TIMES",
    // The pages the title's program and its memory lie on (caipi-loader
    // largecopy.rs, caipi-hle xmem.rs), and whether mods are loaded.
    "CAIPI_TITLE_LARGE_PAGES",
    "CAIPI_XMEM_64K_PAGES",
    "CAIPI_NO_MODS",
    // Names of programs for the card's time (`crate::cardzones::program`).
    "CAIPI_SHADER_NAMES",
    // The barrier audit and the program markers (`crate::audit`).
    "CAIPI_BARRIER_AUDIT",
    // Where stage 3 of the barrier census writes (`crate::audit::census::dag`).
    "CAIPI_FRAME_DAG_DIR",
    "CAIPI_MARKERS",
    // Title barriers left out before delay-tolerant programs (`crate::relax`).
    "CAIPI_BARRIER_RELAX",
    "CAIPI_BARRIER_RELAX_PROGRAMS",
    "CAIPI_BARRIER_RELAX_MORE",
    // Lote 20 runtime-only switches (no shader translation or pipeline blob change).
    "CAIPI_NARROW_COPY_BARRIER",
    "CAIPI_VRS_FORCE",
    "CAIPI_VRS_TIER2",
    "CAIPI_RT_TIERED_REFIT",
    "CAIPI_RT_SKIP_REFIT_POS",
    "CAIPI_GI_PROBE_THROTTLE",
    "CAIPI_CASCADE_EVERY",
    "CAIPI_CASCADE_HOLD_SIGN",
    "CAIPI_LOCAL_SHADOW_ALT",
    "CAIPI_HEAP_NOT_ZEROED",
    "CAIPI_SKIP_EMPTY_LISTS",
    "CAIPI_FED_LOCKLESS",
    "CAIPI_RAW_SHADOWS",
    "CAIPI_SUN_LEAF_SHADOWS",
    "CAIPI_INDIRECT_ADAPTIVE_SPLIT",
    "CAIPI_JOB_FUTEX_FAST",
    "CAIPI_SMT_SPLIT",
    "CAIPI_RENDER_HIGHEST",
    "CAIPI_XESS_ALLOW_TEARING",
    // Direct guest CPU patches of the engine (`apps/caipi/src/title_opt.rs`):
    "CAIPI_PSO_CACHE",
    "CAIPI_PSO_CACHE_VERIFY",
    "CAIPI_CAS_TO_LOCK_ADD",
    "CAIPI_RT_COLLECTOR_PREFETCH",
    "CAIPI_FAST_SCAN_4D9D9F0",
    "CAIPI_FAST_SCAN_4DA9EC0",
    "CAIPI_DIV4_PATCH",
    "CAIPI_FAST_TANF",
    // Lote 27 runtime-only CPU switches (submit-ahead + high-res short sleeps):
    "CAIPI_SUBMIT_AHEAD",
    "CAIPI_SHORT_SLEEP_HIRES",
    "CAIPI_AUDIO_PACER_HIRES",
    // Lote 29 runtime-only switches:
    "CAIPI_DLSS_SANITIZE",
    "CAIPI_RAM_TRIM",
    "CAIPI_REFLEX_CPU_SLEEP",
    "CAIPI_DSP_SIMD",
    "CAIPI_OPUS",
    // The census of the title's indirect executions and their merge (`crate::eimerge`).
    "CAIPI_EI_CENSUS",
    "CAIPI_EI_MERGE",
    "CAIPI_TRACY_FINE",
    "CAIPI_TRACY_WAIT",
    "CAIPI_WARM_MANIFEST",
    "CAIPI_MIPS_ZERO_AHEAD",
    "CAIPI_OVERLAY_AHEAD",
    "CAIPI_SAME_STATE_SKIP",
    "CAIPI_DEFER_PRIORITY",
    "CAIPI_DEFER_THREADS",
    "CAIPI_LATE_MOST",
    "CAIPI_CARD_COPIES_MB",
    "CAIPI_CARD_LEAST_KB",
    "CAIPI_RT_REUSE_REHYDRATES",
    "CAIPI_RT_WHOLE",
    "CAIPI_RT_UPDATE_EVERY",
    "CAIPI_RT_TLAS_EVERY",
    "CAIPI_RT_INSTANCE_CULL",
    "CAIPI_RT_INSTANCE_CULL_TRIS",
    "CAIPI_RT_FAST_BUILD",
    "CAIPI_RT_PARALLEL",
    "CAIPI_SKIP_R2R_BARRIERS",
    "CAIPI_SKIP_UAV_BARRIERS",
    "CAIPI_TEX_GPU_UPLOAD",
    "CAIPI_MIN_CONSTANTS",
    "CAIPI_VB_IB_DEDUP",
    "CAIPI_RTV_DEDUP",
    "CAIPI_RT_REUSE",
    "CAIPI_RT_SIG_FIX",
    // Port lot F1/F4/F5/F6 (estudo3 rt-vram): run-time checks of ray-tracing builds, the alias
    // pool's zeros and sharing, the stream budget and the heaps of geometry's chunks; pipelines
    // and blobs are unchanged.
    "CAIPI_RT_BUILD_BOUND",
    "CAIPI_STREAM_ROOM",
    "CAIPI_GEOMETRY_TILE_HEAPS",
    "CAIPI_ALIAS_ZERO",
    "CAIPI_ALIAS_SHARE_BY_NEED",
    "CAIPI_BYTE_VIEWS_CACHE",
    "CAIPI_RT_PREBUILD_MEMO",
    "CAIPI_RT_MERGE_BARRIERS",
    "CAIPI_RT_REHYDRATE_MINMEM",
    "CAIPI_RT_TLAS_DEDUP",
    "CAIPI_WATCH_STATS",
    "CAIPI_WATCH_GAP_MB",
    "CAIPI_XMEM_LARGE_PAGES",
    "CAIPI_XMEM_LARGE_PAGES_MAX_MB",
    "CAIPI_RT_DEFER_RECORD",
    "CAIPI_RT_DEFER_COPY",
    "CAIPI_COPYBACK_ONCE",
    "CAIPI_SKIP_TWIN_IN",
    // Copies between depth textures and their twins (`crate::twinsync`).
    "CAIPI_TWIN_ALIKE",
    "CAIPI_TWIN_LATE",
    "CAIPI_SUBMIT_AHEAD",
    "CAIPI_AUDIO_ABOVE_NORMAL",
    "CAIPI_AUDIO_MMCSS",
    // The pack of processor savings (`crate::pack`). The part that changes how shaders are
    // translated is an input of the translation of its own (`caipi_shader::SWITCHES`).
    "CAIPI_CPU_PACK",
    "CAIPI_CPU_PACK_WITHOUT",
    "CAIPI_CPU_PACK_CHECK",
    "CAIPI_CPU_PACK_TURN",
    "CAIPI_GPU_PACK",
    "CAIPI_RESET_TEST",
    "CAIPI_BAKE_STAT",
    "CAIPI_XESS_IDLE_LEAVE",
    "CAIPI_UPLOAD_STAT",
    "CAIPI_DIRECT_LOCK",
    "CAIPI_NATIVE_PACK",
    "CAIPI_NATIVE_PACK_WITHOUT",
    "CAIPI_LIVE_RESOLUTION",
    "CAIPI_STREAM_PACK",
    "CAIPI_STREAM_WARM",
    "CAIPI_STREAM_DIRECT",
    "CAIPI_STREAM_IN_PLACE",
    "CAIPI_TITLE_TASKS",
    "CAIPI_TITLE_TASKS_WITHOUT",
    "CAIPI_TITLE_TASKS_CHECK",
    // The pack's part `ways`, each way by itself: when a wave's recording threads are woken
    // (caipi subrender.rs), which bytes of title memory go up twice and the title's own cache
    // write-backs (caipi heap_events.rs), how a piece's system copy is read (`crate::pieces`).
    "CAIPI_SUBRENDER_DEFER_WAKE",
    "CAIPI_TRANSIENT_SKIP_RETIRED",
    "CAIPI_SKIP_TITLE_CLWB",
    "CAIPI_PIECES_READ_IN_PLACE",
    // The twins that measure a read of the title's records (`crate::recordread`): apart from the
    // title's pipelines, and in none of the files.
    "CAIPI_RECORD_READ",
    "CAIPI_PROCESS_PRIORITY",
    "CAIPI_TIMER_HALF_MS",
    "CAIPI_NARROW_INDIRECT_BARRIER",
    "CAIPI_ASYNC_CARD",
    "CAIPI_RT_VRAM_TABLE",
    "CAIPI_JOB_FUTEX",
    "CAIPI_JOIN_WAKE",
    // Runtime switches of 19/12: the title's lock and spins, disk reads, upload arenas, the
    // startup pipeline wait.
    "CAIPI_TTAS_SPINFIX",
    "CAIPI_TTAS_SPIN_CAP",
    "CAIPI_DSTORAGE_RESOURCE_RETRY",
    "CAIPI_STAGING_IDLE_MS",
    "CAIPI_PIPELINE_STUCK_S",
    "CAIPI_LIGHTING_SPLIT",
    "CAIPI_LIGHTING_SPLIT_3WAY",
    "CAIPI_LIGHTING_3WAY_SYNC",
    "CAIPI_LIGHTING_PROF",
    "CAIPI_LIGHTING_PARITY",
    "CAIPI_LIGHTING_BOOST",
    "CAIPI_PHASE_LOG",
    "CAIPI_JOIN_WAKE_MS",
    // Only a diagnostic print of the translator's dither pass (caipi-shader
    // lower.rs), and the dither tests' live files and quad counts (caipi-gpu
    // dither.rs); the code it makes is the same.
    "CAIPI_DITHER_DEBUG",
    "CAIPI_SUBRENDER_LPT",
    "CAIPI_SUBRENDER_LPT_ORDER",
    "CAIPI_SUBRENDER_LPT_DEPS",
    "CAIPI_CRIT_CORE",
    // Where and at what priority threads run, and the fed heap's shards and
    // settle (caipi-hle placement.rs, heapfeed.rs): no pipeline or blob is made
    // differently.
    "CAIPI_CORES",
    "CAIPI_CPU_NODE",
    "CAIPI_TITLE_PRIORITY_MAX",
    "CAIPI_PRIORITY_BOOST",
    "CAIPI_FEED_SHARDS",
    "CAIPI_FEED_SETTLE_PARK",
    "CAIPI_COPY_MEMO",
    "CAIPI_SEND_AS_PREPARED",
    "CAIPI_PIECES_ON_GRAPHICS",
    "CAIPI_OPT_FENCE_WAIT",
    "CAIPI_OPT_RECORD_PRIORITY",
    "CAIPI_OPT_RECORD_PRIORITY_OLD",
    // DLSS Ray Reconstruction (caipi-gpu rr.rs): an upscaler of the host's and a compute pass
    // compiled at run time; its sub-switches go by the prefix `CAIPI_RR_`.
    "CAIPI_RR",
    // Reflex 2 Frame Warp (caipi-gpu framewarp.rs): where nvngx_latewarp.dll is; the switch and
    // its tunables go by the prefix `CAIPI_FRAME_WARP`.
    "CAIPI_LATEWARP_PATH",
    // DLSS 5 neural rendering (caipi-gpu dlss/nr.rs): a pass of the layer's on the finished picture,
    // compiled at run time; its switch, and its resolution by the prefix `CAIPI_NR_`.
    "CAIPI_NR",
    // Serializes a PSO's first bind at run time (pipeline/host.rs `FirstBind`);
    // pipelines and blobs are unchanged.
    "CAIPI_PSO_FIRST_BIND_LOCK",
    // Screen effects and live CPU density controls (caipi-hle / apps/caipi).
    "CAIPI_AIM_VIGNETTE",
    "CAIPI_DRAW_SCALE",
    "CAIPI_CROWD_DENSITY",
    "CAIPI_TRAFFIC_DENSITY",
    // What the title updates less often (caipi-hle / apps/caipi `fast_simulation`).
    "CAIPI_FAST_SIMULATION",
    "CAIPI_CONTROLS_BACKEND",
    "CAIPI_MNK",
    "CAIPI_MNK_BINDINGS",
    "CAIPI_MOUSE_RAW_THREAD",
    "CAIPI_DSTORAGE_WAKE_ONE",
    "CAIPI_FED_MAPPED",
    "CAIPI_TURN_LIMIT",
    "CAIPI_BUFOBJ_MAPPED",
    "CAIPI_SYSRAM_TO_VRAM",
    "CAIPI_SYSRAM_SMALL_MB",
    "CAIPI_SYSRAM_AUDIT",
    "CAIPI_SAMPLER_MODES",
    "CAIPI_PIECES_WHOLE",
    "CAIPI_PIECES_GPU_UPLOAD",
    "CAIPI_DETILE_DEFER",
    "CAIPI_DETILE_GPU",
    "CAIPI_MIPS_TRIM_ONCE",
    "CAIPI_MIPS_WAVES",
    "CAIPI_KEPT_MIPS_MB",
    "CAIPI_UPLOAD_HEAPS_MIN",
    "CAIPI_HOST_RAM_FLOOR_MB",
    "CAIPI_DRIVER_BACKGROUND",
    "CAIPI_SUBRENDER_WORKERS",
    "CAIPI_TRANSIENT_PAGES",
    "CAIPI_RECT_WINDOW",
    "CAIPI_SUBMIT_LEAN",
    "CAIPI_COPY_HEAPS",
    "CAIPI_HEAP_HOLD",
    "CAIPI_WAIT_SPIN_US",
    "CAIPI_DSP_REVERB",
    "CAIPI_CONTROLS",
    "CAIPI_PROMPTS",
    "CAIPI_CACHE_DIR",
    "CAIPI_DATA_DIR",
    "CAIPI_DLSS_PATH",
    "CAIPI_FSR_PATH",
    "CAIPI_STREAMLINE_DIR",
    // XeSS frame generation's interface composition and frame time
    // (caipi-gpu xefg.rs, perf_flags).
    "CAIPI_XEFG_UI_COMPOSITION",
    "CAIPI_XEFG_FRAME_TIME",
    "CAIPI_DSTORAGE_PRIORITY",
    "CAIPI_BLOB_INDEX",
    "CAIPI_BLOB_WRITERS",
    "CAIPI_SHADER_INDEX_PARALLEL",
    "CAIPI_DETILE_BANDS",
    "CAIPI_INFLATE",
    "CAIPI_DEFER_PIN",
    "CAIPI_DEFER_LOCAL_STREAMS",
    "CAIPI_DEFER_NOTIFY_WAITERS",
    "CAIPI_PIPELINE_DONE_WAITERS",
    "CAIPI_MEMO_SPANS",
    "CAIPI_DEFER_LOCK_HOIST",
    "CAIPI_DEFER_INHERIT",
    "CAIPI_TRANSLATOR_LEAN",
    "CAIPI_LOCK_HURRY",
    "CAIPI_DEFER_CEDE",
    "CAIPI_THIN_EXTERNAL_STATS",
    "CAIPI_DEFER_WAKE_CLOSE",
    "CAIPI_DEFER_CHUNK",
    "CAIPI_THIN_READY",
    // The title's frame-rate cap (its settings' frame interval and clock
    // step, caipi-hle settings) and the pad's adaptive triggers (input).
    "CAIPI_FRAME_RATE",
    "CAIPI_DS_TRIGGERS",
    // DirectStorage's workers, staging and store of decoded bytes (served
    // only after its key, path and CRC checks): caipi-hle dstorage.
    "CAIPI_DSTORAGE_WORKERS",
    "CAIPI_DSTORAGE_STAGING_MB",
    "CAIPI_DSTORAGE_CACHE_GB",
    "CAIPI_DSTORAGE_CACHE_ZLIB",
    "CAIPI_DSTORAGE_CACHE_VERIFY",
    "CAIPI_DSTORAGE_CACHE_CHECK",
    // Image and robustness fixes at run time (estudo3 F2, F9, F10, F12, F13):
    // the parts of an indirect dispatch (caipi-gpu indirect.rs), the hair
    // tables' copies (hairtables.rs), shadow draws waiting for their
    // pipeline (pipeline/make.rs), the exposure histograms' wait
    // (barriers.rs) and FidelityFX after a removed device (ffx.rs). Pipelines
    // and blobs are unchanged.
    "CAIPI_GATHER_PARTS",
    "CAIPI_HAIR_TABLES",
    "CAIPI_SHADOW_WAIT",
    "CAIPI_EXPOSURE_WAIT",
    "CAIPI_FFX_REMOVED_GUARD",
    // The title's shading rate on the host lists (caipi-gpu vrs.rs) and
    // anisotropic samplers with point mips (sampler.rs): list calls and
    // sampler descriptors, no pipeline or blob.
    "CAIPI_VRS",
    "CAIPI_ANISO_POINT_MIP",
    // A count of the host textures by flags (caipi-gpu texflags.rs):
    // diagnostics, nothing made differently.
    "CAIPI_TEX_FLAGS_CENSUS",
    // Passes at half rate (caipi-gpu halfrate.rs): which draws, dispatches,
    // clears and barrier entries a frame records. Pipelines and blobs are
    // unchanged.
    "CAIPI_HALF_RATE_FOG",
    "CAIPI_HALF_RATE_GI",
    "CAIPI_HALF_RATE_WATER",
    "CAIPI_CASCADE_ALTERNATE",
    "CAIPI_HALF_RATE_TRACE",
    "CAIPI_HALF_RATE_DISCARD_FIX",
    "CAIPI_SWITCH_CENSUS",
    "CAIPI_ASYNC_PROBE",
    "CAIPI_RR_GHOST",
    "CAIPI_DRIVER_KEEP",
    "CAIPI_DRIVER_MIX_TURN",
    "CAIPI_FG_TAA",
    "CAIPI_FG_TAA_MV_SCALE",
    "CAIPI_FG_TAA_PICK",
    // Lote 20–23 runtime-only switches (no pipeline or shader blob change).
    "CAIPI_CLEAN_SYNC_COPY",
    "CAIPI_MEMO_SPANS",
    "CAIPI_DETILE_DEFER",
    "CAIPI_LIGHTING_SPLIT",
    "CAIPI_RT_SKIP_REFIT_POS",
    "CAIPI_RT_TIERED_REFIT",
    "CAIPI_VRS_TIER2",
    "CAIPI_VRS_FOLIAGE",
    "CAIPI_SKIP_EMPTY_LISTS",
    "CAIPI_FED_LOCKLESS",
    "CAIPI_RAW_SHADOWS",
    "CAIPI_SUN_LEAF_SHADOWS",
    "CAIPI_INDIRECT_ADAPTIVE_SPLIT",
    "CAIPI_HEAP_NOT_ZEROED",
    // How a rewrite of a global table and the draws reading the tables keep out of
    // each other (`crate::list::thin`): no pipeline's description or translation
    // follows from it.
    "CAIPI_REWRITE_LOCK",
    // The order of the title's real-time reads (caipi-hle dstorage), a barrier before
    // the distant windows' draws (`crate::barriers`), the mip bias and anisotropy of
    // the samplers the title makes while it runs (`crate::sampler`; the static ones,
    // which a root signature holds, are not touched by either), and when the hair
    // tables' copies are read (`crate::hairtables`).
    "CAIPI_DSTORAGE_BARRIER_PRIO",
    "CAIPI_WINDOW_FENCE",
    "CAIPI_SECONDARY_MIP_BIAS",
    "CAIPI_ANISO_16",
    "CAIPI_HAIR_SNAPSHOT",
];
/// Nor do those with these prefixes (`CAIPI_DISCORD_`: the Rich Presence
/// thread's application and lines, apps/caipi discord.rs; `CAIPI_RR_`: Ray
/// Reconstruction's sub-switches, caipi-gpu rr.rs; `CAIPI_FRAME_WARP`: Reflex 2
/// Frame Warp's switch and tunables, caipi-gpu framewarp.rs; `CAIPI_XESS_`:
/// XeSS's folder and jitter test, caipi-gpu xess.rs; `CAIPI_NR_`: DLSS 5
/// neural rendering's resolution, caipi-gpu dlss/nr.rs).
const RUNTIME_ONLY_PREFIXES: [&str; 7] =
    ["CAIPI_PRELOAD_", "CAIPI_LOG_", "CAIPI_DISCORD_", "CAIPI_RR_", "CAIPI_FRAME_WARP", "CAIPI_XESS_", "CAIPI_NR_"];

/// `CAIPI_WARM_MANIFEST`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    On,
    Verify,
}

/// The words `CAIPI_WARM_MANIFEST` takes.
const WORDS: [&str; 9] = ["0", "off", "false", "no", "1", "on", "true", "yes", "verify"];

/// `CAIPI_WARM_MANIFEST`'s mode: on unless an off word or `verify`; a value
/// that is none of [`WORDS`] warns (`caipi_core::switch::word_in`) and is on.
fn parse_mode(value: Option<&OsStr>) -> Mode {
    let Some(value) = value else { return Mode::On };
    let word = value.to_string_lossy().trim().to_ascii_lowercase();
    match WORDS.iter().find(|w| **w == word) {
        Some(&("0" | "off" | "false" | "no")) => Mode::Off,
        Some(&"verify") => Mode::Verify,
        Some(_) => Mode::On,
        None => {
            tracing::warn!("CAIPI_WARM_MANIFEST={word:?} is not one of {WORDS:?}; on");
            Mode::On
        }
    }
}

/// What `Pending::make` does with a pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Warm {
    /// Describes and makes it as without a manifest (`blobs::unless_on_disk`).
    Normal,
    /// Passes it over: its blob is on disk under the name the manifest has.
    Skip,
    /// Describes it as without a manifest and checks the name against it.
    Verify,
}

/// What `Pending::make` does with a pipeline made only for its blob
/// (`warming`), given whether the manifest has a name for it (`listed`) and
/// whether a blob of that name is on disk.
pub(crate) fn warm_decision(mode: Mode, warming: bool, listed: bool, on_disk: bool) -> Warm {
    if !warming || !listed || !on_disk {
        return Warm::Normal;
    }
    match mode {
        Mode::Off => Warm::Normal,
        Mode::On => Warm::Skip,
        Mode::Verify => Warm::Verify,
    }
}

/// Pipelines passed over by the manifest, and entries `verify` found wrong.
pub(crate) static SKIPPED: AtomicU64 = AtomicU64::new(0);
pub(crate) static MISMATCHED: AtomicU64 = AtomicU64::new(0);

type Entries = HashMap<[u8; 16], [u8; 16]>;

struct Loaded {
    mode: Mode,
    path: PathBuf,
    identity: [u8; IDENTITY],
    state: Mutex<State>,
}

struct State {
    entries: Entries,
    /// Changed since the file was read or written.
    dirty: bool,
}

static MANIFEST: OnceLock<Loaded> = OnceLock::new();
/// One save at a time, in the order their contents were taken.
static FLUSHING: Mutex<()> = Mutex::new(());

fn state(loaded: &Loaded) -> std::sync::MutexGuard<'_, State> {
    loaded.state.lock().unwrap_or_else(|e| e.into_inner())
}

/// Reads the manifest of this build, if it is on (`make::listed`, before
/// the listed pipelines are queued; until then every pipeline is made as
/// without one). Hashes the executable, on the calling thread.
pub(crate) fn load() {
    if MANIFEST.get().is_some() {
        return;
    }
    let mode = parse_mode(std::env::var_os("CAIPI_WARM_MANIFEST").as_deref());
    if mode == Mode::Off {
        tracing::info!("pipeline warm manifest: off (CAIPI_WARM_MANIFEST)");
        return;
    }
    let Some(dir) = super::blobs::entries_dir() else {
        tracing::debug!("pipeline warm manifest: off, the pipelines' blobs are not kept on disk");
        return;
    };
    let began = std::time::Instant::now();
    let Some(identity) = identity_now(dir) else { return };
    let path = dir.join(FILE);
    let (entries, found) = match std::fs::read(&path) {
        Ok(bytes) => match decode(&bytes, &identity) {
            Some(entries) => (entries, "this build's"),
            None => (Entries::new(), "another build's, replaced at the next save"),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => (Entries::new(), "none"),
        Err(e) => {
            tracing::warn!(error = %e, path = %path.display(), "pipeline warm manifest: not read, written anew");
            (Entries::new(), "unreadable")
        }
    };
    let count = entries.len();
    let loaded = Loaded { mode, path, identity, state: Mutex::new(State { entries, dirty: false }) };
    if MANIFEST.set(loaded).is_err() {
        return;
    }
    let ms = began.elapsed().as_millis() as u64;
    if count > 0 {
        tracing::info!(entries = count, ?mode, ms, "pipeline warm manifest: loaded, pipelines with a blob on disk are passed over undescribed");
    } else {
        tracing::debug!(file = found, ?mode, ms, "pipeline warm manifest: no entries");
    }
}

/// The mode of a loaded manifest; [`Mode::Off`] without one.
pub(crate) fn mode() -> Mode {
    MANIFEST.get().map_or(Mode::Off, |loaded| loaded.mode)
}

/// The blob's name the manifest has for the title pipeline with `key`.
pub(crate) fn expected(key: &str) -> Option<String> {
    let loaded = MANIFEST.get()?;
    let key = hex16(key)?;
    let name = *state(loaded).entries.get(&key)?;
    Some(to_hex(&name))
}

/// The title pipeline with `key` was made, loaded or passed over under the
/// blob's name `name` (`blobs::take_last_name`). A key or name that is not
/// 32 lower-case hex digits is not kept. A name that holds this run's own
/// static sampler places (`run_own`, `super::samplers::take_run_own`) is not
/// kept either, and drops the key's entry: a later run never reads that blob,
/// and would pass the pipeline over for an older one of another name.
pub(crate) fn note(key: &str, name: Option<String>, run_own: bool) {
    let Some(loaded) = MANIFEST.get() else { return };
    let mut state = state(loaded);
    if described_into(&mut state.entries, key, name.as_deref(), run_own) {
        state.dirty = true;
    }
}

/// [`note`] in `entries`; whether that changed them.
fn described_into(entries: &mut Entries, key: &str, name: Option<&str>, run_own: bool) -> bool {
    if run_own {
        return hex16(key).is_some_and(|key| entries.remove(&key).is_some());
    }
    name.is_some_and(|name| note_into(entries, key, name))
}

/// Puts `key`'s `name` in `entries`; whether that changed them.
fn note_into(entries: &mut Entries, key: &str, name: &str) -> bool {
    let (Some(key), Some(name)) = (hex16(key), hex16(name)) else { return false };
    entries.insert(key, name) != Some(name)
}

/// Drops the entry of the title pipeline with `key`.
pub(crate) fn forget(key: &str) {
    let (Some(loaded), Some(key)) = (MANIFEST.get(), hex16(key)) else { return };
    let mut state = state(loaded);
    if state.entries.remove(&key).is_some() {
        state.dirty = true;
    }
}

/// `verify`: whether the name the pipeline with `key` was described under
/// (`actual`) is the one the manifest has; a mismatch is counted and said.
pub(crate) fn verified(key: &str, expected: &str, actual: Option<&str>) -> bool {
    if actual == Some(expected) {
        return true;
    }
    let n = MISMATCHED.fetch_add(1, Ordering::Relaxed);
    if n < 16 {
        tracing::warn!(
            pipeline = key,
            expected,
            actual = actual.unwrap_or("none"),
            "pipeline warm manifest: an entry names another blob than the pipeline's (CAIPI_WARM_MANIFEST=verify), it is replaced"
        );
    }
    false
}

/// Writes the manifest if it changed (`blobs::save_created`): the number of
/// entries written, `None` without a manifest or a change. A failed write
/// is tried again at the next save.
pub(crate) fn flush() -> Option<io::Result<usize>> {
    let loaded = MANIFEST.get()?;
    let _one = FLUSHING.lock().unwrap_or_else(|e| e.into_inner());
    let entries: Vec<([u8; 16], [u8; 16])> = {
        let mut state = state(loaded);
        if !state.dirty {
            return None;
        }
        state.dirty = false;
        state.entries.iter().map(|(k, v)| (*k, *v)).collect()
    };
    let count = entries.len();
    let bytes = encode(&loaded.identity, entries);
    match write_whole(&loaded.path, &bytes) {
        Ok(()) => {
            tracing::debug!(
                entries = count,
                skipped = SKIPPED.load(Ordering::Relaxed),
                mismatched = MISMATCHED.load(Ordering::Relaxed),
                "pipeline warm manifest: written"
            );
            Some(Ok(count))
        }
        Err(e) => {
            state(loaded).dirty = true;
            Some(Err(e))
        }
    }
}

/// The file's entries, if it is a manifest of `identity`.
fn decode(bytes: &[u8], identity: &[u8; IDENTITY]) -> Option<Entries> {
    if bytes.len() < HEADER || &bytes[..MAGIC.len()] != MAGIC || bytes[MAGIC.len()..HEADER] != identity[..] {
        return None;
    }
    let mut entries = Entries::new();
    // `chunks_exact` leaves a torn last record out.
    for record in bytes[HEADER..].chunks_exact(RECORD) {
        let (key, name) = record.split_at(16);
        if let (Ok(key), Ok(name)) = (key.try_into(), name.try_into()) {
            entries.insert(key, name);
        }
    }
    Some(entries)
}

/// The file of `entries` (in sorted order, so that one content is one file).
fn encode(identity: &[u8; IDENTITY], mut entries: Vec<([u8; 16], [u8; 16])>) -> Vec<u8> {
    entries.sort_unstable();
    let mut bytes = Vec::with_capacity(HEADER + entries.len() * RECORD);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(identity);
    for (key, name) in entries {
        bytes.extend_from_slice(&key);
        bytes.extend_from_slice(&name);
    }
    bytes
}

/// Writes `bytes` to a temporary name beside `path`, renamed over it when
/// whole: the file under `path` is always a whole one.
fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_file_name(format!("warm-manifest-v1.{}.tmp", std::process::id()));
    let written = File::create(&tmp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_data()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// 32 lower-case hex digits as 16 bytes; `None` for anything else.
fn hex16(text: &str) -> Option<[u8; 16]> {
    let digits = text.as_bytes();
    if digits.len() != 32 {
        return None;
    }
    let nibble = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut bytes = [0u8; 16];
    for (byte, pair) in bytes.iter_mut().zip(digits.chunks_exact(2)) {
        *byte = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Some(bytes)
}

fn to_hex(bytes: &[u8; 16]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(32), |mut text, b| {
        let _ = write!(text, "{b:02x}");
        text
    })
}

/// What a blob's name follows from, beyond the title pipeline's key.
#[derive(Clone)]
struct Parts {
    /// The blobs' folder (adapter, driver and PIX mode, or vkd3d-proton's host).
    dir: Vec<u8>,
    /// The executable's hash: the translator, the host's description of a
    /// pipeline and every other compiled part.
    exe: [u8; 32],
    /// The translation's settings ([`translation_settings`]); its sources
    /// are in [`Parts::exe`].
    translation: [u8; 32],
    diagnostics: bool,
    /// The shader replacements (`crate::shader_replace::identity`) and the packed programs
    /// (`crate::outpack::identity`).
    replacements: [u8; 32],
    /// Screen effects left out of translated post-processing shaders.
    postfx: caipi_shader::emit::Strips,
    /// The NVIDIA driver's version and whether the GPU is a Blackwell
    /// (they choose a replacement's variant).
    driver: Option<u32>,
    blackwell: bool,
    /// What the static samplers' places in a name are this run
    /// (`super::samplers::identity`): the list's, none, or this run's own.
    samplers: &'static [u8],
    /// The loaded D3D12 runtime's modules: path, size and time.
    modules: [Vec<u8>; 2],
    /// The `CAIPI_` and `VKD3D_` variables that may change a description.
    env: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Parts {
    fn identity(&self) -> [u8; IDENTITY] {
        let mut hash = blake3::Hasher::new();
        let mut part = |bytes: &[u8]| {
            hash.update(&(bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        };
        part(VERSION);
        part(&self.dir);
        part(&self.exe);
        part(&self.translation);
        part(&[u8::from(self.diagnostics)]);
        part(&self.replacements);
        part(&[
            u8::from(self.postfx.vignette),
            u8::from(self.postfx.gradient),
            u8::from(self.postfx.dof),
            u8::from(self.postfx.heat_haze),
        ]);
        let mut driver = vec![u8::from(self.driver.is_some())];
        driver.extend_from_slice(&self.driver.unwrap_or(0).to_le_bytes());
        driver.push(u8::from(self.blackwell));
        part(&driver);
        part(self.samplers);
        for module in &self.modules {
            part(module);
        }
        part(&(self.env.len() as u64).to_le_bytes());
        for (key, value) in &self.env {
            part(key);
            part(value);
        }
        *hash.finalize().as_bytes()
    }
}

/// This run's identity, `None` (no manifest) if the executable cannot be read.
fn identity_now(dir: &Path) -> Option<[u8; IDENTITY]> {
    let exe = match exe_hash() {
        Ok(exe) => exe,
        Err(e) => {
            tracing::warn!(error = %e, "pipeline warm manifest: off, the executable cannot be read");
            return None;
        }
    };
    let host = crate::host::host();
    let parts = Parts {
        dir: dir.as_os_str().as_encoded_bytes().to_vec(),
        exe,
        translation: translation_settings(),
        diagnostics: cfg!(feature = "diagnostics"),
        replacements: crate::shader_variants::identity(crate::outpack::identity(crate::shader_replace::identity())),
        postfx: crate::shader_cache::postfx_asked(),
        driver: host.and_then(|h| h.nvidia_driver_version()),
        blackwell: host.is_some_and(|h| h.is_nvidia_blackwell()),
        // After the host is made: its device primes the samplers.
        samplers: super::samplers::identity(),
        modules: [module("d3d12.dll"), module("D3D12Core.dll")],
        env: blob_env(std::env::vars_os()),
    };
    Some(parts.identity())
}

/// The settings a translation runs with, as the shader cache's identity
/// takes them in: `build` in `crate::shader_cache` hashes the translator's
/// sources (`caipi_shader::sources`), its own source,
/// the loop limit (`caipi_shader::emit::loop_limit`), the view heap's null
/// slot (`view_heap_limit`) and the end of the title's slots there
/// (`view_title_limit`), whether the host runs waves of 32
/// (`host_uses_wave32`), whether the host is NVIDIA's (`host_nvidia`) and its f32 -> f16
/// conversion rounds toward zero (`host_f16_rtz`), every switch a translation reads
/// (`caipi_shader::SWITCHES`) and the clean-up passes (`shader_opt`). This
/// hashes the same settings, by the same accessors, the switches by name
/// whatever their prefix, so none is left to [`blob_env`]; the sources, that
/// file are in the executable's hash
/// ([`Parts::exe`]). Not `build`'s hash itself: that file is left as it is.
/// An input added to `build` is to be added here.
fn translation_settings() -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&caipi_shader::emit::loop_limit().to_le_bytes());
    // The view heap's limits follow from the host's regions, known once
    // they are probed (as the shader cache's identity probes them).
    crate::descriptor::host::probe_view_limit();
    hash.update(&caipi_shader::emit::view_heap_limit().to_le_bytes());
    hash.update(&caipi_shader::emit::view_title_limit().to_le_bytes());
    hash.update(&[u8::from(caipi_shader::emit::host_uses_wave32())]);
    hash.update(&[u8::from(caipi_shader::emit::host_uses_native_f16())]);
    hash.update(&[u8::from(caipi_shader::emit::host_nvidia())]);
    hash.update(&[u8::from(caipi_shader::emit::host_f16_rtz())]);
    hash.update(&caipi_shader::emit::shader_opt().to_le_bytes());
    hash.update(&(caipi_shader::SWITCHES.len() as u64).to_le_bytes());
    for name in caipi_shader::SWITCHES {
        hash.update(&(name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        match std::env::var_os(name) {
            Some(value) => {
                let value = value.as_encoded_bytes();
                hash.update(&[1]);
                hash.update(&(value.len() as u64).to_le_bytes());
                hash.update(value);
            }
            None => {
                hash.update(&[0]);
            }
        }
    }
    *hash.finalize().as_bytes()
}

fn exe_hash() -> io::Result<[u8; 32]> {
    let file = File::open(std::env::current_exe()?)?;
    let mut hash = blake3::Hasher::new();
    hash.update_reader(file)?;
    Ok(*hash.finalize().as_bytes())
}

/// The loaded module `name`: its path, size and modification time, or that
/// it is not loaded.
fn module(name: &str) -> Vec<u8> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    const ROOM: usize = 32_768;
    let mut out = name.as_bytes().to_vec();
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: a terminated name; no reference is taken.
    let handle = unsafe { GetModuleHandleW(wide.as_ptr()) };
    if handle.is_null() {
        out.extend_from_slice(b": not loaded");
        return out;
    }
    let mut path = vec![0u16; ROOM];
    // SAFETY: a module's handle and a buffer of the length given.
    let length = unsafe { GetModuleFileNameW(handle, path.as_mut_ptr(), ROOM as u32) } as usize;
    // The whole buffer: a path cut short.
    let Some(path) = path.get(..length).filter(|p| !p.is_empty() && p.len() < ROOM) else {
        out.extend_from_slice(b": no path");
        return out;
    };
    let path = PathBuf::from(OsString::from_wide(path));
    out.extend_from_slice(b": ");
    out.extend_from_slice(path.as_os_str().as_encoded_bytes());
    match std::fs::metadata(&path) {
        Ok(meta) => {
            out.extend_from_slice(&meta.len().to_le_bytes());
            let time = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            out.extend_from_slice(&time.map_or(0, |t| t.as_nanos()).to_le_bytes());
        }
        Err(e) => out.extend_from_slice(format!(" unreadable {:?}", e.kind()).as_bytes()),
    }
    out
}

/// Whether the variable `key` may change what a pipeline is described as.
fn affects_blobs(key: &OsStr) -> bool {
    let key = key.to_string_lossy().to_ascii_uppercase();
    (key.starts_with("CAIPI_") || key.starts_with("VKD3D_"))
        && !RUNTIME_ONLY.contains(&key.as_str())
        && !RUNTIME_ONLY_PREFIXES.iter().any(|prefix| key.starts_with(prefix))
}

/// Those of `vars` that [`affects_blobs`], sorted by name and value.
fn blob_env(vars: impl Iterator<Item = (OsString, OsString)>) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut env: Vec<_> = vars
        .filter(|(key, _)| affects_blobs(key))
        .map(|(key, value)| (key.as_encoded_bytes().to_vec(), value.as_encoded_bytes().to_vec()))
        .collect();
    env.sort();
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts() -> Parts {
        Parts {
            dir: b"C:/cache/pipelines/blobs-windows-v1-x".to_vec(),
            exe: [1; 32],
            translation: [2; 32],
            diagnostics: false,
            replacements: [3; 32],
            postfx: caipi_shader::emit::Strips::default(),
            driver: Some(61664),
            blackwell: false,
            samplers: b"title places",
            modules: [b"d3d12.dll: C:/w/d3d12.dll".to_vec(), b"D3D12Core.dll: not loaded".to_vec()],
            env: vec![(b"CAIPI_X".to_vec(), b"1".to_vec())],
        }
    }

    #[test]
    fn every_part_changes_the_identity() {
        type Flip = fn(&mut Parts);
        let flips: [(&str, Flip); 15] = [
            ("dir", |p| p.dir.push(b'2')),
            ("exe", |p| p.exe[31] ^= 1),
            ("translation settings", |p| p.translation[0] ^= 1),
            ("diagnostics", |p| p.diagnostics = true),
            ("replacements", |p| p.replacements[5] ^= 1),
            ("driver version", |p| p.driver = Some(61665)),
            ("driver unknown", |p| p.driver = None),
            ("blackwell", |p| p.blackwell = true),
            // The static samplers' places: a refused list, or no order kept.
            ("samplers refused", |p| p.samplers = b"this run's places"),
            ("samplers unordered", |p| p.samplers = b"unordered"),
            ("d3d12", |p| p.modules[0].push(b'!')),
            ("d3d12core", |p| p.modules[1] = b"D3D12Core.dll: C:/w/D3D12Core.dll".to_vec()),
            ("env value", |p| p.env[0].1 = b"2".to_vec()),
            ("env added", |p| p.env.push((b"VKD3D_CONFIG".to_vec(), b"fault".to_vec()))),
            // Length prefixes: moving a byte between parts is a change.
            ("env split", |p| p.env[0] = (b"CAIPI_X1".to_vec(), Vec::new())),
        ];
        let base = parts().identity();
        assert_eq!(base, parts().identity(), "deterministic");
        let mut seen = std::collections::HashSet::from([base]);
        for (name, flip) in flips {
            let mut p = parts();
            flip(&mut p);
            assert!(seen.insert(p.identity()), "{name} did not change the identity");
        }
    }

    #[test]
    fn the_environment_leaves_out_runtime_knobs() {
        let vars = [
            "CAIPI_PRELOAD", "CAIPI_PRELOAD_FLUSH_S", "CAIPI_KEEP_GRAPHICS_PIPELINES", "CAIPI_KEEP_DRAWN_PIPELINES",
            "CAIPI_KEEP_WORLD_LOAD", "CAIPI_QUAD_PREWARM", "CAIPI_QUAD_VARIANT_WAIT", "CAIPI_PIPELINE_BLOBS_MEMORY_MB",
            "CAIPI_PIPELINE_WAIT_MS", "CAIPI_PIPELINE_HOLD_PRIORITY", "CAIPI_WORKER_STACK_MB", "CAIPI_LOG",
            "CAIPI_LOG_FILE", "CAIPI_CARD_TIMES", "CAIPI_WARM_MANIFEST", "caipi_log", "PATH", "CAIPIX",
            "CAIPI_SHADER_REPLACE", "VKD3D_CONFIG", "CAIPI_PRELOADX", "Caipi_Pipeline_Blobs",
            "CAIPI_BARRIER_AUDIT", "CAIPI_MARKERS", "CAIPI_SHADER_NAMES",
        ];
        let env = blob_env(vars.iter().rev().map(|k| (OsString::from(k), OsString::from("v"))));
        let names: Vec<&[u8]> = env.iter().map(|(k, _)| k.as_slice()).collect();
        assert_eq!(names, [&b"CAIPI_PRELOADX"[..], b"CAIPI_SHADER_REPLACE", b"Caipi_Pipeline_Blobs", b"VKD3D_CONFIG"]);
    }

    /// The launcher's frame-rate cap, Discord lines, pad triggers and
    /// DirectStorage knobs change nothing a blob's name follows from: a
    /// change of them keeps the manifest.
    #[test]
    fn changing_the_launchers_runtime_knobs_reuses_the_warm_manifest() {
        let base = parts();
        let bytes = encode(&base.identity(), vec![(name(1), name(2))]);
        for (key, value) in [
            ("CAIPI_FRAME_RATE", "30"),
            ("CAIPI_DS_TRIGGERS", "1"),
            ("CAIPI_DISCORD_APP_ID", "1234567890"),
            ("CAIPI_DISCORD_DETAILS", "Caipi"),
            ("CAIPI_DISCORD_IMAGE_TEXT", "a b"),
            ("CAIPI_DSTORAGE_WORKERS", "8"),
            ("CAIPI_DSTORAGE_STAGING_MB", "64"),
            ("CAIPI_DSTORAGE_CACHE_GB", "128"),
            ("CAIPI_DSTORAGE_CACHE_ZLIB", "40"),
            ("CAIPI_DSTORAGE_CACHE_VERIFY", "1"),
            ("CAIPI_DSTORAGE_CACHE_CHECK", "1"),
            ("CAIPI_GATHER_PARTS", "0"),
            ("CAIPI_HAIR_TABLES", "0"),
            ("CAIPI_SHADOW_WAIT", "0"),
            ("CAIPI_EXPOSURE_WAIT", "1"),
            ("CAIPI_FFX_REMOVED_GUARD", "0"),
            ("CAIPI_RT_BUILD_BOUND", "0"),
            ("CAIPI_STREAM_ROOM", "0"),
            ("CAIPI_GEOMETRY_TILE_HEAPS", "0"),
            ("CAIPI_ALIAS_ZERO", "0"),
            ("CAIPI_ALIAS_SHARE_BY_NEED", "0"),
            ("CAIPI_RR", "1"),
            ("CAIPI_RR_PRESET", "e"),
            ("CAIPI_RR_FRESH_FRAMES", "4"),
            ("CAIPI_RR_HIT", "1"),
            ("CAIPI_RR_REACTIVE", "1"),
            ("CAIPI_RR_PROBE", "1"),
            ("CAIPI_RR_WATER", "1"),
            ("CAIPI_XEFG_UI_COMPOSITION", "0"),
            ("CAIPI_XEFG_FRAME_TIME", "0"),
            ("CAIPI_FRAME_WARP", "1"),
            ("CAIPI_FRAME_WARP_MAX_DEG", "1.2"),
            ("CAIPI_FRAME_WARP_INPUT_DELAY_MS", "8"),
            ("CAIPI_FRAME_WARP_TRACE", "1"),
            ("CAIPI_LATEWARP_PATH", r"C:\x"),
            ("CAIPI_XESS_PATH", r"C:\x"),
            ("CAIPI_XESS_JITTER", "negate"),
            ("CAIPI_NR", "1"),
            ("CAIPI_NR_SCALE", "0.75"),
            ("CAIPI_PSO_FIRST_BIND_LOCK", "0"),
        ] {
            let mut changed = base.clone();
            changed.env.extend(blob_env([(OsString::from(key), OsString::from(value))].into_iter()));
            let entries = decode(&bytes, &changed.identity()).unwrap_or_else(|| panic!("{key} invalidated the manifest"));
            assert_eq!(entries.get(&name(1)), Some(&name(2)));
        }
        // A name that only begins like one still counts.
        assert!(affects_blobs(OsStr::new("CAIPI_DISCORDX")));
        assert!(affects_blobs(OsStr::new("CAIPI_DSTORAGE_SOMETHING_NEW")));
        assert!(affects_blobs(OsStr::new("CAIPI_RRX")));
        assert!(affects_blobs(OsStr::new("CAIPI_XESSX")));
        assert!(affects_blobs(OsStr::new("CAIPI_NRX")));
    }

    #[test]
    fn changing_tracy_settings_reuses_the_warm_manifest() {
        let base = parts();
        let bytes = encode(&base.identity(), vec![(name(1), name(2))]);
        for (key, value) in [("CAIPI_TRACY_FINE", "1"), ("CAIPI_TRACY_WAIT", "10")] {
            let mut recording = base.clone();
            recording.env.extend(blob_env([(OsString::from(key), OsString::from(value))].into_iter()));
            let entries = decode(&bytes, &recording.identity())
                .unwrap_or_else(|| panic!("{key} invalidated the manifest"));
            assert_eq!(entries.get(&name(1)), Some(&name(2)));
        }
    }

    /// No runtime knob, by name or prefix, leaves out of the identity a
    /// variable a blob's name follows from: the translator's switches, the
    /// shader replacements, or the blobs' own switch.
    #[test]
    fn runtime_knobs_never_name_a_description_input() {
        let inputs = caipi_shader::SWITCHES.iter().copied().chain([
            "CAIPI_SHADER_REPLACE",
            "CAIPI_NVIDIA_SHADOW_REPLACE",
            "CAIPI_LIGHTING_REPLACE",
            "CAIPI_PIPELINE_BLOBS",
        ]);
        for input in inputs {
            assert!(affects_blobs(OsStr::new(input)), "{input} is left out of the identity");
            assert!(!RUNTIME_ONLY.contains(&input), "{input} is listed as runtime-only");
        }
        for knob in RUNTIME_ONLY {
            assert!(!affects_blobs(OsStr::new(knob)), "{knob}");
        }
    }

    fn name(n: u8) -> [u8; 16] {
        [n; 16]
    }

    #[test]
    fn the_file_round_trips_and_reads_safely() {
        let identity = [7u8; IDENTITY];
        let entries = vec![(name(1), name(2)), (name(3), name(4)), (name(5), name(6))];
        let bytes = encode(&identity, entries.clone());
        assert_eq!(bytes.len(), HEADER + 3 * RECORD);
        let expected: Entries = entries.iter().copied().collect();
        assert_eq!(decode(&bytes, &identity), Some(expected.clone()));
        // Sorted: one content is one file.
        assert_eq!(bytes, encode(&identity, entries.iter().rev().copied().collect()));

        // A torn last record is left out.
        let mut torn = bytes.clone();
        torn.extend_from_slice(&[9; RECORD - 1]);
        assert_eq!(decode(&torn, &identity), Some(expected.clone()));

        // Another build's, another format's, or no manifest at all.
        assert_eq!(decode(&bytes, &[8u8; IDENTITY]), None);
        let mut magic = bytes.clone();
        magic[0] ^= 1;
        assert_eq!(decode(&magic, &identity), None);
        assert_eq!(decode(&bytes[..HEADER - 1], &identity), None);
        assert_eq!(decode(&bytes[..HEADER], &identity), Some(Entries::new()));

        // Of two records of one key, the later wins.
        let mut twice = bytes.clone();
        twice.extend_from_slice(&name(3));
        twice.extend_from_slice(&name(9));
        assert_eq!(decode(&twice, &identity).unwrap().get(&name(3)), Some(&name(9)));

        // Written whole and read back.
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos();
        let dir = std::env::temp_dir().join(format!("caipi-manifest-test-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        write_whole(&path, &bytes).unwrap();
        write_whole(&path, &twice).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), twice);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_32_hex_digit_keys_and_names_are_kept() {
        let key = "0123456789abcdef0123456789abcdef";
        let name = "fedcba9876543210fedcba9876543210";
        assert_eq!(hex16(key).map(|b| to_hex(&b)).as_deref(), Some(key));
        let mut entries = Entries::new();
        assert!(note_into(&mut entries, key, name));
        assert!(!note_into(&mut entries, key, name), "the same entry is no change");
        for bad in [
            "",
            "abc",
            "0123456789abcdef0123456789abcde",
            "0123456789abcdef0123456789abcdef0",
            "0123456789ABCDEF0123456789abcdef",
            "0123456789abcdef0123456789abcdeg",
            "0123456789abcdef0123456789abcdÃ©",
        ] {
            assert_eq!(hex16(bad), None, "{bad:?}");
            assert!(!note_into(&mut entries, bad, name));
            assert!(!note_into(&mut entries, key, bad));
        }
        assert_eq!(entries.len(), 1);
        assert_eq!(entries.get(&hex16(key).unwrap()).map(to_hex).as_deref(), Some(name));
    }

    /// A name with this run's own static sampler places (`super::samplers`)
    /// is never kept: the next run would find this run's blob on disk under
    /// it and pass over a pipeline whose name by then is another.
    #[test]
    fn a_name_of_this_runs_own_is_never_kept_and_drops_the_entry() {
        let key = "0123456789abcdef0123456789abcdef";
        let name = "fedcba9876543210fedcba9876543210";
        let later = "00112233445566778899aabbccddeeff";
        let mut entries = Entries::new();
        assert!(!described_into(&mut entries, key, Some(name), true), "nothing to drop");
        assert!(entries.is_empty());
        assert!(described_into(&mut entries, key, Some(name), false));
        assert!(!described_into(&mut entries, key, None, false), "no name leaves the entry");
        assert_eq!(entries.get(&hex16(key).unwrap()).map(to_hex).as_deref(), Some(name));
        // Described again under this run's own name: the older entry goes.
        assert!(described_into(&mut entries, key, Some(later), true));
        assert!(entries.is_empty());
        assert!(!described_into(&mut entries, key, None, true));
        assert!(!described_into(&mut entries, "not a key", Some(name), true));
    }

    #[test]
    fn the_decision_passes_over_only_a_listed_blob_only_pipeline_on_disk() {
        for mode in [Mode::Off, Mode::On, Mode::Verify] {
            for warming in [false, true] {
                for listed in [false, true] {
                    for on_disk in [false, true] {
                        let expected = match (mode, warming && listed && on_disk) {
                            (Mode::On, true) => Warm::Skip,
                            (Mode::Verify, true) => Warm::Verify,
                            _ => Warm::Normal,
                        };
                        assert_eq!(
                            warm_decision(mode, warming, listed, on_disk),
                            expected,
                            "{mode:?} warming={warming} listed={listed} on_disk={on_disk}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_switch_reads_off_verify_and_on() {
        let mode = |value: Option<&str>| parse_mode(value.map(OsStr::new));
        for off in ["0", "off", "OFF", " false ", "no", "No", "0\r"] {
            assert_eq!(mode(Some(off)), Mode::Off, "{off:?}");
        }
        assert_eq!(mode(Some("verify")), Mode::Verify);
        assert_eq!(mode(Some(" Verify")), Mode::Verify);
        for on in [None, Some("1"), Some(""), Some(" "), Some("on"), Some("TRUE"), Some("yes")] {
            assert_eq!(mode(on), Mode::On, "{on:?}");
        }
        // Not one of the words: warned of, and on.
        for bogus in ["2", "disabled", "verify-all", "\"0\""] {
            assert_eq!(mode(Some(bogus)), Mode::On, "{bogus:?}");
        }
    }
}
