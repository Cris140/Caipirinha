//! Whether a window's monitor shows pictures when they come (G-SYNC and its like), as NVIDIA's driver says.
//!
//! Such a monitor follows presents that may tear; one of a fixed rate shows the tear. Other makers' drivers are not asked: not known.
use std::ffi::c_void;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromWindow};

/// `NvAPI_DISP_GetDisplayIdByDisplayName`, `NvAPI_Disp_GetVRRInfo`.
const DISPLAY: u32 = 0xAE45_7190;
const VRR: u32 = 0xDF8F_DA57;
/// `bIsDisplayInVRRMode`: the monitor is in that mode, whether a window makes use of it now or not.
const IN_MODE: u32 = 1 << 4;

/// `NV_GET_VRR_INFO_V1`.
#[repr(C)]
struct Info {
    version: u32,
    bits: u32,
    reserved: [u32; 4],
}

const VERSION: u32 = size_of::<Info>() as u32 | 1 << 16;
const _: () = assert!(VERSION == 0x1_0018);

/// `None`: nobody says.
pub(crate) fn follows(window: HWND) -> Option<bool> {
    let query = crate::reflex::interface().ok()?;
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: plain questions about a window's monitor, with room for the answer.
    if !unsafe { GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), (&raw mut info).cast::<MONITORINFO>()) }.as_bool() {
        return None;
    }
    let name: Vec<u8> = info.szDevice.iter().take_while(|&&c| c != 0).map(|&c| c as u8).chain([0]).collect();
    // SAFETY: NVAPI's functions of those numbers, with their types from its header, a name that ends and room for the answers.
    unsafe {
        let (display, vrr) = (query(DISPLAY), query(VRR));
        if display.is_null() || vrr.is_null() {
            return None;
        }
        let display: unsafe extern "C" fn(*const u8, *mut u32) -> i32 = std::mem::transmute::<*mut c_void, _>(display);
        let vrr: unsafe extern "C" fn(u32, *mut Info) -> i32 = std::mem::transmute::<*mut c_void, _>(vrr);
        let (mut id, mut said) = (0, Info { version: VERSION, bits: 0, reserved: [0; 4] });
        (display(name.as_ptr(), &mut id) == 0 && vrr(id, &mut said) == 0).then_some(said.bits & IN_MODE != 0)
    }
}
