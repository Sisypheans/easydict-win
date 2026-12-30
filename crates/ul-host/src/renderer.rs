//! Renderer/View lifecycle and the 2.0 configuration knobs.
//!
//! One Renderer per process: Ultralight's global platform handlers and
//! font/file system state cannot be safely torn down and recreated, so the
//! Renderer lives for the process lifetime. The View is independent: it can
//! be destroyed while hidden to release page memory and recreated on demand
//! on the same Renderer.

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
    /// `ULMemoryProfile` from CAPI_Defines.h: 0 Balanced, 1 LowMemory,
    /// 2 Performance. Read once when the Renderer is created.
    pub memory_profile: u32,
    /// `ViewConfig::enable_compositor` (default true). Keep the default:
            /// disabling it on the CPU path produced overlapping text while
            /// wheel-scrolling real Longman pages, and the measured memory
            /// saving was small compared with the rendering regression.
            pub enable_compositor: bool,
    /// Physical CPU surface / View size, in pixels (also the CSS layout
    /// viewport divided by `device_scale`).
    pub width: u32,
    pub height: u32,
    pub device_scale: f64,
    /// Physical-pixel offset of the view inside the popup (top bar + sidebar).
    pub viewport_top: i32,
    pub viewport_left: i32,
    /// Free tier caps the frame rate at 60 FPS.
    pub max_fps: u32,
}

impl Default for UlConfig {
    fn default() -> Self {
        Self {
            sdk_dir: PathBuf::from("sdk/bin"),
            cache_dir: PathBuf::from("data/cache"),
            log_path: PathBuf::from("data/ultralight.log"),
            // Ultralight 2.x defaults are 256 MiB cache / auto min-large-heap
            // / 8 painter threads / 0.5 s recycler. Keep the caches and thread
            // count small for an 8 GB machine, and use the LowMemory heap
            // profile (freed pages returned promptly, more eager JS GC).
            memory_cache_size: 16 * 1024 * 1024,
            // Revert to 8 MiB: 2 MiB caused visible stutter in real use
            // (frequent large-JS-heap growth/GC). Keep 8 MiB as the tuned
            // baseline while memory logs identify the actual resident cost.
            min_large_heap_size: 8 * 1024 * 1024,
            // Non-zero makes JSC use a more conservative allocation strategy
            // than the detected 8 GB of physical RAM (CAPI_Config.h).
            override_ram_size: 512 * 1024 * 1024,
            // Renderer workers are for parallel CPU painting; 4 is already
            // half the 8-thread default. Measuring 1/2/4 showed <1 MB difference.
            num_renderer_threads: 4,
            recycle_delay_seconds: 0.5,
            max_heap_size: 0,
            idle_gc_enabled: true,
            memory_profile: 1,
            // Keep compositor enabled (official default); disabling it caused
            // text overlap during CPU wheel scrolling on dictionary pages.
            enable_compositor: true,
            width: 920,
            height: 554,
            device_scale: 1.0,
            viewport_top: 46,
            viewport_left: 0,
            max_fps: 60,
        }
    }
}

/// UI-thread-only handle. `Sdk` is shared with the global FileSystem state.
pub struct UlHost {
    config: UlConfig,
    sdk: Arc<Sdk>,
    renderer: ULRenderer,
    /// `None` after the hidden View was released; recreate with `create_view`.
    view: Option<ULView>,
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
            (sdk.ul_config_set_memory_profile)(cfg, config.memory_profile as i32);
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

