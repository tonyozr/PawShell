//! PawShell core: the platform-independent vocabulary of the shell.
//!
//! The UI (`paw-shell`) never talks to Win32 or X11 directly. It consumes
//! [`ShellEvent`]s that backends push into a channel, and sends commands back
//! through the [`WindowBackend`] trait. Several backends run at once: on
//! Windows the Win32 backend and, when an X server is reachable, the X11
//! backend feed the same dock, so X11 apps sit next to native ones.

pub mod activity;
pub mod appearance;
pub mod backend;
pub mod catalog;
pub mod config;
#[cfg(any(target_os = "linux", test))]
pub mod dot_hidden;
pub mod gestures;
pub mod icon;
pub mod launch;
pub mod media_keys;
pub mod menu;
pub mod model;
pub mod power;
pub mod shortcuts;
pub mod tiles;
pub mod tray;
pub mod usage;
pub mod wallpaper;
pub mod widgets;

pub use appearance::Appearance;
pub use backend::{EventSender, WindowBackend};
pub use icon::IconData;
pub use menu::{AppInfo, MenuExtras, MenuIcon, MenuItem, MenuItemKind, MenuOpen, MenuSearchEntry};
pub use model::*;
pub use tray::{BuiltInTray, THEME_DEMO, TrayCompanion, TrayCompanionsFile};
pub use wallpaper::{
    Location, ReducedPicture, Wallpaper, WallpaperFit, WallpaperMode, WallpaperVersion,
};
