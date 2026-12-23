//! The desktop background: what the platform (or the config) says to show.

use std::path::PathBuf;

/// How the image covers a display, as Windows names the choices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WallpaperFit {
    /// Covers the display, cropping what overflows.
    #[default]
    Fill,
    /// Whole image inside the display, bars of the colour around it.
    Fit,
    /// Distorted to the display's size.
    Stretch,
    /// Repeated at its own size from the top-left corner.
    Tile,
    /// At its own size, centred.
    Center,
    /// One image across all displays, covering their union.
    Span,
}

/// The background of one display.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wallpaper {
    /// Image file; none shows only the colour.
    pub image: Option<PathBuf>,
    pub fit: WallpaperFit,
    /// Shown where the image does not cover, as 0xRRGGBB.
    pub color: u32,
}

/// A wallpaper file as it is now: what to compare to know whether the
/// picture changed, the file's contents included (some sources rewrite the
/// same file). A dynamic wallpaper shows different pictures of one version.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WallpaperVersion {
    pub path: PathBuf,
    /// None: the file cannot be read.
    pub modified: Option<std::time::SystemTime>,
    pub size: u64,
}

impl WallpaperVersion {
    pub fn of(path: PathBuf) -> Self {
        let meta = std::fs::metadata(&path).ok();
        Self {
            path,
            modified: meta.as_ref().and_then(|m| m.modified().ok()),
            size: meta.map_or(0, |m| m.len()),
        }
    }
}

impl Wallpaper {
    pub fn version(&self) -> Option<WallpaperVersion> {
        self.image.clone().map(WallpaperVersion::of)
    }
}

/// Which picture of a dynamic wallpaper (Apple's HEIC files) is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WallpaperMode {
    /// The light or the dark picture, as the system's look is.
    Automatic,
    /// By the time of day or the sun, as the file says.
    Dynamic,
    Light,
    Dark,
}

/// A place on Earth, in degrees: north and east are positive.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Location {
    pub latitude: f64,
    pub longitude: f64,
}

impl Location {
    /// This place, if there is such a one.
    pub fn valid(self) -> Option<Self> {
        ((-90. ..=90.).contains(&self.latitude) && (-180. ..=180.).contains(&self.longitude))
            .then_some(self)
    }
}

/// A rectangle of the screen (or beyond it): left, top, width, height.
pub type Area = (f32, f32, f32, f32);

/// Where a picture of `size` goes on `display`, one of the displays that
/// together cover `all`. All in the same pixels.
pub fn place(fit: WallpaperFit, display: Area, all: Area, size: (f32, f32)) -> Area {
    let (x, y, w, h) = if fit == WallpaperFit::Span {
        all
    } else {
        display
    };
    let (iw, ih) = size;
    let scale = match fit {
        WallpaperFit::Stretch => return (x, y, w, h),
        WallpaperFit::Tile => return (x, y, iw, ih),
        WallpaperFit::Fill | WallpaperFit::Span => (w / iw).max(h / ih),
        WallpaperFit::Fit => (w / iw).min(h / ih),
        WallpaperFit::Center => 1.,
    };
    let (pw, ph) = (iw * scale, ih * scale);
    (x + (w - pw) / 2., y + (h - ph) / 2., pw, ph)
}

/// A wallpaper's picture made small: enough for whatever only needs its
/// colours (the menu bar's contrast, Mica), without decoding it again.
#[derive(Clone, Debug, PartialEq)]
pub struct ReducedPicture {
    /// The size of the picture itself, in pixels.
    pub original: (u32, u32),
    pub width: u32,
    pub height: u32,
    /// Not premultiplied.
    pub rgba: Vec<u8>,
}

impl ReducedPicture {
    /// The colour (r, g, b, a: 0 to 255) at a point of the screen, for the
    /// picture placed at `at`; none beside it.
    pub fn color_at(&self, at: Area, (x, y): (f32, f32), tiled: bool) -> Option<[f32; 4]> {
        let (left, top, w, h) = at;
        let (mut u, mut v) = ((x - left) / w, (y - top) / h);
        if tiled {
            (u, v) = (u.rem_euclid(1.), v.rem_euclid(1.));
        }
        if !(0. ..1.).contains(&u) || !(0. ..1.).contains(&v) {
            return None;
        }
        let column = ((u * self.width as f32) as u32).min(self.width.checked_sub(1)?);
        let row = ((v * self.height as f32) as u32).min(self.height.checked_sub(1)?);
        let from = ((row * self.width + column) * 4) as usize;
        let pixel = self.rgba.get(from..from + 4)?;
        Some([0, 1, 2, 3].map(|i| pixel[i] as f32))
    }

