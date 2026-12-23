//! Where the sun is, computed here (NOAA's formulas, after Meeus): within
//! a few hundredths of a degree this century, far finer than wallpapers
//! need.

use paw_core::Location;

/// The sun in the sky, in degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Position {
    /// Above the horizon; geometric: without the air's refraction, as the
    /// positions in Apple's files are.
    pub elevation: f64,
    /// From north, clockwise: 0 up to but not 360.
    pub azimuth: f64,
}

/// The sun's position at `time` (seconds of the Unix epoch).
pub fn position(time: i64, place: Location) -> Position {
    let days = time as f64 / 86_400. + 2_440_587.5 - 2_451_545.;
    let centuries = days / 36_525.;
    let t = centuries;

    let mean_longitude = (280.46646 + t * (36000.76983 + t * 0.0003032)).rem_euclid(360.);
    let anomaly = (357.52911 + t * (35999.05029 - t * 0.0001537)).to_radians();
    let eccentricity = 0.016708634 - t * (0.000042037 + t * 0.0000001267);
    let center = anomaly.sin() * (1.914602 - t * (0.004817 + t * 0.000014))
        + (2. * anomaly).sin() * (0.019993 - t * 0.000101)
        + (3. * anomaly).sin() * 0.000289;
    let node = (125.04 - 1_934.136 * t).to_radians();
    let longitude = (mean_longitude + center - 0.00569 - 0.00478 * node.sin()).to_radians();
    let obliquity = 23.
        + (26. + (21.448 - t * (46.815 + t * (0.00059 - t * 0.001813))) / 60.) / 60.
        + 0.00256 * node.cos();
    let obliquity = obliquity.to_radians();
    let declination = (obliquity.sin() * longitude.sin()).asin();

    // Apparent minus mean solar time, in degrees.
    let y = (obliquity / 2.).tan().powi(2);
    let l = mean_longitude.to_radians();
    let equation = (y * (2. * l).sin() - 2. * eccentricity * anomaly.sin()
        + 4. * eccentricity * y * anomaly.sin() * (2. * l).cos()
        - 0.5 * y * y * (4. * l).sin()
        - 1.25 * eccentricity * eccentricity * (2. * anomaly).sin())
    .to_degrees();

    let day = time.rem_euclid(86_400) as f64 / 86_400.;
    // West of the meridian: positive, after noon.
    let hour = (day * 360. - 180. + place.longitude + equation).to_radians();
    let latitude = place.latitude.to_radians();
    let up = latitude.sin() * declination.sin() + latitude.cos() * declination.cos() * hour.cos();
    let east = -declination.cos() * hour.sin();
    let north =
        latitude.cos() * declination.sin() - latitude.sin() * declination.cos() * hour.cos();
    Position {
        elevation: up.clamp(-1., 1.).asin().to_degrees(),
        azimuth: east.atan2(north).to_degrees().rem_euclid(360.),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Latitude, longitude, time, then elevation and azimuth as PyEphem
    /// (libastro) has them, without refraction.
    const KNOWN: &[(f64, f64, i64, f64, f64)] = &[
        (52.52, 13.405, 1773986400, 6.87, 99.28),
        (52.52, 13.405, 1782043200, 59.28, 203.74),
        (52.52, 13.405, 1797874200, -22.18, 259.96),
        (52.52, 13.405, 1978035000, -30.00, 344.25),
        (-33.87, 151.21, 1773986400, 25.14, 288.16),
        (-33.87, 151.21, 1782043200, -62.42, 255.50),
        (-33.87, 151.21, 1797874200, -12.97, 130.25),
        (-33.87, 151.21, 1978035000, 23.66, 63.94),
        (69.65, 18.96, 1773986400, 5.72, 106.12),
        (69.65, 18.96, 1782043200, 42.49, 203.26),
        (69.65, 18.96, 1797874200, -26.03, 272.51),
        (69.65, 18.96, 1978035000, -13.81, 351.68),
        (1.35, 103.82, 1773986400, 77.96, 262.96),
        (1.35, 103.82, 1782043200, -11.70, 294.28),
        (1.35, 103.82, 1797874200, -66.96, 163.95),
        (1.35, 103.82, 1978035000, -13.03, 83.18),
        (40.71, -74.01, 1773986400, -47.46, 21.14),
        (40.71, -74.01, 1782043200, 26.47, 80.92),
        (40.71, -74.01, 1797874200, 25.31, 189.08),
        (40.71, -74.01, 1978035000, 12.53, 267.58),
    ];

    #[test]
    fn as_an_ephemeris_has_it() {
        for &(latitude, longitude, time, elevation, azimuth) in KNOWN {
            let place = Location {
                latitude,
                longitude,
            };
            let found = position(time, place);
            // Near the zenith the azimuth turns fast.
            let turn = (found.azimuth - azimuth + 180.).rem_euclid(360.) - 180.;
            let off = turn * elevation.to_radians().cos();
            assert!(
                (found.elevation - elevation).abs() < 0.05 && off.abs() < 0.05,
                "{place:?} {time}: {found:?}, not {elevation} {azimuth}"
            );
        }
    }
}
