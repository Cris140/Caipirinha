//! The recorder's part of [`super::super::rays`]: structures are built, brought up to date, made smaller, and bound.
use super::super::rays::{self, ALLOW_COMPACTION, ALLOW_UPDATE, Built, Geometry, Inputs, NOWHERE, PACKED_HEAD, Program as Step, SMALL_HEAD, TOP};
use super::super::records;
use super::*;
use crate::system::pieces;

/// Threads of a group of our programs, and what one thread of the unpacking of triangles does.
const THREADS: u32 = 64;
const TRIANGLES_A_THREAD: u32 = 2;

const ROW_BYTES: u64 = 32;
const MAX_ROWS: usize = (PIECE / ROW_BYTES) as usize;

/// A structure the engine wants built.
struct Job {
    of: Inputs,
    to: u64,
    /// It is there already and its corners moved.
    again: bool,
    /// The engine's buffer that takes the size it can be made smaller to (0: none).
    size_to: usize,
    of_file: bool,
}

/// One of our programs, with what it reads and writes.
struct Run {
    step: Step,
    words: Vec<u32>,
    from: [u64; 2],
    to: u64,
    /// The second thing it writes, if it does.
    beside: u64,
    groups: u32,
    /// Common input and output resource bases, only for table-addressable geometry decodes.
    binding: Option<[u64; 2]>,
}

/// A row is selected by `SV_DispatchThreadID.y`. Per-row counts guard excess X threads.
/// Stop at the very first incompatible run; never reorder or look outside this batch.
fn decode_span(runs: &[Run]) -> (usize, u32) {
    let first = &runs[0];
    let mut width = first.groups;
    let mut rows = 1;
    if first.binding.is_some() && matches!(first.step, Step::Triangles | Step::Corners) {
        for next in runs.iter().take(MAX_ROWS).skip(1) {
            if next.step != first.step || next.binding != first.binding {
                break;
            }
            rows += 1;
            width = width.max(next.groups);
        }
    }
    (rows, width)
}

/// Builds that can run beside each other, and what has to run before them.
#[derive(Default)]
struct Batch {
    unpacking: Vec<Run>,
    /// What reads the same as the builds.
    beside: Vec<Run>,
    builds: Vec<Build>,
    decode: Option<rays::DecodeBatch>,
}

impl Batch {
    fn decode(&mut self, r: &Renderer, mut run: Run, source: u64, output: u64, bytes: u64, again: bool) {
        if (r.rays.batched.is_some() || r.rays.decode_diag.is_some())
            && let Some((_, offset)) = r.space.place(r.space.title_address(source))
        {
            // Preserve the original 16-byte-aligned root and its relative bounds.
            // ByteAddressBuffer offsets are 32-bit even on a 64-bit GPU.
            let start = offset & !15;
            if start + u64::from(run.words[2]) <= 1 << 32 && run.to - output + bytes <= 1 << 32 {
                run.binding = Some([run.from[0] - start, output]);
            }
        }
        if r.rays.decode_diag.is_some() {
            self.decode.get_or_insert_default().record(run.step, run.binding, run.words[0], run.groups, bytes, again);
        }
        self.unpacking.push(run);
    }
}

struct Build {
    to: u64,
    of: Inputs,
    again: bool,
    /// Instances, where they are on the card.
    instances: u64,
    geometries: Vec<D3D12_RAYTRACING_GEOMETRY_DESC>,
    notes: u64,
    /// Where on the bench its smaller size goes, and the engine's buffer for that.
    size: Option<(u64, usize)>,
}

/// An address on the card as our programs take one: on 16 bytes, and what is left of it.
fn split(va: u64) -> (u64, u32) {
    (va & !15, (va & 15) as u32)
}

