//! GoldenDict-ng-compatible auto-hide state machine for the quick popup.
//!
//! The policy is separated from the window procedure and message loop:
//! `AutoHideState` is a small pure state machine driven by cursor probes; the
//! window module supplies screen geometry and the shell loop only asks when
//! the next poll/deadline is due.

use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, RECT};

use crate::window_role::WindowRole;
use crate::{screen, Point};

/// GoldenDict-ng's hideTimer interval (scanpopup.cc): a one-shot 400 ms
/// countdown, cancelled whenever the pointer is back inside the popup.
pub(crate) const HIDE_GRACE: Duration = Duration::from_millis(400);
/// Before the pointer has entered once, GoldenDict-ng allows a 60 px
/// proximity band around the frame and only hides when it is farther away.
pub(crate) const HIDE_PROXIMITY: i32 = 60;

/// Conditions under which auto-hide is allowed to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AutoHideConditions {
    pub visible: bool,
    pub role: WindowRole,
    pub pinned: bool,
    pub in_size_move: bool,
}

impl AutoHideConditions {
    pub(crate) fn new(
        visible: bool,
        role: WindowRole,
        pinned: bool,
        in_size_move: bool,
    ) -> Self {
        Self { visible, role, pinned, in_size_move }
    }

    pub(crate) const fn allows_auto_hide(self) -> bool {
        self.visible && self.role.auto_hides() && !self.pinned && !self.in_size_move
    }
}

/// One snapshot of the cursor and window rectangles. Separating the probe
/// keeps the decision logic deterministic and unit-testable.
#[derive(Clone, Copy)]
pub(crate) struct AutoHideProbe {
    pub cursor: Point,
    pub client: RECT,
    pub frame: RECT,
    pub mouse_down: bool,
}

