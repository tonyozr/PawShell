//! KDE Plasma's store, when Plasma is the home desktop: the background
//! from Plasma's `plasma-org.kde.plasma.desktop-appletsrc` (its desktop
//! containments' `[Wallpaper]` groups), the font and colours from
//! `kdeglobals`, as System Settings writes them.
//!
//! Plasma's own tools do not write the background themselves: System
//! Settings' Wallpaper page, `plasma-apply-wallpaperimage` and the like
//! ask Plasma's shell over D-Bus (`org.kde.plasmashell`). Outside a Plasma
//! session nobody answers there, so PawShell does, the part about the
//! background, and writes what they ask for where Plasma would.
//!
//! A source for [`super`]: what the files do not hold is `None`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use paw_core::{Wallpaper, WallpaperFit};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Value};

use super::kconfig::KConfig;

const APPLETSRC: &str = "plasma-org.kde.plasma.desktop-appletsrc";
const IMAGE_PLUGIN: &str = "org.kde.image";
/// Plasma's default background (its Breeze look's), a wallpaper package.
const DEFAULT_IMAGE: &str = "Next";

fn config_file(name: &str) -> Option<PathBuf> {
    Some(dirs::config_dir()?.join(name))
}

fn kdeglobals() -> Option<KConfig> {
    KConfig::read(&config_file("kdeglobals")?)
}

/// `r,g,b` (KConfig's colours) → 0xRRGGBB; `#rrggbb` too.
fn color(value: &str) -> Option<u32> {
    let value = value.trim();
    if let Some(hex) = value.strip_prefix('#') {
        return u32::from_str_radix(hex.get(hex.len().checked_sub(6)?..)?, 16).ok();
    }
    let mut parts = value.split(',').map(|p| p.trim().parse::<u8>().ok());
    let (r, g, b) = (parts.next()??, parts.next()??, parts.next()??);
    Some((r as u32) << 16 | (g as u32) << 8 | b as u32)
}

/// Dark when the colour scheme's window background is.
pub(super) fn dark() -> Option<bool> {
    let background = color(&kdeglobals()?.get(&["Colors:Window"], "BackgroundNormal")?)?;
    let [_, r, g, b] = background.to_be_bytes();
    let luma = 0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64;
    Some(luma < 128.0)
}

/// The accent colour: the one the user chose, else the colour scheme's
/// selection colour (what Plasma accents with then).
pub(super) fn accent() -> Option<u32> {
    let globals = kdeglobals()?;
    globals
        .get(&["General"], "AccentColor")
        .or_else(|| globals.get(&["Colors:Selection"], "BackgroundNormal"))
        .and_then(|c| color(&c))
}

/// `font=Noto Sans,10,-1,5,…` (Qt's font description) → `Noto Sans`.
pub(super) fn ui_font() -> Option<String> {
    let font = kdeglobals()?.get(&["General"], "font")?;
    let family = font.split(',').next()?.trim();
    (!family.is_empty()).then(|| family.to_string())
}

/// The size of the interface font, in points (`font=Noto Sans,10,…`).
pub(super) fn ui_font_size() -> Option<f32> {
    kdeglobals()?
        .get(&["General"], "font")?
        .split(',')
        .nth(1)?
        .trim()
        .parse()
        .ok()
}

/// The title bars' and menus' colours: the colour scheme's window manager
/// colours (`[WM]`) and its window colours.
pub(super) fn frame_colors() -> Option<super::FrameColors> {
    let globals = kdeglobals()?;
    let get = |group: &str, key: &str| globals.get(&[group], key).and_then(|c| color(&c));
    Some(super::FrameColors {
        title: [
            get("WM", "activeBackground")?,
            get("WM", "inactiveBackground")?,
        ],
        text: [
            get("WM", "activeForeground")?,
            get("WM", "inactiveForeground")?,
        ],
        menu: get("Colors:Window", "BackgroundNormal")?,
        menu_text: get("Colors:Window", "ForegroundNormal")?,
    })
}

