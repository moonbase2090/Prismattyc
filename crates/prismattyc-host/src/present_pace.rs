//! When to commit a frame on a compositor that paces redraws with a callback.
//!
//! Wayland delivers `RedrawRequested` on the next `wl_surface` frame
//! callback. Waiting for that callback when none is outstanding costs a full
//! refresh period even though the commit itself is cheap. The first input or
//! output event after an idle commit therefore renders immediately. Further
//! damage while that callback is outstanding is coalesced onto it.

/// What to do with damage that arrived outside a frame callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pace {
    /// No frame callback is outstanding. Render and commit now.
    Immediate,
    /// A callback is already in flight. Hold the damage for it.
    Coalesce,
}

/// Outstanding frame-callback state for one window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct FramePace {
    pending: bool,
}

impl FramePace {
    /// Record damage. The first event arms a callback; later events share it.
    pub(crate) fn on_damage(self) -> (Self, Pace) {
        if self.pending {
            (self, Pace::Coalesce)
        } else {
            (Self { pending: true }, Pace::Immediate)
        }
    }

    /// The callback fired. Keep the callback armed when more damage remains.
    pub(crate) fn on_callback(self, still_dirty: bool) -> Self {
        Self {
            pending: still_dirty,
        }
    }

    pub(crate) fn pending(self) -> bool {
        self.pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_damage_commits_immediately_and_a_burst_coalesces() {
        let pace = FramePace::default();
        assert!(!pace.pending());
        let (pace, first) = pace.on_damage();
        assert_eq!(first, Pace::Immediate);
        assert!(pace.pending());
        let (pace, second) = pace.on_damage();
        assert_eq!(second, Pace::Coalesce);
        assert!(pace.pending());
        let settled = pace.on_callback(false);
        assert!(!settled.pending());
        let (again, plan) = settled.on_damage();
        assert_eq!(plan, Pace::Immediate);
        let held = again.on_callback(true);
        assert!(held.pending());
    }
}
