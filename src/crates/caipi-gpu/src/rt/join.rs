//! Bottom-level build calls that follow one another on a list, recorded as
//! one (`CAIPI_TITLE_TASKS`, item `rtjoin`).
//!
//! Two things are adapted from GPL-3.0 code of another project: that the
//! builds are held back until the title's next other call on the list, and
//! what may share a command.
//!
//! The title builds a frame's bottom levels with one call of its own
//! (title+0xfe4e50 and its twin 0x2490110), which hands them to the builder
//! sixteen at a time: a barrier, a call for each sixteen, a barrier. Between
//! two of those calls it records nothing, unless their scratch would run
//! past its buffer: then a barrier, and the scratch from its start again. On
//! the console a call ends before the next begins. Here each was a stretch
//! of its own between two barriers of everything, which the card drains at.
//!
//! Joined, the passes of every call come first, then one barrier, the copies
//! of positions, the builds of all in the title's order, one barrier, and the
//! compacted sizes. A call joins only where no build of it can tell: nothing
//! it writes was written or read by the calls before it, nothing it reads was
//! written by them ([`Memory`]). What the list has after them sees all of
//! them built, as before.
//!
//! Only calls written down join (`CAIPI_RT_DEFER_RECORD` with
//! `CAIPI_DEFER_LISTS`), only bottom levels, and no rehydrates. All that is
//! done at the title's call (the map of structures, sizes, places) stays at
//! the call; only the recording is shared.

use std::sync::{Arc, Mutex, Weak};

use crate::list::Between;
use crate::pack::{self, Part};
use crate::title_tasks::{Count, Item};

/// Bytes of the card's memory: the first, and the one after the last.
pub(super) type Bytes = (u64, u64);

/// Bytes kept as ranges in order, that neither meet nor touch.
#[derive(Default)]
struct Ranges(Vec<Bytes>);

impl Ranges {
    fn meets(&self, (from, to): Bytes) -> bool {
        // (Of those that begin before `to`, the last ends last.)
        from < to && self.0[..self.0.partition_point(|r| r.0 < to)].last().is_some_and(|r| r.1 > from)
    }

    /// Adds a call's ranges at once: put in order one time for all of them (what was there is in
    /// order already, which the sort sees).
    fn add(&mut self, more: impl Iterator<Item = Bytes>) {
        self.0.extend(more.filter(|r| r.0 < r.1));
        self.0.sort();
        self.0.dedup_by(|next, last| {
            let one = next.0 <= last.1;
            if one {
                last.1 = last.1.max(next.1);
            }
            one
        });
    }
}

/// The memory a call's builds use.
#[derive(Default)]
pub(super) struct Uses {
    /// What they and their passes read: the title's buffers.
    pub(super) reads: Vec<Bytes>,
    /// What is written besides the scratch: the structures (an update reads
    /// the one it updates where it writes it), the copies of positions, the
    /// compacted sizes given back.
    pub(super) writes: Vec<Bytes>,
    /// Each build's scratch.
    pub(super) scratch: Vec<Bytes>,
}

/// The memory the calls joined so far use.
#[derive(Default)]
pub(super) struct Memory {
    writes: Ranges,
    reads: Ranges,
}

impl Memory {
    fn free(&self, bytes: Bytes) -> bool {
        !self.writes.meets(bytes) && !self.reads.meets(bytes)
    }

    /// Whether a call that uses `uses` may join: `None` where it may not,
    /// else the builds of it (their places in `uses.scratch`) that need
    /// scratch of their own, theirs being in use.
    pub(super) fn admits(&self, uses: &Uses) -> Option<Vec<usize>> {
        if uses.writes.iter().any(|&w| !self.free(w)) || uses.reads.iter().any(|&r| self.writes.meets(r)) {
            return None;
        }
        Some((0..uses.scratch.len()).filter(|&k| !self.free(uses.scratch[k])).collect())
    }

    pub(super) fn add(&mut self, uses: &Uses) {
        self.writes.add(uses.writes.iter().chain(&uses.scratch).copied());
        self.reads.add(uses.reads.iter().copied());
    }
}

