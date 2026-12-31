//! Shared visual system for every settings surface (main settings window and
//! the Sudachi / OCR model dialogs).
//!
//! The component geometry and state handling follow iced's widgets:
//! - palette seeds from iced's built-in Light / Dark palettes (`#5865F2` primary);
//! - toggler.rs: pill track + circular thumb, thumb padding = 10% of track height;
//! - button.rs: Active / Hovered / Pressed / Disabled styles (disabled = 50% alpha);
//! - pick_list.rs / text_input.rs: 1px rounded border, hover/focus primary border,
//!   selected-item menu row with an ellipsis label and right-side chevron.
//!
//! All windows paint through the same [`Palette`], drawing primitives, picker
//! popup and confirm dialog so no page falls back to native default chrome.

use std::ffi::c_void;
use std::ptr;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::i18n::strings;
use crate::window::wide;

pub fn hex_rgb(hex: u32) -> COLORREF {
    let r = (hex >> 16) & 0xFF;
    let g = (hex >> 8) & 0xFF;
    let b = hex & 0xFF;
    r | (g << 8) | (b << 16)
}

#[derive(Clone)]
pub struct Palette {
    pub dark: bool,
    pub window_bg: COLORREF,
    pub sidebar_bg: COLORREF,
    pub card_bg: COLORREF,
    pub card_border: COLORREF,
    pub text: COLORREF,
    pub muted: COLORREF,
    pub primary: COLORREF,
    pub primary_hover: COLORREF,
    pub primary_pressed: COLORREF,
    pub nav_hover: COLORREF,
    pub nav_selected: COLORREF,
    pub button_bg: COLORREF,
    pub button_hover: COLORREF,
    pub button_pressed: COLORREF,
    pub input_bg: COLORREF,
    pub input_bg_disabled: COLORREF,
    pub input_border: COLORREF,
    pub divider: COLORREF,
    pub toggle_off: COLORREF,
    pub toggle_off_hover: COLORREF,
    pub row_hover: COLORREF,
    pub danger: COLORREF,
    pub danger_hover: COLORREF,
    pub danger_pressed: COLORREF,
    pub progress_bg: COLORREF,
    pub white: COLORREF,
}

impl Palette {
    pub fn new(dark: bool) -> Self {
        if dark {
            // iced Dark seed (#2B2D31 background, #E6E6E6 text, #5865F2 primary).
            Self {
                dark,
                window_bg: hex_rgb(0x1E1F22),
                sidebar_bg: hex_rgb(0x232428),
                card_bg: hex_rgb(0x2B2D31),
                card_border: hex_rgb(0x3A3D43),
                text: hex_rgb(0xE6E6E6),
                muted: hex_rgb(0xA1A5AD),
                primary: hex_rgb(0x5865F2),
                primary_hover: hex_rgb(0x6B77F5),
                primary_pressed: hex_rgb(0x4752C4),
                nav_hover: hex_rgb(0x303237),
                nav_selected: hex_rgb(0x353A56),
                button_bg: hex_rgb(0x35373D),
                button_hover: hex_rgb(0x40434A),
                button_pressed: hex_rgb(0x2E3036),
                input_bg: hex_rgb(0x232428),
                input_bg_disabled: hex_rgb(0x26282C),
                input_border: hex_rgb(0x3F434B),
                divider: hex_rgb(0x34373C),
                toggle_off: hex_rgb(0x4E5058),
                toggle_off_hover: hex_rgb(0x5D6069),
                row_hover: hex_rgb(0x31343A),
                danger: hex_rgb(0xE06C6C),
                danger_hover: hex_rgb(0xEC7E7E),
                danger_pressed: hex_rgb(0xC55A5A),
                progress_bg: hex_rgb(0x3A3D43),
                white: hex_rgb(0xFFFFFF),
            }
        } else {
            // iced Light seed (#FFFFFF background, #000000 text, #5865F2 primary)
            // adapted to neutral card surfaces used by the settings shell.
            Self {
                dark,
                window_bg: hex_rgb(0xF4F5F8),
                sidebar_bg: hex_rgb(0xECEEF3),
                card_bg: hex_rgb(0xFFFFFF),
                card_border: hex_rgb(0xE2E5EB),
                text: hex_rgb(0x1F2329),
                muted: hex_rgb(0x6B7280),
                primary: hex_rgb(0x5865F2),
                primary_hover: hex_rgb(0x4752C4),
                primary_pressed: hex_rgb(0x3B45A8),
                nav_hover: hex_rgb(0xE4E7ED),
                nav_selected: hex_rgb(0xDDE1F7),
                button_bg: hex_rgb(0xEEF0F4),
                button_hover: hex_rgb(0xE3E6EC),
                button_pressed: hex_rgb(0xD7DAE1),
                input_bg: hex_rgb(0xFFFFFF),
                input_bg_disabled: hex_rgb(0xF2F3F6),
                input_border: hex_rgb(0xD0D5DD),
                divider: hex_rgb(0xE8EBF0),
                toggle_off: hex_rgb(0xC7CBD4),
                toggle_off_hover: hex_rgb(0xB7BCC7),
                row_hover: hex_rgb(0xF1F3F7),
                danger: hex_rgb(0xD9534F),
                danger_hover: hex_rgb(0xC6423E),
                danger_pressed: hex_rgb(0xB03834),
                progress_bg: hex_rgb(0xE4E7ED),
                white: hex_rgb(0xFFFFFF),
            }
        }
    }
}

