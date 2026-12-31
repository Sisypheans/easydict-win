//! On-demand OCR model download manager.
//!
//! Fully custom-painted through [`crate::settings_ui`] so the dialog uses the
//! same palette, cards, buttons, progress bar, picker and confirm dialog as the
//! main settings window.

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

const CLASS: &str = "EasyDictWinOcrSettings";
const WM_APP_OCR_EVENT: u32 = 0x8000 + 20;

#[derive(Debug, Clone)]
pub struct OcrSnapshot {
    pub installed: bool,
}

#[derive(Debug, Clone)]
pub enum OcrJob {
    Download,
    Delete,
}

#[derive(Debug, Clone)]
pub enum OcrEvent {
    Progress { downloaded: u64, total: Option<u64> },
    Finished { installed: bool, status: String, ok: bool },
}

pub type OcrRunner = dyn Fn(OcrJob, Sender<OcrEvent>) + Send + Sync + 'static;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hot {
    Download,
    Delete,
    Close,
}

struct OcrState {
    installed: bool,
    runner: Arc<OcrRunner>,
    tx: Sender<OcrEvent>,
    events: Arc<Mutex<Vec<OcrEvent>>>,
    busy: bool,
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

impl Drop for OcrState {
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

fn with_state<R>(hwnd: HWND, f: impl FnOnce(&mut OcrState) -> R) -> Option<R> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OcrState };
    if ptr.is_null() { return None; }
    Some(f(unsafe { &mut *ptr }))
}

fn fmt_size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    format!("{:.1} MB", bytes as f64 / MB)
}

fn fill(pattern: &str, a: &str, b: Option<&str>) -> String {
    let out = pattern.replacen("{}", a, 1);
    match b {
        Some(b) => out.replacen("{}", b, 1),
        None => out,
    }
}

fn card_rect(w: i32, h: i32, dpi: u32) -> RECT {
    RECT { left: sc(24, dpi), top: sc(78, dpi), right: w - sc(24, dpi), bottom: h - sc(74, dpi) }
}

fn close_rect(w: i32, h: i32, dpi: u32) -> RECT {
    RECT {
        left: w - sc(24, dpi) - sc(88, dpi), top: h - sc(18, dpi) - sc(32, dpi),
        right: w - sc(24, dpi), bottom: h - sc(18, dpi),
    }
}

fn action_rect(w: i32, h: i32, dpi: u32) -> RECT {
    let card = card_rect(w, h, dpi);
    let bw = sc(92, dpi);
    let bh = sc(32, dpi);
    RECT {
        left: card.right - sc(20, dpi) - bw,
        top: card.bottom - sc(18, dpi) - bh,
        right: card.right - sc(20, dpi),
        bottom: card.bottom - sc(18, dpi),
    }
}

fn hit_test(st: &OcrState, w: i32, h: i32, x: i32, y: i32) -> Option<Hot> {
    let dpi = st.dpi;
    if ui::point_in(close_rect(w, h, dpi), x, y) { return Some(Hot::Close); }
    if st.busy { return None; }
    if ui::point_in(action_rect(w, h, dpi), x, y) {
        return Some(if st.installed { Hot::Delete } else { Hot::Download });
    }
    None
}

