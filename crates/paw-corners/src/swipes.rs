//! Swipes of three and four fingers on the touchpad. The X server tells
//! them (XInput 2.4), whatever the touchpad and the platform: they are
//! grabbed on the root, as a window manager would, so that they come here
//! over any window. Where the platform has settings of its own for them,
//! PawShell's server says what those are.

use anyhow::Result;
use paw_core::gestures::{Direction, Doer};
use serde::{Deserialize, Serialize};
use x11rb::protocol::xinput::{
    self, ConnectionExt as _, GestureSwipeBeginEvent, GrabMode22, GrabOwner, GrabType,
};
use x11rb::protocol::xproto::GrabMode;

use crate::corners::Action;
use crate::x::X;

/// The fingers there are actions for.
pub const FINGERS: [u32; 2] = [3, 4];
/// As people read them, not as they are numbered.
pub const DIRECTIONS: [Direction; 4] = [
    Direction::Up,
    Direction::Down,
    Direction::Left,
    Direction::Right,
];

/// How far fingers go for it to be meant, in the events' pixels (8 mm).
const FAR: f64 = 300.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Ways {
    pub left: Action,
    pub up: Action,
    pub right: Action,
    pub down: Action,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    /// These, not what the platform's settings say (where they do).
    pub own: bool,
    pub three: Ways,
    pub four: Ways,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            own: false,
            three: Ways {
                up: Action::Overview,
                down: Action::Desktop,
                ..Ways::default()
            },
            four: Ways::default(),
        }
    }
}

impl Settings {
    fn slot(&mut self, fingers: u32, direction: Direction) -> Option<&mut Action> {
        let ways = match fingers {
            3 => &mut self.three,
            4 => &mut self.four,
            _ => return None,
        };
        Some(match direction {
            Direction::Left => &mut ways.left,
            Direction::Up => &mut ways.up,
            Direction::Right => &mut ways.right,
            Direction::Down => &mut ways.down,
        })
    }

    pub fn get(&self, fingers: u32, direction: Direction) -> Action {
        let mut copy = self.clone();
        copy.slot(fingers, direction).map_or(Action::None, |a| *a)
    }

    pub fn set(&mut self, fingers: u32, direction: Direction, action: Action) {
        if let Some(slot) = self.slot(fingers, direction) {
            *slot = action;
        }
    }
}

/// What the platform's settings give a swipe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    fingers: u32,
    direction: Direction,
    pub by: Doer,
    pub label: String,
}

/// `_PAW_TOUCHPAD_SWIPES`: "3 up overview Task View", each ended by a zero.
fn parse(text: &str) -> Vec<Told> {
    let entry = |line: &str| {
        let mut words = line.splitn(4, ' ');
        let fingers = words.next()?.parse().ok()?;
        let direction = words.next()?;
        let direction = Direction::ALL.into_iter().find(|d| d.name() == direction)?;
        let by = match words.next()? {
            "overview" => Doer::Overview,
            "desktop" => Doer::Desktop,
            _ => Doer::Platform,
        };
        Some(Told {
            fingers,
            direction,
            by,
            label: words.next().unwrap_or_default().into(),
        })
    };
    text.split('\0').filter_map(entry).collect()
}

#[derive(Default)]
pub struct Swipes {
    /// The X server tells of swipes, and there is a touchpad.
    pub there: bool,
    /// What the platform's settings say; None where nothing does.
    pub told: Option<Vec<Told>>,
    grabbed: bool,
    /// How far the swipe going on has gone; None: it has been acted on, or
    /// there is none.
    gone: Option<(f64, f64)>,
}

impl Swipes {
    /// Looks at what there is now. Whether that is something else.
    pub fn check(&mut self, x: &X) -> bool {
        let there = x.gestures && has_touchpad(x).unwrap_or(false);
        let told = there.then(|| x.property(x.root, x.a._PAW_TOUCHPAD_SWIPES));
        let told = told.flatten().map(|text| parse(&text));
        let changed = (there, &told) != (self.there, &self.told);
        (self.there, self.told) = (there, told);
        changed
    }

    /// Whether the user's own actions count, not the platform's.
    pub fn is_own(&self, settings: &Settings) -> bool {
        settings.own || self.told.is_none()
    }

    pub fn told(&self, fingers: u32, direction: Direction) -> Option<&Told> {
        let it = |t: &&Told| (t.fingers, t.direction) == (fingers, direction);
        self.told.as_ref()?.iter().find(it)
    }

    /// Both the platform and we would act.
    pub fn clash(&self, settings: &Settings, fingers: u32, direction: Direction) -> bool {
        self.is_own(settings)
            && settings.get(fingers, direction) != Action::None
            && (self.told(fingers, direction)).is_some_and(|t| t.by == Doer::Platform)
    }

