//! Native window creation, window procedure and per-window state ownership.
//!
//! Structure follows the standard Win32 "hidden top-level host + popup" pattern:
//! the host is a real (hidden) top-level window so it receives broadcast messages
//! such as `TaskbarCreated`, and all Rust state is owned through `GWLP_USERDATA`
//! and freed in `WM_NCDESTROY`.

use std::ffi::c_void;
use std::ptr;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT, ScreenToClient};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::{Error, EventSink, Point, Result, ShellEvent, Theme, TopbarAction};

const GWLP_USERDATA: i32 = -21;
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWCP_ROUNDSMALL: u32 = 2;
const TPM_WORKAREA: u32 = 0x0008;
const POPUP_CLASS: &str = "EasyDictWinPopup";
const HOST_CLASS: &str = "EasyDictWinHost";

/// Everything the window procedure needs, owned by the host window.
pub(crate) struct ShellState {
    pub(crate) sink: Box<dyn EventSink>,
    pub(crate) host: HWND,
    pub(crate) popup: HWND,
    pub(crate) popup_visible: bool,
    pub(crate) interactive: bool,
    /// Pin toggled from the top bar; a pinned popup never auto-hides.
    pub(crate) pinned: bool,
    /// `TME_LEAVE` is a one-shot request, so track whether it is armed.
    pub(crate) mouse_tracking: bool,
    /// The separate dictionary-source list window; leaving onto it is not a hide.
    pub(crate) list_hwnd: HWND,
    /// True once the pointer has entered the popup after it was shown.
    pub(crate) pointer_entered: bool,
    pub(crate) previous_foreground: HWND,
    pub(crate) popup_size: (i32, i32),
    pub(crate) dpi: u32,
    pub(crate) suggest: Option<HWND>,
    /// Start x of a left-button drag inside the dictionary capsule.
    pub(crate) drag_start: Option<i32>,
    pub(crate) theme: Theme,
}

impl ShellState {
    pub(crate) fn emit(&mut self, event: ShellEvent) {
        self.sink.on_event(event);
    }
}

/// A window handle stored in a `static` behind a `Mutex`.
///
/// Win32 window handles are process-wide and only used on the thread that owns
/// the message queue (`PostMessageW` is thread-safe), so sharing the opaque
/// pointer through a global is sound here.
#[derive(Clone, Copy)]
pub(crate) struct SharedHwnd(pub(crate) HWND);

// SAFETY: an HWND is an opaque process-wide identifier, never dereferenced by
// Rust. All calls made with the stored value are Win32 APIs invoked on the UI
// thread or explicitly cross-thread-safe (`PostMessageW`).
unsafe impl Send for SharedHwnd {}
unsafe impl Sync for SharedHwnd {}

pub(crate) struct Windows {
    pub(crate) host: HWND,
    pub(crate) popup: HWND,
    pub(crate) instance: HINSTANCE,
    /// Owned by `GWLP_USERDATA` on `host`; freed in `WM_NCDESTROY`.
    state: *mut ShellState,
}

