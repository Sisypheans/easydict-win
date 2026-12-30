//! Native Win32 shell: single instance, hidden host window, tray icon,
//! always-on-top / no-activate lookup popup, and the double Ctrl+C hotkey.
//!
//! This crate owns no business logic. All UI events are delivered to an
//! `EventSink` implemented by the `app` crate, on the UI thread only.

mod anki_preview;
mod autostart;
mod capture;
mod clipboard;
mod ocr_settings;
mod dpi;
mod hotkey;
mod icon;
mod i18n;
mod japanese;
mod search_box;
mod settings;
mod settings_ui;
pub use settings::settings_dark;
mod suggest;
mod theme;
mod topbar;
mod tray;
mod ui_font;
mod window;

use std::ffi::c_void;
use std::ptr;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::{HDC, InvalidateRect};
use windows_sys::Win32::System::Threading::{CreateMutexW, INFINITE};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub use anki_preview::{AnkiPreview, show_anki_preview};
pub use autostart::sync_autostart;
pub use capture::{capture_region, CapturedImage};
pub use clipboard::write_unicode_text as clipboard_write_text;
pub use window::{show_text_context_menu, TextMenuAction};
pub use window::show_main;
/// Return keyboard focus to the main search box (e.g. after inline edit).
pub fn focus_search() {
    crate::search_box::focus();
}
pub use ocr_settings::{
    show_ocr_settings, OcrEvent, OcrJob, OcrRunner, OcrSnapshot,
};
/// Current per-monitor DPI scale (1.0 at 96 DPI) for a window.
pub fn window_dpi_scale(hwnd: *mut c_void) -> f32 {
    crate::dpi::for_window(hwnd as HWND) as f32 / 96.0
}
pub use hotkey::{
    hotkey_from_key, hotkey_is_valid, is_modifier_vk, set_double_click_window_ms, set_hotkeys,
};
pub use i18n::{Lang, Strings, strings, system_lang};
pub use japanese::{
    JapaneseDictRow, JapaneseEvent, JapaneseJob, JapaneseRunner, JapaneseSnapshot, JapaneseStage,
    show_japanese_settings,
};
pub use search_box::{set_search_text, set_search_text_force};
pub use settings::{
    DictRow, DictionaryOp, LocalVoiceOption, OnlineEngineValue, PreviewRequest, SettingsResult,
    SettingsValues, show_settings,
};
pub use suggest::set_suggestions;
pub use theme::{ColorTokens, Theme, system_uses_dark};
pub use window::{
    main_search_rect, post_favorite_indicator, post_theme, scale_dip, sidebar_width_px,
    splitter_width_px, topbar_height_px,
};

use window::Windows;

/// Non-modal feedback helper for background completion messages.
pub fn show_message(parent: *mut c_void, text: &str, title: &str, error: bool) {
    let body = window::wide(text);
    let caption = window::wide(title);
    let icon = if error { MB_ICONERROR } else { MB_ICONINFORMATION };
    unsafe {
        MessageBoxW(parent as HWND, body.as_ptr(), caption.as_ptr(), MB_OK | MB_SETFOREGROUND | icon);
    }
}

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
    OpenMain,
    Settings,
    MinimizeToTray,
    MaximizeRestore,
    Close,
}

#[derive(Debug, Clone)]
pub enum ShellEvent {
    /// A double Ctrl+C was observed and Unicode text was read from the clipboard.
    DoubleCopy { text: String, cursor: Point },
    Shown { anchor: Point },
    /// The normal main lookup window (history/favorites sidebar) was shown.
    MainShown,
    /// User pressed the global OCR hotkey.
    OcrHotkey,
    Hidden,
    /// The user clicked the popup, so it may now accept keyboard/IME input.
    Interactive,
    ToggleDrawer,
    Topbar(TopbarAction),
    /// The user committed a word typed into the top-bar search box.
    SearchSubmit { text: String },
    /// The search box text changed (user input/IME); app debounces a prefix
    /// suggestion request.
    SearchChanged { text: String },
    /// The user picked an item from the suggestion popup.
    SearchPick { text: String },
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
        /// Physical client update rectangle `(left, top, right, bottom)` from
        /// `WM_PAINT`'s `PAINTSTRUCT.rcPaint`; used for update-area-scoped
        /// double buffering of native GDI content.
        paint: (i32, i32, i32, i32),
    },
    /// Event-driven UI pass: drains background worker results, fires due
    /// timers (suggestion debounce, renderer idle purge, auto-hide) and asks
    /// Ultralight for a frame only while it still needs one. Scheduled by
    /// `wake()` / `wake_after()`; there is no periodic UI timer.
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

