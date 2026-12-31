//! Self-drawn top bar shared by the main window and the quick popup.
//!
//! Both window roles use the same vector GDI + 4x supersampled drawing path
//! (no icon-font fallback), so icon shapes, stroke weight and hover chips stay
//! identical. Quick mode additionally draws the rounded outline around its
//! search Edit. Geometry: main actions and window controls sit at the right,
//! while quick actions follow the search box and Close stays pinned right.

use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;

use crate::Theme;
use crate::dpi::scale_size;
use crate::window_role::WindowRole;

pub(crate) const BAR_HEIGHT: i32 = 44;
pub(crate) const BUTTON: i32 = 40;
/// Design C main window: compact 30 DIP monoline buttons, 2 DIP gaps, 8 DIP
/// right padding and a 6 DIP divider margin before the window controls.
const DESIGN_BUTTON: i32 = 30;
const DESIGN_GAP: i32 = 2;
const DESIGN_RIGHT_PAD: i32 = 8;
const DESIGN_SEP_GAP: i32 = 6;
const SEARCH_LEFT: i32 = 8;
const SEARCH_HEIGHT: i32 = 36;
const MAX_SEARCH_WIDTH: i32 = 440;
/// Main-bar title occupies x=16..~76 DIP; actions start after it.
const MAIN_ACTIONS_LEFT: i32 = 104;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BarAction {
    HistoryBack,
    HistoryForward,
    Pronounce,
    Favorite,
    Pin,
    OpenMain,
    Settings,
    Minimize,
    MaximizeRestore,
    Close,
}

/// Functional actions on the left / after the search box. Quick lookup omits
/// minimize; its window controls are only Close pinned at the right edge.
const QUICK_ACTIONS: [BarAction; 6] = [
    BarAction::HistoryBack,
    BarAction::HistoryForward,
    BarAction::Pronounce,
    BarAction::Favorite,
    BarAction::Pin,
    BarAction::OpenMain,
];

const MAIN_ACTIONS: [BarAction; 6] = [
    BarAction::HistoryBack,
    BarAction::HistoryForward,
    BarAction::Pronounce,
    BarAction::Favorite,
    BarAction::Pin,
    BarAction::Settings,
];

const MAIN_WINDOW_ACTIONS: [BarAction; 3] = [
    BarAction::Minimize,
    BarAction::MaximizeRestore,
    BarAction::Close,
];

pub(crate) fn bar_height(dpi: u32) -> i32 {
    scale_size((920, BAR_HEIGHT), dpi).1
}

fn button_size(dpi: u32) -> i32 {
    scale_size((920, BUTTON), dpi).1
}

fn design_button_size(dpi: u32) -> i32 {
    scale_size((920, DESIGN_BUTTON), dpi).1
}

fn design_gap(dpi: u32) -> i32 {
    scale_size((920, DESIGN_GAP), dpi).1
}

fn top_y(_dpi: u32, bar: i32, button: i32) -> i32 {
    ((bar - button) / 2).max(0)
}

/// Logical bounds of the quick-popup search box. The box starts at the far
/// left and is reduced to two thirds of its previous length; the six trailing
/// actions follow its new right edge, while Close stays pinned to the far edge.
pub(crate) fn search_box_rect(width: i32, dpi: u32) -> (i32, i32, i32, i32) {
    let margin = scale_size((920, SEARCH_LEFT), dpi).1;
    let button = button_size(dpi);
    let bar = bar_height(dpi);
    let height = scale_size((920, SEARCH_HEIGHT), dpi).1;
    let reserved = button * (QUICK_ACTIONS.len() as i32 + 1); // actions + Close
    let available = (width - margin - reserved).max(button * 2);
    let max_w = scale_size((920, MAX_SEARCH_WIDTH), dpi).1;
    let previous = available.min(max_w);
    let search_w = (previous * 2 / 3).max(button * 2);
    let top = ((bar - height) / 2).max(0);
    (margin, top, margin + search_w, top + height)
}

