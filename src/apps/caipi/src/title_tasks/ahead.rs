//! `ahead`: what 46 of the title's loops read next, asked for ahead.
//!
//! The code this is adapted from goes by a measure of where the title waits for
//! memory, and has a stub in each of those loops that hints the items some
//! places on. These are the same places ([`sites`]), but for four that are done
//! already or lie in a function another item replaces: 0x32626dd
//! (`CAIPI_RT_COLLECTOR_PREFETCH`), 0x227a3b0 and 0x4f2ac9d
//! (`crate::title_prefetch`: `list`, `marks`), 0xa5b76 (in the function of
//! `occluders`). Behind them come the hints of some of its whole-function jobs,
//! which are stubs here.
//!
//! A stub is reached by a call ([`caipi_loader::call_stub`]'s form, so a walk
//! of a thread caught in one reads it as a leaf). It tests the switch, hints,
//! does the instructions the call covers and returns. It writes only the
//! registers of [`Site::free`] and the flags, which the title writes before it
//! reads them again: a data-flow pass over the title's code shows that in the
//! tests.
//!
//! A hint of a bad address does nothing; a load of one ends the title. The
//! first care is therefore that a stub loads only what the loop is about to
//! load itself, under the loop's own tests, as [`sites`] says at each. The
//! second is [`super::net`]: a load that goes wrong all the same goes on
//! behind the hints. It is counted, said in the log, and shuts the stub for
//! good at [`net::MOST`]. It should never happen.
//!
//! Adapted from GPL-3.0 code of another project.

use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{Code as Stretch, jump, net, same};
use code::Code;
use sites::SITES;

mod code;
mod sites;
#[cfg(test)]
mod tests;

/// How a stub ends.
enum End {
    /// With the covered instructions as they are, which name neither RSP nor
    /// RIP, and a return.
    Old,
    /// With these, which do the same from inside the stub, and a return.
    As(fn(&mut Code)),
    /// The covered instruction calls this function: the stub goes on to it.
    Call(usize),
}

/// A place in the title a stub is called from.
struct Site {
    name: &'static str,
    at: usize,
    /// The whole instructions the call covers.
    old: &'static [u8],
    /// The function around it, as far as nothing else of ours changes it.
    within: Stretch,
    /// What the stub may write: dead where it stands.
    free: &'static [u8],
    end: End,
    ahead: fn(&mut Code),
}

/// The code of a stub, and where its hints are in it.
struct Stub {
    code: Vec<u8>,
    hints: Range<usize>,
    loads: bool,
}

impl Site {
    /// Whether the image holds the code the stub was written for.
    ///
    /// # Safety
    /// As [`same`]'s.
    unsafe fn check(&self, base: usize) -> Result<(), String> {
        // SAFETY: by contract; the site is inside its stretch.
        unsafe { same(base, std::slice::from_ref(&self.within)) }?;
        // SAFETY: as above.
        let found = unsafe { std::slice::from_raw_parts((base + self.at) as *const u8, self.old.len()) };
        if found == self.old { Ok(()) } else { Err(format!("other code at {:#x}", self.at)) }
    }

    /// The stub for the image at `base`: its hints go by the byte at `flag`,
    /// or, if they load anything, by the byte the word at `gate` points to.
    fn stub(&self, base: usize, flag: usize, gate: usize) -> Stub {
        let hints = |code: &mut Code| (self.ahead)(code);
        let loads = {
            let mut probe = Code::new(base);
            hints(&mut probe);
            probe.loads
        };
        let mut code = Code::new(base);
        if loads {
            code.open_through(self.free[0], gate);
        } else {
            code.open_by(self.free[0], flag);
        }
        let from = code.bytes.len();
        hints(&mut code);
        let mut code = code.finish();
        let hints = from..code.len();
        match self.end {
            End::Old => code.extend([self.old, &[0xc3]].concat()),
            End::As(write) => {
                let mut end = Code::new(base);
                write(&mut end);
                code.extend(end.finish());
                code.push(0xc3);
            }
            End::Call(rva) => code.extend(jump(base + rva)),
        }
        Stub { code, hints, loads }
    }
}

/// What each stub that loads goes by: the address of the switch's byte, until
/// [`net`] finds it wrong too often.
static GATES: [AtomicUsize; SITES.len()] = [const { AtomicUsize::new(0) }; SITES.len()];

/// Places the stubs whose code the image holds, and says which are left out.
///
/// # Safety
/// `base` is where the title's image is mapped, `flag` the address of the
/// switch's byte, and no title thread runs yet.
pub(super) unsafe fn install(base: usize, flag: usize) -> Result<(), String> {
    let mut refused = Vec::new();
    // All are compared before the first is placed: two may share a function.
    let mut ready = Vec::new();
    for (site, gate) in SITES.iter().zip(&GATES) {
        // SAFETY: by contract.
        match unsafe { site.check(base) } {
            Ok(()) => ready.push((site, gate)),
            Err(e) => refused.push(format!("{} ({e})", site.name)),
        }
    }
    let (mut calls, mut guards) = (Vec::new(), Vec::new());
    for (site, gate) in ready {
        gate.store(flag, Ordering::Relaxed);
        let stub = site.stub(base, flag, gate.as_ptr() as usize);
        let at = base + site.at;
        let call = caipi_loader::place_stub(at, &stub.code)
            .and_then(|to| Ok((caipi_loader::transfer(0xe8, at, site.old.len(), to)?, to)));
        match call {
            Ok((new, to)) => {
                calls.push((site, new));
                if stub.loads {
                    guards.push(net::Guard { from: to + stub.hints.start, to: to + stub.hints.end, gate, name: site.name });
                }
            }
            Err(e) => refused.push(format!("{} ({e})", site.name)),
        }
    }
    net::guard(guards)?;
    let mut placed = 0;
    for (site, new) in calls {
        // SAFETY: the function was compared; no branch enters the covered
        // instructions but at their first and the stub leaves what the title
        // needs (the tests, over the image its hash was checked for); no
        // title thread runs yet.
        match unsafe { caipi_loader::patch(base + site.at, site.old, &new) } {
            Ok(()) => placed += 1,
            Err(e) => refused.push(format!("{} ({e})", site.name)),
        }
    }
    tracing::info!(placed, refused = refused.join("; "), "hints in the title's loops (CAIPI_TITLE_TASKS: ahead)");
    if placed == 0 { Err("no code of the title's is as it was".into()) } else { Ok(()) }
}
