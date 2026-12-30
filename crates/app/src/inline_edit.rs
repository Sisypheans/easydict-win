//! Inline editor used by the not-found page to correct the query text in place.
//!
//! Interaction and layout model follow iced's multi-line `text_editor`
//! (`widget/src/text_editor.rs` + `core/src/text/editor.rs`): the editor has
//! the same font, text size, line height and wrapping width as the static
//! sentence, with a subtle accent border outside the text rect to make edit
//! mode obvious. Text entry and IME composition are delegated to a borderless
//! multi-line native EDIT control so Japanese IME works identically to the
//! main search box. Enter commits, Escape cancels, focus loss or clicking
//! outside commits automatically.

use std::ptr;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE, VK_RETURN};
use windows_sys::Win32::UI::WindowsAndMessaging::GetParent;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const WM_APP_INLINE_EDIT_COMMIT: u32 = 0x8000 + 41;
pub const WM_APP_INLINE_EDIT_CANCEL: u32 = 0x8000 + 42;

const CLASS: &str = "EasyDictInlinePageEdit";
const EDIT_CLASS: &str = "EDIT";
const GWLP_USERDATA: i32 = -21;
const ES_MULTILINE: u32 = 0x0004;
const ES_NOHIDESEL: u32 = 0x0100;
const ES_LEFT: u32 = 0x0000;
const WM_SETFONT: u32 = 0x0030;
const WM_CTLCOLOREDIT: u32 = 0x0133;
const WM_CHAR: u32 = 0x0102;
const EM_SETSEL: u32 = 0x00B1;
const EM_SETMARGINS: u32 = 0x00D3;
const EM_SETRECTNP: u32 = 0x00B4;
const BORDER: i32 = 2;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn rgb(hex: u32) -> u32 {
    let r = (hex >> 16) & 0xFF;
    let g = (hex >> 8) & 0xFF;
    let b = hex & 0xFF;
    r | (g << 8) | (b << 16)
}

struct EditHost {
    host: HWND,
    edit: HWND,
    orig_proc: isize,
    edit_brush: HBRUSH,
    border_brush: HBRUSH,
    bg: u32,
    fg: u32,
    font: HFONT,
}

pub struct InlineEdit {
    container: HWND,
    edit: HWND,
    state: *mut EditHost,
}

