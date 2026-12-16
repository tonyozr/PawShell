//! Screen-space path from the last point on the owning row to the submenu.
type Position = (f32, f32);

/// Only one popup in a session can own the pointer. Dropping the pending
/// task cancels a deferred selection, including one in an ancestor window.
pub(super) struct Hover<T> {
    level: Option<usize>,
    pub(super) aim: Aim,
    pub(super) pending: Option<T>,
}

impl<T> Hover<T> {
    pub(super) fn new() -> Self {
        Self {
            level: None,
            aim: Aim::default(),
            pending: None,
        }
    }

    pub(super) fn enter(&mut self, level: usize) {
        if self.level != Some(level) {
            self.reset();
            self.level = Some(level);
        }
    }

    pub(super) fn leave(&mut self, level: usize) {
        // A late exit from the parent must not clear the child's state.
        if self.level == Some(level) {
            self.reset();
        }
    }

    pub(super) fn press(&mut self, level: usize) -> bool {
        let deferred = self.level == Some(level) && self.pending.is_some();
        self.reset();
        deferred
    }

    pub(super) fn reset(&mut self) {
        *self = Self::new();
    }
}

#[derive(Default)]
pub(super) struct Aim {
    origin: Option<Position>,
    last_x: f32,
}

impl Aim {
    pub(super) fn start(&mut self, at: Position) {
        self.origin = Some(at);
        self.last_x = at.0;
    }

    /// Keep a fixed triangle while crossing siblings. Rebuilding it from
    /// each sample would penalize slow or slightly uneven diagonal motion.
    pub(super) fn approaches(
        &mut self,
        (x, y): Position,
        (left, top): Position,
        (right, bottom): Position,
    ) -> bool {
        let Some((x0, y0)) = self.origin else {
            return false;
        };
        let edge = if x0 < left {
            left
        } else if x0 > right {
            right
        } else {
            return false;
        };
        let t = (x - x0) / (edge - x0);
        let progress = (x - self.last_x) * (edge - x0);
        if progress < 0. || !(0. < t && t <= 1.) {
            return false;
        }
        // Allow a little overshoot when aiming for the first or last item.
        let margin = 6.;
        if y < y0 + t * (top - margin - y0) || y > y0 + t * (bottom + margin - y0) {
            return false;
        }
        self.last_x = x;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crosses_siblings_but_reversing_exits_immediately() {
        let mut aim = Aim::default();
        aim.start((50., 30.));
        let mut moving = |p| aim.approaches(p, (150., 10.), (310., 180.));
        assert!(moving((80., 60.)));
        assert!(moving((110., 105.)));
        assert!(!moving((100., 90.)));
    }

    #[test]
    fn returning_from_the_child_requires_a_new_origin() {
        let mut hover = Hover::new();
        hover.enter(0);
        hover.aim.start((10., 20.));
        hover.pending = Some(());
        // A move over child padding can arrive without a parent exit.
        hover.enter(1);
        assert!(hover.pending.is_none());
        hover.enter(0);
        assert!(!hover.aim.approaches((95., 90.), (100., 0.), (260., 140.)));
    }

    #[test]
    fn only_the_owning_window_can_cancel_on_hover_loss() {
        let mut hover = Hover::new();
        hover.enter(1);
        hover.pending = Some(());
        hover.enter(1);
        hover.leave(0);
        assert!(hover.pending.is_some());
        hover.leave(1);
        assert!(hover.pending.is_none());
    }

    #[test]
    fn click_only_commits_a_deferred_row_in_its_own_window() {
        let mut hover = Hover::new();
        hover.enter(0);
        hover.pending = Some(());
        assert!(!hover.press(1));
        assert!(hover.pending.is_none());
        hover.enter(1);
        hover.pending = Some(());
        assert!(hover.press(1));
        assert!(!hover.press(1));
    }

    #[test]
    fn session_reset_cancels_the_task_and_forgets_the_triangle() {
        let mut hover = Hover::new();
        hover.enter(0);
        hover.aim.start((10., 20.));
        let token = std::rc::Rc::new(());
        hover.pending = Some(token.clone());
        hover.reset();
        assert_eq!(std::rc::Rc::strong_count(&token), 1);
        assert!(!hover.aim.approaches((40., 50.), (100., 0.), (260., 140.)));
    }

    #[test]
    fn left_opening_submenu_shifted_up_at_screen_edge() {
        let mut aim = Aim::default();
        aim.start((-20., 180.));
        assert!(aim.approaches((-70., 120.), (-280., 20.), (-120., 200.)));
        assert!(!aim.approaches((-75., 60.), (-280., 20.), (-120., 200.)));
    }

    #[test]
    fn no_delay_without_an_origin_or_for_vertical_or_away_motion() {
        let mut aim = Aim::default();
        let bounds = ((100., 0.), (260., 240.));
        assert!(!aim.approaches((70., 60.), bounds.0, bounds.1));
        aim.start((50., 30.));
        for p in [(50., 60.), (40., 60.), (51., 60.), (90., 0.), (110., 70.)] {
            assert!(!aim.approaches(p, bounds.0, bounds.1));
        }
    }
}
