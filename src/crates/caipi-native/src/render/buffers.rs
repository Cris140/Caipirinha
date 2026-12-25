//! The engine's buffers: which bytes of the title's memory have a copy on the card (`docs/PC_RENDER.md`, "Memory").
//!
//! A buffer object of the engine's names bytes of the title's memory. Most are filled by the processor alone: once, when the object is
//! made, or between a lock and its unlock. The card gets a copy then, at the same address of its own space ([`Space`]). Memory in which both
//! are to see each other's writes at any time is shown to the card where it is, and nothing is ever copied. But only what was opened for that when it
//! was new ([`pieces`]). Buffers the engine only writes get no copy either: it writes them where the card has them ([`super::straight`]). The dents of a car are such buffers in streamed memory: they get a copy when the engine has filled them ([`Buffers::filled`]).
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use windows::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};

use super::files;
use super::slow::{self, On};
use super::space::{GRANULE, Space, Wants};
use super::counted::{Counted, Who};
use super::straight::Straight;
use crate::system::pieces;
use crate::title::get;

/// A buffer object of the engine's as it is now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    address: u64,
    len: u64,
    bind: u16,
    flags: u16,
}

/// Its bind bit for constants: the object then has a view record of its own.
const CONSTANTS: u16 = 4;
/// The memory flags that say it lies inside another object's bytes.
const INSIDE: u16 = 0x2040;

impl Seen {
    /// # Safety
    /// `object` is a buffer or a texture object of the engine's, alive for the call.
    unsafe fn at(object: usize) -> Seen {
        // SAFETY: the caller's.
        unsafe {
            let bind = get::<u16>(object + 0xe);
            let len = u64::from(get::<u32>(object + 8)) * u64::from(get::<u16>(object + 0xc) & 0xfff);
            let memory = get::<u64>(object + 0x18);
            Seen {
                address: if memory == 0 && bind & CONSTANTS == 0 { get::<u64>(object + 0x38) } else { memory },
                // (What programs read as constants, vertices or indices the engine makes a multiple of 16.)
                len: if bind & 7 != 0 { len.next_multiple_of(16) } else { len },
                bind,
                flags: get::<u16>(object + 0x10),
            }
        }
    }

    fn texture(&self) -> bool {
        self.flags & 0x1f80 == 0x980
    }

    /// The processor and the card see each other's writes in this memory.
    fn coherent(&self) -> bool {
        self.flags & 3 >= 2
    }
}

/// Which bytes are held for which object.
#[derive(Default)]
struct Books {
    by_object: HashMap<usize, (u64, u64)>,
    by_address: BTreeMap<(u64, usize), u64>,
}

impl Books {
    fn insert(&mut self, object: usize, address: u64, len: u64) {
        self.by_object.insert(object, (address, len));
        self.by_address.insert((address, object), len);
    }
    fn remove(&mut self, object: usize) -> Option<(u64, u64)> {
        let (address, len) = self.by_object.remove(&object)?;
        self.by_address.remove(&(address, object));
        Some((address, len))
    }
}

/// See the module.
pub(crate) struct Buffers {
    space: Arc<Space>,
    books: Mutex<Books>,
    /// Those shown where they lie, by object: address and bytes.
    in_place: Mutex<HashMap<usize, (u64, u64)>>,
    /// Is told of the view record a buffer of constants was made with (the device wrote it, not the function that says so for the others).
    constants: Box<dyn Fn(usize) + Send + Sync>,
    straight: Straight,
    counted: Counted,
    /// Is told of bytes that the card finds somewhere else from now on ([`Space::hold`]): views of them may be there already.
    moved: Box<dyn Fn(u64, u64) + Send + Sync>,
    counts: Counts,
    whys: Mutex<HashMap<String, u64>>,
}

#[derive(Default)]
struct Counts {
    made: AtomicU64,
    gone: AtomicU64,
    streamed_out: AtomicU64,
    shown: AtomicU64,
    /// Coherent ones that lie beside memory of the card's: they get a copy at each unlock.
    beside: AtomicU64,
    /// Coherent ones in memory that was not opened when it was new. They get copies, too.
    streamed: AtomicU64,
    /// Those in the block of the frames' data, which is the card's memory itself.
    framed: AtomicU64,
    nowhere: AtomicU64,
    unlocks: AtomicU64,
    /// Of those: where the engine had written into the card's memory itself.
    straight: AtomicU64,
    parts: AtomicU64,
    bytes: AtomicU64,
    filled: AtomicU64,
    microseconds: AtomicU64,
}

/// Whether the processor may read all of the bytes, of which there are some.
///
/// The game's memory comes and goes in whole pages of ours, so a byte of each is enough. (Windows has a function that says it, but it goes over all
/// the memory round the address that is of the same kind, a page at a time: up to a millisecond, and a hundred models can arrive in one frame.)
fn readable(address: u64, len: u64) -> bool {
    let next = (address + 1).next_multiple_of(GRANULE);
    std::iter::once(address).chain((next..address + len).step_by(GRANULE as usize)).all(|at| files::copied(at, &mut [0]))
}

