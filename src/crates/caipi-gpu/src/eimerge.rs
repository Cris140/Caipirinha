//! The title's indirect executions, counted (`CAIPI_EI_CENSUS=1`) and, back
//! to back, run as one (`CAIPI_EI_MERGE=1`).
//!
//! Why: two Nsight traces of the 3090 (16/12) show ~6,900 mesh commands a
//! frame in ~40 stretches, most of them `ExecuteIndirect` with one record,
//! ~4,100 of them empty (the title's culling on the card left 0 groups),
//! ~3 ms a frame with the SMs almost idle: the card's front end walks one
//! indirect execution at a time. The title's signatures hold one argument
//! each (`crate::list` `execute_indirect`), so a call executes one record.
//!
//! The census says, every frame-rate line of the log, how the title's
//! calls follow each other on its written-down streams
//! (`CAIPI_DEFER_LISTS=1`, the launcher's default; `crate::list::thin`):
//! - how many there are, by kind, with one record or more, with a count
//!   buffer;
//! - for each call, the one before it in the same chunk of the stream:
//!   whether nothing stands between them ("back to back"), and whether the
//!   two would merge: the same signature (a draw, indexed draw or mesh
//!   argument), the same argument buffer, no count buffer and the second's
//!   records right after the first's;
//! - the runs of such calls (2, 3-4, 5-8, 9-16, 17-64, 65+) and the host
//!   calls a merge would save;
//! - when something stands between them: what (by class of call), whether
//!   it only sets root state (pipeline, constants, root views, tables,
//!   heaps, upload blocks), and whether every such set repeats the value
//!   the same set had last in the chunk (the title setting again what it
//!   had);
//! - what the layer's bind recorded on the host list for each call: nothing,
//!   root arguments only, the pipeline, the root signature, the heaps; and
//!   the pairs a merge on the host list could take (records contiguous,
//!   only root state between, the bind recorded nothing).
//!
//! The merge runs a run of back-to-back calls as one host
//! `ExecuteIndirect` with the records of all of them: the same records in
//! the same order under the same state (nothing was set between them, so
//! the bind of each later one would find what the first left). It does not
//! cross a chunk of the stream, and leaves dispatches alone (one record is
//! executed in parts, `crate::indirect`). If the run as one does not run
//! (its records not in one host copy, ...), its calls are made one by one,
//! as without the switch.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// `CAIPI_EI_CENSUS` on.
#[inline]
pub(crate) fn census() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_EI_CENSUS");
        if on {
            tracing::info!(
                "indirect census: the title's indirect executions are counted on its written-down streams \
                 (CAIPI_EI_CENSUS; needs CAIPI_DEFER_LISTS=1)"
            );
        }
        on
    })
}

/// `CAIPI_EI_MERGE` on.
#[inline]
pub(crate) fn merge() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_EI_MERGE");
        if on {
            tracing::info!(
                "indirect merge: back-to-back indirect draws and mesh dispatches with contiguous records run as one \
                 (CAIPI_EI_MERGE; needs CAIPI_DEFER_LISTS=1)"
            );
        }
        on
    })
}

/// Either on: the stream's indirect calls are looked at.
#[inline]
pub(crate) fn wanted() -> bool {
    census() || merge()
}

/// Records a merged run holds at most, and calls.
const MOST_RECORDS: u64 = 1 << 16;
pub(crate) const MOST_CALLS: u32 = 4096;

/// The words of a written-down `ExecuteIndirect`: signature, max count,
/// argument buffer, offset, count buffer, count offset.
pub(crate) type Words = [u64; 6];

/// The record stride of the call's signature if a run may start at it or
/// continue past it: a one-argument signature of a draw (0), an indexed
/// draw (1) or a mesh dispatch (10), at least one record, no count buffer.
pub(crate) fn mergeable(w: &Words) -> Option<u32> {
    let [signature, max, arguments, _, count, _] = *w;
    if count != 0 || max as u32 == 0 || arguments == 0 {
        return None;
    }
    let (stride, args) = crate::signature::layout(signature as crate::object::This)?;
    match args {
        [[0 | 1 | 10, ..]] if stride != 0 => Some(stride),
        _ => None,
    }
}

