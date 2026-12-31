//! Native window creation, window procedure and per-window state ownership.
//!
//! Structure follows the standard Win32 "hidden top-level host + popup" pattern:
//! the host is a real (hidden) top-level window so it receives broadcast messages
//! such as `TaskbarCreated`, and all Rust state is owned through `GWLP_USERDATA`
//! and freed in `WM_NCDESTROY`.

use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;
use std::time::Instant;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreatePen, CreateRoundRectRgn, DeleteObject, EndPaint, GetMonitorInfoW,
    GetStockObject, HBRUSH, HDC, HOLLOW_BRUSH, InvalidateRect, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, MonitorFromPoint, PAINTSTRUCT, RoundRect, ScreenToClient,
    SelectObject, SetBkColor, SetTextColor, SetWindowRgn,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::auto_hide::{AutoHideConditions, AutoHideDecision, AutoHideProbe, AutoHideState};
use crate::screen;
use crate::window_role::WindowRole;
use crate::window_state::WindowPresentation;
use crate::{Error, EventSink, Point, Result, ShellEvent, Theme, TopbarAction};

const GWLP_USERDATA: i32 = -21;
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWCP_ROUNDSMALL: u32 = 2;
const POPUP_CLASS: &str = "EasyDictWinPopup";
const HOST_CLASS: &str = "EasyDictWinHost";

/// Bring the main window to the foreground reliably when invoked from a
/// global hotkey or the tray while another app owns the foreground.
///
/// `SetForegroundWindow` alone is rejected by the Windows foreground lock for
/// a background process. Two established Win32 patterns are combined:
/// attaching to the foreground thread's input queue for the activation call,
/// and a temporary topmost -> not-topmost Z-order pulse. The window is NOT
/// left topmost, so settings dialogs and message boxes can appear above it.
pub(crate) unsafe fn activate_foreground(hwnd: HWND, stay_topmost: bool) {
    unsafe {
        let fg = GetForegroundWindow();
        let current_tid = GetCurrentThreadId();
        let fg_tid = if fg.is_null() { 0 } else { GetWindowThreadProcessId(fg, ptr::null_mut()) };
        let attached = fg_tid != 0 && fg_tid != current_tid && AttachThreadInput(current_tid, fg_tid, 1) != 0;
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let final_z = if stay_topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
        SetWindowPos(hwnd, final_z, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        ShowWindow(hwnd, SW_SHOW);
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
        if attached {
            AttachThreadInput(current_tid, fg_tid, 0);
        }
        SetFocus(hwnd);
    }
}
pub(crate) const WM_APP_SET_FROM_APP: u32 = 0x8000 + 13;
pub(crate) const WM_APP_SHOW_MAIN: u32 = 0x8000 + 14;
pub(crate) const WM_APP_WAKE: u32 = 0x8000 + 17;
/// Wake the message loop only to recompute its next wait deadline; unlike
/// WM_APP_WAKE this does not request an immediate `Tick`.
pub(crate) const WM_APP_RESCHEDULE: u32 = 0x8000 + 18;
pub(crate) const WM_APP_SET_FAVORITE: u32 = 0x8000 + 11;
pub(crate) const WM_APP_SET_THEME: u32 = 0x8000 + 15;
pub(crate) static SHELL_HOST: OnceLock<isize> = OnceLock::new();

/// Queue a top-bar favorite-state update. Posting (instead of mutating
/// `ShellState`) avoids aliasing the `&mut ShellState` that is borrowed while
/// an `EventSink` callback runs.
pub fn post_favorite_indicator(favorite: bool) {
    if let Some(host) = SHELL_HOST.get() {
        unsafe { PostMessageW(*host as HWND, WM_APP_SET_FAVORITE, favorite as usize, 0) };
    }
}

/// Queue the persistent main lookup window to be shown (used after OCR
/// recognition finishes, since the app sink cannot borrow `Shell` directly).
pub fn show_main() {
    if let Some(host) = SHELL_HOST.get() {
        unsafe { PostMessageW(*host as HWND, WM_APP_SHOW_MAIN, 0, 0) };
    }
}

/// Queue a top-bar/chrome theme update without borrowing `ShellState`.
pub fn post_theme(theme: Theme) {
    if let Some(host) = SHELL_HOST.get() {
        unsafe { PostMessageW(*host as HWND, WM_APP_SET_THEME, theme.is_dark() as usize, 0) };
    }
}

fn invalidate_topbar_of(st: &ShellState) {
    let mut cr: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(st.popup, &mut cr) } == 0 { return; }
    // Must match the real bar height exactly. Using a taller constant (46 DIP)
    // extended the update rect past the bar, so WM_PAINT classified a hover
    // repaint as `viewport = true` and repainted the sidebar/content too,
    // which was visible as flicker as the cursor crossed top-bar buttons.
    let bar = crate::topbar::bar_height(st.dpi);
    let rect = RECT { left: 0, top: 0, right: cr.right, bottom: bar };
    unsafe { InvalidateRect(st.popup, &rect, 0) };
}

/// Invalidate only the rectangle of one top-bar button. Hover transitions
/// usually touch two buttons; repainting only those small rects (instead of
/// the whole bar) keeps the hover feedback immediate and avoids any visible
/// full-row flash while the cursor crosses the action cluster.
fn invalidate_topbar_action(st: &ShellState, action: crate::topbar::BarAction) {
    let mut cr: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(st.popup, &mut cr) } == 0 { return; }
    let rect = crate::topbar::button_rect(action, cr.right - cr.left, st.dpi, st.role());
    let pad = 1;
    let r = RECT {
        left: rect.0 - pad,
        top: rect.1 - pad,
        right: rect.2 + pad,
        bottom: (rect.3 + pad).min(crate::topbar::bar_height(st.dpi)),
    };
    unsafe { InvalidateRect(st.popup, &r, 0) };
}

