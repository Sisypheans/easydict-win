//! Native window creation, window procedure and per-window state ownership.
//!
//! Structure follows the standard Win32 "hidden top-level host + popup" pattern:
//! the host is a real (hidden) top-level window so it receives broadcast messages
//! such as `TaskbarCreated`, and all Rust state is owned through `GWLP_USERDATA`
//! and freed in `WM_NCDESTROY`.

use std::ffi::c_void;
use std::ptr;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, HDC, InvalidateRect, PAINTSTRUCT, ScreenToClient,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::{Error, EventSink, Point, Result, ShellEvent, Theme, TopbarAction};

const GWLP_USERDATA: i32 = -21;
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWCP_ROUNDSMALL: u32 = 2;
const TPM_WORKAREA: u32 = 0x0001_0000;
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
    /// True once the pointer has entered the popup after it was shown
    /// (GoldenDict-ng's `mouseEnteredOnce`).
    pub(crate) pointer_entered: bool,
    /// Deadline of the one-shot hide timer; `None` means no countdown.
    /// The Win32 timer polls cursor geometry and cancels it on re-entry.
    pub(crate) hide_deadline: Option<Instant>,
    pub(crate) previous_foreground: HWND,
    pub(crate) popup_size: (i32, i32),
    pub(crate) dpi: u32,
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
                // WS_THICKFRAME gives the native sizing borders and lets
                // DefWindowProc drive the move/size modal loop from
                // WM_NCLBUTTONDOWN. Without it a WS_POPUP has no non-client
                // area and HTCAPTION / HT*SIZE hit tests are ignored.
                // WS_CLIPCHILDREN keeps top-bar painting from overwriting the
                // native search Edit child (no white flash on repaint).
                WS_POPUP | WS_THICKFRAME | WS_CLIPCHILDREN | WS_VISIBLE,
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
            let icon = crate::icon::app_icon();
            SendMessageW(popup, WM_SETICON, 0, icon as isize); // ICON_SMALL
            SendMessageW(popup, WM_SETICON, 1, icon as isize); // ICON_BIG
        }

        let state = Box::into_raw(Box::new(ShellState {
            sink,
            host,
            popup,
            popup_visible: false,
            interactive: false,
            pinned: false,
            mouse_tracking: false,
            pointer_entered: false,
            hide_deadline: None,
            previous_foreground: ptr::null_mut(),
            popup_size: (w, h),
            dpi,
            theme: Theme::Light,
        }));
        unsafe {
            SetWindowLongPtrW(host, GWLP_USERDATA, state as isize);
            SetWindowLongPtrW(popup, GWLP_USERDATA, state as isize);
        }
        crate::search_box::create(popup, host, w, dpi);

        Ok(Self { host, popup, instance, state })
    }

    pub(crate) fn state(&self) -> &mut ShellState {
        // Invariant: non-null between `new` and `Drop`.
        unsafe { &mut *self.state }
    }

    /// Show the popup near `anchor` without taking foreground focus.
    pub(crate) fn show_popup(&mut self, anchor: Point) {
        if !self.state().popup_visible {
            self.state().previous_foreground = unsafe { GetForegroundWindow() };
        }
        // popup_position and SetWindowPos work in window-rect coordinates,
        // while popup_size tracks the client rect. Use the real window rect so
        // showing the popup cannot shrink it by the WS_THICKFRAME borders.
        let mut wr: RECT = unsafe { std::mem::zeroed() };
        let window_size = if unsafe { GetWindowRect(self.popup, &mut wr) } != 0 {
            (wr.right - wr.left, wr.bottom - wr.top)
        } else {
            self.state().popup_size
        };
        let rect = popup_position(anchor, window_size);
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
        // SetWindowPos sends WM_SIZE synchronously; call this as a guard for
        // the case where Windows kept the size but changed the frame metrics.
        self.sync_client_size();
        let state = self.state();
        state.popup_visible = true;
        // GoldenDict-ng resets mouseEnteredOnce and starts polling only when
        // the popup is freshly shown; a stale WM_MOUSELEAVE from the previous
        // showing must not hide the new one.
        state.mouse_tracking = false;
        state.pointer_entered = false;
        state.hide_deadline = None;
        state.emit(ShellEvent::Shown { anchor });
    }

    /// Apply a saved size (physical pixels) and publish the resulting client
    /// rect. `WM_SIZE` normally does this for us; this covers startup restore.
    pub(crate) fn set_popup_size(&mut self, width: i32, height: i32) {
        if width <= 0 || height <= 0 { return; }
        // The saved value is a client size; SetWindowPos takes the window
        // rect, so add the current non-client border thickness.
        unsafe {
            let mut wr: RECT = std::mem::zeroed();
            let mut cr: RECT = std::mem::zeroed();
            if GetWindowRect(self.popup, &mut wr) == 0 || GetClientRect(self.popup, &mut cr) == 0 {
                return;
            }
            let dx = (wr.right - wr.left) - (cr.right - cr.left);
            let dy = (wr.bottom - wr.top) - (cr.bottom - cr.top);
            SetWindowPos(
                self.popup,
                ptr::null_mut(),
                0, 0, width + dx, height + dy,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOMOVE,
            );
        }
        self.sync_client_size();
    }

    /// Read the real client rect and emit a Resized event whenever it differs
    /// from the cached size. All top-bar painting, hit testing and view sizing
    /// must derive from this single source of truth.
    pub(crate) fn sync_client_size(&mut self) {
        sync_from_wndproc(self.state());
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
        crate::search_box::reset_focus();
        state.mouse_tracking = false;
        state.pointer_entered = false;
        state.hide_deadline = None;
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
        hIcon: crate::icon::app_icon(),
        hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: crate::icon::app_icon(),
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
const WM_SIZE: u32 = 0x0005;
const WM_NCHITTEST: u32 = 0x0084;
const WM_EXITSIZEMOVE: u32 = 0x0232;
const WM_GETMINMAXINFO: u32 = 0x0024;
const HTCLIENT: isize = 1;
const HTCAPTION: isize = 2;

#[repr(C)]
struct MinMaxInfo {
    pt_reserved: POINT,
    pt_max_size: POINT,
    pt_max_position: POINT,
    pt_min_track_size: POINT,
    pt_max_track_size: POINT,
}

/// Keep the cached size equal to the real client rect and publish changes.
/// Called from WM_SIZE / WM_DPICHANGED inside the window procedure.
fn sync_from_wndproc(st: &mut ShellState) {
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(st.popup, &mut rect) } == 0 { return; }
    let size = (rect.right - rect.left, rect.bottom - rect.top);
    if st.popup_size == size { return; }
    st.popup_size = size;
    st.emit(ShellEvent::Resized {
        width: size.0.max(0) as u32,
        height: size.1.max(0) as u32,
    });
}