/// Whether `next` continues `prev` (whose signature has record `stride`):
/// the same signature and argument buffer, no count buffer, its records
/// right after `prev`'s.
#[inline]
pub(crate) fn follows(prev: &Words, next: &Words, stride: u32) -> bool {
    next[0] == prev[0]
        && next[2] == prev[2]
        && next[4] == 0
        && prev[4] == 0
        && next[1] as u32 != 0
        && Some(next[3]) == prev[3].checked_add(u64::from(stride) * u64::from(prev[1] as u32))
}

/// The run from `first` grows by `next`'s records: within the most.
#[inline]
pub(crate) fn fits(records: u64, calls: u32, next: &Words) -> bool {
    calls < MOST_CALLS && records + u64::from(next[1] as u32) <= MOST_RECORDS
}

// ---------------------------------------------------------------- census

/// Classes of the calls between two indirect executions.
pub(crate) mod class {
    pub(crate) const PIPELINE: u8 = 0;
    pub(crate) const GRAPHICS_CONSTANTS: u8 = 1;
    pub(crate) const COMPUTE_CONSTANTS: u8 = 2;
    pub(crate) const ROOT_VIEWS: u8 = 3;
    pub(crate) const TABLES: u8 = 4;
    pub(crate) const HEAPS: u8 = 5;
    pub(crate) const UPLOAD: u8 = 6;
    pub(crate) const BARRIERS: u8 = 7;
    pub(crate) const INPUTS: u8 = 8;
    pub(crate) const FIXED: u8 = 9;
    pub(crate) const WORK: u8 = 10;
    pub(crate) const OTHER: u8 = 11;
    pub(crate) const COUNT: usize = 12;
    /// Classes that only set state the bind reads.
    pub(crate) const STATE_ONLY: u32 = (1 << PIPELINE)
        | (1 << GRAPHICS_CONSTANTS)
        | (1 << COMPUTE_CONSTANTS)
        | (1 << ROOT_VIEWS)
        | (1 << TABLES)
        | (1 << HEAPS)
        | (1 << UPLOAD);
    pub(crate) const NAMES: [&str; COUNT] = [
        "pipeline",
        "graphics constants",
        "compute constants",
        "root views",
        "tables",
        "heaps",
        "upload blocks",
        "barriers",
        "vertex/index buffers",
        "fixed-function state",
        "direct draws/dispatches",
        "other",
    ];
}

/// Census counters (summed over the threads, taken at each line).
#[derive(Clone, Copy)]
#[repr(usize)]
enum C {
    Calls,
    Draw,
    Indexed,
    Mesh,
    Dispatch,
    OtherKind,
    One,
    More,
    Counted,
    FirstOfChunk,
    Pairs,
    BackToBack,
    Mergeable,
    Runs,
    InRuns,
    Saved,
    Gapped,
    GapContiguous,
    GapStateOnly,
    GapRepeats,
    GapOps,
    Binds,
    BindQuiet,
    BindArgsOnly,
    BindArgs,
    BindPipeline,
    BindRoot,
    BindHeaps,
    BindInputs,
    BindFailed,
    HostMergeable,
    MergedRuns,
    MergedCalls,
    MergeFellBack,
    End,
}
const RUN_BUCKETS: usize = 6;
const GAP_CLASS_AT: usize = C::End as usize;
const RUN_AT: usize = GAP_CLASS_AT + class::COUNT;
const COUNTERS: usize = RUN_AT + RUN_BUCKETS;
static SUMS: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];

/// Kept per thread and added to [`SUMS`] every [`TOGETHER`] calls.
struct Local {
    counts: [u64; COUNTERS],
    adds: u32,
}
const TOGETHER: u32 = 256;

thread_local! {
    static LOCAL: RefCell<Local> = const { RefCell::new(Local { counts: [0; COUNTERS], adds: 0 }) };
    static GAP: RefCell<Gap> = const { RefCell::new(Gap::new()) };
    /// The indirect call the stream's census just looked at may merge on the
    /// host list with the one before (records contiguous, only root state
    /// between): its bind is looked at ([`bound`]).
    static CANDIDATE: Cell<bool> = const { Cell::new(false) };
}

fn add(c: usize, by: u64) {
    LOCAL.with_borrow_mut(|l| {
        l.counts[c] += by;
        l.adds += 1;
        if l.adds >= TOGETHER {
            flush(l);
        }
    });
}

