//! `CAIPI_TITLE_LARGE_PAGES` (off unless `1`/`on`; `small` for the same copy on
//! 4 KiB pages, to tell the copy from the pages): the title runs from a copy
//! of its image on 2 MiB pages.
//!
//! The title's program is 176 MB on 4 KiB pages, and its code runs on eight
//! processors at once (12/22, processor counters in the city): of a thousand
//! instructions, 2.2 miss the first level of the code's TLB and 0.43 walk the
//! page tables, 160 to 260 cycles each, with nothing to run meanwhile. On
//! 2 MiB pages the whole image is 89 entries.
//!
//! Windows maps images on small pages only, and nothing may take an image's
//! place under a running system. So the mapped image stays as it is, whole
//! and never run: Windows goes on giving its static TLS to every thread and
//! its exports to who asks. Beside it, private memory on large pages takes
//! its bytes, with every relocation moved by the distance, and the loader
//! goes by that copy from there on ([`crate::LoadedImage::base`]): imports,
//! hooks, entry point.
//!
//! What a copy Windows knows nothing of needs from us:
//! - its unwind tables (`RtlAddFunctionTable`);
//! - the pointers of the static TLS's first contents, which Windows takes
//!   from the image: they are moved there too ([`tls`]);
//! - `throw`: the host's `_CxxThrowException` asks Windows which module the
//!   thrown type is in and finds none, so ours says it ([`hook_throw`]);
//! - the pages have one protection (read, write and run), and no part of a
//!   large page takes another: [`protect`];
//! - names of places for the crash log: [`original`].
//!
//! Needs `SeLockMemoryPrivilege` ("Lock pages in memory"). Without it, or
//! where Windows has no free run of 2 MiB pages, the title runs from the
//! image as before, and the log says so. A mod that looks the title up among
//! the process's modules finds the image that does not run.

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use caipi_pe::ImageInfo;
use windows_sys::Win32::Foundation::{ERROR_INVALID_ADDRESS, GetLastError};
use windows_sys::Win32::System::Diagnostics::Debug::{
    FlushInstructionCache, RtlAddFunctionTable,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_LARGE_PAGES, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION,
    PAGE_EXECUTE_READWRITE, PAGE_GUARD, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    VirtualProtect, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const LARGE: usize = 2 << 20;
/// How far below the image a place for the copy is looked for: the code's
/// calls to our thunks reach 2 GiB, and `crate::tls::near` looks 1 GiB
/// around the copy.
const TRIES: usize = 2048;

/// The copy, its size (whole pages) and the image it was made from (0: none).
static BASE: AtomicUsize = AtomicUsize::new(0);
static SIZE: AtomicUsize = AtomicUsize::new(0);
static IMAGE: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pages {
    Large,
    Small,
}

fn asked(raw: Option<&str>) -> Option<Pages> {
    match raw.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on") => Some(Pages::Large),
        Some("small") => Some(Pages::Small),
        _ => None,
    }
}

/// Whether `address` is in the copy the title runs from.
fn contains(address: usize) -> bool {
    let base = BASE.load(Relaxed);
    base != 0 && address.wrapping_sub(base) < SIZE.load(Relaxed)
}

/// The same place in the image Windows mapped, for an address in the copy;
/// any other address as it is.
pub fn original(address: usize) -> usize {
    if contains(address) { address - BASE.load(Relaxed) + IMAGE.load(Relaxed) } else { address }
}

/// `GetProcAddress`, for the title's image too where the title runs from the
/// copy: Windows knows no module there. The title's exe exports the
/// allocation routines it wants used (`caipi_hle` xmem `hooks`), and stops in
/// its first frame if they are not.
///
/// # Safety
/// `GetProcAddress`'s: `name` is NUL-terminated or an ordinal.
pub unsafe fn proc_address(module: usize, name: *const u8) -> Option<usize> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: forwarded from the caller.
    let at = unsafe { GetProcAddress(original(module) as _, name) }? as *const () as usize;
    // An export of the image, not one it passes on to another module.
    let rva = at.wrapping_sub(IMAGE.load(Relaxed));
    Some(if contains(module) && rva < SIZE.load(Relaxed) { BASE.load(Relaxed) + rva } else { at })
}

