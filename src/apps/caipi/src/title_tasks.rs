//! Jobs of the title's own done by code of ours: the same results in less
//! processor time (`CAIPI_TITLE_TASKS=1`, off unless set).
//!
//! The title spends 7.5 of the host's processors on its own jobs in the city
//! (12/22), spread over thousands of functions. GPL-3.0 code of another
//! project does some of them again for the very executable we run; those here
//! are adapted from it, each compared with the title's own code on the same
//! inputs (the tests of each file, against the original image).
//!
//! - `dependencies`: the counts of what each job still waits for ([`deps`]).
//! - `objects`: the objects of a view picked and packed eight at a time, and
//!   what was found about them put back ([`objects`]).
//! - `spheres`: the spheres of a grid that hold a point ([`small`]).
//! - `buckets`: a table of lists emptied ([`small`]).
//! - `sort`: the draws of a list in their order ([`sort`]).
//! - `emit`: the visible objects of a list marked, and those that stream put
//!   in the queues ([`emit`]).
//! - `records`: the objects of a block written into the list of what is
//!   visible ([`records`]).
//! - `lights`: the light set of an object that is prepared ([`lights`]).
//! - `grids`: what a view or a sphere sees of a grid of cells ([`visible`]).
//! - `occluders`: the triangles that hide things, made ready ([`visible`]).
//! - `views`: the objects of a block tested against one view ([`visible`]).
//! - `boxes`: whether a box is behind the occluders ([`visible`]).
//! - `mixer`: three functions of the sound mixer ([`mixer`]).
//! - `marks`: a hint in the loop that marks visible objects
//!   (`crate::title_prefetch`), for while `emit` is off.
//! - `wake`: a worker is marked idle before it looks at its queues, so that
//!   no job waits beside one that sleeps ([`wake`]).
//! - `locks`: the slots of the entities' locks kept by each worker
//!   ([`locks`]).
//! - `waiters`: the lists in which one stage's jobs wait for another's
//!   ([`waiters`]).
//! - `curves`: a route's curves, two places at a time ([`curves`]).
//! - `transforms`: where a bone is in the world, kept while nothing moved it
//!   ([`transforms`]).
//! - `slots`: the values an animated object puts into its entity's list
//!   ([`slots`]).
//! - `pose`: a skeleton's bones in one pass where the title takes two
//!   ([`pose`]).
//! - `ahead`: what 46 loops more read next, hinted ([`ahead`]).
//! - `lots`: the items of a job of updates, hinted all together ([`lots`]).
//! - `keep`: hints of the title's own that reach L2 ([`keep`]).
//!
//! The switch, the names that leave items out, the counters and the compare
//! mode are `caipi_gpu::title_tasks`'s.
//!
//! [`fast_simulation`] is adapted from it too, but changes what the title
//! does: it has an option of its own, and nothing here switches it.
//!
//! Everything is placed once, before the title runs, and tests one byte or
//! [`Item::on`] at each call, so all of it turns off and on while the title
//! runs: `CAIPI_CPU_PACK=alternate` with `CAIPI_CPU_PACK_TURN=title_tasks`
//! compares both ways in one run. Only `keep`, a change of some bytes, and
//! `wake` stay on in both. A function whose code is not the one ours was
//! written for, by its hash, is left alone, and the log says so.

use std::sync::atomic::{AtomicUsize, Ordering};

use caipi_gpu::pack::{self, Part};
use caipi_gpu::title_tasks::{self as switch, Item};

use crate::title_opt::TITLE_IMAGE_BLAKE3;

mod ahead;
mod curves;
mod deps;
mod emit;
pub mod fast_simulation;
mod keep;
mod lights;
mod locks;
mod lots;
mod mixer;
mod net;
mod objects;
mod pose;
mod records;
mod slots;
mod small;
mod sort;
mod transforms;
mod visible;
mod waiters;
mod wake;

