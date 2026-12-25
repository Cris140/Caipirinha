//! `CAIPI_CPU_PACK` (experimental, off unless set): one switch for a set of
//! savings of processor time, each too small to tell alone in the city
//! (12/22: 0.02 to 0.5 processors of 13.5), measured together.
//!
//! - `1`/`on`: all of them, for the run.
//! - `alternate`: on and off in turns of [`TURN`], each turn said in the log
//!   with what its frames took, so that one run compares them. What is
//!   settled when the title is loaded or a shader is translated stays on in
//!   both ([`asked`]).
//!
//! `CAIPI_CPU_PACK_TURN` names the parts `alternate` turns off and on (all of
//! them if it is not set): the others stay on in both turns, so that what is
//! new is measured beside what was measured before.
//!
//! `CAIPI_CPU_PACK_WITHOUT` leaves parts out by name ([`Part`], commas between
//! them), to find which one is behind a fault without building again.
//!
//! [`Part::TitleTasks`] is the exception: `CAIPI_TITLE_TASKS` turns it on, not
//! `CAIPI_CPU_PACK`, and it is on with no pack at all. In the turns of
//! `alternate` it is a part like the others.
//!
//! [`Part::Stream`] is another: `CAIPI_STREAM_PACK` turns it on, what streaming
//! costs the processor (the title driving fast). Its ways have a switch each
//! ([`Own`]): `CAIPI_STREAM_WARM`, `CAIPI_STREAM_DIRECT`, `CAIPI_STREAM_IN_PLACE`.
//!
//! [`Part::Card`] too: `CAIPI_GPU_PACK`, small savings of the card's time with
//! the same picture (12/24): no copy of a stencil plane its twin holds already
//! (`crate::twinsync`), DLSS's inputs cleaned by the pass that filters them
//! (`crate::dither`), what a frame's submissions give back to the title copied
//! in one list (`crate::copyback`).
//!
//! [`Part::Direct`] as well: `CAIPI_DIRECT_LOCK`, buffers the title writes in
//! the card's memory itself (`crate::directlock`).
//!
//! [`Part::Native`] as well: `CAIPI_NATIVE_PACK`, functions of the title's own
//! done by code of ours (`caipi`'s `native_pack`).
//!
//! A part asks [`on`] where it can change its way at any call, and [`asked`]
//! where the way is chosen once. The ways of [`Part::Ways`] have a switch
//! each as well, which wins over the part ([`Own`]).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const TURN: Duration = Duration::from_secs(10);

/// A part of the pack: a bit of [`NOW`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Part {
    /// Shaders read the title's own tables of view records.
    Tables = 1 << 0,
    /// Views of bytes made once a list (`crate::draw`).
    ByteViews = 1 << 1,
    /// Work a draw or an indirect call did twice.
    Draws = 1 << 2,
    /// The title's threads making and copying view records.
    Records = 1 << 3,
    /// The title's thread variables read with no call.
    Tls = 1 << 4,
    /// Video planes written with no thread made for each.
    Planes = 1 << 5,
    /// What the title's loops read next, asked for ahead.
    Prefetch = 1 << 6,
    /// The sound threads.
    Audio = 1 << 7,
    /// What a host list does for each view it meets.
    Views = 1 << 8,
    /// More of the same: the views whose use is found from the view, those
    /// named by their record's words, constants outside the fed heap.
    Views2 = 1 << 9,
    /// Three ways, each with a switch of its own beside this
    /// part ([`Own`]): a wave's recording threads woken once its sentinels
    /// are queued, transient pages not sent again at their release, the
    /// title's cache write-back loop left out.
    Ways = 1 << 10,
    /// What `CAIPI_TITLE_TASKS` turns on (`crate::title_tasks`).
    TitleTasks = 1 << 11,
    /// What streaming costs (`CAIPI_STREAM_PACK`): the arena's pages kept
    /// between two owners (`crate::pager`), the store read past the system's
    /// cache (`caipi_hle` dstorage), pieces and video planes read in place.
    Stream = 1 << 12,
    /// The card's time (`CAIPI_GPU_PACK`): copies of a stencil plane its twin
    /// holds (`crate::twinsync`), one pass for two before DLSS
    /// (`crate::dither`).
    Card = 1 << 13,
    /// Write locks that give the title the card's copy (`CAIPI_DIRECT_LOCK`,
    /// `crate::directlock`).
    Direct = 1 << 14,
    /// Functions of the title's own done by code of ours (`CAIPI_NATIVE_PACK`,
    /// `caipi`'s `native_pack`).
    Native = 1 << 15,
}

