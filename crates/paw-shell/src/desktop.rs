//! The desktop surface: wallpaper and, on top of it, the menu bar.
//!
//! Both live in one window that is kept at the bottom of the z-order, so the
//! menu bar is "immaterial": it reserves no space, any window may cover it,
//! and clicking it never takes focus from the active application.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, Context, Entity, FontWeight,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ObjectFit, ParentElement, Pixels,
    Point, Render, ScrollEvent, SharedString, StatefulInteractiveElement, Styled, StyledImage,
    Task, Window, canvas, div, img, point, prelude::FluentBuilder, px, rgb, svg,
};

use paw_core::shortcuts::Action;
use paw_core::tiles::{self, Place};
use paw_core::{AudioState, MenuItem, MenuOpen, TrayClick, WindowId};

use crate::control::Begin;
use crate::menu::{self, MenuHandle, MenuSearch, OnSelect, Placement};
use crate::pictures::Layer;
use crate::platform;
use crate::shortcuts::hint;
use crate::state::{GroupIcon, ShellState};
use crate::theme::{MenuBarColors, ui_font};
use paw_core::WallpaperFit;
use paw_core::power::Battery;
use paw_ui::{PAW_FRAME_MS, PAW_FRAMES};

pub struct DesktopView {
    state: Entity<ShellState>,
    /// Screen-space bounds of menu bar items, captured at paint time, used
    /// to place the menus they open.
    item_bounds: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    /// Current frame of the paw logo, and the task animating it.
    paw_frame: usize,
    paw_animation: Option<Task<()>>,
    /// The menu bar item whose menu is open.
    open_menu: Option<(usize, MenuHandle)>,
    /// Keyboard layout shown in the status area ("EN", "RU").
    keyboard: Option<SharedString>,
    /// The tray icon under the pointer, shown in full colour.
    hovered_tray: Option<u64>,
    /// Sound output (polled), and where its menu bar item is.
    audio: Option<AudioState>,
    volume_bounds: Rc<Cell<Bounds<Pixels>>>,
    battery_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Where the Control Center icon is.
    control_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Where the groups' icons are, by their ids.
    group_bounds: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    /// A status item that can go into a group is being dragged.
    dragging_item: bool,
    _audio_poll: Task<()>,
    _clock: Task<()>,
    _keyboard_poll: Task<()>,
    /// The display this desktop is on (platform id): its background may be
    /// its own.
    monitor: Option<String>,
    /// The same as [`crate::screens`] has it. None: this is the main
    /// desktop, always on the primary one.
    screen: Option<u64>,
    /// The frame last fitted to the display (physical px): the window
    /// follows its display's size (a resolution or scale change).
    frame: Option<(i32, i32, i32, i32)>,
    /// This display's widgets, under the menu bar.
    widgets: Option<Entity<crate::widgets::WidgetsView>>,
    /// Our X server's desktop windows, over the wallpaper.
    x_desktop: crate::xdesktop::XDesktop,
}

/// Exit code asking the session supervisor (pawsession) to start PawShell
/// again right away instead of showing the chooser.
pub const RESTART_EXIT_CODE: i32 = 75;

/// Menu bar slots before the app's own menu titles.
const SLOT_LOGO: usize = 0;
const SLOT_APP: usize = 1;
/// The paw in the menu bar, in logical pixels: clipped to a circle, about
/// as tall as the text beside it.
const PAW_SIZE: f32 = 18.;
/// How long the menu bar takes to come in when the shell starts.
const BAR_COMES_IN: Duration = Duration::from_millis(350);
/// The app's whole menu opened on the desktop: no menu bar title.
const SLOT_MAIN_MENU: usize = usize::MAX;
const FIRST_TITLE_SLOT: usize = 2;

impl DesktopView {
    /// Learns the name of the monitor the desktop is on. Asked for again and
    /// again: the main desktop goes to another monitor when that becomes the
    /// primary one.
    pub fn follow_monitor(&mut self, cx: &mut Context<Self>) {
        let id = self.screen.or_else(crate::screens::primary_id);
        let monitor = id.and_then(platform::monitor_name);
        if let Some(widgets) = &self.widgets {
            let monitor = monitor.clone();
            widgets.update(cx, |w, cx| w.follow_monitor(monitor, cx));
        }
        if monitor == self.monitor {
            return;
        }
        self.monitor = monitor.clone();
        if let Some(monitor) = monitor {
            self.state
                .update(cx, |state, cx| state.add_monitor(monitor, cx));
        }
        cx.notify();
    }

    /// It is not the main one, but that of another monitor.
    pub fn beside(mut self, screen: Option<u64>) -> Self {
        self.screen = screen;
        self
    }

    /// Shows its display's widgets (the main display's shows those whose
    /// display is gone), when there are widgets (our X server runs).
    pub fn with_widgets(mut self, primary: bool, cx: &mut Context<Self>) -> Self {
        if let Some(widgets) = crate::widgets::widgets(cx) {
            let state = self.state.clone();
            self.widgets =
                Some(cx.new(|cx| crate::widgets::WidgetsView::new(widgets, state, primary, cx)));
        }
        self
    }

