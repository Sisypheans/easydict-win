//! Native Win32 shell: single instance, hidden host window, tray icon,
//! always-on-top / no-activate lookup popup, and the double Ctrl+C hotkey.
//!
//! This crate owns no business logic. All UI events are delivered to an
//! `EventSink` implemented by the `app` crate, on the UI thread only.

mod clipboard;
mod dpi;
mod i18n;
mod hotkey;
mod icon;
mod search_box;
mod settings;
mod theme;
mod topbar;
mod tray;
mod window;

use std::ffi::c_void;
use std::ptr;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::{HDC, InvalidateRect};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, CreateWaitableTimerW, INFINITE, SetWaitableTimer,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub use hotkey::set_double_click_window_ms;
pub use i18n::{Lang, Strings, strings, system_lang};
pub use search_box::set_search_text;
pub use settings::{DictRow, DictionaryOp, SettingsResult, SettingsValues, show_settings};
pub use theme::{ColorTokens, Theme};

use window::Windows;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Win32 call failed: {0}")]
    Win32(&'static str),
    #[error("another instance is already running")]
    AlreadyRunning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopbarAction {
    HistoryBack,
    HistoryForward,
    Pronounce,
    Favorite,
    Pin,
    Settings,
    MinimizeToTray,
    Close,
}

#[derive(Debug, Clone)]
pub enum ShellEvent {
    /// A double Ctrl+C was observed and Unicode text was read from the clipboard.
    DoubleCopy { text: String, cursor: Point },
    Shown { anchor: Point },
    Hidden,
    /// The user clicked the popup, so it may now accept keyboard/IME input.
    Interactive,
    ToggleDrawer,
    Topbar(TopbarAction),
    /// The user committed a word typed into the top-bar search box.
    SearchSubmit { text: String },
    Mouse { msg: u32, wparam: usize, lparam: isize },
    /// Physical client size of the popup changed (WM_SIZE / WM_DPICHANGED).
    /// The app uses this to keep the CPU surface exactly the size of the
    /// content viewport, so page units never spill outside the window.
    Resized { width: u32, height: u32 },
    /// WM_EXITSIZEMOVE: a user-driven resize/move finished, safe to persist.
    SizeCommitted,
    DpiChanged { dpi: u32 },
    Repaint {
        hdc: HDC,
        /// False when the invalidated region covers only the top bar, so the
        /// app must not consume the View's dirty pixels while they are clipped.
        viewport: bool,
    },
    /// High-frequency UI tick from a waitable timer (~120 Hz, matching
    /// AppCore's display timer): drives ulUpdate, ulRefreshDisplay and the
    /// repaint decision instead of a low-priority WM_TIMER.
    Tick,
    ThemeChanged,
    TraySettings,
    TrayExit,
}

/// UI-thread-only event receiver.
pub trait EventSink: 'static {
    fn on_event(&mut self, event: ShellEvent);

    /// Optional handling for messages delivered to the hidden host window.
    /// Return true when the message has been consumed.
    fn on_host_message(&mut self, _msg: u32, _wparam: usize, _lparam: isize) -> bool {
        false
    }
}

pub(crate) const WM_APP_DOUBLE_COPY: u32 = 0x8000 + 1;
const ERROR_ALREADY_EXISTS: u32 = 183;

pub struct Shell {
    _guard: SingleInstance,
    windows: Windows,
    tray: tray::TrayIcon,
    taskbar_created: u32,
    _hook: hotkey::KeyboardHook,
}

impl Shell {
    pub fn new(sink: Box<dyn EventSink>) -> Result<Self> {
        let guard = SingleInstance::acquire()?;
        dpi::enable_per_monitor_v2();
        let windows = Windows::new(sink)?;
        // `Windows` obtains the real per-monitor DPI while creating the host
        // window; publish it before the first Ultralight host is created so
        // the view/surface sizes match the popup's physical size on startup.
        let startup_dpi = windows.state().dpi;
        windows.state().emit(ShellEvent::DpiChanged { dpi: startup_dpi });
        let tray = tray::TrayIcon::new(windows.host)?;
        let hook = hotkey::KeyboardHook::install(windows.host)?;
        let taskbar_created = tray::taskbar_created_message();
        Ok(Self { _guard: guard, windows, tray, taskbar_created, _hook: hook })
    }

    pub fn popup(&self) -> *mut c_void {
        self.windows.popup
    }

    pub fn host(&self) -> *mut c_void {
        self.windows.host
    }

    pub fn show_popup(&mut self, anchor: Point) {
        self.windows.show_popup(anchor);
    }

    /// Restore the user's saved popup size (physical pixels). Zero means the
    /// DPI-scaled design default is kept.
    pub fn set_popup_size(&mut self, width: i32, height: i32) {
        self.windows.set_popup_size(width, height);
    }