unsafe fn paint(hwnd: HWND) {
    unsafe {
        let Some((installed, busy, downloaded, total, dark, dpi, hover, pressed, result, result_ok, font, title_font, small_font)) =
            with_state(hwnd, |st| (
                st.installed, st.busy, st.downloaded, st.total, st.dark, st.dpi,
                st.hover, st.pressed, st.result.clone(), st.result_ok,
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
        ui::draw_text(mem, t.ocr_settings, title_rc, p.text, title_font,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
        let sub_rc = RECT { left: sc(24, dpi), top: sc(44, dpi), right: w - sc(24, dpi), bottom: sc(64, dpi) };
        ui::draw_text(mem, t.ocr_model_section, sub_rc, p.muted, small_font,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);

        // Model card.
        let card = card_rect(w, h, dpi);
        ui::draw_card(mem, card, &p, sc(10, dpi));
        let mut section_rc = RECT {
            left: card.left + sc(20, dpi), top: card.top + sc(16, dpi),
            right: card.right - sc(20, dpi), bottom: card.top + sc(42, dpi),
        };
        let medium = ui::create_font(sc(15, dpi), FW_SEMIBOLD as i32);
        ui::draw_text(mem, t.ocr_model_section, section_rc, p.text, medium,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
        DeleteObject(medium as HGDIOBJ);
        section_rc.top = card.top + sc(46, dpi);
        section_rc.bottom = card.top + sc(100, dpi);
        ui::draw_text(mem, t.ocr_model_desc, section_rc, p.muted, small_font,
            DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX);

        let status = if busy {
            match total {
                Some(total) if total > 0 => fill(t.sudachi_status_downloading, &fmt_size(downloaded), Some(&fmt_size(total))),
                _ => fill(t.sudachi_status_downloading_unknown, &fmt_size(downloaded), None),
            }
        } else if installed {
            t.ocr_status_installed.to_string()
        } else {
            t.sudachi_status_not_installed.to_string()
        };
        let status_rc = RECT {
            left: card.left + sc(20, dpi), top: card.top + sc(106, dpi),
            right: card.right - sc(20, dpi), bottom: card.top + sc(128, dpi),
        };
        ui::draw_text(mem, &status, status_rc, if installed && !busy { p.primary } else { p.muted }, font,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);

        let action = action_rect(w, h, dpi);
        if busy {
            let progress = RECT {
                left: card.left + sc(20, dpi), top: card.top + sc(138, dpi),
                right: card.right - sc(20, dpi), bottom: card.top + sc(146, dpi),
            };
            let frac = total.filter(|t| *t > 0).map(|t| downloaded.min(t) as f32 / t as f32);
            ui::draw_progress(mem, progress, frac, &p);
        } else {
            let (label, kind, hot) = if installed {
                (t.sudachi_action_delete, ButtonKind::Danger, Hot::Delete)
            } else {
                (t.sudachi_action_download, ButtonKind::Primary, Hot::Download)
            };
            ui::draw_button(mem, action, label, &p, font,
                hover == Some(hot), pressed == Some(hot), false, false, kind);
        }

        // Result line fills the left side of the action row.
        let mut res_rc = RECT {
            left: card.left + sc(20, dpi), top: card.bottom - sc(18, dpi) - sc(44, dpi),
            right: action.left - sc(12, dpi), bottom: card.bottom - sc(18, dpi),
        };
        if res_rc.right > res_rc.left && !result.is_empty() {
            ui::draw_text(mem, &result, res_rc, if result_ok { p.muted } else { p.danger }, small_font,
                DT_LEFT | DT_VCENTER | DT_WORDBREAK | DT_NOPREFIX);
        }
        let _ = &mut res_rc;

        ui::draw_button(mem, close_rect(w, h, dpi), t.btn_close, &p, font,
            hover == Some(Hot::Close), pressed == Some(Hot::Close), false, false, ButtonKind::Secondary);

        BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        DeleteObject(bmp);
        DeleteDC(mem);
        EndPaint(hwnd, &ps);
    }
}

fn dispatch_job(hwnd: HWND, job: OcrJob) {
    let sender = with_state(hwnd, |st| {
        if st.busy { return None; }
        st.busy = true;
        st.downloaded = 0;
        st.total = None;
        st.result.clear();
        st.result_ok = true;
        Some((Arc::clone(&st.runner), st.tx.clone()))
    }).flatten();
    unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
    if let Some((runner, tx)) = sender { runner(job, tx); }
}

fn poll_events(hwnd: HWND) {
    let events: Vec<OcrEvent> = with_state(hwnd, |st| {
        let mut q = st.events.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *q)
    }).unwrap_or_default();
    if events.is_empty() { return; }
    with_state(hwnd, |st| {
        for event in events {
            match event {
                OcrEvent::Progress { downloaded, total } => {
                    st.downloaded = downloaded;
                    st.total = total;
                }
                OcrEvent::Finished { installed, status, ok } => {
                    st.installed = installed;
                    st.busy = false;
                    st.result = status;
                    st.result_ok = ok;
                }
            }
        }
    });
    unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
}

fn activate_hot(hwnd: HWND, hot: Hot) {
    match hot {
        Hot::Close => {
            with_state(hwnd, |st| st.done = true);
            unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
        }
        Hot::Download => dispatch_job(hwnd, OcrJob::Download),
        Hot::Delete => {
            let (installed, dark) = with_state(hwnd, |st| (st.installed, st.dark)).unwrap_or((false, false));
            if !installed { return; }
            if ui::message_dialog(hwnd, strings().ocr_delete_title, strings().ocr_delete_message, dark, true) {
                dispatch_job(hwnd, OcrJob::Delete);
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
        return Err(crate::Error::Win32("RegisterClassExW(ocr) failed"));
    }
    Ok(())
}

pub fn show_ocr_settings(parent: HWND, snapshot: OcrSnapshot, runner: Arc<OcrRunner>) -> Result<()> {
    let dpi = crate::dpi::for_window(parent);
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    register_class(instance)?;
    let hwnd = unsafe {
        ui::create_modal_window(parent, CLASS, strings().ocr_settings, sc(620, dpi), sc(440, dpi))
    };
    if hwnd.is_null() { return Err(crate::Error::Win32("CreateWindowExW(ocr) failed")); }
    let dark = crate::settings_dark();
    let font = ui::create_font(sc(13, dpi), FW_NORMAL as i32);
    let title_font = ui::create_font(sc(20, dpi), FW_SEMIBOLD as i32);
    let small_font = ui::create_font(sc(12, dpi), FW_NORMAL as i32);
    let (tx, rx) = mpsc::channel();
    let events: Arc<Mutex<Vec<OcrEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let queue = Arc::clone(&events);
    let hwnd_usize = hwnd as usize;
    std::thread::spawn(move || {
        while let Ok(ev) = rx.recv() {
            let hwnd = hwnd_usize as HWND;
            if unsafe { IsWindow(hwnd) } == 0 { break; }
            if let Ok(mut q) = queue.lock() { q.push(ev); }
            if unsafe { PostMessageW(hwnd, WM_APP_OCR_EVENT, 0, 0) } == 0 { break; }
        }
    });
    let state = Box::new(OcrState {
        installed: snapshot.installed,
        runner, tx, events,
        busy: false, downloaded: 0, total: None,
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
        Err(payload) => { crate::log_panic("ocr_settings_wndproc", payload); 0 }
    }
}

unsafe fn dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => 1,
            WM_PAINT => { paint(hwnd); 0 }
            WM_APP_OCR_EVENT => { poll_events(hwnd); 0 }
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
                            let mut list = Vec::new();
                            if !st.busy {
                                list.push(if st.installed { Hot::Delete } else { Hot::Download });
                            }
                            list.push(Hot::Close);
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
            WM_MOUSEMOVE => {
                let x = crate::loword_lparam(lparam) as i16 as i32;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let hit = with_state(hwnd, |st| hit_test(st, rc.right, rc.bottom, x, y)).flatten();
                let changed = with_state(hwnd, |st| {
                    if st.hover != hit { st.hover = hit; true } else { false }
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