const PARTS: [(&str, Part); 16] = [
    ("tables", Part::Tables),
    ("byteviews", Part::ByteViews),
    ("draws", Part::Draws),
    ("records", Part::Records),
    ("tls", Part::Tls),
    ("planes", Part::Planes),
    ("prefetch", Part::Prefetch),
    ("audio", Part::Audio),
    ("views", Part::Views),
    ("views2", Part::Views2),
    ("ways", Part::Ways),
    ("title_tasks", Part::TitleTasks),
    ("stream", Part::Stream),
    ("card", Part::Card),
    ("direct", Part::Direct),
    ("native", Part::Native),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Off,
    On,
    Alternate,
}

fn mode(raw: Option<&str>) -> Mode {
    match raw.map(str::trim) {
        Some(v) if v == "1" || v.eq_ignore_ascii_case("on") => Mode::On,
        Some(v) if v.eq_ignore_ascii_case("alternate") => Mode::Alternate,
        _ => Mode::Off,
    }
}

/// The bits of every part but those `without` names, and the names it gives
/// that are no part's.
fn parts(without: Option<&str>) -> (u32, Vec<String>) {
    let mut bits = PARTS.iter().fold(0, |bits, p| bits | p.1 as u32);
    let mut unknown = Vec::new();
    for name in without.unwrap_or_default().split(',').map(str::trim).filter(|n| !n.is_empty()) {
        match PARTS.iter().find(|p| p.0.eq_ignore_ascii_case(name)) {
            Some(p) => bits &= !(p.1 as u32),
            None => unknown.push(name.to_owned()),
        }
    }
    (bits, unknown)
}

/// The bits of `all` that turn: those `named` names, all of them if it names
/// none.
fn turning(all: u32, named: Option<&str>) -> u32 {
    let (others, _) = parts(named);
    match all & !others {
        0 => all,
        some => some,
    }
}

/// The mode and the parts of the run, read once.
fn run() -> (Mode, u32) {
    static RUN: OnceLock<(Mode, u32)> = OnceLock::new();
    *RUN.get_or_init(|| {
        let mode = mode(std::env::var("CAIPI_CPU_PACK").ok().as_deref());
        let (bits, unknown) = parts(std::env::var("CAIPI_CPU_PACK_WITHOUT").ok().as_deref());
        if !unknown.is_empty() {
            tracing::warn!(?unknown, "CAIPI_CPU_PACK_WITHOUT: names no part of the pack has");
        }
        let asked = |name: &str| word(std::env::var(name).ok().as_deref()) == Some(true);
        let own = [
            (Part::TitleTasks, asked("CAIPI_TITLE_TASKS")),
            (Part::Stream, asked("CAIPI_STREAM_PACK")),
            (Part::Card, asked("CAIPI_GPU_PACK")),
            (Part::Direct, crate::directlock::asked()),
            (Part::Native, asked("CAIPI_NATIVE_PACK")),
        ];
        with_own(mode, bits, &own)
    })
}

/// The run's mode and parts once the parts with a switch of their own
/// (`own`: each and whether its switch is on) have their say.
fn with_own(mode: Mode, bits: u32, own: &[(Part, bool)]) -> (Mode, u32) {
    let (mut asked, mut left) = (0, 0);
    for &(part, on) in own {
        *if on { &mut asked } else { &mut left } |= part as u32;
    }
    match mode {
        Mode::Off if asked == 0 => (Mode::Off, 0),
        Mode::Off => (Mode::On, bits & asked),
        _ => (mode, bits & !left),
    }
}

