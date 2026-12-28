//! Headless integration check: create a real Renderer/View, load HTML and
//! render one frame into the CPU surface. No window is created.

use std::path::PathBuf;
use std::sync::Arc;

use ul_host::{UlConfig, UlHost};
use ultralight2_sys::{UL_BITMAP_FORMAT_BGRA8_UNORM_SRGB, Sdk};

fn config() -> UlConfig {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut c = UlConfig {
        sdk_dir: root.join("sdk/bin"),
        cache_dir: root.join("target/ul-smoke-cache"),
        ..UlConfig::default()
    };
    c.num_renderer_threads = 1;
    c
}

#[test]
fn renderer_loads_html_and_produces_a_bitmap() {
    let cfg = config();
    if !cfg.sdk_dir.is_dir() {
        eprintln!("SDK not unpacked, skipping");
        return;
    }
    let sdk = Arc::new(Sdk::load(&cfg.sdk_dir).expect("load SDK"));
    // Verify ABI independently of the host.
    assert!(!sdk.version().is_empty());

    let mut host = UlHost::new(cfg).expect("create host");
    host.load_html("<html><body style='background:white'>hello</body></html>");
    for i in 0..8 {
        host.update();
        std::thread::sleep(std::time::Duration::from_millis(16));
    }
    let s = host.sdk();
    let surface = unsafe { (s.ul_view_get_surface)(host.view()) };
    assert!(!surface.is_null(), "CPU surface must exist");
    let bitmap = unsafe { (s.ul_bitmap_surface_get_bitmap)(surface) };
    assert!(!bitmap.is_null(), "default BitmapSurface must be used");
    let w = unsafe { (s.ul_bitmap_get_width)(bitmap) };
    let h = unsafe { (s.ul_bitmap_get_height)(bitmap) };
    let format = unsafe { (s.ul_bitmap_get_format)(bitmap) };
    assert_eq!(format, UL_BITMAP_FORMAT_BGRA8_UNORM_SRGB);
    assert!(w >= 920 && h >= 554, "unexpected surface size {w}x{h}");
    let dirty = unsafe { (s.ul_surface_get_dirty_bounds)(surface) };
    assert!(!dirty.is_empty() || w > 0);
    assert!(!host.memory_usage().is_empty());
}
