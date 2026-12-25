//! Memory for the tests of stubs that load ahead: objects that end where
//! memory ends and hold junk, so that a load of what the title would not load
//! faults.

use std::sync::Mutex;

use crate::title_opt::win32::*;

/// What nothing here may follow: no address on this machine.
pub(super) const JUNK: u64 = 0xcccc_cccc_cccc_cccc;
pub(super) const PAGE: usize = 4096;

/// Memory for the lists, and a place for the title's image, of which only
/// what a test puts there exists.
pub(super) struct World {
    pub(super) image: usize,
    /// Every object: its reservation, where it starts and where it ends.
    objects: Mutex<Vec<(usize, usize, usize)>>,
}

/// The length of that place.
pub(super) const IMAGE: usize = 0xb20_0000;

/// Makes the pages of `len` bytes at `at`, in a reservation, exist.
pub(super) fn commit(at: usize, len: usize) {
    let from = at & !(PAGE - 1);
    // SAFETY: pages the caller reserved.
    let got = unsafe { VirtualAlloc(from as *const _, at + len - from, MEM_COMMIT, PAGE_EXECUTE_READWRITE) };
    assert!(!got.is_null());
}

impl World {
    pub(super) fn new() -> World {
        // SAFETY: a fresh reservation, never freed.
        let image = unsafe { VirtualAlloc(std::ptr::null(), IMAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(image, 0);
        World { image, objects: Mutex::new(Vec::new()) }
    }

    /// `len` bytes of [`JUNK`] with nothing mapped before their page and
    /// behind it: at its end, or with `front` at its start.
    pub(super) fn placed(&self, len: usize, front: bool) -> usize {
        let pages = len.div_ceil(PAGE) * PAGE;
        // SAFETY: a fresh reservation, until `clear`.
        let at = unsafe { VirtualAlloc(std::ptr::null(), pages + 2 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0);
        commit(at + PAGE, pages);
        let object = at + PAGE + if front { 0 } else { pages - len };
        // SAFETY: committed above.
        unsafe { std::ptr::write_bytes(object as *mut u8, JUNK as u8, len) };
        self.objects.lock().unwrap().push((at, object, object + len));
        object
    }

    /// Unmaps every object.
    pub(super) fn clear(&self) {
        for (at, ..) in self.objects.lock().unwrap().drain(..) {
            // SAFETY: a reservation of `placed`; nothing holds on to an object.
            assert_ne!(unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) }, 0);
        }
    }

    /// An object or a list: nothing is mapped behind its end.
    pub(super) fn object(&self, len: usize) -> usize {
        self.placed(len, false)
    }

    pub(super) fn put<T: Copy>(&self, at: usize, value: T) {
        assert!(self.holds(at, size_of::<T>()), "the test writes outside its objects");
        // SAFETY: inside an object of ours.
        unsafe { (at as *mut T).write_unaligned(value) };
    }

    /// The word at `at`, in an object.
    pub(super) fn word(&self, at: usize) -> usize {
        assert!(self.holds(at, 8));
        // SAFETY: inside an object of ours.
        unsafe { (at as *const usize).read_unaligned() }
    }

    /// Puts `value` at `rva` in the image.
    pub(super) fn global<T: Copy>(&self, rva: usize, value: T) {
        commit(self.image + rva, size_of::<T>());
        // SAFETY: committed above.
        unsafe { ((self.image + rva) as *mut T).write_unaligned(value) };
    }

    pub(super) fn holds(&self, at: usize, len: usize) -> bool {
        self.objects.lock().unwrap().iter().any(|&(_, from, to)| from <= at && at + len <= to)
    }

    pub(super) fn of_image(&self, at: usize) -> bool {
        (self.image..self.image + IMAGE).contains(&at)
    }

    /// Whether a stub may hint `at`: in an object, or a little behind its end;
    /// or what lies at a small offset of null or of junk.
    pub(super) fn near(&self, at: usize) -> bool {
        let behind = |from, len: usize| (from..from + len).contains(&at);
        self.objects.lock().unwrap().iter().any(|&(_, from, to)| behind(from, to - from + 2 * PAGE))
            || behind(0, 0x1_0000)
            || behind(JUNK as usize, 0x1_0000)
    }

    pub(super) fn write_code(&self, at: usize, code: &[u8]) {
        commit(at, code.len());
        // SAFETY: committed above; nothing runs there now.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len());
            FlushInstructionCache(GetCurrentProcess(), at as *const _, code.len());
        }
    }
}
