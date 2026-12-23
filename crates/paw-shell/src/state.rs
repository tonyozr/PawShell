//! The shell's model: windows reported by all backends, grouped into apps
//! and merged with the user's pinned apps. Views observe this entity.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Context, RenderImage, SharedString};
use paw_core::config::{Config, MenuBarConfig, PinnedApp};
use paw_core::tiles::{Group, Place};
use paw_core::{AppId, BackendKind, IconData, ShellEvent, WindowBackend, WindowId, WindowInfo};

use crate::platform::{self, PinMatch};

/// Icon size requested from the platform, in physical pixels. Larger than
/// the dock icon so it stays crisp on HiDPI screens.
const ICON_FETCH_SIZE: u32 = 128;

#[derive(Default, Clone)]
pub struct Backends {
    pub win32: Option<Arc<dyn WindowBackend>>,
    pub x11: Option<Arc<dyn WindowBackend>>,
}

impl Backends {
    pub fn get(&self, kind: BackendKind) -> Option<&Arc<dyn WindowBackend>> {
        match kind {
            BackendKind::Win32 => self.win32.as_ref(),
            BackendKind::X11 => self.x11.as_ref(),
        }
    }
}

enum IconSlot {
    Loading,
    Ready(Arc<RenderImage>),
    /// Nothing found; `true` if a running window was tried too.
    Missing(bool),
    /// Nothing found from a running window yet, tried this many times: a
    /// window just opened may not tell yet (a Store app's frame before its
    /// app is in it), so it is tried again a few times: `due` once the
    /// wait is over.
    Retrying {
        tries: u8,
        due: bool,
    },
}

/// How often, and how far apart, a running window's missing icon is tried.
const ICON_TRIES: u8 = 5;
const ICON_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(2);

/// The shell's own icons a group can have; the first is the plain one.
pub const GROUP_ICONS: [&str; 11] = [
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
];

/// What a group shows in the menu bar.
#[derive(Clone)]
pub enum GroupIcon {
    Svg(&'static str),
    Image(Arc<RenderImage>),
}

/// A picture, or the icon of any other file.
fn group_picture(path: &std::path::Path) -> Option<IconData> {
    const SIZE: u32 = 64;
    let Ok(picture) = image::open(path) else {
        return platform::file_icon(path, SIZE);
    };
    let picture = picture.thumbnail(SIZE, SIZE).into_rgba8();
    let (width, height) = picture.dimensions();
    let mut bgra = picture.into_raw();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(IconData {
        width,
        height,
        bgra,
    })
}

/// One icon in the dock.
#[derive(Clone)]
pub struct DockItem {
    pub app: AppId,
    /// A widget kept in the dock (its id), not an app.
    pub widget: Option<String>,
    pub name: SharedString,
    pub pin: Option<usize>,
    pub windows: Vec<WindowId>,
    pub active: bool,
    pub icon: Option<Arc<RenderImage>>,
}

/// What an app told of a window, or of all an app's windows together.
#[derive(Clone, Default)]
pub struct WindowMarks {
    /// It asks for attention.
    pub attention: bool,
    /// When it last began to: its icon hops from then.
    pub called: Option<Instant>,
    /// When it last did.
    flashed: Option<Instant>,
    pub progress: Option<paw_core::Progress>,
    pub corner: Option<Arc<RenderImage>>,
    pub over_icon: Option<Arc<RenderImage>>,
}

/// Quiet for this long, a window that asks for attention again hops again.
const CALL_AGAIN: Duration = Duration::from_secs(4);

pub struct ShellState {
    pub config: Config,
    pub backends: Backends,
    pins: Vec<PinMatch>,
    windows: HashMap<WindowId, WindowInfo>,
    /// Windows in the order they first appeared (dock order of running apps).
    order: Vec<WindowId>,
    active: Option<WindowId>,
    /// What the apps told of their windows, for the dock.
    marks: HashMap<WindowId, WindowMarks>,
    /// Buttons the apps offer for their windows, for the dock's menus.
    buttons: HashMap<WindowId, Vec<paw_core::WindowButton>>,
    /// Most recently focused window of each app.
    last_focused: HashMap<AppId, WindowId>,
    icons: HashMap<AppId, IconSlot>,
    /// Global menu of the active window.
    pub menu_titles: Vec<SharedString>,
    /// What the backend found about the active app besides its menu bar
    /// (window menu commands, jump list, version), read in the background.
    pub menu_extras: Option<(WindowId, Arc<paw_core::MenuExtras>)>,
    /// What the desktop shows, and its picture decoded (with its size in
    /// pixels) once read.
    /// The common background (the primary display's), which the menu bar
    /// and the glass follow.
    pub wallpaper: paw_core::Wallpaper,
    /// Backgrounds of displays (by platform display id) that have their
    /// own; the others show the common one.
    monitor_wallpapers: HashMap<String, paw_core::Wallpaper>,
    /// Displays the desktops are on, by platform display id.
    monitors: Vec<String>,
    /// Decoded pictures (and their size in pixels), by file and its
    /// modification time; `None` while being read or if unreadable.
    wallpaper_images: HashMap<WallpaperVersion, Option<WallpaperImage>>,
    /// The common picture the glass and menu bar colours were taken from.
    wallpaper_sampled: Option<WallpaperVersion>,
    pub desktop_color: u32,
    /// Luminance of the wallpaper where the menu bar is: the top strip of
    /// the picture, else the colour.
    wallpaper_luminance: f32,
    /// What lies under the menu bar is bright: use dark text. What the
    /// desktop composites there counts, the wallpaper and our X server's
    /// desktop windows over it (`tone_menubar`).
    pub bright_menubar: bool,
    /// Status (tray) icons, in order of appearance.
    pub tray: Vec<TrayItem>,
    /// Pictures of groups, by `Group::icon`; `None` while being read, or
    /// when there is none.
    group_icons: HashMap<String, Option<Arc<RenderImage>>>,
    /// A tray icon is held over the dock's Trash: it lights up.
    pub trash_lit: bool,
    /// Desktop windows of our own X server's clients, bottom to top:
    /// laid over the wallpaper, under the menu bar (`xdesktop`).
    pub x_desktop: Vec<u32>,
}

#[derive(Clone)]
pub struct TrayItem {
    pub id: u64,
    /// Stable key, for the remembered order (see `TrayIcon::key`).
    pub key: SharedString,
    /// The app's name and the icon's tooltip (its tile in Control Center).
    pub app: SharedString,
    pub tooltip: SharedString,
    pub icon: Option<Arc<RenderImage>>,
    /// The icon toned down, shown until the pointer is over it.
    pub muted: Option<Arc<RenderImage>>,
    /// How to start the app again, when the tray host knew it.
    pub command: Option<Vec<String>>,
}

impl ShellState {
    pub fn new(config: Config, backends: Backends, cx: &mut Context<Self>) -> Self {
        let mut state = ShellState {
            pins: config.dock.pinned.iter().map(platform::pin_match).collect(),
            config,
            backends,
            windows: HashMap::new(),
            marks: HashMap::new(),
            buttons: HashMap::new(),
            order: Vec::new(),
            active: None,
            last_focused: HashMap::new(),
            icons: HashMap::new(),
            menu_titles: Vec::new(),
            menu_extras: None,
            wallpaper: paw_core::Wallpaper::default(),
            monitor_wallpapers: HashMap::new(),
            monitors: Vec::new(),
            wallpaper_images: HashMap::new(),
            wallpaper_sampled: None,
            desktop_color: 0,
            tray: Vec::new(),
            group_icons: HashMap::new(),
            trash_lit: false,
            x_desktop: Vec::new(),
            wallpaper_luminance: 0.,
            bright_menubar: false,
        };
        state.reload_appearance(cx);
        state.load_group_icons(cx);
        state.ensure_icons(cx);
        state
    }