/// Let DefWindowProc handle the WS_THICKFRAME borders first (it returns
/// HT*SIZE for the native resize handles), then turn the empty part of the
/// top bar into an HTCAPTION drag handle. Top-bar buttons stay HTCLIENT so
/// their clicks still go through ACTION_CLICK.
fn hit_test(hwnd: HWND, st: &mut ShellState, lparam: isize) -> LRESULT {
    let native = unsafe { DefWindowProcW(hwnd, WM_NCHITTEST, 0, lparam) };
    if native != HTCLIENT { return native; }
    let x = (lparam & 0xFFFF) as i16 as i32;
    let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
    let mut p = POINT { x, y };
    unsafe { ScreenToClient(hwnd, &mut p) };
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0 { return HTCLIENT; }
    let bar = crate::dpi::scale_size((920, 46), st.dpi).1;
    if p.y >= 0 && p.y < bar && p.x >= 0 && p.x < rect.right
        && action_from_point(p.x, p.y, rect.right, st.dpi).is_none()
    {
        return HTCAPTION;
    }
    HTCLIENT
}

/// Convert a Rust string to a NUL-terminated UTF-16 buffer.
/// The returned Vec must outlive the Win32 call that consumes the pointer.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// GET_X_LPARAM / GET_Y_LPARAM packed into a WPARAM-compatible value.
pub(crate) fn packed_cursor() -> usize {
    let p = cursor_point();
    ((p.y as i16 as u16 as usize) << 16) | (p.x as i16 as u16 as usize)
}

pub(crate) fn cursor_point() -> crate::Point {
    let mut p: POINT = unsafe { std::mem::zeroed() };
    unsafe { GetCursorPos(&mut p) };
    crate::Point { x: p.x, y: p.y }
}

unsafe extern "system" fn host_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        host_dispatch(hwnd, msg, wparam, lparam)
    })) {
        Ok(result) => result,
        Err(payload) => { crate::log_panic("host_wndproc", payload); 0 }
    }
}

