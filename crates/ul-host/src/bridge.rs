//! Event bridge: Win32 mouse/key messages -> Ultralight events, and URL
//! interception for `entry://`, `sound://` and `http(s)://` links (matching
//! easydict's EntryActivity.kt:203-221).

use std::sync::{Arc, Mutex, OnceLock};

use crossbeam_channel::{Receiver, Sender, unbounded};
use ultralight2_sys::{
    Sdk, ULBeginLoadingCallback, ULChangeURLCallback, ULJSAPI, ULJSContext, ULJSFunctionCallback,
    ULJSValue, ULString, ULView,
    UL_KEY_EVENT_CHAR, UL_KEY_EVENT_KEY_UP, UL_KEY_EVENT_RAW_KEY_DOWN, UL_MOUSE_BUTTON_LEFT,
    UL_MOUSE_BUTTON_MIDDLE, UL_MOUSE_BUTTON_NONE, UL_MOUSE_BUTTON_RIGHT, UL_MOUSE_EVENT_DOWN,
    UL_MOUSE_EVENT_MOVED, UL_MOUSE_EVENT_UP, UL_SCROLL_BY_PIXEL,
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
/// Native JS API callback channel for dictionary audio paths.
static SOUND_TX: OnceLock<Mutex<Sender<String>>> = OnceLock::new();
/// Native JS API callback channel for right-click lookup of selected text.
static SELECTION_TX: OnceLock<Mutex<Sender<String>>> = OnceLock::new();
/// UI-loop wake callback installed by the app (`win_shell::wake`). Ultralight
/// has no repaint/event callback for JS API and URL notifications, so the
/// event-driven message loop must be woken explicitly after each enqueue.
static WAKE_HOOK: OnceLock<fn()> = OnceLock::new();

pub fn set_wake_hook(hook: fn()) {
    let _ = WAKE_HOOK.set(hook);
}

fn notify_wake() {
    if let Some(hook) = WAKE_HOOK.get() {
        hook();
    }
}

pub fn subscribe_urls() -> Receiver<String> {
    let (tx, rx) = unbounded();
    if let Some(slot) = URL_TX.get() {
        if let Ok(mut guard) = slot.lock() { *guard = tx.clone(); }
    } else {
        let _ = URL_TX.set(Mutex::new(tx));
    }
    rx
}

pub fn subscribe_sounds() -> Receiver<String> {
    let (tx, rx) = unbounded();
    if let Some(slot) = SOUND_TX.get() {
        if let Ok(mut guard) = slot.lock() { *guard = tx.clone(); }
    } else {
        let _ = SOUND_TX.set(Mutex::new(tx));
    }
    rx
}

pub fn subscribe_selections() -> Receiver<String> {
    let (tx, rx) = unbounded();
    if let Some(slot) = SELECTION_TX.get() {
        if let Ok(mut guard) = slot.lock() { *guard = tx.clone(); }
    } else {
        let _ = SELECTION_TX.set(Mutex::new(tx));
    }
    rx
}

/// Register the navigation hook and native JS API on the freshly created View.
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
        // Custom schemes (entry://, app://translate) may fail to load in
        // WebCore before OnChangeURL is dispatched. BeginLoading is the
        // second, documented path that still reports the requested URL.
        (host.sdk().ul_view_set_begin_loading_callback)(
            host.view(),
            begin_loading as ULBeginLoadingCallback,
            std::ptr::null_mut(),
            None,
        );
        // Expose `window.easydict.playSound(path)` to the page before the
        // first load. Dictionary entries call it from a capture-phase click
        // handler, so audio works whether the click lands on <a> or its <img>.
        let root = b"easydict\0";
        let name = b"playSound\0";
        let name_sel = b"showContextMenu\0";
        let api = (host.sdk().ul_create_jsapi)(root.as_ptr() as *const std::os::raw::c_char);
        if !api.is_null() {
            let bound_sound = (host.sdk().ul_jsapi_bind_function)(
                api,
                name.as_ptr() as *const std::os::raw::c_char,
                play_sound as ULJSFunctionCallback,
                std::ptr::null_mut(),
                None,
            );
            let bound_sel = (host.sdk().ul_jsapi_bind_function)(
                api,
                name_sel.as_ptr() as *const std::os::raw::c_char,
                lookup_selection as ULJSFunctionCallback,
                std::ptr::null_mut(),
                None,
            );
            let attached = bound_sound && bound_sel && (host.sdk().ul_view_attach_jsapi)(
                host.view(), api, 0, std::ptr::null(), 0,
            );
            if !attached {
                tracing::warn!("failed to attach easydict JS API");
            }
        }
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
            notify_wake();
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

/// Native JS API: `easydict.playSound(path)` sends the dictionary audio path
/// to the app without navigating or relying on console output.
unsafe extern "C" fn play_sound(
    _user_data: *mut std::ffi::c_void,
    ctx: ULJSContext,
    _this_value: ULJSValue,
    args: *const ULJSValue,
    argc: usize,
    _exception: *mut ULJSValue,
) -> ULJSValue {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if argc == 0 || args.is_null() { return; }
        let sdk = URL_SDK
            .get()
            .and_then(|s| s.lock().ok())
            .and_then(|g| g.clone());
        let Some(sdk) = sdk else { return; };
        let arg = *args;
        if (sdk.ul_js_value_get_type)(arg) != 5 {
            return;
        }
        let text = (sdk.ul_js_value_to_string)(arg, std::ptr::null_mut());
        if text.is_null() { return; }
        let path = crate::renderer::ul_string_to_string(&sdk, text);
        (sdk.ul_destroy_string)(text);
        if path.is_empty() { return; }
        if let Some(tx) = SOUND_TX.get().and_then(|s| s.lock().ok()) {
            let _ = tx.try_send(path);
        }
        notify_wake();
    }));
    if ctx.is_null() {
        std::ptr::null_mut()
    } else {
        if let Some(sdk) = URL_SDK.get().and_then(|s| s.lock().ok()).and_then(|g| g.clone()) {
            (sdk.ul_create_js_value_null)(ctx)
        } else {
            std::ptr::null_mut()
        }
    }
}