    pub fn new(state: Entity<ShellState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        // The dot by the clock: notifications not looked at yet.
        let history = crate::notify::history(cx);
        cx.observe(&history, |_, _, cx| cx.notify()).detach();
        if let Some(monitor) = crate::monitor::monitor(cx) {
            cx.observe(&monitor, |_, _, cx| cx.notify()).detach();
        }
        let clock = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let ticked = this.update(cx, |view, cx| {
                    view.state.update(cx, |state, cx| state.wallpaper_tick(cx));
                    view.follow_monitor(cx);
                    cx.notify();
                });
                if ticked.is_err() {
                    break;
                }
            }
        });
        // Light or dark as the toolkit sees it, where the platform does not
        // say: a dynamic wallpaper follows.
        cx.observe_window_appearance(window, |view, _, cx| {
            view.state
                .update(cx, |state, cx| state.update_wallpapers(cx));
        })
        .detach();
        // There is no event for layout switches in other apps: poll, cheaply.
        let keyboard_poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let layout: Option<SharedString> = platform::keyboard_layout().map(Into::into);
                let alive = this.update(cx, |view, cx| {
                    if view.keyboard != layout {
                        view.keyboard = layout;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        // The radio API fails on its first use in a process: get that over
        // with now, not when Control Center opens.
        cx.background_spawn(async {
            platform::controls_state();
        })
        .detach();
        // Volume changes from keys and other apps show up within a second.
        let audio_poll = cx.spawn(async move |this, cx| {
            loop {
                let audio = cx.background_spawn(async { platform::audio_state() }).await;
                let alive = this.update(cx, |view, cx| {
                    if view.audio != audio {
                        view.audio = audio;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(1)).await;
            }
        });
        let mut view = DesktopView {
            state,
            item_bounds: Rc::default(),
            paw_frame: 0,
            paw_animation: None,
            open_menu: None,
            keyboard: None,
            hovered_tray: None,
            audio: None,
            volume_bounds: Rc::default(),
            battery_bounds: Rc::default(),
            control_bounds: Rc::default(),
            group_bounds: Rc::default(),
            dragging_item: false,
            _audio_poll: audio_poll,
            _clock: clock,
            _keyboard_poll: keyboard_poll,
            monitor: None,
            screen: None,
            frame: None,
            widgets: None,
            x_desktop: Default::default(),
        };
        view.frame = view.display_frame(window, cx);
        view.tell_primary_display(window, cx);
        // Every frame resampled before the first knead: none is drawn late.
        let pixels = (PAW_SIZE * window.scale_factor()).round() as u32;
        cx.background_spawn(async move {
            for frame in 0..PAW_FRAMES {
                paw_ui::round_paw_image(frame, pixels);
            }
        })
        .detach();
        // Say hello: the full two-knead loop, twice.
        view.animate_paw(Duration::from_millis(800), 2 * PAW_FRAMES, cx);
        // Development aid: open the paw menu by itself, to look at menus
        // without touching the mouse.
        if std::env::var_os("PAWSHELL_DEMO_CONTROL").is_some() {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let _ = this.update_in(cx, |view, window, cx| {
                    let b = view.control_bounds.get();
                    let anchor = Bounds {
                        origin: window.bounds().origin + b.origin,
                        size: b.size,
                    };
                    crate::control::toggle(
                        Place::ControlCenter,
                        Begin::Look,
                        anchor,
                        view.state.clone(),
                        view.audio.clone(),
                        view.keyboard.clone(),
                        cx,
                    );
                });
                if std::env::var_os("PAWSHELL_DEMO_CC_OUTPUTS").is_some() {
                    cx.background_executor().timer(Duration::from_secs(3)).await;
                    let _ = cx.update(|_, cx| crate::control::demo_unfold_outputs(cx));
                }
            })
            .detach();
        }
        if let Some(demo) = std::env::var_os("PAWSHELL_DEMO_MENU") {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                // PAWSHELL_DEMO_MENU=battery: the menu of the battery instead.
                if demo == "battery" {
                    let _ = this.update_in(cx, |view, window, cx| view.battery_menu(window, cx));
                    return;
                }
                let _ =
                    this.update_in(cx, |view, window, cx| view.show_menu(SLOT_LOGO, window, cx));
                // PAWSHELL_DEMO_MENU=paw: the paw menu stays open.
                if demo == "paw" {
                    return;
                }
                // Then switch menus, as pointing at another title does.
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let _ =
                    this.update_in(cx, |view, window, cx| view.hover_slot(SLOT_APP, window, cx));
            })
            .detach();
        }
        view
    }

    fn battery_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        menu::close_all(cx);
        let b = self.battery_bounds.get();
        let under = point(b.origin.x, b.origin.y + b.size.height + px(3.));
        let at = window.bounds().origin + under;
        crate::battery::open_menu(at, self.state.clone(), cx);
    }

    /// Plays `frames` frames of the paw animation after `delay`, then rests
    /// on the first frame. Restarts if already playing.
    fn animate_paw(&mut self, delay: Duration, frames: usize, cx: &mut Context<Self>) {
        self.paw_animation = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            for i in 0..=frames {
                let frame = i % PAW_FRAMES;
                if this
                    .update(cx, |view, cx| {
                        view.paw_frame = frame;
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
                if i < frames {
                    cx.background_executor()
                        .timer(Duration::from_millis(PAW_FRAME_MS))
                        .await;
                }
            }
        }));
    }

    /// Bottom-left corner of a menu bar item, in screen coordinates.
    fn menu_anchor(&self, slot: usize, window: &Window) -> Point<Pixels> {
        let bounds = self
            .item_bounds
            .borrow()
            .get(slot)
            .copied()
            .unwrap_or_default();
        let origin = window.bounds().origin;
        point(
            origin.x + bounds.origin.x,
            origin.y + bounds.origin.y + bounds.size.height + px(3.),
        )
    }

    /// A right click on the desktop: the focused app's whole menu bar as
    /// one menu at the pointer, as NeXTSTEP showed an app's main menu.
    fn show_main_menu(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, menu)) = self.open_menu.take() {
            menu.close(cx);
        }
        // With no app active it is the Desktop's menu (and the paw's).
        let ctx = AppMenus::of(&self.state, self.screen, cx);
        let items = ctx.as_one_menu();
        let origin = window.bounds().origin;
        let (runner, loader, finder) = (ctx.clone(), ctx.clone(), ctx.clone());
        let search = MenuSearch {
            load: Box::new(move || loader.search_entries()),
            invoke: Box::new(move |command, cx| finder.run_found(command, cx)),
        };
        let view = cx.weak_entity();
        let on_close = move |cx: &mut App| {
            if !menu::any_open()
                && let (Some(id), Some(backend)) = (ctx.active, ctx.backend.clone())
            {
                backend.activate(id);
            }
            let _ = view.update(cx, |view, cx| {
                if view.open_slot().is_none() {
                    view.open_menu = None;
                }
                cx.notify();
            });
        };
        let menu = menu::open_searchable(
            items,
            Placement::Below(point(origin.x + at.x, origin.y + at.y)),
            Some(search),
            move |command, cx| runner.run_found(command, cx),
            on_close,
            cx,
        );
        self.open_menu = Some((SLOT_MAIN_MENU, menu));
        cx.notify();
    }

    /// Where a group's icon is, in screen coordinates.
    fn group_anchor(&self, id: &str, window: &Window) -> Bounds<Pixels> {
        let b = self
            .group_bounds
            .borrow()
            .get(id)
            .copied()
            .unwrap_or_default();
        Bounds {
            origin: window.bounds().origin + b.origin,
            size: b.size,
        }
    }

    /// Opens (or closes) a group's panel under its icon.
    fn open_group(&self, id: &str, begin: Begin, window: &Window, cx: &mut App) {
        crate::control::toggle(
            Place::Group(id.into()),
            begin,
            self.group_anchor(id, window),
            self.state.clone(),
            self.audio.clone(),
            self.keyboard.clone(),
            cx,
        );
    }

    /// A right click on a group: its name, its icon, taking it apart.
    fn group_menu(&self, id: &str, window: &Window, cx: &mut Context<Self>) {
        const RENAME: u64 = 1;
        const ICON: u64 = 2;
        const UNGROUP: u64 = 3;
        let anchor = self.group_anchor(id, window);
        let (state, audio, keyboard) = (
            self.state.clone(),
            self.audio.clone(),
            self.keyboard.clone(),
        );
        let id = id.to_string();
        menu::open(
            vec![
                MenuItem::command("Rename…", RENAME),
                MenuItem::command("Change Icon…", ICON),
                MenuItem::separator(),
                MenuItem::command("Ungroup", UNGROUP),
            ],
            Placement::Below(point(
                anchor.origin.x,
                anchor.origin.y + anchor.size.height + px(3.),
            )),
            move |command, cx| {
                let begin = match command {
                    RENAME => Begin::Rename,
                    ICON => Begin::ChooseIcon,
                    _ => {
                        state.update(cx, |state, cx| state.ungroup(&id, cx));
                        return;
                    }
                };
                let place = Place::Group(id);
                crate::control::toggle(place, begin, anchor, state, audio, keyboard, cx);
            },
            |_| {},
            cx,
        );
    }

    fn open_slot(&self) -> Option<usize> {
        self.open_menu
            .as_ref()
            .filter(|(_, menu)| menu.is_open())
            .map(|(slot, _)| *slot)
    }

    /// Opens the menu of a menu bar item; clicking the item of the menu that
    /// is already open closes it.
    fn toggle_menu(&mut self, slot: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_slot() == Some(slot) {
            if let Some((_, menu)) = self.open_menu.take() {
                menu.close(cx);
            }
            cx.notify();
            return;
        }
        self.show_menu(slot, window, cx);
    }

    /// While a menu is open, pointing at another title switches to its menu.
    fn hover_slot(&mut self, slot: usize, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.open_slot(), Some(open) if open != slot) {
            self.show_menu(slot, window, cx);
        }
    }

    /// Opens the menu of a menu bar item in place of the open one; the open
    /// one stays when the new one has nothing to show (the app's menu went
    /// away, or it did not answer).
    fn show_menu(&mut self, slot: usize, window: &mut Window, cx: &mut Context<Self>) {
        let anchor = self.menu_anchor(slot, window);
        let state = self.state.clone();
        let ctx = AppMenus::of(&state, self.screen, cx);
        let (active, backend) = (ctx.active, ctx.backend.clone());
        let bar = bar_titles(&ctx.titles);

        let (items, on_select): (Vec<MenuItem>, OnSelect) = match slot {
            SLOT_LOGO => {
                // One knead per click.
                self.animate_paw(Duration::ZERO, PAW_FRAMES / 2, cx);
                (
                    shell_menu(),
                    Box::new(move |id, cx| run_shell_command(id, &state, cx)),
                )
            }
            SLOT_APP => {
                let c = ctx.clone();
                (
                    ctx.app_menu(),
                    Box::new(move |id, cx| c.run(Title::App(usize::MAX), id, cx)),
                )
            }
            _ => {
                let Some((_, title)) = bar.get(slot - FIRST_TITLE_SLOT).cloned() else {
                    return;
                };
                let items = match title {
                    Title::Window => ctx.window_menu(),
                    Title::Help => ctx.help_menu(),
                    Title::App(index) => {
                        let (Some(id), Some(backend)) = (active, backend.clone()) else {
                            return;
                        };
                        match backend.menu_items(id, index) {
                            MenuOpen::Items(mut items) if !items.is_empty() => {
                                // The app's own Help gets About too.
                                if is_help_title(&ctx.titles[index])
                                    && let Some(about) = ctx.about_menu()
                                {
                                    items.push(MenuItem::separator());
                                    items.push(about);
                                }
                                items
                            }
                            _ => return,
                        }
                    }
                };
                let c = ctx.clone();
                (items, Box::new(move |id, cx| c.run(title, id, cx)))
            }
        };

        // Menu search lives in the app menu and in Help, as on macOS, and
        // finds commands of every menu, the ones the shell adds included.
        let searchable = slot == SLOT_APP
            || bar
                .get(slot.wrapping_sub(FIRST_TITLE_SLOT))
                .is_some_and(|(t, kind)| *kind == Title::Help || is_help_title(t));
        let search = (searchable && active.is_some()).then(|| {
            let loader = ctx.clone();
            let runner = ctx.clone();
            MenuSearch {
                load: Box::new(move || loader.search_entries()),
                invoke: Box::new(move |command, cx| runner.run_found(command, cx)),
            }
        });
        let view = cx.weak_entity();
        let on_close = move |cx: &mut App| {
            // Give the keyboard back to the app the menu belonged to,
            // unless another menu took over (switching between titles).
            if !menu::any_open()
                && let (Some(id), Some(backend)) = (active, backend.clone())
            {
                backend.activate(id);
                #[cfg(windows)]
                if id.backend == paw_core::BackendKind::Win32 {
                    paw_win32::detached_menu::popup_closed(id.raw);
                }
            }
            let _ = view.update(cx, |view, cx| {
                if view.open_slot().is_none() {
                    view.open_menu = None;
                }
                cx.notify();
            });
        };
        if let Some((_, menu)) = self.open_menu.take() {
            menu.close(cx);
        }
        let menu = menu::open_searchable(
            items,
            Placement::Below(anchor),
            search,
            on_select,
            on_close,
            cx,
        );
        self.open_menu = Some((slot, menu));
        cx.notify();
    }
}

