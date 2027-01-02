//! User configuration: `<config dir>/PawShell/config.toml`
//! (`%APPDATA%\PawShell\config.toml` on Windows, `~/.config/PawShell/config.toml` elsewhere).

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub menubar: MenuBarConfig,
    pub dock: DockConfig,
    /// The Apps window (see `catalog`).
    pub apps: crate::catalog::AppsConfig,
    pub desktop: DesktopConfig,
    pub pointer: PointerConfig,
    pub x11: X11Config,
    pub session: SessionConfig,
    pub windows: WindowsConfig,
    /// Keyboard shortcuts with Super (see `shortcuts`).
    pub shortcuts: crate::shortcuts::ShortcutsConfig,
    /// The widgets kept (see `widgets`): none yet: never any (the first
    /// run puts some there).
    #[serde(rename = "widget", skip_serializing_if = "Option::is_none")]
    pub widgets: Option<Vec<crate::widgets::Widget>>,
    /// Tray apps kept in Control Center (see `tray`): none yet: never
    /// any (the first run puts those that come with PawShell there).
    #[serde(rename = "tray", skip_serializing_if = "Option::is_none")]
    pub trays: Option<Vec<crate::tray::TrayCompanion>>,
}

/// Windows-only settings.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowsConfig {
    /// Host Windows' immersive shell in PawShell, which Microsoft Store
    /// (UWP) apps need to start. Only when PawShell is the shell and
    /// Explorer does not already provide it.
    pub immersive_shell: bool,
    /// Give Windows the background for Mica, its window material tinted by
    /// the wallpaper; without it Mica is plain grey. Only when PawShell is
    /// the shell: beside Explorer, that does it.
    pub mica: bool,
    /// Experimental. Keep native bars hidden after their first global presentation.
    pub hide_native_menu_bars: bool,
}

impl Default for WindowsConfig {
    fn default() -> Self {
        Self {
            immersive_shell: true,
            mica: true,
            hide_native_menu_bars: false,
        }
    }
}

