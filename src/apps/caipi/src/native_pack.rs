//! Functions of the title's own done by code of ours, those
//! `CAIPI_TITLE_TASKS` has no better version of (`CAIPI_NATIVE_PACK=1`, off
//! unless set; 12/24).
//!
//! - `requests`: the streamer's list of requests ([`requests`]).
//! - `cut`: the triangles that hide things and that an edge of the view may
//!   cut ([`cut`]).
//! - `rays`: rays through a mesh's tree of boxes ([`rays`]).
//!
//! `CAIPI_NATIVE_PACK_WITHOUT` leaves items out by name (commas between them).
//! All are placed once, before the title runs, and go by one byte at every
//! call, so `CAIPI_CPU_PACK=alternate` with `CAIPI_CPU_PACK_TURN=native`
//! compares both ways in one run. An item whose code in the image is not the
//! one it was written for, by its hash, is left alone, and the log says so.
//!
//! The results are the title's own, to the bit: the tests run the original
//! code beside ours (`CAIPI_PREFETCH_TEST_IMAGE`).
#![allow(clippy::undocumented_unsafe_blocks)] // the title's own structures throughout, at the places its code reads

use caipi_gpu::pack::{self, Part};

use crate::title_opt::TITLE_IMAGE_BLAKE3;

/// An item: its name and what places it, given where the image is mapped and
/// the address of the byte it goes by.
type Place = unsafe fn(usize, usize) -> Result<(), String>;
const ITEMS: [(&str, Place); 3] = [("requests", requests::install), ("cut", cut::install), ("rays", rays::install)];

