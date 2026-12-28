//! Renderer/View lifecycle and the 2.0 configuration knobs.

use std::path::PathBuf;

use crate::{Error, Result};

/// Configuration is applied once, before `ulCreateRenderer()`.
#[derive(Debug, Clone)]
pub struct UlConfig {
    /// SDK directory holding Ultralight.dll, AppCore.dll and resources/.
    pub sdk_dir: PathBuf,
    pub memory_cache_size: u32,
    pub min_large_heap_size: u32,
    pub override_ram_size: u32,
    pub num_renderer_threads: u32,
    pub recycle_delay_seconds: f64,
    pub max_heap_size: u32,
    pub idle_gc_enabled: bool,
    pub width: u32,
    pub height: u32,
    pub device_scale: f64,
}

impl Default for UlConfig {
    fn default() -> Self {
        Self {
            sdk_dir: PathBuf::from("sdk/bin"),
            // Defaults are 64 MiB / 32 MiB / auto / cores-1. Lower them for
            // 8 GB RAM and cap renderer threads explicitly.
            memory_cache_size: 16 * 1024 * 1024,
            min_large_heap_size: 8 * 1024 * 1024,
            override_ram_size: 512 * 1024 * 1024,
            num_renderer_threads: 1,
            recycle_delay_seconds: 4.0,
            max_heap_size: 0,
            idle_gc_enabled: true,
            width: 920,
            height: 600,
            device_scale: 1.0,
        }
    }
}

/// UI-thread-only handle. Created on first popup and destroyed after the
/// idle timeout so the SDK DLLs are not held resident.
pub struct UlHost {
    _config: UlConfig,
    // TODO(next pass): hold Rc<Sdk>, ULRenderer and ULView with a Drop chain
    // View -> Renderer -> platform state.
}

impl UlHost {
    pub fn new(config: UlConfig) -> Result<Self> {
        if !config.sdk_dir.is_dir() {
            return Err(Error::State("sdk directory is missing"));
        }
        Ok(Self { _config: config })
    }

    pub fn load_html(&mut self, _html: &str) -> Result<()> {
        // TODO(next pass): keep the previous frame until the new page is ready.
        Ok(())
    }
}
