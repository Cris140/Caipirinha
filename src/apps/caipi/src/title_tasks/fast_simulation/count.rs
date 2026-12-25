//! What each part of Fast Simulation skipped, seen and hidden apart, said in
//! the log every ten seconds by a thread of its own: the title's threads only
//! count, each in a place few others write to.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use caipi_hle::fast_simulation::{Mode, mode};

const EVERY: Duration = Duration::from_secs(10);
const SHARDS: usize = 16;

#[repr(align(64))]
struct Shard {
    asked: AtomicU64,
    seen: AtomicU64,
    hidden: AtomicU64,
}

/// The updates of one part: those that came by, and those skipped.
pub(super) struct Count {
    what: &'static str,
    shards: [Shard; SHARDS],
}

thread_local! {
    static SHARD: usize = {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        NEXT.fetch_add(1, Relaxed) % SHARDS
    };
}

impl Shard {
    const fn new() -> Shard {
        Shard { asked: AtomicU64::new(0), seen: AtomicU64::new(0), hidden: AtomicU64::new(0) }
    }
}

impl Count {
    const fn new(what: &'static str) -> Count {
        Count { what, shards: [const { Shard::new() }; SHARDS] }
    }

    #[inline]
    fn shard(&self) -> &Shard {
        // A thread at its end has no place of its own any more.
        &self.shards[SHARD.try_with(|s| *s).unwrap_or(0)]
    }

    /// One more came by and went the title's way.
    #[inline]
    pub(super) fn ran(&self) {
        self.shard().asked.fetch_add(1, Relaxed);
    }

    /// One more came by and was skipped; `seen`: by one of the four views.
    #[inline]
    pub(super) fn skipped(&self, seen: bool) {
        let shard = self.shard();
        shard.asked.fetch_add(1, Relaxed);
        if seen { &shard.seen } else { &shard.hidden }.fetch_add(1, Relaxed);
    }

    /// Asked, seen and skipped, hidden and skipped, since the start.
    pub(super) fn all(&self) -> [u64; 3] {
        self.shards.iter().fold([0; 3], |[asked, seen, hidden], s| {
            [asked + s.asked.load(Relaxed), seen + s.seen.load(Relaxed), hidden + s.hidden.load(Relaxed)]
        })
    }
}

pub(super) static PEOPLE: Count = Count::new("people");
/// Of the people, those the levels put past the first: not a skip, but how
/// many are updated at our rates and not the title's.
pub(super) static LEVELS: Count = Count::new("people at lower rates");
pub(super) static PHYSICS: Count = Count::new("people after physics");
pub(super) static AFTER_CAMERA: Count = Count::new("people after camera");
pub(super) static EFFECTS: Count = Count::new("vehicle effects");
pub(super) static VEHICLES: Count = Count::new("vehicle ticks");
pub(super) static DRIVERS: Count = Count::new("drivers");
pub(super) static VEHICLE_PARTS: Count = Count::new("vehicle animations");
pub(super) static OBJECTS: Count = Count::new("objects");
pub(super) static POSES: Count = Count::new("far vehicle poses");
pub(super) static MATERIALS: Count = Count::new("far materials");
pub(super) static TEXTURES: Count = Count::new("texture answers");
pub(super) static SOUND: Count = Count::new("sound passes");

static ALL: [&Count; 13] = [
    &PEOPLE,
    &LEVELS,
    &PHYSICS,
    &AFTER_CAMERA,
    &EFFECTS,
    &VEHICLES,
    &DRIVERS,
    &VEHICLE_PARTS,
    &OBJECTS,
    &POSES,
    &MATERIALS,
    &TEXTURES,
    &SOUND,
];

/// What is said of one part: nothing if none of it came by.
fn line(what: &str, before: [u64; 3], now: [u64; 3], seconds: f64) -> Option<String> {
    let [asked, seen, hidden]: [f64; 3] = std::array::from_fn(|i| now[i].wrapping_sub(before[i]) as f64 / seconds);
    (asked > 0.0).then(|| format!("{what} {hidden:.0} + {seen:.0} of {asked:.0}"))
}

/// Starts the thread that says it.
pub(super) fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Err(error) = std::thread::Builder::new().name("caipi-fastsim".into()).spawn(say) {
            tracing::warn!(%error, "Fast Simulation: no thread to say what is counted");
        }
    });
}

fn say() {
    let mut before = [[0; 3]; ALL.len()];
    let mut was = Mode::Off;
    loop {
        std::thread::sleep(EVERY);
        let now = ALL.map(Count::all);
        let lines: Vec<String> = (0..ALL.len())
            .filter_map(|i| line(ALL[i].what, before[i], now[i], EVERY.as_secs_f64()))
            .collect();
        let mode = mode();
        if !lines.is_empty() || mode != was {
            tracing::info!(
                ?mode,
                slowest = super::crowd::slowest(),
                "Fast Simulation, skipped per second (hidden + seen of all that came by): {}",
                lines.join("; ")
            );
        }
        (before, was) = (now, mode);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seen_and_hidden_are_counted_apart_from_every_thread() {
        static COUNT: Count = Count::new("a test");
        std::thread::scope(|s| {
            for _ in 0..40 {
                s.spawn(|| {
                    COUNT.ran();
                    COUNT.skipped(true);
                    COUNT.skipped(false);
                    COUNT.skipped(false);
                });
            }
        });
        assert_eq!(COUNT.all(), [160, 40, 80]);
        assert_eq!(line("x", [0; 3], COUNT.all(), 10.0).unwrap(), "x 8 + 4 of 16");
        assert_eq!(line("x", COUNT.all(), COUNT.all(), 10.0), None);
    }
}
