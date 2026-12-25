//! `wake`: a job worker of the title says it is idle before it looks at both
//! of its queues, not between them.
//!
//! A worker that found nothing looks at the queue its pool helps with (the
//! linked one), marks itself idle, looks at its own queue and sleeps. Who
//! puts a job in a queue wakes as many idle workers as the jobs there need,
//! and counts those not marked as awake. So a job put in the linked queue
//! after the worker looked there and before it is marked wakes nobody, and
//! waits until the next job does or until `crate::hooks::job_futex`'s sleep
//! ends by itself (50 ms). Marked before it looks at either queue, the worker
//! finds the job or is woken for it: the mark is an `xchg`, and who puts a job
//! in a queue adds its weight with a locked instruction before it reads the
//! marks, so one of the two sees what the other did.
//!
//! A worker that then finds a job in the linked queue takes the title's own
//! way for one found in its own: it marks itself awake again.
//!
//! It is chosen once, at start: the bytes are the title's own, changed. The
//! sleep behind them (0x221c3b9) is `job_futex`'s, whose wake, like the
//! title's, reads and sets the marks alone; the join's wake
//! (`caipi_hle::joinwake`) calls that wake and no more.
//!
//! Adapted from GPL-3.0 code of another project.

use super::{Code, same};

/// From the look at the linked queue to the sleep, which `job_futex` changes.
const LOOKS: Code = Code(0x0221_c381, 0x0221_c3b9, "437744f1ad7d080eec46053c3c6ecc531d08d937ade16aa9a058f7c109dc5385");
const OLD: [u8; 28] = [
    0x48, 0x8b, 0x4f, 0x30, // mov rcx, [rdi + 0x30]: the linked queue
    0x48, 0x85, 0xc9, 0x74, 0x0e, // test rcx, rcx; je to the mark
    0xe8, 0x61, 0x16, 0xb8, 0x02, // call the queue's pop
    0x48, 0x85, 0xc0, 0x0f, 0x85, 0xd2, 0xfe, 0xff, 0xff, // test rax, rax; jne to run it
    0x31, 0xc0, 0x87, 0x46, 0x10, // xor eax, eax; xchg [rsi + 0x10], eax: idle
];
/// The same three steps, the last first. A job found goes to 0x221c3aa,
/// where the title takes one it found in the worker's own queue.
const NEW: [u8; 28] = [
    0x31, 0xc0, 0x87, 0x46, 0x10, //
    0x48, 0x8b, 0x4f, 0x30, //
    0x48, 0x85, 0xc9, 0x74, 0x0e, //
    0xe8, 0x5c, 0x16, 0xb8, 0x02, //
    0x48, 0x85, 0xc0, 0x0f, 0x85, 0x0d, 0x00, 0x00, 0x00,
];

