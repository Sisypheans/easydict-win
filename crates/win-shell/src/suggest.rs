//! Independent Win32 popup for search suggestions.
//!
//! Self-drawn as one popup surface ("一体延伸面板"): no child listbox, every
//! row is painted into a double-buffered off-screen bitmap and presented with
//! one `BitBlt`. Hover is event-driven (WM_MOUSEMOVE/WM_MOUSELEAVE) and only
//! invalidates the old/new row rectangles, matching iced's state -> view ->
//! message model and avoiding full-window erase/flicker on cursor movement.
//!
//! It never activates, so the main popup keeps ownership of IME input. The
//! list is filled asynchronously by `app` (dictionary prefix + lemma
//! suggestions) and clicked/arrow-key selected through the same native window.

use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::window::wide;
use crate::{Error, Result};

const SUGGEST_CLASS: &str = "EasyDictWinSuggest";
const GWLP_USERDATA: i32 = -21;
const VK_ESCAPE: usize = 0x1B;
/// WinUser.h WM_MOUSELEAVE = 0x02A3 (not exported by windows-sys). Defining
/// it explicitly is required: without a const, `WM_MOUSELEAVE =>` becomes a
/// catch-all variable pattern that swallows every later message arm.
const WM_MOUSELEAVE: u32 = 0x02A3;

pub(crate) const WM_APP_SUGGEST_PICK: u32 = 0x8000 + 9;

/// Suggestion row role. Word / Import use the outlined open-book icon, while
/// Online uses the blue sparkle icon and accent text from design option 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuggestKind {
    Word,
    Online,
    Import,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestItem {
    pub text: String,
    pub kind: SuggestKind,
}

// ---- Design geometry (logical DIP, scaled vertically by `scale_size`) ----
const ROW_H_DIP: i32 = 38;
const PANEL_PAD_Y_DIP: i32 = 6;
const PANEL_PAD_X_DIP: i32 = 16;
const ICON_DIP: i32 = 18;
const ICON_GAP_DIP: i32 = 12;
const SEP_H_DIP: i32 = 9;
const RADIUS_DIP: i32 = 10;
const MAX_ROWS: usize = 8;
const SELECT_BAR_DIP: i32 = 3;

static SUGGEST_HWND: AtomicUsize = AtomicUsize::new(0);
static OWNER_HWND: AtomicUsize = AtomicUsize::new(0);
static HOST_HWND: AtomicUsize = AtomicUsize::new(0);
static VISIBLE: AtomicBool = AtomicBool::new(false);
static SELECTED: AtomicI32 = AtomicI32::new(-1);
static HOVER: AtomicI32 = AtomicI32::new(-1);
static SCROLL: AtomicI32 = AtomicI32::new(0);
static TRACKING: AtomicBool = AtomicBool::new(false);
static ITEMS: Mutex<Vec<SuggestItem>> = Mutex::new(Vec::new());
static PICKED: Mutex<Option<String>> = Mutex::new(None);
static DPI: AtomicU32 = AtomicU32::new(96);
static DARK: AtomicBool = AtomicBool::new(false);
/// Last client size whose rounded-region was installed; `SetWindowRgn` is
/// skipped when the size is unchanged so re-showing/updating does not flash.
static REGION_W: AtomicI32 = AtomicI32::new(0);
static REGION_H: AtomicI32 = AtomicI32::new(0);

/// Set when the user dismisses the list (Escape, click elsewhere, focus loss).
/// Blocks late asynchronous suggestion results from re-opening the popup until
/// the next real edit or focus gain (egui PopupCloseBehavior::CloseOnClickOutside).
static DISMISSED: AtomicBool = AtomicBool::new(false);

fn cr(r: u32, g: u32, b: u32) -> u32 {
    (r & 0xFF) | ((g & 0xFF) << 8) | ((b & 0xFF) << 16)
}

#[derive(Clone, Copy)]
struct SuggestPalette {
    bg: u32,
    border: u32,
    divider: u32,
    text: u32,
    icon: u32,
    hover_bg: u32,
    sel_bg: u32,
    sel_text: u32,
    accent: u32,
}

