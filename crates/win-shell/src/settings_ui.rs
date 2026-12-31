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
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, EM_SETSEL, MEASUREITEMSTRUCT, ODS_SELECTED, WM_MOUSELEAVE};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_DOWN, VK_ESCAPE, VK_RETURN, VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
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
    bg: COLORREF,
) {
    unsafe {
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        let stroke = stroke.max(1);
        if w <= 0 || h <= 0 { return; }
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
    hdc: HDC, tr: RECT, checked: bool, p: &Palette, bg: COLORREF, disabled: bool,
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
            p.primary
        } else {
            p.toggle_off
        };
        let kx = if checked { tr.right - th + pad } else { tr.left + pad };
        let ky = tr.top + pad;
        let knob = if disabled { p.muted } else { p.white };
        // The rounded track corner at (left, top) exposes the underlying row
        // background; fill the offscreen bitmap with the explicit background
        // colour passed by the caller (like iced's quad blending, without
        // reading pixels back from a display DC).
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
/// Currently open picker as `(owner, target_id, hwnd)`. Used to toggle the
/// menu closed when the same picker control is clicked again (iced pick_list
/// toggles on repeated activation).
static ACTIVE_PICKER: std::sync::Mutex<Option<(usize, u16, usize)>> = std::sync::Mutex::new(None);

pub fn close_active_picker() {
    let active = ACTIVE_PICKER.lock().ok().and_then(|mut g| g.take());
    if let Some((_, _, h)) = active {
        unsafe {
            let hwnd = h as HWND;
            if IsWindow(hwnd) != 0 { PostMessageW(hwnd, WM_CLOSE, 0, 0); }
        }
    }
}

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
    {
        let mut active = ACTIVE_PICKER.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((prev_owner, prev_id, prev_hwnd)) = *active {
            let prev = prev_hwnd as HWND;
            if unsafe { IsWindow(prev) } != 0 {
                if prev_owner == owner as usize && prev_id == target_id {
                    // Second click on the same picker: close instead of reopen.
                    *active = None;
                    drop(active);
                    unsafe { PostMessageW(prev, WM_CLOSE, 0, 0); }
                    return;
                }
            }
            *active = None;
            drop(active);
            if unsafe { IsWindow(prev) } != 0 {
                unsafe { PostMessageW(prev, WM_CLOSE, 0, 0); }
            }
        }
    }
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
    if let Ok(mut active) = ACTIVE_PICKER.lock() {
        *active = Some((owner as usize, target_id, hwnd as usize));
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
                    // Clicking the owning picker control focuses that button
                    // before WM_COMMAND arrives; keep the popup alive so that
                    // click toggles it closed. WM_KILLFOCUS carries the window
                    // gaining focus in wParam (GetFocus may still be stale here).
                    let next = wparam as HWND;
                    let target_focus = !next.is_null()
                        && (next == st.owner
                            || (GetParent(next) == st.owner
                                && GetDlgCtrlID(next) == st.target_id as i32));
                    if !target_focus {
                        picker_close(hwnd, st);
                    }
                }
                0
            }
            WM_CLOSE => {
                let p = picker_state(hwnd);
                if !p.is_null() { picker_close(hwnd, &mut *p); }
                0
            }
            WM_NCDESTROY => {
                let p = picker_state(hwnd);
                if let Ok(mut active) = ACTIVE_PICKER.lock() {
                    if matches!(*active, Some((_, _, h)) if h == hwnd as usize) {
                        *active = None;
                    }
                }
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
// Shared modal dialog chrome
//
// Every modal dialog in the settings shell goes through these helpers so the
// window class, frame style and owner enable/disable lifecycle stay in one
// place. Keep this identical to the verified Sudachi/OCR dialogs: no
// CS_DROPSHADOW (it paints two hard offset shadow lines), captioned
// WS_OVERLAPPED window, and WM_ERASEBKGND consumed by the custom paint.
// ---------------------------------------------------------------------------

pub(crate) unsafe fn register_modal_class(
    instance: HINSTANCE, class_name: &str, proc: WNDPROC,
    flag: &std::sync::atomic::AtomicBool,
) {
    if flag.load(std::sync::atomic::Ordering::Acquire) { return; }
    let class = wide(class_name);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: proc,
        cbClsExtra: 0, cbWndExtra: 0, hInstance: instance,
        hIcon: crate::icon::app_icon(),
        hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class.as_ptr(),
        hIconSm: crate::icon::app_icon(),
    };
    unsafe { RegisterClassExW(&wc) };
    flag.store(true, std::sync::atomic::Ordering::Release);
}