pub fn create_font(px: i32, weight: i32) -> HFONT {
    let face = wide("Segoe UI");
    unsafe {
        CreateFontW(
            -px, 0, 0, 0, weight, 0, 0, 0,
            DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32, CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32, face.as_ptr(),
        )
    }
}

pub unsafe fn round_rect(
    hdc: HDC, l: i32, t: i32, r: i32, b: i32, rad: i32,
    fill: Option<COLORREF>, stroke: Option<(i32, COLORREF)>,
) {
    unsafe {
        let brush = match fill {
            Some(c) => CreateSolidBrush(c) as HGDIOBJ,
            None => GetStockObject(NULL_BRUSH),
        };
        let pen = match stroke {
            Some((w, c)) => CreatePen(PS_SOLID, w, c) as HGDIOBJ,
            None => GetStockObject(NULL_PEN),
        };
        let old_brush = SelectObject(hdc, brush);
        let old_pen = SelectObject(hdc, pen);
        RoundRect(hdc, l, t, r, b, rad * 2, rad * 2);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        if fill.is_some() { DeleteObject(brush); }
        if stroke.is_some() { DeleteObject(pen); }
    }
}

/// Draw an iced-style 1px rounded input frame with anti-aliased corners.
/// GDI `RoundRect` is aliased at 1x; rasterise the geometry at 4x and let
/// `HALFTONE` area-average it down. The border and fill are drawn as two
/// rounded rects so the border width is independent of GDI pen centering.
pub unsafe fn draw_field_frame(
    hdc: HDC, rc: RECT, rad: i32, fill: COLORREF, border: COLORREF, stroke: i32,
) {
    unsafe {
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        let stroke = stroke.max(1);
        if w <= 0 || h <= 0 { return; }
        let bg = GetPixel(hdc, rc.left, rc.top);
        let bg = if bg == CLR_INVALID { fill } else { bg };
        const SS: i32 = 4;
        let mem = CreateCompatibleDC(hdc);
        let bmp = CreateCompatibleBitmap(hdc, w * SS, h * SS);
        if mem.is_null() || bmp.is_null() {
            if !mem.is_null() { DeleteDC(mem); }
            if !bmp.is_null() { DeleteObject(bmp as HGDIOBJ); }
            round_rect(hdc, rc.left, rc.top, rc.right, rc.bottom, rad,
                Some(fill), Some((stroke, border)));
            return;
        }
        let old_bmp = SelectObject(mem, bmp as HGDIOBJ);
        let all = RECT { left: 0, top: 0, right: w * SS, bottom: h * SS };
        let bg_brush = CreateSolidBrush(bg);
        FillRect(mem, &all, bg_brush);
        DeleteObject(bg_brush as HGDIOBJ);
        let old_pen = SelectObject(mem, GetStockObject(NULL_PEN));
        let border_brush = CreateSolidBrush(border);
        let old_brush = SelectObject(mem, border_brush as HGDIOBJ);
        RoundRect(mem, 0, 0, w * SS, h * SS, rad * 2 * SS, rad * 2 * SS);
        let inset = stroke * SS;
        if w * SS > inset * 2 && h * SS > inset * 2 {
            let inner_rad = ((rad - stroke).max(1)) * 2 * SS;
            let fill_brush = CreateSolidBrush(fill);
            SelectObject(mem, fill_brush as HGDIOBJ);
            RoundRect(mem, inset, inset, w * SS - inset, h * SS - inset,
                inner_rad, inner_rad);
            DeleteObject(fill_brush as HGDIOBJ);
        }
        SelectObject(mem, old_brush);
        SelectObject(mem, old_pen);
        DeleteObject(border_brush as HGDIOBJ);
        let old_mode = SetStretchBltMode(hdc, HALFTONE);
        SetBrushOrgEx(hdc, 0, 0, ptr::null_mut());
        StretchBlt(hdc, rc.left, rc.top, w, h, mem, 0, 0, w * SS, h * SS, SRCCOPY);
        SetStretchBltMode(hdc, old_mode);
        SelectObject(mem, old_bmp);
        DeleteObject(bmp as HGDIOBJ);
        DeleteDC(mem);
    }
}

