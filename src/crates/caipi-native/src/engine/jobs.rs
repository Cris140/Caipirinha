//! The engine's workers look a moment longer for the next job before they go to sleep.
//!
//! The engine cuts the work of a frame into thousands of small jobs (5,500 in the city, of 20 microseconds each), which the thirteen workers of its
//! two pools take out of queues. A worker that finds none goes to sleep at once, at an event of the system's, and whoever has a job for a pool wakes
//! as many as its jobs can keep busy, less those that are awake. On the console sleeping and waking are cheap. On a PC both together cost as much as
//! such a job or more, and half of it is paid by the thread that has the job, which is often the one a frame waits for.
//!
//! So a worker looks on for a moment ([`Look`]) before it sleeps. It counts as awake meanwhile, so nobody wakes another one for what it will find.
//! What follows is the engine's own again: it says that it sleeps, looks once more, and sleeps.
//!
//! While it looks on it holds a processor, and in the city there are more threads that could go on than processors. 1,000 looks of a frame found a job, after
//! 7 microseconds; 380 found none and took all of their 30, which is most of the 17 ms a frame that went into looking; and for half of that time another
//! worker was awake already and had no processor to go on. (Of the 380 woken in a frame two in three were there within 10 microseconds, but 24 waited for
//! more than 300.) So whoever looks sees whether one that was woken has not come yet ([`COMING`]), and then goes sooner. To let others go first and look on
//! behind them (`SwitchToThread`) was worse than nothing: whoever has a job for a pool counts that worker as awake, however long it stands behind.
//!
//! `CAIPI_PC_JOB_LOOK=<microseconds>[/<microseconds while a woken one has not come>][x<workers>]` says for how long, and how many of them at the same time;
//! `0` leaves it as the engine has it. Several of these with commas between them take turns with every report of the renderer's, so that one run tells them
//! apart. The log says what each of them did.
use std::arch::x86_64::{_mm_pause, _rdtsc};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// A call in the engine's code, and the function it is to.
struct Call {
    at: usize,
    is: [u8; 5],
    to: usize,
}

/// A worker asks its pool for a job.
const ASKS: Call = Call { at: 0x0221_C25C, is: [0xE8, 0x8F, 0x17, 0xB8, 0x02], to: 0x04D9_D9F0 };
/// It sleeps at its event.
const SLEEPS: Call = Call { at: 0x0221_C3BD, is: [0xE8, 0x0E, 0xC1, 0xF5, 0xFD], to: 0x0017_84D0 };
/// A pool wakes one of its workers.
const WAKES: Call = Call { at: 0x04DA_42B1, is: [0xE8, 0x7A, 0x16, 0x26, 0xFB], to: 0x0000_5930 };

/// The two pools that have more than one worker. They stand one behind the other, and each takes from the other when it has nothing itself.
const POOLS: usize = 0x071B_FD00;

/// The engine's functions behind those calls.
static TAKE: AtomicUsize = AtomicUsize::new(0);
static SLEEP: AtomicUsize = AtomicUsize::new(0);
static WAKE: AtomicUsize = AtomicUsize::new(0);

type Take = unsafe extern "system" fn(*const Pool) -> usize;

/// A pool of the engine's workers.
#[repr(C)]
struct Pool {
    _workers: usize,
    queues: *const Queue,
    _number: u32,
    count: u32,
    /// The last queue's number, which is also the one it takes from first.
    last: i32,
    /// What is not done yet, in sixteenths of what keeps a worker busy.
    _left: AtomicU32,
    /// Nought when the engine ends.
    runs: AtomicU32,
    _4: u32,
    /// Whose workers it wakes, too, when there is more than its own can do.
    _helped_by: *const Pool,
    /// Where its workers look when it has nothing.
    second: *const Pool,
    _8: usize,
}
const _: () = assert!(size_of::<Pool>() == 0x40);

/// One of its queues, a ring of 2,048 places.
#[repr(C)]
struct Queue {
    put: AtomicU32,
    taken: AtomicU32,
    _places: [AtomicU32; 0x1800],
}
const _: () = assert!(size_of::<Queue>() == 0x6008);

impl Pool {
    fn queues(&self) -> &[Queue] {
        if self.queues.is_null() || self.last < 0 {
            return &[];
        }
        // SAFETY: the engine makes them with the pool, and they stay.
        unsafe { std::slice::from_raw_parts(self.queues, self.last as usize + 1) }
    }

