//! Fullscreen screenshot + modal drag selection window (pure Win32 GDI).
//!
//! Captures the virtual screen before showing a topmost overlay, dims the
//! background, reveals the dragged rectangle, and returns its pixels as tightly
//! packed RGB. Esc or right-click cancels.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::sync::Once;

use windows_sys::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::window::activate_foreground;

const CLASS: &str = "EasyDictWinRegionCapture";
const WM_CAPTURE_DONE: u32 = WM_APP + 44;
const VK_ESCAPE: u32 = 0x1B;
const IDC_CROSS: isize = 32515;

fn wide(text: &str) -> Vec<u16> {
    std::ffi::OsStr::new(text).encode_wide().chain(std::iter::once(0)).collect()
}

fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | (g << 8) | (b << 16)
}

pub struct CapturedImage {
    pub rgb: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

struct ScreenShot {
    dc: HDC,
    dim_dc: HDC,
    shot_bmp: HGDIOBJ,
    dim_bmp: HGDIOBJ,
    bits: *mut u32,
    virtual_x: i32,
    virtual_y: i32,
    width: i32,
    height: i32,
}

impl Drop for ScreenShot {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.shot_bmp);
            SelectObject(self.dim_dc, self.dim_bmp);
            DeleteDC(self.dc);
            DeleteDC(self.dim_dc);
            DeleteObject(self.shot_bmp);
            DeleteObject(self.dim_bmp);
        }
    }
}

impl ScreenShot {
    fn capture() -> Option<Self> {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if vw <= 0 || vh <= 0 { return None; }
            let screen_dc = GetDC(ptr::null_mut());
            if screen_dc.is_null() { return None; }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: vw,
                    biHeight: -vh,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..std::mem::zeroed()
                },
                bmiColors: [std::mem::zeroed()],
            };
            let mut shot_bits: *mut c_void = ptr::null_mut();
            let mut dim_bits: *mut c_void = ptr::null_mut();
            let shot_bmp = CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &mut shot_bits, ptr::null_mut(), 0);
            let dim_bmp = CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &mut dim_bits, ptr::null_mut(), 0);
            if shot_bmp.is_null() || dim_bmp.is_null() {
                if !shot_bmp.is_null() { DeleteObject(shot_bmp); }
                if !dim_bmp.is_null() { DeleteObject(dim_bmp); }
                ReleaseDC(ptr::null_mut(), screen_dc);
                return None;
            }
            let dc = CreateCompatibleDC(screen_dc);
            let dim_dc = CreateCompatibleDC(screen_dc);
            let old_shot = SelectObject(dc, shot_bmp);
            let old_dim = SelectObject(dim_dc, dim_bmp);
            let ok = BitBlt(dc, 0, 0, vw, vh, screen_dc, vx, vy, SRCCOPY | CAPTUREBLT);
            ReleaseDC(ptr::null_mut(), screen_dc);
            let _ = old_shot;
            let _ = old_dim;
            if ok == 0 {
                DeleteDC(dc);
                DeleteDC(dim_dc);
                DeleteObject(shot_bmp);
                DeleteObject(dim_bmp);
                return None;
            }
            let shot = shot_bits as *const u32;
            let dim = dim_bits as *mut u32;
            let count = (vw as usize) * (vh as usize);
            for i in 0..count {
                let p = *shot.add(i);
                let b = (p & 0xff) as u32;
                let g = ((p >> 8) & 0xff) as u32;
                let r = ((p >> 16) & 0xff) as u32;
                // 38% brightness keeps the background readable but clearly dim.
                let nb = (b * 38) / 100;
                let ng = (g * 38) / 100;
                let nr = (r * 38) / 100;
                *dim.add(i) = nb | (ng << 8) | (nr << 16);
            }
            Some(Self {
                dc,
                dim_dc,
                shot_bmp,
                dim_bmp,
                bits: shot_bits as *mut u32,
                virtual_x: vx,
                virtual_y: vy,
                width: vw,
                height: vh,
            })
        }
    }

    fn crop_rgb(&self, rect: (i32, i32, i32, i32), pad: i32) -> Option<CapturedImage> {
        let x0 = (rect.0 - pad).clamp(0, self.width);
        let y0 = (rect.1 - pad).clamp(0, self.height);
        let x1 = (rect.0 + rect.2 + pad).clamp(0, self.width);
        let y1 = (rect.1 + rect.3 + pad).clamp(0, self.height);
        let w = x1 - x0;
        let h = y1 - y0;
        if w <= 0 || h <= 0 { return None; }
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in y0..y1 {
            let row = unsafe { self.bits.add(((y * self.width + x0) as usize)) };
            for x in 0..w {
                let p = unsafe { *row.add(x as usize) };
                rgb.push(((p >> 16) & 0xff) as u8);
                rgb.push(((p >> 8) & 0xff) as u8);
                rgb.push((p & 0xff) as u8);
            }
        }
        Some(CapturedImage { rgb, width: w as u32, height: h as u32 })
    }
}