/// Update the iced-style hover highlight only when the hovered button changes;
/// moving inside the same target must not repaint the top bar.
fn update_topbar_hover(st: &mut ShellState, x: i32, y: i32) {
    let mut cr: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(st.popup, &mut cr) } == 0 { return; }
    let hovered = crate::topbar::action_at(x, y, cr.right - cr.left, st.dpi, st.role());
    if st.hovered_action != hovered {
        let old = st.hovered_action;
        st.hovered_action = hovered;
        if let Some(a) = old { invalidate_topbar_action(st, a); }
        if let Some(a) = hovered { invalidate_topbar_action(st, a); }
    }
}

fn clear_topbar_hover(st: &mut ShellState) {
    if let Some(old) = st.hovered_action.take() {
        invalidate_topbar_action(st, old);
    }
}

/// Everything the window procedure needs, owned by the host window.
pub(crate) struct ShellState {
    pub(crate) sink: Box<dyn EventSink>,
    pub(crate) host: HWND,
    pub(crate) popup: HWND,
    pub(crate) popup_visible: bool,
    pub(crate) interactive: bool,
    /// Pin toggled from the top bar; a pinned popup never auto-hides.
    pub(crate) pinned: bool,
    /// Top-bar button currently under the cursor (iced `Status::Hovered`).
    pub(crate) hovered_action: Option<crate::topbar::BarAction>,
    pub(crate) previous_foreground: HWND,
    /// Active role (quick popup vs main window) and each role's client size.
    presentation: WindowPresentation,
    /// GoldenDict-ng-compatible leave/proximity/grace state machine.
    auto_hide: AutoHideState,
    pub(crate) favorite: bool,
    pub(crate) dpi: u32,
    pub(crate) theme: Theme,
    /// True from WM_ENTERSIZEMOVE through WM_EXITSIZEMOVE; auto-hide is
    /// suspended during the native resize/move modal loop (iced/winit likewise
    /// never hides a window because the pointer is on a sizing border).
    pub(crate) in_size_move: bool,
    pub(crate) edit_brush: HBRUSH,
    pub(crate) edit_brush_color: u32,
}

/// Fixed main-window sidebar width from design C (328 DIP).
const MAIN_SIDEBAR_DIP: i32 = 328;

pub fn topbar_height_px(dpi: u32) -> i32 {
    crate::topbar::bar_height(dpi)
}

/// The sidebar no longer supports resizing; its width is fixed to the design
/// spec so the sidebar/content proportion always matches design C.
pub fn sidebar_width_px(_dip: u32, dpi: u32) -> i32 {
    crate::dpi::scale_size((MAIN_SIDEBAR_DIP, 0), dpi).0.max(0)
}

/// The design divider is a 1 px hairline painted inside the sidebar edge, so
/// the content pane starts directly at `sidebar_width_px`.
pub fn splitter_width_px(_dpi: u32) -> i32 {
    0
}

/// Scale a logical pixel value on the given DPI.
pub fn scale_dip(dip: i32, dpi: u32) -> i32 {
    crate::dpi::scale_size((dip, dip), dpi).0
}

/// Search box bounds inside the main-window sidebar (above History/Favorites).
pub fn main_search_rect(sidebar_dip: u32, dpi: u32) -> (i32, i32, i32, i32) {
    let bar = crate::topbar::bar_height(dpi);
    let sidebar = sidebar_width_px(sidebar_dip, dpi);
    let height = crate::dpi::scale_size((54, 54), dpi).1;
    // Design C: full-width white search strip directly under the top bar.
    (0, bar, sidebar.max(40), bar + height)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextMenuAction {
    Copy,
    Lookup,
}

/// Show the native right-click menu for selected result-page text. Items are
/// disabled when the selection is empty, matching standard text controls.
pub fn show_text_context_menu(owner: HWND, selection: &str) -> Option<TextMenuAction> {
    let enabled = !selection.trim().is_empty();
    let labels = crate::strings();
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() { return None; }
        let copy_label = wide(labels.menu_copy);
        let lookup_label = wide(labels.menu_lookup);
        let flags = MF_STRING | if enabled { 0 } else { MF_GRAYED };
        AppendMenuW(menu, flags, 1, copy_label.as_ptr());
        AppendMenuW(menu, flags, 2, lookup_label.as_ptr());
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(owner);
        let cmd = TrackPopupMenuEx(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
            pt.x,
            pt.y,
            owner,
            ptr::null(),
        );
        PostMessageW(owner, WM_NULL, 0, 0);
        DestroyMenu(menu);
        match cmd {
            1 => Some(TextMenuAction::Copy),
            2 => Some(TextMenuAction::Lookup),
            _ => None,
        }
    }
}

/// Lazily create the cached Edit background brush for the current theme.
fn ensure_edit_brush(st: &mut ShellState) {
    let color = st.theme.tokens().card;
    if !st.edit_brush.is_null() && st.edit_brush_color == color { return; }
    let brush = unsafe { windows_sys::Win32::Graphics::Gdi::CreateSolidBrush(color) };
    if brush.is_null() { return; }
    if !st.edit_brush.is_null() {
        unsafe { DeleteObject(st.edit_brush as windows_sys::Win32::Graphics::Gdi::HGDIOBJ) };
    }
    st.edit_brush = brush;
    st.edit_brush_color = color;
}