impl Recorder {
    /// The engine builds structures: for each its record (its sizes, the buffer for its smaller size, what it is made of), where it goes, and
    /// whether it is there already (empty: none of them).
    ///
    /// # Safety
    /// As [`Recorder::begin`]; records of the engine's.
    pub(crate) unsafe fn build(&mut self, records: &[usize], to: &[u64], again: &[u8]) {
        let job = |(i, (&record, &to)): (usize, (&usize, &u64))| {
            let again = again.get(i).is_some_and(|&a| a != 0);
            // SAFETY: the caller's.
            let (of, size_to) = unsafe { (get::<Inputs>(record + 0x28), get::<usize>(record + 0x20)) };
            let small = !again && of.kind != TOP && of.flags & ALLOW_COMPACTION != 0;
            Job { of, to, again, size_to: if small { size_to } else { 0 }, of_file: false }
        };
        let jobs: Vec<Job> = records.iter().zip(to).enumerate().map(job).collect();
        // SAFETY: the caller's.
        unsafe { self.structures(&jobs) };
    }

    /// The engine unpacks structures of the game's files: they are built out of the geometry that came with them.
    ///
    /// # Safety
    /// As [`Self::build`].
    pub(crate) unsafe fn unpack(&mut self, to: &[u64], records: &[usize]) {
        let known = records.iter().zip(to).filter(|(record, to)| **record != 0 && **to != 0);
        // SAFETY: the caller's.
        let jobs: Vec<Job> =
            known.map(|(&record, &to)| Job { of: unsafe { get(record + 0x28) }, to, again: false, size_to: 0, of_file: true }).collect();
        // SAFETY: the caller's.
        unsafe { self.structures(&jobs) };
    }

    /// The engine makes structures smaller: from where, to where.
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(crate) unsafe fn make_small(&mut self, from: &[u64], to: &[u64]) {
        // SAFETY: the caller's, all the way down.
        unsafe {
            if from.is_empty() || !self.shared().rays.on() || !self.begin() {
                return;
            }
            self.flush_batch();
            self.barriers();
            let r = self.shared();
            let list = self.list();
            self.mark(clock::STRUCTURES, || "structures for rays".into());
            self.tracker.memory();
            self.tracker.emit(&list);
            for (&from, &to) in from.iter().zip(to) {
                let (Some((_, Some(source))), Some((room, _))) = (r.rays.at(from), r.rays.at(to)) else {
                    r.why("a structure to be made smaller that was never built, or has no memory of ours");
                    continue;
                };
                if source.flags & ALLOW_COMPACTION == 0 || source.small {
                    r.why("a structure to be made smaller that was not built for it");
                    self.structures(&[Job { of: Inputs::of_nothing(), to, again: false, size_to: 0, of_file: false }]);
                    continue;
                }
                debug_assert!(room != 0);
                list.with::<u8>(&[], move |l, _| l.CopyRaytracingAccelerationStructure(to, from, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT));
                r.rays.made_small(from, to);
                r.rays.counts.made_small.fetch_add(1, Relaxed);
            }
            rays::barrier(&list, self.compute_queue);
            self.tracker.memory();
            self.worked = true;
        }
    }

    /// The structure an entry of a table names, together with its pool offset (`beside`). One that was never built is one with nothing in it.
    /// Uses a per-recorder generation-stamped cache so hot RT draws/dispatches in `lighting` avoid global Mutex contention.
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(super) unsafe fn structure_and_beside(&mut self, n: usize, i: usize, entry: u32) -> (u64, Option<u64>) {
        let r = self.shared();
        // SAFETY: the caller's.
        let Some(at) = (unsafe { self.structure_named(n, i, entry) }) else {
            return (r.rays.nothing, None);
        };
        let epoch = r.rays.generation();
        if self.rays_gen != epoch {
            self.rays_cache.clear();
            self.rays_gen = epoch;
        }
        if let Some(&cached) = self.rays_cache.get(&at) {
            return match cached {
                Some(beside) => (at, beside),
                None => (r.rays.nothing, None),
            };
        }
        let looked = r.rays.lookup(at);
        self.rays_cache.insert(at, looked);
        match looked {
            Some(beside) => (at, beside),
            None => {
                if r.rays.on() {
                    r.why_of("a structure for rays that was not built", || format!("{at:#x}"));
                }
                (r.rays.nothing, None)
            }
        }
    }

    /// The address in the record there, whether something is built at it or not.
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(super) unsafe fn structure_named(&mut self, n: usize, i: usize, entry: u32) -> Option<u64> {
        // SAFETY: the caller's; a record of ours has eight words.
        let at = unsafe {
            let record = self.cell(n, i, entry).record;
            if record == 0 { None } else { records::structure_of(&get::<records::Words>(record as usize)) }
        };
        at.filter(|&at| at != 0)
    }

