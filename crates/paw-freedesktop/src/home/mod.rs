//! What PawShell follows on a freedesktop system, and from where: the one
//! place that knows of desktops' own stores (docs/DESKTOP-SETTINGS.md).
//! Everything else takes the resolved values from here.
//!
//! Each value comes from the most encompassing source that has one: the
//! freedesktop standard (the XDG portal's `org.freedesktop.appearance`),
//! then the store of the user's *home desktop* (the desktop environment
//! they work in: [`home`]), then PawShell's defaults. A source that says
//! "no preference" does not answer. The tools PawShell opens to change a
//! value are the home desktop's, so what is changed there is what PawShell
//! shows.

mod desktops;
mod gnome;
mod kconfig;
mod kde;
mod portal;

use std::sync::{Arc, OnceLock};

use paw_core::appearance::DEFAULT_ACCENT;
use paw_core::config::HomeDesktop;
use paw_core::{Appearance, Wallpaper, WallpaperFit};

pub use desktops::{Desktop, Home};

static HOME: OnceLock<Home> = OnceLock::new();

/// Chooses the home desktop as `setting` (`desktop.home`) says. Once, at
/// start, before anything is read; later calls change nothing.
pub fn configure(setting: HomeDesktop) {
    let _ = HOME.get_or_init(|| choose(setting));
}

fn choose(setting: HomeDesktop) -> Home {
    let home = match desktops::Places::of_user() {
        Some(places) => desktops::choose(setting, &places),
        None => Home {
            desktop: None,
            reason: "no home folder".into(),
        },
    };
    match home.desktop {
        Some(desktop) => log::info!("home desktop: {} ({})", desktop.name(), home.reason),
        None => log::info!("home desktop: none ({})", home.reason),
    }
    home
}

/// The user's home desktop, and why.
pub fn home() -> &'static Home {
    HOME.get_or_init(|| choose(HomeDesktop::Auto))
}

fn desktop() -> Option<Desktop> {
    home().desktop
}

/// Light or dark, the accent colour, high contrast.
///
/// With Plasma as home, its colour scheme comes first, before the portal:
/// the portal's answer is a backend's reading of the same files, and
/// outside a Plasma session KDE's backend does not follow a changed scheme
/// (it keeps the old `color-scheme`), nor does GTK's know of it. Elsewhere
/// the portal first, the standard.
pub fn appearance() -> Appearance {
    let store_dark = || match desktop()? {
        Desktop::Gnome => gnome::dark(),
        Desktop::Kde => kde::dark(),
    };
    let store_accent = || match desktop()? {
        Desktop::Gnome => gnome::accent(),
        Desktop::Kde => kde::accent(),
    };
    let store_contrast = || match desktop()? {
        Desktop::Gnome => gnome::high_contrast(),
        Desktop::Kde => None,
    };
    let (dark, accent) = if desktop() == Some(Desktop::Kde) {
        (
            store_dark().or_else(portal::dark),
            store_accent().or_else(portal::accent),
        )
    } else {
        (
            portal::dark().or_else(store_dark),
            portal::accent().or_else(store_accent),
        )
    };
    Appearance {
        dark,
        accent: accent.unwrap_or(DEFAULT_ACCENT),
        // No freedesktop setting for it.
        transparency: true,
        high_contrast: portal::high_contrast()
            .or_else(store_contrast)
            .unwrap_or(false),
    }
}

/// The desktop background: the home desktop's, else a plain colour.
pub fn wallpaper() -> Wallpaper {
    let dark = appearance().dark == Some(true);
    match desktop() {
        Some(Desktop::Gnome) => gnome::wallpaper(dark),
        Some(Desktop::Kde) => kde::wallpaper(dark),
        None => Wallpaper {
            image: None,
            fit: WallpaperFit::Fill,
            color: 0x2d3440,
        },
    }
}

/// The family of the interface font: the home desktop's, else
/// fontconfig's `sans-serif` (its default, not a choice of the user's).
pub fn ui_font() -> Option<String> {
    let store = match desktop() {
        Some(Desktop::Gnome) => gnome::ui_font(),
        Some(Desktop::Kde) => kde::ui_font(),
        None => None,
    };
    store
        .or_else(|| crate::output("fc-match", &["-f", "%{family[0]}", "sans-serif"]))
        .filter(|family| !family.is_empty())
}

