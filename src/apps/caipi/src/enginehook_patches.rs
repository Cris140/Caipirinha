//! Byte-verified direct engine patches ported from EngineHook v3.1 (GPL-3.0-or-later)
//! for the retail Xbox Series build (`b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93`).
//!
//! Every patch verifies the exact expected instruction bytes in the mapped image before writing
//! a single byte, and silently leaves the code untouched on any mismatch or build difference.
//!
//! Opt-out environment switches (all ON by default):
//! - `CAIPI_BATCH_LIST_FILL=0`: keep the title's `vpmaskmovd` batch-list fill loop (42 uops/iter on AMD Zen).
//! - `CAIPI_SOUND_FLAGS=0`: keep the title's AMD-only `insertq` sound flag reads.
//! - `CAIPI_TITLE_FIXES=0`: skip the inline anti-crash title fixes (`event_pool`, `full_pool`, `slow_frames`, `free_node_check`).

const RETAIL_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

fn opt_out(key: &str) -> bool {
    std::env::var(key).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Checks that `base + rva` currently holds `expected`.
///
/// # Safety
/// `base + rva .. base + rva + expected.len()` must be readable inside the mapped title image.
unsafe fn matches_at(base: usize, rva: usize, expected: &[u8]) -> bool {
    // SAFETY: caller guarantees mapped readable title memory.
    let live = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
    live == expected
}

/// Installs all inline EngineHook CPU optimizations and anti-crash title fixes on the verified retail image.
///
/// # Safety
/// `base` is the mapped title image and no title thread has started yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BLAKE3) {
        return;
    }
    if !opt_out("CAIPI_BATCH_LIST_FILL") {
        // SAFETY: verified retail image before title start.
        unsafe { install_batch_list_fill(base) };
    }
    if !opt_out("CAIPI_SOUND_FLAGS") {
        // SAFETY: verified retail image before title start.
        unsafe { install_sound_flags(base) };
    }
    if !opt_out("CAIPI_TITLE_FIXES") {
        // SAFETY: verified retail image before title start.
        unsafe { install_inline_title_fixes(base) };
    }
}

