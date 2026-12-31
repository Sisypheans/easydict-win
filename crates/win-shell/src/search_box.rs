//! Custom single-line search input, modelled after iced's `TextInput`.
//!
//! iced does not use a native edit control: it owns the text buffer, caret,
//! selection and drag state (`core/src/text/editor.rs`), requests a redraw
//! after each change (`shell.request_redraw()`), and draws text, selection
//! rectangles and the caret into the same composited frame
//! (`renderer.fill_editor`, `renderer.fill_quad`). This control adopts the
//! same structure in Win32/GDI: text/selection state lives in Rust, mouse drag
//! only updates state and invalidates, and `WM_PAINT` renders the complete
//! control into one cached off-screen bitmap that is presented by a single
//! `BitBlt`. There is no native EDIT child to flicker during selection drag.

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use unicode_segmentation::UnicodeSegmentation;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, BeginPaint, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, FillRect, GetDC, GetStockObject, GetSysColor, GetTextColor,
    GetTextExtentPoint32W, GetTextMetricsW, InvalidateRect, ReleaseDC, SelectObject, SetBkMode,
    SetTextColor, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_WINDOW, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, HBRUSH, HDC, HGDIOBJ, HFONT, PAINTSTRUCT, SRCCOPY, TEXTMETRICW, TRANSPARENT,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::UI::Input::Ime::{
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow,
    COMPOSITIONFORM, CFS_POINT, GCS_COMPSTR, GCS_RESULTSTR,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::window::wide;
use crate::window_role::WindowRole;

const DEFAULT_GUI_FONT_U32: i32 = 17;

pub(crate) const WM_APP_SEARCH_SUBMIT: u32 = 0x8000 + 8;
pub(crate) const ID_SEARCH_EDIT: i32 = 1001;

const EDIT_CLASS: &str = "EasyDictWinSearchEdit";
const GWLP_USERDATA: i32 = -21;
const WM_SETFONT: u32 = 0x0030;
const WM_GETFONT: u32 = 0x0031;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_CHAR: u32 = 0x0102;
const WM_TIMER: u32 = 0x0113;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_CAPTURECHANGED: u32 = 0x0215;
const WM_IME_STARTCOMPOSITION: u32 = 0x010D;
const WM_IME_ENDCOMPOSITION: u32 = 0x010E;
const WM_IME_COMPOSITION: u32 = 0x010F;
const WM_IME_CHAR: u32 = 0x0286;
const WM_IME_SETCONTEXT: u32 = 0x0281;
const EM_GETSEL: u32 = 0x00B0;
const EM_SETSEL: u32 = 0x00B1;
const EM_SETMARGINS: u32 = 0x00D3;
const EM_GETMARGINS: u32 = 0x00D4;
const EM_SETCUEBANNER: u32 = 0x1501;
const EC_LEFTMARGIN: usize = 0x0001;
const EC_RIGHTMARGIN: usize = 0x0002;
const WM_CTLCOLOREDIT: u32 = 0x0133;
const VK_RETURN: usize = 0x0D;
const VK_ESCAPE: usize = 0x1B;
const VK_BACK: usize = 0x08;
const VK_DELETE: usize = 0x2E;
const VK_LEFT: usize = 0x25;
const VK_RIGHT: usize = 0x27;
const VK_UP: usize = 0x26;
const VK_DOWN: usize = 0x28;
const VK_HOME: usize = 0x24;
const VK_END: usize = 0x23;
const VK_SHIFT: usize = 0x10;
const CF_UNICODETEXT_RAW: u32 = 13;

static EDIT_HWND: AtomicUsize = AtomicUsize::new(0);
static HOST_HWND: AtomicUsize = AtomicUsize::new(0);
static EDIT_FOCUSED: AtomicBool = AtomicBool::new(false);
static PROGRAMMATIC: AtomicBool = AtomicBool::new(false);
static SUBMITTED: Mutex<Option<String>> = Mutex::new(None);
static EDIT_FONT: AtomicUsize = AtomicUsize::new(0);
static EDIT_FONT_KEY: AtomicUsize = AtomicUsize::new(0);
/// Whether the search box currently lives in the main window (sidebar) or the
/// quick popup; used by the suggestion panel to choose its anchor width.
static MAIN_MODE: AtomicBool = AtomicBool::new(false);
/// Logical pixel size of the current search input font (16 quick / 18 main).
/// The suggestion popup derives its font as `font_px() - 2`.
static EDIT_FONT_PX: AtomicU32 = AtomicU32::new(16);

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum SelectMode {
    #[default]
    Char,
    Word,
    Line,
}

#[derive(Clone, Copy)]
struct ClickInfo {
    kind: u8, // 1 = single, 2 = double, 3 = triple (iced mouse::click::Kind)
    x: i32,
    y: i32,
    at: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MutationKind {
    Typing,
    Backspace,
    Delete,
}

#[derive(Clone)]
struct UndoSnapshot {
    chars: Vec<char>,
    caret: usize,
    anchor: Option<usize>,
}

#[derive(Default)]
struct EditState {
    chars: Vec<char>,
    caret: usize,
    /// Selection anchor (iced's `Cursor.selection`); `None` means no selection.
    anchor: Option<usize>,
    mode: SelectMode,
    drag_origin: Option<usize>,
    drag_x: Option<i32>,
    last_click: Option<ClickInfo>,
    dragging: bool,
    focused: bool,
    blink_visible: bool,
    scroll: i32,
    margin_left: i32,
    margin_right: i32,
    font: usize,
    dpi: u32,
    hint: String,
    preedit: String,
    composing: bool,
    role: WindowRole,
    undo_stack: Vec<UndoSnapshot>,
    redo_stack: Vec<UndoSnapshot>,
    last_coalesce: Option<(MutationKind, Instant)>,
}

impl EditState {
    fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        let (a, b) = if anchor <= self.caret { (anchor, self.caret) } else { (self.caret, anchor) };
        let (a, b) = (a.min(self.chars.len()), b.min(self.chars.len()));
        match self.mode {
            SelectMode::Char => (a != b).then_some((a, b)),
            // Mirrors cosmic-text `Selection::Word`: expand the two cursor
            // positions to surrounding Unicode word boundaries.
            SelectMode::Word => {
                let text: String = self.chars.iter().collect();
                let words: Vec<(usize, usize)> = text
                    .unicode_word_indices()
                    .map(|(byte, word)| {
                        let start = text[..byte].chars().count();
                        let end = start + word.chars().count();
                        (start, end)
                    })
                    .collect();
                let start = words
                    .iter()
                    .rev()
                    .map(|(start, _)| *start)
                    .find(|&start| start < a)
                    .unwrap_or(0);
                let end = words
                    .iter()
                    .map(|(_, end)| *end)
                    .find(|&end| end > b)
                    .unwrap_or(self.chars.len());
                (start < end).then_some((start, end))
            }
            // Single-line input: cosmic-text `Selection::Line` selects the
            // whole line, which here is the whole text.
            SelectMode::Line => (!self.chars.is_empty()).then_some((0, self.chars.len())),
        }
    }

    /// Grapheme-cluster boundaries expressed as `chars: Vec<char>` indices,
    /// derived from UAX #29 segmentation of the UTF-8 text. Editing and caret
    /// movement step between these boundaries instead of single code points,
    /// matching iced/cosmic-text's user-perceived character behavior.
    fn grapheme_boundaries(&self) -> Vec<usize> {
        let text: String = self.chars.iter().collect();
        let mut out = Vec::with_capacity(self.chars.len() + 1);
        out.push(0);
        let mut chars = 0usize;
        for (_, g) in text.grapheme_indices(true) {
            chars += g.chars().count();
            out.push(chars);
        }
        out
    }

    fn prev_boundary(&self, idx: usize) -> usize {
        if idx == 0 { return 0; }
        self.grapheme_boundaries()
            .into_iter()
            .rev()
            .find(|&b| b < idx)
            .unwrap_or(0)
    }

    fn next_boundary(&self, idx: usize) -> usize {
        let len = self.chars.len();
        if idx >= len { return len; }
        self.grapheme_boundaries()
            .into_iter()
            .find(|&b| b > idx)
            .unwrap_or(len)
    }

    fn snap_boundary(&self, idx: usize) -> usize {
        let idx = idx.min(self.chars.len());
        let boundaries = self.grapheme_boundaries();
        if boundaries.contains(&idx) { return idx; }
        let mut best = boundaries[0];
        let mut best_dist = idx.abs_diff(best);
        for b in boundaries.into_iter().skip(1) {
            let d = idx.abs_diff(b);
            if d < best_dist {
                best = b;
                best_dist = d;
            }
        }
        best
    }

    fn snapshot(&self) -> UndoSnapshot {
        UndoSnapshot {
            chars: self.chars.clone(),
            caret: self.caret,
            anchor: self.anchor,
        }
    }

    fn restore(&mut self, snap: UndoSnapshot) {
        self.chars = snap.chars;
        self.caret = snap.caret.min(self.chars.len());
        self.anchor = snap.anchor.map(|a| a.min(self.chars.len()));
        self.mode = SelectMode::Char;
        self.dragging = false;
        self.drag_x = None;
    }

    fn record_undo(&mut self, kind: Option<MutationKind>) {
        let now = Instant::now();
        let coalesce = match (kind, self.last_coalesce) {
            (Some(k), Some((prev, at))) =>
                k == prev && now.saturating_duration_since(at) <= Duration::from_millis(1000),
            _ => false,
        };
        if !coalesce {
            self.undo_stack.push(self.snapshot());
            if self.undo_stack.len() > 200 {
                self.undo_stack.remove(0);
            }
        }
        self.redo_stack.clear();
        self.last_coalesce = kind.map(|k| (k, now));
    }

    fn break_coalesce(&mut self) {
        self.last_coalesce = None;
    }

    fn undo(&mut self) -> bool {
        let Some(snap) = self.undo_stack.pop() else { return false; };
        let current = self.snapshot();
        self.redo_stack.push(current);
        self.restore(snap);
        self.break_coalesce();
        true
    }

    fn redo(&mut self) -> bool {
        let Some(snap) = self.redo_stack.pop() else { return false; };
        let current = self.snapshot();
        self.undo_stack.push(current);
        self.restore(snap);
        self.break_coalesce();
        true
    }

    fn clamp_caret(&mut self) {
        self.caret = self.caret.min(self.chars.len());
        if let Some(a) = self.anchor.as_mut() {
            *a = (*a).min(self.chars.len());
        }
    }

    fn replace_selection(&mut self, replacement: &[char]) -> bool {
        let (start, end) = self.selection().unwrap_or((self.caret, self.caret));
        self.chars.splice(start..end, replacement.iter().copied());
        self.caret = start + replacement.len();
        self.anchor = None;
        self.mode = SelectMode::Char;
        true
    }

    fn insert(&mut self, ch: char) -> bool {
        if ch.is_control() { return false; }
        self.record_undo(Some(MutationKind::Typing));
        self.replace_selection(&[ch])
    }

    fn insert_str(&mut self, s: &str) -> bool {
        let chars: Vec<char> = s.chars().filter(|c| !c.is_control()).collect();
        if chars.is_empty() { return false; }
        self.record_undo(None);
        self.replace_selection(&chars)
    }

    fn backspace(&mut self) -> bool {
        if let Some((start, end)) = self.selection() {
            self.record_undo(None);
            self.chars.drain(start..end);
            self.caret = start;
            self.anchor = None;
            self.mode = SelectMode::Char;
            return true;
        }
        if self.caret == 0 { return false; }
        let target = self.prev_boundary(self.caret.min(self.chars.len()));
        if target >= self.caret { return false; }
        self.record_undo(Some(MutationKind::Backspace));
        self.chars.drain(target..self.caret);
        self.caret = target;
        true
    }

    fn delete_forward(&mut self) -> bool {
        if let Some((start, end)) = self.selection() {
            self.record_undo(None);
            self.chars.drain(start..end);
            self.caret = start;
            self.anchor = None;
            self.mode = SelectMode::Char;
            return true;
        }
        if self.caret >= self.chars.len() { return false; }
        let target = self.next_boundary(self.caret);
        if target <= self.caret { return false; }
        self.record_undo(Some(MutationKind::Delete));
        self.chars.drain(self.caret..target);
        true
    }

    fn cut_selection(&mut self) -> bool {
        if self.selection().is_none() { return false; }
        self.record_undo(None);
        self.replace_selection(&[])
    }

    fn selected_text(&self) -> Option<String> {
        let (start, end) = self.selection()?;
        Some(self.chars[start..end].iter().collect())
    }

    /// Display characters while IME preedit is active: preedit is inserted at
    /// the caret without mutating the committed text.
    fn display_chars(&self) -> Vec<char> {
        if self.preedit.is_empty() {
            return self.chars.clone();
        }
        let mut out = Vec::with_capacity(self.chars.len() + self.preedit.chars().count());
        out.extend_from_slice(&self.chars[..self.caret.min(self.chars.len())]);
        out.extend(self.preedit.chars());
        out.extend_from_slice(&self.chars[self.caret.min(self.chars.len())..]);
        out
    }

    fn display_caret(&self) -> usize {
        self.caret.min(self.chars.len()) + self.preedit.chars().count()
    }
}

fn state() -> &'static Mutex<EditState> {
    static STATE: OnceLock<Mutex<EditState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(EditState { dpi: 96, blink_visible: true, ..Default::default() }))
}

