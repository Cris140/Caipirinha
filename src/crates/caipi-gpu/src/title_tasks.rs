//! `CAIPI_TITLE_TASKS` (experimental, off unless set): one switch for many
//! small savings, adapted from GPL-3.0 code of another project, each too small
//! to tell alone (12/23: 0.01 to 0.3 ms of a 20 ms frame).
//!
//! - `CAIPI_TITLE_TASKS_WITHOUT` leaves items out by name ([`NAMES`], commas
//!   between them), to find which one is behind a fault without building
//!   again.
//! - `CAIPI_TITLE_TASKS_CHECK=1` has the items that can do so run the title's own
//!   code beside ours now and then and count where the two differ
//!   ([`Check`]).
//!
//! An item asks [`Item::on`] (or tests the byte at [`flag`]) where it can
//! change its way at any call, so that `CAIPI_CPU_PACK=alternate` with
//! `CAIPI_CPU_PACK_TURN=title_tasks` compares both ways in one run; [`asked`]
//! where the way is chosen once, and then it stays on in both turns.
//!
//! What is counted ([`Count`]) and compared is said in the log every
//! [`EVERY`], by a thread of its own: the title's threads never log.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::pack::{self, Part};

const EVERY: Duration = Duration::from_secs(10);

/// Every item, by the name that leaves it out.
pub const NAMES: [&str; 29] = [
    // Jobs of the title's own.
    "dependencies", "objects", "spheres", "buckets", "sort", "marks",
    // What its loops read next, asked for ahead.
    "ahead", "keep", "lots",
    // Its drawing.
    "emit", "records", "lights",
    // Its tests of what is seen.
    "views", "boxes", "grids", "occluders",
    // Its simulation.
    "wake", "locks", "waiters", "transforms", "curves", "slots", "pose",
    // The card.
    "rtjoin", "shaders",
    // The thread that submits.
    "sweep",
    // The title's memory and its sound.
    "smalltextures", "opus", "mixer",
];

fn left_out(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or_default().split(',').map(|n| n.trim().to_ascii_lowercase()).filter(|n| !n.is_empty()).collect()
}

/// Whether the item `name` was not left out by `CAIPI_TITLE_TASKS_WITHOUT`.
fn kept(name: &str) -> bool {
    static WITHOUT: OnceLock<Vec<String>> = OnceLock::new();
    debug_assert!(NAMES.contains(&name), "{name} is in no list");
    let without = WITHOUT.get_or_init(|| {
        let names = left_out(std::env::var("CAIPI_TITLE_TASKS_WITHOUT").ok().as_deref());
        let unknown: Vec<_> = names.iter().filter(|n| !NAMES.contains(&n.as_str())).collect();
        if !unknown.is_empty() {
            tracing::warn!(?unknown, "CAIPI_TITLE_TASKS_WITHOUT: names no item has");
        }
        names
    });
    !without.iter().any(|n| n == name)
}

/// Whether the item `name` is on at any time of the run: for what is chosen
/// once.
pub fn asked(name: &str) -> bool {
    pack::asked(Part::TitleTasks) && kept(name)
}

/// The address of a byte that is 1 while the switch is on, else 0, for code
/// put into the title.
pub fn flag() -> usize {
    pack::title_tasks_flag()
}

/// An item where it can change its way at any call: `static SORT: Item =
/// Item::new("sort");`.
pub struct Item {
    name: &'static str,
    kept: OnceLock<bool>,
}

impl Item {
    pub const fn new(name: &'static str) -> Item {
        Item { name, kept: OnceLock::new() }
    }

    /// Whether it is on now.
    #[inline]
    pub fn on(&self) -> bool {
        pack::on(Part::TitleTasks) && *self.kept.get_or_init(|| kept(self.name))
    }
}

/// Whether `CAIPI_TITLE_TASKS_CHECK` asks for the comparisons.
pub fn checking() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("CAIPI_TITLE_TASKS_CHECK").is_ok_and(|v| v.trim() == "1"))
}

/// Something counted, said per second and in all.
pub struct Count {
    what: &'static str,
    n: AtomicU64,
    once: std::sync::Once,
}

/// Something that goes up and down, said as it is.
pub struct Level {
    what: &'static str,
    n: AtomicU64,
    once: std::sync::Once,
}

/// Calls whose result was compared with the title's own.
pub struct Check {
    what: &'static str,
    /// One call in this many is compared.
    one_in: u64,
    calls: AtomicU64,
    compared: AtomicU64,
    differ: AtomicU64,
    /// Of the first that differed.
    first: OnceLock<String>,
    once: std::sync::Once,
}

static COUNTS: Mutex<Vec<&'static Count>> = Mutex::new(Vec::new());
static LEVELS: Mutex<Vec<&'static Level>> = Mutex::new(Vec::new());
static CHECKS: Mutex<Vec<&'static Check>> = Mutex::new(Vec::new());