/// A stretch of the title's code, from its first byte to the one after its
/// last, and the blake3 of it.
struct Code(usize, usize, &'static str);

/// Whether the image holds each of `code`, but for the loads of thread
/// variables the loader made shorter (`caipi_loader::with_the_titles_loads`).
///
/// # Safety
/// `base` is where the title's image is mapped, and the stretches lie in its
/// code.
unsafe fn same(base: usize, code: &[Code]) -> Result<(), String> {
    for &Code(from, to, expected) in code {
        let mut found = unsafe { std::slice::from_raw_parts((base + from) as *const u8, to - from) }.to_vec();
        caipi_loader::with_the_titles_loads(&mut found);
        if blake3::hash(&found).to_hex().as_str() != expected {
            return Err(format!("other code at {from:#x}"));
        }
    }
    Ok(())
}

/// `jmp [rip + 0]` and the address.
fn jump(to: usize) -> [u8; 14] {
    let mut code = [0; 14];
    code[..2].copy_from_slice(&[0xff, 0x25]);
    code[6..].copy_from_slice(&(to as u64).to_le_bytes());
    code
}

/// Has the title's function at `at` go to `ours`, called alike, while the byte
/// at `flag` is 1. `entry`: its first instructions.
///
/// # Safety
/// Whole instructions of five bytes or more that run wherever they are, none
/// but the first of which is jumped to; nothing of the image runs yet.
unsafe fn enter(at: usize, entry: &[u8], ours: usize, flag: usize) -> Result<(), String> {
    let text = |e: caipi_loader::DetourError| e.to_string();
    let ours = jump(ours);
    // mov rax, flag; cmp byte [rax], 0; je title; jmp ours; title: what was
    // there; jmp behind it
    let mut code = vec![0x48, 0xb8];
    code.extend((flag as u64).to_le_bytes());
    code.extend([0x80, 0x38, 0x00, 0x74, ours.len() as u8]);
    code.extend(ours);
    code.extend(entry);
    code.extend(jump(at + entry.len()));
    let stub = caipi_loader::place_stub(at, &code).map_err(text)?;
    let new = caipi_loader::transfer(0xe9, at, entry.len(), stub).map_err(text)?;
    unsafe { caipi_loader::patch(at, entry, &new) }.map_err(text)
}

/// The names of `raw`, and those of them no item has.
fn left_out(raw: Option<&str>) -> (Vec<String>, Vec<String>) {
    let names = raw.unwrap_or_default().split(',').map(|n| n.trim().to_ascii_lowercase()).filter(|n| !n.is_empty());
    names.partition(|name| ITEMS.iter().any(|item| item.0 == name))
}

/// Places the items the run asks for. Call after every other hook is placed
/// and before any title thread runs.
pub fn install(blake3_hex: &str, base: usize) {
    if !pack::asked(Part::Native) {
        return;
    }
    if blake3_hex != TITLE_IMAGE_BLAKE3 {
        tracing::warn!("the title's functions: unknown title hash, none is ours (CAIPI_NATIVE_PACK)");
        return;
    }
    if !(is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") && is_x86_feature_detected!("bmi2")) {
        tracing::warn!("the title's functions: no AVX2, FMA or BMI2 here, none is ours (CAIPI_NATIVE_PACK)");
        return;
    }
    let (without, unknown) = left_out(std::env::var("CAIPI_NATIVE_PACK_WITHOUT").ok().as_deref());
    if !unknown.is_empty() {
        tracing::warn!(?unknown, "CAIPI_NATIVE_PACK_WITHOUT: names no item has");
    }
    let (mut ours, mut refused) = (Vec::new(), Vec::new());
    for (name, place) in ITEMS {
        if without.iter().any(|n| n == name) {
            continue;
        }
        // SAFETY: the original image, by its hash; no title thread runs yet.
        match unsafe { place(base, pack::native_flag()) } {
            Ok(()) => ours.push(name),
            Err(e) => refused.push(format!("{name} ({e})")),
        }
    }
    tracing::info!(
        ours = ours.join(","),
        without = without.join(","),
        refused = refused.join("; "),
        "functions of the title done by code of ours (CAIPI_NATIVE_PACK)"
    );
}

/// `requests`: the streamer's list of what it was asked to hold.
///
/// Once a frame the title goes through every file it holds or wants, in 503
/// lists by the file's number (0x258b150, one list a call). Workers take the
/// lists one at a time from a counter (0x9d93f0). For each file in memory
/// that nothing changed about, which is nearly all of them, the title copies
/// the entry, calls a dozen small functions that find nothing to do, looks at
/// one bit, appends the entry to the frame's new list and adds to some sums. Its
/// time goes to memory: the entry, the file's state in the table of its kind
/// and the bit each lie anywhere, one wait after the other (12/24: 2.3 ms of
/// processor a frame with what it calls, 0.31 ms of it on the path of the
/// frame).
///
/// Here:
///
/// - a worker takes [`TAKE`] lists at a time ([`lists`]) and asks for all
///   their entries, then for all their states and bits, so that the waits
///   overlap ([`ask`]). The counter is in one line of memory with a pointer
///   the title reads for each file, and changes hands less often too;
/// - an entry with nothing to do is dealt with in one go ([`settled`]).
///   Whatever is not plainly so stays the title's: ours changes nothing
///   before it knows, and the title's loop goes on at that entry.
///
/// What is read ahead is what the title reads of the same lists: a list a
/// worker took is no one else's until all are done, and the entries read are
/// last frame's, which nothing writes meanwhile. The rest is only hinted.
mod requests {
    use std::arch::x86_64::*;
    use std::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering};

    use super::{Code, jump, same};

    /// The function for one list: (streamer, sums and lists of the worker,
    /// number of the list).
    const LIST: usize = 0x0258_b150;
    /// The head of its loop, two loads of five bytes, and what is behind.
    const HEAD: usize = 0x0258_b1f6;
    const HEAD_WAS: [u8; 10] = [0xc5, 0xf8, 0x10, 0x45, 0x00, 0xc5, 0xf8, 0x10, 0x4d, 0x0c];
    /// The end of its loop: the next entry, if there is one.
    const NEXT: usize = 0x0258_b91f;
    /// In 0x9d93f0, from the first `lock xadd` of the counter to the first
    /// instruction of the loop, and where it goes when no list is left.
    const TAKES: usize = 0x009d_9427;
    const TAKES_WAS: [u8; 16] =
        [0xf0, 0x45, 0x0f, 0xc1, 0x86, 0xe8, 0x68, 0x01, 0x00, 0x41, 0x81, 0xf8, 0xf6, 0x01, 0x00, 0x00];
    const TAKEN: usize = 0x009d_945c;

    /// Of the streamer: which of a list's two arrays is last frame's, the
    /// lists, the group that is not looked at, the function asked about files
    /// in memory, and the counter.
    const TURN: usize = 0x14;
    const LISTS: usize = 0x20;
    const LIST_LEN: usize = 0xa0;
    const SKIPPED: usize = 0x1_6700;
    const ASKED: usize = 0x1_68e0;
    const COUNTER: usize = 0x1_68e8;
    /// Of a list: the bits of the files to be kept.
    const BITS: usize = 0x38;
    /// Of a worker's block: its sums.
    const SUMS: usize = 0x60;

    const COUNT: u32 = 503;
    const NONE: u32 = 0x0fff_ffff;
    const ENTRY: usize = 28;

    /// The title's: the kinds of files by number, the frame's number, the
    /// streamer; the function [`ASKED`] names; and what kinds answer when
    /// asked whether a file is in use.
    const KINDS: usize = 0x0abc_d210;
    const FRAME: usize = 0x0764_aa00;
    const STREAMER: usize = 0x0764_b240;
    const LOADED: usize = 0x0229_48f0;
    const BY_MARKS: usize = 0x04f8_3000;
    const BY_RECORD: usize = 0x055a_b360;
    const BY_OBJECT: usize = 0x0540_60b0;
    /// Where a kind has that function in its table.
    const IN_USE: usize = 0x98;

    /// Lists a worker takes at a time, one at a time near the end so that
    /// none waits long for another.
    pub(super) const TAKE: u32 = 4;
    const SINGLE: u32 = COUNT - 24;
    /// The most entries of a list asked for ahead.
    const MOST: usize = 64;

    /// The state of a file in memory: bits 5 to 8 of [`Entry::kind`].
    const HELD: u16 = 5;
    /// The first state the title's checks (0x258be00) let pass unseen.
    const PAST: u16 = 4;

    static BASE: AtomicUsize = AtomicUsize::new(0);
    /// The address of the byte the pack goes by.
    static FLAG: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone, Copy)]
    #[repr(C)]
    struct Entry {
        file: u32,
        above: u32,
        until: i32,
        users: u16,
        holds: u16,
        /// In units of 4 or 64 KiB, by [`Self::marks`].
        size: u16,
        size_too: u16,
        users_too: u16,
        of: u8,
        group: u8,
        marks: u8,
        reasons: u8,
        kind: u16,
    }
    const _: () = assert!(size_of::<Entry>() == ENTRY);

    #[inline(always)]
    unsafe fn read<T: Copy>(at: usize) -> T {
        unsafe { (at as *const T).read_volatile() }
    }

    #[inline(always)]
    fn hint(at: usize) {
        unsafe { _mm_prefetch::<_MM_HINT_T0>(at as *const i8) };
    }

    impl Entry {
        #[inline(always)]
        fn state(&self) -> u16 {
            (self.kind >> 5) & 0xf
        }

        /// The file's place among those of its list: the word and the bit.
        #[inline(always)]
        fn bit(&self) -> (usize, u32) {
            let file = self.file & NONE;
            let at = if file == NONE { 0x0082_4a4e } else { file / COUNT };
            (at as usize / 32 * 4, at % 32)
        }

        /// The number its kind knows the file by (0x4da2470), without the
        /// kind's own in the high bits, which none of the three looks at.
        #[inline(always)]
        unsafe fn number(&self, kind: usize) -> u32 {
            let file = if self.file & NONE == NONE { NONE } else { self.file };
            file.wrapping_sub(unsafe { read::<u32>(kind + 8) }) & 0x003f_ffff
        }

        /// 0x4db64d0 as far as it can tell from the entry: whether something
        /// still wants the file, `None` if a bit of the streamer's decides.
        #[inline(always)]
        fn wanted(&self, frame: i32) -> Option<bool> {
            if self.users | self.users_too != 0 || self.reasons & 0xf1 != 0 || self.holds != 0 {
                return Some(true);
            }
            let left = self.until.wrapping_sub(frame);
            let left = (left.wrapping_add(left) >> 1).wrapping_sub(1);
            (self.until >= 0 && (left as u32) < 3).then_some(true)
        }
    }

    /// 0x4db64d0: whether something still wants the file.
    #[inline(always)]
    unsafe fn wanted(entry: &Entry, base: usize) -> bool {
        entry.wanted(unsafe { read(base + FRAME) }).unwrap_or_else(|| unsafe {
            let file = entry.file & NONE;
            let list = if file == NONE { 0xbd } else { file % COUNT };
            let (word, bit) = entry.bit();
            let bits: usize = read(read::<usize>(base + STREAMER) + LISTS + list as usize * LIST_LEN + BITS);
            read::<u32>(bits + word) >> bit & 1 != 0
        })
    }

    /// Where the title looks to tell whether a file is in use.
    #[derive(Clone, Copy)]
    enum Use {
        /// 0x4f83000: a word of marks.
        Marks(usize),
        /// 0x55ab360: bit 0 of a byte.
        Record(usize),
        /// 0x54060b0: a word that is not 0, of an object, there if the bit
        /// of a map is set.
        Object { map: usize, bit: u32, word: usize },
    }

    impl Use {
        /// For a file of `kind`, `None` if it is of no kind known here.
        #[inline(always)]
        unsafe fn of(entry: &Entry, kind: usize, base: usize) -> Option<Use> {
            unsafe {
                let ask = read::<usize>(read::<usize>(kind) + IN_USE).wrapping_sub(base);
                let number = entry.number(kind);
                // (No number at all is -1 to all three.)
                let at = if number == 0x003f_ffff { u32::MAX } else { number };
                Some(match ask {
                    BY_MARKS => Use::Marks(read::<usize>(kind + 0xe0).wrapping_add(at as usize * 2)),
                    BY_RECORD => {
                        let far = (at as i32 as i64 as usize).wrapping_mul(read(kind + 0x88));
                        Use::Record(read::<usize>(kind + 0x70).wrapping_add(far).wrapping_add(0x29))
                    }
                    BY_OBJECT => Use::Object {
                        map: read::<usize>(kind + 0x60).wrapping_add(at as usize / 8),
                        bit: at % 8,
                        word: read::<usize>(kind + 0x38)
                            .wrapping_add(at.wrapping_mul(read(kind + 0x40)) as usize)
                            .wrapping_add(8),
                    },
                    _ => return None,
                })
            }
        }

        /// The answer; for an object that is not there none, the title's code
        /// is to meet it.
        #[inline(always)]
        unsafe fn answer(self) -> bool {
            unsafe {
                match self {
                    Use::Marks(at) => {
                        let marks: u16 = read(at);
                        marks & 0x1ff & if marks & 0x80 != 0 { 0x100 } else { 0x79 } != 0
                    }
                    Use::Record(at) => read::<u8>(at) & 1 != 0,
                    Use::Object { map, bit, word } => read::<u8>(map) >> bit & 1 != 0 && read::<u32>(word) != 0,
                }
            }
        }
    }

    /// Two numbers at `at` and the one behind them, more by one, `size` and
    /// `size_too`: how the title keeps each of its sums (0x4d9e0b0). By the
    /// widths it reads and writes them, as its code and ours take turns.
    #[inline(always)]
    unsafe fn add(at: usize, one_and_size: __m128i, size_too: u64) {
        unsafe {
            let two = at as *mut __m128i;
            _mm_storeu_si128(two, _mm_add_epi64(_mm_loadu_si128(two), one_and_size));
            let last = (at + 16) as *mut u64;
            last.write_unaligned(last.read_unaligned().wrapping_add(size_too));
        }
    }

    /// 0x4d9df60 for a file of `state` 4 or more.
    #[inline(always)]
    unsafe fn count(sums: usize, entry: &Entry) {
        unsafe {
            let one = |at: usize| {
                let at = (sums + at) as *mut u64;
                at.write_unaligned(at.read_unaligned().wrapping_add(1));
            };
            let more = |at: usize, by: u64| {
                let at = (sums + at) as *mut u64;
                at.write_unaligned(at.read_unaligned().wrapping_add(by));
            };
            let state = usize::from(entry.state());
            let (mut size, mut size_too) = (0, 0);
            if entry.marks & 1 != 0 {
                one(0x10);
            } else {
                one(8);
                size = u64::from(entry.size) << if entry.marks & 8 != 0 { 16 } else { 12 };
                size_too = u64::from(entry.size_too) << if entry.marks & 0x10 != 0 { 16 } else { 12 };
                if state < usize::from(HELD) {
                    one(0x28);
                }
            }
            more(0x18, size);
            more(0x20, size_too);
            let both = _mm_set_epi64x(size as i64, 1);
            add(sums + state * 24 + 0x24f0, both, size_too);
            let group = sums + usize::from(entry.group) * 192 + 0x30;
            add(group, both, size_too);
            add(group + state * 24 + 0x18, both, size_too);
            add(sums + usize::from(entry.of) * 24 + 0x2598, both, size_too);
        }
    }

    /// Deals with the entries from `at` on that have nothing to do, as the
    /// loop at [`HEAD`] would, up to the first that may have, and gives where
    /// that is (or the end). `frame` is the title's own, RSP in the loop.
    unsafe extern "win64" fn settled(streamer: usize, mut at: usize, worker: usize, frame: usize) -> usize {
        unsafe {
            let base = BASE.load(Ordering::Relaxed);
            let list: usize = read(frame + 0x30);
            let new: usize = read(frame + 0x38);
            let end: usize = read(frame + 0x78);
            let kinds: usize = read(base + KINDS);
            while at != end {
                let entry = (at as *const Entry).read_unaligned();
                let state = entry.state();
                if state < PAST {
                    break;
                }
                if state == HELD {
                    // The title asks this one of files in memory; its answer
                    // counts only for a file something is to be done about.
                    let asked: usize = read(streamer + ASKED);
                    if asked != 0 && asked != base + LOADED {
                        break;
                    }
                    if read::<u16>(streamer + SKIPPED) != u16::from(entry.group) && !wanted(&entry, base) {
                        let kind: usize = read(kinds + usize::from(entry.of) * 8);
                        match Use::of(&entry, kind, base) {
                            Some(used) if used.answer() => {}
                            _ => break,
                        }
                    }
                }
                let (room, used) = (read::<u32>(new), read::<u32>(new + 4));
                if used == room {
                    // The title makes room.
                    break;
                }
                let (word, bit) = entry.bit();
                let kept = read::<u32>(read::<usize>(list + BITS) + word) >> bit & 1 != 0;
                let to = read::<usize>(new + 8) + used as usize * ENTRY;
                let (first, last) =
                    (_mm_loadu_si128(at as *const __m128i), _mm_loadu_si128((at + 12) as *const __m128i));
                _mm_storeu_si128((to + 12) as *mut __m128i, last);
                _mm_storeu_si128(to as *mut __m128i, first);
                if kept {
                    ((to + 8) as *mut i32).write_unaligned(read::<i32>(base + FRAME).wrapping_add(3));
                }
                ((new + 4) as *mut u32).write_volatile(used + 1);
                count(worker + SUMS, &entry);
                at += ENTRY;
            }
            at
        }
    }

    /// Asks for what the lists `from..to` will need: their heads, then their
    /// entries, then the state and the bit of each file.
    #[inline(always)]
    unsafe fn ask(streamer: usize, from: u32, to: u32) {
        unsafe {
            let base = BASE.load(Ordering::Relaxed);
            let list = |i: u32| streamer + LISTS + i as usize * LIST_LEN;
            for i in from..to {
                hint(list(i));
                hint(list(i) + 0x40);
                hint(list(i) + 0x98);
            }
            let turn: u32 = read(streamer + TURN);
            let entries = |i: u32| {
                let array = list(i) + turn as usize * 16;
                (read::<usize>(array + 8), (read::<u32>(array + 4) as usize).min(MOST))
            };
            for i in from..to {
                let (first, count) = entries(i);
                let new: usize = read(list(i) + (!turn & 1) as usize * 16 + 8);
                for line in 0..(count * ENTRY).div_ceil(64) {
                    hint(first + line * 64);
                    _mm_prefetch::<_MM_HINT_ET0>((new + line * 64) as *const i8);
                }
            }
            let kinds: usize = read(base + KINDS);
            let frame: i32 = read(base + FRAME);
            for i in from..to {
                let (first, count) = entries(i);
                let bits: usize = read(list(i) + BITS);
                for at in 0..count {
                    let entry = ((first + at * ENTRY) as *const Entry).read_unaligned();
                    hint(bits.wrapping_add(entry.bit().0));
                    if entry.state() == HELD && entry.wanted(frame).is_none() {
                        let kind: usize = read(kinds + usize::from(entry.of) * 8);
                        if kind != 0 {
                            match Use::of(&entry, kind, base) {
                                Some(Use::Marks(at) | Use::Record(at)) => hint(at),
                                Some(Use::Object { map, word, .. }) => {
                                    hint(map);
                                    hint(word);
                                }
                                None => {}
                            }
                        }
                    }
                }
            }
        }
    }

    /// The loop of 0x9d93f0: takes lists until there is none left.
    pub(super) unsafe extern "win64" fn lists(streamer: usize, worker: usize) {
        unsafe {
            let base = BASE.load(Ordering::Relaxed);
            let one: unsafe extern "win64" fn(usize, usize, u32) = std::mem::transmute(base + LIST);
            let counter = AtomicU32::from_ptr((streamer + COUNTER) as *mut u32);
            let flag = AtomicU8::from_ptr(FLAG.load(Ordering::Relaxed) as *mut u8);
            let mut near = 0;
            loop {
                let on = flag.load(Ordering::Relaxed) != 0;
                let take = if on && near < SINGLE { TAKE } else { 1 };
                let from = counter.fetch_add(take, Ordering::SeqCst);
                if from >= COUNT {
                    return;
                }
                let to = COUNT.min(from + take);
                if on {
                    ask(streamer, from, to);
                }
                for i in from..to {
                    one(streamer, worker, i);
                }
                near = to;
            }
        }
    }

    /// What the title's code at [`HEAD`] and behind it jumps to: with the
    /// byte at `flag` 1, [`settled`], called as if from the head of the loop;
    /// and what is done with its answer.
    pub(super) fn stubs(base: usize, flag: usize) -> (Vec<u8>, Vec<u8>) {
        let title = {
            let mut code = HEAD_WAS.to_vec();
            code.extend(jump(base + HEAD + HEAD_WAS.len()));
            code
        };
        // mov rax, flag; cmp byte [rax], 0; je title
        let mut call = vec![0x48, 0xb8];
        call.extend((flag as u64).to_le_bytes());
        call.extend([0x80, 0x38, 0x00, 0x74, 0]);
        let skip = call.len();
        // mov rcx, rdi; mov rdx, rbp; mov r8, r15; mov r9, rsp
        call.extend([0x48, 0x89, 0xf9, 0x48, 0x89, 0xea, 0x4d, 0x89, 0xf8, 0x49, 0x89, 0xe1]);
        // mov rax, back; push rax; jmp settled
        call.extend([0x48, 0xb8]);
        call.extend(((base + HEAD + 5) as u64).to_le_bytes());
        call.push(0x50);
        call.extend(jump(settled as *const () as usize));
        call[skip - 1] = (call.len() - skip) as u8;
        call.extend(&title);
        // mov rbp, rax; cmp rax, [rsp + 0x78]; jne title; sub rbp, 28; jmp next
        let mut back = vec![0x48, 0x89, 0xc5, 0x48, 0x3b, 0x44, 0x24, 0x78, 0x75, 18, 0x48, 0x83, 0xed, ENTRY as u8];
        back.extend(jump(base + NEXT));
        back.extend(&title);
        (call, back)
    }

    pub(super) const CODE: [Code; 13] = [
        Code(LIST, 0x0258_bdf9, "7897363b058e0f14a48c3779649a876a84c478cad669288232eb0fcf2f2112fd"),
        Code(0x0258_be00, 0x0258_ca7c, "e8ab54e4b2ca4d49c83c7a459ee82ce33eb0b0142ad6b3405136a6b67e724718"),
        Code(0x009d_93f0, 0x009d_949b, "9a704bf33f9fa7224faef039b5af72aaaeb26672db820d0f5d7fea499dde7ac8"),
        Code(0x04db_64d0, 0x04db_6594, "7a96d93c660e1d90696e070e6dbff99114e0a54931515764af460ce5f9b9748e"),
        Code(0x04db_65a0, 0x04db_65a7, "393ab4ba43222b94ed98f3f47cdee4e13312489ef62e6b7c23a71b42c719a4e9"),
        Code(0x04d9_eda0, 0x04d9_eda8, "dede96f6887ce1083ee36fd98133b5bd5635a3101fc0f8a5c63232e3294b536f"),
        Code(0x04f8_2ed0, 0x04f8_2fd0, "9cc591804ba494187e36baf22dcc62aaba7f848d884af25fa3637f344d82073d"),
        Code(0x04d9_df60, 0x04d9_e0e3, "c7f40cf1b4e824a1462f1858ccc50b64fc49704b7f3c7093231111936f26e016"),
        Code(0x04e4_f4b0, 0x04e4_f4ef, "243a9e8e9357125f5312e97e7447396f27c5fe7eb8385039e2324416bfafa155"),
        Code(0x04da_2470, 0x04da_24de, "dc0b7e668d171aa9e412a9dea853998a420764ffd5f224991f7383cfb33ad8f0"),
        Code(BY_MARKS, 0x04f8_3042, "26bb29ee5443076930be1e416fdc78b42d0aded4512fa7660bd512b0a53fdac7"),
        Code(BY_RECORD, 0x055a_b38d, "7198811f56b450ffbb52dc1effa5227eaeb9f58aa6383daaa8938d1bfbafc1de"),
        Code(BY_OBJECT, 0x0540_60c9, "65d67443de4f183c5166a8be6c9a1b4254e4df7eda2a56d87a3c6438be7e4f37"),
    ];

    /// # Safety
    /// `base` is where the original image is mapped, `flag` the address of
    /// the byte the pack goes by, and nothing of the image runs yet.
    pub(super) unsafe fn install(base: usize, flag: usize) -> Result<(), String> {
        let text = |e: caipi_loader::DetourError| e.to_string();
        unsafe {
            same(base, &CODE)?;
            same(base, &[Code(LOADED, 0x0229_4969, "334ebb646f1911aba29d688afa7ce55a766ed9906de64ef421f5f21dfef39c9d")])?;
        }
        BASE.store(base, Ordering::Relaxed);
        FLAG.store(flag, Ordering::Relaxed);
        let (call, back) = stubs(base, flag);
        let place = |at: usize, code: &[u8]| caipi_loader::place_stub(base + at, code).map_err(text);
        let (call, back, lists) =
            (place(HEAD, &call)?, place(HEAD, &back)?, place(TAKES, &jump(lists as *const () as usize))?);
        let head = [
            caipi_loader::transfer(0xe9, base + HEAD, 5, call).map_err(text)?,
            caipi_loader::transfer(0xe9, base + HEAD + 5, 5, back).map_err(text)?,
        ]
        .concat();
        // mov rcx, r14; mov rdx, rsi; call lists; jmp taken; int3s
        let mut takes = vec![0x4c, 0x89, 0xf1, 0x48, 0x89, 0xf2];
        takes.extend(caipi_loader::transfer(0xe8, base + TAKES + takes.len(), 5, lists).map_err(text)?);
        takes.extend([0xeb, (TAKEN - (TAKES + takes.len() + 2)) as u8]);
        takes.resize(TAKES_WAS.len(), 0xcc);
        let changes = [
            caipi_loader::Change { at: base + HEAD, old: HEAD_WAS.to_vec(), new: head },
            caipi_loader::Change { at: base + TAKES, old: TAKES_WAS.to_vec(), new: takes },
        ];
        // SAFETY: whole instructions of functions compared above; the only
        // branch to the first stretch (0x258b92d) goes to its first byte and
        // none goes into the second; no register the title needs behind
        // either is one ours changes.
        unsafe { caipi_loader::patch_all(&changes) }.map_err(text)
    }
}

