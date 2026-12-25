//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie
//! the clock to presentation if a title paces by them.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);

struct Clock {
    start: Instant,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);
/// Configured frame-rate cap from `CAIPI_FRAME_RATE` / `settings.ini` (0 = title's own).
/// The Series S executable only requests 30 Hz (33333 us) or 60 Hz (16667 us / 0)
/// via `SetFrameIntervalX`, so a configured cap above 30 other than 60 (40, 50,
/// 120, 240) overrides the 60 Hz ask here.
static CONFIGURED_FPS: AtomicU64 = AtomicU64::new(0);
static LIVE_OVERRIDE_NS: AtomicU64 = AtomicU64::new(0);
static LIVE_OVERRIDE_UNTIL: AtomicU64 = AtomicU64::new(0);

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn interval_for_fps(fps: u64) -> Duration {
    Duration::from_nanos((1_000_000_000u64 / fps.max(1)).max(1))
}

/// Remembers the configured `frame_rate` cap without starting the clock before
/// the title does.
pub fn configure_fps(fps: Option<u32>) {
    CONFIGURED_FPS.store(u64::from(fps.unwrap_or(0)), Ordering::Relaxed);
}

/// The player's cap on frames a second (none: as many as the title likes),
/// for the native renderer, which has a clock of its own (`crate::native`).
pub fn configured() -> Option<u32> {
    u32::try_from(CONFIGURED_FPS.load(Ordering::Relaxed)).ok().filter(|&fps| fps > 0)
}

/// Applies a live `frame_rate` change from the F10 settings menu immediately
/// and shields the clock briefly against stale `SetFrameIntervalX` calls
/// emitted during the same settings commit.
pub fn apply_live_fps(fps: Option<u32>) {
    configure_fps(fps);
    let Some(fps) = fps.filter(|&f| f > 0) else {
        LIVE_OVERRIDE_NS.store(0, Ordering::Relaxed);
        LIVE_OVERRIDE_UNTIL.store(0, Ordering::Relaxed);
        return;
    };
    let interval = interval_for_fps(u64::from(fps));
    LIVE_OVERRIDE_NS.store(interval.as_nanos() as u64, Ordering::Relaxed);
    LIVE_OVERRIDE_UNTIL.store(current().saturating_add(10), Ordering::Relaxed);
    let mut c = clock();
    if c.is_some() {
        let first = LAST
            .iter()
            .map(|t| t.load(Ordering::Relaxed))
            .max()
            .unwrap_or(0);
        *c = Some(Clock {
            start: Instant::now(),
            interval,
            first,
        });
        tracing::info!(fps, ?interval, "frame interval: applied live");
    }
}

fn effective_interval(asked_us: u32) -> Duration {
    let override_ns = LIVE_OVERRIDE_NS.load(Ordering::Relaxed);
    if override_ns != 0 {
        if current() <= LIVE_OVERRIDE_UNTIL.load(Ordering::Relaxed) {
            return Duration::from_nanos(override_ns);
        }
        LIVE_OVERRIDE_NS.store(0, Ordering::Relaxed);
    }
    let cfg = CONFIGURED_FPS.load(Ordering::Relaxed);
    match asked_us {
        // The title asks 60 Hz for every cap above 30 (40 and 50 too):
        // the configured cap gives the interval instead.
        0 | 16_666 | 16_667 if cfg > 30 && cfg != 60 => interval_for_fps(cfg),
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    }
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HRESULT {
    let interval = effective_interval(length);
    tracing::info!(asked_us = length, ?interval, "frame interval: asked by the title");
    // A new interval starts from now, after the last tick handed out.
    let first = LAST
        .iter()
        .map(|t| t.load(Ordering::Relaxed))
        .max()
        .unwrap_or(0);
    *clock() = Some(Clock {
        start: Instant::now(),
        interval,
        first,
    });
    S_OK
}

/// The clock's interval now (a sixtieth before the title set one).
fn clock_interval() -> Duration {
    clock().as_ref().map_or(SIXTIETH, |c| c.interval)
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

/// The next tick after now and after the last one a wait for `kind` ended
/// on (an event happens once per tick: a wait woken a little early must not
/// let the next one end on the same tick), and how long until it.
fn next_tick(kind: u32) -> (u64, Duration) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval: effective_interval(0),
        first: 0,
    });
    let elapsed = c.start.elapsed().as_nanos();
    let interval = c.interval.as_nanos().max(1);
    let tick =
        (c.first + (elapsed / interval + 1) as u64).max(last(kind).load(Ordering::Relaxed) + 1);
    let at = u128::from(tick - c.first) * interval;
    (
        tick,
        Duration::from_nanos(at.saturating_sub(elapsed) as u64),
    )
}

