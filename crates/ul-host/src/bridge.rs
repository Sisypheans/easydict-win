//! Event bridge: Win32 mouse/key messages -> Ultralight events, and URL
//! interception for `entry://`, `sound://` and `http(s)://` links (matching
//! easydict's EntryActivity.kt:203-221).

use std::sync::{Arc, Mutex, OnceLock};

use crossbeam_channel::{Receiver, Sender, unbounded};
use ultralight2_sys::{
    Sdk, ULBeginLoadingCallback, ULChangeURLCallback, ULString, ULView, UL_KEY_EVENT_CHAR, UL_KEY_EVENT_KEY_UP,
    UL_KEY_EVENT_RAW_KEY_DOWN, UL_MOUSE_BUTTON_LEFT, UL_MOUSE_BUTTON_MIDDLE,
    UL_MOUSE_BUTTON_NONE, UL_MOUSE_BUTTON_RIGHT, UL_MOUSE_EVENT_DOWN, UL_MOUSE_EVENT_MOVED,
    UL_MOUSE_EVENT_UP, UL_SCROLL_BY_PIXEL,
};

use crate::UlHost;

const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_CHAR: u32 = 0x0102;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_SYSKEYUP: u32 = 0x0105;
const WM_SYSCHAR: u32 = 0x0106;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_MBUTTONDOWN: u32 = 0x0207;
const WM_MBUTTONUP: u32 = 0x0208;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_MOUSEHWHEEL: u32 = 0x020E;

/// Filled before the host is created; the app owns the receiver.
static URL_TX: OnceLock<Mutex<Sender<String>>> = OnceLock::new();
/// Filled when the SDK is loaded, needed by the callback to read ULString.
static URL_SDK: OnceLock<Mutex<Option<Arc<Sdk>>>> = OnceLock::new();

pub fn subscribe_urls() -> Receiver<String> {
    let (tx, rx) = unbounded();
    if let Some(slot) = URL_TX.get() {
        if let Ok(mut guard) = slot.lock() { *guard = tx.clone(); }
    } else {
        let _ = URL_TX.set(Mutex::new(tx));
    }
    rx
}

/// Register the navigation hook on the freshly created View.
pub(crate) fn install_url_hook(host: &UlHost) {
    let slot = URL_SDK.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() { *guard = Some(Arc::clone(host.sdk())); }
    unsafe {
        (host.sdk().ul_view_set_change_url_callback)(
            host.view(),
            change_url as ULChangeURLCallback,
            std::ptr::null_mut(),
            None,
        );
        // Custom schemes (entry://, sound://, app://translate) may fail to
        // load in WebCore before OnChangeURL is dispatched. BeginLoading is
        // the second, documented path that still reports the requested URL.
        (host.sdk().ul_view_set_begin_loading_callback)(
            host.view(),
            begin_loading as ULBeginLoadingCallback,
            std::ptr::null_mut(),
            None,
        );
    }
}

fn emit_url(url: ULString) {
    // A panic must never unwind out of a WebCore callback.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let text = URL_SDK
            .get()
            .and_then(|s| s.lock().ok())
            .and_then(|g| g.as_ref().map(|sdk| crate::renderer::ul_string_to_string(sdk, url)))
            .unwrap_or_default();
        if !text.is_empty() {
            if let Some(tx) = URL_TX.get().and_then(|s| s.lock().ok()) {
                let _ = tx.try_send(text);
            }
        }
    }));
}

unsafe extern "C" fn change_url(_user_data: *mut std::ffi::c_void, _view: ULView, url: ULString) {
    emit_url(url);
}

unsafe extern "C" fn begin_loading(
    _user_data: *mut std::ffi::c_void,
    _view: ULView,
    _frame_id: u64,
    is_main_frame: bool,
    url: ULString,
) {
    if is_main_frame { emit_url(url); }
}

/// Convert one raw Win32 message into the matching Ultralight event.
pub(crate) fn dispatch(host: &mut UlHost, msg: u32, wparam: usize, lparam: isize) {
    let sdk = Arc::clone(host.sdk());
    let view = host.view();
    let scale = host.config().device_scale;
    let offset = host.config().viewport_top;
    let x = loword(lparam);
    let y = hiword(lparam);
    let logical = |v: i32, base: i32| -> i32 {
        ((v - base) as f64 / scale).round() as i32
    };

    match msg {
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP
        | WM_MBUTTONDOWN | WM_MBUTTONUP => {
            let ty = match msg {
                WM_MOUSEMOVE => UL_MOUSE_EVENT_MOVED,
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => UL_MOUSE_EVENT_DOWN,
                _ => UL_MOUSE_EVENT_UP,
            };
            let button = match msg {
                WM_LBUTTONDOWN | WM_LBUTTONUP => UL_MOUSE_BUTTON_LEFT,
                WM_RBUTTONDOWN | WM_RBUTTONUP => UL_MOUSE_BUTTON_RIGHT,
                WM_MBUTTONDOWN | WM_MBUTTONUP => UL_MOUSE_BUTTON_MIDDLE,
                _ => UL_MOUSE_BUTTON_NONE,
            };
            let evt = unsafe {
                (sdk.ul_create_mouse_event)(ty, logical(x, 0), logical(y, offset), button)
            };
            if !evt.is_null() {
                unsafe {
                    (sdk.ul_view_fire_mouse_event)(view, evt);
                    (sdk.ul_destroy_mouse_event)(evt);
                }
            }
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            // WM_*WHEEL lParam is screen-relative; -1 makes the library use
            // the last known cursor position instead. Positive Ultralight
            // deltas scroll up/left; Win32 horizontal wheel is opposite.
            // AppCore's WindowWin.cpp uses round(delta * 0.8) with
            // ScrollByPixel; the scroll itself is animated by
            // ulRefreshDisplay + ulRender in the frame loop, not here.
            let notch = hiword(wparam as isize);
            let px = (notch as f64 * 0.8).round() as i32;
            let (dx, dy) = if msg == WM_MOUSEWHEEL { (0, px) } else { (-px, 0) };
            let evt = unsafe {
                (sdk.ul_create_scroll_event)(UL_SCROLL_BY_PIXEL, dx, dy, -1, -1)
            };
            if !evt.is_null() {
                unsafe {
                    (sdk.ul_view_fire_scroll_event)(view, evt);
                    (sdk.ul_destroy_scroll_event)(evt);
                }
            }
        }
        WM_KEYDOWN | WM_KEYUP | WM_CHAR | WM_SYSKEYDOWN | WM_SYSKEYUP | WM_SYSCHAR => {
            let ty = match msg {
                WM_KEYUP | WM_SYSKEYUP => UL_KEY_EVENT_KEY_UP,
                WM_CHAR | WM_SYSCHAR => UL_KEY_EVENT_CHAR,
                _ => UL_KEY_EVENT_RAW_KEY_DOWN,
            };
            let system = matches!(msg, WM_SYSKEYDOWN | WM_SYSKEYUP | WM_SYSCHAR);
            let evt = unsafe {
                (sdk.ul_create_key_event_windows)(ty, wparam, lparam, system)
            };
            if !evt.is_null() {
                unsafe {
                    (sdk.ul_view_fire_key_event)(view, evt);
                    (sdk.ul_destroy_key_event)(evt);
                }
            }
        }
        _ => {}
    }
}

fn loword(v: isize) -> i32 { (v as u16) as i16 as i32 }
fn hiword(v: isize) -> i32 { ((v >> 16) as u16) as i16 as i32 }