/// # Safety
/// `base` is where the original image is mapped, and no title code runs.
pub(super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    // SAFETY: by contract; whole instructions, no branch enters them but at
    // the first (12/23).
    unsafe {
        same(base, &[LOOKS])?;
        caipi_loader::patch(base + LOOKS.0, &OLD, &NEW).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
    use std::time::{Duration, Instant};

    use super::super::retail::{self, Frame, Random};
    use super::*;
    use crate::title_tasks::over;

    /// The title's two pools of jobs: the simulation's, and the one whose
    /// workers help it.
    const POOLS: usize = 0x071b_fd00;
    const LOOP: usize = 0x0221_c254;
    const END: usize = 0x0221_c3d2;
    const SLEEP: usize = 0x0221_c3b9;
    const FOUND: usize = 0x0221_c26a;
    const POP: usize = 0x04d9_d9f0;
    const PUBLISH: usize = 0x04da_4110;
    const QUEUE: usize = 0x6008;

    #[repr(C, align(64))]
    struct Job {
        run: unsafe extern "win64" fn(*const Job) -> u8,
        waits_for: u16,
        children: u8,
        pool: u8,
        level: u8,
        weight: u8,
        _0e: u16,
        started: AtomicU32,
        may_end: AtomicU32,
    }

    unsafe extern "win64" fn run_job(job: *const Job) -> u8 {
        // SAFETY: a job of the tests, which never go away.
        let job = unsafe { &*job };
        job.started.store(1, SeqCst);
        while job.may_end.load(Acquire) == 0 {
            std::hint::spin_loop();
        }
        1
    }

    impl Job {
        /// So heavy that one asks for every worker of both pools.
        fn new(pool: u8) -> &'static Job {
            Box::leak(Box::new(Job {
                run: run_job,
                waits_for: 0,
                children: 0,
                pool,
                level: 0,
                weight: 255,
                _0e: 0,
                started: AtomicU32::new(0),
                may_end: AtomicU32::new(1),
            }))
        }
    }

    /// Pools of `workers` in the image's own place for them, each worker
    /// marked awake: `[pool 0, pool 1]`; pool 1 helps pool 0.
    fn pools(image: usize, workers: [u32; 2]) -> [usize; 2] {
        let pools = [0, 1].map(|i| image + POOLS + i * 0x40);
        let zeroed = |len: usize| (Vec::leak(vec![0u128; len / 16 + 8]).as_mut_ptr() as usize + 63) & !63;
        for (i, pool) in pools.into_iter().enumerate() {
            let slots = zeroed(workers[i] as usize * 0x40);
            let queue = zeroed(QUEUE);
            // SAFETY: memory made above, and the image's data, of this test's own.
            unsafe {
                for at in 0..workers[i] as usize {
                    ((slots + at * 0x40 + 8) as *mut usize).write(pool);
                    ((slots + at * 0x40 + 0x10) as *mut u32).write(1);
                }
                for at in 0..2048u32 {
                    ((queue + 8) as *mut u32).add(at as usize).write(at);
                }
                (pool as *mut [usize; 2]).write([slots, queue]);
                ((pool + 0x10) as *mut [u32; 6]).write([i as u32, workers[i], 0, 0, 1, 0]);
                ((pool + 0x28) as *mut [usize; 2]).write(if i == 0 { [pools[1], 0] } else { [0, pools[0]] });
            }
        }
        pools
    }

    fn mark(pool: usize, worker: usize) -> &'static AtomicU32 {
        // SAFETY: a pool of `pools`.
        unsafe { AtomicU32::from_ptr((*(pool as *const usize) + worker * 0x40 + 0x10) as *mut u32) }
    }

    /// The title's own function that queues jobs and wakes who is to run them.
    fn publish(image: usize, pool: usize, job: &'static Job) {
        type Publish = unsafe extern "win64" fn(usize, *const &'static Job, u32);
        // SAFETY: the title's function, on a pool of `pools`.
        unsafe { std::mem::transmute::<usize, Publish>(image + PUBLISH)(pool, &job, 1) }
    }

    /// The image with caipi's sleep and wake, and `wake`'s order if asked.
    fn image(ours: bool) -> usize {
        // SAFETY: before any other thread of the test runs.
        unsafe { std::env::set_var("CAIPI_JOB_FUTEX", "1") };
        let image = retail::map();
        crate::hooks::job_futex(image);
        if ours {
            // SAFETY: a copy of the image of this test's own.
            unsafe { install(image, 0) }.unwrap();
        }
        image
    }

    static ORIGINAL_POP: AtomicUsize = AtomicUsize::new(0);
    static STEP: AtomicUsize = AtomicUsize::new(0);
    /// The step the job is published at, and into which pool.
    static AT: AtomicUsize = AtomicUsize::new(0);
    static INTO: AtomicUsize = AtomicUsize::new(0);
    static IMAGE: AtomicUsize = AtomicUsize::new(0);

    fn step() {
        if STEP.fetch_add(1, Relaxed) == AT.load(Relaxed) {
            let into = INTO.load(Relaxed);
            publish(IMAGE.load(Relaxed), IMAGE.load(Relaxed) + POOLS + into * 0x40, Job::new(into as u8));
        }
    }

    unsafe extern "win64" fn pop(pool: usize) -> usize {
        type Pop = unsafe extern "win64" fn(usize) -> usize;
        step();
        // SAFETY: the title's function, with its own argument.
        let job = unsafe { crate::title_tasks::title::<Pop>(&ORIGINAL_POP)(pool) };
        step();
        job
    }

    /// A job published before, between or after the worker's three steps, in
    /// either queue: whether the worker found it or was woken. In the title's
    /// order one place loses it; in ours none does.
    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn no_place_between_the_steps_loses_a_job() {
        for ours in [false, true] {
            let image = image(ours);
            IMAGE.store(image, Relaxed);
            // SAFETY: as in `image`; the function's first whole instructions.
            unsafe { over(image, POP, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20], pop as *const () as usize, &ORIGINAL_POP) }.unwrap();
            for at in [LOOP, FOUND, SLEEP] {
                retail::stop(image + at);
            }
            let mut lost = Vec::new();
            for into in [0, 1] {
                for at in 0..5 {
                    let pools = pools(image, [1, 1]);
                    let worker = mark(pools[1], 0);
                    AT.store(at, Relaxed);
                    INTO.store(into, Relaxed);
                    STEP.store(0, Relaxed);
                    let mut frame = Frame::new();
                    frame.regs[3] = 0;
                    frame.regs[6] = worker.as_ptr() as u64 - 0x10;
                    frame.regs[7] = pools[1] as u64;
                    // SAFETY: the pools above.
                    unsafe { retail::run(image + LOOKS.0, &mut frame) };
                    let found = frame.regs[0] != 0 || frame.regs[3] != 0;
                    // After the last look: what the wake finds.
                    while STEP.load(Relaxed) <= at {
                        step();
                    }
                    assert!(worker.load(Relaxed) == 1 || !found, "it works while marked idle");
                    if !found && worker.load(Relaxed) == 0 {
                        lost.push((into, at));
                    }
                }
            }
            println!("ours {ours}: lost (queue, step) {lost:?}");
            // Step 1 is behind the first look, at the linked queue.
            assert_eq!(lost, if ours { vec![] } else { vec![(0, 1)] });
        }
    }

    /// The registers and the marks the stretch leaves are the title's, with
    /// nobody else about: a job in no queue, in either, in both.
    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn alone_the_worker_does_what_the_title_has_it_do() {
        let mut left = Vec::new();
        for ours in [false, true] {
            let image = image(ours);
            for at in [LOOP, FOUND, SLEEP] {
                retail::stop(image + at);
            }
            for queues in 0..4u32 {
                let pools = pools(image, [1, 1]);
                let jobs = [0, 1].map(|i| {
                    (queues >> i & 1 != 0).then(|| {
                        let job = Job::new(i as u8);
                        publish(image, pools[i], job);
                        job as *const Job as u64
                    })
                });
                let mut frame = Frame::new();
                frame.regs[3] = 0;
                frame.regs[6] = mark(pools[1], 0).as_ptr() as u64 - 0x10;
                frame.regs[7] = pools[1] as u64;
                let kept = frame;
                // SAFETY: the pools above.
                unsafe { retail::run(image + LOOKS.0, &mut frame) };
                for r in [5, 6, 7, 12, 13, 14, 15] {
                    assert_eq!(frame.regs[r], kept.regs[r]);
                }
                let job = frame.regs[0];
                assert_eq!(job, jobs[0].or(jobs[1]).unwrap_or(0), "the linked queue's first");
                left.push((job != 0, mark(pools[1], 0).load(Relaxed)));
            }
        }
        assert_eq!(left[..4], [(false, 0), (true, 1), (true, 1), (true, 1)]);
        assert_eq!(left[..4], left[4..]);
    }

    static JOINED: AtomicU64 = AtomicU64::new(0);
    static OPEN: AtomicU32 = AtomicU32::new(0);

    /// In place of the title's wait for a graph's event.
    unsafe extern "win64" fn graph_wait(_event: usize) {
        JOINED.fetch_add(1, Relaxed);
        while OPEN.load(Acquire) != 0 {
            std::hint::spin_loop();
        }
    }

    unsafe extern "win64" fn graph_reset(_graph: usize) {}

    /// The title's loop on three threads, with caipi's sleep and wake and the
    /// join's own wake, a job at a time put where it can be lost (the one
    /// worker of the second pool is all there is to run it): how many waited
    /// while that worker slept, and of how many.
    fn lost_in(ours: bool, joins: bool, time: Duration) -> (u32, u32) {
        let image = image(ours);
        if joins {
            // SAFETY: as in `image`; and the test's own copy of the image.
            unsafe {
                std::env::set_var("CAIPI_JOIN_WAKE", "1");
                caipi_hle::joinwake::install(crate::title_opt::TITLE_IMAGE_BLAKE3, image);
            }
            // The title's wait, which calls Windows through an import.
            let mut wait = vec![0x48, 0xb8];
            wait.extend((graph_wait as *const () as u64).to_le_bytes());
            wait.extend([0xff, 0xe0]);
            // SAFETY: the test's copy; nothing runs in it yet.
            unsafe { std::ptr::copy_nonoverlapping(wait.as_ptr(), (image + 0x0017_84d0) as *mut u8, wait.len()) };
        }
        let workers = [2u32, 1];
        let pools = pools(image, workers);
        retail::stop(image + END);
        // Where the title's main thread joins, by which `joinwake` knows it.
        retail::stop(image + 0x0067_b779);
        let mut table = [0usize; 9];
        table[8] = graph_reset as *const () as usize;
        let mut graph = vec![0u64; 0x600 / 8];
        graph[0] = table.as_ptr() as u64;
        graph[0xb0 / 8] = 1;
        let (mut lost, mut rounds) = (0, 0);
        std::thread::scope(|threads| {
            for (i, &pool) in pools.iter().enumerate() {
                for at in 0..workers[i] as usize {
                    threads.spawn(move || {
                        let mut frame = Frame::new();
                        frame.regs[3] = 0;
                        frame.regs[6] = mark(pool, at).as_ptr() as u64 - 0x10;
                        frame.regs[7] = pool as u64;
                        frame.regs[15] = (image + POOLS) as u64;
                        frame.put(0x28, frame.regs[6]);
                        // SAFETY: the pools above; it ends once they do not run.
                        unsafe { retail::run(image + LOOP, &mut frame) };
                    });
                }
            }
            // The queue the second pool helps with.
            // SAFETY: a field of the pools above.
            let helper = unsafe { AtomicUsize::from_ptr((pools[1] + 0x30) as *mut usize) };
            // The first pool's own workers do nothing else for the time.
            let busy = [Job::new(0), Job::new(0)];
            let mut random = Random(0x221c);
            let wait_for = |job: &Job| {
                let from = Instant::now();
                while job.started.load(Acquire) == 0 {
                    if from.elapsed() > Duration::from_millis(35) {
                        return mark(pools[1], 0).load(SeqCst) == 0;
                    }
                    std::hint::spin_loop();
                }
                false
            };
            for job in busy {
                job.may_end.store(0, Release);
            }
            // (Each to a worker of that pool: the helper is told not to look.)
            helper.store(0, Release);
            for job in busy {
                publish(image, pools[0], job);
                wait_for(job);
            }
            helper.store(pools[0], Release);
            // SAFETY: the title's own wake, for the helper to look again.
            unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn(usize, u32)>(image + 0x04da_4240)(pools[1], 1) };
            let from = Instant::now();
            let job = Job::new(0);
            while from.elapsed() < time {
                rounds += 1;
                job.started.store(0, Release);
                publish(image, pools[0], job);
                let stranded = wait_for(job);
                lost += u32::from(stranded);
                while job.started.load(Acquire) == 0 {
                    std::hint::spin_loop();
                }
                // Some time later, while the worker looks for its next job.
                for _ in 0..random.below(200) {
                    std::hint::spin_loop();
                }
                if joins && rounds % 4 == 0 {
                    OPEN.store(1, Release);
                    graph[0x48 / 8] = 1;
                    let mut frame = Frame::new();
                    frame.regs[1] = graph.as_mut_ptr() as u64;
                    let next = Job::new(0);
                    publish(image, pools[0], next);
                    threads.spawn(move || {
                        while next.started.load(Acquire) == 0 {
                            std::hint::spin_loop();
                        }
                        OPEN.store(0, Release);
                    });
                    // SAFETY: the graph above, which the wait's end lets go.
                    unsafe { retail::run(image + 0x0067_b774, &mut frame) };
                }
            }
            for job in busy {
                job.may_end.store(1, Release);
            }
            for (i, &pool) in pools.iter().enumerate() {
                // SAFETY: the pools above: their workers end.
                unsafe { AtomicU8::from_ptr((pool + 0x20) as *mut u8) }.store(0, SeqCst);
                for at in 0..workers[i] as usize {
                    mark(pool, at).store(1, SeqCst);
                }
            }
        });
        (lost, rounds)
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn no_job_waits_for_a_worker_that_sleeps() {
        let time = Duration::from_secs(4);
        let (lost, rounds) = lost_in(false, false, time);
        println!("the title's order: {lost} of {rounds} jobs waited with a worker asleep");
        let (lost, rounds) = lost_in(true, false, time);
        println!("ours: {lost} of {rounds}");
        assert_eq!(lost, 0);
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn no_job_waits_beside_the_joins_wake() {
        let (lost, rounds) = lost_in(true, true, Duration::from_secs(4));
        let joined = JOINED.load(Relaxed);
        println!("ours, with joins: {lost} of {rounds}, {joined} joins that waited");
        assert!(lost == 0 && joined > 100);
    }
}
