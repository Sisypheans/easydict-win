//! Window roles of the single shared native window.
//!
//! The main lookup window and the quick popup reuse one Win32 window and the
//! same self-drawn chrome components, but their behaviour is defined here as
//! two distinct roles. Call sites depend on the role's policy methods instead
//! of carrying ad-hoc `main_mode: bool` flags.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum WindowRole {
    /// Transient no-activate tool popup opened by the double-copy hotkey.
    #[default]
    Quick,
    /// Persistent main lookup window opened from the tray / main hotkey.
    Main,
}

impl WindowRole {
    pub(crate) const fn is_main(self) -> bool {
        matches!(self, Self::Main)
    }

    /// Whether leaving the window may dismiss it automatically.
    pub(crate) const fn auto_hides(self) -> bool {
        matches!(self, Self::Quick)
    }

    /// Minimum tracked width (DIP) exposed in WM_GETMINMAXINFO. The main
    /// window needs room for its title, action cluster and window controls;
    /// the quick popup only needs its search box and trailing buttons.
    pub(crate) const fn min_track_width_dip(self) -> i32 {
        match self {
            Self::Quick => 420,
            Self::Main => 560,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::WindowRole;

    #[test]
    fn roles_own_distinct_policies() {
        assert!(WindowRole::Quick.auto_hides());
        assert!(!WindowRole::Main.auto_hides());
        assert!(WindowRole::Main.is_main());
        assert!(!WindowRole::Quick.is_main());
        assert!(WindowRole::Main.min_track_width_dip() > WindowRole::Quick.min_track_width_dip());
    }
}
