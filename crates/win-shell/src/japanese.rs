//! Sudachi dictionary manager (port of Android `JapaneseSettingsActivity`).
//!
//! The dialog is fully custom-painted through the shared [`crate::settings_ui`]
//! system so it matches the main settings window: same palette, cards, iced
//! button states, iced radio/switch geometry, picker popup and themed confirm
//! dialog. Business logic stays in the app-provided runner; the window only
//! polls progress events.

use std::ptr;
use std::sync::{Arc, Mutex};
use std::sync::mpsc::{self, Sender};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_TAB,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::i18n::strings;
use crate::settings_ui::{self as ui, ButtonKind, Palette};
use crate::window::wide;
use crate::Result;

const CLASS: &str = "EasyDictWinJapanese";
const WM_APP_JAPANESE_EVENT: u32 = 0x8000 + 19;
const ID_SOURCE: u16 = 100;
const ROW_COUNT: usize = 3;
const ROW_KEYS: [&str; ROW_COUNT] = ["small", "core", "full"];

#[derive(Debug, Clone)]
pub struct JapaneseDictRow {
    pub key: String,
    pub installed: bool,
    pub version: String,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct JapaneseSnapshot {
    pub source: String,
    pub dicts: Vec<JapaneseDictRow>,
}

#[derive(Debug, Clone)]
pub enum JapaneseJob {
    Download { key: String, update: bool },
    Delete(String),
    SetActive(String),
    SetSource(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JapaneseStage {
    Fetching,
    Downloading,
    Extracting,
}

#[derive(Debug, Clone)]
pub enum JapaneseEvent {
    Progress { key: String, stage: JapaneseStage, downloaded: u64, total: Option<u64> },
    Finished { snapshot: JapaneseSnapshot, status: String, ok: bool },
}

pub type JapaneseRunner = dyn Fn(JapaneseJob, Sender<JapaneseEvent>) + Send + Sync + 'static;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hot {
    Source,
    Radio(usize),
    Download(usize),
    Update(usize),
    Delete(usize),
    Close,
}

struct JapaneseState {
    snapshot: JapaneseSnapshot,
    runner: Arc<JapaneseRunner>,
    tx: Sender<JapaneseEvent>,
    /// Events pushed by the channel bridge thread; a posted custom message
    /// wakes the UI thread instead of polling on a 100 ms timer.
    events: Arc<Mutex<Vec<JapaneseEvent>>>,
    busy_key: Option<String>,
    stage: JapaneseStage,
    downloaded: u64,
    total: Option<u64>,
    done: bool,
    dark: bool,
    dpi: u32,
    hover: Option<Hot>,
    pressed: Option<Hot>,
    result: String,
    result_ok: bool,
    font: HFONT,
    title_font: HFONT,
    small_font: HFONT,
}

impl Drop for JapaneseState {
    fn drop(&mut self) {
        unsafe {
            for f in [self.font, self.title_font, self.small_font] {
                if !f.is_null() { DeleteObject(f as HGDIOBJ); }
            }
        }
    }
}

fn sc(v: i32, dpi: u32) -> i32 {
    crate::dpi::scale_size((v, 0), dpi).0
}

fn with_state<R>(hwnd: HWND, f: impl FnOnce(&mut JapaneseState) -> R) -> Option<R> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut JapaneseState };
    if ptr.is_null() { return None; }
    Some(f(unsafe { &mut *ptr }))
}

fn dict_label(key: &str) -> &'static str {
    let t = strings();
    match key {
        "small" => t.sudachi_dict_small,
        "core" => t.sudachi_dict_core,
        "full" => t.sudachi_dict_full,
        _ => "",
    }
}

fn download_mb(key: &str) -> &'static str {
    match key { "small" => "40.5", "core" => "73.4", "full" => "131.1", _ => "" }
}

fn extracted_mb(key: &str) -> &'static str {
    match key { "small" => "110", "core" => "193", "full" => "350", _ => "" }
}

fn fmt_size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= 1024.0 * MB {
        format!("{:.2} GB", bytes as f64 / (1024.0 * MB))
    } else {
        format!("{:.1} MB", bytes as f64 / MB)
    }
}

fn fill(pattern: &str, a: &str, b: Option<&str>) -> String {
    let out = pattern.replacen("{}", a, 1);
    match b {
        Some(b) => out.replacen("{}", b, 1),
        None => out,
    }
}

