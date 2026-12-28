//! When the engine's frames begin and its pictures may be shown (`docs/PC_RENDER.md`, "Pace").
//!
//! The engine tells its device how long a frame is to be and then waits for events: the beginning of the next frame, which it only looks at and
//! goes on without, and the turn of the screen's picture, for which it does wait before each present. That holds it to its rate. Here one clock
//! stands for all of them. It ticks once in the length of a frame, counted from its start, so that being late once does not add up; and an event
//! happens once a tick, so no two waits for the same one end on one tick.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// What a wait of the engine's is for: that one counts its frames.
const FRAME: u32 = 0;
/// The engine begins its frame although the wait's time was up.
const BEGINS_ANYWAY: u32 = 2;
/// The shortest frame the engine asks for.
const SIXTIETH: Duration = Duration::from_micros(16_667);
/// Windows wakes a thread somewhat late: the end of a wait is not slept.
const AWAKE: Duration = Duration::from_micros(1500);
/// How long after a change of the player's the engine still asks for what was before.
const TOLD: Duration = Duration::from_millis(500);

/// How long a frame is when the engine asks for `asked` and the player wants at most `cap` of them a second. The engine's own settings end at 60,
/// so what is as short as that is as short as the player likes; what it wants longer (a film of 30 pictures a second) stays so.
fn length(asked: Duration, cap: Option<u32>) -> Duration {
    match cap.filter(|&c| c > 0).map(|c| Duration::from_secs(1) / c) {
        Some(least) if asked > SIXTIETH => asked.max(least),
        Some(least) => least,
        None => asked,
    }
}

/// Adapted from Tequila (bbf5e560) and larp-more-better v0.9.0 (GPL-3.0-or-later):
/// menus & loading screens cap at 60 FPS by default (`CAIPI_LOADING_FPS=0` disables), leaving gameplay uncapped.
fn parse_loading_cap(raw: Option<&str>) -> Duration {
    match raw.and_then(|s| s.trim().parse::<u32>().ok()) {
        Some(0) => Duration::ZERO,
        Some(fps @ 1..=1000) => Duration::from_micros(u64::from((1_000_000 + fps / 2) / fps)),
        _ => SIXTIETH,
    }
}

fn loading_cap() -> Duration {
    static CAP: OnceLock<Duration> = OnceLock::new();
    let cap = *CAP.get_or_init(|| parse_loading_cap(std::env::var("CAIPI_LOADING_FPS").ok().as_deref()));
    if !cap.is_zero() && super::frames::on_loading_screen() { cap } else { Duration::ZERO }
}

struct Clock {
    asked: Duration,
    /// The player's most, as it was last looked at (none: not yet), and when it went up from 30 or less.
    most: Option<Option<u32>>,
    raised: Option<Instant>,
    /// The length of a frame now, since when, and the tick that was then.
    every: Duration,
    since: Instant,
    first: u64,
    /// The tick the last wait for each event ended on.
    last: [u64; 3],
}

impl Clock {
    /// The player may have changed the most there may be. An engine that was held at 30 asks for frames of a thirtieth, and once more when it is
    /// told of the change; only later for what it wants itself.
    fn looks_at(&mut self, cap: Option<u32>, now: Instant) {
        let up = |cap: Option<u32>| cap.is_none_or(|n| n == 0 || n > 30);
        if self.most.is_some_and(|before| before != cap) {
            self.raised = (up(cap) && self.most.is_some_and(|before| !up(before))).then_some(now);
        }
        self.most = Some(cap);
        if self.asked > SIXTIETH && self.raised.is_some_and(|at| now.saturating_duration_since(at) < TOLD) {
            self.asked = SIXTIETH;
        }
    }

    /// Frames are `every` long from `now` on.
    fn set(&mut self, every: Duration, now: Instant) {
        // (Ticks only count up.)
        let first = self.last.into_iter().max().unwrap_or(0);
        (self.every, self.since, self.first) = (every, now, first);
    }

    /// The tick a wait for `event` that begins `now` and lasts `limit` at the most is to end on, and how long that takes. (Longer than `limit`: its
    /// time is up first.)
    fn next(&self, event: usize, limit: Duration, now: Instant) -> (u64, Duration) {
        let (gone, every) = (now.saturating_duration_since(self.since).as_nanos(), self.every.as_nanos().max(1));
        let last = self.last[event];
        let tick = (self.first + (gone / every) as u64 + 1).max(last + 1);
        let left = Duration::from_nanos((u128::from(tick - self.first) * every).saturating_sub(gone) as u64);
        // What has happened since the last wait for it ended is not waited for again: a frame that took longer than a tick goes on at once. (Not
        // for a wait that only looks.)
        if limit >= left && tick > last + 1 { (tick - 1, Duration::ZERO) } else { (tick, left) }
    }
}