/// `policy/batch-list-fill`: replaces the title's `vpmaskmovd` batch-list fill loop (42 micro-ops per
/// store on AMD Zen CPUs writing to ReBAR/VRAM) with plain `vmovdqu` (8 lanes) + `vmovd` (tail) stores.
/// Zero hook overhead — runs entirely inline in the original loop's bytes.
unsafe fn install_batch_list_fill(base: usize) {
    const SETUP_RVA: usize = 0x25d_8888;
    const SETUP_BYTES: [u8; 58] = [
        0x44, 0x89, 0xe1, 0xc5, 0xfe, 0x6f, 0x7c, 0x24, 0x70, 0xc4, 0xe2, 0x7d, 0x22, 0x25, 0x66,
        0xaf, 0x96, 0x03, 0xc4, 0xe2, 0x7d, 0x22, 0x2d, 0x61, 0xaf, 0x96, 0x03, 0xc4, 0x41, 0x3d,
        0x76, 0xc0, 0x4c, 0x8d, 0x41, 0xff, 0x48, 0x8d, 0x51, 0x07, 0xc4, 0xc1, 0xf9, 0x6e, 0xc0,
        0x48, 0x83, 0xe2, 0xf8, 0xc4, 0xe2, 0x7d, 0x59, 0xc8, 0xc5, 0xf9, 0x6e, 0xc0,
    ];
    const LOOP_RVA: usize = 0x25d_88c2;
    const LOOP_BYTES: [u8; 61] = [
        0x31, 0xc0, 0xc4, 0xe2, 0x7d, 0x58, 0xc0, 0xc5, 0xf5, 0xef, 0xcf, 0xc4, 0xe1, 0xf9, 0x6e,
        0xd0, 0xc4, 0xe2, 0x7d, 0x59, 0xd2, 0xc5, 0xed, 0xeb, 0xdc, 0xc5, 0xed, 0xeb, 0xd5, 0xc5,
        0xed, 0xef, 0xd7, 0xc5, 0xe5, 0xef, 0xdf, 0xc4, 0xe2, 0x6d, 0x37, 0xd1, 0xc4, 0xe2, 0x65,
        0x37, 0xd9, 0xc5, 0xe5, 0x6b, 0xd2, 0xc5, 0xbd, 0xef, 0xd2, 0xc4, 0xe3, 0x7d, 0x39, 0xd3,
        0x01,
    ];
    const LOOP_END_RVA: usize = 0x25d_88ff;
    const LOOP_END_BYTES: [u8; 38] = [
        0xc5, 0xe9, 0x6b, 0xd3, 0xc5, 0xf9, 0x70, 0xd2, 0xd8, 0xc4, 0xe2, 0x7d, 0x33, 0xd2, 0xc5,
        0xed, 0x72, 0xf2, 0x1f, 0xc4, 0xc2, 0x6d, 0x8e, 0x04, 0x86, 0x48, 0x83, 0xc0, 0x08, 0x48,
        0x39, 0xc2, 0x75, 0xac, 0xeb, 0x02, 0x31, 0xc9,
    ];
    const WRITTEN: usize = 50;
    const PLAIN: [u8; 45] = [
        0x48, 0x89, 0xCA, // mov rdx, rcx
        0x48, 0x83, 0xE2, 0xF8, // and rdx, -8
        0x74, 0x0F, // je the_rest
        0xC4, 0xC1, 0x7E, 0x7F, 0x04, 0x86, // eight: vmovdqu [r14+rax*4], ymm0
        0x48, 0x83, 0xC0, 0x08, // add rax, 8
        0x48, 0x39, 0xD0, // cmp rax, rdx
        0x75, 0xF1, // jne eight
        0x48, 0x39, 0xC8, // the_rest: cmp rax, rcx
        0x74, 0x3B, // je the_end
        0xC4, 0xC1, 0x79, 0x7E, 0x04, 0x86, // one: vmovd [r14+rax*4], xmm0
        0x48, 0xFF, 0xC0, // inc rax
        0x48, 0x39, 0xC8, // cmp rax, rcx
        0x75, 0xF2, // jne one
        0xEB, 0x2B, // jmp the_end
    ];

    // SAFETY: mapped title image; check all three contiguous spans before writing.
    unsafe {
        if !matches_at(base, SETUP_RVA, &SETUP_BYTES)
            || !matches_at(base, LOOP_RVA, &LOOP_BYTES)
            || !matches_at(base, LOOP_END_RVA, &LOOP_END_BYTES)
        {
            tracing::warn!("enginehook: batch-list-fill bytes mismatch, skipped");
            return;
        }
        let before = LOOP_BYTES.len() - WRITTEN;
        let mut replacement = [0xCCu8; WRITTEN];
        replacement[..PLAIN.len()].copy_from_slice(&PLAIN);
        match caipi_loader::patch(base + LOOP_RVA + before, &LOOP_BYTES[before..], &replacement) {
            Ok(()) => tracing::info!("enginehook: batch-list-fill installed (plain AVX2 stores)"),
            Err(e) => tracing::warn!(%e, "enginehook: batch-list-fill patch failed"),
        }
    }
}