fn flush(l: &mut Local) {
    l.adds = 0;
    for (sum, mine) in SUMS.iter().zip(l.counts.iter_mut()) {
        if *mine != 0 {
            sum.fetch_add(std::mem::take(mine), Relaxed);
        }
    }
}

#[inline]
fn count(c: C) {
    add(c as usize, 1);
}

/// Values the root-state sets of a chunk had last, by a key of the set:
/// direct mapped, a miss (or a collision) is not a repeat.
const VALUES: usize = 64;

/// What the census keeps of a chunk being translated on this thread.
struct Gap {
    /// The list of ours translating it (0: none yet).
    list: usize,
    /// The chunk's last indirect call, if any, and its stride if a run may
    /// continue past it.
    last: Option<(Words, Option<u32>)>,
    /// The classes of the calls since, and whether every root-state set
    /// among them repeated its last value.
    classes: u32,
    repeats: bool,
    ops: u32,
    /// The length of the run of mergeable back-to-back calls ending at
    /// `last` (1: `last` alone).
    run: u32,
    values: [(u64, u64); VALUES],
}

impl Gap {
    const fn new() -> Gap {
        Gap {
            list: 0,
            last: None,
            classes: 0,
            repeats: true,
            ops: 0,
            run: 0,
            values: [(0, 0); VALUES],
        }
    }

    fn close_run(&mut self) {
        if self.run >= 2 {
            let bucket = match self.run {
                2 => 0,
                3..=4 => 1,
                5..=8 => 2,
                9..=16 => 3,
                17..=64 => 4,
                _ => 5,
            };
            add(RUN_AT + bucket, 1);
            count(C::Runs);
            add(C::InRuns as usize, u64::from(self.run));
            add(C::Saved as usize, u64::from(self.run - 1));
        }
        self.run = 0;
    }
}

/// A chunk of a stream begins translating on this thread: nothing before
/// it is paired with what it holds.
pub(crate) fn chunk_start() {
    GAP.with_borrow_mut(|g| {
        g.close_run();
        *g = Gap::new();
    });
}

/// A call of `class` stands between two indirect calls of the chunk; for a
/// root-state set, `key` names what it sets (op and slot words hashed) and
/// `value` what it sets there (`None`: never a repeat).
pub(crate) fn between(class: u8, set: Option<(u64, u64)>) {
    GAP.with_borrow_mut(|g| {
        if g.last.is_none() {
            // (Before the chunk's first indirect call: only the values.)
            if let Some((key, value)) = set {
                g.values[slot(key)] = (key, value);
            }
            return;
        }
        g.classes |= 1 << class;
        g.ops += 1;
        if class == class::UPLOAD {
            // (An upload block changes no state the card sees.)
            return;
        }
        match set {
            Some((key, value)) => {
                let at = slot(key);
                if g.values[at] != (key, value) {
                    g.repeats = false;
                }
                g.values[at] = (key, value);
            }
            None => g.repeats = false,
        }
    });
}

#[inline]
fn slot(key: u64) -> usize {
    (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as usize % VALUES
}

/// A key or value of words.
pub(crate) fn hash(words: &[u64]) -> u64 {
    words.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &w| {
        (h ^ w).wrapping_mul(0x1000_0000_01b3).rotate_left(23)
    })
}

