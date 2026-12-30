//! Runtime loader for the Ultralight 2.0 C API.
//!
//! DLLs are loaded with `libloading` only when the first popup needs to
//! render, so the T0 tray/hotkey stage never touches the SDK on the HDD.
//! Linking is dynamic: the Free SDK forbids static linking, and `AppCore.dll`
//! is used solely for `ulEnablePlatformFontLoader` / `ulEnableDefaultLogger`.
//!
//! The signature of every entry below was checked against the unpacked
//! 2.0.0-beta.3 SDK headers. `Sdk::load` fails fast on a missing export, so a
//! future SDK bump cannot silently call through a wrong ABI.

pub mod bindings;

use std::ffi::{c_char, c_double, c_int, c_uint, c_void};
use std::path::{Path, PathBuf};

use libloading::{Library, Symbol};

pub use bindings::*;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot load {0}: {1}")]
    Load(String, libloading::Error),
    #[error("missing export {0}")]
    MissingExport(&'static str),
    #[error("SDK directory not found: {0}")]
    SdkDirectory(PathBuf),
}

macro_rules! sym {
    ($lib:expr, $name:literal, $ty:ty) => {{
        let s: Symbol<$ty> = $lib
            .get($name.as_bytes())
            .map_err(|_| Error::MissingExport($name))?;
        *s
    }};
}

/// Function-pointer table. `!Send + !Sync` is fine: it is created and used on
/// the UI thread only, and Ultralight requires renderer calls on that thread.
pub struct Sdk {
    // Keep every DLL pinned: libloading's `Library::new` uses flags=0, so the
    // DLL's own directory is NOT searched for its imports. Loading the
    // dependencies first, by module name, makes the later loads resolve.
    _ultralight_core: Library,
    _webcore: Library,
    _ultralight: Library,
    _appcore: Library,

    // Version / diagnostics
    pub ul_version_string: unsafe extern "C" fn() -> *const c_char,

    // Config (all setters must run before ulCreateRenderer)
    pub ul_create_config: unsafe extern "C" fn() -> ULConfig,
    pub ul_destroy_config: unsafe extern "C" fn(ULConfig),
    pub ul_config_set_cache_path: unsafe extern "C" fn(ULConfig, ULString),
    pub ul_config_set_resource_path_prefix: unsafe extern "C" fn(ULConfig, ULString),
    pub ul_config_set_memory_cache_size: unsafe extern "C" fn(ULConfig, c_uint),
    pub ul_config_set_page_cache_size: unsafe extern "C" fn(ULConfig, c_uint),
    pub ul_config_set_override_ram_size: unsafe extern "C" fn(ULConfig, c_uint),
    pub ul_config_set_min_large_heap_size: unsafe extern "C" fn(ULConfig, c_uint),
    pub ul_config_set_max_heap_size: unsafe extern "C" fn(ULConfig, c_uint),
    pub ul_config_set_num_renderer_threads: unsafe extern "C" fn(ULConfig, c_uint),
    pub ul_config_set_recycle_delay: unsafe extern "C" fn(ULConfig, c_double),
    pub ul_config_set_idle_gc_enabled: unsafe extern "C" fn(ULConfig, bool),
    pub ul_config_set_memory_profile: unsafe extern "C" fn(ULConfig, c_int),
    pub ul_config_set_user_stylesheet: unsafe extern "C" fn(ULConfig, ULString),
    pub ul_config_set_enable_photon_text: unsafe extern "C" fn(ULConfig, bool),
    pub ul_config_set_max_update_time: unsafe extern "C" fn(ULConfig, c_double),

    // Platform handlers
    pub ul_platform_set_file_system: unsafe extern "C" fn(ULFileSystem),
    pub ul_platform_set_surface_definition: unsafe extern "C" fn(ULSurfaceDefinition),
    pub ul_enable_platform_font_loader: unsafe extern "C" fn(),
    pub ul_enable_default_logger: unsafe extern "C" fn(ULString),