/// Native JS API: `easydict.lookupSelection(text)` sends the text selected in
/// the entry page after a right click to the app for an in-window lookup.
unsafe extern "C" fn lookup_selection(
    _user_data: *mut std::ffi::c_void,
    ctx: ULJSContext,
    _this_value: ULJSValue,
    args: *const ULJSValue,
    argc: usize,
    _exception: *mut ULJSValue,
) -> ULJSValue {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if argc == 0 || args.is_null() { return; }
        let sdk = URL_SDK
            .get()
            .and_then(|s| s.lock().ok())
            .and_then(|g| g.clone());
        let Some(sdk) = sdk else { return; };
        let arg = *args;
        if (sdk.ul_js_value_get_type)(arg) != 5 {
            return;
        }
        let text = (sdk.ul_js_value_to_string)(arg, std::ptr::null_mut());
        if text.is_null() { return; }
        let value = crate::renderer::ul_string_to_string(&sdk, text);
        (sdk.ul_destroy_string)(text);
        // Empty selections still open the native menu (items disabled).
        if let Some(tx) = SELECTION_TX.get().and_then(|s| s.lock().ok()) {
            let _ = tx.try_send(value);
        }
        notify_wake();
    }));
    if ctx.is_null() {
        std::ptr::null_mut()
    } else {
        if let Some(sdk) = URL_SDK.get().and_then(|s| s.lock().ok()).and_then(|g| g.clone()) {
            (sdk.ul_create_js_value_null)(ctx)
        } else {
            std::ptr::null_mut()
        }
    }
}

/// Convert one raw Win32 message into the matching Ultralight event.
pub(crate) fn dispatch(host: &mut UlHost, msg: u32, wparam: usize, lparam: isize) {
    let sdk = Arc::clone(host.sdk());
    let view = host.view();
    let scale = host.config().device_scale;
    let offset = host.config().viewport_top;
    let left = host.config().viewport_left;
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
                // WebCore tracks a drag gesture from the button carried by
                // moved events; passing NONE made it treat a held left-button
                // drag as hover and prevented text selection.
                WM_MOUSEMOVE => {
                    let keys = wparam as u32;
                    if keys & 0x0001 != 0 { UL_MOUSE_BUTTON_LEFT }
                    else if keys & 0x0002 != 0 { UL_MOUSE_BUTTON_RIGHT }
                    else if keys & 0x0010 != 0 { UL_MOUSE_BUTTON_MIDDLE }
                    else { UL_MOUSE_BUTTON_NONE }
                }
                _ => UL_MOUSE_BUTTON_NONE,
            };
            let lx = logical(x, left);
            let ly = logical(y, offset);
            let evt = unsafe {
                (sdk.ul_create_mouse_event)(ty, lx, ly, button)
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
