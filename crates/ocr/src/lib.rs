//! On-demand PP-OCRv5 recognition-only engine.
//!
//! The model files are not bundled: they live under `<install dir>/ocr/` and
//! are downloaded from the RustO model repository only when the user asks
//! for them in Settings, matching the Sudachi dictionary install pattern.
//! Recognition uses RustO's public `TextRecognizer` entry directly, skipping
//! text detection because the user's selected region is already the crop.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

pub const MODEL_FILE: &str = "PP-OCRv5_server_rec.mnn";
pub const DICT_FILE: &str = "ppocrv5_dict.txt";
pub const MODEL_URL: &str =
    "https://huggingface.co/byrizki/rusto-models/resolve/main/ppocrv5-server/rec.mnn";
pub const DICT_URL: &str =
    "https://huggingface.co/byrizki/rusto-models/resolve/main/ppocrv5-server/dict.txt";
/// Sum of the two published files; used only as a progress denominator.
pub const TOTAL_BYTES: u64 = 84_115_168 + 74_012;

#[derive(Debug, thiserror::Error)]
pub enum OcrError {
    #[error("ocr: {0}")]
    Message(String),
}

pub fn model_path(root: &Path) -> PathBuf {
    root.join(MODEL_FILE)
}

pub fn dict_path(root: &Path) -> PathBuf {
    root.join(DICT_FILE)
}

pub fn is_installed(root: &Path) -> bool {
    let model = model_path(root);
    let dict = dict_path(root);
    model.metadata().map(|m| m.is_file() && m.len() > 1_000_000).unwrap_or(false)
        && dict.metadata().map(|m| m.is_file() && m.len() > 10_000).unwrap_or(false)
}

pub fn remove_installed(root: &Path) -> Result<(), OcrError> {
    for name in [MODEL_FILE, DICT_FILE] {
        let path = root.join(name);
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| OcrError::Message(e.to_string()))?;
        }
    }
    for name in [".PP-OCRv5_server_rec.mnn.part", ".ppocrv5_dict.txt.part"] {
        let path = root.join(name);
        let _ = std::fs::remove_file(path);
    }
    let _ = std::fs::remove_dir(root);
    Ok(())
}

/// Download both recognition assets, streaming to `.part` files and renaming
/// only after both have completed so a half download never looks installed.
pub fn install_with_progress<F>(
    root: &Path,
    proxy: Option<&str>,
    mut on_progress: F,
) -> Result<(), OcrError>
where
    F: FnMut(u64, Option<u64>),
{
    std::fs::create_dir_all(root).map_err(|e| OcrError::Message(e.to_string()))?;
    let files = [(MODEL_FILE, MODEL_URL), (DICT_FILE, DICT_URL)];
    let mut base: u64 = 0;
    for (name, url) in files {
        let part = root.join(format!(".{name}.part"));
        let proxies: Vec<Option<&str>> = match proxy.filter(|p| !p.trim().is_empty()) {
            Some(p) => vec![Some(p), None],
            None => vec![None],
        };
        let mut last_error = None;
        let mut ok = false;
        for p in proxies {
            match download_to_file(url, p, &part, base, &mut on_progress) {
                Ok(()) => {
                    ok = true;
                    break;
                }
                Err(e) => {
                    tracing::warn!(%e, proxy = ?p, "OCR asset download attempt failed; partial file kept for resume");
                    last_error = Some(e);
                }
            }
        }
        if !ok {
            return Err(last_error.unwrap_or_else(|| OcrError::Message("download failed".into())));
        }
        let size = part.metadata().map(|m| m.len()).unwrap_or(0);
        if name == DICT_FILE && size < 10_000 {
            let _ = std::fs::remove_file(&part);
            return Err(OcrError::Message("dictionary file is too small".into()));
        }
        if name == MODEL_FILE && size < 1_000_000 {
            let _ = std::fs::remove_file(&part);
            return Err(OcrError::Message("model file is too small".into()));
        }
        base += size;
    }
    for name in [MODEL_FILE, DICT_FILE] {
        let part = root.join(format!(".{name}.part"));
        let target = root.join(name);
        replace_file(&part, &target)?;
    }
    Ok(())
}