static FRAME_EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
/// Earliest pending one-shot UI wake-up, in milliseconds since `FRAME_EPOCH`.
/// Multiple callers share the slot using earliest-deadline-wins; owners
/// re-arm their remaining delay on every `Tick`, so an earlier unrelated wake
/// cannot lose a later deadline (mirrors iced/winit `ControlFlow::WaitUntil`).
static WAKE_AT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

fn frame_epoch() -> Instant {
    *FRAME_EPOCH.get_or_init(Instant::now)
}

fn frame_clock_ms() -> u64 {
    frame_epoch().elapsed().as_millis() as u64
}

fn instant_to_clock(t: Instant) -> u64 {
    t.saturating_duration_since(frame_epoch()).as_millis() as u64
}

/// Wake the UI message loop. Safe from background workers; mirrors winit's
/// `EventLoopProxy::send_event`, which posts a message to the loop window.
pub fn wake() {
    if let Some(host) = window::SHELL_HOST.get() {
        unsafe { PostMessageW(*host as HWND, window::WM_APP_WAKE, 0, 0) };
    }
}

/// Schedule a one-shot UI `Tick` after `delay`. Uses earliest-deadline-wins
/// and wakes the loop immediately so `MsgWaitForMultipleObjects` recomputes
/// its wait timeout. Callers re-arm from `Tick` while work is still pending.
pub fn wake_after(delay: Duration) {
    let ms = delay.as_millis().min(u64::MAX as u128) as u64;
    let at = frame_clock_ms().saturating_add(ms);
    let mut cur = WAKE_AT_MS.load(std::sync::atomic::Ordering::Relaxed);
    while at < cur {
        match WAKE_AT_MS.compare_exchange_weak(
            cur,
            at,
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
    // A deadline-only change must NOT queue an immediate Tick: posting
    // WM_APP_WAKE here would drain right after the current Tick and re-arm
    // again, spinning at 100% CPU. WM_APP_RESCHEDULE just bounces the loop to
    // recompute its MsgWaitForMultipleObjects timeout for the new deadline.
    if let Some(host) = window::SHELL_HOST.get() {
        unsafe { PostMessageW(*host as HWND, window::WM_APP_RESCHEDULE, 0, 0) };
    }
}

/// Consume the shared deadline if it has expired. A concurrent `wake_after`
/// that stored a new deadline wins the CAS and is kept.
fn take_expired_wake(now_ms: u64) {
    let at = WAKE_AT_MS.load(std::sync::atomic::Ordering::Relaxed);
    if at != u64::MAX && at <= now_ms {
        let _ = WAKE_AT_MS.compare_exchange(
            at,
            u64::MAX,
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
}

/// Wait timeout until the next event-driven deadline (shared worker wake or
/// the popup's auto-hide deadline), or INFINITE when the UI is fully idle.
fn next_wait_timeout_ms(windows: &Windows) -> u32 {
    let now = frame_clock_ms();
    let mut earliest = WAKE_AT_MS.load(std::sync::atomic::Ordering::Relaxed);
    let st = windows.state();
    if let Some(deadline) = st.hide_deadline {
        earliest = earliest.min(instant_to_clock(deadline));
    }
    if earliest == u64::MAX {
        INFINITE
    } else {
        earliest.saturating_sub(now).min((u32::MAX - 1) as u64) as u32
    }
}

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

    /// Show (or refocus) the normal, non-auto-hiding main lookup window.
    pub fn show_main(&mut self) {
        self.windows.show_main();
    }

    pub fn is_main_mode(&self) -> bool {
        self.windows.state().main_mode
    }

    pub fn set_main_size(&mut self, width: i32, height: i32) {
        self.windows.set_main_size(width, height);
    }

    /// Hotkey toggle for the main lookup window.
    pub fn toggle_main(&mut self) {
        self.windows.toggle_main();
    }

    /// Apply the resolved theme to the shell chrome and repaint the top bar.
    pub fn set_theme(&mut self, theme: Theme) {
        self.windows.state().theme = theme;
        self.invalidate_topbar();
    }

    /// Update the favorite star state in the top bar.
    pub fn set_favorite(&mut self, favorite: bool) {
        if self.windows.state().favorite == favorite { return; }
        self.windows.state().favorite = favorite;
        self.invalidate_topbar();
    }

    pub fn favorite(&self) -> bool {
        self.windows.state().favorite
    }

    fn invalidate_topbar(&self) {
        let st = self.windows.state();
        let mut cr: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetClientRect(self.windows.popup, &mut cr) } == 0 { return; }
        let bar = window::topbar_height_px(st.dpi);
        let rect = RECT { left: 0, top: 0, right: cr.right, bottom: bar };
        unsafe { InvalidateRect(self.windows.popup, &rect, 0) };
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
        if !st.popup_visible || st.pinned || st.main_mode || st.in_size_move { return; }
        let Some(rect) = window::client_rect_on_screen(popup) else { return; };
        let frame = window::frame_rect_on_screen(popup).unwrap_or(rect);
        let cursor = cursor_position();
        if window::cursor_in_rect(cursor, &rect) {
            st.hide_deadline = None;
            st.pointer_entered = true;
            return;
        }
        if window::mouse_button_down() { st.hide_deadline = None; return; }
        // The WS_THICKFRAME resize border is still part of the visible popup;
        // resting on it must neither hide the popup nor start the countdown.
        if window::cursor_in_rect(cursor, &frame) {
            st.hide_deadline = None;
            return;
        }
        if !st.pointer_entered {
            let near = RECT {
                left: frame.left - window::HIDE_PROXIMITY,
                top: frame.top - window::HIDE_PROXIMITY,
                right: frame.right + window::HIDE_PROXIMITY,
                bottom: frame.bottom + window::HIDE_PROXIMITY,
            };
            if !window::cursor_in_rect(cursor, &near) {
                self.hide_popup();
                return;
            }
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
    /// Fully event-driven: the loop blocks in `MsgWaitForMultipleObjects`
    /// with no periodic timer. It wakes only for Win32 messages, worker
    /// `wake()` posts, or the earliest one-shot `wake_after()` / auto-hide
    /// deadline. Interactive frames are re-armed from `Tick` by the app while
    /// Ultralight still reports loading or dirty output. This is the same
    /// model as winit/iced's Windows loop (`PostMessage` proxy wakeups plus
    /// `ControlFlow::WaitUntil` deadlines instead of `ControlFlow::Poll`).
    pub fn run(&mut self) -> Result<()> {
        self.run_loop()
    }

    fn run_loop(&mut self) -> Result<()> {
        loop {
            let timeout = next_wait_timeout_ms(&self.windows);
            let wait = unsafe {
                MsgWaitForMultipleObjects(0, ptr::null(), 0, timeout, QS_ALLINPUT)
            };
            if wait == WAIT_FAILED {
                return Err(Error::Win32("MsgWaitForMultipleObjects failed"));
            }
            let mut tick_pending = wait == WAIT_TIMEOUT;
            if wait == WAIT_TIMEOUT {
                take_expired_wake(frame_clock_ms());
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

                if msg.message == hotkey::NM_QUICK_HOTKEY {
                    // File copies are left alone: the hook never intercepts keys,
                    // so software sharing this hotkey still sees the presses.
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

                if msg.message == hotkey::NM_MAIN_HOTKEY {
                    self.windows.toggle_main();
                    continue;
                }

                if msg.message == hotkey::NM_OCR_HOTKEY {
                    self.windows.state().emit(ShellEvent::OcrHotkey);
                    continue;
                }

                if msg.message == window::WM_APP_SHOW_MAIN {
                    self.windows.show_main();
                    continue;
                }

                if msg.message == window::WM_APP_WAKE {
                    tick_pending = true;
                    continue;
                }

                if msg.message == window::WM_APP_RESCHEDULE {
                    // Only recompute the wait timeout; the deadline timeout
                    // itself will request the Tick when it actually expires.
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
                            let main_mode = self.windows.state().main_mode;
                            if let Some(action) = window::action_from_point(x, y, width, dpi, main_mode) {
                                // Main-window minimize behaves like a normal app
                                // (taskbar). Quick-popup minimize and Close hide
                                // to the tray. Exit is via the tray menu.
                                if action == TopbarAction::OpenMain {
                                    self.windows.show_main();
                                    continue;
                                }
                                if action == TopbarAction::MinimizeToTray {
                                    if main_mode {
                                        unsafe {
                                            ShowWindow(self.windows.popup, SW_MINIMIZE);
                                        }
                                    } else {
                                        self.hide_popup();
                                    }
                                    continue;
                                }
                                if action == TopbarAction::MaximizeRestore {
                                    if main_mode {
                                        let popup = self.windows.popup;
                                        unsafe {
                                            if IsZoomed(popup) != 0 {
                                                ShowWindow(popup, SW_RESTORE);
                                            } else {
                                                ShowWindow(popup, SW_MAXIMIZE);
                                            }
                                        }
                                    }
                                    continue;
                                }
                                if action == TopbarAction::Close {
                                    self.hide_popup();
                                    continue;
                                }
                                if matches!(action, TopbarAction::Pin) {
                                    let pinned = !self.windows.state().pinned;
                                    self.windows.set_pinned(pinned);
                                    let bar = self.windows.state().dpi;
                                    let bar = window::topbar_height_px(bar);
                                    let rect = RECT { left: 0, top: 0, right: width, bottom: bar };
                                    unsafe { InvalidateRect(self.windows.popup, &rect, 0) };
                                }
                                self.windows.state().emit(ShellEvent::Topbar(action));
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                if msg.message == search_box::WM_APP_SEARCH_SUBMIT {
                    let text = search_box::take_submitted();
                    suggest::hide();
                    if !text.is_empty() {
                        self.windows.state().emit(ShellEvent::SearchSubmit { text });
                    }
                    continue;
                }

                if msg.message == suggest::WM_APP_SUGGEST_PICK {
                    // A suggestion click hides the list and replaces the Edit
                    // text before the normal lookup path runs.
                    suggest::hide();
                    if let Some(text) = suggest::take_picked() {
                        // The app decides whether this is a real word (which
                        // replaces the search box) or a synthetic row such as
                        // "在线翻译 xxx" / "导入词典" that must keep the query.
                        self.windows.state().emit(ShellEvent::SearchPick { text });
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
                            // Tray click opens the main lookup page, never the
                            // transient quick popup.
                            tracing::info!(x = at.x, y = at.y, "tray select: showing main window");
                            self.windows.show_main();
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
                // Any input/state message may have changed what the web view
                // should display (hover, text selection, wheel scrolling,
                // key input, IME). Schedule one UI pass; pure paint/hit-test
                // messages are excluded so painting does not feed itself.
                if !matches!(
                    msg.message,
                    0x000F // WM_PAINT
                        | 0x0014 // WM_ERASEBKGND
                        | 0x0084 // WM_NCHITTEST
                        | 0x0020 // WM_SETCURSOR
                        | 0x0086 // WM_NCACTIVATE
                        | 0x0138 // WM_CTLCOLORSTATIC (native edit internals)
                ) {
                    tick_pending = true;
                }
            }
            if tick_pending {
                self.windows.state().emit(ShellEvent::Tick);
                self.check_auto_hide();
                // Never leave an expired auto-hide deadline armed when
                // check_auto_hide skipped (pinned/main/hidden): a past
                // deadline would make the next wait timeout 0 forever.
                let st = self.windows.state();
                if matches!(st.hide_deadline, Some(d) if Instant::now() >= d) {
                    st.hide_deadline = None;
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