fn palette() -> SuggestPalette {
    if DARK.load(Ordering::Relaxed) {
        SuggestPalette {
            bg: cr(0x1A, 0x20, 0x2B),
            border: cr(0x3A, 0x47, 0x59),
            divider: cr(0x30, 0x3B, 0x4B),
            text: cr(0xE5, 0xEA, 0xF1),
            icon: cr(0x93, 0xA4, 0xBC),
            hover_bg: cr(0x26, 0x33, 0x45),
            sel_bg: cr(0x2C, 0x42, 0x60),
            sel_text: cr(0xFF, 0xFF, 0xFF),
            accent: cr(0x7F, 0xB0, 0xFF),
        }
    } else {
        SuggestPalette {
            bg: cr(0xFF, 0xFF, 0xFF),
            border: cr(0xC7, 0xD3, 0xE2),
            divider: cr(0xDD, 0xE6, 0xF2),
            text: cr(0x2F, 0x5F, 0xA8),
            icon: cr(0x7B, 0x8F, 0xA8),
            hover_bg: cr(0xEC, 0xF3, 0xFD),
            sel_bg: cr(0xDC, 0xE9, 0xFF),
            sel_text: cr(0x1E, 0x5B, 0xC6),
            accent: cr(0x2F, 0x6F, 0xDE),
        }
    }
}

pub(crate) fn set_dark(dark: bool) {
    if DARK.swap(dark, Ordering::Relaxed) == dark {
        return;
    }
    let popup = atom_hwnd(&SUGGEST_HWND);
    if !popup.is_null() {
        unsafe { InvalidateRect(popup, ptr::null(), 0) };
    }
}

fn atom_hwnd(addr: &AtomicUsize) -> HWND {
    addr.load(Ordering::Relaxed) as HWND
}

fn px(dpi: u32, dip: i32) -> i32 {
    crate::dpi::scale_size((920, dip), dpi).1.max(1)
}

#[derive(Clone, Copy)]
struct Metrics {
    pad_x: i32,
    pad_y: i32,
    row_h: i32,
    sep_h: i32,
    icon: i32,
    text_left: i32,
}

fn metrics(dpi: u32) -> Metrics {
    let pad_x = px(dpi, PANEL_PAD_X_DIP);
    let icon = px(dpi, ICON_DIP);
    Metrics {
        pad_x,
        pad_y: px(dpi, PANEL_PAD_Y_DIP),
        row_h: px(dpi, ROW_H_DIP),
        sep_h: px(dpi, SEP_H_DIP),
        icon,
        text_left: pad_x + icon + px(dpi, ICON_GAP_DIP),
    }
}

/// A divider is only needed when the sparkle "online translate" row follows
/// regular suggestion rows; when it is the only row it sits at the top.
fn has_online_separator(items: &[SuggestItem]) -> bool {
    items.iter().enumerate().any(|(i, it)| i > 0 && it.kind == SuggestKind::Online)
}

fn window_height(items: &[SuggestItem], dpi: u32) -> i32 {
    if items.is_empty() {
        return 0;
    }
    let m = metrics(dpi);
    let rows = items.len().min(MAX_ROWS) as i32;
    let sep = if has_online_separator(items) { m.sep_h } else { 0 };
    (m.pad_y * 2 + rows * m.row_h + sep).max(1)
}

/// Top/bottom of `index` in client coordinates for the current scroll offset.
fn row_bounds(items: &[SuggestItem], index: usize, scroll: usize, dpi: u32) -> Option<(i32, i32)> {
    if index >= items.len() {
        return None;
    }
    let m = metrics(dpi);
    let start = scroll.min(items.len());
    if index < start {
        return None;
    }
    let mut y = m.pad_y;
    for i in start..=index {
        if i > 0 && items[i].kind == SuggestKind::Online {
            y += m.sep_h;
        }
        if i == index {
            return Some((y, y + m.row_h));
        }
        y += m.row_h;
    }
    None
}

struct FontCache {
    key: usize,
    regular: usize,
    bold: usize,
}

static FONTS: Mutex<FontCache> = Mutex::new(FontCache { key: 0, regular: 0, bold: 0 });