/// What the builds of one recording put on the list, in its order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// The barrier before: the passes' outputs, all unordered access, each
    /// call's post-build buffer.
    Before,
    /// The copies of the positions of this call's bottom levels.
    Copies(usize),
    /// From here on, builds.
    Builds,
    /// A barrier between two builds that share scratch or a structure.
    Between,
    /// This call's build at this place.
    Build(usize, usize),
    /// The barrier after.
    After,
    /// This call's compacted sizes, given to the title.
    Sizes(usize),
}

/// The order of a recording of `calls`: whether each copies positions, and
/// the scratch and the structure of each of its builds. Of one call it is
/// the order there was before calls were joined.
pub(super) fn order(calls: &[(bool, Vec<(Bytes, Bytes)>)]) -> Vec<Step> {
    let mut steps = vec![Step::Before];
    steps.extend((0..calls.len()).filter(|&c| calls[c].0).map(Step::Copies));
    steps.push(Step::Builds);
    // (Written since the last barrier. Builds of two calls never meet there:
    // [`Memory`].)
    let (mut scratches, mut structures) = (Vec::new(), Vec::new());
    for (c, (_, builds)) in calls.iter().enumerate() {
        for (k, &(scratch, structure)) in builds.iter().enumerate() {
            if super::batch_needs_barrier(&mut scratches, &mut structures, scratch, structure) {
                steps.push(Step::Between);
            }
            steps.push(Step::Build(c, k));
        }
    }
    steps.push(Step::After);
    steps.extend((0..calls.len()).map(Step::Sizes));
    steps
}

/// What a build call builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Levels {
    Bottom,
    Top,
    /// Both levels, or a rehydrate's.
    Other,
}

impl Levels {
    pub(super) fn of(rehydrate: bool, mut tops: impl Iterator<Item = bool>) -> Levels {
        let Some(first) = tops.next().filter(|_| !rehydrate) else { return Levels::Other };
        match (first, tops.all(|t| t == first)) {
            (false, true) => Levels::Bottom,
            (true, true) => Levels::Top,
            _ => Levels::Other,
        }
    }
}

/// A build call planned and not recorded yet.
pub(super) trait Call: Sized {
    fn uses(&self) -> Uses;
    /// Gives the builds at `builds` scratch of the layer's; false, with
    /// nothing changed, where there is no memory for it.
    fn own_scratch(&mut self, builds: &[usize]) -> bool;
}

/// Calls recorded together, until the list's translation takes them.
pub(super) struct Batch<C> {
    calls: Vec<C>,
    /// Made when a second call comes: most calls stay alone.
    memory: Option<Memory>,
}

/// Where a batch waits: [`None`] once it is taken.
pub(super) type Place<C> = Mutex<Option<Batch<C>>>;

/// `call` alone, where another may join it.
pub(super) fn alone<C>(call: C) -> Arc<Place<C>> {
    Arc::new(Mutex::new(Some(Batch { calls: vec![call], memory: None })))
}

/// The calls waiting at `place`: none joins them any more.
pub(super) fn taken<C>(place: &Place<C>) -> Vec<C> {
    place.lock().unwrap_or_else(|e| e.into_inner()).take().map_or(Vec::new(), |b| b.calls)
}

/// What became of a call that could join the one before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Joined {
    Yes,
    /// Joined, with scratch of the layer's for some of its builds.
    OwnScratch,
    /// Its memory meets that of the calls before it.
    Meets,
    /// The calls before it are being recorded already.
    Late,
}

