//! Role and per-role client-size bookkeeping for the shared window.
//!
//! The window is created once and toggles between the quick and main roles.
//! `WindowPresentation` owns the active role and the remembered client size of
//! each role so show/hide transitions never scatter size fields or boolean
//! mode flags across `ShellState`.

use crate::window_role::WindowRole;

pub(crate) struct WindowPresentation {
    role: WindowRole,
    client_size: (i32, i32),
    quick_size: (i32, i32),
    main_size: (i32, i32),
}

impl WindowPresentation {
    pub(crate) fn new(quick_size: (i32, i32), main_size: (i32, i32)) -> Self {
        Self {
            role: WindowRole::Quick,
            client_size: quick_size,
            quick_size,
            main_size,
        }
    }

    pub(crate) fn role(&self) -> WindowRole {
        self.role
    }

    pub(crate) fn client_size(&self) -> (i32, i32) {
        self.client_size
    }

    /// Record the real client size reported by Win32. Returns true when it
    /// changed so the caller can emit a single `Resized` event.
    pub(crate) fn set_client_size(&mut self, size: (i32, i32)) -> bool {
        if self.client_size == size {
            return false;
        }
        self.client_size = size;
        true
    }

    /// Remember a persisted size for `role`. The active client size is not
    /// changed here: applying it goes through Win32 so `WM_SIZE` stays the
    /// single source of truth.
    pub(crate) fn store_role_size(&mut self, role: WindowRole, size: (i32, i32)) {
        match role {
            WindowRole::Quick => self.quick_size = size,
            WindowRole::Main => self.main_size = size,
        }
    }

    /// Switch active role, remembering the current client size for the old
    /// role and returning the size to restore for the new role.
    pub(crate) fn switch_to(&mut self, target: WindowRole) -> (i32, i32) {
        if self.role == target {
            return self.client_size;
        }
        self.store_role_size(self.role, self.client_size);
        self.role = target;
        match target {
            WindowRole::Quick => self.quick_size,
            WindowRole::Main => self.main_size,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::WindowPresentation;
    use crate::window_role::WindowRole;

    #[test]
    fn switching_roles_preserves_each_roles_size() {
        let mut p = WindowPresentation::new((920, 600), (1120, 760));
        assert_eq!(p.role(), WindowRole::Quick);
        assert_eq!(p.client_size(), (920, 600));

        // User resized the quick popup, then opens the main window.
        assert!(p.set_client_size((1000, 640)));
        assert_eq!(p.switch_to(WindowRole::Main), (1120, 760));
        assert_eq!(p.role(), WindowRole::Main);
        assert!(p.set_client_size((1120, 760)));

        // User resized the main window, then triggers quick lookup again.
        assert!(p.set_client_size((1300, 820)));
        assert_eq!(p.switch_to(WindowRole::Quick), (1000, 640));
        // Caller applies the restored size through Win32; WM_SIZE reports it.
        assert!(p.set_client_size((1000, 640)));

        // Switching to the current role is a no-op.
        assert_eq!(p.switch_to(WindowRole::Quick), (1000, 640));
        assert_eq!(p.switch_to(WindowRole::Main), (1300, 820));
    }

    #[test]
    fn storing_inactive_role_size_does_not_change_client_size() {
        let mut p = WindowPresentation::new((920, 600), (1120, 760));
        p.store_role_size(WindowRole::Main, (1200, 800));
        assert_eq!(p.client_size(), (920, 600));
        assert_eq!(p.switch_to(WindowRole::Main), (1200, 800));
    }
}