/// Regular + semibold Segoe UI at the current input size; the semibold face is
/// used only for the selected row, mirroring the concept's bold selection.
fn fonts_for(dpi: u32) -> (HFONT, HFONT) {
    let size = (crate::search_box::font_px() as i32).max(10);
    let key = ((dpi as usize) << 16) | (size as usize & 0xFFFF);
    let mut cache = FONTS.lock().unwrap_or_else(|e| e.into_inner());
    if cache.key != key || cache.regular == 0 || cache.bold == 0 {
        let regular = crate::ui_font::segoe_ui(ptr::null_mut(), dpi, size, false);
        let bold = crate::ui_font::segoe_ui(ptr::null_mut(), dpi, size, true);
        if !regular.is_null() && !bold.is_null() {
            unsafe {
                if cache.regular != 0 {
                    DeleteObject(cache.regular as HGDIOBJ);
                }
                if cache.bold != 0 {
                    DeleteObject(cache.bold as HGDIOBJ);
                }
            }
            cache.regular = regular as usize;
            cache.bold = bold as usize;
            cache.key = key;
        } else {
            unsafe {
                if !regular.is_null() {
                    DeleteObject(regular as HGDIOBJ);
                }
                if !bold.is_null() {
                    DeleteObject(bold as HGDIOBJ);
                }
            }
        }
    }
    (cache.regular as HFONT, cache.bold as HFONT)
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
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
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
    unsafe {
        SetWindowLongPtrW(popup, GWLP_USERDATA, HOST_HWND.load(Ordering::Relaxed) as isize);
    }
    SUGGEST_HWND.store(popup as usize, Ordering::Relaxed);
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
    let converted: Vec<SuggestItem> = items
        .iter()
        .map(|text| SuggestItem { text: text.clone(), kind: SuggestKind::Word })
        .collect();
    set_items(&converted);
}

/// Tagged variant used by `app` so the "在线翻译" row gets the sparkle icon and
/// accent text while dictionary suggestions get the outlined book icon.
pub fn set_suggestions_ex(items: &[SuggestItem]) {
    set_items(items);
}