const CMD_SETTINGS: u64 = 1;
const CMD_RELOAD: u64 = 2;
const CMD_RESTART_SHELL: u64 = 3;
const CMD_QUIT_SHELL: u64 = 4;
const CMD_SYSTEM_SETTINGS: u64 = 5;
const CMD_LOCK: u64 = 10;
const CMD_SIGN_OUT: u64 = 11;
const CMD_RESTART: u64 = 12;
const CMD_SHUT_DOWN: u64 = 13;
const CMD_APPS: u64 = 6;
const CMD_ABOUT: u64 = 7;
const CMD_TASK_MANAGER: u64 = 8;
const CMD_SETTINGS_FILE: u64 = 9;
const CMD_DISCOVER: u64 = 14;
const CMD_SPLIT_SCREEN: u64 = 15;
const CMD_SLEEP: u64 = 16;

/// The paw menu.
fn shell_menu() -> Vec<MenuItem> {
    let mut items = vec![
        MenuItem::command("Apps…", CMD_APPS).shortcut(APPS_SHORTCUT),
        MenuItem::separator(),
        MenuItem::command("System Settings…", CMD_SYSTEM_SETTINGS),
        // What macOS calls Force Quit…: see what runs, end what hangs.
        MenuItem::command("Task Manager…", CMD_TASK_MANAGER).shortcut(TASK_MANAGER_SHORTCUT),
        // With Alt held: the file the settings are kept in, as text.
        MenuItem::command("PawShell Settings…", CMD_SETTINGS)
            .alternate(MenuItem::command("Edit config.toml…", CMD_SETTINGS_FILE)),
        MenuItem::command("Reload Settings", CMD_RELOAD),
        MenuItem::separator(),
        MenuItem::command("Lock Screen", CMD_LOCK).shortcut_if(hint(Action::Lock)),
        // These end the session or the machine, or leave PawShell. A click
        // lets go; the row runs only once it has been held down. Restarting
        // the shell keeps the session, so it stays a plain command.
        MenuItem::command("Sign Out", CMD_SIGN_OUT).hold(),
        MenuItem::command("Restart", CMD_RESTART).hold(),
        MenuItem::command("Shut Down", CMD_SHUT_DOWN).hold(),
        MenuItem::separator(),
        MenuItem::command("Restart PawShell", CMD_RESTART_SHELL),
        MenuItem::command("Quit PawShell", CMD_QUIT_SHELL).hold(),
        MenuItem::separator(),
        MenuItem::command("Discover PawShell…", CMD_DISCOVER),
        MenuItem::command("About PawShell", CMD_ABOUT),
    ];
    if platform::can_sleep() {
        let lock = paw_core::MenuItemKind::Command(CMD_LOCK);
        let after = items.iter().position(|i| i.kind == lock);
        let at = after.map_or(0, |i| i + 1);
        items.insert(at, MenuItem::command("Sleep", CMD_SLEEP));
    }
    if split_screen().is_some() {
        // A group of its own, after Reload Settings.
        let reload = paw_core::MenuItemKind::Command(CMD_RELOAD);
        let after = items.iter().position(|i| i.kind == reload);
        let at = after.map_or(0, |i| i + 1);
        items.insert(at, MenuItem::separator());
        items.insert(at + 1, MenuItem::command("Split Screen…", CMD_SPLIT_SCREEN));
    }
    items
}

/// The program that splits the screen into several monitors, if it is
/// installed: it is built apart (experiments/split-screen).
fn split_screen() -> Option<std::path::PathBuf> {
    let name = format!("pawsplit{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::current_exe().ok()?.with_file_name(name);
    path.exists().then_some(path)
}

/// Shown next to "Apps…"; the key only works in shell mode (otherwise
/// Explorer's Start menu owns it), so it is a hint, not a promise.
const APPS_SHORTCUT: &str = "❖";
/// The system's own key for it (Windows: Ctrl+Shift+Esc).
const TASK_MANAGER_SHORTCUT: &str = "⌃⇧⎋";

thread_local! {
    /// The menu bars' clocks, on the screen, by their desktops' `screen`.
    static CLOCKS: RefCell<HashMap<Option<u64>, Bounds<Pixels>>> = RefCell::default();
}

/// Notification Center, under the clock of the monitor with the pointer.
pub fn toggle_center(cx: &mut App) {
    menu::close_all(cx);
    let here = platform::cursor_position().and_then(crate::screens::under);
    let anchor = CLOCKS.with_borrow(|all| all.get(&here).or(all.get(&None)).copied());
    if let Some(anchor) = anchor {
        crate::center::toggle(anchor, cx);
    }
}

fn run_shell_command(id: u64, state: &Entity<ShellState>, cx: &mut App) {
    match id {
        CMD_APPS => crate::apps::toggle(cx),
        CMD_ABOUT => crate::about::toggle(cx),
        CMD_DISCOVER => crate::discover::show(state.clone(), cx),
        CMD_SETTINGS => crate::settings::show(state.clone(), cx),
        CMD_SETTINGS_FILE => open_config_file(),
        CMD_SYSTEM_SETTINGS => {
            platform::open_system_settings();
        }
        CMD_TASK_MANAGER => platform::open_task_manager(),
        CMD_SPLIT_SCREEN => {
            if let Some(path) = split_screen() {
                let mut command = std::process::Command::new(&path);
                // On our compositor the split is its business; the editor's
                // window is still an X one.
                #[cfg(unix)]
                if let Some(client) = paw_wayland::client() {
                    paw_core::launch::widget_env(&mut command)
                        .env(paw_wayland::ipc::SOCKET, client.path());
                }
                match command.spawn() {
                    // Waited for, or it stays as a zombie once it ends.
                    Ok(mut child) => {
                        std::thread::spawn(move || {
                            let _ = child.wait();
                        });
                    }
                    Err(err) => log::error!("{}: {err}", path.display()),
                }
            }
        }
        CMD_RELOAD => {
            state.update(cx, |s, cx| s.reload_config(cx));
            crate::desktop_files::start(state.clone(), cx);
        }
        CMD_LOCK => platform::power(platform::Power::Lock),
        CMD_SLEEP => platform::power(platform::Power::Sleep),
        CMD_SIGN_OUT => platform::power(platform::Power::SignOut),
        CMD_RESTART => platform::power(platform::Power::Restart),
        CMD_SHUT_DOWN => platform::power(platform::Power::ShutDown),
        CMD_RESTART_SHELL => restart_shell(cx),
        CMD_QUIT_SHELL => {
            platform::exiting();
            cx.quit();
        }
        _ => {}
    }
}

/// Opens config.toml in the text editor (the settings in full).
pub fn open_config_file() {
    if let Some(path) = paw_core::config::Config::path() {
        if !path.exists() {
            paw_core::config::Config::load_or_create();
        }
        platform::open_path(&path);
    }
}

/// Starts PawShell again (pawsession does when it supervises us).
pub fn restart_shell(cx: &mut App) {
    // Restarting by hand is also how to try what failed again.
    platform::retry_immersive();
    if std::env::var_os("PAWSHELL_SUPERVISED").is_some() {
        // pawsession starts us again.
        platform::exit(RESTART_EXIT_CODE);
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut again = std::process::Command::new(exe);
        // Taken out of our environment at start.
        #[cfg(unix)]
        if let Some(client) = paw_wayland::client() {
            again.env(paw_wayland::ipc::SOCKET, client.path());
        }
        let _ = again.spawn();
    }
    platform::exiting();
    cx.quit();
}

/// Is this the app's Help menu title (in common languages)?
/// What a title of the menu bar opens: the app's own menu (its index in
/// the app's titles), or one the shell adds because the app has none.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Title {
    App(usize),
    Window,
    Help,
}

/// The titles shown after the app's name: the app's own, plus a Window
/// menu (before Help) and a Help menu when it has none, so the bar is never
/// empty.
fn bar_titles(titles: &[SharedString]) -> Vec<(SharedString, Title)> {
    let mut bar: Vec<(SharedString, Title)> = titles
        .iter()
        .enumerate()
        .map(|(i, t)| (t.clone(), Title::App(i)))
        .collect();
    let help = titles.iter().position(|t| is_help_title(t));
    if !titles.iter().any(|t| is_window_title(t)) {
        bar.insert(help.unwrap_or(bar.len()), ("Window".into(), Title::Window));
    }
    if help.is_none() {
        bar.push(("Help".into(), Title::Help));
    }
    bar
}

fn is_window_title(title: &str) -> bool {
    let title = title.trim().to_lowercase();
    matches!(
        title.as_str(),
        "window"
            | "windows"
            | "окно"
            | "вікно"
            | "fenster"
            | "fenêtre"
            | "ventana"
            | "finestra"
            | "janela"
            | "okno"
            | "fönster"
            | "窗口"
            | "ウィンドウ"
            | "창"
    )
}

