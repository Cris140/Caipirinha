//! What six loops of the title read next, asked for ahead: five with the
//! `prefetch` part of the pack of processor savings (`CAIPI_CPU_PACK`, off
//! unless set), the sixth (`marks`) with the title's jobs done by code of
//! ours (`CAIPI_TITLE_TASKS`).
//!
//! Each loop walks a list or a tree whose items lie anywhere in memory, and
//! waits for each item when it gets to it. A stub called from the loop
//! ([`caipi_loader::call_stub`]) does the instructions the call covers and
//! hints the lines the next items will need. The stubs are placed once,
//! before the title runs, and never written again; each tests the pack's
//! byte ([`caipi_gpu::pack::prefetch_flag`]) and with it 0 does only the
//! instructions it stands for, so the pack turns on and off with no code
//! changed.
//!
//! A hint of a bad address does nothing, a load of one ends the title. So a
//! stub loads only what the loop itself loads in the same phase, under the
//! loop's own tests (the end of the list, the entry's valid bit), and every
//! other address is only hinted. What each stub relies on is written at its
//! code and compared with the image ([`Site::guards`]).
//!
//! No stub calls, writes the stack or moves RSP, so a walk of a thread
//! caught in one reads it as a leaf, as it does the title's own leaves. The
//! registers a stub changes, and the flags, are dead where it returns: a
//! data-flow pass over each function shows it (12/22), with a call taken to
//! read its four argument registers and to lose the volatile ones.

use caipi_gpu::pack::{self, Part};

use crate::title_opt::{TITLE_IMAGE_BLAKE3, verify_image_spans};

/// Stands in a stub for the address of the pack's byte, until [`filled`].
const FLAG: u64 = 0x5f1a_6b7e_93c4_d201;
/// Stands in the stub of the nodes for the address of [`BASES_RVA`].
const BASES: u64 = 0x5f1a_6b7e_93c4_d202;

/// The two bases the title's 31-bit links count from: this one, and the one
/// for links with the sign bit set, [`HIGH_BASE`] after it.
const BASES_RVA: usize = 0x09fe_5f78;
const HIGH_BASE: usize = 0x09fe_64f0 - BASES_RVA;

/// How far ahead the stub of the list looks.
const LIST_AHEAD: usize = 4;
/// How far ahead the stub of the marks looks.
const MARKS_AHEAD: usize = 6;

/// Declares a stub: a name in Rust, the names of its first byte and of the
/// one after its last, and its code.
macro_rules! stub {
    ($name:ident, $begin:ident, $end:ident, $code:literal $(, $key:ident = $value:expr)* $(,)?) => {
        core::arch::global_asm!(
            concat!(
                ".text\n.globl ", stringify!($begin), "\n.globl ", stringify!($end), "\n",
                stringify!($begin), ":\n", $code, "\n", stringify!($end), ":\n",
            ),
            $($key = const $value,)*
        );

        fn $name() -> &'static [u8] {
            unsafe extern "C" {
                static $begin: u8;
                static $end: u8;
            }
            let (begin, end) = (&raw const $begin, &raw const $end);
            // SAFETY: both symbols delimit the single immutable assembly routine above.
            unsafe { std::slice::from_raw_parts(begin, end.addr() - begin.addr()) }
        }
    };
}

// The scene's entities, in lists of 32-byte entries `{entity, .., flags at
// 0xc}`. RSI is the entry at hand and RDI the end of the batch. The title
// hints the entities themselves four at a time; what is still waited for is
// what they point to: `[entity + 0x20]`, `[entity + 0x28]` and
// `[entity + 0x80]`, each read at an offset. The next entry is read only
// before the batch's end, and its entity only with bit 0 of its flags set and
// not null, the loop's own tests. The title reads `entity + 0x94` of every
// such entity, so all three fields are mapped. One entry ahead and no more:
// the entry after may be one the title has not hinted yet.
//
// CALL takes eight bytes of stack: `[rsp + 0x43]` is `[rsp + 0x4b]` here.
stub!(
    entities,
    caipi_prefetch_entities_begin,
    caipi_prefetch_entities_end,
    r"
    mov r8, {flag}
    cmp byte ptr [r8], 0
    je 2f
    lea r8, [rsi + 0x20]
    cmp r8, rdi
    jae 2f
    test byte ptr [r8 + 0xc], 1
    je 2f
    mov r9, [r8]
    test r9, r9
    je 2f
    mov r8, [r9 + 0x20]
    mov r10, [r9 + 0x28]
    mov r11, [r9 + 0x80]
    prefetcht0 byte ptr [r8 + 0x84]
    prefetcht0 byte ptr [r10 + 0x138]
    prefetcht0 byte ptr [r11 + 0x91]
2:
    mov al, [rsp + 0x4b]
    mov ecx, r15d
    ret
    ",
    flag = FLAG,
);

// The nodes of a character's motion tree. R15 is the node the title enters,
// alive: the first instruction, the title's own, counts a reference to it.
// Its links to its child (0x18) and its sibling (0x1c) are 31-bit distances
// from one of two bases, chosen by their sign bit, and the title reads 0x10
// of where they lead; both are only hinted, a null one as the base itself.
// `[node + 0x30]` is its first observer, there when one of the bits 0x38 of
// `[node + 0x16]` is set: the bits the title tests before it reads it.
stub!(
    nodes,
    caipi_prefetch_nodes_begin,
    caipi_prefetch_nodes_end,
    r"
    inc word ptr [r15 + 0xa]
    mov rax, {flag}
    cmp byte ptr [rax], 0
    je 2f
    mov rax, {bases}
    mov r10, [rax]
    mov r11, [rax + {high}]
    mov ecx, [r15 + 0x1c]
    mov edx, [r15 + 0x18]
    test ecx, ecx
    mov rax, r10
    cmovs rax, r11
    and ecx, 0x7fffffff
    prefetcht0 byte ptr [rax + rcx + 0x10]
    test edx, edx
    cmovs r10, r11
    and edx, 0x7fffffff
    prefetcht0 byte ptr [r10 + rdx + 0x10]
    test byte ptr [r15 + 0x16], 0x38
    je 2f
    mov rcx, [r15 + 0x30]
    prefetcht0 byte ptr [rcx]
2:
    ret
    ",
    flag = FLAG,
    bases = BASES,
    high = HIGH_BASE,
);

