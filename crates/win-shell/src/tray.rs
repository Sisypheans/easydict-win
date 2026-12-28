//! Tray icon with NOTIFYICON_VERSION_4 and a small context menu.
//!
//! The notification area is not a quick-launch surface: per the Windows
//! design guidelines, lookup is triggered only by double Ctrl+C. The tray
//! menu therefore exposes just Settings and Exit.
//!
//! `NOTIFYICONDATAW` is declared locally with the documented C layout so the
//! version-4 fields are laid out explicitly instead of relying on how a given
//! windows-sys release names its anonymous union field.

use std::ptr;

use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::UI::WindowsAndMessaging::HICON;
use windows_sys::Win32::UI::Shell::{NOTIFYICONDATAW, Shell_NotifyIconW};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::{Error, Result};

const NIM_ADD: u32 = 0x0000;
const NIM_DELETE: u32 = 0x0002;
const NIM_SETVERSION: u32 = 0x0004;
const NIF_MESSAGE: u32 = 0x0001;
const NIF_ICON: u32 = 0x0002;
const NIF_TIP: u32 = 0x0004;
const NOTIFYICON_VERSION_4: u32 = 4;
const TRAY_ID: u32 = 1;
const IDI_APPLICATION: *const u16 = 32512 as *const u16;
const TPM_RETURNCMD: u32 = 0x0100;
const TPM_RIGHTBUTTON: u32 = 0x0002;
pub(crate) const CMD_SETTINGS: u32 = 1;
pub(crate) const CMD_EXIT: u32 = 2;

pub(crate) const WM_APP_TRAY_CALLBACK: u32 = 0x8000 + 4;

#[repr(C)]
struct NotifyIconData {
    cb_size: u32,
    hwnd: HWND,
    uid: u32,
    uflags: u32,
    callback_message: u32,
    hicon: HICON,
    tip: [u16; 128],
    state: u32,
    state_mask: u32,
    info: [u16; 256],
    version: u32,
    info_title: [u16; 64],
    info_flags: u32,
    guid_item: [u8; 16],
    balloon_icon: HICON,
}

impl NotifyIconData {
    fn new(hwnd: HWND, icon: HICON) -> Self {
        let mut data: Self = unsafe { std::mem::zeroed() };
        data.cb_size = std::mem::size_of::<Self>() as u32;
        data.hwnd = hwnd;
        data.uid = TRAY_ID;
        data.uflags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.callback_message = WM_APP_TRAY_CALLBACK;
        data.hicon = icon;
        let tip = crate::window::wide("EasyDict");
        for (dst, src) in data.tip.iter_mut().zip(tip.iter()) {
            *dst = *src;
        }
        data
    }

    fn as_notify_ptr(&self) -> *const NOTIFYICONDATAW {
        self as *const Self as *const NOTIFYICONDATAW
    }
}

pub(crate) struct TrayIcon {
    hwnd: HWND,
    icon: HICON,
}

impl TrayIcon {
    pub(crate) fn new(hwnd: HWND) -> Result<Self> {
        let icon = unsafe { LoadIconW(ptr::null_mut(), IDI_APPLICATION) };
        let mut data = NotifyIconData::new(hwnd, icon);
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, data.as_notify_ptr()) };
        if ok == 0 {
            return Err(Error::Win32("Shell_NotifyIconW(NIM_ADD) failed"));
        }
        data.version = NOTIFYICON_VERSION_4;
        unsafe { Shell_NotifyIconW(NIM_SETVERSION, data.as_notify_ptr()) };
        Ok(Self { hwnd, icon })
    }

    /// Called when the "TaskbarCreated" broadcast arrives after Explorer restarts.
    pub(crate) fn restore(&self) {
        let data = NotifyIconData::new(self.hwnd, self.icon);
        unsafe { Shell_NotifyIconW(NIM_ADD, data.as_notify_ptr()) };
    }

    /// Shows the context menu at the cursor. `TPM_RETURNCMD` avoids sending
    /// WM_COMMAND through the window procedure.
    /// Returns Some(id) for Settings/Exit.
    pub(crate) fn show_menu(&self) -> Option<u32> {
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return None;
        }
        let t = crate::strings();
        let settings = crate::window::wide(&format!("{}\0", t.settings));
        let exit = crate::window::wide(&format!("{}\0", t.exit));
        unsafe {
            AppendMenuW(menu, 0, CMD_SETTINGS as usize, settings.as_ptr());
            AppendMenuW(menu, 0, CMD_EXIT as usize, exit.as_ptr());
            SetForegroundWindow(self.hwnd);
            let mut p: POINT = std::mem::zeroed();
            GetCursorPos(&mut p);
            let cmd = TrackPopupMenuEx(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                p.x,
                p.y,
                self.hwnd,
                ptr::null_mut(),
            );
            DestroyMenu(menu);
            match cmd as u32 {
                CMD_SETTINGS => Some(CMD_SETTINGS),
                CMD_EXIT => Some(CMD_EXIT),
                _ => None,
            }
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        let mut data = NotifyIconData::new(self.hwnd, self.icon);
        data.uflags = 0;
        unsafe { Shell_NotifyIconW(NIM_DELETE, data.as_notify_ptr()) };
    }
}

/// Registered once; the message id is checked in `Shell::run`.
pub(crate) fn taskbar_created_message() -> u32 {
    let name = crate::window::wide("TaskbarCreated");
    unsafe { RegisterWindowMessageW(name.as_ptr()) }
}

pub(crate) fn is_right_click(lparam: isize) -> bool {
    let hi = ((lparam >> 16) & 0xFFFF) as u32;
    hi == WM_RBUTTONUP || hi == WM_CONTEXTMENU
}

const WM_RBUTTONUP: u32 = 0x0205;
const WM_CONTEXTMENU: u32 = 0x007B;