fn lock_state() -> std::sync::MutexGuard<'static, EditState> {
    state().lock().unwrap_or_else(|e| e.into_inner())
}

fn hwnd() -> HWND {
    EDIT_HWND.load(Ordering::Relaxed) as HWND
}

pub(crate) fn edit_hwnd() -> HWND { hwnd() }

pub(crate) fn is_main_mode() -> bool {
    MAIN_MODE.load(Ordering::Relaxed)
}

pub(crate) fn is_edit(window: HWND) -> bool {
    let current = EDIT_HWND.load(Ordering::Relaxed);
    current != 0 && current == window as usize
}

pub(crate) fn is_programmatic() -> bool { PROGRAMMATIC.load(Ordering::Relaxed) }

pub(crate) fn text() -> String {
    lock_state().chars.iter().collect()
}

/// Screen-space bounding rect `(left, top, right, bottom)` of the search box.
pub(crate) fn screen_rect() -> Option<(i32, i32, i32, i32)> {
    let edit = hwnd();
    if edit.is_null() { return None; }
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetWindowRect(edit, &mut rect) } == 0 { return None; }
    Some((rect.left, rect.top, rect.right, rect.bottom))
}

pub(crate) fn create(popup: HWND, host: HWND, width: i32, dpi: u32) {
    if EDIT_HWND.load(Ordering::Relaxed) != 0 { return; }
    HOST_HWND.store(host as usize, Ordering::Relaxed);
    lock_state().dpi = dpi.max(48);
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    let class_name = wide(EDIT_CLASS);
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(edit_wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: ptr::null_mut(),
        hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_IBEAM) },
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: ptr::null_mut(),
    };
    if unsafe { RegisterClassExW(&class) } == 0 {
        let err = unsafe { GetLastError() };
        if err != 1410 {
            tracing::warn!(err, "RegisterClassExW(search edit) failed");
            return;
        }
    }
    let (left, top, right, bottom) = crate::topbar::search_box_rect(width, dpi);
    let edit = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | WS_TABSTOP,
            left + 2, top + 2,
            (right - left - 4).max(40), (bottom - top - 4).max(20),
            popup,
            ID_SEARCH_EDIT as isize as *mut c_void,
            instance,
            ptr::null(),
        )
    };
    if edit.is_null() {
        tracing::warn!("create custom search edit failed");
        return;
    }
    EDIT_HWND.store(edit as usize, Ordering::Relaxed);
    crate::suggest::init(popup, host);
    crate::suggest::set_dpi(dpi);
    unsafe { apply_edit_font(edit, dpi, WindowRole::Quick) };
    let margin = crate::dpi::scale_size((920, 8), dpi).1;
    unsafe {
        SendMessageW(edit, EM_SETMARGINS, EC_LEFTMARGIN | EC_RIGHTMARGIN,
            ((margin & 0xFFFF) | ((margin & 0xFFFF) << 16)) as isize);
        let cue = wide(crate::strings().topbar_search_hint);
        SendMessageW(edit, EM_SETCUEBANNER, 1, cue.as_ptr() as isize);
    }
}

