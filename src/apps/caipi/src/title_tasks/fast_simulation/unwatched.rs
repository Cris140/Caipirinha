//! `people`, third part: two passes over somebody hidden that only show.
//!
//! In a frame somebody is updated in, the title goes over them again after
//! the physics and after the camera, for what is to be drawn. Both passes are
//! left out for who has been hidden for more than [`crowd::HIDDEN`] frames
//! (and in `Hidden` is far and does not fight), but for the marks they leave
//! in the person's rate and director, by which the title tells that they were
//! done.
//!
//! **People posed together wait for each other's update**, so that leaving
//! one out stopped the frame for good. The title keeps
//! such groups in a table, and asks it in these passes; who is in a group of
//! more than one is never left out. The answer is kept for `crowd`, which
//! lets nobody rest without a fresh one that says they are alone
//! ([`alone`]): resting is only a longer wait of the title's own kind, which
//! also reaches people of groups, but nothing here shows that a long one is
//! safe for them, and few are in one.
//!
//! The pass after the camera is left out only for whom the one after the
//! physics was in the same frame, so that a choice changed between the two
//! never leaves one done and the other not.

use super::count::{AFTER_CAMERA, PHYSICS};
use super::crowd::{self, DUE, FORCED, SLOTS};
use super::levels::fighting;
use super::*;
use std::sync::atomic::AtomicU64;

/// The bit of `rate + 0x119` that says the pass after the physics was done.
const AFTER_PHYSICS: u8 = 0x4;
const GROUPS: usize = 0x0ab7_ef10;

const PHYSICS_OF: usize = 0x0506_4f50;
const CAMERA_OF: usize = 0x0500_1b40;
const GROUP_OF: usize = 0x04ec_a8c0;
type AfterPhysics = unsafe extern "win64" fn(*const u8, usize, usize, usize) -> u64;
type AfterCamera = unsafe extern "win64" fn(*mut u8, f32, usize) -> u64;
type GroupOf = unsafe extern "win64" fn(*const u8, u32) -> *const u8;

pub(super) const CODE: &[Code] = &[
    Code(PHYSICS_OF, 0x0506_502d, "fc26e0c9d445cf72eb75cc68605b14b2b01813688a607d7609adcbf7bbb8970c"),
    Code(CAMERA_OF, 0x0500_1cab, "85775994050069c31343b4feb3dd52de67f4c236af213a74b07ef8b9ed797779"),
    Code(0x04ec_a690, 0x04ec_a72f, "1e42eccef081453658741f1edb9fdd4d7f2b767caab5a5db079d99622d1a20fa"),
    Code(GROUP_OF, 0x04ec_aa05, "1a3eef293eaea2056edc964f213bf414d5671a79f5c365f66966dccaf7ebb6cb"),
];

pub(super) fn calls() -> [Call; 2] {
    [
        Call { at: 0x0506_4f30, to: PHYSICS_OF, with: after_physics as *const () as usize },
        Call { at: 0x0399_458d, to: CAMERA_OF, with: after_camera as *const () as usize },
    ]
}

/// What was found of somebody in the pass after the physics: their number,
/// the frame, whether the pass was left out and whether they were alone.
static FOUND: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];

const LEFT_OUT: u64 = 1;
const ALONE: u64 = 2;

fn found(id: u32, frame: u32, left_out: bool, alone: bool) -> u64 {
    let marks = (u64::from(left_out) * LEFT_OUT) | (u64::from(alone) * ALONE);
    u64::from(id) << 32 | u64::from(frame << 2) | marks
}

/// Whether `held` says `what` of `id`, and is at most `old` frames from
/// before `frame`.
fn says(held: u64, id: u32, frame: u32, old: u32, what: u64) -> bool {
    (held >> 32) as u32 == id && (frame << 2).wrapping_sub(held as u32 & !3) >> 2 <= old && held & what != 0
}

/// Whether `id` was found in no group in this frame or the one before; not,
/// if nobody looked.
pub(super) fn alone(id: u32, frame: u32) -> bool {
    says(FOUND[id as usize % SLOTS].load(Relaxed), id, frame, 1, ALONE)
}

/// Whether `id` is posed together with somebody.
///
/// # Safety
/// Called where the title asks the same of its table: in these two passes.
unsafe fn grouped(id: u32) -> bool {
    // SAFETY: by contract; the title's own question, of its table.
    unsafe {
        let groups: *const u8 = global(GROUPS);
        !groups.is_null() && shared(own::<GroupOf>(GROUP_OF)(groups.add(0x280), id))
    }
}

/// Whether `group` has more than one in it.
///
/// # Safety
/// It is a group of the title's, or null.
unsafe fn shared(group: *const u8) -> bool {
    // SAFETY: by contract.
    unsafe { !group.is_null() && read::<u32>(group, 4) > 1 }
}