pub unsafe fn draw_text(
    hdc: HDC, text: &str, mut rc: RECT, color: COLORREF, font: HFONT, flags: u32,
) {
    let w = wide(text);
    unsafe {
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, color);
        let old = SelectObject(hdc, font as HGDIOBJ);
        DrawTextW(hdc, w.as_ptr(), -1, &mut rc, flags);
        SelectObject(hdc, old);
    }
}

pub unsafe fn draw_chevron(hdc: HDC, rc: RECT, color: COLORREF, down: bool) {
    unsafe {
        let h_px = (rc.bottom - rc.top).max(1);
        let stroke = (h_px / 24).clamp(2, 4);
        let pen = CreatePen(PS_SOLID, stroke, color) as HGDIOBJ;
        let old = SelectObject(hdc, pen);
        let cx = (rc.left + rc.right) / 2;
        let cy = (rc.top + rc.bottom) / 2;
        let w = ((rc.right - rc.left) / 5).max(4);
        let h = (h_px / 8).clamp(3, 8);
        let mut pts = if down {
            [
                POINT { x: cx - w, y: cy - h },
                POINT { x: cx, y: cy + h },
                POINT { x: cx + w, y: cy - h },
            ]
        } else {
            [
                POINT { x: cx - w, y: cy },
                POINT { x: cx + w / 2, y: cy - h },
                POINT { x: cx - w, y: cy - h * 2 },
            ]
        };
        Polyline(hdc, pts.as_mut_ptr(), pts.len() as i32);
        SelectObject(hdc, old);
        DeleteObject(pen);
    }
}

pub unsafe fn draw_chevron_right(hdc: HDC, rc: RECT, color: COLORREF) {
    unsafe {
        let h_px = (rc.bottom - rc.top).max(1);
        let h = ((h_px * 16) / 100).clamp(5, 18);
        let w = ((h * 6) / 10).max(3);
        let stroke = (h_px / 24).clamp(2, 4);
        let pen = CreatePen(PS_SOLID, stroke, color) as HGDIOBJ;
        let old = SelectObject(hdc, pen);
        let cx = (rc.left + rc.right) / 2;
        let cy = (rc.top + rc.bottom) / 2;
        let pts = [
            POINT { x: cx - w / 2, y: cy - h },
            POINT { x: cx + w / 2, y: cy },
            POINT { x: cx - w / 2, y: cy + h },
        ];
        Polyline(hdc, &pts as *const POINT as *mut POINT, 3);
        SelectObject(hdc, old);
        DeleteObject(pen);
    }
}

