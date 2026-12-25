//!
//!
//! The game's program: which build of it all this is for, and reading and writing its memory.

/// The build every address here is of: 1.0.2.1 (the BLAKE3 of the title's executable).
pub const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// A `T` at an address of the game's.
///
/// # Safety
/// `at` can be read as a `T`.
pub(crate) unsafe fn get<T: Copy>(at: usize) -> T {
    // SAFETY: by contract.
    unsafe { (at as *const T).read_unaligned() }
}

/// Puts a `T` there.
///
/// # Safety
/// A `T` can be written there, and nobody else reads or writes it meanwhile.
pub(crate) unsafe fn put<T>(at: usize, value: T) {
    // SAFETY: by contract.
    unsafe { (at as *mut T).write_unaligned(value) }
}