// The visible entities whose draws are prepared, in the title's one list of
// 32-byte entries (RBX, inside the image). RAX is 32 times the index the
// thread took, and `[rsi + 4]` the index its part of the list ends at,
// written before the phase starts. An entry before that end is taken in this
// phase by this thread or another, which reads `[entity + 0x28]` and what it
// points to; so the next entry's may be read here, with bit 0 of its flags
// set. Of the one after it the entity is only hinted.
stub!(
    draws,
    caipi_prefetch_draws_begin,
    caipi_prefetch_draws_end,
    r"
    mov r9, {flag}
    cmp byte ptr [r9], 0
    je 3f
    mov r9d, [rsi + 4]
    mov r10, rax
    shr r10, 5
    sub r9d, r10d
    cmp r9d, 1
    jle 3f
    test byte ptr [rbx + rax + 0x2c], 1
    je 2f
    mov r10, [rbx + rax + 0x20]
    test r10, r10
    je 2f
    mov r10, [r10 + 0x28]
    prefetcht0 byte ptr [r10]
    prefetcht0 byte ptr [r10 + 0x33d]
2:
    cmp r9d, 2
    jle 3f
    test byte ptr [rbx + rax + 0x4c], 1
    je 3f
    mov r10, [rbx + rax + 0x40]
    prefetcht0 byte ptr [r10 + 0x28]
3:
    add rax, rbx
    mov r8d, edi
    ret
    ",
    flag = FLAG,
);

// Pairs of nodes of two trees of boxes, on a stack. The title has just read
// the second children (R8, RDX) and the covered instructions read the first
// (R9, R10); it is about to push the four pairs they make. The four nodes
// are only hinted.
stub!(
    pairs,
    caipi_prefetch_pairs_begin,
    caipi_prefetch_pairs_end,
    r"
    mov r11, {flag}
    mov r9, [rbx + 0x30]
    mov r10, [rdi + 0x30]
    cmp byte ptr [r11], 0
    je 2f
    prefetcht0 byte ptr [r8]
    prefetcht0 byte ptr [rdx]
    prefetcht0 byte ptr [r9]
    prefetcht0 byte ptr [r10]
2:
    ret
    ",
    flag = FLAG,
);

// A plain list of pointers, `[rsi + 0x4d0]`, at index R13 with EBX items
// left, this one included. The pointer some items ahead is read from the
// list only when that many are left; the item is only hinted, at the three
// lines the title reads of each.
stub!(
    list,
    caipi_prefetch_list_begin,
    caipi_prefetch_list_end,
    r"
    mov r10, {flag}
    mov rax, [rsi + 0x4d0]
    cmp byte ptr [r10], 0
    je 2f
    cmp ebx, {ahead}
    jbe 2f
    mov r10, [rax + r13*8 + {ahead_bytes}]
    prefetcht0 byte ptr [r10 + 0x30]
    prefetcht0 byte ptr [r10 + 0xb4]
    prefetcht0 byte ptr [r10 + 0xc8]
2:
    ret
    ",
    flag = FLAG,
    ahead = LIST_AHEAD,
    ahead_bytes = LIST_AHEAD * 8,
);

// The lines of the visible objects a job marks and asks for, 32 bytes each
// from RBP + R14 to RBP + R13: `{object, distance, flags, ..}`. The title
// hints nothing here and waits for the object at `[object + 0x90]`, which it
// writes, more than for all else in the loop (12/22: 63% of its own time). The
// pointer some lines ahead is read only when there is such a line; the object
// is only hinted, null or not. RAX and R8 are written by the title's next two
// instructions.
stub!(
    marks,
    caipi_prefetch_marks_begin,
    caipi_prefetch_marks_end,
    r"
    mov r12, [rbp + r14]
    mov rax, {flag}
    cmp byte ptr [rax], 0
    je 2f
    lea rax, [r14 + {ahead_bytes}]
    cmp rax, r13
    jae 2f
    mov r8, [rbp + rax]
    prefetcht0 byte ptr [r8]
    prefetcht0 byte ptr [r8 + 0x94]
    prefetcht0 byte ptr [r8 + 0xb3]
2:
    ret
    ",
    flag = FLAG,
    ahead_bytes = MARKS_AHEAD * 0x20,
);

/// A place in the title a stub is called from.
struct Site {
    name: &'static str,
    /// What turns it on: the pack's own part, or the title's jobs.
    part: Part,
    rva: usize,
    /// The whole instructions the call covers, which the stub does.
    old: &'static [u8],
    /// Code around the site the stub relies on.
    guards: &'static [(usize, &'static [u8])],
    stub: fn() -> &'static [u8],
}