/// The title's submit thread begins a frame, at the origin event ([`wait`];
/// the native renderer's, `crate::native`): its number.
pub(crate) fn begun() -> u64 {
    let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
    // The title's frame as it begins one: the origin event's new token.
    caipi_tracy::frame_mark_named!("title frame (origin event)");
    crate::host::tick();
    crate::stall::start();
    crate::reflex::submit_begin();
    frame
}

/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    caipi_tracy::title_thread_name("title: waits for frame events");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::FrameWait);
    let origin = kind == ORIGIN;
    let (mut tick, mut wait) = next_tick(kind);
    let limit = Duration::from_millis(u64::from(timeout_ms));
    // A poll: its time is up before the clock's next tick can come.
    let _timed = crate::framewaits::call(if limit < clock_interval() {
        crate::framewaits::Call::EventPoll
    } else {
        crate::framewaits::Call::EventWait
    });
    // A blocking wait for an event that has happened since the last wait
    // for it ended (a frame took longer than a tick) ends at once, on the
    // tick that passed: sleeping on to the next one cost 17 ms of every
    // 730 ms frame (one run: "2.0 frame waits sleeping 16.8 ms"). Polls (a
    // time-out shorter than a tick) answer as before.
    if limit >= wait
        && tick > last(kind).load(Ordering::Relaxed) + 1
    {
        tick -= 1;
        wait = Duration::ZERO;
    }
    crate::framewaits::slept(wait.min(limit).as_micros() as u64);
    let hr = if wait > limit {
        std::thread::sleep(limit);
        TIMEOUT
    } else {
        std::thread::sleep(wait);
        last(kind).fetch_max(tick, Ordering::Relaxed);
        S_OK
    };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, wait.min(limit).as_micros() as u64);
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = begun();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::trace!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait: returned"
    );
    hr
}

/// Device method: no statistics are kept, so none are returned.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_fps_overrides_console_60hz_fallback() {
        let saved_frame = FRAME.load(Ordering::Relaxed);
        FRAME.store(100, Ordering::Relaxed);

        configure_fps(Some(120));
        assert_eq!(effective_interval(16_667), Duration::from_nanos(8_333_333));
        assert_eq!(effective_interval(0), Duration::from_nanos(8_333_333));
        // Explicit 30 Hz asks stay intact when not in a live override window.
        assert_eq!(effective_interval(33_333), Duration::from_micros(33_333));

        configure_fps(Some(40));
        assert_eq!(effective_interval(16_667), Duration::from_micros(25_000));
        assert_eq!(effective_interval(0), Duration::from_micros(25_000));

        configure_fps(Some(50));
        assert_eq!(effective_interval(16_667), Duration::from_micros(20_000));
        assert_eq!(effective_interval(33_333), Duration::from_micros(33_333));

        configure_fps(Some(60));
        assert_eq!(effective_interval(16_667), Duration::from_micros(16_667));
        assert_eq!(effective_interval(0), SIXTIETH);

        apply_live_fps(Some(144));
        assert_eq!(effective_interval(33_333), Duration::from_nanos(1_000_000_000 / 144));
        FRAME.store(200, Ordering::Relaxed);
        assert_eq!(effective_interval(16_667), Duration::from_nanos(1_000_000_000 / 144));
        assert_eq!(effective_interval(33_333), Duration::from_micros(33_333));

        apply_live_fps(None);
        assert_eq!(effective_interval(16_667), Duration::from_micros(16_667));
        FRAME.store(saved_frame, Ordering::Relaxed);
    }
}