pub(crate) unsafe fn create_modal_window(
    owner: HWND, class_name: &str, title: &str, w: i32, h: i32,
) -> HWND {
    unsafe {
        let instance = GetModuleHandleW(ptr::null());
        let class = wide(class_name);
        let title = wide(title);
        let hwnd = CreateWindowExW(
            WS_EX_DLGMODALFRAME, class.as_ptr(), title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT, CW_USEDEFAULT, w, h,
            owner, ptr::null_mut(), instance, ptr::null(),
        );
        if !hwnd.is_null() && !owner.is_null() { center_dialog(owner, hwnd); }
        hwnd
    }
}

pub(crate) unsafe fn show_modal_window(owner: HWND, hwnd: HWND, focus: HWND) {
    unsafe {
        if !owner.is_null() { EnableWindow(owner, 0); }
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        SetFocus(if focus.is_null() { hwnd } else { focus });
    }
}

pub(crate) unsafe fn close_modal_window(owner: HWND, hwnd: HWND) {
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        // EnableWindow docs: the owner must be enabled before the modal window
        // is destroyed, otherwise another window gets activated during
        // DestroyWindow and re-activating the owner causes a visible flash.
        if !owner.is_null() { EnableWindow(owner, 1); }
        DestroyWindow(hwnd);
        if !owner.is_null() && GetForegroundWindow() != owner {
            SetForegroundWindow(owner);
        }
        if !owner.is_null() && GetFocus().is_null() {
            SetFocus(owner);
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
    unsafe { register_modal_class(instance, DIALOG_CLASS, Some(dialog_wndproc), &DIALOG_REGISTERED) };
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
    let hwnd = unsafe { create_modal_window(owner, DIALOG_CLASS, title, w, h) };
    if hwnd.is_null() {
        unsafe { DeleteObject(font as HGDIOBJ) };
        return false;
    }
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut state as *mut _ as isize);
        show_modal_window(owner, hwnd, ptr::null_mut());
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
        close_modal_window(owner, hwnd);
        DeleteObject(font as HGDIOBJ);
    }
    state.result
}

unsafe extern "system" fn dialog_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => 1,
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

// ---------------------------------------------------------------------------
// Themed modal choice / form dialogs
//
// Secondary settings live behind these modal surfaces instead of being spread
// across the page. Both follow the same state -> view -> message pattern as
// the main settings shell and use the shared iced-style palette and widgets.
// ---------------------------------------------------------------------------

const WM_DIALOG_CONFIRM: u32 = 0x8000 + 17;
const DLG_ID_LIST: u16 = 100;
const DLG_LB_ADDSTRING: u32 = 0x0180;
const DLG_LB_RESETCONTENT: u32 = 0x0184;
const DLG_LB_SETCURSEL: u32 = 0x0186;
const DLG_LB_GETCURSEL: u32 = 0x0188;
const DLG_LB_GETITEMRECT: u32 = 0x0198;
const DLG_LBN_SELCHANGE: usize = 1;
const DLG_LBN_DBLCLK: usize = 2;

#[derive(Debug, Clone)]
pub enum FormDialogResult {
    Cancel,
    Confirm(Vec<String>),
    Danger,
}

struct ListDialogState {
    dark: bool,
    items: Vec<String>,
    font: HFONT,
    input_brush: HBRUSH,
    confirm_label: String,
    cancel_label: String,
    list: HWND,
    hover: Option<u8>,
    pressed: Option<u8>,
    done: bool,
    result: Option<usize>,
}

struct FormField {
    label: String,
    edit: HWND,
    frame: RECT,
}

struct FormDialogState {
    dark: bool,
    dpi: u32,
    font: HFONT,
    label_font: HFONT,
    input_brush: HBRUSH,
    fields: Vec<FormField>,
    edges: Vec<HWND>,
    action_label: Option<String>,
    action: Option<Box<dyn FnMut(&[String])>>,
    danger_label: Option<String>,
    confirm_label: String,
    cancel_label: String,
    hover: Option<u8>,
    pressed: Option<u8>,
    done: bool,
    result: FormDialogResult,
}

static LIST_DIALOG_REGISTERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static FORM_DIALOG_REGISTERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const LIST_DIALOG_CLASS: &str = "EasyDictWinListDialog";
const FORM_DIALOG_CLASS: &str = "EasyDictWinFormDialog";