/// Makes `len` bytes at `at` writable as `protection` says and returns what
/// they were, for a later call to put back. The copy's pages are writable
/// always, and stay as they are.
///
/// # Safety
/// `VirtualProtect`'s.
pub unsafe fn protect(at: usize, len: usize, protection: u32) -> std::io::Result<u32> {
    if contains(at) {
        return Ok(PAGE_EXECUTE_READWRITE);
    }
    let mut old = 0;
    // SAFETY: forwarded from the caller.
    if unsafe { VirtualProtect(at as *const c_void, len, protection, &mut old) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(old)
}

/// The copy of the image Windows just mapped at `image`, if the switch asks
/// for one and it could be made.
///
/// # Safety
/// `image` is the mapped image `info` describes, whole and not yet run or
/// changed.
pub(crate) unsafe fn make(image: usize, info: &ImageInfo) -> Option<usize> {
    let pages = asked(std::env::var("CAIPI_TITLE_LARGE_PAGES").ok().as_deref())?;
    // One title, one copy.
    if BASE.load(Relaxed) != 0 {
        return None;
    }
    let from = Instant::now();
    // SAFETY: forwarded from the caller.
    match unsafe { copy(image, info, pages) } {
        Ok(done) => {
            SIZE.store(done.size, Relaxed);
            IMAGE.store(image, Relaxed);
            BASE.store(done.base, Relaxed);
            tracing::info!(
                "title large pages: the title runs from a copy at {:#x}, {} MiB on {} pages, of the image at {image:#x} \
                 ({} pointers moved, {} left, {} in its static TLS; {:.0} ms) (CAIPI_TITLE_LARGE_PAGES)",
                done.base,
                done.size >> 20,
                if pages == Pages::Large { "2 MiB" } else { "4 KiB" },
                done.moved,
                done.left,
                done.tls,
                from.elapsed().as_secs_f64() * 1e3,
            );
            Some(done.base)
        }
        Err(why) => {
            tracing::warn!("title large pages: off for the run, {why}; the title runs from its image as before");
            None
        }
    }
}

struct Done {
    base: usize,
    size: usize,
    /// Relocated pointers moved to the copy, and those that were not
    /// pointers into the image any more (Windows fills some in as it loads).
    moved: usize,
    left: usize,
    /// Those of the static TLS's first contents.
    tls: usize,
}

/// # Safety
/// [`make`]'s.
unsafe fn copy(image: usize, info: &ImageInfo, pages: Pages) -> Result<Done, String> {
    let len = info.size_of_image as usize;
    let size = len.next_multiple_of(LARGE);
    // SAFETY: the headers of a mapped image.
    let headers = unsafe { Headers::read(image) }.ok_or("the image's headers are not as expected")?;
    // Without relocations the copy would point into the image.
    if headers.relocations.1 == 0 {
        return Err("the image has no relocations".into());
    }
    let mut kind = MEM_RESERVE | MEM_COMMIT;
    if pages == Pages::Large {
        lock_memory()?;
        kind |= MEM_LARGE_PAGES;
    }
    let base = place(image, size, kind)?;
    let release = |why: String| {
        // SAFETY: the memory just reserved; nothing of it is used yet.
        unsafe { VirtualFree(base as *mut c_void, 0, MEM_RELEASE) };
        why
    };

    // Its bytes, but for sections that may not be read.
    let mut at = image;
    while at < image + len {
        let mut m = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: asks about our own memory.
        if unsafe { VirtualQuery(at as *const c_void, &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            return Err(release("the image's memory could not be asked for".into()));
        }
        let end = (m.BaseAddress as usize + m.RegionSize).min(image + len);
        if m.State == MEM_COMMIT && m.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0 {
            // SAFETY: committed and readable up to `end`; the copy is as
            // long, and no other memory.
            unsafe {
                std::ptr::copy_nonoverlapping(at as *const u8, (base + at - image) as *mut u8, end - at)
            };
        }
        at = end;
    }

    let delta = base.wrapping_sub(image);
    let (mut moved, mut left) = (0, 0);
    let mut unknown = None;
    // SAFETY: the relocations of the mapped image, whose directory is in it.
    unsafe {
        relocations(image, len, headers.relocations, |rva, kind| {
            if kind != DIR64 {
                unknown = Some(kind);
                return;
            }
            let slot = (base + rva) as *mut usize;
            // Checked to be in the image, so in the copy.
            let pointer = slot.read_unaligned();
            if pointer.wrapping_sub(image) < len {
                slot.write_unaligned(pointer.wrapping_add(delta));
                moved += 1;
            } else {
                left += 1;
            }
        })
    };
    if let Some(kind) = unknown {
        return Err(release(format!("a relocation of kind {kind}, which is not known here")));
    }
    // SAFETY: the copy's own header.
    unsafe {
        let field = (base + headers.image_base) as *mut usize;
        if field.read_unaligned() == image {
            field.write_unaligned(base);
        }
    }
    let (table, table_len) = headers.functions;
    // SAFETY: the copy's function table, sorted as the image's is; it stays
    // for the life of the process.
    if !unsafe { RtlAddFunctionTable((base + table) as *const _, (table_len / 12) as u32, base as u64) } {
        return Err(release("its unwind tables were refused".into()));
    }
    // SAFETY: as the caller promises for the image.
    let tls = unsafe { tls(image, len, &headers, delta) };
    // SAFETY: our own memory.
    unsafe { FlushInstructionCache(GetCurrentProcess(), base as *const c_void, size) };
    Ok(Done { base, size, moved, left, tls })
}

/// `size` bytes below the image at `image`, near enough for what is placed
/// around either.
fn place(image: usize, size: usize, kind: u32) -> Result<usize, String> {
    let highest = (image - size) / LARGE * LARGE;
    for k in 0..TRIES {
        let Some(hint) = highest.checked_sub(k * LARGE) else { break };
        // SAFETY: a fresh reservation at a free address, or null.
        let at = unsafe { VirtualAlloc(hint as *const c_void, size, kind, PAGE_EXECUTE_READWRITE) };
        if !at.is_null() {
            return Ok(at as usize);
        }
        // Taken: further down. Anything else is no page free, or no right.
        // SAFETY: read right after the call.
        let error = unsafe { GetLastError() };
        if error != ERROR_INVALID_ADDRESS {
            return Err(format!(
                "Windows gave no {} pages of 2 MiB: {}",
                size / LARGE,
                std::io::Error::from_raw_os_error(error as i32)
            ));
        }
    }
    Err("no free place near the image".into())
}

const DIR64: u16 = 10;

/// What of a mapped image's headers the copy goes by; places from its base.
struct Headers {
    /// The field `ImageBase`.
    image_base: usize,
    /// Place and length of a directory.
    functions: (usize, usize),
    relocations: (usize, usize),
    tls: (usize, usize),
}

impl Headers {
    /// # Safety
    /// `image` is a mapped image.
    unsafe fn read(image: usize) -> Option<Headers> {
        // SAFETY: the caller's; every place read is in the first page.
        let long = |rva: usize| unsafe { ((image + rva) as *const u32).read_unaligned() as usize };
        let pe = long(0x3c);
        const PE32_PLUS: usize = 0x20b;
        if pe > 0x800 || long(pe) != 0x4550 || long(pe + 24) & 0xffff != PE32_PLUS {
            return None;
        }
        let directory = |i: usize| (long(pe + 24 + 112 + 8 * i), long(pe + 24 + 116 + 8 * i));
        Some(Headers {
            image_base: pe + 24 + 24,
            functions: directory(3),
            relocations: directory(5),
            tls: directory(9),
        })
    }
}

/// Every relocation of the image at `image` (`len` bytes), by its place and
/// kind; none that lies outside it.
///
/// # Safety
/// The mapped image holds `len` readable bytes at the directory.
unsafe fn relocations(image: usize, len: usize, (at, size): (usize, usize), mut each: impl FnMut(usize, u16)) {
    if at.checked_add(size).is_none_or(|end| end > len) {
        return;
    }
    let mut block = at;
    while block + 8 <= at + size {
        // SAFETY: inside the directory.
        let (page, bytes) = unsafe {
            let head = (image + block) as *const u32;
            (head.read_unaligned() as usize, head.add(1).read_unaligned() as usize)
        };
        if bytes < 8 || block + bytes > at + size {
            return;
        }
        for i in 0..(bytes - 8) / 2 {
            // SAFETY: inside the block.
            let entry = unsafe { ((image + block + 8) as *const u16).add(i).read_unaligned() };
            let (kind, rva) = (entry >> 12, page + usize::from(entry & 0xfff));
            // Kind 0 only fills a block up.
            if kind != 0 && rva + 8 <= len {
                each(rva, kind);
            }
        }
        block += bytes;
    }
}

/// Moves the pointers of the static TLS's first contents, which Windows
/// takes from the image for every thread that starts, and in the block the
/// calling thread already has. (Threads of ours that ran before the title
/// was mapped keep theirs; none of them runs title code.) Returns how many.
///
/// # Safety
/// [`make`]'s.
unsafe fn tls(image: usize, len: usize, headers: &Headers, delta: usize) -> usize {
    let (directory, bytes) = headers.tls;
    if bytes == 0 || directory + 24 > len {
        return 0;
    }
    // SAFETY: the TLS directory, in the image; Windows moved its pointers.
    let [start, end, index] = unsafe { ((image + directory) as *const [usize; 3]).read_unaligned() };
    if start.wrapping_sub(image) >= len || end.wrapping_sub(image) > len || index.wrapping_sub(image) >= len {
        return 0;
    }
    // SAFETY: the index Windows wrote as it mapped the image.
    let index = unsafe { (index as *const u32).read() } as usize;
    // SAFETY: the thread's TLS array holds a block (or null) at every index
    // given to an image of the process.
    let block = unsafe {
        let array: *const usize;
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags));
        if array.is_null() { 0 } else { array.add(index).read() }
    };
    let (first, last) = (start - image, end - image);
    let mut count = 0;
    // SAFETY: the relocations of the mapped image.
    unsafe {
        relocations(image, len, headers.relocations, |rva, kind| {
            if kind != DIR64 || rva < first || rva + 8 > last {
                return;
            }
            let slot = image + rva;
            let pointer = (slot as *const usize).read_unaligned();
            if pointer.wrapping_sub(image) >= len {
                return;
            }
            let mut old = 0;
            if VirtualProtect(slot as *const c_void, 8, PAGE_READWRITE, &mut old) == 0 {
                tracing::warn!("title large pages: a pointer of the static TLS at {rva:#x} could not be moved");
                return;
            }
            (slot as *mut usize).write_unaligned(pointer.wrapping_add(delta));
            VirtualProtect(slot as *const c_void, 8, old, &mut old);
            if block != 0 {
                let mine = (block + rva - first) as *mut usize;
                if mine.read_unaligned() == pointer {
                    mine.write_unaligned(pointer.wrapping_add(delta));
                }
            }
            count += 1;
        })
    };
    count
}