const SITES: [Site; 6] = [
    Site {
        name: "entities",
        part: Part::Prefetch,
        rva: 0x0262_81b0,
        old: &[
            0x8a, 0x44, 0x24, 0x43, // mov al, [rsp + 0x43]
            0x44, 0x89, 0xf9, // mov ecx, r15d
        ],
        guards: &[
            // mov r14, [rsi]; test al, 1; sete al; test r14, r14; sete cl;
            // or cl, al; jne 0x262820a
            (0x0262_819e, &[
                0x4c, 0x8b, 0x36, 0xa8, 0x01, 0x0f, 0x94, 0xc0, 0x4d, 0x85, 0xf6, 0x0f, 0x94, 0xc1, 0x08, 0xc1,
                0x75, 0x5a,
            ]),
            // add rsi, 0x20; add r12, -0x20; add r13, 0x20; cmp rsi, rdi;
            // jne 0x262812c
            (0x0262_820a, &[
                0x48, 0x83, 0xc6, 0x20, 0x49, 0x83, 0xc4, 0xe0, 0x49, 0x83, 0xc5, 0x20, 0x48, 0x39, 0xfe, 0x0f,
                0x85, 0x0d, 0xff, 0xff, 0xff,
            ]),
        ],
        stub: entities,
    },
    Site {
        name: "nodes",
        part: Part::Prefetch,
        rva: 0x0011_1024,
        old: &[0x66, 0x41, 0xff, 0x47, 0x0a], // inc word [r15 + 0xa]
        guards: &[
            // The child: mov eax, [r14 + 0x18]; mov rdx, rax;
            // and rdx, 0x7fffffff; je; test eax, eax; mov rax, [high base];
            // mov rcx, [base]; mov r8, rcx; cmovs r8, rax;
            // lea r15, [r8 + rdx]; cmp [r8 + rdx + 0x10], r13b
            (0x0011_10b1, &[
                0x41, 0x8b, 0x46, 0x18, 0x48, 0x89, 0xc2, 0x48, 0x81, 0xe2, 0xff, 0xff, 0xff, 0x7f, 0x74, 0x57,
                0x85, 0xc0, 0x48, 0x8b, 0x05, 0x26, 0x54, 0xed, 0x09, 0x48, 0x8b, 0x0d, 0xa7, 0x4e, 0xed, 0x09,
                0x49, 0x89, 0xc8, 0x4c, 0x0f, 0x48, 0xc0, 0x4d, 0x8d, 0x3c, 0x10, 0x45, 0x38, 0x6c, 0x10, 0x10,
            ]),
            // The sibling: the same from [r14 + 0x1c].
            (0x0011_1181, &[
                0x41, 0x8b, 0x46, 0x1c, 0x45, 0x31, 0xff, 0x48, 0x89, 0xc2, 0x48, 0x81, 0xe2, 0xff, 0xff, 0xff,
                0x7f, 0x74, 0x3a, 0x85, 0xc0, 0x48, 0x8b, 0x05, 0x53, 0x53, 0xed, 0x09, 0x48, 0x8b, 0x0d, 0xd4,
                0x4d, 0xed, 0x09, 0x49, 0x89, 0xc8, 0x4c, 0x0f, 0x48, 0xc0, 0x4d, 0x8d, 0x3c, 0x10, 0x45, 0x38,
                0x6c, 0x10, 0x10,
            ]),
            // The observers: test bl, 0x10, then mov rcx, [r14 + 0x30];
            // test rcx, rcx
            (0x0011_11df, &[0xf6, 0xc3, 0x10]),
            (0x0011_1215, &[0x49, 0x8b, 0x4e, 0x30, 0x48, 0x85, 0xc9]),
        ],
        stub: nodes,
    },
    Site {
        name: "draws",
        part: Part::Prefetch,
        rva: 0x04ee_aa18,
        old: &[
            0x48, 0x01, 0xd8, // add rax, rbx
            0x41, 0x89, 0xf8, // mov r8d, edi
        ],
        guards: &[
            // lock xadd [rsi], eax; cmp eax, [rsi + 4]; jae; mov eax, eax;
            // shl rax, 5; test byte [rbx + rax + 0xc], 1; je;
            // mov rdx, [rbx + rax]; mov rcx, [rdx + 0x28]
            (0x04ee_a9fa, &[
                0xf0, 0x0f, 0xc1, 0x06, 0x3b, 0x46, 0x04, 0x73, 0x58, 0x89, 0xc0, 0x48, 0xc1, 0xe0, 0x05, 0xf6,
                0x44, 0x03, 0x0c, 0x01, 0x74, 0x59, 0x48, 0x8b, 0x14, 0x03, 0x48, 0x8b, 0x4a, 0x28,
            ]),
            // mov r9, [rax + 0x10]; mov rax, [rcx]
            (0x04ee_aa1e, &[0x4c, 0x8b, 0x48, 0x10, 0x48, 0x8b, 0x01]),
        ],
        stub: draws,
    },
    Site {
        name: "pairs",
        part: Part::Prefetch,
        rva: 0x0559_a137,
        old: &[
            0x4c, 0x8b, 0x4b, 0x30, // mov r9, [rbx + 0x30]
            0x4c, 0x8b, 0x57, 0x30, // mov r10, [rdi + 0x30]
        ],
        guards: &[
            // mov r8, [rdi + 0x38]; mov rdx, [rbx + 0x38]; test r8, r8; je;
            // test rdx, rdx; je
            (0x0559_a11d, &[
                0x4c, 0x8b, 0x47, 0x38, 0x48, 0x8b, 0x53, 0x38, 0x4d, 0x85, 0xc0, 0x0f, 0x84, 0x62, 0xff, 0xff,
                0xff, 0x48, 0x85, 0xd2, 0x0f, 0x84, 0x3a, 0x01, 0x00, 0x00,
            ]),
            // mov r11d, eax; shl r11, 4
            (0x0559_a13f, &[0x41, 0x89, 0xc3, 0x49, 0xc1, 0xe3, 0x04]),
        ],
        stub: pairs,
    },
    Site {
        name: "list",
        part: Part::Prefetch,
        rva: 0x0227_a3b0,
        old: &[0x48, 0x8b, 0x86, 0xd0, 0x04, 0x00, 0x00], // mov rax, [rsi + 0x4d0]
        guards: &[
            // mov r14, [rax + r13*8]; cmp byte [r14 + 0x31], 0; js;
            // test byte [r14 + 0x35], 0x40; jne; mov eax, [r14 + 0xb4]
            (0x0227_a3b7, &[
                0x4e, 0x8b, 0x34, 0xe8, 0x41, 0x80, 0x7e, 0x31, 0x00, 0x0f, 0x88, 0x51, 0x01, 0x00, 0x00, 0x41,
                0xf6, 0x46, 0x35, 0x40, 0x0f, 0x85, 0x46, 0x01, 0x00, 0x00, 0x41, 0x8b, 0x86, 0xb4, 0x00, 0x00,
                0x00,
            ]),
            // inc r13; dec ebx; jne 0x227a3b0
            (0x0227_a517, &[0x49, 0xff, 0xc5, 0xff, 0xcb, 0x0f, 0x85, 0x8e, 0xfe, 0xff, 0xff]),
        ],
        stub: list,
    },
    Site {
        name: "marks",
        part: Part::TitleTasks,
        rva: 0x04f2_aca9,
        old: &[0x4e, 0x8b, 0x64, 0x35, 0x00], // mov r12, [rbp + r14]
        guards: &[
            // add r14, 0x20; cmp r13, r14; je; test byte [rbp + r14 + 0xc], 1; je
            (0x04f2_ac90, &[
                0x49, 0x83, 0xc6, 0x20, 0x4d, 0x39, 0xf5, 0x0f, 0x84, 0x90, 0x03, 0x00, 0x00, 0x42, 0xf6, 0x44,
                0x35, 0x0c, 0x01, 0x0f, 0x84, 0xe2, 0x03, 0x00, 0x00,
            ]),
            // mov rax, [rbp + r14 + 0x10]; mov r8, rax; shr r8, 8; test r8, rdi
            (0x04f2_acae, &[
                0x4a, 0x8b, 0x44, 0x35, 0x10, 0x49, 0x89, 0xc0, 0x49, 0xc1, 0xe8, 0x08, 0x49, 0x85, 0xf8,
            ]),
            // mov [r12 + 0x90], al; and byte [r12 + 0x94], 0xbf
            (0x04f2_acea, &[
                0x41, 0x88, 0x84, 0x24, 0x90, 0x00, 0x00, 0x00, 0x41, 0x80, 0xa4, 0x24, 0x94, 0x00, 0x00, 0x00,
                0xbf,
            ]),
        ],
        stub: marks,
    },
];

