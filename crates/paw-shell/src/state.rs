//! The shell's model: windows reported by all backends, grouped into apps
//! and merged with the user's pinned apps. Views observe this entity.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Context, RenderImage, SharedString};
use paw_core::config::{Config, MenuBarConfig, PinnedApp};
use paw_core::tiles::{Group, Place};
use paw_core::{
    AppId, BackendKind, IconData, ShellEvent, WallpaperMode, WallpaperVersion, WindowBackend,
    WindowId, WindowInfo,
};

use crate::pictures::{Board, First, Job, Layer, Picture};
use crate::platform::{self, PinMatch};

/// Icon size requested from the platform, in physical pixels. Larger than
/// the dock icon so it stays crisp on HiDPI screens.
const ICON_FETCH_SIZE: u32 = 128;

#[derive(Default, Clone)]
pub struct Backends {
    pub win32: Option<Arc<dyn WindowBackend>>,
    pub x11: Option<Arc<dyn WindowBackend>>,
    pub wayland: Option<Arc<dyn WindowBackend>>,
}

impl Backends {
    pub fn get(&self, kind: BackendKind) -> Option<&Arc<dyn WindowBackend>> {
        match kind {
            BackendKind::Win32 => self.win32.as_ref(),
            BackendKind::X11 => self.x11.as_ref(),
            BackendKind::Wayland => self.wayland.as_ref(),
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
    /// Its program runs, with windows or without. Known of pins only.
    pub in_background: bool,
    pub active: bool,
    pub icon: Option<Arc<RenderImage>>,
}

/// A pin for an app of the Apps window.
fn entry_pin(name: &str, target: &std::path::Path) -> PinnedApp {
    PinnedApp {
        name: name.to_string(),
        command: target.to_string_lossy().into_owned(),
        args: Vec::new(),
        app_id: None,
        icon: None,
        widget: None,
    }
}

impl DockItem {
    /// Runs, though it may have no windows.
    pub fn is_running(&self) -> bool {
        self.in_background || !self.windows.is_empty()
    }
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

/// What a menu bar shows of an app.
#[derive(Clone, Default)]
pub struct BarApp {
    pub window: Option<WindowId>,
    pub titles: Vec<SharedString>,
    pub extras: Arc<paw_core::MenuExtras>,
}

pub struct ShellState {
    /// None: the computer has none.
    pub battery: Option<paw_core::power::Battery>,
    pub config: Config,
    pub backends: Backends,
    pins: Vec<PinMatch>,
    /// Pinned apps whose programs run, with windows or without.
    running: HashSet<AppId>,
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
    /// Windows as they were last used, the latest first.
    recent: Vec<WindowId>,
    icons: HashMap<AppId, IconSlot>,
    /// Global menu of the active window.
    pub menu_titles: Vec<SharedString>,
    /// With several monitors: the app active last on each, for the menu
    /// bar there, and the monitor of the active one.
    bars: HashMap<u64, BarApp>,
    active_on: Option<u64>,
    /// What the backend found about the active app besides its menu bar
    /// (window menu commands, jump list, version), read in the background.
    pub menu_extras: Option<(WindowId, Arc<paw_core::MenuExtras>)>,
    /// What the desktops show. The common background (the primary
    /// display's) is the one the menu bar and the glass follow.
    pictures: Board,
    /// Since when the menu bar and the dock are coming in: once the first
    /// background is on the screen.
    bars_since: Option<Instant>,
    /// Displays the desktops are on, by platform display id.
    monitors: Vec<String>,
    /// When the wallpapers' pictures were last chosen by the clock, and
    /// when they are to be next.
    wallpaper_clock: WallpaperClock,
    /// Pixels to a logical pixel on the primary display.
    primary_scale: f32,
    /// Luminance of the wallpaper where the menu bar is: what shows there
    /// of the picture, else the colour.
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

/// The menu bar and the dock wait no longer than this for the background,
/// once read, to be drawn.
const BARS_AT_THE_LATEST: Duration = Duration::from_secs(2);

/// How often to look which pinned apps' programs run.
const PROGRAMS_POLL: Duration = Duration::from_secs(2);

/// What a display (`None`: any without its own) is to show: the config's
/// picture, else the platform's.
fn background(config: &Config, monitor: Option<&str>) -> paw_core::Wallpaper {
    let system = platform::system_wallpaper(monitor);
    match &config.desktop.wallpaper {
        Some(image) => paw_core::Wallpaper {
            image: Some(image.clone()),
            fit: config.desktop.wallpaper_fit,
            color: system.color,
        },
        None => system,
    }
}

/// The picture of a wallpaper to show, and which if that cannot be read.
fn choose_picture(
    source: &paw_wallpaper::Source,
    mode: Option<WallpaperMode>,
    conditions: &paw_wallpaper::Conditions,
) -> (usize, usize) {
    let primary = source.primary();
    let choice = source
        .dynamic()
        .map(|dynamic| dynamic.choose(mode, primary, conditions).picture);
    (choice.unwrap_or(primary), primary)
}

/// Starts reading the primary display's background, for
/// [`ShellState::new`] to begin with.
pub fn read_first_background(config: &Config) -> First {
    let monitor = crate::screens::primary_id().and_then(platform::monitor_name);
    // Where only the toolkit knows the look, light is a guess; a wrong one
    // costs no more than the picture being read the usual way.
    let dark = platform::system_appearance().dark.unwrap_or(false);
    let conditions = paw_wallpaper::Conditions::now(dark, config.desktop.location);
    let mode = config.desktop.wallpaper_mode;
    let wallpaper = background(config, monitor.as_deref());
    First::read(monitor, &wallpaper, move |source| {
        choose_picture(source, mode, &conditions)
    })
}

impl ShellState {
    pub fn new(
        mut config: Config,
        backends: Backends,
        first: First,
        cx: &mut Context<Self>,
    ) -> Self {
        platform::follow_updates(&mut config.dock.pinned);
        let mut state = ShellState {
            battery: None,
            pins: config.dock.pinned.iter().map(platform::pin_match).collect(),
            running: HashSet::new(),
            config,
            backends,
            windows: HashMap::new(),
            marks: HashMap::new(),
            buttons: HashMap::new(),
            order: Vec::new(),
            active: None,
            last_focused: HashMap::new(),
            recent: Vec::new(),
            icons: HashMap::new(),
            menu_titles: Vec::new(),
            bars: HashMap::new(),
            active_on: None,
            menu_extras: None,
            pictures: Board::new(),
            bars_since: None,
            monitors: Vec::new(),
            wallpaper_clock: WallpaperClock::default(),
            primary_scale: 1.,
            tray: Vec::new(),
            group_icons: HashMap::new(),
            trash_lit: false,
            x_desktop: Vec::new(),
            wallpaper_luminance: 0.,
            bright_menubar: false,
        };
        // Before any window opens: the desktop is not to be seen without it.
        if let Some(read) = first.wait() {
            state.pictures.add_first(read);
        } else {
            // None to be had in time: the bars come without it.
            state.bars_since = Some(Instant::now());
        }
        state.monitors.extend(first.monitor);
        state.reload_appearance(cx);
        Self::watch_wallpaper_files(cx);
        Self::watch_programs(cx);
        // Should the desktop's window not get to say that it is drawn, the
        // shell is not to stay without its menu bar and dock.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(BARS_AT_THE_LATEST).await;
            let _ = this.update(cx, |state, cx| state.bring_in_bars(cx));
        })
        .detach();
        state.load_group_icons(cx);
        state.ensure_icons(cx);
        state
    }

    /// Keeps an eye on which pinned apps run: one may have no windows (it
    /// went to the tray, say), and nothing tells of those.
    fn watch_programs(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(pins) = this.update(cx, |state, _| {
                    (state.pins.iter())
                        .filter_map(|pin| Some((pin.app.clone(), pin.program.clone()?)))
                        .collect::<Vec<_>>()
                }) else {
                    break;
                };
                let running = cx
                    .background_executor()
                    .spawn(async move {
                        let (apps, programs): (Vec<_>, Vec<_>) = pins.into_iter().unzip();
                        platform::running_programs(&programs)
                            .into_iter()
                            .map(|i| apps[i].clone())
                            .collect::<HashSet<_>>()
                    })
                    .await;
                let _ = this.update(cx, |state, cx| {
                    if state.running != running {
                        state.running = running;
                        cx.notify();
                    }
                });
                cx.background_executor().timer(PROGRAMS_POLL).await;
            }
        })
        .detach();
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
                self.recent.retain(|w| *w != id);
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
                        self.recent.retain(|w| *w != id);
                        self.recent.insert(0, id);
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

