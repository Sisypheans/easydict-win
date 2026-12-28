//! Renderer/View lifecycle and the 2.0 configuration knobs.
//!
//! One UlHost per process: the C API's platform handlers are process-global
//! and their trampolines are bound to the loaded DLLs, so tearing the Renderer
//! down and rebuilding it would leave dangling function pointers. The host is
//! created lazily (idle warm-up), then kept for the process lifetime.

use std::ffi::c_char;
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;

use ultralight2_sys::{Sdk, ULRenderer, ULString, ULView};

use crate::{Error, Result};

/// Configuration applied once, before `ulCreateRenderer()`.
#[derive(Debug, Clone)]
pub struct UlConfig {
    /// Directory holding Ultralight.dll, UltralightCore.dll, WebCore.dll,
    /// AppCore.dll. Its parent is the SDK root (contains `resources/`).
    pub sdk_dir: PathBuf,
    /// Writable directory for the default Session's cache.
    pub cache_dir: PathBuf,
    /// File AppCore's default logger writes to.
    pub log_path: PathBuf,
    pub memory_cache_size: u32,
    pub min_large_heap_size: u32,
    pub override_ram_size: u32,
    pub num_renderer_threads: u32,
    pub recycle_delay_seconds: f64,
    pub max_heap_size: u32,
    pub idle_gc_enabled: bool,
    /// Physical CPU surface / View size, in pixels (also the CSS layout
    /// viewport divided by `device_scale`).
    pub width: u32,
    pub height: u32,
    pub device_scale: f64,
    /// Physical-pixel offset of the view inside the popup (top bar height).
    pub viewport_top: i32,
    /// Free tier caps the frame rate at 60 FPS.
    pub max_fps: u32,
}

impl Default for UlConfig {
    fn default() -> Self {
        Self {
            sdk_dir: PathBuf::from("sdk/bin"),
            cache_dir: PathBuf::from("data/cache"),
            log_path: PathBuf::from("data/ultralight.log"),
            // Defaults are 64 MiB / 32 MiB / auto / cores-1. Lower them for
            // 8 GB RAM and cap renderer threads explicitly.
            memory_cache_size: 16 * 1024 * 1024,
            min_large_heap_size: 8 * 1024 * 1024,
            override_ram_size: 512 * 1024 * 1024,
            // AppCore defaults to 8 threads for parallel CPU painting; keep
            // 4 here to bound memory on an 8 GB / HDD machine.
            num_renderer_threads: 4,
            recycle_delay_seconds: 4.0,
            max_heap_size: 0,
            idle_gc_enabled: true,
            width: 920,
            height: 554,
            device_scale: 1.0,
            viewport_top: 46,
            max_fps: 60,
        }
    }
}

/// UI-thread-only handle. `Sdk` is shared with the global FileSystem state.
pub struct UlHost {
    config: UlConfig,
    sdk: Arc<Sdk>,
    renderer: ULRenderer,
    view: ULView,
}

