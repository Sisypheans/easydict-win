//! Per-Monitor V2 DPI awareness and logical-to-physical scaling.
//!
//! Logical sizes come from `design/tokens.toml` (920x600 at 100%). All Win32
//! window sizes are physical pixels at the window's current DPI.

use std::ffi::c_void;

use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, SetProcessDpiAwarenessContext};

/// DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 is the value -4 as a context
/// handle. Declared locally so the crate does not depend on the exact
/// windows-sys constant name across the 0.100+ metadata transition.
const PER_MONITOR_AWARE_V2: *mut c_void = -4isize as *mut c_void;
const BASE_DPI: u32 = 96;

pub(crate) fn enable_per_monitor_v2() {
    // Best effort: on an already-aware process this fails harmlessly.
    unsafe { SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2) };
}

pub(crate) fn for_window(hwnd: windows_sys::Win32::Foundation::HWND) -> u32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { BASE_DPI } else { dpi }
}

pub(crate) fn system_dpi() -> u32 {
    // Used only for hit-test scaling where no HWND is available.
    BASE_DPI
}

pub(crate) fn scale_size(size: (i32, i32), dpi: u32) -> (i32, i32) {
    let scale = |v: i32| -> i32 {
        (((v as i64 * dpi as i64) + (BASE_DPI as i64 / 2)) / BASE_DPI as i64) as i32
    };
    (scale(size.0), scale(size.1))
}
