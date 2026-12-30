#[test]
fn recognize_sample() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
    if !ocr::is_installed(&root) {
        eprintln!("testdata model missing, skipping");
        return;
    }
    let img = image::open(root.join("sample.png")).expect("open sample").to_rgb8();
    // Crop to non-white ink bbox + small margin to simulate a tight screen selection.
    let (iw, ih) = img.dimensions();
    let (mut minx, mut miny, mut maxx, mut maxy) = (iw, ih, 0u32, 0u32);
    for y in 0..ih {
        for x in 0..iw {
            let p = img.get_pixel(x, y);
            if p[0] < 128 && p[1] < 128 && p[2] < 128 {
                minx = minx.min(x); miny = miny.min(y); maxx = maxx.max(x); maxy = maxy.max(y);
            }
        }
    }
    let margin = 8;
    let x0 = minx.saturating_sub(margin);
    let y0 = miny.saturating_sub(margin);
    let x1 = (maxx + margin + 1).min(iw);
    let y1 = (maxy + margin + 1).min(ih);
    let crop = image::imageops::crop_imm(&img, x0, y0, x1 - x0, y1 - y0).to_image();
    let (w, h) = crop.dimensions();
    eprintln!("crop {w}x{h}");
    let mut engine = ocr::OcrEngine::load(&root).expect("load engine");
    for scale in [1.0f32, 1.5, 2.0] {
        let text = engine.recognize_rgb(crop.as_raw(), w, h, scale).expect("recognize");
        eprintln!("SCALE {scale}: {text:?}");
    }
    let text = engine.recognize_rgb(crop.as_raw(), w, h, 1.5).unwrap();
    assert!(text.contains("Hello"), "missing Hello: {text:?}");
}