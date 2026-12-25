//! `CAIPI_WEATHER_FIX` (off by default): the title's own mistakes in the release from a forced
//! weather back to the schedule, fixed where they are (weather stuck for days, or turning over
//! too fast, after a mission; the console's later update names both: "weather progression being
//! stuck or transitioning very rapidly").
//!
//! The title keeps two clocks for weather. The schedule reads the world clock shifted by
//! `day_offset` (whole days, +0xab46140) and `time_offset` (a fraction of a day, +0xab46144).
//! The release (+0x2371b40's second stage, after a forced weather lets go) writes `hold_until`
//! from the unshifted clock, so the hold ends `day_offset` days off; its pick of the next weather
//! and the "already this weather" test of the hand-back (+0x2370e40) leave out `time_offset` too.
//! A forced weather's countdown also loses a second frame's time on every camera cut. Three more
//! mistakes are fixed in place: the schedule's previous day at day 0 (`(day - 1) % n` unsigned),
//! `CLEAR_WEATHER_TYPE_PERSIST` during a script's timed change, and the blend's rate limit that
//! measures `new - new`.
//!
//! Retail build 1.0.2.1 only. Every site's bytes are compared before anything
//! is written: one that differs and nothing is changed.

use windows_sys::Win32::System::Diagnostics::Debug::{FlushInstructionCache, RtlAddFunctionTable};
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// A run of the title's code: where (from the image's base), what, and its bytes.
struct Site {
    at: usize,
    what: &'static str,
    bytes: &'static [u8],
}

/// The world clock, a date-time of 32 bytes.
const CLOCK: usize = 0xab5_cdc0;
const DAY_OFFSET: usize = 0xab4_6140;
const TIME_OFFSET: usize = 0xab4_6144;
/// The title's own constants, as the hold's expiry reads them.
const SECONDS_PER_DAY: usize = 0x615_aec4;
const HOURS_PER_DAY: usize = 0x615_aec0;

/// The title's date-time functions the fix calls, as the release and the hold's expiry do.
const ADD_SECONDS: usize = 0x51a_cfb0;
const ADD_DAYS: usize = 0x51a_d0a0;
const DATE_INIT: usize = 0x51a_cd00;
const TIME_INIT: usize = 0x4eb_b6e0;
const SET_DATE: usize = 0x51a_cd40;
const SET_TIME: usize = 0x189_5250;
/// Evaluates the schedule `hours` from the clock: (xmm0 hours, rdx scratch, r8 out).
const EVAL_AT_HOURS: usize = 0x158_1280;

/// +0x2370f00's `dec eax; xor edx, edx; div ecx` and the rest of it (a leaf).
const PREV_DAY: Site = Site {
    at: 0x237_0f28,
    what: "the schedule's previous day",
    bytes: &[
        0xff, 0xc8, // dec eax
        0x31, 0xd2, // xor edx, edx
        0xf7, 0xf1, // div ecx
        0x41, 0x8b, 0x04, 0x91, // mov eax, [r9+rdx*4]
        0x48, 0x8d, 0x04, 0x80, // lea rax, [rax+rax*4]
        0x48, 0xc1, 0xe0, 0x04, // shl rax, 4
        0x48, 0x03, 0x05, 0xe7, 0x55, 0x7d, 0x08, // add rax, [+0xab46528]
        0xc3, 0xcc, 0xcc, // ret; int3 padding
    ],
};
/// `(day + n - 1) % n`: day is below n, so the sum does not wrap.
const PREV_DAY_FIXED: &[u8] = &[
    0x8d, 0x44, 0x08, 0xff, // lea eax, [rax+rcx-1]
    0x31, 0xd2, // xor edx, edx
    0xf7, 0xf1, // div ecx
    0x41, 0x8b, 0x04, 0x91, // mov eax, [r9+rdx*4]
    0x48, 0x8d, 0x04, 0x80, // lea rax, [rax+rax*4]
    0x48, 0xc1, 0xe0, 0x04, // shl rax, 4
    0x48, 0x03, 0x05, 0xe5, 0x55, 0x7d, 0x08, // add rax, [+0xab46528]
    0xc3, // ret
];