/// KWin's title bar buttons (`kwinrc`, `ButtonsOnLeft`/`ButtonsOnRight`:
/// a letter each), Breeze's defaults when not set.
pub(super) fn title_buttons() -> super::TitleButtons {
    use super::TitleButton::*;
    let kwinrc = config_file("kwinrc").and_then(|f| KConfig::read(&f));
    let get = |key: &str, default: &str| {
        kwinrc
            .as_ref()
            .and_then(|c| c.get(&["org.kde.kdecoration2"], key))
            .unwrap_or_else(|| default.into())
    };
    let side = |letters: String| {
        letters
            .chars()
            .filter_map(|letter| match letter {
                'M' => Some(Menu),
                'S' => Some(AllDesktops),
                'L' => Some(Shade),
                'I' => Some(Minimize),
                'A' => Some(Maximize),
                'X' => Some(Close),
                _ => None,
            })
            .collect()
    };
    super::TitleButtons {
        left: side(get("ButtonsOnLeft", "MS")),
        right: side(get("ButtonsOnRight", "HIAX")),
    }
}

/// Plasma's activity on screen now (its desktops are per activity).
fn current_activity() -> Option<String> {
    KConfig::read(&config_file("kactivitymanagerdrc")?)?
        .get(&["main"], "currentActivity")
        .filter(|a| !a.is_empty())
}

/// The ids of desktop containments (those with an activity; panels have
/// none), the one Plasma shows on `screen` first.
fn desktops(config: &KConfig, screen: Option<u32>) -> Vec<String> {
    let activity = current_activity();
    let mut found: Vec<(u8, String)> = config
        .groups()
        .filter(|path| path.len() == 2 && path[0] == "Containments")
        .filter_map(|path| {
            let group = [path[0].as_str(), path[1].as_str()];
            let of = config.get(&group, "activityId").filter(|a| !a.is_empty())?;
            let on = config
                .get(&group, "lastScreen")
                .and_then(|s| s.parse::<u32>().ok());
            // On the screen and of the activity first, then either.
            let rank = u8::from(screen.is_some() && on != screen)
                + u8::from(activity.is_some() && Some(&of) != activity.as_ref());
            Some((rank, path[1].clone()))
        })
        .collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().map(|(_, id)| id).collect()
}

/// The background of the first screen.
pub(super) fn wallpaper(dark: bool) -> Wallpaper {
    let config = config_file(APPLETSRC)
        .and_then(|f| KConfig::read(&f))
        .unwrap_or_default();
    let id = desktops(&config, Some(0)).into_iter().next();
    let plugin = id
        .as_deref()
        .and_then(|id| config.get(&["Containments", id], "wallpaperplugin"))
        .unwrap_or_else(|| IMAGE_PLUGIN.into());
    let general = |key: &str| {
        let id = id.as_deref()?;
        config.get(&["Containments", id, "Wallpaper", &plugin, "General"], key)
    };
    // The plugin's own colour, else Plasma's default, black.
    let color = general("Color").and_then(|c| color(&c)).unwrap_or(0);
    // Fill modes are Qt's Image.fillMode values.
    let fit = match general("FillMode").and_then(|m| m.parse::<u32>().ok()) {
        Some(0) => WallpaperFit::Stretch,
        Some(1) => WallpaperFit::Fit,
        Some(3..=5) => WallpaperFit::Tile,
        Some(6) => WallpaperFit::Center,
        _ => WallpaperFit::Fill,
    };
    // Other plugins (a slideshow, a colour, picture of the day): their
    // colour only, for now.
    let image = (plugin == IMAGE_PLUGIN)
        .then(|| general("Image").unwrap_or_else(|| DEFAULT_IMAGE.into()))
        .and_then(|image| picture(&image, dark));
    Wallpaper { image, fit, color }
}

