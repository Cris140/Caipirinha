//! Hooks the title's character animation network phase (`0xD3_AC60`) to run
//! the native two-dispatch fused compute implementation (`render::char_graph`)
//! whenever all jobs match the verified topology. Opt out with
//! `CAIPI_CHARGRAPH_FUSE=0`.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

use crate::render::char_graph::{self as fused, Bound, Found, JOBS, Job, Key, Model, Outcome, Range, Slot, count};

const CALLBACK: usize = 0xd3_ac60;
const JOB_BANKS: usize = 0x98f_c320;
const JOB_BANK_BYTES: usize = 0x1_a000;
const JOB_BYTES: usize = 0x68;
const JOB_COUNTS: usize = 0x993_0320;
const JOB_WRITER: usize = 0x993_032c;
const RUNNING_BANK: usize = 0x993_0330;
const RUNNING_COUNT: usize = 0x993_0334;
const RUNNING_ASYNC: usize = 0x993_0500;
const WEIGHT_SLOTS: usize = 0x98f_b700;
const WEIGHT_SLOT_BYTES: usize = 0x30;
const WEIGHT_SLOTS_MOST: u32 = 0x40;
const WEIGHTS_A_JOB: usize = 4;
const SPANS_MOST: usize = 2 * JOBS;
const VIEW_TRANSITIONS: usize = 0x3ef_c9f0;
const CONTEXT: usize = 0x12a8;
const PROGRAM_MOST: usize = 1 << 16;
const HALVES: u32 = 0x7_0007;

static BASE: AtomicUsize = AtomicUsize::new(0);

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = on(std::env::var("CAIPI_CHARGRAPH_FUSE").ok().as_deref());
        tracing::info!(on, "character graph: fused two-dispatch path (CAIPI_CHARGRAPH_FUSE)");
        on
    })
}

fn on(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .is_none_or(|value| !["0", "off", "false", "no"].iter().any(|off| value.eq_ignore_ascii_case(off)))
}

unsafe fn read<T: Copy>(at: usize) -> T {
    unsafe { (at as *const T).read_unaligned() }
}

unsafe fn write<T>(at: usize, value: T) {
    unsafe { (at as *mut T).write_unaligned(value) }
}

pub(crate) fn set_base(base: usize) {
    BASE.store(base, Relaxed);
}

/// Replaces the phase callback on `record` when it targets the title's
/// character animation graph phase (`0xD3_AC60`).
pub(crate) fn claim_record(record: usize) {
    let base = BASE.load(Relaxed);
    if record == 0 || base == 0 || !enabled() {
        return;
    }
    unsafe { claim_record_at(record, base + CALLBACK) }
}

unsafe fn claim_record_at(record: usize, callback: usize) {
    if record != 0 && unsafe { read::<usize>(record + 8) } == callback {
        unsafe { write(record + 8, phase as extern "system" fn(usize) as usize) };
    }
}

macro_rules! title {
    ($base:expr, $rva:literal, ($($kind:ty),*) $(-> $result:ty)?, $($argument:expr),*) => {
        std::mem::transmute::<usize, unsafe extern "system" fn($($kind),*) $(-> $result)?>($base + $rva)($($argument),*)
    };
}