impl Buffers {
    pub(crate) fn new(space: Arc<Space>, constants: Box<dyn Fn(usize) + Send + Sync>, moved: Box<dyn Fn(u64, u64) + Send + Sync>) -> Buffers {
        Buffers { space, books: Mutex::default(), in_place: Mutex::default(), constants, straight: Straight::new(), counted: Counted::new(), moved, counts: Counts::default(), whys: Mutex::default() }
    }

    fn in_place(&self) -> MutexGuard<'_, HashMap<usize, (u64, u64)>> {
        self.in_place.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn books(&self) -> MutexGuard<'_, Books> {
        self.books.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn why(&self, whole: &str) {
        let why = whole;
        // (Without its numbers, so that it is one reason.)
        let why = why.split(" at 0x").next().unwrap_or(why);
        let mut n = self.whys.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = n.get_mut(why) {
            *c += 1;
        } else if n.len() < 50 {
            tracing::warn!(whole, "PC renderer: a buffer the card does not get (counted from here on)");
            n.insert(why.to_owned(), 1);
        }
    }

    /// What an object says, with the title's address of its memory (the processor finds the frames' data elsewhere).
    ///
    /// # Safety
    /// As [`Seen::at`].
    unsafe fn seen(&self, object: usize) -> Seen {
        // SAFETY: the caller's.
        let mut s = unsafe { Seen::at(object) };
        s.address = self.space.title_address(s.address);
        s
    }

    /// Copies the processor's bytes at `from` to where the card reads the title's `address`.
    ///
    /// # Safety
    /// `from` is readable for `len` bytes.
    unsafe fn put(&self, address: u64, from: usize, len: u64) {
        // SAFETY: the caller's.
        match unsafe { self.space.write(address, from as *const u8, len) } {
            Ok(()) => _ = self.counts.bytes.fetch_add(len, Relaxed),
            Err(why) => self.why(&why),
        }
    }

    /// Whether a buffer both use lies in memory that was opened for the card when it was new. Opened later, by its address, a page of streamed memory
    /// would never go back to Windows, and what others write into it at that moment could be lost.
    fn may_be_shown(&self, s: &Seen) -> bool {
        /// How many are told of.
        const TOLD: u64 = 8;
        let yes = pieces::around(s.address as usize).is_some();
        if !yes && self.counts.streamed.fetch_add(1, Relaxed) < TOLD {
            tracing::info!("PC renderer: a buffer the processor and the card both use lies in streamed memory, and gets copies: {s:x?}");
        }
        yes
    }

