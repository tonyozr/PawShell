//! Which picture of a dynamic wallpaper shows, and until when. Everything
//! that matters is passed in: the look, the time and the place.

use jiff::civil::Time;
use jiff::{SignedDuration, Timestamp, Zoned};
use paw_core::{Location, WallpaperMode};

use crate::metadata::{Dynamic, Looks, Schedule, SunEntry, TimeEntry};
use crate::sun;

/// What the choice depends on besides the file.
#[derive(Clone, Debug)]
pub struct Conditions {
    /// The look is dark.
    pub dark: bool,
    /// Now, in the local time zone.
    pub now: Zoned,
    /// Where we are, if known.
    pub location: Option<Location>,
}

impl Conditions {
    /// This moment, by the system's clock and time zone. A location that
    /// does not exist counts as none.
    pub fn now(dark: bool, location: Option<Location>) -> Self {
        Self {
            dark,
            now: Zoned::now(),
            location: location.and_then(Location::valid),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    pub picture: usize,
    /// When to choose again, though nothing else changes; never, if none.
    pub until: Option<Timestamp>,
}

impl Choice {
    fn fixed(picture: usize) -> Self {
        Self {
            picture,
            until: None,
        }
    }
}

/// How finely the sun is looked ahead at: no picture that shows for less
/// than this is waited for.
const SUN_STEP: SignedDuration = SignedDuration::from_mins(5);
/// How far ahead: when nothing changes until then, it is looked at again.
const SUN_AHEAD: i32 = 24 * 60 / 5;

impl Dynamic {
    /// What the user can choose from for this file.
    pub fn modes(&self) -> Vec<WallpaperMode> {
        let mut modes = Vec::new();
        if self.looks.is_some() {
            modes.push(WallpaperMode::Automatic);
        }
        if self.schedule.is_some() {
            modes.push(WallpaperMode::Dynamic);
        }
        if self.looks.is_some() {
            modes.extend([WallpaperMode::Light, WallpaperMode::Dark]);
        }
        modes
    }

    /// The schedule needs a location, and there is none.
    pub fn lacks_location(&self, location: Option<Location>) -> bool {
        matches!(self.schedule, Some(Schedule::Sun(_))) && location.is_none()
    }

    /// The mode in force: the wanted one if the file offers it, else its
    /// schedule if that can be followed, else the system's look.
    pub fn mode(&self, wanted: Option<WallpaperMode>, location: Option<Location>) -> WallpaperMode {
        if let Some(mode) = wanted.filter(|m| self.modes().contains(m)) {
            return mode;
        }
        if self.schedule.is_some() && (self.looks.is_none() || !self.lacks_location(location)) {
            WallpaperMode::Dynamic
        } else {
            WallpaperMode::Automatic
        }
    }

    /// The picture for these conditions; `primary` when nothing says which.
    pub fn choose(
        &self,
        wanted: Option<WallpaperMode>,
        primary: usize,
        conditions: &Conditions,
    ) -> Choice {
        let looks = self.looks.unwrap_or(Looks {
            light: primary,
            dark: primary,
        });
        let by_look = Choice::fixed(if conditions.dark {
            looks.dark
        } else {
            looks.light
        });
        match self.mode(wanted, conditions.location) {
            WallpaperMode::Light => Choice::fixed(looks.light),
            WallpaperMode::Dark => Choice::fixed(looks.dark),
            WallpaperMode::Automatic => by_look,
            WallpaperMode::Dynamic => match (&self.schedule, conditions.location) {
                (Some(Schedule::Time(entries)), _) => by_time(entries, &conditions.now),
                (Some(Schedule::Sun(entries)), Some(place)) => {
                    by_sun(entries, conditions.now.timestamp(), place)
                }
                _ => by_look,
            },
        }
    }
}

/// The last entry begun today; before the first, yesterday's last goes on.
/// The clock on the wall counts: on the days it is put forward or back, the
/// entries keep their hours.
fn by_time(entries: &[TimeEntry], now: &Zoned) -> Choice {
    let midnight = now.date().to_datetime(Time::midnight());
    let day = now.datetime().duration_since(midnight).as_secs_f64() / 86_400.;
    let begun = entries.partition_point(|e| e.from <= day);
    let current = begun.checked_sub(1).unwrap_or(entries.len() - 1);
    let picture = entries[current].picture;

    // The next one with another picture, today or tomorrow.
    let next = (current + 1..current + entries.len())
        .map(|i| &entries[i % entries.len()])
        .find(|e| e.picture != picture)
        .and_then(|entry| {
            let date = if entry.from > day {
                now.date()
            } else {
                now.date().tomorrow().ok()?
            };
            let seconds = (entry.from * 86_400.).ceil() as i64;
            let at = date
                .to_datetime(Time::midnight())
                .checked_add(SignedDuration::from_secs(seconds))
                .ok()?;
            let at = now.time_zone().to_ambiguous_zoned(at);
            // An hour that comes twice: the second time, if the first is
            // over.
            let first = at.clone().compatible().ok()?.timestamp();
            if first > now.timestamp() {
                Some(first)
            } else {
                Some(at.later().ok()?.timestamp())
            }
        });
    let Some(next) = next else {
        return Choice::fixed(picture);
    };
    // When the clock itself is changed before that, choose again then.
    let shift = now
        .time_zone()
        .following(now.timestamp())
        .next()
        .map(|t| t.timestamp());
    Choice {
        picture,
        until: Some(shift.map_or(next, |shift| shift.min(next))),
    }
}

fn by_sun(entries: &[SunEntry], now: Timestamp, place: Location) -> Choice {
    let at = |time: Timestamp| for_sun(entries, sun::position(time.as_second(), place));
    let picture = at(now);
    if entries.iter().all(|e| e.picture == picture) {
        return Choice::fixed(picture);
    }
    let mut before = now;
    for step in 1..=SUN_AHEAD {
        let Ok(after) = now.checked_add(SUN_STEP * step) else {
            break;
        };
        if at(after) != picture {
            // The change lies between the two: to the second.
            let (mut low, mut high) = (before.as_second(), after.as_second());
            while high - low > 1 {
                let middle = low + (high - low) / 2;
                let same = Timestamp::from_second(middle).is_ok_and(|t| at(t) == picture);
                if same {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            return Choice {
                picture,
                until: Timestamp::from_second(high).ok(),
            };
        }
        before = after;
    }
    // Polar day or night, or a file of few pictures: look again in a day.
    Choice {
        picture,
        until: Some(before),
    }
}

/// The picture for a position of the sun, as macOS chooses it: of those
/// for this half of the day (the azimuth says which: up to 180° the
/// morning), the one with the nearest elevation; of equal ones the lowest
/// number. The azimuth counts for nothing else.
///
/// Apple does not document it. This is what the MacDynPaper project
/// measured on macOS 27 with a wallpaper of 722 numbered pictures. What
/// macOS does when a file has no picture for a half is not known: here the
/// other half's serve.
fn for_sun(entries: &[SunEntry], sun: sun::Position) -> usize {
    let afternoon = |azimuth: f64| azimuth > 180.;
    let nearest = |same_half: bool| {
        entries
            .iter()
            .filter(|e| !same_half || afternoon(e.azimuth) == afternoon(sun.azimuth))
            .min_by(|a, b| {
                let off = |e: &SunEntry| (e.elevation - sun.elevation).abs();
                off(a).total_cmp(&off(b)).then(a.picture.cmp(&b.picture))
            })
            .map(|e| e.picture)
    };
    nearest(true).or_else(|| nearest(false)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(time: &str) -> Conditions {
        Conditions {
            dark: false,
            now: time.parse().unwrap(),
            location: None,
        }
    }

    fn time_of(choice: Choice, zone: &str) -> String {
        choice
            .until
            .unwrap()
            .in_tz(zone)
            .unwrap()
            .strftime("%d %H:%M:%S")
            .to_string()
    }

    fn timed(entries: &[(usize, f64)]) -> Dynamic {
        Dynamic {
            looks: Some(Looks { light: 0, dark: 1 }),
            schedule: Some(Schedule::Time(
                entries
                    .iter()
                    .map(|&(picture, from)| TimeEntry { picture, from })
                    .collect(),
            )),
        }
    }

    fn by_look() -> Dynamic {
        Dynamic {
            looks: Some(Looks { light: 5, dark: 2 }),
            schedule: None,
        }
    }

    #[test]
    fn light_and_dark() {
        let choose = |mode, dark| {
            let conditions = Conditions {
                dark,
                ..at("2026-03-01T12:00[UTC]")
            };
            let choice = by_look().choose(mode, 0, &conditions);
            assert_eq!(choice.until, None);
            choice.picture
        };
        assert_eq!(choose(None, false), 5);
        assert_eq!(choose(None, true), 2);
        assert_eq!(choose(Some(WallpaperMode::Light), true), 5);
        assert_eq!(choose(Some(WallpaperMode::Dark), false), 2);
        // Not offered by this file: its default.
        assert_eq!(choose(Some(WallpaperMode::Dynamic), true), 2);
    }

    #[test]
    fn modes_offered() {
        use WallpaperMode::*;
        assert_eq!(by_look().modes(), [Automatic, Light, Dark]);
        assert_eq!(by_look().mode(None, None), Automatic);
        let mut file = timed(&[(0, 0.)]);
        assert_eq!(file.modes(), [Automatic, Dynamic, Light, Dark]);
        assert_eq!(file.mode(None, None), Dynamic);
        assert_eq!(file.mode(Some(Automatic), None), Automatic);
        file.looks = None;
        assert_eq!(file.modes(), [Dynamic]);
        assert_eq!(file.mode(Some(Dark), None), Dynamic);
    }

    #[test]
    fn by_the_clock() {
        let file = timed(&[(1, 0.), (0, 0.25), (1, 0.75)]);
        let choose = |time| file.choose(None, 0, &at(time));
        let night = choose("2026-03-01T03:00[Europe/Berlin]");
        assert_eq!(night.picture, 1);
        assert_eq!(time_of(night, "Europe/Berlin"), "01 06:00:00");
        let day = choose("2026-03-01T06:00[Europe/Berlin]");
        assert_eq!(day.picture, 0);
        assert_eq!(time_of(day, "Europe/Berlin"), "01 18:00:00");
        // The same picture goes on past midnight: no need to wake for it.
        let evening = choose("2026-03-01T20:00[Europe/Berlin]");
        assert_eq!(evening.picture, 1);
        assert_eq!(time_of(evening, "Europe/Berlin"), "02 06:00:00");
        // The mode, not the look, decides.
        let conditions = Conditions {
            dark: true,
            ..at("2026-03-01T12:00[UTC]")
        };
        assert_eq!(file.choose(None, 0, &conditions).picture, 0);
        let automatic = file.choose(Some(WallpaperMode::Automatic), 0, &conditions);
        assert_eq!(automatic, Choice::fixed(1));
    }

    #[test]
    fn before_the_first_entry_the_last_one_goes_on() {
        let file = timed(&[(0, 0.25), (1, 0.5), (2, 0.75)]);
        let early = file.choose(None, 0, &at("2026-03-01T01:00[UTC]"));
        assert_eq!(early.picture, 2);
        assert_eq!(time_of(early, "UTC"), "01 06:00:00");
        assert_eq!(
            timed(&[(3, 0.4)]).choose(None, 0, &at("2026-03-01T01:00[UTC]")),
            Choice::fixed(3)
        );
    }

    #[test]
    fn choosing_again_when_told_moves_on() {
        // Fractions that are no whole seconds must not make it spin.
        let file = timed(&[(0, 0.1234567), (1, 0.3333333), (2, 0.7654321)]);
        let mut now: Zoned = "2026-10-24T00:00[Europe/Berlin]".parse().unwrap();
        let mut seen = Vec::new();
        for _ in 0..10 {
            let choice = file.choose(
                None,
                0,
                &Conditions {
                    dark: false,
                    now: now.clone(),
                    location: None,
                },
            );
            let until = choice.until.unwrap();
            assert!(until > now.timestamp());
            now = until.to_zoned(now.time_zone().clone());
            seen.push(choice.picture);
        }
        // Berlin's clocks go back from 3 to 2 on the 25th, just after the
        // first picture's 02:57: it comes, goes, and comes again.
        assert_eq!(seen, [2, 0, 1, 2, 0, 2, 0, 1, 2, 0]);
    }

    #[test]
    fn when_the_clock_is_put_forward() {
        // 02:30 does not come on this day; 06:00 is an hour sooner.
        let file = timed(&[(0, 0.), (1, 2.5 / 24.), (2, 0.25)]);
        let choose = |time| file.choose(None, 0, &at(time));
        let before = choose("2026-03-29T01:00[Europe/Berlin]");
        assert_eq!(before.picture, 0);
        assert_eq!(time_of(before, "Europe/Berlin"), "29 03:00:00");
        let after = choose("2026-03-29T03:00[Europe/Berlin]");
        assert_eq!(after.picture, 1);
        assert_eq!(time_of(after, "Europe/Berlin"), "29 06:00:00");
    }

    #[test]
    fn when_an_hour_comes_twice() {
        let file = timed(&[(0, 0.), (1, 2.5 / 24.)]);
        let choose = |time| file.choose(None, 0, &at(time));
        // 02:45, before the clocks go back to 02:00 at 03:00.
        let first = choose("2026-10-25T02:45+02:00[Europe/Berlin]");
        assert_eq!(first.picture, 1);
        assert_eq!(
            first.until,
            Some("2026-10-25T01:00Z".parse().unwrap()),
            "look again when they do"
        );
        let second = choose("2026-10-25T02:15+01:00[Europe/Berlin]");
        assert_eq!(second.picture, 0);
        assert_eq!(second.until, Some("2026-10-25T01:30Z".parse().unwrap()));
    }

    #[test]
    fn another_time_zone_another_picture() {
        let file = timed(&[(1, 0.), (0, 0.25), (1, 0.75)]);
        let now: Zoned = "2026-06-01T12:00[Europe/Berlin]".parse().unwrap();
        let there = now.in_tz("Asia/Tokyo").unwrap();
        let choose = |now| {
            let conditions = Conditions {
                dark: false,
                now,
                location: None,
            };
            file.choose(None, 0, &conditions).picture
        };
        assert_eq!((choose(now), choose(there)), (0, 1));
    }

    const BERLIN: Location = Location {
        latitude: 52.52,
        longitude: 13.405,
    };
    const TROMSO: Location = Location {
        latitude: 69.65,
        longitude: 18.96,
    };
    const SYDNEY: Location = Location {
        latitude: -33.87,
        longitude: 151.21,
    };

    const NIGHT: usize = 0;
    const DAWN: usize = 1;
    const NOON: usize = 2;
    const DUSK: usize = 3;

    fn sunny() -> Dynamic {
        let entry = |picture, elevation, azimuth| SunEntry {
            picture,
            elevation,
            azimuth,
        };
        Dynamic {
            looks: Some(Looks {
                light: NOON,
                dark: NIGHT,
            }),
            schedule: Some(Schedule::Sun(vec![
                entry(NOON, 50., 170.),
                entry(NOON, 50., 190.),
                entry(DAWN, 0., 90.),
                entry(DUSK, 0., 270.),
                entry(NIGHT, -30., 10.),
                entry(NIGHT, -30., 350.),
            ])),
        }
    }

    fn under(place: Location, time: &str) -> Choice {
        let conditions = Conditions {
            location: Some(place),
            ..at(time)
        };
        sunny().choose(None, 0, &conditions)
    }

    #[test]
    fn by_the_sun() {
        let berlin = |time: &str| under(BERLIN, &format!("{time}[Europe/Berlin]")).picture;
        assert_eq!(berlin("2026-03-20T06:15"), DAWN);
        assert_eq!(berlin("2026-06-21T13:00"), NOON);
        assert_eq!(berlin("2026-03-20T18:20"), DUSK);
        assert_eq!(berlin("2026-03-20T00:30"), NIGHT);
        // Seasons: at 21:30 the June sun has just set.
        assert_eq!(berlin("2026-06-21T21:30"), DUSK);
        assert_eq!(berlin("2026-12-21T21:30"), NIGHT);
        // Down under the sun goes the other way round, by the north.
        let sydney = |time: &str| under(SYDNEY, &format!("{time}[Australia/Sydney]")).picture;
        assert_eq!(sydney("2026-12-21T05:45"), DAWN);
        assert_eq!(sydney("2026-12-21T12:00"), NOON);
        assert_eq!(sydney("2026-12-21T14:00"), NOON);
        assert_eq!(sydney("2026-12-21T20:00"), DUSK);
    }

    #[test]
    fn the_sun_s_next_change() {
        let now = "2026-03-20T10:00[Europe/Berlin]";
        let choice = under(BERLIN, now);
        assert_eq!(choice.picture, NOON);
        let until = choice.until.unwrap();
        let elevation = |t: Timestamp| sun::position(t.as_second(), BERLIN).elevation;
        // Halfway between 50 and 0 degrees, in the afternoon.
        assert!(
            (elevation(until) - 25.).abs() < 0.01,
            "{}",
            elevation(until)
        );
        let then = until.in_tz("Europe/Berlin").unwrap();
        assert!(then.hour() >= 14, "{then}");
        let before = then.checked_sub(SignedDuration::from_secs(1)).unwrap();
        assert_eq!(under(BERLIN, &before.to_string()).picture, NOON);
        assert_eq!(under(BERLIN, &then.to_string()).picture, DUSK);
    }

    #[test]
    fn polar_day_and_night() {
        for hour in 0..24 {
            let summer = under(TROMSO, &format!("2026-06-21T{hour:02}:00[Europe/Oslo]"));
            assert_ne!(summer.picture, NIGHT, "{hour}");
            let winter = under(TROMSO, &format!("2026-12-21T{hour:02}:00[Europe/Oslo]"));
            assert_ne!(winter.picture, NOON, "{hour}");
            assert!(summer.until.is_some() && winter.until.is_some());
        }
        // At the pole itself there are numbers too.
        let pole = Location {
            latitude: 90.,
            longitude: 0.,
        };
        assert_ne!(under(pole, "2026-06-21T12:00[UTC]").picture, NIGHT);
    }

    #[test]
    fn without_a_location() {
        let choose = |file: &Dynamic, dark| {
            let conditions = Conditions {
                dark,
                ..at("2026-06-21T12:00[UTC]")
            };
            file.choose(Some(WallpaperMode::Dynamic), 7, &conditions)
        };
        let mut file = sunny();
        assert_eq!(file.mode(None, None), WallpaperMode::Automatic);
        assert_eq!(choose(&file, false), Choice::fixed(NOON));
        assert_eq!(choose(&file, true), Choice::fixed(NIGHT));
        // Nothing else to go by: the primary picture.
        file.looks = None;
        assert_eq!(choose(&file, true), Choice::fixed(7));
    }

    #[test]
    fn one_half_only() {
        let morning = [SunEntry {
            picture: 4,
            elevation: 10.,
            azimuth: 100.,
        }];
        let evening = sun::Position {
            elevation: -5.,
            azimuth: 280.,
        };
        assert_eq!(for_sun(&morning, evening), 4);
    }
}