const APP_HIDE: u64 = 1;
const APP_QUIT: u64 = 2;
const APP_HIDE_OTHERS: u64 = 3;
const APP_SHOW_ALL: u64 = 4;
/// The Desktop's own menu (no app active).
const DESKTOP_HIDE_ALL: u64 = 20;
const DESKTOP_BACKGROUND: u64 = 21;
const DESKTOP_ADD_FOLDER: u64 = 22;
/// Add Widget: the catalog's widgets from here on.
const DESKTOP_ADD_WIDGET: u64 = 40;
/// Shown in bold when no app is active: the desktop is (the Finder's place
/// on the Mac).
const DESKTOP_NAME: &str = "Desktop";
const APP_SHOW_IN_FOLDER: u64 = 5;
const WINDOW_MINIMIZE: u64 = 1;
const WINDOW_ZOOM: u64 = 2;
const WINDOW_FRONT: u64 = 3;
const WINDOW_LIST: u64 = 100;
const HELP_APP: u64 = 1;
const HELP_WEB: u64 = 2;

/// The active app's menus as the bar shows them, and how to run what is
/// chosen in them (or found by menu search).
struct AppMenus {
    state: Entity<ShellState>,
    active: Option<WindowId>,
    backend: Option<Arc<dyn paw_core::WindowBackend>>,
    name: String,
    titles: Vec<SharedString>,
    extras: Arc<paw_core::MenuExtras>,
    windows: Vec<(WindowId, String)>,
}

impl AppMenus {
    /// The menus of the app that has the focus, or had it last on this
    /// monitor.
    fn of(state: &Entity<ShellState>, screen: Option<u64>, cx: &App) -> Rc<Self> {
        let s = state.read(cx);
        let bar = s.bar_on(screen);
        let active = bar.window.filter(|id| s.window_info(*id).is_some());
        let backend = active.and_then(|id| s.backends.get(id.backend).cloned());
        let windows: Vec<(WindowId, String)> = s
            .dock_items()
            .into_iter()
            .find(|item| active.is_some_and(|id| item.windows.contains(&id)))
            .map(|item| item.windows)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|id| Some((id, s.window_info(id)?.title.clone())))
            .collect();
        Rc::new(AppMenus {
            state: state.clone(),
            active,
            backend,
            name: active
                .and_then(|id| s.app_name_of(id))
                .map(|n| n.to_string())
                .unwrap_or_else(|| DESKTOP_NAME.into()),
            titles: bar.titles,
            extras: bar.extras,
            windows,
        })
    }

    /// The whole menu bar as one menu (NeXTSTEP's main menu): the app
    /// menu, the app's own menus, Window and Help. Ids are those of menu
    /// search: run them with [`Self::run_found`].
    fn as_one_menu(&self) -> Vec<MenuItem> {
        let mut own = match (self.active, &self.backend) {
            (Some(id), Some(backend)) if !self.titles.is_empty() => backend.menu_all(id),
            _ => Vec::new(),
        };
        let mut items = vec![
            MenuItem::submenu("PawShell", tagged(shell_menu(), FOUND_PAW_MENU))
                .icon(paw_core::MenuIcon::Paw),
            MenuItem::submenu(self.name.clone(), tagged(self.app_menu(), FOUND_APP_MENU)),
        ];
        // The Desktop has only its own menu.
        let titles = if self.active.is_some() {
            bar_titles(&self.titles)
        } else {
            Vec::new()
        };
        for (title, kind) in titles {
            let item = match kind {
                Title::Window => MenuItem::submenu(
                    title.to_string(),
                    tagged(self.window_menu(), FOUND_WINDOW_MENU),
                ),
                Title::Help => {
                    MenuItem::submenu(title.to_string(), tagged(self.help_menu(), FOUND_HELP_MENU))
                }
                Title::App(index) => {
                    let Some(mut item) = own
                        .get_mut(index)
                        .map(|item| std::mem::replace(item, MenuItem::separator()))
                    else {
                        continue;
                    };
                    if is_help_title(&title)
                        && let (paw_core::MenuItemKind::Submenu(children), Some(about)) =
                            (&mut item.kind, self.about_menu())
                    {
                        children.push(MenuItem::separator());
                        children.push(about);
                    }
                    item
                }
            };
            items.push(item);
        }
        if self.active.is_some() {
            items.push(MenuItem::submenu(
                DESKTOP_NAME,
                tagged(self.desktop_menu(), FOUND_DESKTOP_MENU),
            ));
        }
        items
    }

    /// The Desktop's own menu, last in the main menu of any app.
    fn desktop_menu(&self) -> Vec<MenuItem> {
        let mut items = vec![
            MenuItem::command("Show All Windows", APP_SHOW_ALL),
            MenuItem::command("Hide All Windows", DESKTOP_HIDE_ALL),
            MenuItem::separator(),
            MenuItem::command("Change Desktop Background…", DESKTOP_BACKGROUND),
            MenuItem::command("Add Folder", DESKTOP_ADD_FOLDER),
        ];
        if let Some(add) = crate::widgets::add_menu(DESKTOP_ADD_WIDGET) {
            items.push(add);
        }
        items
    }

    fn run_desktop(&self, command: u64, cx: &mut App) {
        let s = self.state.read(cx);
        match command {
            APP_SHOW_ALL => {
                for w in s.minimized_windows() {
                    if let Some(b) = s.backends.get(w.backend) {
                        b.activate(w);
                    }
                }
            }
            // "Other apps" are all of them from the Desktop.
            DESKTOP_HIDE_ALL => {
                let mut all = s.other_apps_windows();
                all.extend(self.windows.iter().map(|(w, _)| *w));
                s.minimize_windows(&all)
            }
            DESKTOP_BACKGROUND => platform::open_background_settings(),
            DESKTOP_ADD_FOLDER => crate::desktop_files::add_folder(self.state.clone(), cx),
            n if n >= DESKTOP_ADD_WIDGET => {
                crate::widgets::add_from_menu((n - DESKTOP_ADD_WIDGET) as usize, cx)
            }
            _ => {}
        }
    }
}

/// Marks the shell's own commands with their menu, as menu search does;
/// the app's (tagged above 32 bits) stay as they are.
fn tagged(mut items: Vec<MenuItem>, tag: u64) -> Vec<MenuItem> {
    fn walk(items: &mut [MenuItem], tag: u64) {
        for item in items {
            match &mut item.kind {
                paw_core::MenuItemKind::Command(id) if *id != 0 && *id <= u32::MAX as u64 => {
                    *id |= FOUND_SHELL | tag
                }
                paw_core::MenuItemKind::Submenu(children) => walk(children, tag),
                _ => {}
            }
        }
    }
    walk(&mut items, tag);
    items
}

/// Menu search results carry where they come from: the app's own menus
/// keep their ids, the shell's are tagged with their menu.
const FOUND_SHELL: u64 = 0xFE << 56;
const FOUND_APP_MENU: u64 = 1 << 16;
const FOUND_WINDOW_MENU: u64 = 2 << 16;
const FOUND_HELP_MENU: u64 = 3 << 16;
const FOUND_PAW_MENU: u64 = 4 << 16;
const FOUND_DESKTOP_MENU: u64 = 5 << 16;

impl AppMenus {
    fn has_own_window_menu(&self) -> bool {
        self.titles.iter().any(|t| is_window_title(t))
    }

    /// "About <app>": what its executable says about it, and where it is.
    /// Its command is tagged as found by search, so it runs from any menu.
    fn about_menu(&self) -> Option<MenuItem> {
        let info = &self.extras.info;
        let mut about = Vec::new();
        for line in [&info.description, &info.publisher, &info.copyright]
            .into_iter()
            .flatten()
        {
            about.push(MenuItem::command(line.clone(), 0).disabled());
        }
        if let Some(version) = &info.version {
            about.insert(
                info.description.is_some() as usize,
                MenuItem::command(format!("Version {version}"), 0).disabled(),
            );
        }
        if info.path.is_some() {
            if !about.is_empty() {
                about.push(MenuItem::separator());
            }
            about.push(MenuItem::command(
                format!("Show in {}", platform::FILE_MANAGER),
                FOUND_SHELL | FOUND_APP_MENU | APP_SHOW_IN_FOLDER,
            ));
        }
        (!about.is_empty()).then(|| MenuItem::submenu(format!("About {}", self.name), about))
    }

    /// The menu under the app's name: what its taskbar button offers (jump
    /// list), hiding, quitting.
    fn app_menu(&self) -> Vec<MenuItem> {
        if self.active.is_none() {
            return self.desktop_menu();
        }
        let name = &self.name;
        let mut items = Vec::new();
        let extras = &self.extras;
        if !extras.tasks.is_empty() || !extras.recent.is_empty() {
            items.extend(extras.tasks.iter().cloned());
            items.extend(extras.recent.iter().cloned());
            items.push(MenuItem::separator());
        }
        // With a Window menu of its own, the app's window commands come here.
        if self.has_own_window_menu() && !extras.window_commands.is_empty() {
            items.extend(extras.window_commands.iter().cloned());
            items.push(MenuItem::separator());
        }
        items.extend([
            MenuItem::command(format!("Hide {name}"), APP_HIDE).shortcut_if(hint(Action::Hide)),
            MenuItem::command("Hide Others", APP_HIDE_OTHERS).shortcut_if(hint(Action::HideOthers)),
            MenuItem::command("Show All", APP_SHOW_ALL),
            MenuItem::separator(),
            MenuItem::command(format!("Quit {name}"), APP_QUIT).shortcut_if(hint(Action::Quit)),
        ]);
        items
    }

