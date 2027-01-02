//! Swipes of several fingers on a touchpad.
//!
//! Most platforms tell them ready made (libinput, an X server, a Wayland
//! compositor). Where one tells only where the fingers are, [`Recogniser`]
//! makes the same of that. Either way they go on as [`Swipe`]s, and from
//! the X server as XInput 2.4's gesture events.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// The steps of a swipe, as libinput and XInput have them.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Swipe {
    Begin {
        fingers: u32,
    },
    /// Moved by so much, in pixels of a mouse of 1000 dots an inch.
    Update {
        fingers: u32,
        dx: f64,
        dy: f64,
    },
    /// `cancelled`: it became something else, such as a swipe of more
    /// fingers.
    End {
        fingers: u32,
        cancelled: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Up,
    Right,
    Down,
}

impl Direction {
    pub const ALL: [Self; 4] = [Self::Left, Self::Up, Self::Right, Self::Down];

    pub fn name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Up => "up",
            Self::Right => "right",
            Self::Down => "down",
        }
    }
}

/// Who does what the platform's settings give a swipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doer {
    Platform,
    /// It is the business of a shell that is not there: ours to do.
    Overview,
    Desktop,
}

/// What the platform's own settings give a swipe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assigned {
    pub fingers: u32,
    pub direction: Direction,
    pub by: Doer,
    /// What the platform calls it.
    pub label: String,
}

/// A finger on the touchpad, in millimetres from its corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contact {
    pub id: u32,
    pub x: f64,
    pub y: f64,
}

/// Pixels of a 1000 dpi mouse in a millimetre.
const UNITS: f64 = 1000. / 25.4;
/// How far fingers go before that is a swipe, not a tap, in millimetres.
const START: f64 = 1.5;
const FEWEST: usize = 3;

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    /// Enough fingers, which have moved by this much so far.
    Resting(usize, f64, f64),
    Swiping(usize),
    /// A finger was lifted: nothing more until they all are.
    Over,
}

/// Makes swipes of where the fingers are, frame by frame.
#[derive(Default)]
pub struct Recogniser {
    fingers: HashMap<u32, (f64, f64)>,
    phase: Phase,
}

impl Recogniser {
    /// The fingers on the touchpad now: what that makes.
    pub fn frame(&mut self, contacts: &[Contact]) -> Vec<Swipe> {
        let now: HashMap<u32, (f64, f64)> = contacts.iter().map(|c| (c.id, (c.x, c.y))).collect();
        let before = std::mem::replace(&mut self.fingers, now);
        let count = self.fingers.len();
        let mut made = Vec::new();
        match self.phase {
            Phase::Over if count > 0 => return made,
            Phase::Swiping(n) if count != n => {
                let (fingers, cancelled) = (n as u32, count > n);
                made.push(Swipe::End { fingers, cancelled });
                self.phase = if count > n {
                    Phase::Resting(count, 0., 0.)
                } else {
                    Phase::Over
                };
            }
            // Fingers come down, and go up after a tap, one by one.
            Phase::Resting(n, ..) if count != n => self.phase = Phase::Idle,
            _ => {}
        }
        if count == 0 {
            self.phase = Phase::Idle;
        } else if count >= FEWEST && matches!(self.phase, Phase::Idle) {
            self.phase = Phase::Resting(count, 0., 0.);
        }

        // All together: fingers that part or turn move by nothing so.
        let moved = self
            .fingers
            .iter()
            .filter_map(|(id, at)| before.get(id).map(|was| (at.0 - was.0, at.1 - was.1)));
        let (sum_x, sum_y, known) =
            moved.fold((0., 0., 0), |(x, y, n), (dx, dy)| (x + dx, y + dy, n + 1));
        if known < count || count == 0 {
            return made;
        }
        let (dx, dy) = (sum_x / known as f64, sum_y / known as f64);
        let fingers = count as u32;
        let update = |dx: f64, dy: f64| Swipe::Update {
            fingers,
            dx: dx * UNITS,
            dy: dy * UNITS,
        };
        match &mut self.phase {
            Phase::Resting(_, x, y) => {
                (*x, *y) = (*x + dx, *y + dy);
                if x.hypot(*y) >= START {
                    made.extend([Swipe::Begin { fingers }, update(*x, *y)]);
                    self.phase = Phase::Swiping(count);
                }
            }
            Phase::Swiping(_) if (dx, dy) != (0., 0.) => made.push(update(dx, dy)),
            _ => {}
        }
        made
    }

