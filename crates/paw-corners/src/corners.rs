//! The corners, what each does, and when the pointer means it.

use std::path::PathBuf;

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

use crate::swipes;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Corner; 4] = [
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
    ];

    pub fn right(self) -> bool {
        matches!(self, Self::TopRight | Self::BottomRight)
    }

    pub fn bottom(self) -> bool {
        matches!(self, Self::BottomLeft | Self::BottomRight)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    #[default]
    None,
    Overview,
    AppWindows,
    Desktop,
    PreviousDesktop,
    NextDesktop,
    Apps,
    Notifications,
    Lock,
}

impl Action {
    pub const ALL: [Action; 9] = [
        Self::Overview,
        Self::AppWindows,
        Self::Desktop,
        Self::PreviousDesktop,
        Self::NextDesktop,
        Self::Apps,
        Self::Notifications,
        Self::Lock,
        Self::None,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "–",
            Self::Overview => "All Windows",
            Self::AppWindows => "App Windows",
            Self::Desktop => "Show Desktop",
            Self::PreviousDesktop => "Previous Desktop",
            Self::NextDesktop => "Next Desktop",
            Self::Apps => "Apps",
            Self::Notifications => "Notification Center",
            Self::Lock => "Lock Screen",
        }
    }
}

/// `hot-corners.toml`, next to PawShell's `config.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    pub enabled: bool,
    pub top_left: Action,
    pub top_right: Action,
    pub bottom_left: Action,
    pub bottom_right: Action,
    /// Apart from the corners: `enabled` is not about it.
    pub touchpad: swipes::Settings,
}

impl Default for Settings {
    /// Off until its tile is clicked. The upper corners have the paw menu
    /// and the clock: nothing happens there unasked.
    fn default() -> Self {
        Settings {
            enabled: false,
            top_left: Action::None,
            top_right: Action::None,
            bottom_left: Action::Overview,
            bottom_right: Action::Desktop,
            touchpad: swipes::Settings::default(),
        }
    }
}

impl Settings {
    pub fn get(&self, corner: Corner) -> Action {
        match corner {
            Corner::TopLeft => self.top_left,
            Corner::TopRight => self.top_right,
            Corner::BottomLeft => self.bottom_left,
            Corner::BottomRight => self.bottom_right,
        }
    }

    pub fn set(&mut self, corner: Corner, action: Action) {
        *match corner {
            Corner::TopLeft => &mut self.top_left,
            Corner::TopRight => &mut self.top_right,
            Corner::BottomLeft => &mut self.bottom_left,
            Corner::BottomRight => &mut self.bottom_right,
        } = action;
    }

    fn path() -> anyhow::Result<PathBuf> {
        let config = paw_core::config::Config::path().context("no config directory")?;
        Ok(config.with_file_name("hot-corners.toml"))
    }