    /// (Only a look: the lines are everybody's until somebody puts something in.)
    fn has_some(&self) -> bool {
        self.queues().iter().any(|q| q.put.load(Relaxed) != q.taken.load(Relaxed))
    }
}

/// How long a worker looks on, and how many may at the same time.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    micros: u32,
    /// While a worker that was woken has no processor yet.
    crowded: u32,
    at_once: u32,
}

#[cfg(test)]
const USUAL: Look = Look { micros: 15, crowded: 15, at_once: 3 };
const ALL: u32 = 64;

/// Default look window scaled by logical CPU threads (from LMB v0.9.0):
/// `< 8` threads stay off to avoid starving sibling work; `>= 8` threads spin
/// up to `15 us` with at most `min(threads / 4, 3)` workers spinning at once.
fn default_look(logical_threads: usize) -> Look {
    if logical_threads < 8 {
        Look { micros: 0, crowded: 0, at_once: ALL }
    } else {
        Look { micros: 15, crowded: 15, at_once: ((logical_threads / 4) as u32).clamp(1, 3) }
    }
}

impl std::fmt::Display for Look {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.micros)?;
        if self.crowded != self.micros {
            write!(f, "/{}", self.crowded)?;
        }
        if self.at_once < ALL { write!(f, "x{}", self.at_once) } else { Ok(()) }
    }
}

/// For the log: how long they looked on until now. The next turn begins.
pub(super) fn said() -> String {
    STATE.get().map_or_else(|| "no".into(), State::turn_over)
}

/// So many of them can take turns.
const MOST: usize = 8;
/// Until the world is drawn, what is counted goes here.
const LOADING: usize = MOST;

/// As written in the variable.
fn looks(text: &str) -> Option<Vec<Look>> {
    let one = |text: &str| {
        let (micros, at_once) = text.trim().split_once('x').map_or((text.trim(), None), |(m, n)| (m, Some(n)));
        let (micros, crowded) = micros.split_once('/').unwrap_or((micros, micros));
        let [micros, crowded] = [micros, crowded].map(|m| m.parse().ok().filter(|&m| m <= 1000));
        Some(Look { micros: micros?, crowded: crowded?, at_once: at_once.map_or(Some(ALL), |n| n.parse().ok())? })
    };
    text.split(',').map(one).collect::<Option<Vec<_>>>().filter(|all| all.len() <= MOST)
}

/// What a thread counts of its own.
#[derive(Clone, Copy)]
enum What {
    /// Jobs found while looking on, looks that found none, and how long both took (in ticks of the processor's clock, as all times here).
    Found,
    Nothing,
    Looked,
    /// Times asleep, and how long it took from the call that ended it until the worker was there.
    Slept,
    Late,
    /// Workers woken, and how long that held the caller up.
    Woke,
    Waking,
    /// Looks that ended sooner, as a woken worker had not come yet.
    Left,
}
const WHATS: usize = What::Left as usize + 1;

/// Every thread has one of these, by turn: a count they shared would cost them more than what it counts.
#[repr(align(128))]
#[derive(Default)]
struct Counts([[AtomicU64; WHATS]; MOST + 1]);

static COUNTS: Mutex<Vec<&'static Counts>> = Mutex::new(Vec::new());
thread_local! {
    static MINE: &'static Counts = {
        let mine: &'static Counts = Box::leak(Box::default());
        COUNTS.lock().unwrap_or_else(PoisonError::into_inner).push(mine);
        mine
    };
}

impl Counts {
    /// (Nobody else writes here.)
    fn add(&self, turn: usize, what: What, n: u64) {
        let count = &self.0[turn][what as usize];
        count.store(count.load(Relaxed) + n, Relaxed);
    }
}

/// How long the frames of a turn took: how many there were for each tenth of a millisecond.
struct Frames {
    took: [AtomicU32; 2048],
    micros: AtomicU64,
    jobs: AtomicU64,
}

impl Frames {
    const fn new() -> Frames {
        Frames { took: [const { AtomicU32::new(0) }; 2048], micros: AtomicU64::new(0), jobs: AtomicU64::new(0) }
    }

