//! Static TLS of an executable mapped as a DLL.
//!
//! An exe always gets TLS index 0, so title code reaches its thread-local
//! block as `mov r64, gs:[0x58]` (the thread's TLS array) followed by
//! `[r64]`, without reading `_tls_index`. Mapped as a DLL, the image gets
//! another index. Every such load is turned into a call to a thunk that
//! yields `&array[index]` instead, and the image's `_tls_index` (which CRT
//! code does read, and adds to the array pointer) is set to 0.
//!
//! With [`title_tls_in_slot`] (`CAIPI_CPU_PACK`) the load stays a load: only
//! its offset in the TEB is changed, to a slot of the thread's own
//! ([`Slots`]) that holds the address of a word with the title's block in
//! it. That word is not the array's: Windows gives every thread a new,
//! longer array when a later DLL with static TLS needs one, and frees the
//! old one. The blocks stay where they are for the thread's life.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};
use caipi_pe::ImageInfo;
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_READWRITE,
    VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, TLS_OUT_OF_INDEXES, TlsAlloc, TlsFree, TlsSetValue,
};

const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const TLS64_ADDRESS_OF_INDEX: usize = 16;
/// `mov r64, gs:[0x58]` is `65 REX 8B ModRM 25 58 00 00 00`.
const LOAD_LEN: usize = 9;
const THUNK_SIZE: usize = 32;
/// `TEB.ThreadLocalStoragePointer`, the thread's TLS array.
const TEB_ARRAY: usize = 0x58;
/// `TEB.TlsSlots`: the values of the first [`TEB_SLOTS`] indexes `TlsAlloc`
/// gives.
const TEB_VALUES: usize = 0x1480;
const TEB_SLOTS: u32 = 64;

/// The TLS index the OS gave the title's image (`u32::MAX`: none yet).
static TITLE_INDEX: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

/// The slot of the thread's TLS array that holds the title's static TLS
/// block (`gs:[0x58]` then `[index]`): what the title's `[gs:58h][0]`
/// reads once its loads are redirected. `None` before the image is mapped,
/// or if it has no static TLS.
pub fn title_tls_index() -> Option<u32> {
    let index = TITLE_INDEX.load(std::sync::atomic::Ordering::Relaxed);
    (index != u32::MAX).then_some(index)
}

/// The calling thread's static TLS block for the mapped title image (`None`
/// before the image is mapped, if it has no static TLS, or if this thread has
/// no TLS block allocated for it).
pub fn title_tls_block() -> Option<usize> {
    let index = title_tls_index()?;
    let array: usize;
    // SAFETY: the thread's TLS array pointer (TEB+0x58), a plain load.
    unsafe {
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags))
    };
    if array == 0 {
        return None;
    }
    // SAFETY: the array has a slot for every TLS index of the process, and
    // `index` is the one the OS gave the title's image.
    let block = unsafe { ((array + index as usize * 8) as *const usize).read() };
    (block != 0).then_some(block)
}

/// Whether the title's loads may read a slot of the thread's own.
static IN_SLOT: AtomicBool = AtomicBool::new(false);

/// Whether the title loaded next reads its thread variables through a slot
/// of the thread's own, with no call to a thunk (`CAIPI_CPU_PACK`).
pub fn title_tls_in_slot(on: bool) {
    IN_SLOT.store(on, Ordering::Relaxed);
}

/// `code` as the title's file has it, where its loads of the TLS array were
/// made to read a slot of the thread's own ([`title_tls_in_slot`]): for who
/// compares the title's code with what is known of it.
pub fn with_the_titles_loads(code: &mut [u8]) {
    if let Some(slots) = SLOTS.get() {
        put_back(code, slots.cell_at() as u32);
    }
}

