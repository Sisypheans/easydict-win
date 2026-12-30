//! WebView2 embedding backend for the performance experiment branch.
//!
//! Uses `wry` (the Tauri WebView library) as a thin, maintained wrapper over
//! Microsoft's official `webview2-com` bindings. The WebView is hosted in a
//! child HWND inside the existing frameless popup; all native chrome (top bar,
//! sidebar, empty state, border/shadow) stays GDI-drawn by the app.
//!
//! Dictionary pages are served from a private virtual origin
//! `http://edc.localhost/__page.html` through wry's custom-protocol handler.
//! `entry-render` rewrites dictionary resources to `file:///res/...` for
//! Ultralight; this backend rewrites them to the same virtual origin so the
//! page and its MDD images/CSS/JS are same-origin and need no filesystem
//! access from the renderer process.

use std::borrow::Cow;
use std::num::NonZeroIsize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use crossbeam_channel::{Receiver, Sender, unbounded};
use wry::dpi::{LogicalPosition, LogicalSize};
use wry::http::{Request, Response};
use wry::raw_window_handle::{
    HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use wry::{
    MemoryUsageLevel, NewWindowResponse, PageLoadEvent, Rect, WebContext, WebView,
    WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows,
};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;

const VIRTUAL_ORIGIN: &str = "http://edc.localhost/";
const PAGE_DOCUMENT: &str = "http://edc.localhost/__page.html";
const RES_PREFIX_UL: &str = "file:///res/";
const RES_PREFIX_WEB: &str = "http://edc.localhost/res/";

/// Native JS bridge exposed to dictionary pages. Mirrors the Ultralight
/// `ul_host::bridge` API so the existing entry scripts need no changes.
const EASYDICT_BRIDGE_JS: &str = r#"
(function(){
  function post(m){ try { window.ipc.postMessage(JSON.stringify(m)); } catch(e) {} }
  var api = {
    playSound: function(path){ post({type:'sound', path:String(path == null ? '' : path)}); },
    showContextMenu: function(text){ post({type:'selection', text:String(text == null ? '' : text)}); }
  };
  try {
    Object.defineProperty(window, 'easydict', { value: api, configurable: false, writable: false });
  } catch(e) {
    window.easydict = api;
  }
})();
"#;

static URL_TX: OnceLock<Mutex<Sender<String>>> = OnceLock::new();
static SOUND_TX: OnceLock<Mutex<Sender<String>>> = OnceLock::new();
static SELECTION_TX: OnceLock<Mutex<Sender<String>>> = OnceLock::new();
static WAKE_HOOK: OnceLock<fn()> = OnceLock::new();

pub fn set_wake_hook(hook: fn()) {
    let _ = WAKE_HOOK.set(hook);
}

fn notify_wake() {
    if let Some(hook) = WAKE_HOOK.get() {
        hook();
    }
}

fn subscribe(slot: &'static OnceLock<Mutex<Sender<String>>>) -> Receiver<String> {
    let (tx, rx) = unbounded();
    if let Some(existing) = slot.get() {
        if let Ok(mut guard) = existing.lock() {
            *guard = tx.clone();
        }
    } else {
        let _ = slot.set(Mutex::new(tx));
    }
    rx
}

pub fn subscribe_urls() -> Receiver<String> { subscribe(&URL_TX) }
pub fn subscribe_sounds() -> Receiver<String> { subscribe(&SOUND_TX) }
pub fn subscribe_selections() -> Receiver<String> { subscribe(&SELECTION_TX) }

fn emit(slot: &'static OnceLock<Mutex<Sender<String>>>, value: String) {
    if value.is_empty() && std::ptr::eq(slot, &SOUND_TX) { return; }
    if let Some(tx) = slot.get().and_then(|s| s.lock().ok()) {
        let _ = tx.try_send(value);
    }
    notify_wake();
}

/// Backing store for virtual `res/<dict>/...` dictionary resources.
pub trait ResourceBacking: Send + Sync {
    fn read(&self, path: &str) -> Option<Vec<u8>>;
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("WebView2: {0}")]
    Wry(#[from] wry::Error),
    #[error("WebView2 parent window is invalid")]
    InvalidParent,
    #[error("WebView2 data directory: {0}")]
    DataDir(String),
}

pub type Result<T> = std::result::Result<T, Error>;

pub struct WebConfig {
    pub parent_hwnd: isize,
    pub data_dir: PathBuf,
    pub width: u32,
    pub height: u32,
    /// Physical scale used by the old CPU backend (`dpi_scale * page_zoom`).
    /// WebView2 handles DPI itself, so only the page zoom part is applied via
    /// `SetZoomFactor`.
    pub device_scale: f64,
    pub viewport_top: i32,
    pub viewport_left: i32,
}

struct ParentWindow(isize);

impl HasWindowHandle for ParentWindow {
    fn window_handle(&self) -> std::result::Result<WindowHandle<'_>, wry::raw_window_handle::HandleError> {
        let hwnd = NonZeroIsize::new(self.0)
            .ok_or(wry::raw_window_handle::HandleError::Unavailable)?;
        let handle = Win32WindowHandle::new(hwnd);
        // SAFETY: the Win32 HWND stays alive for the whole WebHost lifetime;
        // the borrowed handle is only used during `build_as_child`.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
    }
}

