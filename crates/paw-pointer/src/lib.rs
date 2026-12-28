//! Shake the mouse and the cursor grows, as on macOS: finding it without
//! pressing or aiming anything. What does not depend on the platform:
//! what a shake is (`shake`), how the cursor grows (`growth`) and what it
//! looks like (`picture`; `theme`, freedesktop cursor themes).
//!
//! The platform (`paw_x11::pointer`, `paw_win32::pointer`) feeds a
//! [`Finder`] with where the pointer is, says when it is not the user's to
//! look for (a button is held, it is hidden, a game has it), and draws the
//! [`Picture`] over the screen in place of the real cursor.

mod growth;
mod picture;
mod shake;
#[cfg(unix)]
pub mod theme;

use std::time::Instant;

pub use picture::{Drawing, Image, Picture, Shape};

/// How tall the cursor gets, in logical px. Huge on purpose: it is to be
/// seen at once on the largest screen.
pub const TALL: f32 = 220.;

/// The pointer as the platform sees it now.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub at: (i32, i32),
    /// A mouse button is held: drawing, dragging, selecting.
    pub pressed: bool,
    /// Physical px in a logical one.
    pub unit: f32,
}

/// Follows the pointer and says how grown the cursor is.
#[derive(Default)]
pub struct Finder {
    shake: shake::Shake,
    growth: growth::Growth,
}

impl Finder {
    /// From 0 (the cursor as it is) to 1 (as big as it gets). `free` is
    /// asked only as the pointer turns back: whether it is the user's to
    /// look for. It may take a moment (a few requests to the system).
    pub fn tick(&mut self, now: Instant, sample: Sample, free: impl FnOnce() -> bool) -> f32 {
        if sample.pressed {
            // Found, or busy: strokes made with a button do not count.
            self.shake.reset();
            self.growth.leave(now);
        } else if let Some(turns) = self.shake.moved(now, sample.at, sample.unit) {
            if free() {
                self.growth.turned(now, turns);
            } else {
                self.stop();
            }
        }
        self.growth.step(now)
    }

    /// The cursor is its own size at once: it was hidden, or the shell no
    /// longer looks for shakes.
    pub fn stop(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Shakes for a second; `pressed` and `free` as the platform says.
    fn shaken(pressed: bool, free: bool) -> f32 {
        let (mut finder, start) = (Finder::default(), Instant::now());
        let mut most: f32 = 0.;
        for ms in (0..1000u64).step_by(8) {
            let x = (ms as f32 / 1000. * 7. * std::f32::consts::PI).sin() * 150.;
            let sample = Sample {
                at: (500 + x as i32, 500),
                pressed,
                unit: 1.,
            };
            most = most.max(finder.tick(start + Duration::from_millis(ms), sample, || free));
        }
        most
    }

    #[test]
    fn grows_only_when_free() {
        assert!(shaken(false, true) > 0.5);
        assert_eq!(shaken(true, true), 0.);
        assert_eq!(shaken(false, false), 0.);
    }

    #[test]
    fn a_press_ends_it() {
        let (mut finder, start) = (Finder::default(), Instant::now());
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut tick = |ms: u64, pressed| {
            let x = if (ms / 100).is_multiple_of(2) {
                ms % 100
            } else {
                100 - ms % 100
            };
            let sample = Sample {
                at: (3 * x as i32, 0),
                pressed,
                unit: 1.,
            };
            finder.tick(at(ms), sample, || true)
        };
        let grown = (0..700).step_by(10).map(|ms| tick(ms, false)).last();
        assert!(grown.unwrap() > 0.2);
        // Goes back while the button is held and the shaking goes on.
        let after = (700..900).step_by(10).map(|ms| tick(ms, true)).last();
        assert_eq!(after, Some(0.));
    }
}