impl AutoHideProbe {
    pub(crate) fn for_window(hwnd: HWND) -> Option<Self> {
        let client = screen::client_rect_on_screen(hwnd)?;
        let frame = screen::frame_rect_on_screen(hwnd).unwrap_or(client);
        Some(Self {
            cursor: screen::cursor_point(),
            client,
            frame,
            mouse_down: screen::mouse_button_down(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutoHideDecision {
    Keep,
    Hide,
}

#[derive(Debug, Default)]
pub(crate) struct AutoHideState {
    mouse_tracking: bool,
    pointer_entered: bool,
    hide_deadline: Option<Instant>,
}

impl AutoHideState {
    /// Reset all auto-hide state for a fresh show/hide transition.
    pub(crate) fn reset(&mut self) {
        self.mouse_tracking = false;
        self.pointer_entered = false;
        self.hide_deadline = None;
    }

    pub(crate) fn cancel_countdown(&mut self) {
        self.hide_deadline = None;
    }

    /// Treat the resize as a fresh show so the 60 px proximity rule applies
    /// instead of immediately starting the 400 ms countdown.
    pub(crate) fn reset_proximity(&mut self) {
        self.pointer_entered = false;
        self.hide_deadline = None;
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.hide_deadline
    }

    pub(crate) fn mouse_tracking(&self) -> bool {
        self.mouse_tracking
    }

    pub(crate) fn set_mouse_tracking(&mut self, tracking: bool) {
        self.mouse_tracking = tracking;
    }

    pub(crate) fn mark_pointer_entered(&mut self) {
        self.pointer_entered = true;
    }

    /// Clear an expired deadline after a skipped poll so a past deadline
    /// cannot make the next message-loop wait time out at zero forever.
    pub(crate) fn clear_expired(&mut self, now: Instant) {
        if matches!(self.hide_deadline, Some(deadline) if now >= deadline) {
            self.hide_deadline = None;
        }
    }

    /// GoldenDict-ng's `leaveEvent`: start the one-shot hide timer only when
    /// unpinned, no mouse buttons are held, and the cursor really is outside.
    pub(crate) fn arm_on_leave(
        &mut self,
        now: Instant,
        conditions: AutoHideConditions,
        probe: Option<AutoHideProbe>,
    ) {
        if !conditions.allows_auto_hide() {
            return;
        }
        let Some(probe) = probe else { return; };
        if probe.mouse_down {
            self.hide_deadline = None;
            return;
        }
        // The popup uses a native WS_THICKFRAME resize border. Resting on that
        // border is still inside the visible window, so only arm the countdown
        // after the cursor leaves the whole window rect.
        if screen::cursor_in_rect(probe.cursor, &probe.frame) {
            self.hide_deadline = None;
            return;
        }
        if self.hide_deadline.is_none() {
            self.hide_deadline = Some(now + HIDE_GRACE);
        }
    }

    /// GoldenDict-ng's `mouseGrabPoll` / `reactOnMouseMove` policy: cursor
    /// coordinates are authoritative, never a leave event alone.
    pub(crate) fn check(
        &mut self,
        now: Instant,
        conditions: AutoHideConditions,
        probe: Option<AutoHideProbe>,
    ) -> AutoHideDecision {
        if !conditions.allows_auto_hide() {
            return AutoHideDecision::Keep;
        }
        let Some(probe) = probe else {
            return AutoHideDecision::Keep;
        };
        if screen::cursor_in_rect(probe.cursor, &probe.client) {
            self.hide_deadline = None;
            self.pointer_entered = true;
            return AutoHideDecision::Keep;
        }
        if probe.mouse_down {
            self.hide_deadline = None;
            return AutoHideDecision::Keep;
        }
        // The WS_THICKFRAME resize border is still part of the visible popup;
        // resting on it must neither hide the popup nor start the countdown.
        if screen::cursor_in_rect(probe.cursor, &probe.frame) {
            self.hide_deadline = None;
            return AutoHideDecision::Keep;
        }
        if !self.pointer_entered {
            let near = RECT {
                left: probe.frame.left - HIDE_PROXIMITY,
                top: probe.frame.top - HIDE_PROXIMITY,
                right: probe.frame.right + HIDE_PROXIMITY,
                bottom: probe.frame.bottom + HIDE_PROXIMITY,
            };
            if !screen::cursor_in_rect(probe.cursor, &near) {
                return AutoHideDecision::Hide;
            }
            // Within the proximity band the popup stays until the pointer has
            // entered once (upstream starts no countdown in this case).
            return AutoHideDecision::Keep;
        }
        // Upstream starts hideTimer whenever an entered pointer is outside the
        // frame; leaveEvent is not the only trigger.
        if self.hide_deadline.is_none() {
            self.hide_deadline = Some(now + HIDE_GRACE);
        }
        let expired = matches!(self.hide_deadline, Some(deadline) if now >= deadline);
        if expired {
            AutoHideDecision::Hide
        } else {
            AutoHideDecision::Keep
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    fn probe(cursor: Point, mouse_down: bool) -> AutoHideProbe {
        AutoHideProbe {
            cursor,
            client: rect(0, 0, 100, 100),
            frame: rect(0, 0, 100, 100),
            mouse_down,
        }
    }

    fn quick() -> AutoHideConditions {
        AutoHideConditions::new(true, WindowRole::Quick, false, false)
    }

    #[test]
    fn conditions_gate_auto_hide() {
        assert!(quick().allows_auto_hide());
        assert!(!AutoHideConditions::new(false, WindowRole::Quick, false, false).allows_auto_hide());
        assert!(!AutoHideConditions::new(true, WindowRole::Main, false, false).allows_auto_hide());
        assert!(!AutoHideConditions::new(true, WindowRole::Quick, true, false).allows_auto_hide());
        assert!(!AutoHideConditions::new(true, WindowRole::Quick, false, true).allows_auto_hide());
    }

    #[test]
    fn inside_marks_pointer_entered_and_cancels_countdown() {
        let now = Instant::now();
        let mut state = AutoHideState::default();
        state.hide_deadline = Some(now + HIDE_GRACE);
        let decision = state.check(now, quick(), Some(probe(Point { x: 10, y: 10 }, false)));
        assert_eq!(decision, AutoHideDecision::Keep);
        assert!(state.pointer_entered);
        assert!(state.deadline().is_none());
    }

    #[test]
    fn proximity_rule_before_first_entry() {
        let now = Instant::now();
        let mut state = AutoHideState::default();
        // 60 px proximity: cursor 50 px outside is kept.
        assert_eq!(
            state.check(now, quick(), Some(probe(Point { x: -50, y: 50 }, false))),
            AutoHideDecision::Keep,
        );
        assert!(state.deadline().is_none());
        // Farther than 60 px hides immediately.
        assert_eq!(
            state.check(now, quick(), Some(probe(Point { x: -80, y: 50 }, false))),
            AutoHideDecision::Hide,
        );
    }

    #[test]
    fn entered_pointer_starts_grace_then_hides() {
        let now = Instant::now();
        let mut state = AutoHideState::default();
        state.pointer_entered = true;
        let outside = probe(Point { x: 150, y: 50 }, false);
        assert_eq!(state.check(now, quick(), Some(outside)), AutoHideDecision::Keep);
        assert_eq!(state.deadline(), Some(now + HIDE_GRACE));
        assert_eq!(
            state.check(now + HIDE_GRACE - Duration::from_millis(1), quick(), Some(outside)),
            AutoHideDecision::Keep,
        );
        assert_eq!(state.check(now + HIDE_GRACE, quick(), Some(outside)), AutoHideDecision::Hide);
    }

    #[test]
    fn held_mouse_button_and_resize_border_suppress_hiding() {
        let now = Instant::now();
        let mut state = AutoHideState::default();
        state.pointer_entered = true;
        // Mouse held outside cancels the deadline.
        assert_eq!(
            state.check(now, quick(), Some(probe(Point { x: 150, y: 50 }, true))),
            AutoHideDecision::Keep,
        );
        assert!(state.deadline().is_none());
        // Cursor on the native frame (outside client, inside frame) also cancels.
        let mut on_frame = probe(Point { x: 102, y: 50 }, false);
        on_frame.frame = rect(0, 0, 110, 100);
        state.hide_deadline = Some(now);
        assert_eq!(state.check(now, quick(), Some(on_frame)), AutoHideDecision::Keep);
        assert!(state.deadline().is_none());
    }

    #[test]
    fn leave_arm_checks_conditions_buttons_and_frame() {
        let now = Instant::now();
        let mut state = AutoHideState::default();
        // Main window never arms.
        state.arm_on_leave(
            now,
            AutoHideConditions::new(true, WindowRole::Main, false, false),
            Some(probe(Point { x: 150, y: 50 }, false)),
        );
        assert!(state.deadline().is_none());
        // Quick popup outside frame arms a 400 ms deadline.
        state.arm_on_leave(now, quick(), Some(probe(Point { x: 150, y: 50 }, false)));
        assert_eq!(state.deadline(), Some(now + HIDE_GRACE));
        // Inside frame cancels.
        state.arm_on_leave(now, quick(), Some(probe(Point { x: 50, y: 50 }, false)));
        assert!(state.deadline().is_none());
    }
}