impl ShellState {
    pub(crate) fn emit(&mut self, event: ShellEvent) {
        self.sink.on_event(event);
    }

    fn role(&self) -> WindowRole {
        self.presentation.role()
    }

    fn client_size(&self) -> (i32, i32) {
        self.presentation.client_size()
    }

    fn auto_hide_conditions(&self) -> AutoHideConditions {
        AutoHideConditions::new(
            self.popup_visible,
            self.role(),
            self.pinned,
            self.in_size_move,
        )
    }
}

/// A window handle stored in a `static` behind a `Mutex`.
///
/// Win32 window handles are process-wide and only used on the thread that owns
/// the message queue (`PostMessageW` is thread-safe), so sharing the opaque
/// pointer through a global is sound here.
#[derive(Clone, Copy, Debug)]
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
        let (mw, mh) = crate::dpi::scale_size((1120, 760), dpi);
        let popup_class = wide(POPUP_CLASS);
        let popup_title = wide("EasyDictWin");
        let popup = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_COMPOSITED,
                popup_class.as_ptr(),
                popup_title.as_ptr(),
                // WS_THICKFRAME gives the native sizing borders and lets
                // DefWindowProc drive the move/size modal loop from
                // WM_NCLBUTTONDOWN. Without it a WS_POPUP has no non-client
                // area and HTCAPTION / HT*SIZE hit tests are ignored.
                // WS_CLIPCHILDREN keeps top-bar painting from overwriting the
                // native search Edit child (no white flash on repaint).
                WS_POPUP | WS_THICKFRAME | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | WS_VISIBLE,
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
            hovered_action: None,
            previous_foreground: ptr::null_mut(),
            presentation: WindowPresentation::new((w, h), (mw, mh)),
            auto_hide: AutoHideState::default(),
            favorite: false,
            dpi,
            theme: Theme::Light,
            in_size_move: false,
            edit_brush: ptr::null_mut(),
            edit_brush_color: u32::MAX,
        }));
        let _ = SHELL_HOST.set(host as isize);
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

    pub(crate) fn role(&self) -> WindowRole {
        self.state().role()
    }

    pub(crate) fn client_size(&self) -> (i32, i32) {
        self.state().client_size()
    }

    pub(crate) fn auto_hide_deadline(&self) -> Option<Instant> {
        self.state().auto_hide.deadline()
    }

    pub(crate) fn auto_hide_poll_active(&self) -> bool {
        self.state().auto_hide_conditions().allows_auto_hide()
    }

    /// Run one cursor poll. Returns true only when the popup should hide.
    pub(crate) fn poll_auto_hide(&mut self) -> bool {
        let st = self.state();
        let conditions = st.auto_hide_conditions();
        if !conditions.allows_auto_hide() {
            return false;
        }
        let probe = AutoHideProbe::for_window(st.popup);
        matches!(
            st.auto_hide.check(Instant::now(), conditions, probe),
            AutoHideDecision::Hide
        )
    }

    pub(crate) fn clear_expired_auto_hide(&mut self) {
        self.state().auto_hide.clear_expired(Instant::now());
    }

    /// Show the quick lookup popup near `anchor` without taking foreground focus.
    pub(crate) fn show_popup(&mut self, anchor: Point) {
        if self.state().role().is_main() {
            // Leaving the main window: remember its size, restore the
            // quick popup's topmost/no-activate tool-window styles. The Shell
            // only updates a taskbar button when the style change happens while
            // the window is hidden, so hide first and let the later
            // SetWindowPos(SHOWWINDOW) reveal the popup in its new role.
            let quick;
            let was_visible = self.state().popup_visible;
            {
                let st = self.state();
                quick = st.presentation.switch_to(WindowRole::Quick);
                unsafe {
                    if was_visible { ShowWindow(st.popup, SW_HIDE); }
                    apply_role_ex_style(st.popup, WindowRole::Quick, st.pinned);
                }
                // A fresh quick popup always starts non-interactive with
                // WS_EX_NOACTIVATE; the first click re-enters interactive mode.
                st.interactive = false;
                st.hovered_action = None;
            }
            self.apply_client_size(quick.0, quick.1);
        }
        let role = self.state().role();
        let (client_w, _client_h) = self.current_client_size();
        crate::search_box::layout(client_w, self.state().dpi, role, 0);
        if !self.state().popup_visible {
            self.state().previous_foreground = unsafe { GetForegroundWindow() };
        }
        // popup_position and SetWindowPos work in window-rect coordinates,
        // while presentation.client_size tracks the client rect. Use the real
        // window rect so showing the popup cannot shrink it by the
        // WS_THICKFRAME borders.
        let mut wr: RECT = unsafe { std::mem::zeroed() };
        let window_size = if unsafe { GetWindowRect(self.popup, &mut wr) } != 0 {
            (wr.right - wr.left, wr.bottom - wr.top)
        } else {
            self.client_size()
        };
        let rect = popup_position(anchor, window_size);
        let pinned = self.state().pinned;
        // A background process (global hotkey hook) does not own foreground
        // permission, so `SetWindowPos(HWND_TOP)` is ignored and the popup
        // stays behind the foreground app (e.g. Chrome) even though it is
        // visible. Use the established topmost -> not-topmost Z-order pulse
        // with SWP_NOACTIVATE: it raises the popup above the foreground app
        // without stealing focus, then drops it back into the ordinary band
        // (unless the user pinned it) so it does not stay always-on-top.
        unsafe {
            SetWindowPos(
                self.popup,
                HWND_TOPMOST,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            if !pinned {
                SetWindowPos(
                    self.popup,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
        // SetWindowPos sends WM_SIZE synchronously; call this as a guard for
        // the case where Windows kept the size but changed the frame metrics.
        self.sync_client_size();
        let state = self.state();
        state.popup_visible = true;
        // GoldenDict-ng resets mouseEnteredOnce and starts polling only when
        // the popup is freshly shown; a stale WM_MOUSELEAVE from the previous
        // showing must not hide the new one.
        state.auto_hide.reset();
        state.hovered_action = None;
        state.emit(ShellEvent::Shown { anchor });
    }

    /// Show the normal main lookup window (tray click / main hotkey).
    /// Unlike the quick popup it takes foreground focus, gets a taskbar button
    /// and never auto-hides when focus moves elsewhere.
    pub(crate) fn show_main(&mut self) {
        let was_main_mode;
        let pinned;
        let mut pending_main_size = None;
        {
            let st = self.state();
            was_main_mode = st.role().is_main();
            pinned = st.pinned;
            if !was_main_mode {
                pending_main_size = Some(st.presentation.switch_to(WindowRole::Main));
                let was_visible = st.popup_visible;
                unsafe {
                    // Adding/removing WS_EX_APPWINDOW/WS_EX_TOOLWINDOW while
                    // visible leaves the Shell taskbar button stale unless the
                    // window is hidden across the style change.
                    if was_visible { ShowWindow(st.popup, SW_HIDE); }
                    apply_role_ex_style(st.popup, WindowRole::Main, pinned);
                }
                st.hovered_action = None;
            }
        }
        let (width, dpi) = {
            let st = self.state();
            (st.client_size().0, st.dpi)
        };
        crate::search_box::layout(width, dpi, WindowRole::Main, 0);
        if let Some(main) = pending_main_size {
            self.apply_client_size(main.0, main.1);
        }
        if !was_main_mode {
            // First show centers on the work area of the monitor where the
            // trigger occurred (cursor monitor), not always the primary one.
            let mut wr: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetWindowRect(self.popup, &mut wr) };
            let win_w = wr.right - wr.left;
            let win_h = wr.bottom - wr.top;
            let mut cursor = POINT { x: 0, y: 0 };
            unsafe { GetCursorPos(&mut cursor) };
            if let Some(work) = monitor_work_area_for_point(cursor) {
                let x = work.left + ((work.right - work.left - win_w) / 2).max(0);
                let y = work.top + ((work.bottom - work.top - win_h) / 2).max(0);
                unsafe {
                    SetWindowPos(
                        self.popup,
                        HWND_TOP,
                        x,
                        y,
                        0,
                        0,
                        SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                }
            } else {
                unsafe {
                    SetWindowPos(self.popup, HWND_TOP, 0, 0, 0, 0, SWP_NOSIZE | SWP_SHOWWINDOW);
                }
            }
        } else if unsafe { IsIconic(self.popup) } != 0 {
            unsafe { ShowWindow(self.popup, SW_RESTORE) };
        } else {
            unsafe {
                SetWindowPos(self.popup, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
            }
        }
        unsafe { activate_foreground(self.popup, pinned) };
        if pinned { set_topmost(self.popup, true); }
        self.sync_client_size();
        let st = self.state();
        st.popup_visible = true;
        st.interactive = true;
        st.auto_hide.reset();
        st.hovered_action = None;
        st.emit(ShellEvent::MainShown);
        crate::search_box::focus();
    }

    fn current_client_size(&self) -> (i32, i32) {
        let mut cr: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetClientRect(self.popup, &mut cr) } == 0 { return (920, 600); }
        (cr.right - cr.left, cr.bottom - cr.top)
    }

    /// Main hotkey toggle: hide when the main window is already foreground,
    /// restore when minimized, otherwise show/raise it (PowerToys Run style).
    pub(crate) fn toggle_main(&mut self) {
        let (visible, role, popup) = {
            let st = self.state();
            (st.popup_visible, st.role(), st.popup)
        };
        if visible && role.is_main() {
            if unsafe { IsIconic(popup) } != 0 {
                self.show_main();
                return;
            }
            if unsafe { GetForegroundWindow() } == popup {
                self.hide_popup();
                return;
            }
        }
        self.show_main();
    }

    /// Apply a client size without moving the window.
    pub(crate) fn apply_client_size(&mut self, width: i32, height: i32) {
        if width <= 0 || height <= 0 { return; }
        unsafe {
            let mut wr: RECT = unsafe { std::mem::zeroed() };
            let mut cr: RECT = unsafe { std::mem::zeroed() };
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

    /// Set the main-window client size from persisted settings.
    pub(crate) fn set_main_size(&mut self, width: i32, height: i32) {
        if width <= 0 || height <= 0 { return; }
        self.state().presentation.store_role_size(WindowRole::Main, (width, height));
        if self.state().role().is_main() {
            self.apply_client_size(width, height);
        }
    }

    /// Toggle the pin button: pinned popups stay above ordinary windows and
    /// never auto-hide when the cursor leaves.
    pub(crate) fn set_pinned(&mut self, pinned: bool) {
        let st = self.state();
        st.pinned = pinned;
        if pinned { st.auto_hide.cancel_countdown(); }
        set_topmost(st.popup, pinned);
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
        let was_main = state.role().is_main();
        let was_pinned = state.pinned;
        state.pinned = false;
        unsafe {
            if was_pinned { set_topmost(state.popup, false); }
            ShowWindow(state.popup, SW_HIDE);
            if !was_main && state.interactive {
                restore_no_activate(state.popup);
                let previous = state.previous_foreground;
                if !previous.is_null() && IsWindow(previous) != 0 {
                    SetForegroundWindow(previous);
                }
            }
        }
        state.interactive = false;
        state.popup_visible = false;
        crate::suggest::hide();
        crate::search_box::reset_focus();
        state.auto_hide.reset();
        state.hovered_action = None;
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
            SetWindowPos(
                state.popup, ptr::null_mut(), 0, 0, 0, 0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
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
                let st = &mut *self.state;
                if !st.edit_brush.is_null() {
                    unsafe { DeleteObject(st.edit_brush as windows_sys::Win32::Graphics::Gdi::HGDIOBJ) };
                }
                drop(Box::from_raw(self.state));
            }
        }
    }
}

fn register_class(instance: HINSTANCE, name: &str, proc: WNDPROC) -> Result<()> {
    let class_name = wide(name);
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        // CS_DROPSHADOW gives the frameless window a system drop shadow on
        // Windows 10 (CS_DROPSHADOW is ignored for child windows, harmless on
        // the hidden host class).
        style: CS_DROPSHADOW,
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

/// Outer window corner radius (DIP), matching design C's rounded frame.
const WINDOW_RADIUS_DIP: i32 = 10;
/// Thickness of the GDI-painted outer border in physical pixels. Exposed to
/// the app so the embedded Ultralight child window is inset by exactly this
/// strip; otherwise WS_CLIPCHILDREN clips the parent's border away under the
/// child and only the top-bar portion of the frame remains visible.
const WINDOW_BORDER_PX: i32 = 1;

pub fn window_border_px() -> i32 {
    WINDOW_BORDER_PX
}

fn window_radius_px(dpi: u32) -> i32 {
    crate::dpi::scale_size((WINDOW_RADIUS_DIP, WINDOW_RADIUS_DIP), dpi).1.max(1)
}

/// Clip the frameless window to a rounded rectangle with `SetWindowRgn`.
/// Windows 10 ignores DWMWA_WINDOW_CORNER_PREFERENCE, so DWM alone leaves square
/// corners. Maximized windows use the full work area (no rounding).
fn apply_window_region(hwnd: HWND, dpi: u32) {
    unsafe {
        if IsZoomed(hwnd) != 0 {
            SetWindowRgn(hwnd, ptr::null_mut(), 1);
            return;
        }
        let mut cr: RECT = std::mem::zeroed();
        if GetClientRect(hwnd, &mut cr) == 0 { return; }
        let w = cr.right - cr.left;
        let h = cr.bottom - cr.top;
        if w <= 0 || h <= 0 { return; }
        let r = window_radius_px(dpi);
        let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, r * 2, r * 2);
        if rgn.is_null() { return; }
        // On success the system owns the region and deletes it with the window.
        if SetWindowRgn(hwnd, rgn, 1) == 0 {
            DeleteObject(rgn as *mut c_void);
        }
    }
}

unsafe fn paint_window_border(hdc: HDC, w: i32, h: i32, dpi: u32, theme: Theme) {
    if w <= 1 || h <= 1 { return; }
    // COLORREF is 0x00BBGGRR.
    let color = if theme.is_dark() { 0x004C_3A2E } else { 0x00F0_E4D9 };
    unsafe {
        let pen = CreatePen(0, WINDOW_BORDER_PX, color);
        if pen.is_null() { return; }
        let old_pen = SelectObject(hdc, pen);
        let old_brush = SelectObject(hdc, GetStockObject(HOLLOW_BRUSH));
        let r = window_radius_px(dpi);
        RoundRect(hdc, 0, 0, w, h, r * 2, r * 2);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
    }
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
        // Do NOT call DwmExtendFrameIntoClientArea here: extending a 1px DWM
        // frame over the client area hides the 1px outer border that
        // paint_window_border draws (it becomes transparent glass). winit's
        // commented-out 1px margin experiment has the same problem. Shadow is
        // provided by CS_DROPSHADOW on the registered window class instead.
    }
    apply_window_region(hwnd, crate::dpi::for_window(hwnd));
}

/// Switch the shared window's extended styles for the target role. The
/// window must already be hidden when the role changes so the Shell taskbar
/// button is recreated correctly by the next `ShowWindow`.
unsafe fn apply_role_ex_style(hwnd: HWND, role: WindowRole, pinned: bool) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let ex = match role {
            WindowRole::Quick => {
                let clear = WS_EX_APPWINDOW | if pinned { 0 } else { WS_EX_TOPMOST };
                (ex & !clear) | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
            }
            WindowRole::Main => {
                (ex & !(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE))
                    | WS_EX_APPWINDOW
            }
        };
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex as isize);
        SetWindowPos(
            hwnd,
            ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

fn restore_no_activate(hwnd: HWND) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex | WS_EX_NOACTIVATE) as isize);
    }
}