    /// The first background is on the screen: the menu bar and the dock
    /// come in now.
    pub fn bring_in_bars(&mut self, cx: &mut Context<Self>) {
        if self.bars_since.is_none() {
            self.bars_since = Some(Instant::now());
            cx.notify();
        }
    }

    /// Since when the menu bar and the dock are coming in, if they are.
    pub fn bars_since(&self) -> Option<Instant> {
        self.bars_since
    }

    /// Whether a display's first background is there to be drawn.
    pub fn background_started(&self, monitor: Option<&str>) -> bool {
        self.pictures.started(monitor)
    }

    /// The background a display shows, and its picture once decoded.
    pub fn wallpaper_for(&self, monitor: Option<&str>) -> (&paw_core::Wallpaper, Option<&Picture>) {
        self.pictures.shown(monitor)
    }

    /// What to draw of a display's background now, bottom to top: more than
    /// one while another fades in.
    pub fn wallpaper_layers(&self, monitor: Option<&str>, now: Instant) -> &[Layer] {
        self.pictures.layers(monitor, now)
    }

    /// Tells the platform what is shown where: after a change of either.
    pub fn share_wallpapers(&self) {
        let mica = self.config.windows.mica;
        platform::share_wallpapers(|m| {
            let (wallpaper, picture) = self.wallpaper_for(Some(m));
            mica.then(|| (wallpaper.clone(), picture.map(|p| p.reduced.clone())))
        });
    }