    // Renderer lifecycle
    pub ul_create_renderer: unsafe extern "C" fn(ULConfig) -> ULRenderer,
    pub ul_destroy_renderer: unsafe extern "C" fn(ULRenderer),
    pub ul_update: unsafe extern "C" fn(ULRenderer),
    pub ul_render: unsafe extern "C" fn(ULRenderer),
    pub ul_refresh_display: unsafe extern "C" fn(ULRenderer, c_uint),
    pub ul_purge_memory: unsafe extern "C" fn(ULRenderer),
    pub ul_recycle: unsafe extern "C" fn(ULRenderer, c_int),
    pub ul_get_memory_usage: unsafe extern "C" fn(ULRenderer) -> ULString,
    pub ul_log_memory_usage: unsafe extern "C" fn(ULRenderer),

    // View config / lifecycle
    pub ul_create_view_config: unsafe extern "C" fn() -> ULViewConfig,
    pub ul_destroy_view_config: unsafe extern "C" fn(ULViewConfig),
    pub ul_view_config_set_is_accelerated: unsafe extern "C" fn(ULViewConfig, bool),
    pub ul_view_config_set_is_transparent: unsafe extern "C" fn(ULViewConfig, bool),
    pub ul_view_config_set_initial_device_scale: unsafe extern "C" fn(ULViewConfig, c_double),
    pub ul_view_config_set_initial_focus: unsafe extern "C" fn(ULViewConfig, bool),
    pub ul_view_config_set_enable_images: unsafe extern "C" fn(ULViewConfig, bool),
    pub ul_view_config_set_enable_javascript: unsafe extern "C" fn(ULViewConfig, bool),
    pub ul_view_config_set_enable_compositor: unsafe extern "C" fn(ULViewConfig, bool),
    pub ul_view_config_set_max_render_fps: unsafe extern "C" fn(ULViewConfig, c_uint),
    pub ul_view_config_set_display_id: unsafe extern "C" fn(ULViewConfig, c_uint),
    pub ul_create_view:
        unsafe extern "C" fn(ULRenderer, c_uint, c_uint, ULViewConfig, ULSession) -> ULView,
    pub ul_destroy_view: unsafe extern "C" fn(ULView),
    pub ul_view_load_html: unsafe extern "C" fn(ULView, ULString),
    pub ul_view_load_html_with_params:
        unsafe extern "C" fn(ULView, ULString, ULString, bool),
    pub ul_view_load_url: unsafe extern "C" fn(ULView, ULString),
    pub ul_view_resize: unsafe extern "C" fn(ULView, c_uint, c_uint),
    pub ul_view_resize_with_scale: unsafe extern "C" fn(ULView, c_uint, c_uint, c_double),
    pub ul_view_set_device_scale: unsafe extern "C" fn(ULView, c_double),
    pub ul_view_get_device_scale: unsafe extern "C" fn(ULView) -> c_double,
    pub ul_view_get_width: unsafe extern "C" fn(ULView) -> c_uint,
    pub ul_view_get_height: unsafe extern "C" fn(ULView) -> c_uint,
    pub ul_view_get_surface: unsafe extern "C" fn(ULView) -> ULSurface,
    pub ul_view_focus: unsafe extern "C" fn(ULView),
    pub ul_view_unfocus: unsafe extern "C" fn(ULView),
    pub ul_view_is_loading: unsafe extern "C" fn(ULView) -> bool,
    pub ul_view_can_go_back: unsafe extern "C" fn(ULView) -> bool,
    pub ul_view_can_go_forward: unsafe extern "C" fn(ULView) -> bool,
    pub ul_view_go_back: unsafe extern "C" fn(ULView),
    pub ul_view_go_forward: unsafe extern "C" fn(ULView),
    pub ul_view_reload: unsafe extern "C" fn(ULView),
    pub ul_view_set_max_render_fps: unsafe extern "C" fn(ULView, c_uint),
    pub ul_view_set_visible: unsafe extern "C" fn(ULView, bool),
    pub ul_view_get_needs_paint: unsafe extern "C" fn(ULView) -> bool,
    pub ul_view_set_needs_paint: unsafe extern "C" fn(ULView, bool),
    pub ul_view_set_change_url_callback: unsafe extern "C" fn(
        ULView,
        ULChangeURLCallback,
        *mut c_void,
        Option<ULUserDataDestroyCallback>,
    ),
    pub ul_view_set_begin_loading_callback: unsafe extern "C" fn(
        ULView,
        ULBeginLoadingCallback,
        *mut c_void,
        Option<ULUserDataDestroyCallback>,
    ),
    pub ul_create_jsapi: unsafe extern "C" fn(*const c_char) -> ULJSAPI,
    pub ul_jsapi_bind_function: unsafe extern "C" fn(
        ULJSAPI,
        *const c_char,
        ULJSFunctionCallback,
        *mut c_void,
        Option<ULUserDataDestroyCallback>,
    ) -> bool,
    pub ul_view_attach_jsapi: unsafe extern "C" fn(
        ULView,
        ULJSAPI,
        c_uint,
        *const *const c_char,
        usize,
    ) -> bool,
    pub ul_js_value_get_type: unsafe extern "C" fn(ULJSValue) -> c_int,
    pub ul_js_value_to_string: unsafe extern "C" fn(ULJSValue, *mut ULJSValue) -> ULString,
    pub ul_create_js_value_null: unsafe extern "C" fn(ULJSContext) -> ULJSValue,