fn source_index(source: &str) -> usize {
    match source { "official" => 1, "mirror" => 2, _ => 0 }
}

fn source_keys() -> [&'static str; 3] { ["github", "official", "mirror"] }

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

fn source_card(w: i32, dpi: u32) -> RECT {
    RECT { left: sc(24, dpi), top: sc(76, dpi), right: w - sc(24, dpi), bottom: sc(132, dpi) }
}

fn source_picker_rect(w: i32, dpi: u32) -> RECT {
    let card = source_card(w, dpi);
    RECT {
        left: card.right - sc(16, dpi) - sc(226, dpi),
        top: card.top + sc(12, dpi),
        right: card.right - sc(16, dpi),
        bottom: card.top + sc(44, dpi),
    }
}

fn row_rect(i: usize, w: i32, dpi: u32) -> RECT {
    let top = sc(144, dpi) + i as i32 * sc(114, dpi);
    RECT { left: sc(24, dpi), top, right: w - sc(24, dpi), bottom: top + sc(104, dpi) }
}

fn close_rect(w: i32, h: i32, dpi: u32) -> RECT {
    RECT {
        left: w - sc(24, dpi) - sc(88, dpi),
        top: h - sc(18, dpi) - sc(32, dpi),
        right: w - sc(24, dpi),
        bottom: h - sc(18, dpi),
    }
}

fn action_rects(i: usize, w: i32, dpi: u32, installed: bool) -> (RECT, RECT, RECT) {
    let row = row_rect(i, w, dpi);
    let bw = sc(82, dpi);
    let bh = sc(32, dpi);
    let top = row.top + (row.bottom - row.top - bh) / 2;
    let right = row.right - sc(16, dpi);
    let delete = RECT { left: right - bw, top, right, bottom: top + bh };
    let update = RECT { left: delete.left - sc(8, dpi) - bw, top, right: delete.left - sc(8, dpi), bottom: top + bh };
    let download = RECT { left: right - sc(88, dpi), top, right, bottom: top + sc(32, dpi) };
    let _ = installed;
    (download, update, delete)
}

fn row_dict<'a>(st: &'a JapaneseState, i: usize) -> Option<&'a JapaneseDictRow> {
    st.snapshot.dicts.iter().find(|d| d.key == ROW_KEYS[i])
}

fn any_busy(st: &JapaneseState) -> bool { st.busy_key.is_some() }