extern "system" fn phase(this: usize) {
    let base = BASE.load(Relaxed);
    let tls = super::thread_block();
    if tls == 0 {
        return unsafe { title!(base, 0xd3_ac60, (usize), this) };
    }
    unsafe {
        title!(base, 0x36_9a80, (usize, u32, u8), this, 0x24, 1);
        let context: usize = read(tls + CONTEXT);
        title!(base, 0x500_3ee0, (usize), this + 0x780);
        title!(base, 0x36_9a50, (usize, u32), read(tls + CONTEXT), 0x15);
        if read::<u8>(base + 0x852_84b4) == 0 {
            title!(base, 0x52d_22e0, (usize, u32), context, 0xf);
            let view = read::<i32>(base + 0xa21_0d14) as isize as usize;
            let scale: f32 = read((base + 0x918_8cd0 + 0x228).wrapping_add(view.wrapping_mul(0x1_1e50)));
            title!(base, 0x28f_9850, (f32), scale);
            title!(base, 0x4fa_7ab0, (usize), context);
            write(base + 0x852_84b4, 1u8);
        }
        let texture = title!(base, 0x50c_c950, () -> usize,);
        if read::<u16>(texture + 0x12).wrapping_sub(1) < read::<u16>(base + 0xa94_3ab8) {
            let view: usize = read(texture + 0x28);
            let mut range = [0u16; 4];
            range[..3].copy_from_slice(&read::<[u16; 3]>(view + 0x12));
            let list: usize = read(tls + CONTEXT);
            write(list + 0x1_21a4, 1u8);
            title!(base, 0x4db_ce00, (usize, usize, usize, *const u16, u16), list, 0, texture, range.as_ptr(), 0x103);
        }
        title!(base, 0x10_25a0, (),);
        title!(base, 0x3c_9760, (u32), 0);
        title!(base, 0x249_d0f0, (u8, usize, u32), 1, context, 0x6555_5136);
        let asynchronous = title!(base, 0x1f9_1a10, () -> u8,);
        graph(base, tls, asynchronous);
        title!(base, 0x249_d1a0, (usize, u32), context, 0x6555_5136);
        let view = read::<i32>(base + 0xa21_0d14) as isize as usize;
        title!(base, 0x500_3f30, (usize, u8), (base + 0xa94_bbb0).wrapping_add(view.wrapping_mul(0x730)), 1);
        title!(base, 0x545_bfa0, (),);
        title!(base, 0x337_c5d0, (),);
        title!(base, 0x52d_22e0, (usize, u32), context, 1);
        title!(base, 0x35d_6320, (u32), 0);
        title!(base, 0x4fa_7ab0, (usize), context);
        title!(base, 0x121_7ca0, (),);
        title!(base, 0x1d2_6950, (),);
        title!(base, 0x25e_4f60, (),);
        title!(base, 0x39e_a440, (),);
        title!(base, 0x338_2da0, (),);
        title!(base, 0xcf_d9e0, (),);
        title!(base, 0x117_07d0, (),);
        title!(base, 0x11_f840, (),);
        title!(base, 0xb5_c790, (),);
        title!(base, 0x32a_f080, (),);
        title!(base, 0x500_4160, (),);
    }
}

unsafe fn graph(base: usize, tls: usize, asynchronous: u8) {
    if unsafe { !fuse(base, tls, asynchronous) } {
        unsafe { title!(base, 0x4e7_f410, (u8), asynchronous) };
    }
}

unsafe fn fuse(base: usize, tls: usize, asynchronous: u8) -> bool {
    unsafe {
        let checked = fused::keep_live(|index| read(weight_slot(base, index) + 0x10));
        let bank = read::<u32>(base + JOB_WRITER) ^ 1;
        if bank > 1 {
            return false;
        }
        let jobs: u32 = read(base + JOB_COUNTS + bank as usize * 4);
        if jobs == 0 {
            return false;
        }
        let context: usize = read(tls + CONTEXT);
        let refused = if asynchronous != 0 {
            Some(Outcome::AsyncList)
        } else if !matches!(read::<u8>(context + 0x1_2295), 1 | 2) {
            Some(Outcome::OtherContext)
        } else {
            (!checked).then_some(Outcome::ModelLockContended)
        };
        if let Some(outcome) = refused {
            count(outcome, jobs);
            return false;
        }
        let first = base + JOB_BANKS + bank as usize * JOB_BANK_BYTES;
        let taken = take(base, first, jobs as usize, |shape, key| known(shape, key));
        if taken.count == 0 {
            return false;
        }
        let outcome = record(base, context, [bank, jobs], taken.jobs, &taken.places[..taken.count]);
        count(outcome, taken.count as u32);
        outcome == Outcome::Fused && taken.count == jobs as usize
    }
}

struct Taken<M> {
    jobs: [Option<Bind<M>>; JOBS],
    places: [usize; JOBS],
    count: usize,
}

struct Bind<M> {
    model: M,
    input: Range,
    output: Range,
}

unsafe fn take<M>(base: usize, first: usize, jobs: usize, mut find: impl FnMut(&Shape, Key) -> Result<M, Outcome>) -> Taken<M> {
    let mut taken = Taken { jobs: [const { None }; JOBS], places: [0; JOBS], count: 0 };
    let mut earlier = Earlier::new();
    for place in (0..jobs).map(|at| first + at * JOB_BYTES) {
        if let Some(outcome) = unsafe { passed_over(place) } {
            count(outcome, 1);
            continue;
        }
        let spans = unsafe { Spans::of(base, place) };
        let clear = spans.as_ref().is_some_and(|spans| earlier.apart_from(spans));
        let full = taken.count == JOBS;
        let find_when_clear = |shape: &Shape, key| match (full, clear) {
            (true, _) => Err(Outcome::TooManyJobs),
            (_, false) => Err(Outcome::OverlappingOrAliasedJobs),
            _ => find(shape, key),
        };
        let job = unsafe { resolve(base, place, find_when_clear) };
        match job {
            Ok(job) => {
                taken.jobs[taken.count] = Some(job);
                taken.places[taken.count] = place;
                taken.count += 1;
            }
            Err(outcome) => count(outcome, 1),
        }
        earlier.add(spans);
    }
    taken
}

