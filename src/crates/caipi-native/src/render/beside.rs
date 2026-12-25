//! The engine's dispatches beside its drawing: what the log says of them (`CAIPI_PC_BESIDE`).
//!
//! The engine knows which of its passes may run on a queue of their own while others draw, and has contexts, queues and words for that. It asks one byte
//! whether to: as its recording threads take the jobs of a frame, and in those passes. With more recording threads than its five there is no room for the
//! contexts, and the byte is off from the start (`subrender.rs`). The card then does one thing after the other, and many of those passes are a handful of
//! long threads that leave it all but empty. With five threads the engine does it by itself.
//!
//! Nothing here writes that byte, and nothing may once a frame was drawn: a pass is chosen for the other queue a frame before a thread takes it, and the
//! thread asks the byte again to hand it the context. Turned off in between, the pass has none, and the game falls (seen on 2026-12-25). To compare both
//! ways takes two sessions: `CAIPI_SUBRENDER_WORKERS=5` and more.
use std::sync::LazyLock;

mod rva {
    /// Whether to.
    pub(super) const WANTED: usize = 0xA94_3959;
    /// Which passes, a bit for each: as drawing asks, and as the engine's other threads do.
    pub(super) const PASSES: [usize; 2] = [0x76B_8FE0, 0x76B_8FE4];
    /// The recording threads are there; how many; and what each has: 0x40 bytes, with its context for dispatches at 0x30.
    pub(super) const STARTED: usize = 0x9C3_D7D0;
    pub(super) const COUNT: usize = 0x9C3_D660;
    pub(super) const THREADS: usize = 0x9C3_D670;
}
const EACH: usize = 0x40;
const CONTEXT: usize = 0x30;
/// The engine's own number of recording threads.
const BUILT: u32 = 5;

static SAID: LazyLock<bool> = LazyLock::new(|| std::env::var_os("CAIPI_PC_BESIDE").is_some_and(|says| says != "0"));

/// For the log.
///
/// # Safety
/// `base`: the engine's image.
pub(super) unsafe fn line(base: usize) -> Option<String> {
    // SAFETY: the caller's.
    SAID.then(|| unsafe { says(base) })
}

/// # Safety
/// `base`: the engine's image, or one with the same places.
unsafe fn says(base: usize) -> String {
    // SAFETY: the caller's.
    let (started, count, wanted, [draws, others]) = unsafe {
        (
            ((base + rva::STARTED) as *const u8).read() != 0,
            ((base + rva::COUNT) as *const u32).read(),
            ((base + rva::WANTED) as *const u8).read() != 0,
            rva::PASSES.map(|at| ((base + at) as *const u32).read()),
        )
    };
    // (Not one is looked at beyond the engine's five: there is no more room in its list.)
    // SAFETY: the caller's.
    let with = (0..count.min(BUILT) as usize).filter(|i| unsafe { ((base + rva::THREADS + i * EACH + CONTEXT) as *const usize).read() } != 0).count();
    let how = match (started, wanted && with == count as usize) {
        (false, _) => "not begun",
        (_, true) => "on",
        _ => "off",
    };
    format!("the engine's dispatches beside its drawing: {how} ({with} of {count} recording threads have a context for them; passes {draws:#x}, {others:#x})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_on_where_the_byte_is_and_every_thread_has_a_context() {
        let mut image = vec![0u8; rva::WANTED + 8];
        let base = image.as_mut_ptr() as usize;
        let put = |at: usize, v: u64, n: usize| unsafe { std::ptr::copy_nonoverlapping((&raw const v).cast::<u8>(), (base + at) as *mut u8, n) };
        let how = || {
            let said = unsafe { says(base) };
            said.split_once(": ").unwrap().1.split_once(" (").unwrap().0.to_owned()
        };
        put(rva::WANTED, 1, 1);
        put(rva::COUNT, 5, 4);
        assert_eq!(how(), "not begun");
        put(rva::STARTED, 1, 1);
        (0..4).for_each(|i| put(rva::THREADS + i * EACH + CONTEXT, 0x1000, 8));
        assert_eq!(how(), "off");
        put(rva::THREADS + 4 * EACH + CONTEXT, 0x1000, 8);
        assert_eq!(how(), "on");
        // More threads than there are contexts for, and the byte off.
        put(rva::COUNT, 8, 4);
        assert_eq!(how(), "off");
        put(rva::COUNT, 5, 4);
        put(rva::WANTED, 0, 1);
        assert_eq!(how(), "off");
    }
}