/// Turns the right to large pages on for the process.
fn lock_memory() -> Result<(), String> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_NOT_ALL_ASSIGNED, HANDLE, LUID};
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Memory::GetLargePageMinimum;
    use windows_sys::Win32::System::Threading::OpenProcessToken;
    // SAFETY: no arguments.
    if unsafe { GetLargePageMinimum() } != LARGE {
        return Err("the system has no pages of 2 MiB".into());
    }
    let name: Vec<u16> = "SeLockMemoryPrivilege\0".encode_utf16().collect();
    let mut luid = LUID { LowPart: 0, HighPart: 0 };
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: a NUL-terminated name, our own process's token, out pointers.
    if unsafe {
        LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut luid) == 0
            || OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0
    } {
        return Err(format!("the process's token cannot be opened: {}", std::io::Error::last_os_error()));
    }
    let state = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
    };
    // SAFETY: the token opened above, one privilege; the error is read right
    // after the call.
    let (done, error) = unsafe {
        let done = AdjustTokenPrivileges(token, 0, &state, 0, std::ptr::null_mut(), std::ptr::null_mut());
        let error = GetLastError();
        CloseHandle(token);
        (done != 0, error)
    };
    if !done || error == ERROR_NOT_ALL_ASSIGNED {
        return Err("this account does not hold SeLockMemoryPrivilege (Local Security Policy: Lock pages in memory)".into());
    }
    Ok(())
}

