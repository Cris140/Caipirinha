//! What of the scene a view sees: the title's tests of objects against views,
//! occluders and grids of cells, by code of ours.
//!
//! - `grids`: the box around the cells of a grid a view sees, and whether a
//!   sphere touches a filled cell ([`grids`]).
//! - `occluders`: the triangles that hide things, made ready ([`occluders`]).
//! - `views`: the objects of a block against one view ([`views`]).
//! - `boxes`: whether a box is behind the occluders ([`boxes`]).
//!
//! Every answer decides whether something is drawn, so it has to be the
//! title's own, not one close to it. Where ours cannot be sure of that (an
//! edge as near a cell's border as the title's own rounding) the title's code
//! answers. Under `CAIPI_TITLE_TASKS_CHECK=1` the title's code runs beside ours
//! now and then, into memory of its own ([`checked`]).
//!
//! Adapted from GPL-3.0 code of another project.
#![allow(clippy::undocumented_unsafe_blocks)] // the title's own structures throughout, at the offsets its code reads

use caipi_gpu::title_tasks::{Check, Count, checking};

use super::{Code, Item, over, same, title};

mod boxes;
mod grids;
mod occluders;
mod views;

pub(super) use boxes::install as install_boxes;
pub(super) use grids::install as install_grids;
pub(super) use occluders::install as install_occluders;
pub(super) use views::install as install_views;

#[inline(always)]
unsafe fn read<T: Copy>(at: usize) -> T {
    unsafe { (at as *const T).read_unaligned() }
}

/// Says to `check` whether a call came out the `same` as the title's own.
fn checked(check: &'static Check, same: bool, how: impl FnOnce() -> String) {
    #[cfg(test)]
    bench::TOLD.with_borrow_mut(|told| told.push(same));
    check.found(same, how);
}

/// Of what was asked, how much ours answered and how much was left to the
/// title's code; counted only while the comparisons are on.
struct Share {
    ours: Count,
    left: Count,
}

impl Share {
    #[inline(always)]
    fn add(&'static self, ours: bool) {
        if checking() {
            if ours { self.ours.add(1) } else { self.left.add(1) }
        }
    }
}

#[cfg(test)]
mod bench;