/// The parts on now.
static NOW: AtomicU32 = AtomicU32::new(0);
/// Whether [`Part::Prefetch`] is on now, as a byte code put into the title
/// tests ([`prefetch_flag`]).
static PREFETCH: AtomicBool = AtomicBool::new(false);
/// The same of [`Part::TitleTasks`] ([`title_tasks_flag`]).
static TITLE_TASKS: AtomicBool = AtomicBool::new(false);
/// The same of [`Part::Native`] ([`native_flag`]).
static NATIVE: AtomicBool = AtomicBool::new(false);
static MEASURED: AtomicBool = AtomicBool::new(false);
/// Times between presents of the turn under way, in microseconds.
static TIMES: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Whether `part` is on now. False until [`start`].
#[inline(always)]
pub fn on(part: Part) -> bool {
    NOW.load(Relaxed) & part as u32 != 0
}

/// Whether `part` is on at any time of the run: for what is chosen once.
#[inline]
pub fn asked(part: Part) -> bool {
    run().1 & part as u32 != 0
}

/// A switch of its own over one way of a part. With an on or off word the
/// variable decides for the run, whatever the pack and its turns say (`0`
/// leaves the way out, `1` has it on with no pack at all); without one the
/// way goes with its part.
pub struct Own {
    name: &'static str,
    part: Part,
    word: OnceLock<Option<bool>>,
}

/// An on or off word ([`Own`]).
fn word(raw: Option<&str>) -> Option<bool> {
    let raw = raw?.trim();
    let is = |words: [&str; 4]| words.iter().any(|w| raw.eq_ignore_ascii_case(w));
    if is(["1", "on", "true", "yes"]) {
        Some(true)
    } else if is(["0", "off", "false", "no"]) {
        Some(false)
    } else {
        None
    }
}

impl Own {
    pub const fn new(name: &'static str, part: Part) -> Own {
        Own { name, part, word: OnceLock::new() }
    }

    fn word(&self) -> Option<bool> {
        *self.word.get_or_init(|| {
            let raw = std::env::var(self.name).ok();
            let word = word(raw.as_deref());
            let part = asked(self.part);
            tracing::info!(value = ?raw, by_itself = ?word, with_the_pack = part, "a saving with a switch of its own ({})", self.name);
            word
        })
    }

    /// Whether the way is on now.
    #[inline]
    pub fn on(&self) -> bool {
        self.word().unwrap_or_else(|| on(self.part))
    }

    /// Whether it is on at any time of the run.
    pub fn asked(&self) -> bool {
        self.word().unwrap_or_else(|| asked(self.part))
    }
}

/// What the ways of [`Part::Ways`] did, counted since the start ([`did`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Did {
    /// Waves whose recording threads were woken once the sentinels were
    /// queued, and those woken under the queue's lock though the way was on.
    WavesHeld,
    WavesAtOnce,
    /// Released transient pages whose copy was left out, and its bytes.
    PagesLeft,
    PageBytes,
    /// With `CAIPI_TRANSIENT_SKIP_RETIRED=check`: released pages that would
    /// have been left out, and those whose bytes had changed since they went
    /// up (expected 0).
    PagesCompared,
    PagesChanged,
    /// The title's cache write-back loops left out, and their bytes.
    WritebacksLeft,
    WritebackBytes,
    /// Pieces' system copies read in place, those the kernel read after a
    /// fault, and the bytes asked of both.
    ReadsInPlace,
    ReadsFaulted,
    ReadBytes,
}

const DIDS: usize = Did::ReadBytes as usize + 1;
static DID: [AtomicU64; DIDS] = [const { AtomicU64::new(0) }; DIDS];

/// Counts `n` of `what`.
#[inline]
pub fn did(what: Did, n: u64) {
    DID[what as usize].fetch_add(n, Relaxed);
}

/// The counts of [`did`] at one moment: two of them make a line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Done([u64; DIDS]);

impl Done {
    pub fn now() -> Done {
        Done(std::array::from_fn(|i| DID[i].load(Relaxed)))
    }

    /// What was done from `from` to `self`, per frame of `frames`; `None`
    /// if nothing was.
    pub fn since(&self, from: &Done, frames: f64) -> Option<String> {
        if self == from {
            return None;
        }
        let n = |what: Did| self.0[what as usize].wrapping_sub(from.0[what as usize]);
        let per = |what: Did| n(what) as f64 / frames;
        let mb = |what: Did| per(what) / 1e6;
        Some(format!(
            "waves woken after their sentinels {:.1} (under the lock {:.2}), page release copies left out {:.1} \
             ({:.2} MB; checked {:.1}, changed since they went up {} in all, expected 0), title write-back loops left \
             out {:.1} ({:.2} MB), pieces read in place {:.2} (by the kernel after a fault {:.2}; {:.3} MB)",
            per(Did::WavesHeld),
            per(Did::WavesAtOnce),
            per(Did::PagesLeft),
            mb(Did::PageBytes),
            per(Did::PagesCompared),
            n(Did::PagesChanged),
            per(Did::WritebacksLeft),
            mb(Did::WritebackBytes),
            per(Did::ReadsInPlace),
            per(Did::ReadsFaulted),
            mb(Did::ReadBytes),
        ))
    }
}

