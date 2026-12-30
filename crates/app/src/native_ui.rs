//! Native GDI chrome for the main window and non-dictionary states.
//!
//! Best-practice basis: Windows 11 Fluent layout (14 px body type, compact
//! 32–34 px list rows, 40 px hit targets), native `TrackPopupMenu` context
//! menus, and a Win32 splitter pattern (drag capture + `IDC_SIZEWE` cursor).
//! Ultralight is only instantiated/blitted when a matched dictionary entry
//! actually returned HTML/CSS/JS.


use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;

use win_shell::{sidebar_width_px, splitter_width_px, topbar_height_px, Theme};

use super::{AppSink, MainTab, OnlinePhase};


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SidebarHit {
    Tab(MainTab),
    Row(usize),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct SidebarMetrics {
    pub sidebar_w: i32,
    pub splitter_w: i32,
    pub row_h: i32,
    pub tabs: [(i32, i32, i32, i32); 2],
    pub list: (i32, i32, i32, i32),
}

pub(super) fn scale(dpi: u32, dip: i32) -> i32 {
    win_shell::scale_dip(dip.max(0), dpi)
}

pub(super) fn sidebar_metrics(st: &AppSink, client_w: i32) -> SidebarMetrics {
    let dpi = st.dpi;
    let splitter_w = splitter_width_px(dpi);
    // Fixed design-C sidebar width (no resize); no extra clamp so the
    // sidebar/content proportion always matches the mockup.
    let sidebar_w = sidebar_width_px(0, dpi);
    let search = win_shell::main_search_rect(st.config.main_sidebar_width, dpi);
    // Design C (mist-blue cards): 14px side padding, 8px gap between floating
    // capsule tabs, 36px tabs and 42px list rows inside the card.
    let pad = scale(dpi, 14);
    let gap = scale(dpi, 8);
    let tabs_top = search.3 + scale(dpi, 13);
    let tabs_h = scale(dpi, 36);
    let half = (sidebar_w - pad * 2 - gap).max(0) / 2;
    let tabs = [
        (pad, tabs_top, pad + half, tabs_top + tabs_h),
        (pad + half + gap, tabs_top, sidebar_w - pad, tabs_top + tabs_h),
    ];
    let card_pad = scale(dpi, 12);
    let list_top = tabs_top + tabs_h + scale(dpi, 12);
    let list = (card_pad, list_top, sidebar_w - card_pad, 0);
    SidebarMetrics {
        sidebar_w,
        splitter_w,
        row_h: scale(dpi, 42),
        tabs,
        list,
    }
}

pub(super) fn sidebar_list_rect(st: &AppSink, client_w: i32, client_h: i32) -> (i32, i32, i32, i32) {
    let mut m = sidebar_metrics(st, client_w);
    m.list.3 = (client_h - scale(st.dpi, 46)).max(m.list.1);
    m.list
}

/// Cached `(word, lookup count)` rows for the active sidebar tab.
pub(super) fn sidebar_entries(st: &mut AppSink) -> Vec<(String, i64)> {
    if !st.sidebar_cache_dirty && st.sidebar_cache_tab == Some(st.main_tab) {
        return st.sidebar_cache.clone();
    }
    let history = st.db.history_entries(300).unwrap_or_default();
    let favorites = st.db.favorite_entries(500).unwrap_or_default();
    st.sidebar_history_count = history.len();
    st.sidebar_favorite_count = favorites.len();
    let entries: Vec<(String, i64)> = match st.main_tab {
        MainTab::History => history.into_iter().map(|e| (e.word, e.count)).collect(),
        MainTab::Favorites => favorites.into_iter().map(|e| (e.word, e.count)).collect(),
    };
    st.sidebar_cache_tab = Some(st.main_tab);
    st.sidebar_cache_dirty = false;
    st.sidebar_cache = entries.clone();
    entries
}

pub(super) fn clamp_sidebar_scroll(st: &mut AppSink, client_w: i32, client_h: i32) {
    let m = sidebar_metrics(st, client_w);
    let list = sidebar_list_rect(st, client_w, client_h);
    let row_h = m.row_h.max(1);
    let count = sidebar_entries(st).len() as i32;
    let content = count * row_h + scale(st.dpi, 8);
    let max_scroll = (content - (list.3 - list.1)).max(0);
    st.sidebar_scroll = st.sidebar_scroll.clamp(0, max_scroll);
}

pub(super) fn hit_sidebar(st: &mut AppSink, client_w: i32, client_h: i32, x: i32, y: i32) -> Option<SidebarHit> {
    let m = sidebar_metrics(st, client_w);
    if y < topbar_height_px(st.dpi) || x < 0 || x >= m.sidebar_w {
        return None;
    }
    for (index, tab) in m.tabs.iter().enumerate() {
        if x >= tab.0 && x < tab.2 && y >= tab.1 && y < tab.3 {
            return Some(SidebarHit::Tab(if index == 0 { MainTab::History } else { MainTab::Favorites }));
        }
    }
    let list = sidebar_list_rect(st, client_w, client_h);
    if x >= list.0 && x < list.2 && y >= list.1 && y < list.3 {
        let rel = y - list.1 + st.sidebar_scroll;
        if rel >= 0 {
            let index = (rel / m.row_h) as usize;
            if index < sidebar_entries(st).len() {
                return Some(SidebarHit::Row(index));
            }
        }
    }
    None
}

pub(super) fn in_sidebar(st: &AppSink, client_w: i32, x: i32, y: i32) -> bool {
    let m = sidebar_metrics(st, client_w);
    y >= topbar_height_px(st.dpi) && x >= 0 && x < m.sidebar_w
}

struct Colors {
    card: u32,
    text: u32,
    secondary: u32,
    hover: u32,
    accent: u32,
    divider: u32,
    head_bg: u32,
    head_text: u32,
    head_border: u32,
    content_bg: u32,
    // Design C — mist-blue sidebar palette.
    side_top: u32,
    side_bottom: u32,
    side_card: u32,
    side_shadow: u32,
    side_border: u32,
    side_search: u32,
    side_search_border: u32,
    side_accent_from: u32,
    side_accent_to: u32,
    side_tab_bg: u32,
    side_tab_border: u32,
    side_tab_active_bg: u32,
    side_tab_active_border: u32,
    side_tab_text: u32,
    side_tab_active_text: u32,
    side_badge_bg: u32,
    side_badge_text: u32,
    side_badge_active_bg: u32,
    side_badge_active_text: u32,
    side_hover: u32,
    side_sel_from: u32,
    side_sel_to: u32,
    side_sel_text: u32,
    side_meta: u32,
    side_sel_meta: u32,
    side_sep: u32,
    side_footer: u32,
    side_thumb: u32,
}

fn colors(theme: Theme) -> Colors {
    let dark = theme.is_dark();
    if dark {
        Colors {
            card: rgb(0x1A202B), text: rgb(0xE7EDF6), secondary: rgb(0x8C9BB0),
            hover: rgb(0x243045), accent: rgb(0x6E9BFF), divider: rgb(0x2A3648),
            head_bg: rgb(0x1A2332), head_text: rgb(0xC4D0E2), head_border: rgb(0x263449),
            content_bg: rgb(0x10151D),
            side_top: rgb(0x151B26), side_bottom: rgb(0x1B2230),
            side_card: rgb(0x1E2532), side_shadow: rgb(0x10141B), side_border: rgb(0x2B374A),
            side_search: rgb(0x1B212B), side_search_border: rgb(0x2A3342),
            side_accent_from: rgb(0x6E9BFF), side_accent_to: rgb(0x9CBAFF),
            side_tab_bg: rgb(0x1A212C), side_tab_border: rgb(0x2A3546),
            side_tab_active_bg: rgb(0x2A3548), side_tab_active_border: rgb(0x3A4C6A),
            side_tab_text: rgb(0x8391A6), side_tab_active_text: rgb(0xDCE8FF),
            side_badge_bg: rgb(0x222C3C), side_badge_text: rgb(0x7E8FA6),
            side_badge_active_bg: rgb(0x344665), side_badge_active_text: rgb(0xBFD4FF),
            side_hover: rgb(0x222C3E), side_sel_from: rgb(0x243554), side_sel_to: rgb(0x1E2A3E),
            side_sel_text: rgb(0xEEF5FF), side_meta: rgb(0x7C8DA4), side_sel_meta: rgb(0x9DB6DD),
            side_sep: rgb(0x283242), side_footer: rgb(0x6F7C8F), side_thumb: rgb(0x3A4A63),
        }
    } else {
        Colors {
            card: rgb(0xFFFFFF), text: rgb(0x1D2634), secondary: rgb(0x7A8BA1),
            hover: rgb(0xF3F8FE), accent: rgb(0x4C84F4), divider: rgb(0xDFE8F2),
            head_bg: rgb(0xEEF4FB), head_text: rgb(0x3A4B63), head_border: rgb(0xE3ECF6),
            content_bg: rgb(0xFFFFFF),
            side_top: rgb(0xEAF2FA), side_bottom: rgb(0xF7FAFD),
            side_card: rgb(0xFDFEFF), side_shadow: rgb(0xDCE8F5), side_border: rgb(0xE3ECF6),
            side_search: rgb(0xFFFFFF), side_search_border: rgb(0xE4ECF5),
            side_accent_from: rgb(0x4C84F4), side_accent_to: rgb(0x8BB1FB),
            side_tab_bg: rgb(0xF3F8FD), side_tab_border: rgb(0xD3DFEF),
            side_tab_active_bg: rgb(0xFFFFFF), side_tab_active_border: rgb(0xD7E4F5),
            side_tab_text: rgb(0x6F8096), side_tab_active_text: rgb(0x2459C7),
            side_badge_bg: rgb(0xE4ECF5), side_badge_text: rgb(0x71839A),
            side_badge_active_bg: rgb(0xEAF2FF), side_badge_active_text: rgb(0x3E70D8),
            side_hover: rgb(0xF3F8FE), side_sel_from: rgb(0xEAF3FF), side_sel_to: rgb(0xF8FBFF),
            side_sel_text: rgb(0x1E54C4), side_meta: rgb(0xA6B4C4), side_sel_meta: rgb(0x7D9AD0),
            side_sep: rgb(0xF0F5FA), side_footer: rgb(0x8A9BB0), side_thumb: rgb(0xC7D7EB),
        }
    }
}

fn lerp_color(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |shift: u32| -> u32 {
        let x = ((a >> shift) & 0xFF) as f32;
        let y = ((b >> shift) & 0xFF) as f32;
        ((x + (y - x) * t).round() as u32 & 0xFF) << shift
    };
    ch(0) | ch(8) | ch(16)
}

unsafe fn fill(hdc: HDC, rect: (i32, i32, i32, i32), color: u32) {
    let r = RECT { left: rect.0, top: rect.1, right: rect.2, bottom: rect.3 };
    let brush = unsafe { CreateSolidBrush(color) };
    if !brush.is_null() {
        unsafe { FillRect(hdc, &r, brush); DeleteObject(brush) };
    }
}

struct FontGuard {
    hdc: HDC,
    hfont: HFONT,
    old: HGDIOBJ,
}

impl FontGuard {
    fn new(hdc: HDC, dpi: u32, px: i32, weight: i32, face: &str) -> Option<Self> {
        let height = scale(dpi, px).max(8);
        let mut lf: LOGFONTW = unsafe { std::mem::zeroed() };
        lf.lfHeight = -height;
        lf.lfWeight = weight;
        lf.lfCharSet = DEFAULT_CHARSET;
        lf.lfQuality = CLEARTYPE_QUALITY;
        lf.lfPitchAndFamily = DEFAULT_PITCH | FF_SWISS;
        let w = crate::to_wide(face);
        for (dst, src) in lf.lfFaceName.iter_mut().zip(w.iter()) {
            *dst = *src;
        }
        let font = unsafe { CreateFontIndirectW(&lf) };
        if font.is_null() { return None; }
        let old = unsafe { SelectObject(hdc, font) };
        Some(Self { hdc, hfont: font, old })
    }
}

impl Drop for FontGuard {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.hdc, self.old);
            DeleteObject(self.hfont);
        }
    }
}