    /// Window, for apps without one: the window commands, the app's own
    /// window menu commands, and its windows.
    fn window_menu(&self) -> Vec<MenuItem> {
        // Windows' own keys; on X11 the ones pawshell-session's Openbox
        // configuration binds (packaging/openbox/rc.xml).
        let key = if cfg!(windows) { "Win" } else { "Super" };
        let mut items = vec![
            MenuItem::command("Minimize", WINDOW_MINIMIZE).shortcut(format!("{key}+Down")),
            MenuItem::command("Zoom", WINDOW_ZOOM).shortcut(format!("{key}+Up")),
        ];
        if !self.extras.window_commands.is_empty() {
            items.push(MenuItem::separator());
            items.extend(self.extras.window_commands.iter().cloned());
        }
        if !self.windows.is_empty() {
            items.push(MenuItem::separator());
            for (i, (id, title)) in self.windows.iter().enumerate() {
                let title = if title.is_empty() { "Untitled" } else { title };
                items.push(
                    MenuItem::command(title, WINDOW_LIST + i as u64)
                        .checked(Some(*id) == self.active),
                );
            }
        }
        items.push(MenuItem::separator());
        items.push(MenuItem::command("Bring All to Front", WINDOW_FRONT));
        items
    }

    /// Help, for apps without one: menu search (added by the menu), the
    /// app's own help, the web.
    fn help_menu(&self) -> Vec<MenuItem> {
        let name = &self.name;
        let mut items = vec![
            MenuItem::command(format!("{name} Help"), HELP_APP).shortcut("F1"),
            MenuItem::command(format!("Search the Web for “{name}”"), HELP_WEB),
        ];
        items.extend(
            self.about_menu()
                .map(|about| [MenuItem::separator(), about])
                .into_iter()
                .flatten(),
        );
        items
    }

    /// Every command menu search can find: the app's own menus, then the
    /// ones the shell adds.
    fn search_entries(&self) -> Vec<paw_core::MenuSearchEntry> {
        let mut out = match (self.active, &self.backend) {
            (Some(id), Some(backend)) if !self.titles.is_empty() => backend.menu_search(id),
            _ => Vec::new(),
        };
        let bar = if self.active.is_some() {
            bar_titles(&self.titles)
        } else {
            Vec::new()
        };
        let mut ours = vec![(self.name.clone(), FOUND_APP_MENU, self.app_menu())];
        if bar.iter().any(|(_, t)| *t == Title::Window) {
            ours.push(("Window".into(), FOUND_WINDOW_MENU, self.window_menu()));
        }
        if bar.iter().any(|(_, t)| *t == Title::Help) {
            ours.push(("Help".into(), FOUND_HELP_MENU, self.help_menu()));
        } else if let Some(about) = self.about_menu() {
            ours.push(("Help".into(), FOUND_HELP_MENU, vec![about]));
        }
        if self.active.is_some() {
            ours.push((DESKTOP_NAME.into(), FOUND_DESKTOP_MENU, self.desktop_menu()));
        }
        for (title, tag, items) in ours {
            let mut found = Vec::new();
            paw_core::menu::collect_search_entries(&items, &mut vec![title], &mut found);
            out.extend(
                found
                    .into_iter()
                    .filter(|e| e.enabled && !e.label.is_empty())
                    .map(|mut e| {
                        // The app's tagged extras go back as they are.
                        if e.command <= u32::MAX as u64 {
                            e.command |= FOUND_SHELL | tag;
                        }
                        e
                    }),
            );
        }
        out
    }

    /// Runs a command found by menu search.
    fn run_found(&self, command: u64, cx: &mut App) {
        if command & (0xFF << 56) == FOUND_SHELL {
            let id = command & 0xFFFF;
            if command & 0xFF_0000 == FOUND_PAW_MENU {
                return run_shell_command(id, &self.state, cx);
            }
            if command & 0xFF_0000 == FOUND_DESKTOP_MENU {
                return self.run_desktop(id, cx);
            }
            let title = match command & 0xFF_0000 {
                FOUND_APP_MENU => Title::App(usize::MAX),
                FOUND_WINDOW_MENU => Title::Window,
                _ => Title::Help,
            };
            self.run(title, id, cx);
        } else {
            self.to_app(command);
        }
    }

    /// Sends a command of the app's own menus (or its extras) to it.
    fn to_app(&self, command: u64) {
        if let (Some(id), Some(backend)) = (self.active, &self.backend) {
            backend.activate(id);
            backend.invoke_menu(id, command);
        }
    }

    /// Runs `command` chosen in the menu `title` (`App(usize::MAX)`: the
    /// menu under the app's name).
    fn run(&self, title: Title, command: u64, cx: &mut App) {
        // The shell's own items placed in another menu (About in the app's
        // Help) say which menu they belong to.
        if command & (0xFF << 56) == FOUND_SHELL {
            return self.run_found(command, cx);
        }
        // Commands the backend found (window menu, jump list) carry ids
        // above 32 bits: they go to the app whatever the menu.
        if command > u32::MAX as u64 {
            return self.to_app(command);
        }
        if self.active.is_none() && title == Title::App(usize::MAX) {
            return self.run_desktop(command, cx);
        }
        let (Some(id), Some(backend)) = (self.active, self.backend.clone()) else {
            return;
        };
        let s = self.state.read(cx);
        let windows: Vec<WindowId> = self.windows.iter().map(|(w, _)| *w).collect();
        match title {
            Title::App(usize::MAX) => match command {
                APP_HIDE => s.minimize_windows(&windows),
                APP_HIDE_OTHERS => s.minimize_windows(&s.other_apps_windows()),
                APP_SHOW_ALL => {
                    for w in s.minimized_windows() {
                        if let Some(b) = s.backends.get(w.backend) {
                            b.activate(w);
                        }
                    }
                }
                APP_QUIT => s.close_windows(&windows),
                APP_SHOW_IN_FOLDER => {
                    if let Some(folder) = self.extras.info.path.as_deref().and_then(|p| p.parent())
                    {
                        platform::open_path(folder);
                    }
                }
                _ => {}
            },
            Title::App(_) => self.to_app(command),
            Title::Window => match command {
                WINDOW_MINIMIZE => backend.minimize(id),
                WINDOW_ZOOM => backend.zoom(id),
                WINDOW_FRONT => {
                    // The others of this desktop first, the focused one last.
                    let here = |w| s.window_info(w).is_some_and(|i| !i.elsewhere);
                    for (other, _) in self.windows.iter().filter(|(w, _)| *w != id && here(*w)) {
                        backend.activate(*other);
                    }
                    backend.activate(id);
                }
                n if n >= WINDOW_LIST => {
                    if let Some((w, _)) = self.windows.get((n - WINDOW_LIST) as usize)
                        && let Some(b) = s.backends.get(w.backend)
                    {
                        b.activate(*w);
                    }
                }
                _ => {}
            },
            Title::Help => match command {
                HELP_APP => backend.app_help(id),
                HELP_WEB => {
                    let query: String = format!("{} help", self.name)
                        .chars()
                        .filter(|c| c.is_alphanumeric() || *c == ' ')
                        .map(|c| if c == ' ' { '+' } else { c })
                        .collect();
                    platform::open_path(std::path::Path::new(&format!(
                        "https://www.google.com/search?q={query}"
                    )));
                }
                _ => {}
            },
        }
    }
}

fn is_help_title(title: &str) -> bool {
    let title = title.trim().trim_end_matches('…').to_lowercase();
    matches!(
        title.as_str(),
        "help"
            | "?"
            | "справка"
            | "помощь"
            | "довідка"
            | "hilfe"
            | "aide"
            | "ayuda"
            | "aiuto"
            | "ajuda"
            | "pomoc"
            | "hjälp"
            | "help & feedback"
            | "帮助"
            | "ヘルプ"
            | "도움말"
    )
}