/// `CLEAR_WEATHER_TYPE_PERSIST` after its read of the forced weather, then padding (a leaf).
const CLEAR: Site = Site {
    at: 0x3eb_8516,
    what: "CLEAR_WEATHER_TYPE_PERSIST",
    bytes: &[
        0x85, 0xc9, // test ecx, ecx
        0x78, 0x07, // js ret
        0xb2, 0x01, // mov dl, 1
        0xe9, 0xef, 0x86, 0x4b, 0xfe, // jmp +0x2370c10 (hand back)
        0xc3, // ret
        0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc,
    ],
};
/// With no weather forced: the timed change under way, if any, ends handed back to the
/// schedule rather than forced.
const CLEAR_FIXED: &[u8] = &[
    0x85, 0xc9, // test ecx, ecx
    0x79, 0x08, // jns hand back
    0xc6, 0x05, 0xa4, 0xdc, 0xc8, 0x06, 0x00, // mov byte [+0xab461c5], 0
    0xc3, // ret
    0xb2, 0x01, // mov dl, 1
    0xe9, 0xe7, 0x86, 0x4b, 0xfe, // jmp +0x2370c10
];

/// +0x2370e40's call of the schedule `hours` ahead, which leaves out `time_offset`.
const NOW_CHECK: Site = Site {
    at: 0x237_0e5a,
    what: "the hand-back's look at the schedule",
    // call +0x1581280; nop; add rsp, 38h; ret
    bytes: &[0xe8, 0x21, 0x04, 0x21, 0xff, 0x90, 0x48, 0x83, 0xc4, 0x38, 0xc3],
};
/// The release's two `add_seconds` of the time ahead it probes the schedule at.
const PROBES: [Site; 2] = [
    Site {
        at: 0x237_1c83,
        what: "the release's probe of the schedule",
        bytes: &[0xc5, 0xf8, 0x77, 0xe8, 0x25, 0xb3, 0xe3, 0x02], // vzeroupper; call +0x51acfb0
    },
    Site {
        at: 0x237_1ce8,
        what: "the release's second probe of the schedule",
        bytes: &[0xc5, 0xf8, 0x77, 0xe8, 0xc0, 0xb2, 0xe3, 0x02], // vzeroupper; call +0x51acfb0
    },
];
/// The release's hold: the date of the clock with the segment's end time (+0x30136a0).
const HOLD: Site = Site {
    at: 0x237_1de8,
    what: "the release's hold",
    bytes: &[
        0x48, 0x8d, 0x5c, 0x24, 0x70, // lea rbx, [rsp+70h]
        0x48, 0x89, 0xfa, // mov rdx, rdi
        0x48, 0x89, 0xd9, // mov rcx, rbx
        0xe8, 0xa8, 0x18, 0xca, 0x00, // call +0x30136a0
        0x48, 0x8d, 0x0d, 0xc1, 0xaf, 0x7e, 0x08, // lea rcx, [+0xab5cdc0] (the clock)
    ],
};
/// Where in [`HOLD`] the call and the clock's `lea` are.
const HOLD_CALL: usize = 11;
const HOLD_LEA: usize = 16;

/// The forced weather's update after its loads of the frame's time (xmm0) and of 1.0 (xmm6).
/// The update runs again with `cl` clear from the camera on a frame that cuts, and the countdown
/// loses a second frame's time on every cut.
const OVERRIDE_TICK: Site = Site {
    at: 0x237_1b90,
    what: "the forced weather's countdown",
    bytes: &[
        0xc4, 0xe2, 0x79, 0x18, 0x1d, 0x3f, 0x53, 0xc5, 0x03, // vbroadcastss xmm3, [1.0]
        0xc5, 0xe8, 0x57, 0xd2, // vxorps xmm2, xmm2, xmm2
    ],
};
/// [`OVERRIDE_TICK`]'s two instructions, with a frame's time of 0 on the pass that may not end
/// the change.
const OVERRIDE_TICK_STUB: &[u8] = &[
    0xc4, 0xe2, 0x79, 0x18, 0xde, // vbroadcastss xmm3, xmm6
    0xc5, 0xe8, 0x57, 0xd2, // vxorps xmm2, xmm2, xmm2
    0x84, 0xc0, // test al, al (the update's cl)
    0x75, 0x04, // jne back
    0xc5, 0xf8, 0x57, 0xc0, // vxorps xmm0, xmm0, xmm0 (no time passes)
];

