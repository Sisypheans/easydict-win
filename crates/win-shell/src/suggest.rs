//! Independent Win32 popup for search suggestions.
//!
//! A separate top-level popup (not a child of the entry viewport) prevents
//! the suggestion list from being clipped by the Ultralight surface. It never
//! activates, so the main popup keeps ownership of IME input.

use std::ptr;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::{Error, Point, Result};
use crate::window::wide;
use crate::dpi::scale_size;

const LB_ADDSTRING: u32 = 0x0180;
const LB_RESETCONTENT: u32 = 0x0184;
const LB_GETCURSEL: u32 = 0x0188;
const LB_GETTEXT: u32 = 0x0189;
const LB_GETTEXTLEN: u32 = 0x018A;
const SUGGEST_CLASS: &str = "EasyDictWinSuggest";
const LISTBOX_CLASS: &str = "LISTBOX";

pub(crate) struct SuggestWindow {
    hwnd: HWND,
    list: HWND,
}

impl SuggestWindow {
    pub(crate) fn new(owner: HWND) -> Result<Self> {
        let instance = unsafe { GetModuleHandleW(ptr::null()) };
        let class_name = wide(SUGGEST_CLASS);
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(DefWindowProcW),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: ptr::null_mut(),
            hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: ptr::null_mut(),
        };
        if unsafe { RegisterClassExW(&class) } == 0 {
            let err = unsafe { GetLastError() };
            // ERROR_CLASS_ALREADY_EXISTS (1410) is fine on repeat creation.
            if err != 1410 {
                return Err(Error::Win32("RegisterClassExW(suggest) failed"));
            }
        }
        let title = wide("EasyDictWinSuggest");
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                300,
                300,
                owner,
                ptr::null_mut(),
                instance,
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(Error::Win32("CreateWindowExW(suggest) failed"));
        }
        let list_name = wide(LISTBOX_CLASS);
        let list = unsafe {
            CreateWindowExW(
                0,
                list_name.as_ptr(),
                ptr::null(),
                WS_CHILD | WS_VISIBLE | WS_VSCROLL | 0x0001, // LBS_NOTIFY
                0,
                0,
                300,
                300,
                hwnd,
                ptr::null_mut(),
                instance,
                ptr::null(),
            )
        };
        if list.is_null() {
            unsafe { DestroyWindow(hwnd) };
            return Err(Error::Win32("CreateWindowExW(listbox) failed"));
        }
        Ok(Self { hwnd, list })
    }

    pub(crate) fn set_items(&self, items: &[String]) {
        unsafe { SendMessageW(self.list, LB_RESETCONTENT, 0, 0) };
        for item in items {
            let text = wide(item);
            unsafe { SendMessageW(self.list, LB_ADDSTRING, 0, text.as_ptr() as isize) };
        }
    }

    pub(crate) fn show(&self, anchor: Point, dpi: u32, count: usize) {
        let (w, row) = scale_size((320, 24), dpi);
        let h = (row as usize * count.min(15)).max(row as usize) as i32;
        unsafe {
            SetWindowPos(self.list, ptr::null_mut(), 0, 0, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                anchor.x,
                anchor.y,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
    }

    pub(crate) fn hide(&self) {
        unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }

    #[allow(dead_code)]
    pub(crate) fn selected(&self) -> Option<String> {
        let index = unsafe { SendMessageW(self.list, LB_GETCURSEL, 0, 0) };
        if index < 0 {
            return None;
        }
        let len = unsafe { SendMessageW(self.list, LB_GETTEXTLEN, index as usize, 0) };
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize + 1];
        unsafe {
            SendMessageW(self.list, LB_GETTEXT, index as usize, buf.as_mut_ptr() as isize);
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

impl Drop for SuggestWindow {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}
