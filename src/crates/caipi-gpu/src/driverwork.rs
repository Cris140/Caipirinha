//! The runtime's background work: the driver compiling shaders again on the
//! "D3D Background Thread"s, for minutes after pipelines were made or loaded
//! (`ID3D12Device6::SetBackgroundProcessingMode`). What the card draws is the
//! same either way: the driver's later compiles of a shader are faster
//! versions of it.
//!
//! `CAIPI_DRIVER_BACKGROUND` says what is done:
//! - unset: left as the runtime has it.
//! - `off` (or `0`): off for the whole run.
//! - `streaming`: off only while the title streams heavily (its storage
//!   requests ask for at least [`ENTER`] bytes over a second), and on again
//!   once they have asked for less than [`LEAVE`] a second for [`CALM`]. The
//!   scenes that stream a whole new place in take a full 8-core CPU (9/12,
//!   the opening's scenes: the title's own code at twice its cost a frame,
//!   the streaming, and those threads at 1.6 cores), while the rest of the
//!   game, mostly bound by the card, keeps the driver's work on the shaders
//!   it runs. A watcher thread looks four times a second; it alone calls the
//!   runtime, so no frame waits on a switch.
//! - `alternate`: on and off in turn every [`TURN`], whatever the title streams:
//!   to measure what the work costs a frame, in one run at one place.
//! - `mix[:seconds]`: on until the title has presented for that long
//!   ([`LEARN`]), then off for the rest of the run, and the compute pipelines
//!   made before that, but those of a few heavy programs, made once more
//!   ([`crate::fresh`]).
//!
//! Windows lets the call through only with its Developer Mode on; otherwise
//! it refuses it (0x887A002D, DXGI_ERROR_SDK_COMPONENT_MISSING), said once,
//! and nothing else changes.

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_BACKGROUND_PROCESSING_MODE, D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED,
    D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK, D3D12_MEASUREMENTS_ACTION_KEEP_ALL,
    ID3D12Device, ID3D12Device6,
};
use windows::core::Interface;

/// Bytes the title's storage requests asked for, from the start.
static STREAMED: AtomicU64 = AtomicU64::new(0);

/// A storage request asking for `bytes` (its destination's size) is served.
pub fn streamed(bytes: u64) {
    STREAMED.fetch_add(bytes, Relaxed);
}

/// Bytes a second from which the work is turned off (`streaming`).
const ENTER: u64 = 256 << 20;
/// Bytes a second under which a second counts as calm.
const LEAVE: u64 = 64 << 20;
/// Calm this long, the work is turned on again.
const CALM: Duration = Duration::from_secs(8);
/// How often the watcher looks; a second is the last four looks.
const TICK: Duration = Duration::from_millis(250);
/// `alternate`'s turns.
const TURN: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Left,
    Off,
    Streaming,
    Alternate,
    Mix(Duration),
}

/// `mix`: how long the driver works on the title's shaders, unless told.
const LEARN: Duration = Duration::from_secs(120);

fn mode(raw: Option<&str>) -> Mode {
    match raw.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("off") || v == "0" => Mode::Off,
        Some(v) if v.eq_ignore_ascii_case("streaming") => Mode::Streaming,
        Some(v) if v.eq_ignore_ascii_case("alternate") => Mode::Alternate,
        Some(v) if v.eq_ignore_ascii_case("mix") => Mode::Mix(LEARN),
        Some(v) if v.to_ascii_lowercase().starts_with("mix:") => {
            Mode::Mix(v[4..].trim().parse().map_or(LEARN, Duration::from_secs))
        }
        _ => Mode::Left,
    }
}

fn set(device: &ID3D12Device6, to: D3D12_BACKGROUND_PROCESSING_MODE) -> windows::core::Result<()> {
    // SAFETY: a plain call on a live device; no event, no answer asked.
    unsafe {
        device.SetBackgroundProcessingMode(to, D3D12_MEASUREMENTS_ACTION_KEEP_ALL, None, None)
    }
}

