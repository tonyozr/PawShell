//! Large pictures of cursors from freedesktop cursor themes: SVGs where a
//! theme has them (`cursors_scalable`, KDE's), else the largest of the
//! raster ones.

use std::path::Path;

use xcursor::CursorTheme;
use xcursor::parser::parse_xcursor;

use crate::{Drawing, Image, Shape};

/// A cursor by its name, from the first of `themes` that has it.
pub fn find(themes: &[String], name: &str) -> Option<Drawing> {
    let mut themes = themes.iter().map(|theme| CursorTheme::load(theme));
    themes.find_map(|theme| scalable(&theme, name).or_else(|| raster(&theme, name)))
}

/// What the cursor of this name is.
pub fn shape(name: &str) -> Shape {
    match name {
        "left_ptr" | "default" | "arrow" | "top_left_arrow" | "left-arrow" => Shape::Arrow,
        "xterm" | "text" | "ibeam" => Shape::Beam,
        _ => Shape::Other,
    }
}

fn scalable(theme: &CursorTheme, name: &str) -> Option<Drawing> {
    svg(&theme.load_scalable(name)?)
}

/// The SVG in a cursor's directory, as its `metadata.json` tells.
fn svg(dir: &Path) -> Option<Drawing> {
    let metadata = std::fs::read(dir.join("metadata.json")).ok()?;
    // Frames, if it moves: the first is enough.
    let metadata: serde_json::Value = serde_json::from_slice(&metadata).ok()?;
    let first = metadata.get(0)?;
    let number = |key| first.get(key)?.as_f64().map(|n| n as f32);
    let hot = (number("hotspot_x")?, number("hotspot_y")?);
    let data = std::fs::read(dir.join(first.get("filename")?.as_str()?)).ok()?;
    Some(Drawing::Svg { data, hot })
}

fn raster(theme: &CursorTheme, name: &str) -> Option<Drawing> {
    let images = parse_xcursor(&std::fs::read(theme.load_icon(name)?).ok()?)?;
    let size = images.iter().map(|image| image.size).max()?;
    let largest = images.into_iter().find(|image| image.size == size)?;
    Some(Drawing::Raster(Image {
        width: largest.width,
        height: largest.height,
        hot: (largest.xhot as f32, largest.yhot as f32),
        // As in the file: ARGB words, least byte first.
        bgra: largest.pixels_rgba,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_cursors() {
        let dir = std::env::temp_dir().join(format!("paw-pointer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let metadata = r#"[{"filename": "left_ptr.svg", "hotspot_x": 4,
            "hotspot_y": 5.5, "nominal_size": 24}]"#;
        std::fs::write(dir.join("metadata.json"), metadata).unwrap();
        std::fs::write(dir.join("left_ptr.svg"), "<svg/>").unwrap();
        let found = svg(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        let Some(Drawing::Svg { data, hot }) = found else {
            panic!("no picture");
        };
        assert_eq!((data.as_slice(), hot), (&b"<svg/>"[..], (4., 5.5)));
        assert!(svg(&dir).is_none());
    }
}