/// Records an element's window-relative bounds into `slot` when painted.
fn track_bounds(store: &Rc<RefCell<Vec<Bounds<Pixels>>>>, slot: usize) -> impl IntoElement {
    let store = store.clone();
    canvas(
        move |bounds, _, _| {
            let mut store = store.borrow_mut();
            if store.len() <= slot {
                store.resize(slot + 1, Bounds::default());
            }
            store[slot] = bounds;
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

impl DesktopView {
    /// The program to be kept from sign-in if the status item `key` is let
    /// go at `at` (in this window): over the dock's Trash, or with Super
    /// held anywhere out of the menu bar.
    fn trashes(
        &self,
        key: &str,
        at: gpui::Point<gpui::Pixels>,
        window: &Window,
        cx: &App,
    ) -> Option<String> {
        let pulled = window.modifiers().platform;
        if pulled {
            // Let go later, the key is not a tap that opens Apps.
            platform::launcher_key_used();
        }
        let height = self.state.read(cx).config.menubar.height;
        let out = !(0. ..=height).contains(&f32::from(at.y));
        let trashed = crate::dock::over_trash(window.bounds().origin + at) || (pulled && out);
        let program = paw_core::tray::program_of(key).filter(|_| trashed)?;
        Some(program.to_string())
    }

    /// Lights the dock's Trash, or not.
    fn light_trash(&mut self, lit: bool, cx: &mut Context<Self>) {
        if self.state.read(cx).trash_lit != lit {
            self.state.update(cx, |state, cx| {
                state.trash_lit = lit;
                cx.notify();
            });
        }
    }
}

impl DesktopView {
    /// The whole display this desktop is on, in physical px.
    fn display_frame(&self, window: &Window, cx: &App) -> Option<(i32, i32, i32, i32)> {
        if let Some(frame) = crate::screens::frame(self.screen) {
            return Some(frame);
        }
        let screen = window.display(cx)?.bounds();
        let scale = window.scale_factor();
        Some((
            (f32::from(screen.origin.x) * scale).round() as i32,
            (f32::from(screen.origin.y) * scale).round() as i32,
            (f32::from(screen.size.width) * scale).round() as i32,
            (f32::from(screen.size.height) * scale).round() as i32,
        ))
    }

    /// The menu bar's colours go by the primary display, if this is on it.
    fn tell_primary_display(&self, window: &Window, cx: &mut Context<Self>) {
        let here = window.display(cx).map(|d| d.id());
        if self.screen.is_none() && here == cx.primary_display().map(|d| d.id()) {
            let scale = window.scale_factor();
            self.state
                .update(cx, |state, cx| state.primary_display_changed(scale, cx));
        }
    }

    /// Opened at its display's size, the window keeps covering it when the
    /// size changes; otherwise the menu bar's right end (tray, clock) is
    /// left beyond a smaller screen. Moved outside of rendering: moving a
    /// window sends it messages.
    fn fit_display(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(frame) = self.display_frame(window, cx) else {
            return;
        };
        if self.frame == Some(frame) {
            return;
        }
        log::info!("desktop: display is now {frame:?}; fitting the window");
        self.frame = Some(frame);
        self.state.read(cx).share_wallpapers();
        self.tell_primary_display(window, cx);
        let handle = platform::native_handle(window);
        cx.spawn(async move |_, cx| {
            platform::set_frame(handle, frame.0, frame.1, frame.2, frame.3, 0);
            // The dock places itself when drawn: at the new bottom now.
            cx.update(|cx| cx.refresh_windows());
        })
        .detach();
    }
}

impl Render for DesktopView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.fit_display(window, cx);
        let x_desktop = {
            let ids = self.state.read(cx).x_desktop.clone();
            let origin = window.bounds().origin;
            self.x_desktop.layer(&ids, origin, window, cx)
        };
        let unseen = crate::notify::history(cx).read(cx).unseen > 0;
        let screen = self.screen;
        let state = self.state.read(cx);
        let bar_colors = MenuBarColors::over(state.bright_menubar);
        let config = &state.config.menubar;
        let clock: SharedString = jiff::Zoned::now()
            .strftime(&config.clock_format)
            .to_string()
            .into();

        let open_slot = self.open_slot();
        let menu_item = |slot: usize, label: AnyElement, bold: bool| {
            div()
                .id(("menubar", slot))
                .relative()
                .h_full()
                .flex()
                .items_center()
                .px(px(9.))
                .rounded_full()
                .when(bold, |d| d.font_weight(FontWeight::BOLD))
                // Like macOS: no hover effect, only the open menu's title
                // sits in a capsule.
                .when(open_slot == Some(slot), |d| d.bg(bar_colors.highlight))
                .child(track_bounds(&self.item_bounds, slot))
                .child(label)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.toggle_menu(slot, window, cx)
                    }),
                )
                .on_mouse_move(
                    cx.listener(move |this, _, window, cx| this.hover_slot(slot, window, cx)),
                )
        };

        let mut bar = div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(config.height))
            .px(px(6.))
            .py(px(2.))
            .flex()
            .items_center()
            .text_color(bar_colors.text)
            .text_size(px(13.5))
            .child(menu_item(
                SLOT_LOGO,
                img(paw_ui::round_paw(self.paw_frame, PAW_SIZE, window))
                    .size(px(PAW_SIZE))
                    .into_any_element(),
                false,
            ));

        // No app active: the Desktop's own menu, as the Finder's on the Mac.
        let app = state.bar_on(self.screen);
        let name = app.window.and_then(|id| state.app_name_of(id));
        let desktop = name.is_none();
        let name = name.unwrap_or_else(|| DESKTOP_NAME.into());
        bar = bar.child(menu_item(SLOT_APP, name.into_any_element(), true));
        if !desktop {
            for (i, (title, _)) in bar_titles(&app.titles).into_iter().enumerate() {
                bar = bar.child(menu_item(
                    FIRST_TITLE_SLOT + i,
                    title.into_any_element(),
                    false,
                ));
            }
        }

        #[cfg(windows)]
        if state.native_menus_enabled() {
            paw_win32::detached_menu::present(
                state.native_menu_target(),
                state.menu_titles.iter().map(|s| s.as_ref()),
            );
        }

        bar = bar.child(div().flex_1());

        // Status items: app icons and our own, in the remembered order;
        // drag one onto another to put it there.
        enum Status<'a> {
            Tray(&'a crate::state::TrayItem),
            Battery(&'a Battery),
            Volume(&'a AudioState),
            Keyboard(SharedString),
            Group(&'a tiles::Group),
        }
        let mut status: Vec<(SharedString, Status)> = state
            .tray
            .iter()
            .map(|item| (item.key.clone(), Status::Tray(item)))
            .collect();
        if let Some(battery) = &state.battery {
            status.push((BATTERY_KEY.into(), Status::Battery(battery)));
        }
        if let Some(audio) = &self.audio {
            status.push((VOLUME_KEY.into(), Status::Volume(audio)));
        }
        if let Some(layout) = self.keyboard.clone() {
            status.push((KEYBOARD_KEY.into(), Status::Keyboard(layout)));
        }
        // Groups with something in them that is there now.
        let groups: Vec<&tiles::Group> = config
            .groups
            .iter()
            .filter(|g| {
                status
                    .iter()
                    .any(|(key, _)| g.items.iter().any(|k| k == key.as_ref()))
            })
            .collect();
        // Those kept in a panel are shown there instead.
        status.retain(|(key, _)| !state.is_kept(key));
        status.extend(
            groups
                .into_iter()
                .map(|group| (group.id.clone().into(), Status::Group(group))),
        );
        state.sort_status(&mut status, |(key, _)| key.as_ref());
        let shown: Rc<Vec<String>> = Rc::new(status.iter().map(|(k, _)| k.to_string()).collect());
        let drop_marker = bar_colors.text;
        let pills = crate::monitor::pills(cx.entity_id().as_u64() as usize, bar_colors.text, cx);
        bar = bar.children(pills);
        // While an item is dragged: a plus left of them all, where letting
        // it go makes a group of it.
        let dragging_item = self.dragging_item && cx.has_active_drag();
        if dragging_item {
            let (state_entity, shown) = (self.state.clone(), shown.clone());
            bar = bar.child(
                div()
                    .id("new-group")
                    .h(px(20.))
                    .w(px(28.))
                    .mx(px(4.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .border_1()
                    .border_dashed()
                    .border_color(drop_marker.opacity(0.6))
                    .child(
                        svg()
                            .path(paw_ui::status_icon("plus"))
                            .size(px(13.))
                            .text_color(drop_marker),
                    )
                    .drag_over::<DraggedStatus>(move |style, _, _, _| {
                        style.bg(drop_marker.opacity(0.3))
                    })
                    .on_drop(move |dragged: &DraggedStatus, _, cx| {
                        state_entity.update(cx, |state, cx| {
                            state.new_group(&dragged.key, &shown, cx);
                        });
                    }),
            );
        }
        for (key, item) in status {
            let (content, preview) = match item {
                Status::Tray(item) => {
                    let id = item.id;
                    let icon = if self.hovered_tray == Some(id) {
                        &item.icon
                    } else {
                        &item.muted
                    };
                    let element = div()
                        .id(("tray", id as usize))
                        .h_full()
                        .px(px(5.))
                        .flex()
                        .items_center()
                        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                            let now = if *hovered {
                                Some(id)
                            } else if this.hovered_tray == Some(id) {
                                None
                            } else {
                                this.hovered_tray
                            };
                            if now != this.hovered_tray {
                                this.hovered_tray = now;
                                cx.notify();
                            }
                        }))
                        .child(match icon {
                            Some(icon) => img(icon.clone()).size(px(16.)).into_any_element(),
                            None => div().size(px(16.)).into_any_element(),
                        })
                        .child(platform::tray_place(id))
                        // A click, not a press: a press may start a drag.
                        .on_click(move |event: &ClickEvent, window, cx| {
                            if event.is_right_click() {
                                return;
                            }
                            menu::close_all(cx);
                            let kind = if event.click_count() >= 2 {
                                TrayClick::Double
                            } else {
                                TrayClick::Primary
                            };
                            platform::tray_click(id, kind, window);
                        })
                        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                            cx.stop_propagation();
                            menu::close_all(cx);
                            platform::tray_click(id, TrayClick::Secondary, window);
                        });
                    (element, DragPreview::Image(item.icon.clone()))
                }
                Status::Battery(battery) => {
                    let bounds = self.battery_bounds.clone();
                    let element = div()
                        .id("battery")
                        .h_full()
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .when(config.battery_percent, |d| {
                            d.child(
                                div()
                                    .text_size(px(12.))
                                    .child(format!("{}%", battery.percent())),
                            )
                        })
                        .child(crate::battery::icon(battery, bar_colors.text))
                        .child(
                            canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                                .absolute()
                                .size_full(),
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.battery_menu(window, cx);
                        }));
                    let preview = DragPreview::Svg(paw_ui::status_icon("battery"));
                    (element, preview)
                }
                Status::Volume(audio) => {
                    let icon = paw_ui::volume_icon(audio.volume, audio.muted);
                    let bounds = self.volume_bounds.clone();
                    let element = div()
                        .id("volume")
                        .h_full()
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .child(svg().path(icon).size(px(16.)).text_color(bar_colors.text))
                        .child(
                            canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                                .absolute()
                                .size_full(),
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            menu::close_all(cx);
                            if let Some(audio) = this.audio.clone() {
                                let b = this.volume_bounds.get();
                                let anchor = Bounds {
                                    origin: window.bounds().origin + b.origin,
                                    size: b.size,
                                };
                                crate::sound::toggle(anchor, audio, cx);
                            }
                        }))
                        .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                            let dy = f32::from(event.delta.pixel_delta(px(20.)).y);
                            if let Some(audio) = this.audio.as_mut()
                                && dy != 0.
                            {
                                audio.volume = (audio.volume + dy.signum() * 0.02).clamp(0., 1.);
                                audio.muted = false;
                                platform::change_audio(platform::AudioChange::Volume(audio.volume));
                                cx.notify();
                            }
                        }));
                    (element, DragPreview::Svg(icon))
                }
                Status::Keyboard(layout) => {
                    // A small filled badge, like the input source on macOS.
                    let element = div()
                        .id("keyboard")
                        .h_full()
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .h(px(16.))
                                .min_w(px(20.))
                                .px(px(3.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.))
                                .bg(bar_colors.text)
                                .text_color(if state.bright_menubar {
                                    gpui::hsla(0., 0., 1., 1.)
                                } else {
                                    gpui::hsla(0., 0., 0., 0.85)
                                })
                                .text_size(px(10.5))
                                .font_weight(FontWeight::BOLD)
                                .child(layout.clone()),
                        )
                        .on_click(|_, _, _| platform::next_keyboard_layout())
                        .on_mouse_down(MouseButton::Right, |_, _, cx| {
                            cx.stop_propagation();
                            menu::close_all(cx);
                            platform::show_virtual_keyboard();
                        });
                    (element, DragPreview::Text(layout))
                }
                Status::Group(group) => {
                    let icon = state.group_icon(group);
                    let preview = match &icon {
                        GroupIcon::Svg(path) => DragPreview::Svg(path),
                        GroupIcon::Image(image) => DragPreview::Image(Some(image.clone())),
                    };
                    let (id, bounds) = (group.id.clone(), self.group_bounds.clone());
                    let (clicked, asked) = (id.clone(), id.clone());
                    let element = div()
                        .id(SharedString::from(id.clone()))
                        .h_full()
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .child(match icon {
                            GroupIcon::Svg(path) => svg()
                                .path(path)
                                .size(px(16.))
                                .text_color(bar_colors.text)
                                .into_any_element(),
                            GroupIcon::Image(image) => img(image).size(px(16.)).into_any_element(),
                        })
                        .child(
                            canvas(
                                move |b, _, _| {
                                    bounds.borrow_mut().insert(id.clone(), b);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .size_full(),
                        )
                        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                            if !event.is_right_click() {
                                menu::close_all(cx);
                                this.open_group(&clicked, Begin::Look, window, cx);
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                menu::close_all(cx);
                                this.group_menu(&asked, window, cx);
                            }),
                        );
                    (element, preview)
                }
            };
            let dragged = DraggedStatus {
                key: key.clone(),
                preview,
                color: bar_colors.text,
                source: window.window_handle().window_id(),
            };
            let target = key.clone();
            let into_group = tiles::is_group(&key);
            let shown = shown.clone();
            let state_entity = self.state.clone();
            bar = bar.child(
                content
                    .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                    .drag_over::<DraggedStatus>(move |style, dragged, _, _| {
                        if into_group && !tiles::is_group(&dragged.key) {
                            style.bg(drop_marker.opacity(0.25)).rounded(px(5.))
                        } else {
                            style.border_l_2().border_color(drop_marker)
                        }
                    })
                    .on_drop(move |dragged: &DraggedStatus, _, cx| {
                        if dragged.key == target {
                            return;
                        }
                        state_entity.update(cx, |state, cx| {
                            // Onto a group: into it.
                            if into_group && !tiles::is_group(&dragged.key) {
                                let group = Place::Group(target.to_string());
                                state.put_item(&dragged.key, &group, cx);
                                return;
                            }
                            state.move_status(&dragged.key, Some(&target), &shown);
                            cx.notify();
                        });
                    }),
            );
        }
        // Control Center: its icon, and where to drop items to keep in it.
        {
            let state_entity = self.state.clone();
            let bounds = self.control_bounds.clone();
            bar = bar.child(
                div()
                    .id("control-center")
                    .h_full()
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .child(
                        svg()
                            .path(paw_ui::status_icon("control-center"))
                            .size(px(16.))
                            .text_color(bar_colors.text),
                    )
                    .child(
                        canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    // Lit up while there is something to put in it.
                    .when(dragging_item, |d| {
                        d.bg(drop_marker.opacity(0.12)).rounded(px(5.))
                    })
                    .drag_over::<DraggedStatus>(move |style, dragged, _, _| {
                        if tiles::is_group(&dragged.key) {
                            return style;
                        }
                        style.bg(drop_marker.opacity(0.3)).rounded(px(5.))
                    })
                    .on_drop(move |dragged: &DraggedStatus, _, cx| {
                        state_entity.update(cx, |state, cx| {
                            state.put_item(&dragged.key, &Place::ControlCenter, cx);
                        });
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        menu::close_all(cx);
                        let b = this.control_bounds.get();
                        let anchor = Bounds {
                            origin: window.bounds().origin + b.origin,
                            size: b.size,
                        };
                        crate::control::toggle(
                            Place::ControlCenter,
                            Begin::Look,
                            anchor,
                            this.state.clone(),
                            this.audio.clone(),
                            this.keyboard.clone(),
                            cx,
                        );
                    })),
            );
        }
        // Dropped on the clock: last, next to it.
        let clock = {
            let shown = shown.clone();
            let state_entity = self.state.clone();
            div()
                .id("clock")
                .relative()
                .h_full()
                .px(px(10.))
                .flex()
                .items_center()
                .gap(px(6.))
                .child(clock)
                // Its place is always kept: the bar does not shift when it
                // comes or goes.
                .child(
                    div()
                        .size(px(6.))
                        .flex_none()
                        .rounded_full()
                        .when(unseen, |d| d.bg(bar_colors.text)),
                )
                .child(
                    canvas(
                        move |b, window, _| {
                            let origin = window.bounds().origin + b.origin;
                            let clock = Bounds { origin, ..b };
                            CLOCKS.with_borrow_mut(|all| all.insert(screen, clock));
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    toggle_center(cx);
                }))
                .drag_over::<DraggedStatus>(move |style, _, _, _| {
                    style.border_l_2().border_color(drop_marker)
                })
                .on_drop(move |dragged: &DraggedStatus, _, cx| {
                    state_entity.update(cx, |state, cx| {
                        state.move_status(&dragged.key, None, &shown);
                        cx.notify();
                    });
                })
        };
        bar = bar.child(clock);

        let now = Instant::now();
        // First the background alone, then the menu bar (and the dock).
        let come = state.bars_since().map_or(0., |since| {
            let gone = now.saturating_duration_since(since).as_secs_f32();
            let left = 1. - (gone / BAR_COMES_IN.as_secs_f32()).min(1.);
            1. - left * left * left
        });
        if come < 1. {
            bar = bar.top(px((come - 1.) * config.height)).opacity(come);
        }
        if state.bars_since().is_some() {
            if come < 1. {
                window.request_animation_frame();
            }
        } else if self.screen.is_none() && state.background_started(self.monitor.as_deref()) {
            // This frame is on the screen once the next one has been and
            // the one after that begins.
            let state = self.state.clone();
            window.on_next_frame(move |window, _| {
                window.on_next_frame(move |_, cx| {
                    state.update(cx, |state, cx| state.bring_in_bars(cx));
                });
            });
        }
        let wallpapers = state.wallpaper_layers(self.monitor.as_deref(), now);
        if wallpapers.len() > 1 {
            // Another background is fading in.
            window.request_animation_frame();
        }

        div()
            .size_full()
            .relative()
            .font_family(ui_font())
            .bg(rgb(wallpapers[0].wallpaper.color))
            .on_drop(cx.listener(|_, paths: &gpui::ExternalPaths, _, cx| {
                crate::desktop_files::receive(paths, None, cx);
            }))
            // A click on the wallpaper (or empty menu bar) dismisses menus;
            // a right click shows the focused app's menu there.
            // Never takes the focus from the app: the desktop shows as
            // active only when nothing else is (see the tracker).
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                crate::desktop_files::deselect(cx);
                menu::close_all(cx)
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                    menu::close_all(cx);
                    view.show_main_menu(event.position, window, cx);
                }),
            )
            // A tray icon dropped on the dock's Trash, or anywhere out of
            // the menu bar with Super held: its app no longer starts at
            // sign-in, and quits now.
            // While one is carried: the Trash lights up when letting go
            // would do that.
            .on_drag_move::<DraggedStatus>(cx.listener(
                |view, event: &gpui::DragMoveEvent<DraggedStatus>, window, cx| {
                    let key = event.drag(cx).key.clone();
                    let item = !tiles::is_group(&key);
                    if view.dragging_item != item {
                        view.dragging_item = item;
                        cx.notify();
                    }
                    let lit = view
                        .trashes(&key, event.event.position, window, cx)
                        .is_some();
                    view.light_trash(lit, cx);
                },
            ))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    view.dragging_item = false;
                    view.light_trash(false, cx)
                }),
            )
            .on_drop(cx.listener(|view, dragged: &DraggedStatus, window, cx| {
                view.light_trash(false, cx);
                let at = window.mouse_position();
                let Some(program) = view.trashes(&dragged.key, at, window, cx) else {
                    return;
                };
                let app = view
                    .state
                    .read(cx)
                    .tray
                    .iter()
                    .find(|t| t.key == dragged.key)
                    .map(|t| t.app.to_string())
                    .filter(|a| !a.is_empty())
                    .unwrap_or_else(|| program.clone());
                view.state
                    .update(cx, |state, cx| state.block_tray_app(&program, cx));
                // Said so: the icon only disappears once the app has quit.
                crate::notify::show(
                    paw_core::Notification {
                        buttons: Vec::new(),
                        app: "PawShell".into(),
                        title: format!("{app} won't open at login"),
                        body: "Moved to the Trash: it quits now. To let it start again, \
                               see Tray in PawShell Settings."
                            .into(),
                        icon: None,
                        target: paw_core::NotificationTarget::None,
                    },
                    cx,
                );
            }))
            .children(wallpaper_layers(wallpapers, now, window, cx))
            // X clients' desktop windows, over the picture and under the
            // menu bar (`xdesktop`).
            .when_some(x_desktop, |d, layer| d.child(layer))
            .when_some(self.widgets.clone(), |d, widgets| d.child(widgets))
            .child(bar)
    }
}