/// At the host device's creation: does what `CAIPI_DRIVER_BACKGROUND` says.
pub(crate) fn start(device: &ID3D12Device) {
    let mode = mode(std::env::var("CAIPI_DRIVER_BACKGROUND").ok().as_deref());
    if mode == Mode::Left {
        return;
    }
    let device = match device.cast::<ID3D12Device6>() {
        Ok(device) => device,
        Err(error) => {
            tracing::warn!(%error, "host device: no ID3D12Device6; the runtime's background work is left as it is");
            return;
        }
    };
    match mode {
        Mode::Off => match set(
            &device,
            D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK,
        ) {
            Ok(()) => tracing::info!(
                "host device: the runtime's background work is off (CAIPI_DRIVER_BACKGROUND=off)"
            ),
            Err(error) => {
                tracing::warn!(%error, "host device: the runtime's background work could not be turned off")
            }
        },
        Mode::Streaming | Mode::Alternate | Mode::Mix(_) => {
            // Asked once now (allowed is what the runtime starts with), so
            // that a refusal is said at the start and nothing is watched.
            if let Err(error) = set(&device, D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED) {
                tracing::warn!(
                    %error,
                    "host device: the runtime's background work cannot be switched (Windows' Developer Mode off?); \
                     left as it is"
                );
                return;
            }
            /// The device, for the watcher: D3D12 devices are free-threaded.
            struct Sent(ID3D12Device6);
            // SAFETY: ID3D12Device6 may be called from any thread.
            unsafe impl Send for Sent {}
            impl Sent {
                fn take(self) -> ID3D12Device6 {
                    self.0
                }
            }
            let sent = Sent(device);
            let spawned = std::thread::Builder::new()
                .name("caipi-driver-background".into())
                .spawn(move || {
                    let device = sent.take();
                    match mode {
                        Mode::Alternate => alternate(&device),
                        Mode::Mix(learn) => mix(&device, learn),
                        _ => watch(&device),
                    }
                });
            match spawned {
                Ok(_) if matches!(mode, Mode::Mix(_)) => {
                    tracing::info!(?mode, "host device: the runtime's background work goes on for a while, then off (CAIPI_DRIVER_BACKGROUND=mix)");
                }
                Ok(_) if mode == Mode::Alternate => tracing::info!(
                    turn_s = TURN.as_secs(),
                    "host device: the runtime's background work goes on and off in turn \
                     (CAIPI_DRIVER_BACKGROUND=alternate)"
                ),
                Ok(_) => tracing::info!(
                    enter_mb_s = ENTER >> 20,
                    leave_mb_s = LEAVE >> 20,
                    calm_s = CALM.as_secs(),
                    "host device: the runtime's background work goes off while the title streams heavily \
                     (CAIPI_DRIVER_BACKGROUND=streaming)"
                ),
                Err(error) => {
                    tracing::warn!(%error, "host device: no thread to watch the streaming; work left on")
                }
            }
        }
        Mode::Left => {}
    }
}

/// What the watcher does with a second's bytes, `off` the state it is in and
/// `calm` how long the streaming has been calm: whether to switch, and the
/// calm time after.
fn step(off: bool, second: u64, calm: Duration) -> (bool, Duration) {
    if !off {
        (second >= ENTER, Duration::ZERO)
    } else if second < LEAVE {
        let calm = calm + TICK;
        (calm >= CALM, calm)
    } else {
        (false, Duration::ZERO)
    }
}

/// `mix`: the driver works on the shaders for `learn` of the title's upscaled frames, then stops.
fn mix(device: &ID3D12Device6, learn: Duration) {
    let mut played = Duration::ZERO;
    let mut last = crate::dlss::upscaled();
    while played < learn {
        std::thread::sleep(TICK);
        let now = crate::dlss::upscaled();
        if now != last {
            played += TICK;
        }
        last = now;
    }
    match set(device, D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK) {
        Ok(()) => {
            tracing::info!("driver background: off, what it made stays (CAIPI_DRIVER_BACKGROUND=mix)");
            crate::fresh::learned();
        }
        Err(error) => tracing::warn!(%error, "driver background: the switch was refused; left on"),
    }
}