unsafe fn host_dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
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
        crate::tray::WM_APP_TRAY_CALLBACK => {
            // The shell can deliver the icon callback with SendMessage. Such
            // non-queued messages reach this wndproc while the thread is
            // waiting in GetMessageW, so Shell::run's queue filter never sees
            // them. Re-post under a dedicated id to make them queued.
            tracing::info!(wparam, lparam, "tray callback delivered to wndproc");
            unsafe {
                PostMessageW(hwnd, crate::tray::WM_APP_TRAY_DISPATCH, wparam, lparam)
            };
            0
        }
        WM_CONTEXTMENU => {
            // Windows may deliver a right click on the v4 tray icon as a
            // native WM_CONTEXTMENU instead of the callback message. Route it
            // through the same path, keeping the screen coordinates in wParam.
            // Keyboard-generated WM_CONTEXTMENU uses -1 for both axes; fall
            // back to the real cursor position in that case.
            let packed = if (lparam as u32) == 0xFFFF_FFFF || lparam == -1 {
                packed_cursor()
            } else {
                lparam as usize
            };
            tracing::info!(packed, "tray WM_CONTEXTMENU delivered to wndproc");
            unsafe {
                PostMessageW(
                    hwnd,
                    crate::tray::WM_APP_TRAY_DISPATCH,
                    packed,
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
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        popup_dispatch(hwnd, msg, wparam, lparam)
    })) {
        Ok(result) => result,
        Err(payload) => { crate::log_panic("popup_wndproc", payload); 0 }
    }
}