/// iced toggler: `padding_ratio = 0.1` of the track height, circular thumb,
/// pill radius, hover changes track/thumb emphasis, disabled flattens both.
///
/// GDI's RoundRect/Ellipse are aliased at 1x. iced rasterises the widget as
/// vector geometry with anti-aliasing, so draw the same geometry into a 4x
/// offscreen bitmap and downscale with `HALFTONE` (GDI's area-averaging
/// stretch mode) to get smooth track and thumb edges without changing the
/// rest of the renderer.
pub unsafe fn draw_toggle(
    hdc: HDC, tr: RECT, checked: bool, p: &Palette, hovered: bool, disabled: bool,
) {
    unsafe {
        let th = (tr.bottom - tr.top).max(8);
        let pad = ((th as f32) * 0.1).round() as i32;
        let d = th - pad * 2;
        let w = tr.right - tr.left;
        let h = tr.bottom - tr.top;
        if w <= 0 || h <= 0 { return; }
        let track = if disabled {
            if checked { p.toggle_off } else { p.progress_bg }
        } else if checked {
            // iced keeps the primary track unchanged while hovered; only the
            // foreground thumb switches to 50% alpha.
            p.primary
        } else if hovered {
            p.toggle_off_hover
        } else {
            p.toggle_off
        };
        let kx = if checked { tr.right - th + pad } else { tr.left + pad };
        let ky = tr.top + pad;
        let knob = if disabled {
            p.muted
        } else if hovered && checked {
            blend(p.white, track, 0.5)
        } else {
            p.white
        };
        // The rounded track corner at (left, top) exposes the underlying row
        // background; fill the offscreen bitmap with that colour so the
        // downscaled edges blend into it instead of a hardcoded colour.
        let bg = GetPixel(hdc, tr.left, tr.top);
        let bg = if bg == CLR_INVALID { p.card_bg } else { bg };
        const SS: i32 = 4;
        let mem = CreateCompatibleDC(hdc);
        let bmp = CreateCompatibleBitmap(hdc, w * SS, h * SS);
        if mem.is_null() || bmp.is_null() {
            if mem.is_null() == false { DeleteDC(mem); }
            if bmp.is_null() == false { DeleteObject(bmp as HGDIOBJ); }
            return;
        }
        let old_bmp = SelectObject(mem, bmp as HGDIOBJ);
        let all = RECT { left: 0, top: 0, right: w * SS, bottom: h * SS };
        let bg_brush = CreateSolidBrush(bg);
        FillRect(mem, &all, bg_brush);
        DeleteObject(bg_brush as HGDIOBJ);
        let track_brush = CreateSolidBrush(track);
        let old_brush = SelectObject(mem, track_brush as HGDIOBJ);
        let old_pen = SelectObject(mem, GetStockObject(NULL_PEN));
        RoundRect(mem, 0, 0, w * SS, h * SS, th * SS, th * SS);
        let knob_brush = CreateSolidBrush(knob);
        SelectObject(mem, knob_brush as HGDIOBJ);
        let (kx0, ky0) = ((kx - tr.left) * SS, (ky - tr.top) * SS);
        Ellipse(mem, kx0, ky0, kx0 + d * SS, ky0 + d * SS);
        SelectObject(mem, old_brush);
        SelectObject(mem, old_pen);
        DeleteObject(knob_brush as HGDIOBJ);
        DeleteObject(track_brush as HGDIOBJ);
        let old_mode = SetStretchBltMode(hdc, HALFTONE);
        SetBrushOrgEx(hdc, 0, 0, ptr::null_mut());
        StretchBlt(hdc, tr.left, tr.top, w, h, mem, 0, 0, w * SS, h * SS, SRCCOPY);
        SetStretchBltMode(hdc, old_mode);
        SelectObject(mem, old_bmp);
        DeleteObject(bmp as HGDIOBJ);
        DeleteDC(mem);
    }
}

fn blend(a: COLORREF, b: COLORREF, t: f32) -> COLORREF {
    let mix = |shift: u32| -> u32 {
        let ca = (a >> shift) & 0xFF;
        let cb = (b >> shift) & 0xFF;
        let v = (ca as f32 * t + cb as f32 * (1.0 - t)).round() as u32;
        v.min(255) << shift
    };
    mix(0) | mix(8) | mix(16)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Secondary,
    Primary,
    Danger,
}