impl Site {
    /// Whether the image holds the code the stub was written for, at the
    /// site and around it.
    fn check(&self, base: usize, info: &caipi_pe::ImageInfo) -> Result<(), String> {
        for &(rva, expected) in std::iter::once(&(self.rva, self.old)).chain(self.guards) {
            if !info.sections.iter().any(|section| {
                section.characteristics & 0x2000_0000 != 0
                    && rva >= section.rva as usize
                    && rva + expected.len() <= section.rva as usize + section.virtual_size as usize
            }) {
                return Err(format!("{rva:#x} is outside the executable image"));
            }
            // SAFETY: checked executable section of the matching mapped image.
            let actual = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
            if actual != expected {
                return Err(format!("other code at {rva:#x}"));
            }
        }
        Ok(())
    }

    /// The bytes the call covers, for the search for branches into them.
    fn span(&self) -> (u64, u64) {
        (self.rva as u64, (self.rva + self.old.len()) as u64)
    }
}

/// `code` with the addresses in place of what stands for them.
fn filled(code: &[u8], flag: usize, bases: usize) -> Vec<u8> {
    let mut code = code.to_vec();
    for (hole, address) in [(FLAG, flag), (BASES, bases)] {
        while let Some(at) = code.windows(8).position(|w| w == hole.to_le_bytes()) {
            code[at..at + 8].copy_from_slice(&(address as u64).to_le_bytes());
        }
    }
    code
}

/// Whether the run asks for the site at any time.
fn asked(site: &Site) -> bool {
    if site.part == Part::TitleTasks { caipi_gpu::title_tasks::asked(site.name) } else { pack::asked(site.part) }
}

/// Places the stubs whose part was asked for. Call after every other hook is
/// placed and before any title thread runs.
pub fn install(blake3_hex: &str, base: usize, info: &caipi_pe::ImageInfo) {
    if !SITES.iter().any(asked) {
        return;
    }
    if blake3_hex != TITLE_IMAGE_BLAKE3 {
        tracing::warn!("prefetch in the title's loops: unknown title hash, none placed (CAIPI_CPU_PACK, CAIPI_TITLE_TASKS)");
        return;
    }
    let mut refused = Vec::new();
    let mut ready = Vec::new();
    for site in SITES.iter().filter(|site| asked(site)) {
        match site.check(base, info) {
            Ok(()) => ready.push(site),
            Err(e) => refused.push(format!("{} ({e})", site.name)),
        }
    }
    // One pass over the whole of the title's code for all of them.
    let mut spans: Vec<_> = ready.iter().map(|site| (site.span().0, site.span().1, None)).collect();
    if !ready.is_empty()
        && let Err(e) = verify_image_spans(base, info, &mut spans)
    {
        refused.extend(ready.drain(..).map(|site| format!("{} ({e})", site.name)));
    }
    let mut placed = Vec::new();
    for site in ready {
        let flag = if site.part == Part::TitleTasks { pack::title_tasks_flag() } else { pack::prefetch_flag() };
        let code = filled((site.stub)(), flag, base + BASES_RVA);
        // SAFETY: the title's hash, the covered instructions and the code
        // around them were compared, no branch enters the covered bytes but
        // at their first, and no title thread runs yet.
        match unsafe { caipi_loader::call_stub(base + site.rva, site.old, &code) } {
            Ok(()) => placed.push(site.name),
            Err(e) => refused.push(format!("{} ({e})", site.name)),
        }
    }
    tracing::info!(
        placed = placed.join(","),
        refused = refused.join("; "),
        "prefetch in the title's loops (CAIPI_CPU_PACK; marks: CAIPI_TITLE_TASKS)"
    );
}

