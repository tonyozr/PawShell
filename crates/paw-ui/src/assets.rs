//! Assets compiled into the binary.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

pub struct Assets;

macro_rules! paw_frames {
    ($($n:literal),*) => {
        &[$((
            concat!("icons/paw/", $n, ".png"),
            include_bytes!(concat!("../assets/icons/paw/", $n, ".png")),
        )),*]
    };
}

/// The menu bar paw: a two-knead loop, 20 frames of 70 ms.
pub const PAW_FRAMES: usize = 20;
pub const PAW_FRAME_MS: u64 = 70;

pub fn paw_frame(index: usize) -> &'static str {
    FILES[index % PAW_FRAMES].0
}

const FILES: &[(&str, &[u8])] = paw_frames!(
    "00", "01", "02", "03", "04", "05", "06", "07", "08", "09", "10", "11", "12", "13", "14", "15",
    "16", "17", "18", "19"
);

macro_rules! status_icons {
    ($($n:literal),*) => {
        &[$((
            concat!("icons/status/", $n, ".svg"),
            include_bytes!(concat!("../assets/icons/status/", $n, ".svg")),
        )),*]
    };
}

/// Monochrome status icons (GPUI's `svg()`, coloured like text).
const STATUS: &[(&str, &[u8])] = status_icons!(
    "volume-muted",
    "volume-0",
    "volume-1",
    "volume-2",
    "volume-3",
    "control-center",
    "wifi",
    "battery",
    "charging",
    "bluetooth",
    "moon",
    "keyboard",
    "camera",
    "microphone",
    "desktopfiles",
    "play",
    "pause",
    "next",
    "previous",
    "ethernet",
    "menubar",
    "tray",
    "dock",
    "picture",
    "person",
    "windows",
    "x11",
    "sparkle",
    "sun",
    "search",
    "group",
    "folder",
    "star",
    "heart",
    "briefcase",
    "gamepad",
    "chat",
    "cloud",
    "lock",
    "bolt",
    "music",
    "plus",
    "eye",
    "pointer"
);

/// Path of a status icon by name (`"wifi"` → `icons/status/wifi.svg`).
pub fn status_icon(name: &str) -> &'static str {
    STATUS
        .iter()
        .find(|(path, _)| {
            path.strip_prefix("icons/status/")
                .and_then(|p| p.strip_suffix(".svg"))
                == Some(name)
        })
        .map_or(STATUS[0].0, |(path, _)| path)
}

/// The status icon for a volume (0.0 – 1.0).
pub fn volume_icon(volume: f32, muted: bool) -> &'static str {
    let name = if muted {
        "volume-muted"
    } else if volume <= 0.001 {
        "volume-0"
    } else if volume < 0.34 {
        "volume-1"
    } else if volume < 0.67 {
        "volume-2"
    } else {
        "volume-3"
    };
    status_icon(name)
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(FILES
            .iter()
            .chain(STATUS)
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(FILES
            .iter()
            .chain(STATUS)
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| SharedString::from(*name))
            .collect())
    }
}

/// The paw, frame `index`, resampled once to `pixels` × `pixels` device
/// pixels and cached.
///
/// Drawn from the 128 px PNG directly, the GPU scales it with plain
/// bilinear filtering on straight alpha: downscaled to the menu bar it
/// skips texels (the outline breaks up), and the near-transparent black
/// pixels around the fur bleed in as grey fringes. Resampled here with
/// premultiplied alpha and a filter that averages every texel, it is
/// drawn 1:1.
pub fn paw_image(index: usize, pixels: u32) -> std::sync::Arc<gpui::RenderImage> {
    cached(index, pixels, false)
}

/// [`paw_image`] clipped to a circle around the toes and the pad: the
/// wrist below is cut off. For the menu bar and menus.
pub fn round_paw_image(index: usize, pixels: u32) -> std::sync::Arc<gpui::RenderImage> {
    cached(index, pixels, true)
}

/// The circle, as fractions of the frame's side: centre and radius.
const ROUND: (f32, f32, f32) = (0.5, 0.485, 0.485);

fn cached(index: usize, pixels: u32, round: bool) -> std::sync::Arc<gpui::RenderImage> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    type Cache = HashMap<(usize, u32, bool), Arc<gpui::RenderImage>>;
    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
    let key = (index % PAW_FRAMES, pixels.clamp(1, 1024), round);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = cache.get_or_insert_with(HashMap::new);
    cache
        .entry(key)
        .or_insert_with(|| Arc::new(resample(FILES[key.0].1, key.1, round)))
        .clone()
}

fn resample(png: &[u8], pixels: u32, round: bool) -> gpui::RenderImage {
    let mut image = image::load_from_memory(png)
        .map(|i| i.to_rgba8())
        .unwrap_or_else(|_| image::RgbaImage::new(1, 1));
    if round {
        // Only the circle's square, the rest masked off with a soft edge.
        let side = image.width() as f32;
        let (cx, cy, r) = (ROUND.0 * side, ROUND.1 * side, ROUND.2 * side);
        let (x0, y0) = ((cx - r).max(0.) as u32, (cy - r).max(0.) as u32);
        let side = (2. * r).round() as u32;
        let mut square = image::imageops::crop_imm(&image, x0, y0, side, side).to_image();
        for (x, y, p) in square.enumerate_pixels_mut() {
            let dx = x as f32 + 0.5 + x0 as f32 - cx;
            let dy = y as f32 + 0.5 + y0 as f32 - cy;
            let inside = (r - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0., 1.);
            p.0[3] = (p.0[3] as f32 * inside).round() as u8;
        }
        image = square;
    }
    for p in image.pixels_mut() {
        let a = p.0[3] as u32;
        for c in &mut p.0[..3] {
            *c = ((*c as u32 * a + 127) / 255) as u8;
        }
    }
    let mut out = image::imageops::resize(
        &image,
        pixels,
        pixels,
        image::imageops::FilterType::Triangle,
    );
    for p in out.pixels_mut() {
        let a = p.0[3] as u32;
        for c in &mut p.0[..3] {
            *c = (*c as u32 * 255 + a / 2)
                .checked_div(a)
                .map_or(0, |v| v.min(255) as u8);
        }
        // GPUI wants BGRA.
        p.0.swap(0, 2);
    }
    gpui::RenderImage::new(vec![image::Frame::new(out)])
}