/// Bounds of a button in the top bar. Returns `(left, top, right, bottom)`.
pub(crate) fn button_rect(
    action: BarAction, width: i32, dpi: u32, role: WindowRole,
) -> (i32, i32, i32, i32) {
    let button = button_size(dpi);
    let bar = bar_height(dpi);
    let top = top_y(dpi, bar, button);
    if role.is_main() {
        let b = design_button_size(dpi);
        let gap = design_gap(dpi);
        let top = ((bar - b) / 2).max(0);
        if let Some(index) = MAIN_WINDOW_ACTIONS.iter().position(|a| *a == action) {
            let pad = scale_size((920, DESIGN_RIGHT_PAD), dpi).1;
            let close_left = width - pad - b;
            let left = close_left - (MAIN_WINDOW_ACTIONS.len() as i32 - 1 - index as i32) * (b + gap);
            return (left, top, left + b, top + b);
        }
        let pad = scale_size((920, DESIGN_RIGHT_PAD), dpi).1;
        let sep = scale_size((920, DESIGN_SEP_GAP), dpi).1;
        let close_left = width - pad - b;
        let min_left = close_left - 2 * (b + gap);
        let settings_right = min_left - gap - sep;
        let settings_left = settings_right - b;
        let index = MAIN_ACTIONS.iter().position(|a| *a == action).unwrap_or(5) as i32;
        let last = (MAIN_ACTIONS.len() - 1) as i32;
        let left = settings_left - (last - index) * (b + gap);
        return (left, top, left + b, top + b);
    }
    if action == BarAction::Close {
        let left = width - button;
        return (left, top, left + button, top + button);
    }
    let (_, _, search_right, _) = search_box_rect(width, dpi);
    let index = QUICK_ACTIONS.iter().position(|a| *a == action).unwrap_or(0) as i32;
    let left = search_right + index * button;
    (left, top, left + button, top + button)
}

/// Hit testing against the same 40x40 logical rectangles the icons are drawn
/// in, so the clickable area always matches the visible button frame instead
/// of using the full 46 px bar height.
pub(crate) fn action_at(
    x: i32, y: i32, width: i32, dpi: u32, role: WindowRole,
) -> Option<BarAction> {
    let mut all: Vec<BarAction> = Vec::with_capacity(9);
    if role.is_main() {
        all.extend_from_slice(&MAIN_ACTIONS);
        all.extend_from_slice(&MAIN_WINDOW_ACTIONS);
    } else {
        all.extend_from_slice(&QUICK_ACTIONS);
        all.push(BarAction::Close);
    }
    for action in all {
        let (l, t, r, b) = button_rect(action, width, dpi, role);
        if x >= l && x < r && y >= t && y < b {
            return Some(action);
        }
    }
    None
}

pub(crate) fn paint(
    hdc: HDC, width: i32, dpi: u32, theme: Theme, pinned: bool, favorite: bool,
    role: WindowRole, maximized: bool, hovered: Option<BarAction>,
) {
    unsafe {
        paint_design_bar_supersampled(
            hdc, width, dpi, theme, pinned, favorite, role, maximized, hovered,
        );
        // Draw the wordmark on the real DC after downscaling so ClearType
        // text stays crisp; only the icon goes through 4x supersampling.
        if role.is_main() {
            draw_main_brand_text(hdc, dpi, theme.is_dark());
        }
    }
}

fn cr(r: u32, g: u32, b: u32) -> u32 {
    (r & 0xFF) | ((g & 0xFF) << 8) | ((b & 0xFF) << 16)
}

fn blend_cr(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |shift: u32| -> u32 {
        let x = ((a >> shift) & 0xFF) as f32;
        let y = ((b >> shift) & 0xFF) as f32;
        ((x + (y - x) * t).round() as u32) & 0xFF
    };
    mix(0) | (mix(8) << 8) | (mix(16) << 16)
}