/// Joins `call` to the calls waiting at `place`, or gives it back.
pub(super) fn join<C: Call>(place: &Weak<Place<C>>, mut call: C) -> (Joined, Option<C>) {
    let Some(place) = place.upgrade() else { return (Joined::Late, Some(call)) };
    let mut place = place.lock().unwrap_or_else(|e| e.into_inner());
    let Some(batch) = place.as_mut() else { return (Joined::Late, Some(call)) };
    let memory = batch.memory.get_or_insert_with(|| {
        let mut memory = Memory::default();
        batch.calls.iter().for_each(|c| memory.add(&c.uses()));
        memory
    });
    let uses = call.uses();
    let how = match memory.admits(&uses) {
        Some(clash) if clash.is_empty() => {
            memory.add(&uses);
            Joined::Yes
        }
        Some(clash) if call.own_scratch(&clash) => {
            // (Asked again: the scratch is another now.)
            memory.add(&call.uses());
            Joined::OwnScratch
        }
        _ => return (Joined::Meets, Some(call)),
    };
    batch.calls.push(call);
    (how, None)
}

/// The last build call written down on a list ([`crate::list::last_build`]).
pub(crate) struct Last {
    levels: Levels,
    /// Where the list's words ended after it.
    at: crate::list::Place,
    /// Where it waits, if another may join it.
    batch: Option<Weak<Place<super::Later>>>,
}

static JOIN: Item = Item::new("rtjoin");

/// Whether calls are looked at at all: they are counted whatever is left out.
pub(super) fn looked_at() -> bool {
    pack::asked(Part::TitleTasks)
}

/// The levels of two calls, the earlier first, in [`FOLLOWS`].
fn pair(earlier: Levels, later: Levels) -> usize {
    match (earlier, later) {
        (Levels::Bottom, Levels::Bottom) => 0,
        (Levels::Bottom, Levels::Top) => 1,
        (Levels::Top, Levels::Bottom) => 2,
        (Levels::Top, Levels::Top) => 3,
        _ => 4,
    }
}

macro_rules! follows {
    ($($pair:literal),+) => {
        [$([
            Count::new(concat!("rt calls, ", $pair, ": nothing between")),
            Count::new(concat!("rt calls, ", $pair, ": state between")),
            Count::new(concat!("rt calls, ", $pair, ": a barrier between")),
            Count::new(concat!("rt calls, ", $pair, ": a dispatch between")),
            Count::new(concat!("rt calls, ", $pair, ": other work between")),
            Count::new(concat!("rt calls, ", $pair, ": too far to tell")),
        ]),+]
    };
}

/// Build calls that follow another on the same list, by the levels of the two
/// and what is between them.
static FOLLOWS: [[Count; 6]; 5] =
    follows!("bottom then bottom", "bottom then top", "top then bottom", "top then top", "others");

static CALLS: Count = Count::new("rt calls written down");
static JOINED: [Count; 4] = [
    Count::new("rt calls joined"),
    Count::new("rt calls joined with scratch of ours"),
    Count::new("rt calls not joined, memory in use"),
    Count::new("rt calls not joined, too late"),
];

