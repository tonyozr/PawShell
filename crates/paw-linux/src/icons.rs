//! Icon themes (the XDG Icon Theme specification): finds an icon by name in
//! the user's theme, the themes it inherits and `hicolor`, then
//! `/usr/share/pixmaps`, and renders it (PNG, SVG, XPM) at the size asked
//! for.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use paw_core::IconData;

/// One directory of a theme, as its `index.theme` describes it.
#[derive(Clone, Debug)]
struct Dir {
    size: u32,
    scale: u32,
    min: u32,
    max: u32,
    threshold: u32,
    kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Fixed,
    Scalable,
    Threshold,
}

impl Dir {
    /// How far the directory's icons are from `size` (0: made for it).
    fn distance(&self, size: u32) -> u32 {
        let (min, max) = match self.kind {
            Kind::Fixed => (self.size, self.size),
            Kind::Scalable => (self.min, self.max),
            Kind::Threshold => (
                self.size.saturating_sub(self.threshold),
                self.size + self.threshold,
            ),
        };
        let (min, max) = (min * self.scale, max * self.scale);
        if size < min {
            min - size
        } else {
            size.saturating_sub(max)
        }
    }
}

/// A theme: its icons by name (every file of every directory), and the
/// themes it inherits.
struct Theme {
    icons: HashMap<String, Vec<(Dir, PathBuf)>>,
    inherits: Vec<String>,
}

fn base_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".icons"));
    }
    for d in crate::data_dirs() {
        dirs.push(d.join("icons"));
    }
    dirs
}

fn load_theme(name: &str) -> Option<Theme> {
    let bases: Vec<PathBuf> = base_dirs()
        .into_iter()
        .map(|b| b.join(name))
        .filter(|p| p.is_dir())
        .collect();
    let index = bases
        .iter()
        .find_map(|b| std::fs::read_to_string(b.join("index.theme")).ok())?;
    let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut current = String::new();
    for line in index.lines() {
        let line = line.trim();
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = section.to_string();
        } else if let Some((k, v)) = line.split_once('=') {
            sections
                .entry(current.clone())
                .or_default()
                .insert(k.trim().into(), v.trim().into());
        }
    }
    let head = sections.get("Icon Theme")?;
    let list = |key: &str| -> Vec<String> {
        head.get(key)
            .map(|v| {
                v.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    };
    let inherits = list("Inherits");
    let mut dirs = list("Directories");
    dirs.extend(list("ScaledDirectories"));

    let mut icons: HashMap<String, Vec<(Dir, PathBuf)>> = HashMap::new();
    for subdir in dirs {
        let Some(keys) = sections.get(&subdir) else {
            continue;
        };
        let num = |k: &str| keys.get(k).and_then(|v| v.parse::<u32>().ok());
        let Some(size) = num("Size") else {
            continue;
        };
        let dir = Dir {
            size,
            scale: num("Scale").unwrap_or(1).max(1),
            min: num("MinSize").unwrap_or(size),
            max: num("MaxSize").unwrap_or(size),
            threshold: num("Threshold").unwrap_or(2),
            kind: match keys.get("Type").map(String::as_str) {
                Some("Fixed") => Kind::Fixed,
                Some("Scalable") => Kind::Scalable,
                _ => Kind::Threshold,
            },
        };
        for base in &bases {
            let Ok(read) = std::fs::read_dir(base.join(&subdir)) else {
                continue;
            };
            for file in read.flatten() {
                let path = file.path();
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                if !matches!(ext, "png" | "svg" | "xpm") {
                    continue;
                }
                let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                    continue;
                };
                icons.entry(stem).or_default().push((dir.clone(), path));
            }
        }
    }
    Some(Theme { icons, inherits })
}

