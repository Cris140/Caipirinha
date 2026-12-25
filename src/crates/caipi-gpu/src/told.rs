//! A transient table's list of host view slots, made by the title's own
//! thread as it binds the table it has just filled (`CAIPI_CPU_PACK`,
//! [`crate::pack::Part::Tables`]).
//!
//! The title fills a table of 32-byte records for nearly every draw, and a
//! translating thread turned each into the words its shaders read
//! (`crate::draw`, `State::stand`): in the city (12/22) 13,500 tables of
//! 129,000 records a frame, 4 MB that lay in the filling thread's cache and
//! came over to another processor record by record, each then looked up in
//! tables more threads share. That was 0.6 processors of the translating
//! threads' 2.7.
//!
//! The filling thread has the records at hand, and most of what they name is
//! arithmetic on the record: constants and raw buffers of the title's
//! graphics heap at an offset of its copy on the card, a view of per-frame
//! memory at the slot its record carries; for the rest the kept view's slot
//! is one load ([`crate::descriptor::stage::quick`]). So the words are worked
//! out here and go into the recording beside the bind ([`tell`]), and the
//! translating thread reads them in the stream it reads anyway: it reads no
//! record but of the views its host list meets for the first time or that
//! have work owed (and with [`crate::pack::Part::Views`] not of those either,
//! where the slot says what its view asks of a list:
//! [`crate::descriptor::stage::meet`]).
//!
//! **What makes a slot told here good later.** A staged view's slot shows
//! its view while a list made live before the slot was looked up is live
//! (`crate::descriptor::stage`, the order of lists). A translating thread's
//! state goes live at its first bind, after this look; so the recording is
//! made live at its first table told ([`crate::list`]'s `Recording`), and
//! the state that translates it takes that over and ends it with its own
//! (`crate::draw`, `State::adopt`). What is told is what the title meant at
//! its call, as with no deferral; a view that ended since still shows what
//! it showed then.
//!
//! What cannot be told so (a view not made yet, constants outside the fed
//! heap, a view of the title's with no slot of its own) is told as
//! [`Form::Late`]: the translating thread finds it from the record, as it
//! found every entry before.

use crate::descriptor::stage;
use crate::tablefill::{CBV, SRV, UAV};

/// What an entry told is; the word beside it ([`word`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub(crate) enum Form {
    /// To be found from its record.
    Late = 0,
    /// No view: the null slot.
    Null = 1,
    /// The null constant view (no address, or no bytes).
    NullConstants = 2,
    /// Constants of the fed heap: the list's word, and the view's size
    /// ([`size`]).
    Constants = 3,
    /// A raw or structured buffer's bytes in the fed heap: the list's word.
    Bytes = 4,
    /// A staged view: its slot in the view heap, and whether it views a
    /// texture ([`texture`]).
    Staged = 5,
}

// An entry told, a word of the stream: the list's word, then the entry's
// slot of the table (10 bits, as the layout's words have it), the constant
// view's size (15), its class in the layout (2), its form (3), whether it
// views a texture (1).
const SLOT_AT: u32 = 32;
const SIZE_AT: u32 = 42;
const CLASS_AT: u32 = 57;
const FORM_AT: u32 = 59;
const TEXTURE_AT: u32 = 62;
const SLOTS: u32 = 1 << 10;

#[inline]
fn entry(form: Form, word: u32, slot: u32, class: u32) -> u64 {
    u64::from(word) | u64::from(slot) << SLOT_AT | u64::from(class) << CLASS_AT | (form as u64) << FORM_AT
}

/// The entry's word in the table's list.
#[inline]
pub(crate) fn word(told: u64) -> u32 {
    told as u32
}

/// The entry's slot of the table.
#[inline]
pub(crate) fn slot(told: u64) -> u32 {
    (told >> SLOT_AT) as u32 & (SLOTS - 1)
}

/// The entry's class in the layout (`crate::tablefill::SRV`...).
#[inline]
pub(crate) fn class(told: u64) -> u32 {
    (told >> CLASS_AT) as u32 & 3
}