pub(crate) fn layout(width: i32, dpi: u32, role: WindowRole, sidebar_dip: u32) {
    crate::suggest::set_dpi(dpi);
    let main = role.is_main();
    MAIN_MODE.store(main, Ordering::Relaxed);
    let edit = hwnd();
    if edit.is_null() { return; }
    let (left, top, right, bottom) = if main {
        crate::window::main_search_rect(sidebar_dip, dpi)
    } else {
        crate::topbar::search_box_rect(width, dpi)
    };
    {
        let mut st = lock_state();
        st.dpi = dpi.max(48);
        st.role = role;
    }
    unsafe {
        apply_edit_font(edit, dpi, role);
        // Design C: the Edit sits between the parent-drawn magnifier and the
        // "/" shortcut badge, with a white background blending into the strip.
        let (edit_left, edit_top, edit_w, edit_h) = if main {
            let inset_l = crate::dpi::scale_size((45, 45), dpi).0;
            let inset_r = crate::dpi::scale_size((48, 48), dpi).0;
            let inset_y = crate::dpi::scale_size((2, 2), dpi).1;
            let l = left + inset_l;
            let t = top + inset_y;
            (l, t, (right - l - inset_r).max(40), (bottom - top - inset_y * 2).max(20))
        } else {
            (left + 1, top + 1, (right - left - 2).max(40), (bottom - top - 2).max(20))
        };
        SetWindowPos(
            edit, ptr::null_mut(),
            edit_left, edit_top, edit_w, edit_h,
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
        let margin = crate::dpi::scale_size((920, 8), dpi).1;
        let left_margin = if main { crate::dpi::scale_size((6, 6), dpi).0 } else { margin };
        SendMessageW(edit, EM_SETMARGINS, EC_LEFTMARGIN | EC_RIGHTMARGIN,
            (((left_margin as u32) & 0xFFFF) | (((margin as u32) & 0xFFFF) << 16)) as isize);
    }
    crate::suggest::reposition();
}

unsafe fn apply_edit_font(edit: HWND, dpi: u32, role: WindowRole) {
    let main = role.is_main();
    let px = if main { 14 } else { 16 };
    EDIT_FONT_PX.store(px as u32, Ordering::Relaxed);
    let key = ((dpi as usize) << 8) | (main as usize);
    if EDIT_FONT_KEY.load(Ordering::Relaxed) == key && EDIT_FONT.load(Ordering::Relaxed) != 0 {
        return;
    }
    let font = crate::ui_font::segoe_ui(ptr::null_mut(), dpi, px, false);
    if font.is_null() { return; }
    unsafe { SendMessageW(edit, WM_SETFONT, font as usize, 1) };
    let old = EDIT_FONT.swap(font as usize, Ordering::Relaxed);
    if old != 0 {
        unsafe { DeleteObject(old as HGDIOBJ) };
    }
    EDIT_FONT_KEY.store(key, Ordering::Relaxed);
}

/// Logical pixel size currently used by the search input.
pub(crate) fn font_px() -> u32 {
    EDIT_FONT_PX.load(Ordering::Relaxed).max(1)
}

/// Sync the box with the current query word without clobbering active typing.
pub fn set_search_text(text: &str) {
    let edit = hwnd();
    if edit.is_null() || EDIT_FOCUSED.load(Ordering::Relaxed) { return; }
    write_text(edit, text);
}

/// Replace the search box text even while the edit is focused (used after
/// picking a suggestion so the box shows the chosen headword).
pub fn set_search_text_force(text: &str) {
    let edit = hwnd();
    if edit.is_null() { return; }
    write_text(edit, text);
}

fn write_text(edit: HWND, text: &str) {
    PROGRAMMATIC.store(true, Ordering::Relaxed);
    unsafe {
        let value = wide(text);
        SetWindowTextW(edit, value.as_ptr());
    }
    PROGRAMMATIC.store(false, Ordering::Relaxed);
}

pub(crate) fn reset_focus() { EDIT_FOCUSED.store(false, Ordering::Relaxed); }

pub(crate) fn focus() {
    let edit = hwnd();
    if edit.is_null() { return; }
    unsafe { SetFocus(edit); }
}

pub(crate) fn take_submitted() -> String {
    SUBMITTED.lock().ok().and_then(|mut g| g.take()).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Text measurement / scroll / painting
// ---------------------------------------------------------------------------

fn font_of(st: &EditState) -> HFONT {
    if st.font != 0 {
        st.font as HFONT
    } else {
        unsafe { GetStockObject(DEFAULT_GUI_FONT_U32) as HFONT }
    }
}

fn measure_chars_hdc(hdc: HDC, chars: &[char]) -> i32 {
    if chars.is_empty() { return 0; }
    let s: String = chars.iter().collect();
    let w = wide(&s);
    let mut size = SIZE { cx: 0, cy: 0 };
    unsafe {
        GetTextExtentPoint32W(hdc, w.as_ptr(), w.len() as i32 - 1, &mut size);
    }
    size.cx.max(0)
}

fn measure_prefix(hwnd: HWND, font: HFONT, chars: &[char], count: usize) -> i32 {
    let hdc = unsafe { GetDC(hwnd) };
    if hdc.is_null() { return 0; }
    let old = unsafe { SelectObject(hdc, font) };
    let width = measure_chars_hdc(hdc, &chars[..count.min(chars.len())]);
    if !old.is_null() { unsafe { SelectObject(hdc, old) }; }
    unsafe { ReleaseDC(hwnd, hdc) };
    width
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rc: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(hwnd, &mut rc) };
    (rc.right - rc.left, rc.bottom - rc.top)
}

/// Keep the caret inside the visible text area by shifting horizontal scroll,
/// mirroring iced's text-input clipped editor viewport.
fn update_scroll(st: &mut EditState, hwnd: HWND) {
    let (cw, _) = client_size(hwnd);
    let avail = (cw - st.margin_left - st.margin_right).max(8);
    let display = st.display_chars();
    let hfont = font_of(st);
    let total = measure_prefix(hwnd, hfont, &display, display.len());
    let ci = st.display_caret().min(display.len());
    let caret_px = measure_prefix(hwnd, hfont, &display, ci);
    if caret_px - st.scroll > avail {
        st.scroll = caret_px - avail + 1;
    }
    if caret_px - st.scroll < 0 {
        st.scroll = caret_px;
    }
    let max_scroll = (total - avail).max(0);
    st.scroll = st.scroll.clamp(0, max_scroll);
}

fn hit_test(hwnd: HWND, st: &EditState, x_in_text: i32) -> usize {
    let display = st.display_chars();
    if st.preedit.is_empty() {
        // ignore clicks while composing
    } else {
        return st.caret.min(st.chars.len());
    }
    let hdc = unsafe { GetDC(hwnd) };
    if hdc.is_null() { return st.caret; }
    let hfont = font_of(st);
    let old = unsafe { SelectObject(hdc, hfont) };
    let mut prev_w = 0;
    let mut best = 0usize;
    let mut best_dist = i32::MAX;
    for i in 0..=display.len() {
        let w = measure_chars_hdc(hdc, &display[..i]);
        let d = (x_in_text - w).abs();
        if d < best_dist {
            best_dist = d;
            best = i;
        }
        if i > 0 && x_in_text >= prev_w && x_in_text < w {
            let mid = prev_w + (w - prev_w) / 2;
            best = if x_in_text < mid { i - 1 } else { i };
            break;
        }
        prev_w = w;
    }
    if !old.is_null() { unsafe { SelectObject(hdc, old) }; }
    unsafe { ReleaseDC(hwnd, hdc) };
    let best = best.min(display.len());
    if st.preedit.is_empty() { st.snap_boundary(best) } else { best }
}

/// iced `mouse::Click::new`: consecutive clicks within 300 ms and 6 DIP
/// advance Single -> Double -> Triple -> Double.
fn classify_click(st: &mut EditState, x: i32, y: i32) -> u8 {
    let now = Instant::now();
    let radius = (6.0 * st.dpi as f32 / 96.0).max(6.0);
    let consecutive = st.last_click.is_some_and(|last| {
        let dx = (x - last.x) as f32;
        let dy = (y - last.y) as f32;
        dx * dx + dy * dy < radius * radius
            && now.saturating_duration_since(last.at) <= Duration::from_millis(300)
    });
    let kind = if consecutive {
        match st.last_click.map(|c| c.kind).unwrap_or(1) {
            1 => 2,
            2 => 3,
            3 => 2,
            _ => 1,
        }
    } else {
        1
    };
    st.last_click = Some(ClickInfo { kind, x, y, at: now });
    kind
}

/// Handle a drag pointer position, including positions outside the control.
/// iced forwards the raw pointer position to `cosmic-text`, which lets the
/// cursor leave the widget while `shape_until_cursor` scrolls horizontally;
/// this is the same behavior implemented with GDI scroll offsets plus a
/// repeat timer while the pointer stays outside.
fn drag_scroll_and_hit(hwnd: HWND, st: &mut EditState, x: i32) {
    let (cw, _) = client_size(hwnd);
    let left = st.margin_left;
    let right = (cw - st.margin_right).max(left + 1);
    let dir = if x < left {
        -1
    } else if x > right {
        1
    } else {
        0
    };
    if dir != 0 {
        let excess = if dir < 0 { left - x } else { x - right };
        let scale = (st.dpi as f32 / 96.0).max(1.0);
        let step = ((excess as f32 * 0.35) as i32)
            .max((6.0 * scale) as i32)
            .min((48.0 * scale) as i32);
        let display = st.display_chars();
        let total = measure_prefix(hwnd, font_of(st), &display, display.len());
        let avail = (cw - st.margin_left - st.margin_right).max(8);
        let max_scroll = (total - avail).max(0);
        st.scroll = (st.scroll + dir * step).clamp(0, max_scroll);
        unsafe { SetTimer(hwnd, 2, 30, None) };
    } else {
        unsafe { KillTimer(hwnd, 2) };
    }

    // iced's Action::Drag keeps an existing Word/Line selection mode and only
    // starts a Normal (character) selection when none existed.
    if st.mode == SelectMode::Char && st.anchor.is_none() {
        st.anchor = st.drag_origin;
    }
    let content_x = x + st.scroll - st.margin_left;
    let idx = hit_test(hwnd, st, content_x);
    st.caret = idx;
    st.break_coalesce();
    if st.mode == SelectMode::Char && st.anchor == Some(st.caret) {
        st.anchor = None;
    }
    update_scroll(st, hwnd);
}

struct EditBackBuffer {
    dc: usize,
    bmp: usize,
    old: usize,
    w: i32,
    h: i32,
}
static BACKBUFFER: OnceLock<Mutex<Option<EditBackBuffer>>> = OnceLock::new();

fn backbuffer(w: i32, h: i32, hdc: HDC) -> Option<HDC> {
    let slot = BACKBUFFER.get_or_init(|| Mutex::new(None));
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
        let dc = CreateCompatibleDC(hdc);
        if dc.is_null() { return None; }
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        if bmp.is_null() { DeleteDC(dc); return None; }
        let old = SelectObject(dc, bmp);
        *guard = Some(EditBackBuffer {
            dc: dc as usize,
            bmp: bmp as usize,
            old: old as usize,
            w, h,
        });
        Some(dc)
    }
}