impl InlineEdit {
    #[allow(clippy::too_many_arguments)]
    pub fn create(
        parent: HWND,
        host: HWND,
        rect: (i32, i32, i32, i32),
        text: &str,
        dpi: u32,
        bg: u32,
        fg: u32,
        border: u32,
    ) -> Option<Self> {
        let instance = unsafe { GetModuleHandleW(ptr::null()) };
        register(instance);
        let class = wide(CLASS);
        let title = wide("");
        let (l, t, r, b) = rect;
        let (cw, ch) = ((r - l).max(20), (b - t).max(16));
        let container = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN,
                l - BORDER, t - BORDER, cw + BORDER * 2, ch + BORDER * 2,
                parent, ptr::null_mut(), instance, ptr::null(),
            )
        };
        if container.is_null() { return None; }
        let edit_brush = unsafe { CreateSolidBrush(rgb(bg)) };
        let border_brush = unsafe { CreateSolidBrush(rgb(border)) };
        let height = win_shell::scale_dip(19, dpi).max(8);
        let mut lf: LOGFONTW = unsafe { std::mem::zeroed() };
        lf.lfHeight = -height;
        lf.lfWeight = 600;
        lf.lfCharSet = DEFAULT_CHARSET;
        lf.lfQuality = CLEARTYPE_QUALITY;
        lf.lfPitchAndFamily = DEFAULT_PITCH | FF_SWISS;
        let face = wide("Segoe UI");
        for (dst, src) in lf.lfFaceName.iter_mut().zip(face.iter()) { *dst = *src; }
        let font = unsafe { CreateFontIndirectW(&lf) };
        let edit_class = wide(EDIT_CLASS);
        let edit = unsafe {
            CreateWindowExW(
                0,
                edit_class.as_ptr(),
                title.as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_MULTILINE | ES_NOHIDESEL | ES_LEFT,
                BORDER, BORDER, cw, ch,
                container, ptr::null_mut(), instance, ptr::null(),
            )
        };
        if edit.is_null() {
            unsafe {
                DestroyWindow(container);
                DeleteObject(edit_brush);
                DeleteObject(border_brush);
                if !font.is_null() { DeleteObject(font); }
            }
            return None;
        }
        let state = Box::into_raw(Box::new(EditHost {
            host,
            edit,
            orig_proc: 0,
            edit_brush,
            border_brush,
            bg,
            fg,
            font,
        }));
        unsafe {
            SetWindowLongPtrW(container, GWLP_USERDATA, state as isize);
            SetWindowLongPtrW(edit, GWLP_USERDATA, state as isize);
            if !font.is_null() { SendMessageW(edit, WM_SETFONT, font as usize, 1); }
            SendMessageW(edit, EM_SETMARGINS, 0, 0);
            let format = RECT { left: 0, top: 0, right: cw, bottom: ch };
            SendMessageW(edit, EM_SETRECTNP, 0, &format as *const RECT as isize);
            let value = wide(text);
            SetWindowTextW(edit, value.as_ptr());
            let len = text.chars().count() as usize;
            SendMessageW(edit, EM_SETSEL, len, len as isize);
            let orig = SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_subclass as *const () as isize);
            (*state).orig_proc = orig;
            SetFocus(edit);
        }
        Some(Self { container, edit, state })
    }

    pub fn set_bounds(&self, rect: (i32, i32, i32, i32)) {
        let (l, t, r, b) = rect;
        let (cw, ch) = ((r - l).max(20), (b - t).max(16));
        unsafe {
            SetWindowPos(
                self.container, ptr::null_mut(),
                l - BORDER, t - BORDER, cw + BORDER * 2, ch + BORDER * 2,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            SetWindowPos(
                self.edit, ptr::null_mut(),
                BORDER, BORDER, cw, ch,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let format = RECT { left: 0, top: 0, right: cw, bottom: ch };
            SendMessageW(self.edit, EM_SETRECTNP, 0, &format as *const RECT as isize);
        }
    }

    pub fn text(&self) -> String {
        let len = unsafe { GetWindowTextLengthW(self.edit) };
        if len <= 0 { return String::new(); }
        let mut buf = vec![0u16; len as usize + 1];
        let n = unsafe { GetWindowTextW(self.edit, buf.as_mut_ptr(), len + 1) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

impl Drop for InlineEdit {
    fn drop(&mut self) {
        unsafe {
            if !self.container.is_null() {
                DestroyWindow(self.container);
            }
            let _ = (self.edit, self.container);
            if !self.state.is_null() {
                let state = Box::from_raw(self.state);
                if !state.edit_brush.is_null() { DeleteObject(state.edit_brush); }
                if !state.border_brush.is_null() { DeleteObject(state.border_brush); }
                if !state.font.is_null() { DeleteObject(state.font); }
            }
            self.state = ptr::null_mut();
        }
    }
}

fn register(instance: HINSTANCE) {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let class = wide(CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(container_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: ptr::null_mut(),
            hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_IBEAM) },
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: class.as_ptr(),
            hIconSm: ptr::null_mut(),
        };
        unsafe { RegisterClassExW(&wc) };
    });
}

unsafe extern "system" fn edit_subclass(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut EditHost };
    if state.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    if msg == WM_KEYDOWN {
        match wparam {
            // iced: Enter submits / Escape cancels the focused editor.
            x if x == VK_RETURN as usize => {
                unsafe { PostMessageW((*state).host, WM_APP_INLINE_EDIT_COMMIT, 0, 0) };
                return 0;
            }
            x if x == VK_ESCAPE as usize => {
                unsafe { PostMessageW((*state).host, WM_APP_INLINE_EDIT_CANCEL, 0, 0) };
                return 0;
            }
            _ => {}
        }
    }
    // A multi-line EDIT would otherwise turn Enter into a newline (TranslateMessage
    // still posts WM_CHAR after the intercepted keydown).
    if msg == WM_CHAR && (wparam == '\r' as usize || wparam == '\n' as usize) {
        return 0;
    }
    // Losing focus finishes editing automatically.
    if msg == WM_KILLFOCUS {
        unsafe { PostMessageW((*state).host, WM_APP_INLINE_EDIT_COMMIT, 0, 0) };
    }
    let proc: WNDPROC = unsafe { std::mem::transmute((*state).orig_proc) };
    unsafe { CallWindowProcW(proc, hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn container_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut EditHost };
    if state.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    match msg {
        WM_ERASEBKGND => {
            let hdc = wparam as HDC;
            let mut rc: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetClientRect(hwnd, &mut rc); FillRect(hdc, &rc, (*state).border_brush) };
            1
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rc: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetClientRect(hwnd, &mut rc); FillRect(hdc, &rc, (*state).border_brush) };
            unsafe { EndPaint(hwnd, &ps) };
            0
        }
        WM_CTLCOLOREDIT => {
            let hdc = wparam as HDC;
            unsafe {
                SetTextColor(hdc, rgb((*state).fg));
                SetBkColor(hdc, rgb((*state).bg));
                (*state).edit_brush as LRESULT
            }
        }
        WM_LBUTTONDOWN => {
            // Clicking the 2px border is outside the editor: move focus to
            // the parent so the EDIT receives WM_KILLFOCUS and commits, the
            // same path as clicking outside the editor elsewhere.
            let parent = unsafe { GetParent(hwnd) };
            if !parent.is_null() {
                unsafe { SetFocus(parent) };
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}