    pub fn apply(&mut self, event: ShellEvent, cx: &mut Context<Self>) {
        match event {
            ShellEvent::WindowUpserted(info) => {
                let id = info.id;
                if !self.windows.contains_key(&id) {
                    self.order.push(id);
                }
                self.windows.insert(id, info);
                if self.active == Some(id) {
                    self.refresh_menu(cx);
                }
            }
            ShellEvent::WindowRemoved(id) => {
                #[cfg(windows)]
                if id.backend == BackendKind::Win32 {
                    paw_win32::detached_menu::forget(id.raw);
                }
                self.marks.remove(&id);
                self.buttons.remove(&id);
                if let Some(info) = self.windows.remove(&id) {
                    self.order.retain(|w| *w != id);
                    if self.last_focused.get(&info.app) == Some(&id) {
                        self.last_focused.remove(&info.app);
                    }
                }
                if self.active == Some(id) {
                    self.active = None;
                    self.refresh_menu(cx);
                }
            }
            ShellEvent::ActiveChanged { backend, window } => {
                match window {
                    Some(id) => {
                        self.active = Some(id);
                        if let Some(marks) = self.marks.get_mut(&id) {
                            marks.attention = false;
                            marks.called = None;
                            marks.flashed = None;
                        }
                    }
                    // Only the backend that owned focus may clear it: with
                    // two backends, one reports "none of mine" when focus
                    // moves to the other.
                    None if self.active.is_some_and(|a| a.backend == backend) => self.active = None,
                    None => {}
                }
                if let Some(info) = self.active.and_then(|id| self.windows.get(&id)) {
                    self.last_focused.insert(info.app.clone(), info.id);
                }
                self.refresh_menu(cx);
            }
            ShellEvent::AppearanceChanged => {
                self.reload_appearance(cx);
                platform::publish_xsettings();
                platform::style_window_manager(true);
                // Also sent when the X screen changes size: the desktop
                // fits it when drawn, and the dock places itself again.
                cx.refresh_windows();
            }
            ShellEvent::DoNotDisturbChanged(on) => {
                crate::notify::apply_system(on);
            }
            ShellEvent::TrayUpserted(icon) => {
                let item = TrayItem {
                    id: icon.id,
                    key: format!("tray:{}", icon.key).into(),
                    app: icon.app.into(),
                    tooltip: icon.tooltip.into(),
                    muted: icon
                        .icon
                        .clone()
                        .map(crate::theme::mute_icon)
                        .and_then(paw_ui::render_image),
                    icon: icon.icon.and_then(paw_ui::render_image),
                    command: icon.command,
                };
                // An icon already kept in a panel: refresh how to
                // start it if we learned a command.
                if self.is_kept(&item.key) {
                    let starts = self.config.menubar.starts_with_shell(&item.key);
                    crate::companions::remember_live(cx, &item, starts);
                }
                match self.tray.iter_mut().find(|t| t.id == item.id) {
                    Some(existing) => *existing = item,
                    None => self.tray.push(item),
                }
            }
            #[cfg(unix)]
            ShellEvent::TrayMenu {
                id,
                at: (x, y),
                items,
            } => {
                cx.defer(move |cx| {
                    use crate::menu::{self, Placement};
                    menu::close_all(cx);
                    menu::open(
                        items,
                        Placement::Below(gpui::point(gpui::px(x as f32), gpui::px(y as f32))),
                        move |command, _| paw_freedesktop::tray::select(id, command),
                        |_| {},
                        cx,
                    );
                });
            }
            ShellEvent::WindowAttention(id) => {
                if self.active != Some(id)
                    && let Some(marks) = self.marks_of(id)
                {
                    let now = Instant::now();
                    let again = marks
                        .flashed
                        .is_none_or(|t| now.duration_since(t) > CALL_AGAIN);
                    marks.flashed = Some(now);
                    marks.attention = true;
                    // Not to be disturbed: marked, but still.
                    if again && !crate::notify::do_not_disturb() {
                        marks.called = Some(now);
                    }
                }
            }
            ShellEvent::WindowProgress(id, progress) => {
                if let Some(marks) = self.marks_of(id) {
                    marks.progress = progress;
                }
            }
            ShellEvent::WindowBadge {
                window,
                place,
                icon,
            } => {
                if let Some(marks) = self.marks_of(window) {
                    let image = icon.and_then(paw_ui::render_image);
                    match place {
                        paw_core::BadgePlace::Corner => marks.corner = image,
                        paw_core::BadgePlace::OverIcon => marks.over_icon = image,
                    }
                }
            }
            ShellEvent::WindowButtons(id, buttons) => {
                if buttons.is_empty() {
                    self.buttons.remove(&id);
                } else if self.windows.contains_key(&id) {
                    self.buttons.insert(id, buttons);
                }
            }
            ShellEvent::TrayRemoved(id) => self.tray.retain(|t| t.id != id),
            ShellEvent::Notification(notification) => {
                // Opening windows is not for the middle of an entity update.
                cx.defer(move |cx| crate::notify::show(notification, cx));
            }
        }
        self.ensure_icons(cx);
        cx.notify();
    }