pub unsafe fn draw_button(
    hdc: HDC, rc: RECT, text: &str, p: &Palette, font: HFONT,
    hovered: bool, pressed: bool, focused: bool, disabled: bool, kind: ButtonKind,
) {
    unsafe {
        let h = (rc.bottom - rc.top).max(16);
        let rad = (h / 6).clamp(3, 6);
        let (bg, fg) = match kind {
            ButtonKind::Secondary => {
                if disabled {
                    (blend(p.button_bg, p.card_bg, 0.5), blend(p.text, p.card_bg, 0.55))
                } else if pressed {
                    (p.button_pressed, p.text)
                } else if hovered {
                    (p.button_hover, p.text)
                } else {
                    (p.button_bg, p.text)
                }
            }
            ButtonKind::Primary => {
                if disabled {
                    (blend(p.primary, p.card_bg, 0.4), blend(text_color(p), p.card_bg, 0.55))
                } else if pressed {
                    (p.primary_pressed, p.white)
                } else if hovered {
                    (p.primary_hover, p.white)
                } else {
                    (p.primary, p.white)
                }
            }
            ButtonKind::Danger => {
                if disabled {
                    (blend(p.danger, p.card_bg, 0.4), blend(p.white, p.card_bg, 0.55))
                } else if pressed {
                    (p.danger_pressed, p.white)
                } else if hovered {
                    (p.danger_hover, p.white)
                } else {
                    (p.danger, p.white)
                }
            }
        };
        round_rect(hdc, rc.left, rc.top, rc.right, rc.bottom, rad, Some(bg), None);
        let mut text_rc = rc;
        text_rc.left += 6;
        text_rc.right -= 6;
        draw_text(
            hdc, text, text_rc, fg, font,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        if focused && !disabled {
            round_rect(hdc, rc.left, rc.top, rc.right, rc.bottom, rad, None, Some((1, p.primary)));
        }
    }
}

fn text_color(p: &Palette) -> COLORREF {
    p.white
}

/// iced progress_bar: pill background + pill primary bar.
pub unsafe fn draw_progress(hdc: HDC, rc: RECT, fraction: Option<f32>, p: &Palette) {
    unsafe {
        let h = (rc.bottom - rc.top).max(6);
        let rad = h / 2;
        round_rect(hdc, rc.left, rc.top, rc.right, rc.bottom, rad, Some(p.progress_bg), None);
        let frac = fraction.unwrap_or(0.35).clamp(0.0, 1.0);
        if frac > 0.0 {
            let w = (((rc.right - rc.left) as f32) * frac).round() as i32;
            let r = RECT { left: rc.left, top: rc.top, right: rc.left + w.max(h), bottom: rc.bottom };
            round_rect(hdc, r.left, r.top, r.right, r.bottom, rad, Some(p.primary), None);
        }
    }
}

pub unsafe fn draw_card(hdc: HDC, rc: RECT, p: &Palette, rad: i32) {
    unsafe {
        round_rect(hdc, rc.left, rc.top, rc.right, rc.bottom, rad, Some(p.card_bg), Some((1, p.card_border)));
    }
}

// ---------------------------------------------------------------------------
// Custom picker popup (iced pick_list style)
// ---------------------------------------------------------------------------

pub const WM_APP_PICKER_RESULT: u32 = 0x8000 + 16;
const PICKER_CLASS: &str = "EasyDictWinPickerPopup";

struct PickerState {
    owner: HWND,
    target_id: u16,
    items: Vec<String>,
    active: usize,
    dark: bool,
    font: HFONT,
    closing: bool,
}

static PICKER_REGISTERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe fn register_picker_class(instance: HINSTANCE) {
    if PICKER_REGISTERED.load(std::sync::atomic::Ordering::Acquire) { return; }
    let class = wide(PICKER_CLASS);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_DROPSHADOW,
        lpfnWndProc: Some(picker_wndproc),
        cbClsExtra: 0, cbWndExtra: 0, hInstance: instance,
        hIcon: ptr::null_mut(),
        hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class.as_ptr(),
        hIconSm: ptr::null_mut(),
    };
    unsafe { RegisterClassExW(&wc) };
    PICKER_REGISTERED.store(true, std::sync::atomic::Ordering::Release);
}

fn picker_state(hwnd: HWND) -> *mut PickerState {
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PickerState }
}

pub fn open_picker(
    owner: HWND, target_id: u16, anchor_screen: RECT, items: Vec<String>,
    selected: usize, dark: bool,
) {
    if items.is_empty() { return; }
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    unsafe { register_picker_class(instance) };
    let dpi = crate::dpi::for_window(owner);
    let sc = |v: i32| crate::dpi::scale_size((v, 0), dpi).0;
    let item_h = sc(34);
    let pad = sc(4);
    let min_h = item_h + pad * 2;
    let max_h = sc(238);
    let h = (items.len() as i32 * item_h + pad * 2).min(max_h).max(min_h);
    let w = (anchor_screen.right - anchor_screen.left).max(sc(160));
    let mut x = anchor_screen.left;
    let mut y = anchor_screen.bottom + sc(3);
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    if x + w > screen_w { x = (screen_w - w).max(0); }
    if y + h > screen_h {
        y = (anchor_screen.top - h - sc(3)).max(0);
    }
    let font = create_font(sc(13), FW_NORMAL as i32);
    let state = Box::new(PickerState {
        owner, target_id, items, active: selected.min(usize::MAX / 2), dark, font, closing: false,
    });
    let raw = Box::into_raw(state);
    let class = wide(PICKER_CLASS);
    let title = wide("");
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class.as_ptr(), title.as_ptr(),
            WS_POPUP | WS_CLIPCHILDREN,
            x, y, w, h, owner, ptr::null_mut(), instance, raw as *mut c_void,
        )
    };
    if hwnd.is_null() {
        let owned = unsafe { Box::from_raw(raw) };
        unsafe { DeleteObject(owned.font as HGDIOBJ) };
        return;
    }
    let rad = sc(6);
    unsafe {
        let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, rad * 2, rad * 2);
        if !rgn.is_null() { SetWindowRgn(hwnd, rgn, 1); }
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        SetFocus(hwnd);
    }
}

