//! GNOME's store (GSettings: `org.gnome.desktop.interface`,
//! `org.gnome.desktop.background`): dark or light, the accent colour, the
//! interface font and the background, as GNOME Settings sets them. Read
//! through `gsettings`, followed through `gsettings monitor`.
//!
//! A source for [`super`]: values the store does not hold, or holds at
//! "no preference", are `None`, so that the next source answers.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use paw_core::{Wallpaper, WallpaperFit};

const INTERFACE: &str = "org.gnome.desktop.interface";
const BACKGROUND: &str = "org.gnome.desktop.background";

fn get(schema: &str, key: &str) -> Option<String> {
    let value = crate::output("gsettings", &["get", schema, key])?;
    // Strings come quoted: 'prefer-dark'.
    Some(value.trim_matches('\'').to_string())
}

/// The family of GNOME's interface font, `font-name` ("Adwaita Sans
/// 11", the size dropped).
pub(super) fn ui_font() -> Option<String> {
    get(INTERFACE, "font-name")
        .and_then(|name| family_of(&name))
        .filter(|family| !family.is_empty())
}

/// The size of GNOME's interface font, in points ("Adwaita Sans 11" → 11).
pub(super) fn ui_font_size() -> Option<f32> {
    get(INTERFACE, "font-name")?
        .rsplit(' ')
        .next()?
        .parse()
        .ok()
}

/// The title bar's buttons, `button-layout`: `appmenu:minimize,close`,
/// the left side before the colon.
pub(super) fn title_buttons() -> Option<super::TitleButtons> {
    use super::TitleButton::*;
    let layout = get("org.gnome.desktop.wm.preferences", "button-layout")?;
    let (left, right) = layout.split_once(':').unwrap_or(("", &layout));
    let side = |names: &str| {
        names
            .split(',')
            .filter_map(|name| match name.trim() {
                "appmenu" | "icon" | "menu" => Some(Menu),
                "minimize" => Some(Minimize),
                "maximize" => Some(Maximize),
                "close" => Some(Close),
                "shade" => Some(Shade),
                "stick" => Some(AllDesktops),
                _ => None,
            })
            .collect()
    };
    Some(super::TitleButtons {
        left: side(left),
        right: side(right),
    })
}

/// "Adwaita Sans 11" → "Adwaita Sans" (a Pango font description: family,
/// then style words and size, which GPUI takes separately).
fn family_of(description: &str) -> Option<String> {
    let family = description
        .trim()
        .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
        .trim_end()
        .trim_end_matches(',');
    (!family.is_empty()).then(|| family.to_string())
}

/// `color-scheme`: `prefer-dark`, `prefer-light`; `default` says nothing.
pub(super) fn dark() -> Option<bool> {
    match get(INTERFACE, "color-scheme")?.as_str() {
        "prefer-dark" => Some(true),
        "prefer-light" => Some(false),
        _ => None,
    }
}

/// `accent-color`: GNOME's accent names and the colours libadwaita gives
/// them.
pub(super) fn accent() -> Option<u32> {
    Some(match get(INTERFACE, "accent-color")?.as_str() {
        "blue" => 0x3584e4,
        "teal" => 0x2190a4,
        "green" => 0x3a944a,
        "yellow" => 0xc88800,
        "orange" => 0xed5b00,
        "red" => 0xe62d42,
        "pink" => 0xd56199,
        "purple" => 0x9141ac,
        "slate" => 0x6f8396,
        _ => return None,
    })
}

pub(super) fn high_contrast() -> Option<bool> {
    get("org.gnome.desktop.a11y.interface", "high-contrast").map(|v| v == "true")
}