fn put_back(code: &mut [u8], slot: u32) {
    let slot = slot.to_le_bytes();
    let mut i = 0;
    while i + LOAD_LEN <= code.len() {
        let c = &mut code[i..i + LOAD_LEN];
        if c[0] == 0x65 && matches!(c[1], 0x48 | 0x4C) && c[2] == 0x8B && c[3] & 0xC7 == 0x04 && c[4] == 0x25 && c[5..] == slot {
            c[5..].copy_from_slice(&(TEB_ARRAY as u32).to_le_bytes());
            i += LOAD_LEN;
        } else {
            i += 1;
        }
    }
}

/// Two values of each thread's own (`TlsAlloc`), both kept in the TEB:
/// `block` is the title's block on the thread, `cell` the address of
/// `block`, which is what a redirected load yields. Both live as long as
/// the TEB does, which is longer than the array and the block.
#[derive(Debug, Clone, Copy)]
struct Slots {
    cell: u32,
    block: u32,
    /// The title's index in the thread's TLS array.
    index: u32,
}

impl Slots {
    fn cell_at(self) -> usize {
        TEB_VALUES + self.cell as usize * 8
    }

    fn block_at(self) -> usize {
        TEB_VALUES + self.block as usize * 8
    }
}

/// Set once, before the first title code runs and before any load reads it.
static SLOTS: OnceLock<Slots> = OnceLock::new();

/// The word at `at` in the calling thread's TEB.
///
/// # Safety
/// `at` is the offset of a pointer-sized field of the TEB.
unsafe fn teb_word(at: usize) -> usize {
    let word: usize;
    // SAFETY: by contract.
    unsafe {
        std::arch::asm!("mov {}, gs:[{}]", out(reg) word, in(reg) at, options(nostack, readonly, preserves_flags))
    };
    word
}

/// The calling thread starts: its slots are set, if the title reads them.
/// Windows makes a thread's TLS array, then calls the DLLs' and last our
/// exe's TLS callback (`crate::threads`), then the thread's own code: no
/// title code has run on it. (A thread made to skip the callbacks gets no
/// array either, and could not run title code before.) Uses neither the
/// heap nor a lock, nor anything Rust's std keeps per thread.
pub(crate) fn thread_starts() {
    let Some(slots) = SLOTS.get() else { return };
    // SAFETY: the TEB's pointer to itself and its TLS array's.
    let (teb, array) = unsafe { (teb_word(0x30), teb_word(TEB_ARRAY)) };
    if array == 0 {
        return;
    }
    // SAFETY: the array has a word for every index of the process; the two
    // slots are ours (`TlsAlloc`) and lie in this thread's TEB.
    unsafe {
        let block = (array as *const usize).add(slots.index as usize).read();
        ((teb + slots.block_at()) as *mut usize).write_volatile(block);
        ((teb + slots.cell_at()) as *mut usize).write_volatile(teb + slots.block_at());
    }
}

/// Takes the slots for the title at `index` and sets them on every thread
/// there is; [`thread_starts`] does it on every later one. Returns the
/// offset in the TEB a redirected load reads, or why the thunks stay.
fn in_slot(index: u32) -> Result<usize> {
    if SLOTS.get().is_some() {
        bail!("the slots hold another image's block");
    }
    // SAFETY: allocates two TLS indexes of the process.
    let (cell, block) = unsafe { (TlsAlloc(), TlsAlloc()) };
    let slots = Slots { cell, block, index };
    let good = [(cell, 0x5A5A_0001usize), (block, 0x5A5A_0002)].into_iter().all(|(slot, probe)| {
        // The values are where a load with a fixed offset finds them.
        // SAFETY: an index of ours, whose value lies in the TEB if it is
        // one of the first 64.
        slot < TEB_SLOTS
            && unsafe {
                TlsSetValue(slot, std::ptr::without_provenance(probe)) != 0
                    && teb_word(TEB_VALUES + slot as usize * 8) == probe
            }
    });
    if !good {
        for slot in [cell, block].into_iter().filter(|&slot| slot != TLS_OUT_OF_INDEXES) {
            // SAFETY: allocated above, read by nobody.
            unsafe { TlsFree(slot) };
        }
        bail!("no two TLS slots in the thread's TEB (indexes {cell} and {block})");
    }
    let _ = SLOTS.set(slots);
    // A thread that starts from here on sees `SLOTS`; one that did not was
    // there before the threads are listed.
    std::sync::atomic::fence(Ordering::SeqCst);
    thread_starts();
    let threads = set_on_others(slots)?;
    tracing::info!(cell, block, index, threads, "static TLS: the title reads a slot of the thread's (CAIPI_CPU_PACK)");
    Ok(slots.cell_at())
}