impl UlHost {
    pub fn new(config: UlConfig) -> Result<Self> {
        if !config.sdk_dir.is_dir() {
            return Err(Error::State("sdk directory is missing"));
        }
        let sdk = Arc::new(Sdk::load(&config.sdk_dir)?);
        let sdk_root = config.sdk_dir.parent().unwrap_or(&config.sdk_dir).to_path_buf();
        crate::platform::install(Arc::clone(&sdk), sdk_root, config.log_path.clone())?;
        crate::dib_surface::install(&sdk);
        tracing::info!(version = %sdk.version(), "Ultralight loaded");

        let _ = std::fs::create_dir_all(&config.cache_dir);
        let cfg = unsafe { (sdk.ul_create_config)() };
        if cfg.is_null() { return Err(Error::State("ulCreateConfig returned null")); }
        unsafe {
            (sdk.ul_config_set_memory_cache_size)(cfg, config.memory_cache_size);
            (sdk.ul_config_set_min_large_heap_size)(cfg, config.min_large_heap_size);
            (sdk.ul_config_set_override_ram_size)(cfg, config.override_ram_size);
            (sdk.ul_config_set_num_renderer_threads)(cfg, config.num_renderer_threads);
            (sdk.ul_config_set_recycle_delay)(cfg, config.recycle_delay_seconds);
            (sdk.ul_config_set_max_heap_size)(cfg, config.max_heap_size);
            (sdk.ul_config_set_idle_gc_enabled)(cfg, config.idle_gc_enabled);
            (sdk.ul_config_set_max_update_time)(cfg, 0.004);
            // CPU text appearance close to analytic rendering; Photon itself
            // only affects GPU-accelerated Views.
            (sdk.ul_config_set_enable_photon_text)(cfg, true);
            let cache = to_ul_string(&sdk, &config.cache_dir.to_string_lossy());
            (sdk.ul_config_set_cache_path)(cfg, cache);
            (sdk.ul_destroy_string)(cache);
            // Default resource prefix stays "resources/"; our FileSystem maps
            // that to <sdk root>/resources (cacert.pem, icudt67l.dat).
        }
        let renderer = unsafe { (sdk.ul_create_renderer)(cfg) };
        unsafe { (sdk.ul_destroy_config)(cfg) };
        if renderer.is_null() { return Err(Error::State("ulCreateRenderer returned null")); }

        let vc = unsafe { (sdk.ul_create_view_config)() };
        if vc.is_null() { return Err(Error::State("ulCreateViewConfig returned null")); }
        unsafe {
            // CPU Surface path: no GPUDriver, no D3D11, no HLSL.
            (sdk.ul_view_config_set_is_accelerated)(vc, false);
            (sdk.ul_view_config_set_initial_device_scale)(vc, config.device_scale);
            (sdk.ul_view_config_set_initial_focus)(vc, false);
            // Dictionary CSS/JS and images must work; the Free tier simply
            // has no JS JIT and no HTML media playback.
            (sdk.ul_view_config_set_enable_javascript)(vc, true);
            (sdk.ul_view_config_set_enable_images)(vc, true);
            (sdk.ul_view_config_set_max_render_fps)(vc, config.max_fps);
            // AppCore sets display_id = 0. Smooth scrolling and animations
            // only advance for Views whose display receives ulRefreshDisplay.
            (sdk.ul_view_config_set_display_id)(vc, 0);
        }
        let view = unsafe {
            (sdk.ul_create_view)(renderer, config.width, config.height, vc, ptr::null_mut())
        };
        unsafe { (sdk.ul_destroy_view_config)(vc) };
        if view.is_null() { return Err(Error::State("ulCreateView returned null")); }

        let host = Self { config, sdk, renderer, view };
        crate::bridge::install_url_hook(&host);
        Ok(host)
    }

    pub fn sdk(&self) -> &Arc<Sdk> { &self.sdk }
    pub fn config(&self) -> &UlConfig { &self.config }
    pub fn view(&self) -> ULView { self.view }
    pub fn renderer(&self) -> ULRenderer { self.renderer }

    /// Dispatch timers, JS callbacks and network events. Does not paint
    /// (CAPI_Renderer.h `ulUpdate`).
    pub fn update(&mut self) {
        unsafe { (self.sdk.ul_update)(self.renderer) };
    }

    /// Notify the renderer that the display refreshed. Animations and smooth
    /// scrolling only advance on this call (CAPI_Renderer.h
    /// `ulRefreshDisplay`), so the timer tick must keep calling it.
    pub fn refresh_display(&mut self) {
        unsafe { (self.sdk.ul_refresh_display)(self.renderer, 0) };
    }

    /// Rasterize Views that need a new frame into their CPU surfaces.
    pub fn render(&mut self) {
        unsafe { (self.sdk.ul_render)(self.renderer) };
    }

    /// Whether the View should be painted during the next `render()`.
    pub fn needs_paint(&self) -> bool {
        unsafe { (self.sdk.ul_view_get_needs_paint)(self.view) }
    }

    /// Whether the CPU surface has pixels waiting to be presented.
    pub fn has_dirty(&self) -> bool {
        let surface = unsafe { (self.sdk.ul_view_get_surface)(self.view) };
        !surface.is_null()
            && !unsafe { (self.sdk.ul_surface_get_dirty_bounds)(surface) }.is_empty()
    }

