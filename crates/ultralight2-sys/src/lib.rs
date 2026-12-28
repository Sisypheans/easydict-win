//! Runtime loader for the Ultralight 2.0 C API.
//!
//! DLLs are loaded with `libloading` only when the first popup needs to
//! render, so the T0 tray/hotkey stage never touches the SDK on the HDD.
//! Linking is dynamic: the Free SDK forbids static linking, and `AppCore.dll`
//! is used solely for `ulEnablePlatformFontLoader` / `ulEnableDefaultLogger`.

pub mod bindings;

use std::ffi::{c_char, c_double, c_uint, c_void};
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

pub struct Sdk {
    _ultralight: Library,
    _appcore: Library,

    pub ul_create_config: unsafe extern "C" fn() -> ULConfig,
    pub ul_destroy_config: unsafe extern "C" fn(ULConfig),
    pub ul_config_set_memory_cache_size: unsafe extern "C" fn(ULConfig, c_uint),
    pub ul_config_set_min_large_heap_size: unsafe extern "C" fn(ULConfig, c_uint),
    pub ul_config_set_override_ram_size: unsafe extern "C" fn(ULConfig, c_uint),
    pub ul_config_set_num_renderer_threads: unsafe extern "C" fn(ULConfig, c_uint),
    pub ul_config_set_recycle_delay: unsafe extern "C" fn(ULConfig, c_double),
    pub ul_config_set_page_cache_size: unsafe extern "C" fn(ULConfig, c_uint),
    pub ul_config_set_max_heap_size: unsafe extern "C" fn(ULConfig, c_uint),
    pub ul_config_set_idle_gc_enabled: unsafe extern "C" fn(ULConfig, bool),

    pub ul_platform_set_file_system: unsafe extern "C" fn(ULFileSystem),
    pub ul_enable_platform_font_loader: unsafe extern "C" fn(),
    pub ul_enable_default_logger: unsafe extern "C" fn(),

    pub ul_create_renderer: unsafe extern "C" fn(ULConfig) -> ULRenderer,
    pub ul_destroy_renderer: unsafe extern "C" fn(ULRenderer),
    pub ul_update: unsafe extern "C" fn(ULRenderer),
    pub ul_render: unsafe extern "C" fn(ULRenderer),
    pub ul_refresh_display: unsafe extern "C" fn(ULRenderer, c_uint),
    pub ul_renderer_collect_now: unsafe extern "C" fn(ULRenderer),

    pub ul_create_view_config: unsafe extern "C" fn() -> ULViewConfig,
    pub ul_destroy_view_config: unsafe extern "C" fn(ULViewConfig),
    pub ul_view_config_set_is_accelerated: unsafe extern "C" fn(ULViewConfig, bool),
    pub ul_view_config_set_initial_device_scale: unsafe extern "C" fn(ULViewConfig, c_double),
    pub ul_create_view: unsafe extern "C" fn(ULRenderer, c_uint, c_uint, ULViewConfig) -> ULView,
    pub ul_destroy_view: unsafe extern "C" fn(ULView),
    pub ul_view_load_html: unsafe extern "C" fn(ULView, ULString),
    pub ul_view_load_url: unsafe extern "C" fn(ULView, ULString),
    pub ul_view_resize: unsafe extern "C" fn(ULView, c_uint, c_uint),
    pub ul_view_resize_with_scale: unsafe extern "C" fn(ULView, c_uint, c_uint, c_double),
    pub ul_view_set_device_scale: unsafe extern "C" fn(ULView, c_double),
    pub ul_view_fire_mouse_event: unsafe extern "C" fn(ULView, *mut c_void),
    pub ul_view_fire_key_event: unsafe extern "C" fn(ULView, *mut c_void),
    pub ul_view_get_surface: unsafe extern "C" fn(ULView) -> ULSurface,
    pub ul_view_set_max_render_fps: unsafe extern "C" fn(ULView, c_uint),

    pub ul_bitmap_surface_get_bitmap: unsafe extern "C" fn(ULSurface) -> ULBitmap,
    pub ul_surface_get_dirty_bounds: unsafe extern "C" fn(ULSurface) -> ULIntRect,
    pub ul_surface_clear_dirty_bounds: unsafe extern "C" fn(ULSurface),
    pub ul_bitmap_get_width: unsafe extern "C" fn(ULBitmap) -> c_uint,
    pub ul_bitmap_get_height: unsafe extern "C" fn(ULBitmap) -> c_uint,
    pub ul_bitmap_get_pixels: unsafe extern "C" fn(ULBitmap) -> *mut c_void,
    pub ul_bitmap_get_row_bytes: unsafe extern "C" fn(ULBitmap) -> c_uint,