struct CaptureState {
    shot: ScreenShot,
    start: Option<POINT>,
    current: Option<POINT>,
    result: Option<(i32, i32, i32, i32)>,
    done: bool,
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CaptureState };
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let st = unsafe { &mut *ptr };
    match msg {
        WM_LBUTTONDOWN => {
            let p = POINT { x: (lparam & 0xffff) as i16 as i32, y: ((lparam >> 16) & 0xffff) as i16 as i32 };
            st.start = Some(p);
            st.current = Some(p);
            unsafe { SetCapture(hwnd) };
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            0
        }
        WM_MOUSEMOVE => {
            if st.start.is_some() {
                let p = POINT { x: (lparam & 0xffff) as i16 as i32, y: ((lparam >> 16) & 0xffff) as i16 as i32 };
                st.current = Some(p);
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            0
        }
        WM_LBUTTONUP => {
            if let (Some(a), Some(b)) = (st.start, st.current) {
                let x = a.x.min(b.x);
                let y = a.y.min(b.y);
                let w = (a.x.max(b.x) - x).abs();
                let h = (a.y.max(b.y) - y).abs();
                if w >= 4 && h >= 4 {
                    st.result = Some((x, y, w, h));
                }
            }
            st.done = true;
            unsafe { ReleaseCapture() };
            unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
            0
        }
        WM_RBUTTONDOWN => {
            st.done = true;
            unsafe { ReleaseCapture() };
            unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
            0
        }
        WM_KEYDOWN if wparam as u32 == VK_ESCAPE => {
            st.done = true;
            unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
            0
        }
        WM_PAINT => {
            unsafe { paint(hwnd, st) };
            0
        }
        WM_DESTROY => {
            unsafe { ReleaseCapture() };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn paint(hwnd: HWND, st: &CaptureState) {
    let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    if hdc.is_null() {
        return;
    }
    let mut cr: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(hwnd, &mut cr) };
    let w = cr.right.max(1);
    let h = cr.bottom.max(1);
    let back = unsafe { CreateCompatibleDC(hdc) };
    let back_bmp = unsafe { CreateCompatibleBitmap(hdc, w, h) };
    let old_back = unsafe { SelectObject(back, back_bmp) };
    let shot = &st.shot;
    let bw = shot.width.min(w);
    let bh = shot.height.min(h);
    unsafe {
        BitBlt(back, 0, 0, bw, bh, shot.dim_dc, 0, 0, SRCCOPY);
        if let Some((x, y, sw, sh)) = st.result.or_else(|| {
            match (st.start, st.current) {
                (Some(a), Some(b)) => {
                    let rx = a.x.min(b.x);
                    let ry = a.y.min(b.y);
                    let rw = (a.x.max(b.x) - rx).max(1);
                    let rh = (a.y.max(b.y) - ry).max(1);
                    Some((rx, ry, rw, rh))
                }
                _ => None,
            }
        }) {
            let rx = x.clamp(0, shot.width);
            let ry = y.clamp(0, shot.height);
            let rw = sw.min(shot.width - rx).max(0);
            let rh = sh.min(shot.height - ry).max(0);
            if rw > 0 && rh > 0 {
                BitBlt(back, rx, ry, rw, rh, shot.dc, rx, ry, SRCCOPY);
                let pen = CreatePen(PS_SOLID, 2, rgb(0, 120, 215));
                let old_pen = SelectObject(back, pen);
                let old_brush = SelectObject(back, GetStockObject(NULL_BRUSH));
                Rectangle(back, rx, ry, rx + rw, ry + rh);
                SelectObject(back, old_brush);
                SelectObject(back, old_pen);
                DeleteObject(pen);
                // Dimension hint near the selection's top-left corner.
                let mut label = [0u16; 64];
                let text = format!("{} × {}", rw, rh);
                for (i, ch) in text.encode_utf16().take(label.len() - 1).enumerate() {
                    label[i] = ch;
                }
                let face = wide("Segoe UI");
                let font = CreateFontW(
                    -16, 0, 0, 0, 400, 0, 0, 0,
                    DEFAULT_CHARSET as u32, 0, 0, CLEARTYPE_QUALITY as u32, 0,
                    face.as_ptr(),
                );
                let old_font = if font.is_null() { SelectObject(back, GetStockObject(DEFAULT_GUI_FONT)) } else { SelectObject(back, font) };
                SetBkMode(back, TRANSPARENT as i32);
                SetTextColor(back, rgb(255, 255, 255));
                let ty = if ry > 22 { ry - 20 } else { ry + 4 };
                TextOutW(back, rx + 2, ty, label.as_ptr(), text.encode_utf16().count().min(label.len() - 1) as i32);
                if !font.is_null() {
                    SelectObject(back, old_font);
                    DeleteObject(font);
                } else {
                    SelectObject(back, old_font);
                }
            }
        }
        BitBlt(hdc, 0, 0, w, h, back, 0, 0, SRCCOPY);
        SelectObject(back, old_back);
        DeleteObject(back_bmp);
        DeleteDC(back);
        EndPaint(hwnd, &ps);
    }
}

fn register(instance: HMODULE) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let class = wide(CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: ptr::null_mut(),
            hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_CROSS as *const u16) },
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: class.as_ptr(),
            hIconSm: ptr::null_mut(),
        };
        unsafe { RegisterClassExW(&wc) };
    });
}

/// Block the UI thread with a fullscreen selection overlay. Returns `None` on
/// Esc/right click or if the screen could not be captured.
pub fn capture_region(owner: HWND) -> Option<CapturedImage> {
    let shot = ScreenShot::capture()?;
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    register(instance);
    let class = wide(CLASS);
    let title = wide("");
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            shot.virtual_x,
            shot.virtual_y,
            shot.width,
            shot.height,
            owner,
            ptr::null_mut(),
            instance,
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        return None;
    }
    let mut state = CaptureState { shot, start: None, current: None, result: None, done: false };
    let st_ptr = &mut state as *mut CaptureState;
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, st_ptr as isize);
        activate_foreground(hwnd, true);
        InvalidateRect(hwnd, ptr::null(), 0);
    }
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        if state.done {
            break;
        }
        let ret = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
        if ret <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    unsafe {
        ReleaseCapture();
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        DestroyWindow(hwnd);
        if !owner.is_null() && IsWindowVisible(owner) != 0 {
            activate_foreground(owner, true);
        }
    }
    let rect = state.result?;
    // Small margin to keep kana ascenders/descenders inside the crop.
    state.shot.crop_rgb(rect, 6)
}