/// See the module.
pub(super) struct Pace {
    clock: Mutex<Clock>,
    /// The most frames a second the player wants.
    cap: fn() -> Option<u32>,
    /// Is told that a frame begins, with the length it should have, and says its number.
    begins: fn(Duration) -> u64,
    /// Waits that ended with their event, of them at once, and with their time; microseconds slept.
    counts: [AtomicU64; 4],
}

impl Pace {
    pub(super) fn new(cap: fn() -> Option<u32>, begins: fn(Duration) -> u64) -> Pace {
        let clock = Clock { asked: SIXTIETH, most: None, raised: None, every: SIXTIETH, since: Instant::now(), first: 0, last: [0; 3] };
        Pace { clock: Mutex::new(clock), cap, begins, counts: Default::default() }
    }

    fn clock(&self) -> std::sync::MutexGuard<'_, Clock> {
        self.clock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The engine wants frames of so many microseconds (0: as it likes).
    pub(super) fn set(&self, microseconds: u32) {
        let asked = if microseconds == 0 { SIXTIETH } else { Duration::from_micros(microseconds.into()) };
        let every = {
            let mut c = self.clock();
            let (now, cap) = (Instant::now(), (self.cap)());
            c.asked = asked;
            c.looks_at(cap, now);
            let every = length(c.asked, cap).max(loading_cap());
            c.set(every, now);
            every
        };
        tracing::info!("PC renderer: the engine wants a frame every {microseconds} microseconds; it gets one every {every:?}");
    }

    /// Waits for an event, `milliseconds` at the most. Whether it came, and the number of the frame that begins with it.
    pub(super) fn wait(&self, event: u32, milliseconds: u32, how: u32) -> (bool, Option<u64>) {
        let place = (event as usize).min(2);
        let limit = Duration::from_millis(milliseconds.into());
        let loading = loading_cap();
        let (tick, left, every) = {
            let mut c = self.clock();
            let now = Instant::now();
            let cap = (self.cap)();
            c.looks_at(cap, now);
            let every = length(c.asked, cap).max(loading);
            if every != c.every {
                c.set(every, now);
            }
            let (tick, left) = c.next(place, limit, now);
            (tick, left, every)
        };
        let came = left <= limit;
        let slept = left.min(limit);
        if loading.is_zero() {
            sleep(slept);
        } else if !slept.is_zero() {
            // Leave the CPU to the loading threads instead of spinning.
            std::thread::sleep(slept);
        }
        if came {
            let mut c = self.clock();
            c.last[place] = c.last[place].max(tick);
        }
        let [with, at_once, without, time] = &self.counts;
        if came { with } else { without }.fetch_add(1, Relaxed);
        at_once.fetch_add((came && left.is_zero()).into(), Relaxed);
        time.fetch_add(slept.as_micros() as u64, Relaxed);
        let begins = event == FRAME && (came || how & BEGINS_ANYWAY != 0);
        (came, begins.then(|| (self.begins)(every)))
    }

    pub(super) fn line(&self) -> String {
        let (asked, every) = {
            let c = self.clock();
            (c.asked, c.every)
        };
        let [with, at_once, without, time] = self.counts.each_ref().map(|c| c.load(Relaxed));
        format!("pace: a frame every {every:?} (the engine asks for {asked:?}); {with} waits for an event, {at_once} of them over at once, {without} that only looked; slept {} ms in all", time / 1000)
    }
}

