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

impl Wallpaper {
    /// What to compare to know whether the picture changed, the file's
    /// contents included (some sources rewrite the same file).
    pub fn version(&self) -> Option<(PathBuf, Option<std::time::SystemTime>)> {
        let path = self.image.clone()?;
        let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        Some((path, modified))
    }
}
