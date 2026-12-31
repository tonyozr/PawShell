use std::fmt;
use std::path::PathBuf;

/// Which windowing system a window lives in.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum BackendKind {
    Win32,
    X11,
    /// Our own compositor (`paw-wayland`).
    Wayland,
}

/// A window, unique across all backends.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct WindowId {
    pub backend: BackendKind,
    /// HWND on Win32, XID on X11, the compositor's number on Wayland.
    pub raw: u64,
}

impl fmt::Display for WindowId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}:{:#x}", self.backend, self.raw)
    }
}

/// Stable identity of an application. Windows with the same `AppId` are
/// grouped under one dock item.
///
/// * Win32: `win32:` + lowercased full path of the process image, or of the
///   program the window says it belongs to.
/// * Win32, an app inside another's program (an artifact installed from Claude):
///   `win32-app:` + its lowercased AppUserModelID.
/// * X11: `x11:` + lowercased `WM_CLASS` class part. Wayland: the same, of
///   the `app_id`, so that an app's pin holds in both sessions.
#[derive(Clone, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct AppId(pub String);

impl AppId {
    pub fn win32_exe(path: &str) -> Self {
        AppId(format!("win32:{}", path.to_lowercase()))
    }

    pub fn win32_app(id: &str) -> Self {
        AppId(format!("win32-app:{}", id.to_lowercase()))
    }

    /// Of [`Self::win32_app`]: its program is not what tells it.
    pub fn is_win32_app(&self) -> bool {
        self.0.starts_with("win32-app:")
    }

    pub fn x11_class(class: &str) -> Self {
        AppId(format!("x11:{}", class.to_lowercase()))
    }
}

/// A top-level application window as the shell sees it.
#[derive(Clone, PartialEq, Debug)]
pub struct WindowInfo {
    pub id: WindowId,
    pub app: AppId,
    /// Human readable application name ("Notepad", "Firefox").
    pub app_name: String,
    pub title: String,
    pub minimized: bool,
    /// On a virtual desktop that is not shown now.
    pub elsewhere: bool,
    /// The app's executable, when the backend knows it (on Windows not always
    /// the one whose process has the window).
    pub exe_path: Option<PathBuf>,
}