    /// Mean relative luminance (0 to 1) of what shows in `strip`, a part of
    /// `display`: the picture placed by `fit`, and `color` beside it.
    pub fn luminance_in(
        &self,
        strip: Area,
        fit: WallpaperFit,
        display: Area,
        all: Area,
        color: u32,
    ) -> f32 {
        const COLUMNS: u32 = 128;
        const ROWS: u32 = 6;
        let size = (self.original.0.max(1) as f32, self.original.1.max(1) as f32);
        let at = place(fit, display, all, size);
        let [_, r, g, b] = color.to_be_bytes().map(f32::from);
        let mut sum = 0.;
        for row in 0..ROWS {
            for column in 0..COLUMNS {
                let point = (
                    strip.0 + strip.2 * (column as f32 + 0.5) / COLUMNS as f32,
                    strip.1 + strip.3 * (row as f32 + 0.5) / ROWS as f32,
                );
                let [pr, pg, pb, a] = self
                    .color_at(at, point, fit == WallpaperFit::Tile)
                    .unwrap_or_default();
                let over = |p: f32, under: f32| (p * a + under * (255. - a)) / (255. * 255.);
                sum += 0.2126 * over(pr, r) + 0.7152 * over(pg, g) + 0.0722 * over(pb, b);
            }
        }
        sum / (ROWS * COLUMNS) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: Area = (0., 0., 1600., 800.);
    const BOTH: Area = (0., 0., 3200., 800.);

    #[test]
    fn places_pictures() {
        let at = |fit| place(fit, LEFT, BOTH, (800., 800.));
        assert_eq!(at(WallpaperFit::Fill), (0., -400., 1600., 1600.));
        assert_eq!(at(WallpaperFit::Fit), (400., 0., 800., 800.));
        assert_eq!(at(WallpaperFit::Stretch), (0., 0., 1600., 800.));
        assert_eq!(at(WallpaperFit::Center), (400., 0., 800., 800.));
        assert_eq!(at(WallpaperFit::Tile), (0., 0., 800., 800.));
        assert_eq!(at(WallpaperFit::Span), (0., -1200., 3200., 3200.));
    }

    #[test]
    fn one_picture_fills_displays_of_any_shape() {
        for (w, h) in [
            (5120., 1440.),
            (3440., 1440.),
            (3840., 2160.),
            (2560., 1600.),
            (3456., 2234.),
            (1440., 2560.),
        ] {
            let display = (0., 0., w, h);
            let (x, y, pw, ph) = place(WallpaperFit::Fill, display, display, (5120., 2560.));
            assert!(x <= 0.01 && y <= 0.01, "{w}x{h}: {x} {y}");
            assert!(x + pw >= w - 0.01 && y + ph >= h - 0.01, "{w}x{h}");
            assert!((pw / ph - 2.).abs() < 0.001, "not distorted");
        }
    }

    /// A picture whose top half is white and bottom half black.
    fn halves() -> ReducedPicture {
        ReducedPicture {
            original: (1000, 1000),
            width: 1,
            height: 2,
            rgba: vec![255, 255, 255, 255, 0, 0, 0, 255],
        }
    }

    #[test]
    fn luminance_is_of_what_is_visible() {
        let bar = |fit, display: Area| {
            let strip = (display.0, display.1, display.2, 28.);
            halves().luminance_in(strip, fit, display, display, 0)
        };
        let wide = (0., 0., 1000., 500.);
        assert!(bar(WallpaperFit::Fill, wide) > 0.99);
        // Bars of the (black) colour left and right.
        assert!((bar(WallpaperFit::Fit, wide) - 0.5).abs() < 0.02);
        // Bars above and below: the menu bar is over the colour.
        assert!(bar(WallpaperFit::Fit, (0., 0., 500., 1000.)) < 0.01);
        // The second of two displays, one above the other, shows the black
        // half of a spanned picture.
        let (lower, all) = ((0., 500., 1000., 500.), (0., 0., 1000., 1000.));
        let strip = (0., 500., 1000., 28.);
        assert!(halves().luminance_in(strip, WallpaperFit::Span, lower, all, 0) < 0.01);
    }

    #[test]
    fn only_real_places() {
        let at = |latitude, longitude| {
            Location {
                latitude,
                longitude,
            }
            .valid()
        };
        assert!(at(52.5, 13.4).is_some());
        assert!(at(91., 0.).is_none());
        assert!(at(f64::NAN, 0.).is_none());
    }
}
