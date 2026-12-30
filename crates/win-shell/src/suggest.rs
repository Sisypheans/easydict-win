//! Independent Win32 popup for search suggestions.
//!
//! A separate top-level popup (not a child of the entry viewport) prevents
//! the suggestion list from being clipped by the Ultralight surface. It never
//! activates, so the main popup keeps ownership of IME input. The list is
//! filled asynchronously by `app` (dictionary prefix + lemma suggestions) and
//! clicked/arrow-key selected through the same native window.

use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
    GetDC, GetStockObject, GetSysColor, GetSysColorBrush, GetTextMetricsW, ReleaseDC, SelectObject,
    SetBkColor, SetBkMode, SetTextColor, SetWindowRgn, HGDIOBJ, PAINTSTRUCT, TEXTMETRICW,
    COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, DT_CALCRECT,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::window::wide;
use crate::{Error, Result};
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT};

const LB_ADDSTRING: u32 = 0x0180;
const LB_RESETCONTENT: u32 = 0x0184;
const LB_SETCURSEL: u32 = 0x0186;
const LB_GETCURSEL: u32 = 0x0188;
const LB_SETTOPINDEX: u32 = 0x0197;
const LB_SETITEMHEIGHT: u32 = 0x01A0;
const WM_GETFONT: u32 = 0x0031;
const EM_GETMARGINS: u32 = 0x00D4;
const WM_DRAWITEM: u32 = 0x002B;
const WM_MEASUREITEM: u32 = 0x002C;
const LBS_OWNERDRAWFIXED: u32 = 0x0010;
const LBS_NOINTEGRALHEIGHT: u32 = 0x0100;
// WinUser.h: ODT_MENU=1, ODT_LISTBOX=2, ODT_COMBOBOX=3, ODT_BUTTON=4,
// ODT_STATIC=5. Using 4 here silently skipped every WM_DRAWITEM, leaving the
// owner-drawn list completely blank.
const WM_ERASEBKGND: u32 = 0x0014;
const WM_PAINT: u32 = 0x000F;
const WM_CTLCOLORLISTBOX: u32 = 0x0134;
const ODT_LISTBOX: u32 = 2;
const ODS_SELECTED: u32 = 0x0001;
const LB_ERR: isize = -1;
const LBN_SELCHANGE: usize = 1;
const LBN_DBLCLK: usize = 2;
const SUGGEST_CLASS: &str = "EasyDictWinSuggest";
const LISTBOX_CLASS: &str = "LISTBOX";
const WM_SETFONT: u32 = 0x0030;
const WM_NCDESTROY: u32 = 0x0082;
const GWLP_USERDATA: i32 = -21;
const LBS_NOTIFY: u32 = 0x0001;
const LBS_HASSTRINGS: u32 = 0x0040;
const WS_BORDER: u32 = 0x0080_0000;
const DEFAULT_GUI_FONT: i32 = 17;
const VK_ESCAPE: usize = 0x1B;

pub(crate) const WM_APP_SUGGEST_PICK: u32 = 0x8000 + 9;

static SUGGEST_HWND: AtomicUsize = AtomicUsize::new(0);
static LIST_HWND: AtomicUsize = AtomicUsize::new(0);
static OWNER_HWND: AtomicUsize = AtomicUsize::new(0);
static HOST_HWND: AtomicUsize = AtomicUsize::new(0);
static VISIBLE: AtomicBool = AtomicBool::new(false);
static UPDATING: AtomicBool = AtomicBool::new(false);
static SELECTED: AtomicI32 = AtomicI32::new(-1);
static ITEMS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static PICKED: Mutex<Option<String>> = Mutex::new(None);
static DPI: AtomicU32 = AtomicU32::new(96);
static ROW_H: AtomicI32 = AtomicI32::new(0);
/// Suggestion list uses its own font, 2 logical pixels smaller than the input.
static SUGGEST_FONT: AtomicUsize = AtomicUsize::new(0);
static SUGGEST_FONT_KEY: AtomicUsize = AtomicUsize::new(0);
/// Set when the user dismisses the list (Escape, click elsewhere, focus loss).
/// Blocks late asynchronous suggestion results from re-opening the popup until
/// the next real edit or focus gain (egui PopupCloseBehavior::CloseOnClickOutside).
static DISMISSED: AtomicBool = AtomicBool::new(false);
/// Horizontal text inset shared with the EDIT's EM_GETMARGINS (egui/iced use
/// one style padding for both the field and its dropdown options).
static TEXT_PAD: AtomicI32 = AtomicI32::new(0);