fn hit_test(st: &JapaneseState, w: i32, h: i32, x: i32, y: i32) -> Option<Hot> {
    let dpi = st.dpi;
    let busy = st.busy_key.is_some();
    if !busy && ui::point_in(source_picker_rect(w, dpi), x, y) {
        return Some(Hot::Source);
    }
    for i in 0..ROW_COUNT {
        let row = row_dict(st, i);
        let installed = row.is_some_and(|d| d.installed);
        let row_rc = row_rect(i, w, dpi);
        let radio_rc = RECT {
            left: row_rc.left + sc(12, dpi), top: row_rc.top + sc(14, dpi),
            right: row_rc.left + sc(44, dpi), bottom: row_rc.top + sc(46, dpi),
        };
        if installed && !busy && ui::point_in(radio_rc, x, y) {
            return Some(Hot::Radio(i));
        }
        if busy {
            if st.busy_key.as_deref() == Some(ROW_KEYS[i]) { continue; }
        } else if installed {
            let (_, update, delete) = action_rects(i, w, dpi, installed);
            if ui::point_in(update, x, y) { return Some(Hot::Update(i)); }
            if ui::point_in(delete, x, y) { return Some(Hot::Delete(i)); }
        } else {
            let (download, _, _) = action_rects(i, w, dpi, installed);
            if ui::point_in(download, x, y) { return Some(Hot::Download(i)); }
        }
    }
    if ui::point_in(close_rect(w, h, dpi), x, y) {
        return Some(Hot::Close);
    }
    None
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

unsafe fn draw_radio(hdc: HDC, cx: i32, cy: i32, r: i32, active: bool, enabled: bool, p: &Palette) {
    unsafe {
        let border = if !enabled { p.card_border } else if active { p.primary } else { p.input_border };
        let brush = CreateSolidBrush(p.card_bg);
        let pen = CreatePen(PS_SOLID, 1, border);
        let old_b = SelectObject(hdc, brush);
        let old_p = SelectObject(hdc, pen);
        Ellipse(hdc, cx - r, cy - r, cx + r, cy + r);
        SelectObject(hdc, old_p);
        SelectObject(hdc, old_b);
        DeleteObject(brush);
        DeleteObject(pen);
        if active && enabled {
            let b2 = CreateSolidBrush(p.primary);
            let ob = SelectObject(hdc, b2);
            let op = SelectObject(hdc, GetStockObject(NULL_PEN));
            Ellipse(hdc, cx - r / 2, cy - r / 2, cx + r / 2, cy + r / 2);
            SelectObject(hdc, op);
            SelectObject(hdc, ob);
            DeleteObject(b2);
        }
    }
}

unsafe fn draw_picker_box(hdc: HDC, rc: RECT, text: &str, p: &Palette, font: HFONT, hovered: bool, disabled: bool) {
    unsafe {
        let bg = if disabled { p.input_bg_disabled } else { p.input_bg };
        let border = if disabled { p.card_border } else if hovered { p.primary } else { p.input_border };
        ui::round_rect(hdc, rc.left, rc.top, rc.right, rc.bottom, (rc.bottom - rc.top) / 7, Some(bg), Some((1, border)));
        let chev = RECT { left: rc.right - (rc.bottom - rc.top), top: rc.top, right: rc.right, bottom: rc.bottom };
        ui::draw_chevron(hdc, chev, p.muted, true);
        let mut tr = rc;
        tr.left += (rc.bottom - rc.top) / 3;
        tr.right -= (rc.bottom - rc.top) / 2;
        ui::draw_text(hdc, text, tr, if disabled { p.muted } else { p.text }, font,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
    }
}

unsafe fn paint(hwnd: HWND) {
    unsafe {
        let Some((snapshot, busy_key, stage, downloaded, total, dark, dpi, hover, pressed, result, result_ok, font, title_font, small_font)) =
            with_state(hwnd, |st| (
                st.snapshot.clone(), st.busy_key.clone(), st.stage, st.downloaded, st.total,
                st.dark, st.dpi, st.hover, st.pressed, st.result.clone(), st.result_ok,
                st.font, st.title_font, st.small_font,
            )) else { return; };
        let p = Palette::new(dark);
        let t = strings();
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let w = rc.right;
        let h = rc.bottom;
        let mem = CreateCompatibleDC(hdc);
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old_bmp = SelectObject(mem, bmp);
        let bg = CreateSolidBrush(p.window_bg);
        FillRect(mem, &rc, bg);
        DeleteObject(bg);

        // Header.
        let title_rc = RECT { left: sc(24, dpi), top: sc(16, dpi), right: w - sc(24, dpi), bottom: sc(44, dpi) };
        ui::draw_text(mem, t.japanese_settings, title_rc, p.text, title_font,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
        let sub_rc = RECT { left: sc(24, dpi), top: sc(44, dpi), right: w - sc(24, dpi), bottom: sc(64, dpi) };
        ui::draw_text(mem, t.sudachi_dict_section, sub_rc, p.muted, small_font,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);

        // Source card.
        let card = source_card(w, dpi);
        ui::draw_card(mem, card, &p, sc(10, dpi));
        let mut label_rc = card;
        label_rc.left += sc(16, dpi);
        label_rc.right = source_picker_rect(w, dpi).left - sc(10, dpi);
        ui::draw_text(mem, t.sudachi_download_source, label_rc, p.text, font,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
        let labels = [t.sudachi_source_github, t.sudachi_source_official, t.sudachi_source_mirror];
        let si = source_index(&snapshot.source);
        draw_picker_box(mem, source_picker_rect(w, dpi), labels.get(si).copied().unwrap_or(""), &p, font,
            hover == Some(Hot::Source), busy_key.is_some());

        // Dictionary rows.
        let busy_any = busy_key.is_some();
        for i in 0..ROW_COUNT {
            let key = ROW_KEYS[i];
            let row_opt = row_dict_from(&snapshot, i);
            let installed = row_opt.is_some_and(|d| d.installed);
            let active = row_opt.is_some_and(|d| d.active);
            let version = row_opt.map(|d| d.version.clone()).unwrap_or_default();
            let busy = busy_key.as_deref() == Some(key);
            let r = row_rect(i, w, dpi);
            let border_primary = active && installed;
            ui::round_rect(mem, r.left, r.top, r.right, r.bottom, sc(10, dpi),
                Some(p.card_bg), Some((1, if border_primary { p.primary } else { p.card_border })));

            // Radio.
            draw_radio(mem, r.left + sc(28, dpi), r.top + sc(30, dpi), sc(9, dpi),
                active && installed, installed && !busy_any, &p);

            // Title + meta.
            let (download_r, update_r, delete_r) = action_rects(i, w, dpi, installed);
            let actions_left = if busy { r.right - sc(16, dpi) } else if installed { update_r.left } else { download_r.left };
            let size_text = if installed { extracted_mb(key) } else { download_mb(key) };
            let title = format!("{} · {} MB", dict_label(key), size_text);
            let mut tr = RECT { left: r.left + sc(48, dpi), top: r.top + sc(10, dpi), right: actions_left - sc(10, dpi), bottom: r.top + sc(34, dpi) };
            ui::draw_text(mem, &title, tr, p.text, font,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);

            let status = if busy {
                match stage {
                    JapaneseStage::Fetching => t.sudachi_status_getting_version.to_string(),
                    JapaneseStage::Downloading => match total {
                        Some(total) if total > 0 => fill(t.sudachi_status_downloading, &fmt_size(downloaded), Some(&fmt_size(total))),
                        _ => fill(t.sudachi_status_downloading_unknown, &fmt_size(downloaded), None),
                    },
                    JapaneseStage::Extracting => t.sudachi_status_unpacking.to_string(),
                }
            } else if installed {
                fill(t.sudachi_version, &version, None)
            } else {
                t.sudachi_status_not_installed.to_string()
            };
            let mut sr = RECT { left: r.left + sc(48, dpi), top: r.top + sc(38, dpi), right: if busy { r.right - sc(16, dpi) } else if installed { update_r.left - sc(10, dpi) } else { download_r.left - sc(10, dpi) }, bottom: r.top + sc(62, dpi) };
            let status_color = if installed && !busy { p.primary } else { p.muted };
            ui::draw_text(mem, &status, sr, status_color, small_font,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);

            if busy {
                let progress = RECT {
                    left: r.left + sc(48, dpi), top: r.top + sc(76, dpi),
                    right: r.right - sc(16, dpi), bottom: r.top + sc(84, dpi),
                };
                let frac = if stage == JapaneseStage::Downloading {
                    total.filter(|t| *t > 0).map(|t| downloaded.min(t) as f32 / t as f32)
                } else { None };
                ui::draw_progress(mem, progress, frac, &p);
            } else if installed {
                let uh = hover == Some(Hot::Update(i));
                let dh = hover == Some(Hot::Delete(i));
                let up = pressed == Some(Hot::Update(i));
                let dp = pressed == Some(Hot::Delete(i));
                ui::draw_button(mem, update_r, t.sudachi_action_update, &p, font,
                    uh, up, false, busy_any, ButtonKind::Secondary);
                ui::draw_button(mem, delete_r, t.sudachi_action_delete, &p, font,
                    dh, dp, false, busy_any, ButtonKind::Danger);
            } else {
                let bh = hover == Some(Hot::Download(i));
                let bp = pressed == Some(Hot::Download(i));
                ui::draw_button(mem, download_r, t.sudachi_action_download, &p, font,
                    bh, bp, false, busy_any, ButtonKind::Primary);
            }
        }

        // Result text.
        let close = close_rect(w, h, dpi);
        let res_rc = RECT {
            left: sc(24, dpi), top: sc(500, dpi),
            right: close.left - sc(16, dpi), bottom: close.bottom,
        };
        if !result.is_empty() {
            ui::draw_text(mem, &result, res_rc, if result_ok { p.muted } else { p.danger }, small_font,
                DT_LEFT | DT_VCENTER | DT_WORDBREAK | DT_NOPREFIX);
        }
        ui::draw_button(mem, close, t.btn_close, &p, font,
            hover == Some(Hot::Close), pressed == Some(Hot::Close), false, false, ButtonKind::Secondary);

        BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        DeleteObject(bmp);
        DeleteDC(mem);
        EndPaint(hwnd, &ps);
    }
}

fn row_dict_from<'a>(snapshot: &'a JapaneseSnapshot, i: usize) -> Option<&'a JapaneseDictRow> {
    snapshot.dicts.iter().find(|d| d.key == ROW_KEYS[i])
}

// ---------------------------------------------------------------------------
// Jobs & events
// ---------------------------------------------------------------------------

fn dispatch_job(hwnd: HWND, job: JapaneseJob, key: Option<String>) {
    let sender = with_state(hwnd, |st| {
        if st.busy_key.is_some() {
            st.result = strings().sudachi_download_busy.to_string();
            st.result_ok = false;
            return None;
        }
        st.busy_key = key.clone();
        st.stage = JapaneseStage::Fetching;
        st.downloaded = 0;
        st.total = None;
        st.result.clear();
        st.result_ok = true;
        Some((Arc::clone(&st.runner), st.tx.clone()))
    }).flatten();
    unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
    if let Some((runner, tx)) = sender {
        runner(job, tx);
    }
}

fn keyboard_hots(st: &JapaneseState) -> Vec<Hot> {
    let mut list = Vec::new();
    if !any_busy(st) {
        list.push(Hot::Source);
        for i in 0..ROW_COUNT {
            let installed = row_dict(st, i).is_some_and(|d| d.installed);
            if installed {
                list.push(Hot::Radio(i));
                list.push(Hot::Update(i));
                list.push(Hot::Delete(i));
            } else {
                list.push(Hot::Download(i));
            }
        }
    }
    list.push(Hot::Close);
    list
}

fn poll_events(hwnd: HWND) {
    let events: Vec<JapaneseEvent> = with_state(hwnd, |st| {
        let mut q = st.events.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *q)
    }).unwrap_or_default();
    if events.is_empty() { return; }
    with_state(hwnd, |st| {
        for event in events {
            match event {
                JapaneseEvent::Progress { key, stage, downloaded, total } => {
                    if st.busy_key.as_deref() == Some(key.as_str()) {
                        st.stage = stage;
                        st.downloaded = downloaded;
                        st.total = total;
                    }
                }
                JapaneseEvent::Finished { snapshot, status, ok } => {
                    st.snapshot = snapshot;
                    st.busy_key = None;
                    st.result = status;
                    st.result_ok = ok;
                }
            }
        }
    });
    unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
}

fn activate_hot(hwnd: HWND, hot: Hot) {
    let t = strings();
    match hot {
        Hot::Close => {
            with_state(hwnd, |st| st.done = true);
            unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
        }
        Hot::Source => {
            let info = with_state(hwnd, |st| {
                if st.busy_key.is_some() { return None; }
                let mut rc: RECT = unsafe { std::mem::zeroed() };
                unsafe { GetClientRect(hwnd, &mut rc) };
                let mut anchor = source_picker_rect(rc.right, st.dpi);
                let mut tl = POINT { x: anchor.left, y: anchor.top };
                let mut br = POINT { x: anchor.right, y: anchor.bottom };
                unsafe { MapWindowPoints(hwnd, ptr::null_mut(), &mut tl as *mut POINT, 1); MapWindowPoints(hwnd, ptr::null_mut(), &mut br as *mut POINT, 1); }
                anchor.left = tl.x; anchor.top = tl.y; anchor.right = br.x; anchor.bottom = br.y;
                Some((anchor, source_index(&st.snapshot.source), st.dark))
            }).flatten();
            if let Some((anchor, selected, dark)) = info {
                let labels = vec![t.sudachi_source_github.to_string(), t.sudachi_source_official.to_string(), t.sudachi_source_mirror.to_string()];
                ui::open_picker(hwnd, ID_SOURCE, anchor, labels, selected, dark);
            }
        }
        Hot::Radio(i) => {
            let installed = with_state(hwnd, |st| row_dict(st, i).is_some_and(|d| d.installed)).unwrap_or(false);
            if installed {
                dispatch_job(hwnd, JapaneseJob::SetActive(ROW_KEYS[i].to_string()), Some("_job".to_string()));
            }
        }
        Hot::Download(i) => {
            if i < ROW_COUNT {
                dispatch_job(hwnd, JapaneseJob::Download { key: ROW_KEYS[i].to_string(), update: false }, Some(ROW_KEYS[i].to_string()));
            }
        }
        Hot::Update(i) => {
            if i < ROW_COUNT {
                dispatch_job(hwnd, JapaneseJob::Download { key: ROW_KEYS[i].to_string(), update: true }, Some(ROW_KEYS[i].to_string()));
            }
        }
        Hot::Delete(i) => {
            if i >= ROW_COUNT { return; }
            let key = ROW_KEYS[i];
            let (installed, dark) = with_state(hwnd, |st| (row_dict(st, i).is_some_and(|d| d.installed), st.dark)).unwrap_or((false, false));
            if !installed { return; }
            let message = fill(t.sudachi_delete_message, dict_label(key), Some(extracted_mb(key)));
            if ui::message_dialog(hwnd, t.sudachi_delete_title, &message, dark, true) {
                dispatch_job(hwnd, JapaneseJob::Delete(key.to_string()), Some("_job".to_string()));
            }
        }
    }
}

fn register_class(instance: HINSTANCE) -> Result<()> {
    let class = wide(CLASS);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        // No CS_DROPSHADOW: it adds the legacy hard right/bottom offset
        // shadow lines. A captioned DWM window already receives the modern
        // soft system shadow, matching iced's native decorated window.
        style: 0,
        lpfnWndProc: Some(wndproc),
        cbClsExtra: 0, cbWndExtra: 0, hInstance: instance,
        hIcon: crate::icon::app_icon(),
        hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class.as_ptr(),
        hIconSm: crate::icon::app_icon(),
    };
    if unsafe { RegisterClassExW(&wc) } == 0 && unsafe { GetLastError() } != 1410 {
        return Err(crate::Error::Win32("RegisterClassExW(japanese) failed"));
    }
    Ok(())
}