pub struct WebHost {
    // Drop order matters: the WebView (controller) must close before its
    // WebContext and before the parent window goes away.
    webview: WebView,
    _context: WebContext,
    parent: isize,
    width: u32,
    height: u32,
    device_scale: f64,
    viewport_top: i32,
    viewport_left: i32,
    visible: bool,
    page_html: Arc<Mutex<String>>,
    nav_seq: u64,
}

impl WebHost {
    pub fn new(cfg: WebConfig, backing: Arc<dyn ResourceBacking>) -> Result<Self> {
        if cfg.parent_hwnd == 0 {
            return Err(Error::InvalidParent);
        }
        std::fs::create_dir_all(&cfg.data_dir)
            .map_err(|e| Error::DataDir(format!("{}: {e}", cfg.data_dir.display())))?;
        let page_html = Arc::new(Mutex::new(String::new()));
        let mut context = WebContext::new(Some(cfg.data_dir.clone()));

        let protocol_html = Arc::clone(&page_html);
        let protocol_backing = Arc::clone(&backing);
        let builder = WebViewBuilder::new_with_web_context(&mut context)
            .with_custom_protocol("edc".into(), move |_id, request: Request<Vec<u8>>| {
                serve_virtual_request(&protocol_html, &protocol_backing, &request)
            })
            .with_ipc_handler(move |request| {
                let body = request.body();
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
                    match value.get("type").and_then(|v| v.as_str()) {
                        Some("sound") => {
                            if let Some(path) = value.get("path").and_then(|v| v.as_str()) {
                                emit(&SOUND_TX, path.to_string());
                            }
                        }
                        Some("selection") => {
                            // Empty selections still open the native menu.
                            let text = value.get("text")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            emit(&SELECTION_TX, text);
                        }
                        _ => {}
                    }
                }
            })
            .with_navigation_handler(move |url: String| {
                // Keep the virtual document and in-document iframes
                // (about:srcdoc) / blob/data pages working.
                if url.starts_with(VIRTUAL_ORIGIN)
                    || url.starts_with("about:")
                    || url.starts_with("data:")
                    || url.starts_with("blob:")
                {
                    return true;
                }
                // entry://, app://, sound:// and external http(s) links are
                // routed by the app's existing poll_urls handler.
                if !url.is_empty() {
                    emit(&URL_TX, url);
                }
                false
            })
            .with_new_window_req_handler(move |url, _features| {
                if !url.is_empty() {
                    emit(&URL_TX, url);
                }
                NewWindowResponse::Deny
            })
            .with_on_page_load_handler(|event: PageLoadEvent, url: String| {
                match event {
                    PageLoadEvent::Started => tracing::debug!(%url, "WebView2 page load started"),
                    PageLoadEvent::Finished => tracing::info!(%url, "WebView2 page load finished"),
                }
            })
            .with_initialization_script(EASYDICT_BRIDGE_JS)
            .with_visible(false)
            .with_focused(false)
            .with_autoplay(true)
            .with_devtools(false)
            .with_hotkeys_zoom(false)
            .with_general_autofill_enabled(false)
            .with_browser_accelerator_keys(false)
            .with_default_context_menus(false)
            .with_background_color((255, 255, 255, 255));

