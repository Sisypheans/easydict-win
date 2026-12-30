//! Self-drawn top bar.
//!
//! Geometry follows the Windows design grid: 40x40 logical hit targets on a
//! 46 px bar, 20 px Segoe Fluent Icons centred in each target, and an
//! IME-capable native Edit child for text input. Navigation/action buttons sit
//! left-to-right immediately after the title (main) or the search box (quick);
//! window controls sit at the far right: minimize, maximize/restore, close.
//! The quick popup omits minimize, keeps close pinned right, and uses a search
//! box two thirds as wide as before with the action cluster following it.

use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;

use crate::Theme;
use crate::dpi::scale_size;
use crate::i18n::strings;
use crate::window::wide;

/// Segoe Fluent Icons PUA codepoints.
const GLYPH_BACK: u16 = 0xE72B;
const GLYPH_FORWARD: u16 = 0xE72A;
const GLYPH_VOLUME: u16 = 0xE767;
const GLYPH_FAVORITE: u16 = 0xE734;
const GLYPH_FAVORITE_FILLED: u16 = 0xE735;
const GLYPH_PIN: u16 = 0xE718;
const GLYPH_SETTINGS: u16 = 0xE713;
/// Segoe Fluent Icons "OpenInNewWindow": jump from the quick popup to the
/// persistent main lookup window carrying the current query.
const GLYPH_OPEN_MAIN: u16 = 0xE8A7;
const ICON_FONT: &str = "Segoe Fluent Icons";
const FALLBACK_ICON_FONT: &str = "Segoe MDL2 Assets";

/// COLORREF (0x00BBGGRR) of #E11B22, the active pin/favorite colour.
const PIN_ACTIVE: u32 = 0x0022_1BE1;
/// iced's `button::subtle` hover background: `palette.background.weaker`
/// (`deviate(background, 0.07)` in the iced palette module). Our bar uses the
/// light card #FFFFFF and dark card #2B2B2B as its base.
const HOVER_LIGHT: u32 = 0x00E8E8E8;
const HOVER_DARK: u32 = 0x003D3D3D;

pub(crate) const BAR_HEIGHT: i32 = 44;
pub(crate) const BUTTON: i32 = 40;
/// Design C main window: compact 30 DIP monoline buttons, 2 DIP gaps, 8 DIP
/// right padding and a 6 DIP divider margin before the window controls.
const DESIGN_BUTTON: i32 = 30;
const DESIGN_GAP: i32 = 2;
const DESIGN_RIGHT_PAD: i32 = 8;
const DESIGN_SEP_GAP: i32 = 6;
const ICON: i32 = 20;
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