    // Input events (opaque handles passed by value)
    pub ul_create_mouse_event: unsafe extern "C" fn(c_uint, c_int, c_int, c_uint) -> ULMouseEvent,
    pub ul_destroy_mouse_event: unsafe extern "C" fn(ULMouseEvent),
    pub ul_create_key_event_windows: unsafe extern "C" fn(c_uint, usize, isize, bool) -> ULKeyEvent,
    pub ul_destroy_key_event: unsafe extern "C" fn(ULKeyEvent),
    pub ul_create_scroll_event: unsafe extern "C" fn(c_uint, c_int, c_int, c_int, c_int) -> ULScrollEvent,
    pub ul_destroy_scroll_event: unsafe extern "C" fn(ULScrollEvent),
    pub ul_view_fire_mouse_event: unsafe extern "C" fn(ULView, ULMouseEvent),
    pub ul_view_fire_key_event: unsafe extern "C" fn(ULView, ULKeyEvent),
    pub ul_view_fire_scroll_event: unsafe extern "C" fn(ULView, ULScrollEvent),

    // CPU Surface: custom DIBSurface installed via ulPlatformSetSurfaceDefinition
    pub ul_bitmap_surface_get_bitmap: unsafe extern "C" fn(ULBitmapSurface) -> ULBitmap,
    pub ul_surface_get_width: unsafe extern "C" fn(ULSurface) -> c_uint,
    pub ul_surface_get_height: unsafe extern "C" fn(ULSurface) -> c_uint,
    pub ul_surface_get_row_bytes: unsafe extern "C" fn(ULSurface) -> c_uint,
    pub ul_surface_get_size: unsafe extern "C" fn(ULSurface) -> usize,
    pub ul_surface_get_dirty_bounds: unsafe extern "C" fn(ULSurface) -> ULIntRect,
    pub ul_surface_clear_dirty_bounds: unsafe extern "C" fn(ULSurface),
    pub ul_surface_get_dirty_rect_count: unsafe extern "C" fn(ULSurface) -> c_uint,
    pub ul_surface_get_dirty_rect: unsafe extern "C" fn(ULSurface, c_uint) -> ULIntRect,
    pub ul_surface_lock_pixels: unsafe extern "C" fn(ULSurface) -> *mut c_void,
    pub ul_surface_unlock_pixels: unsafe extern "C" fn(ULSurface),
    pub ul_bitmap_get_width: unsafe extern "C" fn(ULBitmap) -> c_uint,
    pub ul_bitmap_get_height: unsafe extern "C" fn(ULBitmap) -> c_uint,
    pub ul_bitmap_get_row_bytes: unsafe extern "C" fn(ULBitmap) -> c_uint,
    pub ul_bitmap_get_bpp: unsafe extern "C" fn(ULBitmap) -> c_uint,
    pub ul_bitmap_get_format: unsafe extern "C" fn(ULBitmap) -> c_uint,
    pub ul_bitmap_lock_pixels: unsafe extern "C" fn(ULBitmap) -> *mut c_void,
    pub ul_bitmap_unlock_pixels: unsafe extern "C" fn(ULBitmap),
    pub ul_get_bitmap_format_info: unsafe extern "C" fn(c_uint) -> ULBitmapFormatInfo,