fn picker_item_at(hwnd: HWND, y: i32, item_h: i32, pad: i32, count: usize) -> Option<usize> {
    if y < pad { return None; }
    let idx = ((y - pad) / item_h) as usize;
    if idx < count { Some(idx) } else { None }
}

fn picker_close(hwnd: HWND, st: &mut PickerState) {
    if !st.closing {
        st.closing = true;
        unsafe { DestroyWindow(hwnd) };
    }
}

unsafe extern "system" fn picker_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCREATE => {
                let cs = lparam as *const CREATESTRUCTW;
                if !cs.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*cs).lpCreateParams as isize);
                }
                1
            }
            WM_PAINT => {
                let p = picker_state(hwnd);
                if p.is_null() { return DefWindowProcW(hwnd, msg, wparam, lparam); }
                let st = &*p;
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let w = rc.right;
                let pal = Palette::new(st.dark);
                let bg = CreateSolidBrush(pal.card_bg);
                FillRect(hdc, &rc, bg);
                DeleteObject(bg);
                let dpi = crate::dpi::for_window(hwnd);
                let sc = |v: i32| crate::dpi::scale_size((v, 0), dpi).0;
                let pad = sc(4);
                let item_h = sc(34);
                for (i, item) in st.items.iter().enumerate() {
                    let top = pad + i as i32 * item_h;
                    if top >= rc.bottom { break; }
                    let ir = RECT { left: pad, top, right: w - pad, bottom: top + item_h };
                    if i == st.active {
                        round_rect(hdc, ir.left, ir.top, ir.right, ir.bottom, sc(4), Some(pal.nav_selected), None);
                    } else if i < st.items.len() {
                        // Hover is folded into active for keyboard + mouse parity.
                    }
                    let color = if i == st.active { pal.primary } else { pal.text };
                    let mut tr = ir;
                    tr.left += sc(10);
                    tr.right -= sc(10);
                    draw_text(
                        hdc, item, tr, color, st.font,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                    );
                }
                let rad = sc(6);
                round_rect(hdc, 0, 0, rc.right, rc.bottom, rad, None, Some((1, pal.card_border)));
                EndPaint(hwnd, &ps);
                0
            }
            WM_MOUSEMOVE => {
                let p = picker_state(hwnd);
                if p.is_null() { return 0; }
                let st = &mut *p;
                let dpi = crate::dpi::for_window(hwnd);
                let sc = |v: i32| crate::dpi::scale_size((v, 0), dpi).0;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                if let Some(idx) = picker_item_at(hwnd, y, sc(34), sc(4), st.items.len()) {
                    if st.active != idx { st.active = idx; InvalidateRect(hwnd, ptr::null(), 0); }
                }
                0
            }
            WM_LBUTTONUP => {
                let p = picker_state(hwnd);
                if p.is_null() { return 0; }
                let st = &mut *p;
                let dpi = crate::dpi::for_window(hwnd);
                let sc = |v: i32| crate::dpi::scale_size((v, 0), dpi).0;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                if let Some(idx) = picker_item_at(hwnd, y, sc(34), sc(4), st.items.len()) {
                    let owner = st.owner;
                    let id = st.target_id;
                    st.active = idx;
                    PostMessageW(owner, WM_APP_PICKER_RESULT, id as WPARAM, idx as LPARAM);
                    picker_close(hwnd, st);
                }
                0
            }
            WM_KEYDOWN => {
                let p = picker_state(hwnd);
                if p.is_null() { return 0; }
                let st = &mut *p;
                match wparam as u16 {
                    VK_ESCAPE => picker_close(hwnd, st),
                    VK_UP => {
                        if st.active > 0 { st.active -= 1; }
                        InvalidateRect(hwnd, ptr::null(), 0);
                    }
                    VK_DOWN => {
                        if st.active + 1 < st.items.len() { st.active += 1; }
                        InvalidateRect(hwnd, ptr::null(), 0);
                    }
                    VK_RETURN => {
                        let owner = st.owner;
                        let id = st.target_id;
                        let idx = st.active;
                        PostMessageW(owner, WM_APP_PICKER_RESULT, id as WPARAM, idx as LPARAM);
                        picker_close(hwnd, st);
                    }
                    _ => {}
                }
                0
            }
            WM_KILLFOCUS => {
                let p = picker_state(hwnd);
                if !p.is_null() {
                    let st = &mut *p;
                    picker_close(hwnd, st);
                }
                0
            }
            WM_NCDESTROY => {
                let p = picker_state(hwnd);
                if !p.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let owned = Box::from_raw(p);
                    DeleteObject(owned.font as HGDIOBJ);
                }
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