fn glyph(action: BarAction, favorite: bool) -> u16 {
    match action {
        BarAction::HistoryBack => GLYPH_BACK,
        BarAction::HistoryForward => GLYPH_FORWARD,
        BarAction::Pronounce => GLYPH_VOLUME,
        BarAction::Favorite => if favorite { GLYPH_FAVORITE_FILLED } else { GLYPH_FAVORITE },
        BarAction::Pin => GLYPH_PIN,
        BarAction::OpenMain => GLYPH_OPEN_MAIN,
        BarAction::Settings => GLYPH_SETTINGS,
        BarAction::Minimize | BarAction::MaximizeRestore | BarAction::Close => 0,
    }
}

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
    action: BarAction, width: i32, dpi: u32, main_mode: bool,
) -> (i32, i32, i32, i32) {
    let button = button_size(dpi);
    let bar = bar_height(dpi);
    let top = top_y(dpi, bar, button);
    if main_mode {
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
    x: i32, y: i32, width: i32, dpi: u32, main_mode: bool,
) -> Option<BarAction> {
    let mut all: Vec<BarAction> = Vec::with_capacity(9);
    if main_mode {
        all.extend_from_slice(&MAIN_ACTIONS);
        all.extend_from_slice(&MAIN_WINDOW_ACTIONS);
    } else {
        all.extend_from_slice(&QUICK_ACTIONS);
        all.push(BarAction::Close);
    }
    for action in all {
        let (l, t, r, b) = button_rect(action, width, dpi, main_mode);
        if x >= l && x < r && y >= t && y < b {
            return Some(action);
        }
    }
    None
}

pub(crate) fn paint(
    hdc: HDC, width: i32, dpi: u32, theme: Theme, pinned: bool, favorite: bool,
    main_mode: bool, maximized: bool, hovered: Option<BarAction>,
) {
    let tokens = theme.tokens();
    let hover_bg = match theme {
        Theme::Light => HOVER_LIGHT,
        Theme::Dark => HOVER_DARK,
        Theme::HighContrast => tokens.surface,
    };
    let bar = bar_height(dpi);
    let rect = RECT { left: 0, top: 0, right: width, bottom: bar };
    unsafe {
        let brush = CreateSolidBrush(tokens.card);
        if !brush.is_null() {
            FillRect(hdc, &rect, brush);
            DeleteObject(brush);
        }
        SetBkMode(hdc, 1); // TRANSPARENT
        SetTextColor(hdc, tokens.text);

        if main_mode {
            paint_design_bar_supersampled(hdc, width, dpi, theme, pinned, favorite, hovered);
            return;
        }
        if main_mode {
            draw_title(hdc, dpi, &strings().app_title, tokens.text);
        } else {
            // Rounded outline around the quick search Edit child.
            let (left, top, right, bottom) = search_box_rect(width, dpi);
            let pen = CreatePen(0, 1, tokens.text_secondary);
            if !pen.is_null() {
                let old_pen = SelectObject(hdc, pen);
                let r = scale_size((10, 10), dpi).0;
                RoundRect(hdc, left, top, right, bottom, r, r);
                SelectObject(hdc, old_pen);
                DeleteObject(pen);
            }
        }

        let list: &[BarAction] = if main_mode { &MAIN_ACTIONS } else { &QUICK_ACTIONS };
        let font = icon_font(hdc, dpi);
        if let Some(font) = font {
            let old = SelectObject(hdc, font);
            for action in list {
                draw_button(
                    hdc, *action, width, dpi, main_mode, pinned, favorite,
                    tokens.text, hovered == Some(*action), hover_bg,
                );
            }
            SelectObject(hdc, old);
            DeleteObject(font);
        } else {
            // Fallback: localized labels in the same hit rectangles.
            let font = crate::ui_font::segoe_ui(hdc, dpi, 12, false);
            if !font.is_null() {
                let old = SelectObject(hdc, font);
                let labels = [
                    ("<", BarAction::HistoryBack),
                    (">", BarAction::HistoryForward),
                    (strings().topbar_pronounce, BarAction::Pronounce),
                    (strings().topbar_favorite, BarAction::Favorite),
                    (strings().topbar_pin, BarAction::Pin),
                    (strings().topbar_main, BarAction::OpenMain),
                    (strings().settings, BarAction::Settings),
                ];
                for (label, action) in labels {
                    if list.contains(&action) {
                        let (l, t, r, b) = button_rect(action, width, dpi, main_mode);
                        if hovered == Some(action) {
                            fill_rounded(hdc, l, t, r, b, scale_size((920, 2), dpi).1.max(2), hover_bg);
                        }
                        draw_centered_text(hdc, label, l, t, r, b);
                    }
                }
                SelectObject(hdc, old);
                DeleteObject(font);
            }
        }
        // Window controls: crisp 1-DIP line icons (iced-style minimal glyphs),
        // consistent in the main window and the quick popup.
        if main_mode {
            for action in MAIN_WINDOW_ACTIONS {
                draw_window_button(
                    hdc, action, width, dpi, main_mode, maximized, tokens.text,
                    hovered == Some(action), hover_bg,
                );
            }
        } else {
            draw_window_button(
                hdc, BarAction::Close, width, dpi, false, false, tokens.text,
                hovered == Some(BarAction::Close), hover_bg,
            );
        }

        // 1px separator instead of a drop shadow.
        let sep = CreatePen(0, 1, tokens.text_secondary);
        if !sep.is_null() {
            let old = SelectObject(hdc, sep);
            MoveToEx(hdc, 0, bar - 1, std::ptr::null_mut());
            LineTo(hdc, width, bar - 1);
            SelectObject(hdc, old);
            DeleteObject(sep);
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
    hovered: Option<BarAction>,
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
        paint_design_bar(mem, width, dpi, theme, pinned, favorite, hovered);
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

/// Design C main top bar: white surface, hairline bottom border, compact
/// right-aligned monoline actions, divider and line-drawn window controls.
unsafe fn paint_design_bar(
    hdc: HDC, width: i32, dpi: u32, theme: Theme, pinned: bool, favorite: bool,
    hovered: Option<BarAction>,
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
        for action in MAIN_ACTIONS {
            let is_active = (pinned && action == BarAction::Pin)
                || (favorite && action == BarAction::Favorite);
            draw_design_action(
                hdc, action, width, dpi, icon, hover, active, is_active,
                hovered == Some(action),
            );
        }
        // Divider between the action cluster and the window controls.
        let (min_l, _, _, _) = button_rect(BarAction::Minimize, width, dpi, true);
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
                hdc, action, width, dpi, icon, active, hover, hovered == Some(action),
                bar,
            );
        }
    }
}

unsafe fn draw_design_action(
    hdc: HDC, action: BarAction, width: i32, dpi: u32, icon: u32, hover: u32,
    active: u32, is_active: bool, hovered: bool,
) {
    let rect = button_rect(action, width, dpi, true);
    if hovered {
        unsafe { fill_rounded(hdc, rect.0, rect.1, rect.2, rect.3, scale_size((920, 7), dpi).1.max(2), hover) };
    }
    unsafe { draw_design_icon(hdc, action, rect, dpi, if is_active { active } else { icon }, is_active) };
}

unsafe fn draw_design_window_button(
    hdc: HDC, action: BarAction, width: i32, dpi: u32, icon: u32, _active: u32,
    hover: u32, hovered: bool, _bar: i32,
) {
    let rect = button_rect(action, width, dpi, true);
    if hovered {
        unsafe { fill_rounded(hdc, rect.0, rect.1, rect.2, rect.3, scale_size((920, 7), dpi).1.max(2), hover) };
    }
    unsafe { draw_design_window_icon(hdc, action, rect, dpi, icon) };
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
) {
    let grid = IconGrid::new(rect, dpi, 15);
    unsafe {
        let pen = CreatePen(0, grid.pen_w(dpi), color);
        if pen.is_null() { return; }
        let old_pen = SelectObject(hdc, pen);
        let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
        match action {
            BarAction::Minimize => stroke_polyline(hdc, &grid, &[(5.0, 12.0), (19.0, 12.0)], false),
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

/// iced's `border::rounded(2)`: a 2 logical-pixel radius filled hover quad.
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

unsafe fn draw_button(
    hdc: HDC, action: BarAction, width: i32, dpi: u32, main_mode: bool,
    pinned: bool, favorite: bool, base_text: u32, hovered: bool, hover_bg: u32,
) {
    let (l, t, r, b) = button_rect(action, width, dpi, main_mode);
    if hovered {
        unsafe { fill_rounded(hdc, l, t, r, b, scale_size((920, 2), dpi).1.max(2), hover_bg) };
    }
    let active = (pinned && action == BarAction::Pin)
        || (favorite && action == BarAction::Favorite);
    if active {
        unsafe { SetTextColor(hdc, PIN_ACTIVE) };
    }
    let glyph = glyph(action, favorite);
    let ch = [glyph];
    let glyph_px = scale_size((920, ICON), dpi).1;
    // Centre using actual text metrics so each glyph sits exactly in its frame.
    let mut size = windows_sys::Win32::Foundation::SIZE { cx: glyph_px, cy: glyph_px };
    unsafe { GetTextExtentPoint32W(hdc, ch.as_ptr(), 1, &mut size) };
    let x = l + ((r - l) - size.cx) / 2;
    let y = t + ((b - t) - size.cy) / 2;
    unsafe { TextOutW(hdc, x, y, ch.as_ptr(), 1) };
    if active {
        unsafe { SetTextColor(hdc, base_text) };
    }
}

/// Thin line window-control glyphs drawn with GDI pens, avoiding icon-font
/// fallback differences between Windows versions while matching iced's clean
/// monoline control style.
unsafe fn draw_window_button(
    hdc: HDC, action: BarAction, width: i32, dpi: u32, main_mode: bool,
    maximized: bool, color: u32, hovered: bool, hover_bg: u32,
) {
    let (l, t, r, b) = button_rect(action, width, dpi, main_mode);
    if hovered {
        unsafe { fill_rounded(hdc, l, t, r, b, scale_size((920, 2), dpi).1.max(2), hover_bg) };
    }
    let cx = (l + r) / 2;
    let cy = (t + b) / 2;
    let s = scale_size((920, 10), dpi).1.max(6);
    let stroke = ((dpi as f32 / 96.0).floor() as i32).max(1);
    unsafe {
        let pen = CreatePen(0, stroke, color);
        let old_pen = SelectObject(hdc, pen);
        let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
        match action {
            BarAction::Minimize => {
                MoveToEx(hdc, cx - s / 2, cy, std::ptr::null_mut());
                LineTo(hdc, cx + s / 2, cy);
            }
            BarAction::MaximizeRestore if !maximized => {
                Rectangle(hdc, cx - s / 2, cy - s / 2, cx + s / 2 + 1, cy + s / 2 + 1);
            }
            BarAction::MaximizeRestore => {
                // Restore: overlapping front window + back window corner.
                let fl = cx - s / 2;
                let ft = cy - s / 2 + 3;
                let fr = cx + s / 2 - 3;
                let fb = cy + s / 2;
                Rectangle(hdc, fl, ft, fr + 1, fb + 1);
                let pts = [
                    POINT { x: fl + 3, y: cy - s / 2 },
                    POINT { x: cx + s / 2 + 1, y: cy - s / 2 },
                    POINT { x: cx + s / 2 + 1, y: fb - 3 },
                ];
                Polyline(hdc, pts.as_ptr(), pts.len() as i32);
            }
            BarAction::Close => {
                MoveToEx(hdc, cx - s / 2, cy - s / 2, std::ptr::null_mut());
                LineTo(hdc, cx + s / 2 + 1, cy + s / 2 + 1);
                MoveToEx(hdc, cx + s / 2, cy - s / 2, std::ptr::null_mut());
                LineTo(hdc, cx - s / 2 - 1, cy + s / 2 + 1);
            }
            _ => {}
        }
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
    }
}

unsafe fn draw_title(hdc: HDC, dpi: u32, title: &str, color: u32) {
    let font = crate::ui_font::segoe_ui(hdc, dpi, 14, true);
    if font.is_null() { return; }
    unsafe {
        let old = SelectObject(hdc, font);
        SetTextColor(hdc, color);
        let text = wide(title);
        let mut size = windows_sys::Win32::Foundation::SIZE { cx: 0, cy: 0 };
        GetTextExtentPoint32W(hdc, text.as_ptr(), text.len() as i32 - 1, &mut size);
        let bar = bar_height(dpi);
        let x = scale_size((920, 16), dpi).1;
        let y = (bar - size.cy) / 2;
        TextOutW(hdc, x, y, text.as_ptr(), text.len() as i32 - 1);
        SelectObject(hdc, old);
        DeleteObject(font);
    }
}

unsafe fn draw_centered_text(hdc: HDC, text: &str, l: i32, t: i32, r: i32, b: i32) {
    let w = wide(text);
    let mut size = windows_sys::Win32::Foundation::SIZE { cx: 0, cy: 0 };
    unsafe { GetTextExtentPoint32W(hdc, w.as_ptr(), w.len() as i32 - 1, &mut size) };
    let x = l + ((r - l) - size.cx) / 2;
    let y = t + ((b - t) - size.cy) / 2;
    unsafe { TextOutW(hdc, x, y, w.as_ptr(), w.len() as i32 - 1) };
}

unsafe fn icon_font(hdc: HDC, dpi: u32) -> Option<HFONT> {
    for face in [ICON_FONT, FALLBACK_ICON_FONT] {
        let font = unsafe { create_icon_font(face, dpi) };
        if font.is_null() {
            continue;
        }
        unsafe {
            let old = SelectObject(hdc, font);
            let mut actual = [0u16; 32];
            GetTextFaceW(hdc, actual.len() as i32, actual.as_mut_ptr());
            SelectObject(hdc, old);
            let end = actual.iter().position(|&c| c == 0).unwrap_or(actual.len());
            let resolved = String::from_utf16_lossy(&actual[..end]);
            if resolved.eq_ignore_ascii_case(face) {
                return Some(font);
            }
            DeleteObject(font);
        }
    }
    None
}

unsafe fn create_icon_font(face: &str, dpi: u32) -> HFONT {
    let mut lf: LOGFONTW = unsafe { std::mem::zeroed() };
    lf.lfHeight = -scale_size((920, ICON), dpi).1;
    let name = wide(face);
    for (dst, src) in lf.lfFaceName.iter_mut().zip(name.iter()) {
        *dst = *src;
    }
    unsafe { CreateFontIndirectW(&lf) }
}

/// Ignore unused import warning when POINT is only needed by callers.
#[allow(dead_code)]
fn _point_type(_: POINT) {}