#[inline]
pub(crate) fn form(told: u64) -> Form {
    match told >> FORM_AT & 7 {
        1 => Form::Null,
        2 => Form::NullConstants,
        3 => Form::Constants,
        4 => Form::Bytes,
        5 => Form::Staged,
        _ => Form::Late,
    }
}

#[inline]
pub(crate) fn texture(told: u64) -> bool {
    told >> TEXTURE_AT & 1 != 0
}

/// The size in bytes of a [`Form::Constants`] entry's view.
#[inline]
pub(crate) fn size(told: u64) -> u32 {
    crate::descriptor::constant_size((told >> SIZE_AT) as u32 & 0x7fff)
}

/// The table's size in slots, of the first word told.
#[inline]
pub(crate) fn count(head: u64) -> u32 {
    head as u32
}

/// The low half of the count of slots moved ([`stage::moved`]), of the first
/// word told: read before the first slot was looked up. As long as the count
/// is still that, every slot told is the one its record names.
#[inline]
pub(crate) fn moved(head: u64) -> u32 {
    (head >> 32) as u32
}

/// The entry told for slot `k`, if the layout names one. The constant views
/// come last in a layout, and are who asks.
#[inline]
pub(crate) fn find(told: &[u64], k: u32) -> Option<u64> {
    told.get(1..)?.iter().rev().copied().find(|&t| slot(t) == k)
}

/// Appends to `out` the list of the table at `table`, which this thread has
/// just filled as `layout` lays it out: its size in slots with the count of
/// slots moved ([`moved`]), then an entry for each the layout names, in its
/// order. False, with `out` as it was, if it is
/// not told: a table that does not lie whole in a view heap that has its host
/// heap and the staged views, or a layout this reads no sense in.
pub(crate) fn tell(table: u64, layout: u64, out: &mut Vec<u64>) -> bool {
    if layout == 0 || cfg!(feature = "diagnostics") {
        return false;
    }
    let Some((host, in_heap)) = crate::descriptor::told_in(table) else {
        return false;
    };
    // SAFETY: the layout the title's fill of this thread has just read, title
    // data: its size in slots, the counts of its runs, their words.
    let (count, runs) = unsafe {
        let byte = |at: u64| u32::from(((layout + at) as *const u8).read());
        let count = u32::from(((layout + 8) as *const u16).read_unaligned());
        (count, [(SRV, byte(11)), (UAV, byte(13)), (CBV, byte(15))])
    };
    if count > in_heap || count > SLOTS {
        return false;
    }
    let from = out.len();
    out.reserve(1 + runs.iter().map(|r| r.1 as usize).sum::<usize>());
    out.push(u64::from(count) | u64::from(stage::moved() as u32) << 32);
    let hold = crate::draw::cascade_hold_on();
    let mut at = layout + 24;
    let mut clock = Clock::start(Place::Told);
    for (class, n) in runs {
        for _ in 0..n {
            // SAFETY: as above.
            let k = unsafe { (at as *const u32).read_unaligned() } >> 16 & (SLOTS - 1);
            at += 4;
            // (Said where the layout is read whole, `crate::tablefill::entries`.)
            if k >= count {
                continue;
            }
            let told = told(table + u64::from(k) * 32, k, class, host, hold);
            out.push(told);
            clock.lap(told);
        }
    }
    debug_assert!(out.len() > from);
    true
}