    /// Load a fully assembled HTML page. The previous frame stays on the CPU
    /// surface until the new page has painted, so the popup never flashes.
    pub fn load_html(&mut self, html: &str) {
        let s = to_ul_string(&self.sdk, html);
        unsafe {
            (self.sdk.ul_view_load_html)(self.view, s);
            (self.sdk.ul_destroy_string)(s);
            // The library usually flags this on its own, but make the first
            // frame after a lookup explicit so the frame tick cannot miss it.
            (self.sdk.ul_view_set_needs_paint)(self.view, true);
        }
    }

    pub fn load_url(&mut self, url: &str) {
        let s = to_ul_string(&self.sdk, url);
        unsafe {
            (self.sdk.ul_view_load_url)(self.view, s);
            (self.sdk.ul_destroy_string)(s);
        }
    }

    /// Apply DPI/user scale and the matching physical view size in one pass.
    pub fn resize(&mut self, width: u32, height: u32, scale: f64) {
        unsafe { (self.sdk.ul_view_resize_with_scale)(self.view, width, height, scale) };
        self.config.width = width;
        self.config.height = height;
        self.config.device_scale = scale;
    }

    pub fn set_viewport_top(&mut self, top: i32) { self.config.viewport_top = top; }

    pub fn focus(&mut self) { unsafe { (self.sdk.ul_view_focus)(self.view) } }
    pub fn unfocus(&mut self) { unsafe { (self.sdk.ul_view_unfocus)(self.view) } }
    pub fn is_loading(&self) -> bool { unsafe { (self.sdk.ul_view_is_loading)(self.view) } }
    pub fn can_go_back(&self) -> bool { unsafe { (self.sdk.ul_view_can_go_back)(self.view) } }
    pub fn can_go_forward(&self) -> bool { unsafe { (self.sdk.ul_view_can_go_forward)(self.view) } }
    pub fn go_back(&mut self) { unsafe { (self.sdk.ul_view_go_back)(self.view) } }
    pub fn go_forward(&mut self) { unsafe { (self.sdk.ul_view_go_forward)(self.view) } }
    pub fn reload(&mut self) { unsafe { (self.sdk.ul_view_reload)(self.view) } }
    pub fn purge_memory(&self) { unsafe { (self.sdk.ul_purge_memory)(self.renderer) } }
    pub fn memory_usage(&self) -> String {
        unsafe {
            // API-owned string: CAPI.h says not to destroy objects returned
            // from the API unless explicitly noted.
            let s = (self.sdk.ul_get_memory_usage)(self.renderer);
            ul_string_to_string(&self.sdk, s)
        }
    }

    /// Forward one raw Win32 input message to the View.
    pub fn on_win32_message(&mut self, msg: u32, wparam: usize, lparam: isize) {
        crate::bridge::dispatch(self, msg, wparam, lparam);
    }

    /// Paint the current CPU surface's dirty rect into the popup's HDC.
    pub fn paint(&mut self, hdc: windows_sys::Win32::Graphics::Gdi::HDC) {
        crate::paint::paint(self, hdc);
    }

    /// Full-surface repaint after the viewport size changed.
    pub fn paint_full(&mut self, hdc: windows_sys::Win32::Graphics::Gdi::HDC, hwnd: windows_sys::Win32::Foundation::HWND) {
        crate::paint::paint_full(self, hdc, hwnd);
    }
}

impl Drop for UlHost {
    fn drop(&mut self) {
        unsafe {
            (self.sdk.ul_destroy_view)(self.view);
            (self.sdk.ul_destroy_renderer)(self.renderer);
        }
    }
}

pub(crate) fn to_ul_string(sdk: &Sdk, text: &str) -> ULString {
    unsafe { (sdk.ul_create_string_utf8)(text.as_ptr() as *const c_char, text.len()) }
}

pub(crate) fn ul_string_to_string(sdk: &Sdk, s: ULString) -> String {
    if s.is_null() { return String::new(); }
    unsafe {
        let p = (sdk.ul_string_get_data)(s);
        let n = (sdk.ul_string_get_length)(s);
        if p.is_null() || n == 0 { return String::new(); }
        String::from_utf8_lossy(std::slice::from_raw_parts(p as *const u8, n)).into_owned()
    }
}