impl Windows {
    pub(crate) fn new(sink: Box<dyn EventSink>) -> Result<Self> {
        let instance = unsafe { GetModuleHandleW(ptr::null()) };
        if instance.is_null() {
            return Err(Error::Win32("GetModuleHandleW failed"));
        }

        register_class(instance, HOST_CLASS, Some(host_wndproc))?;
        register_class(instance, POPUP_CLASS, Some(popup_wndproc))?;

        let host_class = wide(HOST_CLASS);
        let host_title = wide("EasyDictWinHost");
        let host = unsafe {
            CreateWindowExW(
                0,
                host_class.as_ptr(),
                host_title.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                instance,
                ptr::null(),
            )
        };
        if host.is_null() {
            return Err(Error::Win32("CreateWindowExW(host) failed"));
        }

        let dpi = crate::dpi::for_window(host);
        let (w, h) = crate::dpi::scale_size((920, 600), dpi);
        let popup_class = wide(POPUP_CLASS);
        let popup_title = wide("EasyDictWin");
        let popup = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                popup_class.as_ptr(),
                popup_title.as_ptr(),
                WS_POPUP | WS_VISIBLE,
                0,
                0,
                w,
                h,
                ptr::null_mut(),
                ptr::null_mut(),
                instance,
                ptr::null(),
            )
        };
        if popup.is_null() {
            unsafe { DestroyWindow(host) };
            return Err(Error::Win32("CreateWindowExW(popup) failed"));
        }
        unsafe {
            ShowWindow(popup, SW_HIDE);
            set_round_corners(popup);
        }

        let state = Box::into_raw(Box::new(ShellState {
            sink,
            host,
            popup,
            popup_visible: false,
            interactive: false,
            pinned: false,
            mouse_tracking: false,
            list_hwnd: ptr::null_mut(),
            pointer_entered: false,
            previous_foreground: ptr::null_mut(),
            popup_size: (w, h),
            dpi,
            suggest: None,
            drag_start: None,
            theme: Theme::Light,
        }));
        unsafe {
            SetWindowLongPtrW(host, GWLP_USERDATA, state as isize);
            SetWindowLongPtrW(popup, GWLP_USERDATA, state as isize);
        }

        Ok(Self { host, popup, instance, state })
    }

    pub(crate) fn state(&self) -> &mut ShellState {
        // Invariant: non-null between `new` and `Drop`.
        unsafe { &mut *self.state }
    }

    /// Show the popup near `anchor` without taking foreground focus.
    pub(crate) fn show_popup(&mut self, anchor: Point) {
        let state = self.state();
        if !state.popup_visible {
            state.previous_foreground = unsafe { GetForegroundWindow() };
        }
        let rect = popup_position(anchor, state.popup_size);
        unsafe {
            SetWindowPos(
                self.popup,
                HWND_TOPMOST,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            ShowWindow(self.popup, SW_SHOWNOACTIVATE);
        }
        state.popup_visible = true;
        // Arming TME_LEAVE happens on the first WM_MOUSEMOVE: a popup that
        // appears while the pointer is elsewhere must not vanish instantly.
        state.mouse_tracking = false;
        state.pointer_entered = false;
        state.emit(ShellEvent::Shown { anchor });
    }

    pub(crate) fn hide_popup(&mut self) {
        let state = self.state();
        if !state.popup_visible {
            return;
        }
        unsafe {
            ShowWindow(self.popup, SW_HIDE);
            if state.interactive {
                restore_no_activate(state.popup);
                state.interactive = false;
                let previous = state.previous_foreground;
                if !previous.is_null() && IsWindow(previous) != 0 {
                    SetForegroundWindow(previous);
                }
            }
        }
        state.popup_visible = false;
        state.mouse_tracking = false;
        state.pointer_entered = false;
        state.emit(ShellEvent::Hidden);
    }

    /// Called after the user clicks the top bar or the entry viewport.
    /// Removes `WS_EX_NOACTIVATE` so IME input and Alt+L can work, then focuses.
    pub(crate) fn enter_interactive(&mut self) {
        let state = self.state();
        if state.interactive {
            return;
        }
        unsafe {
            let ex = GetWindowLongPtrW(state.popup, GWL_EXSTYLE) as u32;
            SetWindowLongPtrW(state.popup, GWL_EXSTYLE, (ex & !WS_EX_NOACTIVATE) as isize);
            SetForegroundWindow(state.popup);
        }
        state.interactive = true;
        state.emit(ShellEvent::Interactive);
    }

}

impl Drop for Windows {
    fn drop(&mut self) {
        unsafe {
            // Clearing user data first prevents the wndprocs from touching
            // freed state while the windows are being destroyed.
            if !self.host.is_null() {
                SetWindowLongPtrW(self.host, GWLP_USERDATA, 0);
            }
            if !self.popup.is_null() {
                SetWindowLongPtrW(self.popup, GWLP_USERDATA, 0);
            }
            if !self.popup.is_null() {
                DestroyWindow(self.popup);
            }
            if !self.host.is_null() {
                DestroyWindow(self.host);
            }
            if !self.state.is_null() {
                drop(Box::from_raw(self.state));
            }
        }
    }
}

fn register_class(instance: HINSTANCE, name: &str, proc: WNDPROC) -> Result<()> {
    let class_name = wide(name);
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: proc,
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
    let atom = unsafe { RegisterClassExW(&class) };
    if atom == 0 {
        return Err(Error::Win32("RegisterClassExW failed"));
    }
    Ok(())
}

unsafe fn set_round_corners(hwnd: HWND) {
    let pref = DWMWCP_ROUNDSMALL;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

fn restore_no_activate(hwnd: HWND) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex | WS_EX_NOACTIVATE) as isize);
    }
}