struct PaintSnapshot {
    chars: Vec<char>,
    caret: usize,
    selection: Option<(usize, usize)>,
    scroll: i32,
    margin_left: i32,
    margin_right: i32,
    focused: bool,
    blink_visible: bool,
    font: usize,
    dpi: u32,
    hint: String,
    preedit: String,
    display: Vec<char>,
    display_caret: usize,
    role: WindowRole,
}

fn snapshot() -> PaintSnapshot {
    let st = lock_state();
    PaintSnapshot {
        chars: st.chars.clone(),
        caret: st.caret,
        selection: st.selection(),
        scroll: st.scroll,
        margin_left: st.margin_left,
        margin_right: st.margin_right,
        focused: st.focused,
        blink_visible: st.blink_visible,
        font: st.font,
        dpi: st.dpi.max(48),
        hint: st.hint.clone(),
        preedit: st.preedit.clone(),
        display: st.display_chars(),
        display_caret: st.display_caret(),
        role: st.role,
    }
}

unsafe fn paint_edit(hwnd: HWND, hdc: HDC) {
    let s = snapshot();
    let (w, h) = client_size(hwnd);
    if w <= 0 || h <= 0 { return; }
    let mem = backbuffer(w, h, hdc).unwrap_or(hdc);
    let use_mem = mem != hdc;

    let font = if s.font != 0 {
        s.font as HFONT
    } else {
        GetStockObject(DEFAULT_GUI_FONT_U32) as HFONT
    };
    let old_font = SelectObject(mem, font);

    // Same background/text contract as the native EDIT used: ask the parent
    // WM_CTLCOLOREDIT for the themed brush and colors.
    let parent = GetParent(hwnd);
    let brush = if parent.is_null() {
        0
    } else {
        SendMessageW(parent, WM_CTLCOLOREDIT, mem as usize, hwnd as isize)
    };
    let full = RECT { left: 0, top: 0, right: w, bottom: h };
    if brush != 0 {
        FillRect(mem, &full, brush as HBRUSH);
    } else {
        let b = CreateSolidBrush(GetSysColor(COLOR_WINDOW));
        if !b.is_null() { FillRect(mem, &full, b); DeleteObject(b); }
    }
    SetBkMode(mem, TRANSPARENT as i32);

    let mut tm: TEXTMETRICW = std::mem::zeroed();
    GetTextMetricsW(mem, &mut tm);
    let line_h = tm.tmHeight.max(1);
    let text_top = (h - line_h) / 2;
    let text_color = windows_sys::Win32::Graphics::Gdi::GetTextColor(mem);
    let left = s.margin_left - s.scroll;

    // Selection quad behind the text, exactly like iced's
    // renderer.fill_quad(..., style.selection) before fill_editor text.
    if s.preedit.is_empty() {
        if let Some((start, end)) = s.selection {
            let x1 = left + measure_chars_hdc(mem, &s.chars[..start.min(s.chars.len())]);
            let x2 = left + measure_chars_hdc(mem, &s.chars[..end.min(s.chars.len())]);
            let sel = RECT {
                left: x1.max(0),
                right: x2.min(w),
                top: text_top,
                bottom: (text_top + line_h).min(h),
            };
            if sel.right > sel.left && sel.bottom > sel.top {
                let sb = CreateSolidBrush(GetSysColor(COLOR_HIGHLIGHT));
                if !sb.is_null() {
                    FillRect(mem, &sel, sb);
                    DeleteObject(sb);
                }
            }
        }
    }

    if s.display.is_empty() {
        if !s.hint.is_empty() {
            let hint_color = if s.role.is_main() {
                // Design C palette: muted mist-blue placeholder #93A2B4.
                0x00B4_A293
            } else {
                GetSysColor(COLOR_GRAYTEXT)
            };
            SetTextColor(mem, hint_color);
            let hint_w = wide(&s.hint);
            let mut rc = RECT { left: s.margin_left, top: 0, right: w, bottom: h };
            DrawTextW(mem, hint_w.as_ptr(), hint_w.len() as i32 - 1, &mut rc,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            SetTextColor(mem, text_color);
        }
    } else {
        SetTextColor(mem, text_color);
        let display_str: String = s.display.iter().collect();
        let tw = measure_chars_hdc(mem, &s.display);
        let mut rc = RECT { left, top: 0, right: left + tw + 2, bottom: h };
        let dw = wide(&display_str);
        DrawTextW(mem, dw.as_ptr(), dw.len() as i32 - 1, &mut rc,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
    }

    // IME preedit underline (preedit glyphs are already in display).
    if !s.preedit.is_empty() {
        let preedit_len = s.preedit.chars().count();
        let x1 = left + measure_chars_hdc(mem, &s.display[..s.display_caret.saturating_sub(preedit_len).min(s.display.len())]);
        let x2 = left + measure_chars_hdc(mem, &s.display[..s.display_caret.min(s.display.len())]);
        let uy = (text_top + line_h).min(h) - 1;
        let ur = RECT { left: x1.max(0), right: x2.min(w), top: uy, bottom: uy + 1 };
        if ur.right > ur.left {
            let b = CreateSolidBrush(text_color);
            if !b.is_null() { FillRect(mem, &ur, b); DeleteObject(b); }
        }
    }

    // Caret: iced draws Selection::Caret only when no range is selected and
    // the blink phase is visible; selection drag therefore never exposes a
    // half-painted control.
    if s.focused && s.blink_visible && s.selection.is_none() {
        let x = left + measure_chars_hdc(mem, &s.display[..s.display_caret.min(s.display.len())]);
        if x >= 0 && x < w {
            let cw = ((s.dpi as f32 / 96.0).floor() as i32).max(1);
            let cr = RECT { left: x, right: (x + cw).min(w), top: text_top + 1, bottom: (text_top + line_h - 1).max(text_top + 2) };
            let b = CreateSolidBrush(text_color);
            if !b.is_null() { FillRect(mem, &cr, b); DeleteObject(b); }
        }
    }

    if !old_font.is_null() { SelectObject(mem, old_font); }
    if use_mem {
        BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
    }
}

// ---------------------------------------------------------------------------
// Editing / notifications / clipboard / IME
// ---------------------------------------------------------------------------

fn invalidate(hwnd: HWND) {
    unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
}

fn reset_blink(hwnd: HWND) {
    {
        let mut st = lock_state();
        st.blink_visible = true;
    }
    if unsafe { GetFocus() } == hwnd {
        unsafe { SetTimer(hwnd, 1, 500, None) };
    }
    invalidate(hwnd);
}

fn notify_change(hwnd: HWND) {
    if is_programmatic() { return; }
    let parent = unsafe { GetParent(hwnd) };
    if parent.is_null() { return; }
    let wparam = ((0x0300u32 as usize) << 16) | ID_SEARCH_EDIT as usize; // EN_CHANGE
    unsafe { SendMessageW(parent, WM_COMMAND, wparam, hwnd as isize) };
}

fn after_mutation(hwnd: HWND, notify: bool) {
    {
        let mut st = lock_state();
        st.clamp_caret();
        update_scroll(&mut st, hwnd);
    }
    invalidate(hwnd);
    reset_blink(hwnd);
    if notify {
        // A real edit starts a new suggestion session even if the list was
        // dismissed earlier by clicking away or pressing Escape.
        crate::suggest::allow();
        notify_change(hwnd);
    }
}

unsafe fn clipboard_read(hwnd: HWND) -> Option<String> {
    if OpenClipboard(hwnd) == 0 { return None; }
    let handle = GetClipboardData(CF_UNICODETEXT_RAW);
    let mut out = None;
    if !handle.is_null() {
        let p = GlobalLock(handle as _);
        if !p.is_null() {
            let mut units = Vec::new();
            let mut p16 = p as *const u16;
            loop {
                let u = *p16;
                if u == 0 { break; }
                units.push(u);
                p16 = p16.add(1);
                if units.len() > 1_000_000 { break; }
            }
            GlobalUnlock(handle as _);
            out = Some(String::from_utf16_lossy(&units));
        }
    }
    CloseClipboard();
    out
}

unsafe fn clipboard_write(hwnd: HWND, text: &str) {
    if OpenClipboard(hwnd) == 0 { return; }
    EmptyClipboard();
    let w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = w.len() * 2;
    let h = GlobalAlloc(GMEM_MOVEABLE, bytes);
    if !h.is_null() {
        let p = GlobalLock(h);
        if !p.is_null() {
            ptr::copy_nonoverlapping(w.as_ptr() as *const u8, p as *mut u8, bytes);
            GlobalUnlock(h);
            SetClipboardData(CF_UNICODETEXT_RAW, h);
        }
    }
    CloseClipboard();
}

unsafe fn ime_composition_string(hwnd: HWND, index: u32) -> String {
    let himc = ImmGetContext(hwnd);
    if himc.is_null() { return String::new(); }
    let len = ImmGetCompositionStringW(himc, index, ptr::null_mut(), 0);
    if len <= 0 {
        ImmReleaseContext(hwnd, himc);
        return String::new();
    }
    let mut buf = vec![0u8; len as usize + 2];
    let copied = ImmGetCompositionStringW(himc, index, buf.as_mut_ptr() as *mut c_void, len as u32);
    ImmReleaseContext(hwnd, himc);
    if copied <= 0 { return String::new(); }
    let units = copied as usize / 2;
    let ptr16 = buf.as_ptr() as *const u16;
    let slice = std::slice::from_raw_parts(ptr16, units);
    String::from_utf16_lossy(slice)
}

unsafe fn position_ime_window(hwnd: HWND) {
    let himc = ImmGetContext(hwnd);
    if himc.is_null() { return; }
    let (x, y) = {
        let st = lock_state();
        let display = st.display_chars();
        let hfont = font_of(&st);
        let px = measure_prefix(hwnd, hfont, &display, st.display_caret().min(display.len()));
        let (_, ch) = client_size(hwnd);
        let hdc = GetDC(hwnd);
        let mut line_h = 20;
        if !hdc.is_null() {
            let old = SelectObject(hdc, hfont);
            let mut tm: TEXTMETRICW = std::mem::zeroed();
            if GetTextMetricsW(hdc, &mut tm) != 0 { line_h = tm.tmHeight; }
            if !old.is_null() { SelectObject(hdc, old); }
            ReleaseDC(hwnd, hdc);
        }
        (st.margin_left - st.scroll + px, (ch - line_h) / 2 + line_h + 2)
    };
    let mut cf: COMPOSITIONFORM = std::mem::zeroed();
    cf.dwStyle = CFS_POINT;
    cf.ptCurrentPos = POINT { x, y };
    ImmSetCompositionWindow(himc, &cf);
    ImmReleaseContext(hwnd, himc);
}

fn key_ctrl_down() -> bool {
    (unsafe { GetKeyState(VK_CONTROL as i32) } as u16 & 0x8000) != 0
}
fn key_shift_down() -> bool {
    (unsafe { GetKeyState(VK_SHIFT as i32) } as u16 & 0x8000) != 0
}

fn submit_if_needed() {
    // Enter submits the typed word, matching the previous edit subclass; a
    // highlighted suggestion is only applied via click / the suggest command.
    let text = {
        let st = lock_state();
        st.chars.iter().collect::<String>().trim().to_string()
    };
    crate::suggest::hide();
    if !text.is_empty() {
        if let Ok(mut slot) = SUBMITTED.lock() { *slot = Some(text); }
        let host = HOST_HWND.load(Ordering::Relaxed) as HWND;
        if !host.is_null() {
            unsafe { PostMessageW(host, WM_APP_SEARCH_SUBMIT, 0, 0) };
        }
    }
}

fn perform_context_command(hwnd: HWND, cmd: u32) {
    match cmd {
        1 => {
            let changed = lock_state().undo();
            if changed { after_mutation(hwnd, true); }
        }
        2 => {
            let changed = lock_state().redo();
            if changed { after_mutation(hwnd, true); }
        }
        3 => {
            let sel = lock_state().selected_text();
            if let Some(sel) = sel {
                unsafe { clipboard_write(hwnd, &sel); }
                let changed = lock_state().cut_selection();
                after_mutation(hwnd, changed);
            }
        }
        4 => {
            if let Some(sel) = lock_state().selected_text() {
                unsafe { clipboard_write(hwnd, &sel); }
            }
        }
        5 => {
            if let Some(paste) = unsafe { clipboard_read(hwnd) } {
                let changed = lock_state().insert_str(&paste);
                after_mutation(hwnd, changed);
            }
        }
        6 => {
            let mut st = lock_state();
            st.anchor = Some(0);
            st.mode = SelectMode::Char;
            st.caret = st.chars.len();
            st.break_coalesce();
            update_scroll(&mut st, hwnd);
            drop(st);
            reset_blink(hwnd);
        }
        _ => {}
    }
}

unsafe fn show_context_menu(hwnd: HWND, x: i32, y: i32) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() { return; }
        let (has_sel, can_undo, can_redo) = {
            let st = lock_state();
            (st.selection().is_some(), !st.undo_stack.is_empty(), !st.redo_stack.is_empty())
        };
        let can_paste = IsClipboardFormatAvailable(CF_UNICODETEXT_RAW) != 0;
        let s = crate::strings();
        let flag = |enabled: bool| if enabled { MF_ENABLED } else { MF_GRAYED };
        let mut add = |flags: u32, id: usize, text: &str| {
            let w = wide(text);
            AppendMenuW(menu, flags, id, w.as_ptr());
        };
        add(flag(can_undo), 1, s.menu_undo);
        add(flag(can_redo), 2, s.menu_redo);
        add(MF_SEPARATOR, 0, "");
        add(flag(has_sel), 3, s.menu_cut);
        add(flag(has_sel), 4, s.menu_copy);
        add(flag(can_paste), 5, s.menu_paste);
        add(MF_SEPARATOR, 0, "");
        add(flag(true), 6, s.menu_select_all);
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenuEx(
            menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, hwnd, ptr::null(),
        ) as u32;
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);
        if cmd != 0 {
            perform_context_command(hwnd, cmd);
        }
    }
}