/// Keys of our own status items (see `MenuBarConfig::status_order`).
pub(crate) const BATTERY_KEY: &str = "pawshell:battery";
pub(crate) const VOLUME_KEY: &str = "pawshell:volume";
pub(crate) const KEYBOARD_KEY: &str = "pawshell:keyboard";

/// What the pointer carries while a status item is dragged.
#[derive(Clone)]
pub(crate) struct DraggedStatus {
    pub key: SharedString,
    pub preview: DragPreview,
    pub color: gpui::Hsla,
    /// The window it is dragged in: GPUI paints a drag in every window
    /// that draws meanwhile, at that window's last pointer (the dock draws
    /// all the time); only here is it shown.
    pub source: gpui::WindowId,
}

#[derive(Clone)]
pub(crate) enum DragPreview {
    Image(Option<Arc<gpui::RenderImage>>),
    Svg(&'static str),
    Text(SharedString),
}

impl Render for DraggedStatus {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if window.window_handle().window_id() != self.source {
            return div();
        }
        let item = div().opacity(0.85).text_color(self.color);
        match &self.preview {
            DragPreview::Image(Some(icon)) => item.child(img(icon.clone()).size(px(16.))),
            DragPreview::Image(None) => item.size(px(16.)),
            DragPreview::Svg(path) => {
                item.child(svg().path(*path).size(px(16.)).text_color(self.color))
            }
            DragPreview::Text(text) => item
                .text_size(px(10.5))
                .font_weight(FontWeight::BOLD)
                .child(text.clone()),
        }
    }
}

