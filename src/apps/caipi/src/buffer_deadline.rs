use std::sync::atomic::{AtomicUsize, Ordering::*};

use caipi_game::hooks::BufferRequest;

const UNPAUSED_CLOCK_MS: u32 = 0xA94_3768;
const BUFFER_MODULE: u32 = 0x764_A92C;
const DEADLINE: usize = 4;
const CONSOLE_FRAMES_PER_SECOND: u32 = 30;

static TITLE: AtomicUsize = AtomicUsize::new(0);

fn address(rva: u32) -> usize {
    TITLE.load(Acquire) + rva as usize
}

macro_rules! title {
    ($rva:literal, fn($($argument:ty),*) $(-> $answer:ty)?) => {
        std::mem::transmute::<usize, unsafe extern "system" fn($($argument),*) $(-> $answer)?>(address($rva))
    };
}

pub(crate) fn install(hash: &str, base: usize) -> Result<(), caipi_loader::DetourError> {
    let Some(BufferRequest {
        request: writer,
        expired: reader,
    }) = caipi_game::hooks::hooks(hash).and_then(|hooks| hooks.buffer_request)
    else {
        tracing::warn!("title buffer deadlines: no entry for this build; still counted in frames");
        return Ok(());
    };
    for f in [&writer, &reader] {
        let bytes =
            unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) };
        if bytes != f.entry {
            tracing::warn!(
                rva = f.rva,
                "title buffer deadlines: entry mismatch; still counted in frames"
            );
            return Ok(());
        }
    }
    TITLE.store(base, Release);
    unsafe {
        caipi_loader::replace(
            base + writer.rva,
            writer.entry,
            request as *const () as usize,
        )?;
        caipi_loader::replace(
            base + reader.rva,
            reader.entry,
            expired as *const () as usize,
        )?;
    }
    tracing::info!("title buffer deadlines: counted in milliseconds");
    Ok(())
}

fn now() -> u32 {
    unsafe { (address(UNPAUSED_CLOCK_MS) as *const u32).read_volatile() }
}

fn deadline_after(now: u32, frames: u32) -> u32 {
    if frames == 0 {
        return 0;
    }
    let allowed =
        (u64::from(frames) * 1000 / u64::from(CONSOLE_FRAMES_PER_SECOND)).min(0x7FFF_FFFF) as u32;
    let d = now.wrapping_add(allowed);
    if d == 0 { 1 } else { d }
}

extern "system" fn request(handle: *mut u32, bytes: u64, kind: u32, category: u32, frames: u32) {
    unsafe {
        title!(0x6B_9940, fn(*mut u32))(handle);
        let mut buffer = 0u32;
        title!(0x23D_5CD0, fn(*mut u32, u64, u32))(&mut buffer, bytes, kind);
        let mut object = 0u32;
        let module = (address(BUFFER_MODULE) as *const u32).read();
        title!(0x51D_0A60, fn(*mut u32, u32, u32))(&mut object, buffer, module);
        title!(0x4FE_FC40, fn(*mut u32, u32, u32))(handle, object, category);
        handle
            .byte_add(DEADLINE)
            .write(deadline_after(now(), frames));
    }
}

extern "system" fn expired(handle: *mut u32) -> u8 {
    unsafe {
        let deadline = handle.byte_add(DEADLINE).read();
        if deadline == 0 || title!(0x553_47E0, fn(*mut u32) -> u8)(handle) != 0 {
            return 0;
        }
        let now = now();
        let overdue = now.wrapping_sub(deadline) as i32;
        if overdue <= 0 {
            return 0;
        }
        title!(0x6B_9940, fn(*mut u32))(handle);
        tracing::warn!(
            overdue_ms = overdue as u32,
            "title buffer request: gave up waiting for memory"
        );
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_matches_console_30fps_window_and_wraps() {
        assert_eq!(deadline_after(1000, 0), 0);
        assert_eq!(deadline_after(1000, 100), 1000 + 3333);
        assert_eq!(deadline_after(u32::MAX - 10, 1), 22);
    }
}