/// Everything a backend can tell the shell.
#[derive(Clone, Debug)]
pub enum ShellEvent {
    /// A new window appeared, or a known one changed (title, state...).
    WindowUpserted(WindowInfo),
    WindowRemoved(WindowId),
    /// The focused application window changed. `None` means focus went to
    /// something that is not an app window (the desktop, the shell itself).
    ActiveChanged {
        backend: BackendKind,
        window: Option<WindowId>,
    },
    /// The desktop wallpaper, colours or the platform's look (light/dark,
    /// accent) changed; re-read them.
    AppearanceChanged,
    /// System Do Not Disturb (Focus Assist / Quiet Hours, GNOME banners,
    /// Plasma `Inhibited`, …) flipped; the shell's own switch follows.
    DoNotDisturbChanged(bool),
    /// A status (tray / notification-area) icon appeared or changed.
    TrayUpserted(TrayIcon),
    TrayRemoved(u64),
    #[cfg(unix)]
    TrayMenu {
        id: u64,
        at: (i32, i32),
        items: Vec<crate::MenuItem>,
    },
    /// Something to tell the user: shown as a banner by the shell.
    Notification(Notification),
    /// A window asks to be looked at (it flashes in Windows' taskbar).
    /// Repeated for as long as it does.
    WindowAttention(WindowId),
    /// How far along a window's app is with something; `None`: done.
    WindowProgress(WindowId, Option<Progress>),
    /// A small picture on the app's icon: a count, a state. `None` takes it
    /// off.
    WindowBadge {
        window: WindowId,
        place: BadgePlace,
        icon: Option<crate::IconData>,
    },
    /// Buttons an app offers for its window outside of it (players: play,
    /// next; calls: mute), all of them each time. Pressed with
    /// [`crate::WindowBackend::press_button`].
    WindowButtons(WindowId, Vec<WindowButton>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowButton {
    pub id: u32,
    pub label: String,
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Progress {
    pub kind: ProgressKind,
    /// 0 to 1; means nothing while `Busy`.
    pub value: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProgressKind {
    /// Working, no telling how long.
    Busy,
    Normal,
    Paused,
    Failed,
}

/// Where a badge goes. An app may have one of each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BadgePlace {
    /// Small, in the icon's corner.
    Corner,
    /// As large as the icon and laid over it, clear but for what the app
    /// drew onto its own.
    OverIcon,
}

/// An icon an application put in the status area (Win32 notification
/// area; StatusNotifierItem / XEmbed on Unix).
#[derive(Clone, Debug)]
pub struct TrayIcon {
    pub id: u64,
    /// Survives restarts of the app and of the shell (its place in the
    /// menu bar is remembered by it): the app's executable plus the app's
    /// own id or GUID for the icon.
    pub key: String,
    /// Name of the app the icon belongs to.
    pub app: String,
    pub tooltip: String,
    pub icon: Option<crate::IconData>,
    /// How to start the app again (executable, then arguments), when the
    /// host knows it. Used when the icon is moved into Control Center.
    pub command: Option<Vec<String>>,
}

/// A notification, the same on every platform: the shell draws the banner.
/// Sources: Windows toasts and tray balloons; on Unix the freedesktop
/// notification service.
#[derive(Clone, Debug)]
pub struct Notification {
    /// Name of the app it comes from.
    pub app: String,
    pub title: String,
    pub body: String,
    pub icon: Option<crate::IconData>,
    /// What a click on the banner does.
    pub target: NotificationTarget,
    pub buttons: Vec<NotificationButton>,
}

/// A button of a notification that opens a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationButton {
    pub label: String,
    /// With its scheme (`https:`, or one of the app's own).
    pub link: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationTarget {
    None,
    /// A balloon of a status icon: the click goes back to its app.
    Tray(u64),
    /// Start or bring up an app (a launch target, as in the dock).
    Launch(String),
}

/// How a status icon was clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayClick {
    Primary,
    Secondary,
    Double,
}

/// An entry of the installed-applications list (Start menu on Windows,
/// `.desktop` files on Unix): a launchable item or a folder.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AppEntry {
    pub name: String,
    /// What to open; empty for folders.
    pub target: std::path::PathBuf,
    pub children: Vec<AppEntry>,
}

/// Sound output: the default device's volume and the devices to choose from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioState {
    /// 0.0 – 1.0.
    pub volume: f32,
    pub muted: bool,
    pub outputs: Vec<AudioOutput>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioOutput {
    pub id: String,
    pub name: String,
    pub default: bool,
}

/// What Control Center shows besides sound. `None`: not available here.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ControlsState {
    /// Wi-Fi radio on/off.
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
    /// Name of the network that reaches the internet (SSID, "Ethernet"...).
    pub network: Option<String>,
    pub now_playing: Option<NowPlaying>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NowPlaying {
    pub title: String,
    pub artist: String,
    /// The app playing it.
    pub app: String,
    pub playing: bool,
}

impl NowPlaying {
    /// Is the app called `name`, or run from `exe`, the one playing? Players
    /// name themselves as they like: after the app, its program, or the
    /// package it came in (a folder like `Microsoft.ZuneMusic_11.2_x64__8we`).
    pub fn is_from(&self, name: &str, exe: Option<&std::path::Path>) -> bool {
        let app = self.app.to_lowercase();
        if app.is_empty() {
            return false;
        }
        if name.to_lowercase() == app {
            return true;
        }
        let Some(exe) = exe else {
            return false;
        };
        let stem = exe.file_stem().map(|s| s.to_string_lossy().to_lowercase());
        stem.is_some_and(|s| s == app)
            || exe.components().any(|part| {
                let part = part.as_os_str().to_string_lossy().to_lowercase();
                part.split_once('_')
                    .is_some_and(|(package, _)| package.rsplit('.').next() == Some(app.as_str()))
            })
    }
}

#[cfg(test)]
mod now_playing_tests {
    use super::NowPlaying;
    use std::path::Path;

    #[test]
    fn finds_the_player() {
        let from = |app: &str, name: &str, exe: &str| {
            NowPlaying {
                title: "Song".into(),
                artist: String::new(),
                app: app.into(),
                playing: true,
            }
            .is_from(name, Some(Path::new(exe)))
        };
        assert!(from("Chrome", "Google Chrome", "C:/Chrome/chrome.exe"));
        assert!(from("Firefox", "Firefox", "/usr/lib/firefox-bin"));
        assert!(from(
            "ZuneMusic",
            "Media Player",
            "C:/WindowsApps/Microsoft.ZuneMusic_11.2_x64__8we/Microsoft.Media.Player.exe"
        ));
        assert!(!from("Chrome", "Notepad", "C:/Windows/notepad.exe"));
        assert!(!from("", "", "C:/Windows/notepad.exe"));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioKind {
    WiFi,
    Bluetooth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaCommand {
    PlayPause,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    FastForward,
    Rewind,
}