/// The entry of class `class` at slot `k`, whose record is at `handle`, as it
/// is told now. The order of the looks is `State::stand`'s.
#[inline]
pub(crate) fn told(handle: u64, k: u32, class: u32, host: &crate::descriptor::host::HostHeap, hold: bool) -> u64 {
    use caipi_shader::emit::{BYTES_IN_HEAP, CONSTANTS_IN_HEAP};
    let words = crate::descriptor::words_of(crate::descriptor::record_in_place(handle));
    let late = || entry(Form::Late, 0, k, class);
    if let Some((address, code)) = crate::descriptor::whole_constant(words) {
        let size = crate::descriptor::constant_size(code);
        if address == 0 || size == 0 {
            return entry(Form::NullConstants, 0, k, class);
        }
        // (`CAIPI_CASCADE_HOLD` shows one struct of the title's other bytes.)
        if hold || !crate::heapfeed::holds(address, u64::from(size)) {
            return late();
        }
        return match host.heap_view(address, size) {
            Some(units) => entry(Form::Constants, CONSTANTS_IN_HEAP | units, k, class) | u64::from(code) << SIZE_AT,
            None => late(),
        };
    }
    let Some(record) = crate::descriptor::staged_record_of(words) else {
        // No record of a view's. (A constant view that is a table entry's is
        // found from its record.)
        return if crate::descriptor::is_record(words) { late() } else { entry(Form::Null, 0, k, class) };
    };
    if let Some((at, len)) = stage::carried_bytes(&record) {
        return match crate::heapfeed::holds(at, u64::from(len)).then(|| host.heap_view(at, len)).flatten() {
            Some(units) => entry(Form::Bytes, BYTES_IN_HEAP | units, k, class),
            None => late(),
        };
    }
    match staged_slot(&record) {
        Some((index, texture)) => entry(Form::Staged, index, k, class) | u64::from(texture) << TEXTURE_AT,
        None => late(),
    }
}

/// The slot of the staged view `record` names, and whether it views a texture,
/// if one load says it; or, with `CAIPI_CPU_PACK`'s part `views2`, if it is a
/// view of placed memory kept under the record's words
/// ([`stage::quick_words`]), which a translating thread looked for under locks.
/// For a recording or a state that is live.
#[inline]
fn staged_slot(record: &crate::descriptor::Record) -> Option<(u32, bool)> {
    stage::quick_slot(record).or_else(|| stage::quick_words(record))
}

/// Whether the record at `handle`, told as the staged view at slot `index`,
/// has it there still: asked where a slot has moved since ([`moved`]).
#[inline]
pub(crate) fn stands(handle: u64, index: u32) -> bool {
    let words = crate::descriptor::words_of(crate::descriptor::record_in_place(handle));
    crate::descriptor::staged_record_of(words).and_then(|r| staged_slot(&r)).is_some_and(|(now, _)| now == index)
}

/// Forms there are ([`Form`]).
const FORMS: usize = 6;
/// One table in this many is timed ([`Clock`]).
const TIMED_EVERY: u32 = 64;
/// Cycles of the processor's clock and entries, by form, of the tables timed:
/// where they are told, where the list is made of what was told, and where a
/// standing list's entries are made readable for a later stage or draw (all
/// as staged views: `crate::draw`, `State::stand`).
static TIMED: [[std::sync::atomic::AtomicU64; 2 * FORMS]; 3] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2 * FORMS] }; 3];

/// Where an entry's time goes ([`TIMED`]).
#[derive(Clone, Copy)]
pub(crate) enum Place {
    Told = 0,
    Listed = 1,
    Later = 2,
}

/// While the pack is measured, the time each entry of one table in
/// [`TIMED_EVERY`] takes, by its form: how much of the work is of entries
/// the card could read from the title's record itself (constants and bytes
/// of the fed heap), the most that such shaders could save.
pub(crate) struct Clock {
    /// 0: this table is not timed.
    at: u64,
    place: Place,
    sums: [u64; 2 * FORMS],
}

#[inline]
pub(crate) fn cycles() -> u64 {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: reads the processor's clock.
    return unsafe { core::arch::x86_64::_rdtsc() };
    #[cfg(not(target_arch = "x86_64"))]
    0
}