/// `Image=`: a file (`file://` URL or path), or a wallpaper package (its
/// folder, or its name in `wallpapers/`), whose pictures come in sizes and,
/// some, in a dark variant.
fn picture(image: &str, dark: bool) -> Option<PathBuf> {
    let path = super::gnome::file_of_uri(image).or_else(|| {
        crate::data_dirs()
            .into_iter()
            .map(|dir| dir.join("wallpapers").join(image))
            .find(|dir| dir.is_dir())
    })?;
    if path.is_dir() {
        let contents = path.join("contents");
        let dirs = [
            dark.then(|| contents.join("images_dark")),
            Some(contents.join("images")),
        ];
        let file = dirs.into_iter().flatten().find_map(|dir| largest(&dir))?;
        return super::gnome::displayable(&file, dark);
    }
    super::gnome::displayable(&path, dark)
}

/// A package's picture for a 16:9 screen: named `<width>x<height>.<ext>`,
/// the shape nearest 16:9, the largest of those.
fn largest(dir: &Path) -> Option<PathBuf> {
    let size = |path: &Path| {
        let (w, h) = path.file_stem()?.to_str()?.split_once('x')?;
        Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?))
    };
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter_map(|p| size(&p).map(|s| (s, p)))
        .min_by_key(|((w, h), _)| {
            let shape = (*w as f64 / *h as f64 - 16.0 / 9.0).abs();
            ((shape * 1000.0) as u64, u64::MAX - *w as u64 * *h as u64)
        })
        .map(|(_, p)| p)
}

/// Calls `changed` (on a thread of its own) when Plasma's files change:
/// checked every two seconds, by modification time (as the Trash is).
pub(super) fn watch(changed: Arc<dyn Fn() + Send + Sync>) {
    let files: Vec<PathBuf> = [APPLETSRC, "kdeglobals", "kactivitymanagerdrc", "kwinrc"]
        .into_iter()
        .filter_map(config_file)
        .collect();
    let stamp = move || -> Vec<Option<SystemTime>> {
        files
            .iter()
            .map(|f| std::fs::metadata(f).and_then(|m| m.modified()).ok())
            .collect()
    };
    let spawned = std::thread::Builder::new()
        .name("paw-kde-watch".into())
        .spawn(move || {
            let mut last = stamp();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(2));
                let now = stamp();
                if now != last {
                    last = now;
                    changed();
                }
            }
        });
    if let Err(err) = spawned {
        log::warn!("KDE settings watch: {err}");
    }
}

/// System Settings' page for `page` (its KCM's name).
pub(super) fn settings_module(page: super::SettingsPage) -> Option<&'static str> {
    use super::SettingsPage::*;
    Some(match page {
        Main => return None,
        Background => "kcm_wallpaper",
        Sound => "kcm_pulseaudio",
        Network | WiFi => "kcm_networkmanagement",
        Bluetooth => "kcm_bluetooth",
    })
}

/// Sets the background plugin and its settings on the desktop
/// containments of `screen` (all of them when `None`), as Plasma's shell
/// does.
fn set_wallpaper(
    plugin: &str,
    group: &str,
    values: &[(String, String)],
    screen: Option<u32>,
) -> anyhow::Result<()> {
    let file = config_file(APPLETSRC).ok_or_else(|| anyhow::anyhow!("no config folder"))?;
    let mut config = KConfig::read(&file).unwrap_or_default();
    let mut ids = desktops(&config, screen);
    if screen.is_some() {
        ids.truncate(1);
    }
    anyhow::ensure!(!ids.is_empty(), "no Plasma desktop in {}", file.display());
    for id in &ids {
        config.set(&["Containments", id], "wallpaperplugin", plugin);
        for (key, value) in values {
            config.set(
                &["Containments", id, "Wallpaper", plugin, group],
                key,
                value,
            );
        }
    }
    config.write(&file)?;
    log::info!("background set: {plugin} {values:?} (desktops {ids:?})");
    Ok(())
}

/// What PawShell answers as Plasma's shell.
struct Shell {
    changed: Arc<dyn Fn() + Send + Sync>,
}