/// A stretch of the title's code, from its first byte to the one after its
/// last, and the blake3 of it.
struct Code(usize, usize, &'static str);

/// Whether the image holds each of `code`, but for the loads of thread
/// variables the loader made shorter (`caipi_loader::with_the_titles_loads`).
///
/// # Safety
/// `base` is where the title's image is mapped, and the stretches lie in its
/// code.
unsafe fn same(base: usize, code: &[Code]) -> Result<(), String> {
    for &Code(from, to, expected) in code {
        // SAFETY: mapped code, by contract.
        let mut found = unsafe { std::slice::from_raw_parts((base + from) as *const u8, to - from) }.to_vec();
        caipi_loader::with_the_titles_loads(&mut found);
        if blake3::hash(&found).to_hex().as_str() != expected {
            return Err(format!("other code at {from:#x}"));
        }
    }
    Ok(())
}

/// Puts `hook` in place of the title's function at `rva`, whose first whole
/// instructions are `entry`; `original` runs it as it was.
///
/// # Safety
/// As `caipi_loader::detour`'s.
unsafe fn over(base: usize, rva: usize, entry: &[u8], hook: usize, original: &AtomicUsize) -> Result<(), String> {
    // SAFETY: by contract.
    unsafe { caipi_loader::detour(base + rva, entry, &[], hook, original) }.map_err(|e| e.to_string())
}

/// The function [`over`] left callable at `original`.
///
/// # Safety
/// `F` is the function's type, and [`over`] placed it.
#[inline(always)]
unsafe fn title<F: Copy>(original: &AtomicUsize) -> F {
    const { assert!(size_of::<F>() == size_of::<usize>()) };
    // SAFETY: by contract; the hook runs only once the original is stored.
    unsafe { std::mem::transmute_copy(&original.load(Ordering::Acquire)) }
}

/// What stands for the instructions `old` at `at`, inside a function: with
/// the byte at `flag` 1 the code `ours`, else `old` itself and the title's
/// code behind it. Changes no register and nothing above RSP before either;
/// the flags are lost.
fn either(flag: usize, at: usize, old: &[u8], ours: &[u8]) -> Vec<u8> {
    // push rax; mov rax, flag; cmp byte [rax], 0; pop rax; je
    let mut code = vec![0x50, 0x48, 0xb8];
    code.extend((flag as u64).to_le_bytes());
    code.extend([0x80, 0x38, 0x00, 0x58, 0x0f, 0x84]);
    code.extend((ours.len() as u32).to_le_bytes());
    code.extend(ours);
    code.extend(old);
    code.extend(jump(at + old.len()));
    code
}

/// `jmp [rip + 0]` and the address.
fn jump(to: usize) -> [u8; 14] {
    let mut code = [0; 14];
    code[..2].copy_from_slice(&[0xff, 0x25]);
    code[6..].copy_from_slice(&(to as u64).to_le_bytes());
    code
}

/// Code that runs `function` as if the title had called it right before
/// `back`, with the argument registers as `arguments` sets them. RAX is what
/// it returns.
fn call_then(arguments: &[u8], function: usize, back: usize) -> Vec<u8> {
    // mov rax, back; push rax; mov rax, function; jmp rax
    let mut code = arguments.to_vec();
    code.extend([0x48, 0xb8]);
    code.extend((back as u64).to_le_bytes());
    code.extend([0x50, 0x48, 0xb8]);
    code.extend((function as u64).to_le_bytes());
    code.extend([0xff, 0xe0]);
    code
}

/// Places the jobs the run asks for. Call after every other hook is placed
/// and before any title thread runs; the hint of `marks` is placed with the
/// others of its kind (`crate::title_prefetch`).
/// What must be asked of Windows before the DLLs and the threads of a run
/// take their own: called first in `main`.
pub fn reserve() {
    if switch::asked("locks") {
        locks::reserve();
    }
}

pub fn install(blake3_hex: &str, base: usize) {
    if !pack::asked(Part::TitleTasks) {
        return;
    }
    if blake3_hex != TITLE_IMAGE_BLAKE3 {
        tracing::warn!("the title's jobs: unknown title hash, none is ours (CAIPI_TITLE_TASKS)");
        return;
    }
    if !(is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") && is_x86_feature_detected!("popcnt")) {
        tracing::warn!("the title's jobs: no AVX2 here, none is ours (CAIPI_TITLE_TASKS)");
        return;
    }
    let mut ours = Vec::new();
    let mut refused = Vec::new();
    // SAFETY: the original image, by its hash; no title thread runs yet.
    let placed: &[(&str, unsafe fn(usize, usize) -> Result<(), String>)] = &[
        ("dependencies", deps::install),
        ("objects", objects::install),
        ("spheres", small::install_spheres),
        ("buckets", small::install_buckets),
        ("sort", sort::install),
        ("emit", emit::install),
        ("records", records::install),
        ("lights", lights::install),
        ("grids", visible::install_grids),
        ("occluders", visible::install_occluders),
        ("views", visible::install_views),
        ("boxes", visible::install_boxes),
        ("mixer", mixer::install),
        ("wake", wake::install),
        ("locks", locks::install),
        ("waiters", waiters::install),
        ("curves", curves::install),
        ("transforms", transforms::install),
        ("slots", slots::install),
        ("pose", pose::install),
        // Behind all the others, which compare whole functions: these three
        // change a few bytes in many.
        ("ahead", ahead::install),
        ("lots", lots::install),
        ("keep", keep::install),
    ];
    for &(name, place) in placed {
        if !switch::asked(name) {
            continue;
        }
        // SAFETY: as above.
        match unsafe { place(base, switch::flag()) } {
            Ok(()) => ours.push(name),
            Err(e) => refused.push(format!("{name} ({e})")),
        }
    }
    tracing::info!(
        ours = ours.join(","),
        refused = refused.join("; "),
        "jobs of the title done by code of ours (CAIPI_TITLE_TASKS)"
    );
}

#[cfg(test)]
pub(crate) mod retail;
#[cfg(test)]
mod world;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stub_goes_by_the_flag() {
        let flag = Box::new(std::sync::atomic::AtomicU8::new(0));
        let page = retail::Page::new(0x1000);
        // mov eax, 1 (what stands there), then add eax, 10; ret.
        let (site, rest) = (page.at(0x100), page.at(0x105));
        let old = [0xb8, 1, 0, 0, 0];
        page.write(0x105, &[0x83, 0xc0, 10, 0xc3]);
        // Ours: mov eax, 2, and past the title's addition.
        page.write(0x200, &[0xc3]);
        let mut ours = vec![0xb8, 2, 0, 0, 0];
        ours.extend(jump(page.at(0x200)));
        page.write(0x300, &either(flag.as_ptr() as usize, site, &old, &ours));
        assert_eq!(rest, site + old.len());
        // SAFETY: the code written above, which takes and changes nothing.
        let run: extern "win64" fn() -> u32 = unsafe { std::mem::transmute(page.at(0x300)) };
        assert_eq!(run(), 11);
        flag.store(1, Ordering::Relaxed);
        assert_eq!(run(), 2);
    }
}