    /// The touchpad is gone, or silent.
    pub fn stop(&mut self) -> Option<Swipe> {
        self.fingers.clear();
        match std::mem::take(&mut self.phase) {
            Phase::Swiping(n) => Some(Swipe::End {
                fingers: n as u32,
                cancelled: true,
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fingers side by side, moved by this much.
    fn hand(count: u32, x: f64, y: f64) -> Vec<Contact> {
        let at = |id| Contact {
            id,
            x: 20. + 15. * f64::from(id) + x,
            y: 50. + y,
        };
        (0..count).map(at).collect()
    }

    fn play(frames: &[Vec<Contact>]) -> Vec<Swipe> {
        let mut recogniser = Recogniser::default();
        frames.iter().flat_map(|f| recogniser.frame(f)).collect()
    }

    fn total(made: &[Swipe]) -> (f64, f64) {
        made.iter().fold((0., 0.), |(x, y), s| match s {
            Swipe::Update { dx, dy, .. } => (x + dx, y + dy),
            _ => (x, y),
        })
    }

    #[test]
    fn three_fingers_up() {
        // They come down and go up one by one.
        let mut frames = vec![hand(1, 0., 0.), hand(2, 0., 0.)];
        frames.extend((0..=20).map(|i| hand(3, 0., -f64::from(i))));
        frames.extend([hand(2, 0., -25.), hand(1, 0., -30.), vec![]]);
        let made = play(&frames);
        assert_eq!(made[0], Swipe::Begin { fingers: 3 });
        let end = Swipe::End {
            fingers: 3,
            cancelled: false,
        };
        assert_eq!(made.last(), Some(&end));
        let (x, y) = total(&made);
        assert!(x.abs() < 0.01 && (y + 20. * UNITS).abs() < 0.01, "{x} {y}");
        assert_eq!(made.iter().filter(|s| **s == end).count(), 1);
    }

    #[test]
    fn a_fourth_finger_makes_it_another_swipe() {
        let mut frames: Vec<_> = (0..5).map(|i| hand(3, f64::from(i), 0.)).collect();
        frames.extend((4..10).map(|i| hand(4, f64::from(i), 0.)));
        frames.push(vec![]);
        let made = play(&frames);
        let begun: Vec<_> = made
            .iter()
            .filter(|s| !matches!(s, Swipe::Update { .. }))
            .collect();
        let end = |fingers, cancelled| Swipe::End { fingers, cancelled };
        assert_eq!(
            begun,
            [
                &Swipe::Begin { fingers: 3 },
                &end(3, true),
                &Swipe::Begin { fingers: 4 },
                &end(4, false),
            ]
        );
    }

    #[test]
    fn nothing_of_taps_pinches_and_two_fingers() {
        let tap = [hand(3, 0., 0.), hand(3, 0.3, 0.2), vec![]];
        assert!(play(&tap).is_empty());
        let two: Vec<_> = (0..20).map(|i| hand(2, 0., f64::from(i))).collect();
        assert!(play(&two).is_empty());
        let pinch: Vec<_> = (0..20)
            .map(|i| {
                let mut hand = hand(4, 0., 0.);
                for (n, finger) in hand.iter_mut().enumerate() {
                    finger.x += f64::from(i) * if n % 2 == 0 { 1. } else { -1. };
                }
                hand
            })
            .collect();
        assert!(play(&pinch).is_empty());
    }

    #[test]
    fn a_touchpad_that_goes_ends_its_swipe() {
        let mut recogniser = Recogniser::default();
        for i in 0..5 {
            recogniser.frame(&hand(3, 0., f64::from(i)));
        }
        let end = Swipe::End {
            fingers: 3,
            cancelled: true,
        };
        assert_eq!(recogniser.stop(), Some(end));
        assert_eq!(recogniser.stop(), None);
    }
}
