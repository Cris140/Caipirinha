//! The pipelines of the engine's pipeline objects ([`super::pipelines`] has them by description).
//!
//! The engine draws with an object of its device's; what it described when it created the object was written down then
//! ([`super::device::described`]). An object's address is used again when it is gone, so the description decides: another one at the same address
//! is another pipeline.
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use super::ahead::{Drawn, Wanted};
use super::created;
use super::desc::Pipeline;
use super::fast::Map;
use super::pipelines::{Made, Pipelines};
use super::slow::{self, On};

/// After so many turns what was drawn with in them is written down ([`Drawn::lately`]).
const LATELY: u32 = 120;

/// What the engine's object stands for.
pub(crate) struct Program {
    of: Pipeline,
    /// The engine's words for it.
    words: Arc<[u8]>,
    /// As drawn as a rule, and the form that leaves out pixels of each four ([`super::engine::quad_pixels`]).
    whole: Arc<Made>,
    quad: OnceLock<Arc<Made>>,
    pub(crate) samples: u32,
    pub(crate) sample_mask: u32,
    pub(crate) vrs_flags: u8,
    pub(crate) half_rate: u8,
    pub(crate) raw_shadow: u8,
    pub(crate) ambient_role: u8,
    pub(crate) compute_hash: u64,
}

/// The words the engine described an object with.
pub(crate) type Describe = Box<dyn Fn(usize) -> Option<Arc<[u8]>> + Send + Sync>;

type Known = (Arc<[u8]>, Option<Arc<Program>>);

pub(crate) struct Programs {
    pub(crate) pipelines: Pipelines,
    describe: Describe,
    describe_ptr: Option<fn(usize) -> Option<usize>>,
    by_object: RwLock<Map<usize, Known>>,
    /// Draws wait this long for a pipeline that is not made yet; then they are left out.
    wait: Duration,
    /// The list of what is drawn with, for the next start.
    drawn: Option<Drawn>,
    pub(crate) counts: Counts,
    failed: Mutex<Vec<String>>,
}

#[derive(Default)]
pub(crate) struct Counts {
    objects: AtomicU64,
    /// Objects nobody described, or whose description says something new.
    unknown: AtomicU64,
    /// Draws and dispatches left out because their pipeline was not there yet, and because there never will be one.
    pub(crate) late: AtomicU64,
    pub(crate) without: AtomicU64,
    waited_us: AtomicU64,
}

impl Program {
    /// It is this program of compute alone.
    #[inline]
    pub(crate) fn is_compute(&self, hash: u64) -> bool {
        self.of.compute == Some(hash)
    }

    /// Raw pointer identity of the engine's description words (`Arc<[u8]>`), for lock-free per-recorder caching.
    #[inline]
    pub(crate) fn words_ptr(&self) -> usize {
        Arc::as_ptr(&self.words) as *const u8 as usize
    }

    /// Its programs' hashes, for people.
    pub(crate) fn names(&self) -> String {
        let of = &self.of;
        let mut names: Vec<String> = Vec::new();
        for (stage, hash) in [("cs", of.compute), ("ms", of.mesh), ("vs", of.vertex), ("ps", of.pixel)] {
            names.extend(hash.map(|h| format!("{stage}={h:016x}")));
        }
        names.join(" ")
    }
}

impl Programs {
    pub(crate) fn new(pipelines: Pipelines, describe: Describe, wait: Duration) -> Programs {
        Programs {
            pipelines,
            describe,
            describe_ptr: None,
            by_object: RwLock::default(),
            wait,
            drawn: None,
            counts: Counts::default(),
            failed: Mutex::default(),
        }
    }

    /// Registers a lock-free, refcount-free pointer identity lookup matching `describe`.
    pub(crate) fn with_fast_ptr(mut self, f: fn(usize) -> Option<usize>) -> Programs {
        self.describe_ptr = Some(f);
        self
    }

    /// Writes down from now on what is drawn with.
    pub(crate) fn noted_in(self, drawn: Option<Drawn>) -> Programs {
        Programs { drawn, ..self }
    }

    /// Makes what was drawn with in earlier runs, the first of `before` first, and leaves room for what is new. (Behind what a draw waits for.)
    pub(crate) fn ahead(&self, before: &[Wanted]) {
        before.iter().take(self.ahead_at_most()).for_each(|(of, quad)| drop(self.pipelines.prepare(of, *quad)));
    }

    fn ahead_at_most(&self) -> usize {
        self.pipelines.most() * 3 / 4
    }

    /// Has the driver compile what of `before` had no place in [`Self::ahead`], and holds it nowhere but on disk: whoever did not wait for everything to be
    /// compiled before play ([`super::prepare`]) would stand still at each of them. How many that were.
    pub(crate) fn keep_the_rest(&self, before: &[Wanted]) -> usize {
        before.iter().skip(self.ahead_at_most()).filter(|(of, quad)| self.pipelines.keep(of, *quad) == Ok(true)).count()
    }

    /// Has the driver compile what is in this PC's own list ([`super::met`]) and not kept yet: some pipelines more after each run. How many that were.
    pub(crate) fn keep(&self, list: &Path) -> usize {
        let all = created::pipelines(list).unwrap_or_default();
        all.iter()
            .filter(|of| !of.compute.is_some_and(|h| super::retranslate::wants_or_soft_rt(self.pipelines.pack(), h)))
            .filter(|of| self.pipelines.keep(of, false) == Ok(true))
            .count()
    }