    pub fn load() -> Settings {
        let Ok(text) = Self::path().and_then(|p| Ok(std::fs::read_to_string(p)?)) else {
            return Settings::default();
        };
        toml::from_str(&text).unwrap_or_else(|err| {
            eprintln!("hot-corners.toml: {err}; using defaults");
            Settings::default()
        })
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Never half a file.
        let new = path.with_extension("toml.new");
        std::fs::write(&new, toml::to_string_pretty(self)?)?;
        Ok(std::fs::rename(new, path)?)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Area {
    pub fn contains(&self, (x, y): (i32, i32)) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }

    fn corner(&self, corner: Corner) -> (i32, i32) {
        (
            self.x + if corner.right() { self.w - 1 } else { 0 },
            self.y + if corner.bottom() { self.h - 1 } else { 0 },
        )
    }
}

/// The monitor something is on, by its middle; the nearest if it is on none.
pub fn holder(monitors: &[Area], at: Area) -> Option<Area> {
    let (x, y) = (at.x + at.w / 2, at.y + at.h / 2);
    let off = |m: &&Area| {
        let dx = i64::from(x - x.clamp(m.x, m.x + (m.w - 1).max(0)));
        let dy = i64::from(y - y.clamp(m.y, m.y + (m.h - 1).max(0)));
        dx * dx + dy * dy
    };
    monitors.iter().min_by_key(off).copied()
}

/// How far from the very corner still is it.
const REACH: i32 = 1;
/// How far the pointer goes before a corner works again.
const AWAY: i32 = 24;

/// The monitors' corners the pointer is stopped in: where another monitor
/// goes on beside or above, it only passes.
pub fn corners(monitors: &[Area]) -> Vec<(usize, Corner, (i32, i32))> {
    let mut all = Vec::new();
    for (i, monitor) in monitors.iter().enumerate() {
        for corner in Corner::ALL {
            let (x, y) = monitor.corner(corner);
            let dx = if corner.right() { 1 } else { -1 };
            let dy = if corner.bottom() { 1 } else { -1 };
            let open = [(x + dx, y), (x, y + dy)]
                .iter()
                .any(|&p| monitors.iter().any(|m| m.contains(p)));
            if !open {
                all.push((i, corner, (x, y)));
            }
        }
    }
    all
}

/// Follows the pointer: a corner is meant when the pointer rests in it (two
/// looks in a row) with no button held, once until it has been away.
#[derive(Default)]
pub struct Watch {
    ready: bool,
    seen: u8,
}

impl Watch {
    pub fn look(
        &mut self,
        monitors: &[Area],
        (x, y): (i32, i32),
        buttons: bool,
    ) -> Option<(usize, Corner)> {
        let all = corners(monitors);
        let within = |reach: i32| {
            all.iter()
                .find(|(_, _, c)| (c.0 - x).abs() <= reach && (c.1 - y).abs() <= reach)
                .map(|&(monitor, corner, _)| (monitor, corner))
        };
        if within(AWAY).is_none() {
            self.ready = true;
            self.seen = 0;
            return None;
        }
        let Some(hit) = within(REACH) else {
            self.seen = 0;
            return None;
        };
        // Something is dragged there: not for us, nor when it is let go.
        if buttons {
            self.ready = false;
        }
        if !self.ready {
            return None;
        }
        self.seen += 1;
        if self.seen < 2 {
            return None;
        }
        self.ready = false;
        Some(hit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use paw_core::gestures::Direction;

    const WIDE: Area = Area {
        x: 0,
        y: 0,
        w: 1000,
        h: 500,
    };

    #[test]
    fn a_corner_acts_once_until_the_pointer_has_been_away() {
        let mut w = Watch::default();
        let mut look = |p, held| w.look(&[WIDE], p, held);
        assert_eq!(look((0, 499), false), None, "there from the start");
        assert_eq!(look((0, 499), false), None);
        assert_eq!(look((500, 250), false), None);
        assert_eq!(look((0, 499), false), None, "may only pass");
        assert_eq!(look((1, 499), false), Some((0, Corner::BottomLeft)));
        assert_eq!(look((0, 499), false), None);
        assert_eq!(look((10, 490), false), None, "not away yet");
        assert_eq!(look((0, 499), false), None);
        assert_eq!(look((0, 499), false), None);
        look((100, 250), false);
        look((0, 499), false);
        assert_eq!(look((0, 499), false), Some((0, Corner::BottomLeft)));
    }

    #[test]
    fn what_is_dragged_into_a_corner_does_nothing() {
        let mut w = Watch::default();
        let mut look = |p, held| w.look(&[WIDE], p, held);
        look((500, 250), true);
        assert_eq!(look((999, 0), true), None);
        assert_eq!(look((999, 0), true), None);
        assert_eq!(look((999, 0), false), None, "let go there");
        assert_eq!(look((999, 0), false), None);
    }

    #[test]
    fn corners_between_monitors_do_not_count() {
        let right = Area {
            x: 1000,
            y: 0,
            w: 800,
            h: 400,
        };
        let found: Vec<_> = corners(&[WIDE, right])
            .into_iter()
            .map(|(m, c, _)| (m, c))
            .collect();
        use Corner::*;
        assert_eq!(
            found,
            [
                (0, TopLeft),
                (0, BottomLeft),
                // Lower than its neighbour: the pointer stops there.
                (0, BottomRight),
                (1, TopRight),
                (1, BottomRight),
            ]
        );
    }

    #[test]
    fn settings_read_as_written_and_older_ones_too() {
        let mut s = Settings::default();
        s.set(Corner::TopRight, Action::NextDesktop);
        s.touchpad.set(4, Direction::Left, Action::Apps);
        let text = toml::to_string_pretty(&s).unwrap();
        assert!(text.contains("top-right = \"next-desktop\""), "{text}");
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), s);
        let part: Settings = toml::from_str("enabled = true").unwrap();
        assert!(part.enabled);
        assert_eq!(part.bottom_left, Action::Overview);
        assert_eq!(part.touchpad, swipes::Settings::default());
        let part: Settings = toml::from_str("[touchpad.three]\nup = \"apps\"").unwrap();
        assert_eq!(part.touchpad.three.up, Action::Apps);
        assert_eq!(part.touchpad.three.down, Action::None, "set apart");
    }
}