/// Clip the popup into the work area of the monitor containing the cursor.
/// Uses `CalculatePopupWindowPosition(TPM_WORKAREA)` rather than hard-coded
/// screen edges: Windows 11 26H2 allows the taskbar on any edge.
fn popup_position(anchor: Point, size: (i32, i32)) -> RECT {
    let mut out = RECT { left: anchor.x, top: anchor.y, right: anchor.x + size.0, bottom: anchor.y + size.1 };
    let point = POINT { x: anchor.x, y: anchor.y };
    let sz = SIZE { cx: size.0, cy: size.1 };
    let mut work: RECT = unsafe { std::mem::zeroed() };
    unsafe {
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut RECT as *mut c_void, 0) == 0 {
            return out;
        }
        let _ = CalculatePopupWindowPosition(
            &point,
            &sz,
            TPM_WORKAREA | TPM_LEFTALIGN | TPM_TOPALIGN,
            &work,
            &mut out,
        );
    }
    out
}

const TPM_LEFTALIGN: u32 = 0x0000;
const TPM_TOPALIGN: u32 = 0x0000;
const SPI_GETWORKAREA: u32 = 0x0030;
const GWL_EXSTYLE: i32 = -20;
const CS_HREDRAW: u32 = 0x0002;
const CS_VREDRAW: u32 = 0x0001;

