//! The engine's frames as the rest of the program counts them: which one it is at, how many a second the player wants at the most, whether the world
//! is drawn yet, and how fast they are shown.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::slow::Slow;
use crate::outside::outside;

/// Films, menus and the pictures while the game loads have a few hundred draws; the world has thousands.
const WORLD: u64 = 1000;
/// How often the log hears of the rate.
const SAID: Duration = Duration::from_secs(5);

static BEGUN: AtomicU64 = AtomicU64::new(0);
static IN_THE_WORLD: AtomicBool = AtomicBool::new(false);
static ON_LOADING: AtomicBool = AtomicBool::new(false);

/// At most so many frames a second; none: as many as the engine likes.
pub(super) fn most() -> Option<u32> {
    (outside().most_frames)().filter(|&n| n > 0)
}

/// The number of the frame the engine is at.
pub fn now() -> u64 {
    BEGUN.load(Relaxed)
}

/// The world has been drawn: the game is past its menus.
pub fn world_drawn() -> bool {
    IN_THE_WORLD.load(Relaxed)
}

/// True while menus, intros, or loading screens are showing (< 1000 draws in the latest frame).
pub(super) fn on_loading_screen() -> bool {
    ON_LOADING.load(Relaxed)
}

#[cfg(test)]
pub(super) fn set_loading_for_test(on: bool) {
    ON_LOADING.store(on, Relaxed);
}

/// A frame begins: its number.
pub(super) fn begins(_: Duration) -> u64 {
    let number = BEGUN.fetch_add(1, Relaxed) + 1;
    (crate::outside::outside().begins)(number);
    number
}

/// All draws since the start.
static DRAWN: AtomicU64 = AtomicU64::new(0);

/// A frame is over; `draws`: all since the start.
pub(super) fn ends(draws: u64) {
    let this_frame = draws.saturating_sub(DRAWN.swap(draws, Relaxed));
    let world = this_frame >= WORLD;
    ON_LOADING.store(!world, Relaxed);
    if world {
        IN_THE_WORLD.store(true, Relaxed);
    }
}

/// How many the window has shown.
pub(super) fn so_far() -> u64 {
    SHOWN.all.load(Relaxed)
}

/// It shows another one.
pub(super) fn shown() {
    static RATE: Mutex<Option<Rate>> = Mutex::new(None);
    let now = Instant::now();
    let (past, slow) = {
        let mut rate = RATE.lock().unwrap_or_else(PoisonError::into_inner);
        let rate = rate.get_or_insert_with(|| Rate::from(now, Duration::ZERO));
        let (took, usual) = (now.saturating_duration_since(rate.last), SHOWN.usual());
        SHOWN.one(took);
        if world_drawn() {
            crate::engine::jobs::frame(took);
        }
        rate.slow.frame(so_far(), took, usual);
        let past = rate.one(now);
        let slow = if past.is_some() { rate.slow.told() } else { Vec::new() };
        (past, slow)
    };
    if let Some(past) = past {
        let memory = super::card::memory();
        tracing::info!("{past}{}", memory.map_or(String::new(), |memory| format!("; {}", super::card::memory_line(memory))));
        slow.iter().for_each(|long| tracing::info!("{long}"));
    }
}

/// The frames the window has shown: how many, and how long the last of them took (microseconds), each in the place its number leaves over.
struct Shown {
    all: AtomicU64,
    took: [AtomicU32; 1 << 14],
}

static SHOWN: Shown = Shown { all: AtomicU64::new(0), took: [const { AtomicU32::new(0) }; 1 << 14] };

impl Shown {
    /// One more. (One thread shows them.)
    fn one(&self, took: Duration) {
        let n = self.all.load(Relaxed);
        self.took[n as usize % self.took.len()].store(took.as_micros().try_into().unwrap_or(u32::MAX), Relaxed);
        self.all.store(n + 1, Relaxed);
    }

    /// The one in the middle of the last ninety, by how long they took: a few long ones do not change that.
    fn usual(&self) -> Duration {
        let mut last = [0; 90];
        let n = self.back().zip(&mut last).map(|(took, to)| *to = took).count();
        if n < last.len() / 3 {
            return Duration::ZERO;
        }
        Duration::from_micros(u64::from(*last[..n].select_nth_unstable(n / 2).1))
    }

    /// How long they took, from the last one back. (The first is left out: nobody knows how long it took. So is the one whose place the next gets.)
    fn back(&self) -> impl Iterator<Item = u32> {
        let all = self.all.load(Relaxed);
        (all.saturating_sub(self.took.len() as u64 - 1).max(1)..all).rev().map(|n| self.took[n as usize % self.took.len()].load(Relaxed))
    }
}