/// Puts the stub of `name` in an image of a test's own, going by the byte at
/// `flag`.
#[cfg(test)]
pub(crate) fn place_for_test(name: &str, base: usize, info: &caipi_pe::ImageInfo, flag: usize) -> Result<(), String> {
    let site = SITES.iter().find(|site| site.name == name).ok_or("no such stub")?;
    site.check(base, info)?;
    let code = filled((site.stub)(), flag, base + BASES_RVA);
    // SAFETY: the code there was compared, and only the test runs it.
    unsafe { caipi_loader::call_stub(base + site.rva, site.old, &code) }.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::title_opt::{map_image_for_test, win32::*, x86};
    use std::ffi::c_void;

    /// `(offset, instruction)` of every instruction of `code`.
    fn decode_all(code: &[u8]) -> Vec<(usize, x86::Insn)> {
        let mut out = Vec::new();
        let mut pos = 0;
        while pos < code.len() {
            let ins = x86::decode(&code[pos..], pos as u64).expect("valid instruction");
            out.push((pos, ins));
            pos += ins.len;
        }
        out
    }

    /// `prefetcht0 m8` (`0F 18 /1`).
    fn is_hint(code: &[u8], (at, ins): &(usize, x86::Insn)) -> bool {
        ins.map == 1 && ins.opcode == 0x18 && (ins.modrm(&code[*at..]).unwrap() >> 3) & 7 == 1
    }

    fn site(name: &str) -> &'static Site {
        SITES.iter().find(|site| site.name == name).unwrap()
    }

    /// The registers a stub may leave otherwise than the title's own
    /// instructions do, by number (RAX is 0, R15 is 15).
    fn dead(name: &str) -> &'static [usize] {
        match name {
            "entities" => &[8, 9, 10, 11],
            "nodes" => &[0, 1, 2, 10, 11],
            "draws" => &[9, 10],
            "pairs" => &[11],
            "list" => &[10],
            "marks" => &[0, 8],
            _ => unreachable!(),
        }
    }

    /// The general registers by number, and what lies on the stack from RSP
    /// up before the call.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[repr(C)]
    struct Frame {
        regs: [u64; 16],
        stack: [u8; 0x80],
    }

    const RAX: usize = 0;
    const RCX: usize = 1;
    const RDX: usize = 2;
    const RBX: usize = 3;
    const RSI: usize = 6;
    const RDI: usize = 7;
    const RBP: usize = 5;
    const R8: usize = 8;
    const R14: usize = 14;
    const R13: usize = 13;
    const R15: usize = 15;

    // Loads every register but RSP from the frame, calls the code and puts
    // the registers and the stack back in the frame.
    core::arch::global_asm!(
        r"
        .text
        .globl caipi_prefetch_test_run
        .seh_proc caipi_prefetch_test_run
caipi_prefetch_test_run:
        push rbx
        .seh_pushreg rbx
        push rbp
        .seh_pushreg rbp
        push rdi
        .seh_pushreg rdi
        push rsi
        .seh_pushreg rsi
        push r12
        .seh_pushreg r12
        push r13
        .seh_pushreg r13
        push r14
        .seh_pushreg r14
        push r15
        .seh_pushreg r15
        sub rsp, 0xa8
        .seh_stackalloc 0xa8
        .seh_endprologue
        mov [rsp + 0x90], rcx
        mov [rsp + 0x98], rdx
        mov r15, rdx
        lea rsi, [rdx + 0x80]
        mov rdi, rsp
        mov ecx, 0x80
        rep movsb
        mov rax, [r15]
        mov rcx, [r15 + 0x08]
        mov rdx, [r15 + 0x10]
        mov rbx, [r15 + 0x18]
        mov rbp, [r15 + 0x28]
        mov rsi, [r15 + 0x30]
        mov rdi, [r15 + 0x38]
        mov r8, [r15 + 0x40]
        mov r9, [r15 + 0x48]
        mov r10, [r15 + 0x50]
        mov r11, [r15 + 0x58]
        mov r12, [r15 + 0x60]
        mov r13, [r15 + 0x68]
        mov r14, [r15 + 0x70]
        mov r15, [r15 + 0x78]
        call qword ptr [rsp + 0x90]
        mov [rsp + 0xa0], r15
        mov r15, [rsp + 0x98]
        mov [r15], rax
        mov [r15 + 0x08], rcx
        mov [r15 + 0x10], rdx
        mov [r15 + 0x18], rbx
        mov [r15 + 0x28], rbp
        mov [r15 + 0x30], rsi
        mov [r15 + 0x38], rdi
        mov [r15 + 0x40], r8
        mov [r15 + 0x48], r9
        mov [r15 + 0x50], r10
        mov [r15 + 0x58], r11
        mov [r15 + 0x60], r12
        mov [r15 + 0x68], r13
        mov [r15 + 0x70], r14
        mov rax, [rsp + 0xa0]
        mov [r15 + 0x78], rax
        mov rsi, rsp
        lea rdi, [r15 + 0x80]
        mov ecx, 0x80
        rep movsb
        add rsp, 0xa8
        pop r15
        pop r14
        pop r13
        pop r12
        pop rsi
        pop rdi
        pop rbp
        pop rbx
        ret
        .seh_endproc
        "
    );

    unsafe extern "system" {
        fn caipi_prefetch_test_run(entry: *const c_void, frame: &mut Frame);
    }

    /// The instructions a site covers and a `ret`, in a page of their own,
    /// with the call placed over them if there is a stub.
    struct Excerpt(*mut c_void);

    impl Excerpt {
        fn new(old: &[u8], stub: Option<&[u8]>) -> Self {
            let code = [old, &[0xc3]].concat();
            // SAFETY: private allocation for the short, complete excerpt.
            unsafe {
                let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
                assert!(!page.is_null());
                std::ptr::copy_nonoverlapping(code.as_ptr(), page.cast(), code.len());
                let mut previous = 0;
                assert_ne!(VirtualProtect(page, 4096, PAGE_EXECUTE_READ, &mut previous), 0);
                assert_ne!(FlushInstructionCache(GetCurrentProcess(), page, code.len()), 0);
                if let Some(stub) = stub {
                    caipi_loader::call_stub(page as usize, old, stub).unwrap();
                }
                Self(page)
            }
        }

        fn run(&self, frame: &Frame) -> Frame {
            let mut frame = *frame;
            // SAFETY: the excerpt reads and writes only the test's memory.
            unsafe { caipi_prefetch_test_run(self.0, &mut frame) };
            frame
        }
    }

    impl Drop for Excerpt {
        fn drop(&mut self) {
            // SAFETY: this allocation is exclusive and no call is in flight.
            unsafe { VirtualFree(self.0, 0, MEM_RELEASE) };
        }
    }

    /// Memory the stubs walk, by byte offset.
    #[derive(Clone)]
    struct Memory(Vec<u64>);

    impl Memory {
        fn new() -> Self {
            Self(vec![0; 0x1_0000 / 8])
        }
        fn at(&self, offset: usize) -> u64 {
            assert!(offset < self.0.len() * 8);
            self.0.as_ptr() as u64 + offset as u64
        }
        fn put(&mut self, offset: usize, bytes: &[u8]) {
            assert!(offset + bytes.len() <= self.0.len() * 8);
            // SAFETY: inside the vector, checked above.
            unsafe {
                let to = self.0.as_mut_ptr().cast::<u8>().add(offset);
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len());
            }
        }
        fn bytes(&self) -> Vec<u8> {
            self.0.iter().flat_map(|word| word.to_ne_bytes()).collect()
        }
    }

    /// A stub with every hint made a `dec` of the byte it names (`FE /1`
    /// takes the operand of `0F 18 /1`; the byte left over is a no-op), so
    /// that a test sees which bytes were hinted. No stub uses the flags of
    /// before a hint after it.
    fn observed(code: &[u8]) -> Vec<u8> {
        let mut out = code.to_vec();
        for (at, ins) in decode_all(code).iter().filter(|i| is_hint(code, i)) {
            let rex = usize::from(code[*at] & 0xf0 == 0x40);
            let mut new = code[*at..at + rex].to_vec();
            new.push(0xfe);
            new.extend_from_slice(&code[at + rex + 2..at + ins.len]);
            new.push(0x90);
            out[*at..at + ins.len].copy_from_slice(&new);
        }
        out
    }

    /// Runs a site's own instructions and its stub from `frame`, with the
    /// pack off and on, and checks that they leave the same registers (but
    /// the dead ones), stack and memory; then that the bytes hinted are
    /// `hints` with the pack on and none with it off. `memory` is as it was
    /// after.
    fn check(name: &str, memory: &mut Memory, frame: &Frame, bases: usize, hints: &[u64]) {
        let site = site(name);
        let flag = Box::new(std::sync::atomic::AtomicU8::new(0));
        let code = filled((site.stub)(), flag.as_ptr() as usize, bases);
        let before = memory.bytes();
        let mut expected = Excerpt::new(site.old, None).run(frame);
        let after = memory.bytes();
        let (stub, seen) = (Excerpt::new(site.old, Some(&code)), Excerpt::new(site.old, Some(&observed(&code))));
        for on in [0, 1] {
            flag.store(on, std::sync::atomic::Ordering::Relaxed);
            memory.put(0, &before);
            let mut got = stub.run(frame);
            for &reg in dead(name) {
                expected.regs[reg] = 0;
                got.regs[reg] = 0;
            }
            assert_eq!(got, expected, "{name}, pack {on}");
            assert_eq!(memory.bytes(), after, "{name}, pack {on}: memory");

            memory.put(0, &before);
            seen.run(frame);
            let mut changed: Vec<u64> = (0..after.len())
                .filter(|&at| memory.bytes_at(at) != after[at])
                .map(|at| memory.at(at))
                .collect();
            changed.sort_unstable();
            let mut hints = if on == 1 { hints.to_vec() } else { Vec::new() };
            hints.sort_unstable();
            assert_eq!(changed, hints, "{name}, pack {on}: hints");
        }
        memory.put(0, &before);
    }

    impl Memory {
        fn bytes_at(&self, offset: usize) -> u8 {
            self.0[offset / 8].to_ne_bytes()[offset % 8]
        }
    }

    /// Registers no two of which are alike, and a stack of as many values.
    fn frame() -> Frame {
        Frame {
            regs: std::array::from_fn(|i| 0x1111_2222_3333_4400 + i as u64),
            stack: std::array::from_fn(|i| 0x80 | i as u8),
        }
    }

    #[test]
    fn each_stub_is_the_code_written_here() {
        let assembled = SITES.map(|site| (site.name, hex((site.stub)())));
        assert_eq!(assembled, BYTES.map(|(name, bytes)| (name, bytes.to_owned())));
        for site in &SITES {
            let code = (site.stub)();
            let instructions = decode_all(code);
            let (last, ret) = instructions.last().unwrap();
            assert_eq!((ret.map, ret.opcode, last + ret.len), (0, 0xc3, code.len()));
            assert_eq!(instructions.iter().filter(|(_, i)| i.map == 0 && i.opcode == 0xc3).count(), 1);
            for (_, ins) in &instructions {
                if let Some(target) = ins.target {
                    assert!(instructions.iter().any(|(at, _)| *at as u64 == target), "a branch out of the stub");
                }
                assert!(!ins.vex, "no vector register");
            }
            let holes = |hole: u64| code.windows(8).filter(|w| *w == hole.to_le_bytes()).count();
            assert_eq!(holes(FLAG), 1);
            assert_eq!(holes(BASES), usize::from(site.name == "nodes"));
            let filled = filled(code, 0x1234, 0x5678);
            assert_eq!(filled.len(), code.len());
            assert_eq!(filled.windows(8).filter(|w| *w == 0x1234u64.to_le_bytes()).count(), 1);
            assert!((5..=8).contains(&site.old.len()));
        }
    }

    #[test]
    fn entities_hint_what_the_next_one_points_to() {
        const BATCH: usize = 4;
        for index in 0..BATCH {
            for valid in [false, true] {
                for null in [false, true] {
                    let mut memory = Memory::new();
                    let mut hints = Vec::new();
                    for i in 0..BATCH + 1 {
                        let entity = 0x1000 + i * 0x800;
                        let pointed = [entity + 0x100, entity + 0x200, entity + 0x400];
                        for (field, to) in [0x20, 0x28, 0x80].into_iter().zip(pointed) {
                            let to = memory.at(to);
                            memory.put(entity + field, &to.to_ne_bytes());
                        }
                        let next = i == index + 1;
                        let value = if next && null { 0 } else { memory.at(entity) };
                        memory.put(i * 0x20, &value.to_ne_bytes());
                        memory.put(i * 0x20 + 0xc, &[0x70 | u8::from(!next || valid)]);
                        if next && valid && !null && i < BATCH {
                            hints = [pointed[0] + 0x84, pointed[1] + 0x138, pointed[2] + 0x91]
                                .map(|at| memory.at(at))
                                .to_vec();
                        }
                    }
                    let mut frame = frame();
                    frame.regs[RSI] = memory.at(index * 0x20);
                    frame.regs[RDI] = memory.at(BATCH * 0x20);
                    check("entities", &mut memory, &frame, 0, &hints);
                }
            }
        }
    }

    #[test]
    fn nodes_hint_their_links_and_first_observer() {
        const HIGH: u32 = 1 << 31;
        let (bases, low, high, node) = (0x4000, 0x8000, 0xa000, 0x2000);
        for (child, sibling) in [(0x100, 0x200), (HIGH | 0x100, 0x200), (0x100, HIGH | 0x200), (HIGH | 0x40, HIGH | 0x80)] {
            for observed in [0u16, 0x07, 0x08, 0x10, 0x20, 0x40] {
                let mut memory = Memory::new();
                for (at, base) in [(bases, low), (bases + HIGH_BASE, high)] {
                    let base = memory.at(base);
                    memory.put(at, &base.to_ne_bytes());
                }
                let observer = memory.at(0x3000);
                memory.put(node + 0x18, &child.to_ne_bytes());
                memory.put(node + 0x1c, &sibling.to_ne_bytes());
                memory.put(node + 0x16, &observed.to_ne_bytes());
                memory.put(node + 0x30, &observer.to_ne_bytes());
                let mut hints: Vec<u64> = [child, sibling]
                    .map(|link: u32| {
                        let base = if link & HIGH != 0 { high } else { low };
                        memory.at(base + (link & !HIGH) as usize + 0x10)
                    })
                    .to_vec();
                if observed & 0x38 != 0 {
                    hints.push(observer);
                }
                let mut frame = frame();
                frame.regs[R15] = memory.at(node);
                let bases = memory.at(bases) as usize;
                check("nodes", &mut memory, &frame, bases, &hints);
            }
        }
    }

    #[test]
    fn draws_hint_the_next_two_of_their_part_of_the_list() {
        const LEN: usize = 6;
        for end in 1..=LEN {
            for index in 0..end {
                // Which of the entries after this one have bit 0 of their flags.
                for valid in 0..4u8 {
                    let mut memory = Memory::new();
                    let (list, part) = (0x400, 0x100);
                    let mut hints = Vec::new();
                    memory.put(part + 4, &(end as u32).to_ne_bytes());
                    for i in 0..LEN + 2 {
                        let (entity, handler) = (0x1000 + i * 0x1000, 0x1800 + i * 0x1000);
                        let (to_entity, to_handler) = (memory.at(entity), memory.at(handler));
                        let ahead = i.wrapping_sub(index);
                        let bit = !(1..=2).contains(&ahead) || valid >> (ahead - 1) & 1 != 0;
                        memory.put(entity + 0x28, &to_handler.to_ne_bytes());
                        memory.put(list + i * 0x20, &to_entity.to_ne_bytes());
                        memory.put(list + i * 0x20 + 0xc, &[u8::from(bit)]);
                        if bit && i < end {
                            match ahead {
                                1 => hints.extend([to_handler, to_handler + 0x33d]),
                                2 => hints.push(to_entity + 0x28),
                                _ => {}
                            }
                        }
                    }
                    let mut frame = frame();
                    frame.regs[RAX] = index as u64 * 0x20;
                    frame.regs[RBX] = memory.at(list);
                    frame.regs[RSI] = memory.at(part);
                    check("draws", &mut memory, &frame, 0, &hints);
                }
            }
        }
    }

    #[test]
    fn draws_skip_an_end_already_passed() {
        let mut memory = Memory::new();
        let mut frame = frame();
        frame.regs[RAX] = 5 * 0x20;
        frame.regs[RBX] = memory.at(0x400);
        frame.regs[RSI] = memory.at(0x100);
        // An end of 0: the count left is negative, not huge.
        check("draws", &mut memory, &frame, 0, &[]);
    }

    #[test]
    fn pairs_hint_the_four_nodes_pushed() {
        let mut memory = Memory::new();
        let (left, right) = (0x1000, 0x1100);
        let [a, b, c, d] = [0x2000, 0x2100, 0x2200, 0x2300].map(|at| memory.at(at));
        memory.put(left + 0x30, &a.to_ne_bytes());
        memory.put(right + 0x30, &b.to_ne_bytes());
        let mut frame = frame();
        frame.regs[RBX] = memory.at(left);
        frame.regs[RDI] = memory.at(right);
        frame.regs[R8] = c;
        frame.regs[RDX] = d;
        check("pairs", &mut memory, &frame, 0, &[a, b, c, d]);
    }

    #[test]
    fn list_hints_one_item_ahead_while_there_is_one() {
        const LEN: usize = 12;
        for index in 0..LEN {
            let mut memory = Memory::new();
            let (owner, items) = (0x100, 0x1000);
            let to_items = memory.at(items);
            memory.put(owner + 0x4d0, &to_items.to_ne_bytes());
            for i in 0..LEN {
                let item = memory.at(0x2000 + i * 0x100);
                memory.put(items + i * 8, &item.to_ne_bytes());
            }
            let mut frame = frame();
            frame.regs[RSI] = memory.at(owner);
            frame.regs[R13] = index as u64;
            // The count is 32 bits; what lies above them is not part of it.
            frame.regs[RBX] = 0x7777_0000_0000_0000 | (LEN - index) as u64;
            let hints: Vec<u64> = (index + LIST_AHEAD..LEN)
                .take(1)
                .flat_map(|i| [0x30, 0xb4, 0xc8].map(|field| memory.at(0x2000 + i * 0x100 + field)))
                .collect();
            check("list", &mut memory, &frame, 0, &hints);
        }
    }

    #[test]
    fn marks_hint_one_object_ahead_while_there_is_one() {
        const LEN: usize = 10;
        for index in 0..LEN {
            let mut memory = Memory::new();
            let object = |i: usize| 0x2000 + i * 0x200;
            for i in 0..LEN + MARKS_AHEAD {
                let to = memory.at(object(i));
                memory.put(0x100 + i * 0x20, &to.to_ne_bytes());
            }
            let mut frame = frame();
            frame.regs[RBP] = memory.at(0x100);
            frame.regs[R14] = index as u64 * 0x20;
            frame.regs[R13] = LEN as u64 * 0x20;
            let hints: Vec<u64> = (index + MARKS_AHEAD..LEN)
                .take(1)
                .flat_map(|i| [0, 0x94, 0xb3].map(|field| memory.at(object(i) + field)))
                .collect();
            check("marks", &mut memory, &frame, 0, &hints);
        }
    }

    #[test]
    fn hints_of_null_pointers_do_nothing() {
        // Entities, nodes and lists of nothing but nulls: what is only
        // hinted may be any address.
        let flag = 1u8;
        let mut memory = Memory::new();
        let entity = memory.at(0x1000);
        for i in 0..4 {
            memory.put(i * 0x20, &entity.to_ne_bytes());
            memory.put(i * 0x20 + 0xc, &[1]);
        }
        let mut frame = frame();
        for reg in [RSI, R15, RBX, RDI, RBP] {
            frame.regs[reg] = memory.at(0);
        }
        frame.regs[RDI] = memory.at(0x60);
        frame.regs[RAX] = 0;
        frame.regs[R13] = 0;
        frame.regs[R14] = 0;
        frame.regs[RCX] = 0;
        frame.regs[RDX] = 0;
        frame.regs[R8] = 0;
        for site in &SITES {
            if site.name == "marks" {
                // A null object ahead, inside the end.
                frame.regs[R13] = 0x2000;
            }
            if site.name == "list" {
                let items = memory.at(0x3000);
                memory.put(0x4d0, &items.to_ne_bytes());
                frame.regs[RBX] = 100;
            }
            let bases = memory.at(0x2000) as usize;
            let code = filled((site.stub)(), &raw const flag as usize, bases);
            Excerpt::new(site.old, Some(&code)).run(&frame);
        }
    }

    #[test]
    #[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
    fn the_original_image_takes_every_stub() {
        let path = std::env::var_os("CAIPI_PREFETCH_TEST_IMAGE").expect("original image path");
        let raw = std::fs::read(path).expect("read original image");
        assert_eq!(blake3::hash(&raw).to_hex().as_str(), TITLE_IMAGE_BLAKE3);
        let (info, mut mapped) = map_image_for_test(&raw);
        let base = mapped.as_ptr() as usize;
        for site in &SITES {
            site.check(base, &info).expect(site.name);
        }
        let mut spans: Vec<_> = SITES.iter().map(|site| (site.span().0, site.span().1, None)).collect();
        verify_image_spans(base, &info, &mut spans).expect("no branch into a covered instruction");
        // The search does find one: the loop of the nodes branches to its
        // site, which lies inside this longer span.
        let entered = verify_image_spans(base, &info, &mut [(0x0011_1020, 0x0011_1029, None)]);
        assert!(entered.is_err_and(|e| e.contains("0x111024")));
        // Another byte in the code a stub relies on refuses that stub.
        for site in &SITES {
            for &(rva, _) in site.guards {
                mapped[rva] ^= 0xff;
                assert!(site.check(mapped.as_ptr() as usize, &info).is_err());
                mapped[rva] ^= 0xff;
            }
        }
    }

    fn hex(code: &[u8]) -> String {
        code.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The stubs as assembled, read against their source with a
    /// disassembler (12/22).
    const BYTES: [(&str, &str); 6] = [
        (
            "entities",
            "49b801d2c4937e6b1a5f41803800743f4c8d46204939f8733641f6400c01742f4d8b084d85c974274d8b41204d8b5128\
             4d8b9980000000410f188884000000410f188a38010000410f188b910000008a44244b4489f9c3",
        ),
        (
            "nodes",
            "6641ff470a48b801d2c4937e6b1a5f803800745048b802d2c4937e6b1a5f4c8b104c8b9878050000418b4f1c418b5718\
             85c94c89d0490f48c381e1ffffff7f0f184c081085d24d0f48d381e2ffffff7f410f184c121041f64716387407498b4f\
             300f1809c3",
        ),
        (
            "draws",
            "49b901d2c4937e6b1a5f41803900744c448b4e044989c249c1ea054529d14183f9017e38f644032c01741a4c8b540320\
             4d85d274104d8b5228410f180a410f188a3d0300004183f9027e11f644034c01740a4c8b540340410f184a284801d841\
             89f8c3",
        ),
        (
            "pairs",
            "49bb01d2c4937e6b1a5f4c8b4b304c8b573041803b00740f410f18080f180a410f1809410f180ac3",
        ),
        (
            "list",
            "49ba01d2c4937e6b1a5f488b86d004000041803a00741f83fb04761a4e8b54e820410f184a30410f188ab4000000410f\
             188ac8000000c3",
        ),
        (
            "marks",
            "4e8b64350048b801d2c4937e6b1a5f8038007425498d86c00000004c39e873194c8b440500410f1808410f1888940000\
             00410f1888b3000000c3",
        ),
    ];
}