fn dialog_sc(dpi: u32) -> impl Fn(i32) -> i32 {
    move |v| crate::dpi::scale_size((v, 0), dpi).0
}

unsafe fn register_list_dialog_class(instance: HINSTANCE) {
    unsafe { register_modal_class(instance, LIST_DIALOG_CLASS, Some(list_dialog_wndproc), &LIST_DIALOG_REGISTERED) };
}

unsafe fn register_form_dialog_class(instance: HINSTANCE) {
    unsafe { register_modal_class(instance, FORM_DIALOG_CLASS, Some(form_dialog_wndproc), &FORM_DIALOG_REGISTERED) };
}

unsafe fn fit_dialog_client(hwnd: HWND, want_cw: i32, want_ch: i32) {
    unsafe {
        let mut cr: RECT = std::mem::zeroed();
        let mut wr: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut cr);
        GetWindowRect(hwnd, &mut wr);
        let ow = (wr.right - wr.left) + (want_cw - cr.right);
        let oh = (wr.bottom - wr.top) + (want_ch - cr.bottom);
        SetWindowPos(hwnd, ptr::null_mut(), 0, 0, ow.max(1), oh.max(1), SWP_NOMOVE | SWP_NOZORDER);
    }
}

pub(crate) unsafe fn center_dialog(owner: HWND, hwnd: HWND) {
    unsafe {
        let mut or: RECT = std::mem::zeroed();
        let mut wr: RECT = std::mem::zeroed();
        GetWindowRect(hwnd, &mut wr);
        let ww = wr.right - wr.left;
        let wh = wr.bottom - wr.top;
        let (x, y) = if !owner.is_null() && GetWindowRect(owner, &mut or) != 0 {
            (or.left + (or.right - or.left - ww) / 2, or.top + (or.bottom - or.top - wh) / 2)
        } else { (0, 0) };
        SetWindowPos(hwnd, ptr::null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
    }
}

fn dialog_buttons_right(w: i32, h: i32, sc: &impl Fn(i32) -> i32,
                        cancel_label: &str, confirm_label: &str) -> Vec<(u8, RECT, String, ButtonKind)> {
    let bw = sc(88);
    let bh = sc(32);
    let gap = sc(8);
    let right = w - sc(24);
    let bottom = h - sc(20);
    vec![
        (1, RECT { left: right - bw * 2 - gap, top: bottom - bh, right: right - bw - gap, bottom },
         cancel_label.to_string(), ButtonKind::Secondary),
        (2, RECT { left: right - bw, top: bottom - bh, right, bottom },
         confirm_label.to_string(), ButtonKind::Primary),
    ]
}

fn list_dialog_buttons(w: i32, h: i32, dpi: u32, st: &ListDialogState) -> Vec<(u8, RECT, String, ButtonKind)> {
    let sc = dialog_sc(dpi);
    dialog_buttons_right(w, h, &sc, &st.cancel_label, &st.confirm_label)
}

fn list_dialog_hit(st: &ListDialogState, w: i32, h: i32, x: i32, y: i32) -> Option<u8> {
    let dpi = crate::dpi::for_window(unsafe { GetParent(st.list) });
    let dpi = if dpi == 0 { 96 } else { dpi };
    for (id, rc, _, _) in list_dialog_buttons(w, h, dpi, st) {
        if point_in(rc, x, y) { return Some(id); }
    }
    None
}

fn list_dialog_confirm(hwnd: HWND, st: &mut ListDialogState) {
    let sel = unsafe { SendMessageW(st.list, DLG_LB_GETCURSEL, 0, 0) };
    let sel = if sel < 0 { 0 } else { sel as usize };
    st.result = st.items.get(sel).map(|_| sel);
    st.done = true;
    unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
}

fn list_dialog_cancel(hwnd: HWND, st: &mut ListDialogState) {
    st.result = None;
    st.done = true;
    unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
}

/// Modal single-choice list dialog, matching Android's AlertDialog single
/// choice items and iced's pick_list selected row style.
pub fn list_dialog(
    owner: HWND, dark: bool, title: &str, items: &[String], selected: usize, confirm_label: &str,
) -> Option<usize> {
    if items.is_empty() { return None; }
    unsafe {
        let instance = GetModuleHandleW(ptr::null());
        register_list_dialog_class(instance);
        let dpi = if owner.is_null() { 96 } else { crate::dpi::for_window(owner) };
        let sc = dialog_sc(dpi);
        let font = create_font(sc(13), FW_NORMAL as i32);
        let hwnd = create_modal_window(owner, LIST_DIALOG_CLASS, title, sc(460), sc(380));
        if hwnd.is_null() {
            DeleteObject(font as HGDIOBJ);
            return None;
        }
        fit_dialog_client(hwnd, sc(460), sc(340));
        center_dialog(owner, hwnd);
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let list_rc = RECT {
            left: sc(20), top: sc(16), right: rc.right - sc(20), bottom: rc.bottom - sc(76),
        };
        let list_class = wide("LISTBOX");
        let style = WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_TABSTOP
            | LBS_NOTIFY as u32 | LBS_HASSTRINGS as u32
            | LBS_OWNERDRAWFIXED as u32 | LBS_NOINTEGRALHEIGHT as u32;
        let list = CreateWindowExW(
            0, list_class.as_ptr(), ptr::null(),
            style,
            list_rc.left, list_rc.top, list_rc.right - list_rc.left, list_rc.bottom - list_rc.top,
            hwnd, DLG_ID_LIST as isize as HMENU, instance, ptr::null(),
        );
        if list.is_null() {
            DestroyWindow(hwnd);
            DeleteObject(font as HGDIOBJ);
            return None;
        }
        SendMessageW(list, WM_SETFONT, font as usize, 1);
        SendMessageW(list, DLG_LB_RESETCONTENT, 0, 0);
        for item in items {
            let text = wide(item);
            SendMessageW(list, DLG_LB_ADDSTRING, 0, text.as_ptr() as isize);
        }
        let sel = selected.min(items.len() - 1);
        SendMessageW(list, DLG_LB_SETCURSEL, sel, 0);
        SetWindowSubclass(list, Some(list_dialog_subclass), 1, 0);
        let t = strings();
        let mut state = Box::new(ListDialogState {
            dark,
            items: items.to_vec(),
            font,
            input_brush: CreateSolidBrush(Palette::new(dark).input_bg),
            confirm_label: confirm_label.to_string(),
            cancel_label: t.btn_cancel.to_string(),
            list,
            hover: None,
            pressed: None,
            done: false,
            result: None,
        });
        let raw = &mut *state as *mut ListDialogState;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        show_modal_window(owner, hwnd, list);
        let mut msg: MSG = std::mem::zeroed();
        loop {
            let ret = GetMessageW(&mut msg, ptr::null_mut(), 0, 0);
            if ret <= 0 { break; }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if state.done { break; }
        }
        close_modal_window(owner, hwnd);
        DeleteObject(state.font as HGDIOBJ);
        DeleteObject(state.input_brush as HGDIOBJ);
        state.result
    }
}

unsafe extern "system" fn list_dialog_subclass(
    hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize,
) -> LRESULT {
    unsafe {
        if msg == WM_KEYDOWN {
            match wparam as u16 {
                VK_RETURN => {
                    let parent = GetParent(hwnd);
                    PostMessageW(parent, WM_DIALOG_CONFIRM, 0, 0);
                    return 0;
                }
                VK_ESCAPE => {
                    let parent = GetParent(hwnd);
                    PostMessageW(parent, WM_CLOSE, 0, 0);
                    return 0;
                }
                _ => {}
            }
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

unsafe extern "system" fn list_dialog_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => 1,
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_PAINT => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ListDialogState;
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
                let sc = dialog_sc(dpi);
                let list_rc = RECT {
                    left: sc(20), top: sc(16), right: w - sc(20), bottom: h - sc(76),
                };
                let pad = sc(1).max(1);
                let outer = RECT {
                    left: list_rc.left - pad, top: list_rc.top - pad,
                    right: list_rc.right + pad, bottom: list_rc.bottom + pad,
                };
                let focus = GetFocus();
                let border = if focus == st.list { pal.primary } else { pal.input_border };
                draw_field_frame(mem, outer, sc(5) + pad, pal.input_bg, border, pad, pal.window_bg);
                for (id, r, label, kind) in list_dialog_buttons(w, h, dpi, st) {
                    draw_button(mem, r, &label, &pal, st.font,
                        st.hover == Some(id), st.pressed == Some(id), false, false, kind);
                }
                BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
                SelectObject(mem, old_bmp);
                DeleteObject(bmp);
                DeleteDC(mem);
                EndPaint(hwnd, &ps);
                0
            }
            WM_DRAWITEM => {
                if lparam == 0 { return 0; }
                let d = &*(lparam as *const DRAWITEMSTRUCT);
                if d.CtlID as u16 != DLG_ID_LIST { return 0; }
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ListDialogState;
                if p.is_null() || d.itemID == u32::MAX { return 0; }
                let st = &*p;
                let pal = Palette::new(st.dark);
                let selected = d.itemState & ODS_SELECTED != 0;
                let bg = if selected { pal.nav_selected } else { pal.input_bg };
                let brush = CreateSolidBrush(bg);
                FillRect(d.hDC, &d.rcItem, brush);
                DeleteObject(brush);
                if let Some(item) = st.items.get(d.itemID as usize) {
                    let dpi = crate::dpi::for_window(hwnd);
                    let sc = dialog_sc(dpi);
                    let mut tr = d.rcItem;
                    tr.left += sc(10);
                    tr.right -= sc(10);
                    let color = if selected { pal.primary } else { pal.text };
                    draw_text(d.hDC, item, tr, color, st.font,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
                }
                0
            }
            WM_MEASUREITEM => {
                if lparam == 0 { return 0; }
                let m = &mut *(lparam as *mut MEASUREITEMSTRUCT);
                if m.CtlID as u16 == DLG_ID_LIST {
                    let dpi = crate::dpi::for_window(hwnd);
                    let sc = dialog_sc(dpi);
                    m.itemHeight = sc(32) as u32;
                    return 1;
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CTLCOLORLISTBOX | WM_CTLCOLOREDIT => {
                let hdc = wparam as HDC;
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ListDialogState;
                if p.is_null() { return DefWindowProcW(hwnd, msg, wparam, lparam); }
                let pal = Palette::new((*p).dark);
                SetTextColor(hdc, pal.text);
                SetBkColor(hdc, pal.input_bg);
                (*p).input_brush as LRESULT
            }
            WM_MOUSEMOVE => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ListDialogState;
                if p.is_null() { return 0; }
                let st = &mut *p;
                let x = crate::loword_lparam(lparam) as i16 as i32;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let hit = list_dialog_hit(st, rc.right, rc.bottom, x, y);
                if st.hover != hit {
                    st.hover = hit;
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
                let mut tme: TRACKMOUSEEVENT = std::mem::zeroed();
                tme.cbSize = std::mem::size_of::<TRACKMOUSEEVENT>() as u32;
                tme.dwFlags = TME_LEAVE;
                tme.hwndTrack = hwnd;
                TrackMouseEvent(&mut tme);
                0
            }
            WM_MOUSELEAVE => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ListDialogState;
                if !p.is_null() && (*p).hover.take().is_some() {
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
                0
            }
            WM_LBUTTONDOWN => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ListDialogState;
                if p.is_null() { return 0; }
                let st = &mut *p;
                let x = crate::loword_lparam(lparam) as i16 as i32;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                st.pressed = list_dialog_hit(st, rc.right, rc.bottom, x, y);
                InvalidateRect(hwnd, ptr::null(), 0);
                0
            }
            WM_LBUTTONUP => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ListDialogState;
                if p.is_null() { return 0; }
                let st = &mut *p;
                let x = crate::loword_lparam(lparam) as i16 as i32;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let hit = list_dialog_hit(st, rc.right, rc.bottom, x, y);
                let pressed = st.pressed.take();
                if hit.is_some() && hit == pressed {
                    match hit {
                        Some(1) => list_dialog_cancel(hwnd, st),
                        Some(2) => list_dialog_confirm(hwnd, st),
                        _ => {}
                    }
                }
                InvalidateRect(hwnd, ptr::null(), 0);
                0
            }
            WM_DIALOG_CONFIRM => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ListDialogState;
                if !p.is_null() { list_dialog_confirm(hwnd, &mut *p); }
                0
            }
            WM_COMMAND => {
                let code = ((wparam >> 16) & 0xFFFF) as usize;
                let id = (wparam & 0xFFFF) as u16;
                if id == DLG_ID_LIST && code == DLG_LBN_DBLCLK {
                    let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ListDialogState;
                    if !p.is_null() { list_dialog_confirm(hwnd, &mut *p); }
                    return 0;
                }
                if id == DLG_ID_LIST && code == DLG_LBN_SELCHANGE {
                    let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ListDialogState;
                    if !p.is_null() { InvalidateRect((*p).list, ptr::null(), 0); }
                    return 0;
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_KEYDOWN => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ListDialogState;
                if !p.is_null() {
                    let st = &mut *p;
                    match wparam as u16 {
                        VK_ESCAPE => list_dialog_cancel(hwnd, st),
                        VK_RETURN => list_dialog_confirm(hwnd, st),
                        _ => {}
                    }
                }
                0
            }
            WM_CLOSE => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ListDialogState;
                if !p.is_null() { list_dialog_cancel(hwnd, &mut *p); }
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn form_buttons(st: &FormDialogState, w: i32, h: i32) -> Vec<(u8, RECT, String, ButtonKind)> {
    let sc = dialog_sc(st.dpi);
    let mut out = dialog_buttons_right(w, h, &sc, &st.cancel_label, &st.confirm_label);
    let bw = sc(88);
    let bh = sc(32);
    let gap = sc(8);
    let bottom = h - sc(20);
    let mut left = sc(24);
    if let Some(label) = &st.danger_label {
        out.push((4, RECT { left, top: bottom - bh, right: left + bw, bottom }, label.clone(), ButtonKind::Danger));
        left += bw + gap;
    }
    if let Some(label) = &st.action_label {
        out.push((3, RECT { left, top: bottom - bh, right: left + bw, bottom }, label.clone(), ButtonKind::Secondary));
    }
    out
}

fn form_field_texts(st: &FormDialogState) -> Vec<String> {
    st.fields.iter().map(|field| unsafe {
        let len = GetWindowTextLengthW(field.edit).max(0) as usize;
        let mut buf = vec![0u16; len + 2];
        let n = GetWindowTextW(field.edit, buf.as_mut_ptr(), buf.len() as i32);
        if n <= 0 { String::new() } else { String::from_utf16_lossy(&buf[..n as usize]) }
    }).collect()
}

fn form_confirm(hwnd: HWND, st: &mut FormDialogState) {
    st.result = FormDialogResult::Confirm(form_field_texts(st));
    st.done = true;
    unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
}

fn form_cancel(hwnd: HWND, st: &mut FormDialogState) {
    st.result = FormDialogResult::Cancel;
    st.done = true;
    unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
}

/// Modal form dialog with a small number of single-line text fields and
/// optional neutral/danger action buttons (for example Baidu key test or
/// language preview). Enter confirms, Esc cancels and Tab cycles fields,
/// matching iced text_input submit/unfocus semantics.
pub fn form_dialog(
    owner: HWND, dark: bool, title: &str,
    fields: &[(String, String)],
    action: Option<(String, Box<dyn FnMut(&[String])>)>,
    danger: Option<String>,
    confirm_label: &str,
) -> FormDialogResult {
    if fields.is_empty() { return FormDialogResult::Cancel; }
    unsafe {
        let instance = GetModuleHandleW(ptr::null());
        register_form_dialog_class(instance);
        let dpi = if owner.is_null() { 96 } else { crate::dpi::for_window(owner) };
        let sc = dialog_sc(dpi);
        let font = create_font(sc(13), FW_NORMAL as i32);
        let label_font = create_font(sc(12), FW_NORMAL as i32);
        let hwnd = create_modal_window(owner, FORM_DIALOG_CLASS, title, sc(460), sc(300));
        if hwnd.is_null() {
            DeleteObject(font as HGDIOBJ);
            DeleteObject(label_font as HGDIOBJ);
            return FormDialogResult::Cancel;
        }
        let want_w = sc(460);
        let label_h = sc(18);
        let field_h = sc(34);
        let label_gap = sc(4);
        let field_gap = sc(16);
        let top = sc(20);
        let n = fields.len() as i32;
        let fields_bottom = top + n * (label_h + label_gap + field_h) + (n - 1).max(0) * field_gap;
        let want_h = fields_bottom + sc(16) + sc(32) + sc(20);
        fit_dialog_client(hwnd, want_w, want_h);
        center_dialog(owner, hwnd);
        let mut cr: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut cr);
        let w = cr.right;
        let mut state = Box::new(FormDialogState {
            dark, dpi, font, label_font,
            input_brush: CreateSolidBrush(Palette::new(dark).input_bg),
            fields: Vec::new(),
            edges: Vec::new(),
            action_label: action.as_ref().map(|(label, _)| label.clone()),
            action: action.map(|(_, callback)| callback),
            danger_label: danger,
            confirm_label: confirm_label.to_string(),
            cancel_label: strings().btn_cancel.to_string(),
            hover: None,
            pressed: None,
            done: false,
            result: FormDialogResult::Cancel,
        });
        let mut y = top;
        let edit_class = wide("EDIT");
        let edit_style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL as u32;
        for (label, value) in fields {
            let frame = RECT { left: sc(24), top: y + label_h + label_gap, right: w - sc(24), bottom: y + label_h + label_gap + field_h };
            let text_h = {
                let dc = GetDC(hwnd);
                let old = SelectObject(dc, font as HGDIOBJ);
                let mut tm: TEXTMETRICW = std::mem::zeroed();
                let ok = GetTextMetricsW(dc, &mut tm);
                SelectObject(dc, old);
                ReleaseDC(hwnd, dc);
                if ok != 0 { tm.tmHeight + sc(2) } else { sc(18) }
            };
            let ey = frame.top + ((frame.bottom - frame.top - text_h) / 2).max(0);
            let value_w = wide(value);
            let edit = CreateWindowExW(
                0, edit_class.as_ptr(), value_w.as_ptr(), edit_style,
                frame.left, ey, frame.right - frame.left, text_h,
                hwnd, (state.fields.len() + 1) as isize as HMENU, instance, ptr::null(),
            );
            if edit.is_null() { continue; }
            SendMessageW(edit, WM_SETFONT, font as usize, 1);
            let r = sc(5) * 2;
            let rgn = CreateRoundRectRgn(0, 0, frame.right - frame.left + 1, text_h + 1, r, r);
            if !rgn.is_null() { SetWindowRgn(edit, rgn, 1); }
            SetWindowSubclass(edit, Some(form_edit_subclass), 1, 0);
            state.fields.push(FormField { label: label.clone(), edit, frame });
            state.edges.push(edit);
            y = frame.bottom + field_gap;
        }
        let state_ptr = &mut *state as *mut FormDialogState;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        let focus = state.edges.first().copied().unwrap_or(ptr::null_mut());
        show_modal_window(owner, hwnd, focus);
        if !focus.is_null() {
            SendMessageW(focus, EM_SETSEL, 0, -1);
        }
        let mut msg: MSG = std::mem::zeroed();
        loop {
            let ret = GetMessageW(&mut msg, ptr::null_mut(), 0, 0);
            if ret <= 0 { break; }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if state.done { break; }
        }
        close_modal_window(owner, hwnd);
        DeleteObject(state.font as HGDIOBJ);
        DeleteObject(state.label_font as HGDIOBJ);
        DeleteObject(state.input_brush as HGDIOBJ);
        std::mem::replace(&mut state.result, FormDialogResult::Cancel)
    }
}

unsafe extern "system" fn form_edit_subclass(
    hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize,
) -> LRESULT {
    unsafe {
        let dialog = GetParent(hwnd);
        match msg {
            WM_KEYDOWN => {
                match wparam as u16 {
                    VK_ESCAPE => {
                        PostMessageW(dialog, WM_CLOSE, 0, 0);
                        return 0;
                    }
                    VK_TAB => {
                        let p = GetWindowLongPtrW(dialog, GWLP_USERDATA) as *mut FormDialogState;
                        if !p.is_null() && !(*p).edges.is_empty() {
                            let edges = &(*p).edges;
                            let idx = edges.iter().position(|e| *e == hwnd).unwrap_or(0);
                            let shift = (GetKeyState(0x10) as u16 & 0x8000) != 0;
                            let next = if shift {
                                if idx == 0 { edges.len() - 1 } else { idx - 1 }
                            } else {
                                (idx + 1) % edges.len()
                            };
                            let target = edges[next];
                            SetFocus(target);
                            SendMessageW(target, EM_SETSEL, 0, -1);
                        }
                        return 0;
                    }
                    _ => {}
                }
            }
            WM_CHAR => {
                let ch = wparam as u32;
                if ch == 0x0D {
                    PostMessageW(dialog, WM_DIALOG_CONFIRM, 0, 0);
                    return 0;
                }
                if ch == 0x09 {
                    return 0;
                }
            }
            WM_SETFOCUS | WM_KILLFOCUS => {
                InvalidateRect(dialog, ptr::null(), 0);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

unsafe extern "system" fn form_dialog_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => 1,
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_PAINT => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FormDialogState;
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
                let sc = dialog_sc(st.dpi);
                let focus = GetFocus();
                let pad = sc(1).max(1);
                for field in &st.fields {
                    let mut lr = RECT {
                        left: field.frame.left, top: field.frame.top - sc(18) - sc(2),
                        right: field.frame.right, bottom: field.frame.top - sc(2),
                    };
                    lr.bottom = field.frame.top - sc(4);
                    lr.top = lr.bottom - sc(18);
                    draw_text(mem, &field.label, lr, pal.muted, st.label_font,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
                    let outer = RECT {
                        left: field.frame.left - pad, top: field.frame.top - pad,
                        right: field.frame.right + pad, bottom: field.frame.bottom + pad,
                    };
                    let border = if focus == field.edit { pal.primary } else { pal.input_border };
                    draw_field_frame(mem, outer, sc(5) + pad, pal.input_bg, border, pad, pal.window_bg);
                }
                for (id, r, label, kind) in form_buttons(st, w, h) {
                    draw_button(mem, r, &label, &pal, st.font,
                        st.hover == Some(id), st.pressed == Some(id), false, false, kind);
                }
                BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
                SelectObject(mem, old_bmp);
                DeleteObject(bmp);
                DeleteDC(mem);
                EndPaint(hwnd, &ps);
                0
            }
            WM_CTLCOLOREDIT => {
                let hdc = wparam as HDC;
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FormDialogState;
                if p.is_null() { return DefWindowProcW(hwnd, msg, wparam, lparam); }
                let pal = Palette::new((*p).dark);
                SetTextColor(hdc, pal.text);
                SetBkColor(hdc, pal.input_bg);
                SetBkMode(hdc, TRANSPARENT as i32);
                (*p).input_brush as LRESULT
            }
            WM_MOUSEMOVE => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FormDialogState;
                if p.is_null() { return 0; }
                let st = &mut *p;
                let x = crate::loword_lparam(lparam) as i16 as i32;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let hit = form_buttons(st, rc.right, rc.bottom).into_iter()
                    .find(|(_, r, _, _)| point_in(*r, x, y)).map(|(id, _, _, _)| id);
                if st.hover != hit {
                    st.hover = hit;
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
                let mut tme: TRACKMOUSEEVENT = std::mem::zeroed();
                tme.cbSize = std::mem::size_of::<TRACKMOUSEEVENT>() as u32;
                tme.dwFlags = TME_LEAVE;
                tme.hwndTrack = hwnd;
                TrackMouseEvent(&mut tme);
                0
            }
            WM_MOUSELEAVE => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FormDialogState;
                if !p.is_null() && (*p).hover.take().is_some() {
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
                0
            }
            WM_LBUTTONDOWN => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FormDialogState;
                if p.is_null() { return 0; }
                let st = &mut *p;
                let x = crate::loword_lparam(lparam) as i16 as i32;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let hit = form_buttons(st, rc.right, rc.bottom).into_iter()
                    .find(|(_, r, _, _)| point_in(*r, x, y)).map(|(id, _, _, _)| id);
                if hit.is_none() {
                    SetFocus(hwnd);
                }
                st.pressed = hit;
                InvalidateRect(hwnd, ptr::null(), 0);
                0
            }
            WM_LBUTTONUP => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FormDialogState;
                if p.is_null() { return 0; }
                let st = &mut *p;
                let x = crate::loword_lparam(lparam) as i16 as i32;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let hit = form_buttons(st, rc.right, rc.bottom).into_iter()
                    .find(|(_, r, _, _)| point_in(*r, x, y)).map(|(id, _, _, _)| id);
                let pressed = st.pressed.take();
                if hit.is_some() && hit == pressed {
                    match hit {
                        Some(1) => form_cancel(hwnd, st),
                        Some(2) => form_confirm(hwnd, st),
                        Some(3) => {
                            let vals = form_field_texts(st);
                            if let Some(callback) = st.action.as_mut() {
                                callback(&vals);
                            }
                        }
                        Some(4) => {
                            st.result = FormDialogResult::Danger;
                            st.done = true;
                            PostMessageW(hwnd, WM_NULL, 0, 0);
                        }
                        _ => {}
                    }
                }
                InvalidateRect(hwnd, ptr::null(), 0);
                0
            }
            WM_DIALOG_CONFIRM => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FormDialogState;
                if !p.is_null() { form_confirm(hwnd, &mut *p); }
                0
            }
            WM_KEYDOWN => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FormDialogState;
                if !p.is_null() {
                    let st = &mut *p;
                    match wparam as u16 {
                        VK_ESCAPE => form_cancel(hwnd, st),
                        VK_RETURN => form_confirm(hwnd, st),
                        VK_TAB => {
                            if let Some(first) = st.edges.first() {
                                SetFocus(*first);
                                SendMessageW(*first, EM_SETSEL, 0, -1);
                            }
                        }
                        _ => {}
                    }
                }
                0
            }
            WM_CLOSE => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FormDialogState;
                if !p.is_null() { form_cancel(hwnd, &mut *p); }
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
