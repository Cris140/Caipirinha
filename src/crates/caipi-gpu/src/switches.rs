//! `CAIPI_SWITCH_CENSUS=1`: a census of the graphics <-> compute switches and
//! the barrier calls on the host lists, diagnostics only: nothing recorded
//! changes.
//!
//! On NVIDIA a host list that goes from draws to a dispatch, or back, drains
//! the card (a switch of the subchannel: two go-idles), as a barrier call with
//! work before it does. The title interleaves its compute (culling and the
//! like) with its draws, which costs little on the console. Two commands with
//! no barrier between them cannot depend on each other by D3D12's rules (the
//! title must put a barrier where one reads what another wrote), so within a
//! run of commands between two barrier calls (a segment) the dispatches could
//! be put together, ahead of or behind the draws, without moving the draws
//! among themselves. This counts, per frame, the switches the lists make and
//! the fewest they would make with every segment grouped so (each segment that
//! holds both kinds starting with the kind the one before ended with): the
//! switches such a grouping would save.
//!
//! Counted where the layer records them: the title's draws, indirect draws and
//! mesh dispatches (graphics), its dispatches and indirect dispatches
//! (compute), the layer's clamps of indirect records (compute), and the barrier calls of `crate::barriers::record` and
//! `record_textures7` (the title's and some of the layer's). The layer's own
//! legacy `ResourceBarrier` calls and its other compute passes are not seen.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex};

use windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList7;
use windows::core::Interface;

fn key(list7: &ID3D12GraphicsCommandList7) -> usize {
    list7.as_raw() as usize
}

/// Whether the census runs (read once).
#[inline]
pub(crate) fn on() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let on = caipi_core::switch::on("CAIPI_SWITCH_CENSUS");
        if on {
            tracing::info!(
                "switch census: graphics <-> compute switches and barrier calls on the host lists are counted (CAIPI_SWITCH_CENSUS)"
            );
        }
        on
    });
    *ON
}

const GRAPHICS: u8 = 1;
const COMPUTE: u8 = 2;

#[derive(Default, Clone, Copy)]
struct State {
    /// The kind of the list's last command (0: none yet).
    last: u8,
    /// The kinds in the segment open now.
    kinds: u8,
    /// The kind the grouped list's last command would be of.
    ideal_last: u8,
    /// Commands in the segment open now.
    commands: u32,
    /// Switches in the segment open now.
    inside: u32,
}

const SHARDS: usize = 16;
static STATES: LazyLock<[Mutex<HashMap<usize, State>>; SHARDS]> =
    LazyLock::new(|| std::array::from_fn(|_| Mutex::new(HashMap::new())));

fn with(list: usize, f: impl FnOnce(&mut State)) {
    let shard = (list >> 4).wrapping_mul(0x9E37_79B9) % SHARDS;
    let mut map = STATES[shard].lock().unwrap_or_else(|e| e.into_inner());
    f(map.entry(list).or_default());
}

static GRAPHICS_COMMANDS: AtomicU64 = AtomicU64::new(0);
static COMPUTE_COMMANDS: AtomicU64 = AtomicU64::new(0);
static SWITCHES: AtomicU64 = AtomicU64::new(0);
static IDEAL: AtomicU64 = AtomicU64::new(0);
static BARRIERS: AtomicU64 = AtomicU64::new(0);
static BARRIERS_AFTER_WORK: AtomicU64 = AtomicU64::new(0);
static SEGMENTS: AtomicU64 = AtomicU64::new(0);
static MIXED: AtomicU64 = AtomicU64::new(0);
/// Switches inside segments that hold both kinds.
static SWITCHES_IN_MIXED: AtomicU64 = AtomicU64::new(0);
/// By segment length in commands: segments of 1, 2-3, 4-15, 16+ commands.
static LENGTHS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn close(s: &mut State) {
    if s.commands == 0 {
        return;
    }
    SEGMENTS.fetch_add(1, Relaxed);
    LENGTHS[match s.commands {
        1 => 0,
        2..=3 => 1,
        4..=15 => 2,
        _ => 3,
    }]
    .fetch_add(1, Relaxed);
    if s.kinds == GRAPHICS | COMPUTE {
        MIXED.fetch_add(1, Relaxed);
        SWITCHES_IN_MIXED.fetch_add(u64::from(s.inside), Relaxed);
        // Starts with the kind the grouped list ended with (no switch at the
        // boundary), one switch inside, ends with the other kind.
        IDEAL.fetch_add(1, Relaxed);
        s.ideal_last = match s.ideal_last {
            GRAPHICS => COMPUTE,
            COMPUTE => GRAPHICS,
            // (The list's first segment: whichever its last command is.)
            _ => s.last,
        };
    } else {
        if s.ideal_last != 0 && s.ideal_last != s.kinds {
            IDEAL.fetch_add(1, Relaxed);
        }
        s.ideal_last = s.kinds;
    }
    s.kinds = 0;
    s.commands = 0;
    s.inside = 0;
}