    fn took(&self, began: Instant) {
        self.counts.microseconds.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Buffers, began.elapsed());
    }

    /// The engine made a buffer, or made it again; its first bytes are in its memory.
    ///
    /// # Safety
    /// `object` is a buffer object of the engine's, alive for the call.
    pub(crate) unsafe fn created(&self, object: usize) {
        let began = Instant::now();
        // SAFETY: the caller's.
        let s = unsafe { self.seen(object) };
        self.let_go(object);
        self.counts.made.fetch_add(1, Relaxed);
        if self.space.in_arena(s.address) {
            self.space.in_place(s.address, s.len);
            self.counts.framed.fetch_add(1, Relaxed);
            return;
        }
        if s.texture() || s.len == 0 || !Space::holds(s.address, s.len) {
            self.counts.nowhere.fetch_add(1, Relaxed);
            if s.address != 0 && s.len != 0 && !s.texture() {
                self.why(&format!("a buffer past the space's end at {:#x}: {s:?}", s.address));
            }
            return;
        }
        let shown = if s.coherent() && self.may_be_shown(&s) {
            match self.space.show(s.address, s.len, Wants::Buffer) {
                Ok(true) => {
                    self.counts.shown.fetch_add(1, Relaxed);
                    self.in_place().insert(object, (s.address, s.len));
                    true
                }
                Ok(false) => {
                    self.counts.beside.fetch_add(1, Relaxed);
                    false
                }
                Err(why) => {
                    self.why(&why);
                    false
                }
            }
        } else {
            false
        };
        if !shown {
            match self.space.hold(s.address, s.len) {
                Ok(moved) => {
                    self.books().insert(object, s.address, s.len);
                    if readable(s.address, s.len) {
                        // SAFETY: just looked.
                        unsafe { self.put(s.address, s.address as usize, s.len) };
                    } else {
                        self.why("memory the processor cannot read");
                    }
                    if moved {
                        (self.moved)(s.address, s.len);
                    }
                }
                Err(why) => self.why(&why),
            }
        }
        if s.bind & CONSTANTS != 0 {
            // SAFETY: the caller's: such an object has its record's address there.
            let record = unsafe { get::<usize>(object + 0x38) };
            if record != 0 {
                (self.constants)(record);
            }
        }
        self.took(began);
    }

    /// Whether an object is a buffer with bytes that get a copy.
    fn copies(&self, s: &Seen) -> bool {
        !s.texture() && s.len != 0 && Space::holds(s.address, s.len) && !self.space.in_arena(s.address)
    }

    /// The engine's own function has opened a lock, by its record of it: some buffers it is to write where the card has them ([`Straight`]).
    ///
    /// # Safety
    /// As [`Self::unlocked`].
    pub(crate) unsafe fn locked(&self, lock: usize) {
        // SAFETY: the caller's.
        let (from, object, mode) = unsafe { (get::<usize>(lock), get::<usize>(lock + 0x30), get::<u8>(lock + 0x3c)) };
        if from == 0 || object == 0 {
            return;
        }
        // SAFETY: the caller's.
        let s = unsafe { self.seen(object) };
        if !self.copies(&s) {
            return;
        }
        // SAFETY: the caller's: the engine's buffer, and its record of the lock, whose first word is what it hands out.
        unsafe {
            if let Some(card) = self.straight.opened(&self.space, object, (s.address, s.len), from, mode) {
                (lock as *mut usize).write_unaligned(card);
            }
        }
    }

    /// The processor is through with writing, by the engine's record of its lock (before the engine's own function ends that).
    ///
    /// # Safety
    /// `lock` is a lock of the engine's (64 bytes), its object and the memory it hands out alive for the call.
    pub(crate) unsafe fn unlocked(&self, lock: usize, who: Who) {
        const TO_READ: u8 = 1;
        // SAFETY: the caller's.
        let (from, object, mode) = unsafe { (get::<usize>(lock), get::<usize>(lock + 0x30), get::<u8>(lock + 0x3c)) };
        if from == 0 || object == 0 {
            return;
        }
        let open_still = self.straight.closed(object);
        if mode == TO_READ {
            return;
        }
        let began = Instant::now();
        // SAFETY: the caller's.
        let s = unsafe { self.seen(object) };
        if self.space.in_arena(s.address) {
            self.space.in_place(s.address, s.len);
            return;
        }
        if s.texture() {
            // Rows of texels, which the card copies from where it has memory for them.
            // SAFETY: the caller's: the lock says how many bytes it handed out.
            let len = u64::from(unsafe { get::<u32>(lock + 0x18) });
            if len != 0 && self.space.backed(from as u64, len) {
                // SAFETY: the memory of the lock.
                unsafe { self.put(from as u64, from, len) };
            }
            return;
        }
        if !self.copies(&s) {
            return;
        }
        self.counts.unlocks.fetch_add(1, Relaxed);
        if self.straight.handed(&self.space, (s.address, s.len), from) {
            self.space.written_straight(s.address, s.len);
            self.counts.straight.fetch_add(1, Relaxed);
            return;
        }
        // SAFETY: the caller's: what was written, if the engine says it (from the first byte of the whole).
        let [begin, end] = unsafe { get::<[u64; 2]>(lock + 0x20) };
        let inside = s.flags & INSIDE != 0;
        let part = !inside && begin < end && end <= s.len;
        self.counts.parts.fetch_add(u64::from(part), Relaxed);
        // (Inside another object's bytes the pointer says where.)
        let address = if inside { from as u64 } else { s.address };
        // (Memory both see has nothing to copy.)
        let own = !inside && self.space.pointer(address) != Some(address as *mut u8);
        let whole = (s.address, s.len);
        let alone = own && !open_still && self.books().by_object.get(&object) == Some(&whole);
        // SAFETY: the caller's: a call of the engine's, by whom it says.
        let wrote = if part || inside || self.straight.takes(&self.space, object, whole, alone, who) { None } else { unsafe { self.counted.wrote(who, s.len) } };
        let (at, mut len) = match wrote {
            _ if part => (begin, end - begin),
            Some(len) => (0, len),
            None => (0, s.len),
        };
        // SAFETY: the memory of the lock, or the part of it that was written.
        unsafe {
            if len != 0 {
                self.put(address + at, from + at as usize, len);
            }
            if own && let Some(wrote) = wrote && !self.counted.rest_is_there(&self.space, who, whole, wrote) {
                self.put(address, from, s.len);
                len = s.len;
            }
        }
        if own {
            self.straight.copied(&self.space, object, whole, len, alone, who);
        }
        self.took(began);
    }

    /// The processor wrote a buffer's bytes without a lock (the engine's copies of vertices for its editor).
    ///
    /// # Safety
    /// As [`Self::created`].
    pub(crate) unsafe fn filled(&self, object: usize) {
        let held = self.books().by_object.get(&object).copied();
        if let Some((address, len)) = held {
            self.counts.filled.fetch_add(1, Relaxed);
            self.straight.filled(object);
            // SAFETY: the memory of a live buffer of the engine's.
            unsafe { self.put(address, address as usize, len) };
        }
    }

    /// The engine gives a buffer's memory up.
    pub(crate) fn released(&self, object: usize) {
        if self.let_go(object) {
            self.counts.gone.fetch_add(1, Relaxed);
        }
    }

    fn let_go(&self, object: usize) -> bool {
        self.straight.gone(object);
        let both = self.in_place().remove(&object);
        if let Some((address, len)) = both {
            self.space.no_longer(address, len);
        }
        let held = self.books().remove(object);
        if let Some((address, len)) = held {
            self.space.let_go(address, len);
        }
        held.is_some()
    }

    /// Streamed memory goes back: the buffers that lie in it are gone, whatever becomes of their objects.
    pub(crate) fn streamed_out(&self, address: u64, len: u64) {
        let (objects, gone): (Vec<usize>, Vec<(u64, u64)>) = {
            let mut b = self.books();
            let objects: Vec<usize> = b.by_address.range((address, 0)..(address + len.max(1), 0)).map(|((_, object), _)| *object).collect();
            objects.into_iter().filter_map(|o| Some((o, b.remove(o)?))).unzip()
        };
        objects.into_iter().for_each(|o| self.straight.gone(o));
        let both: Vec<_> = self.in_place().extract_if(|_, (a, _)| a.wrapping_sub(address) < len.max(1)).map(|(_, bytes)| bytes).collect();
        both.into_iter().for_each(|(address, len)| self.space.no_longer(address, len));
        self.counts.streamed_out.fetch_add(gone.len() as u64, Relaxed);
        for (address, len) in gone {
            self.space.let_go(address, len);
        }
    }

    /// Every buffer there is, by address: its bytes, bind and memory flags, whether the card reads the title's own memory there, and for those
    /// that are meant to be read there what the system says of that memory.
    ///
    /// # Safety
    /// The engine makes and releases no buffer meanwhile (else a line is wrong).
    pub(crate) unsafe fn all(&self) -> String {
        let meant = self.in_place().clone();
        let mut all: Vec<(u64, u64, usize, bool)> = self.books().by_object.iter().map(|(&o, &(a, len))| (a, len, o, false)).collect();
        all.extend(meant.into_iter().map(|(o, (a, len))| (a, len, o, true)));
        all.sort_unstable();
        let mut text = String::new();
        for (address, len, object, meant) in all {
            // SAFETY: the caller's: an object that is alive.
            let s = unsafe { Seen::at(object) };
            let there = self.space.pointer(address) == Some(address as *mut u8);
            text += &format!("{address:#x} +{len:#x} object {object:#x} bind {:#x} flags {:#x} {}", s.bind, s.flags, if there { "title" } else { "card" });
            if meant {
                let mut m = MEMORY_BASIC_INFORMATION::default();
                // SAFETY: a plain query into our own structure.
                unsafe { VirtualQuery(Some(address as *const _), &mut m, size_of_val(&m)) };
                text += &format!(
                    " MEANT allocation {:#x} region {:#x} +{:#x} protect {:#x} type {:#x}",
                    m.AllocationBase as usize, m.BaseAddress as usize, m.RegionSize, m.Protect.0, m.Type.0
                );
            }
            text.push('\n');
        }
        text
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let held = self.books().by_object.len();
        format!(
            "buffers: {} made ({} shown in place, {} beside memory of the card's, {} in the frames' data, {} without memory), {} gone, {} streamed out, {held} held; {} unlocks ({} of a part, {} with nothing to copy), \
             {} filled; {} MiB copied, {:.1} ms; {:?}",
            n(&c.made),
            n(&c.shown),
            n(&c.beside),
            n(&c.framed),
            n(&c.nowhere),
            n(&c.gone),
            n(&c.streamed_out),
            n(&c.unlocks),
            n(&c.parts),
            n(&c.straight),
            n(&c.filled),
            n(&c.bytes) >> 20,
            n(&c.microseconds) as f64 / 1000.0,
            self.whys.lock().unwrap_or_else(|e| e.into_inner()),
        ) + "; " + &self.straight.line() + "; " + &self.counted.line()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::by_turns::ByTurns;
    use crate::render::testgpu::Gpu;
    use windows::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

    /// Memory at an address of the title's, for good.
    fn memory(at: usize, bytes: usize) -> usize {
        // SAFETY: a plain reservation of our own.
        let p = unsafe { VirtualAlloc(Some(at as *const _), bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_eq!(p, at, "the place is free");
        p
    }

    fn put<T>(at: usize, value: T) {
        // SAFETY: memory of the test's.
        unsafe { (at as *mut T).write_unaligned(value) }
    }

    /// An engine's buffer: its bytes' address, count, stride, bind and memory flags.
    fn object(address: usize, count: u32, stride: u16, bind: u16, flags: u16) -> Box<[u64; 9]> {
        let o = Box::new([0u64; 9]);
        let at = o.as_ptr() as usize;
        put(at + 8, count);
        put(at + 0xc, stride);
        put(at + 0xe, bind);
        put(at + 0x10, flags);
        put(at + 0x18, address);
        o
    }

    fn lock(pointer: usize, object: usize, part: [u64; 2], mode: u8) -> Box<[u64; 8]> {
        let l = Box::new([0u64; 8]);
        let at = l.as_ptr() as usize;
        put(at, pointer);
        put(at + 0x20, part);
        put(at + 0x30, object);
        put(at + 0x3c, mode);
        l
    }

    #[test]
    fn bytes_with_a_page_missing_are_not_read() {
        const AT: usize = 0x9_4e00_0000;
        const BYTES: usize = 4 * GRANULE as usize;
        // Memory behind the first, the second and the fourth page.
        // SAFETY: plain reservations of our own.
        unsafe {
            assert_eq!(VirtualAlloc(Some(AT as *const _), BYTES, MEM_RESERVE, PAGE_READWRITE) as usize, AT, "the place is free");
            for page in [0, 1, 3] {
                assert!(!VirtualAlloc(Some((AT + page * GRANULE as usize) as *const _), GRANULE as usize, MEM_COMMIT, PAGE_READWRITE).is_null());
            }
        }
        let (at, page) = (AT as u64, GRANULE);
        for (from, len, there) in [
            (0, 1, true),
            (0, 2 * page, true),
            (page - 1, 2, true),
            (8, 2 * page - 8, true),
            (8, 2 * page - 7, false),
            (2 * page - 1, 1, true),
            (2 * page - 1, 2, false),
            (2 * page, 16, false),
            (page, 3 * page, false),
            (3 * page, page, true),
            (3 * page + 5, page, false),
        ] {
            assert_eq!(readable(at + from, len), there, "{from:#x} +{len:#x}");
        }
        assert!(!readable(0x10, 16));
    }

    #[test]
    fn the_card_has_what_the_processor_wrote_as_long_as_the_buffer_lives() {
        let Some(gpu) = Gpu::get() else { return };
        const AT: usize = 0x9_4000_0000;
        let m = memory(AT, 1 << 20);
        let space = Arc::new(Space::new(&gpu.device).expect("the space"));
        let (told, went) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
        let buffers = Buffers::new(space.clone(), {
            let told = told.clone();
            Box::new(move |record| told.lock().unwrap().push(record))
        }, {
            let went = went.clone();
            Box::new(move |address, len| went.lock().unwrap().push((address, len)))
        });
        // SAFETY: the card's memory behind an address the test has backed.
        let on_card = |at: usize| unsafe { space.pointer(at as u64).expect("memory of the card's").cast::<u32>().read_unaligned() };
        let at = |o: &Box<[u64; 9]>| o.as_ptr() as usize;

        // Made with bytes in it, 20 of them rounded up to 32 (vertices).
        put(m + 0x100, [1u32, 2, 3, 4, 5]);
        let a = object(m + 0x100, 5, 4, 1, 0);
        // SAFETY: objects and locks of the test's, here and below.
        unsafe { buffers.created(at(&a)) };
        assert_eq!([0, 4, 16].map(|i| on_card(m + 0x100 + i)), [1, 2, 5]);
        assert_eq!(buffers.books().by_object[&at(&a)], ((m + 0x100) as u64, 32));
        // Written again, but the lock says only which part; then all of it; a lock to read changes nothing.
        put(m + 0x100, [10u32, 20, 30, 40, 50]);
        unsafe { buffers.unlocked(lock(m + 0x100, at(&a), [4, 12], 2).as_ptr() as usize, Who::default()) };
        assert_eq!([0, 4, 8, 12].map(|i| on_card(m + 0x100 + i)), [1, 20, 30, 4]);
        put(m + 0x100, [11u32, 21]);
        unsafe { buffers.unlocked(lock(m + 0x100, at(&a), [0, 0], 1).as_ptr() as usize, Who::default()) };
        assert_eq!(on_card(m + 0x100), 1);
        unsafe { buffers.unlocked(lock(m + 0x100, at(&a), [0, 0], 2).as_ptr() as usize, Who::default()) };
        assert_eq!([0, 4, 8].map(|i| on_card(m + 0x100 + i)), [11, 21, 30]);
        // Without a lock.
        put(m + 0x100, 12u32);
        unsafe { buffers.filled(at(&a)) };
        assert_eq!(on_card(m + 0x100), 12);

        // Memory both write is shown in place, if it was opened when it was new: nothing is copied, nothing is held.
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        let new = pieces::new(1 << 20, 0).expect("a piece") + 0x2_0000;
        let b = object(new, 64, 4, 0, 2);
        unsafe { buffers.created(at(&b)) };
        put(new, 77u32);
        assert_eq!((on_card(new), space.pointer(new as u64).unwrap() as usize), (77, new));
        // Streamed memory was not: a copy when it is made and whenever the engine has filled it, and Windows gets the page back.
        let dents = object(m + 0x8_0000, 16, 4, 1, 2);
        put(m + 0x8_0000, 70u32);
        unsafe { buffers.created(at(&dents)) };
        put(m + 0x8_0000, 71u32);
        assert_eq!((space.is_shown((m + 0x8_0000) as u64), on_card(m + 0x8_0000)), (false, 70));
        unsafe { buffers.filled(at(&dents)) };
        assert_eq!((on_card(m + 0x8_0000), space.opened_by_address()), (71, 0));
        buffers.released(at(&dents));
        // SAFETY: memory of the test's that nobody has any more.
        unsafe { VirtualFree((m + 0x8_0000) as *mut _, 0x1_0000, MEM_DECOMMIT) }.expect("the page goes back");
        // Shown because a view of it came first: the buffer has the card's memory all the same, and who has views of it is told.
        let early = (m + 0x5_0000) as u64;
        assert_eq!(space.show(early, 64, Wants::Perhaps), Ok(true));
        let f = object(m + 0x5_0000, 16, 4, 0, 0);
        put(m + 0x5_0000, 8u32);
        unsafe { buffers.created(at(&f)) };
        assert_eq!((space.is_shown(early), on_card(m + 0x5_0000), std::mem::take(&mut *went.lock().unwrap())), (false, 8, vec![(early, 64)]));
        put(m + 0x5_0000, 9u32);
        assert_eq!(on_card(m + 0x5_0000), 8);
        buffers.released(at(&f));
        // The one both use goes, and nobody needs the title's memory there any more; made again it does.
        assert!(!space.may_go(new as u64));
        buffers.released(at(&b));
        assert!(space.may_go(new as u64));
        unsafe { buffers.created(at(&b)) };
        unsafe { buffers.created(at(&b)) };
        buffers.released(at(&b));
        assert!(space.may_go(new as u64) && went.lock().unwrap().is_empty());
        // Beside memory of the card's it gets a copy like the others.
        put(m + 0x200, 5u32);
        let c = object(m + 0x200, 4, 4, 0, 3);
        unsafe { buffers.created(at(&c)) };
        put(m + 0x200, 6u32);
        assert_eq!(on_card(m + 0x200), 5);
        unsafe { buffers.unlocked(lock(m + 0x200, at(&c), [0, 0], 2).as_ptr() as usize, Who::default()) };
        assert_eq!(on_card(m + 0x200), 6);

        // Constants: the record is passed on.
        let d = object(m + 0x3000, 4, 16, CONSTANTS, 0);
        put(at(&d) + 0x38, 0x1234usize);
        unsafe { buffers.created(at(&d)) };
        assert_eq!(*told.lock().unwrap(), [0x1234]);

        // Gone: by the engine's word, by streaming, and because the object was made again.
        let far = memory(AT + (32 << 20), 1 << 20);
        buffers.released(at(&a));
        buffers.released(at(&a));
        put(at(&d) + 0x18, far);
        unsafe { buffers.created(at(&d)) };
        assert_eq!(buffers.books().by_address.keys().copied().collect::<Vec<_>>(), [((m + 0x200) as u64, at(&c)), (far as u64, at(&d))]);
        assert!(space.backed(far as u64, 64));
        buffers.streamed_out(far as u64, 0x1000);
        assert_eq!(buffers.books().by_object.len(), 1);
        buffers.released(at(&d));
        // (The memory goes some frames later, and only what nobody holds.)
        (0..10).for_each(|_| space.frame());
        assert!(space.backed((m + 0x200) as u64, 16) && !space.backed(far as u64, 16));
        // An object whose memory cannot be read has some on the card all the same.
        let e = object(AT + (64 << 20), 4, 4, 0, 0);
        unsafe { buffers.created(at(&e)) };
        assert_eq!(buffers.whys.lock().unwrap().keys().cloned().collect::<Vec<_>>(), ["memory the processor cannot read"]);
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn what_the_engine_only_writes_it_writes_where_the_card_has_it() {
        let Some(gpu) = Gpu::get() else { return };
        const AT: usize = 0x9_6000_0000;
        const PAGE: usize = GRANULE as usize;
        let m = memory(AT, 64 * PAGE);
        let space = Arc::new(Space::new(&gpu.device).expect("the space"));
        let made = |says| {
            let mut b = Buffers::new(space.clone(), Box::new(|_| ()), Box::new(|_, _| ()));
            b.straight = Straight::with(ByTurns::says(says));
            b.counted = Counted::with(ByTurns::says(None));
            b
        };
        let buffers = made(None);
        // SAFETY: the card's memory behind an address the test has backed; memory of the test's.
        let on_card = |at: usize| unsafe { space.pointer(at as u64).expect("memory of the card's").cast::<u32>().read_unaligned() };
        let title = |at: usize| unsafe { (at as *const u32).read_unaligned() };
        let at = |o: &Box<[u64; 9]>| o.as_ptr() as usize;
        let who = |at, rbx| Who { at, rbx, ..Who::default() };
        let (writer, other, instances) = (who(0x2bd_25ba, 0), who(0x1234, 0), who(0x7_58e8, 2));
        // Opens a lock as the engine does (with the title's memory in it), and says what its caller gets.
        let open = |b: &Buffers, address: usize, o: &Box<[u64; 9]>, mode: u8| {
            let l = lock(address, at(o), [0, 0], mode);
            // SAFETY: objects and locks of the test's, here and below.
            unsafe { b.locked(l.as_ptr() as usize) };
            let given = l[0] as usize;
            (l, given)
        };
        let close = |b: &Buffers, l: Box<[u64; 8]>, who| unsafe { b.unlocked(l.as_ptr() as usize, who) };
        let copied = |b: &Buffers| b.counts.bytes.load(Relaxed);

        // Three and a bit granules; the first lock's bytes are copied, the next one's are there.
        let (a, len) = (m + 0x100, 200_000);
        let end = a + len - 4;
        let o = object(a, len as u32 / 4, 4, 0, 0);
        put(end, 1u32);
        unsafe { buffers.created(at(&o)) };
        let (l, given) = open(&buffers, a, &o, 2);
        assert_eq!(given, a);
        put(end, 2u32);
        close(&buffers, l, writer);
        assert_eq!((on_card(end), copied(&buffers)), (2, 2 * len as u64));
        let (l, given) = open(&buffers, a, &o, 2);
        assert_eq!((given, given + len - 4), (space.pointer(a as u64).unwrap() as usize, space.pointer(end as u64).unwrap() as usize));
        assert_ne!(given, a);
        let before = space.stamp(end as u64, 4).unwrap();
        put(given + len - 4, 3u32);
        assert_eq!((on_card(end), title(end)), (3, 2));
        // A second one meanwhile gets the same.
        let (second, too) = open(&buffers, a, &o, 5);
        assert_eq!(too, given);
        close(&buffers, l, writer);
        close(&buffers, second, other);
        assert_eq!((on_card(end), copied(&buffers), buffers.counts.straight.load(Relaxed)), (3, 2 * len as u64, 2));
        assert_eq!(space.stamp(end as u64, 4), Some(before + 2), "who has copies of it is told");
        // Whoever reads gets the title's memory, with the card's bytes, and from then on all is copied.
        let (l, given) = open(&buffers, a, &o, 1);
        assert_eq!((given, title(end)), (a, 3));
        close(&buffers, l, other);
        for n in [4u32, 5] {
            let (l, given) = open(&buffers, a, &o, 2);
            assert_eq!(given, a);
            put(end, n);
            close(&buffers, l, writer);
            assert_eq!(on_card(end), n);
        }
        // Made again it is another. Gone and made again too, wherever it is then.
        let one = |b: &Buffers, address: usize, o: &Box<[u64; 9]>, who| {
            let (l, given) = open(b, address, o, 2);
            close(b, l, who);
            given != address
        };
        unsafe { buffers.created(at(&o)) };
        assert_eq!([0; 3].map(|_| one(&buffers, a, &o, writer)), [false, true, true]);
        buffers.released(at(&o));
        unsafe { buffers.created(at(&o)) };
        assert_eq!([0; 2].map(|_| one(&buffers, a, &o, writer)), [false, true]);
        buffers.streamed_out(m as u64, GRANULE);
        unsafe { buffers.created(at(&o)) };
        assert_eq!([0; 2].map(|_| one(&buffers, a, &o, other)), [false, false], "nothing is known of who writes there");
        // Not while another lock is open, whose title's memory somebody still writes.
        let (l, _) = open(&buffers, a, &o, 2);
        assert_eq!([0; 2].map(|_| one(&buffers, a, &o, writer)), [false, false]);
        close(&buffers, l, writer);
        assert!(one(&buffers, a, &o, writer));
        // Filled without a lock: that is copied, and so is all from then on.
        put(end, 6u32);
        unsafe { buffers.filled(at(&o)) };
        assert_eq!((on_card(end), [0; 2].map(|_| one(&buffers, a, &o, writer))), (6, [false, false]));

        // Instances: so many as the caller has counted.
        let i = object(m + 8 * PAGE, 16, 64, 0, 0);
        unsafe { buffers.created(at(&i)) };
        [0, 64, 128].into_iter().for_each(|n| put(m + 8 * PAGE + n, 7u32));
        let before = copied(&buffers);
        assert!(!one(&buffers, m + 8 * PAGE, &i, instances));
        assert_eq!(([0, 64, 128].map(|n| on_card(m + 8 * PAGE + n)), copied(&buffers) - before), ([7, 7, 0], 128));

        // In pieces for the processor: the first granule has another's memory, and what lies behind that is somebody's.
        let small = [1, 0].map(|n| object(m + (16 + n) * PAGE, 4, 4, 0, 0));
        small.iter().for_each(|o| unsafe { buffers.created(at(o)) });
        let p = object(m + 16 * PAGE, 3 * PAGE as u32 / 4, 4, 0, 0);
        unsafe { buffers.created(at(&p)) };
        assert_eq!([0; 3].map(|_| one(&buffers, m + 16 * PAGE, &p, writer)), [false; 3]);
        assert!(buffers.line().contains("3 times one was in pieces"), "{}", buffers.line());

        // By turns: when the time is over the title's memory has what the card has.
        let by_turns = made(Some("1,0"));
        let t = object(m + 24 * PAGE, 2 * PAGE as u32 / 4, 4, 0, 0);
        let last = m + 26 * PAGE - 4;
        unsafe { by_turns.created(at(&t)) };
        assert!(!one(&by_turns, m + 24 * PAGE, &t, writer));
        let (l, given) = open(&by_turns, m + 24 * PAGE, &t, 2);
        put(given + 2 * PAGE - 4, 8u32);
        assert!(by_turns.line().contains("straight on: 1 buffers"));
        close(&by_turns, l, writer);
        assert_eq!((on_card(last), title(last)), (8, 0));
        assert_eq!([0; 2].map(|_| one(&by_turns, m + 24 * PAGE, &t, writer)), [false; 2]);
        assert_eq!((on_card(last), title(last)), (8, 8));
        assert!(by_turns.line().contains("straight off: 0 buffers"));
        assert_eq!([0; 2].map(|_| one(&by_turns, m + 24 * PAGE, &t, writer)), [false, true]);
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn so_much_is_copied_as_the_engine_has_counted() {
        let Some(gpu) = Gpu::get() else { return };
        const AT: usize = 0x9_7000_0000;
        const PAGE: usize = GRANULE as usize;
        const LEN: usize = 3 * PAGE;
        let m = memory(AT, 64 * PAGE);
        let space = Arc::new(Space::new(&gpu.device).expect("the space"));
        let made = |says| {
            let mut b = Buffers::new(space.clone(), Box::new(|_| ()), Box::new(|_, _| ()));
            b.straight = Straight::with(ByTurns::says(None));
            b.counted = Counted::with(ByTurns::says(says));
            b
        };
        // SAFETY: the card's memory behind an address the test has backed.
        let on_card = |at: usize| unsafe { space.pointer(at as u64).expect("memory of the card's").cast::<u32>().read_unaligned() };
        let at = |o: &Box<[u64; 9]>| o.as_ptr() as usize;
        // What the engine has at the place that ends the lock of a list of numbers: how many there are.
        let mut record = [0u32; 10];
        let mut unlock = |b: &Buffers, address: usize, o: &Box<[u64; 9]>, place, count: u32| {
            let l = lock(address, at(o), [0, 0], 2);
            record[9] = count;
            let rsi = if place == 0xa0_5d85 { record.as_ptr() as u64 } else { u64::from(count) };
            let before = b.counts.bytes.load(Relaxed);
            // SAFETY: objects and locks of the test's.
            unsafe {
                b.locked(l.as_ptr() as usize);
                b.unlocked(l.as_ptr() as usize, Who { at: place, rsi, ..Who::default() });
            }
            b.counts.bytes.load(Relaxed) - before
        };
        const LIST: usize = 0xa0_5d85;
        const COPIED: usize = 0x16f_0544;

        let b = made(None);
        let o = object(m, LEN as u32 / 4, 4, 0, 0);
        put(m + LEN - 4, 1u32);
        unsafe { b.created(at(&o)) };
        assert_eq!(on_card(m + LEN - 4), 1);
        // Nothing, two, and as many as there is room for.
        assert_eq!(unlock(&b, m, &o, LIST, 0), 0);
        (0..3).for_each(|n| put(m + 4 * n, 7u32));
        assert_eq!((unlock(&b, m, &o, LIST, 3), [0, 1, 2].map(|n| on_card(m + 4 * n))), (12, [7; 3]));
        put(m + LEN - 4, 2u32);
        assert_eq!((unlock(&b, m, &o, LIST, LEN as u32 / 4), on_card(m + LEN - 4)), (LEN as u64, 2));
        assert_eq!(unlock(&b, m, &o, LIST, LEN as u32 / 4 + 1), LEN as u64, "a number that cannot be: all of it");
        assert_eq!(unlock(&b, m, &o, 0x1234, 1), LEN as u64, "a place that says nothing");
        assert!(b.line().ends_with("since the start: all of it was there"), "{}", b.line());

        // A place whose buffers are written where the card has them: all is copied once for that. One in pieces gets what was counted.
        let w = object(m + 8 * PAGE, LEN as u32 / 4, 4, 0, 0);
        unsafe { b.created(at(&w)) };
        assert_eq!([0; 3].map(|_| unlock(&b, m + 8 * PAGE, &w, COPIED, 2)), [LEN as u64, 0, 0]);
        let small = [1, 0].map(|n| object(m + (16 + n) * PAGE, 4, 4, 0, 0));
        small.iter().for_each(|o| unsafe { b.created(at(o)) });
        let p = object(m + 16 * PAGE, LEN as u32 / 4, 4, 0, 0);
        unsafe { b.created(at(&p)) };
        assert_eq!([0; 3].map(|_| unlock(&b, m + 16 * PAGE, &p, COPIED, 2)), [136; 3]);

        // Were more written than counted, it is seen when it is looked at, and then all is copied: from then on always, there.
        put(m + 16 * PAGE + 4096, 9u32);
        assert_eq!(on_card(m + 16 * PAGE + 4096), 0);
        let copied: Vec<_> = (0..200).map(|_| unlock(&b, m + 16 * PAGE, &p, COPIED, 2)).collect();
        let seen = copied.iter().position(|n| *n != 136).expect("looked at");
        assert_eq!(copied[seen], 136 + LEN as u64);
        assert!(copied[seen + 1..].iter().all(|n| *n == LEN as u64));
        assert_eq!(on_card(m + 16 * PAGE + 4096), 9);
        assert!(b.line().contains("NOT there at +0x16f0544"));
        assert_eq!(unlock(&b, m, &o, LIST, 3), 12, "the other place is believed still");

        // By turns.
        let turns = made(Some("0,1"));
        let o = object(m + 24 * PAGE, LEN as u32 / 4, 4, 0, 0);
        unsafe { turns.created(at(&o)) };
        assert_eq!(unlock(&turns, m + 24 * PAGE, &o, LIST, 1), LEN as u64);
        assert!(turns.line().contains("counted off"));
        assert_eq!(unlock(&turns, m + 24 * PAGE, &o, LIST, 1), 4);
        assert!(turns.line().contains("counted on"));
        assert!(gpu.complaints().is_empty());
    }
}