/// [`OVERRIDE_TICK_STUB`] and a jump back to the update after [`OVERRIDE_TICK`].
fn override_tick_stub(base: usize) -> Vec<u8> {
    let mut code = OVERRIDE_TICK_STUB.to_vec();
    code.extend([0xff, 0x25, 0, 0, 0, 0]); // jmp [rip]
    code.extend(((base + OVERRIDE_TICK.at + OVERRIDE_TICK.bytes.len()) as u64).to_le_bytes());
    code
}

/// The weather's blend of one value (+0x5384ee0, a leaf) from its store of the new value to the
/// end of its padding: it stores the new value before it reads the old one, so the limit's
/// difference is `new - new` and the value jumps to the new one every frame.
const BLEND: Site = Site {
    at: 0x538_4f07,
    what: "the blend's rate limit",
    bytes: &[
        0xc5, 0xfa, 0x11, 0x01, // vmovss [rcx], xmm0
        0x84, 0xc0, // test al, al
        0x74, 0x09, // je ret
        0x83, 0x3d, 0x9a, 0x12, 0x7c, 0x05, 0xff, // cmp dword [+0xab461b0], -1 (forced?)
        0x74, 0x01, // je limit
        0xc3, // ret
        0xc5, 0xfa, 0x10, 0x0d, 0x2b, 0xa0, 0x83, 0x05, // limit: vmovss xmm1, [+0xabbef4c]
        0xc4, 0xe2, 0x79, 0x18, 0x1d, 0xe6, 0x1f, 0xc4, 0x00, // vbroadcastss xmm3, [sign bit]
        0xc5, 0xfa, 0x5c, 0xd0, // vsubss xmm2, xmm0, xmm0
        0xc5, 0xf2, 0x59, 0x0d, 0xea, 0x20, 0xc4, 0x00, // vmulss xmm1, xmm1, [0.1]
        0xc5, 0xe8, 0x57, 0xe3, // vxorps xmm4, xmm2, xmm3
        0xc5, 0xda, 0x5f, 0xe2, // vmaxss xmm4, xmm4, xmm2 (|difference|)
        0xc5, 0xf8, 0x2e, 0xcc, // vucomiss xmm1, xmm4
        0x77, 0xd4, // ja ret (within a step)
        0xc5, 0xd8, 0x57, 0xe4, // vxorps xmm4, xmm4, xmm4
        0xc5, 0xf0, 0x57, 0xdb, // vxorps xmm3, xmm1, xmm3 (-step)
        0xc5, 0xda, 0xc2, 0xd2, 0x01, // vcmpltss xmm2, xmm4, xmm2 (difference > 0)
        0xc4, 0xe3, 0x61, 0x4a, 0xc9, 0x20, // vblendvps xmm1, xmm3, xmm1, xmm2 (+-step)
        0xc5, 0xfa, 0x58, 0xc1, // vaddss xmm0, xmm0, xmm1
        0xc5, 0xfa, 0x11, 0x01, // vmovss [rcx], xmm0
        0xeb, 0xb7, // jmp ret
        0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc,
    ],
};
/// The old value kept in `xmm5` in place of the early store, the difference and the step taken
/// from it, and the new value stored on each way out that takes it whole.
const BLEND_FIXED: &[u8] = &[
    0xc5, 0xfa, 0x10, 0x29, // vmovss xmm5, [rcx] (the old value)
    0x84, 0xc0, // test al, al
    0x74, 0x52, // je store
    0x83, 0x3d, 0x9a, 0x12, 0x7c, 0x05, 0xff, // cmp dword [+0xab461b0], -1
    0x75, 0x49, // jne store
    0x90, // nop
    0xc5, 0xfa, 0x10, 0x0d, 0x2b, 0xa0, 0x83, 0x05, // vmovss xmm1, [+0xabbef4c]
    0xc4, 0xe2, 0x79, 0x18, 0x1d, 0xe6, 0x1f, 0xc4, 0x00, // vbroadcastss xmm3, [sign bit]
    0xc5, 0xfa, 0x5c, 0xd5, // vsubss xmm2, xmm0, xmm5 (new - old)
    0xc5, 0xf2, 0x59, 0x0d, 0xea, 0x20, 0xc4, 0x00, // vmulss xmm1, xmm1, [0.1]
    0xc5, 0xe8, 0x57, 0xe3, // vxorps xmm4, xmm2, xmm3
    0xc5, 0xda, 0x5f, 0xe2, // vmaxss xmm4, xmm4, xmm2
    0xc5, 0xf8, 0x2e, 0xcc, // vucomiss xmm1, xmm4
    0x77, 0x1d, // ja store (within a step)
    0xc5, 0xd8, 0x57, 0xe4, // vxorps xmm4, xmm4, xmm4
    0xc5, 0xf0, 0x57, 0xdb, // vxorps xmm3, xmm1, xmm3
    0xc5, 0xda, 0xc2, 0xd2, 0x01, // vcmpltss xmm2, xmm4, xmm2
    0xc4, 0xe3, 0x61, 0x4a, 0xc9, 0x20, // vblendvps xmm1, xmm3, xmm1, xmm2
    0xc5, 0xd2, 0x58, 0xc1, // vaddss xmm0, xmm5, xmm1 (old +- step)
    0xc5, 0xfa, 0x11, 0x01, // vmovss [rcx], xmm0
    0xc3, 0xcc, // ret; int3
    0xc5, 0xfa, 0x11, 0x01, // store: vmovss [rcx], xmm0
    0xc3, // ret
    0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc,
];

