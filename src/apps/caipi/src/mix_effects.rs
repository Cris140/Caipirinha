//! A dead effect is not put back into the title's sound mixer.
//!
//! The mixer has groups of sounds ("submixes"), each with 36 places for
//! effects. What changes them is queued, and done by the thread that mixes.
//! To give a group a chain of effects of its own (a vehicle's engine), the
//! title writes down the effects the group has, as bare pointers, and queues:
//! take all of them out, put the chain in. Later: take all out *and destroy
//! them*, put those written down back.
//!
//! The two go through two queues, one of which is held back for three mixes
//! (16 ms). When they are asked for within less than that, the second may be
//! done first: the effect that was there all along is destroyed, and then put
//! back. The mixer calls a method of it at its next pass, in memory that may
//! be something else by then. Seen once in the benchmark (24/12/2026, reading
//! 0x40 at title+0x4e5984b), after seven minutes.
//!
//! The places are written by two functions alone, which run one after the
//! other: [`TAKE`] and [`PUT`]. So it is known here which effects are alive,
//! and of which group; one that is not is left out, and its place stays
//! empty, which the mixer has all the time. (That the two were done in the
//! wrong order stays so: an engine may sound like another for a while.)
//!
//! `CAIPI_AUDIO_EFFECT_GUARD=0` leaves the title as it is.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Acquire, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex, PoisonError};

use caipi_loader::detour;

use crate::title_opt::TITLE_IMAGE_BLAKE3;

/// `(group, place, destroy)`: takes the effect out of a place.
const TAKE: (usize, &[u8]) = (0x0007_acd0, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28]);
/// `(group, place, effect, settings, start)`: puts one there; `start` is 0 for
/// one that was there before.
const PUT: (usize, &[u8]) = (0x0007_baa0, &[0x41, 0x56, 0x56, 0x57, 0x53]);
/// Where a group has its places, and how many.
const PLACES: usize = 0x508;
const COUNT: i32 = 36;

type Take = unsafe extern "win64" fn(usize, i32, u8);
type Put = unsafe extern "win64" fn(usize, i32, usize, usize, u8);

static REAL_TAKE: AtomicUsize = AtomicUsize::new(0);
static REAL_PUT: AtomicUsize = AtomicUsize::new(0);

/// The effects that were started and not destroyed, each with its group.
static ALIVE: LazyLock<Mutex<HashMap<usize, usize>>> = LazyLock::new(Mutex::default);
/// How many dead ones were not put back.
static LEFT_OUT: AtomicU32 = AtomicU32::new(0);

fn alive<T>(f: impl FnOnce(&mut HashMap<usize, usize>) -> T) -> T {
    f(&mut ALIVE.lock().unwrap_or_else(PoisonError::into_inner))
}

unsafe extern "win64" fn take(group: usize, place: i32, destroy: u8) {
    if destroy != 0 && (0..COUNT).contains(&place) {
        // SAFETY: a group of the title's, which has so many places.
        let effect = unsafe { ((group + PLACES) as *const usize).add(place as usize).read() };
        alive(|alive| alive.remove(&effect));
    }
    // SAFETY: the title's own call, of its function at `TAKE`.
    unsafe { std::mem::transmute::<usize, Take>(REAL_TAKE.load(Acquire))(group, place, destroy) }
}

unsafe extern "win64" fn put(group: usize, place: i32, effect: usize, settings: usize, start: u8) {
    if effect != 0 && place < COUNT {
        let lives = alive(|alive| {
            if start != 0 {
                alive.insert(effect, group);
            }
            alive.get(&effect) == Some(&group)
        });
        if !lives {
            let times = LEFT_OUT.fetch_add(1, Relaxed) + 1;
            tracing::warn!(place, times, "the title's mixer: a destroyed effect was to be put back, and was not (CAIPI_AUDIO_EFFECT_GUARD)");
            return;
        }
    }
    // SAFETY: the title's own call, of its function at `PUT`.
    unsafe { std::mem::transmute::<usize, Put>(REAL_PUT.load(Acquire))(group, place, effect, settings, start) }
}

/// # Safety
/// The original image is at `base`, and none of it runs yet.
unsafe fn place(base: usize) -> Result<(), String> {
    for (at, first) in [TAKE, PUT] {
        // SAFETY: by contract; both are compared before either is changed.
        if unsafe { std::slice::from_raw_parts((base + at) as *const u8, first.len()) } != first {
            return Err(format!("other code at {at:#x}"));
        }
    }
    // (Were there no room for the second, all would seem alive that was: so
    // the one that leaves effects out goes last.)
    // SAFETY: by contract; ours have the signatures of the title's.
    unsafe {
        detour(base + TAKE.0, TAKE.1, &[], take as *const () as usize, &REAL_TAKE).map_err(|e| e.to_string())?;
        detour(base + PUT.0, PUT.1, &[], put as *const () as usize, &REAL_PUT).map_err(|e| e.to_string())
    }
}