/// How fast frames come.
struct Rate {
    since: Instant,
    last: Instant,
    frames: u32,
    longest: Duration,
    /// How long one took in the time before (nought: nobody knows), and how many have taken more than twice that since: what a player feels.
    usual: Duration,
    long: u32,
    slow: Slow,
}

/// Some seconds of frames.
struct Past {
    frames: u32,
    gone: Duration,
    longest: Duration,
    long: u32,
}

impl std::fmt::Display for Past {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (each, longest) = (self.gone.as_secs_f64() / f64::from(self.frames), self.longest.as_secs_f64());
        write!(f, "{:.1} fps, {:.1} ms a frame, the longest {:.1} ms", 1.0 / each, each * 1000.0, longest * 1000.0)?;
        if self.long > 0 { write!(f, ", {} long", self.long) } else { Ok(()) }
    }
}

impl Rate {
    fn from(now: Instant, usual: Duration) -> Rate {
        Rate { since: now, last: now, frames: 0, longest: Duration::ZERO, usual, long: 0, slow: Slow::default() }
    }

    /// Another frame; what the last seconds were like, if it is time to say so.
    fn one(&mut self, now: Instant) -> Option<Past> {
        let took = now.saturating_duration_since(self.last);
        // (The one it begins with took no time that anybody knows of.)
        self.frames += u32::from(now != self.since);
        self.last = now;
        self.longest = self.longest.max(took);
        self.long += u32::from(!self.usual.is_zero() && took > 2 * self.usual);
        let gone = now.saturating_duration_since(self.since);
        if gone < SAID || self.frames == 0 {
            return None;
        }
        let past = Past { frames: self.frames, gone, longest: self.longest, long: self.long };
        *self = Rate { slow: std::mem::take(&mut self.slow), ..Rate::from(now, gone / past.frames) };
        Some(past)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rate_is_said_every_few_seconds_with_the_longest_frame() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut rate = Rate::from(start, Duration::ZERO);
        let one = |rate: &mut Rate, now| rate.one(now).map(|past| (past.to_string(), past.frames));
        assert_eq!(one(&mut rate, start), None);
        // Twenty a second, one of them late. (Nobody knows yet what is usual.)
        let said: Vec<_> = (1..=97).map(|i| i * 50).chain([4990, 5000, 5050]).filter_map(|ms| one(&mut rate, at(ms))).collect();
        assert_eq!(said, [("19.8 fps, 50.5 ms a frame, the longest 140.0 ms".to_owned(), 99)]);
        // The next count begins where that one ended, and knows what is usual.
        assert_eq!((rate.since, rate.frames, rate.usual), (at(5000), 1, Duration::from_millis(5000) / 99));
        let said: Vec<_> = [5140, 5200, 5310].into_iter().chain((7..=100).map(|i| 5010 + i * 50)).filter_map(|ms| one(&mut rate, at(ms))).collect();
        assert_eq!(said, [("19.6 fps, 51.1 ms a frame, the longest 110.0 ms, 1 long".to_owned(), 98)]);
        assert_eq!(one(&mut rate, at(17000)), Some(("0.1 fps, 6990.0 ms a frame, the longest 6990.0 ms, 1 long".to_owned(), 1)));
    }

    #[test]
    fn what_is_usual_a_few_long_ones_do_not_change() {
        let shown = Shown { all: AtomicU64::new(0), took: [const { AtomicU32::new(0) }; 1 << 14] };
        let some = |n, ms| (0..n).for_each(|_| shown.one(Duration::from_millis(ms)));
        some(30, 16);
        assert_eq!(shown.usual(), Duration::ZERO, "too few");
        some(1, 16);
        assert_eq!(shown.usual(), Duration::from_millis(16));
        some(20, 300);
        some(60, 17);
        assert_eq!(shown.usual(), Duration::from_millis(17));
        // It follows when they get longer for good.
        some(44, 40);
        assert_eq!(shown.usual(), Duration::from_millis(17));
        some(2, 40);
        assert_eq!(shown.usual(), Duration::from_millis(40));
    }

    #[test]
    fn the_world_is_a_frame_of_many_draws() {
        for draws in [300, 900, 1899] {
            ends(draws);
            assert!(!world_drawn());
        }
        ends(2899);
        ends(2900);
        assert!(world_drawn());
    }
}