/// The update of +0xab4626c asking the blend for its limit: it scales the value after the blend
/// and stores it back in place, so with the limit working the factor would compound frame on
/// frame. The title's limit never acted, so this caller keeps the new value whole.
const SCALED_BLEND: Site = Site {
    at: 0x1f6_d11e,
    what: "the scaled value's blend",
    bytes: &[0xc6, 0x44, 0x24, 0x20, 0x01], // mov byte [rsp+20h], 1 (limit)
};
const SCALED_BLEND_FIXED: &[u8] = &[0xc6, 0x44, 0x24, 0x20, 0x00];

/// Every place [`apply`] writes to.
const SITES: [&Site; 9] =
    [&PREV_DAY, &CLEAR, &NOW_CHECK, &PROBES[0], &PROBES[1], &HOLD, &BLEND, &SCALED_BLEND, &OVERRIDE_TICK];

fn mov_rax(value: usize) -> [u8; 10] {
    let mut out = [0x48, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0];
    out[2..].copy_from_slice(&(value as u64).to_le_bytes());
    out
}

/// Stands in for `add_seconds(date, seconds)`: adds `trunc(time_offset * 86400)` to the seconds,
/// as the hold's expiry shifts the clock, and goes on to the title's function.
fn probe_stub(base: usize) -> Vec<u8> {
    let mut code = mov_rax(base + TIME_OFFSET).to_vec();
    code.extend([0xc5, 0xfa, 0x10, 0x00]); // vmovss xmm0, [rax]
    code.extend(mov_rax(base + SECONDS_PER_DAY));
    code.extend([0xc5, 0xfa, 0x59, 0x00]); // vmulss xmm0, xmm0, [rax]
    code.extend([0xc5, 0xfa, 0x2c, 0xc0]); // vcvttss2si eax, xmm0
    code.extend([0x01, 0xc2]); // add edx, eax
    code.extend(mov_rax(base + ADD_SECONDS));
    code.extend([0xff, 0xe0]); // jmp rax
    code
}

/// Stands in for the schedule `hours` ahead: adds `time_offset * 24` to the hours, as the live
/// weather reads it, and goes on to the title's function.
fn look_stub(base: usize) -> Vec<u8> {
    let mut code = mov_rax(base + TIME_OFFSET).to_vec();
    code.extend([0xc5, 0xfa, 0x10, 0x08]); // vmovss xmm1, [rax]
    code.extend(mov_rax(base + HOURS_PER_DAY));
    code.extend([0xc5, 0xf2, 0x59, 0x08]); // vmulss xmm1, xmm1, [rax]
    code.extend([0xc5, 0xfa, 0x58, 0xc1]); // vaddss xmm0, xmm0, xmm1
    code.extend(mov_rax(base + EVAL_AT_HOURS));
    code.extend([0xff, 0xe0]); // jmp rax
    code
}

/// The prologue of [`hold_stub`] and its unwind codes: push rsi, rdi, rbx; sub rsp, 20h.
const HOLD_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20];
const HOLD_UNWIND: [u8; 12] = [
    0x01, 0x07, 0x04, 0x00, // version 1, prologue 7 bytes, 4 codes, no frame register
    0x07, 0x32, // at 7: alloc 0x20
    0x03, 0x30, // at 3: push rbx
    0x02, 0x70, // at 2: push rdi
    0x01, 0x60, // at 1: push rsi
];