    /// What a swipe does here.
    fn action(&self, settings: &Settings, fingers: u32, direction: Direction) -> Action {
        if self.is_own(settings) {
            return settings.get(fingers, direction);
        }
        match self.told(fingers, direction).map(|t| t.by) {
            Some(Doer::Overview) => Action::Overview,
            Some(Doer::Desktop) => Action::Desktop,
            Some(Doer::Platform) | None => Action::None,
        }
    }

    /// Takes the swipes while any does something, and lets go of them
    /// otherwise. Another client may have them: then they are its.
    pub fn listen(&mut self, x: &X, settings: &Settings) -> Result<()> {
        const MASTERS: u16 = 1;
        const ANY_MODIFIER: [u32; 1] = [1 << 31];
        let mut all = FINGERS.into_iter().flat_map(|n| DIRECTIONS.map(|d| (n, d)));
        let wanted = self.there && all.any(|(n, d)| self.action(settings, n, d) != Action::None);
        if wanted == self.grabbed {
            return Ok(());
        }
        let kind = GrabType::GESTURE_SWIPE_BEGIN;
        if wanted {
            let bit = |event: u16| 1u64 << event;
            let mask = bit(xinput::GESTURE_SWIPE_BEGIN_EVENT)
                | bit(xinput::GESTURE_SWIPE_UPDATE_EVENT)
                | bit(xinput::GESTURE_SWIPE_END_EVENT);
            let grab = x.c.xinput_xi_passive_grab_device(
                x11rb::CURRENT_TIME,
                x.root,
                x11rb::NONE,
                0,
                MASTERS,
                kind,
                GrabMode22::ASYNC,
                GrabMode::ASYNC,
                GrabOwner::NO_OWNER,
                &[mask as u32, (mask >> 32) as u32],
                &ANY_MODIFIER,
            )?;
            // Tried again at the next check if it is another's.
            self.grabbed = grab.reply().is_ok_and(|r| r.modifiers.is_empty());
        } else {
            (x.c).xinput_xi_passive_ungrab_device(x.root, 0, MASTERS, kind, &ANY_MODIFIER)?;
            self.grabbed = false;
            self.gone = None;
        }
        Ok(())
    }

    pub fn begin(&mut self) {
        self.gone = Some((0., 0.));
    }

    pub fn end(&mut self) {
        self.gone = None;
    }

    /// What is meant, once it is clear: that is once a swipe.
    pub fn update(&mut self, settings: &Settings, e: &GestureSwipeBeginEvent) -> Option<Action> {
        let (x, y) = self.gone.as_mut()?;
        *x += f64::from(e.delta_unaccel_x) / 65536.;
        *y += f64::from(e.delta_unaccel_y) / 65536.;
        let (x, y) = (*x, *y);
        if x.abs().max(y.abs()) < FAR {
            return None;
        }
        self.gone = None;
        let direction = match (x.abs() > y.abs(), x > 0., y > 0.) {
            (true, false, _) => Direction::Left,
            (true, true, _) => Direction::Right,
            (false, _, false) => Direction::Up,
            (false, _, true) => Direction::Down,
        };
        Some(self.action(settings, e.detail, direction))
    }
}

/// An input device that makes gestures.
fn has_touchpad(x: &X) -> Result<bool> {
    let all = x.c.xinput_xi_query_device(0u16)?.reply()?.infos;
    let mut classes = all.iter().flat_map(|d| &d.classes);
    Ok(classes.any(|c| c.data.as_gesture().is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_platform_or_does_its_own() {
        let mut swipes = Swipes::default();
        let mut settings = Settings::default();
        let up = Direction::Up;
        assert!(swipes.is_own(&settings), "nobody says anything");
        assert_eq!(swipes.action(&settings, 3, up), Action::Overview);
        assert_eq!(swipes.action(&settings, 5, up), Action::None);

        swipes.told = Some(parse(
            "3 up - Mute\x003 down desktop Show Desktop\x004 up overview Task View\0junk\0",
        ));
        assert_eq!(swipes.told.as_ref().unwrap().len(), 3);
        assert_eq!(swipes.told(3, up).unwrap().label, "Mute");
        assert_eq!(swipes.action(&settings, 3, up), Action::None);
        assert_eq!(swipes.action(&settings, 4, up), Action::Overview);
        assert!(!swipes.clash(&settings, 3, up));

        settings.own = true;
        assert_eq!(swipes.action(&settings, 3, up), Action::Overview);
        assert_eq!(swipes.action(&settings, 4, up), Action::None);
        assert!(swipes.clash(&settings, 3, up));
        assert!(!swipes.clash(&settings, 3, Direction::Down), "ours to do");
    }
}