/// The background GNOME's settings name: the dark picture for a dark
/// look.
pub(super) fn wallpaper(dark: bool) -> Wallpaper {
    let color = get(BACKGROUND, "primary-color")
        .and_then(|c| u32::from_str_radix(c.trim_start_matches('#').get(..6)?, 16).ok())
        .unwrap_or(0x2d3440);
    let options = get(BACKGROUND, "picture-options").unwrap_or_default();
    let fit = match options.as_str() {
        "wallpaper" => WallpaperFit::Tile,
        "centered" => WallpaperFit::Center,
        "scaled" => WallpaperFit::Fit,
        "stretched" => WallpaperFit::Stretch,
        "spanned" => WallpaperFit::Span,
        _ => WallpaperFit::Fill,
    };
    let uri = [dark.then_some("picture-uri-dark"), Some("picture-uri")]
        .into_iter()
        .flatten()
        .filter_map(|key| get(BACKGROUND, key))
        .find(|u| !u.is_empty());
    let image = (options != "none")
        .then_some(uri)
        .flatten()
        .and_then(|uri| file_of_uri(&uri))
        .and_then(|path| displayable(&path, dark));
    Wallpaper { image, fit, color }
}

pub(super) fn file_of_uri(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file://").unwrap_or(uri);
    // Percent-decoding: spaces and non-ASCII names.
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(byte) = path
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let path = PathBuf::from(String::from_utf8_lossy(&out).into_owned());
    path.is_absolute().then_some(path)
}

/// A picture the desktop can decode: PNG, JPEG, WebP, BMP and HEIC (Apple's
/// dynamic wallpapers too, whatever GNOME makes of them) as they are;
/// GNOME's timed backgrounds (XML) by their first picture; JPEG XL and SVG
/// (what GNOME and Fedora ship) converted once to a PNG in the cache, as
/// Windows keeps a transcoded copy of its wallpaper.
pub(super) fn displayable(path: &Path, dark: bool) -> Option<PathBuf> {
    let ext = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "xml" => {
            let text = std::fs::read_to_string(path).ok()?;
            let picture = first_picture_in_xml(&text, dark)?;
            displayable(&picture, dark)
        }
        "jxl" | "svg" => transcoded(path, &ext),
        _ => path.is_file().then(|| path.to_path_buf()),
    }
}

/// The picture of a GNOME background XML: a `<file>` (static or the first
/// of a slideshow), or the light/dark variant of a pair.
fn first_picture_in_xml(text: &str, dark: bool) -> Option<PathBuf> {
    let tagged = |tag: &str| {
        let open = format!("<{tag}>");
        let start = text.find(&open)? + open.len();
        let end = start + text[start..].find('<')?;
        Some(PathBuf::from(text[start..end].trim()))
    };
    if dark {
        tagged("filename-dark")
            .or_else(|| tagged("file"))
            .or_else(|| tagged("filename"))
    } else {
        tagged("file").or_else(|| tagged("filename"))
    }
}