/// Stands in for +0x30136a0 `(rcx date-time out, rdx time)`: the same steps, with the date of
/// the clock shifted as the hold's expiry shifts it (into `shifted`, which the compare after the
/// call then reads in place of the clock). Returns rcx, as the title's does.
fn hold_stub(base: usize, shifted: usize) -> Vec<u8> {
    let call = |code: &mut Vec<u8>, to: usize| {
        code.extend(mov_rax(base + to));
        code.extend([0xff, 0xd0]); // call rax
    };
    let mut code = HOLD_PROLOGUE.to_vec();
    code.extend([0x48, 0x89, 0xcf]); // mov rdi, rcx
    code.extend([0x48, 0x89, 0xd6]); // mov rsi, rdx
    code.extend([0x48, 0xbb]); // mov rbx, shifted
    code.extend((shifted as u64).to_le_bytes());
    code.extend(mov_rax(base + CLOCK));
    code.extend([0xc5, 0xfc, 0x10, 0x00]); // vmovups ymm0, [rax]
    code.extend([0xc5, 0xfc, 0x11, 0x03]); // vmovups [rbx], ymm0
    code.extend([0xc5, 0xf8, 0x77]); // vzeroupper
    code.extend([0x48, 0x89, 0xd9]); // mov rcx, rbx
    code.extend(mov_rax(base + DAY_OFFSET));
    code.extend([0x8b, 0x10]); // mov edx, [rax]
    call(&mut code, ADD_DAYS);
    code.extend(mov_rax(base + TIME_OFFSET));
    code.extend([0xc5, 0xfa, 0x10, 0x00]); // vmovss xmm0, [rax]
    code.extend(mov_rax(base + SECONDS_PER_DAY));
    code.extend([0xc5, 0xfa, 0x59, 0x00]); // vmulss xmm0, xmm0, [rax]
    code.extend([0xc5, 0xfa, 0x2c, 0xd0]); // vcvttss2si edx, xmm0
    code.extend([0x48, 0x89, 0xd9]); // mov rcx, rbx
    call(&mut code, ADD_SECONDS);
    code.extend([0x48, 0x89, 0xf9]); // mov rcx, rdi
    call(&mut code, DATE_INIT);
    code.extend([0x48, 0x8d, 0x4f, 0x10]); // lea rcx, [rdi+10h]
    call(&mut code, TIME_INIT);
    code.extend([0x48, 0x89, 0xf9]); // mov rcx, rdi
    code.extend([0x8b, 0x53, 0x04]); // mov edx, [rbx+4]
    code.extend([0x44, 0x8b, 0x43, 0x08]); // mov r8d, [rbx+8]
    code.extend([0x44, 0x8b, 0x4b, 0x0c]); // mov r9d, [rbx+0ch]
    call(&mut code, SET_DATE);
    code.extend([0x48, 0x8d, 0x4f, 0x10]); // lea rcx, [rdi+10h]
    code.extend([0x48, 0x89, 0xf2]); // mov rdx, rsi
    call(&mut code, SET_TIME);
    code.extend([0x48, 0x89, 0xf8]); // mov rax, rdi
    code.extend([0x48, 0x83, 0xc4, 0x20]); // add rsp, 20h
    code.extend([0x5b, 0x5f, 0x5e, 0xc3]); // pop rbx; pop rdi; pop rsi; ret
    code
}

/// [`hold_stub`]'s code, its unwind info and the one `RUNTIME_FUNCTION` naming both, relative to
/// the start: the bytes, and where the entry is.
fn with_unwind(code: Vec<u8>) -> (Vec<u8>, usize) {
    let info = code.len().next_multiple_of(4);
    let entry = info + HOLD_UNWIND.len();
    let mut out = code.clone();
    out.resize(info, 0xcc);
    out.extend(HOLD_UNWIND);
    for field in [0, code.len() as u32, info as u32] {
        out.extend(field.to_le_bytes());
    }
    (out, entry)
}

/// `E9`/`E8` and a 32-bit displacement at `at` to `to`, if it reaches.
fn rel(op: u8, at: usize, to: usize) -> Option<[u8; 5]> {
    let d = i32::try_from(to as i64 - (at as i64 + 5)).ok()?;
    let [a, b, c, e] = d.to_le_bytes();
    Some([op, a, b, c, e])
}