fn sleep(time: Duration) {
    if time.is_zero() {
        return;
    }
    let until = Instant::now() + time;
    if let Some(most) = time.checked_sub(AWAKE) {
        std::thread::sleep(most);
    }
    while Instant::now() < until {
        std::hint::spin_loop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn a_frame_is_as_long_as_the_engine_and_the_player_want() {
        let of = |us, cap| length(Duration::from_micros(us), cap).as_micros();
        assert_eq!([None, Some(0), Some(60), Some(240), Some(40), Some(30)].map(|cap| of(16_667, cap)), [16_667, 16_667, 16_666, 4_166, 25_000, 33_333]);
        // Shorter than its shortest is no shorter than the player's.
        assert_eq!((of(8_333, None), of(8_333, Some(60))), (8_333, 16_666));
        // What it wants longer stays; a player who wants fewer gets fewer.
        assert_eq!([None, Some(240), Some(20)].map(|cap| of(33_333, cap)), [33_333, 33_333, 50_000]);
    }

    #[test]
    fn an_event_happens_once_a_tick_and_lateness_does_not_add_up() {
        let start = Instant::now();
        let mut c = Clock { asked: SIXTIETH, most: None, raised: None, every: 10 * MS, since: start, first: 0, last: [0; 3] };
        let ever = 1000 * MS;
        assert_eq!(c.next(2, ever, start + 3 * MS), (1, 7 * MS));
        c.last[2] = 1;
        // Woken a little early: the next one is a tick later all the same. Another event has its own.
        assert_eq!(c.next(2, ever, start + 9 * MS), (2, 11 * MS));
        assert_eq!(c.next(0, ever, start + 9 * MS), (1, MS));
        // A little late: the wait is shorter by that.
        assert_eq!(c.next(2, ever, start + 12 * MS), (2, 8 * MS));
        // Late by more than a tick: over at once, on the tick that passed; and then in step again.
        assert_eq!(c.next(2, ever, start + 34 * MS), (3, Duration::ZERO));
        c.last[2] = 3;
        assert_eq!(c.next(2, ever, start + 34 * MS), (4, 6 * MS));
        // One that only looks finds nothing unless the tick is that near.
        assert_eq!(c.next(0, Duration::ZERO, start + 34 * MS), (4, 6 * MS));
        // Frames of another length count on from the last tick.
        c.set(20 * MS, start + 50 * MS);
        assert_eq!(c.next(2, ever, start + 55 * MS), (4, 15 * MS));
        assert_eq!(c.next(0, ever, start + 55 * MS), (3, Duration::ZERO));
    }

    #[test]
    fn a_limit_the_player_lifts_is_lifted_at_once() {
        let start = Instant::now();
        let thirtieth = Duration::from_micros(33_333);
        let clock = || Clock { asked: thirtieth, most: None, raised: None, every: thirtieth, since: start, first: 0, last: [0; 3] };
        // Held at 30, and so asked for; then 60 is chosen. What the engine asks for just after that is from before.
        let mut c = clock();
        c.looks_at(Some(30), start);
        assert_eq!(c.asked, thirtieth);
        c.looks_at(Some(60), start + 100 * MS);
        assert_eq!(c.asked, SIXTIETH);
        c.asked = thirtieth;
        c.looks_at(Some(60), start + 140 * MS);
        assert_eq!(c.asked, SIXTIETH);
        // A film later on has its 30 pictures.
        c.asked = thirtieth;
        c.looks_at(Some(60), start + 5000 * MS);
        assert_eq!(c.asked, thirtieth);
        // And it keeps them when the player goes from one limit above that to another, or down.
        for cap in [Some(120), None, Some(30)] {
            c.looks_at(cap, start + 6000 * MS);
            assert_eq!(c.asked, thirtieth, "{cap:?}");
        }
        // The limit there is at the start is no change.
        let mut c = clock();
        c.looks_at(Some(240), start);
        assert_eq!(c.asked, thirtieth);
    }

    #[test]
    fn a_frame_is_counted_where_it_begins() {
        super::super::frames::set_loading_for_test(false);
        static BEGAN: AtomicU64 = AtomicU64::new(0);
        let p = Pace::new(|| Some(200), |every| {
            assert_eq!(every, 5 * MS);
            BEGAN.fetch_add(1, Relaxed) + 1
        });
        p.set(16_667);
        // The engine's loop: it looks whether its frame may begin and begins it, and waits for the turn of the picture.
        let began = Instant::now();
        for n in 1..=10 {
            assert_eq!(p.wait(FRAME, 0, BEGINS_ANYWAY).1, Some(n));
            assert_eq!(p.wait(2, u32::MAX, 0), (true, None));
        }
        let took = began.elapsed();
        assert!(took >= 49 * MS && took < 90 * MS, "{took:?}");
        // One that only looks, and does not begin it.
        assert_eq!(p.wait(FRAME, 0, 0), (false, None));
        assert_eq!(BEGAN.load(Relaxed), 10);
        // And one that waits for it.
        assert_eq!(p.wait(FRAME, u32::MAX, 0), (true, Some(11)));
    }
}