        let parent = ParentWindow(cfg.parent_hwnd);
        let webview = builder.build_as_child(&parent)?;
        let mut host = Self {
            webview,
            _context: context,
            parent: cfg.parent_hwnd,
            width: cfg.width,
            height: cfg.height,
            device_scale: cfg.device_scale,
            viewport_top: cfg.viewport_top,
            viewport_left: cfg.viewport_left,
            visible: false,
            page_html,
            nav_seq: 0,
        };
        host.apply_bounds();
        Ok(host)
    }

    fn dpi_scale(&self) -> f64 {
        let dpi = unsafe { GetDpiForWindow(self.parent as HWND) }.max(48) as f64;
        dpi / 96.0
    }

    fn apply_bounds(&mut self) {
        let dpi_scale = self.dpi_scale();
        // wry's `set_bounds` expects logical coordinates and multiplies by the
        // child HWND's DPI. The app computes physical pixels, so divide first.
        let rect = Rect {
            position: LogicalPosition::new(
                self.viewport_left as f64 / dpi_scale,
                self.viewport_top as f64 / dpi_scale,
            ).into(),
            size: LogicalSize::new(
                self.width as f64 / dpi_scale,
                self.height as f64 / dpi_scale,
            ).into(),
        };
        if let Err(e) = self.webview.set_bounds(rect) {
            tracing::warn!(%e, "WebView2 set_bounds failed");
        }
        let zoom = (self.device_scale / dpi_scale).clamp(0.25, 5.0);
        if let Err(e) = self.webview.zoom(zoom) {
            tracing::warn!(%e, zoom, "WebView2 zoom failed");
        }
    }

    /// Compatibility with the old `apply_view_metrics` call sites.
    pub fn resize(&mut self, width: u32, height: u32, device_scale: f64) {
        self.width = width.max(1);
        self.height = height.max(1);
        self.device_scale = device_scale;
        self.apply_bounds();
    }

    pub fn set_viewport_top(&mut self, top: i32) {
        if self.viewport_top == top { return; }
        self.viewport_top = top;
        self.apply_bounds();
    }

    pub fn set_viewport_left(&mut self, left: i32) {
        if self.viewport_left == left { return; }
        self.viewport_left = left;
        self.apply_bounds();
    }

    pub fn load_html_with_url(&mut self, html: &str, _url: &str) {
        let rewritten = html.replace(RES_PREFIX_UL, RES_PREFIX_WEB);
        if let Ok(mut guard) = self.page_html.lock() {
            *guard = rewritten;
        }
        self.nav_seq = self.nav_seq.wrapping_add(1);
        let url = format!("{PAGE_DOCUMENT}?seq={}", self.nav_seq);
        if let Err(e) = self.webview.load_url(&url) {
            tracing::warn!(%e, "WebView2 navigate failed");
        }
    }

    pub fn set_visible(&mut self, visible: bool) {
        if self.visible == visible { return; }
        self.visible = visible;
        if let Err(e) = self.webview.set_visible(visible) {
            tracing::warn!(%e, visible, "WebView2 set_visible failed");
        }
        let _ = self.webview.set_memory_usage_level(if visible {
            MemoryUsageLevel::Normal
        } else {
            MemoryUsageLevel::Low
        });
    }

    pub fn focus(&mut self) {
        let _ = self.webview.focus();
    }

    pub fn unfocus(&mut self) {
        let _ = self.webview.focus_parent();
    }

    /// Best-effort memory hint for the 300 s idle path. The actual WebView2
    /// browser process lifecycle is owned by wry/WebView2.
    pub fn purge_memory(&mut self) {
        let _ = self.webview.set_memory_usage_level(MemoryUsageLevel::Low);
    }

    pub fn memory_usage(&self) -> String {
        String::new()
    }

    /// The WebView2 child HWND paints itself; the parent's WM_PAINT must not
    /// blit over it. Kept as a no-op for the existing Repaint call site.
    pub fn paint(&mut self, _hdc: *mut std::ffi::c_void) {}

    // The child HWND owns input, painting and its own frame clock. These
    // methods keep the old Ultralight call sites compiling as no-ops.
    pub fn has_view(&self) -> bool { true }
    pub fn update(&mut self) {}
    pub fn refresh_display(&mut self) {}
    pub fn render(&mut self) {}
    pub fn needs_paint(&self) -> bool { false }
    pub fn has_dirty(&self) -> bool { false }
    pub fn is_loading(&self) -> bool { false }
    pub fn on_win32_message(&mut self, _msg: u32, _wparam: usize, _lparam: isize) {}
}

pub fn webview2_version() -> String {
    wry::webview_version().unwrap_or_else(|e| format!("unavailable ({e})"))
}

fn serve_virtual_request(
    page_html: &Arc<Mutex<String>>,
    backing: &Arc<dyn ResourceBacking>,
    request: &Request<Vec<u8>>,
) -> Response<Cow<'static, [u8]>> {
    let raw_path = request.uri().path().trim_start_matches('/');
    let path = percent_decode(raw_path);
    if path == "__page.html" {
        let body = page_html.lock().map(|s| s.clone()).unwrap_or_default();
        return response(200, "text/html; charset=utf-8", body.into_bytes(), "no-store");
    }
    if let Some(res_path) = path.strip_prefix("res/") {
        if let Some(bytes) = backing.read(res_path) {
            // MDD resources are immutable for a dictionary version; caching
            // avoids re-decoding large images/CSS on every lookup.
            return response(200, mime_for(res_path), bytes, "public, max-age=3600");
        }
        tracing::debug!(res_path, "WebView2 dictionary resource missing");
        return response(404, "text/plain; charset=utf-8", b"not found".to_vec(), "no-store");
    }
    response(404, "text/plain; charset=utf-8", b"not found".to_vec(), "no-store")
}

fn response(status: u16, mime: &str, body: Vec<u8>, cache: &str) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(status)
        .header("Content-Type", mime)
        .header("Cache-Control", cache)
        .header("Access-Control-Allow-Origin", "*")
        .body(Cow::Owned(body))
        .unwrap_or_else(|_| Response::builder().status(500).body(Cow::Borrowed(&b""[..])).unwrap())
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn mime_for(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" | "xhtml" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "oga" | "spx" => "audio/ogg",
        "mp4" => "video/mp4",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml",
        _ => "application/octet-stream",
    }
}
