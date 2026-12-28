//! How the cursor grows: from the first turn on, slowly at first, faster
//! with each turn as it gets surer that the user looks for it. A mistake
//! is hardly seen; six or seven strokes, about a second, make it huge.

use std::time::{Duration, Instant};

/// After the first turn it grows this much of the whole way a second...
const FIRST: f32 = 0.15;
/// ...and so many times faster after each next one.
const FASTER: f32 = 1.7;
const FASTEST: f32 = 6.;
/// It grows for this long after a turn: a shake has the next one by then.
const GROWS: Duration = Duration::from_millis(300);
/// Then it stays, to be looked at (not after a single turn).
const STAYS: Duration = Duration::from_millis(450);
/// And goes back.
const LEAVES: Duration = Duration::from_millis(220);
/// Faster when a button is pressed.
const LEAVES_AT_ONCE: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
enum Phase {
    Growing {
        turned: Instant,
        turns: u32,
    },
    Leaving {
        since: Instant,
        from: f32,
        takes: Duration,
    },
}

#[derive(Default)]
pub struct Growth {
    phase: Option<Phase>,
    grown: f32,
    stepped: Option<Instant>,
}

impl Growth {
    /// One more turn, `turns` in a row.
    pub fn turned(&mut self, now: Instant, turns: u32) {
        self.step(now);
        self.phase = Some(Phase::Growing { turned: now, turns });
    }

    /// Back to the cursor's own size, quickly.
    pub fn leave(&mut self, now: Instant) {
        if let Some(Phase::Growing { .. }) = self.phase {
            self.back(now, LEAVES_AT_ONCE);
        }
    }

    fn back(&mut self, since: Instant, takes: Duration) {
        self.phase = Some(Phase::Leaving {
            since,
            from: self.grown,
            takes,
        });
    }

    /// How grown it is now, 0 to 1.
    pub fn step(&mut self, now: Instant) -> f32 {
        let last = self.stepped.replace(now).unwrap_or(now);
        match self.phase {
            None => {}
            Some(Phase::Growing { turned, turns }) => {
                let until = turned + GROWS;
                let time = now.min(until).saturating_duration_since(last);
                let speed = (FIRST * FASTER.powi(turns as i32 - 1)).min(FASTEST);
                self.grown = (self.grown + speed * time.as_secs_f32()).min(1.);
                let stays = if turns > 1 { STAYS } else { Duration::ZERO };
                if now > until + stays {
                    self.back(now, LEAVES);
                }
            }
            Some(Phase::Leaving { since, from, takes }) => {
                let t = (now - since).as_secs_f32() / takes.as_secs_f32();
                if t >= 1. {
                    self.phase = None;
                    self.grown = 0.;
                } else {
                    // Slow at both ends.
                    self.grown = from * (1. - t * t * (3. - 2. * t));
                }
            }
        }
        self.grown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Turns every 140 ms; how grown it is at each and the most of all.
    fn grow(turns: u32) -> (Vec<f32>, f32, Duration) {
        let (mut growth, start) = (Growth::default(), Instant::now());
        let (mut at_turns, mut most, mut ms) = (Vec::new(), 0f32, 0);
        loop {
            let now = start + Duration::from_millis(ms);
            if ms % 140 == 0 && ms / 140 < turns.into() {
                growth.turned(now, (ms / 140) as u32 + 1);
                at_turns.push(growth.grown);
            }
            let grown = growth.step(now);
            most = most.max(grown);
            if growth.phase.is_none() {
                return (at_turns, most, now - start);
            }
            ms += 4;
        }
    }

    #[test]
    fn a_single_turn_is_hardly_seen() {
        let (_, most, took) = grow(1);
        assert!(most > 0.02 && most < 0.06, "{most}");
        assert!(took < Duration::from_millis(600));
    }

    #[test]
    fn faster_with_each_turn() {
        let (at, most, _) = grow(9);
        let steps: Vec<f32> = at.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(steps[..5].windows(2).all(|s| s[1] > s[0] * 1.4), "{at:?}");
        assert_eq!(most, 1.);
        // Already plain after four, huge within about a second.
        assert!(at[4] > 0.15 && at[7] > 0.9, "{at:?}");
    }
}