/// A RIP-relative field ending at `next` that names `to`, if it reaches.
fn rel32(next: usize, to: usize) -> Option<[u8; 4]> {
    Some(i32::try_from(to as i64 - next as i64).ok()?.to_le_bytes())
}

/// `bytes` placed as code (read-execute) in memory of ours that a 32-bit displacement from `at`
/// reaches. Never freed.
fn place_code(at: usize, bytes: &[u8]) -> Result<usize, &'static str> {
    let place = caipi_loader::near_data(at, bytes.len()).map_err(|_| "no memory near the title")?;
    // SAFETY: a fresh writable allocation of ours, at least `bytes.len()` long; made read-execute
    // once written.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), place as *mut u8, bytes.len());
        let mut was = 0u32;
        if VirtualProtect(place as *const _, bytes.len(), PAGE_EXECUTE_READ, &mut was) == 0 {
            return Err("the system would not make a stub executable");
        }
        FlushInstructionCache(GetCurrentProcess(), place as *const _, bytes.len());
    }
    Ok(place)
}

/// Whether the title's bytes at `base + site.at` are `site.bytes`.
///
/// # Safety
/// The retail image is mapped at `base`.
unsafe fn matches(base: usize, site: &Site) -> bool {
    // SAFETY: the caller's promise; every site is inside the retail image.
    unsafe { std::slice::from_raw_parts((base + site.at) as *const u8, site.bytes.len()) == site.bytes }
}

/// Writes `code` over the first `code.len()` bytes of `site`.
///
/// # Safety
/// As [`apply`]'s, with the site's bytes compared.
unsafe fn write(base: usize, site: &Site, code: &[u8]) -> bool {
    let old = &site.bytes[..code.len().min(site.bytes.len())];
    if old.len() != code.len() {
        tracing::warn!("weather: {} at +{:#x}: replacement longer than the site", site.what, site.at);
        return false;
    }
    // SAFETY: the caller's promise.
    match unsafe { caipi_loader::patch(base + site.at, old, code) } {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("weather: {} at +{:#x} not written: {e}", site.what, site.at);
            false
        }
    }
}

/// Fixes the title's weather when `CAIPI_WEATHER_FIX` is on: every place or, where the title's
/// bytes differ in one, none.
///
/// # Safety
/// The retail image (`blake3_hex` names it) is mapped at `base` and no title thread runs yet.
pub unsafe fn apply(blake3_hex: &str, base: usize) {
    if !caipi_core::switch::on("CAIPI_WEATHER_FIX") {
        return;
    }
    if blake3_hex != crate::hooks::RETAIL_BUILD {
        tracing::warn!("weather: CAIPI_WEATHER_FIX needs the retail build; not fixed");
        return;
    }
    // SAFETY: the caller's promise.
    if let Some(site) = SITES.iter().find(|s| !unsafe { matches(base, s) }) {
        tracing::warn!(
            "weather: NOT fixed, the title's bytes at +{:#x} ({}) are not the ones expected",
            site.at,
            site.what
        );
        return;
    }
    // SAFETY: the caller's promise; the bytes were compared above.
    if let Err(why) = unsafe { redirect(base) } {
        tracing::warn!("weather: NOT fixed, {why}");
        return;
    }
    // SAFETY: as above.
    let mut done = unsafe { write(base, &PREV_DAY, PREV_DAY_FIXED) && write(base, &CLEAR, CLEAR_FIXED) };
    // SAFETY: as above.
    if unsafe { write(base, &SCALED_BLEND, SCALED_BLEND_FIXED) } {
        // SAFETY: as above.
        done &= unsafe { write(base, &BLEND, BLEND_FIXED) };
    } else {
        done = false;
    }
    tracing::info!(all = done, "weather: the title's weather fixed (CAIPI_WEATHER_FIX, 9 places)");
    println!("weather        title's weather release fixed (CAIPI_WEATHER_FIX){}", if done { "" } else { ", partly" });
}

