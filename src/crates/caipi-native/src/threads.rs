//! The other threads of this process, by name. (In the place of what the project this crate is adapted from added to its loader for it,
//! GPL-3.0-or-later.)
use windows::Win32::Foundation::{CloseHandle, HLOCAL, LocalFree};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
};

/// The system's numbers of those whose name begins like this. (One that ends in the meantime is left out.)
pub(crate) fn named(begins: &str) -> Vec<u32> {
    let mut all = Vec::new();
    // SAFETY: plain queries: a list of the threads that is closed again, with an entry that says its size.
    unsafe {
        let (process, this) = (GetCurrentProcessId(), GetCurrentThreadId());
        let Ok(list) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else { return all };
        let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut more = Thread32First(list, &mut entry);
        while more.is_ok() {
            if entry.th32OwnerProcessID == process && entry.th32ThreadID != this {
                all.push(entry.th32ThreadID);
            }
            more = Thread32Next(list, &mut entry);
        }
        let _ = CloseHandle(list);
    }
    all.retain(|&id| name(id).is_some_and(|name| name.starts_with(begins)));
    all
}

fn name(id: u32) -> Option<String> {
    // SAFETY: a handle for the one question, closed behind it; the text is Windows', and goes back to it.
    unsafe {
        let thread = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, id).ok()?;
        let said = GetThreadDescription(thread);
        let _ = CloseHandle(thread);
        let text = said.ok()?;
        let name = String::from_utf16_lossy(text.as_wide());
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        Some(name)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn threads_are_found_by_how_their_names_begin() {
        let (ends, waits) = std::sync::mpsc::channel::<()>();
        let (says, heard) = std::sync::mpsc::channel();
        let work = move || {
            // SAFETY: a plain query.
            says.send(unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }).unwrap();
            let _ = waits.recv();
        };
        let thread = std::thread::Builder::new().name("caipi-native test 7".into()).spawn(work).unwrap();
        let id = heard.recv().unwrap();
        assert_eq!(super::named("caipi-native test"), [id]);
        drop(ends);
        thread.join().unwrap();
    }
}