/// Show the modal Sudachi dictionary manager. Returns after the window closes.
pub fn show_japanese_settings(
    parent: HWND,
    snapshot: JapaneseSnapshot,
    runner: Arc<JapaneseRunner>,
) -> Result<()> {
    let dpi = crate::dpi::for_window(parent);
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    register_class(instance)?;
    let hwnd = unsafe {
        ui::create_modal_window(parent, CLASS, strings().japanese_settings, sc(680, dpi), sc(650, dpi))
    };
    if hwnd.is_null() { return Err(crate::Error::Win32("CreateWindowExW(japanese) failed")); }
    let dark = crate::settings_dark();
    let font = ui::create_font(sc(13, dpi), FW_NORMAL as i32);
    let title_font = ui::create_font(sc(20, dpi), FW_SEMIBOLD as i32);
    let small_font = ui::create_font(sc(12, dpi), FW_NORMAL as i32);
    let (tx, rx) = mpsc::channel();
    let events: Arc<Mutex<Vec<JapaneseEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let queue = Arc::clone(&events);
    let hwnd_usize = hwnd as usize;
    std::thread::spawn(move || {
        while let Ok(ev) = rx.recv() {
            let hwnd = hwnd_usize as HWND;
            if unsafe { IsWindow(hwnd) } == 0 { break; }
            if let Ok(mut q) = queue.lock() { q.push(ev); }
            if unsafe { PostMessageW(hwnd, WM_APP_JAPANESE_EVENT, 0, 0) } == 0 { break; }
        }
    });
    let state = Box::new(JapaneseState {
        snapshot, runner, tx, events,
        busy_key: None, stage: JapaneseStage::Fetching, downloaded: 0, total: None,
        done: false, dark, dpi, hover: None, pressed: None,
        result: String::new(), result_ok: true,
        font, title_font, small_font,
    });
    let raw = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        ui::show_modal_window(parent, hwnd, hwnd);
    }
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let ret = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
        if ret <= 0 { break; }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if with_state(hwnd, |st| st.done).unwrap_or(true) { break; }
    }
    unsafe {
        ui::close_modal_window(parent, hwnd);
        drop(Box::from_raw(raw));
    }
    Ok(())
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match std::panic::catch_unwind(|| unsafe { dispatch(hwnd, msg, wparam, lparam) }) {
        Ok(result) => result,
        Err(payload) => { crate::log_panic("japanese_wndproc", payload); 0 }
    }
}