/// Call before any title thread runs.
pub fn install(blake3_hex: &str, base: usize) {
    if std::env::var("CAIPI_AUDIO_EFFECT_GUARD").is_ok_and(|v| v.trim() == "0") {
        tracing::info!("the title's mixer: destroyed effects are put back as the title does (CAIPI_AUDIO_EFFECT_GUARD=0)");
        return;
    }
    if blake3_hex != TITLE_IMAGE_BLAKE3 {
        return;
    }
    // SAFETY: the original image, by its hash; no title thread runs yet.
    match unsafe { place(base) } {
        Ok(()) => tracing::info!("the title's mixer: no destroyed effect is put back"),
        Err(why) => tracing::warn!("the title's mixer: nothing is changed: {why}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How often an effect was started, stopped and destroyed.
    static CALLS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

    unsafe extern "win64" fn destroy(effect: *mut usize, _free: u32) {
        CALLS[2].fetch_add(1, Relaxed);
        // SAFETY: an effect of the test's.
        unsafe { effect.write(0) };
    }
    unsafe extern "win64" fn start(_effect: usize, _group: u32, _settings: usize) {
        CALLS[0].fetch_add(1, Relaxed);
    }
    unsafe extern "win64" fn stop(_effect: usize) {
        CALLS[1].fetch_add(1, Relaxed);
    }
    unsafe extern "win64" fn at_once(_effect: usize) -> u8 {
        1
    }
    fn methods() -> usize {
        static METHODS: LazyLock<[usize; 5]> =
            LazyLock::new(|| [destroy as *const () as usize, start as *const () as usize, stop as *const () as usize, 0, at_once as *const () as usize]);
        METHODS.as_ptr() as usize
    }

    struct Mixer {
        image: usize,
        groups: [Vec<usize>; 2],
    }

    impl Mixer {
        fn take(&self, group: usize, place: i32, destroy: bool) {
            // SAFETY: the title's function in the copy of the image, over a group of ours.
            unsafe { std::mem::transmute::<usize, Take>(self.image + TAKE.0)(self.groups[group].as_ptr() as usize, place, destroy.into()) }
        }

        fn put(&self, group: usize, place: i32, effect: &[usize; 8], start: bool) {
            let settings = [0usize; 2];
            // SAFETY: as above.
            unsafe {
                std::mem::transmute::<usize, Put>(self.image + PUT.0)(self.groups[group].as_ptr() as usize, place, effect.as_ptr() as usize, settings.as_ptr() as usize, start.into());
            }
        }

        fn at(&self, group: usize, place: usize) -> usize {
            // SAFETY: a group of ours, which the title's code writes to.
            unsafe { self.groups[group].as_ptr().add(PLACES / 8 + place).read_volatile() }
        }
    }

    /// The title's two functions as they are, and then with ours before them.
    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn only_a_living_effect_is_put_back() {
        let mixer = |guarded: bool| {
            let image = crate::title_tasks::retail::map();
            // SAFETY: a copy of the image of the test's own, that nothing runs. (The thread's data of the title is not there: `jne` past its making
            // becomes `jmp`.)
            unsafe {
                let made = (image + 0x7_badc) as *mut u8;
                assert_eq!(made.read(), 0x75);
                made.write(0xeb);
                if guarded {
                    place(image).unwrap();
                }
            }
            Mixer { image, groups: [vec![0; 0x820 / 8], vec![0; 0x820 / 8]] }
        };
        let effect = || Box::new([methods(), 0, 0, 0x0a << 32, 0, 0, 0, 0]);
        let of = |e: &[usize; 8]| e.as_ptr() as usize;
        for guarded in [false, true] {
            let m = mixer(guarded);
            let left_out = || LEFT_OUT.load(Relaxed);
            let before = left_out();
            // In the right order: its own effect is there in the end, the chain is gone.
            let (own, chain) = (effect(), effect());
            m.put(0, 0, &own, true);
            m.take(0, 0, false);
            m.put(0, 0, &chain, true);
            m.take(0, 0, true);
            m.put(0, 0, &own, false);
            assert_eq!((m.at(0, 0), own[0], chain[0]), (of(&own), methods(), 0));
            assert_eq!(left_out(), before);
            // In the wrong one it is destroyed first.
            m.take(0, 0, true);
            m.put(0, 0, &own, false);
            assert_eq!(own[0], 0);
            assert_eq!((m.at(0, 0), left_out() - before), if guarded { (0, 1) } else { (of(&own), 0) }, "{guarded}");
            if !guarded {
                continue;
            }
            // Something new at the same address belongs to another group.
            let own = effect();
            m.put(0, 3, &own, true);
            m.take(0, 3, true);
            let mut own = own;
            own[0] = methods();
            m.put(1, 5, &own, true);
            m.put(0, 3, &own, false);
            assert_eq!((m.at(0, 3), m.at(1, 5), left_out() - before), (0, of(&own), 2));
            // Its own group may take it out and put it back as often as it likes.
            for _ in 0..3 {
                m.take(1, 5, false);
                assert_eq!(m.at(1, 5), 0);
                m.put(1, 5, &own, false);
                assert_eq!(m.at(1, 5), of(&own));
            }
            // What the title does nothing for is not ours to count.
            m.put(0, COUNT, &own, false);
            m.take(0, COUNT, true);
            m.take(0, 7, true);
            assert_eq!(left_out() - before, 2);
            assert_eq!(m.at(1, 5), of(&own));
            let calls = CALLS.each_ref().map(|c| c.load(Relaxed));
            assert_eq!(calls[1], calls[2], "each that was destroyed was stopped");
        }
    }

    #[test]
    fn an_image_that_is_not_the_titles_is_left_alone() {
        let other = vec![0u8; PUT.0 + 0x100];
        // SAFETY: memory of ours, which is only read, as it does not fit.
        assert!(unsafe { place(other.as_ptr() as usize) }.is_err());
        assert!(other.iter().all(|&b| b == 0));
    }
}
