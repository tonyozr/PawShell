//! Tells a shake from ordinary moves.
//!
//! A shake is strokes there and back: each quick, long enough, and turning
//! back on the one before. Nobody goes to a target that way, so the first
//! turn counts already; the more of them in a row, the surer it is.
//! Circles count too: half of one is a stroke.

use std::time::{Duration, Instant};

/// A stroke is at least this long (logical px)...
const SHORTEST: f32 = 70.;
/// ...and this share of the one before: after a long way to a target, a
/// small correction back is no shake.
const SHARE: f32 = 0.25;
/// ...and this fast on average (logical px a second)...
const SLOWEST: f32 = 450.;
/// ...and takes no longer than this.
const LONGEST: Duration = Duration::from_millis(400);
/// Standing still for longer ends the shake. At the edge of the screen the
/// pointer stands while the hand goes on.
const PAUSE: Duration = Duration::from_millis(150);
/// This far back (logical px) is a turn, less may be the hand's trembling.
const TURN: f32 = 8.;

type Point = (f32, f32);

fn minus(a: Point, b: Point) -> Point {
    (a.0 - b.0, a.1 - b.1)
}

fn length(a: Point) -> f32 {
    a.0.hypot(a.1)
}

struct Stroke {
    from: Point,
    since: Instant,
    /// The point furthest from the start: where it turns, if it does.
    far: Point,
    reached: Instant,
    /// The length of the stroke before, when this one turned back on it.
    before: Option<f32>,
    counted: bool,
}

impl Stroke {
    fn new(from: Point, since: Instant) -> Self {
        Self {
            from,
            since,
            far: from,
            reached: since,
            before: None,
            counted: false,
        }
    }

    /// Its length, if it is one of a shake.
    fn good(&self, unit: f32) -> Option<f32> {
        let long = length(minus(self.far, self.from));
        let took = self.reached - self.since;
        let quick = took <= LONGEST && long >= SLOWEST * unit * took.as_secs_f32();
        (quick && long >= SHORTEST * unit).then_some(long)
    }
}

#[derive(Default)]
pub struct Shake {
    stroke: Option<Stroke>,
    last: Option<(Point, Instant)>,
    turns: u32,
}

impl Shake {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// The pointer is at `at`. Returns the number of turns in a row when
    /// there is one more: the stroke back is long enough to be sure of it.
    pub fn moved(&mut self, now: Instant, at: (i32, i32), unit: f32) -> Option<u32> {
        let at = (at.0 as f32, at.1 as f32);
        match self.last {
            Some((last, since)) if last == at => {
                if now - since > PAUSE {
                    self.stroke = None;
                    self.turns = 0;
                }
                return None;
            }
            _ => self.last = Some((at, now)),
        }
        let stroke = self.stroke.get_or_insert_with(|| Stroke::new(at, now));
        let along = minus(stroke.far, stroke.from);
        if length(minus(at, stroke.from)) >= length(along) {
            stroke.far = at;
            stroke.reached = now;
        }
        let back = minus(at, stroke.far);
        if back.0 * along.0 + back.1 * along.1 < 0. && length(back) >= TURN * unit {
            let before = stroke.good(unit);
            if before.is_none() {
                self.turns = 0;
            }
            *stroke = Stroke {
                far: at,
                reached: now,
                before,
                ..Stroke::new(stroke.far, stroke.reached)
            };
        }
        if now - stroke.since > LONGEST {
            // On the way somewhere. It may still turn into a shake.
            *stroke = Stroke::new(at, now);
            self.turns = 0;
            return None;
        }
        let before = stroke.before?;
        let long = stroke.good(unit)?;
        if stroke.counted || long < before * SHARE {
            return None;
        }
        stroke.counted = true;
        self.turns += 1;
        Some(self.turns)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The most turns in a row on a way, a point every 8 ms.
    fn turns(way: impl IntoIterator<Item = (f32, f32)>) -> u32 {
        let (mut shake, start) = (Shake::default(), Instant::now());
        let steps = way.into_iter().enumerate();
        let turns = steps.filter_map(|(i, (x, y))| {
            let now = start + Duration::from_millis(8 * i as u64);
            shake.moved(now, (x as i32, y as i32), 1.)
        });
        turns.max().unwrap_or(0)
    }

    /// Straight from point to point, each in so many ms.
    fn lines(points: &[(f32, f32, u32)]) -> Vec<(f32, f32)> {
        let mut way = Vec::new();
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let steps = (b.2 / 8).max(1);
            way.extend((0..steps).map(|i| {
                let t = i as f32 / steps as f32;
                (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
            }));
        }
        way
    }

    #[test]
    fn there_and_back_is_one() {
        let way = [(0., 0., 0), (300., 20., 150), (0., 0., 150)];
        assert_eq!(turns(lines(&way)), 1);
        let more = [&way[..], &way[1..], &way[1..]].concat();
        assert_eq!(turns(lines(&more)), 5);
    }

    #[test]
    fn any_direction_and_circles() {
        let down = [
            (0., 0., 0),
            (30., 200., 120),
            (0., 0., 120),
            (40., 210., 120),
        ];
        assert_eq!(turns(lines(&down)), 2);
        let circle = (0..100).map(|i| {
            let angle = i as f32 * 0.008 * 3. * std::f32::consts::TAU;
            (angle.cos() * 120., angle.sin() * 120.)
        });
        assert!(turns(circle) >= 2);
    }

    #[test]
    fn against_the_edge() {
        let clamped = |(x, y): (f32, f32)| (x.max(0.), y);
        let way = [
            (250., 0., 0),
            (-250., 0., 130),
            (250., 0., 130),
            (-250., 0., 130),
        ];
        assert_eq!(turns(lines(&way).into_iter().map(clamped)), 2);
    }

    #[test]
    fn ordinary_moves_are_none() {
        // To a target, a little too far, back.
        let target = [
            (0., 0., 0),
            (900., 100., 300),
            (860., 95., 120),
            (866., 95., 80),
        ];
        assert_eq!(turns(lines(&target)), 0);
        // There, a stop, and back.
        let stop = [(0., 0., 0), (400., 0., 200), (400., 0., 300), (0., 0., 200)];
        assert_eq!(turns(lines(&stop)), 0);
        // Following a text, slowly.
        let slow = [
            (0., 0., 0),
            (150., 0., 390),
            (0., 5., 390),
            (150., 10., 390),
        ];
        assert_eq!(turns(lines(&slow)), 0);
        // Round a corner.
        let corner = [(0., 0., 0), (300., 0., 150), (300., 300., 150)];
        assert_eq!(turns(lines(&corner)), 0);
        // Trembling.
        assert_eq!(turns((0..200).map(|i| ((i % 6) as f32 * 4., 0.))), 0);
    }
}