/// The address of a byte that is 1 while [`Part::Prefetch`] is on, else 0.
pub fn prefetch_flag() -> usize {
    PREFETCH.as_ptr() as usize
}

/// The address of a byte that is 1 while [`Part::TitleTasks`] is on, else 0.
pub fn title_tasks_flag() -> usize {
    TITLE_TASKS.as_ptr() as usize
}

/// The address of a byte that is 1 while [`Part::Native`] is on, else 0.
pub fn native_flag() -> usize {
    NATIVE.as_ptr() as usize
}

fn set(bits: u32) {
    NOW.store(bits, Relaxed);
    TITLE_TASKS.store(bits & Part::TitleTasks as u32 != 0, Relaxed);
    NATIVE.store(bits & Part::Native as u32 != 0, Relaxed);
    PREFETCH.store(bits & Part::Prefetch as u32 != 0, Relaxed);
}

/// Reads the switch and turns the parts on, before the title runs.
pub fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let (mode, bits) = run();
        set(bits);
        let turn = turning(bits, std::env::var("CAIPI_CPU_PACK_TURN").ok().as_deref());
        let names: Vec<&str> = PARTS.iter().filter(|p| bits & p.1 as u32 != 0).map(|p| p.0).collect();
        let turned: Vec<&str> = PARTS.iter().filter(|p| turn & p.1 as u32 != 0).map(|p| p.0).collect();
        tracing::info!(?mode, parts = names.join(","), turned = turned.join(","), "savings of processor time as one pack (CAIPI_CPU_PACK)");
        if mode == Mode::Alternate && bits != 0 {
            MEASURED.store(true, Relaxed);
            if let Err(error) = std::thread::Builder::new().name("caipi-pack-turns".into()).spawn(move || turns(bits, turn)) {
                MEASURED.store(false, Relaxed);
                tracing::warn!(%error, "CAIPI_CPU_PACK: no thread for the turns, left on");
            }
        }
    });
}

/// Whether the turns are measured (`alternate`).
#[inline(always)]
pub(crate) fn measured() -> bool {
    MEASURED.load(Relaxed)
}

/// A frame was presented `us` after the one before.
pub(crate) fn presented(us: u32) {
    if measured() {
        TIMES.lock().unwrap_or_else(|e| e.into_inner()).push(us);
    }
}