        let mut host = Self { config, sdk, renderer, view: None };
        let (width, height, scale) = (host.config.width, host.config.height, host.config.device_scale);
        host.create_view(width, height, scale, host.config.viewport_top, host.config.viewport_left)?;
        Ok(host)
    }

    /// Create a fresh View on the existing Renderer. Used both on first host
    /// setup and after a hidden View was destroyed.
    pub fn create_view(
        &mut self,
        width: u32,
        height: u32,
        scale: f64,
        viewport_top: i32,
        viewport_left: i32,
    ) -> Result<()> {
        if self.view.is_some() { return Ok(()); }
        let vc = unsafe { (self.sdk.ul_create_view_config)() };
        if vc.is_null() { return Err(Error::State("ulCreateViewConfig returned null")); }
        unsafe {
            // CPU Surface path: no GPUDriver, no D3D11, no HLSL.
            (self.sdk.ul_view_config_set_is_accelerated)(vc, false);
            (self.sdk.ul_view_config_set_initial_device_scale)(vc, scale);
            (self.sdk.ul_view_config_set_initial_focus)(vc, false);
            // Dictionary CSS/JS and images must work; the Free tier simply
            // has no JS JIT and no HTML media playback.
            (self.sdk.ul_view_config_set_enable_javascript)(vc, true);
            (self.sdk.ul_view_config_set_enable_images)(vc, true);
            (self.sdk.ul_view_config_set_enable_compositor)(vc, self.config.enable_compositor);
            (self.sdk.ul_view_config_set_max_render_fps)(vc, self.config.max_fps);
            // AppCore sets display_id = 0. Smooth scrolling and animations
            // only advance for Views whose display receives ulRefreshDisplay.
            (self.sdk.ul_view_config_set_display_id)(vc, 0);
        }
        let view = unsafe {
            (self.sdk.ul_create_view)(self.renderer, width, height, vc, ptr::null_mut())
        };
        unsafe { (self.sdk.ul_destroy_view_config)(vc) };
        if view.is_null() { return Err(Error::State("ulCreateView returned null")); }
        self.view = Some(view);
        self.config.width = width;
        self.config.height = height;
        self.config.device_scale = scale;
        self.config.viewport_top = viewport_top;
        self.config.viewport_left = viewport_left;
        crate::bridge::install_url_hook(self);
        Ok(())
    }

    pub fn has_view(&self) -> bool { self.view.is_some() }

    /// Destroy only the View, keeping the process-lifetime Renderer alive.
    pub fn destroy_view(&mut self) {
        if let Some(view) = self.view.take() {
            unsafe { (self.sdk.ul_destroy_view)(view) };
        }
    }

    pub fn sdk(&self) -> &Arc<Sdk> { &self.sdk }
    pub fn config(&self) -> &UlConfig { &self.config }
    pub fn view(&self) -> ULView { self.view.unwrap_or(ptr::null_mut()) }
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
        let Some(view) = self.view else { return false; };
        unsafe { (self.sdk.ul_view_get_needs_paint)(view) }
    }

    /// Whether the CPU surface has pixels waiting to be presented.
    pub fn has_dirty(&self) -> bool {
        self.dirty_bounds().is_some()
    }

    /// Dirty pixel rectangle `(left, top, right, bottom)` in view coordinates,
    /// or `None` when the surface has no pending pixels.
    pub fn dirty_bounds(&self) -> Option<(i32, i32, i32, i32)> {
        let Some(view) = self.view else { return None; };
        let surface = unsafe { (self.sdk.ul_view_get_surface)(view) };
        if surface.is_null() { return None; }
        let d = unsafe { (self.sdk.ul_surface_get_dirty_bounds)(surface) };
        if d.is_empty() { None } else { Some((d.left, d.top, d.right, d.bottom)) }
    }

    /// Load a fully assembled HTML page. The previous frame stays on the CPU
    /// surface until the new page has painted, so the popup never flashes.
    pub fn load_html(&mut self, html: &str) {
        let Some(view) = self.view else { return; };
        let s = to_ul_string(&self.sdk, html);
        unsafe {
            (self.sdk.ul_view_load_html)(view, s);
            (self.sdk.ul_destroy_string)(s);
            // The library usually flags this on its own, but make the first
            // frame after a lookup explicit so the frame tick cannot miss it.
            (self.sdk.ul_view_set_needs_paint)(view, true);
        }
    }

    /// Load an HTML string while giving the document an explicit URL/origin.
    ///
    /// `ulViewLoadHTML` creates an opaque-origin document; in Ultralight 2.0
    /// such documents do not fetch `file:///` subresources (images served by
    /// ULFileSystem), so dictionary icons never load. Assigning a `file:///`
    /// URL gives the page a file origin and the resources are requested.
    pub fn load_html_with_url(&mut self, html: &str, url: &str) {
        let Some(view) = self.view else { return; };
        let s = to_ul_string(&self.sdk, html);
        let u = to_ul_string(&self.sdk, url);
        unsafe {
            (self.sdk.ul_view_load_html_with_params)(view, s, u, false);
            (self.sdk.ul_destroy_string)(s);
            (self.sdk.ul_destroy_string)(u);
            (self.sdk.ul_view_set_needs_paint)(view, true);
        }
    }

    pub fn load_url(&mut self, url: &str) {
        let Some(view) = self.view else { return; };
        let s = to_ul_string(&self.sdk, url);
        unsafe {
            (self.sdk.ul_view_load_url)(view, s);
            (self.sdk.ul_destroy_string)(s);
        }
    }

    /// Apply DPI/user scale and the matching physical view size in one pass.
    /// Official best practice: avoid redundant View resizes (they reallocate
    /// the surface and relayout); skip when dimensions and scale are unchanged.
    pub fn resize(&mut self, width: u32, height: u32, scale: f64) {
        if self.config.width == width
            && self.config.height == height
            && (self.config.device_scale - scale).abs() < 1e-6
        {
            return;
        }
        if let Some(view) = self.view {
            unsafe { (self.sdk.ul_view_resize_with_scale)(view, width, height, scale) };
        }
        self.config.width = width;
        self.config.height = height;
        self.config.device_scale = scale;
    }

    pub fn set_viewport_top(&mut self, top: i32) { self.config.viewport_top = top; }
    pub fn set_viewport_left(&mut self, left: i32) { self.config.viewport_left = left; }

    /// Hide the web view when only native GDI UI is on screen so the
    /// renderer stops scheduling frames for invisible content.
    pub fn set_visible(&mut self, visible: bool) {
        if let Some(view) = self.view {
            unsafe { (self.sdk.ul_view_set_visible)(view, visible) };
        }
    }

    pub fn focus(&mut self) {
        if let Some(view) = self.view { unsafe { (self.sdk.ul_view_focus)(view) } }
    }
    pub fn unfocus(&mut self) {
        if let Some(view) = self.view { unsafe { (self.sdk.ul_view_unfocus)(view) } }
    }
    pub fn is_loading(&self) -> bool {
        let Some(view) = self.view else { return false; };
        unsafe { (self.sdk.ul_view_is_loading)(view) }
    }
    pub fn can_go_back(&self) -> bool {
        let Some(view) = self.view else { return false; };
        unsafe { (self.sdk.ul_view_can_go_back)(view) }
    }
    pub fn can_go_forward(&self) -> bool {
        let Some(view) = self.view else { return false; };
        unsafe { (self.sdk.ul_view_can_go_forward)(view) }
    }
    pub fn go_back(&mut self) {
        if let Some(view) = self.view { unsafe { (self.sdk.ul_view_go_back)(view) } }
    }
    pub fn go_forward(&mut self) {
        if let Some(view) = self.view { unsafe { (self.sdk.ul_view_go_forward)(view) } }
    }
    pub fn reload(&mut self) {
        if let Some(view) = self.view { unsafe { (self.sdk.ul_view_reload)(view) } }
    }
    /// Release caches for an idle/hidden View. We stop pumping `Update()` while
    /// hidden, so the automatic recycler/idle GC cannot run; CAPI docs say to
    /// call Recycle/Purge explicitly in that case. Full recycle first (idle
    /// transition), then purge, which discards compiled JS as documented.
    pub fn purge_memory(&self) {
        unsafe {
            (self.sdk.ul_recycle)(self.renderer, 1);
            (self.sdk.ul_purge_memory)(self.renderer);
        }
    }
    /// `ULRecycleMode`: 0 Lightweight (same as automatic timer),
    /// 1 Full (thorough, intended for idle periods/transitions).
    pub fn recycle(&self, mode: i32) {
        unsafe { (self.sdk.ul_recycle)(self.renderer, mode) }
    }
    pub fn memory_usage(&self) -> String {
        let s = unsafe { (self.sdk.ul_get_memory_usage)(self.renderer) };
        if s.is_null() { return String::new(); }
        let text = ul_string_to_string(&self.sdk, s);
        // CAPI_Renderer.h: the returned ULString is owned by the caller.
        unsafe { (self.sdk.ul_destroy_string)(s) };
        text
    }

    /// Forward one raw Win32 input message to the View.
    pub fn on_win32_message(&mut self, msg: u32, wparam: usize, lparam: isize) {
        if self.view.is_none() { return; }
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
            if let Some(view) = self.view.take() {
                (self.sdk.ul_destroy_view)(view);
            }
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