/// `alternate`: a turn on, a turn off, each said as it begins.
fn alternate(device: &ID3D12Device6) {
    let mut off = false;
    loop {
        std::thread::sleep(TURN);
        let to = if off {
            D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED
        } else {
            D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK
        };
        if let Err(error) = set(device, to) {
            tracing::warn!(%error, "driver background: the switch was refused; left as it is from now on");
            return;
        }
        off = !off;
        tracing::info!("driver background: turn {}", if off { "off" } else { "on" });
    }
}

fn watch(device: &ID3D12Device6) {
    let mut last = STREAMED.load(Relaxed);
    let mut looks = [0u64; 4];
    let mut at = 0usize;
    let mut off = false;
    let mut calm = Duration::ZERO;
    let mut since = Instant::now();
    let mut switches = 0u32;
    loop {
        std::thread::sleep(TICK);
        let now = STREAMED.load(Relaxed);
        looks[at] = now.wrapping_sub(last);
        last = now;
        at = (at + 1) % looks.len();
        let second: u64 = looks.iter().sum();
        let (switch, after) = step(off, second, calm);
        calm = after;
        if !switch {
            continue;
        }
        let to = if off {
            D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED
        } else {
            D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK
        };
        let began = Instant::now();
        let result = {
            let _zone = caipi_tracy::zone!(
                "driver background: switch",
                "{}",
                if off { "on again" } else { "off" }
            );
            set(device, to)
        };
        if let Err(error) = result {
            tracing::warn!(%error, "driver background: the switch was refused; left as it is from now on");
            return;
        }
        let ms = began.elapsed().as_secs_f64() * 1e3;
        let lasted = since.elapsed().as_secs_f64();
        off = !off;
        since = Instant::now();
        calm = Duration::ZERO;
        switches += 1;
        let mb_s = second >> 20;
        if switches <= 64 {
            if off {
                tracing::info!(
                    mb_s,
                    ms,
                    on_s = lasted,
                    "driver background: off while the title streams"
                );
            } else {
                tracing::info!(
                    ms,
                    off_s = lasted,
                    "driver background: on again, the streaming calm"
                );
            }
        } else {
            tracing::debug!(off, mb_s, ms, lasted, "driver background: switched");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_is_left_unless_asked() {
        assert_eq!(mode(None), Mode::Left);
        assert_eq!(mode(Some("")), Mode::Left);
        assert_eq!(mode(Some("on")), Mode::Left);
        assert_eq!(mode(Some(" off ")), Mode::Off);
        assert_eq!(mode(Some("0")), Mode::Off);
        assert_eq!(mode(Some("Streaming")), Mode::Streaming);
        assert_eq!(mode(Some("alternate")), Mode::Alternate);
    }

    #[test]
    fn heavy_streaming_turns_it_off_and_a_long_calm_on_again() {
        // On: a light second stays on, a heavy one switches.
        assert_eq!(step(false, LEAVE, Duration::ZERO), (false, Duration::ZERO));
        assert_eq!(step(false, ENTER, Duration::ZERO), (true, Duration::ZERO));
        // Off: streaming between the two keeps it off and the calm at zero.
        assert_eq!(step(true, LEAVE, CALM - TICK), (false, Duration::ZERO));
        // Off: calm seconds add up, and switch once they reach CALM.
        let (switch, calm) = step(true, 0, Duration::ZERO);
        assert!(!switch);
        assert_eq!(calm, TICK);
        assert_eq!(step(true, LEAVE - 1, CALM - TICK), (true, CALM));
    }
}