/// `turn`: the parts of `bits` that go off and on.
fn turns(bits: u32, turn: u32) {
    let mut was = true;
    let mut from = crate::lean::Mark::now();
    let mut clock = crate::told::cycles();
    let mut done = Done::now();
    loop {
        std::thread::sleep(TURN);
        let to = crate::lean::Mark::now();
        let times = std::mem::take(&mut *TIMES.lock().unwrap_or_else(|e| e.into_inner()));
        let tables = crate::tablefill::turn();
        set(if was { bits & !turn } else { bits });
        let frames = to.frame.wrapping_sub(from.frame).max(1) as f64;
        let [median, p95, p99, change, change95] = crate::urgency::pace(&times);
        let seconds = (to.at - from.at).as_secs_f64();
        let now = crate::told::cycles();
        let timed = crate::told::timed(frames, now.wrapping_sub(clock) as f64 / (seconds * 1e3).max(1.0));
        clock = now;
        let now = Done::now();
        let ways = now.since(&done, frames).unwrap_or_else(|| "nothing".to_owned());
        done = now;
        tracing::info!(
            "pack turns: {} over: {frames:.0} frames, {:.2} ms a frame, {:.0} draws a frame; between presents median \
             {median:.1} ms, 95th {p95:.1}, 99th {p99:.1}, change mean {change:.2}, 95th {change95:.1}; process {:.1} ms \
             of processor a frame; translating threads {:.2} Mcycles a frame; tables a frame: {}; {timed}; ways a \
             frame: {ways}",
            if was { "on" } else { "off" },
            seconds * 1e3 / frames,
            to.draws.wrapping_sub(from.draws) as f64 / frames,
            to.process_us.wrapping_sub(from.process_us) as f64 / 1e3 / frames,
            to.cycles.wrapping_sub(from.cycles) as f64 / frames / 1e6,
            tables.text(frames),
        );
        from = to;
        was = !was;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pack_is_off_unless_asked() {
        assert_eq!(mode(None), Mode::Off);
        assert_eq!(mode(Some("0")), Mode::Off);
        assert_eq!(mode(Some("yes")), Mode::Off);
        assert_eq!(mode(Some(" 1 ")), Mode::On);
        assert_eq!(mode(Some("ON")), Mode::On);
        assert_eq!(mode(Some("Alternate")), Mode::Alternate);
    }

    #[test]
    fn parts_are_left_out_by_name() {
        let (all, unknown) = parts(None);
        assert!(unknown.is_empty());
        assert_eq!(all.count_ones() as usize, PARTS.len(), "each part has a bit of its own");
        let (some, unknown) = parts(Some("tables, TLS,,nothing"));
        assert_eq!(all & !some, Part::Tables as u32 | Part::Tls as u32);
        assert_eq!(unknown, ["nothing"]);
    }

    #[test]
    fn the_parts_named_turn_and_all_if_none_is() {
        let (all, _) = parts(None);
        assert_eq!(turning(all, None), all);
        assert_eq!(turning(all, Some("no such part")), all);
        assert_eq!(turning(all, Some("views, Tables")), Part::Views as u32 | Part::Tables as u32);
        // (Not one that was left out of the run.)
        assert_eq!(turning(all & !(Part::Views as u32), Some("views,tables")), Part::Tables as u32);
        assert_eq!(turning(all, Some("ways")), Part::Ways as u32);
    }

    #[test]
    fn parts_with_a_switch_of_their_own_go_by_it() {
        let (all, _) = parts(None);
        let (title_tasks, stream) = (Part::TitleTasks as u32, Part::Stream as u32);
        let with = |mode, bits, p, s| with_own(mode, bits, &[(Part::TitleTasks, p), (Part::Stream, s)]);
        assert_eq!(with(Mode::Off, all, false, false), (Mode::Off, 0));
        assert_eq!(with(Mode::Off, all, true, false), (Mode::On, title_tasks));
        assert_eq!(with(Mode::Off, all, true, true), (Mode::On, title_tasks | stream));
        assert_eq!(with(Mode::On, all, false, false), (Mode::On, all & !title_tasks & !stream));
        assert_eq!(with(Mode::On, all, false, true), (Mode::On, all & !title_tasks));
        assert_eq!(with(Mode::Alternate, all, true, true), (Mode::Alternate, all));
        // Left out by name, they stay out.
        assert_eq!(with(Mode::Off, parts(Some("title_tasks")).0, true, false), (Mode::On, 0));
        assert_eq!(with(Mode::On, parts(Some("stream")).0, true, true), (Mode::On, all & !stream));
    }

    #[test]
    fn a_switch_of_its_own_wins_over_its_part_by_its_word_alone() {
        for on in ["1", " on ", "TRUE", "yes"] {
            assert_eq!(word(Some(on)), Some(true), "{on}");
        }
        for off in ["0", "OFF", "false", " no"] {
            assert_eq!(word(Some(off)), Some(false), "{off}");
        }
        // Unset, empty or a word of its owner's: with the part.
        for none in [None, Some(""), Some("check"), Some("2")] {
            assert_eq!(word(none), None, "{none:?}");
        }
    }

    #[test]
    fn what_was_done_is_said_per_frame_between_two_moments() {
        let from = Done::default();
        assert_eq!(from.since(&from, 10.0), None, "nothing done, nothing said");
        let mut to = from;
        to.0[Did::WavesHeld as usize] = 50;
        to.0[Did::PageBytes as usize] = 20_000_000;
        let said = to.since(&from, 10.0).unwrap();
        assert!(said.contains("after their sentinels 5.0") && said.contains("(2.00 MB;"), "{said}");
    }
}