/// Whether nobody can tell that the passes over the person `director`
/// directs are left out, as far as the views and the distance say.
///
/// # Safety
/// They are the title's.
unsafe fn unwatched(mode: Mode, entity: *const u8, id: u32, rate: *const u8, frame: u32) -> bool {
    // SAFETY: by contract.
    unsafe {
        let player = player();
        !rate.is_null()
            && !player.is_null()
            && entity != player
            && u32::from(read::<u8>(rate, 0xe8)) & VIEWS == 0
            && read::<u8>(rate, 0x119) & FORCED == 0
            && crowd::hidden_long(id, frame)
            && crowd::far(mode, nearest_squared(entity, player))
            // Where they stand decides whom their shots meet.
            && !(mode == Mode::Hidden && fighting(entity) == Some(true))
    }
}

/// Stands for the pass after the physics over the person `part` belongs to.
unsafe extern "win64" fn after_physics(part: *const u8, second: usize, third: usize, counter: usize) -> u64 {
    // SAFETY: the title's own call, of its function at `PHYSICS_OF`, over a
    // component whose director is at 0x30.
    unsafe {
        let title = own::<AfterPhysics>(PHYSICS_OF);
        let mode = mode();
        if mode == Mode::Off {
            return title(part, second, third, counter);
        }
        let director: *const u8 = read(part, 0x30);
        let entity: *const u8 = read(director, 0);
        if entity.is_null() || read::<u8>(entity, 0x30) != PED {
            return title(part, second, third, counter);
        }
        let id: u32 = read(entity, 0x9c);
        let frame: u32 = global(FRAME);
        let rate = rate_of(director);
        let hidden = unwatched(mode, entity, id, rate, frame);
        let alone = hidden && !grouped(id);
        FOUND[id as usize % SLOTS].store(found(id, frame, alone, alone), Relaxed);
        if !alone {
            PHYSICS.ran();
            return title(part, second, third, counter);
        }
        let marks: u8 = read(rate, 0x119);
        let due = marks & DUE != 0 || read::<u8>(rate, 0x116) == 0 && read::<u8>(rate, 0x11a) & DUE != 0;
        if due {
            rate.add(0x119).write(marks | AFTER_PHYSICS);
            PHYSICS.skipped(false);
        }
        1
    }
}

/// Stands for the pass after the camera over whom `director` directs.
unsafe extern "win64" fn after_camera(director: *mut u8, step: f32, counter: usize) -> u64 {
    // SAFETY: the title's own call, of its function at `CAMERA_OF`.
    unsafe {
        let title = own::<AfterCamera>(CAMERA_OF);
        if mode() == Mode::Off {
            return title(director, step, counter);
        }
        let entity: *const u8 = read(director, 0);
        if entity.is_null() || read::<u8>(entity, 0x30) != PED {
            return title(director, step, counter);
        }
        let id: u32 = read(entity, 0x9c);
        let frame: u32 = global(FRAME);
        let held = FOUND[id as usize % SLOTS].load(Relaxed);
        // Asked again: somebody may have joined them since.
        if !says(held, id, frame, 0, LEFT_OUT) || grouped(id) {
            AFTER_CAMERA.ran();
            return title(director, step, counter);
        }
        if read::<u32>(director, 0x408) == frame || read::<u32>(director, 0x418) == 1 {
            director.add(0x40c).cast::<u32>().write_unaligned(frame);
        }
        AFTER_CAMERA.skipped(false);
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_of_one_waits_for_nobody() {
        // SAFETY: groups of the test's own: room, and how many.
        unsafe {
            assert!(!shared(std::ptr::null()));
            assert!(!shared([4u32, 0].as_ptr().cast()));
            assert!(!shared([4u32, 1].as_ptr().cast()));
            assert!(shared([4u32, 2].as_ptr().cast()));
        }
    }

    #[test]
    fn what_was_found_holds_for_its_frame() {
        let id = 3 << 17 | 5;
        let held = found(id, 1000, true, true);
        assert!(says(held, id, 1000, 0, LEFT_OUT) && says(held, id, 1000, 0, ALONE));
        assert!(!says(held, id, 1001, 0, LEFT_OUT) && says(held, id, 1001, 1, ALONE));
        assert!(!says(held, id, 1002, 1, ALONE));
        assert!(!says(held, id, 999, 1, ALONE), "of a frame to come");
        assert!(!says(held, id + 2048, 1000, 0, ALONE), "another of the same place");
        let grouped = found(id, 1000, false, false);
        assert!(!says(grouped, id, 1000, 0, LEFT_OUT) && !says(grouped, id, 1000, 1, ALONE));
        assert!(!says(0, id, 1000, 1, ALONE), "nobody looked");
        // The count of frames runs over.
        assert!(says(found(id, u32::MAX, true, true), id, 0, 1, ALONE));
    }
}
