//! Tray icon with NOTIFYICON_VERSION_4 and a small context menu.
//!
//! With NOTIFYICON_VERSION_4 the callback message carries the notification
//! event in LOWORD(lParam) and the icon id in HIWORD(lParam); wParam holds
//! the screen anchor as packed X/Y coordinates. Earlier versions instead put
//! the mouse message in lParam and the icon id in wParam.
//!
//! Left click (or keyboard selection) opens the lookup popup; the context
//! menu exposes Settings and Exit. Double Ctrl+C remains the primary lookup
//! trigger.
//!
//! `NOTIFYICONDATAW` is declared locally with the documented C layout so the
//! version-4 fields are laid out explicitly instead of relying on how a given
//! windows-sys release names its anonymous union field.

use std::ptr;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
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
const TPM_RETURNCMD: u32 = 0x0100;
const TPM_RIGHTBUTTON: u32 = 0x0002;
pub(crate) const CMD_SETTINGS: u32 = 1;
pub(crate) const CMD_EXIT: u32 = 2;

pub(crate) const WM_APP_TRAY_CALLBACK: u32 = 0x8000 + 4;
/// Re-posted by the host window procedure for callbacks delivered with
/// SendMessage: non-queued messages are dispatched to the wndproc directly
/// and never surface in `GetMessageW`, so `Shell::run` cannot see them.
pub(crate) const WM_APP_TRAY_DISPATCH: u32 = 0x8000 + 7;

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
        let icon = crate::icon::app_icon();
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
    /// The version must be set again: a fresh icon defaults to v0 semantics.
    pub(crate) fn restore(&self) {
        let mut data = NotifyIconData::new(self.hwnd, self.icon);
        unsafe { Shell_NotifyIconW(NIM_ADD, data.as_notify_ptr()) };
        data.version = NOTIFYICON_VERSION_4;
        unsafe { Shell_NotifyIconW(NIM_SETVERSION, data.as_notify_ptr()) };
    }

    /// Shows the context menu at the notification anchor. `TPM_RETURNCMD`
    /// avoids sending WM_COMMAND through the window procedure.
    /// Returns Some(id) for Settings/Exit.
    pub(crate) fn show_menu(&self, anchor: crate::Point) -> Option<u32> {
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return None;
        }
        let t = crate::strings();
        let settings = crate::window::wide(&format!("{}\0", t.settings));
        let exit = crate::window::wide(&format!("{}\0", t.exit));
        // The shell's anchor is undefined for some v4 notification events;
        // always fall back to the live cursor for placeholders.
        let at = if anchor.x <= 0 || anchor.y <= 0 {
            crate::window::cursor_point()
        } else {
            anchor
        };
        tracing::info!(x = at.x, y = at.y, "tray menu opening");
        unsafe {
            AppendMenuW(menu, 0, CMD_SETTINGS as usize, settings.as_ptr());
            AppendMenuW(menu, 0, CMD_EXIT as usize, exit.as_ptr());
            // A hidden host window cannot reliably become the foreground
            // window, and a menu owned by a non-foreground window does not
            // dismiss on outside clicks. Use a 1x1 visible tool popup as the
            // owner, then tear it down after the modal menu loop.
            let class = crate::window::wide("STATIC");
            let owner = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.as_ptr(),
                ptr::null(),
                WS_POPUP,
                -1, -1, 1, 1,
                ptr::null_mut(), ptr::null_mut(), GetModuleHandleW(ptr::null()), ptr::null(),
            );
            let target = if owner.is_null() {
                self.hwnd
            } else {
                ShowWindow(owner, SW_SHOWNOACTIVATE);
                SetForegroundWindow(owner);
                owner
            };
            let cmd = TrackPopupMenuEx(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                at.x,
                at.y,
                target,
                ptr::null_mut(),
            );
            // Force the menu's modal loop to exit so it cannot stay on screen.
            PostMessageW(target, WM_NULL, 0, 0);
            if !owner.is_null() { DestroyWindow(owner); }
            DestroyMenu(menu);
            tracing::info!(cmd, x = at.x, y = at.y, "tray context menu closed");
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrayEvent {
    /// Left click, or activation with the keyboard.
    Select,
    /// Right click: show the context menu.
    ContextMenu,
}

/// Decode the NOTIFYICON_VERSION_4 callback: LOWORD(lParam) holds the
/// notification event, HIWORD(lParam) holds the icon id. Mouse messages in
/// the WM_MOUSEFIRST..WM_MOUSELAST range can also appear there, and a
/// native WM_CONTEXTMENU is forwarded by the host window procedure with the
/// same encoding, so both forms are accepted.
pub(crate) fn event(lparam: isize) -> Option<TrayEvent> {
    // With version 0 the whole lParam is the mouse message; with v4 it is
    // LOWORD(event) | HIWORD(icon id). Masking the low word accepts both.
    match (lparam & 0xFFFF) as u32 {
        NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_LBUTTONDOWN => {
            Some(TrayEvent::Select)
        }
        WM_CONTEXTMENU | WM_RBUTTONUP | WM_RBUTTONDOWN => Some(TrayEvent::ContextMenu),
        _ => None,
    }
}

/// GET_X_LPARAM / GET_Y_LPARAM for the v4 callback's wParam anchor.
/// wParam is undefined for events other than NIN_SELECT/NIN_KEYSELECT and
/// mouse messages, and -1 means "keyboard generated", so all of those fall
/// back to the live cursor position.
pub(crate) fn anchor(wparam: usize) -> Option<crate::Point> {
    let x = (wparam & 0xFFFF) as i16 as i32;
    let y = ((wparam >> 16) & 0xFFFF) as i16 as i32;
    if x <= 0 || y <= 0 { None } else { Some(crate::Point { x, y }) }
}

const NIN_SELECT: u32 = 0x0400;
const NIN_KEYSELECT: u32 = 0x0401;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_CONTEXTMENU: u32 = 0x007B;