/// Put the popup in the topmost band while the pin button is active.
fn set_topmost(hwnd: HWND, topmost: bool) {
    unsafe {
        let after = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
        SetWindowPos(
            hwnd,
            after,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// Return the work area of the monitor nearest to `point`. Using
/// MonitorFromPoint/GetMonitorInfo avoids SM_CXSCREEN/SPI_GETWORKAREA, which
/// always describe the primary monitor.
fn monitor_work_area_for_point(point: POINT) -> Option<RECT> {
    unsafe {
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        if monitor.is_null() { return None; }
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut info) != 0 {
            Some(info.rcWork)
        } else {
            None
        }
    }
}

/// Place the popup at the anchor (cursor) and clamp it into the work area of
/// the monitor containing the anchor. `CalculatePopupWindowPosition`'s fourth
/// parameter is an exclude rectangle, not a work area; passing the work area
/// there excluded the whole screen. TPM_WORKAREA already uses the monitor of
/// the anchor point, so clamping explicitly against GetMonitorInfo(rcWork)
/// handles multi-monitor and any-edge taskbars without the misuse.
fn popup_position(anchor: Point, size: (i32, i32)) -> RECT {
    let mut out = RECT {
        left: anchor.x,
        top: anchor.y,
        right: anchor.x + size.0,
        bottom: anchor.y + size.1,
    };
    let point = POINT { x: anchor.x, y: anchor.y };
    if let Some(work) = monitor_work_area_for_point(point) {
        let max_x = (work.right - size.0).max(work.left);
        let max_y = (work.bottom - size.1).max(work.top);
        out.left = anchor.x.clamp(work.left, max_x);
        out.top = anchor.y.clamp(work.top, max_y);
        out.right = out.left + size.0;
        out.bottom = out.top + size.1;
    }
    out
}

const GWL_EXSTYLE: i32 = -20;
const CS_HREDRAW: u32 = 0x0002;
const CS_VREDRAW: u32 = 0x0001;
const WM_SIZE: u32 = 0x0005;
const WM_NCHITTEST: u32 = 0x0084;
const WM_ENTERSIZEMOVE: u32 = 0x0231;
const WM_EXITSIZEMOVE: u32 = 0x0232;
const WM_GETMINMAXINFO: u32 = 0x0024;
const HTCLIENT: isize = 1;
const HTCAPTION: isize = 2;
const WM_NCCALCSIZE: u32 = 0x0083;
const SM_CXFRAME: i32 = 32;
const SM_CYFRAME: i32 = 33;
const SM_CXPADDEDBORDER: i32 = 92;
const HTLEFT: isize = 10;
const HTRIGHT: isize = 11;
const HTTOP: isize = 12;
const HTTOPLEFT: isize = 13;
const HTTOPRIGHT: isize = 14;
const HTBOTTOM: isize = 15;
const HTBOTTOMLEFT: isize = 16;
const HTBOTTOMRIGHT: isize = 17;

#[repr(C)]
struct NcCalcSizeParams {
    rgrc: [RECT; 3],
    lppos: *mut WINDOWPOS,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetSystemMetricsForDpi(nindex: i32, dpi: u32) -> i32;
}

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
    if !st.presentation.set_client_size(size) { return; }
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
    let x = (lparam & 0xFFFF) as i16 as i32;
    let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
    // WM_NCCALCSIZE removes the standard invisible frame so content can span
    // the full window (design topbar = 44 DIP without extra non-client band).
    // Provide the resize handles that DefWindowProc no longer supplies.
    if unsafe { IsZoomed(hwnd) } == 0 {
        let mut wr: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetWindowRect(hwnd, &mut wr) } != 0 {
            let frame = crate::dpi::scale_size((920, 7), st.dpi).1.max(4);
            let left = x <= wr.left + frame;
            let right = x >= wr.right - frame;
            let top = y <= wr.top + frame;
            let bottom = y >= wr.bottom - frame;
            let hit = match (top, bottom, left, right) {
                (true, _, true, _) => HTTOPLEFT,
                (true, _, _, true) => HTTOPRIGHT,
                (_, true, true, _) => HTBOTTOMLEFT,
                (_, true, _, true) => HTBOTTOMRIGHT,
                (true, _, _, _) => HTTOP,
                (_, true, _, _) => HTBOTTOM,
                (_, _, true, _) => HTLEFT,
                (_, _, _, true) => HTRIGHT,
                _ => 0,
            };
            if hit != 0 { return hit; }
        }
    }
    let native = unsafe { DefWindowProcW(hwnd, WM_NCHITTEST, 0, lparam) };
    if native != HTCLIENT { return native; }
    let mut p = POINT { x, y };
    unsafe { ScreenToClient(hwnd, &mut p) };
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0 { return HTCLIENT; }
    let bar = crate::topbar::bar_height(st.dpi);
    if p.y >= 0 && p.y < bar && p.x >= 0 && p.x < rect.right
        && crate::topbar::action_at(p.x, p.y, rect.right, st.dpi, st.role()).is_none()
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
    let p = screen::cursor_point();
    ((p.y as i16 as u16 as usize) << 16) | (p.x as i16 as u16 as usize)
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
        WM_APP_SET_FAVORITE => {
            if !state.is_null() {
                let st = unsafe { &mut *state };
                st.favorite = wparam != 0;
                invalidate_topbar_of(st);
            }
            0
        }
        WM_APP_SET_THEME => {
            if !state.is_null() {
                let st = unsafe { &mut *state };
                st.theme = if wparam != 0 { Theme::Dark } else { Theme::Light };
                invalidate_topbar_of(st);
            }
            0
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
    if msg == WM_NCCALCSIZE {
        if wparam == 0 {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        // Frameless client: default proposed rect is the full window rect.
        // When maximized, inset by the resize frame on all sides so the window
        // stays inside the monitor work area instead of covering the taskbar
        // edge (standard Win32 custom-frame handling).
        let params = unsafe { &mut *(lparam as *mut NcCalcSizeParams) };
        let dpi = crate::dpi::for_window(hwnd);
        if unsafe { IsZoomed(hwnd) } != 0 {
            let fx = unsafe { GetSystemMetricsForDpi(SM_CXFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) };
            let fy = unsafe { GetSystemMetricsForDpi(SM_CYFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) };
            params.rgrc[0].left += fx;
            params.rgrc[0].right -= fx;
            params.rgrc[0].top += fy;
            params.rgrc[0].bottom -= fy;
        }
        return 0;
    }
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
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as i32;
            let code = ((wparam >> 16) & 0xFFFF) as u32;
            const EN_CHANGE: u32 = 0x0300;
            if id == crate::search_box::ID_SEARCH_EDIT
                && code == EN_CHANGE
                && crate::search_box::is_edit(lparam as HWND)
                && !crate::search_box::is_programmatic()
            {
                st.emit(ShellEvent::SearchChanged { text: crate::search_box::text() });
                return 0;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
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
            // Any click on the host client area is outside the search Edit
            // (clicks inside the Edit arrive as WM_PARENTNOTIFY instead), so
            // dismiss the suggestion flyout like egui's CloseOnClickOutside.
            crate::suggest::hide();
            // Forward mouse-down immediately so Ultralight starts text
            // selection before the following moves/up arrive (previously the
            // deferred ACTION_CLICK reordered it after WM_LBUTTONUP).
            st.emit(ShellEvent::Mouse { msg, wparam, lparam });
            // Let the message loop handle focus changes and top-bar hit tests;
            // the loop owns the `Windows` object needed for those transitions.
            post_action(st.host, ACTION_CLICK, lparam);
            0
        }
        WM_NCLBUTTONDOWN => {
            // Caption/border drags do not move keyboard focus away from the
            // Edit, so explicitly dismiss the suggestion flyout as well.
            crate::suggest::hide();
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ACTIVATE if (wparam & 0xFFFF) == WA_INACTIVE as usize => {
            crate::suggest::hide();
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_PARENTNOTIFY if (wparam & 0xFFFF) == WM_LBUTTONDOWN_MSG as usize => {
            // Clicking the native search Edit sends WM_PARENTNOTIFY to the
            // popup instead of WM_LBUTTONDOWN. Enter interactive mode so IME
            // input is accepted.
            post_action(st.host, ACTION_CLICK, lparam);
            0
        }
        WM_MOVE => {
            // Suggestion popup is a separate top-level window; Windows does
            // not move it with the owner, so re-anchor on every move step.
            crate::suggest::reposition();
            0
        }
        WM_MOUSEHWHEEL | WM_MOUSEWHEEL => {
            st.emit(ShellEvent::Mouse { msg, wparam, lparam });
            0
        }
        WM_MOUSEMOVE => {
            track_mouse_leave(hwnd, st);
            update_topbar_hover(st, crate::loword_lparam(lparam), crate::hiword_lparam(lparam));
            st.emit(ShellEvent::Mouse { msg, wparam, lparam });
            0
        }
        WM_LBUTTONUP => {
            st.emit(ShellEvent::Mouse { msg, wparam, lparam });
            0
        }
        WM_SETCURSOR => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        WM_RBUTTONDOWN | WM_RBUTTONUP => {
            st.emit(ShellEvent::Mouse { msg, wparam, lparam });
            0
        }
        WM_MOUSELEAVE => {
            // TME_LEAVE is one-shot: re-arm on the next WM_MOUSEMOVE.
            st.auto_hide.set_mouse_tracking(false);
            clear_topbar_hover(st);
            st.emit(ShellEvent::Mouse { msg, wparam: 0, lparam: 0 });
            if st.role().auto_hides() {
                // GoldenDict-ng's leaveEvent never hides directly: combo boxes
                // and window moves generate spurious leave events, so it checks
                // the cursor coordinates and mouse buttons, then starts a
                // 400 ms one-shot timer. The shell's timer poll cancels it when
                // the pointer is back inside (enterEvent).
                arm_hide_timer(hwnd, st);
            }
            0
        }
        WM_DPICHANGED => {
            let dpi = (wparam as u32) & 0xFFFF;
            let suggested = unsafe { *(lparam as *const RECT) };
            st.dpi = dpi;
            clear_topbar_hover(st);
            apply_window_region(hwnd, dpi);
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
            crate::search_box::layout(cr.right - cr.left, dpi, st.role(), 0);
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
            let client_w = cr.right - cr.left;
            apply_window_region(hwnd, st.dpi);
            crate::search_box::layout(client_w, st.dpi, st.role(), 0);
            clear_topbar_hover(st);
            sync_from_wndproc(st);
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            0
        }
        WM_CTLCOLOREDIT | 0x0138 => {
            // Match the native Edit background to the card colour in both
            // themes; 0x0138 is WM_CTLCOLORSTATIC for classic Edit internals.
            let hdc = wparam as HDC;
            ensure_edit_brush(st);
            let tokens = st.theme.tokens();
            unsafe {
                SetBkColor(hdc, tokens.card);
                SetTextColor(hdc, tokens.text);
            }
            st.edit_brush as LRESULT
        }
        WM_ENTERSIZEMOVE => {
            st.in_size_move = true;
            st.auto_hide.cancel_countdown();
            0
        }
        WM_EXITSIZEMOVE => {
            st.in_size_move = false;
            st.auto_hide.cancel_countdown();
            // The pointer is commonly still on the sizing border just outside
            // the client rect after release. Treat the resize like a fresh
            // show so the 60 px proximity rule applies instead of immediately
            // starting the 400 ms hide countdown.
            if st.role().auto_hides() {
                st.auto_hide.reset_proximity();
            }
            st.emit(ShellEvent::SizeCommitted);
            0
        }
        WM_GETMINMAXINFO => {
            let info = unsafe { &mut *(lparam as *mut MinMaxInfo) };
            // Main mode keeps room for title + six actions + three window
            // controls so resizing cannot clip the action cluster.
            let min_w = st.role().min_track_width_dip();
            let (w, h) = crate::dpi::scale_size((min_w, 260), st.dpi);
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
            let bar = crate::topbar::bar_height(dpi);
            // Paint the page first (a full repaint clears only the viewport),
            // then the native top bar only when the update region covers it.
            // Scrolling invalidates just the viewport, so the top bar is not
            // erased/redrawn at 60 fps.
            let viewport = ps.rcPaint.bottom > bar;
            let paint = (
                ps.rcPaint.left,
                ps.rcPaint.top,
                ps.rcPaint.right,
                ps.rcPaint.bottom,
            );
            st.emit(ShellEvent::Repaint { hdc, viewport, paint });
            if ps.rcPaint.top < bar {
                crate::topbar::paint(
                    hdc,
                    rect.right - rect.left,
                    dpi,
                    st.theme,
                    st.pinned,
                    st.favorite,
                    st.role(),
                    unsafe { IsZoomed(hwnd) != 0 },
                    st.hovered_action,
                );
            }
            // Frameless client: draw the 1 DIP outer border last so it sits over
            // both the native surfaces and the embedded dictionary viewport.
            let maximized = unsafe { IsZoomed(hwnd) != 0 };
            if !maximized {
                paint_window_border(hdc, rect.right - rect.left, rect.bottom - rect.top, dpi, st.theme);
            }
            unsafe { EndPaint(hwnd, &ps) };
            0
        }
        WM_SETTINGCHANGE => {
            // The top bar is no longer repainted with the viewport, so a
            // theme change must invalidate its strip explicitly.
            let mut cr: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetClientRect(hwnd, &mut cr) };
            let bar = crate::topbar::bar_height(st.dpi);
            let rect = RECT { left: 0, top: 0, right: cr.right, bottom: bar };
            unsafe { InvalidateRect(hwnd, &rect, 0) };
            st.emit(ShellEvent::ThemeChanged);
            0
        }
        WM_KILLFOCUS => {
            // Focus loss alone is not a window-hide reason in GoldenDict-ng
            // (the popup is no-activate by default); only the suggestion
            // flyout belongs to the search Edit and must dismiss with it.
            let next = lparam as HWND;
            if next != crate::search_box::edit_hwnd()
                && !crate::suggest::owns_window(next)
            {
                crate::suggest::hide();
            }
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

/// GoldenDict-ng's `leaveEvent`: start the one-shot hide timer only when
/// unpinned, no mouse buttons are held, and the cursor really is outside.
fn arm_hide_timer(hwnd: HWND, st: &mut ShellState) {
    let conditions = st.auto_hide_conditions();
    if !conditions.allows_auto_hide() {
        return;
    }
    let probe = AutoHideProbe::for_window(hwnd);
    st.auto_hide.arm_on_leave(Instant::now(), conditions, probe);
}

/// Ask Windows for a one-shot `WM_MOUSELEAVE`. Called only from
/// `WM_MOUSEMOVE`, so a popup that appears away from the pointer stays visible
/// until the pointer has actually entered it once.
fn track_mouse_leave(hwnd: HWND, st: &mut ShellState) {
    st.auto_hide.mark_pointer_entered();
    if st.auto_hide.mouse_tracking() {
        return;
    }
    let mut tme: TRACKMOUSEEVENT = unsafe { std::mem::zeroed() };
    tme.cbSize = std::mem::size_of::<TRACKMOUSEEVENT>() as u32;
    tme.dwFlags = TME_LEAVE;
    tme.hwndTrack = hwnd;
    if unsafe { TrackMouseEvent(&mut tme) } != 0 {
        st.auto_hide.set_mouse_tracking(true);
    }
}

fn post_action(host: HWND, action: usize, data: isize) {
    unsafe { PostMessageW(host, WM_APP_SHELL_ACTION, action, data) };
}

/// Top-bar button identifiers, used by `TopbarAction`.
pub(crate) fn action_from_point(
    x: i32, y: i32, width: i32, dpi: u32, role: WindowRole,
) -> Option<TopbarAction> {
    use crate::topbar::BarAction;
    let action = crate::topbar::action_at(x, y, width, dpi, role)?;
    Some(match action {
        BarAction::HistoryBack => TopbarAction::HistoryBack,
        BarAction::HistoryForward => TopbarAction::HistoryForward,
        BarAction::Pronounce => TopbarAction::Pronounce,
        BarAction::Favorite => TopbarAction::Favorite,
        BarAction::Pin => TopbarAction::Pin,
        BarAction::OpenMain => TopbarAction::OpenMain,
        BarAction::Settings => TopbarAction::Settings,
        BarAction::Minimize => TopbarAction::MinimizeToTray,
        BarAction::MaximizeRestore => TopbarAction::MaximizeRestore,
        BarAction::Close => TopbarAction::Close,
    })
}
