//! Dictionary-source popup opened by the top-bar capsule.
//!
//! Each row is a self-drawn checkbox plus a dictionary name. Clicking a row
//! posts `WM_APP_DICT_TOGGLE` to the host so the app decides enable/disable;
//! the shell never mutates dictionary state on its own.

use std::ptr;
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::{Error, Point, Result};
use crate::dpi::scale_size;
use crate::window::{SharedHwnd, wide};

pub(crate) const WM_APP_DICT_TOGGLE: u32 = 0x8000 + 6;

#[derive(Debug, Clone)]
pub struct DictItemView {
    pub name: String,
    pub enabled: bool,
}

struct ListState {
    items: Vec<DictItemView>,
    dpi: u32,
    host: SharedHwnd,
    hwnd: SharedHwnd,
}

static STATE: OnceLock<Mutex<ListState>> = OnceLock::new();

const LIST_CLASS: &str = "EasyDictWinDictList";

pub(crate) struct DictList {
    hwnd: HWND,
}

impl DictList {
    pub(crate) fn new(host: HWND, popup: HWND) -> Result<Self> {
        let _ = STATE.set(Mutex::new(ListState {
            items: Vec::new(), dpi: 96, host: SharedHwnd(host), hwnd: SharedHwnd(ptr::null_mut()),
        }));
        let instance = unsafe { GetModuleHandleW(ptr::null()) };
        let class_name = wide(LIST_CLASS);
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(dict_list_wndproc),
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
        if unsafe { RegisterClassExW(&class) } == 0 && unsafe { GetLastError() } != 1410 {
            return Err(Error::Win32("RegisterClassExW(dict list) failed"));
        }
        let title = wide("EasyDictWinDictList");
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                320,
                240,
                popup,
                ptr::null_mut(),
                instance,
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(Error::Win32("CreateWindowExW(dict list) failed"));
        }
        if let Some(state) = STATE.get() {
            if let Ok(mut st) = state.lock() { st.hwnd = SharedHwnd(hwnd); }
        }
        Ok(Self { hwnd })
    }

    pub(crate) fn set_items(&self, items: Vec<DictItemView>) {
        set_items_global(items);
    }

    pub(crate) fn show(&self, anchor: Point, dpi: u32) {
        if let Ok(mut st) = STATE.get().expect("list state initialized").lock() {
            st.dpi = dpi;
        }
        let width = scale_size((320, 0), dpi).0;
        let rows = STATE.get().and_then(|m| m.lock().ok()).map(|s| s.items.len().max(1)).unwrap_or(1);
        let row = row_height(dpi);
        let height = (rows as i32 * row).min(row * 10);
        unsafe {
            SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                anchor.x,
                anchor.y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            InvalidateRect(self.hwnd, ptr::null(), 0);
        }
    }

    pub(crate) fn hide(&self) {
        unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }

    pub(crate) fn hwnd(&self) -> HWND { self.hwnd }

}

impl Drop for DictList {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}

fn row_height(dpi: u32) -> i32 {
    scale_size((40, 40), dpi).0
}

/// Update the capsule list from the UI thread without borrowng `Shell`.
pub(crate) fn set_items_global(items: Vec<DictItemView>) {
    let hwnd = if let Some(state) = STATE.get() {
        let mut guard = match state.lock() { Ok(g) => g, Err(_) => return };
        guard.items = items;
        guard.hwnd.0
    } else {
        return;
    };
    if !hwnd.is_null() {
        unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
    }
}

fn with_state<R>(f: impl FnOnce(&mut ListState) -> R) -> Option<R> {
    let mut guard = STATE.get()?.lock().ok()?;
    Some(f(&mut *guard))
}

unsafe extern "system" fn dict_list_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // A panic must not unwind into Win32; fall back to a zero result.
    std::panic::catch_unwind(|| unsafe { dispatch(hwnd, msg, wparam, lparam) }).unwrap_or(0)
}

unsafe fn dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            paint(hdc, hwnd);
            EndPaint(hwnd, &ps);
            0
        }
        WM_LBUTTONDOWN => {
            let y = crate::hiword_lparam(lparam);
            let dpi = with_state(|s| s.dpi).unwrap_or(96);
            let row = row_height(dpi);
            let index = (y / row) as usize;
            if let Some(host) = with_state(|s| s.host) {
                PostMessageW(host.0, WM_APP_DICT_TOGGLE, index, 0);
            }
            0
        }
        WM_KEYDOWN if wparam as u32 == VK_ESCAPE => {
            ShowWindow(hwnd, SW_HIDE);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    }
}

fn paint(hdc: HDC, _hwnd: HWND) {
    let Some(state) = STATE.get().and_then(|m| m.lock().ok()) else {
        return;
    };
    let tokens = crate::Theme::Light.tokens();
    let dpi = state.dpi;
    let row = row_height(dpi);
    let checkbox = scale_size((16, 16), dpi).0;
    let pad = scale_size((12, 12), dpi).0;
    unsafe {
        SetBkMode(hdc, 1);
        SetTextColor(hdc, tokens.text);
        let pen = CreatePen(0, 1, tokens.text_secondary);
        let old_pen = if pen.is_null() { ptr::null_mut() } else { SelectObject(hdc, pen) };
        for (i, item) in state.items.iter().enumerate() {
            let top = i as i32 * row;
            let y = top + (row - checkbox) / 2;
            Rectangle(hdc, pad, y, pad + checkbox, y + checkbox);
            if item.enabled {
                // Filled square marks an enabled dictionary.
                let brush = CreateSolidBrush(tokens.text);
                if !brush.is_null() {
                    let inner = scale_size((4, 4), dpi).0;
                    let fill = RECT {
                        left: pad + inner,
                        top: y + inner,
                        right: pad + checkbox - inner,
                        bottom: y + checkbox - inner,
                    };
                    FillRect(hdc, &fill, brush);
                    DeleteObject(brush);
                }
            }
            let name = wide(&item.name);
            TextOutW(hdc, pad * 2 + checkbox, y, name.as_ptr(), name.len() as i32 - 1);
            MoveToEx(hdc, 0, top + row - 1, ptr::null_mut());
            LineTo(hdc, scale_size((320, 0), dpi).0, top + row - 1);
        }
        if !pen.is_null() {
            SelectObject(hdc, old_pen);
            DeleteObject(pen);
        }
    }
}

const VK_ESCAPE: u32 = 0x1B;