fn transcoded(path: &Path, ext: &str) -> Option<PathBuf> {
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
    let stamp = modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    let mut hash = 0xcbf29ce484222325u64;
    for b in path.as_os_str().as_encoded_bytes() {
        hash = (hash ^ *b as u64).wrapping_mul(0x100000001b3);
    }
    let dir = dirs::cache_dir()?.join("PawShell");
    let out = dir.join(format!("wallpaper-{hash:016x}-{stamp}.png"));
    if out.is_file() {
        return Some(out);
    }
    let image = match ext {
        "jxl" => decode_jxl(path),
        _ => crate::icons::render_svg(path, 3840, 2160).map(|icon| {
            let mut rgba = icon.bgra;
            for px in rgba.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            image::DynamicImage::ImageRgba8(
                image::RgbaImage::from_raw(icon.width, icon.height, rgba).expect("sized"),
            )
        }),
    };
    let Some(image) = image else {
        log::warn!("cannot decode the background {}", path.display());
        return None;
    };
    std::fs::create_dir_all(&dir).ok()?;
    // Older conversions of the same picture go.
    if let Ok(read) = std::fs::read_dir(&dir) {
        let prefix = format!("wallpaper-{hash:016x}-");
        for e in read.flatten() {
            if e.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let tmp = out.with_extension("tmp.png");
    image
        .save(&tmp)
        .inspect_err(|err| log::warn!("{}: {err}", tmp.display()))
        .ok()?;
    std::fs::rename(&tmp, &out).ok()?;
    Some(out)
}

fn decode_jxl(path: &Path) -> Option<image::DynamicImage> {
    use jxl_oxide::{EnumColourEncoding, JxlImage, RenderingIntent};
    let mut jxl = JxlImage::builder()
        .open(path)
        .inspect_err(|err| log::warn!("{}: {err}", path.display()))
        .ok()?;
    jxl.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    let render = jxl
        .render_frame(0)
        .inspect_err(|err| log::warn!("{}: {err}", path.display()))
        .ok()?;
    let mut stream = render.stream_no_alpha();
    let (w, h, channels) = (stream.width(), stream.height(), stream.channels());
    let mut buf = vec![0u8; (w * h * channels) as usize];
    stream.write_to_buffer(&mut buf);
    match channels {
        1 => image::GrayImage::from_raw(w, h, buf).map(image::DynamicImage::ImageLuma8),
        3 => image::RgbImage::from_raw(w, h, buf).map(image::DynamicImage::ImageRgb8),
        _ => None,
    }
}

/// GNOME Settings' panel for `page`.
pub(super) fn settings_panel(page: super::SettingsPage) -> Option<&'static str> {
    use super::SettingsPage::*;
    Some(match page {
        Main => return None,
        Background => "background",
        Sound => "sound",
        Network => "network",
        WiFi => "wifi",
        Bluetooth => "bluetooth",
    })
}

/// Calls `changed` (on a thread of its own) whenever the look or the
/// background settings, or the title bar's, change.
pub(super) fn watch(changed: std::sync::Arc<dyn Fn() + Send + Sync>) {
    for schema in [INTERFACE, BACKGROUND, "org.gnome.desktop.wm.preferences"] {
        let mut command = Command::new("gsettings");
        command
            .args(["monitor", schema])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // SAFETY: prctl and procctl are plain syscalls, async-signal-safe;
        // they end the monitor with us.
        #[cfg(target_os = "linux")]
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        // FreeBSD's equivalent: procctl(2) PROC_PDEATHSIG_CTL on itself.
        #[cfg(target_os = "freebsd")]
        unsafe {
            command.pre_exec(|| {
                let mut signal: libc::c_int = libc::SIGTERM;
                libc::procctl(
                    libc::P_PID,
                    0,
                    libc::PROC_PDEATHSIG_CTL,
                    (&raw mut signal).cast(),
                );
                Ok(())
            });
        }
        let Ok(mut child) = command.spawn() else {
            log::info!("gsettings not available: appearance changes are not followed");
            return;
        };
        let Some(stdout) = child.stdout.take() else {
            continue;
        };
        let changed = changed.clone();
        let _ = std::thread::Builder::new()
            .name("paw-gsettings".into())
            .spawn(move || {
                use std::io::BufRead;
                for line in std::io::BufReader::new(stdout).lines() {
                    if line.is_err() {
                        break;
                    }
                    changed();
                }
                let _ = child.wait();
            });
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn font_family_without_size() {
        assert_eq!(
            super::family_of("Adwaita Sans 11").as_deref(),
            Some("Adwaita Sans")
        );
        assert_eq!(
            super::family_of("Cantarell 10.5").as_deref(),
            Some("Cantarell")
        );
        assert_eq!(super::family_of("Inter").as_deref(), Some("Inter"));
    }
    use super::*;

    #[test]
    fn heic_files_stay_as_they_are() {
        let path = std::env::temp_dir().join(format!("paw day {}.HEIC", std::process::id()));
        std::fs::write(&path, "").unwrap();
        let uri = format!("file://{}", path.display()).replace(' ', "%20");
        let found = file_of_uri(&uri).and_then(|p| displayable(&p, true));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(found, Some(path));
    }

    #[test]
    fn uris_and_xml() {
        assert_eq!(
            file_of_uri("file:///usr/share/a%20b/%D0%BA.png"),
            Some(PathBuf::from("/usr/share/a b/к.png"))
        );
        let xml = "<background><static><file>/a/day.jxl</file></static></background>";
        assert_eq!(
            first_picture_in_xml(xml, false),
            Some(PathBuf::from("/a/day.jxl"))
        );
    }
}
