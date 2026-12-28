//! The app icon is the Android launcher icon embedded as ICON resource 1 by
//! `crates/app/build.rs`. Load it once and share the handle between the
//! window classes, WM_SETICON and the notification-area icon.

use std::ptr;
use std::sync::OnceLock;

use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{HICON, LoadIconW, LoadImageW};

const IDI_APP_ICON: usize = 1;
const IDI_APPLICATION: *const u16 = 32512 as *const u16;
const IMAGE_ICON: u32 = 1;
const LR_DEFAULTCOLOR: u32 = 0x0000;

static ICON: OnceLock<usize> = OnceLock::new();

pub(crate) fn app_icon() -> HICON {
    *ICON.get_or_init(|| unsafe {
        let instance = GetModuleHandleW(ptr::null());
        let icon = LoadImageW(
            instance,
            IDI_APP_ICON as *const u16,
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTCOLOR,
        );
        if !icon.is_null() {
            return icon as usize;
        }
        // Fallback for builds without the .res (e.g. a plain cargo check
        // artifact) so the tray never ends up with no icon at all.
        LoadIconW(ptr::null_mut(), IDI_APPLICATION) as usize
    }) as HICON
}