    fn one(&self, took: Duration) {
        let micros = took.as_micros() as u64;
        self.took[(micros / 100).min(2047) as usize].fetch_add(1, Relaxed);
        self.micros.fetch_add(micros, Relaxed);
    }

    fn count(&self) -> u64 {
        self.took.iter().map(|n| u64::from(n.load(Relaxed))).sum()
    }

    /// So many of a thousand frames took no longer (milliseconds).
    fn no_longer(&self, of_thousand: u64) -> f32 {
        let wanted = (self.count() * of_thousand).div_ceil(1000);
        let mut seen = 0;
        let at = self.took.iter().position(|n| {
            seen += u64::from(n.load(Relaxed));
            seen >= wanted
        });
        at.map_or(0.0, |at| at as f32 / 10.0)
    }
}

static FRAMES: [Frames; MOST + 1] = [const { Frames::new() }; MOST + 1];

struct State {
    looks: Vec<Look>,
    /// Of the processor's clock, in a microsecond.
    ticks: u64,
    base: usize,
    /// Whose turn it is.
    now: AtomicUsize,
    /// What had been taken out of each queue when that began.
    since: Mutex<Vec<u32>>,
    /// How many look on just now.
    looking: Alone,
}

/// (On a line of its own: all of the workers write it.)
#[repr(align(128))]
struct Alone(AtomicU32);

static STATE: OnceLock<State> = OnceLock::new();

fn ticks() -> u64 {
    // SAFETY: every processor of this kind has it.
    unsafe { _rdtsc() }
}

impl State {
    fn new(base: usize, looks: Vec<Look>) -> State {
        // (A thread that is interrupted between its two clocks finds too few: the most of three is right.)
        let measured = || {
            let (at, from) = (Instant::now(), ticks());
            while at.elapsed() < Duration::from_millis(1) {
                std::hint::spin_loop();
            }
            (ticks() - from) as f64 / (at.elapsed().as_secs_f64() * 1e6)
        };
        let ticks = measured().max(measured()).max(measured());
        State { looks, ticks: ticks.max(1.0) as u64, base, now: AtomicUsize::new(LOADING), since: Mutex::default(), looking: Alone(AtomicU32::new(0)) }
    }

    fn look(&self, turn: usize) -> Look {
        self.looks[if turn == LOADING { 0 } else { turn }]
    }

    /// What has been taken out of each queue of the two pools so far.
    fn taken(&self) -> Vec<u32> {
        if self.base == 0 {
            return Vec::new();
        }
        // SAFETY: the engine's own two pools (all noughts until it makes them).
        let pools = unsafe { std::slice::from_raw_parts((self.base + POOLS) as *const Pool, 2) };
        pools.iter().flat_map(|p| p.queues()).map(|q| q.taken.load(Relaxed)).collect()
    }

    /// Puts the jobs since the last time down to the turn that is on.
    fn settle(&self, since: &mut Vec<u32>) {
        let now = self.taken();
        if now.len() == since.len() {
            let jobs: u64 = now.iter().zip(&*since).map(|(now, then)| u64::from(now.wrapping_sub(*then))).sum();
            FRAMES[self.now.load(Relaxed)].jobs.fetch_add(jobs, Relaxed);
        }
        *since = now;
    }

    /// The next turn begins. How long they looked on in this one.
    fn turn_over(&self) -> String {
        let turn = self.now.load(Relaxed);
        if turn != LOADING && self.looks.len() > 1 {
            self.settle(&mut self.since.lock().unwrap_or_else(PoisonError::into_inner));
            self.now.store((turn + 1) % self.looks.len(), Relaxed);
        }
        self.look(turn).to_string()
    }

    /// A frame of the world's was shown.
    fn frame(&self, took: Duration) {
        let turn = self.now.load(Relaxed);
        if turn != LOADING {
            return FRAMES[turn].one(took);
        }
        self.settle(&mut self.since.lock().unwrap_or_else(PoisonError::into_inner));
        self.now.store(0, Relaxed);
    }