/// The backgrounds to draw, each as far as it has faded in over the one
/// before. The lowest one's colour is the desktop's own.
fn wallpaper_layers(layers: &[Layer], now: Instant, window: &Window, cx: &App) -> Vec<AnyElement> {
    let mut drawn = Vec::new();
    for (i, layer) in layers.iter().enumerate() {
        let picture = wallpaper_picture(layer, window, cx);
        if i == 0 {
            drawn.extend(picture);
            continue;
        }
        // The colour only if any of it is to be seen: it would darken a
        // picture half there.
        let covered = layer.picture().is_some_and(|p| p.opaque)
            && matches!(
                layer.wallpaper.fit,
                WallpaperFit::Fill
                    | WallpaperFit::Stretch
                    | WallpaperFit::Span
                    | WallpaperFit::Tile
            );
        let fading = div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .opacity(layer.fade.opacity(now))
            .when(!covered, |d| d.bg(rgb(layer.wallpaper.color)))
            .children(picture);
        drawn.push(fading.into_any_element());
    }
    drawn
}

/// A wallpaper's picture placed on this display as its fit says.
fn wallpaper_picture(layer: &Layer, window: &Window, cx: &App) -> Option<AnyElement> {
    let wallpaper = &layer.wallpaper;
    let crate::pictures::Picture {
        image,
        size: (width, height),
        ..
    } = layer.picture()?;
    let (width, height) = (*width, *height);
    let scale = window.scale_factor();
    // The picture's own size, in this display's logical pixels.
    let (w, h) = (px(width as f32 / scale), px(height as f32 / scale));
    let screen = window.bounds().size;
    let picture = |fit: ObjectFit| img(image.clone()).absolute().object_fit(fit);
    let layer = match wallpaper.fit {
        WallpaperFit::Fill => picture(ObjectFit::Cover).top_0().left_0().size_full(),
        WallpaperFit::Fit => picture(ObjectFit::Contain).top_0().left_0().size_full(),
        WallpaperFit::Stretch => picture(ObjectFit::Fill).top_0().left_0().size_full(),
        WallpaperFit::Center => picture(ObjectFit::Fill)
            .left((screen.width - w) / 2.)
            .top((screen.height - h) / 2.)
            .w(w)
            .h(h),
        WallpaperFit::Span => {
            // One picture over the union of all displays: this display
            // shows its part of it.
            let here = window.bounds();
            let all = cx
                .displays()
                .iter()
                .map(|d| d.bounds())
                .reduce(|a, b| a.union(&b))
                .unwrap_or(here);
            picture(ObjectFit::Cover)
                .left(all.origin.x - here.origin.x)
                .top(all.origin.y - here.origin.y)
                .w(all.size.width)
                .h(all.size.height)
        }
        WallpaperFit::Tile => {
            let (columns, rows) = (
                (screen.width / w).ceil().max(1.) as usize,
                (screen.height / h).ceil().max(1.) as usize,
            );
            let mut tiles = div().absolute().top_0().left_0().size_full();
            for row in 0..rows {
                for column in 0..columns {
                    tiles = tiles.child(
                        picture(ObjectFit::Fill)
                            .left(w * column as f32)
                            .top(h * row as f32)
                            .w(w)
                            .h(h),
                    );
                }
            }
            return Some(tiles.into_any_element());
        }
    };
    Some(layer.into_any_element())
}

#[cfg(test)]
mod tests {
    use super::{Title, bar_titles};
    use gpui::SharedString;

    fn titles(names: &[&str]) -> Vec<SharedString> {
        names
            .iter()
            .map(|n| SharedString::from(n.to_string()))
            .collect()
    }

    fn kinds(names: &[&str]) -> Vec<(String, Title)> {
        bar_titles(&titles(names))
            .into_iter()
            .map(|(t, k)| (t.to_string(), k))
            .collect()
    }

    #[test]
    fn adds_window_and_help() {
        assert_eq!(
            kinds(&[]),
            vec![
                ("Window".into(), Title::Window),
                ("Help".into(), Title::Help)
            ]
        );
        assert_eq!(
            kinds(&["File", "Edit"]),
            vec![
                ("File".into(), Title::App(0)),
                ("Edit".into(), Title::App(1)),
                ("Window".into(), Title::Window),
                ("Help".into(), Title::Help),
            ]
        );
    }

    #[test]
    fn keeps_the_apps_own() {
        // Window goes before the app's Help; nothing is doubled.
        assert_eq!(
            kinds(&["File", "Help"]),
            vec![
                ("File".into(), Title::App(0)),
                ("Window".into(), Title::Window),
                ("Help".into(), Title::App(1)),
            ]
        );
        assert_eq!(
            kinds(&["Файл", "Окно", "Справка"]),
            vec![
                ("Файл".into(), Title::App(0)),
                ("Окно".into(), Title::App(1)),
                ("Справка".into(), Title::App(2)),
            ]
        );
    }
}