fn replace_file(from: &Path, to: &Path) -> Result<(), OcrError> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let from_w: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
        let to_w: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
        let ok = unsafe {
            MoveFileExW(
                from_w.as_ptr(),
                to_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            return Err(OcrError::Message(format!(
                "rename failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(from, to).map_err(|e| OcrError::Message(format!("rename failed: {e}")))
    }
}

fn download_to_file<F>(
    url: &str,
    proxy: Option<&str>,
    temp: &Path,
    base: u64,
    on_progress: &mut F,
) -> Result<(), OcrError>
where
    F: FnMut(u64, Option<u64>),
{
    let mut builder = ureq::Agent::config_builder()
        .timeout_connect(Some(std::time::Duration::from_secs(15)))
        .timeout_global(Some(std::time::Duration::from_secs(600)))
        .max_redirects(10)
        .max_redirects_will_error(true);
    if let Some(p) = proxy {
        if !p.trim().is_empty() {
            let parsed = ureq::Proxy::new(p).map_err(|e| OcrError::Message(e.to_string()))?;
            builder = builder.proxy(Some(parsed));
        }
    }
    let agent = builder.build().new_agent();
    let existing = temp.metadata().map(|m| m.len()).unwrap_or(0);
    let mut req = agent.get(url).header("User-Agent", "EasyDict");
    if existing > 0 {
        req = req.header("Range", &format!("bytes={existing}-"));
    }
    let mut resp = req.call().map_err(|e| OcrError::Message(format!("{url}: {e}")))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(OcrError::Message(format!("HTTP {status}")));
    }
    let append = existing > 0 && status == 206;
    let mut reader = resp.body_mut().as_reader();
    let file = if append {
        std::fs::OpenOptions::new().append(true).open(temp)
            .map_err(|e| OcrError::Message(e.to_string()))?
    } else {
        std::fs::File::create(temp).map_err(|e| OcrError::Message(e.to_string()))?
    };
    let mut file = std::io::BufWriter::new(file);
    let mut buf = [0u8; 64 * 1024];
    let mut done: u64 = if append { existing } else { 0 };
    loop {
        let n = reader.read(&mut buf).map_err(|e| OcrError::Message(e.to_string()))?;
        if n == 0 { break; }
        file.write_all(&buf[..n]).map_err(|e| OcrError::Message(e.to_string()))?;
        done += n as u64;
        on_progress(base + done, Some(TOTAL_BYTES.max(base + done)));
    }
    file.flush().map_err(|e| OcrError::Message(e.to_string()))?;
    Ok(())
}

pub struct OcrEngine {
    recognizer: rusto::TextRecognizer,
}

impl OcrEngine {
    pub fn load(root: &Path) -> Result<Self, OcrError> {
        if !is_installed(root) {
            return Err(OcrError::Message("OCR model is not downloaded".into()));
        }
        rusto::init();
        let mut cfg = rusto::RecConfig::ppv5(model_path(root), Some(dict_path(root)));
        // PP-OCRv5 recognition input: 3x48x320. One worker keeps memory low on
        // 8 GB machines; the app only submits one selected crop at a time.
        cfg.rec_img_shape = [3, 48, 320];
        cfg.rec_batch_num = 1;
        cfg.rec_workers = Some(1);
        cfg.max_rec_workers = 1;
        let recognizer = rusto::TextRecognizer::new(cfg)
            .map_err(|e| OcrError::Message(e.to_string()))?;
        Ok(Self { recognizer })
    }

    /// Recognize a selected crop, splitting visually distinct text lines with a
    /// lightweight row-projection pass (no detection model). The PP-OCRv5
    /// recognizer is line-based: feeding a multi-line block as-is causes the
    /// line break to truncate later lines, so each band is recognized
    /// separately and the results are joined.
    pub fn recognize_rgb(
        &mut self,
        rgb: &[u8],
        width: u32,
        height: u32,
        dpi_scale: f32,
    ) -> Result<String, OcrError> {
        if width == 0 || height == 0 || rgb.len() < (width as usize * height as usize * 3) {
            return Err(OcrError::Message("invalid image".into()));
        }
        // PaddleOCR's recognition preprocessing rotates vertical crops 90°
        // counter-clockwise before recognition when height / width >= 1.5.
        // Doing it before row projection also turns vertical columns into
        // horizontal rows, in the right-to-left reading order of Japanese.
        // After rotation a narrow vertical column can become an extremely flat
        // horizontal strip. RapidOCR's preprocessing pads vertically whenever
        // height < min_height (30 px) or width / height > 8, so mirror that
        // rule here before line projection and recognition.
        let rotated = if height as u64 * 2 >= width as u64 * 3 {
            let (buf, rw, rh) = rotate_ccw_90(rgb, width, height);
            let min_h = 30u32.max((rw + 7) / 8);
            if rh < min_h {
                let extra = min_h - rh;
                let top = extra / 2;
                let bottom = extra - top;
                Some((pad_vertical(&buf, rw, rh, top, bottom), rw, min_h))
            } else {
                Some((buf, rw, rh))
            }
        } else {
            None
        };
        let (rgb, width, height) = match &rotated {
            Some((buf, w, h)) => (buf.as_slice(), *w, *h),
            None => (rgb, width, height),
        };
        let boxes = detect_line_boxes(rgb, width, height);
        if boxes.len() <= 1 {
            return self.recognize_single_line(rgb, width, height, dpi_scale);
        }
        let mut parts = Vec::new();
        for (x0, y0, x1, y1) in boxes {
            let w = x1 - x0;
            let h = y1 - y0;
            if w == 0 || h == 0 { continue; }
            let mut line = Vec::with_capacity((w * h * 3) as usize);
            for y in y0..y1 {
                let start = ((y * width + x0) * 3) as usize;
                line.extend_from_slice(&rgb[start..start + (w * 3) as usize]);
            }
            let part = self.recognize_single_line(&line, w, h, dpi_scale)?;
            let part = part.trim();
            if !part.is_empty() {
                parts.push(part.to_string());
            }
        }
        Ok(join_ocr_lines(&parts))
    }

    fn recognize_single_line(
        &mut self,
        rgb: &[u8],
        width: u32,
        height: u32,
        dpi_scale: f32,
    ) -> Result<String, OcrError> {
        let (rgb, w, h) = preprocess(rgb, width, height, dpi_scale)?;
        let mat = rusto_core::image::Mat::from_rgb8(w, h, rgb)
            .map_err(|e| OcrError::Message(e.to_string()))?;
        let out = self.recognizer.run(&[mat], false)
            .map_err(|e| OcrError::Message(e.to_string()))?;
        let raw = out.txts.into_iter().next().unwrap_or_default();
        // One light NFKC pass (half/full width unification) + whitespace
        // normalization; no dictionary correction or edit-distance matching.
        let normalized = raw.nfkc().collect::<String>();
        Ok(normalized.split_whitespace().collect::<Vec<_>>().join(" "))
    }
}

/// Rotate an RGB buffer 90° counter-clockwise: original top becomes left and
/// the original rightmost column becomes the top row. Used to turn vertical
/// text into horizontal lines before the line-based recognizer.
fn rotate_ccw_90(rgb: &[u8], width: u32, height: u32) -> (Vec<u8>, u32, u32) {
    let mut out = vec![0u8; rgb.len()];
    let new_w = height;
    let new_h = width;
    for y in 0..height {
        for x in 0..width {
            let src = ((y * width + x) * 3) as usize;
            let nx = y;
            let ny = width - 1 - x;
            let dst = ((ny * new_w + nx) * 3) as usize;
            out[dst..dst + 3].copy_from_slice(&rgb[src..src + 3]);
        }
    }
    (out, new_w, new_h)
}

/// Estimate the crop background colour from samples along its border.
fn border_background(rgb: &[u8], width: u32, height: u32) -> [u8; 3] {
    let mut samples: Vec<[u8; 3]> = Vec::new();
    let step_x = (width / 24).max(1);
    let step_y = (height / 24).max(1);
    for x in (0..width).step_by(step_x as usize) {
        for y in [0, height - 1] {
            let i = ((y * width + x) * 3) as usize;
            samples.push([rgb[i], rgb[i + 1], rgb[i + 2]]);
        }
    }
    for y in (0..height).step_by(step_y as usize) {
        for x in [0, width - 1] {
            let i = ((y * width + x) * 3) as usize;
            samples.push([rgb[i], rgb[i + 1], rgb[i + 2]]);
        }
    }
    let median = |mut values: Vec<u8>| -> u8 {
        values.sort_unstable();
        values[values.len() / 2]
    };
    [
        median(samples.iter().map(|p| p[0]).collect()),
        median(samples.iter().map(|p| p[1]).collect()),
        median(samples.iter().map(|p| p[2]).collect()),
    ]
}

/// Add top/bottom padding in the crop's background colour so a rotated line
/// does not become an extremely flat strip that the recognizer handles badly.
fn pad_vertical(rgb: &[u8], width: u32, height: u32, top: u32, bottom: u32) -> Vec<u8> {
    let bg = border_background(rgb, width, height);
    let new_h = height + top + bottom;
    let row_bytes = (width * 3) as usize;
    let mut out = vec![0u8; (width * new_h * 3) as usize];
    // Fill the whole canvas with the background colour, then copy the image.
    for chunk in out.chunks_exact_mut(3) { chunk.copy_from_slice(&bg); }
    let offset = top as usize * row_bytes;
    out[offset..offset + rgb.len()].copy_from_slice(rgb);
    out
}

/// Join recognized lines: Japanese/Chinese lines join directly, while
/// Latin-script lines get a single space so words are not glued together.
fn join_ocr_lines(parts: &[String]) -> String {
    fn is_cjk(c: char) -> bool {
        matches!(c as u32,
            0x3000..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0xAC00..=0xD7AF)
    }
    let mut out = String::new();
    for part in parts {
        let part = part.trim();
        if part.is_empty() { continue; }
        if !out.is_empty() {
            let prev = out.chars().last().unwrap_or(' ');
            let next = part.chars().next().unwrap_or(' ');
            if !is_cjk(prev) && !is_cjk(next) {
                out.push(' ');
            }
        }
        out.push_str(part);
    }
    out
}

/// Split a crop into visual text-line boxes using horizontal ink projection.
/// Returns a single full-size box when no clear multi-line structure exists.
fn detect_line_boxes(rgb: &[u8], width: u32, height: u32) -> Vec<(u32, u32, u32, u32)> {
    let full = vec![(0, 0, width, height)];
    if width < 4 || height < 8 { return full; }
    // Estimate the background colour from the crop border (works for dark
    // text on light backgrounds and light text on dark backgrounds).
    let mut samples: Vec<[u8; 3]> = Vec::new();
    let step_x = (width / 24).max(1);
    let step_y = (height / 24).max(1);
    for x in (0..width).step_by(step_x as usize) {
        for y in [0, height - 1] {
            let i = ((y * width + x) * 3) as usize;
            samples.push([rgb[i], rgb[i + 1], rgb[i + 2]]);
        }
    }
    for y in (0..height).step_by(step_y as usize) {
        for x in [0, width - 1] {
            let i = ((y * width + x) * 3) as usize;
            samples.push([rgb[i], rgb[i + 1], rgb[i + 2]]);
        }
    }
    let median = |mut values: Vec<u8>| -> u8 {
        values.sort_unstable();
        values[values.len() / 2]
    };
    let bg = [
        median(samples.iter().map(|p| p[0]).collect()),
        median(samples.iter().map(|p| p[1]).collect()),
        median(samples.iter().map(|p| p[2]).collect()),
    ];
    let is_ink = |i: usize| -> bool {
        let dr = rgb[i].abs_diff(bg[0]) as u32;
        let dg = rgb[i + 1].abs_diff(bg[1]) as u32;
        let db = rgb[i + 2].abs_diff(bg[2]) as u32;
        dr.max(dg).max(db) > 34
    };
    let mut row_counts = vec![0u32; height as usize];
    let mut max_count = 0u32;
    for y in 0..height {
        let mut count = 0u32;
        for x in 0..width {
            let i = ((y * width + x) * 3) as usize;
            if is_ink(i) { count += 1; }
        }
        row_counts[y as usize] = count;
        max_count = max_count.max(count);
    }
    if max_count < 2 { return full; }
    let row_threshold = ((max_count as f32) * 0.03).ceil().max(1.0) as u32;
    let mut bands: Vec<(u32, u32)> = Vec::new();
    let mut start: Option<u32> = None;
    for y in 0..height {
        let ink = row_counts[y as usize] >= row_threshold;
        match (ink, start) {
            (true, None) => start = Some(y),
            (false, Some(s)) => {
                bands.push((s, y));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start { bands.push((s, height)); }
    // Merge one-pixel gaps and discard tiny specks.
    let mut merged: Vec<(u32, u32)> = Vec::new();
    for (s, e) in bands {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 + 1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    merged.retain(|(s, e)| e - s >= 3);
    if merged.len() <= 1 { return full; }
    let mut boxes = Vec::new();
    for (s, e) in merged {
        let mut min_x = width;
        let mut max_x = 0u32;
        for y in s..e {
            for x in 0..width {
                let i = ((y * width + x) * 3) as usize;
                if is_ink(i) {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x + 1);
                }
            }
        }
        if min_x >= max_x { continue; }
        let pad_x = 4u32;
        let pad_y = 3u32;
        let x0 = min_x.saturating_sub(pad_x);
        let x1 = (max_x + pad_x).min(width);
        let y0 = s.saturating_sub(pad_y);
        let y1 = (e + pad_y).min(height);
        boxes.push((x0, y0, x1, y1));
    }
    if boxes.len() <= 1 { full } else { boxes }
}

/// Add a small margin, then upscale with anti-aliased Catmull-Rom sampling
/// by the current DPI scale clamped to 1.5–2.0x (as suggested for small text).
pub fn preprocess(
    rgb: &[u8],
    width: u32,
    height: u32,
    dpi_scale: f32,
) -> Result<(Vec<u8>, u32, u32), OcrError> {
    if width == 0 || height == 0 || rgb.len() < (width as usize * height as usize * 3) {
        return Err(OcrError::Message("invalid image".into()));
    }
    let src = image::RgbImage::from_raw(width, height, rgb.to_vec())
        .ok_or_else(|| OcrError::Message("invalid RGB buffer".into()))?;
    let scale = dpi_scale.clamp(1.5, 2.0);
    let mut w = ((width as f32) * scale).round().max(1.0) as u32;
    let mut h = ((height as f32) * scale).round().max(1.0) as u32;
    // Prevent an accidental full-screen crop from allocating hundreds of MB.
    const MAX_DIM: u32 = 4096;
    if w > MAX_DIM || h > MAX_DIM {
        let k = (MAX_DIM as f32 / w.max(h) as f32).min(1.0);
        w = ((w as f32) * k).round().max(1.0) as u32;
        h = ((h as f32) * k).round().max(1.0) as u32;
    }
    let resized = image::imageops::resize(&src, w, h, image::imageops::FilterType::CatmullRom);
    Ok((resized.into_raw(), w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_requires_both_files() {
        let dir = std::env::temp_dir().join(format!("easydict-ocr-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!is_installed(&dir));
        std::fs::write(dir.join(MODEL_FILE), vec![0u8; 1_000_001]).unwrap();
        assert!(!is_installed(&dir));
        std::fs::write(dir.join(DICT_FILE), vec![1u8; 10_001]).unwrap();
        assert!(is_installed(&dir));
        remove_installed(&dir).unwrap();
        assert!(!is_installed(&dir));
    }

    #[test]
    fn rotate_ccw_maps_corners() {
        // 2x3 image (width 2, height 3):
        // A B
        // C D
        // E F
        let mut rgb = Vec::new();
        for ch in [b'A', b'B', b'C', b'D', b'E', b'F'] {
            rgb.extend_from_slice(&[ch, ch, ch]);
        }
        let (out, w, h) = rotate_ccw_90(&rgb, 2, 3);
        assert_eq!((w, h), (3, 2));
        // Rotated CCW: B D F / A C E
        let text: Vec<u8> = out.chunks(3).map(|p| p[0]).collect();
        assert_eq!(text, b"BDFACE");
    }

    #[test]
    fn preprocess_scales_by_dpi() {
        let rgb = vec![255u8; 10 * 6 * 3];
        let (out, w, h) = preprocess(&rgb, 10, 6, 1.5).unwrap();
        assert_eq!((w, h), (15, 9));
        assert_eq!(out.len(), 15 * 9 * 3);
    }

    #[test]
    fn splits_and_joins_multiline_crops() {
        let (w, h) = (40u32, 32u32);
        let mut rgb = vec![255u8; (w * h * 3) as usize];
        for (y0, y1) in [(4u32, 10u32), (18, 24)] {
            for y in y0..y1 {
                for x in 3..30 {
                    let i = ((y * w + x) * 3) as usize;
                    rgb[i] = 0; rgb[i + 1] = 0; rgb[i + 2] = 0;
                }
            }
        }
        let boxes = detect_line_boxes(&rgb, w, h);
        assert_eq!(boxes.len(), 2, "expected two line boxes: {boxes:?}");
        assert!(boxes[0].1 < boxes[1].1);
        assert_eq!(join_ocr_lines(&["Hello".into(), "world".into()]), "Hello world");
        assert_eq!(join_ocr_lines(&["憧れる".into(), "人".into()]), "憧れる人");
    }
}