    pub fn popup_size(&self) -> (i32, i32) {
        self.windows.state().popup_size
    }

    pub fn hide_popup(&mut self) {
        self.windows.hide_popup();
    }

    /// GoldenDict-ng's `mouseGrabPoll` / `reactOnMouseMove` (scanpopup.cc),
    /// driven by the existing 30 ms WM_TIMER: the cursor coordinates are
    /// authoritative, never a leave event alone. Inside the popup cancels
    /// the countdown and marks `mouseEnteredOnce`; outside, a held mouse
    /// button cancels it too. Before the first entry, leaving the 60 px
    /// proximity band hides immediately; after that, the 400 ms one-shot
    /// timer decides. Pinned popups and the dictionary-source list are
    /// excluded, as in `pinButtonClicked` / `uninterceptMouse`.
    fn check_auto_hide(&mut self) {
        let popup = self.windows.popup;
        let st = self.windows.state();
        if !st.popup_visible || st.pinned { return; }
        let Some(rect) = window::client_rect_on_screen(popup) else { return; };
        let cursor = cursor_position();
        if window::cursor_in_rect(cursor, &rect) {
            st.hide_deadline = None;
            st.pointer_entered = true;
            return;
        }
        if window::mouse_button_down() { st.hide_deadline = None; return; }
        if !st.pointer_entered {
            let near = RECT {
                left: rect.left - window::HIDE_PROXIMITY,
                top: rect.top - window::HIDE_PROXIMITY,
                right: rect.right + window::HIDE_PROXIMITY,
                bottom: rect.bottom + window::HIDE_PROXIMITY,
            };
            if !window::cursor_in_rect(cursor, &near) { self.hide_popup(); return; }
            // Within the proximity band the popup stays until the pointer
            // has entered once (upstream starts no countdown in this case).
            return;
        }
        // Upstream's reactOnMouseMove starts hideTimer whenever an entered
        // pointer is outside the frame; leaveEvent is not the only trigger.
        if st.hide_deadline.is_none() {
            st.hide_deadline = Some(std::time::Instant::now() + window::HIDE_GRACE);
        }
        let expired = matches!(st.hide_deadline, Some(deadline) if std::time::Instant::now() >= deadline);
        if expired { self.hide_popup(); }
    }

    /// Runs the Win32 message loop until `TrayExit` or `WM_QUIT`.
    ///
    /// A waitable timer drives update + display refresh at AppCore's 2x
    /// refresh cadence (~120 Hz). `ulRefreshDisplay` must be called each
    /// frame or animations and smooth scrolling never advance; the View's
    /// own frame-rate cap limits actual rasterization to `max_fps`.
    pub fn run(&mut self) -> Result<()> {
        const FRAME_PERIOD_MS: i32 = 8;
        let timer = unsafe { CreateWaitableTimerW(ptr::null(), 0, ptr::null()) };
        if timer.is_null() {
            return Err(Error::Win32("CreateWaitableTimerW failed"));
        }
        let due: i64 = -10_000 * FRAME_PERIOD_MS as i64;
        if unsafe { SetWaitableTimer(timer, &due, FRAME_PERIOD_MS, None, ptr::null(), 0) } == 0 {
            unsafe { CloseHandle(timer) };
            return Err(Error::Win32("SetWaitableTimer failed"));
        }
        let result = self.run_loop(timer);
        unsafe { CloseHandle(timer) };
        result
    }