fn atom_hwnd(addr: &AtomicUsize) -> HWND {
    addr.load(Ordering::Relaxed) as HWND
}

fn ensure_window() {
    if !atom_hwnd(&SUGGEST_HWND).is_null() {
        return;
    }
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    let class_name = wide(SUGGEST_CLASS);
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(suggest_wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: ptr::null_mut(),
        hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: ptr::null_mut(),
    };
    if unsafe { RegisterClassExW(&class) } == 0 {
        let err = unsafe { GetLastError() };
        if err != 1410 {
            tracing::warn!(err, "RegisterClassExW(suggest) failed");
            return;
        }
    }
    let title = wide("EasyDictWinSuggest");
    let owner = atom_hwnd(&OWNER_HWND);
    let popup = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_COMPOSITED,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            300,
            300,
            owner,
            ptr::null_mut(),
            instance,
            ptr::null(),
        )
    };
    if popup.is_null() {
        tracing::warn!("CreateWindowExW(suggest) failed");
        return;
    }
    let list_name = wide(LISTBOX_CLASS);
    let list = unsafe {
        CreateWindowExW(
            0,
            list_name.as_ptr(),
            ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | LBS_NOTIFY | LBS_HASSTRINGS
                | LBS_OWNERDRAWFIXED | LBS_NOINTEGRALHEIGHT,
            0,
            0,
            300,
            300,
            popup,
            ptr::null_mut(),
            instance,
            ptr::null(),
        )
    };
    if list.is_null() {
        unsafe { DestroyWindow(popup) };
        tracing::warn!("CreateWindowExW(suggest listbox) failed");
        return;
    }
    let font = unsafe { GetStockObject(DEFAULT_GUI_FONT) };
    unsafe {
        SetWindowLongPtrW(popup, GWLP_USERDATA, HOST_HWND.load(Ordering::Relaxed) as isize);
        SendMessageW(list, WM_SETFONT, font as *mut core::ffi::c_void as usize, 1);
    }
    SUGGEST_HWND.store(popup as usize, Ordering::Relaxed);
    LIST_HWND.store(list as usize, Ordering::Relaxed);
}

pub(crate) fn init(owner: HWND, host: HWND) {
    OWNER_HWND.store(owner as usize, Ordering::Relaxed);
    HOST_HWND.store(host as usize, Ordering::Relaxed);
}

pub(crate) fn set_dpi(dpi: u32) {
    DPI.store(dpi.max(48), Ordering::Relaxed);
}

/// Show the suggestion list under the search Edit, or hide it when empty.
pub fn set_suggestions(items: &[String]) {
    ensure_window();
    let list = atom_hwnd(&LIST_HWND);
    if list.is_null() {
        return;
    }
    if items.is_empty() {
        hide();
        return;
    }
    // A query that was already in flight when the input lost focus (or the
    // user clicked elsewhere / pressed Escape) must not reopen the list.
    if DISMISSED.load(Ordering::Relaxed) {
        hide();
        return;
    }
    if let Ok(mut guard) = ITEMS.lock() {
        *guard = items.to_vec();
    }
    // Sync the list font/item height before inserting strings: the first
    // LB_ADDSTRING sends WM_MEASUREITEM, which must already see the height
    // derived from the EDIT's font.
    sync_list_font(list);
    UPDATING.store(true, Ordering::Relaxed);
    unsafe {
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        for item in items {
            let text = wide(item);
            SendMessageW(list, LB_ADDSTRING, 0, text.as_ptr() as isize);
        }
        SendMessageW(list, LB_SETCURSEL, LB_ERR as usize, 0);
    }
    SELECTED.store(-1, Ordering::Relaxed);
    UPDATING.store(false, Ordering::Relaxed);
    place_popup(items.len());
    VISIBLE.store(true, Ordering::Relaxed);
    let popup = atom_hwnd(&SUGGEST_HWND);
    if !popup.is_null() {
        // place_popup only repositions; showing has to be explicit, otherwise
        // the popup is moved offscreen/updated while still hidden.
        unsafe { ShowWindow(popup, SW_SHOWNOACTIVATE) };
    }
}