    /// A desktop is on the display `monitor`: it may have a background of
    /// its own.
    pub fn add_monitor(&mut self, monitor: String, cx: &mut Context<Self>) {
        if !self.monitors.contains(&monitor) {
            self.monitors.push(monitor);
            self.reload_appearance(cx);
        }
    }

    /// The background of a display, and its picture once decoded.
    pub fn wallpaper_for(
        &self,
        monitor: Option<&str>,
    ) -> (&paw_core::Wallpaper, Option<WallpaperImage>) {
        let wallpaper = monitor
            .and_then(|m| self.monitor_wallpapers.get(m))
            .unwrap_or(&self.wallpaper);
        let image = wallpaper
            .version()
            .and_then(|v| self.wallpaper_images.get(&v).cloned().flatten());
        (wallpaper, image)
    }

    /// Tells the platform what is shown where: after a change of either.
    pub fn share_wallpapers(&self) {
        let mica = self.config.windows.mica;
        platform::share_wallpapers(|m| mica.then(|| self.wallpaper_for(Some(m)).0.clone()));
    }

    fn reload_appearance(&mut self, cx: &mut Context<Self>) {
        // Light or dark, accent colour: every window redraws with them.
        if crate::theme::set_appearance(&platform::system_appearance()) {
            cx.refresh_windows();
        }
        let explicit = self.config.desktop.wallpaper.clone();
        let fit = self.config.desktop.wallpaper_fit;
        let pick = |system: paw_core::Wallpaper| match &explicit {
            Some(image) => paw_core::Wallpaper {
                image: Some(image.clone()),
                fit,
                color: system.color,
            },
            None => system,
        };
        self.wallpaper = pick(platform::system_wallpaper(None));
        self.monitor_wallpapers = self
            .monitors
            .iter()
            .map(|m| (m.clone(), pick(platform::system_wallpaper(Some(m)))))
            .filter(|(_, w)| *w != self.wallpaper)
            .collect();
        self.share_wallpapers();
        self.desktop_color = self.wallpaper.color;
        let color = self.desktop_color;

        // Decode the pictures shown now; forget the others.
        let wanted: Vec<WallpaperVersion> = std::iter::once(&self.wallpaper)
            .chain(self.monitor_wallpapers.values())
            .filter_map(|w| w.version())
            .collect();
        self.wallpaper_images.retain(|v, _| wanted.contains(v));
        for version in &wanted {
            if self.wallpaper_images.contains_key(version) {
                continue;
            }
            self.wallpaper_images.insert(version.clone(), None);
            let version = version.clone();
            cx.spawn(async move |this, cx| {
                let path = version.0.clone();
                let image = cx
                    .background_spawn(async move {
                        image::open(&path)
                            .map_err(|err| {
                                log::warn!("reading wallpaper {}: {err}", path.display())
                            })
                            .ok()
                            .and_then(full_image)
                    })
                    .await;
                let _ = this.update(cx, |state, cx| {
                    if let Some(slot) = state.wallpaper_images.get_mut(&version) {
                        *slot = image;
                        cx.notify();
                    }
                });
            })
            .detach();
        }

        // The menu bar has no backdrop of its own: its text colour follows
        // what lies under it, the top strip of the common picture. Menus
        // and panels get a blurred copy of it as their glass.
        let common = self.wallpaper.version();
        if common != self.wallpaper_sampled || common.is_none() {
            self.wallpaper_sampled = common.clone();
            self.wallpaper_luminance = luminance_of_color(color);
            self.tone_menubar(cx);
            crate::frost::set(None, color);
            if let Some((path, _)) = common.clone() {
                cx.spawn(async move |this, cx| {
                    let sampled = cx
                        .background_spawn(async move {
                            let image = image::open(&path).ok()?;
                            Some((top_strip_luminance(&image), crate::frost::prepare(&image)))
                        })
                        .await;
                    let _ = this.update(cx, |state, cx| {
                        // A newer picture may have been chosen meanwhile.
                        if state.wallpaper_sampled != common {
                            return;
                        }
                        if let Some((luminance, frost)) = sampled {
                            crate::frost::set(paw_ui::render_image(frost), color);
                            if let Some(luminance) = luminance {
                                state.wallpaper_luminance = luminance;
                                state.tone_menubar(cx);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    /// Our X server's desktop windows now, bottom to top. Called on every
    /// change to them, a redraw too: the desktop paints them again.
    pub fn set_x_desktop(&mut self, ids: Vec<u32>, cx: &mut Context<Self>) {
        self.x_desktop = ids;
        self.tone_menubar(cx);
        cx.notify();
    }

    /// Light or dark menu bar text, by what lies under the bar on the
    /// primary display: the wallpaper, and the desktop windows laid over
    /// it there, measured where the bar is.
    fn tone_menubar(&mut self, cx: &gpui::App) {
        let under = match cx.primary_display() {
            Some(display) if !self.x_desktop.is_empty() => {
                let b = display.bounds();
                let strip = (
                    f32::from(b.origin.x) as i32,
                    f32::from(b.origin.y) as i32,
                    f32::from(b.size.width).max(1.) as u32,
                    self.config.menubar.height.max(1.) as u32,
                );
                crate::xdesktop::luminance_under(&self.x_desktop, self.wallpaper_luminance, strip)
            }
            _ => self.wallpaper_luminance,
        };
        self.bright_menubar = under > BRIGHT;
    }

    /// Sorts status items by the remembered order: unknown keys first (in
    /// their current order), then the listed ones.
    pub fn sort_status<T>(&self, items: &mut [T], key: impl Fn(&T) -> &str) {
        let order = &self.config.menubar.status_order;
        items.sort_by_key(|item| {
            order
                .iter()
                .position(|k| k == key(item))
                .map_or(0, |i| i + 1)
        });
    }

    /// Moves the status item `key` to just before `before` (or to the end)
    /// and remembers that, given every status item currently shown.
    pub fn move_status(&mut self, key: &str, before: Option<&str>, shown: &[String]) {
        let order = reorder(&self.config.menubar.status_order, shown, key, before);
        self.config.menubar.status_order = order.clone();
        // Write it into the file as it is now (it may have been edited).
        let mut on_disk = Config::load_or_create();
        on_disk.menubar.status_order = order;
        if let Err(err) = on_disk.save() {
            log::warn!("saving the status item order: {err:#}");
        }
    }

    /// Sorts Control Center tiles by the remembered order; tiles not
    /// listed keep their place after the listed ones.
    pub fn sort_tiles<T>(&self, items: &mut [T], key: impl Fn(&T) -> &str) {
        let order = &self.config.menubar.tile_order;
        items.sort_by_key(|item| {
            order
                .iter()
                .position(|k| k == key(item))
                .unwrap_or(usize::MAX)
        });
    }

    /// Is it kept in a panel (Control Center or a group), not in the menu
    /// bar? Such tray apps are remembered (`[[tray]]`).
    pub fn is_kept(&self, key: &str) -> bool {
        self.config.menubar.place(key) != Place::MenuBar
    }

    /// Changes where status items are and how their tiles look, here and
    /// in the file as it is now (it may have been edited).
    pub fn edit_items(&mut self, edit: impl FnOnce(&mut MenuBarConfig), cx: &mut Context<Self>) {
        edit(&mut self.config.menubar);
        self.load_group_icons(cx);
        cx.notify();
        let mut on_disk = match Config::load() {
            Ok(config) => config,
            Err(err) => {
                log::error!("{err:#}; status items not saved");
                return;
            }
        };
        let now = &self.config.menubar;
        let menubar = &mut on_disk.menubar;
        menubar.control_center = now.control_center.clone();
        menubar.status_order = now.status_order.clone();
        menubar.tile_order = now.tile_order.clone();
        menubar.tile_sizes = now.tile_sizes.clone();
        menubar.stacks = now.stacks.clone();
        menubar.groups = now.groups.clone();
        if let Err(err) = on_disk.save() {
            log::warn!("saving status items: {err:#}");
        }
    }

    /// Moves a status item to Control Center, a group or the menu bar; a
    /// stack's key moves every item in it.
    pub fn put_item(&mut self, key: &str, place: &Place, cx: &mut Context<Self>) {
        let items = self.config.menubar.on_tile(key);
        self.edit_items(
            |m| {
                for item in &items {
                    m.put(item, place);
                }
            },
            cx,
        );
        self.follow_companions(&items, cx);
    }

    /// Makes a group of a status item, left of the others.
    pub fn new_group(&mut self, key: &str, shown: &[String], cx: &mut Context<Self>) {
        let shown = shown.to_vec();
        self.edit_items(
            |m| {
                if let Some(id) = m.new_group(key) {
                    let first = shown.iter().find(|k| *k != key).cloned();
                    m.status_order = reorder(&m.status_order, &shown, &id, first.as_deref());
                }
            },
            cx,
        );
        self.follow_companions(&[key.to_string()], cx);
    }

    /// Takes a group apart: its items go back to the menu bar.
    pub fn ungroup(&mut self, id: &str, cx: &mut Context<Self>) {
        let mut items = Vec::new();
        self.edit_items(|m| items = m.ungroup(id), cx);
        self.follow_companions(&items, cx);
    }

    /// Remembers how to start tray apps now kept in a panel, and forgets
    /// those back in the menu bar.
    fn follow_companions(&self, keys: &[String], cx: &mut Context<Self>) {
        for key in keys {
            if !self.is_kept(key) {
                crate::companions::forget(cx, key);
            } else if let Some(item) = self.tray.iter().find(|t| t.key.as_ref() == key) {
                let starts = self.config.menubar.starts_with_shell(key);
                crate::companions::remember_live(cx, item, starts);
            }
        }
    }

    /// What a group shows in the menu bar.
    pub fn group_icon(&self, group: &Group) -> GroupIcon {
        if let Some(name) = GROUP_ICONS.iter().find(|n| **n == group.icon) {
            return GroupIcon::Svg(paw_ui::status_icon(name));
        }
        match self.group_icons.get(&group.icon) {
            Some(Some(image)) => GroupIcon::Image(image.clone()),
            _ => GroupIcon::Svg(paw_ui::status_icon(GROUP_ICONS[0])),
        }
    }

    /// Reads the pictures groups have for icons, those not read yet.
    fn load_group_icons(&mut self, cx: &mut Context<Self>) {
        for group in &self.config.menubar.groups {
            let icon = group.icon.clone();
            if icon.is_empty()
                || GROUP_ICONS.contains(&icon.as_str())
                || self.group_icons.contains_key(&icon)
            {
                continue;
            }
            self.group_icons.insert(icon.clone(), None);
            cx.spawn(async move |this, cx| {
                let path = PathBuf::from(&icon);
                let image = cx
                    .background_spawn(async move { group_picture(&path) })
                    .await
                    .and_then(paw_ui::render_image);
                let _ = this.update(cx, |state, cx| {
                    state.group_icons.insert(icon, image);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    #[cfg(windows)]
    pub fn native_menus_enabled(&self) -> bool {
        self.config.hide_native_menu_bars() && self.config.menubar.height > 4.
    }

    #[cfg(windows)]
    pub fn native_menu_target(&self) -> Option<u64> {
        let id = self.active_window()?.id;
        (id.backend == BackendKind::Win32
            && !self.menu_titles.is_empty()
            && self.active_app_name().is_some())
        .then_some(id.raw)
    }

    fn refresh_menu(&mut self, cx: &mut Context<Self>) {
        self.menu_titles = match self.active {
            Some(id) if self.config.menubar.global_menu => self
                .backends
                .get(id.backend)
                .map(|b| b.menu_titles(id).into_iter().map(Into::into).collect())
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        #[cfg(windows)]
        if !self.native_menus_enabled() {
            paw_win32::detached_menu::restore_all();
        } else if let Some(id) = self.active
            && id.backend == BackendKind::Win32
            && self.native_menu_target().is_none()
        {
            paw_win32::detached_menu::forget(id.raw);
        }
        // The extras of a newly focused window, read off the UI thread.
        let Some(id) = self.active else {
            self.menu_extras = None;
            return;
        };
        if self.menu_extras.as_ref().is_some_and(|(w, _)| *w == id) {
            return;
        }
        self.menu_extras = None;
        let Some(backend) = self.backends.get(id.backend).cloned() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let extras = cx
                .background_spawn(async move { backend.menu_extras(id) })
                .await;
            let _ = this.update(cx, |state, cx| {
                if state.active == Some(id) {
                    state.menu_extras = Some((id, Arc::new(extras)));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn window_info(&self, id: WindowId) -> Option<&WindowInfo> {
        self.windows.get(&id)
    }

    /// Windows of every app but the active one.
    pub fn other_apps_windows(&self) -> Vec<WindowId> {
        let active = self.active_window().map(|w| w.app.clone());
        self.order
            .iter()
            .filter(|id| {
                self.windows
                    .get(id)
                    .is_some_and(|w| Some(&w.app) != active.as_ref())
            })
            .copied()
            .collect()
    }

    /// Every minimized window.
    /// Whether any app window is on the screen (not minimized).
    pub fn windows_shown(&self) -> bool {
        self.windows.values().any(|w| !w.minimized)
    }

    pub fn minimized_windows(&self) -> Vec<WindowId> {
        self.order
            .iter()
            .filter(|id| self.windows.get(id).is_some_and(|w| w.minimized))
            .copied()
            .collect()
    }

    pub fn active_window(&self) -> Option<&WindowInfo> {
        self.active.and_then(|id| self.windows.get(&id))
    }

    /// Name of the focused application, as shown in bold in the menu bar.
    pub fn active_app_name(&self) -> Option<SharedString> {
        let info = self.active_window()?;
        let name = self
            .pin_of(info)
            .map(|i| self.config.dock.pinned[i].name.clone())
            .unwrap_or_else(|| info.app_name.clone());
        Some(name.into())
    }

    fn pin_of(&self, info: &WindowInfo) -> Option<usize> {
        let exe_name = info
            .exe_path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_lowercase());
        self.pins.iter().position(|pin| {
            pin.app == info.app || (pin.exe_name.is_some() && pin.exe_name == exe_name)
        })
    }

    pub fn dock_items(&self) -> Vec<DockItem> {
        let active_app = self.active_window().map(|w| w.app.clone());
        let mut items: Vec<DockItem> = self
            .config
            .dock
            .pinned
            .iter()
            .zip(&self.pins)
            .enumerate()
            .map(|(i, (pin, matcher))| DockItem {
                app: matcher.app.clone(),
                widget: pin.widget.clone(),
                name: pin.name.clone().into(),
                pin: Some(i),
                windows: Vec::new(),
                active: false,
                icon: None,
            })
            .collect();

        let mut running: Vec<DockItem> = Vec::new();
        for id in &self.order {
            let Some(info) = self.windows.get(id) else {
                continue;
            };
            let item = match self.pin_of(info) {
                Some(i) => &mut items[i],
                None if !self.config.dock.show_running => continue,
                None => match running.iter().position(|it| it.app == info.app) {
                    Some(i) => &mut running[i],
                    None => {
                        running.push(DockItem {
                            app: info.app.clone(),
                            widget: None,
                            name: info.app_name.clone().into(),
                            pin: None,
                            windows: Vec::new(),
                            active: false,
                            icon: None,
                        });
                        running.last_mut().unwrap()
                    }
                },
            };
            item.windows.push(*id);
            if active_app.as_ref() == Some(&info.app) {
                item.active = true;
            }
        }
        items.extend(running);
        for item in &mut items {
            if let Some(IconSlot::Ready(image)) = self.icons.get(&item.app) {
                item.icon = Some(image.clone());
            }
        }
        items
    }

    /// A window's marks, to change them; none for one the dock has not.
    fn marks_of(&mut self, id: WindowId) -> Option<&mut WindowMarks> {
        self.windows
            .contains_key(&id)
            .then(|| self.marks.entry(id).or_default())
    }

    /// The marks of an app's windows together: the latest call, the first
    /// badge, the gravest progress.
    pub fn marks(&self, windows: &[WindowId]) -> WindowMarks {
        let mut all = WindowMarks::default();
        for marks in windows.iter().filter_map(|id| self.marks.get(id)) {
            all.attention |= marks.attention;
            all.called = all.called.max(marks.called);
            if let Some(progress) = marks.progress
                && all.progress.is_none_or(|p| progress.kind > p.kind)
            {
                all.progress = Some(progress);
            }
            all.corner = all.corner.or_else(|| marks.corner.clone());
            all.over_icon = all.over_icon.or_else(|| marks.over_icon.clone());
        }
        all
    }

    /// The buttons the app offers for a window.
    pub fn window_buttons(&self, window: WindowId) -> &[paw_core::WindowButton] {
        self.buttons.get(&window).map_or(&[], |b| b)
    }

    pub fn press_window_button(&self, window: WindowId, button: u32) {
        if let Some(backend) = self.backends.get(window.backend) {
            backend.press_button(window, button);
        }
    }

    /// Starts loading icons the dock needs but does not have yet.
    fn ensure_icons(&mut self, cx: &mut Context<Self>) {
        for item in self.dock_items() {
            if item.widget.is_some() {
                continue;
            }
            let has_windows = !item.windows.is_empty();
            let tries = match self.icons.get(&item.app) {
                None => 0,
                // A pin that was not running may have a window icon now.
                Some(IconSlot::Missing(false)) if has_windows => 0,
                Some(IconSlot::Retrying { tries, due: true }) if has_windows => *tries,
                Some(_) => continue,
            };
            let pin = item.pin.map(|i| self.config.dock.pinned[i].clone());
            let first_window = item.windows.first().copied();
            let backend = first_window.and_then(|w| self.backends.get(w.backend).cloned());
            if pin.is_none() && backend.is_none() {
                continue;
            }
            let info = first_window.and_then(|w| self.windows.get(&w).cloned());
            self.icons.insert(item.app.clone(), IconSlot::Loading);
            let key = item.app.clone();
            cx.spawn(async move |this, cx| {
                let icon = cx
                    .background_spawn(async move { load_icon(pin, backend, first_window, info) })
                    .await;
                let slot = match icon.and_then(paw_ui::render_image) {
                    Some(image) => IconSlot::Ready(image),
                    None if first_window.is_some() && tries + 1 < ICON_TRIES => {
                        IconSlot::Retrying {
                            tries: tries + 1,
                            due: false,
                        }
                    }
                    None => {
                        log::info!("no icon for {}", key.0);
                        IconSlot::Missing(first_window.is_some())
                    }
                };
                let retry = matches!(slot, IconSlot::Retrying { .. });
                let _ = this.update(cx, |state, cx| {
                    state.icons.insert(key.clone(), slot);
                    cx.notify();
                });
                if retry {
                    cx.background_executor().timer(ICON_RETRY_AFTER).await;
                    let _ = this.update(cx, |state, cx| {
                        if let Some(IconSlot::Retrying { due, .. }) = state.icons.get_mut(&key) {
                            *due = true;
                        }
                        state.ensure_icons(cx);
                    });
                }
            })
            .detach();
        }
    }

    // ----- commands -------------------------------------------------------

    /// Dock click: focus the app (its most recent window), or launch it.
    pub fn activate_item(&mut self, item: &DockItem) {
        if item.windows.is_empty() {
            if let Some(i) = item.pin {
                self.launch_pin(i);
            }
            return;
        }
        // Already in front: cycle through the app's windows.
        let target = match self.active {
            Some(active) if item.windows.contains(&active) && item.windows.len() > 1 => {
                let pos = item.windows.iter().position(|w| *w == active).unwrap_or(0);
                item.windows[(pos + 1) % item.windows.len()]
            }
            _ => self
                .last_focused
                .get(&item.app)
                .copied()
                .filter(|w| item.windows.contains(w))
                .unwrap_or(item.windows[0]),
        };
        self.activate_window(target);
    }

    pub fn activate_window(&self, id: WindowId) {
        if let Some(backend) = self.backends.get(id.backend) {
            backend.activate(id);
        }
    }

    /// Opens files with a dock item's app: its pinned command (with the
    /// files after its own arguments) or the program of its windows.
    pub fn open_files_with(&self, item: &DockItem, files: &[PathBuf]) {
        let files: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
        if let Some(pin) = item.pin.and_then(|i| self.config.dock.pinned.get(i)) {
            if platform::is_shell_target(&pin.command) {
                // A packaged app: hand the files to it the system's way.
                for file in &files {
                    platform::open_path(std::path::Path::new(file));
                }
                return;
            }
            let mut args = pin.args.clone();
            args.extend(files);
            platform::launch(&pin.command, &args);
            return;
        }
        let exe = item
            .windows
            .iter()
            .find_map(|id| self.windows.get(id).and_then(|w| w.exe_path.clone()));
        if let Some(exe) = exe {
            platform::launch(&exe.display().to_string(), &files);
        }
    }

    pub fn launch_pin(&self, index: usize) {
        let Some(pin) = self.config.dock.pinned.get(index) else {
            return;
        };
        // A widget: the shell's widgets start it.
        if pin.widget.is_some() {
            return;
        }
        // Pinned from a window: started as its app's entry says, not as the
        // program found running (`gjs-console` alone starts nothing).
        if pin.args.is_empty()
            && let Some(app) = pin.app_id.clone()
            && let Some(entry) = platform::x11_app_entry(
                &AppId(app),
                platform::executable_path(&pin.command).as_deref(),
            )
        {
            platform::launch(&entry.to_string_lossy(), &[]);
            return;
        }
        platform::launch(&pin.command, &pin.args);
    }

    /// The program a dock item starts, and its arguments: its pin's, else
    /// its first window's.
    pub fn program_of(&self, item: &DockItem) -> Option<(PathBuf, Vec<String>)> {
        if let Some(pin) = item.pin.and_then(|i| self.config.dock.pinned.get(i))
            && let Some(exe) = platform::executable_path(&pin.command)
        {
            return Some((exe, pin.args.clone()));
        }
        let (id, info) = item
            .windows
            .iter()
            .find_map(|id| Some((id, self.windows.get(id)?)))?;
        let exe = info.exe_path.clone()?;
        let args = match id.backend {
            BackendKind::Win32 => platform::relaunch_args(id.raw, &exe),
            _ => Vec::new(),
        };
        Some((exe, args))
    }

    /// Whether a program is kept from starting at sign-in by the shell.
    pub fn login_blocked(&self, exe: &std::path::Path) -> bool {
        let name = platform::program_name(exe);
        self.config
            .session
            .startup_blocked
            .iter()
            .any(|b| b.eq_ignore_ascii_case(&name))
    }

    /// Keeps a program (by its file name) from starting at sign-in, or
    /// lets it again. Kept from it, a program in the tray quits now.
    pub fn set_login_blocked(&mut self, name: &str, blocked: bool, cx: &mut Context<Self>) {
        let name = name.to_lowercase();
        let update = |list: &mut Vec<String>| {
            list.retain(|b| !b.eq_ignore_ascii_case(&name));
            if blocked {
                list.push(name.clone());
            }
        };
        update(&mut self.config.session.startup_blocked);
        let mut on_disk = Config::load_or_create();
        update(&mut on_disk.session.startup_blocked);
        if let Err(err) = on_disk.save() {
            log::error!("saving programs kept from sign-in: {err:#}");
        }
        log::info!(
            "{name}: {} at sign-in",
            if blocked {
                "never started"
            } else {
                "may start"
            }
        );
        if blocked {
            let prefix = format!("{name}#");
            let mut quit: Vec<u64> = self
                .tray
                .iter()
                .filter(|t| t.key.to_lowercase().starts_with(&prefix))
                .map(|t| t.id)
                .collect();
            // One app, one quit (it may have several icons).
            quit.truncate(1);
            for id in quit {
                platform::quit_tray_app(id);
            }
        }
        cx.notify();
    }

    pub fn window_title(&self, id: WindowId) -> Option<&str> {
        self.windows.get(&id).map(|w| w.title.as_str())
    }

    pub fn close_windows(&self, windows: &[WindowId]) {
        for id in windows {
            if let Some(backend) = self.backends.get(id.backend) {
                backend.close(*id);
            }
        }
    }

    /// Ends the programs of these windows at once (each program once).
    pub fn force_quit_windows(&self, windows: &[WindowId]) {
        let mut seen = std::collections::HashSet::new();
        for id in windows {
            let exe = self.windows.get(id).and_then(|w| w.exe_path.clone());
            if exe.is_some() && !seen.insert(exe) {
                continue;
            }
            if let Some(backend) = self.backends.get(id.backend) {
                backend.force_quit(*id);
            }
        }
    }

    /// Has any of these windows' programs stopped answering?
    pub fn any_hung(&self, windows: &[WindowId]) -> bool {
        windows.iter().any(|id| {
            self.backends
                .get(id.backend)
                .is_some_and(|b| b.is_hung(*id))
        })
    }

    pub fn minimize_windows(&self, windows: &[WindowId]) {
        for id in windows {
            if let Some(backend) = self.backends.get(id.backend) {
                backend.minimize(*id);
            }
        }
    }

    pub fn toggle_pin(&mut self, item: &DockItem, cx: &mut Context<Self>) {
        match item.pin {
            Some(i) => self.unpin(i, cx),
            None => {
                let at = self.config.dock.pinned.len();
                self.pin_item_at(item, at, cx);
            }
        }
    }

    /// A pin for a running, unpinned item: its first window's program.
    fn pin_for_item(&self, item: &DockItem) -> Option<PinnedApp> {
        let info = item.windows.first().and_then(|id| self.windows.get(id))?;
        Some(match (&info.exe_path, info.id.backend) {
            (Some(exe), BackendKind::Win32) => PinnedApp {
                name: info.app_name.clone(),
                command: exe.to_string_lossy().into_owned(),
                args: platform::relaunch_args(info.id.raw, exe),
                app_id: None,
                icon: None,
                widget: None,
            },
            // X11 apps are matched by WM_CLASS, which need not be the
            // command name.
            _ => PinnedApp {
                name: info.app_name.clone(),
                command: platform::x11_app_entry(&info.app, info.exe_path.as_deref())
                    .or_else(|| info.exe_path.clone())
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| info.app_name.to_lowercase()),
                args: Vec::new(),
                app_id: Some(info.app.0.clone()),
                icon: None,
                widget: None,
            },
        })
    }

    /// Pins a running app at `index` among the pins; its dock key.
    pub fn pin_item_at(
        &mut self,
        item: &DockItem,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Option<AppId> {
        let pin = self.pin_for_item(item)?;
        Some(self.insert_pin(pin, index, cx))
    }

    /// Pins an app from the Apps window (`target`: what it opens) at
    /// `index`; its dock key. Already pinned: moves it there.
    pub fn pin_entry(
        &mut self,
        name: &str,
        target: &std::path::Path,
        index: usize,
        cx: &mut Context<Self>,
    ) -> AppId {
        let pin = PinnedApp {
            name: name.to_string(),
            command: target.to_string_lossy().into_owned(),
            args: Vec::new(),
            app_id: None,
            icon: None,
            widget: None,
        };
        let matcher = platform::pin_match(&pin);
        if let Some(from) = self.pins.iter().position(|p| p.app == matcher.app) {
            self.move_pin(from, index, cx);
            return matcher.app;
        }
        self.insert_pin(pin, index, cx)
    }

    fn insert_pin(&mut self, pin: PinnedApp, index: usize, cx: &mut Context<Self>) -> AppId {
        let index = index.min(self.pins.len());
        let matcher = platform::pin_match(&pin);
        let app = matcher.app.clone();
        self.pins.insert(index, matcher);
        self.config.dock.pinned.insert(index, pin);
        self.pins_changed(cx);
        app
    }

    /// Moves the pin at `from` to `to` (an index in the list without it).
    pub fn move_pin(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from >= self.pins.len() {
            return;
        }
        let pin = self.config.dock.pinned.remove(from);
        let matcher = self.pins.remove(from);
        let to = to.min(self.pins.len());
        self.config.dock.pinned.insert(to, pin);
        self.pins.insert(to, matcher);
        self.pins_changed(cx);
    }

    /// The dock's entry for a widget, if it is in the dock.
    pub fn widget_pin(&self, id: &str) -> Option<(usize, &PinnedApp)> {
        self.config
            .dock
            .pinned
            .iter()
            .enumerate()
            .find(|(_, p)| p.widget.as_deref() == Some(id))
    }

    /// Puts a widget in the dock at `index` (among the dock's entries), or
    /// moves it there: an entry like an app's, saying it is a widget and
    /// how it starts.
    pub fn pin_widget_at(
        &mut self,
        id: &str,
        name: &str,
        command: &[String],
        index: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some((from, _)) = self.widget_pin(id) {
            return self.move_pin(from, index, cx);
        }
        let (program, args) = command
            .split_first()
            .map_or((String::new(), Vec::new()), |(p, a)| {
                (p.clone(), a.to_vec())
            });
        let pin = PinnedApp {
            name: name.to_string(),
            command: program,
            args,
            app_id: None,
            icon: None,
            widget: Some(id.to_string()),
        };
        self.insert_pin(pin, index, cx);
    }

    /// Takes a widget's entry out of the dock.
    pub fn unpin_widget(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some((index, _)) = self.widget_pin(id) {
            self.unpin(index, cx);
        }
    }

    /// The widgets the dock has entries for.
    pub fn pinned_widgets(&self) -> Vec<String> {
        self.config
            .dock
            .pinned
            .iter()
            .filter_map(|p| p.widget.clone())
            .collect()
    }

    pub fn unpin(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.pins.len() {
            return;
        }
        self.config.dock.pinned.remove(index);
        self.pins.remove(index);
        self.pins_changed(cx);
    }

    /// Adds a folder to the end of the dock (once).
    pub fn add_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.config.dock.folders.contains(&path) {
            return;
        }
        self.config.dock.folders.push(path);
        self.folders_changed(cx);
    }

    pub fn remove_folder(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        self.config.dock.folders.retain(|f| f != path);
        self.folders_changed(cx);
    }

    /// Shows or hides the Trash.
    pub fn set_trash(&mut self, shown: bool, cx: &mut Context<Self>) {
        self.config.dock.trash = shown;
        let mut on_disk = Config::load_or_create();
        on_disk.dock.trash = shown;
        if let Err(err) = on_disk.save() {
            log::error!("saving the dock: {err:#}");
        }
        cx.notify();
    }

    fn folders_changed(&mut self, cx: &mut Context<Self>) {
        let mut on_disk = Config::load_or_create();
        on_disk.dock.folders = self.config.dock.folders.clone();
        if let Err(err) = on_disk.save() {
            log::error!("saving dock folders: {err:#}");
        }
        cx.notify();
    }

    fn pins_changed(&mut self, cx: &mut Context<Self>) {
        // Into the file as it is now (it may have been edited).
        let mut on_disk = Config::load_or_create();
        on_disk.dock.pinned = self.config.dock.pinned.clone();
        if let Err(err) = on_disk.save() {
            log::error!("saving pinned apps: {err:#}");
        }
        self.icons
            .retain(|_, slot| matches!(slot, IconSlot::Ready(_)));
        self.ensure_icons(cx);
        cx.notify();
    }

    /// Takes settings changed in the Settings window (already saved):
    /// lighter than a reload, the pins and their icons stay.
    pub fn set_config(&mut self, config: Config, cx: &mut Context<Self>) {
        let desktop_changed = self.config.desktop.wallpaper != config.desktop.wallpaper
            || self.config.desktop.wallpaper_fit != config.desktop.wallpaper_fit;
        let mica_changed = self.config.windows.mica != config.windows.mica;
        self.config = config;
        if desktop_changed {
            self.reload_appearance(cx);
        } else if mica_changed {
            self.share_wallpapers();
        }
        self.refresh_menu(cx);
        cx.notify();
        cx.refresh_windows();
    }

    pub fn reload_config(&mut self, cx: &mut Context<Self>) {
        self.config = Config::load_or_create();
        crate::companions::reload(cx);
        self.group_icons.clear();
        self.load_group_icons(cx);
        self.pins = self
            .config
            .dock
            .pinned
            .iter()
            .map(platform::pin_match)
            .collect();
        self.icons.clear();
        self.reload_appearance(cx);
        self.refresh_menu(cx);
        self.ensure_icons(cx);
        cx.notify();
    }
}

fn load_icon(
    pin: Option<PinnedApp>,
    backend: Option<Arc<dyn WindowBackend>>,
    window: Option<WindowId>,
    info: Option<WindowInfo>,
) -> Option<IconData> {
    let from_pin = pin.and_then(|pin| {
        let path = pin
            .icon
            .clone()
            .or_else(|| {
                // The shell draws Apps folder entries' icons itself.
                platform::is_shell_target(&pin.command).then(|| PathBuf::from(&pin.command))
            })
            // Pinned from a window: its app's entry, as its windows are
            // matched (the program run need not be the entry's: Chrome's
            // `chrome`, an app run by `gjs-console`).
            .or_else(|| {
                let app = paw_core::AppId(pin.app_id.clone()?);
                let exe = platform::executable_path(&pin.command);
                platform::x11_app_entry(&app, exe.as_deref())
            })
            .or_else(|| platform::executable_path(&pin.command))?;
        platform::file_icon(&path, ICON_FETCH_SIZE)
    });
    from_pin
        // The installed app's icon (freedesktop: its desktop entry's, from
        // the icon theme), sharper than what most windows carry.
        .or_else(|| platform::app_icon(info.as_ref()?, ICON_FETCH_SIZE))
        .or_else(|| backend?.window_icon(window?, ICON_FETCH_SIZE))
}

/// Above this relative luminance the menu bar switches to dark text.
const BRIGHT: f32 = 0.62;

pub(crate) fn luminance_of_color(rgb: u32) -> f32 {
    let channel = |shift: u32| ((rgb >> shift) & 0xff) as f32 / 255.;
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

/// The new status order after moving `key` before `before` (or after the
/// last shown item): the shown items in their current order, then what is
/// remembered but not shown now (apps not running), kept for later.
fn reorder(
    remembered: &[String],
    shown: &[String],
    key: &str,
    before: Option<&str>,
) -> Vec<String> {
    let mut order: Vec<String> = shown.to_vec();
    for k in remembered {
        if !order.contains(k) {
            order.push(k.clone());
        }
    }
    order.retain(|k| k != key);
    let at = before
        .and_then(|b| order.iter().position(|k| k == b))
        .unwrap_or(shown.iter().filter(|k| *k != key).count());
    order.insert(at, key.to_string());
    order
}

/// Mean luminance of the top 4% of an image (what the menu bar covers).
/// A wallpaper picture: its file and that file's modification time.
pub type WallpaperVersion = (PathBuf, Option<std::time::SystemTime>);
/// A decoded wallpaper and its size in pixels.
pub type WallpaperImage = (Arc<RenderImage>, (u32, u32));

/// The wallpaper as GPUI draws it (BGRA), no larger than any display
/// needs.
fn full_image(image: image::DynamicImage) -> Option<WallpaperImage> {
    const MAX: u32 = 8192;
    let image = if image.width() > MAX || image.height() > MAX {
        image.resize(MAX, MAX, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    let mut rgba = image.to_rgba8();
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let size = rgba.dimensions();
    Some((
        Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])),
        size,
    ))
}

fn top_strip_luminance(image: &image::DynamicImage) -> Option<f32> {
    // Small is plenty for an average and keeps this fast.
    let small = image.thumbnail(256, 256).to_rgb8();
    let rows = (small.height() / 25).max(1);
    let mut sum = 0.;
    let mut count = 0.;
    for y in 0..rows {
        for x in 0..small.width() {
            let [r, g, b] = small.get_pixel(x, y).0;
            sum += luminance_of_color((r as u32) << 16 | (g as u32) << 8 | b as u32);
            count += 1.;
        }
    }
    (count > 0.).then(|| sum / count)
}

#[cfg(test)]
mod tests {
    use super::reorder;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn moving_status_items_keeps_absent_ones() {
        let remembered = v(&["tray:steam.exe#1", "pawshell:volume", "pawshell:keyboard"]);
        // Steam is not running; a new icon showed up first.
        let shown = v(&["tray:new.exe#1", "pawshell:volume", "pawshell:keyboard"]);
        assert_eq!(
            reorder(
                &remembered,
                &shown,
                "pawshell:keyboard",
                Some("pawshell:volume")
            ),
            v(&[
                "tray:new.exe#1",
                "pawshell:keyboard",
                "pawshell:volume",
                "tray:steam.exe#1"
            ])
        );
        // Dropped on the clock: last of the shown ones.
        assert_eq!(
            reorder(&remembered, &shown, "tray:new.exe#1", None),
            v(&[
                "pawshell:volume",
                "pawshell:keyboard",
                "tray:new.exe#1",
                "tray:steam.exe#1"
            ])
        );
    }
}
