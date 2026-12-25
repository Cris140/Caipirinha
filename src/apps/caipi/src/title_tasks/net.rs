//! What a load of ours that goes wrong does in the title's threads: nothing.
//!
//! The hints of `ahead` and `lots` load pointers on their way. They load only
//! what the title is about to load itself, so none should go wrong; if one
//! does, the title must not end of it. A vectored handler takes the fault of a
//! load in a stub ([`Guard`]) and goes on behind its hints, where the title's
//! own instructions are; and that of a load in the function of `lots`
//! ([`in_call`]), and goes on where it would have returned to. The code those
//! two are adapted from does the same with a signal handler, but leans on it.
//!
//! It looks at the address of the instruction before anything else and leaves
//! every fault that is not its own to the others: those of caipi that wait for
//! memory or commit it (`caipi-gpu`'s and `caipi-hle`'s) name their own ranges
//! of memory, and `caipi-loader`'s, which reports, comes last. A load of ours in
//! a range of theirs is skipped, not waited for, whichever is asked first: the
//! hint is lost, and the title's own load of it does what it always did.
//!
//! A fault costs some microseconds (the tests time it), so a place where
//! [`MOST`] went wrong is shut for the rest of the run.

use std::cell::Cell;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::{Once, OnceLock};
use std::time::Duration;

use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, EXCEPTION_GUARD_PAGE, EXCEPTION_IN_PAGE_ERROR};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS, RtlLookupFunctionEntry, RtlVirtualUnwind,
    UNW_FLAG_NHANDLER,
};

/// The loads that go wrong at one place before it is shut.
pub(super) const MOST: u32 = 20_000;
/// How often the log hears of them.
const EVERY: Duration = Duration::from_secs(10);

/// What a shut place goes by.
static NEVER: AtomicU8 = AtomicU8::new(0);

/// The hints of a stub: from their first byte to the one behind their last,
/// where a fault goes on.
pub(super) struct Guard {
    pub(super) from: usize,
    pub(super) to: usize,
    /// Holds the address of the byte the stub goes by.
    pub(super) gate: &'static AtomicUsize,
    pub(super) name: &'static str,
}

/// [`Guard`] of a function, with how it is called: where the call returns.
pub(super) struct Called {
    pub(super) back: usize,
    pub(super) gate: &'static AtomicUsize,
    pub(super) name: &'static str,
}

struct Kept<T> {
    of: T,
    wrong: AtomicU32,
}

/// A table for each time stubs were placed: the title has one, the tests
/// more.
static GUARDS: [OnceLock<Vec<Kept<Guard>>>; 8] = [const { OnceLock::new() }; 8];
static CALLED: OnceLock<Kept<Called>> = OnceLock::new();

thread_local! {
    /// Whether this thread is in the function of [`Called`]: the faults of
    /// all others are not looked at any further.
    static IN_CALL: Cell<bool> = const { Cell::new(false) };
}

/// Runs what [`guard_call`] guards.
#[inline(always)]
pub(super) fn in_call(run: impl FnOnce()) {
    IN_CALL.set(true);
    run();
    IN_CALL.set(false);
}

/// Counts one more, and shuts the place at [`MOST`].
fn wrong(count: &AtomicU32, gate: &AtomicUsize) {
    if count.fetch_add(1, Relaxed) >= MOST {
        gate.store(NEVER.as_ptr() as usize, Relaxed);
    }
}

unsafe extern "system" fn caught(info: *mut EXCEPTION_POINTERS) -> i32 {
    const GO_ON: i32 = -1;
    const NOT_OURS: i32 = 0;
    // SAFETY: Windows' own record and context of the fault, ours to change.
    let (code, context) = unsafe { ((*(*info).ExceptionRecord).ExceptionCode, &mut *(*info).ContextRecord) };
    if !matches!(code, EXCEPTION_ACCESS_VIOLATION | EXCEPTION_IN_PAGE_ERROR | EXCEPTION_GUARD_PAGE) {
        return NOT_OURS;
    }
    let rip = context.Rip as usize;
    for guards in GUARDS.iter().map_while(OnceLock::get) {
        let after = guards.partition_point(|g| g.of.from <= rip);
        if let Some(guard) = after.checked_sub(1).map(|i| &guards[i])
            && rip < guard.of.to
        {
            wrong(&guard.wrong, guard.of.gate);
            context.Rip = guard.of.to as u64;
            return GO_ON;
        }
    }
    if IN_CALL.get()
        && let Some(called) = CALLED.get()
        && let Some(caller) = caller_in(context, called.of.back)
    {
        IN_CALL.set(false);
        wrong(&called.wrong, called.of.gate);
        *context = caller;
        return GO_ON;
    }
    NOT_OURS
}