/// Sets `slots` on every other thread that runs, through its TEB. A thread
/// may end meanwhile and a new one take its TEB's address, so all of them
/// are gone through until a pass finds every one right. Returns how many
/// threads have them.
fn set_on_others(slots: Slots) -> Result<usize> {
    for _ in 0..64 {
        let Some(threads) = crate::threads::threads_but(&[]) else {
            bail!("the process's threads could not be listed");
        };
        let found: Vec<Found> = threads.into_iter().map(|id| set_on(id, slots)).collect();
        if found.iter().all(|f| matches!(f, Found::Right | Found::NoArray | Found::Ended)) {
            return Ok(found.iter().filter(|f| matches!(f, Found::Right)).count());
        }
        std::thread::yield_now();
    }
    bail!("a running thread's slots could not be set")
}

/// What [`set_on`] found on a thread.
enum Found {
    Right,
    /// Written now: right on the next pass.
    Written,
    /// It has no TLS array: a worker of the Windows loader, on which no
    /// title code could run, or a thread that still starts.
    NoArray,
    /// It has ended.
    Ended,
    /// It could not be read: it may be ending.
    Unread,
}

fn set_on(id: u32, slots: Slots) -> Found {
    use windows_sys::Wdk::System::Threading::{NtQueryInformationThread, ThreadBasicInformation};
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, GetLastError};
    use windows_sys::Win32::System::Threading::{OpenThread, THREAD_QUERY_INFORMATION};

    // `THREAD_BASIC_INFORMATION`: the TEB's address is its second word.
    let mut basic = [0usize; 6];
    // SAFETY: a handle of this call's own, and a buffer of the size told.
    let status = unsafe {
        let thread = OpenThread(THREAD_QUERY_INFORMATION, 0, id);
        if thread.is_null() {
            // (No thread has that id any more.)
            return if GetLastError() == ERROR_INVALID_PARAMETER { Found::Ended } else { Found::Unread };
        }
        let status = NtQueryInformationThread(
            thread,
            ThreadBasicInformation,
            basic.as_mut_ptr().cast(),
            size_of_val(&basic) as u32,
            std::ptr::null_mut(),
        );
        CloseHandle(thread);
        status
    };
    let teb = basic[1];
    if status != 0 {
        return Found::Unread;
    }
    if teb == 0 {
        // A thread has one before its id can be listed, until it has ended.
        return Found::Ended;
    }
    let Some(array) = word_at(teb + TEB_ARRAY) else { return Found::Unread };
    if array == 0 {
        return Found::NoArray;
    }
    let (cell_at, block_at) = (teb + slots.cell_at(), teb + slots.block_at());
    let (Some(block), Some(cell_was), Some(block_was)) =
        (word_at(array + slots.index as usize * 8), word_at(cell_at), word_at(block_at))
    else {
        return Found::Unread;
    };
    if cell_was == block_at && block_was == block {
        return Found::Right;
    }
    if put_word(block_at, block) && put_word(cell_at, block_at) { Found::Written } else { Found::Unread }
}

/// A word of this process, read through the system: the memory is another
/// thread's and may be gone.
fn word_at(at: usize) -> Option<usize> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    let mut word = 0usize;
    // SAFETY: writes a word of ours; an address that is not there fails.
    let read = unsafe {
        ReadProcessMemory(GetCurrentProcess(), at as _, (&raw mut word).cast(), 8, std::ptr::null_mut())
    };
    (read != 0).then_some(word)
}