/// Width the suggestion popup to the search Edit (never wider than it) and
/// position it directly below the Edit's current screen rect.
fn ensure_suggest_font(list: HWND) -> HGDIOBJ {
    let dpi = DPI.load(Ordering::Relaxed);
    let px = (crate::search_box::font_px() as i32 - 2).max(8);
    let key = ((dpi as usize) << 16) | (px as usize & 0xFFFF);
    let mut stored = SUGGEST_FONT.load(Ordering::Relaxed);
    if stored == 0 || SUGGEST_FONT_KEY.load(Ordering::Relaxed) != key {
        let font = crate::ui_font::segoe_ui(ptr::null_mut(), dpi, px, false);
        if !font.is_null() {
            let old = SUGGEST_FONT.swap(font as usize, Ordering::Relaxed);
            SUGGEST_FONT_KEY.store(key, Ordering::Relaxed);
            stored = font as usize;
            if old != 0 {
                unsafe { DeleteObject(old as HGDIOBJ) };
            }
        }
    }
    if stored != 0 {
        unsafe { SendMessageW(list, WM_SETFONT, stored, 0) };
        return stored as HGDIOBJ;
    }
    // Fallback only if Segoe UI creation failed.
    let edit = crate::search_box::edit_hwnd();
    let mut fallback = if edit.is_null() {
        ptr::null_mut()
    } else {
        unsafe { SendMessageW(edit, WM_GETFONT, 0, 0) as HGDIOBJ }
    };
    if fallback.is_null() {
        fallback = unsafe { GetStockObject(DEFAULT_GUI_FONT) };
    }
    unsafe { SendMessageW(list, WM_SETFONT, fallback as usize, 0) };
    fallback
}

/// Width the suggestion popup to the search Edit (never wider than it) and
/// position it directly below the Edit's current screen rect.
fn sync_list_font(list: HWND) -> i32 {
    let dpi = DPI.load(Ordering::Relaxed);
    let edit = crate::search_box::edit_hwnd();
    let margins = if edit.is_null() {
        0
    } else {
        unsafe { SendMessageW(edit, EM_GETMARGINS, 0, 0) as usize }
    };
    if margins != 0 {
        TEXT_PAD.store((margins & 0xFFFF) as i32, Ordering::Relaxed);
    } else {
        TEXT_PAD.store(crate::dpi::scale_size((920, 10), dpi).1, Ordering::Relaxed);
    }
    let hfont = ensure_suggest_font(list);
    let row_h = unsafe {
        // Use a dedicated font 2 logical pixels smaller than the input
        // (16 -> 14 in quick mode, 18 -> 16 in main mode). Keep measuring a
        // mixed CJK/Latin sample because GDI's CJK fallback can be taller
        // than Segoe UI's TEXTMETRIC; tmHeight alone clipped glyph bottoms.
        let hdc = GetDC(list);
        let old = SelectObject(hdc, hfont);
        let mut tm: TEXTMETRICW = std::mem::zeroed();
        let ok = GetTextMetricsW(hdc, &mut tm);
        let sample = wide("在线翻译日本語Ag");
        let mut calc = RECT { left: 0, top: 0, right: crate::dpi::scale_size((920, 400), dpi).1, bottom: 0 };
        DrawTextW(hdc, sample.as_ptr(), -1, &mut calc,
            DT_SINGLELINE | DT_CALCRECT | DT_NOPREFIX);
        if !old.is_null() { SelectObject(hdc, old); }
        ReleaseDC(list, hdc);
        let metric = if ok != 0 && tm.tmHeight > 0 { tm.tmHeight } else { 20 };
        let measured = (calc.bottom - calc.top).max(0);
        let line = metric.max(measured).max(1);
        (line + crate::dpi::scale_size((920, 16), dpi).1).max(28)
    };
    ROW_H.store(row_h, Ordering::Relaxed);
    unsafe { SendMessageW(list, LB_SETITEMHEIGHT, 0, row_h as isize) };
    row_h
}