unsafe fn passed_over(job: usize) -> Option<Outcome> {
    unsafe {
        if read::<usize>(job) == 0 {
            Some(Outcome::NoModel)
        } else if read::<u8>(job + 0x64) != 0 {
            Some(Outcome::JobAlreadyStarted)
        } else if read::<usize>(job + 0x10) == 0 || read::<usize>(job + 0x28) == 0 {
            Some(Outcome::MissingJobViews)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Spans {
    input: Range,
    weights: [Range; WEIGHTS_A_JOB],
    output: Range,
}

impl Spans {
    unsafe fn of(base: usize, job: usize) -> Option<Self> {
        unsafe {
            let model: usize = read(job);
            let used = |view: usize, declared: usize| {
                let mut range = place(view)?;
                let bytes = u64::from(read::<[u32; 2]>(model + declared).into_iter().max()?);
                range.bytes = if bytes == 0 { range.bytes } else { range.bytes.min(bytes) };
                Some(range)
            };
            let mut spans = Self { input: used(job + 0x10, 0x40)?, output: used(job + 0x28, 0x48)?, ..Self::default() };
            let ids: usize = read(model + 0x98);
            let count = read::<u32>(model + 0x60) as usize;
            for (at, weights) in spans.weights.get_mut(..count)?.iter_mut().enumerate() {
                *weights = weights_of(base, (ids != 0).then(|| read(ids + at * 4))?).ok()?.1;
            }
            Some(spans)
        }
    }

    fn apart(&self, other: &Self) -> bool {
        let touches = |output: &Range, job: &Self| {
            job.weights.iter().chain([&job.input, &job.output]).any(|range| range.overlaps(output))
        };
        !touches(&self.output, other) && !touches(&other.output, self)
    }
}

struct Earlier {
    jobs: [Spans; SPANS_MOST],
    count: usize,
    unclear: bool,
}

impl Earlier {
    fn new() -> Self {
        Self { jobs: [Spans::default(); SPANS_MOST], count: 0, unclear: false }
    }

    fn apart_from(&self, spans: &Spans) -> bool {
        !self.unclear && self.jobs[..self.count].iter().all(|earlier| earlier.apart(spans))
    }

    fn add(&mut self, spans: Option<Spans>) {
        match (spans, self.jobs.get_mut(self.count)) {
            (Some(spans), Some(to)) => {
                *to = spans;
                self.count += 1;
            }
            _ => self.unclear = true,
        }
    }
}

unsafe fn record(
    base: usize,
    context: usize,
    [bank, count]: [u32; 2],
    jobs: [Option<Bind<Arc<Bound>>>; JOBS],
    places: &[usize],
) -> Outcome {
    unsafe {
        let list = open(base, context);
        if !fused::takes(list) {
            return Outcome::NoDirectList;
        }
        write(base + RUNNING_ASYNC, 0u8);
        write(base + RUNNING_BANK, bank);
        write(base + RUNNING_COUNT, count);
        let commands = title!(base, 0x4e6_b090, (usize) -> usize, context);
        let banks = base + JOB_BANKS;
        title!(base, 0x8c_f630, (usize, *const usize, usize), context, &raw const banks, base + VIEW_TRANSITIONS);
        let started = places.iter().all(|&job| {
            let (mut scratch, mut small) = (0u32, 0u32);
            title!(base, 0x4e8_9820, (usize, usize, *mut u32, *mut u32) -> u8, commands, job, &raw mut scratch, &raw mut small) != 0
        });
        if !started {
            places.iter().for_each(|job| write(job + 0x64, 0u8));
            return Outcome::TitleRefusedJob;
        }
        let jobs = jobs.map(|job| job.map(|Bind { model, input, output }| Job { model, input, output }));
        if let Err(outcome) = fused::record(open(base, context), jobs) {
            places.iter().for_each(|job| write(job + 0x64, 0u8));
            return outcome;
        }
        title!(base, 0x5_75f0, (usize), context);
        Outcome::Fused
    }
}

unsafe fn open(base: usize, context: usize) -> usize {
    unsafe {
        title!(base, 0x4e3_4020, (usize), context + 0x1_2780);
        if read::<usize>(context + 0x1_27c8) == 0 {
            title!(base, 0x18_8430, (usize), context + 0x1_2780);
        }
        read(context + 0x1_27c8)
    }
}

unsafe fn place(view: usize) -> Option<Range> {
    unsafe {
        let object: usize = read(view);
        if object == 0 {
            return None;
        }
        let buffer: usize = read(object + 8);
        if buffer == 0 {
            return None;
        }
        let offset = u64::from(read::<u32>(view + 0x10) & 0x3fff_ffff);
        let bytes = u64::from(read::<u32>(buffer + 8)) * u64::from(read::<u16>(buffer + 0xc));
        let address: u64 = read(buffer + 0x18);
        let left = bytes.checked_sub(offset).filter(|left| *left != 0 && address != 0)?;
        Some(Range { address: address + offset, bytes: left })
    }
}

fn weight_slot(base: usize, index: u32) -> usize {
    base + WEIGHT_SLOTS + index as usize * WEIGHT_SLOT_BYTES
}

unsafe fn weights_of(base: usize, index: u32) -> Result<(Slot, Range), Outcome> {
    if index >= WEIGHT_SLOTS_MOST {
        return Err(Outcome::WeightIdOutOfRange);
    }
    let slot = weight_slot(base, index);
    let (asset, range) = unsafe { (read(slot + 0x10), place(slot + 0x18)) };
    match range {
        Some(range) if asset != 0 => Ok((Slot { index, asset }, range)),
        _ => Err(Outcome::MissingJobViews),
    }
}

unsafe fn resolve<M>(base: usize, job: usize, find: impl FnOnce(&Shape, Key) -> Result<M, Outcome>) -> Result<Bind<M>, Outcome> {
    unsafe {
        let input = place(job + 0x10).ok_or(Outcome::MissingJobViews)?;
        let output = place(job + 0x28).ok_or(Outcome::MissingJobViews)?;
        let shape = Shape::of(read(job)).ok_or(Outcome::OtherModelShape)?;
        let (features, table) = weights_of(base, shape.weights[0])?;
        let (matrices, weights) = weights_of(base, shape.weights[1])?;
        let key = Key { identity: read(shape.program + 0x48), slots: [features, matrices], weights, table };
        Ok(Bind { model: find(&shape, key)?, input, output })
    }
}

unsafe fn known(shape: &Shape, key: Key) -> Result<Arc<Bound>, Outcome> {
    match fused::find(&key) {
        Found::Ready(model) => Ok(model),
        Found::Left(outcome) => Err(outcome),
        Found::Unknown => unsafe {
            let model = shape.model(key).ok_or(Outcome::OtherModelShape)?;
            Err(fused::bind(model))
        },
    }
}

struct Shape {
    features: usize,
    program: usize,
    weights: [u32; 2],
    scratch_bytes: u32,
    input_bytes: u32,
    output_bytes: u32,
}

impl Shape {
    unsafe fn of(model: usize) -> Option<Self> {
        unsafe {
            let nodes = model + 0x10;
            let last: usize = read(nodes + 0x20);
            if last == 0 || read::<usize>(last + 0x20) != 0 {
                return None;
            }
            let [features, program]: [usize; 2] = [read(nodes), read(last)];
            let halves = read::<u32>(model + 0x50) == HALVES;
            if features == 0 || program == 0 || !halves || read::<u32>(model + 0x60) != 2 {
                return None;
            }
            let (scratch, weights): (usize, usize) = (read(model + 0x80), read(model + 0x98));
            if scratch == 0 || weights == 0 || read::<[u32; 2]>(scratch) != [u32::MAX; 2] {
                return None;
            }
            Some(Self {
                features,
                program,
                weights: read(weights),
                scratch_bytes: read(model + 0x54),
                input_bytes: read(model + 0x40),
                output_bytes: read(model + 0x48),
            })
        }
    }

    unsafe fn model(&self, key: Key) -> Option<Model> {
        unsafe {
            Some(Model {
                key,
                features: bytes_of(self.features)?,
                program: bytes_of(self.program)?,
                scratch_halves: self.scratch_bytes as usize / 2,
                inputs: self.input_bytes / 2,
                outputs: self.output_bytes / 2,
            })
        }
    }
}

unsafe fn bytes_of(blob: usize) -> Option<Vec<u8>> {
    unsafe {
        let bytes = read::<u32>(blob + 0x10) as usize;
        let from: usize = read(blob + 0x18);
        (from != 0 && bytes <= PROGRAM_MOST).then(|| std::slice::from_raw_parts(from as *const u8, bytes).to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_switched_off_values_turn_it_off() {
        assert!([None, Some("1"), Some("on"), Some("")].into_iter().all(on));
        assert!(![Some("0"), Some("0 "), Some("OFF"), Some("false"), Some("no")].into_iter().any(on));
    }

    #[test]
    fn only_the_graph_callback_is_taken_over() {
        let mut record = [7usize, 0x1000, 9, 10];
        let place = record.as_mut_ptr() as usize;
        unsafe { claim_record_at(place, 0x2000) };
        assert_eq!(record, [7, 0x1000, 9, 10]);
        unsafe { claim_record_at(place, 0x1000) };
        assert_eq!(record, [7, phase as extern "system" fn(usize) as usize, 9, 10]);
        unsafe { claim_record_at(0, 0x1000) };
    }
}