    fn run_loop(&mut self, timer: HANDLE) -> Result<()> {
        loop {
            let wait = unsafe { MsgWaitForMultipleObjects(1, &timer, 0, INFINITE, QS_ALLINPUT) };
            if wait == WAIT_FAILED {
                return Err(Error::Win32("MsgWaitForMultipleObjects failed"));
            }
            if wait == WAIT_OBJECT_0 {
                self.windows.state().emit(ShellEvent::Tick);
                self.check_auto_hide();
            }
            // Drain every queued message. Non-queued SendMessage callbacks
            // (tray) are re-posted by the host wndproc as WM_APP_TRAY_DISPATCH.
            loop {
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                if unsafe { PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) } == 0 {
                    break;
                }
                if msg.message == WM_QUIT {
                    tracing::info!("message loop ended");
                    return Ok(());
                }

                if msg.message == WM_APP_DOUBLE_COPY {
                    // File copies are left alone: the hook never intercepts keys,
                    // so software sharing this hotkey still sees both presses.
                    if clipboard::is_file_copy() {
                        continue;
                    }
                    let text = clipboard::read_unicode_text();
                    let cursor = cursor_position();
                    if let Some(text) = text {
                        self.windows.show_popup(cursor);
                        self.windows.state().emit(ShellEvent::DoubleCopy { text, cursor });
                    }
                    continue;
                }

                if msg.message == window::WM_APP_SHELL_ACTION {
                    match msg.wParam {
                        window::ACTION_HIDE => self.hide_popup(),
                        window::ACTION_CLICK => {
                            self.windows.enter_interactive();
                            let (width, _) = self.windows.state().popup_size;
                            let x = loword_lparam(msg.lParam);
                            let y = hiword_lparam(msg.lParam);
                            let dpi = self.windows.state().dpi;
                            if let Some(action) = window::action_from_point(x, y, width, dpi) {
                                // X / minimize hide the lookup popup only; the
                                // tray icon stays alive. Exit is via the tray menu.
                                if matches!(action, TopbarAction::MinimizeToTray | TopbarAction::Close) {
                                    self.hide_popup();
                                    continue;
                                }
                                if matches!(action, TopbarAction::Pin) {
                                    let st = self.windows.state();
                                    st.pinned = !st.pinned;
                                    if st.pinned { st.hide_deadline = None; }
                                    let bar = crate::dpi::scale_size((920, 46), dpi).1;
                                    let rect = RECT { left: 0, top: 0, right: width, bottom: bar };
                                    unsafe { InvalidateRect(self.windows.popup, &rect, 0) };
                                }
                                self.windows.state().emit(ShellEvent::Topbar(action));
                            }
                            self.windows.state().emit(window::click_event(msg.lParam));
                        }
                        _ => {}
                    }
                    continue;
                }

                if msg.message == search_box::WM_APP_SEARCH_SUBMIT {
                    let text = search_box::take_submitted();
                    if !text.is_empty() {
                        self.windows.state().emit(ShellEvent::SearchSubmit { text });
                    }
                    continue;
                }

                if msg.message == self.taskbar_created {
                    self.tray.restore();
                    continue;
                }
                if msg.message == tray::WM_APP_TRAY_CALLBACK
                    || msg.message == tray::WM_APP_TRAY_DISPATCH
                {
                    let event = tray::event(msg.lParam);
                    // Docs: wParam holds the anchor only for NIN_SELECT,
                    // NIN_KEYSELECT and mouse messages. For a v4 WM_CONTEXTMENU
                    // callback (HIWORD(lParam) == icon id) it is undefined, so use
                    // the real cursor. The native WM_CONTEXTMENU forwarded by the
                    // host wndproc carries packed coordinates in wParam instead.
                    let at = if event == Some(tray::TrayEvent::ContextMenu)
                        && ((msg.lParam >> 16) & 0xFFFF) != 0
                    {
                        cursor_position()
                    } else {
                        tray::anchor(msg.wParam).unwrap_or_else(cursor_position)
                    };
                    tracing::info!(event = msg.lParam, x = at.x, y = at.y, "tray callback");
                    match event {
                        Some(tray::TrayEvent::Select) => {
                            // Show the popup even without a lookup term; the empty
                            // state is rendered by entry-render. show_popup is
                            // idempotent and emits Shown so the host warms up.
                            tracing::info!(x = at.x, y = at.y, "tray select: showing popup");
                            self.windows.show_popup(at);
                            continue;
                        }
                        Some(tray::TrayEvent::ContextMenu) => {
                            match self.tray.show_menu(at) {
                                Some(id) if id == tray::CMD_SETTINGS => {
                                    self.windows.state().emit(ShellEvent::TraySettings);
                                }
                                Some(id) if id == tray::CMD_EXIT => {
                                    self.windows.state().emit(ShellEvent::TrayExit);
                                    return Ok(());
                                }
                                _ => {}
                            }
                            continue;
                        }
                        None => {}
                    }
                }

                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

fn cursor_position() -> Point {
    let mut p: POINT = unsafe { std::mem::zeroed() };
    unsafe { GetCursorPos(&mut p) };
    Point { x: p.x, y: p.y }
}

struct SingleInstance {
    handle: HANDLE,
}

impl SingleInstance {
    fn acquire() -> Result<Self> {
        let name = window::wide("Local\\EasyDictWin_SingleInstance");
        let handle = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(Error::Win32("CreateMutexW failed"));
        }
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe { CloseHandle(handle) };
            return Err(Error::AlreadyRunning);
        }
        Ok(Self { handle })
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.handle) };
    }
}

/// Log a panic caught at a Win32 callback boundary; unwinding across an
/// `extern "system"` frame aborts the process with no log at all.
pub(crate) fn log_panic(context: &str, payload: Box<dyn std::any::Any + Send>) {
    let message = if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    };
    tracing::error!(context, message, "panic caught at Win32 boundary");
}

/// Re-exported for `app` so it can translate raw mouse messages to
/// Ultralight events without depending on Win32 feature naming here.
pub fn hiword_lparam(lparam: isize) -> i32 {
    ((lparam >> 16) & 0xFFFF) as i32
}

pub fn loword_lparam(lparam: isize) -> i32 {
    (lparam & 0xFFFF) as i32
}