    // Strings and buffers
    pub ul_create_string_utf8: unsafe extern "C" fn(*const c_char, usize) -> ULString,
    pub ul_create_string: unsafe extern "C" fn(*const c_char) -> ULString,
    pub ul_destroy_string: unsafe extern "C" fn(ULString),
    pub ul_string_get_data: unsafe extern "C" fn(ULString) -> *mut c_char,
    pub ul_string_get_length: unsafe extern "C" fn(ULString) -> usize,
    pub ul_create_buffer_from_copy: unsafe extern "C" fn(*const c_void, usize) -> ULBuffer,
    pub ul_destroy_buffer: unsafe extern "C" fn(ULBuffer),
    pub ul_buffer_get_data: unsafe extern "C" fn(ULBuffer) -> *mut c_void,
    pub ul_buffer_get_size: unsafe extern "C" fn(ULBuffer) -> usize,
}

impl Sdk {
    /// `dir` is the directory containing `Ultralight.dll` / `WebCore.dll`
    /// and `AppCore.dll`. Path and SHA-256 verification are done by xtask.
    pub fn load(dir: &Path) -> Result<Self, Error> {
        if !dir.is_dir() {
            return Err(Error::SdkDirectory(dir.to_path_buf()));
        }
        let load = |name: &'static str| unsafe { Library::new(dir.join(name)) }
            .map_err(|e| Error::Load(name.into(), e));
        // Dependency order matters; see the comment on the fields above.
        let ultralight_core = load("UltralightCore.dll")?;
        let webcore = load("WebCore.dll")?;
        let ultralight = load("Ultralight.dll")?;
        let appcore = load("AppCore.dll")?;

        unsafe {
            Ok(Self {
                ul_version_string: sym!(ultralight, "ulVersionString", unsafe extern "C" fn() -> *const c_char),

                ul_create_config: sym!(ultralight, "ulCreateConfig", unsafe extern "C" fn() -> ULConfig),
                ul_destroy_config: sym!(ultralight, "ulDestroyConfig", unsafe extern "C" fn(ULConfig)),
                ul_config_set_cache_path: sym!(ultralight, "ulConfigSetCachePath", unsafe extern "C" fn(ULConfig, ULString)),
                ul_config_set_resource_path_prefix: sym!(ultralight, "ulConfigSetResourcePathPrefix", unsafe extern "C" fn(ULConfig, ULString)),
                ul_config_set_memory_cache_size: sym!(ultralight, "ulConfigSetMemoryCacheSize", unsafe extern "C" fn(ULConfig, c_uint)),
                ul_config_set_page_cache_size: sym!(ultralight, "ulConfigSetPageCacheSize", unsafe extern "C" fn(ULConfig, c_uint)),
                ul_config_set_override_ram_size: sym!(ultralight, "ulConfigSetOverrideRAMSize", unsafe extern "C" fn(ULConfig, c_uint)),
                ul_config_set_min_large_heap_size: sym!(ultralight, "ulConfigSetMinLargeHeapSize", unsafe extern "C" fn(ULConfig, c_uint)),
                ul_config_set_max_heap_size: sym!(ultralight, "ulConfigSetMaxHeapSize", unsafe extern "C" fn(ULConfig, c_uint)),
                ul_config_set_num_renderer_threads: sym!(ultralight, "ulConfigSetNumRendererThreads", unsafe extern "C" fn(ULConfig, c_uint)),
                ul_config_set_recycle_delay: sym!(ultralight, "ulConfigSetRecycleDelay", unsafe extern "C" fn(ULConfig, c_double)),
                ul_config_set_idle_gc_enabled: sym!(ultralight, "ulConfigSetIdleGCEnabled", unsafe extern "C" fn(ULConfig, bool)),
                ul_config_set_memory_profile: sym!(ultralight, "ulConfigSetMemoryProfile", unsafe extern "C" fn(ULConfig, c_int)),
                ul_config_set_user_stylesheet: sym!(ultralight, "ulConfigSetUserStylesheet", unsafe extern "C" fn(ULConfig, ULString)),
                ul_config_set_enable_photon_text: sym!(ultralight, "ulConfigSetEnablePhotonText", unsafe extern "C" fn(ULConfig, bool)),
                ul_config_set_max_update_time: sym!(ultralight, "ulConfigSetMaxUpdateTime", unsafe extern "C" fn(ULConfig, c_double)),

                ul_platform_set_file_system: sym!(ultralight, "ulPlatformSetFileSystem", unsafe extern "C" fn(ULFileSystem)),
                ul_platform_set_surface_definition: sym!(ultralight, "ulPlatformSetSurfaceDefinition", unsafe extern "C" fn(ULSurfaceDefinition)),
                ul_enable_platform_font_loader: sym!(appcore, "ulEnablePlatformFontLoader", unsafe extern "C" fn()),
                ul_enable_default_logger: sym!(appcore, "ulEnableDefaultLogger", unsafe extern "C" fn(ULString)),

                ul_create_renderer: sym!(ultralight, "ulCreateRenderer", unsafe extern "C" fn(ULConfig) -> ULRenderer),
                ul_destroy_renderer: sym!(ultralight, "ulDestroyRenderer", unsafe extern "C" fn(ULRenderer)),
                ul_update: sym!(ultralight, "ulUpdate", unsafe extern "C" fn(ULRenderer)),
                ul_render: sym!(ultralight, "ulRender", unsafe extern "C" fn(ULRenderer)),
                ul_refresh_display: sym!(ultralight, "ulRefreshDisplay", unsafe extern "C" fn(ULRenderer, c_uint)),
                ul_purge_memory: sym!(ultralight, "ulPurgeMemory", unsafe extern "C" fn(ULRenderer)),
                ul_recycle: sym!(ultralight, "ulRecycle", unsafe extern "C" fn(ULRenderer, c_int)),
                ul_get_memory_usage: sym!(ultralight, "ulGetMemoryUsage", unsafe extern "C" fn(ULRenderer) -> ULString),
                ul_log_memory_usage: sym!(ultralight, "ulLogMemoryUsage", unsafe extern "C" fn(ULRenderer)),

                ul_create_view_config: sym!(ultralight, "ulCreateViewConfig", unsafe extern "C" fn() -> ULViewConfig),
                ul_destroy_view_config: sym!(ultralight, "ulDestroyViewConfig", unsafe extern "C" fn(ULViewConfig)),
                ul_view_config_set_is_accelerated: sym!(ultralight, "ulViewConfigSetIsAccelerated", unsafe extern "C" fn(ULViewConfig, bool)),
                ul_view_config_set_is_transparent: sym!(ultralight, "ulViewConfigSetIsTransparent", unsafe extern "C" fn(ULViewConfig, bool)),
                ul_view_config_set_initial_device_scale: sym!(ultralight, "ulViewConfigSetInitialDeviceScale", unsafe extern "C" fn(ULViewConfig, c_double)),
                ul_view_config_set_initial_focus: sym!(ultralight, "ulViewConfigSetInitialFocus", unsafe extern "C" fn(ULViewConfig, bool)),
                ul_view_config_set_enable_images: sym!(ultralight, "ulViewConfigSetEnableImages", unsafe extern "C" fn(ULViewConfig, bool)),
                ul_view_config_set_enable_javascript: sym!(ultralight, "ulViewConfigSetEnableJavaScript", unsafe extern "C" fn(ULViewConfig, bool)),
                ul_view_config_set_enable_compositor: sym!(ultralight, "ulViewConfigSetEnableCompositor", unsafe extern "C" fn(ULViewConfig, bool)),
                ul_view_config_set_max_render_fps: sym!(ultralight, "ulViewConfigSetMaxRenderFps", unsafe extern "C" fn(ULViewConfig, c_uint)),
                ul_view_config_set_display_id: sym!(ultralight, "ulViewConfigSetDisplayId", unsafe extern "C" fn(ULViewConfig, c_uint)),
                ul_create_view: sym!(ultralight, "ulCreateView", unsafe extern "C" fn(ULRenderer, c_uint, c_uint, ULViewConfig, ULSession) -> ULView),
                ul_destroy_view: sym!(ultralight, "ulDestroyView", unsafe extern "C" fn(ULView)),
                ul_view_load_html: sym!(ultralight, "ulViewLoadHTML", unsafe extern "C" fn(ULView, ULString)),
                ul_view_load_html_with_params: sym!(ultralight, "ulViewLoadHTMLWithParams", unsafe extern "C" fn(ULView, ULString, ULString, bool)),
                ul_view_load_url: sym!(ultralight, "ulViewLoadURL", unsafe extern "C" fn(ULView, ULString)),
                ul_view_resize: sym!(ultralight, "ulViewResize", unsafe extern "C" fn(ULView, c_uint, c_uint)),
                ul_view_resize_with_scale: sym!(ultralight, "ulViewResizeWithScale", unsafe extern "C" fn(ULView, c_uint, c_uint, c_double)),
                ul_view_set_device_scale: sym!(ultralight, "ulViewSetDeviceScale", unsafe extern "C" fn(ULView, c_double)),
                ul_view_get_device_scale: sym!(ultralight, "ulViewGetDeviceScale", unsafe extern "C" fn(ULView) -> c_double),
                ul_view_get_width: sym!(ultralight, "ulViewGetWidth", unsafe extern "C" fn(ULView) -> c_uint),
                ul_view_get_height: sym!(ultralight, "ulViewGetHeight", unsafe extern "C" fn(ULView) -> c_uint),
                ul_view_get_surface: sym!(ultralight, "ulViewGetSurface", unsafe extern "C" fn(ULView) -> ULSurface),
                ul_view_focus: sym!(ultralight, "ulViewFocus", unsafe extern "C" fn(ULView)),
                ul_view_unfocus: sym!(ultralight, "ulViewUnfocus", unsafe extern "C" fn(ULView)),
                ul_view_is_loading: sym!(ultralight, "ulViewIsLoading", unsafe extern "C" fn(ULView) -> bool),
                ul_view_can_go_back: sym!(ultralight, "ulViewCanGoBack", unsafe extern "C" fn(ULView) -> bool),
                ul_view_can_go_forward: sym!(ultralight, "ulViewCanGoForward", unsafe extern "C" fn(ULView) -> bool),
                ul_view_go_back: sym!(ultralight, "ulViewGoBack", unsafe extern "C" fn(ULView)),
                ul_view_go_forward: sym!(ultralight, "ulViewGoForward", unsafe extern "C" fn(ULView)),
                ul_view_reload: sym!(ultralight, "ulViewReload", unsafe extern "C" fn(ULView)),
                ul_view_set_max_render_fps: sym!(ultralight, "ulViewSetMaxRenderFps", unsafe extern "C" fn(ULView, c_uint)),
                ul_view_set_visible: sym!(ultralight, "ulViewSetVisible", unsafe extern "C" fn(ULView, bool)),
                ul_view_get_needs_paint: sym!(ultralight, "ulViewGetNeedsPaint", unsafe extern "C" fn(ULView) -> bool),
                ul_view_set_needs_paint: sym!(ultralight, "ulViewSetNeedsPaint", unsafe extern "C" fn(ULView, bool)),
                ul_view_set_change_url_callback: sym!(ultralight, "ulViewSetChangeURLCallback", unsafe extern "C" fn(ULView, ULChangeURLCallback, *mut c_void, Option<ULUserDataDestroyCallback>)),
                ul_view_set_begin_loading_callback: sym!(ultralight, "ulViewSetBeginLoadingCallback", unsafe extern "C" fn(ULView, ULBeginLoadingCallback, *mut c_void, Option<ULUserDataDestroyCallback>)),
                ul_create_jsapi: sym!(ultralight, "ulCreateJSAPI", unsafe extern "C" fn(*const c_char) -> ULJSAPI),
                ul_jsapi_bind_function: sym!(ultralight, "ulJSAPIBindFunction", unsafe extern "C" fn(ULJSAPI, *const c_char, ULJSFunctionCallback, *mut c_void, Option<ULUserDataDestroyCallback>) -> bool),
                ul_view_attach_jsapi: sym!(ultralight, "ulViewAttachJSAPI", unsafe extern "C" fn(ULView, ULJSAPI, c_uint, *const *const c_char, usize) -> bool),
                ul_js_value_get_type: sym!(ultralight, "ulJSValueGetType", unsafe extern "C" fn(ULJSValue) -> c_int),
                ul_js_value_to_string: sym!(ultralight, "ulJSValueToString", unsafe extern "C" fn(ULJSValue, *mut ULJSValue) -> ULString),
                ul_create_js_value_null: sym!(ultralight, "ulCreateJSValueNull", unsafe extern "C" fn(ULJSContext) -> ULJSValue),

                ul_create_mouse_event: sym!(ultralight, "ulCreateMouseEvent", unsafe extern "C" fn(c_uint, c_int, c_int, c_uint) -> ULMouseEvent),
                ul_destroy_mouse_event: sym!(ultralight, "ulDestroyMouseEvent", unsafe extern "C" fn(ULMouseEvent)),
                ul_create_key_event_windows: sym!(ultralight, "ulCreateKeyEventWindows", unsafe extern "C" fn(c_uint, usize, isize, bool) -> ULKeyEvent),
                ul_destroy_key_event: sym!(ultralight, "ulDestroyKeyEvent", unsafe extern "C" fn(ULKeyEvent)),
                ul_create_scroll_event: sym!(ultralight, "ulCreateScrollEvent", unsafe extern "C" fn(c_uint, c_int, c_int, c_int, c_int) -> ULScrollEvent),
                ul_destroy_scroll_event: sym!(ultralight, "ulDestroyScrollEvent", unsafe extern "C" fn(ULScrollEvent)),
                ul_view_fire_mouse_event: sym!(ultralight, "ulViewFireMouseEvent", unsafe extern "C" fn(ULView, ULMouseEvent)),
                ul_view_fire_key_event: sym!(ultralight, "ulViewFireKeyEvent", unsafe extern "C" fn(ULView, ULKeyEvent)),
                ul_view_fire_scroll_event: sym!(ultralight, "ulViewFireScrollEvent", unsafe extern "C" fn(ULView, ULScrollEvent)),

                ul_bitmap_surface_get_bitmap: sym!(ultralight, "ulBitmapSurfaceGetBitmap", unsafe extern "C" fn(ULBitmapSurface) -> ULBitmap),
                ul_surface_get_width: sym!(ultralight, "ulSurfaceGetWidth", unsafe extern "C" fn(ULSurface) -> c_uint),
                ul_surface_get_height: sym!(ultralight, "ulSurfaceGetHeight", unsafe extern "C" fn(ULSurface) -> c_uint),
                ul_surface_get_row_bytes: sym!(ultralight, "ulSurfaceGetRowBytes", unsafe extern "C" fn(ULSurface) -> c_uint),
                ul_surface_get_size: sym!(ultralight, "ulSurfaceGetSize", unsafe extern "C" fn(ULSurface) -> usize),
                ul_surface_get_dirty_bounds: sym!(ultralight, "ulSurfaceGetDirtyBounds", unsafe extern "C" fn(ULSurface) -> ULIntRect),
                ul_surface_clear_dirty_bounds: sym!(ultralight, "ulSurfaceClearDirtyBounds", unsafe extern "C" fn(ULSurface)),
                ul_surface_get_dirty_rect_count: sym!(ultralight, "ulSurfaceGetDirtyRectCount", unsafe extern "C" fn(ULSurface) -> c_uint),
                ul_surface_get_dirty_rect: sym!(ultralight, "ulSurfaceGetDirtyRect", unsafe extern "C" fn(ULSurface, c_uint) -> ULIntRect),
                ul_surface_lock_pixels: sym!(ultralight, "ulSurfaceLockPixels", unsafe extern "C" fn(ULSurface) -> *mut c_void),
                ul_surface_unlock_pixels: sym!(ultralight, "ulSurfaceUnlockPixels", unsafe extern "C" fn(ULSurface)),
                ul_bitmap_get_width: sym!(ultralight, "ulBitmapGetWidth", unsafe extern "C" fn(ULBitmap) -> c_uint),
                ul_bitmap_get_height: sym!(ultralight, "ulBitmapGetHeight", unsafe extern "C" fn(ULBitmap) -> c_uint),
                ul_bitmap_get_row_bytes: sym!(ultralight, "ulBitmapGetRowBytes", unsafe extern "C" fn(ULBitmap) -> c_uint),
                ul_bitmap_get_bpp: sym!(ultralight, "ulBitmapGetBpp", unsafe extern "C" fn(ULBitmap) -> c_uint),
                ul_bitmap_get_format: sym!(ultralight, "ulBitmapGetFormat", unsafe extern "C" fn(ULBitmap) -> c_uint),
                ul_bitmap_lock_pixels: sym!(ultralight, "ulBitmapLockPixels", unsafe extern "C" fn(ULBitmap) -> *mut c_void),
                ul_bitmap_unlock_pixels: sym!(ultralight, "ulBitmapUnlockPixels", unsafe extern "C" fn(ULBitmap)),
                ul_get_bitmap_format_info: sym!(ultralight, "ulGetBitmapFormatInfo", unsafe extern "C" fn(c_uint) -> ULBitmapFormatInfo),

                ul_create_string_utf8: sym!(ultralight, "ulCreateStringUTF8", unsafe extern "C" fn(*const c_char, usize) -> ULString),
                ul_create_string: sym!(ultralight, "ulCreateString", unsafe extern "C" fn(*const c_char) -> ULString),
                ul_destroy_string: sym!(ultralight, "ulDestroyString", unsafe extern "C" fn(ULString)),
                ul_string_get_data: sym!(ultralight, "ulStringGetData", unsafe extern "C" fn(ULString) -> *mut c_char),
                ul_string_get_length: sym!(ultralight, "ulStringGetLength", unsafe extern "C" fn(ULString) -> usize),
                ul_create_buffer_from_copy: sym!(ultralight, "ulCreateBufferFromCopy", unsafe extern "C" fn(*const c_void, usize) -> ULBuffer),
                ul_destroy_buffer: sym!(ultralight, "ulDestroyBuffer", unsafe extern "C" fn(ULBuffer)),
                ul_buffer_get_data: sym!(ultralight, "ulBufferGetData", unsafe extern "C" fn(ULBuffer) -> *mut c_void),
                ul_buffer_get_size: sym!(ultralight, "ulBufferGetSize", unsafe extern "C" fn(ULBuffer) -> usize),

                _ultralight_core: ultralight_core,
                _webcore: webcore,
                _ultralight: ultralight,
                _appcore: appcore,
            })
        }
    }

    /// Version reported by the loaded DLL, for startup logging.
    pub fn version(&self) -> String {
        unsafe {
            let p = (self.ul_version_string)();
            if p.is_null() {
                return "unknown".into();
            }
            std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}