/// GDI's `Polyline`/`RoundRect`/`Ellipse` are aliased at 1x. Render the whole
/// design-C bar into a 4x offscreen GDI surface using MM_ANISOTROPIC mapping
/// (logical coordinates unchanged, device units multiplied by 4), then
/// downscale with `HALFTONE` area averaging. This mirrors the anti-aliasing
/// treatment already used for the settings toggles and keeps every stroke,
/// arc, gear tooth and rounded hover chip smooth.
unsafe fn paint_design_bar_supersampled(
    hdc: HDC, width: i32, dpi: u32, theme: Theme, pinned: bool, favorite: bool,
    role: WindowRole, maximized: bool, hovered: Option<BarAction>,
) {
    let bar = bar_height(dpi);
    if width <= 0 || bar <= 0 { return; }
    const SS: i32 = 4;
    unsafe {
        let mem = CreateCompatibleDC(hdc);
        if mem.is_null() { return; }
        let bmp = CreateCompatibleBitmap(hdc, width * SS, bar * SS);
        if bmp.is_null() { DeleteDC(mem); return; }
        let old_bmp = SelectObject(mem, bmp);
        SetMapMode(mem, MM_ANISOTROPIC);
        SetWindowExtEx(mem, width, bar, std::ptr::null_mut());
        SetViewportExtEx(mem, width * SS, bar * SS, std::ptr::null_mut());
        paint_design_bar(mem, width, dpi, theme, pinned, favorite, role, maximized, hovered);
        // StretchBlt operates in device pixels on both DCs: restore MM_TEXT
        // before the final blit (otherwise the source rectangle is mapped a
        // second time and only a fraction of the bitmap is copied).
        SetMapMode(mem, MM_TEXT);
        let old_mode = SetStretchBltMode(hdc, HALFTONE);
        SetBrushOrgEx(hdc, 0, 0, std::ptr::null_mut());
        StretchBlt(hdc, 0, 0, width, bar, mem, 0, 0, width * SS, bar * SS, SRCCOPY);
        SetStretchBltMode(hdc, old_mode);
        SelectObject(mem, old_bmp);
        DeleteObject(bmp);
        DeleteDC(mem);
    }
}

/// Design C top bar, used by both the main window and the quick popup.
unsafe fn paint_design_bar(
    hdc: HDC, width: i32, dpi: u32, theme: Theme, pinned: bool, favorite: bool,
    role: WindowRole, maximized: bool, hovered: Option<BarAction>,
) {
    let dark = theme.is_dark();
    let (bg, border, icon, hover, active) = if dark {
        (
            cr(0x1A, 0x20, 0x2B),
            cr(0x26, 0x32, 0x42),
            cr(0x83, 0x91, 0xA6),
            cr(0x22, 0x2C, 0x3E),
            cr(0x8F, 0xAE, 0xFF),
        )
    } else {
        (
            cr(0xFF, 0xFF, 0xFF),
            cr(0xE6, 0xED, 0xF5),
            cr(0x71, 0x80, 0x96),
            cr(0xEE, 0xF4, 0xFB),
            cr(0x3E, 0x70, 0xD8),
        )
    };
    let bar = bar_height(dpi);
    unsafe {
        fill_rounded(hdc, 0, 0, width, bar, 1, bg);
        // Hairline bottom border.
        let line = CreateSolidBrush(border);
        if !line.is_null() {
            let r = RECT { left: 0, top: bar - 1, right: width, bottom: bar };
            FillRect(hdc, &r, line);
            DeleteObject(line);
        }
        SetBkMode(hdc, 1);
        if role.is_main() {
            draw_main_brand_icon(hdc, dpi, dark);
            for action in MAIN_ACTIONS {
                let is_active = (pinned && action == BarAction::Pin)
                    || (favorite && action == BarAction::Favorite);
                draw_design_action(
                    hdc, action, width, dpi, WindowRole::Main, icon, hover, active, is_active,
                    hovered == Some(action),
                );
            }
            // Divider between the action cluster and the window controls.
            let (min_l, _, _, _) =
                button_rect(BarAction::Minimize, width, dpi, WindowRole::Main);
            let dx = min_l - scale_size((920, 4), dpi).1;
            let gap_y = scale_size((920, 7), dpi).1;
            let top = bar / 2 - gap_y;
            let bottom = bar / 2 + gap_y;
            let sep_col = if dark {
                cr(0x33, 0x40, 0x54)
            } else {
                blend_cr(bg, cr(0x82, 0x8E, 0x9E), 0.28)
            };
            let sep_pen = CreatePen(0, 1, sep_col);
            if !sep_pen.is_null() {
                let old = SelectObject(hdc, sep_pen);
                MoveToEx(hdc, dx, top, std::ptr::null_mut());
                LineTo(hdc, dx, bottom);
                SelectObject(hdc, old);
                DeleteObject(sep_pen);
            }
            for action in MAIN_WINDOW_ACTIONS {
                draw_design_window_button(
                    hdc, action, width, dpi, WindowRole::Main, icon, hover,
                    hovered == Some(action), maximized,
                );
            }
        } else {
            // Rounded outline around the quick search Edit child, matching the
            // main-window input styling.
            let (left, top, right, bottom) = search_box_rect(width, dpi);
            let pen = CreatePen(0, 1, icon);
            if !pen.is_null() {
                let old_pen = SelectObject(hdc, pen);
                let r = scale_size((920, 10), dpi).1;
                let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
                RoundRect(hdc, left, top, right, bottom, r, r);
                SelectObject(hdc, old_brush);
                SelectObject(hdc, old_pen);
                DeleteObject(pen);
            }
            for action in QUICK_ACTIONS {
                let is_active = (pinned && action == BarAction::Pin)
                    || (favorite && action == BarAction::Favorite);
                draw_design_action(
                    hdc, action, width, dpi, WindowRole::Quick, icon, hover, active, is_active,
                    hovered == Some(action),
                );
            }
            draw_design_window_button(
                hdc, BarAction::Close, width, dpi, WindowRole::Quick, icon, hover,
                hovered == Some(BarAction::Close), false,
            );
        }
    }
}