/// The indirect call `w` is being translated on list `list` (ours).
pub(crate) fn seen(list: usize, w: &Words) {
    count(C::Calls);
    let [signature, max, _, _, count_buffer, _] = *w;
    let kind =
        crate::signature::layout(signature as crate::object::This).and_then(|(_, a)| match a {
            [[k, ..]] => Some(*k),
            _ => None,
        });
    count(match kind {
        Some(0) => C::Draw,
        Some(1) => C::Indexed,
        Some(10) => C::Mesh,
        Some(2 | 105) => C::Dispatch,
        _ => C::OtherKind,
    });
    count(if max as u32 == 1 { C::One } else { C::More });
    if count_buffer != 0 {
        count(C::Counted);
    }
    let stride = mergeable(w);
    GAP.with_borrow_mut(|g| {
        let mut candidate = false;
        match g.last {
            Some((prev, prev_stride)) if g.list == list => {
                count(C::Pairs);
                let contiguous = prev_stride.is_some_and(|s| follows(&prev, w, s));
                if g.classes == 0 {
                    count(C::BackToBack);
                    if contiguous {
                        count(C::Mergeable);
                        g.run = g.run.max(1) + 1;
                    } else {
                        g.close_run();
                    }
                } else {
                    g.close_run();
                    count(C::Gapped);
                    add(C::GapOps as usize, u64::from(g.ops));
                    for c in 0..class::COUNT {
                        if g.classes & 1 << c != 0 {
                            add(GAP_CLASS_AT + c, 1);
                        }
                    }
                    if contiguous {
                        count(C::GapContiguous);
                        if g.classes & !class::STATE_ONLY == 0 {
                            count(C::GapStateOnly);
                            if g.repeats {
                                count(C::GapRepeats);
                            }
                        }
                    }
                }
                candidate = contiguous && g.classes & !class::STATE_ONLY == 0;
            }
            _ => {
                g.close_run();
                count(C::FirstOfChunk);
            }
        }
        if g.run == 0 {
            g.run = 1;
        }
        g.list = list;
        g.last = Some((*w, stride));
        g.classes = 0;
        g.repeats = true;
        g.ops = 0;
        CANDIDATE.set(candidate && stride.is_some());
    });
}

/// A run of calls the census saw is about to run as one: its bind is not
/// one of the pairs [`bound`] counts.
pub(crate) fn merging() {
    CANDIDATE.set(false);
}

/// The merge's own count: `calls` calls ran as one, or (`ran` false) one
/// by one after the run as one did not run.
pub(crate) fn merged(calls: u32, ran: bool) {
    if ran {
        count(C::MergedRuns);
        add(C::MergedCalls as usize, u64::from(calls));
    } else {
        count(C::MergeFellBack);
    }
}

/// What an indirect call's bind recorded on the host list (census): before
/// and after the bind, the host pipeline, root signatures, heaps, root
/// arguments sent (a running count) and input buffers' note.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Host {
    pub(crate) pipeline: usize,
    pub(crate) roots: [usize; 2],
    pub(crate) heaps: [usize; 2],
    pub(crate) sends: u32,
    pub(crate) inputs: u64,
}

pub(crate) fn bound(ran: bool, before: Host, after: Host) {
    let candidate = CANDIDATE.replace(false);
    count(C::Binds);
    if !ran {
        count(C::BindFailed);
        return;
    }
    let args = after.sends.wrapping_sub(before.sends);
    let pipeline = after.pipeline != before.pipeline;
    let roots = after.roots != before.roots;
    let heaps = after.heaps != before.heaps;
    let inputs = after.inputs != before.inputs;
    add(C::BindArgs as usize, u64::from(args));
    if pipeline {
        count(C::BindPipeline);
    }
    if roots {
        count(C::BindRoot);
    }
    if heaps {
        count(C::BindHeaps);
    }
    if inputs {
        count(C::BindInputs);
    }
    let others = pipeline || roots || heaps || inputs;
    if !others && args == 0 {
        count(C::BindQuiet);
        if candidate {
            count(C::HostMergeable);
        }
    } else if !others {
        count(C::BindArgsOnly);
    }
}