// ---------------------------------------------------------------------------
// Themed modal message / confirm dialog
// ---------------------------------------------------------------------------

const DIALOG_CLASS: &str = "EasyDictWinDialogBox";

struct DialogState {
    title: String,
    message: String,
    dark: bool,
    confirm: bool,
    font: HFONT,
    hover: Option<u8>,
    pressed: Option<u8>,
    done: bool,
    result: bool,
}

static DIALOG_REGISTERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe fn register_dialog_class(instance: HINSTANCE) {
    if DIALOG_REGISTERED.load(std::sync::atomic::Ordering::Acquire) { return; }
    let class = wide(DIALOG_CLASS);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_DROPSHADOW,
        lpfnWndProc: Some(dialog_wndproc),
        cbClsExtra: 0, cbWndExtra: 0, hInstance: instance,
        hIcon: crate::icon::app_icon(),
        hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class.as_ptr(),
        hIconSm: crate::icon::app_icon(),
    };
    unsafe { RegisterClassExW(&wc) };
    DIALOG_REGISTERED.store(true, std::sync::atomic::Ordering::Release);
}

fn dialog_state(hwnd: HWND) -> *mut DialogState {
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState }
}

fn dialog_buttons(w: i32, h: i32, confirm: bool, dpi: u32) -> Vec<(u8, RECT, String, ButtonKind)> {
    let sc = |v: i32| crate::dpi::scale_size((v, 0), dpi).0;
    let bw = sc(86);
    let bh = sc(32);
    let gap = sc(10);
    let bottom = h - sc(20);
    let right = w - sc(24);
    let t = strings();
    if confirm {
        vec![
            (1, RECT { left: right - bw * 2 - gap, top: bottom - bh, right: right - bw - gap, bottom }, t.btn_cancel.to_string(), ButtonKind::Secondary),
            (2, RECT { left: right - bw, top: bottom - bh, right, bottom }, t.btn_save.to_string(), ButtonKind::Primary),
        ]
    } else {
        vec![(2, RECT { left: right - bw, top: bottom - bh, right, bottom }, t.btn_close.to_string(), ButtonKind::Primary)]
    }
}

fn dialog_hit(hwnd: HWND, x: i32, y: i32) -> Option<u8> {
    let p = dialog_state(hwnd);
    if p.is_null() { return None; }
    let dark = unsafe { (*p).dark };
    let _ = dark;
    let confirm = unsafe { (*p).confirm };
    let mut rc: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(hwnd, &mut rc) };
    let dpi = crate::dpi::for_window(hwnd);
    for (id, r, _, _) in dialog_buttons(rc.right, rc.bottom, confirm, dpi) {
        if x >= r.left && x < r.right && y >= r.top && y < r.bottom { return Some(id); }
    }
    None
}

fn dialog_finish(hwnd: HWND, st: &mut DialogState, result: bool) {
    st.result = result;
    st.done = true;
    unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
}

pub fn message_dialog(owner: HWND, title: &str, message: &str, dark: bool, confirm: bool) -> bool {
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    unsafe { register_dialog_class(instance) };
    let dpi_owner = crate::dpi::for_window(owner);
    let sc = |v: i32| crate::dpi::scale_size((v, 0), dpi_owner).0;
    let font = {
        unsafe { create_font(sc(13), FW_NORMAL as i32) }
    };
    let dsc = if owner.is_null() { dpi_owner } else { crate::dpi::for_window(owner) };
    let _ = dsc;
    let w = sc(430);
    // Height adapts to wrapped message length roughly; draw uses DT_WORDBREAK.
    let lines = (message.chars().count() as i32 / 28).max(1) + 1;
    let h = (sc(204) + lines * sc(20)).clamp(sc(236), sc(420));
    let mut state = DialogState {
        title: title.to_string(), message: message.to_string(), dark, confirm, font,
        hover: None, pressed: None, done: false, result: false,
    };
    let class = wide(DIALOG_CLASS);
    let title_w = wide(title);
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            class.as_ptr(), title_w.as_ptr(),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT, CW_USEDEFAULT, w, h,
            owner, ptr::null_mut(), instance, ptr::null(),
        )
    };
    if hwnd.is_null() {
        unsafe { DeleteObject(font as HGDIOBJ) };
        return false;
    }
    // Center on the owner.
    unsafe {
        let mut or: RECT = std::mem::zeroed();
        let mut wr: RECT = std::mem::zeroed();
        GetWindowRect(hwnd, &mut wr);
        if !owner.is_null() && GetWindowRect(owner, &mut or) != 0 {
            let ww = wr.right - wr.left;
            let wh = wr.bottom - wr.top;
            let x = or.left + (or.right - or.left - ww) / 2;
            let y = or.top + (or.bottom - or.top - wh) / 2;
            SetWindowPos(hwnd, ptr::null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut state as *mut _ as isize);
        if !owner.is_null() { EnableWindow(owner, 0); }
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        SetFocus(hwnd);
    }
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let ret = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
        if ret <= 0 { break; }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if state.done { break; }
    }
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        DestroyWindow(hwnd);
        if !owner.is_null() {
            EnableWindow(owner, 1);
            SetForegroundWindow(owner);
        }
        DeleteObject(font as HGDIOBJ);
    }
    state.result
}

