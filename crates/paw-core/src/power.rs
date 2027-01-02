//! The battery, as the platform tells of it.

use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Warning {
    Low,
    Critical,
}

impl Warning {
    /// For a battery in use, from the levels (0-1) the platform warns at.
    pub fn at(level: f32, low: f32, critical: f32) -> Option<Warning> {
        if level <= critical {
            Some(Warning::Critical)
        } else if level <= low {
            Some(Warning::Low)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Battery {
    /// 0.0 – 1.0.
    pub level: f32,
    /// The computer runs on mains power.
    pub plugged: bool,
    pub charging: bool,
    /// Until it is empty, or full while charging, if known.
    pub left: Option<Duration>,
    /// None on mains power.
    pub warning: Option<Warning>,
}

impl Battery {
    pub fn percent(&self) -> u32 {
        (self.level.clamp(0., 1.) * 100.).round() as u32
    }

    /// "3 h 10 min left", "Charging, 40 min until full".
    pub fn describe(&self) -> String {
        let left = self.left.and_then(time);
        match (self.plugged, self.charging) {
            (_, true) => match left {
                Some(left) => format!("Charging, {left} until full"),
                None => "Charging".into(),
            },
            (true, false) if self.percent() >= 99 => "Charged".into(),
            (true, false) => "Plugged in, not charging".into(),
            (false, false) => match left {
                Some(left) => format!("{left} left"),
                None => "On battery".into(),
            },
        }
    }
}

fn time(left: Duration) -> Option<String> {
    let minutes = left.as_secs() / 60;
    Some(match (minutes / 60, minutes % 60) {
        (0, 0) => return None,
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    })
}

/// Warns once at each level, until the computer is plugged in.
#[derive(Default)]
pub struct Warner(Option<Warning>);

impl Warner {
    /// What to warn of now.
    pub fn check(&mut self, battery: Option<&Battery>) -> Option<Warning> {
        let Some(battery) = battery.filter(|b| !b.plugged) else {
            self.0 = None;
            return None;
        };
        // The level can go back and forth around a limit: no second time.
        let new = battery.warning.filter(|now| Some(*now) > self.0);
        self.0 = self.0.max(battery.warning);
        new
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn battery(percent: u32, plugged: bool) -> Battery {
        let level = percent as f32 / 100.;
        let warning = Warning::at(level, 0.2, 0.05).filter(|_| !plugged);
        Battery {
            level,
            plugged,
            charging: false,
            left: None,
            warning,
        }
    }

    #[test]
    fn warns_once_at_each_level() {
        let mut warner = Warner::default();
        let mut at = |percent, plugged| warner.check(Some(&battery(percent, plugged)));
        assert_eq!(at(21, false), None);
        assert_eq!(at(20, false), Some(Warning::Low));
        assert_eq!(at(21, false), None);
        assert_eq!(at(20, false), None);
        assert_eq!(at(5, false), Some(Warning::Critical));
        assert_eq!(at(6, false), None);
        assert_eq!(at(5, false), None);
        // Plugged in and out again.
        assert_eq!(at(5, true), None);
        assert_eq!(at(5, false), Some(Warning::Critical));
        assert_eq!(warner.check(None), None);
    }

    #[test]
    fn says_what_is_left() {
        let mut b = battery(72, false);
        assert_eq!(b.describe(), "On battery");
        b.left = Some(Duration::from_secs(3 * 3600 + 10 * 60 + 59));
        assert_eq!(b.describe(), "3 h 10 min left");
        (b.plugged, b.charging) = (true, true);
        b.left = Some(Duration::from_secs(40 * 60));
        assert_eq!(b.describe(), "Charging, 40 min until full");
        b.left = Some(Duration::from_secs(20));
        assert_eq!(b.describe(), "Charging");
        b.charging = false;
        assert_eq!(b.describe(), "Plugged in, not charging");
        assert_eq!(battery(100, true).describe(), "Charged");
    }
}
