//! Win32 screen geometry and cursor/mouse queries used by window behaviour.

use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetCursorPos, GetWindowRect,
};

use crate::Point;

/// Cursor position in screen coordinates.
pub(crate) fn cursor_point() -> Point {
    let mut p: POINT = unsafe { std::mem::zeroed() };
    unsafe { GetCursorPos(&mut p) };
    Point { x: p.x, y: p.y }
}

/// Client rect in screen coordinates: Qt's `geometry()` equivalent, so the
/// WS_THICKFRAME non-client border is not treated as part of the popup.
pub(crate) fn client_rect_on_screen(hwnd: HWND) -> Option<RECT> {
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0 { return None; }
    let mut origin = POINT { x: 0, y: 0 };
    if unsafe { ClientToScreen(hwnd, &mut origin) } == 0 { return None; }
    Some(RECT {
        left: origin.x,
        top: origin.y,
        right: origin.x + (rect.right - rect.left),
        bottom: origin.y + (rect.bottom - rect.top),
    })
}

pub(crate) fn frame_rect_on_screen(hwnd: HWND) -> Option<RECT> {
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 { return None; }
    Some(rect)
}

pub(crate) fn cursor_in_rect(p: Point, rect: &RECT) -> bool {
    p.x >= rect.left && p.x < rect.right && p.y >= rect.top && p.y < rect.bottom
}

/// `QApplication::mouseButtons() == Qt::NoButton` equivalent: a drag or
/// resize in progress must never be interrupted by the hide countdown.
pub(crate) fn mouse_button_down() -> bool {
    const VK_LBUTTON: i32 = 0x01;
    const VK_RBUTTON: i32 = 0x02;
    const VK_MBUTTON: i32 = 0x04;
    unsafe {
        [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON]
            .iter()
            .any(|&vk| (GetAsyncKeyState(vk) as u16 & 0x8000) != 0)
    }
}