unsafe extern "system" fn dialog_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let p = dialog_state(hwnd);
                if p.is_null() { return DefWindowProcW(hwnd, msg, wparam, lparam); }
                let st = &*p;
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let w = rc.right;
                let h = rc.bottom;
                let pal = Palette::new(st.dark);
                let mem = CreateCompatibleDC(hdc);
                let bmp = CreateCompatibleBitmap(hdc, w, h);
                let old_bmp = SelectObject(mem, bmp);
                let bg = CreateSolidBrush(pal.window_bg);
                FillRect(mem, &rc, bg);
                DeleteObject(bg);
                let dpi = crate::dpi::for_window(hwnd);
                let sc = |v: i32| crate::dpi::scale_size((v, 0), dpi).0;
                let card = RECT { left: sc(20), top: sc(20), right: w - sc(20), bottom: h - sc(70) };
                draw_card(mem, card, &pal, sc(10));
                let title_font = create_font(sc(14), FW_SEMIBOLD as i32);
                let mut tr = RECT { left: card.left + sc(18), top: card.top + sc(16), right: card.right - sc(18), bottom: card.top + sc(42) };
                draw_text(mem, &st.title, tr, pal.text, title_font,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
                DeleteObject(title_font as HGDIOBJ);
                let mut mr = RECT { left: card.left + sc(18), top: card.top + sc(48), right: card.right - sc(18), bottom: card.bottom - sc(14) };
                draw_text(mem, &st.message, mr, pal.text, st.font,
                    DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX);
                for (id, r, label, kind) in dialog_buttons(w, h, st.confirm, dpi) {
                    let hovered = st.hover == Some(id);
                    let pressed = st.pressed == Some(id);
                    draw_button(mem, r, &label, &pal, st.font, hovered, pressed, false, false, kind);
                }
                BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
                SelectObject(mem, old_bmp);
                DeleteObject(bmp);
                DeleteDC(mem);
                EndPaint(hwnd, &ps);
                0
            }
            WM_MOUSEMOVE => {
                let x = crate::loword_lparam(lparam) as i16 as i32;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                let hit = dialog_hit(hwnd, x, y);
                let p = dialog_state(hwnd);
                if !p.is_null() {
                    let st = &mut *p;
                    if st.hover != hit {
                        st.hover = hit;
                        InvalidateRect(hwnd, ptr::null(), 0);
                    }
                }
                0
            }
            WM_LBUTTONDOWN => {
                let x = crate::loword_lparam(lparam) as i16 as i32;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                let hit = dialog_hit(hwnd, x, y);
                let p = dialog_state(hwnd);
                if !p.is_null() { (*p).pressed = hit; }
                InvalidateRect(hwnd, ptr::null(), 0);
                0
            }
            WM_LBUTTONUP => {
                let x = crate::loword_lparam(lparam) as i16 as i32;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                let hit = dialog_hit(hwnd, x, y);
                let p = dialog_state(hwnd);
                if !p.is_null() {
                    let st = &mut *p;
                    let pressed = st.pressed.take();
                    if hit.is_some() && hit == pressed {
                        dialog_finish(hwnd, st, hit == Some(2));
                    }
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
                0
            }
            WM_KEYDOWN => {
                let p = dialog_state(hwnd);
                if !p.is_null() {
                    let st = &mut *p;
                    match wparam as u16 {
                        VK_ESCAPE => dialog_finish(hwnd, st, false),
                        VK_RETURN => dialog_finish(hwnd, st, true),
                        _ => {}
                    }
                }
                0
            }
            WM_CLOSE => {
                let p = dialog_state(hwnd);
                if !p.is_null() { dialog_finish(hwnd, &mut *p, false); }
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

pub fn point_in(rc: RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}