/// Writes a word of this process as [`word_at`] reads one.
fn put_word(at: usize, word: usize) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
    // SAFETY: a slot of ours in a thread's TEB; if that is gone, it fails.
    unsafe {
        WriteProcessMemory(GetCurrentProcess(), at as _, (&raw const word).cast(), 8, std::ptr::null_mut()) != 0
    }
}

/// Where a title's load of the TLS array is sent.
#[derive(Clone, Copy)]
enum To {
    /// To the thunk of its register, 16 of them from this address.
    Thunks(usize),
    /// To this offset in the TEB.
    Slot(u32),
}

/// Redirects the image's TLS-array loads if the OS gave it an index other
/// than 0. Returns the number of loads patched.
///
/// # Safety
/// `base` is the image `info` describes, mapped and not yet running.
pub(crate) unsafe fn redirect(base: usize, info: &ImageInfo) -> Result<usize> {
    let Some(tls) = &info.tls else { return Ok(0) };
    // SAFETY: the TLS directory and the index it points to are in the image;
    // the OS relocated the pointer and wrote the index.
    let index_at = unsafe {
        ((base + tls.directory_rva as usize + TLS64_ADDRESS_OF_INDEX) as *const usize).read()
    } as *mut u32;
    // SAFETY: as above.
    let index = unsafe { index_at.read() };
    TITLE_INDEX.store(index, std::sync::atomic::Ordering::Relaxed);
    if index == 0 {
        return Ok(0);
    }
    let slot = if IN_SLOT.load(Ordering::Relaxed) {
        in_slot(index)
            .inspect_err(|e| tracing::warn!("static TLS: {e}; the title's loads call thunks as without CAIPI_CPU_PACK"))
            .ok()
    } else {
        None
    };
    let to = match slot {
        Some(at) => To::Slot(at as u32),
        None => To::Thunks(thunks(near(base, info.size_of_image as usize)?, index)?),
    };
    let mut patched = 0;
    for section in info
        .sections
        .iter()
        .filter(|s| s.characteristics & SCN_MEM_EXECUTE != 0)
    {
        let start = base + section.rva as usize;
        let len = section.virtual_size as usize;
        let mut old = 0;
        // SAFETY: the section is part of the mapped image.
        if unsafe { VirtualProtect(start as _, len, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
            bail!(
                "VirtualProtect(code) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        // SAFETY: writable now, and no title code runs yet.
        let code = unsafe { std::slice::from_raw_parts_mut(start as *mut u8, len) };
        let patched_here = patch(code, start, to);
        // SAFETY: restoring the protection we changed; flushing our own code.
        unsafe {
            VirtualProtect(start as _, len, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), start as _, len);
        }
        patched += patched_here?;
    }
    // SAFETY: see `index_at`; `.data` is writable.
    unsafe { index_at.write(0) };
    tracing::debug!(index, patched, in_slot = slot.is_some(), "static TLS: redirected");
    Ok(patched)
}

/// Rewrites each `mov r64, gs:[0x58]` in `code` (at address `at`) as
/// `mov r64, gs:[slot]`, or as `call thunks[r]; nop4`. The thunks must be
/// within 2 GiB of `code`; if one is out of `rel32` reach, bails before
/// writing that site's bytes (sites patched earlier in `code` stay
/// patched).
fn patch(code: &mut [u8], at: usize, to: To) -> Result<usize> {
    let mut count = 0;
    let mut i = 0;
    while i + LOAD_LEN <= code.len() {
        let c = &code[i..i + LOAD_LEN];
        let rex = c[1];
        let reg = usize::from((c[3] >> 3) & 7) | if rex & 4 != 0 { 8 } else { 0 };
        // shortcut: a byte match, not a decode. In the title all
        // 53,246 hits are instruction starts and none is missed (checked
        // against a full disassembly); decode .text if a title shows one.
        if c[0] == 0x65
            && (rex == 0x48 || rex == 0x4C)
            && c[2] == 0x8B
            && c[3] & 0xC7 == 0x04
            && c[4..] == [0x25, 0x58, 0, 0, 0]
            && reg != 4
        {
            match to {
                To::Slot(slot) => code[i + 5..i + 9].copy_from_slice(&slot.to_le_bytes()),
                To::Thunks(thunks) => {
                    let rel = (thunks + reg * THUNK_SIZE) as i64 - (at + i + 5) as i64;
                    let Ok(rel) = i32::try_from(rel) else {
                        bail!("TLS thunk out of rel32 reach");
                    };
                    code[i] = 0xE8;
                    code[i + 1..i + 5].copy_from_slice(&rel.to_le_bytes());
                    code[i + 5..i + 9].copy_from_slice(&[0x0F, 0x1F, 0x40, 0x00]);
                }
            }
            count += 1;
            i += LOAD_LEN;
        } else {
            i += 1;
        }
    }
    Ok(count)
}

/// Fills `block` with one thunk per register: `mov r, gs:[0x58];
/// lea r, [r + index * 8]; ret` (flags untouched, like the load it replaces).
fn thunks(block: *mut u8, index: u32) -> Result<usize> {
    let disp = (index * 8).to_le_bytes();
    for reg in 0..16u8 {
        let (r, low) = (reg >> 3, reg & 7);
        let mut code = vec![0x65, 0x48 | r << 2, 0x8B, low << 3 | 4, 0x25, 0x58, 0, 0, 0];
        code.extend([0x48 | r << 2 | r, 0x8D, 0x80 | low << 3 | low]);
        if low == 4 {
            code.push(0x24); // SIB: [r12 + disp32]
        }
        code.extend(disp);
        code.push(0xC3);
        // SAFETY: `block` holds 16 thunks and is still writable.
        unsafe {
            std::ptr::copy_nonoverlapping(
                code.as_ptr(),
                block.add(usize::from(reg) * THUNK_SIZE),
                code.len(),
            )
        };
    }
    let mut old = 0;
    // SAFETY: `block` is our allocation of one page.
    if unsafe { VirtualProtect(block as _, 4096, PAGE_EXECUTE_READ, &mut old) } == 0 {
        bail!(
            "VirtualProtect(TLS thunks) failed: {}",
            std::io::Error::last_os_error()
        );
    }
    // The block now contains executable code; flush it before the first call.
    unsafe {
        FlushInstructionCache(GetCurrentProcess(), block as _, 4096);
    }
    Ok(block as usize)
}

/// One writable page within `rel32` reach of `[base, base + size)`. Leaked:
/// title code calls into it for the life of the process (these thunks, and
/// the blocks of `crate::detour`).
pub(crate) fn near(base: usize, size: usize) -> Result<*mut u8> {
    near_block(base, size, 4096)
}

/// `len` writable, zeroed bytes within `rel32` reach of `[base, base +
/// size)`, leaked like [`near`]'s page.
pub(crate) fn near_block(base: usize, size: usize, len: usize) -> Result<*mut u8> {
    const GRANULE: usize = 0x1_0000;
    // The search spans 1 GiB each side, so every call site stays in reach.
    if size >= 1 << 30 {
        bail!("image too large for a page of ours within rel32 reach");
    }
    let above = (base + size).next_multiple_of(GRANULE);
    for k in 0..(1usize << 14) {
        for hint in [
            base.checked_sub(len.next_multiple_of(GRANULE) + k * GRANULE),
            Some(above + k * GRANULE),
        ] {
            let Some(hint) = hint else { continue };
            // SAFETY: a fresh allocation at a free address, or null.
            let p = unsafe {
                VirtualAlloc(
                    hint as *const c_void,
                    len,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
            };
            if !p.is_null() {
                return Ok(p.cast());
            }
        }
    }
    bail!("no free page near the image")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `mov rax, gs:[0x58]` (REX.W), the load `patch` rewrites.
    const LOAD: [u8; LOAD_LEN] = [0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0, 0, 0];

    fn buffer() -> Vec<u8> {
        let mut code = vec![0xCC; 16];
        code[..LOAD_LEN].copy_from_slice(&LOAD);
        code
    }

    #[test]
    fn a_load_made_to_read_a_slot_is_put_back() {
        let mut code = vec![0x90, 0x65];
        code.extend(LOAD);
        // `mov r15, gs:[0x58]`, a load of another slot, one cut short.
        code.extend([0x65, 0x4C, 0x8B, 0x3C, 0x25, 0x58, 0, 0, 0]);
        code.extend([0x65, 0x48, 0x8B, 0x04, 0x25, 0x18, 0x15, 0, 0]);
        code.extend(&LOAD[..5]);
        let before = code.clone();
        assert_eq!(patch(&mut code, 0, To::Slot(0x1510)).unwrap(), 2);
        assert_ne!(code, before);
        put_back(&mut code, 0x1510);
        assert_eq!(code, before);
    }

    #[test]
    fn patch_rewrites_load_within_reach() {
        let at = 0x0000_7FF6_8000_0000;
        let thunks = 0x0000_7FF6_9000_0000;
        let mut code = buffer();
        let count = patch(&mut code, at, To::Thunks(thunks)).unwrap();
        assert_eq!(count, 1);
        assert_eq!(code[0], 0xE8);
        let rel = (thunks + 0 * THUNK_SIZE) as i64 - (at + 5) as i64;
        assert_eq!(code[1..5], i32::try_from(rel).unwrap().to_le_bytes());
        assert_eq!(code[5..9], [0x0F, 0x1F, 0x40, 0x00]);
    }

    #[test]
    fn patch_bails_without_writing_when_thunk_out_of_reach() {
        let at = 0x0000_7FF6_8000_0000;
        let thunks = 0x0000_01A0_0000_0000; // |rel| > 2^31
        let mut code = buffer();
        let before = code.clone();
        let err = patch(&mut code, at, To::Thunks(thunks)).unwrap_err();
        assert!(err.to_string().contains("rel32"), "{err}");
        assert_eq!(code, before, "code must be untouched on bail");
    }

    #[test]
    fn patch_to_a_slot_changes_the_offset_alone() {
        // `mov r15, gs:[0x58]`, another load of the TEB, the end.
        let mut code = vec![0x65, 0x4C, 0x8B, 0x3C, 0x25, 0x58, 0, 0, 0];
        let other = [0x65, 0x48, 0x8B, 0x04, 0x25, 0x60, 0, 0, 0];
        code.extend(other);
        assert_eq!(patch(&mut code, 0x1_4000_1000, To::Slot(0x1488)).unwrap(), 1);
        assert_eq!(code[..LOAD_LEN], [0x65, 0x4C, 0x8B, 0x3C, 0x25, 0x88, 0x14, 0, 0]);
        assert_eq!(code[LOAD_LEN..], other);
    }

    /// Every thread, there before the slots were taken or started after,
    /// reads through its slot the block its array holds at the index.
    #[test]
    fn a_slot_yields_the_block_on_old_and_new_threads() {
        use std::sync::mpsc::channel;
        // The test program's own block stands for the title's.
        const INDEX: u32 = 0;
        let through = |at: usize| unsafe {
            let array = teb_word(TEB_ARRAY) as *const usize;
            (*(teb_word(at) as *const usize), *array.add(INDEX as usize))
        };
        let (ask, asked) = channel::<usize>();
        let (tell, told) = channel();
        let old = std::thread::spawn(move || tell.send(through(asked.recv().unwrap())).unwrap());
        let at = in_slot(INDEX).unwrap();
        ask.send(at).unwrap();
        for (slot, array) in [
            through(at),
            told.recv().unwrap(),
            std::thread::spawn(move || through(at)).join().unwrap(),
        ] {
            assert_ne!(slot, 0);
            assert_eq!(slot, array);
        }
        old.join().unwrap();
        assert!(in_slot(INDEX).is_err(), "taken once");
    }
}