/// Places the stubs and points the title's calls at them.
///
/// # Safety
/// As [`apply`]'s, with every site's bytes compared.
unsafe fn redirect(base: usize) -> Result<(), &'static str> {
    let reach = |op, at, to| rel(op, at, to).ok_or("out of reach");
    let hold_at = base + HOLD.at;
    let shifted = caipi_loader::near_data(hold_at + HOLD_LEA, 32).map_err(|_| "no memory near the title")?;
    let (hold, entry) = with_unwind(hold_stub(base, shifted));
    let hold_code = place_code(hold_at + HOLD_CALL, &hold)?;
    let probe = place_code(base + PROBES[0].at, &probe_stub(base))?;
    let look = place_code(base + NOW_CHECK.at, &look_stub(base))?;
    let tick_at = base + OVERRIDE_TICK.at;
    let tick = place_code(tick_at, &override_tick_stub(base))?;

    let mut held = HOLD.bytes.to_vec();
    held[HOLD_CALL..HOLD_CALL + 5].copy_from_slice(&reach(0xe8, hold_at + HOLD_CALL, hold_code)?);
    let clock = rel32(hold_at + HOLD_LEA + 7, shifted).ok_or("out of reach")?;
    held[HOLD_LEA + 3..HOLD_LEA + 7].copy_from_slice(&clock);
    let mut writes: Vec<(&Site, Vec<u8>)> = vec![(&HOLD, held)];
    for site in &PROBES {
        let mut code = site.bytes.to_vec();
        code[3..8].copy_from_slice(&reach(0xe8, base + site.at + 3, probe)?);
        writes.push((site, code));
    }
    writes.push((&NOW_CHECK, reach(0xe8, base + NOW_CHECK.at, look)?.to_vec()));
    let mut ticked = reach(0xe9, tick_at, tick)?.to_vec();
    ticked.extend([0x0f, 0x1f, 0x84, 0, 0, 0, 0, 0]); // nop (never run: the stub jumps back past it)
    if ticked.len() != OVERRIDE_TICK.bytes.len() {
        return Err("the countdown's jump does not fill its site");
    }
    writes.push((&OVERRIDE_TICK, ticked));

    // SAFETY: the entry and its unwind info sit in the stub's memory, read-execute and never
    // freed; the addresses in it are relative to the stub's start.
    if !unsafe { RtlAddFunctionTable((hold_code + entry) as *const _, 1, hold_code as u64) } {
        return Err("its stub's unwind entry was refused");
    }
    for (site, code) in writes {
        // SAFETY: the caller's promise.
        if !unsafe { write(base, site, &code) } {
            return Err("a call could not be redirected");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_code_fills_its_sites() {
        assert_eq!(PREV_DAY_FIXED.len(), PREV_DAY.bytes.len());
        assert_eq!(CLEAR_FIXED.len(), CLEAR.bytes.len());
        assert_eq!(BLEND_FIXED.len(), BLEND.bytes.len());
        assert_eq!(SCALED_BLEND_FIXED.len(), SCALED_BLEND.bytes.len());
    }

    /// `CAIPI_RAIN_FIX` (`crate::rain`) detours the weather update by its first bytes, after
    /// [`apply`] has written: both can be on only while no place here is among those bytes.
    #[test]
    fn no_place_is_in_the_rain_fix_s_detour() {
        let update = caipi_game::hooks::hooks(crate::hooks::RETAIL_BUILD).unwrap().weather.unwrap().update_dynamic;
        for site in SITES {
            let after = site.at >= update.rva + update.entry.len();
            assert!(after || site.at + site.bytes.len() <= update.rva, "{}", site.what);
        }
    }

    #[test]
    fn the_countdown_stub_jumps_back_after_its_site() {
        let stub = override_tick_stub(0x1_4000_0000);
        let back = u64::from_le_bytes(stub[stub.len() - 8..].try_into().unwrap());
        assert_eq!(back as usize, 0x1_4000_0000 + 0x237_1b9d);
    }

    #[test]
    fn the_hold_stub_s_unwind_entry_names_its_code() {
        let code = hold_stub(0x1_4000_0000, 0x1_3000_0000);
        let len = code.len();
        let (out, entry) = with_unwind(code);
        let field = |i: usize| u32::from_le_bytes(out[entry + 4 * i..entry + 4 * i + 4].try_into().unwrap());
        assert_eq!((field(0), field(1)), (0, len as u32));
        assert_eq!(&out[field(2) as usize..field(2) as usize + HOLD_UNWIND.len()], &HOLD_UNWIND);
    }
}