unsafe fn popup_dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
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
        WM_CLOSE => {
            // Never destroy the popup: ShellState's handles and GWLP_USERDATA
            // remain live for the process lifetime. Hide instead.
            post_action(st.host, ACTION_HIDE, 0);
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
        WM_PARENTNOTIFY if (wparam & 0xFFFF) == WM_LBUTTONDOWN_MSG as usize => {
            // Clicking the native search Edit sends WM_PARENTNOTIFY to the
            // popup instead of WM_LBUTTONDOWN. Enter interactive mode so IME
            // input is accepted.
            post_action(st.host, ACTION_CLICK, lparam);
            0
        }
        WM_MOUSEHWHEEL | WM_MOUSEWHEEL => {
            st.emit(ShellEvent::Mouse { msg, wparam, lparam });
            0
        }
        WM_MOUSEMOVE => {
            track_mouse_leave(hwnd, st);
            st.emit(ShellEvent::Mouse { msg, wparam, lparam });
            0
        }
        WM_LBUTTONUP => {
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
            // GoldenDict-ng's leaveEvent never hides directly: combo boxes
            // and window moves generate spurious leave events, so it checks
            // the cursor coordinates and mouse buttons, then starts a
            // 400 ms one-shot timer. The shell's timer poll cancels it when
            // the pointer is back inside (enterEvent).
            arm_hide_timer(hwnd, st);
            0
        }
        WM_DPICHANGED => {
            let dpi = (wparam as u32) & 0xFFFF;
            let suggested = unsafe { *(lparam as *const RECT) };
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
            let mut cr: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetClientRect(hwnd, &mut cr) };
            crate::search_box::layout(cr.right - cr.left, dpi);
            sync_from_wndproc(st);
            st.emit(ShellEvent::DpiChanged { dpi });
            0
        }
        WM_ERASEBKGND => {
            // Every pixel is painted by WM_PAINT (viewport blit + top bar).
            // Never fill white here: erasing the whole client before a
            // viewport-only repaint is what made the top bar flash.
            1
        }
        WM_SIZE => {
            let mut cr: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetClientRect(hwnd, &mut cr) };
            crate::search_box::layout(cr.right - cr.left, st.dpi);
            sync_from_wndproc(st);
            unsafe { InvalidateRect(hwnd, ptr::null(), 1) };
            0
        }
        WM_EXITSIZEMOVE => {
            st.emit(ShellEvent::SizeCommitted);
            0
        }
        WM_GETMINMAXINFO => {
            let info = unsafe { &mut *(lparam as *mut MinMaxInfo) };
            let (w, h) = crate::dpi::scale_size((420, 260), st.dpi);
            info.pt_min_track_size.x = w;
            info.pt_min_track_size.y = h;
            0
        }
        WM_NCHITTEST => hit_test(hwnd, st, lparam),
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rect: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetClientRect(hwnd, &mut rect) };
            let dpi = st.dpi;
            let bar = crate::dpi::scale_size((920, 46), dpi).1;
            // Paint the page first (a full repaint clears only the viewport),
            // then the native top bar only when the update region covers it.
            // Scrolling invalidates just the viewport, so the top bar is not
            // erased/redrawn at 60 fps.
            let viewport = ps.rcPaint.bottom > bar;
            st.emit(ShellEvent::Repaint { hdc, viewport });
            if ps.rcPaint.top < bar {
                crate::topbar::paint(hdc, rect.right - rect.left, dpi, st.theme, st.pinned);
            }
            unsafe { EndPaint(hwnd, &ps) };
            0
        }
        WM_SETTINGCHANGE => {
            // The top bar is no longer repainted with the viewport, so a
            // theme change must invalidate its strip explicitly.
            let mut cr: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetClientRect(hwnd, &mut cr) };
            let bar = crate::dpi::scale_size((920, 46), st.dpi).1;
            let rect = RECT { left: 0, top: 0, right: cr.right, bottom: bar };
            unsafe { InvalidateRect(hwnd, &rect, 0) };
            st.emit(ShellEvent::ThemeChanged);
            0
        }
        WM_KILLFOCUS => {
            // Focus loss alone is not a hide reason in GoldenDict-ng (the
            // popup is no-activate by default). The geometry poll decides.
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

const VK_ESCAPE: u32 = 0x1B;
const WM_LBUTTONDOWN_MSG: u32 = 0x0201;

pub(crate) const WM_APP_SHELL_ACTION: u32 = 0x8000 + 5;
pub(crate) const ACTION_HIDE: usize = 1;
pub(crate) const ACTION_CLICK: usize = 2;

/// GoldenDict-ng's hideTimer interval (scanpopup.cc): a one-shot 400 ms
/// countdown, cancelled whenever the pointer is back inside the popup.
pub(crate) const HIDE_GRACE: Duration = Duration::from_millis(400);
/// Before the pointer has entered once, GoldenDict-ng allows a 60 px
/// proximity band around the frame and only hides when it is farther away.
pub(crate) const HIDE_PROXIMITY: i32 = 60;

/// Client rect in screen coordinates: Qt's `geometry()` equivalent, so the
/// WS_THICKFRAME non-client border is not treated as part of the popup.
pub(crate) fn client_rect_on_screen(hwnd: HWND) -> Option<RECT> {
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0 { return None; }
    let mut origin = POINT { x: 0, y: 0 };
    if unsafe { ClientToScreen(hwnd, &mut origin) } == 0 { return None; }
    Some(RECT {
        left: origin.x,
        top: origin.y,
        right: origin.x + (rect.right - rect.left),
        bottom: origin.y + (rect.bottom - rect.top),
    })
}

pub(crate) fn cursor_in_rect(p: Point, rect: &RECT) -> bool {
    p.x >= rect.left && p.x < rect.right && p.y >= rect.top && p.y < rect.bottom
}

/// `QApplication::mouseButtons() == Qt::NoButton` equivalent: a drag or
/// resize in progress must never be interrupted by the hide countdown.
pub(crate) fn mouse_button_down() -> bool {
    const VK_LBUTTON: i32 = 0x01;
    const VK_RBUTTON: i32 = 0x02;
    const VK_MBUTTON: i32 = 0x04;
    unsafe {
        [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON]
            .iter()
            .any(|&vk| (GetAsyncKeyState(vk) as u16 & 0x8000) != 0)
    }
}

/// GoldenDict-ng's `leaveEvent`: start the one-shot hide timer only when
/// unpinned, no mouse buttons are held, and the cursor really is outside.
fn arm_hide_timer(hwnd: HWND, st: &mut ShellState) {
    if !st.popup_visible || st.pinned { return; }
    if mouse_button_down() { st.hide_deadline = None; return; }
    let Some(rect) = client_rect_on_screen(hwnd) else { return; };
    if cursor_in_rect(cursor_point(), &rect) { st.hide_deadline = None; return; }
    if st.hide_deadline.is_none() {
        st.hide_deadline = Some(Instant::now() + HIDE_GRACE);
    }
}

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
    // Left cluster: history back/forward; the space between them and the
    // right-hand strip belongs to the search Edit and the HTCAPTION drag area.
    if x < icon {
        return Some(TopbarAction::HistoryBack);
    }
    if x < icon * 2 {
        return Some(TopbarAction::HistoryForward);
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