unsafe extern "system" fn edit_wndproc(
    hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCDESTROY => {
                KillTimer(hwnd, 1);
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !hdc.is_null() {
                    paint_edit(hwnd, hdc);
                    EndPaint(hwnd, &ps);
                }
                return 0;
            }
            WM_SIZE => {
                {
                    let mut st = lock_state();
                    update_scroll(&mut st, hwnd);
                }
                invalidate(hwnd);
                return 0;
            }
            WM_SETFOCUS => {
                {
                    let mut st = lock_state();
                    st.focused = true;
                    st.blink_visible = true;
                    st.dragging = false;
                }
                EDIT_FOCUSED.store(true, Ordering::Relaxed);
                crate::suggest::allow();
                SetTimer(hwnd, 1, 500, None);
                invalidate(hwnd);
                return 0;
            }
            WM_KILLFOCUS => {
                {
                    let mut st = lock_state();
                    st.focused = false;
                    st.dragging = false;
                    st.drag_x = None;
                    st.preedit.clear();
                    st.composing = false;
                }
                EDIT_FOCUSED.store(false, Ordering::Relaxed);
                // Suggestions belong to the search input. Hide them when focus
                // moves anywhere else; keep them if focus is transferred to the
                // non-activating suggestion list itself.
                let next = lparam as HWND;
                if !crate::suggest::owns_window(next) {
                    crate::suggest::hide();
                }
                KillTimer(hwnd, 1);
                KillTimer(hwnd, 2);
                invalidate(hwnd);
                return 0;
            }
            WM_TIMER if wparam == 1 => {
                let mut should_paint = true;
                {
                    let mut st = lock_state();
                    if !st.focused { should_paint = false; }
                    if st.selection().is_some() {
                        st.blink_visible = true;
                        should_paint = false;
                    } else {
                        st.blink_visible = !st.blink_visible;
                    }
                }
                if should_paint { invalidate(hwnd); }
                return 0;
            }
            WM_TIMER if wparam == 2 => {
                let drag_x = lock_state().drag_x;
                if let Some(x) = drag_x {
                    let mut st = lock_state();
                    if st.dragging && st.drag_x.is_some() {
                        st.blink_visible = true;
                        drag_scroll_and_hit(hwnd, &mut st, x);
                        drop(st);
                        invalidate(hwnd);
                    } else {
                        KillTimer(hwnd, 2);
                    }
                } else {
                    KillTimer(hwnd, 2);
                }
                return 0;
            }
            WM_SETFONT => {
                {
                    let mut st = lock_state();
                    if wparam != 0 { st.font = wparam; }
                    update_scroll(&mut st, hwnd);
                }
                if lparam != 0 { invalidate(hwnd); }
                return 0;
            }
            WM_GETFONT => return lock_state().font as LRESULT,
            WM_SETTEXT => {
                let text = if lparam == 0 {
                    String::new()
                } else {
                    let p = lparam as *const u16;
                    let mut len = 0usize;
                    while *p.add(len) != 0 && len < 1_000_000 { len += 1; }
                    String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
                };
                {
                    let mut st = lock_state();
                    st.chars = text.chars().collect();
                    st.caret = st.chars.len();
                    st.anchor = None;
                    st.mode = SelectMode::Char;
                    st.drag_origin = None;
                    st.drag_x = None;
                    st.scroll = 0;
                    st.preedit.clear();
                    st.composing = false;
                    st.undo_stack.clear();
                    st.redo_stack.clear();
                    st.last_coalesce = None;
                    update_scroll(&mut st, hwnd);
                }
                invalidate(hwnd);
                return 1;
            }
            WM_GETTEXT => {
                let st = lock_state();
                let dest = lparam as *mut u16;
                let cap = wparam;
                if dest.is_null() || cap == 0 { return 0; }
                let w: Vec<u16> = st.chars.iter().collect::<String>().encode_utf16().collect();
                let n = w.len().min(cap.saturating_sub(1));
                ptr::copy_nonoverlapping(w.as_ptr(), dest, n);
                *dest.add(n) = 0;
                return n as LRESULT;
            }
            WM_GETTEXTLENGTH => {
                let st = lock_state();
                let n: usize = st.chars.iter().map(|c| c.len_utf16()).sum();
                return n as LRESULT;
            }
            EM_SETSEL => {
                let mut st = lock_state();
                let len = st.chars.len() as i32;
                let mut start = wparam as i32;
                let mut end = lparam as i32;
                if start < 0 { start = 0; }
                if start > len { start = len; }
                if end < 0 || end > len { end = len; }
                let (a, b) = if start <= end { (start as usize, end as usize) } else { (end as usize, start as usize) };
                let a = st.snap_boundary(a);
                let b = st.snap_boundary(b);
                st.anchor = if a != b { Some(a) } else { None };
                st.mode = SelectMode::Char;
                st.caret = b;
                st.break_coalesce();
                update_scroll(&mut st, hwnd);
                drop(st);
                reset_blink(hwnd);
                return 0;
            }
            EM_GETSEL => {
                let st = lock_state();
                let (a, b) = st.selection().unwrap_or((st.caret, st.caret));
                if wparam != 0 { *(wparam as *mut u32) = a as u32; }
                if lparam != 0 { *(lparam as *mut u32) = b as u32; }
                return ((b as usize) << 16 | (a as usize)) as LRESULT;
            }
            EM_SETMARGINS => {
                let mut st = lock_state();
                if wparam & EC_LEFTMARGIN != 0 { st.margin_left = (wparam & 0xFFFF) as i32; }
                if wparam & EC_RIGHTMARGIN != 0 { st.margin_right = ((wparam >> 16) & 0xFFFF) as i32; }
                update_scroll(&mut st, hwnd);
                drop(st);
                invalidate(hwnd);
                return 0;
            }
            EM_GETMARGINS => {
                let st = lock_state();
                let l = (st.margin_left.max(0) as usize) & 0xFFFF;
                let r = (st.margin_right.max(0) as usize) & 0xFFFF;
                return (l | (r << 16)) as LRESULT;
            }
            EM_SETCUEBANNER => {
                let hint = if lparam == 0 {
                    String::new()
                } else {
                    let p = lparam as *const u16;
                    let mut len = 0usize;
                    while *p.add(len) != 0 && len < 4096 { len += 1; }
                    String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
                };
                lock_state().hint = hint;
                invalidate(hwnd);
                return 1;
            }
            WM_LBUTTONDOWN => {
                let x = (lparam & 0xFFFF) as i16 as i32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                SetFocus(hwnd);
                SetCapture(hwnd);
                let mut st = lock_state();
                st.focused = true;
                st.blink_visible = true;
                st.dragging = true;
                st.drag_x = Some(x);
                let idx = hit_test(hwnd, &st, x + st.scroll - st.margin_left);
                let kind = classify_click(&mut st, x, y);
                st.drag_origin = Some(idx);
                st.caret = idx;
                st.break_coalesce();
                match kind {
                    1 => {
                        st.mode = SelectMode::Char;
                        st.anchor = None;
                    }
                    2 => {
                        st.mode = SelectMode::Word;
                        st.anchor = Some(idx);
                    }
                    _ => {
                        st.mode = SelectMode::Line;
                        st.anchor = Some(idx);
                    }
                }
                update_scroll(&mut st, hwnd);
                drop(st);
                KillTimer(hwnd, 2);
                SetTimer(hwnd, 1, 500, None);
                invalidate(hwnd);
                return 0;
            }
            WM_MOUSEMOVE => {
                let dragging = lock_state().dragging;
                if dragging {
                    let x = (lparam & 0xFFFF) as i16 as i32;
                    let mut st = lock_state();
                    st.drag_x = Some(x);
                    st.blink_visible = true;
                    drag_scroll_and_hit(hwnd, &mut st, x);
                    drop(st);
                    invalidate(hwnd);
                }
                return 0;
            }
            WM_LBUTTONUP => {
                ReleaseCapture();
                {
                    let mut st = lock_state();
                    st.dragging = false;
                    st.drag_x = None;
                    if st.mode == SelectMode::Char && st.anchor == Some(st.caret) {
                        st.anchor = None;
                    }
                    update_scroll(&mut st, hwnd);
                }
                KillTimer(hwnd, 2);
                invalidate(hwnd);
                return 0;
            }
            WM_CAPTURECHANGED => {
                {
                    let mut st = lock_state();
                    st.dragging = false;
                    st.drag_x = None;
                }
                KillTimer(hwnd, 2);
                return 0;
            }
            WM_KEYDOWN => {
                if lock_state().composing {
                    // Let the IME process navigation/commit keys during preedit.
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
                let shift = key_shift_down();
                let ctrl = key_ctrl_down();
                match wparam as usize {
                    VK_RETURN if (lparam & (1 << 24)) == 0 => {
                        if crate::suggest::pick_selected() {
                            return 0;
                        }
                        submit_if_needed();
                        return 0;
                    }
                    VK_ESCAPE if crate::suggest::is_visible() => {
                        crate::suggest::hide();
                        return 0;
                    }
                    VK_DOWN if crate::suggest::is_visible() => {
                        crate::suggest::move_selection(1);
                        return 0;
                    }
                    VK_UP if crate::suggest::is_visible() => {
                        crate::suggest::move_selection(-1);
                        return 0;
                    }
                    VK_BACK => {
                        let changed = lock_state().backspace();
                        after_mutation(hwnd, changed);
                        return 0;
                    }
                    VK_DELETE => {
                        let changed = lock_state().delete_forward();
                        after_mutation(hwnd, changed);
                        return 0;
                    }
                    VK_LEFT | VK_RIGHT | VK_HOME | VK_END => {
                        let mut st = lock_state();
                        let len = st.chars.len();
                        let old_caret = st.caret;
                        let target = match wparam as usize {
                            VK_LEFT => {
                                if !shift {
                                    if let Some((a, _)) = st.selection() { a } else { st.prev_boundary(old_caret) }
                                } else {
                                    st.prev_boundary(old_caret)
                                }
                            }
                            VK_RIGHT => {
                                if !shift {
                                    if let Some((_, b)) = st.selection() { b } else { st.next_boundary(old_caret) }
                                } else {
                                    st.next_boundary(old_caret)
                                }
                            }
                            VK_HOME => 0,
                            _ => len,
                        };
                        if shift {
                            if st.anchor.is_none() { st.anchor = Some(old_caret); }
                            st.mode = SelectMode::Char;
                            st.caret = target;
                        } else {
                            st.anchor = None;
                            st.mode = SelectMode::Char;
                            st.caret = target;
                        }
                        st.break_coalesce();
                        update_scroll(&mut st, hwnd);
                        drop(st);
                        reset_blink(hwnd);
                        return 0;
                    }
                    _ if ctrl && (wparam as u8 as char).eq_ignore_ascii_case(&'Z') => {
                        let changed = if shift {
                            lock_state().redo()
                        } else {
                            lock_state().undo()
                        };
                        if changed { after_mutation(hwnd, true); }
                        return 0;
                    }
                    _ if ctrl && (wparam as u8 as char).eq_ignore_ascii_case(&'Y') => {
                        let changed = lock_state().redo();
                        if changed { after_mutation(hwnd, true); }
                        return 0;
                    }
                    _ if ctrl && (wparam as u8 as char).eq_ignore_ascii_case(&'A') => {
                        let mut st = lock_state();
                        st.anchor = Some(0);
                        st.mode = SelectMode::Char;
                        st.caret = st.chars.len();
                        st.break_coalesce();
                        update_scroll(&mut st, hwnd);
                        drop(st);
                        reset_blink(hwnd);
                        return 0;
                    }
                    _ if ctrl && (wparam as u8 as char).eq_ignore_ascii_case(&'C') => {
                        if let Some(sel) = lock_state().selected_text() {
                            clipboard_write(hwnd, &sel);
                        }
                        return 0;
                    }
                    _ if ctrl && (wparam as u8 as char).eq_ignore_ascii_case(&'X') => {
                        let sel = lock_state().selected_text();
                        if let Some(sel) = sel {
                            clipboard_write(hwnd, &sel);
                            let changed = lock_state().cut_selection();
                            after_mutation(hwnd, changed);
                        }
                        return 0;
                    }
                    _ if ctrl && (wparam as u8 as char).eq_ignore_ascii_case(&'V') => {
                        if let Some(paste) = clipboard_read(hwnd) {
                            let changed = lock_state().insert_str(&paste);
                            after_mutation(hwnd, changed);
                        }
                        return 0;
                    }
                    _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            WM_CONTEXTMENU => {
                let (x, y) = if lparam == -1 {
                    let mut p = POINT { x: 0, y: 0 };
                    GetCursorPos(&mut p);
                    (p.x, p.y)
                } else {
                    ((lparam & 0xFFFF) as i16 as i32, ((lparam >> 16) & 0xFFFF) as i16 as i32)
                };
                show_context_menu(hwnd, x, y);
                return 0;
            }
            WM_RBUTTONDOWN => {
                SetFocus(hwnd);
                return 0;
            }
            WM_CHAR => {
                // Swallow Enter/Ctrl+A control characters so no beep is
                // generated (TranslateMessage posts these after WM_KEYDOWN).
                if wparam == '\r' as usize || wparam == 0x01 || wparam < 0x20 || wparam == 0x7f {
                    return 0;
                }
                let ch = char::from_u32(wparam as u32);
                if let Some(ch) = ch {
                    let changed = lock_state().insert(ch);
                    after_mutation(hwnd, changed);
                }
                return 0;
            }
            WM_IME_STARTCOMPOSITION => {
                let mut st = lock_state();
                st.preedit.clear();
                st.composing = true;
                update_scroll(&mut st, hwnd);
                drop(st);
                invalidate(hwnd);
                return 0;
            }
            WM_IME_COMPOSITION => {
                let mut changed = false;
                if (lparam as u32 & GCS_RESULTSTR) != 0 {
                    let result = ime_composition_string(hwnd, GCS_RESULTSTR);
                    let mut st = lock_state();
                    st.preedit.clear();
                    st.composing = false;
                    if !result.is_empty() {
                        changed = st.insert_str(&result);
                    }
                    update_scroll(&mut st, hwnd);
                } else if (lparam as u32 & GCS_COMPSTR) != 0 {
                    let comp = ime_composition_string(hwnd, GCS_COMPSTR);
                    let mut st = lock_state();
                    st.preedit = comp;
                    st.composing = !st.preedit.is_empty();
                    update_scroll(&mut st, hwnd);
                }
                position_ime_window(hwnd);
                invalidate(hwnd);
                if changed { notify_change(hwnd); }
                return 0;
            }
            WM_IME_ENDCOMPOSITION => {
                let mut st = lock_state();
                st.preedit.clear();
                st.composing = false;
                update_scroll(&mut st, hwnd);
                drop(st);
                invalidate(hwnd);
                return 0;
            }
            WM_IME_CHAR => return 0,
            WM_IME_SETCONTEXT => {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}