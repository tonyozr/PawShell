//! Screen-space path from the last point on the owning row to the submenu.
type Position = (f32, f32);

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
        let mut aim = Aim::default();
        aim.start((10., 20.));
        assert!(aim.approaches((40., 50.), (100., 0.), (260., 140.)));
        aim = Aim::default();
        assert!(!aim.approaches((95., 90.), (100., 0.), (260., 140.)));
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