    fn line(&self, turn: usize, counts: &[&'static Counts]) -> Option<String> {
        let (look, f) = (self.look(turn), &FRAMES[turn]);
        let frames = f.count().max(u64::from(turn == LOADING));
        let of = |what: What| counts.iter().map(|c| c.0[turn][what as usize].load(Relaxed)).sum::<u64>();
        let each = |n: u64| n as f64 / frames as f64;
        let micros = |all: u64, n: u64| all as f64 / self.ticks as f64 / n.max(1) as f64;
        (frames > 0 && of(What::Slept) + of(What::Found) > 0).then(|| {
            format!(
                "jobs: all look on for {look} us: {}each with {:.0} jobs; {:.0} found so, {:.0} looks for nothing ({:.0} ended sooner for a woken one), {:.2} ms of looking; {:.0} times asleep, up \
                 {:.1} us after the call; {:.0} calls of {:.1} us, {:.2} ms",
                if turn == LOADING {
                    "until the world was there, all of it as one frame, ".to_string()
                } else {
                    let (half, most, nearly) = (f.no_longer(500), f.no_longer(990), f.no_longer(999));
                    format!("{frames} frames of {:.2} ms, half within {half:.1}, 99 of 100 within {most:.1}, 999 of 1000 within {nearly:.1}, ", f.micros.load(Relaxed) as f64 / 1000.0 / frames as f64)
                },
                each(f.jobs.load(Relaxed)),
                each(of(What::Found)),
                each(of(What::Nothing)),
                each(of(What::Left)),
                micros(of(What::Looked), 1000 * frames),
                each(of(What::Slept)),
                micros(of(What::Late), of(What::Slept)),
                each(of(What::Woke)),
                micros(of(What::Waking), of(What::Woke)),
                micros(of(What::Waking), 1000 * frames),
            )
        })
    }
}

/// A frame of the world's was shown, so long after the one before it.
pub(crate) fn frame(took: Duration) {
    if let Some(state) = STATE.get() {
        state.frame(took);
    }
}

/// What the workers did, for the log.
pub(crate) fn lines() -> Vec<String> {
    let Some(state) = STATE.get() else { return Vec::new() };
    state.settle(&mut state.since.lock().unwrap_or_else(PoisonError::into_inner));
    let counts = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    (0..state.looks.len()).chain([LOADING]).filter_map(|turn| state.line(turn, &counts)).collect()
}

/// In place of the engine's function where a worker asks its own pool.
unsafe extern "system" fn next(pool: *const Pool) -> usize {
    super::ranks::stands(super::ranks::Part::Worker);
    // SAFETY: the function this stands in for, and the pool it was called with.
    let (take, pool) = unsafe { (std::mem::transmute::<usize, Take>(TAKE.load(Relaxed)), &*pool) };
    // SAFETY: as above.
    let job = unsafe { take(pool) };
    match STATE.get() {
        // (A pool with one worker has work now and then: that one sleeps.)
        Some(state) if job == 0 && pool.count > 1 => {
            let turn = state.now.load(Relaxed);
            // SAFETY: as above.
            MINE.with(|mine| unsafe { look_on(state, state.look(turn), pool, take, |what, n| mine.add(turn, what, n)) })
        }
        _ => job,
    }
}

/// There was nothing in `pool`: looks there and in its second one until there is something or the time is over (nought).
///
/// # Safety
/// `take` takes a job out of a pool.
unsafe fn look_on(state: &State, look: Look, pool: &Pool, take: Take, count: impl Fn(What, u64)) -> usize {
    /// Between two looks: about a tenth of a microsecond, in which the processor is the neighbour's.
    const PAUSES: u32 = 8;
    if look.micros == 0 {
        return 0;
    }
    let mut claimed = false;
    let mut spinning = state.looking.0.load(Relaxed);
    while spinning < look.at_once {
        match state.looking.0.compare_exchange_weak(spinning, spinning + 1, Acquire, Relaxed) {
            Ok(_) => {
                claimed = true;
                break;
            }
            Err(now) => spinning = now,
        }
    }
    if !claimed {
        return 0;
    }
    let mut found = 0;
    // SAFETY: the engine's own, or none.
    let second = unsafe { pool.second.as_ref() };
    let (begun, most, crowded) = (ticks(), u64::from(look.micros) * state.ticks, u64::from(look.crowded) * state.ticks);
    let gone = loop {
        for from in [Some(pool), second].into_iter().flatten() {
            if from.has_some() {
                // SAFETY: by contract. (Somebody else may have been quicker.)
                found = unsafe { take(from) };
                if found != 0 {
                    break;
                }
            }
        }
        let gone = ticks().saturating_sub(begun);
        if found != 0 || gone >= most || pool.runs.load(Relaxed) == 0 {
            break gone;
        }
        if gone >= crowded && COMING.0.load(Relaxed) != 0 {
            count(What::Left, 1);
            break gone;
        }
        for _ in 0..PAUSES {
            _mm_pause();
        }
    };
    count(if found != 0 { What::Found } else { What::Nothing }, 1);
    count(What::Looked, gone);
    state.looking.0.fetch_sub(1, Release);
    found
}

/// When the worker at an event was last woken. (Two events in the same place: a wrong time now and then in a log.)
static WOKEN: [AtomicU64; 1024] = [const { AtomicU64::new(0) }; 1024];

/// How many of those places have a time in them: workers that were woken and have not come yet. (By places, not by calls: an event that is set twice wakes
/// once. So nothing is ever left over.)
static COMING: Alone = Alone(AtomicU32::new(0));

fn woken(event: usize) -> &'static AtomicU64 {
    &WOKEN[(event >> 2) % WOKEN.len()]
}