/// The registers as they will be back at `back`, if `context` is in a
/// function of this program called from there, or in one that calls.
fn caller_in(context: &CONTEXT, back: usize) -> Option<CONTEXT> {
    /// More than the hints ever call on the way, in a build with nothing
    /// compiled into its caller.
    const DEEPEST: usize = 32;
    let mut at = *context;
    let mut own = 0;
    // SAFETY: looks an address of this program up in the unwind tables.
    unsafe { RtlLookupFunctionEntry(back as u64, &mut own, std::ptr::null_mut()) };
    for _ in 0..DEEPEST {
        let (mut image, mut data, mut frame) = (0, std::ptr::null_mut(), 0);
        // SAFETY: as above, and the functions that are running have their
        // frames on this thread's stack.
        unsafe {
            let entry = RtlLookupFunctionEntry(at.Rip, &mut image, std::ptr::null_mut());
            if entry.is_null() || image != own {
                return None;
            }
            RtlVirtualUnwind(
                UNW_FLAG_NHANDLER,
                image,
                at.Rip,
                entry,
                &mut at,
                &mut data,
                &mut frame,
                std::ptr::null_mut(),
            );
        }
        if at.Rip == back as u64 {
            return Some(at);
        }
    }
    None
}

/// Catches the loads of these stubs from now on. Before one runs.
pub(super) fn guard(mut guards: Vec<Guard>) -> Result<(), String> {
    guards.sort_by_key(|g| g.from);
    let mut guards: Vec<_> = guards.into_iter().map(|of| Kept { of, wrong: AtomicU32::new(0) }).collect();
    for table in &GUARDS {
        match table.set(guards) {
            Ok(()) => {
                watch();
                return Ok(());
            }
            Err(back) => guards = back,
        }
    }
    Err("the stubs are placed already".into())
}

/// Catches the loads of the function that returns to `called.back`, and of
/// what that calls. Before it runs.
pub(super) fn guard_call(called: Called) {
    CALLED.get_or_init(|| Kept { of: called, wrong: AtomicU32::new(0) });
    watch();
}

/// Puts the handler in, and starts the thread that says what it caught: the
/// title's threads never log.
fn watch() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: the handler reads and changes only what Windows gives it.
        unsafe { AddVectoredExceptionHandler(1, Some(caught)) };
        // In the tests the counts are read as they are.
        if !cfg!(test)
            && let Err(error) = std::thread::Builder::new().name("caipi-ahead".into()).spawn(say)
        {
            tracing::warn!(%error, "CAIPI_TITLE_TASKS: no thread to say which hints went wrong");
        }
    });
}

/// How often loads went wrong so far, by place.
pub(super) fn caught_so_far() -> Vec<(&'static str, u32)> {
    let stubs = GUARDS.iter().filter_map(OnceLock::get).flatten().map(|g| (g.of.name, g.wrong.load(Relaxed)));
    let called = CALLED.get().into_iter().map(|c| (c.of.name, c.wrong.load(Relaxed)));
    stubs.chain(called).filter(|&(_, n)| n != 0).collect()
}

fn say() {
    let mut before = Vec::new();
    loop {
        std::thread::sleep(EVERY);
        let now = caught_so_far();
        if now != before {
            let places: Vec<_> = now.iter().map(|(name, n)| format!("{name} {n}")).collect();
            tracing::warn!(
                "CAIPI_TITLE_TASKS: loads of hints that went wrong and were skipped (none should): {}",
                places.join(", ")
            );
            before = now;
        }
    }
}