    unsafe fn structures(&mut self, jobs: &[Job]) {
        // SAFETY: the caller's, all the way down.
        unsafe {
            if jobs.is_empty() || !self.shared().rays.on() || !self.begin() {
                return;
            }
            self.flush_batch();
            self.barriers();
            let r = self.shared();
            // Check out once per build call, never per geometry. A checked-out
            // bench is invisible to the frame sweep, even during a batch flush.
            if r.rays.adaptive {
                let slot = self.parked.get_or_insert_with(|| r.rays.bench_slot());
                self.bench = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            }
            let mut batch = Batch::default();
            for job in jobs {
                if let Err(why) = self.prepare(&mut batch, job) {
                    if r.rays.at(job.to).is_none() {
                        r.why_of(&why, || {
                            format!(
                                "{}: {} of {}{}",
                                r.rays.whereabouts(job.to),
                                if job.of.kind == TOP { "instances" } else { "geometries" },
                                job.of.count,
                                if job.again { ", again" } else { "" }
                            )
                        });
                    } else {
                        r.why(&why);
                    }
                    // Rays may come to it nevertheless: then there is nothing in it.
                    if let Some((room, None)) = r.rays.at(job.to)
                        && room >= r.rays.least
                        && job.of.count != 0
                    {
                        let _ = self.prepare(&mut batch, &Job { of: Inputs::of_nothing(), to: job.to, again: false, size_to: 0, of_file: false });
                    }
                }
            }
            self.finish(&mut batch);
            if let Some(slot) = &self.parked {
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = self.bench.take();
            }
            if listing::rays() {
                for job in jobs.iter().filter(|j| j.of.kind == TOP) {
                    let mut instances = vec![0u8; 64 * job.of.count as usize];
                    if r.space.read(r.space.title_address(job.of.at), instances.as_mut_ptr(), instances.len() as u64) {
                        listing::lay(format!("-top-{:x}.bin", job.to), instances);
                    }
                }
            }
            if listing::on() {
                let pipe = if self.compute_queue { Pipe::Async } else { Pipe::Compute };
                let what: Vec<String> = jobs.iter().map(|j| format!("{:#x}{} of {}", j.to, if j.again { " again" } else { "" }, j.of.count)).collect();
                self.write_down(pipe, &format!("structures {}", what.join(", ")), None, None, None);
            }
        }
    }

    /// Keeps all that rays can hit for files beside the frame's list, if it is wanted ([`listing::rays`]).
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(crate) unsafe fn keep_rays(&mut self) {
        // SAFETY: the caller's; buffers that live as long as the renderer.
        unsafe {
            if !listing::rays() || !self.begin() {
                return;
            }
            self.flush_batch();
            self.barriers();
            let (list, r) = (self.list(), self.shared());
            self.tracker.memory();
            self.tracker.emit(&list);
            for (end, buffer, bytes) in r.rays.all() {
                list.drained(|l| listing::keep(l, &r.device, end.into(), buffer, 0, bytes));
            }
            listing::lay("-structures.txt".into(), r.rays.text().into_bytes());
            listing::lay("-past.txt".into(), r.rays.past().into_bytes());
            self.tracker.memory();
            self.worked = true;
        }
    }

    /// The card's address of bytes of the engine's (0: they are nowhere).
    fn on_card(&self, address: u64, len: u64) -> u64 {
        let space = &self.shared().space;
        let address = space.title_address(address);
        if address != 0
            && (!space.backed(address, len) || space.any_copied(address, len))
            && !space.any_shown(address, len)
            && pieces::around(address as usize).is_none()
        {
            // Streamed memory whose buffer is gone: copy it instead of opening the page in place for good.
            match space.copy_for_now(address, len) {
                Ok(true) => {}
                Ok(false) => self.reach("a ray structure's input", address, len),
                Err(why) => {
                    self.shared().why_of("a ray structure's input is gone", || why.clone());
                    return 0;
                }
            }
        } else {
            self.reach("a ray structure's input", address, len);
        }
        space.va(address)
    }