/// The worker at `event` is being woken.
fn comes(event: usize, now: u64) {
    if woken(event).swap(now.max(1), Relaxed) == 0 {
        COMING.0.fetch_add(1, Relaxed);
    }
}

/// It is there. When it was woken (nought: nobody did).
fn came(event: usize) -> u64 {
    let called = woken(event).swap(0, Relaxed);
    if called != 0 {
        COMING.0.fetch_sub(1, Relaxed);
    }
    called
}

fn count(all: impl IntoIterator<Item = (What, u64)>) {
    if let Some(state) = STATE.get() {
        let turn = state.now.load(Relaxed);
        MINE.with(|mine| all.into_iter().for_each(|(what, n)| mine.add(turn, what, n)));
    }
}

/// The engine's own, and what it took.
unsafe extern "system" fn sleep(event: usize) -> u32 {
    // SAFETY: the function this stands in for, with its argument.
    let answer = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> u32>(SLEEP.load(Relaxed))(event) };
    let (now, called) = (ticks(), came(event));
    count([(What::Slept, 1), (What::Late, if called == 0 { 0 } else { now.saturating_sub(called) })]);
    answer
}

/// The engine's own, and what it took.
unsafe extern "system" fn wake(event: usize) -> i32 {
    let begun = ticks();
    comes(event, begun);
    // SAFETY: the function this stands in for, with its argument.
    let answer = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> i32>(WAKE.load(Relaxed))(event) };
    count([(What::Woke, 1), (What::Waking, ticks().saturating_sub(begun))]);
    answer
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    let asked = std::env::var("CAIPI_PC_JOB_LOOK").ok();
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let looks = asked.as_deref().and_then(looks).unwrap_or_else(|| {
        if let Some(asked) = &asked {
            tracing::warn!("the engine: CAIPI_PC_JOB_LOOK={asked} says nothing: microseconds[/microseconds][xworkers], up to {MOST} of them");
        }
        vec![default_look(threads)]
    });
    tracing::info!("the engine: its workers look on before they sleep: {looks:?}");
    let _ = STATE.set(State::new(base, looks));
    for (call, ours, engines) in [(&ASKS, next as *const () as usize, &TAKE), (&SLEEPS, sleep as *const () as usize, &SLEEP), (&WAKES, wake as *const () as usize, &WAKE)] {
        engines.store(base + call.to, Release);
        // SAFETY: by contract; the bytes are compared, and ours take and give what the engine's do.
        unsafe { caipi_loader::call_site(base + call.at, &call.is, ours) }.map_err(|e| format!("the engine: its workers at +{:#x}: {e}", call.at))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_calls_go_where_it_says() {
        for call in [ASKS, SLEEPS, WAKES] {
            let away = i32::from_le_bytes(call.is[1..].try_into().unwrap());
            assert_eq!((call.is[0], (call.at + 5).wrapping_add_signed(away as isize)), (0xE8, call.to));
        }
    }

    #[test]
    fn how_long_and_how_many() {
        let look = |micros, crowded, at_once| Look { micros, crowded, at_once };
        assert_eq!(looks("30"), Some(vec![look(30, 30, ALL)]));
        assert_eq!(looks("50x4, 0,20/5x13,30/0"), Some(vec![look(50, 50, 4), look(0, 0, ALL), look(20, 5, 13), look(30, 0, ALL)]));
        for says in ["30", "50x4", "0", "20/5x13", "30/0"] {
            assert_eq!(looks(says).unwrap()[0].to_string(), says);
        }
        for not in ["", "x4", "30x", "a", "30,", "1001", "30/", "/8", "30/1001", "1,2,3,4,5,6,7,8,9"] {
            assert_eq!(looks(not), None, "{not}");
        }
    }

    /// Two pools as the engine has them, each the other's second.
    fn pools(counts: [u32; 2]) -> &'static [Pool; 2] {
        let queues = || -> &'static [Queue] { Vec::leak((0..7).map(|_| Queue { put: AtomicU32::new(0), taken: AtomicU32::new(0), _places: [const { AtomicU32::new(0) }; 0x1800] }).collect()) };
        let all: &'static mut [Pool; 2] = Box::leak(Box::new(counts.map(|count| Pool {
            _workers: 0,
            queues: queues().as_ptr(),
            _number: 0,
            count,
            last: 6,
            _left: AtomicU32::new(0),
            runs: AtomicU32::new(1),
            _4: 0,
            _helped_by: std::ptr::null(),
            second: std::ptr::null(),
            _8: 0,
        })));
        let first = &raw const all[0];
        all[0].second = &raw const all[1];
        all[1].second = first;
        all
    }

    /// As the engine's, but a job is the number of its queue and how many there were before it.
    unsafe extern "system" fn take(pool: *const Pool) -> usize {
        for (number, q) in unsafe { &*pool }.queues().iter().enumerate().rev() {
            let one = q.taken.fetch_update(AcqRel, Acquire, |taken| (taken != q.put.load(Acquire)).then(|| taken + 1));
            if let Ok(before) = one {
                return (number + 1) * 1000 + before as usize;
            }
        }
        0
    }

    fn look_for(state: &State, look: Look, pool: &Pool) -> (usize, [u64; 3]) {
        look_and_leave(state, look, pool).0
    }

    /// The same, and whether it ended sooner.
    fn look_and_leave(state: &State, look: Look, pool: &Pool) -> ((usize, [u64; 3]), u64) {
        let counted = [const { std::cell::Cell::new(0) }; WHATS];
        let job = unsafe { look_on(state, look, pool, take, |what, n| counted[what as usize].set(counted[what as usize].get() + n)) };
        ((job, [0, 1, 2].map(|n| counted[n].get())), counted[What::Left as usize].get())
    }

    /// (One test alone: the places and their number are the whole program's.)
    #[test]
    fn whoever_looks_goes_sooner_while_a_woken_one_has_not_come() {
        let (state, pools) = (State::new(0, vec![USUAL]), pools([8, 5]));
        let look = Look { micros: 4000, crowded: 500, at_once: ALL };
        let coming = || COMING.0.load(Relaxed);
        let looked = |look| {
            let ((job, counted), left) = look_and_leave(&state, look, &pools[0]);
            assert_eq!((job, counted[0], counted[1]), (0, 0, 1));
            (counted[2] / state.ticks, left)
        };
        assert_eq!(coming(), 0);
        let (long, left) = looked(look);
        assert!(long >= 4000 && left == 0, "nobody comes: {long} us");
        // Woken twice before it came, and another one: that is two.
        let (one, other) = (0x1000, 0x1004);
        comes(one, 7);
        comes(one, 9);
        comes(other, 0);
        assert_eq!(coming(), 2);
        let (short, left) = looked(look);
        assert!((500..4000).contains(&short) && left == 1, "one comes: {short} us");
        let (same, left) = looked(Look { crowded: 4000, ..look });
        assert!(same >= 4000 && left == 0, "it makes no difference to one that is not told to go: {same} us");
        // What there is, is found nevertheless.
        pools[0].queues()[2].put.fetch_add(1, Release);
        assert_eq!(look_for(&state, Look { crowded: 0, ..look }, &pools[0]).0, 3000);
        assert_eq!((came(one), came(one), came(other), coming()), (9, 0, 1, 0));
        assert!(looked(look).0 >= 4000, "they came");
    }

    #[test]
    fn what_comes_while_it_looks_is_found_in_either_pool() {
        let state = State::new(0, vec![USUAL]);
        let long = Look { micros: 2_000_000, crowded: 2_000_000, at_once: 1 };
        for from in [0, 1] {
            let pools = pools([8, 5]);
            let (job, counted) = std::thread::scope(|s| {
                let (state, at) = (&state, &raw const pools[0] as usize);
                let looks = s.spawn(move || look_for(state, long, unsafe { &*(at as *const Pool) }));
                while state.looking.0.load(Relaxed) == 0 {
                    std::thread::yield_now();
                }
                // One in the third queue and one in the fifth, which goes first.
                pools[from].queues()[4].put.fetch_add(1, Release);
                looks.join().unwrap()
            });
            assert_eq!((job, counted[What::Found as usize], counted[What::Nothing as usize]), (5000, 1, 0));
            assert!(counted[What::Looked as usize] < u64::from(long.micros) * state.ticks);
            assert_eq!(state.looking.0.load(Relaxed), 0);
        }
    }

    #[test]
    fn it_ends_when_its_time_is_over_or_the_engine_ends() {
        let (state, pools) = (State::new(0, vec![USUAL]), pools([8, 5]));
        let begun = Instant::now();
        let (job, counted) = look_for(&state, Look { micros: 3000, crowded: 3000, at_once: 1 }, &pools[1]);
        assert_eq!((job, counted[0], counted[1]), (0, 0, 1));
        assert!(begun.elapsed() >= Duration::from_micros(2900) && counted[2] >= 3000 * state.ticks);

        pools[1].runs.store(0, Relaxed);
        let begun = Instant::now();
        assert_eq!(look_for(&state, Look { micros: 60_000_000, crowded: 60_000_000, at_once: 1 }, &pools[1]).0, 0);
        assert!(begun.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn only_so_many_look_on_at_the_same_time() {
        let (state, pools) = (State::new(0, vec![USUAL]), pools([8, 5]));
        pools[0].queues()[2].put.store(1, Relaxed);
        state.looking.0.store(4, Relaxed);
        assert_eq!(look_for(&state, Look { micros: 100, crowded: 100, at_once: 4 }, &pools[0]), (0, [0; 3]));
        assert_eq!(look_for(&state, Look { micros: 0, crowded: 0, at_once: ALL }, &pools[0]), (0, [0; 3]));
        assert_eq!(state.looking.0.load(Relaxed), 4);
        assert_eq!(look_for(&state, Look { micros: 100, crowded: 100, at_once: 5 }, &pools[0]).0, 3000);
    }

    #[test]
    fn frames_are_told_apart_by_how_long_they_took() {
        let f = Frames::new();
        (0..980).for_each(|_| f.one(Duration::from_micros(16_640)));
        (0..15).for_each(|_| f.one(Duration::from_micros(25_000)));
        (0..5).for_each(|_| f.one(Duration::from_secs(1)));
        assert_eq!((f.count(), f.no_longer(500), f.no_longer(990), f.no_longer(999)), (1000, 16.6, 25.0, 204.7));
    }

    #[test]
    fn several_take_turns_once_the_world_is_there() {
        let thirty = Look { micros: 30, crowded: 30, at_once: ALL };
        let state = State::new(0, vec![thirty, Look { micros: 15, crowded: 4, at_once: ALL }]);
        assert_eq!((state.now.load(Relaxed), state.look(LOADING)), (LOADING, thirty));
        assert_eq!((state.turn_over(), state.now.load(Relaxed)), ("30".into(), LOADING));
        state.frame(Duration::from_millis(16));
        for (says, then) in [("30", 1), ("15/4", 0), ("30", 1)] {
            state.frame(Duration::from_millis(16));
            assert_eq!((state.turn_over(), state.now.load(Relaxed)), (says.into(), then));
        }
        let alone = State::new(0, vec![thirty]);
        alone.frame(Duration::from_millis(16));
        assert_eq!([0; 2].map(|_| (alone.turn_over(), alone.now.load(Relaxed))), [0; 2].map(|_| ("30".to_string(), 0)));
        assert_eq!(default_look(4), Look { micros: 0, crowded: 0, at_once: ALL });
        assert_eq!(default_look(8), Look { micros: 15, crowded: 15, at_once: 2 });
        assert_eq!(default_look(16), Look { micros: 15, crowded: 15, at_once: 3 });
    }
}