/// `cut`: of the triangles the title draws on the processor to know what is
/// hidden, those of a mesh the edge of the view may cut (0x4dea190 and all
/// below it). The others are done by `title_tasks::visible::occluders`, which
/// leaves these to the title.
///
/// The picture is 128 by 72. The title takes each triangle by itself: two
/// branches no one can guess tell whether it is beside the picture or turned
/// away; its corners are divided by their depth, again for every triangle
/// that has them; then a call works out its edges and its depth as planes and
/// puts it on the lists of those of 4 by 3 tiles it may touch. All of it is
/// arithmetic (23/12, with the others done by ours: 0.57 ms of processor a
/// frame, 0.9 on the road).
///
/// Here eight triangles go at a time and a corner is divided once. The
/// operations and their order are the title's, so the results are, to the
/// bit. What a plane of the view does cut is still cut by the title's own
/// functions ([`CUTS`]), and so is its test of the smallest triangles
/// ([`TOUCHES`]).
mod cut {
    use std::arch::x86_64::*;
    use std::mem::MaybeUninit;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{Code, enter, same};

    /// The function for one mesh: (view, corners of four floats, three bytes a
    /// triangle, how many bytes, how many corners, where its triangles go, how
    /// many the view has), and the triangles it adds.
    const MESH: usize = 0x04de_a190;
    const MESH_WAS: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54];
    /// Whether a triangle of two pixels at most has any of 32 places on it.
    const TOUCHES: usize = 0x04de_9f00;
    type Touches = unsafe extern "win64" fn(*const [__m256; 2]) -> bool;

    /// Of the view: how many triangles each tile's lists have, the large from
    /// the front and the small from the back; the matrix by columns; what
    /// depth is multiplied by; the depth small ones are not to be beyond; which
    /// checks small ones get; the lists; two arrays for what is being cut; and
    /// what is added to a corner.
    const LARGE: usize = 0;
    const SMALL: usize = 0x30;
    const MATRIX: usize = 0x60;
    const DEPTH: usize = 0xcc;
    const BEYOND: usize = 0xf0;
    const CHECKS: usize = 0xf4;
    const TILES: usize = 0xfc;
    const TILE_LEN: usize = 0xe00;
    const CUTTING: [usize; 2] = [0x2_6900, 0x2_6908];
    const MOVED: usize = 0x2_6910;

    /// The most triangles of a view.
    const MOST: u32 = 0x700;
    /// The most corners of a mesh, and of what is to be cut.
    const CORNERS: usize = 256;
    const TO_CUT: usize = 0x2f7;

    /// What cuts triangles at a plane of the view: (from, corners, to, the
    /// plane), and the corners left. In the title's order, each behind the mark
    /// [`cut_up`] gives a corner beyond that plane, and with the plane.
    type Cut = unsafe extern "win64" fn(*const __m128, i32, *mut __m128, *const [f32; 4]) -> i32;
    #[repr(align(16))]
    struct Plane([f32; 4]);
    static CUTS: [(u8, usize, Plane); 5] = [
        (0x10, 0x04de_b200, Plane([-1.0, -1.0, 0.001, -1.0])),
        (4, 0x04de_a8e0, Plane([-1.0, -1.0, 0.001, -1.0])),
        (1, 0x04de_ab20, Plane([129.0, 73.0, 0.0, 129.0])),
        (8, 0x04de_ad60, Plane([-1.0, -1.0, 0.001, -1.0])),
        (2, 0x04de_afb0, Plane([129.0, 73.0, 0.0, 129.0])),
    ];

    static BASE: AtomicUsize = AtomicUsize::new(0);

    #[inline(always)]
    unsafe fn read<T: Copy>(at: usize) -> T {
        unsafe { (at as *const T).read_unaligned() }
    }

    /// What a mesh adds to a view.
    struct Out {
        view: usize,
        /// Where its triangles go, 64 bytes each.
        to: usize,
        /// Triangles before it, and its own so far.
        before: u32,
        own: u32,
        checks: u32,
        beyond: f32,
        touches: Touches,
    }

    impl Out {
        #[inline(always)]
        fn room(&self) -> u32 {
            MOST.saturating_sub(self.before + self.own)
        }
    }

    /// The x, y and z (or, with the last word of each, w) of four corners by
    /// two, from rows of a corner and the one four behind it.
    macro_rules! turned {
        ($rows:expr) => {{
            let [a, b, c, d] = $rows;
            let (low, low_too) = (_mm256_unpacklo_ps(a, b), _mm256_unpacklo_ps(c, d));
            let (high, high_too) = (_mm256_unpackhi_ps(a, b), _mm256_unpackhi_ps(c, d));
            [
                _mm256_shuffle_ps::<0x44>(low, low_too),
                _mm256_shuffle_ps::<0xee>(low, low_too),
                _mm256_shuffle_ps::<0x44>(high, high_too),
                _mm256_shuffle_ps::<0xee>(high, high_too),
            ]
        }};
    }

    /// Corner `which` of eight triangles, three bytes each at `bytes`.
    macro_rules! corner {
        ($from:expr, $bytes:expr, $which:expr) => {{
            let one = |lane: usize| _mm_loadu_ps($from.add(usize::from(*$bytes.add(lane * 3 + $which))).cast());
            let two = |lane: usize| _mm256_insertf128_ps::<1>(_mm256_castps128_ps256(one(lane)), one(lane + 4));
            turned!([two(0), two(1), two(2), two(3)])
        }};
    }

    /// One over `v`, by the title's two steps from the processor's guess.
    #[inline]
    #[target_feature(enable = "avx2,fma,bmi2,popcnt")]
    fn over(v: __m256) -> __m256 {
        let one = _mm256_set1_ps(1.0);
        let guess = _mm256_rcp_ps(v);
        let better = _mm256_fnmadd_ps(_mm256_fmsub_ps(guess, v, one), guess, guess);
        _mm256_fnmadd_ps(_mm256_fmsub_ps(v, better, one), better, better)
    }

    /// Two corners by the view's matrix.
    #[inline]
    #[target_feature(enable = "avx2,fma,bmi2,popcnt")]
    fn seen(matrix: &[__m256; 4], v: __m256) -> __m256 {
        let to = _mm256_fmadd_ps(_mm256_permute_ps::<0>(v), matrix[0], matrix[3]);
        let to = _mm256_fmadd_ps(_mm256_permute_ps::<0x55>(v), matrix[1], to);
        _mm256_fmadd_ps(_mm256_permute_ps::<0xaa>(v), matrix[2], to)
    }

    /// Two corners on the picture: by one over their w, but depth, which goes
    /// by the view's own number.
    #[inline]
    #[target_feature(enable = "avx2,fma,bmi2,popcnt")]
    fn placed(v: __m256, depth: __m256) -> __m256 {
        let by = _mm256_mul_ps(over(_mm256_permute_ps::<0xff>(v)), v);
        _mm256_blend_ps::<0x44>(by, _mm256_mul_ps(v, depth))
    }

    /// Two corners from `at` on; the last of an odd number twice.
    #[inline]
    #[target_feature(enable = "avx2,fma,bmi2,popcnt")]
    unsafe fn pair(from: *const __m128, at: usize, count: usize) -> __m256 {
        unsafe {
            if at + 1 < count {
                _mm256_loadu_ps(from.add(at).cast())
            } else {
                _mm256_broadcast_ps(&*from.add(at))
            }
        }
    }

    #[inline]
    #[target_feature(enable = "avx2,fma,bmi2,popcnt")]
    unsafe fn matrix(view: usize) -> [__m256; 4] {
        std::array::from_fn(|i| unsafe { _mm256_broadcast_ps(&*((view + MATRIX + i * 16) as *const __m128)) })
    }

    /// The places of the bits of `bits` (eight at most) as bytes, first to
    /// last.
    #[inline]
    #[target_feature(enable = "avx2,fma,bmi2,popcnt")]
    fn places(bits: u32) -> u64 {
        let bytes = _pdep_u64(u64::from(bits), 0x0101_0101_0101_0101) * 0xff;
        _pext_u64(0x0706_0504_0302_0100, bytes)
    }

    /// 0x4de98b0 for the first `lanes` of eight triangles of corners `at`,
    /// three bytes each at `bytes` (24 of them can be read).
    #[inline]
    #[target_feature(enable = "avx2,fma,bmi2,popcnt")]
    unsafe fn put(out: &mut Out, at: *const __m128, bytes: *const u8, lanes: usize) {
        let ([ax, ay, az, _], [bx, by, bz, _], [cx, cy, cz, _]) =
            unsafe { (corner!(at, bytes, 0), corner!(at, bytes, 1), corner!(at, bytes, 2)) };
        let minus = _mm256_set1_ps(-0.0);
        let not = |v: __m256| _mm256_xor_ps(v, minus);
        let bits = |v: __m256| _mm256_movemask_ps(v) as u32;

        // The sides, and twice the area: only what faces the eye goes on.
        let x = [_mm256_sub_ps(ax, bx), _mm256_sub_ps(bx, cx), _mm256_sub_ps(cx, ax)];
        let y = [_mm256_sub_ps(ay, by), _mm256_sub_ps(by, cy), _mm256_sub_ps(cy, ay)];
        let area = _mm256_fmsub_ps(x[0], y[2], _mm256_mul_ps(y[0], x[2]));
        let mut alive = bits(_mm256_cmp_ps::<_CMP_LT_OS>(not(area), area)) & ((1 << lanes) - 1);
        if alive == 0 {
            return;
        }

        // The box around it, and what small ones are left out for.
        let low = |a, b, c| _mm256_floor_ps(_mm256_min_ps(_mm256_min_ps(a, b), c));
        let high = |a, b, c| _mm256_max_ps(_mm256_max_ps(a, b), c);
        let (left, top) = (low(ax, bx, cx), low(ay, by, cy));
        let (right, bottom) = (high(ax, bx, cx), high(ay, by, cy));
        let long = _mm256_max_ps(_mm256_sub_ps(right, left), _mm256_sub_ps(bottom, top));
        let large = !bits(_mm256_cmp_ps::<_CMP_GE_OS>(_mm256_set1_ps(4.0), long));
        let tiny = bits(_mm256_cmp_ps::<_CMP_GE_OS>(_mm256_set1_ps(2.0), long));
        if tiny & alive != 0 {
            if out.checks & 1 != 0 {
                let beyond = _mm256_set1_ps(out.beyond);
                let far = |z| _mm256_cmp_ps::<_CMP_GT_OS>(z, beyond);
                alive &= !(tiny & bits(_mm256_and_ps(_mm256_and_ps(far(az), far(bz)), far(cz))));
            }
            if out.checks & 2 != 0 {
                let half = _mm256_set1_ps(0.5);
                let near = |v| _mm256_round_ps::<{ _MM_FROUND_TO_ZERO | _MM_FROUND_NO_EXC }>(_mm256_add_ps(v, half));
                let one = |a, b, c| {
                    let b = near(b);
                    let same = |v| _mm256_cmp_ps::<_CMP_EQ_OQ>(near(v), b);
                    _mm256_and_ps(same(a), same(c))
                };
                alive &= !(tiny & bits(_mm256_and_ps(one(ax, bx, cx), one(ay, by, cy))));
            }
        }

        // One over depth as a plane, and each side as an edge.
        let (az, bz, cz) = (over(az), over(bz), over(cz));
        let (first, last) = (_mm256_sub_ps(az, bz), _mm256_sub_ps(cz, az));
        let a = _mm256_fmsub_ps(last, y[0], _mm256_mul_ps(y[2], first));
        let b = _mm256_fmsub_ps(first, x[2], _mm256_mul_ps(last, x[0]));
        let by_area = over(area);
        let (a, b) = (_mm256_mul_ps(by_area, a), _mm256_mul_ps(by_area, b));
        let c = _mm256_fmadd_ps(b, ay, _mm256_fmadd_ps(a, ax, az));
        let edge = |i: usize, px, py| _mm256_fnmadd_ps(x[i], py, _mm256_mul_ps(y[i], px));
        let edges = [edge(0, ax, ay), edge(1, bx, by), edge(2, cx, cy)];

        // The tiles it may touch.
        let nothing = _mm256_setzero_ps();
        let tall = _mm256_set1_ps(24.0);
        let mut row: [__m256; 3] = std::array::from_fn(|i| {
            let wide = _mm256_and_ps(_mm256_cmp_ps::<_CMP_LT_OS>(y[i], nothing), _mm256_set1_ps(32.0));
            let high = _mm256_and_ps(_mm256_cmp_ps::<_CMP_NLT_US>(x[i], nothing), tall);
            _mm256_fmsub_ps(y[i], wide, _mm256_mul_ps(x[i], high))
        });
        let down: [__m256; 3] = std::array::from_fn(|i| _mm256_mul_ps(x[i], tall));
        let less = |a, b| _mm256_cmp_ps::<_CMP_LT_OS>(a, b);
        let mut ends = [[nothing; 3]; 4];
        let mut across = [nothing; 4];
        for (column, (ends, across)) in ends.iter_mut().zip(&mut across).enumerate() {
            let from = _mm256_set1_ps(column as f32 * 32.0);
            *ends = std::array::from_fn(|i| _mm256_fnmadd_ps(from, y[i], edges[i]));
            *across = _mm256_and_ps(less(from, right), less(left, _mm256_set1_ps(column as f32 * 32.0 + 32.0)));
        }
        let mut tiles = [0; 12];
        let mut any = 0;
        for line in 0..3 {
            let above = _mm256_set1_ps(line as f32 * 24.0);
            let within = _mm256_and_ps(less(top, _mm256_set1_ps(line as f32 * 24.0 + 24.0)), less(above, bottom));
            for column in 0..4 {
                let of = &ends[column];
                let inside = _mm256_and_ps(_mm256_and_ps(less(row[0], of[0]), less(row[1], of[1])), less(row[2], of[2]));
                let tile = bits(_mm256_and_ps(inside, _mm256_and_ps(within, across[column])));
                tiles[line * 4 + column] = tile;
                any |= tile;
            }
            row = std::array::from_fn(|i| _mm256_sub_ps(row[i], down[i]));
        }
        alive &= any;
        if alive == 0 {
            return;
        }

        // Each triangle's sixteen numbers side by side.
        let rows = [
            turned!([edges[0], edges[1], edges[2], c]),
            turned!([x[0], x[1], x[2], not(b)]),
            turned!([y[0], y[1], y[2], a]),
            turned!([left, right, top, bottom]),
        ];
        let triangle = |lane: usize| {
            let i = lane % 4;
            if lane < 4 {
                [_mm256_permute2f128_ps::<0x20>(rows[0][i], rows[1][i]), _mm256_permute2f128_ps::<0x20>(rows[2][i], rows[3][i])]
            } else {
                [_mm256_permute2f128_ps::<0x31>(rows[0][i], rows[1][i]), _mm256_permute2f128_ps::<0x31>(rows[2][i], rows[3][i])]
            }
        };
        let triangles: [[__m256; 2]; 8] = std::array::from_fn(triangle);
        if out.checks & 4 != 0 {
            let mut left = tiny & alive;
            while left != 0 {
                let lane = left.trailing_zeros();
                left &= left - 1;
                if !unsafe { (out.touches)(&triangles[lane as usize]) } {
                    alive &= !(1 << lane);
                }
            }
        }
        if alive.count_ones() > out.room() {
            alive = _pdep_u32((1 << out.room()) - 1, alive);
        }

        let number = out.before + out.own;
        let mut to = out.to + out.own as usize * 64;
        let mut left = alive;
        while left != 0 {
            let [first, last] = triangles[left.trailing_zeros() as usize];
            unsafe {
                _mm256_storeu_ps(to as *mut f32, first);
                _mm256_storeu_ps((to + 32) as *mut f32, last);
            }
            to += 64;
            left &= left - 1;
        }
        out.own += alive.count_ones();

        let numbers = _mm_set1_epi16(number as i16);
        for (i, tile) in tiles.into_iter().enumerate() {
            let hit = tile & alive;
            if hit == 0 {
                continue;
            }
            let list = out.view + TILES + i * TILE_LEN;
            let (large, small) = (_pext_u32(hit & large, alive), _pext_u32(hit & !large, alive));
            let front = (out.view + LARGE + i * 4) as *mut i32;
            let back = (out.view + SMALL + i * 4) as *mut i32;
            unsafe {
                if *back - *front >= 8 {
                    if large != 0 {
                        let which = _mm_cvtepu8_epi16(_mm_cvtsi64_si128(places(large) as i64));
                        let to = list as isize + *front as isize * 2;
                        _mm_storeu_si128(to as *mut __m128i, _mm_add_epi16(which, numbers));
                        *front += large.count_ones() as i32;
                    }
                    if small != 0 {
                        // (From the last place back: the first is the last.)
                        let which = _mm_cvtepu8_epi16(_mm_cvtsi64_si128(places(small).swap_bytes() as i64));
                        let to = list as isize + (*back as isize - 7) * 2;
                        _mm_storeu_si128(to as *mut __m128i, _mm_add_epi16(which, numbers));
                        *back -= small.count_ones() as i32;
                    }
                } else {
                    // The two ends are about to meet: one at a time.
                    for (mut bits, end, step) in [(large, front, 1), (small, back, -1)] {
                        while bits != 0 {
                            let to = (list as isize + *end as isize * 2) as *mut u16;
                            to.write_unaligned((number + bits.trailing_zeros()) as u16);
                            *end += step;
                            bits &= bits - 1;
                        }
                    }
                }
            }
        }
    }

    /// The bytes of the first `lanes` triangles at `bytes`, with triangles of
    /// one corner behind them.
    #[inline(always)]
    unsafe fn padded(bytes: *const u8, lanes: usize) -> [u8; 24] {
        let mut all = [0; 24];
        unsafe { std::ptr::copy_nonoverlapping(bytes, all.as_mut_ptr(), lanes * 3) };
        all
    }

    /// 0x4dea190.
    #[target_feature(enable = "avx2,fma,bmi2,popcnt")]
    unsafe extern "win64" fn mesh(
        view: usize,
        corners: *const __m128,
        bytes: *const u8,
        count: i32,
        corners_count: i32,
        to: usize,
        before: i32,
    ) -> i32 {
        unsafe {
            let base = BASE.load(Ordering::Relaxed);
            let mut out = Out {
                view,
                to,
                before: before as u32,
                own: 0,
                checks: read(view + CHECKS),
                beyond: read(view + BEYOND),
                touches: std::mem::transmute::<usize, Touches>(base + TOUCHES),
            };
            let triangles = (count.max(0) as usize).div_ceil(3);
            cut_up(&mut out, corners, bytes, triangles, (corners_count.max(0) as usize).min(CORNERS));
            out.own as i32
        }
    }

    #[inline]
    #[target_feature(enable = "avx2,fma,bmi2,popcnt")]
    unsafe fn cut_up(out: &mut Out, corners: *const __m128, bytes: *const u8, triangles: usize, count: usize) {
        unsafe {
            let mut in_view = MaybeUninit::<[__m128; CORNERS + 1]>::uninit();
            let mut on_picture = MaybeUninit::<[__m128; CORNERS + 1]>::uninit();
            let mut outside = MaybeUninit::<[u8; CORNERS + 1]>::uninit();
            let in_view = in_view.as_mut_ptr().cast::<__m128>();
            let on_picture = on_picture.as_mut_ptr().cast::<__m128>();
            let outside = outside.as_mut_ptr().cast::<u8>();
            let matrix = matrix(out.view);
            let depth = _mm256_set1_ps(read(out.view + DEPTH));
            let moved = _mm256_broadcast_ps(&*((out.view + MOVED) as *const __m128));
            for i in (0..count).step_by(2) {
                let v = seen(&matrix, pair(corners, i, count));
                _mm256_storeu_ps(in_view.add(i).cast(), v);
                _mm256_storeu_ps(on_picture.add(i).cast(), _mm256_add_ps(placed(v, depth), moved));
                // Beyond which planes: 1 right, 2 bottom, 4 left, 8 top, 16
                // near ([`CUTS`]).
                let w = _mm256_permute_ps::<0xff>(v);
                let far = _mm256_mul_ps(w, _mm256_setr_ps(129.0, 73.0, 0.0, 129.0, 129.0, 73.0, 0.0, 129.0));
                let near = _mm256_blend_ps::<0x44>(w, _mm256_set1_ps(1.0));
                let near = _mm256_mul_ps(near, _mm256_setr_ps(-1.0, -1.0, 1e-4, -1.0, -1.0, -1.0, 1e-4, -1.0));
                let far = _mm256_movemask_ps(_mm256_cmp_ps::<_CMP_LE_OS>(far, v)) as u32;
                let near = _mm256_movemask_ps(_mm256_cmp_ps::<_CMP_LE_OS>(v, near)) as u32;
                *outside.add(i) = ((far & 3) | (near & 7) << 2) as u8;
                *outside.add(i + 1) = ((far >> 4 & 3) | (near >> 4 & 7) << 2) as u8;
            }

            let mut waiting = [0u8; 48];
            let mut waiting_count = 0;
            let (mut from, mut to): (*mut __m128, *mut __m128) = (read(out.view + CUTTING[0]), read(out.view + CUTTING[1]));
            let mut to_cut = 0;
            let mut planes = 0;
            for i in (0..triangles).step_by(8) {
                let lanes = (triangles - i).min(8);
                let kept;
                let bytes = if lanes == 8 {
                    bytes.add(i * 3)
                } else {
                    kept = padded(bytes.add(i * 3), lanes);
                    kept.as_ptr()
                };
                let (mut some, mut none) = (0u32, 0u32);
                let mut of = [0u8; 8];
                for lane in 0..lanes {
                    let [a, b, c] = [0, 1, 2].map(|k| *outside.add(usize::from(*bytes.add(lane * 3 + k))));
                    none |= u32::from(a & b & c == 0) << lane;
                    of[lane] = a | b | c;
                    some |= u32::from(a | b | c != 0) << lane;
                }
                if none == 0 {
                    continue;
                }
                let [ax, ay, _, aw] = corner!(in_view, bytes, 0);
                let [bx, by, _, bw] = corner!(in_view, bytes, 1);
                let [cx, cy, _, cw] = corner!(in_view, bytes, 2);
                let mul = |a, b| _mm256_mul_ps(a, b);
                let one = _mm256_fmadd_ps(ax, mul(cw, by), mul(mul(bx, cy), aw));
                let one = _mm256_fmadd_ps(ay, mul(bw, cx), one);
                let other = _mm256_fmadd_ps(ay, mul(cw, bx), mul(mul(by, cx), aw));
                let other = _mm256_fmadd_ps(ax, mul(bw, cy), other);
                let faces = _mm256_movemask_ps(_mm256_cmp_ps::<_CMP_LT_OS>(one, other)) as u32 & none;

                let mut left = faces & !some;
                while left != 0 {
                    let lane = left.trailing_zeros() as usize;
                    left &= left - 1;
                    let three = bytes.add(lane * 3);
                    std::ptr::copy_nonoverlapping(three, waiting.as_mut_ptr().add(waiting_count * 3), 3);
                    waiting_count += 1;
                }
                if waiting_count >= 8 {
                    put(out, on_picture, waiting.as_ptr(), 8);
                    if out.room() == 0 {
                        return;
                    }
                    waiting.copy_within(24.., 0);
                    waiting_count -= 8;
                }
                let mut left = faces & some;
                while left != 0 {
                    let lane = left.trailing_zeros() as usize;
                    left &= left - 1;
                    planes |= of[lane];
                    if to_cut <= 0x2f4 {
                        for k in 0..3 {
                            *from.add(to_cut + k) = *in_view.add(usize::from(*bytes.add(lane * 3 + k)));
                        }
                        to_cut += 3;
                    }
                }
            }
            if waiting_count != 0 {
                put(out, on_picture, waiting.as_ptr(), waiting_count);
            }
            if to_cut == 0 || out.room() == 0 {
                return;
            }
            debug_assert!(to_cut <= TO_CUT);
            let mut count = to_cut as i32;
            let base = BASE.load(Ordering::Relaxed);
            for (mark, cut, plane) in &CUTS {
                if planes & mark != 0 {
                    let cut: Cut = std::mem::transmute(base + cut);
                    count = cut(from, count, to, &plane.0);
                    (from, to) = (to, from);
                }
            }
            for i in (0..count.max(0) as usize).step_by(24) {
                let corners = (count as usize - i).min(24);
                let mut on_picture = MaybeUninit::<[__m128; 26]>::uninit();
                let on_picture = on_picture.as_mut_ptr().cast::<__m128>();
                for k in (0..corners).step_by(2) {
                    let v = placed(pair(from.add(i), k, corners), depth);
                    _mm256_storeu_ps(on_picture.add(k).cast(), _mm256_add_ps(v, moved));
                }
                static IN_ORDER: [u8; 24] =
                    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23];
                let lanes = corners.div_ceil(3);
                if lanes == 8 {
                    put(out, on_picture, IN_ORDER.as_ptr(), 8);
                } else {
                    put(out, on_picture, padded(IN_ORDER.as_ptr(), lanes).as_ptr(), lanes);
                }
                if out.room() == 0 {
                    return;
                }
            }
        }
    }

    const CODE: [Code; 11] = [
        Code(MESH, 0x04de_a20d, "4dbad4fa8b11904aa276eb30ed2e8796427676663056860b13ae13e6ca4087ef"),
        Code(0x04de_a210, 0x04de_a273, "adaf5d39bc0a0a088514452adda441029125e4d1be5d16bc9f9454a8482e9e84"),
        Code(0x04de_a280, 0x04de_a79e, "973c7396063a0307646b31fd8de123d614513a1f6ef2e88ae37ab58adc4a32ea"),
        Code(0x04de_a7a0, 0x04de_a8de, "1fcab8b32cd119595a8471cc86c8bc9778e479b2a6702eb72417c181511a0234"),
        Code(0x04de_98b0, 0x04de_9efb, "6e1603a0c1ac700a31ffadc94a979ad812c18e33edf528c830f9dc290369f19d"),
        Code(TOUCHES, 0x04de_a0e1, "e01277960c17c8bb1276c31dbd3b81ef98dcd3c4557683a8175874934fc06a61"),
        Code(0x04de_a8e0, 0x04de_ab1f, "6a0f43257ff31d5f599170731b925ea93efafd242ef91ebdf68a2bed9870b937"),
        Code(0x04de_ab20, 0x04de_ad5d, "0dac9a8d4780f68fc8e939f4d77db2176a582897b3de69c1e2da78bf38cd2777"),
        Code(0x04de_ad60, 0x04de_afa9, "f93266cfa77547bafbf310e00483b82fd3aa05e2ee4adb1cb02918b187b9c1ed"),
        Code(0x04de_afb0, 0x04de_b1f9, "6037fde91756b4a7a5728556abe4e8609ccddb0871a4a87e752e8db486e5736b"),
        Code(0x04de_b200, 0x04de_b420, "08878c06e60e51e142217a6c27dff60ba25c545f82100dbcbe0d475123033a2f"),
    ];

    /// # Safety
    /// `base` is where the original image is mapped, `flag` the address of
    /// the byte the pack goes by, and nothing of the image runs yet.
    pub(super) unsafe fn install(base: usize, flag: usize) -> Result<(), String> {
        unsafe { same(base, &CODE)? };
        BASE.store(base, Ordering::Relaxed);
        // SAFETY: the first three instructions of a function compared above.
        unsafe { enter(base + MESH, &MESH_WAS, mesh as *const () as usize, flag) }
    }
}