/// Width the suggestion popup to the search Edit (never wider than it) and
/// position it directly below the Edit's current screen rect.
fn place_popup(item_count: usize) {
    let popup = atom_hwnd(&SUGGEST_HWND);
    let list = atom_hwnd(&LIST_HWND);
    if popup.is_null() || list.is_null() {
        return;
    }
    let dpi = DPI.load(Ordering::Relaxed);
    let row_h = sync_list_font(list);
    let Some((left, _top, right, bottom)) = crate::search_box::screen_rect() else {
        hide();
        return;
    };
    // Follow the search box exactly: main-window sidebar edits are narrower
    // than 320 DIP, and the old hard minimum made the list overhang.
    let width = (right - left).max(1);
    let anchor_y = bottom + crate::dpi::scale_size((1, 2), dpi).1;
    let count = item_count.clamp(1, 12) as i32;
    // 1px border on each side of the WS_BORDER list box.
    let height = row_h * count + 2;
    unsafe {
        SetWindowPos(
            popup,
            HWND_TOPMOST,
            left,
            anchor_y,
            width,
            height,
            SWP_NOACTIVATE,
        );
        SetWindowPos(
            list,
            ptr::null_mut(),
            1,
            1,
            (width - 2).max(1),
            (height - 2).max(1),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        // Rounded flyout surface like the egui/iced menu overlay frame;
        // replaces the raw square WS_BORDER list box edge.
        let radius = crate::dpi::scale_size((920, 6), dpi).1;
        let rgn = CreateRoundRectRgn(0, 0, width + 1, height + 1, radius * 2, radius * 2);
        if !rgn.is_null() {
            SetWindowRgn(popup, rgn, 1);
        }
    }
}

/// Re-anchor a visible suggestion popup after the owner window moves, resizes
/// or switches between quick/main layouts. Owned top-level popups are not
/// moved by the system when their owner moves, so this must be driven by
/// WM_MOVE/WM_SIZE/layout.
pub(crate) fn reposition() {
    if !VISIBLE.load(Ordering::Relaxed) {
        return;
    }
    let count = ITEMS.lock().map(|g| g.len()).unwrap_or(0);
    if count == 0 {
        return;
    }
    place_popup(count);
}

pub(crate) fn hide() {
    DISMISSED.store(true, Ordering::Relaxed);
    let popup = atom_hwnd(&SUGGEST_HWND);
    if !popup.is_null() && VISIBLE.swap(false, Ordering::Relaxed) {
        unsafe { ShowWindow(popup, SW_HIDE) };
    }
    SELECTED.store(-1, Ordering::Relaxed);
}

/// A real text edit (or the input regaining focus) re-enables suggestions.
pub(crate) fn allow() {
    DISMISSED.store(false, Ordering::Relaxed);
}

/// True when `hwnd` belongs to the suggestion popup/list itself. Used to avoid
/// hiding the list while focus moves onto it during a suggestion click.
pub(crate) fn owns_window(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let popup = atom_hwnd(&SUGGEST_HWND);
    if popup.is_null() {
        return false;
    }
    hwnd == popup
        || hwnd == atom_hwnd(&LIST_HWND)
        || unsafe { IsChild(popup, hwnd) != 0 }
}

pub(crate) fn is_visible() -> bool {
    VISIBLE.load(Ordering::Relaxed)
}

/// Move the highlight in the list. `delta` is -1 (up) or +1 (down).
pub(crate) fn move_selection(delta: i32) {
    if !is_visible() {
        return;
    }
    let count = ITEMS.lock().map(|g| g.len()).unwrap_or(0) as i32;
    if count == 0 {
        return;
    }
    let list = atom_hwnd(&LIST_HWND);
    if list.is_null() {
        return;
    }
    let current = unsafe { SendMessageW(list, LB_GETCURSEL, 0, 0) } as i32;
    let next = if current < 0 {
        if delta >= 0 { 0 } else { count - 1 }
    } else {
        (current + delta).clamp(0, count - 1)
    };
    unsafe {
        SendMessageW(list, LB_SETCURSEL, next as usize, 0);
        SendMessageW(list, LB_SETTOPINDEX, next as usize, 0);
    }
    SELECTED.store(next, Ordering::Relaxed);
}

pub(crate) fn selected_item() -> Option<String> {
    if !is_visible() {
        return None;
    }
    let list = atom_hwnd(&LIST_HWND);
    let index = unsafe { SendMessageW(list, LB_GETCURSEL, 0, 0) } as i32;
    if index < 0 {
        return None;
    }
    ITEMS.lock().ok().and_then(|g| g.get(index as usize).cloned())
}

/// Enter in the search Edit accepts the arrow-key highlighted suggestion
/// before falling back to submitting the raw input text.
pub(crate) fn pick_selected() -> bool {
    if !is_visible() {
        return false;
    }
    let list = atom_hwnd(&LIST_HWND);
    if list.is_null() {
        return false;
    }
    let index = unsafe { SendMessageW(list, LB_GETCURSEL, 0, 0) } as i32;
    if index < 0 {
        return false;
    }
    select_index(index);
    true
}

pub(crate) fn take_picked() -> Option<String> {
    PICKED.lock().ok().and_then(|mut g| g.take())
}

fn select_index(index: i32) {
    let list = atom_hwnd(&LIST_HWND);
    if list.is_null() || index < 0 {
        return;
    }
    let item = ITEMS.lock().ok().and_then(|g| g.get(index as usize).cloned());
    if let Some(item) = item {
        if let Ok(mut slot) = PICKED.lock() {
            *slot = Some(item);
        }
        let host = HOST_HWND.load(Ordering::Relaxed) as HWND;
        if !host.is_null() {
            unsafe { PostMessageW(host, WM_APP_SUGGEST_PICK, 0, 0) };
        }
    }
}

unsafe extern "system" fn suggest_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => {
                let code = ((wparam >> 16) & 0xFFFF) as usize;
                let target = lparam as HWND;
                let list = atom_hwnd(&LIST_HWND);
                if !target.is_null() && target == list && !UPDATING.load(Ordering::Relaxed)
                    && (code == LBN_SELCHANGE || code == LBN_DBLCLK)
                {
                    // LBN_SELCHANGE fires on click; take the text directly from
                    // the listbox so keyboard moves done by the parent edit
                    // (LB_SETCURSEL) never re-enter this branch.
                    let index = SendMessageW(list, LB_GETCURSEL, 0, 0) as i32;
                    if index >= 0 {
                        select_index(index);
                    }
                    return 0;
                }
                0
            }
            WM_ERASEBKGND => 1,
            WM_CTLCOLORLISTBOX => {
                let hdc = wparam as windows_sys::Win32::Graphics::Gdi::HDC;
                SetBkColor(hdc, GetSysColor(COLOR_WINDOW));
                GetSysColorBrush(COLOR_WINDOW) as LRESULT
            }
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                // Subtle 1px divider; list child covers the interior.
                let brush = CreateSolidBrush(0x00DDDDDD);
                FillRect(hdc, &rc, brush);
                DeleteObject(brush as HGDIOBJ);
                EndPaint(hwnd, &ps);
                0
            }
            WM_MEASUREITEM => {
                let mis = &mut *(lparam as *mut MEASUREITEMSTRUCT);
                if mis.CtlType == ODT_LISTBOX {
                    let h = ROW_H.load(Ordering::Relaxed);
                    mis.itemHeight = if h > 0 { h as u32 } else { 24 };
                }
                1
            }
            WM_DRAWITEM => {
                let dis = &*(lparam as *const DRAWITEMSTRUCT);
                if dis.CtlType == ODT_LISTBOX && dis.itemID != u32::MAX {
                    if let Some(item) = ITEMS.lock().ok().and_then(|g| g.get(dis.itemID as usize).map(|s: &String| s.to_string())) {
                        let selected = (dis.itemState & ODS_SELECTED) != 0;
                        let bg = GetSysColorBrush(if selected { COLOR_HIGHLIGHT } else { COLOR_WINDOW } as i32);
                        FillRect(dis.hDC, &dis.rcItem, bg);
                        SetBkMode(dis.hDC, TRANSPARENT as i32);
                        SetTextColor(dis.hDC, GetSysColor(if selected { COLOR_HIGHLIGHTTEXT } else { COLOR_WINDOWTEXT } as i32));
                        let mut text = wide(&item);
                        let mut rc = dis.rcItem;
                        let mut pad = TEXT_PAD.load(Ordering::Relaxed);
                        if pad <= 0 {
                            pad = crate::dpi::scale_size((920, 10), DPI.load(Ordering::Relaxed)).1;
                        }
                        // The visible input Edit sits on the popup's outer edge; the list child
// is already inset by the popup's 1 px border. Add only the Edit's own
// left margin so suggestion text starts on the same x as typed text.
                        rc.left += pad;
                        rc.right -= pad;
                        DrawTextW(dis.hDC, text.as_ptr(), -1, &mut rc,
                            DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_END_ELLIPSIS | DT_NOPREFIX);
                        text.clear();
                    }
                }
                1
            }
            WM_KEYDOWN if wparam == VK_ESCAPE => {
                hide();
                0
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

impl Drop for SuggestWindow {
    fn drop(&mut self) {}
}

/// Kept for API compatibility: the old struct wrapper is no longer used, all
/// handles are stored in module statics so `app` can push items from the UI
/// thread without holding `Shell`.
#[allow(dead_code)]
pub(crate) struct SuggestWindow;

impl SuggestWindow {
    #[allow(dead_code)]
    pub(crate) fn new(owner: HWND) -> Result<Self> {
        init(owner, owner);
        ensure_window();
        if atom_hwnd(&SUGGEST_HWND).is_null() {
            return Err(Error::Win32("CreateWindowExW(suggest) failed"));
        }
        Ok(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_items_never_show() {
        hide();
        assert!(!is_visible());
        assert!(selected_item().is_none());
    }
}