fn brand_px(dpi: u32, v: i32) -> i32 {
    scale_size((920, v), dpi).1.max(1)
}

/// Blue rounded-square open-book app mark for the main-window top bar.
/// Drawn in the 4x supersampled pass so curves and polygon edges stay smooth.
unsafe fn draw_main_brand_icon(hdc: HDC, dpi: u32, dark: bool) {
    let bar = bar_height(dpi);
    let size = brand_px(dpi, 22);
    let left = brand_px(dpi, 16);
    let top = ((bar - size) / 2).max(0);
    let radius = brand_px(dpi, 5) * 2;
    let base = if dark { cr(0x2E, 0x66, 0xD0) } else { cr(0x35, 0x72, 0xDC) };
    unsafe {
        let brush = CreateSolidBrush(base);
        let pen = CreatePen(PS_SOLID, 1, base);
        if !brush.is_null() && !pen.is_null() {
            let old_brush = SelectObject(hdc, brush);
            let old_pen = SelectObject(hdc, pen);
            RoundRect(hdc, left, top, left + size, top + size, radius, radius);
            SelectObject(hdc, old_pen);
            SelectObject(hdc, old_brush);
        }
        if !pen.is_null() { DeleteObject(pen); }
        if !brush.is_null() { DeleteObject(brush); }
    }
    let k = size as f32 / 22.0;
    let white = cr(0xFA, 0xFC, 0xFF);
    let left_page = [(4.2, 6.4), (10.2, 8.1), (10.2, 16.7), (4.2, 15.1)];
    let right_page = [(17.8, 6.4), (11.8, 8.1), (11.8, 16.7), (17.8, 15.1)];
    let bookmark = [(13.4, 15.3), (16.2, 15.0), (16.2, 19.2), (14.8, 18.3), (13.4, 19.2)];
    unsafe {
        fill_brand_polygon(hdc, left, top, k, &left_page, white);
        fill_brand_polygon(hdc, left, top, k, &right_page, white);
        fill_brand_polygon(hdc, left, top, k, &bookmark, cr(0xF7, 0x8A, 0x3A));
        stroke_brand_polyline(hdc, left, top, k, &[(10.2, 8.1), (9.9, 12.2), (10.2, 16.7)], cr(0x8F, 0xB4, 0xF4), 1);
    }
}

unsafe fn brand_points(ox: i32, oy: i32, k: f32, pts: &[(f32, f32)]) -> Vec<POINT> {
    pts.iter().map(|&(x, y)| {
        POINT {
            x: ox + (x * k).round() as i32,
            y: oy + (y * k).round() as i32,
        }
    }).collect()
}

unsafe fn fill_brand_polygon(
    hdc: HDC, ox: i32, oy: i32, k: f32, pts: &[(f32, f32)], color: u32,
) {
    let mut p = unsafe { brand_points(ox, oy, k, pts) };
    unsafe {
        let brush = CreateSolidBrush(color);
        if !brush.is_null() && !p.is_empty() {
            let old = SelectObject(hdc, brush);
            Polygon(hdc, p.as_mut_ptr(), p.len() as i32);
            SelectObject(hdc, old);
            DeleteObject(brush);
        }
    }
}