/// Writes `call`, planned at the title's call on the list `this`, down on it:
/// with the build call just before it, or by itself. Given back where the list
/// takes no call.
pub(super) fn write(this: crate::object::This, levels: Levels, call: super::Later) -> Result<(), super::Later> {
    CALLS.add(1);
    let may = levels == Levels::Bottom && JOIN.on();
    let mut call = call;
    if let Some(last) = crate::list::last_build(this) {
        let between = crate::list::since(this, last.at);
        FOLLOWS[pair(last.levels, levels)][between as usize].add(1);
        if may
            && between == Between::Nothing
            && let Some(batch) = &last.batch
        {
            let (how, back) = join(batch, call);
            JOINED[how as usize].add(1);
            let Some(back) = back else {
                // (Nothing is written down: the list's words still end where
                // they did, and the next call may join these.)
                crate::list::keep_build(this, last);
                return Ok(());
            };
            call = back;
        }
    }
    let place = alone(call);
    let batch = may.then(|| Arc::downgrade(&place));
    let run = place.clone();
    if crate::list::write_external(this, Box::new(move |back| super::Later::run_all(taken(&run), back))).is_err() {
        return Err(taken(&place).pop().expect("nothing took it"));
    }
    if let Some(at) = crate::list::place(this) {
        crate::list::keep_build(this, Last { levels, at, batch });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// A small generator of numbers (xorshift): the cases are the same in every run.
    struct Dice(u64);
    impl Dice {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
        /// Bytes among the first `space`, at most `most` of them (at times none).
        fn bytes(&mut self, space: u64, most: u64) -> Bytes {
            let at = self.below(space);
            (at, at + self.below(most + 1))
        }
    }

    #[test]
    fn ranges_meet_where_a_byte_is_shared() {
        let mut dice = Dice(0x9E37_79B9);
        for _ in 0..3000 {
            let (mut ranges, mut bytes) = (Ranges::default(), [false; 160]);
            for _ in 0..dice.below(6) {
                let some: Vec<Bytes> = (0..dice.below(5)).map(|_| dice.bytes(128, 24)).collect();
                ranges.add(some.iter().copied());
                some.iter().for_each(|r| bytes[r.0 as usize..r.1 as usize].fill(true));
            }
            for _ in 0..20 {
                let r = dice.bytes(128, 24);
                assert_eq!(ranges.meets(r), bytes[r.0 as usize..r.1 as usize].contains(&true), "{r:?} in {:?}", ranges.0);
            }
            // (Neither meeting nor touching.)
            assert!(ranges.0.windows(2).all(|r| r[0].1 < r[1].0) && ranges.0.iter().all(|r| r.0 < r.1));
        }
    }

    fn one(reads: &[Bytes], structure: Bytes, scratch: Bytes) -> Uses {
        Uses { reads: reads.to_vec(), writes: vec![structure], scratch: vec![scratch] }
    }

    /// The rules, one at a time, after a build of the vertices at 100..200 into 1000..1100 with
    /// scratch 5000..5100.
    #[test]
    fn a_build_joins_only_where_it_cannot_tell() {
        let mut memory = Memory::default();
        memory.add(&one(&[(100, 200)], (1000, 1100), (5000, 5100)));
        let admits = |uses: &Uses| memory.admits(uses);
        // Memory of its own; the same vertices read again; next to what was written.
        assert_eq!(admits(&one(&[(200, 300)], (1100, 1200), (5100, 5200))), Some(vec![]));
        assert_eq!(admits(&one(&[(100, 200)], (900, 1000), (4900, 5000))), Some(vec![]));
        // A structure where one was built (an update of it among them), or over its scratch.
        assert_eq!(admits(&one(&[], (1000, 1100), (6000, 6100))), None);
        assert_eq!(admits(&one(&[], (1099, 1200), (6000, 6100))), None);
        assert_eq!(admits(&one(&[], (5050, 5060), (6000, 6100))), None);
        // A structure over vertices an earlier build reads.
        assert_eq!(admits(&one(&[], (150, 160), (6000, 6100))), None);
        // Vertices, or an update's source, where a structure or scratch was written.
        assert_eq!(admits(&one(&[(1050, 1060)], (2000, 2100), (6000, 6100))), None);
        assert_eq!(admits(&one(&[(5099, 5200)], (2000, 2100), (6000, 6100))), None);
        // Scratch in use, by a build or as vertices: its own, for that build alone.
        assert_eq!(admits(&one(&[], (2000, 2100), (5099, 5200))), Some(vec![0]));
        assert_eq!(admits(&one(&[], (2000, 2100), (199, 300))), Some(vec![0]));
        let two = Uses { reads: vec![], writes: vec![(2000, 2100), (2100, 2200)], scratch: vec![(6000, 6100), (5000, 5100)] };
        assert_eq!(admits(&two), Some(vec![1]));
    }

    /// The order of one call's recording before calls were joined, as `record_jobs` wrote it.
    fn order_before(copies: bool, builds: &[(Bytes, Bytes)]) -> Vec<Step> {
        let mut steps = vec![Step::Before];
        if copies {
            steps.push(Step::Copies(0));
        }
        steps.push(Step::Builds);
        let (mut scratches, mut structures): (Vec<Bytes>, Vec<Bytes>) = (Vec::new(), Vec::new());
        for (k, &(scratch, structure)) in builds.iter().enumerate() {
            let meet = |a: Bytes, b: Bytes| a.0 < b.1 && b.0 < a.1;
            if scratches.iter().any(|&s| meet(s, scratch)) || structures.iter().any(|&s| meet(s, structure)) {
                steps.push(Step::Between);
                scratches.clear();
                structures.clear();
            }
            scratches.push(scratch);
            structures.push(structure);
            steps.push(Step::Build(0, k));
        }
        steps.extend([Step::After, Step::Sizes(0)]);
        steps
    }

    #[test]
    fn one_call_is_recorded_as_before() {
        let mut dice = Dice(77);
        for n in 0..4000u64 {
            let builds: Vec<(Bytes, Bytes)> =
                (0..n % 17).map(|_| (dice.bytes(4000, 300), dice.bytes(4000, 300))).collect();
            let copies = dice.below(2) == 0;
            assert_eq!(order(&[(copies, builds.clone())]), order_before(copies, &builds));
        }
    }

    /// The title's split at sixteen: twenty builds in two calls, one barrier before and one
    /// after, the builds in the title's order.
    #[test]
    fn two_calls_share_their_barriers() {
        let build = |k: u64| ((k * 256, k * 256 + 256), (0x10_0000 + k * 256, 0x10_0100 + k * 256));
        let calls = [(false, (0..16).map(build).collect()), (true, (16..20).map(build).collect())];
        let mut want = vec![Step::Before, Step::Copies(1), Step::Builds];
        want.extend((0..16).map(|k| Step::Build(0, k)));
        want.extend((0..4).map(|k| Step::Build(1, k)));
        want.extend([Step::After, Step::Sizes(0), Step::Sizes(1)]);
        assert_eq!(order(&calls), want);
    }

    /// A call of the tests: builds of (reads, structure, scratch).
    #[derive(Clone, Debug)]
    struct Fake {
        builds: Vec<(Vec<Bytes>, Bytes, Bytes)>,
        /// Where scratch of its own begins (0: there is none to be had).
        spare: u64,
        own: usize,
    }

    impl Call for Fake {
        fn uses(&self) -> Uses {
            let mut uses = Uses::default();
            for (reads, structure, scratch) in &self.builds {
                uses.reads.extend(reads);
                uses.writes.push(*structure);
                uses.scratch.push(*scratch);
            }
            uses
        }

        fn own_scratch(&mut self, builds: &[usize]) -> bool {
            if self.spare == 0 {
                return false;
            }
            for &k in builds {
                let scratch = &mut self.builds[k].2;
                *scratch = (self.spare, self.spare + scratch.1 - scratch.0);
                self.spare = scratch.1;
                self.own += 1;
            }
            true
        }
    }

    /// Who wrote a byte last: a build (its call and place), a build's scratch, or the title.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum By {
        Title,
        Build(usize, usize),
        Scratch,
    }

    /// Runs `steps` of `calls`: what each build read, and what is left in memory. `Err` where two
    /// accesses with no barrier between them meet, one of them a write.
    #[allow(clippy::type_complexity)]
    fn run(calls: &[Fake], steps: &[Step]) -> Result<(BTreeMap<(usize, usize), Vec<By>>, Vec<By>), String> {
        const SPACE: usize = 1 << 12;
        let mut memory = vec![By::Title; SPACE];
        let (mut written, mut read) = (vec![false; SPACE], vec![false; SPACE]);
        let mut seen = BTreeMap::new();
        for step in steps {
            let Step::Build(c, k) = *step else {
                if matches!(step, Step::Between | Step::Before | Step::After) {
                    written.fill(false);
                    read.fill(false);
                }
                continue;
            };
            let (reads, structure, scratch) = &calls[c].builds[k];
            let bytes = |r: &Bytes| r.0 as usize..r.1 as usize;
            // (An update reads the structure it writes.)
            let saw: Vec<usize> = reads.iter().chain([structure]).flat_map(bytes).collect();
            if let Some(at) = saw.iter().find(|&&at| written[at]) {
                return Err(format!("build {k} of call {c} reads {at} as it is written"));
            }
            seen.insert((c, k), saw.iter().map(|&at| memory[at]).collect());
            let writes = bytes(structure).map(|at| (at, By::Build(c, k))).chain(bytes(scratch).map(|at| (at, By::Scratch)));
            for (at, by) in writes {
                if written[at] || read[at] {
                    return Err(format!("build {k} of call {c} writes {at} in use"));
                }
                memory[at] = by;
            }
            bytes(structure).chain(bytes(scratch)).for_each(|at| written[at] = true);
            reads.iter().flat_map(bytes).for_each(|at| read[at] = true);
        }
        Ok((seen, memory))
    }

    /// Thousands of runs of calls, joined or not as [`join`] says, against the same calls one
    /// after another, each between its barriers: every build reads the same, nothing meets
    /// without a barrier between, and the same structures are left.
    #[test]
    fn joined_calls_build_what_they_built_apart() {
        // (What was left as scratch is nothing to read: only the rest is compared.)
        let same = |before: &[By], after: &[By]| before.iter().zip(after).all(|(b, a)| b == a || *b == By::Scratch);
        // The title's memory ends here in every case; scratch of our own begins after it.
        const OURS: usize = 3100;
        let mut dice = Dice(0xC0FF_EE11);
        let mut how_many = [0u32; 4];
        for case in 0..20_000u32 {
            // (Crowded in half of the cases. The builds of one call have memory apart: their
            // order within the call is as it was, and not what is looked at.)
            let space = if case % 2 == 0 { 600 } else { 3000 };
            let mut calls: Vec<Fake> = Vec::new();
            for c in 0..2 + dice.below(4) {
                let (mut builds, mut own) = (Vec::new(), Memory::default());
                for _ in 0..1 + dice.below(4) {
                    let [read, structure, scratch] = [(); 3].map(|()| dice.bytes(space, 40));
                    let meet = |a: Bytes, b: Bytes| a.0.max(b.0) < a.1.min(b.1);
                    let uses = one(&[read], structure, scratch);
                    if !meet(read, structure)
                        && !meet(read, scratch)
                        && !meet(structure, scratch)
                        && own.admits(&uses).is_some_and(|clash| clash.is_empty())
                    {
                        own.add(&uses);
                        builds.push((vec![read], structure, scratch));
                    }
                }
                let spare = if dice.below(4) == 0 { 0 } else { OURS as u64 + c * 200 };
                calls.push(Fake { builds, spare, own: 0 });
            }
            let mut apart = Vec::new();
            for (c, call) in calls.iter().enumerate() {
                apart.push(Step::Before);
                apart.extend((0..call.builds.len()).map(|k| Step::Build(c, k)));
                apart.push(Step::After);
            }
            let before = run(&calls, &apart).expect("the calls apart");
            let mut batches: Vec<Arc<Place<Fake>>> = Vec::new();
            for call in calls.clone() {
                let left = match batches.last() {
                    Some(last) => {
                        let (how, left) = join(&Arc::downgrade(last), call);
                        how_many[how as usize] += 1;
                        assert_eq!(left.is_none(), matches!(how, Joined::Yes | Joined::OwnScratch));
                        left
                    }
                    None => Some(call),
                };
                batches.extend(left.map(alone));
            }
            let (mut all, mut steps) = (Vec::new(), Vec::new());
            for batch in &batches {
                let calls = taken(batch);
                let spans = |c: &Fake| (false, c.builds.iter().map(|b| (b.2, b.1)).collect());
                let from = all.len();
                steps.extend(order(&calls.iter().map(spans).collect::<Vec<_>>()).into_iter().map(|s| match s {
                    Step::Build(c, k) => Step::Build(from + c, k),
                    s => s,
                }));
                all.extend(calls);
            }
            let after = run(&all, &steps).unwrap_or_else(|why| panic!("case {case}: {why}\n{calls:?}"));
            assert!(before.0.iter().all(|(build, saw)| same(saw, &after.0[build])), "case {case}: {calls:?}");
            // (The title's memory: past it is the scratch of our own.)
            assert!(same(&before.1[..OURS], &after.1[..OURS]), "case {case}: {calls:?}");
        }
        // (All that can happen did, often, but the last, which only another thread brings.)
        assert!(how_many[..3].iter().all(|&n| n > 500), "{how_many:?}");
        assert_eq!(how_many[3], 0);
    }

    #[test]
    fn a_batch_taken_or_let_go_takes_no_more() {
        let call = |at: u64| Fake { builds: vec![(vec![], (at, at + 1), (at + 1, at + 2))], spare: 0, own: 0 };
        let place = alone(call(0));
        let weak = Arc::downgrade(&place);
        assert!(matches!(join(&weak, call(10)), (Joined::Yes, None)));
        assert!(matches!(join(&weak, call(10)), (Joined::Meets, Some(_))));
        // Scratch in use, and no memory for more: not joined, nothing changed.
        let clash = Fake { builds: vec![(vec![], (20, 21), (1, 2))], spare: 0, own: 0 };
        assert!(matches!(join(&weak, clash), (Joined::Meets, Some(Fake { own: 0, .. }))));
        assert_eq!(taken(&place).len(), 2);
        assert!(matches!(join(&weak, call(30)), (Joined::Late, Some(_))));
        assert!(taken(&place).is_empty());
        drop(place);
        assert!(matches!(join(&weak, call(30)), (Joined::Late, Some(_))));
    }

    #[test]
    fn a_call_is_named_by_its_levels() {
        let of = |rehydrate, tops: &[bool]| Levels::of(rehydrate, tops.iter().copied());
        assert_eq!(of(false, &[false, false]), Levels::Bottom);
        assert_eq!(of(false, &[true]), Levels::Top);
        assert_eq!(of(false, &[false, true]), Levels::Other);
        assert_eq!(of(false, &[true, false]), Levels::Other);
        assert_eq!(of(true, &[false]), Levels::Other);
        assert_eq!(of(false, &[]), Levels::Other);
    }

    /// What a call costs the title's thread here: put where another may join it, and joined to
    /// those before it, sixteen builds a call as the title's builder makes them.
    #[test]
    fn times() {
        const BUILDS: u64 = 16;
        let call = |c: u64| Fake {
            builds: (c * BUILDS..(c + 1) * BUILDS)
                .map(|b| {
                    // (Vertices, indices and transform of a geometry; memory in no order.)
                    let at = |base: u64, size: u64| (base + b * 7919 % 4096 * size, base + (b * 7919 % 4096 + 1) * size);
                    (vec![at(1 << 40, 65536), at(1 << 41, 16384), at(1 << 42, 64)], at(1 << 43, 131_072), at(1 << 44, 32768))
                })
                .collect(),
            spare: 0,
            own: 0,
        };
        for calls in [2, 4, 8, 32] {
            const ROUNDS: u32 = 2000;
            let (mut apart, mut joined) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
            for _ in 0..ROUNDS {
                let made: Vec<Fake> = (0..calls).map(call).collect();
                let again = made.clone();
                let began = std::time::Instant::now();
                let places: Vec<_> = made.into_iter().map(alone).collect();
                apart += began.elapsed();
                std::hint::black_box(&places);
                let mut again = again.into_iter();
                let began = std::time::Instant::now();
                let place = alone(again.next().unwrap());
                for call in again {
                    assert!(matches!(join(&Arc::downgrade(&place), call), (Joined::Yes, None)));
                }
                joined += began.elapsed();
                std::hint::black_box(&place);
            }
            let each = |d: std::time::Duration| d.as_nanos() as f64 / f64::from(ROUNDS) / calls as f64;
            println!("{calls} calls of {BUILDS} builds: apart {:.0} ns a call, joined {:.0} ns a call", each(apart), each(joined));
        }
    }
}