    /// Room on the bench, which was seen to have it.
    fn bench(&mut self, bytes: u64) -> u64 {
        let b = self.bench.as_mut().expect("a bench");
        let at = b.used;
        b.used = (at + bytes).next_multiple_of(256);
        debug_assert!(b.used <= b.bytes);
        b.va + at
    }

    /// Adds a job to those that can run beside each other. What is in the way of it runs first.
    unsafe fn prepare(&mut self, batch: &mut Batch, job: &Job) -> Result<(), String> {
        let r = self.shared();
        let all = &r.rays;
        let (room, before) = all.at(job.to).ok_or("a structure without memory of ours")?;
        let top = job.of.kind == TOP;
        // SAFETY: the caller's: geometry the engine has described.
        let geometries = unsafe { job.of.geometries() };
        let sum = job.of.sum(&geometries);
        let frame = all.now_frame();
        let mut again = job.again && before.is_some_and(|b| b.sum == sum && b.flags & ALLOW_UPDATE != 0);
        if !top {
            if again {
                if frame >= 60 {
                    let every = rays::update_every();
                    if every > 1 && (frame.wrapping_add(job.to >> 8)) % every != 0 {
                        all.counts.skipped_refits.fetch_add(1, Relaxed);
                        return Ok(());
                    }
                }
                all.note_blas_refit();
            } else {
                all.invalidate_tlas_for(job.to);
            }
        }
        let mut tlas_descs: Option<Vec<[u32; 16]>> = None;
        if top && !again && frame >= 60 && job.of.count != 0 && job.of.count <= 131_072 {
            let every = rays::tlas_every();
            let want_cull = rays::instance_cull() > 0.0 && all.camera_eye().is_some();
            if every > 1 || want_cull {
                let mut descs = vec![[0u32; 16]; job.of.count as usize];
                let addr = r.space.title_address(job.of.at);
                // SAFETY: `descs` holds `count * 64` plain bytes; `space.read` bounds-checks the title memory.
                if unsafe { r.space.read(addr, descs.as_mut_ptr().cast(), 64 * u64::from(job.of.count)) } {
                    if every > 1 {
                        if before.is_some_and(|b| b.sum == sum && b.flags & ALLOW_UPDATE != 0 && b.count == job.of.count) {
                            match all.plan_tlas(job.to, job.of.wanted(), job.of.count, &descs, frame, every) {
                                rays::TlasPlan::Skip => {
                                    all.counts.tlas_skipped.fetch_add(1, Relaxed);
                                    return Ok(());
                                }
                                rays::TlasPlan::Update => again = true,
                                rays::TlasPlan::Build => {}
                            }
                        } else {
                            let _ = all.plan_tlas(job.to, job.of.wanted(), job.of.count, &descs, frame, every);
                        }
                    }
                    tlas_descs = Some(descs);
                } else {
                    all.invalidate_tlas_for(job.to);
                }
            }
        } else if top {
            all.invalidate_tlas_for(job.to);
        }
        // (Asked now: what the engine was told once may have been for fewer instances.)
        let sizes = all.sizes(&job.of, &geometries);
        if !again && sizes[0] > room {
            return Err("a structure that takes more than its memory".into());
        }
        let notes = sizes[if again { 2 } else { 1 }].max(256).next_multiple_of(256);

        // Where everything is, before anything is written down of it.
        let instances = if top { self.on_card(job.of.at, 64 * u64::from(job.of.count)) } else { 0 };
        if top && job.of.count != 0 && instances == 0 {
            return Err("a structure whose instances are nowhere".into());
        }
        let mut places = Vec::with_capacity(geometries.len());
        for g in &geometries {
            let [numbers, corners] = g.bytes();
            let numbers_at = if g.counts().0 != 0 { self.on_card(g.numbers_at(), numbers) } else { 0 };
            // (What says how to read small corners lies in front of them.)
            let head = if g.small() { SMALL_HEAD } else { 0 };
            let corners_at = match if corners != 0 { self.on_card(g.corners_at() - head, head + corners) } else { 0 } {
                0 => 0,
                at => at + head,
            };
            if numbers != 0 && g.counts().0 != 0 && numbers_at == 0 || corners != 0 && corners_at == 0 {
                return Err("a structure whose triangles are nowhere".into());
            }
            places.push([numbers_at, corners_at]);
        }

        if top && crash::on() {
            // SAFETY: the caller's.
            unsafe { self.look_at(job) };
        }
        let descriptions = if top { 64 * u64::from(job.of.count) } else { 0 };
        let is = Built { flags: job.of.wanted(), sum, small: again && before.is_some_and(|b| b.small), count: job.of.count };
        let (indices, reuse) = all.indices_for(job.to, is, again, &geometries);
        let needs = notes
            + 512
            + descriptions
            + geometries
                .iter()
                .map(|g| {
                    let [numbers, corners] = g.unpacked();
                    (if indices.is_some() { 0 } else { numbers }) + corners
                })
                .sum::<u64>();
        // SAFETY: the caller's.
        unsafe { self.make_room(batch, needs, job.to) }?;
        let mut build = Build { to: job.to, of: job.of, again, instances, geometries: Vec::with_capacity(geometries.len()), notes: 0, size: None };
        let triangles: u32 = geometries.iter().map(Geometry::triangles).sum();
        let kept = if top { 4 * u64::from(job.of.count) } else { 4 * (geometries.len() as u64 + 2) + 36 * u64::from(triangles) };
        let (place, reused) = all.built_reused(job.to, is, kept, top, indices.clone());
        let bench_va = self.bench.as_ref().expect("a bench").va;
        let index_base = indices.as_ref().map_or(bench_va, |s| s.base());
        let mut retained = indices.as_ref().map(|s| s.va);
        if let Some(slices) = indices {
            self.open.as_mut().expect("a list is open").held.push(slices);
        }
        let skip_pos = !top && again && reused && frame >= 60 && rays::skip_refit_pos();
        if skip_pos && place != NOWHERE {
            all.counts.skipped_positions.fetch_add(1, Relaxed);
        }

        let mut first = 0;
        for (i, (g, &[mut numbers_at, mut corners_at])) in geometries.iter().zip(&places).enumerate() {
            let [numbers, corners] = g.unpacked();
            if numbers != 0 {
                let to = match &mut retained {
                    Some(next) => {
                        let va = *next;
                        *next += numbers;
                        va
                    }
                    None => self.bench(numbers),
                };
                if reuse {
                    if all.decode_diag.is_some() {
                        batch.decode.get_or_insert_default().skipped();
                    }
                } else {
                    let (from, at) = split(numbers_at);
                    let end = self.end_of(g.numbers_at(), at);
                    let words = vec![g.triangles(), at, end, g.counts().1, u32::from(g.turned())];
                    let run = Run {
                        step: Step::Triangles,
                        words,
                        from: [from; 2],
                        to,
                        beside: 0,
                        groups: g.triangles().div_ceil(THREADS * TRIANGLES_A_THREAD),
                        binding: None,
                    };
                    batch.decode(r, run, g.numbers_at(), index_base, numbers, again);
                }
                numbers_at = to;
            } else if g.turned() {
                r.why("a geometry whose triangles are turned and not packed");
            }
            if corners != 0 {
                let to = self.bench(corners);
                let (from, at) = split(corners_at - SMALL_HEAD);
                let end = self.end_of(g.corners_at() - SMALL_HEAD, at);
                let words = vec![g.counts().1, at, end, g.stride() as u32, 0];
                let run = Run {
                    step: Step::Corners,
                    words,
                    from: [from; 2],
                    to,
                    beside: 0,
                    groups: g.counts().1.div_ceil(THREADS),
                    binding: None,
                };
                batch.decode(r, run, g.corners_at() - SMALL_HEAD, bench_va, corners, again);
                corners_at = to;
            }
            // (Rows of four floats, in the record itself.)
            let rows = match g.transform() {
                0 => [1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                // SAFETY: the caller's.
                at => unsafe { get(at as usize) },
            };
            let moved = if g.transform() == 0 {
                0
            } else {
                let (at, to) = self.room(48, 16);
                // SAFETY: room for them.
                unsafe { to.cast::<[f32; 12]>().write_unaligned(rows) };
                r.views.tables.va + at
            };
            build.geometries.push(g.for_card([moved, numbers_at, corners_at]));
            if place != NOWHERE && !skip_pos {
                let ((from, at), (others, numbers_from)) = (split(corners_at), split(numbers_at));
                let here = if g.counts().1 == 0 { 0 } else { g.triangles() };
                let mut words: Vec<u32> = rows.iter().map(|f| f.to_bits()).collect();
                words.extend([here, first, i as u32, geometries.len() as u32]);
                words.extend([g.corners_format(), if g.small() { 12 } else { g.stride() as u32 }, at, g.counts().1]);
                words.extend([g.number_bytes(), numbers_from, place, triangles]);
                let of_nothing = r.nothing.va;
                let from = [if from == 0 { of_nothing } else { from }, if others == 0 { of_nothing } else { others }];
                batch.beside.push(Run { step: Step::Positions, words, from, to: all.pool(), beside: 0, groups: here.saturating_mul(3).div_ceil(THREADS).max(1), binding: None });
            }
            first += g.triangles();
        }
        if top && job.of.count != 0 {
            let (table, [low, high, entries]) = all.places();
            let (from, at) = split(instances);
            let cull_ratio = if frame >= 60 { rays::instance_cull() } else { 0.0 };
            let (eye, ratio, most, pool_len) = if cull_ratio > 0.0 && place != NOWHERE {
                if again {
                    // Preserve exact active/inactive instance set from the Build frame so PERFORM_UPDATE stays 100% D3D12-legal.
                    ([0.0f32; 3], -1.0f32, 0u32, 0u32)
                } else if let (Some(cam), Some(descs)) = (all.camera_eye(), tlas_descs.as_deref()) {
                    all.counts.tlas_culled.fetch_add(1, Relaxed);
                    (rays::eye_in_space(cam, descs), cull_ratio, rays::instance_cull_tris(), all.pool_end())
                } else {
                    ([0.0f32; 3], 0.0f32, 0u32, 0u32)
                }
            } else {
                ([0.0f32; 3], 0.0f32, 0u32, 0u32)
            };
            let words = vec![
                job.of.count,
                at,
                place,
                low,
                high,
                entries,
                eye[0].to_bits(),
                eye[1].to_bits(),
                eye[2].to_bits(),
                ratio.to_bits(),
                most,
                pool_len,
            ];
            let beside = self.bench(descriptions);
            build.instances = beside;
            batch.unpacking.push(Run { step: Step::Instances, words, from: [from, table], to: all.pool(), beside, groups: job.of.count.div_ceil(THREADS), binding: None });
        }
        build.notes = self.bench(notes);
        if job.size_to != 0 {
            build.size = Some((self.bench(8), job.size_to));
        }
        batch.builds.push(build);

        let c = &all.counts;
        if top {
            c.of_instances.fetch_add(1, Relaxed);
            c.tlas_updated.fetch_add(u64::from(again), Relaxed);
            c.instances.fetch_add(job.of.count.into(), Relaxed);
        } else {
            if again { &c.updated } else { &c.built }.fetch_add(1, Relaxed);
            c.anew.fetch_add(u64::from(job.again && !again), Relaxed);
            c.of_files.fetch_add(u64::from(job.of_file), Relaxed);
            c.triangles.fetch_add(triangles.into(), Relaxed);
        }
        Ok(())
    }

    /// What the instances of a structure name that the builder must not see ([`crash`]): read from the card's memory, slowly.
    unsafe fn look_at(&self, job: &Job) {
        let r = self.shared();
        for i in 0..job.of.count {
            let mut d = [0u32; 16];
            // SAFETY: our own words; memory that was seen to be there.
            if !unsafe { r.space.read(r.space.title_address(job.of.at + 64 * u64::from(i)), d.as_mut_ptr().cast(), 64) } {
                r.why("instances that cannot be read");
                return;
            }
            let at = u64::from(d[14]) | u64::from(d[15]) << 32;
            let bad = match r.rays.at(at) {
                Some((_, Some(built))) if built.flags & !0x3f == 0 => None,
                Some((_, Some(_))) => Some("an instance of a structure with odd flags"),
                Some((_, None)) => Some("an instance of a structure nobody built"),
                None if at == 0 => Some("an instance of no structure"),
                None if r.rays.holds(at) => Some("an instance of a structure that was given back or never taken"),
                None => Some("an instance of a structure that is not ours"),
            };
            if let Some(why) = bad {
                r.why_of(why, || format!("{i} of {} for {:#x}: {d:x?}", job.of.count, job.to));
            }
            if d[..12].iter().any(|f| f & 0x7f80_0000 == 0x7f80_0000) {
                r.why_of("an instance that lies nowhere", || format!("{i} of {} for {:#x}: {d:x?}", job.of.count, job.to));
            }
        }
    }

    /// How far a program of ours may read from an address of the engine's on, counted from the 16 bytes it lies in (`at` behind them).
    fn end_of(&self, address: u64, at: u32) -> u32 {
        let space = &self.shared().space;
        (space.room(space.title_address(address)) + u64::from(at)).min(0xffff_fff0) as u32 & !3
    }

    /// Sees to it that the bench has room for a build. (`to`: what is built there twice is built one after the other.)
    unsafe fn make_room(&mut self, batch: &mut Batch, bytes: u64, to: u64) -> Result<(), String> {
        let full = self.bench.as_ref().is_none_or(|b| b.used + bytes > b.bytes);
        if full || batch.builds.iter().any(|b| b.to == to) {
            // SAFETY: the caller's.
            unsafe { self.finish(batch) };
        }
        if self.bench.as_ref().is_none_or(|b| bytes > b.bytes) {
            let r = self.shared();
            let bench = rays::Bench::new(&r.device, bytes, r.rays.now_frame())?;
            if let Some(old) = self.bench.replace(bench)
                && !r.rays.adaptive
            {
                r.rays.no_longer((*old.buffer).clone());
            }
        }
        Ok(())
    }

    /// Uses the same fence-protected upload pieces as transforms and argument tables.
    fn decode_table(&mut self, runs: &[Run], [input, output]: [u64; 2]) -> u64 {
        let (offset, data) = self.room(ROW_BYTES * runs.len() as u64, 16);
        for (i, run) in runs.iter().enumerate() {
            let mut row = [0u32; 8];
            row[..5].copy_from_slice(&run.words);
            row[5] = (run.from[0] - input) as u32;
            row[6] = (run.to - output) as u32;
            // SAFETY: one aligned row per job, bounded by MAX_ROWS.
            unsafe { data.cast::<[u32; 8]>().add(i).write(row) };
        }
        self.r.views.tables.va + offset
    }

    /// Records everything of a batch.
    unsafe fn finish(&mut self, batch: &mut Batch) {
        let mut batch = std::mem::take(batch);
        if let Some(b) = &mut self.bench {
            if self.r.rays.adaptive && b.used != 0 {
                b.used_at(self.r.rays.now_frame());
                self.open.as_mut().expect("a list is open").held.push(b.buffer.clone());
            }
            b.used = 0;
        }
        if batch.builds.is_empty() {
            return;
        }
        let r = self.shared();
        let list = self.list();
        self.mark(clock::STRUCTURES, || "structures for rays".into());
        self.tracker.memory();
        self.tracker.emit(&list);
        // SAFETY: the caller's list; buffers that live as long as it runs; programs of ours, whose root signature has these parameters.
        unsafe {
            if !batch.unpacking.is_empty() || !batch.beside.is_empty() {
                list.SetComputeRootSignature(r.rays.signature());
                self.state = 0;
                self.sets[1].anew(0);
            }
            let mut run = |mut runs: &[Run]| {
                let mut last = None;
                while let Some(step) = runs.first() {
                    let (rows, width) = if r.rays.batched.is_some() { decode_span(runs) } else { (1, step.groups) };
                    let table = rows > 1;
                    if last != Some((step.step, table)) {
                        last = Some((step.step, table));
                        let pso = if table { &r.rays.batched.as_ref().unwrap()[step.step as usize] } else { r.rays.program(step.step) };
                        list.SetPipelineState(pso);
                    }
                    if table {
                        let binding = step.binding.unwrap();
                        let jobs = self.decode_table(&runs[..rows], binding);
                        list.SetComputeRootShaderResourceView(1, binding[0]);
                        list.SetComputeRootShaderResourceView(2, jobs);
                        list.SetComputeRootUnorderedAccessView(3, binding[1]);
                    } else {
                        list.SetComputeRoot32BitConstants(0, &step.words);
                        list.SetComputeRootShaderResourceView(1, step.from[0]);
                        list.SetComputeRootShaderResourceView(2, step.from[1]);
                        list.SetComputeRootUnorderedAccessView(3, step.to);
                        list.SetComputeRootUnorderedAccessView(4, if step.beside != 0 { step.beside } else { step.to });
                    }
                    list.Dispatch(width, rows as u32, 1);
                    if matches!(step.step, Step::Triangles | Step::Corners)
                        && let Some(d) = &mut batch.decode
                    {
                        d.dispatched();
                    }
                    runs = &runs[rows..];
                }
            };
            if !batch.unpacking.is_empty() {
                run(&batch.unpacking);
                rays::barrier_unpack(&list);
                r.rays.counts.unpacked.fetch_add(batch.unpacking.iter().filter(|r| r.step != Step::Instances).count() as u64, Relaxed);
            }
            run(&batch.beside);
            for b in &batch.builds {
                self.crumb(|| format!("build {:#x} kind {} of {} flags {:#x}{}", b.to, b.of.kind, b.of.count, b.of.wanted(), if b.again { " again" } else { "" }));
                let to = b.to;
                let kind = b.of.kind;
                let flags = if b.again { r.rays.again(b.of.wanted()) } else { b.of.wanted() };
                let count = if kind == TOP { b.of.count } else { b.geometries.len() as u32 };
                let instances = b.instances;
                let source = if b.again { b.to } else { 0 };
                let notes = b.notes;
                let size_at = b.size.map(|(at, _)| at);
                list.with(&b.geometries, move |l, geoms| {
                    let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                        DestAccelerationStructureData: to,
                        Inputs: rays::inputs(kind, flags, count, instances, geoms),
                        SourceAccelerationStructureData: source,
                        ScratchAccelerationStructureData: notes,
                    };
                    let size = size_at.map(|at| D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                        DestBuffer: at,
                        InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
                    });
                    l.BuildRaytracingAccelerationStructure(&desc, size.as_ref().map(std::slice::from_ref));
                });
            }
            rays::barrier(&list, self.compute_queue);
            // The engine's processor reads the sizes some frames from now. Until then they say nothing.
            for (at, object) in batch.builds.iter().filter_map(|b| b.size) {
                let address = r.space.title_address(self.arguments_in(object, 0));
                self.reach("a ray structure's size", address, 8);
                if let Some(p) = r.space.pointer(address) {
                    p.cast::<u64>().write_unaligned(0);
                }
                let (Some((buffer, to)), Some(bench)) = (r.space.place(address), &self.bench) else {
                    r.why("a structure's smaller size has nowhere to go");
                    continue;
                };
                list.CopyBufferRegion(buffer, to, bench.buffer.as_ref(), at - bench.va, 8);
            }
        }
        self.tracker.memory();
        self.worked = true;
        if let (Some(diag), Some(decode)) = (&r.rays.decode_diag, batch.decode) {
            diag.add(decode);
        }
    }
}