/// The host's `_CxxThrowException` and `RaiseException`, for the code below.
static THROW: AtomicUsize = AtomicUsize::new(0);
static RAISE: AtomicUsize = AtomicUsize::new(0);

/// Puts our `_CxxThrowException` in the import of `image`, if it is the
/// copy: the host's asks Windows for the module of the thrown type's
/// description (its places are counted from there) and would raise an
/// exception that no `catch` could match.
pub(crate) fn hook_throw(image: &crate::LoadedImage) -> anyhow::Result<()> {
    if BASE.load(Relaxed) != image.base() {
        return Ok(());
    }
    RAISE.store(windows_sys::Win32::System::Diagnostics::Debug::RaiseException as *const () as usize, Relaxed);
    if let Some((_, host)) = image.bound_import("vcruntime140", "_CxxThrowException") {
        THROW.store(host, Relaxed);
        image.hook_import("vcruntime140", "_CxxThrowException", caipi_copy_throw as *const () as usize)?;
    } else {
        tracing::warn!("title large pages: the title imports no _CxxThrowException by the name known here");
    }
    Ok(())
}

unsafe extern "C" {
    fn caipi_copy_throw();
}

// `_CxxThrowException(object, info)`. With `info` in the copy: as the
// host's, `RaiseException(0xE06D7363, EXCEPTION_NONCONTINUABLE, 4, [magic,
// object, info, base])` with the copy's base. Any other (none: `throw;`)
// goes to the host's. The exception unwinds through the frame of the second.
std::arch::global_asm!(
    "
        .globl caipi_copy_throw
        .def caipi_copy_throw; .scl 2; .type 32; .endef
    caipi_copy_throw:
        mov rax, [rip + {base}]
        mov r8, rdx
        sub r8, rax
        cmp r8, [rip + {size}]
        jb caipi_copy_throw_raise
        jmp qword ptr [rip + {host}]

        .def caipi_copy_throw_raise; .scl 3; .type 32; .endef
        .seh_proc caipi_copy_throw_raise
    caipi_copy_throw_raise:
        sub rsp, 0x48
        .seh_stackalloc 0x48
        .seh_endprologue
        mov qword ptr [rsp + 0x20], 0x19930520
        mov [rsp + 0x28], rcx
        mov [rsp + 0x30], rdx
        mov [rsp + 0x38], rax
        mov ecx, 0xE06D7363
        mov edx, 1
        mov r8d, 4
        lea r9, [rsp + 0x20]
        call qword ptr [rip + {raise}]
        int3
        .seh_endproc
    ",
    base = sym BASE,
    size = sym SIZE,
    host = sym THROW,
    raise = sym RAISE,
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_off_unless_asked() {
        assert_eq!(asked(None), None);
        assert_eq!(asked(Some("0")), None);
        assert_eq!(asked(Some("")), None);
        assert_eq!(asked(Some(" 1 ")), Some(Pages::Large));
        assert_eq!(asked(Some("On")), Some(Pages::Large));
        assert_eq!(asked(Some("small")), Some(Pages::Small));
    }

    #[test]
    fn relocations_are_read_by_block_and_kept_inside_the_image() {
        // Two blocks: page 0x1000 with two pointers and a filler, page
        // 0x2000 with one pointer inside and one past the image's end.
        let mut image = vec![0u8; 0x2100];
        let at = 0x100;
        let mut put = at;
        let mut word = |v: &[u8]| {
            image[put..put + v.len()].copy_from_slice(v);
            put += v.len();
        };
        word(&0x1000u32.to_le_bytes());
        word(&16u32.to_le_bytes());
        for e in [0xA008u16, 0xA010, 0, 0] {
            word(&e.to_le_bytes());
        }
        word(&0x2000u32.to_le_bytes());
        word(&12u32.to_le_bytes());
        for e in [0xA0F8u16, 0xA0F9] {
            word(&e.to_le_bytes());
        }
        let size = put - at;
        let mut met = Vec::new();
        // SAFETY: a buffer of that length holding the directory.
        unsafe { relocations(image.as_ptr() as usize, image.len(), (at, size), |rva, kind| met.push((rva, kind))) };
        assert_eq!(met, [(0x1008, DIR64), (0x1010, DIR64), (0x20F8, DIR64)]);
        // A directory said to be longer than the image is not read.
        // SAFETY: as above.
        unsafe { relocations(image.as_ptr() as usize, image.len(), (at, 0x4000), |_, _| panic!("read")) };
    }

    #[test]
    fn addresses_outside_the_copy_stay_as_they_are() {
        // No copy is made in tests.
        assert!(!contains(0x1234));
        assert_eq!(original(0x1234), 0x1234);
    }
}