/// `rays`: what a ray of the title's physics may meet in a mesh, by the tree of
/// boxes around its triangles (0x4febc20).
///
/// A box is six numbers of 16 bits in a node of 16 bytes. The title reads
/// three of them as two copies on its stack of the 16 bytes around each end,
/// and loads across both: the processor cannot hand such a load what two
/// stores left, and waits for them to reach the cache, four times a node. It
/// takes the two boxes of a node one after the other, and one over the ray's
/// way anew for each (23/12: 0.66 ms of processor a frame in the centre, next
/// to nothing on the road; 22/12, playing: about 0.15).
///
/// Here a box is read where it is and a node's two go together. What the
/// ray meets is asked of the title's own function ([`MEET`]), in its order.
mod rays {
    use std::arch::x86_64::*;
    use std::mem::MaybeUninit;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{Code, enter, same};

    /// The walk: (first node or null, the ray).
    const WALK: usize = 0x04fe_bc20;
    const WALK_WAS: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54];
    /// What the ray does with one triangle of the mesh.
    const MEET: usize = 0x04fe_c260;
    type Meet = unsafe extern "win64" fn(usize, *const Hit, usize, u32, usize, *const __m128, usize) -> u8;

    /// The most nodes left for later, as the title has room for.
    const MOST: usize = 1024;

    #[repr(C)]
    struct Hit {
        _of_the_title: [u8; 0x24],
        /// How far along the ray the nearest so far is.
        far: f32,
    }

    /// What the walk is for.
    #[repr(C)]
    struct Query {
        first: usize,
        hit: *const Hit,
        third: usize,
        fifth: usize,
        seventh: usize,
        _none: usize,
        sixth: __m128,
        any: u8,
    }

    #[repr(C)]
    struct Ray {
        query: *mut Query,
        _none: usize,
        far: __m128,
        /// What a box's numbers are times this and plus that.
        scale: __m128,
        moved: __m128,
        /// Where it starts, its way, and what a box grows by, all by two.
        start: __m128,
        way: __m128,
        grown: __m128,
    }

    /// Three numbers of the least and three of the most; how many nodes there
    /// are under it with itself, or the first of its triangles; how many
    /// triangles, 0 if it has two nodes instead.
    #[repr(C)]
    struct Node {
        least: [i16; 3],
        most: [i16; 3],
        next: u16,
        triangles: u8,
        _none: u8,
    }
    const _: () = assert!(size_of::<Node>() == 16);

    static BASE: AtomicUsize = AtomicUsize::new(0);

    /// The ray by twos.
    struct Two {
        far: __m256,
        scale: __m256,
        moved: __m256,
        start: __m256,
        grown: __m256,
        /// One over its way; along which axes it goes up; and along which not
        /// at all.
        over: __m256,
        up: __m256,
        level: __m256,
    }

    #[inline]
    #[target_feature(enable = "avx2,fma")]
    unsafe fn two(ray: *const Ray) -> Two {
        let both = |v: *const __m128| unsafe { _mm256_broadcast_ps(&*v) };
        unsafe {
            let way = both(&raw const (*ray).way);
            let back = _mm256_xor_ps(way, _mm256_set1_ps(-0.0));
            let guess = _mm256_rcp_ps(way);
            Two {
                far: both(&raw const (*ray).far),
                scale: both(&raw const (*ray).scale),
                moved: both(&raw const (*ray).moved),
                start: both(&raw const (*ray).start),
                grown: both(&raw const (*ray).grown),
                over: _mm256_fnmadd_ps(_mm256_fmsub_ps(guess, way, _mm256_set1_ps(1.0)), guess, guess),
                up: _mm256_cmp_ps::<_CMP_LT_OS>(back, way),
                level: _mm256_cmp_ps::<_CMP_EQ_OQ>(way, back),
            }
        }
    }

    /// How far along the ray it enters the box of `a` and that of `b`, less
    /// than 0 for one it does not.
    #[inline]
    #[target_feature(enable = "avx2,fma")]
    unsafe fn enters(ray: &Two, a: *const Node, b: *const Node) -> [__m128; 2] {
        let (none, twice) = (_mm256_setzero_ps(), _mm256_set1_ps(2.0));
        let never = _mm256_set1_ps(f32::MIN);
        // (Eight bytes for six: both ends are inside the node.)
        let ends = |a: *const i16, b: *const i16| unsafe {
            let words = _mm_unpacklo_epi64(_mm_loadl_epi64(a.cast()), _mm_loadl_epi64(b.cast()));
            let v = _mm256_cvtepi32_ps(_mm256_cvtepi16_epi32(words));
            _mm256_fmadd_ps(ray.scale, v, ray.moved)
        };
        let least = unsafe { ends((&raw const (*a).least).cast(), (&raw const (*b).least).cast()) };
        let most = unsafe { ends((&raw const (*a).most).cast(), (&raw const (*b).most).cast()) };
        let least = _mm256_fmsub_ps(twice, least, ray.grown);
        let most = _mm256_fmadd_ps(twice, most, ray.grown);
        let near = _mm256_sub_ps(_mm256_blendv_ps(most, least, ray.up), ray.start);
        let far = _mm256_sub_ps(_mm256_blendv_ps(least, most, ray.up), ray.start);
        // Along an axis it does not go: all the way if it is between the two.
        let beside = _mm256_cmp_ps::<_CMP_LE_OS>(none, _mm256_mul_ps(near, far));
        let whole = _mm256_blendv_ps(_mm256_set1_ps(f32::MAX), never, beside);
        let near = _mm256_blendv_ps(_mm256_mul_ps(near, ray.over), never, ray.level);
        let far = _mm256_blendv_ps(_mm256_mul_ps(far, ray.over), whole, ray.level);
        let near = _mm256_max_ps(
            _mm256_max_ps(_mm256_permute_ps::<0>(near), _mm256_permute_ps::<0x55>(near)),
            _mm256_permute_ps::<0xaa>(near),
        );
        let far = _mm256_min_ps(
            _mm256_min_ps(_mm256_permute_ps::<0>(far), _mm256_permute_ps::<0x55>(far)),
            _mm256_permute_ps::<0xaa>(far),
        );
        let does = _mm256_and_ps(
            _mm256_and_ps(_mm256_cmp_ps::<_CMP_LE_OS>(near, ray.far), _mm256_cmp_ps::<_CMP_LE_OS>(none, far)),
            _mm256_cmp_ps::<_CMP_LT_OS>(near, far),
        );
        let at = _mm256_blendv_ps(never, _mm256_max_ps(near, none), does);
        [_mm256_castps256_ps128(at), _mm256_extractf128_ps::<1>(at)]
    }

    #[target_feature(enable = "avx2,fma")]
    unsafe extern "win64" fn walk(first: *const Node, ray: *mut Ray) {
        unsafe {
            if first.is_null() {
                return;
            }
            let mut twice = two(ray);
            let none = _mm_setzero_ps();
            let [at, _] = enters(&twice, first, first);
            if _mm_comige_ss(at, none) == 0 {
                return;
            }
            let mut far = MaybeUninit::<[f32; MOST + 1]>::uninit();
            let mut left = MaybeUninit::<[*const Node; MOST + 1]>::uninit();
            let far = far.as_mut_ptr().cast::<f32>();
            let left = left.as_mut_ptr().cast::<*const Node>();
            _mm_store_ss(far, at);
            left.write(first);
            let mut count = 1;
            while count != 0 {
                count -= 1;
                if _mm_comilt_ss(_mm_load_ss(far.add(count)), _mm256_castps256_ps128(twice.far)) == 0 {
                    continue;
                }
                let node = left.add(count).read();
                let triangles = (*node).triangles;
                if triangles == 0 {
                    // The second is behind all of the first.
                    let one = node.add(1);
                    let skip = if (*one).triangles != 0 { 1 } else { usize::from((*one).next) };
                    let other = one.add(skip);
                    let [a, b] = enters(&twice, one, other);
                    // The nearer goes last, to be next.
                    let nearer = _mm_comigt_ss(b, a) as usize;
                    _mm_store_ss(far.add(count + nearer), a);
                    left.add(count + nearer).write(one);
                    _mm_store_ss(far.add(count + (nearer ^ 1)), b);
                    left.add(count + (nearer ^ 1)).write(other);
                    count += _mm_comige_ss(a, none) as usize + _mm_comige_ss(b, none) as usize;
                    continue;
                }
                let meet: Meet = std::mem::transmute(BASE.load(Ordering::Relaxed) + MEET);
                let from = u32::from((*node).next);
                for triangle in from..from + u32::from(triangles) {
                    let query = (*ray).query;
                    let sixth = (*query).sixth;
                    let any = meet(
                        (*query).first,
                        (*query).hit,
                        (*query).third,
                        triangle,
                        (*query).fifth,
                        &sixth,
                        (*query).seventh,
                    );
                    (*query).any |= any;
                }
                (*ray).far = _mm_set1_ps((*(*(*ray).query).hit).far);
                twice = two(ray);
            }
        }
    }

    const CODE: [Code; 1] = [Code(WALK, 0x04fe_c257, "3ccdc83b2997a1cc4aaa1436baf1748aa42b373cb85b124b7789fc65c714ebc4")];

    /// # Safety
    /// `base` is where the original image is mapped, `flag` the address of
    /// the byte the pack goes by, and nothing of the image runs yet.
    pub(super) unsafe fn install(base: usize, flag: usize) -> Result<(), String> {
        unsafe { same(base, &CODE)? };
        BASE.store(base, Ordering::Relaxed);
        // SAFETY: the first three instructions of a function compared above.
        unsafe { enter(base + WALK, &WALK_WAS, walk as *const () as usize, flag) }
    }
}

#[cfg(test)]
#[path = "native_pack_tests.rs"]
mod tests;