fn theme(name: &str) -> Option<Arc<Theme>> {
    static THEMES: OnceLock<Mutex<HashMap<String, Option<Arc<Theme>>>>> = OnceLock::new();
    let themes = THEMES.get_or_init(Default::default);
    if let Some(t) = themes.lock().unwrap().get(name) {
        return t.clone();
    }
    // Loaded outside the lock: a big theme takes a moment.
    let loaded = load_theme(name).map(Arc::new);
    themes
        .lock()
        .unwrap()
        .entry(name.to_string())
        .or_insert(loaded)
        .clone()
}

/// The user's icon theme (GNOME's setting, which most desktops follow).
pub fn current_theme() -> String {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        crate::output(
            "gsettings",
            &["get", "org.gnome.desktop.interface", "icon-theme"],
        )
        .map(|s| s.trim_matches('\'').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Adwaita".into())
    })
    .clone()
}

/// KDE Plasma's icon theme, for a user of it (`kdeglobals` exists): the
/// `[Icons] Theme` it names, else Plasma's default, Breeze. KDE apps often
/// name icons only Breeze has (on a FreeBSD desktop with KDE, GNOME's
/// Adwaita has few of them).
fn kde_theme() -> Option<String> {
    static NAME: OnceLock<Option<String>> = OnceLock::new();
    NAME.get_or_init(|| {
        let kdeglobals = dirs::config_dir()?.join("kdeglobals");
        let text = std::fs::read_to_string(kdeglobals).ok()?;
        let mut in_icons = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                in_icons = line == "[Icons]";
            } else if in_icons && let Some(name) = line.strip_prefix("Theme=") {
                return Some(name.trim().to_string());
            }
        }
        Some("breeze".into())
    })
    .clone()
}

/// The themes to search, in order: the user's, what it inherits
/// (depth first), KDE's for a KDE user (and what it inherits), then
/// `hicolor`.
fn theme_chain() -> Vec<Arc<Theme>> {
    let mut names = Vec::new();
    // Taken from the end: the user's theme (and its parents) first.
    let mut stack: Vec<String> = kde_theme().into_iter().collect();
    stack.push(current_theme());
    while let Some(name) = stack.pop() {
        // Last, whoever inherits it.
        if names.contains(&name) || name == "hicolor" {
            continue;
        }
        if let Some(t) = theme(&name) {
            for parent in t.inherits.iter().rev() {
                stack.push(parent.clone());
            }
        }
        names.push(name);
    }
    names.push("hicolor".into());
    names.iter().filter_map(|n| theme(n)).collect()
}