/// A D-Bus value as KConfig writes it.
fn text_of(value: &Value<'_>) -> Option<String> {
    Some(match value {
        Value::Str(s) => s.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::U8(n) => n.to_string(),
        Value::I16(n) => n.to_string(),
        Value::U16(n) => n.to_string(),
        Value::I32(n) => n.to_string(),
        Value::U32(n) => n.to_string(),
        Value::I64(n) => n.to_string(),
        Value::U64(n) => n.to_string(),
        Value::F64(n) => n.to_string(),
        Value::Value(inner) => return text_of(inner),
        _ => return None,
    })
}

#[zbus::interface(name = "org.kde.PlasmaShell")]
impl Shell {
    /// System Settings' Wallpaper page: the plugin and its `General`
    /// settings for one screen.
    #[zbus(name = "setWallpaper")]
    async fn set_wallpaper(
        &self,
        wallpaper_plugin: String,
        parameters: HashMap<String, OwnedValue>,
        screen_num: u32,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let values: Vec<(String, String)> = parameters
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), text_of(v)?)))
            .collect();
        set_wallpaper(&wallpaper_plugin, "General", &values, Some(screen_num))
            .map_err(|err| zbus::fdo::Error::Failed(format!("{err:#}")))?;
        (self.changed)();
        let _ = Self::wallpaper_changed(&emitter, screen_num).await;
        Ok(())
    }

    /// The background of one screen: its plugin's settings and the plugin.
    #[zbus(name = "wallpaper")]
    fn wallpaper(&self, screen_num: u32) -> HashMap<String, OwnedValue> {
        let config = config_file(APPLETSRC)
            .and_then(|f| KConfig::read(&f))
            .unwrap_or_default();
        let mut out = HashMap::new();
        let Some(id) = desktops(&config, Some(screen_num)).into_iter().next() else {
            return out;
        };
        let plugin = config
            .get(&["Containments", &id], "wallpaperplugin")
            .unwrap_or_else(|| IMAGE_PLUGIN.into());
        for (key, value) in config.entries(&["Containments", &id, "Wallpaper", &plugin, "General"])
        {
            if let Ok(value) = OwnedValue::try_from(Value::from(value)) {
                out.insert(key, value);
            }
        }
        if let Ok(value) = OwnedValue::try_from(Value::from(plugin)) {
            out.insert("wallpaperPlugin".into(), value);
        }
        out
    }

    /// Plasma's scripting, the part tools use to set the background
    /// (`plasma-apply-wallpaperimage`, wallpaper changers): for each
    /// desktop, `wallpaperPlugin`, `currentConfigGroup` and `writeConfig`.
    /// Anything else is not Plasma here, and says so.
    #[zbus(name = "evaluateScript")]
    async fn evaluate_script(
        &self,
        script: String,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let Some(set) = wallpaper_script(&script) else {
            return Err(zbus::fdo::Error::NotSupported(
                "PawShell answers Plasma's scripts that set the background only".into(),
            ));
        };
        set_wallpaper(&set.plugin, &set.group, &set.values, None)
            .map_err(|err| zbus::fdo::Error::Failed(format!("{err:#}")))?;
        (self.changed)();
        let _ = Self::wallpaper_changed(&emitter, 0).await;
        Ok(())
    }

    #[zbus(signal, name = "wallpaperChanged")]
    async fn wallpaper_changed(emitter: &SignalEmitter<'_>, screen_num: u32) -> zbus::Result<()>;
}

/// What a background-setting script sets.
#[derive(Debug, PartialEq)]
struct ScriptSet {
    plugin: String,
    group: String,
    values: Vec<(String, String)>,
}