impl Count {
    pub const fn new(what: &'static str) -> Count {
        Count { what, n: AtomicU64::new(0), once: std::sync::Once::new() }
    }

    /// Counts `n` more. One line of memory for all threads: not for what
    /// happens more than some thousands of times a frame.
    #[inline]
    pub fn add(&'static self, n: u64) {
        self.once.call_once(|| COUNTS.lock().unwrap_or_else(|e| e.into_inner()).push(self));
        self.n.fetch_add(n, Relaxed);
    }
}

impl Level {
    pub const fn new(what: &'static str) -> Level {
        Level { what, n: AtomicU64::new(0), once: std::sync::Once::new() }
    }

    /// It is `n` now.
    #[inline]
    pub fn set(&'static self, n: u64) {
        self.once.call_once(|| LEVELS.lock().unwrap_or_else(|e| e.into_inner()).push(self));
        self.n.store(n, Relaxed);
    }
}

impl Check {
    pub const fn new(what: &'static str, one_in: u64) -> Check {
        Check {
            what,
            one_in,
            calls: AtomicU64::new(0),
            compared: AtomicU64::new(0),
            differ: AtomicU64::new(0),
            first: OnceLock::new(),
            once: std::sync::Once::new(),
        }
    }

    /// Whether this call is one to compare.
    #[inline]
    pub fn due(&'static self) -> bool {
        checking() && self.calls.fetch_add(1, Relaxed).is_multiple_of(self.one_in)
    }

    /// The call compared came out the `same`, or not: `how` says where, for
    /// the first of them.
    pub fn found(&'static self, same: bool, how: impl FnOnce() -> String) {
        self.once.call_once(|| CHECKS.lock().unwrap_or_else(|e| e.into_inner()).push(self));
        self.compared.fetch_add(1, Relaxed);
        if !same {
            self.differ.fetch_add(1, Relaxed);
            self.first.get_or_init(how);
        }
    }
}

/// Starts the thread that says what was counted, if the switch is on. Call
/// once, before the title runs.
pub fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !pack::asked(Part::TitleTasks) {
        return;
    }
    ONCE.call_once(|| {
        let out: Vec<_> = NAMES.iter().filter(|n| !kept(n)).collect();
        tracing::info!(?out, check = checking(), "the title's jobs done by code of ours are on (CAIPI_TITLE_TASKS)");
        if let Err(error) = std::thread::Builder::new().name("caipi-tasks".into()).spawn(say) {
            tracing::warn!(%error, "CAIPI_TITLE_TASKS: no thread to say what is counted");
        }
    });
}

fn say() {
    let mut before: Vec<u64> = Vec::new();
    loop {
        std::thread::sleep(EVERY);
        let counts: Vec<_> = COUNTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        before.resize(counts.len(), 0);
        let mut counted: Vec<String> = counts
            .iter()
            .zip(&mut before)
            .map(|(c, before)| {
                let n = c.n.load(Relaxed);
                let more = n - std::mem::replace(before, n);
                format!("{} {:.1}/s ({n})", c.what, more as f64 / EVERY.as_secs_f64())
            })
            .collect();
        let levels = LEVELS.lock().unwrap_or_else(|e| e.into_inner());
        counted.extend(levels.iter().map(|l| format!("{} {}", l.what, l.n.load(Relaxed))));
        drop(levels);
        if !counted.is_empty() {
            tracing::info!("CAIPI_TITLE_TASKS counts: {}", counted.join("; "));
        }
        let checks: Vec<_> = CHECKS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for c in checks {
            let (compared, differ) = (c.compared.load(Relaxed), c.differ.load(Relaxed));
            let first = c.first.get().map_or("", String::as_str);
            tracing::info!("CAIPI_TITLE_TASKS check {}: {compared} compared, {differ} differ {first}", c.what);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_left_out_by_name() {
        assert!(left_out(None).is_empty());
        assert_eq!(left_out(Some(" Sort,, marks ")), ["sort", "marks"]);
    }

    #[test]
    fn no_two_items_share_a_name() {
        for (at, name) in NAMES.iter().enumerate() {
            assert!(!NAMES[..at].contains(name), "{name}");
        }
    }

    #[test]
    fn what_differs_is_counted_and_the_first_kept() {
        static CHECK: Check = Check::new("a test", 4);
        CHECK.found(true, || unreachable!());
        CHECK.found(false, || "one".into());
        CHECK.found(false, || "two".into());
        assert_eq!((CHECK.compared.load(Relaxed), CHECK.differ.load(Relaxed)), (3, 2));
        assert_eq!(CHECK.first.get().unwrap(), "one");
    }
}