unsafe fn text(hdc: HDC, s: &str, mut rect: RECT, color: u32, flags: u32) -> i32 {
    unsafe {
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, color);
        let w = crate::to_wide(s);
        let mut r = rect;
        DrawTextW(hdc, w.as_ptr(), w.len() as i32 - 1, &mut r, flags);
        rect = r;
        rect.bottom - rect.top
    }
}

fn strip_markup(s: &str) -> String {
    // Remove lightweight inline Markdown markers for native GDI paragraphs.
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '`' { i += 1; continue; }
        if i + 1 < chars.len() && matches!((chars[i], chars[i + 1]), ('*', '*') | ('_', '_')) {
            i += 2;
            continue;
        }
        if chars[i] == '\\' && i + 1 < chars.len() { i += 1; }
        // [label](url) -> label (url)
        if chars[i] == '[' {
            if let Some(close) = chars[i + 1..].iter().position(|&c| c == ']') {
                let label_end = i + 1 + close;
                if label_end + 1 < chars.len() && chars[label_end + 1] == '(' {
                    if let Some(rel) = chars[label_end + 2..].iter().position(|&c| c == ')') {
                        let url_end = label_end + 2 + rel;
                        out.extend(&chars[i + 1..label_end]);
                        out.push_str(" (");
                        out.extend(&chars[label_end + 2..url_end]);
                        out.push(')');
                        i = url_end + 1;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Screen-space rect of one hovered tab/row, used for damage-region repaint.
pub(super) fn sidebar_hover_rect(
    st: &AppSink,
    client_w: i32,
    client_h: i32,
    row: Option<usize>,
    tab: Option<u8>,
) -> Option<(i32, i32, i32, i32)> {
    let m = sidebar_metrics(st, client_w);
    if let Some(t) = tab {
        if let Some(r) = m.tabs.get(t as usize) {
            return Some(*r);
        }
    }
    let index = row?;
    let list = sidebar_list_rect(st, client_w, client_h);
    let row_h = m.row_h.max(1);
    let inner_top = list.1 + scale(st.dpi, 4);
    let inner_bottom = list.3 - scale(st.dpi, 4);
    let start = (st.sidebar_scroll / row_h).max(0) as usize;
    let first_offset = st.sidebar_scroll - start as i32 * row_h;
    let top = inner_top - first_offset + index as i32 * row_h - start as i32 * row_h;
    let bottom = top + row_h;
    if bottom <= inner_top || top >= inner_bottom {
        return None;
    }
    Some((list.0 + scale(st.dpi, 4), top.max(inner_top), list.2 - scale(st.dpi, 4), bottom.min(inner_bottom)))
}

/// Single reusable DIB section + memory DC for the sidebar pane. Painting the
/// pane into an off-screen buffer and presenting it with one BitBlt inside the
/// invalidated clip matches iced/egui's off-screen frame model and prevents the
/// background fill and text rows from being exposed as separate GDI steps.
struct SidebarBackBuffer {
    dc: usize,
    bmp: usize,
    old: usize,
    w: i32,
    h: i32,
}
static SIDEBAR_BACKBUFFER: std::sync::OnceLock<std::sync::Mutex<Option<SidebarBackBuffer>>> =
    std::sync::OnceLock::new();

fn sidebar_backbuffer(w: i32, h: i32) -> Option<HDC> {
    let slot = SIDEBAR_BACKBUFFER.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = slot.lock().ok()?;
    if let Some(buf) = guard.as_ref() {
        if buf.w == w && buf.h == h {
            return Some(buf.dc as HDC);
        }
    }
    if let Some(buf) = guard.take() {
        unsafe {
            let dc = buf.dc as HDC;
            if !dc.is_null() {
                if buf.old != 0 { SelectObject(dc, buf.old as HGDIOBJ); }
                DeleteDC(dc);
            }
            if buf.bmp != 0 { DeleteObject(buf.bmp as HGDIOBJ); }
        }
    }
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        if screen.is_null() { return None; }
        let dc = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, w, h);
        ReleaseDC(std::ptr::null_mut(), screen);
        if dc.is_null() || bmp.is_null() {
            if !dc.is_null() { DeleteDC(dc); }
            if !bmp.is_null() { DeleteObject(bmp); }
            return None;
        }
        let old = SelectObject(dc, bmp);
        *guard = Some(SidebarBackBuffer {
            dc: dc as usize,
            bmp: bmp as usize,
            old: old as usize,
            w,
            h,
        });
        Some(dc)
    }
}

unsafe fn fill_gradient_v(hdc: HDC, l: i32, t: i32, r: i32, b: i32, top: u32, bottom: u32) {
    if r <= l || b <= t { return; }
    let bands = 48i32;
    for i in 0..bands {
        let y0 = t + (b - t) * i / bands;
        let y1 = t + (b - t) * (i + 1) / bands;
        let color = lerp_color(top, bottom, (i as f32 + 0.5) / bands as f32);
        unsafe { fill(hdc, (l, y0, r, y1), color) };
    }
}

unsafe fn fill_gradient_h(hdc: HDC, l: i32, t: i32, r: i32, b: i32, left: u32, right: u32) {
    if r <= l || b <= t { return; }
    let bands = 24i32;
    for i in 0..bands {
        let x0 = l + (r - l) * i / bands;
        let x1 = l + (r - l) * (i + 1) / bands;
        let color = lerp_color(left, right, (i as f32 + 0.5) / bands as f32);
        unsafe { fill(hdc, (x0, t, x1, b), color) };
    }
}

/// Design C selected row: rounded 9 DIP rectangle, horizontal gradient
/// (#EEF5FF -> #F6FAFF) and an inset 3 DIP #4C84F4 bar clipped by the same
/// rounded corner, so the bar ends follow the left arc (CSS
/// `box-shadow: inset 3px 0 0`). Rendered at 4x and downscaled with HALFTONE
/// so the rounded edge and accent arc are anti-aliased.
unsafe fn fill_gradient_h_round(
    hdc: HDC, rect: (i32, i32, i32, i32), radius: i32, left: u32, right: u32,
    accent: u32, accent_w: i32, bg: u32,
) {
    let (l, t, r, b) = rect;
    let w = r - l;
    let h = b - t;
    if w <= 0 || h <= 0 { return; }
    const SS: i32 = 4;
    unsafe {
        let mem = CreateCompatibleDC(hdc);
        if mem.is_null() { return; }
        let bmp = CreateCompatibleBitmap(hdc, w * SS, h * SS);
        if bmp.is_null() { DeleteDC(mem); return; }
        let old_bmp = SelectObject(mem, bmp);
        let all = RECT { left: 0, top: 0, right: w * SS, bottom: h * SS };
        let bg_brush = CreateSolidBrush(bg);
        if !bg_brush.is_null() { FillRect(mem, &all, bg_brush); DeleteObject(bg_brush); }
        let rgn = CreateRoundRectRgn(0, 0, w * SS + 1, h * SS + 1, radius * 2 * SS, radius * 2 * SS);
        let saved = SaveDC(mem);
        if !rgn.is_null() {
            ExtSelectClipRgn(mem, rgn, 5);
        }
        // 256 gradient columns at supersampled resolution: visually continuous.
        let bands = 256i32;
        for i in 0..bands {
            let x0 = (w * SS) * i / bands;
            let x1 = (w * SS) * (i + 1) / bands;
            let color = lerp_color(left, right, (i as f32 + 0.5) / bands as f32);
            let br = CreateSolidBrush(color);
            if !br.is_null() {
                let band = RECT { left: x0, top: 0, right: x1, bottom: h * SS };
                FillRect(mem, &band, br);
                DeleteObject(br);
            }
        }
        let aw = (accent_w.max(1)) * SS;
        if aw > 0 {
            let br = CreateSolidBrush(accent);
            if !br.is_null() {
                let stripe = RECT { left: 0, top: 0, right: aw, bottom: h * SS };
                FillRect(mem, &stripe, br);
                DeleteObject(br);
            }
        }
        RestoreDC(mem, saved);
        if !rgn.is_null() { DeleteObject(rgn); }
        let old_mode = SetStretchBltMode(hdc, HALFTONE);
        SetBrushOrgEx(hdc, 0, 0, std::ptr::null_mut());
        StretchBlt(hdc, l, t, w, h, mem, 0, 0, w * SS, h * SS, SRCCOPY);
        SetStretchBltMode(hdc, old_mode);
        SelectObject(mem, old_bmp);
        DeleteObject(bmp);
        DeleteDC(mem);
    }
}

/// Draw a sidebar tab icon into a 4x offscreen bitmap filled with the tab's
/// own background colour, then downscale with HALFTONE. GDI's 1x Ellipse and
/// Polyline are aliased, which made the history clock and favourite star look
/// jagged next to the anti-aliased text and badges.
unsafe fn draw_tab_icon_aa<F>(hdc: HDC, cx: i32, cy: i32, size: i32, bg: u32, draw: F)
where
    F: FnOnce(HDC, i32, i32), // (mem dc, canvas size in device px, pen width)
{
    if size <= 0 { return; }
    const SS: i32 = 4;
    let px = size * SS;
    unsafe {
        let mem = CreateCompatibleDC(hdc);
        if mem.is_null() { return; }
        let bmp = CreateCompatibleBitmap(hdc, px, px);
        if bmp.is_null() { DeleteDC(mem); return; }
        let old_bmp = SelectObject(mem, bmp);
        let all = RECT { left: 0, top: 0, right: px, bottom: px };
        let bg_brush = CreateSolidBrush(bg);
        if !bg_brush.is_null() { FillRect(mem, &all, bg_brush); DeleteObject(bg_brush); }
        draw(mem, px, SS);
        let old_mode = SetStretchBltMode(hdc, HALFTONE);
        SetBrushOrgEx(hdc, 0, 0, std::ptr::null_mut());
        StretchBlt(hdc, cx - size / 2, cy - size / 2, size, size, mem, 0, 0, px, px, SRCCOPY);
        SetStretchBltMode(hdc, old_mode);
        SelectObject(mem, old_bmp);
        DeleteObject(bmp);
        DeleteDC(mem);
    }
}

unsafe fn draw_clock_icon(hdc: HDC, cx: i32, cy: i32, size: i32, color: u32, bg: u32, _dpi: u32) {
    // Design mock: 24-grid circle r=8 and hands 12,7 -> 12,12 -> 15,14.
    unsafe {
        draw_tab_icon_aa(hdc, cx, cy, size, bg, |mem, px, ss| {
            let pen_w = (ss as f32 * 0.9).round().max(1.0) as i32;
            let pen = CreatePen(0, pen_w, color);
            if pen.is_null() { return; }
            let old_pen = SelectObject(mem, pen);
            let old_brush = SelectObject(mem, GetStockObject(HOLLOW_BRUSH));
            let k = px as f32 / 24.0;
            let p = |x: f32, y: f32| -> (i32, i32) { ((x * k).round() as i32, (y * k).round() as i32) };
            let (l, t) = p(4.0, 4.0);
            let (r, b) = p(20.0, 20.0);
            Ellipse(mem, l, t, r, b);
            let (x1, y1) = p(12.0, 7.0);
            let (x2, y2) = p(12.0, 12.0);
            let (x3, y3) = p(15.0, 14.0);
            MoveToEx(mem, x1, y1, std::ptr::null_mut());
            LineTo(mem, x2, y2);
            LineTo(mem, x3, y3);
            SelectObject(mem, old_brush);
            SelectObject(mem, old_pen);
            DeleteObject(pen);
        });
    }
}

unsafe fn draw_star_outline_icon(hdc: HDC, cx: i32, cy: i32, size: i32, color: u32, bg: u32) {
    // Design mock: hollow five-point star, stroke-width 1.8 on a 24 grid.
    unsafe {
        draw_tab_icon_aa(hdc, cx, cy, size, bg, |mem, px, ss| {
            let pen_w = (ss as f32 * 0.9).round().max(1.0) as i32;
            let pen = CreatePen(0, pen_w, color);
            if pen.is_null() { return; }
            let old_pen = SelectObject(mem, pen);
            let old_brush = SelectObject(mem, GetStockObject(NULL_BRUSH));
            let k = px as f32 / 24.0;
            // Same path as the mockup's SVG: M12 3.6l2.6 5.3 5.9.8-4.3
            // 4.1 1 5.8L12 16.9 6.8 19.6l1-5.8L3.5 9.7l5.9-.8L12 3.6z
            let path: [(f32, f32); 10] = [
                (12.0, 3.6), (14.6, 8.9), (20.5, 9.7), (16.2, 13.8), (17.2, 19.6),
                (12.0, 16.9), (6.8, 19.6), (7.8, 13.8), (3.5, 9.7), (9.4, 8.9),
            ];
            let pts: Vec<POINT> = path.iter().map(|&(x, y)| POINT {
                x: (x * k).round() as i32, y: (y * k).round() as i32,
            }).collect();
            Polyline(mem, pts.as_ptr(), pts.len() as i32);
            // Close back to the first point explicitly.
            MoveToEx(mem, pts[9].x, pts[9].y, std::ptr::null_mut());
            LineTo(mem, pts[0].x, pts[0].y);
            SelectObject(mem, old_brush);
            SelectObject(mem, old_pen);
            DeleteObject(pen);
        });
    }
}

unsafe fn draw_search_icon(hdc: HDC, cx: i32, cy: i32, size: i32, color: u32, dpi: u32) {
    let rad = (size * 3 / 10).max(3);
    unsafe {
        let pen = CreatePen(PS_SOLID, scale(dpi, 1).max(1), color);
        if pen.is_null() { return; }
        let old_pen = SelectObject(hdc, pen);
        let old_brush = SelectObject(hdc, GetStockObject(HOLLOW_BRUSH));
        Ellipse(hdc, cx - rad, cy - rad, cx + rad, cy + rad);
        let hx = cx + rad * 7 / 10;
        let hy = cy + rad * 7 / 10;
        MoveToEx(hdc, hx, hy, std::ptr::null_mut());
        LineTo(hdc, cx + size / 2, cy + size / 2);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
    }
}

pub(super) fn paint_sidebar(st: &mut AppSink, hdc: HDC, client_w: i32, client_h: i32) {
    let m = sidebar_metrics(st, client_w);
    let bar = topbar_height_px(st.dpi);
    let w = (m.sidebar_w + m.splitter_w).max(1).min(client_w.max(1));
    let h = (client_h - bar).max(1);
    if let Some(mem) = sidebar_backbuffer(w, h) {
        unsafe {
            let saved = SaveDC(mem);
            // Body coordinates are client coordinates; shift y so y=bar maps
            // to the top row of the sidebar back buffer.
            SetViewportOrgEx(mem, 0, -bar, std::ptr::null_mut());
            paint_sidebar_body(st, mem, client_w, client_h);
            RestoreDC(mem, saved);
            // One atomic present; the BeginPaint clip limits the copy to the
            // damaged row/tab rectangle.
            BitBlt(hdc, 0, bar, w, h, mem, 0, 0, SRCCOPY);
        }
    } else {
        paint_sidebar_body(st, hdc, client_w, client_h);
    }
}

fn paint_sidebar_body(st: &mut AppSink, hdc: HDC, client_w: i32, client_h: i32) {
    let c = colors(st.theme);
    let dpi = st.dpi;
    let bar = topbar_height_px(dpi);
    let m = sidebar_metrics(st, client_w);

    // 雾蓝渐变侧栏底色（方案三）。
    unsafe { fill_gradient_v(hdc, 0, bar, m.sidebar_w, client_h, c.side_top, c.side_bottom) };

    // 搜索区（设计稿 C）：白色横条 + 左侧蓝色放大镜 + 右侧 "/" 快捷键徽标，
    // 底部细边线与蓝渐变强调线；输入控件绘制在中间镂空区域。
    let strip_bottom = bar + scale(dpi, 54);
    let line_h = scale(dpi, 1).max(1);
    let glow_h = scale(dpi, 2).max(1);
    unsafe {
        fill(hdc, (0, bar, m.sidebar_w, strip_bottom), c.side_search);
        fill(hdc, (0, strip_bottom - line_h, m.sidebar_w, strip_bottom), c.side_search_border);
        let from = lerp_color(c.side_search, c.side_accent_from, 0.85);
        let to = lerp_color(c.side_search, c.side_accent_to, 0.85);
        fill_gradient_h(
            hdc, 0, strip_bottom - glow_h, m.sidebar_w, strip_bottom, from, to,
        );
        let icon_color = if st.theme.is_dark() { rgb(0x6E9BFF) } else { rgb(0x5E8CEB) };
        let icon = scale(dpi, 17);
        let pad_x = scale(dpi, 18);
        draw_search_icon(
            hdc,
            pad_x + icon / 2,
            bar + scale(dpi, 54) / 2,
            icon,
            icon_color,
            dpi,
        );
        // Right-hand "/" key hint.
        let kb = scale(dpi, 22);
        let kb_right = m.sidebar_w - pad_x;
        let kb_rect = (kb_right - kb, bar + (scale(dpi, 54) - kb) / 2, kb_right, bar + (scale(dpi, 54) - kb) / 2 + kb);
        let kb_bg = if st.theme.is_dark() { rgb(0x222C3C) } else { rgb(0xF2F6FB) };
        let kb_border = if st.theme.is_dark() { rgb(0x2A3546) } else { rgb(0xE0E9F3) };
        let kb_text = if st.theme.is_dark() { rgb(0x7C8DA4) } else { rgb(0x8B9CB2) };
        round_rect(hdc, kb_rect, kb_bg, kb_border, scale(dpi, 5));
        if let Some(_f) = FontGuard::new(hdc, dpi, 11, 500, "Segoe UI") {
            text(
                hdc, "/",
                RECT { left: kb_rect.0, top: kb_rect.1, right: kb_rect.2, bottom: kb_rect.3 },
                kb_text,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
        SetBkMode(hdc, TRANSPARENT as i32);
    }

    // 胶囊分段标签：各自带计数徽标，选中项为白色浮起胶囊。
    let labels = [win_shell::strings().history, win_shell::strings().favorites];
    let counts = [st.sidebar_history_count, st.sidebar_favorite_count];
    let tab_h = m.tabs[0].3 - m.tabs[0].1;
    // Design C: 10 DIP rounded rectangle tabs (not full pills).
    let tab_radius = scale(dpi, 10).min((tab_h / 2).max(1));
    for (i, (label, tab)) in labels.iter().zip(m.tabs.iter()).enumerate() {
        let active = (i == 0) == (st.main_tab == MainTab::History);
        let hovered = st.sidebar_hover_tab == Some(i as u8);
        let (bg, border, fg, badge_bg, badge_fg, weight) = if active {
            (c.side_tab_active_bg, c.side_tab_active_border, c.side_tab_active_text, c.side_badge_active_bg, c.side_badge_active_text, 600)
        } else {
            let bg = if hovered {
                lerp_color(c.side_tab_bg, c.side_tab_active_bg, 0.5)
            } else {
                c.side_tab_bg
            };
            (bg, c.side_tab_border, c.side_tab_text, c.side_badge_bg, c.side_badge_text, 500)
        };
        unsafe {
            if active {
                for layer in (1..=3).rev() {
                    let grow = scale(dpi, layer - 1);
                    let dy = scale(dpi, 1 + layer);
                    let col = lerp_color(c.side_bottom, c.side_tab_active_border, 0.30 + 0.10 * (3 - layer) as f32);
                    round_rect(
                        hdc,
                        (tab.0 - grow, tab.1 + dy - grow, tab.2 + grow, tab.3 + dy + grow),
                        col, col, tab_radius + grow,
                    );
                }
            }
            round_rect(hdc, *tab, bg, border, tab_radius);
        }
        let badge = counts[i].to_string();
        let icon = scale(dpi, 14);
        let gap = scale(dpi, 6);
        let badge_w = if counts[i] > 0 {
            scale(dpi, 12) + badge.chars().count() as i32 * scale(dpi, 7)
        } else {
            0
        };
        let badge_total = if counts[i] > 0 { badge_w + gap } else { 0 };
        if let Some(_font) = FontGuard::new(hdc, dpi, 13, weight, "Segoe UI") {
            let label_w = unsafe { text_extent_width(hdc, label) };
            let total = icon + gap + label_w + badge_total;
            let tab_w = tab.2 - tab.0;
            let mut x = tab.0 + ((tab_w - total) / 2).max(scale(dpi, 6));
            let cy = (tab.1 + tab.3) / 2;
            unsafe {
                SetBkMode(hdc, TRANSPARENT as i32);
                match i {
                    0 => draw_clock_icon(hdc, x + icon / 2, cy, icon, fg, bg, dpi),
                    _ => draw_star_outline_icon(hdc, x + icon / 2, cy, icon, fg, bg),
                }
            }
            x += icon + gap;
            unsafe {
                text(
                    hdc, label,
                    RECT { left: x, top: tab.1, right: x + label_w + scale(dpi, 2), bottom: tab.3 },
                    fg,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
            x += label_w + gap;
            if counts[i] > 0 {
                let bh = scale(dpi, 16);
                let br = scale(dpi, 8);
                let brect = (x, cy - bh / 2, x + badge_w, cy + bh / 2);
                unsafe { round_rect(hdc, brect, badge_bg, badge_bg, br) };
                if let Some(_bf) = FontGuard::new(hdc, dpi, 11, 600, "Segoe UI") {
                    unsafe {
                        text(
                            hdc, &badge,
                            RECT { left: brect.0, top: brect.1, right: brect.2, bottom: brect.3 },
                            badge_fg,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                        );
                    }
                }
            }
        }
    }

    // 白色圆角列表卡片。
    let card = sidebar_list_rect(st, client_w, client_h);
    let card_pad = scale(dpi, 4);
    let card_radius = scale(dpi, 14);
    if card.3 - card.1 > card_pad * 2 {
        unsafe {
            // Soft layered drop shadow (closest GDI approximation of the
            // design's 0 8px 24px rgba(52,92,148,.07) without a blur pass).
            for layer in (1..=4).rev() {
                let grow = scale(dpi, layer - 1);
                let dy = scale(dpi, 2 + layer);
                let col = lerp_color(c.side_bottom, c.side_shadow, 0.30 + 0.08 * (4 - layer) as f32);
                round_rect(
                    hdc,
                    (card.0 - grow, card.1 + dy - grow, card.2 + grow, card.3 + dy + grow),
                    col, col, card_radius + grow,
                );
            }
            round_rect(hdc, card, c.side_card, c.side_border, card_radius);
        }
    }
    let list = (card.0 + card_pad, card.1 + card_pad, card.2 - card_pad, card.3 - card_pad);
    let list_h = (list.3 - list.1).max(0);
    let entries = sidebar_entries(st);
    let row_h = scale(dpi, 42).max(1);
    let max_scroll = ((entries.len() as i32 * row_h) - list_h).max(0);
    st.sidebar_scroll = st.sidebar_scroll.clamp(0, max_scroll);

    if entries.is_empty() {
        let msg = if st.main_tab == MainTab::History {
            win_shell::strings().sidebar_empty_history
        } else {
            win_shell::strings().sidebar_empty_favorites
        };
        if let Some(_f) = FontGuard::new(hdc, dpi, 13, 400, "Segoe UI") {
            unsafe {
                text(
                    hdc, msg,
                    RECT { left: list.0, top: list.1, right: list.2, bottom: list.3 },
                    c.secondary,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
            }
        }
    } else {
        let start = (st.sidebar_scroll / row_h).max(0) as usize;
        let first_offset = st.sidebar_scroll - start as i32 * row_h;
        let visible = (list_h / row_h) + 1;
        if let Some(word_font) = FontGuard::new(hdc, dpi, 14, 500, "Segoe UI") {
            let _bold_font = FontGuard::new(hdc, dpi, 14, 600, "Segoe UI");
            let _meta_font = FontGuard::new(hdc, dpi, 11, 400, "Segoe UI");
            let word_hf = word_font.hfont;
            let bold_hf = _bold_font.as_ref().map(|f| f.hfont).unwrap_or(word_hf);
            let meta_hf = _meta_font.as_ref().map(|f| f.hfont);
            unsafe {
                SetBkMode(hdc, TRANSPARENT as i32);
                let saved = SaveDC(hdc);
                IntersectClipRect(hdc, list.0, list.1, list.2, list.3);
                for slot in 0..=visible {
                    let index = start + slot as usize;
                    if index >= entries.len() { break; }
                    let top = list.1 - first_offset + slot as i32 * row_h;
                    let bottom = top + row_h;
                    if bottom <= list.1 || top >= list.3 { continue; }
                    let (word, count) = &entries[index];
                    let selected = !st.current_word.trim().is_empty()
                        && word.eq_ignore_ascii_case(st.current_word.trim());
                    let hovered = st.sidebar_hover_row == Some(index);
                    if index > 0 && !selected {
                        fill(
                            hdc,
                            (list.0 + scale(dpi, 12), top, list.2 - scale(dpi, 12), top + scale(dpi, 1).max(1)),
                            c.side_sep,
                        );
                    }
                    let row = (list.0, top, list.2, bottom);
                    if selected {
                        // Inset 3 DIP accent clipped together with the 9 DIP row
                        // radius, reproducing the mockup's curved left highlight.
                        fill_gradient_h_round(
                            hdc, row, scale(dpi, 9), c.side_sel_from, c.side_sel_to,
                            c.accent, scale(dpi, 3), c.side_card,
                        );
                    } else if hovered {
                        round_rect(hdc, row, c.side_hover, c.side_hover, scale(dpi, 9));
                    }
                    let meta = if win_shell::system_lang() == win_shell::Lang::ZhCn {
                        format!("查询{}次", count)
                    } else {
                        format!("{}×", count)
                    };
                    let meta_w = meta_hf.map(|mf| {
                        SelectObject(hdc, mf);
                        text_extent_width(hdc, &meta)
                    }).unwrap_or(0);
                    let left = if selected {
                        SelectObject(hdc, bold_hf);
                        list.0 + scale(dpi, 11)
                    } else {
                        SelectObject(hdc, word_hf);
                        list.0 + scale(dpi, 11)
                    };
                    let meta_right = list.2 - scale(dpi, 10);
                    let word_right = (meta_right - meta_w - scale(dpi, 8)).max(left + scale(dpi, 20));
                    text(
                        hdc, word,
                        RECT { left, top, right: word_right, bottom },
                        if selected { c.side_sel_text } else { c.text },
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                    );
                    if let Some(mf) = meta_hf {
                        SelectObject(hdc, mf);
                        text(
                            hdc, &meta,
                            RECT { left: word_right + scale(dpi, 6), top, right: meta_right, bottom },
                            if selected { c.side_sel_meta } else { c.side_meta },
                            DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                        );
                    }
                }
                RestoreDC(hdc, saved);
            }
            if let Some(mf) = meta_hf {
                unsafe { SelectObject(hdc, mf) };
            }
        }
    }

    // 卡片内细滚动条（非交互；滚轮/拖动由窗口逻辑处理）。
    if max_scroll > 0 && list_h > 0 {
        let content = entries.len() as i32 * row_h;
        let thumb_h = ((list_h as i64 * list_h as i64) / content.max(1) as i64).max(scale(dpi, 24) as i64) as i32;
        let thumb_y = list.1 + ((list_h - thumb_h) as i64 * st.sidebar_scroll as i64 / max_scroll as i64) as i32;
        let w = scale(dpi, 3).max(2);
        let x2 = card.2 - scale(dpi, 2);
        unsafe {
            round_rect(
                hdc,
                (x2 - w, thumb_y, x2, thumb_y + thumb_h),
                c.side_thumb, c.side_thumb, w / 2,
            );
        }
    }

    // 底部仅保留当前列表的记录数（设计稿 C：42 DIP，数字加粗，无“右键管理”）。
    let footer_h = scale(dpi, 42);
    let fy = client_h - footer_h;
    if fy > bar {
        let dark = st.theme.is_dark();
        let foot_bg = if dark { rgb(0x1D2532) } else { rgb(0xFBFCFE) };
        unsafe {
            fill(hdc, (0, fy, m.sidebar_w, client_h), foot_bg);
            fill(hdc, (0, fy, m.sidebar_w, fy + scale(dpi, 1).max(1)), c.side_sep);
        }
        let count = if st.main_tab == MainTab::History { st.sidebar_history_count } else { st.sidebar_favorite_count };
        let count_text = count.to_string();
        let suffix = if win_shell::system_lang() == win_shell::Lang::ZhCn { " 条记录" } else { " records" };
        let left = scale(dpi, 18);
        let count_color = if dark { rgb(0xC4D0E2) } else { rgb(0x5E7089) };
        if let Some(_f) = FontGuard::new(hdc, dpi, 12, 600, "Segoe UI") {
            let cw = text_extent_width(hdc, &count_text);
            unsafe {
                text(
                    hdc, &count_text,
                    RECT { left, top: fy, right: left + cw + scale(dpi, 2), bottom: client_h },
                    count_color,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
            if let Some(_f2) = FontGuard::new(hdc, dpi, 12, 400, "Segoe UI") {
                unsafe {
                    text(
                        hdc, suffix,
                        RECT { left: left + cw, top: fy, right: m.sidebar_w - left, bottom: client_h },
                        c.side_footer,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
            }
        }
    }

    // Design C: 1 px divider inside the sidebar's right edge (no draggable gutter).
    let splitter_x = m.sidebar_w;
    unsafe {
        fill(hdc, (splitter_x - scale(dpi, 1).max(1), bar, splitter_x, client_h), c.divider);
    }
}


pub(super) fn paint_content(st: &mut AppSink, hdc: HDC, client_w: i32, client_h: i32) {
    let c = colors(st.theme);
    let bar = topbar_height_px(st.dpi);
    let m = sidebar_metrics(st, client_w);
    let left = if st.main_mode { m.sidebar_w + m.splitter_w } else { 0 };
    let area = RECT { left, top: bar, right: client_w, bottom: client_h };
    unsafe { fill(hdc, (left, bar, client_w, client_h), c.content_bg) };
    let saved_clip = unsafe { SaveDC(hdc) };
    unsafe { IntersectClipRect(hdc, area.left, area.top, area.right, area.bottom) };
    st.native_link_rect = None;
    st.native_scissors_rect = None;
    st.native_edit_icon_rect = None;
    st.native_sentence_rect = None;
    st.native_token_rects.clear();
    st.native_max_scroll = 0;

    if st.main_mode && st.current_sections.is_empty() && st.current_word.trim().is_empty()
        && st.online_text.is_none() && matches!(st.online_phase, OnlinePhase::Idle)
    {
        st.native_hover = 0;
        st.native_token_hover = None;
        if let Some(_f) = FontGuard::new(hdc, st.dpi, 15, 400, "Segoe UI") {
            let pad = scale(st.dpi, 48);
            unsafe {
                text(
                    hdc, win_shell::strings().main_empty_hint,
                    RECT { left: area.left + pad, top: area.top, right: area.right - pad, bottom: area.bottom },
                    c.secondary,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }
        unsafe { RestoreDC(hdc, saved_clip) };
        return;
    }

    if let Some(markdown) = st.online_text.clone() {
        st.native_hover = 0;
        st.native_token_hover = None;
        let title = st.online_engine.clone();
        paint_markdown(st, hdc, area, &markdown, title.as_deref(), &c);
        unsafe { RestoreDC(hdc, saved_clip) };
        return;
    }

    // Empty/failed result page: page layout (option 3) with inline
    // tokenization chips. Loading and no-engine fallbacks remain centered.
    let pad = scale(st.dpi, 32);
    let t = win_shell::strings();
    let dpi = st.dpi;
    let width = (area.right - area.left - pad * 2).max(80);
    let text_left = area.left + pad;
    let card_shown = st.has_online_engine
        && matches!(st.online_phase, OnlinePhase::Idle | OnlinePhase::Failed(_));
    if !card_shown {
        if st.native_hover != 0 || st.native_token_hover.is_some() {
            st.native_hover = 0;
            st.native_token_hover = None;
        }
    }
    let measure_center = |hdc: HDC, s: &str| -> i32 {
        let w = super::to_wide(s);
        let mut r = RECT { left: 0, top: 0, right: width, bottom: 0 };
        unsafe {
            DrawTextW(
                hdc, w.as_ptr(), w.len() as i32 - 1, &mut r,
                DT_CENTER | DT_WORDBREAK | DT_NOPREFIX | DT_CALCRECT,
            );
        }
        (r.bottom - r.top).max(scale(dpi, 20))
    };
    let draw_center = |hdc: HDC, s: &str, y: i32, h: i32, color: u32| {
        unsafe {
            text(
                hdc, s,
                RECT { left: text_left, top: y, right: text_left + width, bottom: y + h },
                color, DT_CENTER | DT_WORDBREAK | DT_NOPREFIX,
            );
        }
    };

    let plain_text = match &st.online_phase {
        OnlinePhase::Loading => Some(t.loading.to_string()),
        OnlinePhase::Translating => Some(super::fill(t.online_translating, &st.current_word)),
        OnlinePhase::Failed(error) if !st.has_online_engine => {
            Some(super::fill(t.online_failed, error))
        }
        OnlinePhase::Idle if !st.has_online_engine => {
            Some(super::fill(t.online_not_found, &st.current_word))
        }
        _ => None,
    };
    if let Some(s) = plain_text {
        if let Some(_f) = FontGuard::new(hdc, dpi, 14, 400, "Segoe UI") {
            let h = measure_center(hdc, &s);
            let y = area.top + ((area.bottom - area.top - h) / 2).max(pad);
            draw_center(hdc, &s, y, h, c.secondary);
        }
        unsafe { RestoreDC(hdc, saved_clip) };
        return;
    }

    draw_empty_page(st, hdc, area, &c);
    unsafe { RestoreDC(hdc, saved_clip) };
}

const fn rgb(hex: u32) -> u32 {
    let r = (hex >> 16) & 0xFF;
    let g = (hex >> 8) & 0xFF;
    let b = hex & 0xFF;
    r | (g << 8) | (b << 16)
}

struct EmptyPageColors {
    content_bg: u32,
    divider: u32,
    muted: u32,
    text: u32,
    desc: u32,
    chevron: u32,
    tile_blue_bg: u32,
    tile_blue_border: u32,
    tile_blue_hover: u32,
    tile_blue_hover_border: u32,
    tile_orange_bg: u32,
    tile_orange_border: u32,
    tile_orange_hover: u32,
    tile_orange_hover_border: u32,
    icon_blue_bg: u32,
    icon_blue_fg: u32,
    icon_orange_bg: u32,
    icon_orange_fg: u32,
    chip_bg: u32,
    chip_border: u32,
    chip_hover_bg: u32,
    chip_hover_border: u32,
    chip_text: u32,
}

/// Colours for the inline query editor container / Edit child.
pub(super) fn inline_edit_palette(theme: Theme) -> (u32, u32, u32) {
    let pc = empty_page_colors(theme);
    let dark = theme.is_dark();
    // Keep the page background and text colour identical to the static
    // sentence; only a thin accent border marks edit mode.
    let border = if dark { rgb(0x5B84C4) } else { rgb(0x8FB4EE) };
    (pc.content_bg, pc.text, border)
}

/// Width of the last wrapped line (approximate for long mixed text; exact for
/// the common single-line query). Used to place the pencil icon right after
/// the query text.
fn last_line_width(hdc: HDC, s: &str, max_width: i32) -> i32 {
    if s.is_empty() { return 0; }
    let full = text_extent_width(hdc, s);
    if full <= max_width { return full; }
    let mut line_w = 0;
    for ch in s.chars() {
        let mut buf = [0u16; 2];
        let mut units = [0u16; 2];
        for (i, u) in ch.encode_utf16(&mut buf).iter().enumerate() { units[i] = *u; }
        let n = ch.len_utf16();
        let mut size: windows_sys::Win32::Foundation::SIZE = unsafe { std::mem::zeroed() };
        unsafe { GetTextExtentPoint32W(hdc, units.as_ptr(), n as i32, &mut size) };
        if line_w > 0 && line_w + size.cx > max_width {
            line_w = 0;
        }
        line_w += size.cx;
    }
    line_w
}

unsafe fn draw_pencil_icon(hdc: HDC, dpi: u32, rect: (i32, i32, i32, i32), color: u32) {
    let (l, t, r, b) = rect;
    let size = (r - l).min(b - t).max(8) as f32;
    let ox = l as f32 + ((r - l) as f32 - size) / 2.0;
    let oy = t as f32 + ((b - t) as f32 - size) / 2.0;
    let k = size / 24.0;
    let p = |x: f32, y: f32| -> (i32, i32) {
        ((ox + x * k).round() as i32, (oy + y * k).round() as i32)
    };
    unsafe {
        let pen = CreatePen(PS_SOLID, icon_pen_width(dpi, size as i32), color);
        if pen.is_null() { return; }
        let old_pen = SelectObject(hdc, pen);
        let poly: &[(f32, f32)] = &[
            (4.0, 20.0), (5.2, 15.8), (16.2, 4.8), (19.2, 7.8),
            (8.2, 18.8), (4.0, 20.0),
        ];
        let (x0, y0) = p(poly[0].0, poly[0].1);
        MoveToEx(hdc, x0, y0, std::ptr::null_mut());
        for &(x, y) in &poly[1..] {
            let (px, py) = p(x, y);
            LineTo(hdc, px, py);
        }
        let (a0, b0) = p(14.6, 6.4);
        let (a1, b1) = p(17.6, 9.4);
        MoveToEx(hdc, a0, b0, std::ptr::null_mut());
        LineTo(hdc, a1, b1);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
    }
}

unsafe fn draw_check_icon(hdc: HDC, dpi: u32, rect: (i32, i32, i32, i32), color: u32) {
    let (l, t, r, b) = rect;
    let size = (r - l).min(b - t).max(8) as f32;
    let ox = l as f32 + ((r - l) as f32 - size) / 2.0;
    let oy = t as f32 + ((b - t) as f32 - size) / 2.0;
    let k = size / 24.0;
    let p = |x: f32, y: f32| -> (i32, i32) {
        ((ox + x * k).round() as i32, (oy + y * k).round() as i32)
    };
    unsafe {
        let pen = CreatePen(PS_SOLID, (icon_pen_width(dpi, size as i32) + 1).max(2), color);
        if pen.is_null() { return; }
        let old_pen = SelectObject(hdc, pen);
        let (x0, y0) = p(4.5, 12.5);
        let (x1, y1) = p(9.5, 17.5);
        let (x2, y2) = p(19.5, 7.0);
        MoveToEx(hdc, x0, y0, std::ptr::null_mut());
        LineTo(hdc, x1, y1);
        LineTo(hdc, x2, y2);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
    }
}

fn empty_page_colors(theme: Theme) -> EmptyPageColors {
    let dark = theme.is_dark();
    EmptyPageColors {
        content_bg: if dark { rgb(0x10151D) } else { rgb(0xFFFFFF) },
        divider: if dark { rgb(0x2A3648) } else { rgb(0xDFE8F2) },
        muted: if dark { rgb(0x8C9BB0) } else { rgb(0x7A8BA1) },
        text: if dark { rgb(0xE7EDF6) } else { rgb(0x1D2634) },
        desc: if dark { rgb(0x8C9BB0) } else { rgb(0x7A8BA1) },
        chevron: if dark { rgb(0x7C8DA4) } else { rgb(0x9FB0C6) },
        tile_blue_bg: if dark { rgb(0x1A2537) } else { rgb(0xF7FAFF) },
        tile_blue_border: if dark { rgb(0x2C405C) } else { rgb(0xD8E6FB) },
        tile_blue_hover: if dark { rgb(0x21304A) } else { rgb(0xEEF5FF) },
        tile_blue_hover_border: if dark { rgb(0x3D5A87) } else { rgb(0xBBD4F8) },
        tile_orange_bg: if dark { rgb(0x28231D) } else { rgb(0xFFFCF8) },
        tile_orange_border: if dark { rgb(0x3D3327) } else { rgb(0xF4E5D2) },
        tile_orange_hover: if dark { rgb(0x322B22) } else { rgb(0xFFF4E8) },
        tile_orange_hover_border: if dark { rgb(0x5A4832) } else { rgb(0xEBCDA8) },
        icon_blue_bg: if dark { rgb(0x1D304F) } else { rgb(0xEAF2FF) },
        icon_blue_fg: if dark { rgb(0x7FB0FF) } else { rgb(0x3E70D8) },
        icon_orange_bg: if dark { rgb(0x3A2C1C) } else { rgb(0xFFF2E2) },
        icon_orange_fg: if dark { rgb(0xFBBF24) } else { rgb(0xE67E22) },
        chip_bg: if dark { rgb(0x1E2532) } else { rgb(0xFDFEFF) },
        chip_border: if dark { rgb(0x2B374A) } else { rgb(0xDFE8F2) },
        chip_hover_bg: if dark { rgb(0x243554) } else { rgb(0xEEF5FF) },
        chip_hover_border: if dark { rgb(0x4A6285) } else { rgb(0xC4D8F5) },
        chip_text: if dark { rgb(0xC8D5E8) } else { rgb(0x2F3F56) },
    }
}

unsafe fn round_rect(
    hdc: HDC, rect: (i32, i32, i32, i32), fill_color: u32, border_color: u32, corner_radius: i32,
) {
    unsafe {
        let brush = CreateSolidBrush(fill_color);
        let pen = CreatePen(PS_SOLID, 1, border_color);
        if !brush.is_null() && !pen.is_null() {
            let old_brush = SelectObject(hdc, brush);
            let old_pen = SelectObject(hdc, pen);
            let d = corner_radius.max(1) * 2;
            RoundRect(hdc, rect.0, rect.1, rect.2, rect.3, d, d);
            SelectObject(hdc, old_pen);
            SelectObject(hdc, old_brush);
        }
        if !pen.is_null() { DeleteObject(pen); }
        if !brush.is_null() { DeleteObject(brush); }
    }
}

fn wrapped_text_height(hdc: HDC, s: &str, width: i32) -> i32 {
    if s.is_empty() { return 0; }
    let w = super::to_wide(s);
    let mut r = RECT { left: 0, top: 0, right: width.max(20), bottom: 0 };
    unsafe {
        DrawTextW(
            hdc, w.as_ptr(), w.len() as i32 - 1, &mut r,
            DT_LEFT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX | DT_CALCRECT,
        );
    }
    (r.bottom - r.top).max(0)
}

fn text_extent_width(hdc: HDC, s: &str) -> i32 {
    let w = super::to_wide(s);
    let mut size = windows_sys::Win32::Foundation::SIZE { cx: 0, cy: 0 };
    unsafe { GetTextExtentPoint32W(hdc, w.as_ptr(), w.len() as i32 - 1, &mut size) };
    size.cx.max(0)
}

fn shift_rect(r: (i32, i32, i32, i32), dy: i32) -> (i32, i32, i32, i32) {
    (r.0, r.1 + dy, r.2, r.3 + dy)
}

/// Option 3 page layout: near-white page, top-left sentence, two horizontal
/// action tiles, divider and the inline "分词查询" token chips. Scrolls when
/// the small popup window does not fit the whole page.
fn draw_empty_page(st: &mut AppSink, hdc: HDC, area: RECT, c: &Colors) {
    let dpi = st.dpi;
    let pc = empty_page_colors(st.theme);
    let t = win_shell::strings();
    let area_w = area.right - area.left;
    let compact = area_w < scale(dpi, 760);
    let pad_x = if compact { scale(dpi, 28) } else { scale(dpi, 46) };
    let pad_top = if compact { scale(dpi, 24) } else { scale(dpi, 34) };
    let pad_bottom = scale(dpi, 30);
    let x0 = area.left + pad_x;
    let page_w = (area_w - pad_x * 2).max(scale(dpi, 200)).min(scale(dpi, 820));
    unsafe { fill(hdc, (area.left, area.top, area.right, area.bottom), pc.content_bg) };

    let error_text = match &st.online_phase {
        OnlinePhase::Failed(error) => Some(super::fill(t.online_failed, error)),
        _ => None,
    };
    let sentence = st.current_word.clone();
    let editing = st.inline_edit.is_some() && st.inline_edit_width > 0;
    let icon_box = scale(dpi, 28);
    let icon_gap = scale(dpi, 6);
    let sentence_max_w = (page_w - icon_box - icon_gap).max(scale(dpi, 120));
    let token_labels: Vec<String> = st.inline_tokens.iter().map(|p| p.surface.clone()).collect();
    let loading = st.inline_token_loading;
    let need_sudachi = st.inline_token_need_sudachi;

    let mut y = area.top + pad_top;
    let error_h = if let Some(err) = error_text.as_deref() {
        let mut h = scale(dpi, 20);
        if let Some(_f) = FontGuard::new(hdc, dpi, 14, 400, "Segoe UI") {
            h = wrapped_text_height(hdc, err, page_w).max(scale(dpi, 20));
        }
        h
    } else { 0 };
    let error_y = y;
    if error_text.is_some() { y += error_h + scale(dpi, 12); }

    let kicker_y = y;
    let kicker_h = scale(dpi, 16);
    y += kicker_h + scale(dpi, 10);

    let sentence_y = y;
    // Keep the actual drawn text height separate from the 32 px minimum used
    // for vertical spacing: for a single short line the clamped height would
    // otherwise pull the pencil icon toward the bottom of the blank area.
    let (sentence_h, sentence_text_h) = if let Some(_f) = FontGuard::new(hdc, dpi, 19, 600, "Segoe UI") {
        let measured = wrapped_text_height(hdc, &sentence, sentence_max_w);
        (measured.max(scale(dpi, 32)), measured.max(scale(dpi, 16)))
    } else {
        (scale(dpi, 32), scale(dpi, 16))
    };
    y += sentence_h + scale(dpi, 22);

    let tile_h = scale(dpi, 74);
    let tile_gap = scale(dpi, 14);
    let tiles_y = y;
    let stacked = page_w < scale(dpi, 560);
    let mut tiles_un = [(0, 0, 0, 0); 2];
    let tiles_bottom;
    if stacked {
        let vgap = scale(dpi, 10);
        tiles_un[0] = (x0, tiles_y, x0 + page_w, tiles_y + tile_h);
        tiles_un[1] = (x0, tiles_y + tile_h + vgap, x0 + page_w, tiles_y + tile_h * 2 + vgap);
        tiles_bottom = tiles_y + tile_h * 2 + vgap;
    } else {
        let tw = (page_w - tile_gap) / 2;
        tiles_un[0] = (x0, tiles_y, x0 + tw, tiles_y + tile_h);
        tiles_un[1] = (x0 + tw + tile_gap, tiles_y, x0 + tw + tile_gap + tw, tiles_y + tile_h);
        tiles_bottom = tiles_y + tile_h;
    }

    let show_tokens = !token_labels.is_empty() || loading || need_sudachi;
    let divider_y = tiles_bottom + scale(dpi, 26);
    let heading_y = divider_y + 1 + scale(dpi, 16);
    let heading_h = scale(dpi, 16);
    let tokens_y = heading_y + heading_h + scale(dpi, 11);
    let mut chips_un: Vec<(i32, i32, i32, i32)> = Vec::new();
    let mut page_bottom = tiles_bottom;
    if show_tokens {
        if token_labels.is_empty() {
            page_bottom = tokens_y + scale(dpi, 20);
        } else {
            if let Some(_f) = FontGuard::new(hdc, dpi, 13, 400, "Segoe UI") {
                let chip_h = scale(dpi, 30);
                let gap_x = scale(dpi, 9);
                let gap_y = scale(dpi, 9);
                let mut cx = x0;
                let mut cy = tokens_y;
                for label in &token_labels {
                    let tw = text_extent_width(hdc, label);
                    let cw = (tw + scale(dpi, 24)).min(page_w).max(scale(dpi, 36));
                    if cx > x0 && cx + cw > x0 + page_w {
                        cx = x0;
                        cy += chip_h + gap_y;
                    }
                    chips_un.push((cx, cy, cx + cw, cy + chip_h));
                    cx += cw + gap_x;
                }
                page_bottom = cy + chip_h;
            } else {
                page_bottom = tokens_y + scale(dpi, 30);
            }
        }
    }

    let available = (area.bottom - area.top - pad_top - pad_bottom).max(1);
    let total_h = (page_bottom - (area.top + pad_top)).max(0);
    st.native_max_scroll = (total_h - available).max(0);
    let scroll = st.native_scroll.clamp(0, st.native_max_scroll);
    st.native_scroll = scroll;
    let offset = -scroll;

    if let Some(err) = error_text.as_deref() {
        if let Some(_f) = FontGuard::new(hdc, dpi, 14, 400, "Segoe UI") {
            unsafe {
                text(
                    hdc, err,
                    RECT { left: x0, top: error_y + offset, right: x0 + page_w, bottom: error_y + offset + error_h },
                    c.secondary, DT_LEFT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX | DT_TOP,
                );
            }
        }
    }

    let ky = kicker_y + offset;
    let info = scale(dpi, 13);
    unsafe {
        draw_info_icon(
            hdc,
            (x0, ky + (kicker_h - info) / 2, x0 + info, ky + (kicker_h + info) / 2),
            pc.muted, dpi,
        );
    }
    if let Some(_f) = FontGuard::new(hdc, dpi, 12, 400, "Segoe UI") {
        unsafe {
            text(
                hdc, t.online_empty_heading,
                RECT { left: x0 + scale(dpi, 18), top: ky, right: x0 + page_w, bottom: ky + kicker_h },
                pc.muted, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        }
    }

    let sy = sentence_y + offset;
    let mut text_w = 0;
    let mut line_h = scale(dpi, 26);
    if let Some(_f) = FontGuard::new(hdc, dpi, 19, 600, "Segoe UI") {
        unsafe {
            text_w = last_line_width(hdc, &sentence, sentence_max_w);
            line_h = wrapped_text_height(hdc, "Ag", sentence_max_w).max(scale(dpi, 16));
            if !editing {
                text(
                    hdc, &sentence,
                    RECT {
                        left: x0, top: sy,
                        right: x0 + sentence_max_w, bottom: sy + sentence_h,
                    },
                    pc.text, DT_LEFT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX | DT_TOP,
                );
            }
        }
    }
    let sentence_rect = (x0, sy, x0 + sentence_max_w, sy + sentence_h);
    st.native_edit_text_width = text_w;
    st.native_sentence_rect = Some(sentence_rect);
    if editing {
        // No check icon during edit: save with Enter or by leaving/clicking
        // outside the editor. Only the accent border marks edit state.
        st.native_edit_icon_rect = None;
        st.native_edit_hover = false;
        if let Some(edit) = st.inline_edit.as_ref() {
            edit.set_bounds(sentence_rect);
        }
    } else {
        let ix = (x0 + text_w + icon_gap).clamp(x0, x0 + page_w - icon_box);
        // Align the icon's center with the last rendered text line, not the
        // midpoint of a multi-line block or of the minimum-height container.
        let cy = sy + sentence_text_h - line_h / 2;
        let iy = cy - icon_box / 2;
        let icon_rect = (ix, iy, ix + icon_box, iy + icon_box);
        st.native_edit_icon_rect = Some(icon_rect);
        let hovered = st.native_edit_hover;
        if hovered {
            unsafe { round_rect(hdc, icon_rect, pc.chip_hover_bg, pc.chip_hover_border, scale(dpi, 6)) };
        }
        let pad = scale(dpi, 6);
        let inner = (ix + pad, iy + pad, ix + icon_box - pad, iy + icon_box - pad);
        unsafe {
            draw_pencil_icon(hdc, dpi, inner, if hovered { pc.icon_blue_fg } else { pc.muted });
        }
    }

    let hover1 = st.native_hover == 1;
    let hover2 = st.native_hover == 2;
    let tile1 = shift_rect(tiles_un[0], offset);
    let tile2 = shift_rect(tiles_un[1], offset);
    draw_action_tile(hdc, dpi, tile1, &pc, true, hover1, t);
    draw_action_tile(hdc, dpi, tile2, &pc, false, hover2, t);
    st.native_link_rect = Some(tile1);
    st.native_scissors_rect = Some(tile2);

    st.native_token_rects.clear();
    if show_tokens {
        unsafe { fill(hdc, (x0, divider_y + offset, x0 + page_w, divider_y + offset + 1), pc.divider) };
        if let Some(_f) = FontGuard::new(hdc, dpi, 12, 400, "Segoe UI") {
            unsafe {
                text(
                    hdc, t.inline_tokens_heading,
                    RECT {
                        left: x0, top: heading_y + offset,
                        right: x0 + page_w, bottom: heading_y + offset + heading_h,
                    },
                    pc.muted, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
            }
        }
        if token_labels.is_empty() {
            let status = if need_sudachi { t.inline_tokens_need_sudachi } else { t.inline_tokens_loading };
            if let Some(_f) = FontGuard::new(hdc, dpi, 13, 400, "Segoe UI") {
                unsafe {
                    text(
                        hdc, status,
                        RECT {
                            left: x0, top: tokens_y + offset,
                            right: x0 + page_w, bottom: tokens_y + offset + scale(dpi, 20),
                        },
                        pc.muted, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                    );
                }
            }
        } else {
            let mut hover_token = st.native_token_hover;
            if hover_token.map(|i| i >= token_labels.len()).unwrap_or(false) {
                hover_token = None;
                st.native_token_hover = None;
            }
            let shifted: Vec<(i32, i32, i32, i32)> = chips_un.iter().map(|&r| shift_rect(r, offset)).collect();
            if let Some(_f) = FontGuard::new(hdc, dpi, 13, 400, "Segoe UI") {
                for (i, (rect, label)) in shifted.iter().zip(token_labels.iter()).enumerate() {
                    let hovered = hover_token == Some(i);
                    let (bg, border) = if hovered {
                        (pc.chip_hover_bg, pc.chip_hover_border)
                    } else {
                        (pc.chip_bg, pc.chip_border)
                    };
                    unsafe {
                        round_rect(hdc, *rect, bg, border, scale(dpi, 15));
                        text(
                            hdc, label,
                            RECT { left: rect.0 + scale(dpi, 4), top: rect.1, right: rect.2 - scale(dpi, 4), bottom: rect.3 },
                            pc.chip_text,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                        );
                    }
                }
            }
            st.native_token_rects = shifted;
        }
    }
}

fn draw_action_tile(
    hdc: HDC, dpi: u32, rect: (i32, i32, i32, i32), pc: &EmptyPageColors,
    translate: bool, hovered: bool, t: &win_shell::Strings,
) {
    let (bg, border) = match (translate, hovered) {
        (true, true) => (pc.tile_blue_hover, pc.tile_blue_hover_border),
        (true, false) => (pc.tile_blue_bg, pc.tile_blue_border),
        (false, true) => (pc.tile_orange_hover, pc.tile_orange_hover_border),
        (false, false) => (pc.tile_orange_bg, pc.tile_orange_border),
    };
    unsafe { round_rect(hdc, rect, bg, border, scale(dpi, 12)) };
    let row_h = rect.3 - rect.1;
    let icon_box = scale(dpi, 34);
    let icon_x = rect.0 + scale(dpi, 15);
    let icon_y = rect.1 + (row_h - icon_box) / 2;
    let (ibg, ifg) = if translate {
        (pc.icon_blue_bg, pc.icon_blue_fg)
    } else {
        (pc.icon_orange_bg, pc.icon_orange_fg)
    };
    unsafe {
        round_rect(hdc, (icon_x, icon_y, icon_x + icon_box, icon_y + icon_box), ibg, ibg, scale(dpi, 9));
    }
    let icon = scale(dpi, 19);
    let icon_rect = (icon_x + (icon_box - icon) / 2, icon_y + (icon_box - icon) / 2,
        icon_x + (icon_box - icon) / 2 + icon, icon_y + (icon_box - icon) / 2 + icon);
    if translate {
        unsafe { draw_translate_icon(hdc, dpi, icon_rect, ifg) };
    } else {
        unsafe { draw_scissors_icon(hdc, dpi, icon_rect, ifg, ibg) };
    }
    let chev = scale(dpi, 16);
    let chev_x = rect.2 - scale(dpi, 13) - chev;
    let chev_y = rect.1 + (row_h - chev) / 2;
    unsafe { draw_chevron(hdc, dpi, (chev_x, chev_y, chev_x + chev, chev_y + chev), pc.chevron) };

    let text_l = icon_x + icon_box + scale(dpi, 12);
    let text_r = (chev_x - scale(dpi, 6)).max(text_l + scale(dpi, 40));
    let title_h = scale(dpi, 20);
    let desc_h = scale(dpi, 17);
    let gap = scale(dpi, 3);
    let text_y = rect.1 + (row_h - (title_h + desc_h + gap)) / 2;
    let title = if translate { t.online_card_translate_title } else { t.online_card_pick_title };
    let desc = if translate { t.online_card_translate_desc } else { t.online_card_pick_desc };
    if let Some(_f) = FontGuard::new(hdc, dpi, 15, 600, "Segoe UI") {
        unsafe {
            text(
                hdc, title,
                RECT { left: text_l, top: text_y, right: text_r, bottom: text_y + title_h },
                pc.text, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        }
        if let Some(_f2) = FontGuard::new(hdc, dpi, 12, 400, "Segoe UI") {
            unsafe {
                text(
                    hdc, desc,
                    RECT {
                        left: text_l, top: text_y + title_h + gap,
                        right: text_r, bottom: text_y + title_h + gap + desc_h,
                    },
                    pc.desc, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
            }
        }
    }
}

fn icon_pen_width(dpi: u32, size: i32) -> i32 {
    ((size as f32 * 2.0 / 24.0).round() as i32).max(scale(dpi, 1)).max(1)
}

unsafe fn draw_info_icon(hdc: HDC, rect: (i32, i32, i32, i32), color: u32, dpi: u32) {
    let (l, t, r, b) = rect;
    let size = (r - l).min(b - t).max(4);
    let cx = l + (r - l) / 2;
    let cy = t + (b - t) / 2;
    let rad = (size / 2).max(2);
    unsafe {
        let pen = CreatePen(PS_SOLID, scale(dpi, 1).max(1), color);
        if pen.is_null() { return; }
        let old_pen = SelectObject(hdc, pen);
        let old_brush = SelectObject(hdc, GetStockObject(HOLLOW_BRUSH));
        Ellipse(hdc, cx - rad, cy - rad, cx + rad, cy + rad);
        MoveToEx(hdc, cx, cy - rad / 4, std::ptr::null_mut());
        LineTo(hdc, cx, cy + rad / 3);
        let dot_r = (rad / 6).max(1);
        let dot = CreateSolidBrush(color);
        if !dot.is_null() {
            SelectObject(hdc, dot);
            Ellipse(hdc, cx - dot_r, cy - rad / 2 - dot_r, cx + dot_r, cy - rad / 2 + dot_r);
            SelectObject(hdc, old_brush);
            DeleteObject(dot);
        }
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
    }
}

unsafe fn draw_translate_icon(hdc: HDC, dpi: u32, rect: (i32, i32, i32, i32), color: u32) {
    let (l, t, r, b) = rect;
    let size = (r - l).min(b - t).max(8) as f32;
    let ox = l as f32 + ((r - l) as f32 - size) / 2.0;
    let oy = t as f32 + ((b - t) as f32 - size) / 2.0;
    let k = size / 24.0;
    let p = |x: f32, y: f32| -> (i32, i32) {
        ((ox + x * k).round() as i32, (oy + y * k).round() as i32)
    };
    let pen_w = icon_pen_width(dpi, size as i32);
    unsafe {
        let pen = CreatePen(PS_SOLID, pen_w, color);
        if pen.is_null() { return; }
        let old_pen = SelectObject(hdc, pen);
        let lines: &[&[(f32, f32)]] = &[
            &[(5.0, 8.0), (11.0, 14.0)],
            &[(4.0, 14.0), (10.0, 8.0), (12.0, 5.0)],
            &[(2.0, 5.0), (14.0, 5.0)],
            &[(7.0, 2.0), (8.0, 2.0)],
            &[(22.0, 22.0), (17.0, 12.0), (12.0, 22.0)],
            &[(14.0, 18.0), (20.0, 18.0)],
        ];
        for poly in lines {
            if let Some(&(x0, y0)) = poly.first() {
                let (px, py) = p(x0, y0);
                MoveToEx(hdc, px, py, std::ptr::null_mut());
                for &(x, y) in &poly[1..] {
                    let (qx, qy) = p(x, y);
                    LineTo(hdc, qx, qy);
                }
            }
        }
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
    }
}

unsafe fn draw_chevron(hdc: HDC, dpi: u32, rect: (i32, i32, i32, i32), color: u32) {
    let (l, t, r, b) = rect;
    let size = (r - l).min(b - t).max(8) as f32;
    let ox = l as f32 + ((r - l) as f32 - size) / 2.0;
    let oy = t as f32 + ((b - t) as f32 - size) / 2.0;
    let k = size / 24.0;
    let p = |x: f32, y: f32| -> (i32, i32) {
        ((ox + x * k).round() as i32, (oy + y * k).round() as i32)
    };
    unsafe {
        let pen = CreatePen(PS_SOLID, icon_pen_width(dpi, size as i32), color);
        if pen.is_null() { return; }
        let old_pen = SelectObject(hdc, pen);
        let (x0, y0) = p(9.0, 6.0);
        let (x1, y1) = p(15.0, 12.0);
        let (x2, y2) = p(9.0, 18.0);
        MoveToEx(hdc, x0, y0, std::ptr::null_mut());
        LineTo(hdc, x1, y1);
        LineTo(hdc, x2, y2);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
    }
}

/// Scissors icon used inside the orange tile; blades/open jaw point left and
/// handles are on the right, consistent with the previous picker button.
unsafe fn draw_scissors_icon(
    hdc: HDC, dpi: u32, rect: (i32, i32, i32, i32), color: u32, ring_bg: u32,
) {
    let (l, t, r, b) = rect;
    let size = (r - l).min(b - t).max(8);
    let l = l + ((r - l) - size) / 2;
    let t = t + ((b - t) - size) / 2;
    let w = size;
    let h = size;
    let pen_w = icon_pen_width(dpi, size);
    unsafe {
        let pen = CreatePen(PS_SOLID, pen_w, color);
        if pen.is_null() { return; }
        let old_pen = SelectObject(hdc, pen);
        let old_brush = SelectObject(hdc, GetStockObject(HOLLOW_BRUSH));
        SetBkMode(hdc, TRANSPARENT as i32);
        let tip_top = (l + w * 18 / 100, t + h * 20 / 100);
        let tip_bottom = (l + w * 18 / 100, t + h * 80 / 100);
        let handle_top = (l + w * 78 / 100, t + h * 22 / 100);
        let handle_bottom = (l + w * 78 / 100, t + h * 78 / 100);
        let pivot = (l + w * 48 / 100, t + h * 50 / 100);
        MoveToEx(hdc, tip_top.0, tip_top.1, std::ptr::null_mut());
        LineTo(hdc, handle_bottom.0, handle_bottom.1);
        MoveToEx(hdc, tip_bottom.0, tip_bottom.1, std::ptr::null_mut());
        LineTo(hdc, handle_top.0, handle_top.1);
        let ring_bg_brush = CreateSolidBrush(ring_bg);
        if !ring_bg_brush.is_null() {
            SelectObject(hdc, ring_bg_brush);
            let rad = (w * 16 / 100).max(2);
            Ellipse(hdc, handle_top.0 - rad, handle_top.1 - rad, handle_top.0 + rad, handle_top.1 + rad);
            Ellipse(hdc, handle_bottom.0 - rad, handle_bottom.1 - rad, handle_bottom.0 + rad, handle_bottom.1 + rad);
            SelectObject(hdc, old_brush);
            DeleteObject(ring_bg_brush);
        }
        let pin_brush = CreateSolidBrush(color);
        if !pin_brush.is_null() {
            SelectObject(hdc, pin_brush);
            let pr = (w * 8 / 100).max(1);
            Ellipse(hdc, pivot.0 - pr, pivot.1 - pr, pivot.0 + pr, pivot.1 + pr);
            SelectObject(hdc, old_brush);
            DeleteObject(pin_brush);
        }
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
    }
}

/// Android `EntryRenderer.kt`: `.edc-head` is a full-width muted strip with
/// 12px vertical / 16px horizontal padding, 14px text, a bottom hairline, and
/// the engine name as section title. The first section has no top border.
fn draw_online_header(st: &mut AppSink, hdc: HDC, area: RECT, title: &str, c: &Colors) -> i32 {
    let head_h = scale(st.dpi, 47);
    unsafe { fill(hdc, (area.left, area.top, area.right, area.top + head_h), c.head_bg) };
    unsafe { fill(hdc, (area.left, area.top + head_h - 1, area.right, area.top + head_h), c.head_border) };
    if let Some(_f) = FontGuard::new(hdc, st.dpi, 14, 400, "Segoe UI") {
        let pad = scale(st.dpi, 16);
        let rect = RECT {
            left: area.left + pad,
            top: area.top,
            right: (area.right - pad).max(area.left + pad),
            bottom: area.top + head_h - 1,
        };
        unsafe {
            text(
                hdc, title, rect, c.head_text,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }
    }
    head_h
}

/// Lightweight native Markdown renderer for online translations, keeping the
/// WebCore process unnecessary for non-dictionary content.
fn paint_markdown(
    st: &mut AppSink, hdc: HDC, area: RECT, markdown: &str, title: Option<&str>, c: &Colors,
) {
    let pad_x = scale(st.dpi, 16);
    let pad_top = scale(st.dpi, 24);
    let pad_bottom = scale(st.dpi, 30);
    let head_h = title.map(|t| draw_online_header(st, hdc, area, t, c)).unwrap_or(0);
    let body_top = area.top + head_h;
    let saved = unsafe { SaveDC(hdc) };
    unsafe { IntersectClipRect(hdc, area.left, body_top, area.right, area.bottom) };
    let left = area.left + pad_x;
    let max_w = (area.right - area.left - pad_x * 2).max(80);
    let mut y = body_top + pad_top - st.native_scroll;
    let mut in_code = false;
    let mut code_buf = String::new();

    let flush_code = |st: &mut AppSink, hdc: HDC, y: &mut i32, code_buf: &mut String| {
        if code_buf.is_empty() { return; }
        let code = std::mem::take(code_buf);
        if let Some(_f) = FontGuard::new(hdc, st.dpi, 13, 400, "Consolas") {
            let mut r = RECT { left: left + scale(st.dpi, 12), top: *y + scale(st.dpi, 8), right: left + max_w - scale(st.dpi, 12), bottom: 0 };
            let w = crate::to_wide(&code);
            unsafe {
                DrawTextW(hdc, w.as_ptr(), w.len() as i32 - 1, &mut r, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL | DT_CALCRECT);
            }
            let h = (r.bottom - r.top).max(scale(st.dpi, 18));
            unsafe { fill(hdc, (left, *y, left + max_w, *y + h + scale(st.dpi, 16)), c.hover) };
            let mut draw = RECT { left: left + scale(st.dpi, 12), top: *y + scale(st.dpi, 8), right: left + max_w - scale(st.dpi, 12), bottom: *y + h + scale(st.dpi, 8) };
            unsafe {
                SetBkMode(hdc, 1);
                SetTextColor(hdc, c.text);
                DrawTextW(hdc, w.as_ptr(), w.len() as i32 - 1, &mut draw, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL);
            }
            *y += h + scale(st.dpi, 20);
        }
    };

    for raw in markdown.lines() {
        let line = raw.trim_end();
        if line.trim_start().starts_with("```") {
            if in_code {
                flush_code(st, hdc, &mut y, &mut code_buf);
                in_code = false;
            } else {
                in_code = true;
            }
            continue;
        }
        if in_code {
            code_buf.push_str(line);
            code_buf.push('\n');
            continue;
        }
        if line.trim().is_empty() {
            y += scale(st.dpi, 8);
            continue;
        }
        if line.trim() == "---" || line.trim() == "***" {
            unsafe { fill(hdc, (left, y, left + max_w, y + 1), c.divider) };
            y += scale(st.dpi, 12);
            continue;
        }
        let heading = line.chars().take_while(|&ch| ch == '#').count();
        if heading > 0 && line[heading..].starts_with(' ') {
            let px = match heading { 1 => 21, 2 => 19, 3 => 17, _ => 16 };
            let content = line[heading..].trim();
            if let Some(_f) = FontGuard::new(hdc, st.dpi, px, 600, "Segoe UI") {
                let mut r = RECT { left, top: y, right: left + max_w, bottom: 0 };
                let w = crate::to_wide(&strip_markup(content));
                unsafe {
                    SetBkMode(hdc, 1);
                    SetTextColor(hdc, c.text);
                    DrawTextW(hdc, w.as_ptr(), w.len() as i32 - 1, &mut r, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL | DT_CALCRECT);
                    let h = r.bottom - r.top;
                    let mut draw = RECT { left, top: y, right: left + max_w, bottom: y + h };
                    DrawTextW(hdc, w.as_ptr(), w.len() as i32 - 1, &mut draw, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL);
                    y += h + scale(st.dpi, 6);
                }
            }
            continue;
        }
        // Table separator row: skip.
        if line.contains('|') && line.chars().all(|ch| ch == '|' || ch == '-' || ch == ':' || ch == ' ') {
            continue;
        }
        let (prefix, content) = if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            ("• ", rest)
        } else if let Some(rest) = line.strip_prefix("> ") {
            ("", rest)
        } else if line.trim_start().starts_with('|') {
            ("", line.trim().trim_matches('|').trim())
        } else {
            ("", line)
        };
        let mut body = String::new();
        body.push_str(prefix);
        if line.starts_with('|') {
            body.push_str(&strip_markup(content).replace('|', "  "));
        } else {
            body.push_str(&strip_markup(content));
        }
        if let Some(_f) = FontGuard::new(hdc, st.dpi, 15, 400, "Segoe UI") {
            let mut r = RECT { left, top: y, right: left + max_w, bottom: 0 };
            let w = crate::to_wide(&body);
            unsafe {
                DrawTextW(hdc, w.as_ptr(), w.len() as i32 - 1, &mut r, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL | DT_CALCRECT);
            }
            let h = r.bottom - r.top;
            let mut draw = RECT { left, top: y, right: left + max_w, bottom: y + h };
            unsafe {
                SetBkMode(hdc, 1);
                SetTextColor(hdc, if line.starts_with("> ") { c.secondary } else { c.text });
                DrawTextW(hdc, w.as_ptr(), w.len() as i32 - 1, &mut draw, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL);
            }
            y += h + scale(st.dpi, 2);
        }
    }
    flush_code(st, hdc, &mut y, &mut code_buf);
    let total = (y + st.native_scroll) - (body_top + pad_top);
    st.native_max_scroll = (total - ((area.bottom - body_top) - pad_top - pad_bottom)).max(0);
    st.native_scroll = st.native_scroll.clamp(0, st.native_max_scroll);
    unsafe { RestoreDC(hdc, saved) };
}

pub(super) fn screen_point_from_client(hwnd: HWND, x: i32, y: i32) -> (i32, i32) {
    let mut p = POINT { x, y };
    unsafe { ClientToScreen(hwnd, &mut p) };
    (p.x, p.y)
}