#[cfg(test)]
mod decode_tests {
    use super::*;

    #[test]
    fn batched_spans_respect_kernel_both_resources_and_upload_piece() {
        let job = |step, groups, binding| Run { step, groups, binding, words: vec![], from: [0; 2], to: 0, beside: 0 };
        let same = Some([1, 2]);
        let runs = [
            job(Step::Triangles, 1, same),
            job(Step::Triangles, 4, same),
            job(Step::Triangles, 2, same),
            job(Step::Corners, 3, same),
            job(Step::Corners, 2, same),
            job(Step::Corners, 4, Some([2, 2])),
            job(Step::Corners, 5, Some([2, 3])),
            job(Step::Corners, 1, None),
            job(Step::Corners, 1, None),
        ];
        assert_eq!(decode_span(&runs), (3, 4));
        assert_eq!(decode_span(&runs[3..]), (2, 3));
        for n in 5..runs.len() {
            assert_eq!(decode_span(&runs[n..]).0, 1);
        }
        let many: Vec<_> = (0..MAX_ROWS + 1).map(|_| job(Step::Corners, 8, same)).collect();
        assert_eq!(decode_span(&many), (MAX_ROWS, 8));
    }
}

/// (The least a packed buffer is, for a source that says nothing.)
const _: () = assert!(PACKED_HEAD == 12 && NOWHERE == u32::MAX);