/// Reads `d.wallpaperPlugin = '…'`, `d.currentConfigGroup = [… '…']` and
/// `d.writeConfig('Key', value)` out of a script that walks `desktops()`.
fn wallpaper_script(script: &str) -> Option<ScriptSet> {
    if !script.contains("desktops()") {
        return None;
    }
    let quoted = |s: &str| -> Option<String> {
        let s = s.trim();
        let quote = s.chars().next().filter(|c| *c == '\'' || *c == '"')?;
        let inner = &s[1..];
        Some(inner[..inner.find(quote)?].to_string())
    };
    let after = |marker: &str| script.find(marker).map(|at| &script[at + marker.len()..]);
    let plugin = after("wallpaperPlugin")
        .and_then(|s| quoted(s.trim_start().strip_prefix('=')?))
        .unwrap_or_else(|| IMAGE_PLUGIN.into());
    let group = after("currentConfigGroup")
        .and_then(|s| {
            let list = &s[s.find('[')? + 1..];
            let list = &list[..list.find(']')?];
            list.rsplit(',').next().and_then(quoted)
        })
        .unwrap_or_else(|| "General".into());
    let mut values = Vec::new();
    let mut rest = script;
    while let Some(at) = rest.find("writeConfig(") {
        rest = &rest[at + "writeConfig(".len()..];
        let Some(end) = rest.find(')') else { break };
        let call = &rest[..end];
        let Some((key, value)) = call.split_once(',') else {
            continue;
        };
        let Some(key) = quoted(key) else { continue };
        let value = quoted(value).unwrap_or_else(|| value.trim().to_string());
        values.push((key, value));
    }
    (!values.is_empty()).then_some(ScriptSet {
        plugin,
        group,
        values,
    })
}

/// Answers as Plasma's shell (`org.kde.plasmashell`) on the session bus,
/// on a thread of its own, unless Plasma's own shell (or anyone) already
/// does: then that one sets the background, and PawShell reads it.
pub(super) fn serve_shell(changed: Arc<dyn Fn() + Send + Sync>) {
    let spawned = std::thread::Builder::new()
        .name("paw-plasmashell".into())
        .spawn(move || {
            let connection = zbus::blocking::connection::Builder::session()
                .and_then(|b| b.serve_at("/PlasmaShell", Shell { changed }))
                .and_then(|b| {
                    b.name("org.kde.plasmashell")?
                        .replace_existing_names(false)
                        .allow_name_replacements(true)
                        .build()
                });
            match connection {
                Ok(connection) => {
                    log::info!("answering Plasma's tools for the background (org.kde.plasmashell)");
                    loop {
                        std::thread::park();
                        let _ = &connection;
                    }
                }
                Err(err) => {
                    log::info!("org.kde.plasmashell not taken (Plasma's shell runs?): {err}")
                }
            }
        });
    if let Err(err) = spawned {
        log::warn!("plasmashell thread: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors() {
        assert_eq!(color("61,174,233"), Some(0x3daee9));
        assert_eq!(color("#3daee9"), Some(0x3daee9));
        assert_eq!(color("nope"), None);
    }

    #[test]
    fn apply_wallpaperimage_script() {
        // What plasma-apply-wallpaperimage sends.
        let script = "var allDesktops = desktops();\
            for (var key in desktops()) { var d = desktops()[key];\
            d.wallpaperPlugin = 'org.kde.image';\
            d.currentConfigGroup = ['Wallpaper', 'org.kde.image', 'General'];\
            d.writeConfig('Image', 'file:///home/u/p.png');\
            d.writeConfig('FillMode', 1); }";
        assert_eq!(
            wallpaper_script(script),
            Some(ScriptSet {
                plugin: "org.kde.image".into(),
                group: "General".into(),
                values: vec![
                    ("Image".into(), "file:///home/u/p.png".into()),
                    ("FillMode".into(), "1".into()),
                ],
            })
        );
        assert_eq!(wallpaper_script("print(1)"), None);
    }

    #[test]
    fn package_picture_nearest_16_9() {
        let dir = std::env::temp_dir().join(format!("paw-kde-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "1440x2960.png",
            "5120x2880.png",
            "1920x1080.png",
            "7680x2160.png",
        ] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        assert_eq!(largest(&dir), Some(dir.join("5120x2880.png")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