unsafe fn dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => 1,
            WM_PAINT => { paint(hwnd); 0 }
            WM_APP_JAPANESE_EVENT => { poll_events(hwnd); 0 }
            WM_KEYDOWN => {
                match wparam as u16 {
                    VK_ESCAPE => {
                        with_state(hwnd, |st| st.done = true);
                        PostMessageW(hwnd, WM_NULL, 0, 0);
                        0
                    }
                    VK_RETURN => {
                        let target = with_state(hwnd, |st| st.hover).flatten().unwrap_or(Hot::Close);
                        activate_hot(hwnd, target);
                        0
                    }
                    VK_TAB => {
                        let shift = (GetKeyState(VK_SHIFT as i32) as u16 & 0x8000) != 0;
                        let changed = with_state(hwnd, |st| {
                            let list = keyboard_hots(st);
                            if list.is_empty() { return false; }
                            let next = match (st.hover.and_then(|h| list.iter().position(|&x| x == h)), shift) {
                                (None, false) => 0,
                                (None, true) => list.len() - 1,
                                (Some(i), false) => (i + 1) % list.len(),
                                (Some(i), true) => (i + list.len() - 1) % list.len(),
                            };
                            let target = Some(list[next]);
                            if st.hover != target { st.hover = target; true } else { false }
                        }).unwrap_or(false);
                        if changed { InvalidateRect(hwnd, ptr::null(), 0); }
                        0
                    }
                    _ => DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            ui::WM_APP_PICKER_RESULT => {
                let id = wparam as u16;
                let index = lparam as usize;
                if id == ID_SOURCE && index < source_keys().len() {
                    let key = source_keys()[index];
                    let (current, busy) = with_state(hwnd, |st| (st.snapshot.source.clone(), st.busy_key.is_some())).unwrap_or((String::new(), true));
                    if !busy && current != key {
                        with_state(hwnd, |st| st.snapshot.source = key.to_string());
                        dispatch_job(hwnd, JapaneseJob::SetSource(key.to_string()), Some("_job".to_string()));
                    }
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
                0
            }
            WM_MOUSEMOVE => {
                let x = crate::loword_lparam(lparam) as i16 as i32;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let hit = with_state(hwnd, |st| hit_test(st, rc.right, rc.bottom, x, y)).flatten();
                let changed = with_state(hwnd, |st| {
                    if hit.is_some() && st.hover != hit { st.hover = hit; true }
                    else if hit.is_none() && st.hover.is_some() { st.hover = None; true }
                    else { false }
                }).unwrap_or(false);
                if changed { InvalidateRect(hwnd, ptr::null(), 0); }
                let mut tme: TRACKMOUSEEVENT = std::mem::zeroed();
                tme.cbSize = std::mem::size_of::<TRACKMOUSEEVENT>() as u32;
                tme.dwFlags = TME_LEAVE;
                tme.hwndTrack = hwnd;
                TrackMouseEvent(&mut tme);
                0
            }
            WM_MOUSELEAVE => {
                let changed = with_state(hwnd, |st| {
                    if st.hover.take().is_some() { true } else { false }
                }).unwrap_or(false);
                if changed { InvalidateRect(hwnd, ptr::null(), 0); }
                0
            }
            WM_LBUTTONDOWN => {
                let x = crate::loword_lparam(lparam) as i16 as i32;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let hit = with_state(hwnd, |st| hit_test(st, rc.right, rc.bottom, x, y)).flatten();
                with_state(hwnd, |st| st.pressed = hit);
                InvalidateRect(hwnd, ptr::null(), 0);
                0
            }
            WM_LBUTTONUP => {
                let x = crate::loword_lparam(lparam) as i16 as i32;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let (hit, pressed) = with_state(hwnd, |st| {
                    let hit = hit_test(st, rc.right, rc.bottom, x, y);
                    (hit, st.pressed.take())
                }).unwrap_or((None, None));
                if hit.is_some() && hit == pressed {
                    activate_hot(hwnd, hit.unwrap());
                }
                InvalidateRect(hwnd, ptr::null(), 0);
                0
            }
            WM_SETCURSOR => {
                if (lparam & 0xFFFF) as u32 == HTCLIENT {
                    let hover = with_state(hwnd, |st| st.hover).flatten();
                    if hover.is_some() {
                        SetCursor(LoadCursorW(ptr::null_mut(), IDC_HAND));
                        return 1;
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CLOSE => {
                with_state(hwnd, |st| st.done = true);
                PostMessageW(hwnd, WM_NULL, 0, 0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