/// At each frame-rate line: the census over its `frames` (per frame).
pub(crate) fn line(frames: f64) {
    if !wanted() || frames <= 0.0 {
        return;
    }
    LOCAL.with_borrow_mut(flush);
    let v: Vec<u64> = SUMS.iter().map(|s| s.swap(0, Relaxed)).collect();
    let f = |c: C| v[c as usize] as f64 / frames;
    if merge() {
        tracing::info!(
            "indirect merge (per frame): {:.0} runs ran as one, holding {:.0} calls; {:.1} runs made one by one \
             (the run as one did not run)",
            f(C::MergedRuns),
            f(C::MergedCalls),
            f(C::MergeFellBack),
        );
    }
    if !census() || v[C::Calls as usize] == 0 {
        return;
    }
    let runs: Vec<String> = (0..RUN_BUCKETS)
        .map(|b| format!("{:.0}", v[RUN_AT + b] as f64 / frames))
        .collect();
    tracing::info!(
        "indirect census (per frame): {:.0} title indirect calls (draw {:.0}, indexed {:.0}, mesh {:.0}, dispatch \
         {:.0}, other {:.0}); one record {:.0}, more {:.0}, with a count buffer {:.0}; paired with the call before \
         in its chunk {:.0} (first of a chunk {:.0}): back to back {:.0}, of them mergeable {:.0}; runs of 2+ {:.0} \
         holding {:.0} calls (2 / 3-4 / 5-8 / 9-16 / 17-64 / 65+: {}), host calls saved {:.0}",
        f(C::Calls),
        f(C::Draw),
        f(C::Indexed),
        f(C::Mesh),
        f(C::Dispatch),
        f(C::OtherKind),
        f(C::One),
        f(C::More),
        f(C::Counted),
        f(C::Pairs),
        f(C::FirstOfChunk),
        f(C::BackToBack),
        f(C::Mergeable),
        f(C::Runs),
        f(C::InRuns),
        runs.join(" / "),
        f(C::Saved),
    );
    let gapped = v[C::Gapped as usize].max(1) as f64;
    let classes: Vec<String> = (0..class::COUNT)
        .map(|c| {
            format!(
                "{} {:.0}",
                class::NAMES[c],
                v[GAP_CLASS_AT + c] as f64 / frames
            )
        })
        .collect();
    tracing::info!(
        "indirect census (per frame): {:.0} pairs with calls between ({:.1} calls a gap); records contiguous across \
         the gap {:.0}, of them only root state between {:.0}, all of it set again as it was {:.0}; gaps holding: {}",
        f(C::Gapped),
        v[C::GapOps as usize] as f64 / gapped,
        f(C::GapContiguous),
        f(C::GapStateOnly),
        f(C::GapRepeats),
        classes.join(", "),
    );
    let binds = v[C::Binds as usize].max(1) as f64;
    tracing::info!(
        "indirect census (per frame): binds of indirect calls {:.0}: recorded nothing {:.0}, root arguments only \
         {:.0} ({:.2} arguments a bind), set the pipeline {:.0}, the root signature {:.0}, the heaps {:.0}, input \
         buffers {:.0}, failed {:.0}; host-mergeable pairs (records contiguous, only root state between, the bind \
         recorded nothing) {:.0}",
        f(C::Binds),
        f(C::BindQuiet),
        f(C::BindArgsOnly),
        v[C::BindArgs as usize] as f64 / binds,
        f(C::BindPipeline),
        f(C::BindRoot),
        f(C::BindHeaps),
        f(C::BindInputs),
        f(C::BindFailed),
        f(C::HostMergeable),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ei(max: u64, offset: u64) -> Words {
        [0x1000, max, 0x2000, offset, 0, 0]
    }

    #[test]
    fn contiguous_records_follow() {
        assert!(follows(&ei(1, 0), &ei(1, 12), 12));
        assert!(follows(&ei(3, 24), &ei(2, 60), 12));
        assert!(!follows(&ei(1, 0), &ei(1, 24), 12));
        assert!(!follows(&ei(1, 12), &ei(1, 0), 12));
        assert!(!follows(&ei(1, 0), &ei(0, 12), 12));
    }

    #[test]
    fn another_signature_buffer_or_a_count_does_not_follow() {
        let mut other = ei(1, 12);
        other[0] = 0x1001;
        assert!(!follows(&ei(1, 0), &other, 12));
        let mut other = ei(1, 12);
        other[2] = 0x2001;
        assert!(!follows(&ei(1, 0), &other, 12));
        let mut counted = ei(1, 12);
        counted[4] = 0x3000;
        assert!(!follows(&ei(1, 0), &counted, 12));
        assert!(!follows(&counted, &ei(1, 24), 12));
    }

    #[test]
    fn runs_stay_within_the_most() {
        assert!(fits(1, 1, &ei(1, 0)));
        assert!(!fits(1, MOST_CALLS, &ei(1, 0)));
        assert!(!fits(MOST_RECORDS, 2, &ei(1, 0)));
    }

    #[test]
    fn values_hash_by_words() {
        assert_eq!(hash(&[1, 2]), hash(&[1, 2]));
        assert_ne!(hash(&[1, 2]), hash(&[2, 1]));
    }
}