fn work(list: usize, kind: u8) {
    if kind == GRAPHICS {
        GRAPHICS_COMMANDS.fetch_add(1, Relaxed);
    } else {
        COMPUTE_COMMANDS.fetch_add(1, Relaxed);
    }
    with(list, |s| {
        if s.last != 0 && s.last != kind {
            SWITCHES.fetch_add(1, Relaxed);
            if s.commands > 0 {
                s.inside += 1;
            }
        }
        s.last = kind;
        s.kinds |= kind;
        s.commands += 1;
    });
}

/// A draw, indirect draw or mesh dispatch recorded on the host list `list7`.
#[inline]
pub(crate) fn graphics(list7: &ID3D12GraphicsCommandList7) {
    if on() {
        work(key(list7), GRAPHICS);
    }
}

/// A dispatch or indirect dispatch recorded on the host list `list7`.
#[inline]
pub(crate) fn compute(list7: &ID3D12GraphicsCommandList7) {
    if on() {
        work(key(list7), COMPUTE);
    }
}

/// A barrier call recorded on the host list `list7`: the segment ends.
#[inline]
pub(crate) fn barrier(list7: &ID3D12GraphicsCommandList7) {
    if !on() {
        return;
    }
    let list7 = key(list7);
    BARRIERS.fetch_add(1, Relaxed);
    with(list7, |s| {
        if s.commands > 0 {
            BARRIERS_AFTER_WORK.fetch_add(1, Relaxed);
        }
        close(s);
    });
}

/// The host list `list7` is reset: what it held is done.
#[inline]
pub(crate) fn reset(list7: &ID3D12GraphicsCommandList7) {
    if !on() {
        return;
    }
    let list7 = key(list7);
    let shard = (list7 >> 4).wrapping_mul(0x9E37_79B9) % SHARDS;
    let state = STATES[shard].lock().unwrap_or_else(|e| e.into_inner()).remove(&list7);
    if let Some(mut s) = state {
        close(&mut s);
    }
}

/// The census line, per frame over `frames` frames (behind the fps line).
pub(crate) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let take = |n: &AtomicU64| n.swap(0, Relaxed) as f64 / frames;
    let (g, c) = (take(&GRAPHICS_COMMANDS), take(&COMPUTE_COMMANDS));
    let (switches, ideal) = (take(&SWITCHES), take(&IDEAL));
    let (barriers, after) = (take(&BARRIERS), take(&BARRIERS_AFTER_WORK));
    let (segments, mixed, inside) = (take(&SEGMENTS), take(&MIXED), take(&SWITCHES_IN_MIXED));
    let lengths: Vec<String> = LENGTHS.iter().map(|n| format!("{:.0}", take(n))).collect();
    tracing::info!(
        "switch census (per frame): {g:.0} graphics and {c:.0} compute commands; {switches:.0} graphics <-> compute \
         switches, {ideal:.0} with every segment between barrier calls grouped ({:.0} fewer); {barriers:.0} barrier calls, \
         {after:.0} of them after work; {segments:.0} segments with work (of 1 / 2-3 / 4-15 / 16+ commands: {}), {mixed:.0} \
         holding both kinds, {inside:.0} switches inside those",
        (switches - ideal).max(0.0),
        lengths.join(" / "),
    );
}