/// Convert a Rust string to a NUL-terminated UTF-16 buffer.
/// The returned Vec must outlive the Win32 call that consumes the pointer.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn host_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ShellState };
    match msg {
        WM_NCDESTROY => {
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            0
        }
        WM_SETTINGCHANGE => {
            if !state.is_null() {
                unsafe { (*state).emit(ShellEvent::ThemeChanged) };
            }
            1
        }
        WM_CONTEXTMENU => {
            // Windows may deliver a right click on the v4 tray icon as a
            // native WM_CONTEXTMENU instead of the callback message. Route it
            // through the same path, keeping the screen coordinates in wParam.
            unsafe {
                PostMessageW(
                    hwnd,
                    crate::tray::WM_APP_TRAY_CALLBACK,
                    lparam as usize,
                    WM_CONTEXTMENU as isize,
                )
            };
            0
        }
        _ => {
            if !state.is_null() && unsafe { (*state).sink.on_host_message(msg, wparam, lparam) } {
                return 0;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

unsafe extern "system" fn popup_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ShellState };
    if state.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let st = unsafe { &mut *state };
    match msg {
        WM_NCDESTROY => {
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            0
        }
        WM_KEYDOWN if wparam as u32 == VK_ESCAPE => {
            post_action(st.host, ACTION_HIDE, 0);
            0
        }
        WM_SYSKEYDOWN if (lparam as u32 & (1 << 29)) != 0 && wparam as u32 == 'L' as u32 => {
            st.emit(ShellEvent::ToggleDrawer);
            0
        }
        WM_LBUTTONDOWN => {
            // Let the message loop handle focus changes and top-bar hit tests;
            // the loop owns the `Windows` object needed for those transitions.
            post_action(st.host, ACTION_CLICK, lparam);
            0
        }
        WM_MOUSEHWHEEL => {
            st.emit(ShellEvent::TopbarWheel { delta: wheel_delta(wparam) });
            0
        }
        WM_MOUSEWHEEL => {
            let delta = wheel_delta(wparam);
            if in_capsule(hwnd, st.dpi) {
                st.emit(ShellEvent::TopbarWheel { delta });
            } else {
                st.emit(ShellEvent::Mouse { msg, wparam, lparam });
            }
            0
        }
        WM_MOUSEMOVE => {
            track_mouse_leave(hwnd, st);
            if (wparam & MK_LBUTTON) != 0 {
                if let Some(start) = st.drag_start {
                    let x = crate::loword_lparam(lparam);
                    let dx = x - start;
                    if dx.abs() >= capsule_step(st.dpi) {
                        st.drag_start = Some(x);
                        st.emit(ShellEvent::TopbarDrag { dx });
                        return 0;
                    }
                }
            }
            st.emit(ShellEvent::Mouse { msg, wparam, lparam });
            0
        }
        WM_LBUTTONUP => {
            st.drag_start = None;
            st.emit(ShellEvent::Mouse { msg, wparam, lparam });
            0
        }
        WM_RBUTTONUP => {
            st.emit(ShellEvent::Mouse { msg, wparam, lparam });
            0
        }
        WM_MOUSELEAVE => {
            // TME_LEAVE is one-shot: re-arm on the next WM_MOUSEMOVE.
            st.mouse_tracking = false;
            // Unpinned popups mirror GoldenDict-ng's scan popup: leaving the
            // window hides it immediately. Pin and the dictionary-source
            // list are the only exceptions; WM_TIMER covers the case where
            // the list disappears while the pointer is still outside.
            let list_visible = !st.list_hwnd.is_null() && unsafe { IsWindowVisible(st.list_hwnd) } != 0;
            if !st.pinned && !list_visible {
                post_action(st.host, ACTION_HIDE, 0);
            }
            0
        }
        WM_DPICHANGED => {
            let dpi = (wparam as u32) & 0xFFFF;
            let suggested = unsafe { *(lparam as *const RECT) };
            let size = crate::dpi::scale_size((920, 600), dpi);
            st.popup_size = size;
            st.dpi = dpi;
            unsafe {
                SetWindowPos(
                    hwnd,
                    ptr::null_mut(),
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            st.emit(ShellEvent::DpiChanged { dpi });
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let width = st.popup_size.0;
            let dpi = st.dpi;
            crate::topbar::paint(hdc, width, dpi, st.theme, st.pinned);
            st.emit(ShellEvent::Repaint { hdc });
            unsafe { EndPaint(hwnd, &ps) };
            0
        }
        WM_SETTINGCHANGE => {
            st.emit(ShellEvent::ThemeChanged);
            0
        }
        WM_KILLFOCUS => {
            post_action(st.host, ACTION_HIDE, 0);
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

const VK_ESCAPE: u32 = 0x1B;
const WM_LBUTTONDOWN_MSG: u32 = 0x0201;
const MK_LBUTTON: usize = 0x0001;

pub(crate) const WM_APP_SHELL_ACTION: u32 = 0x8000 + 5;
pub(crate) const ACTION_HIDE: usize = 1;
pub(crate) const ACTION_CLICK: usize = 2;

/// Ask Windows for a one-shot `WM_MOUSELEAVE`. Called only from
/// `WM_MOUSEMOVE`, so a popup that appears away from the pointer stays visible
/// until the pointer has actually entered it once.
fn track_mouse_leave(hwnd: HWND, st: &mut ShellState) {
    st.pointer_entered = true;
    if st.mouse_tracking { return; }
    let mut tme: TRACKMOUSEEVENT = unsafe { std::mem::zeroed() };
    tme.cbSize = std::mem::size_of::<TRACKMOUSEEVENT>() as u32;
    tme.dwFlags = TME_LEAVE;
    tme.hwndTrack = hwnd;
    if unsafe { TrackMouseEvent(&mut tme) } != 0 {
        st.mouse_tracking = true;
    }
}

fn post_action(host: HWND, action: usize, data: isize) {
    unsafe { PostMessageW(host, WM_APP_SHELL_ACTION, action, data) };
}

pub(crate) fn click_event(lparam: isize) -> ShellEvent {
    ShellEvent::Mouse { msg: WM_LBUTTONDOWN_MSG, wparam: 1, lparam }
}

/// Top-bar button identifiers, used by `TopbarAction`.
pub(crate) fn action_from_point(x: i32, y: i32, width: i32, dpi: u32) -> Option<TopbarAction> {
    let icon = crate::dpi::scale_size((40, 40), dpi).0;
    let height = crate::dpi::scale_size((920, 46), dpi).1;
    if y < 0 || y > height {
        return None;
    }
    // Left cluster: history back/forward, then the dictionary-source capsule.
    if x < icon {
        return Some(TopbarAction::HistoryBack);
    }
    if x < icon * 2 {
        return Some(TopbarAction::HistoryForward);
    }
    if x < icon * 8 {
        return Some(TopbarAction::DictSource);
    }
    // Right-hand button strip is 6 icons.
    let first = width - icon * 6;
    if x < first {
        return None;
    }
    match (x - first) / icon {
        0 => Some(TopbarAction::Pronounce),
        1 => Some(TopbarAction::Favorite),
        2 => Some(TopbarAction::Pin),
        3 => Some(TopbarAction::Settings),
        4 => Some(TopbarAction::MinimizeToTray),
        5 => Some(TopbarAction::Close),
        _ => None,
    }
}

fn wheel_delta(wparam: WPARAM) -> i32 {
    ((wparam >> 16) & 0xFFFF) as i16 as i32
}

fn capsule_step(dpi: u32) -> i32 {
    crate::dpi::scale_size((40, 40), dpi).0
}

/// Wheel coordinates for WM_MOUSEWHEEL are screen-relative; convert them
/// before checking the capsule region.
fn in_capsule(hwnd: HWND, dpi: u32) -> bool {
    let icon = crate::dpi::scale_size((40, 40), dpi).0;
    let height = crate::dpi::scale_size((920, 46), dpi).1;
    let mut p: POINT = unsafe { std::mem::zeroed() };
    unsafe {
        GetCursorPos(&mut p);
        ScreenToClient(hwnd, &mut p);
    }
    p.y >= 0 && p.y < height && p.x >= icon * 2 && p.x < icon * 8
}