unsafe fn stroke_brand_polyline(
    hdc: HDC, ox: i32, oy: i32, k: f32, pts: &[(f32, f32)], color: u32, width: i32,
) {
    let p = unsafe { brand_points(ox, oy, k, pts) };
    if p.len() < 2 { return; }
    unsafe {
        let pen = CreatePen(PS_SOLID, width.max(1), color);
        if !pen.is_null() {
            let old = SelectObject(hdc, pen);
            MoveToEx(hdc, p[0].x, p[0].y, std::ptr::null_mut());
            for pt in &p[1..] { LineTo(hdc, pt.x, pt.y); }
            SelectObject(hdc, old);
            DeleteObject(pen);
        }
    }
}

unsafe fn draw_main_brand_text(hdc: HDC, dpi: u32, dark: bool) {
    let bar = bar_height(dpi);
    let size = brand_px(dpi, 22);
    let text_left = brand_px(dpi, 16) + size + brand_px(dpi, 8);
    let font = crate::ui_font::segoe_ui(hdc, dpi, 15, true);
    if font.is_null() { return; }
    unsafe {
        let old_font = SelectObject(hdc, font as HGDIOBJ);
        let old_bk = SetBkMode(hdc, TRANSPARENT as i32);
        let old_color = SetTextColor(hdc, if dark { cr(0xE8, 0xEE, 0xF7) } else { cr(0x1F, 0x2A, 0x37) });
        let mut rc = RECT {
            left: text_left,
            top: 0,
            right: text_left + brand_px(dpi, 120),
            bottom: bar,
        };
        let mut label: Vec<u16> = "EasyDict".encode_utf16().collect();
        DrawTextW(
            hdc, label.as_mut_ptr(), label.len() as i32, &mut rc,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        SetTextColor(hdc, old_color);
        SetBkMode(hdc, old_bk);
        SelectObject(hdc, old_font);
        DeleteObject(font as HGDIOBJ);
    }
}

unsafe fn draw_design_action(
    hdc: HDC, action: BarAction, width: i32, dpi: u32, role: WindowRole, icon: u32,
    hover: u32, active: u32, is_active: bool, hovered: bool,
) {
    let rect = button_rect(action, width, dpi, role);
    if hovered {
        unsafe { fill_rounded(hdc, rect.0, rect.1, rect.2, rect.3, scale_size((920, 7), dpi).1.max(2), hover) };
    }
    unsafe { draw_design_icon(hdc, action, rect, dpi, if is_active { active } else { icon }, is_active) };
}

unsafe fn draw_design_window_button(
    hdc: HDC, action: BarAction, width: i32, dpi: u32, role: WindowRole, icon: u32,
    hover: u32, hovered: bool, maximized: bool,
) {
    let rect = button_rect(action, width, dpi, role);
    if hovered {
        unsafe { fill_rounded(hdc, rect.0, rect.1, rect.2, rect.3, scale_size((920, 7), dpi).1.max(2), hover) };
    }
    unsafe { draw_design_window_icon(hdc, action, rect, dpi, icon, maximized) };
}

struct IconGrid {
    ox: f32,
    oy: f32,
    k: f32,
}

impl IconGrid {
    fn new(rect: (i32, i32, i32, i32), dpi: u32, size_dip: i32) -> Self {
        let size = scale_size((920, size_dip), dpi).1.max(8) as f32;
        let ox = rect.0 as f32 + ((rect.2 - rect.0) as f32 - size) / 2.0;
        let oy = rect.1 as f32 + ((rect.3 - rect.1) as f32 - size) / 2.0;
        Self { ox, oy, k: size / 24.0 }
    }
    fn p(&self, x: f32, y: f32) -> (i32, i32) {
        ((self.ox + x * self.k).round() as i32, (self.oy + y * self.k).round() as i32)
    }
    fn pen_w(&self, dpi: u32) -> i32 {
        ((self.k * 24.0 * 1.8 / 24.0).round() as i32).max(scale_size((920, 1), dpi).1).max(1)
    }
}

unsafe fn stroke_polyline(hdc: HDC, grid: &IconGrid, pts: &[(f32, f32)], close: bool) {
    if pts.is_empty() { return; }
    let (mut x, mut y) = grid.p(pts[0].0, pts[0].1);
    unsafe { MoveToEx(hdc, x, y, std::ptr::null_mut()) };
    for &(px, py) in &pts[1..] {
        let (nx, ny) = grid.p(px, py);
        unsafe { LineTo(hdc, nx, ny) };
        x = nx;
        y = ny;
    }
    if close {
        let (sx, sy) = grid.p(pts[0].0, pts[0].1);
        unsafe { LineTo(hdc, sx, sy) };
    }
}

unsafe fn circle_path(hdc: HDC, grid: &IconGrid, cx: f32, cy: f32, r: f32) {
    let (l, t) = grid.p(cx - r, cy - r);
    let (rr, bb) = grid.p(cx + r, cy + r);
    unsafe { Ellipse(hdc, l, t, rr, bb) };
}

unsafe fn draw_design_icon(
    hdc: HDC, action: BarAction, rect: (i32, i32, i32, i32), dpi: u32, color: u32,
    filled: bool,
) {
    let grid = IconGrid::new(rect, dpi, 15);
    unsafe {
        let pen = CreatePen(0, grid.pen_w(dpi), color);
        if pen.is_null() { return; }
        let old_pen = SelectObject(hdc, pen);
        let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
        match action {
            BarAction::HistoryBack => stroke_polyline(hdc, &grid, &[(15.0, 18.0), (9.0, 12.0), (15.0, 6.0)], false),
            BarAction::HistoryForward => stroke_polyline(hdc, &grid, &[(9.0, 6.0), (15.0, 12.0), (9.0, 18.0)], false),
            BarAction::Pronounce => {
                stroke_polyline(
                    hdc, &grid,
                    &[(11.0, 5.0), (6.0, 9.0), (3.0, 9.0), (3.0, 15.0), (6.0, 15.0), (11.0, 19.0), (11.0, 5.0)],
                    false,
                );
                // Right-hand sound arc, sampled every 2 degrees so it reads as
                // a smooth curve instead of a faceted polygon.
                let arc: Vec<(f32, f32)> = (-55..=55).step_by(2).map(|deg| {
                    let a = (deg as f32).to_radians();
                    (13.0 + 5.8 * a.cos(), 12.0 + 5.8 * a.sin())
                }).collect();
                stroke_polyline(hdc, &grid, &arc, false);
            }
            BarAction::Favorite => {
                // Top bar: outline star when idle, filled when active.
                let mut pts = Vec::with_capacity(10);
                for i in 0..10 {
                    let a = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
                    let rad = if i % 2 == 0 { 8.8 } else { 3.9 };
                    pts.push((12.0 + a.cos() * rad, 12.2 + a.sin() * rad));
                }
                if filled {
                    let mut p: Vec<POINT> = pts.iter().map(|&(x, y)| {
                        let (px, py) = grid.p(x, y);
                        POINT { x: px, y: py }
                    }).collect();
                    let brush = CreateSolidBrush(color);
                    if !brush.is_null() {
                        SelectObject(hdc, brush);
                        Polygon(hdc, p.as_mut_ptr(), p.len() as i32);
                        SelectObject(hdc, old_brush);
                        DeleteObject(brush);
                    }
                    // Polygon fill leaves an aliased edge; outline it with the
                    // same pen so it joins the stroke pass cleanly.
                    stroke_polyline(hdc, &grid, &pts, true);
                } else {
                    stroke_polyline(hdc, &grid, &pts, true);
                }
            }
            BarAction::Pin => {
                // Upright thumbtack: flat head, waisted neck, flared base and
                // a needle. Idle is outline; active (pinned) is filled.
                let body = [(9.0, 4.0), (15.0, 4.0), (15.0, 8.0), (17.2, 12.0), (6.8, 12.0), (9.0, 8.0)];
                if filled {
                    let p: Vec<POINT> = body.iter().map(|&(x, y)| {
                        let (px, py) = grid.p(x, y);
                        POINT { x: px, y: py }
                    }).collect();
                    let brush = CreateSolidBrush(color);
                    if !brush.is_null() {
                        SelectObject(hdc, brush);
                        Polygon(hdc, p.as_ptr(), p.len() as i32);
                        SelectObject(hdc, old_brush);
                        DeleteObject(brush);
                    }
                }
                stroke_polyline(hdc, &grid, &body, true);
                stroke_polyline(hdc, &grid, &[(12.0, 12.0), (12.0, 20.5)], false);
            }
            BarAction::OpenMain => {
                // Jump from the quick popup to the persistent main window:
                // an arrow leaving a framed panel.
                stroke_polyline(
                    hdc, &grid,
                    &[(8.0, 5.0), (4.0, 5.0), (4.0, 19.0), (18.0, 19.0), (18.0, 15.0)],
                    false,
                );
                stroke_polyline(hdc, &grid, &[(10.0, 14.0), (20.0, 4.0)], false);
                stroke_polyline(hdc, &grid, &[(14.0, 4.0), (20.0, 4.0), (20.0, 10.0)], false);
            }
            BarAction::Settings => {
                // Eight-tooth cog silhouette + hub hole (recognisable gear
                // rather than a circle with eight radial ticks).
                let mut pts = Vec::with_capacity(48);
                let teeth = 8;
                for i in 0..teeth {
                    let center = i as f32 * 360.0 / teeth as f32 - 90.0;
                    for &(off, rad) in &[
                        (-22.5f32, 6.2f32), (-13.5, 6.2), (-9.5, 8.8), (9.5, 8.8), (13.5, 6.2), (22.5, 6.2),
                    ] {
                        let a = (center + off).to_radians();
                        pts.push((12.0 + a.cos() * rad, 12.0 + a.sin() * rad));
                    }
                }
                stroke_polyline(hdc, &grid, &pts, true);
                circle_path(hdc, &grid, 12.0, 12.0, 2.8);
            }
            _ => {}
        }
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
    }
}

unsafe fn draw_design_window_icon(
    hdc: HDC, action: BarAction, rect: (i32, i32, i32, i32), dpi: u32, color: u32,
    maximized: bool,
) {
    let grid = IconGrid::new(rect, dpi, 15);
    unsafe {
        let pen = CreatePen(0, grid.pen_w(dpi), color);
        if pen.is_null() { return; }
        let old_pen = SelectObject(hdc, pen);
        let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
        match action {
            BarAction::Minimize => stroke_polyline(hdc, &grid, &[(5.0, 12.0), (19.0, 12.0)], false),
            BarAction::MaximizeRestore if maximized => {
                // Restore: back window corner behind a smaller front frame.
                stroke_polyline(
                    hdc, &grid,
                    &[(8.0, 6.0), (18.0, 6.0), (18.0, 16.0)],
                    false,
                );
                stroke_polyline(
                    hdc, &grid,
                    &[(5.0, 9.0), (15.0, 9.0), (15.0, 19.0), (5.0, 19.0)],
                    true,
                );
            }
            BarAction::MaximizeRestore => {
                let (l, t) = grid.p(5.0, 5.0);
                let (r, b) = grid.p(19.0, 19.0);
                Rectangle(hdc, l, t, r + 1, b + 1);
            }
            BarAction::Close => {
                stroke_polyline(hdc, &grid, &[(5.0, 5.0), (19.0, 19.0)], false);
                stroke_polyline(hdc, &grid, &[(19.0, 5.0), (5.0, 19.0)], false);
            }
            _ => {}
        }
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
    }
}

/// Filled rounded hover chip for top-bar buttons.
unsafe fn fill_rounded(
    hdc: HDC, l: i32, t: i32, r: i32, b: i32, radius: i32, color: u32,
) {
    unsafe {
        let brush = CreateSolidBrush(color);
        let pen = CreatePen(0, 1, color);
        if !brush.is_null() && !pen.is_null() {
            let old_brush = SelectObject(hdc, brush);
            let old_pen = SelectObject(hdc, pen);
            RoundRect(hdc, l, t, r, b, radius.max(2), radius.max(2));
            SelectObject(hdc, old_pen);
            SelectObject(hdc, old_brush);
        }
        if !pen.is_null() { DeleteObject(pen); }
        if !brush.is_null() { DeleteObject(brush); }
    }
}