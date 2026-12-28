//! Native IME-capable search box in the top bar.
//!
//! Replaces the old dictionary-source capsule: the edit defaults to the
//! current query word and submits on Enter (ignoring IME composition).
//! A subclass catches VK_RETURN because single-line Edit controls do not
//! forward Enter to the parent as a WM_COMMAND code.

use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::GetStockObject;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::window::wide;

pub(crate) const WM_APP_SEARCH_SUBMIT: u32 = 0x8000 + 8;

const ID_SEARCH_EDIT: i32 = 1001;
const GWLP_WNDPROC: i32 = -4;
const GWLP_USERDATA: i32 = -21;
const WM_SETFONT: u32 = 0x0030;
const EM_SETCUEBANNER: u32 = 0x1501;
const DEFAULT_GUI_FONT: i32 = 17;
const VK_RETURN: usize = 0x0D;

static EDIT_HWND: AtomicUsize = AtomicUsize::new(0);
static HOST_HWND: AtomicUsize = AtomicUsize::new(0);
static EDIT_FOCUSED: AtomicBool = AtomicBool::new(false);
static SUBMITTED: Mutex<Option<String>> = Mutex::new(None);

/// Create the child Edit once, positioned inside the top-bar capsule outline.
pub(crate) fn create(popup: HWND, host: HWND, width: i32, dpi: u32) {
    if EDIT_HWND.load(Ordering::Relaxed) != 0 { return; }
    HOST_HWND.store(host as usize, Ordering::Relaxed);
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    let class = wide("EDIT");
    let (left, top, right, bottom) = crate::topbar::search_box_rect(width, dpi);
    let edit = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            ptr::null(),
            WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32,
            left + 2, top + 2,
            (right - left - 4).max(40), (bottom - top - 4).max(20),
            popup,
            ID_SEARCH_EDIT as isize as *mut std::ffi::c_void,
            instance,
            ptr::null(),
        )
    };
    if edit.is_null() {
        tracing::warn!("create search edit failed");
        return;
    }
    EDIT_HWND.store(edit as usize, Ordering::Relaxed);
    unsafe {
        let font = GetStockObject(DEFAULT_GUI_FONT);
        SendMessageW(edit, WM_SETFONT, font as usize, 1);
        let cue = wide(crate::strings().topbar_search_hint);
        SendMessageW(edit, EM_SETCUEBANNER, 1, cue.as_ptr() as isize);
        let prev = SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_wndproc as *const () as usize as isize);
        SetWindowLongPtrW(edit, GWLP_USERDATA, prev);
    }
}

/// Reposition the edit after a resize or DPI change.
pub(crate) fn layout(width: i32, dpi: u32) {
    let edit = EDIT_HWND.load(Ordering::Relaxed) as HWND;
    if edit.is_null() { return; }
    let (left, top, right, bottom) = crate::topbar::search_box_rect(width, dpi);
    unsafe {
        SetWindowPos(
            edit, ptr::null_mut(),
            left + 2, top + 2,
            (right - left - 4).max(40), (bottom - top - 4).max(20),
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
        let font = GetStockObject(DEFAULT_GUI_FONT);
        SendMessageW(edit, WM_SETFONT, font as usize, 1);
    }
}

/// Sync the box with the current query word without clobbering active typing.
pub fn set_search_text(text: &str) {
    let edit = EDIT_HWND.load(Ordering::Relaxed) as HWND;
    if edit.is_null() || EDIT_FOCUSED.load(Ordering::Relaxed) { return; }
    unsafe {
        let value = wide(text);
        SetWindowTextW(edit, value.as_ptr());
    }
}

pub(crate) fn reset_focus() { EDIT_FOCUSED.store(false, Ordering::Relaxed); }

pub(crate) fn take_submitted() -> String {
    SUBMITTED.lock().ok().and_then(|mut g| g.take()).unwrap_or_default()
}

unsafe extern "system" fn edit_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_SETFOCUS => EDIT_FOCUSED.store(true, Ordering::Relaxed),
        WM_KILLFOCUS => EDIT_FOCUSED.store(false, Ordering::Relaxed),
        WM_KEYDOWN if wparam == VK_RETURN && (lparam & (1 << 24)) == 0 => {
            // Not during IME composition: submit the typed word.
            let mut buf = [0u16; 512];
            let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
            let text = String::from_utf16_lossy(&buf[..n as usize]).trim().to_string();
            if !text.is_empty() {
                if let Ok(mut slot) = SUBMITTED.lock() { *slot = Some(text); }
                let host = HOST_HWND.load(Ordering::Relaxed) as HWND;
                if !host.is_null() {
                    unsafe { PostMessageW(host, WM_APP_SEARCH_SUBMIT, 0, 0) };
                }
            }
            return 0;
        }
        _ => {}
    }
    let prev = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if prev == 0 {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let prev_proc: WNDPROC = unsafe { std::mem::transmute::<isize, WNDPROC>(prev) };
    match prev_proc {
        Some(f) => unsafe { f(hwnd, msg, wparam, lparam) },
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