    fn reload_appearance(&mut self, cx: &mut Context<Self>) {
        // Light or dark, accent colour: every window redraws with them.
        let was_dark = crate::theme::is_dark(cx);
        if crate::theme::set_appearance(&platform::system_appearance()) {
            cx.refresh_windows();
        }
        if crate::theme::is_dark(cx) != was_dark {
            self.reload_icons(cx);
            crate::menu::forget_file_icons();
            crate::apps::reload_icons(cx);
        }
        let common = background(&self.config, None);
        // Each display by itself, whether its background is the common one or
        // not: one that gets its own, or loses it, fades to the other.
        let mut wanted: Vec<_> = self
            .monitors
            .iter()
            .map(|m| (Some(m.clone()), background(&self.config, Some(m))))
            .collect();
        wanted.push((None, common));
        self.pictures.set(wanted);
        self.update_wallpapers(cx);
        cx.notify();
    }

    fn wallpaper_location(&self) -> Option<paw_core::Location> {
        self.config.desktop.location.and_then(|l| l.valid())
    }

    /// Chooses the wallpapers' pictures for now, reads what is missing and
    /// shows what is ready. Cheap when nothing changed.
    pub fn update_wallpapers(&mut self, cx: &mut Context<Self>) {
        let conditions =
            paw_wallpaper::Conditions::now(crate::theme::is_dark(cx), self.config.desktop.location);
        let mode = self.config.desktop.wallpaper_mode;
        let until = self
            .pictures
            .files()
            .into_iter()
            .filter_map(|source| {
                let dynamic = source.dynamic()?;
                dynamic.choose(mode, source.primary(), &conditions).until
            })
            .min();
        self.wallpaper_clock.chosen(&conditions.now, until);
        let now = Instant::now();
        let settled = self
            .pictures
            .settle(now, |source| choose_picture(source, mode, &conditions));
        if !settled.dropped.is_empty() {
            cx.refresh_windows();
            // Off the graphics card too, once every window is drawn anew.
            cx.spawn(async move |_, cx| {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                cx.update(|cx| {
                    for picture in settled.dropped {
                        cx.drop_image(picture.image, None);
                        if let Some(frost) = picture.frost {
                            cx.drop_image(frost, None);
                        }
                    }
                });
            })
            .detach();
        }
        for job in settled.jobs {
            self.read_wallpaper(job, cx);
        }
        // Menus and panels get a blurred copy of the common picture as their
        // glass.
        let frost = self.pictures.layers(None, now).iter();
        let frost = frost.map(|layer| crate::frost::Layer {
            image: layer.picture().and_then(|p| p.frost.clone()),
            color: layer.wallpaper.color,
            fade: layer.fade,
        });
        crate::frost::set(frost.collect());
        if settled.changed {
            cx.notify();
            cx.refresh_windows();
            // What cannot fade along changes half-way: the menu bar's text,
            // the windows' Mica.
            let half = settled.fade / 2;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(half).await;
                let _ = this.update(cx, |state, cx| {
                    state.share_wallpapers();
                    state.tone_menubar(cx);
                    cx.notify();
                });
                // Over, with some to spare: lets go of what was below.
                let rest = half + Duration::from_millis(100);
                cx.background_executor().timer(rest).await;
                let _ = this.update(cx, |state, cx| state.update_wallpapers(cx));
            })
            .detach();
        }
    }

    /// Opens a wallpaper's file or decodes a picture of it, in the
    /// background.
    fn read_wallpaper(&mut self, job: Job<Arc<paw_wallpaper::Source>>, cx: &mut Context<Self>) {
        fn logged<T>(what: &std::path::Path, result: anyhow::Result<T>) -> Option<T> {
            result
                .inspect_err(|err| log::warn!("reading wallpaper {}: {err:#}", what.display()))
                .ok()
        }
        cx.spawn(async move |this, cx| match job {
            Job::Open(version) => {
                let path = version.path.clone();
                let source = cx
                    .background_spawn(async move {
                        logged(&path, paw_wallpaper::Source::open(&path)).map(Arc::new)
                    })
                    .await;
                let _ = this.update(cx, |state, cx| {
                    state.pictures.opened(&version, source);
                    state.update_wallpapers(cx);
                });
            }
            Job::Decode(source, key) => {
                let file = key.file.clone();
                let number = key.picture;
                let (picture, replaced) = cx
                    .background_spawn(async move {
                        let picture = logged(&file.path, source.decode(number)).map(Picture::new);
                        let replaced = WallpaperVersion::of(file.path.clone()) != file;
                        (picture, replaced)
                    })
                    .await;
                let _ = this.update(cx, |state, cx| {
                    // Written to meanwhile: this may be half of the one and
                    // half of the other.
                    if replaced && state.pictures.versions().contains(&key.file) {
                        state.reload_appearance(cx);
                    } else {
                        state.pictures.decoded(&key, picture);
                        state.update_wallpapers(cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Every second, with the menu bar's clock: is another picture due?
    /// The clock may have been set, the time zone changed, or the computer
    /// slept, none of which a timer would notice.
    pub fn wallpaper_tick(&mut self, cx: &mut Context<Self>) {
        if self.wallpaper_clock.due(&jiff::Zoned::now()) {
            self.update_wallpapers(cx);
        }
    }

    /// Looks whether the wallpapers' files were written to, for as long as
    /// the shell runs: not every platform tells, and none about a picture
    /// chosen in the config.
    fn watch_wallpaper_files(cx: &mut Context<Self>) {
        const EVERY: Duration = Duration::from_secs(2);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(EVERY).await;
                let Ok(known) = this.update(cx, |state, _| state.pictures.versions()) else {
                    return;
                };
                let written = cx
                    .background_spawn(async move {
                        known
                            .into_iter()
                            .any(|v| WallpaperVersion::of(v.path.clone()) != v)
                    })
                    .await;
                if written {
                    let _ = this.update(cx, |state, cx| state.reload_appearance(cx));
                }
            }
        })
        .detach();
    }

    /// The modes to choose from for the wallpapers shown, the one in force,
    /// and whether one follows the sun but does not know from where. None
    /// for ordinary pictures.
    pub fn wallpaper_modes(&self) -> Option<(Vec<WallpaperMode>, WallpaperMode, bool)> {
        let location = self.wallpaper_location();
        let files = self.pictures.files();
        let mut dynamic = files.iter().filter_map(|s| s.dynamic()).peekable();
        let first = dynamic
            .peek()?
            .mode(self.config.desktop.wallpaper_mode, location);
        let (mut offered, mut lost) = (Vec::new(), false);
        for file in dynamic {
            offered.extend(file.modes());
            lost |= file.lacks_location(location);
        }
        let modes = [
            WallpaperMode::Automatic,
            WallpaperMode::Dynamic,
            WallpaperMode::Light,
            WallpaperMode::Dark,
        ];
        let modes = modes.into_iter().filter(|m| offered.contains(m)).collect();
        Some((modes, first, lost))
    }

    /// The primary display's size or scale is another now.
    pub fn primary_display_changed(&mut self, scale: f32, cx: &mut Context<Self>) {
        self.primary_scale = scale;
        self.tone_menubar(cx);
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
        let (wallpaper, picture) = self.wallpaper_for(None);
        let color = wallpaper.color;
        let display = cx.primary_display();
        let height = self.config.menubar.height.max(1.);
        self.wallpaper_luminance = match (picture, &display) {
            (Some(picture), Some(display)) => {
                // In the display's pixels, as a picture not scaled is.
                let area = |b: gpui::Bounds<gpui::Pixels>| {
                    let px = |v| f32::from(v) * self.primary_scale;
                    (
                        px(b.origin.x),
                        px(b.origin.y),
                        px(b.size.width),
                        px(b.size.height),
                    )
                };
                let here = display.bounds();
                let all = cx
                    .displays()
                    .iter()
                    .map(|d| d.bounds())
                    .reduce(|a, b| a.union(&b))
                    .unwrap_or(here);
                let here = area(here);
                let strip = (here.0, here.1, here.2, height * self.primary_scale);
                picture
                    .reduced
                    .luminance_in(strip, wallpaper.fit, here, area(all), color)
            }
            _ => luminance_of_color(color),
        };
        let under = match display {
            Some(display) if !self.x_desktop.is_empty() => {
                let b = display.bounds();
                let strip = (
                    f32::from(b.origin.x) as i32,
                    f32::from(b.origin.y) as i32,
                    f32::from(b.size.width).max(1.) as u32,
                    height as u32,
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
        menubar.battery_percent = now.battery_percent;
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
            && self.app_name_of(id).is_some())
        .then_some(id.raw)
    }

    /// What the menu bar of a monitor (`None`: the primary) is about.
    pub fn bar_on(&self, monitor: Option<u64>) -> BarApp {
        let monitor = monitor.or_else(crate::screens::primary_id);
        if self.active.is_none() || self.active_on.is_none() || monitor == self.active_on {
            return self.active_bar();
        }
        let shown = |bar: &&BarApp| {
            let info = bar.window.and_then(|id| self.windows.get(&id));
            info.is_some_and(|w| !w.minimized && !w.elsewhere)
        };
        let bar = monitor.and_then(|m| self.bars.get(&m)).filter(shown);
        bar.cloned().unwrap_or_default()
    }

    fn active_bar(&self) -> BarApp {
        BarApp {
            window: self.active,
            titles: self.menu_titles.clone(),
            extras: (self.menu_extras.as_ref())
                .filter(|(id, _)| Some(*id) == self.active)
                .map(|(_, extras)| extras.clone())
                .unwrap_or_default(),
        }
    }

    /// Keeps up with the monitor the active window is on: apps say nothing
    /// when their windows are moved.
    pub fn follow_monitors(&mut self, cx: &mut Context<Self>) {
        let several = crate::platform::monitors().len() > 1;
        let on = (self.active.filter(|_| several)).and_then(crate::platform::monitor_with);
        if let Some(on) = on {
            self.bars.retain(|_, bar| bar.window != self.active);
            self.bars.insert(on, self.active_bar());
        }
        if std::mem::replace(&mut self.active_on, on) != on {
            cx.notify();
        }
    }

    fn refresh_menu(&mut self, cx: &mut Context<Self>) {
        self.read_menu(cx);
        self.follow_monitors(cx);
    }

    fn read_menu(&mut self, cx: &mut Context<Self>) {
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
                    state.follow_monitors(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn window_info(&self, id: WindowId) -> Option<&WindowInfo> {
        self.windows.get(&id)
    }

    /// Windows of every app but the active one, on this desktop.
    pub fn other_apps_windows(&self) -> Vec<WindowId> {
        let active = self.active_window().map(|w| w.app.clone());
        self.order
            .iter()
            .filter(|id| {
                self.windows
                    .get(id)
                    .is_some_and(|w| !w.elsewhere && Some(&w.app) != active.as_ref())
            })
            .copied()
            .collect()
    }

    /// Whether any app window is on the screen (not minimized, nor on
    /// another desktop).
    pub fn windows_shown(&self) -> bool {
        self.windows.values().any(|w| !w.minimized && !w.elsewhere)
    }

    /// Every minimized window of this desktop.
    pub fn minimized_windows(&self) -> Vec<WindowId> {
        self.order
            .iter()
            .filter(|id| {
                self.windows
                    .get(id)
                    .is_some_and(|w| w.minimized && !w.elsewhere)
            })
            .copied()
            .collect()
    }

    pub fn active_window(&self) -> Option<&WindowInfo> {
        self.active.and_then(|id| self.windows.get(&id))
    }

    /// The window used before the active one; `back`: the one used longest
    /// ago. Of this desktop.
    pub fn recent_window(&self, back: bool) -> Option<WindowId> {
        let mut others = self.recent.iter().copied().filter(|id| {
            Some(*id) != self.active && self.windows.get(id).is_some_and(|w| !w.elsewhere)
        });
        if back {
            others.next_back()
        } else {
            others.next()
        }
    }

    /// Every window of the app this one belongs to.
    pub fn windows_with(&self, window: WindowId) -> Vec<WindowId> {
        let Some(info) = self.windows.get(&window) else {
            return Vec::new();
        };
        let pin = self.pin_of(info);
        let same = |w: &WindowInfo| w.app == info.app || (pin.is_some() && self.pin_of(w) == pin);
        (self.order.iter().copied())
            .filter(|id| self.windows.get(id).is_some_and(same))
            .collect()
    }

    /// Name of a window's application, as shown in bold in the menu bar.
    pub fn app_name_of(&self, window: WindowId) -> Option<SharedString> {
        let info = self.windows.get(&window)?;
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
        // An app inside another's program: the program says nothing.
        let by_name = !info.app.is_win32_app();
        self.pins.iter().position(|pin| {
            pin.app == info.app || (by_name && pin.exe_name.is_some() && pin.exe_name == exe_name)
        })
    }

    pub fn dock_items(&self) -> Vec<DockItem> {
        let active_app = self.active_window().map(|w| w.app.clone());
        // Two pins of one app: the first has its windows, and this.
        let mut in_background = self.running.clone();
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
                in_background: in_background.remove(&matcher.app),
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
                            in_background: false,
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

    /// Reads the dock's icons again: some apps have one for light and one
    /// for dark. Those shown stay until the new ones are there.
    fn reload_icons(&mut self, cx: &mut Context<Self>) {
        let dark = crate::theme::is_dark(cx);
        let items = self.dock_items();
        // Those of apps not there now are read when they are.
        self.icons
            .retain(|app, _| items.iter().any(|item| item.app == *app));
        for item in items {
            if item.widget.is_some() || !self.icons.contains_key(&item.app) {
                continue;
            }
            let pin = item.pin.map(|i| self.config.dock.pinned[i].clone());
            let window = item.windows.first().copied();
            let backend = window.and_then(|w| self.backends.get(w.backend).cloned());
            let info = window.and_then(|w| self.windows.get(&w).cloned());
            cx.spawn(async move |this, cx| {
                let icon = cx
                    .background_spawn(async move { load_icon(pin, backend, window, info) })
                    .await;
                let Some(image) = icon.and_then(paw_ui::render_image) else {
                    return;
                };
                let _ = this.update(cx, |state, cx| {
                    // Unless it changed back meanwhile.
                    if crate::theme::is_dark(cx) == dark {
                        state.icons.insert(item.app, IconSlot::Ready(image));
                        cx.notify();
                    }
                });
            })
            .detach();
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
        // Those on this desktop first: only an app with none here takes the
        // user to another.
        let here: Vec<WindowId> = (item.windows.iter().copied())
            .filter(|id| self.windows.get(id).is_some_and(|w| !w.elsewhere))
            .collect();
        let windows = if here.is_empty() {
            &item.windows
        } else {
            &here
        };
        // Already in front: cycle through the app's windows.
        let target = match self.active {
            Some(active) if windows.contains(&active) && windows.len() > 1 => {
                let pos = windows.iter().position(|w| *w == active).unwrap_or(0);
                windows[(pos + 1) % windows.len()]
            }
            _ => self
                .last_focused
                .get(&item.app)
                .copied()
                .filter(|w| windows.contains(w))
                .unwrap_or(windows[0]),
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
        // It may have been updated since the shell started.
        let mut pin = pin.clone();
        platform::follow_updates(std::slice::from_mut(&mut pin));
        platform::launch(&pin.command, &pin.args);
    }

    /// Whether a pin can be started as administrator: Store apps cannot.
    pub fn can_elevate(&self, index: usize) -> bool {
        let pin = self.config.dock.pinned.get(index);
        platform::ELEVATES
            && pin.is_some_and(|pin| {
                let command = pin.command.to_lowercase();
                pin.widget.is_none()
                    && !command.contains(r"\windowsapps\")
                    && match platform::is_shell_target(&pin.command) {
                        true => platform::program_of_app(std::path::Path::new(&pin.command)),
                        false => platform::executable_path(&pin.command),
                    }
                    .is_some()
            })
    }

    pub fn launch_pin_elevated(&self, index: usize) {
        if let Some(mut pin) = self.config.dock.pinned.get(index).cloned() {
            platform::follow_updates(std::slice::from_mut(&mut pin));
            platform::launch_elevated(std::path::Path::new(&pin.command), &pin.args);
        }
    }

    /// What a dock item offers to do is asked of: a window of it, and what
    /// starts it.
    pub fn tasks_source(&self, item: &DockItem) -> (Option<u64>, Option<PathBuf>) {
        let window = (item.windows.iter()).find(|id| id.backend == BackendKind::Win32);
        let entry = (item.pin.and_then(|i| self.config.dock.pinned.get(i)))
            .filter(|pin| platform::is_shell_target(&pin.command))
            .map(|pin| PathBuf::from(&pin.command));
        let target = entry.or_else(|| self.program_of(item).map(|(exe, _)| exe));
        (window.map(|id| id.raw), target)
    }

    /// Whether a running app may be kept in the dock.
    pub fn may_pin(&self, item: &DockItem) -> bool {
        !item
            .windows
            .iter()
            .any(|id| platform::prevents_pinning(*id))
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
        // An Apps folder entry (an app inside another's program) is none.
        let exe = (info.exe_path.clone())
            .filter(|exe| !platform::is_shell_target(&exe.to_string_lossy()))?;
        let args = match id.backend {
            BackendKind::Win32 => platform::relaunch_args(id.raw, &exe),
            _ => Vec::new(),
        };
        Some((exe, args))
    }

    /// Whether a program is kept from starting at sign-in by the shell.
    pub fn login_blocked(&self, exe: &std::path::Path) -> bool {
        self.program_blocked(&platform::program_name(exe))
    }

    /// The same, by its file name.
    pub fn program_blocked(&self, name: &str) -> bool {
        self.config
            .session
            .startup_blocked
            .iter()
            .any(|b| b.eq_ignore_ascii_case(name))
    }

    /// Keeps a program of the tray from starting at sign-in, and quits it.
    pub fn block_tray_app(&mut self, program: &str, cx: &mut Context<Self>) {
        self.set_login_blocked(program, true, cx);
        // One app, one quit (it may have several icons).
        let icon = self.tray.iter().find(|t| {
            paw_core::tray::program_of(&t.key).is_some_and(|p| p.eq_ignore_ascii_case(program))
        });
        if let Some(icon) = icon {
            platform::quit_tray_app(icon.id);
        }
    }

    /// Keeps a program (by its file name) from starting at sign-in, or
    /// lets it again.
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

    /// Quits a pinned app that runs without windows.
    pub fn quit_in_background(&self, item: &DockItem, force: bool) {
        let program = item
            .pin
            .and_then(|i| self.pins.get(i))
            .filter(|pin| pin.app == item.app)
            .and_then(|pin| pin.program.clone());
        if let Some(program) = program {
            platform::quit_program(program, force);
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
                app_id: info.app.is_win32_app().then(|| info.app.0.clone()),
                icon: platform::hosted_app_icon(info.id.raw),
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
        if !self.may_pin(item) {
            return None;
        }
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
        let pin = entry_pin(name, target);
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
    /// Whether an app of the Apps window is kept in the dock.
    pub fn pin_of_entry(&self, target: &std::path::Path) -> Option<usize> {
        let command = target.to_string_lossy();
        let pinned = &self.config.dock.pinned;
        pinned
            .iter()
            .position(|p| p.command.eq_ignore_ascii_case(&command))
            .or_else(|| {
                let app = platform::pin_match(&entry_pin("", target)).app;
                self.pins.iter().position(|p| p.app == app)
            })
    }

    /// Changes what the Apps window shows, here and in the file.
    pub fn edit_apps(
        &mut self,
        edit: impl Fn(&mut paw_core::catalog::AppsConfig),
        cx: &mut Context<Self>,
    ) {
        edit(&mut self.config.apps);
        // A file that cannot be read is not written over.
        let saved = Config::load().and_then(|mut on_disk| {
            edit(&mut on_disk.apps);
            on_disk.save()
        });
        if let Err(err) = saved {
            log::error!("saving hidden apps: {err:#}");
        }
        cx.notify();
    }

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
            || self.config.desktop.wallpaper_fit != config.desktop.wallpaper_fit
            || self.config.desktop.wallpaper_mode != config.desktop.wallpaper_mode
            || self.config.desktop.location != config.desktop.location;
        let mica_changed = self.config.windows.mica != config.windows.mica;
        self.config = config;
        platform::follow_updates(&mut self.config.dock.pinned);
        platform::set_shake_to_find(self.config.pointer.shake_to_find);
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
        platform::follow_updates(&mut self.config.dock.pinned);
        platform::set_shake_to_find(self.config.pointer.shake_to_find);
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

/// When the pictures of dynamic wallpapers are chosen again: at the time
/// the last choice named, and whenever the clock did something else than go
/// on.
#[derive(Default)]
struct WallpaperClock {
    /// None: no wallpaper goes by the clock.
    until: Option<jiff::Timestamp>,
    /// The time and the offset from UTC when last looked at.
    seen: Option<(jiff::Timestamp, jiff::tz::Offset)>,
}

impl WallpaperClock {
    fn chosen(&mut self, now: &jiff::Zoned, until: Option<jiff::Timestamp>) {
        self.until = until;
        self.seen = Some((now.timestamp(), now.offset()));
    }

    fn due(&mut self, now: &jiff::Zoned) -> bool {
        let Some(until) = self.until else {
            return false;
        };
        let (time, offset) = (now.timestamp(), now.offset());
        let jumped = self.seen.is_some_and(|(before, there)| {
            there != offset || time < before || time.duration_since(before).as_secs() > 60
        });
        self.seen = Some((time, offset));
        jumped || time >= until
    }
}

#[cfg(test)]
mod tests {
    use super::{WallpaperClock, reorder};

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

    #[test]
    fn wallpapers_go_by_the_clock() {
        let at = |time: &str| -> jiff::Zoned { time.parse().unwrap() };
        let mut clock = WallpaperClock::default();
        let start = at("2026-03-01T10:00[Europe/Berlin]");
        clock.chosen(&start, None);
        assert!(!clock.due(&at("2026-03-02T10:00[Europe/Berlin]")));
        let until = at("2026-03-01T10:00:02[Europe/Berlin]").timestamp();
        clock.chosen(&start, Some(until));
        assert!(!clock.due(&at("2026-03-01T10:00:01[Europe/Berlin]")));
        assert!(clock.due(&at("2026-03-01T10:00:02[Europe/Berlin]")));
        // Set back, set forward (or slept), another time zone: each once.
        let far = at("2027-01-01T00:00[UTC]").timestamp();
        clock.chosen(&start, Some(far));
        for (time, due) in [
            ("2026-03-01T09:00[Europe/Berlin]", true),
            ("2026-03-01T09:00:01[Europe/Berlin]", false),
            ("2026-03-01T17:00[Europe/Berlin]", true),
            ("2026-03-01T17:00:01[Europe/Berlin]", false),
            ("2026-03-01T16:00:02[UTC]", true),
            ("2026-03-01T16:00:03[UTC]", false),
        ] {
            assert_eq!(clock.due(&at(time)), due, "{time}");
        }
    }
}