fn set_items(items: &[SuggestItem]) {
    ensure_window();
    let popup = atom_hwnd(&SUGGEST_HWND);
    if popup.is_null() {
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
    {
        let mut guard = ITEMS.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        guard.extend_from_slice(items);
    }
    // Reset all transient row state on a new suggestion batch; no stale hover
    // or selection can survive into the new list.
    SELECTED.store(-1, Ordering::Relaxed);
    HOVER.store(-1, Ordering::Relaxed);
    SCROLL.store(0, Ordering::Relaxed);
    TRACKING.store(false, Ordering::Relaxed);

    if !place_popup() {
        hide();
        return;
    }
    let was_visible = VISIBLE.load(Ordering::Relaxed);
    unsafe {
        if !was_visible {
            // Place first, then show without activation; explicit invalidation
            // below produces a single full paint instead of a blank flash.
            ShowWindow(popup, SW_SHOWNOACTIVATE);
        }
        VISIBLE.store(true, Ordering::Relaxed);
        InvalidateRect(popup, ptr::null(), 0);
    }
}

/// Outer bounds of the search box in screen coordinates. Main mode expands to
/// the full sidebar width (328 DIP) so the panel reads as an attached sheet;
/// quick mode covers the whole rounded search field, not just the Edit text.
fn anchor_rect() -> Option<(i32, i32, i32, i32)> {
    let (left, top, right, bottom) = crate::search_box::screen_rect()?;
    let dpi = DPI.load(Ordering::Relaxed);
    if crate::search_box::is_main_mode() {
        let inset_l = crate::dpi::scale_size((45, 45), dpi).0;
        let inset_r = crate::dpi::scale_size((48, 48), dpi).0;
        let inset_y = crate::dpi::scale_size((2, 2), dpi).1;
        Some((left - inset_l, top - inset_y, right + inset_r, bottom + inset_y))
    } else {
        Some((left - 1, top - 1, right + 1, bottom + 1))
    }
}

fn place_popup() -> bool {
    let popup = atom_hwnd(&SUGGEST_HWND);
    if popup.is_null() {
        return false;
    }
    let Some((left, _top, right, bottom)) = anchor_rect() else {
        return false;
    };
    let dpi = DPI.load(Ordering::Relaxed);
    let height = {
        let items = ITEMS.lock().unwrap_or_else(|e| e.into_inner());
        if items.is_empty() {
            return false;
        }
        window_height(&items, dpi)
    };
    let width = (right - left).max(1);
    unsafe {
        // Reposition/resize without letting USER paint intermediate states; the
        // caller issues exactly one full invalidation after this returns.
        SetWindowPos(
            popup,
            ptr::null_mut(),
            left,
            bottom,
            width,
            height,
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOREDRAW,
        );
        // Round only the bottom corners (top edge stays square and attached to
        // the search strip) by pushing the rounded rect's top curve above the
        // client area.
        let last_w = REGION_W.swap(width, Ordering::Relaxed);
        let last_h = REGION_H.swap(height, Ordering::Relaxed);
        if last_w != width || last_h != height {
            let radius = px(dpi, RADIUS_DIP);
            let rgn = CreateRoundRectRgn(
                0,
                -2 * radius,
                width + 1,
                height + 1,
                radius * 2,
                radius * 2,
            );
            if !rgn.is_null() {
                SetWindowRgn(popup, rgn, 1);
            }
        }
    }
    true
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
    if place_popup() {
        let popup = atom_hwnd(&SUGGEST_HWND);
        if !popup.is_null() {
            unsafe { InvalidateRect(popup, ptr::null(), 0) };
        }
    }
}

pub(crate) fn hide() {
    DISMISSED.store(true, Ordering::Relaxed);
    HOVER.store(-1, Ordering::Relaxed);
    TRACKING.store(false, Ordering::Relaxed);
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

/// True when `hwnd` belongs to the suggestion popup itself. Used to avoid
/// hiding the list while focus moves onto it during a suggestion click.
pub(crate) fn owns_window(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let popup = atom_hwnd(&SUGGEST_HWND);
    !popup.is_null() && hwnd == popup
}

pub(crate) fn is_visible() -> bool {
    VISIBLE.load(Ordering::Relaxed)
}

fn item_len() -> usize {
    ITEMS.lock().map(|g| g.len()).unwrap_or(0)
}

fn max_scroll(len: usize) -> i32 {
    len.saturating_sub(MAX_ROWS) as i32
}

fn row_at(y: i32) -> Option<usize> {
    let items = ITEMS.lock().ok()?;
    let scroll = SCROLL.load(Ordering::Relaxed).max(0) as usize;
    let dpi = DPI.load(Ordering::Relaxed);
    let start = scroll.min(items.len());
    let end = (start + MAX_ROWS).min(items.len());
    for index in start..end {
        if let Some((top, bottom)) = row_bounds(&items, index, start, dpi) {
            if y >= top && y < bottom {
                return Some(index);
            }
        }
    }
    None
}

/// Invalidate the union of one or more row rectangles (mouse hover uses this
/// so only the old and new rows repaint, never the whole popup).
fn invalidate_rows(hwnd: HWND, indices: &[i32]) {
    let Ok(items) = ITEMS.lock() else {
        return;
    };
    let scroll = SCROLL.load(Ordering::Relaxed).max(0) as usize;
    let dpi = DPI.load(Ordering::Relaxed);
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    let mut any = false;
    for &raw in indices {
        if raw < 0 {
            continue;
        }
        let index = raw as usize;
        if let Some((top, bottom)) = row_bounds(&items, index, scroll, dpi) {
            if !any {
                rect = RECT { left: 0, top, right: i32::MAX, bottom };
                any = true;
            } else {
                rect.top = rect.top.min(top);
                rect.bottom = rect.bottom.max(bottom);
            }
        }
    }
    if any {
        // USER stores window/update-region coordinates as signed 16-bit values
        // in several legacy paths, so an oversized right edge such as
        // i32::MAX makes InvalidateRect silently produce no invalidation.
        // Use the real client width instead.
        let mut client: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetClientRect(hwnd, &mut client) } != 0 && client.right > 0 {
            rect.right = client.right;
            unsafe { InvalidateRect(hwnd, &rect, 0) };
        }
    }
}

/// Move the highlight in the list. `delta` is -1 (up) or +1 (down).
pub(crate) fn move_selection(delta: i32) {
    if !is_visible() {
        return;
    }
    let count = item_len() as i32;
    if count == 0 {
        return;
    }
    let current = SELECTED.load(Ordering::Relaxed);
    let next = if current < 0 {
        if delta >= 0 { 0 } else { count - 1 }
    } else {
        (current + delta).clamp(0, count - 1)
    };
    let old = current;
    let old_scroll = SCROLL.load(Ordering::Relaxed).max(0);
    let max = max_scroll(count as usize);
    let mut scroll = old_scroll;
    let visible = (count as usize).min(MAX_ROWS) as i32;
    if next < scroll {
        scroll = next;
    } else if next >= scroll + visible {
        scroll = next - visible + 1;
    }
    scroll = scroll.clamp(0, max);
    SELECTED.store(next, Ordering::Relaxed);
    let hwnd = atom_hwnd(&SUGGEST_HWND);
    if hwnd.is_null() {
        return;
    }
    if scroll != old_scroll {
        SCROLL.store(scroll, Ordering::Relaxed);
        unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
    } else {
        invalidate_rows(hwnd, &[old, next]);
    }
}

pub(crate) fn selected_item() -> Option<String> {
    if !is_visible() {
        return None;
    }
    let index = SELECTED.load(Ordering::Relaxed);
    if index < 0 {
        return None;
    }
    ITEMS.lock().ok().and_then(|g| g.get(index as usize).map(|it| it.text.clone()))
}

/// Enter in the search Edit accepts the arrow-key highlighted suggestion
/// before falling back to submitting the raw input text.
pub(crate) fn pick_selected() -> bool {
    if !is_visible() {
        return false;
    }
    let index = SELECTED.load(Ordering::Relaxed);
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
    if index < 0 {
        return;
    }
    let item = ITEMS.lock().ok().and_then(|g| g.get(index as usize).map(|it| it.text.clone()));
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

fn lo_word(v: LPARAM) -> i32 {
    (v as i16) as i32
}

fn hi_word(v: LPARAM) -> i32 {
    ((v >> 16) as i16) as i32
}

// ---- Painting -------------------------------------------------------------

fn fill_rect_color(hdc: HDC, left: i32, top: i32, right: i32, bottom: i32, color: u32) {
    if right <= left || bottom <= top {
        return;
    }
    unsafe {
        let brush = CreateSolidBrush(color);
        if brush.is_null() {
            return;
        }
        let rect = RECT { left, top, right, bottom };
        FillRect(hdc, &rect, brush);
        DeleteObject(brush as HGDIOBJ);
    }
}

/// Render a 4x supersampled icon into a tiny compatible bitmap (background
/// baked in) and Halftone-downsample it onto `target`. This is the same
/// anti-aliasing treatment used by the top bar and settings toggles, avoiding
/// the stair-stepped GDI Polyline/Polygon edges at 1x.
fn draw_icon(
    target: HDC,
    x: i32,
    y: i32,
    size: i32,
    bg: u32,
    fg: u32,
    kind: SuggestKind,
) {
    const SS: i32 = 4;
    let size = size.max(4);
    let big = size * SS;
    unsafe {
        let mem = CreateCompatibleDC(target);
        if mem.is_null() {
            return;
        }
        let bmp = CreateCompatibleBitmap(target, big, big);
        if bmp.is_null() {
            DeleteDC(mem);
            return;
        }
        let old_bmp = SelectObject(mem, bmp);
        let bg_brush = CreateSolidBrush(bg);
        if !bg_brush.is_null() {
            let r = RECT { left: 0, top: 0, right: big, bottom: big };
            FillRect(mem, &r, bg_brush);
            DeleteObject(bg_brush as HGDIOBJ);
        }
        SetBkMode(mem, TRANSPARENT as i32);
        let k = big as f32 / 24.0;
        let pt = |gx: f32, gy: f32| POINT {
            x: (gx * k).round() as i32,
            y: (gy * k).round() as i32,
        };
        match kind {
            SuggestKind::Online => {
                // Four-point sparkle plus a small companion star.
                let star = [(12.0, 2.4), (14.3, 9.7), (21.6, 12.0), (14.3, 14.3),
                            (12.0, 21.6), (9.7, 14.3), (2.4, 12.0), (9.7, 9.7)];
                let small = [(19.3, 2.0), (20.1, 4.4), (22.5, 5.2), (20.1, 6.0),
                             (19.3, 8.4), (18.5, 6.0), (16.1, 5.2), (18.5, 4.4)];
                let pen = CreatePen(PS_SOLID, 1, fg);
                let brush = CreateSolidBrush(fg);
                if !pen.is_null() && !brush.is_null() {
                    let old_pen = SelectObject(mem, pen);
                    let old_brush = SelectObject(mem, brush);
                    for shape in [&star[..], &small[..]] {
                        let mut pts: Vec<POINT> = shape.iter().map(|&(gx, gy)| pt(gx, gy)).collect();
                        Polygon(mem, pts.as_mut_ptr(), pts.len() as i32);
                    }
                    SelectObject(mem, old_brush);
                    SelectObject(mem, old_pen);
                }
                if !pen.is_null() {
                    DeleteObject(pen as HGDIOBJ);
                }
                if !brush.is_null() {
                    DeleteObject(brush as HGDIOBJ);
                }
            }
            SuggestKind::Word | SuggestKind::Import => {
                // Outlined open book: outer silhouette + center spine.
                let outer = [(3.2, 5.4), (12.0, 7.2), (20.8, 5.4), (20.8, 17.6),
                             (12.0, 19.4), (3.2, 17.6), (3.2, 5.4)];
                let pen_w = ((1.55 * (size as f32 / 18.0) * SS as f32).round() as i32).max(1);
                let pen = CreatePen(PS_SOLID, pen_w, fg);
                if !pen.is_null() {
                    let old_pen = SelectObject(mem, pen);
                    let pts: Vec<POINT> = outer.iter().map(|&(gx, gy)| pt(gx, gy)).collect();
                    Polyline(mem, pts.as_ptr(), pts.len() as i32);
                    let spine_a = pt(12.0, 7.2);
                    let spine_b = pt(12.0, 19.4);
                    MoveToEx(mem, spine_a.x, spine_a.y, ptr::null_mut());
                    LineTo(mem, spine_b.x, spine_b.y);
                    SelectObject(mem, old_pen);
                    DeleteObject(pen as HGDIOBJ);
                }
            }
        }
        let old_mode = SetStretchBltMode(target, HALFTONE);
        SetBrushOrgEx(target, 0, 0, ptr::null_mut());
        StretchBlt(target, x, y, size, size, mem, 0, 0, big, big, SRCCOPY);
        SetStretchBltMode(target, old_mode);
        SelectObject(mem, old_bmp);
        DeleteObject(bmp as HGDIOBJ);
        DeleteDC(mem);
    }
}

fn paint_all(hdc: HDC, width: i32, height: i32, dpi: u32) {
    if width <= 0 || height <= 0 {
        return;
    }
    let pal = palette();
    let m = metrics(dpi);
    let items = ITEMS.lock().map(|g| g.clone()).unwrap_or_default();
    if items.is_empty() {
        fill_rect_color(hdc, 0, 0, width, height, pal.bg);
        return;
    }
    let selected = SELECTED.load(Ordering::Relaxed);
    let hover = HOVER.load(Ordering::Relaxed);
    let scroll = SCROLL.load(Ordering::Relaxed).max(0) as usize;
    let (font_regular, font_bold) = fonts_for(dpi);

    unsafe {
        fill_rect_color(hdc, 0, 0, width, height, pal.bg);
    }

    let start = scroll.min(items.len());
    let end = (start + MAX_ROWS).min(items.len());
    let border_w = px(dpi, 1).max(1);
    let bar_w = px(dpi, SELECT_BAR_DIP);
    for index in start..end {
        let Some((top, bottom)) = row_bounds(&items, index, scroll, dpi) else {
            continue;
        };
        let item = &items[index];
        let is_selected = selected == index as i32;
        let is_hovered = !is_selected && hover == index as i32;
        let row_bg = if is_selected {
            pal.sel_bg
        } else if is_hovered {
            pal.hover_bg
        } else {
            pal.bg
        };

        // The sparkle row is visually separated from word suggestions above.
        if index > 0 && item.kind == SuggestKind::Online {
            let sep_y = top - m.sep_h + (m.sep_h - 1) / 2;
            fill_rect_color(hdc, m.pad_x, sep_y, width - m.pad_x, sep_y + 1, pal.divider);
        }

        fill_rect_color(hdc, 0, top, width, bottom, row_bg);
        if is_selected {
            fill_rect_color(hdc, border_w, top, border_w + bar_w, bottom, pal.accent);
        }

        let icon_color = if is_selected || item.kind == SuggestKind::Online {
            pal.accent
        } else {
            pal.icon
        };
        let icon_y = top + (m.row_h - m.icon) / 2;
        draw_icon(hdc, m.pad_x, icon_y, m.icon, row_bg, icon_color, item.kind);

        let text_color = if is_selected {
            pal.sel_text
        } else if item.kind == SuggestKind::Online {
            pal.accent
        } else {
            pal.text
        };
        let font = if is_selected { font_bold } else { font_regular };
        if !font.is_null() {
            unsafe {
                let old_font = SelectObject(hdc, font);
                SetBkMode(hdc, TRANSPARENT as i32);
                SetTextColor(hdc, text_color);
                let mut rc = RECT {
                    left: m.text_left,
                    top,
                    right: width - m.pad_x,
                    bottom,
                };
                let mut text = wide(&item.text);
                DrawTextW(
                    hdc,
                    text.as_mut_ptr(),
                    text.len() as i32,
                    &mut rc,
                    DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
                SelectObject(hdc, old_font);
            }
        }
    }

    // Frame last: row fills span the full panel width, so drawing the frame
    // before them (as the first version did) erased both side borders and
    // left the panel borderless. iced's menu overlay draws its border on top
    // of the option rows for the same reason.
    fill_rect_color(hdc, 0, 0, width, border_w, pal.border);
    fill_rect_color(hdc, 0, height - border_w, width, height, pal.border);
    fill_rect_color(hdc, 0, 0, border_w, height, pal.border);
    fill_rect_color(hdc, width - border_w, 0, width, height, pal.border);
}

fn paint_buffered(hwnd: HWND, hdc: HDC, _ps: &PAINTSTRUCT) {
    let mut client: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(hwnd, &mut client) };
    let width = client.right - client.left;
    let height = client.bottom - client.top;
    if width <= 0 || height <= 0 {
        return;
    }
    let dpi = DPI.load(Ordering::Relaxed);
    unsafe {
        let mem = CreateCompatibleDC(hdc);
        if mem.is_null() {
            return;
        }
        let bmp = CreateCompatibleBitmap(hdc, width, height);
        if bmp.is_null() {
            DeleteDC(mem);
            return;
        }
        let old = SelectObject(mem, bmp);
        paint_all(mem, width, height, dpi);
        // Present the complete back buffer. iced also redraws the whole
        // surface on RedrawRequested rather than copying an arbitrary dirty
        // rectangle; this guarantees border and row highlight can never be
        // left as a partial patch when USER clips WM_PAINT to a sub-rect.
        BitBlt(hdc, 0, 0, width, height, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old);
        DeleteObject(bmp as HGDIOBJ);
        DeleteDC(mem);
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
            WM_ERASEBKGND => 1,
            // Keep the search Edit focused; the popup never activates.
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint_buffered(hwnd, hdc, &ps);
                EndPaint(hwnd, &ps);
                0
            }
            WM_MOUSEMOVE => {
                if !VISIBLE.load(Ordering::Relaxed) {
                    return 0;
                }
                if !TRACKING.swap(true, Ordering::Relaxed) {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    TrackMouseEvent(&mut tme);
                }
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let x = lo_word(lparam);
                let y = hi_word(lparam);
                let new_hover = if x >= 0 && y >= 0 && x < rc.right && y < rc.bottom {
                    row_at(y).map(|i| i as i32).unwrap_or(-1)
                } else {
                    -1
                };
                let old = HOVER.swap(new_hover, Ordering::Relaxed);
                if old != new_hover {
                    // Single dirty rectangle covering old and new rows: one
                    // repaint, no full-window erase, no hover flicker.
                    invalidate_rows(hwnd, &[old, new_hover]);
                }
                0
            }
            WM_MOUSELEAVE => {
                TRACKING.store(false, Ordering::Relaxed);
                let old = HOVER.swap(-1, Ordering::Relaxed);
                if old >= 0 {
                    invalidate_rows(hwnd, &[old]);
                }
                0
            }
            WM_LBUTTONDOWN => {
                if VISIBLE.load(Ordering::Relaxed) {
                    let y = hi_word(lparam);
                    if let Some(index) = row_at(y) {
                        select_index(index as i32);
                    }
                }
                0
            }
            WM_MOUSEWHEEL => {
                if !VISIBLE.load(Ordering::Relaxed) {
                    return 0;
                }
                let delta = ((wparam >> 16) as i16) as i32;
                let notches = if delta == 0 {
                    0
                } else if delta > 0 {
                    (delta / 120).max(1)
                } else {
                    (delta / 120).min(-1)
                };
                let len = item_len();
                let old = SCROLL.load(Ordering::Relaxed).max(0);
                let next = (old - notches).clamp(0, max_scroll(len));
                if next != old {
                    SCROLL.store(next, Ordering::Relaxed);
                    HOVER.store(-1, Ordering::Relaxed);
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
                0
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