/// `policy/sound-flags`: replaces AMD-only `insertq xmm0, xmm0, 8, 8` (which faults repeatedly
/// on Intel CPUs because the two sites straddle 16-byte patch blocks) with `vpunpcklbw xmm0, xmm0, xmm0; nop2`.
unsafe fn install_sound_flags(base: usize) {
    const WHOLE_RVA: usize = 0x43d_440e;
    const WHOLE_BYTES: [u8; 19] = [
        0xf2, 0x0f, 0x78, 0xc0, 0x08, 0x08, 0xc5, 0xf9, 0xdb, 0x0d, 0xd4, 0x90, 0xda, 0x01, 0xc5,
        0xf9, 0x6e, 0x47, 0x0a,
    ];
    const PART_RVA: usize = 0x43d_491b;
    const PART_BYTES: [u8; 19] = [
        0xf2, 0x0f, 0x78, 0xc0, 0x08, 0x08, 0xc5, 0xf9, 0xdb, 0x0d, 0xc7, 0x8b, 0xda, 0x01, 0xc5,
        0xf9, 0x6e, 0x47, 0x07,
    ];
    const MASK_RVA: usize = 0x617_d4f0;
    const MASK_BYTES: [u8; 16] = [0x02, 0x04, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    const TITLE_INSN: [u8; 6] = [0xF2, 0x0F, 0x78, 0xC0, 0x08, 0x08];
    const PLAIN_INSN: [u8; 6] = [0xC5, 0xF9, 0x60, 0xC0, 0x66, 0x90];

    // SAFETY: mapped title image; verify both instructions and their shared mask before writing.
    unsafe {
        if !matches_at(base, WHOLE_RVA, &WHOLE_BYTES)
            || !matches_at(base, PART_RVA, &PART_BYTES)
            || !matches_at(base, MASK_RVA, &MASK_BYTES)
        {
            tracing::warn!("enginehook: sound-flags bytes mismatch, skipped");
            return;
        }
        let r1 = caipi_loader::patch(base + WHOLE_RVA, &TITLE_INSN, &PLAIN_INSN);
        let r2 = caipi_loader::patch(base + PART_RVA, &TITLE_INSN, &PLAIN_INSN);
        match (r1, r2) {
            (Ok(()), Ok(())) => tracing::info!("enginehook: sound-flags installed (insertq -> vpunpcklbw)"),
            (e1, e2) => tracing::warn!(?e1, ?e2, "enginehook: sound-flags patch failed"),
        }
    }
}

/// Inline byte-verified anti-crash title fixes from EngineHook `policy/title-fixes`.
unsafe fn install_inline_title_fixes(base: usize) {
    struct FixPatch {
        name: &'static str,
        rva: usize,
        from: &'static [u8],
        to: &'static [u8],
    }

    const PATCHES: &[FixPatch] = &[
        // Physics job pool uses all 40 events instead of wrapping at 32 (prevents crash/freeze in heavy scenes).
        FixPatch {
            name: "fix_event_pool",
            rva: 0x55d_43ac,
            from: &[0xba, 0xfe, 0xff, 0xff, 0xff, 0xd3, 0xc2, 0x48, 0x63, 0xd2],
            to: &[0x48, 0xc7, 0xc2, 0xfe, 0xff, 0xff, 0xff, 0x48, 0xd3, 0xc2],
        },
        // Full element pool skips new element instead of hitting int3 crash.
        FixPatch {
            name: "fix_full_pool",
            rva: 0xc3_263b,
            from: &[0x31, 0xff, 0xe9, 0xa6, 0x00, 0x00, 0x00, 0xcc, 0x31, 0xff],
            to: &[0x31, 0xff, 0xe9, 0xa6, 0x00, 0x00, 0x00, 0xeb, 0xf7, 0xff],
        },
        // Several slow frames in a row do not hit int3 crash breakpoint.
        FixPatch {
            name: "fix_slow_frames",
            rva: 0x227_9da5,
            from: &[0xf6, 0xc3, 0x01, 0x74, 0x97, 0xcc, 0xeb, 0x94],
            to: &[0xf6, 0xc3, 0x01, 0x74, 0x97, 0x90, 0xeb, 0x94],
        },
        // 16-bit range allocator free-node test rejects -1 sentinel link (jbe instead of je).
        FixPatch {
            name: "fix_vehicle_buffers_free_node",
            rva: 0xad_52db,
            from: &[0x66, 0x39, 0x0d, 0x4e, 0x9d, 0x5b, 0x08, 0x74, 0x0a],
            to: &[0x66, 0x39, 0x0d, 0x4e, 0x9d, 0x5b, 0x08, 0x76, 0x0a],
        },
    ];

    let mut applied = Vec::new();
    for p in PATCHES {
        // SAFETY: mapped title image; exact expected bytes checked by `caipi_loader::patch`.
        match unsafe { caipi_loader::patch(base + p.rva, p.from, p.to) } {
            Ok(()) => applied.push(p.name),
            Err(e) => tracing::debug!(fix = p.name, %e, "enginehook: inline title fix skipped"),
        }
    }
    if !applied.is_empty() {
        tracing::info!(fixes = ?applied, "enginehook: inline anti-crash title fixes installed");
    }
}
