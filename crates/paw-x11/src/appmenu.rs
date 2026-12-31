//! Global menus of X11 apps: where a window says its menu bar is (its X
//! properties), and the interface to whoever reads such menus (on freedesktop
//! systems, over D-Bus: `paw_freedesktop::appmenu`).
//!
//! Apps tell where their menu is in one of three ways:
//! - GTK (`GtkApplication`): `_GTK_UNIQUE_BUS_NAME` and the object paths of
//!   its menus (`org.gtk.Menus`) and actions (`org.gtk.Actions`);
//! - KDE's Qt platform theme: `_KDE_NET_WM_APPMENU_SERVICE_NAME` and
//!   `_KDE_NET_WM_APPMENU_OBJECT_PATH` (a `com.canonical.dbusmenu` menu);
//! - Qt's own platform themes, Chromium, Electron, LibreOffice: no
//!   property; they register the window with `com.canonical.AppMenu.Registrar`,
//!   which the reader serves.

use paw_core::{MenuItem, MenuOpen};

/// What a window's X properties say about its menus.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuHints {
    /// A DBusMenu named by the window: bus name and object path.
    pub dbusmenu: Option<(String, String)>,
    /// GTK's exported menus.
    pub gtk: Option<GtkMenuHints>,
    /// Of a Wayland window: its process, and which of its windows it is.
    /// The registrar knows windows by numbers that mean nothing there.
    pub process: Option<(u32, usize)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GtkMenuHints {
    /// The app's unique bus name (`:1.42`).
    pub bus_name: String,
    /// `org.gtk.Menus` of the menu bar.
    pub menubar_path: Option<String>,
    /// `org.gtk.Menus` of the application menu (GNOME 3's app menu).
    pub app_menu_path: Option<String>,
    /// `org.gtk.Actions` of the `app.` actions.
    pub application_path: Option<String>,
    /// `org.gtk.Actions` of the `win.` actions.
    pub window_path: Option<String>,
}

/// Reads and runs apps' global menus. `window` is the app window's XID, or
/// a number of the backend's own (with `MenuHints::process`).
/// Called from the UI thread: implementations answer quickly or give up.
pub trait AppMenus: Send + Sync {
    /// Called once by the backend: `changed(window)` makes the shell read
    /// that window's menu again (it registered, or its menu changed). For
    /// a window registered under a number the backend does not know, that.
    fn watch(&self, changed: Box<dyn Fn(u32) + Send + Sync>);
    /// The menu bar's titles; empty when the window has no global menu.
    fn titles(&self, window: u32, hints: &MenuHints) -> Vec<String>;
    /// The `index`-th title's menu, up to date.
    fn items(&self, window: u32, hints: &MenuHints, index: usize) -> MenuOpen;
    /// Runs a command of the menus last read for `window`.
    fn invoke(&self, window: u32, command: u64);
    /// The whole menu bar, each title a submenu.
    fn all(&self, window: u32, hints: &MenuHints) -> Vec<MenuItem>;
}