    pub ul_create_string_utf8: unsafe extern "C" fn(*const c_char, usize) -> ULString,
    pub ul_destroy_string: unsafe extern "C" fn(ULString),
    pub ul_create_buffer: unsafe extern "C" fn(
        *mut c_void,
        usize,
        *mut c_void,
        Option<ULBufferDestroy>,
    ) -> ULBuffer,
    pub ul_destroy_buffer: unsafe extern "C" fn(ULBuffer),

    pub ul_purge_memory: unsafe extern "C" fn(),
    pub ul_get_memory_usage: unsafe extern "C" fn() -> usize,
}

impl Sdk {
    /// `dir` is the directory containing `Ultralight.dll` / `WebCore.dll`
    /// and `AppCore.dll`. Path and SHA-256 verification are done by xtask.
    pub fn load(dir: &Path) -> Result<Self, Error> {
        if !dir.is_dir() {
            return Err(Error::SdkDirectory(dir.to_path_buf()));
        }
        let ultralight_path = dir.join("Ultralight.dll");
        let appcore_path = dir.join("AppCore.dll");
        let ultralight = unsafe { Library::new(&ultralight_path) }
            .map_err(|e| Error::Load("Ultralight.dll".into(), e))?;
        let appcore = unsafe { Library::new(&appcore_path) }
            .map_err(|e| Error::Load("AppCore.dll".into(), e))?;

        unsafe {
            Ok(Self {
                ul_create_config: sym!(ultralight, "ulCreateConfig\0", unsafe extern "C" fn() -> ULConfig),
                ul_destroy_config: sym!(ultralight, "ulDestroyConfig\0", unsafe extern "C" fn(ULConfig)),
                ul_config_set_memory_cache_size: sym!(ultralight, "ulConfigSetMemoryCacheSize\0", unsafe extern "C" fn(ULConfig, c_uint)),
                ul_config_set_min_large_heap_size: sym!(ultralight, "ulConfigSetMinLargeHeapSize\0", unsafe extern "C" fn(ULConfig, c_uint)),
                ul_config_set_override_ram_size: sym!(ultralight, "ulConfigSetOverrideRAMSize\0", unsafe extern "C" fn(ULConfig, c_uint)),
                ul_config_set_num_renderer_threads: sym!(ultralight, "ulConfigSetNumRendererThreads\0", unsafe extern "C" fn(ULConfig, c_uint)),
                ul_config_set_recycle_delay: sym!(ultralight, "ulConfigSetRecycleDelay\0", unsafe extern "C" fn(ULConfig, c_double)),
                ul_config_set_page_cache_size: sym!(ultralight, "ulConfigSetPageCacheSize\0", unsafe extern "C" fn(ULConfig, c_uint)),
                ul_config_set_max_heap_size: sym!(ultralight, "ulConfigSetMaxHeapSize\0", unsafe extern "C" fn(ULConfig, c_uint)),
                ul_config_set_idle_gc_enabled: sym!(ultralight, "ulConfigSetIdleGCEnabled\0", unsafe extern "C" fn(ULConfig, bool)),
                ul_platform_set_file_system: sym!(ultralight, "ulPlatformSetFileSystem\0", unsafe extern "C" fn(ULFileSystem)),
                ul_enable_platform_font_loader: sym!(appcore, "ulEnablePlatformFontLoader\0", unsafe extern "C" fn()),
                ul_enable_default_logger: sym!(appcore, "ulEnableDefaultLogger\0", unsafe extern "C" fn()),
                ul_create_renderer: sym!(ultralight, "ulCreateRenderer\0", unsafe extern "C" fn(ULConfig) -> ULRenderer),
                ul_destroy_renderer: sym!(ultralight, "ulDestroyRenderer\0", unsafe extern "C" fn(ULRenderer)),
                ul_update: sym!(ultralight, "ulUpdate\0", unsafe extern "C" fn(ULRenderer)),
                ul_render: sym!(ultralight, "ulRender\0", unsafe extern "C" fn(ULRenderer)),
                ul_refresh_display: sym!(ultralight, "ulRefreshDisplay\0", unsafe extern "C" fn(ULRenderer, c_uint)),
                ul_renderer_collect_now: sym!(ultralight, "ulRendererCollectNow\0", unsafe extern "C" fn(ULRenderer)),
                ul_create_view_config: sym!(ultralight, "ulCreateViewConfig\0", unsafe extern "C" fn() -> ULViewConfig),
                ul_destroy_view_config: sym!(ultralight, "ulDestroyViewConfig\0", unsafe extern "C" fn(ULViewConfig)),
                ul_view_config_set_is_accelerated: sym!(ultralight, "ulViewConfigSetIsAccelerated\0", unsafe extern "C" fn(ULViewConfig, bool)),
                ul_view_config_set_initial_device_scale: sym!(ultralight, "ulViewConfigSetInitialDeviceScale\0", unsafe extern "C" fn(ULViewConfig, c_double)),
                ul_create_view: sym!(ultralight, "ulCreateView\0", unsafe extern "C" fn(ULRenderer, c_uint, c_uint, ULViewConfig) -> ULView),
                ul_destroy_view: sym!(ultralight, "ulDestroyView\0", unsafe extern "C" fn(ULView)),
                ul_view_load_html: sym!(ultralight, "ulViewLoadHTML\0", unsafe extern "C" fn(ULView, ULString)),
                ul_view_load_url: sym!(ultralight, "ulViewLoadURL\0", unsafe extern "C" fn(ULView, ULString)),
                ul_view_resize: sym!(ultralight, "ulViewResize\0", unsafe extern "C" fn(ULView, c_uint, c_uint)),
                ul_view_resize_with_scale: sym!(ultralight, "ulViewResizeWithScale\0", unsafe extern "C" fn(ULView, c_uint, c_uint, c_double)),
                ul_view_set_device_scale: sym!(ultralight, "ulViewSetDeviceScale\0", unsafe extern "C" fn(ULView, c_double)),
                ul_view_fire_mouse_event: sym!(ultralight, "ulViewFireMouseEvent\0", unsafe extern "C" fn(ULView, *mut c_void)),
                ul_view_fire_key_event: sym!(ultralight, "ulViewFireKeyEvent\0", unsafe extern "C" fn(ULView, *mut c_void)),
                ul_view_get_surface: sym!(ultralight, "ulViewGetSurface\0", unsafe extern "C" fn(ULView) -> ULSurface),
                ul_view_set_max_render_fps: sym!(ultralight, "ulViewSetMaxRenderFps\0", unsafe extern "C" fn(ULView, c_uint)),
                ul_bitmap_surface_get_bitmap: sym!(ultralight, "ulBitmapSurfaceGetBitmap\0", unsafe extern "C" fn(ULSurface) -> ULBitmap),
                ul_surface_get_dirty_bounds: sym!(ultralight, "ulSurfaceGetDirtyBounds\0", unsafe extern "C" fn(ULSurface) -> ULIntRect),
                ul_surface_clear_dirty_bounds: sym!(ultralight, "ulSurfaceClearDirtyBounds\0", unsafe extern "C" fn(ULSurface)),
                ul_bitmap_get_width: sym!(ultralight, "ulBitmapGetWidth\0", unsafe extern "C" fn(ULBitmap) -> c_uint),
                ul_bitmap_get_height: sym!(ultralight, "ulBitmapGetHeight\0", unsafe extern "C" fn(ULBitmap) -> c_uint),
                ul_bitmap_get_pixels: sym!(ultralight, "ulBitmapGetPixels\0", unsafe extern "C" fn(ULBitmap) -> *mut c_void),
                ul_bitmap_get_row_bytes: sym!(ultralight, "ulBitmapGetRowBytes\0", unsafe extern "C" fn(ULBitmap) -> c_uint),
                ul_create_string_utf8: sym!(ultralight, "ulCreateStringUTF8\0", unsafe extern "C" fn(*const c_char, usize) -> ULString),
                ul_destroy_string: sym!(ultralight, "ulDestroyString\0", unsafe extern "C" fn(ULString)),
                ul_create_buffer: sym!(ultralight, "ulCreateBuffer\0", unsafe extern "C" fn(*mut c_void, usize, *mut c_void, Option<ULBufferDestroy>) -> ULBuffer),
                ul_destroy_buffer: sym!(ultralight, "ulDestroyBuffer\0", unsafe extern "C" fn(ULBuffer)),
                ul_purge_memory: sym!(ultralight, "ulPurgeMemory\0", unsafe extern "C" fn()),
                ul_get_memory_usage: sym!(ultralight, "ulGetMemoryUsage\0", unsafe extern "C" fn() -> usize),
                _ultralight: ultralight,
                _appcore: appcore,
            })
        }
    }
}