    /// A turn of the pipelines is over ([`Pipelines::turn`]). Now and then it is written down what was drawn with lately.
    ///
    /// # Safety
    /// As there.
    pub(crate) unsafe fn turn(&self, through: &dyn Fn(Instant) -> bool) {
        // SAFETY: the caller's.
        let now = unsafe { self.pipelines.turn(through) };
        if now.is_multiple_of(LATELY)
            && let Some(d) = &self.drawn
        {
            d.lately(&self.pipelines.wanted_since(now - LATELY));
        }
    }

    fn note(&self, of: &Pipeline, quad: bool, words: &[u8]) {
        if let Some(d) = &self.drawn {
            d.note(of, quad, words);
        }
    }

    /// Lock-free identity check for `object` (matches `Arc::ptr_eq` in [`Self::of`]).
    #[inline]
    pub(crate) fn fast_ptr(&self, object: usize) -> Option<usize> {
        self.describe_ptr.and_then(|f| f(object))
    }

    /// What an API object of the engine's draws with. `None`: nobody knows it.
    pub(crate) fn of(&self, object: usize) -> Option<Arc<Program>> {
        let words = (self.describe)(object)?;
        if let Some((w, p)) = self.by_object.read().unwrap_or_else(|e| e.into_inner()).get(&object)
            && Arc::ptr_eq(w, &words)
        {
            return p.clone();
        }
        let program = match created::pipeline(&words) {
            Ok(of) => {
                let whole = self.pipelines.get(&of, false);
                self.note(&of, false, &words);
                let (samples, sample_mask) = of.graphics.as_ref().map_or((1, 1), |g| (g.samples.Count.max(1), g.sample_mask));
                let vrs_flags = super::vrs::classify_pipeline(&of);
                let half_rate = super::halfrate::classify_compute(of.compute);
                let raw_shadow = super::raw_shadows::classify(of.compute);
                let ambient_role = super::ambient::role_of(of.compute);
                let compute_hash = of.compute.unwrap_or(0);
                self.counts.objects.fetch_add(1, Relaxed);
                Some(Arc::new(Program { of, words: words.clone(), whole, quad: OnceLock::new(), samples, sample_mask, vrs_flags, half_rate, raw_shadow, ambient_role, compute_hash }))
            }
            Err(why) => {
                self.counts.unknown.fetch_add(1, Relaxed);
                self.say(&format!("a pipeline's description: {why}"));
                None
            }
        };
        self.by_object.write().unwrap_or_else(|e| e.into_inner()).insert(object, (words, program.clone()));
        program
    }

    /// The pipeline to draw with now. `None`: not yet, or never (counted).
    pub(crate) fn ready<'a>(&self, p: &'a Program, quad: bool) -> Option<&'a Arc<Made>> {
        let with_mask = || {
            self.note(&p.of, true, &p.words);
            self.pipelines.get(&p.of, true)
        };
        let made = if quad { p.quad.get_or_init(with_mask) } else { &p.whole };
        if self.pipelines.want(made) {
            return Some(made);
        }
        if let Some(why) = made.failed() {
            self.counts.without.fetch_add(1, Relaxed);
            self.say(why);
            return None;
        }
        // (It may only have been asked for ahead of its time, or its state went because nobody wanted it for long: now it is wanted.)
        let _ = self.pipelines.get(&p.of, quad);
        let began = Instant::now();
        let there = !self.wait.is_zero() && made.comes(self.wait);
        self.counts.waited_us.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Programs, began.elapsed());
        if !there {
            if let Some(of) = made.stuck() {
                self.say(&format!("{of}: the driver has been compiling it for more than half a minute; what it draws is left out until it is there"));
            } else if let Some(why) = made.failed() {
                // (Whoever asks only once would else never hear why.)
                self.say(why);
            }
            self.counts.late.fetch_add(1, Relaxed);
        }
        there.then_some(made)
    }

    fn say(&self, why: &str) {
        let mut f = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        if f.len() < 40 && !f.iter().any(|w| w == why) {
            tracing::warn!(why, "PC renderer: a pipeline that will not draw");
            f.push(why.to_owned());
        }
    }

    pub(crate) fn waiting(&self) -> u64 {
        self.pipelines.stats().waiting
    }

    /// So many are made, and so many are asked for and not made yet.
    pub(crate) fn made(&self) -> (u64, u64) {
        let s = self.pipelines.stats();
        (s.made, s.waiting)
    }

    pub(crate) fn line(&self) -> String {
        let (c, s) = (&self.counts, self.pipelines.stats());
        let n = |v: &AtomicU64| v.load(Relaxed);
        format!(
            "pipelines: {} objects of the engine's ({} not understood), {} made in {:.0} ms of threads (longest {:.0} ms), {} of them from disk in {:.0} ms, {} gone again ({} \
             may stay), {} waiting, {} failed; \
             {} draws left out until theirs is there, {} for good; waited {} ms; {} root signatures; {}; {} drawn with so far, in all runs; values of sixteen bits side by side {}",
            n(&c.objects),
            n(&c.unknown),
            s.made,
            s.milliseconds,
            s.longest_milliseconds,
            s.from_disk,
            s.from_disk_milliseconds,
            s.gone,
            self.pipelines.most(),
            s.waiting,
            s.failed,
            n(&c.late),
            n(&c.without),
            n(&c.waited_us) / 1000,
            s.signatures,
            self.pipelines.kept(),
            self.drawn.as_ref().map_or(0, Drawn::len),
            super::slim::NARROW.next()
        )
    }
}