impl Clock {
    #[inline]
    pub(crate) fn start(place: Place) -> Self {
        thread_local! {
            static TABLES: [std::cell::Cell<u32>; 3] = const { [const { std::cell::Cell::new(0) }; 3] };
        }
        let timed = crate::pack::measured()
            && TABLES.with(|t| t[place as usize].replace(t[place as usize].get().wrapping_add(1))).is_multiple_of(TIMED_EVERY);
        Self { at: if timed { cycles() } else { 0 }, place, sums: [0; 2 * FORMS] }
    }

    /// The entry `told` is done.
    #[inline]
    pub(crate) fn lap(&mut self, told: u64) {
        self.lap_as(form(told));
    }

    /// An entry of `form` is done.
    #[inline]
    pub(crate) fn lap_as(&mut self, form: Form) {
        if self.at != 0 {
            let form = form as usize;
            self.sums[form] += cycles().saturating_sub(self.at);
            self.sums[FORMS + form] += 1;
            self.at = cycles();
        }
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        if self.at != 0 {
            for (all, sum) in TIMED[self.place as usize].iter().zip(self.sums) {
                all.fetch_add(sum, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

/// What was timed since it was last asked, for `frames` frames, with
/// `per_ms` cycles a millisecond: milliseconds of processor a frame and
/// entries a frame by form, all threads together, less what reading the clock
/// itself takes.
pub(crate) fn timed(frames: f64, per_ms: f64) -> String {
    // The least a lap of nothing says.
    let own = (0..64).map(|_| { let at = cycles(); cycles() - at }).min().unwrap_or(0);
    let of = |place: Place| {
        let s = TIMED[place as usize].each_ref().map(|c| c.swap(0, std::sync::atomic::Ordering::Relaxed));
        ["late", "null", "null constants", "constants", "bytes", "staged"]
            .iter()
            .enumerate()
            .map(|(form, name)| {
                let (time, n) = (s[form], s[FORMS + form]);
                let ms = time.saturating_sub(n * own) as f64 * f64::from(TIMED_EVERY) / per_ms / frames;
                format!("{name} {ms:.3} ms of {:.0}", n as f64 * f64::from(TIMED_EVERY) / frames)
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let later = {
        let s = TIMED[Place::Later as usize].each_ref().map(|c| c.swap(0, std::sync::atomic::Ordering::Relaxed));
        let (time, n) = (s[Form::Staged as usize], s[FORMS + Form::Staged as usize]);
        let ms = time.saturating_sub(n * own) as f64 * f64::from(TIMED_EVERY) / per_ms / frames;
        format!("{ms:.3} ms of {:.0}", n as f64 * f64::from(TIMED_EVERY) / frames)
    };
    format!("entries told: {}; listed: {}; made readable later: {later}", of(Place::Told), of(Place::Listed))
}

/// `CAIPI_CPU_PACK_CHECK=1`: each entry told is told again where it is
/// translated and compared ([`checked`]).
pub(crate) fn check() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| caipi_core::switch::on("CAIPI_CPU_PACK_CHECK"))
}

/// Whether this table's entries are compared ([`checked`]): every one's with
/// the switch, and while the pack is measured one table's in [`TIMED_EVERY`].
#[inline]
pub(crate) fn check_now() -> bool {
    thread_local! {
        static TABLES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    sampled(&TABLES)
}

/// As [`check_now`], for a standing list's entries made readable later, with
/// a count of its own.
#[inline]
pub(crate) fn check_later() -> bool {
    thread_local! {
        static TABLES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    sampled(&TABLES)
}

/// As [`check_now`], for constants shown by a slot the list had made.
#[inline]
pub(crate) fn check_constants() -> bool {
    thread_local! {
        static VIEWS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    sampled(&VIEWS)
}

/// Which of `len` entries of the table at `table` is compared at frame `now`,
/// where one is: any of them, however the tables lie.
pub(crate) fn sample(table: u64, now: u64, len: u64) -> u64 {
    let mut h = ((table >> 5) ^ now.rotate_left(40)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h = (h ^ (h >> 32)).wrapping_mul(0xd6e8_feb8_6659_fd93);
    (h >> 32) % len.max(1)
}

#[inline]
fn sampled(tables: &'static std::thread::LocalKey<std::cell::Cell<u32>>) -> bool {
    let n = tables.get();
    tables.set(n.wrapping_add(1));
    (crate::pack::measured() && n % TIMED_EVERY == TIMED_EVERY / 2) || check()
}

/// The entries `told_then` of the table at `table` against what they are told as now:
/// the same but for views made, ended or moved since (counted, the first
/// said).
#[cold]
pub(crate) fn checked(table: u64, told_then: &[u64], host: &crate::descriptor::host::HostHeap) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    // Entries compared, made since, moved or ended since, and other than the
    // record: the last is a fault.
    static SEEN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    for &then in told_then {
        let now = told(table + u64::from(slot(then)) * 32, slot(then), class(then), host, crate::draw::cascade_hold_on());
        let n = SEEN[0].fetch_add(1, Relaxed) + 1;
        if now != then {
            let what = match (form(then), form(now)) {
                (Form::Late, Form::Staged) => 1,
                (Form::Staged, Form::Late | Form::Staged) => 2,
                _ => 3,
            };
            let m = SEEN[what].fetch_add(1, Relaxed) + 1;
            if what == 3 && m <= 8 {
                tracing::warn!(
                    "tables told: slot {} of the table at {table:#x} was told {:?} {:#x}, its record now says {:?} {:#x}",
                    slot(then),
                    form(then),
                    word(then),
                    form(now),
                    word(now)
                );
            }
        }
        if n.is_power_of_two() && n >= 1 << 16 {
            let [n, made, moved, other] = SEEN.each_ref().map(|c| c.load(Relaxed));
            tracing::info!(
                "tables told: {n} entries compared where they are translated; {made} views made \
                 since, {moved} moved or ended since, {other} other than their record"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every entry of a table comes up for the comparison, on whatever
    /// addresses the tables lie and however few of them there are.
    #[test]
    fn every_entry_is_sampled() {
        for (step, tables) in [(32, 64), (256, 8), (4096, 1)] {
            let mut met = [0u32; 24];
            for now in 1000..3000 {
                for i in 0..tables {
                    met[sample(0x1_2345_0000 + i * step, now, 24) as usize] += 1;
                }
            }
            let each = 2000 * tables as u32 / 24;
            assert!(met.iter().all(|&n| n > each / 2 && n < each * 2), "{step}: {met:?}");
        }
        assert_eq!(sample(32, 1, 0), 0);
    }

    #[test]
    fn an_entry_keeps_its_parts() {
        for form_of in [Form::Late, Form::Null, Form::NullConstants, Form::Constants, Form::Bytes, Form::Staged] {
            for (w, k, c) in [(0, 0, 0), (u32::MAX, SLOTS - 1, 2), (0x8123_4567, 77, 1)] {
                let t = entry(form_of, w, k, c);
                assert_eq!((form(t), word(t), slot(t), class(t), texture(t)), (form_of, w, k, c, false));
                let t = t | 1 << TEXTURE_AT | 0x7fff << SIZE_AT;
                assert_eq!((form(t), word(t), slot(t), class(t), texture(t)), (form_of, w, k, c, true));
                assert_eq!(size(t), 0x3fff << 8);
            }
        }
    }

    #[test]
    fn a_slot_is_found_from_the_last() {
        let told = [4, entry(Form::Staged, 9, 0, 0), entry(Form::Bytes, 5, 3, 0), entry(Form::Constants, 7, 2, 2)];
        assert_eq!((count(told[0]), moved(told[0])), (4, 0));
        assert_eq!((count(4 | 0xffff_fffe << 32), moved(4 | 0xffff_fffe << 32)), (4, 0xffff_fffe));
        assert_eq!(find(&told, 2), Some(told[3]));
        assert_eq!(find(&told, 3), Some(told[2]));
        assert_eq!(find(&told, 1), None);
        assert_eq!(find(&[], 1), None);
    }
}
