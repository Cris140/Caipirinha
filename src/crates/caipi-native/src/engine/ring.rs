//! The ring of tasks between the render thread, which puts a task into it for each render phase that may be recorded beside others, in the frame's
//! order, and the recording threads, which take the oldest (`frame_run_render_phases` and `frame_subrender_worker_main`). Offsets are from the ring's
//! lock, the argument of its lock function.
//!
//! (`caipi-game/src/hooks.rs`; ours has the phases without their ring.)
use caipi_game::hooks::Function;
use caipi_game::mips::CallSite;

#[derive(Debug, Clone, Copy)]
pub(super) struct PhaseRing {
    /// In `frame_subrender_worker_main`, the call that locks the ring to take a task: the read index goes one on (and from `len` to 0), the pointer
    /// there is taken, the count goes one down, and the ring is unlocked.
    pub(super) take: CallSite,
    /// `frame_render_task_init_q(task, phase, number, index, count)`: fills in a task right before the render thread puts it into the ring.
    pub(super) task_init: Function,
    /// `(render thread)`: at a frame's end that thread waits here until the simulation has come to where the two meet. (It writes down how many
    /// milliseconds that took, at +0D0h.)
    pub(super) sync: Function,
    /// How far ahead of the lock the ring's `len` pointers begin; a null pointer sends the thread that takes it to stand by.
    pub(super) slots_before: usize,
    pub(super) len: usize,
    /// The index last taken from, and how many wait (32 bits each).
    pub(super) read_at: usize,
    pub(super) count_at: usize,
    /// The phase's number in a task (32 bits).
    pub(super) task_id: usize,
    /// How many recording threads there are (32 bits), in the image.
    pub(super) threads: usize,
}

/// Of the build [`crate::title::BUILD`]. (The call is `call 0x144E9B640` with rcx = the lock at title+0x9C3_BE30. The task's first two instructions are
/// `mov [rcx], rdx` and `mov qword [rcx+10h], 0`; `mov r10d, [rsp+28h]` follows.)
pub(super) static RING: PhaseRing = PhaseRing {
    take: CallSite { rva: 0x43C_42AC, bytes: [0xE8, 0x8F, 0x73, 0xAD, 0x00] },
    task_init: Function { rva: 0x55C_C030, entry: &[0x48, 0x89, 0x11, 0x48, 0xC7, 0x41, 0x10, 0x00, 0x00, 0x00, 0x00], rip_relative: &[] },
    sync: Function { rva: 0x23C_F5A0, entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28], rip_relative: &[] },
    slots_before: 0x400,
    len: 0x80,
    read_at: 0x1C,
    count_at: 0x20,
    task_id: 8,
    threads: 0x9C3_D660,
};