/// What window frames look like (the window manager's title bars, its
/// menus and window switcher), as the home desktop has them.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowLook {
    pub dark: bool,
    pub accent: u32,
    /// The title bars' font: family and size in points.
    pub font: Option<(String, f32)>,
    pub buttons: TitleButtons,
    /// The home desktop's frame colours; none: PawShell's own.
    pub colors: Option<FrameColors>,
}

/// Title bar and menu colours, 0xRRGGBB: active, then inactive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameColors {
    pub title: [u32; 2],
    pub text: [u32; 2],
    pub menu: u32,
    pub menu_text: u32,
}

/// The buttons left and right of a window's title.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TitleButtons {
    pub left: Vec<TitleButton>,
    pub right: Vec<TitleButton>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitleButton {
    /// The window menu (the window's icon).
    Menu,
    Minimize,
    Maximize,
    Close,
    Shade,
    AllDesktops,
}

/// Window frames as the home desktop has them; without one, minimize,
/// maximize and close on the right.
pub fn window_look() -> WindowLook {
    use TitleButton::*;
    let appearance = appearance();
    let (size, buttons, colors) = match desktop() {
        Some(Desktop::Gnome) => (gnome::ui_font_size(), gnome::title_buttons(), None),
        Some(Desktop::Kde) => (
            kde::ui_font_size(),
            Some(kde::title_buttons()),
            kde::frame_colors(),
        ),
        None => (None, None, None),
    };
    WindowLook {
        dark: appearance.dark == Some(true),
        accent: appearance.accent,
        font: ui_font().map(|family| (family, size.unwrap_or(10.0))),
        buttons: buttons.unwrap_or(TitleButtons {
            left: Vec::new(),
            right: vec![Minimize, Maximize, Close],
        }),
        colors,
    }
}

/// Calls `changed` (on threads of their own) whenever a value above may
/// have changed: the portal answered or changed, or the home desktop's
/// store did. With Plasma as home, also answers Plasma's tools that set
/// the background, where Plasma's shell does not run.
pub fn watch(changed: impl Fn() + Send + Sync + 'static) {
    let changed: Arc<dyn Fn() + Send + Sync> = Arc::new(changed);
    portal::start(&[portal::APPEARANCE], changed.clone());
    match desktop() {
        Some(Desktop::Gnome) => gnome::watch(changed),
        Some(Desktop::Kde) => {
            kde::serve_shell(changed.clone());
            kde::watch(changed);
        }
        None => {}
    }
}

/// A page of the settings app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsPage {
    Main,
    Background,
    Sound,
    Network,
    WiFi,
    Bluetooth,
}

/// The settings app to open at `page`, as a command: the home desktop's
/// (at the page where it has one), else the first one installed.
pub fn settings_app(page: SettingsPage) -> Option<Vec<String>> {
    let command = |program: &str, page: Option<&str>| {
        crate::on_path(program).then(|| {
            std::iter::once(program)
                .chain(page)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
    };
    let gnome = || command("gnome-control-center", gnome::settings_panel(page));
    let kde = || {
        let module = kde::settings_module(page).filter(|m| kcm_installed(m));
        command("systemsettings", module)
    };
    let others = || {
        [
            "xfce4-settings-manager",
            "mate-control-center",
            "lxqt-config",
        ]
        .into_iter()
        .find_map(|program| command(program, None))
    };
    match desktop() {
        Some(Desktop::Kde) => kde().or_else(gnome).or_else(others),
        _ => gnome().or_else(kde).or_else(others),
    }
}

/// Whether System Settings has a module (a plugin in Qt's plugin folders).
fn kcm_installed(module: &str) -> bool {
    let file = format!("plasma/kcms/systemsettings/{module}.so");
    [
        "/usr/local/lib/qt6/plugins",
        "/usr/lib/qt6/plugins",
        "/usr/lib64/qt6/plugins",
        "/usr/lib/x86_64-linux-gnu/qt6/plugins",
        "/usr/lib/aarch64-linux-gnu/qt6/plugins",
    ]
    .iter()
    .any(|dir| std::path::Path::new(dir).join(&file).is_file())
}