/// The session chooser shown after signing in (`pawsession`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionConfig {
    /// Session started when the countdown runs out.
    pub default: SessionKind,
    /// Seconds before the default starts. 0 starts it at once without
    /// showing the chooser (hold Shift while signing in to see it anyway).
    pub timeout_secs: u32,
    /// Make the session picked last time the default.
    pub remember_last: bool,
    /// Programs never started at sign-in, whatever the system says (file
    /// names, as `steam.exe`). What does start is set the system's way
    /// (on Windows the Startup folder, `Run` keys, Task Manager's switch).
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "crate::tray::read_blocked"
    )]
    pub startup_blocked: Vec<String>,
    /// Start the programs launched at sign-in with a lowered priority, so
    /// they do not slow down what the user opens first; they get the normal
    /// priority back once they stop using the processor.
    pub startup_low_priority: bool,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            default: SessionKind::PawShell,
            timeout_secs: 3,
            remember_last: true,
            startup_blocked: Vec::new(),
            startup_low_priority: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionKind {
    PawShell,
    /// The platform's own shell (Explorer on Windows).
    Native,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MenuBarConfig {
    /// Height in logical pixels.
    pub height: f32,
    /// strftime-style format of the clock (jiff syntax).
    pub clock_format: String,
    /// Show the global menu of the focused application.
    pub global_menu: bool,
    /// Left-to-right order of the status items before the clock, by key
    /// (rearranged by dragging them in the menu bar). Built-in items are
    /// `pawshell:battery` (computers that have one), `pawshell:volume` and
    /// `pawshell:keyboard`; app icons use their
    /// executable, e.g. `everything.exe#1`. Items not listed go first.
    pub status_order: Vec<String>,
    /// The battery's charge in percent beside its icon.
    pub battery_percent: bool,
    /// Status items kept in Control Center instead of the menu bar (drag
    /// them onto its button, and back out of it).
    pub control_center: Vec<String>,
    /// Order of the small tiles in Control Center (Do Not Disturb,
    /// keyboard, and the app icons moved in), rearranged by dragging them.
    pub tile_order: Vec<String>,
    /// Sizes of tiles other than two cells by one, `[columns, rows]`
    /// (drag a tile's corner).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tile_sizes: BTreeMap<String, crate::tiles::TileSize>,
    /// Icons sharing one tile (drop one in the middle of another).
    #[serde(rename = "stack", skip_serializing_if = "Vec::is_empty")]
    pub stacks: Vec<crate::tiles::Stack>,
    /// The user's groups of status items (drop one on the plus shown while
    /// dragging).
    #[serde(rename = "group", skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<crate::tiles::Group>,
    /// Programs that come with PawShell whose tile was put in Control
    /// Center (see `tray::BUILT_IN`): once each, so one taken out stays out.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tiles_offered: Vec<String>,
    /// Show notification banners.
    pub notifications: bool,
}

impl Default for MenuBarConfig {
    fn default() -> Self {
        Self {
            height: 28.0,
            clock_format: "%a %-d %b  %H:%M".into(),
            global_menu: true,
            status_order: vec![
                "pawshell:battery".into(),
                "pawshell:volume".into(),
                "pawshell:keyboard".into(),
            ],
            battery_percent: false,
            control_center: Vec::new(),
            tile_order: Vec::new(),
            tile_sizes: BTreeMap::new(),
            stacks: Vec::new(),
            groups: Vec::new(),
            tiles_offered: Vec::new(),
            notifications: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct DockConfig {
    /// Icon size in logical pixels.
    pub icon_size: f32,
    /// Gap between the dock and the bottom screen edge.
    pub bottom_margin: f32,
    /// Show running apps that are not pinned.
    pub show_running: bool,
    /// Magnification: icons near the pointer grow to this many times their
    /// size (macOS' old dock). 1.0, the default, turns it off; try 1.6.
    pub magnification: f32,
    /// Blur what is under the dock (Windows only). Off, it is a plain
    /// tinted pane.
    pub blur: bool,
    /// Folders at the end of the dock; a click lists what is in them.
    pub folders: Vec<PathBuf>,
    /// The Trash at the very end of the dock.
    pub trash: bool,
    pub pinned: Vec<PinnedApp>,
}

impl Default for DockConfig {
    fn default() -> Self {
        Self {
            icon_size: 48.0,
            bottom_margin: 8.0,
            show_running: true,
            magnification: 1.0,
            blur: true,
            pinned: default_pins(),
            folders: dirs::download_dir().into_iter().collect(),
            trash: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PinnedApp {
    pub name: String,
    /// Executable path or name on PATH (Windows), or command (X11 hosts).
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Override how running windows are matched to this pin, e.g.
    /// `x11:firefox`. Derived from `command` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<PathBuf>,
    /// A widget in the dock (its id, as in `[[widget]]`), started by
    /// `command` and `args`; not an app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widget: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopConfig {
    pub show_files: bool,
    pub show_hidden_files: bool,
    /// Dot-prefixed names explicitly shown without renaming them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub visible_dotfiles: Vec<String>,
    pub hidden_categories: Vec<String>,
    /// Manual icon positions, in columns from the right and rows from the top.
    pub file_positions: BTreeMap<String, [u32; 2]>,
    /// Explicit wallpaper. When absent the platform wallpaper is followed.
    pub wallpaper: Option<PathBuf>,
    /// How the explicit wallpaper covers the display.
    pub wallpaper_fit: crate::WallpaperFit,
    /// Which picture of a dynamic wallpaper shows, the platform's own
    /// included. When absent, or not among what the file offers: what suits
    /// the file (its schedule, else light or dark as the system is).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wallpaper_mode: Option<crate::WallpaperMode>,
    /// Where the computer is, for wallpapers that follow the sun. Used here
    /// only, sent nowhere.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<crate::Location>,
    /// Freedesktop systems: the desktop environment whose settings PawShell
    /// follows where no standard says (background, font) and whose tools
    /// it opens. `auto`: the installed one whose session ran last.
    pub home: HomeDesktop,
}

/// The mouse pointer.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct PointerConfig {
    /// Shaking the mouse makes the cursor grow for a moment, to find it.
    pub shake_to_find: bool,
}

impl Default for PointerConfig {
    fn default() -> Self {
        Self {
            shake_to_find: true,
        }
    }
}

/// See [`DesktopConfig::home`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HomeDesktop {
    #[default]
    Auto,
    Kde,
    Gnome,
    /// None: PawShell's own defaults.
    None,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct X11Config {
    /// `auto`: connect when `$DISPLAY` is set. `on`/`off` force it.
    pub enabled: Toggle,
    /// Display to connect to; `$DISPLAY` when absent.
    pub display: Option<String>,
    /// Executables of X servers running on Windows (VcXsrv, Xming, Cygwin/X).
    /// Their native windows mirror X11 windows, so the Win32 backend skips
    /// them while the X11 backend is connected.
    pub server_processes: Vec<String>,
    /// PawShell's own X server (proof of concept): see [`XServer`].
    pub server: XServer,
    /// PawShell's session tells X apps (GTK above all) the look it follows
    /// through XSETTINGS: `auto` when no other manager (a desktop's own
    /// daemon) does, `on` taking over from one, `off` never.
    pub xsettings: Toggle,
}

impl Default for X11Config {
    fn default() -> Self {
        Self {
            enabled: Toggle::Auto,
            display: None,
            server_processes: vec!["vcxsrv.exe".into(), "xwin.exe".into(), "xming.exe".into()],
            // On Unix widgets and Control Center's tray apps get our
            // server, drawn by GPUI, whatever display there is; apps stay
            // where they are. Elsewhere there is usually no X display: ours
            // runs for everything.
            server: if cfg!(unix) {
                XServer::Widgets
            } else {
                XServer::Auto
            },
            xsettings: Toggle::Auto,
        }
    }
}

/// When PawShell's own X server runs, and for whom. Its windows are the
/// platform's (drawn by GPUI); with an X display there already (Unix,
/// experimental) the shell stays on that display and shows them there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum XServer {
    /// When there is no X display; then for every app started here. The
    /// default on Windows.
    Auto,
    /// Always, for every app started from PawShell.
    On,
    /// Always, for the widgets PawShell starts and the tray apps Control
    /// Center keeps running only (smoothed, drawn by GPUI); apps stay on
    /// the display there is. The default on Unix.
    Widgets,
    /// Never.
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Toggle {
    Auto,
    On,
    Off,
}

fn default_pins() -> Vec<PinnedApp> {
    let pin = |name: &str, command: &str| PinnedApp {
        name: name.into(),
        command: command.into(),
        args: Vec::new(),
        app_id: None,
        icon: None,
        widget: None,
    };
    if cfg!(windows) {
        vec![
            pin("Files", r"C:\Windows\explorer.exe"),
            pin("Terminal", "cmd.exe"),
            pin("Notepad", "notepad.exe"),
            pin("Task Manager", "taskmgr.exe"),
        ]
    } else {
        vec![pin("Terminal", "xterm")]
    }
}

impl Config {
    pub fn path() -> Option<PathBuf> {
        // Development: a file of its own, beside the user's shell.
        if let Some(path) = std::env::var_os("PAWSHELL_CONFIG") {
            return Some(path.into());
        }
        dirs::config_dir().map(|d| d.join("PawShell").join("config.toml"))
    }

    /// Loads the config, writing the defaults on first run so the user has
    /// something to edit.
    pub fn load_or_create() -> Config {
        let Some(path) = Self::path() else {
            return Config::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|err| {
                log::error!("{}: {err}; using defaults", path.display());
                Config::default()
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let config = Config::default();
                if let Err(err) = config.save() {
                    log::warn!("could not write default config: {err:#}");
                }
                config
            }
            Err(err) => {
                log::error!("{}: {err}; using defaults", path.display());
                Config::default()
            }
        }
    }

    /// Reads the config as it is on disk; an error when the file cannot
    /// be read or understood (so it is not overwritten with defaults).
    /// The defaults when there is no file yet.
    pub fn load() -> anyhow::Result<Config> {
        let path = Self::path().context("no config directory")?;
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("{}", path.display())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path().context("no config directory")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, toml::to_string_pretty(self)?)
            .with_context(|| format!("writing {}", path.display()))
    }

    /// Whether to start PawShell's own X server (see `X11Config::server`).
    pub fn x_server_wanted(&self) -> bool {
        match self.x11.server {
            XServer::On | XServer::Widgets => true,
            XServer::Off => false,
            XServer::Auto => !self.x11_wanted(),
        }
    }

    /// The native bar must stay available whenever the global bar is off.
    pub fn hide_native_menu_bars(&self) -> bool {
        self.windows.hide_native_menu_bars && self.menubar.global_menu
    }

    pub fn x11_wanted(&self) -> bool {
        match self.x11.enabled {
            Toggle::On => true,
            Toggle::Off => false,
            Toggle::Auto => self.x11.display.is_some() || std::env::var_os("DISPLAY").is_some(),
        }
    }
}

#[cfg(test)]
mod dock_tests {
    use super::*;

    #[test]
    fn native_menu_bars_are_opt_in() {
        let mut config: Config = toml::from_str("[windows]\nimmersive_shell = false").unwrap();
        assert!(!config.windows.hide_native_menu_bars);
        config.windows.hide_native_menu_bars = true;
        assert!(config.hide_native_menu_bars());
        config.menubar.global_menu = false;
        assert!(!config.hide_native_menu_bars());
        let saved = toml::to_string(&config).unwrap();
        assert!(
            toml::from_str::<Config>(&saved)
                .unwrap()
                .windows
                .hide_native_menu_bars
        );
    }

    #[test]
    fn x_server_modes() {
        let parse = |text: &str| toml::from_str::<X11Config>(text).unwrap().server;
        assert_eq!(parse("server = \"on\""), XServer::On);
        assert_eq!(parse("server = \"widgets\""), XServer::Widgets);
        let default = if cfg!(unix) {
            XServer::Widgets
        } else {
            XServer::Auto
        };
        assert_eq!(parse(""), default);
    }

    #[test]
    fn wallpaper_mode_round_trips() {
        let old: Config = toml::from_str("[desktop]\nwallpaper_fit = \"fit\"\n").unwrap();
        assert_eq!(old.desktop.wallpaper_mode, None);
        assert_eq!(old.desktop.location, None);
        assert!(!toml::to_string(&old).unwrap().contains("wallpaper_mode"));
        let text = "[desktop]\nwallpaper_mode = \"dynamic\"\n\
                    location = { latitude = 52.5, longitude = 13.4 }\n";
        let config: Config = toml::from_str(text).unwrap();
        let back: Config = toml::from_str(&toml::to_string_pretty(&config).unwrap()).unwrap();
        assert_eq!(
            back.desktop.wallpaper_mode,
            Some(crate::WallpaperMode::Dynamic)
        );
        assert_eq!(back.desktop.location.unwrap().longitude, 13.4);
    }

    #[test]
    fn shake_to_find_is_on_until_turned_off() {
        let old: Config = toml::from_str("[dock]\nicon_size = 48.0\n").unwrap();
        assert!(old.pointer.shake_to_find);
        let mut config = old;
        config.pointer.shake_to_find = false;
        let back: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert!(!back.pointer.shake_to_find);
    }

    #[test]
    fn folders_round_trip() {
        let mut config = Config::default();
        config.dock.folders = vec![PathBuf::from("C:/Users/x/Downloads")];
        config.dock.trash = false;
        let text = toml::to_string(&config).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.dock.folders, config.dock.folders);
        assert!(!back.dock.trash);
        // Older files have neither: the defaults fill in.
        let old: Config = toml::from_str("[dock]\nicon_size = 48.0\n").unwrap();
        assert!(old.dock.trash);
    }
}