/// The file of the icon called `name` closest to `size` px. A path is
/// taken as it is.
pub fn lookup(name: &str, size: u32) -> Option<PathBuf> {
    let as_path = Path::new(name);
    if as_path.is_absolute() {
        return as_path.is_file().then(|| as_path.to_path_buf());
    }
    // Some entries name the file: "foo.png".
    let name = name
        .strip_suffix(".png")
        .or_else(|| name.strip_suffix(".svg"))
        .or_else(|| name.strip_suffix(".xpm"))
        .unwrap_or(name);
    for theme in theme_chain() {
        if let Some(found) = theme.icons.get(name) {
            // The closest size; SVG over PNG at the same distance (it
            // scales cleanly).
            return found
                .iter()
                .min_by_key(|(dir, path)| {
                    (
                        dir.distance(size),
                        path.extension().is_none_or(|e| e != "svg"),
                    )
                })
                .map(|(_, path)| path.clone());
        }
    }
    for dir in crate::data_dirs() {
        for ext in ["png", "svg", "xpm"] {
            let path = dir.join("pixmaps").join(format!("{name}.{ext}"));
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

/// The icon called `name` (or the first of `names` that exists), rendered
/// at about `size` px.
pub fn load(names: &[&str], size: u32) -> Option<IconData> {
    names
        .iter()
        .find_map(|n| lookup(n, size))
        .and_then(|path| render(&path, size))
}

/// Reads an icon file (PNG, SVG, or anything `image` decodes) at about
/// `size` px.
pub fn render(path: &Path, size: u32) -> Option<IconData> {
    if path.extension().is_some_and(|e| e == "svg" || e == "svgz") {
        return render_svg(path, size, size);
    }
    let mut img = if path.extension().is_some_and(|e| e == "xpm") {
        decode_xpm(&std::fs::read_to_string(path).ok()?)?
    } else {
        image::open(path).ok()?.into_rgba8()
    };
    if img.width() > size * 2 || img.height() > size * 2 {
        let scale = size as f32 / img.width().max(img.height()) as f32;
        img = image::imageops::resize(
            &img,
            ((img.width() as f32 * scale).round() as u32).max(1),
            ((img.height() as f32 * scale).round() as u32).max(1),
            image::imageops::FilterType::Lanczos3,
        );
    }
    let (width, height) = img.dimensions();
    let mut bgra = img.into_raw();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some(IconData {
        width,
        height,
        bgra,
    })
}

/// Decodes an XPM (version 3) image: the format of classic X programs'
/// icons (xterm's, in `pixmaps`), which `image` does not read. Colours
/// are `#RGB` hex of any depth or `None`; a named colour (rare in icons)
/// comes out grey.
fn decode_xpm(text: &str) -> Option<image::RgbaImage> {
    // The C strings, in order: values, colours, pixels.
    let mut strings = text.split('"').skip(1).step_by(2);
    let values: Vec<usize> = strings
        .next()?
        .split_whitespace()
        .take(4)
        .map(|v| v.parse().ok())
        .collect::<Option<_>>()?;
    let [width, height, colors, chars] = values[..] else {
        return None;
    };
    if width == 0 || height == 0 || chars == 0 || width * height > 1 << 22 {
        return None;
    }
    let mut palette: HashMap<&str, [u8; 4]> = HashMap::new();
    for _ in 0..colors {
        let line = strings.next()?;
        let key = line.get(..chars)?;
        // "<key> c #RRGGBB", maybe with other visuals (m, s, g) around.
        let words: Vec<&str> = line.get(chars..)?.split_whitespace().collect();
        let value = words
            .iter()
            .position(|w| *w == "c")
            .and_then(|i| words.get(i + 1))
            .copied()
            .unwrap_or("None");
        palette.insert(key, xpm_color(value));
    }
    let mut img = image::RgbaImage::new(width as u32, height as u32);
    for y in 0..height {
        let row = strings.next()?;
        for x in 0..width {
            let key = row.get(x * chars..(x + 1) * chars)?;
            let rgba = palette.get(key).copied().unwrap_or([0; 4]);
            img.put_pixel(x as u32, y as u32, image::Rgba(rgba));
        }
    }
    Some(img)
}

/// An XPM colour: `None` (transparent), `#RGB`, `#RRGGBB`, `#RRRRGGGGBBBB`.
fn xpm_color(value: &str) -> [u8; 4] {
    if value.eq_ignore_ascii_case("none") {
        return [0; 4];
    }
    let grey = [128, 128, 128, 255];
    let Some(hex) = value.strip_prefix('#') else {
        return match value.to_ascii_lowercase().as_str() {
            "black" => [0, 0, 0, 255],
            "white" => [255, 255, 255, 255],
            _ => grey,
        };
    };
    let digits = hex.len() / 3;
    if !(1..=4).contains(&digits) || hex.len() % 3 != 0 || !hex.is_ascii() {
        return grey;
    }
    let mut rgba = [255; 4];
    for (i, channel) in rgba.iter_mut().take(3).enumerate() {
        let Ok(v) = u32::from_str_radix(&hex[i * digits..(i + 1) * digits], 16) else {
            return grey;
        };
        // To 8 bits, whatever the depth.
        let max = (1u64 << (4 * digits)) - 1;
        *channel = (v as u64 * 255 / max) as u8;
    }
    rgba
}

/// Renders an SVG to fit `width` × `height` px, keeping its proportions.
pub fn render_svg(path: &Path, width: u32, height: u32) -> Option<IconData> {
    use resvg::{tiny_skia, usvg};
    let data = std::fs::read(path).ok()?;
    let options = usvg::Options {
        resources_dir: path.parent().map(Path::to_path_buf),
        ..Default::default()
    };
    let tree = usvg::Tree::from_data(&data, &options).ok()?;
    let svg = tree.size();
    let scale = (width as f32 / svg.width()).min(height as f32 / svg.height());
    let w = ((svg.width() * scale).round() as u32).max(1);
    let h = ((svg.height() * scale).round() as u32).max(1);
    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    // Premultiplied RGBA -> straight BGRA.
    let mut bgra = pixmap.take();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let mut icon = IconData {
        width: w,
        height: h,
        bgra,
    };
    icon.unpremultiply();
    Some(icon)
}

/// The icon of a file or folder by its type (the theme's MIME type icons),
/// for folder listings and the dock's folders.
pub fn for_file(path: &Path, size: u32) -> Option<IconData> {
    if path.is_dir() {
        let special = special_folder_icon(path);
        let mut names: Vec<&str> = special.into_iter().collect();
        names.push("folder");
        return load(&names, size);
    }
    let mime = mime_of(path);
    let generic = mime
        .as_deref()
        .and_then(|m| m.split('/').next())
        .map(|major| format!("{major}-x-generic"));
    let exact = mime.as_deref().map(|m| m.replace('/', "-"));
    let mut names: Vec<&str> = Vec::new();
    names.extend(exact.as_deref());
    names.extend(generic.as_deref());
    names.push("text-x-generic");
    load(&names, size)
}

fn special_folder_icon(path: &Path) -> Option<&'static str> {
    let pairs = [
        (dirs::download_dir(), "folder-download"),
        (dirs::document_dir(), "folder-documents"),
        (dirs::picture_dir(), "folder-pictures"),
        (dirs::audio_dir(), "folder-music"),
        (dirs::video_dir(), "folder-videos"),
        (dirs::desktop_dir(), "user-desktop"),
        (dirs::home_dir(), "user-home"),
    ];
    pairs
        .into_iter()
        .find(|(dir, _)| dir.as_deref() == Some(path))
        .map(|(_, icon)| icon)
}

/// A file's type by its extension, for the common cases (the theme's
/// generic icon covers the rest).
fn mime_of(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "jxl" => "image/jxl",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "xz" => "application/x-xz",
        "tar" => "application/x-tar",
        "rpm" => "application/x-rpm",
        "deb" => "application/vnd.debian.binary-package",
        "iso" => "application/x-cd-image",
        "txt" | "md" | "log" => "text/plain",
        "html" | "htm" => "text/html",
        "mp3" | "flac" | "ogg" | "wav" | "opus" => "audio/x-generic",
        "mp4" | "mkv" | "webm" | "avi" | "mov" => "video/x-generic",
        "odt" | "doc" | "docx" => "x-office-document",
        "ods" | "xls" | "xlsx" => "x-office-spreadsheet",
        "odp" | "ppt" | "pptx" => "x-office-presentation",
        "sh" => "application/x-shellscript",
        "appimage" => "application/x-executable",
        _ => return None,
    };
    Some(mime.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn xpm() {
        let text = r#"/* XPM */
static char * icon_xpm[] = {
"3 2 3 1",
". c None",
"r c #FF0000",
"g c #0000FFFF0000",
"r.g",
"grr"};"#;
        let img = super::decode_xpm(text).unwrap();
        assert_eq!(img.dimensions(), (3, 2));
        assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(img.get_pixel(1, 0).0, [0, 0, 0, 0]);
        assert_eq!(img.get_pixel(2, 0).0, [0, 255, 0, 255]);
        assert_eq!(img.get_pixel(0, 1).0, [0, 255, 0, 255]);
    }
}
