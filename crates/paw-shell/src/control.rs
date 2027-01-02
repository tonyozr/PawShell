//! Control Center: the panel behind the toggles icon of the menu bar, after
//! macOS. Fixed modules: radios and network, brightness, sound, now playing. Small
//! tiles: Do Not Disturb, keyboard layout, and one per app icon moved in
//! from the menu bar (drag it onto the toggles icon). The user's groups of
//! status items open the same panel with their tiles only, under a name and
//! an icon of the user's.
//!
//! Tiles lie on a grid (`paw_core::tiles`) and are arranged by dragging: to
//! the side of another to stand there, onto its middle to share one tile.
//! The corner of an app's tile resizes it. Dragged out of the panel and let
//! go, an item goes back to the menu bar.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, Context, DragMoveEvent, Empty, Entity,
    FocusHandle, FontWeight, Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement, PathPromptOptions, Pixels, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled, Task, Window, WindowAppearance,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowOptions, div, hsla, img, point,
    prelude::FluentBuilder, px, rgb, size, svg,
};
use paw_core::power::Battery;
use paw_core::tiles::{self, Place, TileSize, Zone};
use paw_core::{AudioState, ControlsState, MediaCommand, RadioKind, TrayClick};

use crate::desktop::{BATTERY_KEY, DragPreview, DraggedStatus, KEYBOARD_KEY, VOLUME_KEY};
use crate::platform::{self, AudioChange, ShellRole};
use crate::state::{GROUP_ICONS, GroupIcon, ShellState};
use crate::theme::ui_font;

const WIDTH: f32 = 320.;
const PAD: f32 = 10.;
const GAP: f32 = 10.;
/// Inner padding of a module.
const INNER: f32 = 12.;
const ROW: f32 = 26.;
const RADIO_ROW: f32 = 40.;
const NETWORK_HEIGHT: f32 = INNER * 2. + RADIO_ROW * 3.;
const SOUND_HEADER: f32 = 20.;
const BRIGHTNESS_HEIGHT: f32 = INNER * 2. + SOUND_HEADER + ROW;
const NOW_PLAYING_HEIGHT: f32 = 64.;
/// A cell of the tile grid. The network module takes two by two of them.
const CELL_W: f32 = (WIDTH - 2. * PAD - 3. * GAP) / tiles::COLUMNS as f32;
const CELL_H: f32 = (NETWORK_HEIGHT - GAP) / 2.;
const NETWORK_CELLS: TileSize = [2, 2];
/// A group's name and icon, on top of its panel.
const HEADER: f32 = 28.;
/// The icons a group can have, unfolded below its name.
const CHOICE: f32 = 32.;
const CHOICES_IN_ROW: usize = 8;
pub(crate) const DND_KEY: &str = "pawshell:dnd";
pub(crate) const FILES_KEY: &str = "pawshell:desktopfiles";
/// How often the menu of an icon is looked for, how long it may take to
/// come, and how long after it a window may.
const MENU_POLL: Duration = Duration::from_millis(60);
const MENU_COMES_WITHIN: Duration = Duration::from_millis(1500);
const MENU_SETTLES: Duration = Duration::from_millis(150);
/// The hint shown at the bottom while dragging.
const DROP_HINT: f32 = 30.;
/// The sliders' tracks, in window coordinates.
const TRACK_X: f32 = PAD + INNER + 20. + 8.;
const TRACK_W: f32 = WIDTH - PAD - INNER - TRACK_X;

/// `n` cells and the gaps between them.
fn span(n: u32, cell: f32) -> f32 {
    n as f32 * (cell + GAP) - GAP
}

/// How many cells a tile spans that is dragged to be `length` long.
fn cells(length: f32, cell: f32) -> u32 {
    ((length + GAP) / (cell + GAP)).round().max(1.) as u32
}

thread_local! {
    static OPEN: RefCell<Option<(Place, WindowHandle<ControlCenter>)>> =
        const { RefCell::new(None) };
    /// How bright the monitors were when last asked.
    static BRIGHTNESS: RefCell<HashMap<u64, f32>> = RefCell::default();
}

/// What to begin with in a group's panel.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Begin {
    Look,
    Rename,
    ChooseIcon,
}

/// Closes it; false when it is not open.
pub fn close(cx: &mut App) -> bool {
    OPEN.with(|o| o.borrow_mut().take())
        .is_some_and(|(_, handle)| {
            handle
                .update(cx, |view, window, cx| {
                    view.finish_name(true, cx);
                    window.remove_window();
                })
                .is_ok()
        })
}

/// Opens Control Center, or a group's panel, under `anchor` (its icon,
/// screen coordinates), or closes it.
pub fn toggle(
    place: Place,
    begin: Begin,
    anchor: Bounds<Pixels>,
    state: Entity<ShellState>,
    audio: Option<AudioState>,
    keyboard: Option<SharedString>,
    cx: &mut App,
) {
    if let Some((open, handle)) = OPEN.with(|o| o.borrow_mut().take())
        && handle
            .update(cx, |view, window, cx| {
                view.finish_name(true, cx);
                window.remove_window();
            })
            .is_ok()
        && open == place
        && begin == Begin::Look
    {
        return;
    }
    let Some(display) = crate::screens::at(anchor.center(), cx) else {
        return;
    };
    let screen = display.bounds();
    let top = anchor.origin.y + anchor.size.height + px(3.);
    // Fitted to its tiles once it is there.
    let height = PAD * 2. + NETWORK_HEIGHT;
    let right = screen.origin.x + screen.size.width - px(8.);
    let x = (anchor.origin.x + anchor.size.width - px(WIDTH)).min(right - px(WIDTH));
    let x = x.max(screen.origin.x + px(8.));
    let origin = point(x, top);
    let room = f32::from(screen.origin.y + screen.size.height - top) - 8.;
    let opened = place.clone();
    let monitor = display.monitor;
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin,
                size: size(px(WIDTH), px(height)),
            })),
            titlebar: None,
            focus: true,
            show: true,
            kind: display.panel(ShellRole::Menu, origin),
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            display_id: Some(display.id()),
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("pawshell".into()),
            ..Default::default()
        },
        move |window, cx| {
            platform::apply_role(platform::native_handle(window), ShellRole::Menu);
            window.activate_window();
            let view = cx.new(|cx| {
                let mut view =
                    ControlCenter::new(place, state, audio, keyboard, monitor, window, cx);
                view.room = room;
                match begin {
                    Begin::Look => {}
                    Begin::Rename => view.edit_name(cx),
                    Begin::ChooseIcon => view.choosing_icon = true,
                }
                view
            });
            view.update(cx, |view, cx| view.fit(window, cx));
            view
        },
    );
    cx.spawn(async move |_| match handle.await {
        Ok(handle) => OPEN.with(|o| *o.borrow_mut() = Some((opened, handle))),
        Err(err) => log::error!("Control Center: {err:#}"),
    })
    .detach();
}

/// Development aid: unfolds the output list of the open panel.
pub fn demo_unfold_outputs(cx: &mut App) {
    if let Some((_, handle)) = OPEN.with(|o| o.borrow().clone()) {
        let _ = handle.update(cx, |view, window, cx| {
            view.set_outputs_open(true, window, cx)
        });
    }
}

/// Whether the pointer is on the window, wherever the focus is.
fn pointer_over(window: &Window) -> bool {
    let Some((x, y)) = platform::cursor_position() else {
        return false;
    };
    let scale = window.scale_factor();
    window
        .bounds()
        .contains(&point(px(x as f32 / scale), px(y as f32 / scale)))
}

/// Asks for a picture (or a program with an icon) for a group.
fn choose_picture(state: Entity<ShellState>, group: String, cx: &mut App) {
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Choose".into()),
    });
    // The panel closes when the dialog takes the focus: not its task.
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(paths))) = paths.await else {
            return;
        };
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        cx.update(|cx| set_icon(&state, &group, &path.to_string_lossy(), cx));
    })
    .detach();
}

fn set_icon(state: &Entity<ShellState>, group: &str, icon: &str, cx: &mut App) {
    state.update(cx, |state, cx| {
        state.edit_items(
            |m| {
                if let Some(group) = m.group_mut(group) {
                    group.icon = icon.into();
                }
            },
            cx,
        )
    });
}

/// The corner of a tile, being dragged to resize it.
#[derive(Clone)]
struct DraggedCorner {
    tile: SharedString,
    /// The tile's top left cell when it was taken: it is measured from
    /// there, wherever it goes meanwhile to have room.
    at: [u32; 2],
}

#[derive(Clone)]
enum TileKind {
    DesktopFiles {
        on: bool,
        /// Turned on in the settings.
        wanted: bool,
    },
    DoNotDisturb,
    Keyboard,
    Battery(Battery),
    /// The volume, in a group (Control Center has its sound module).
    Volume,
    /// An app's status icon, moved in from the menu bar.
    Tray {
        id: u64,
        icon: Option<Arc<gpui::RenderImage>>,
        /// The name kept in `config.toml`, shown instead of the app's.
        title: Option<SharedString>,
        app: SharedString,
        tooltip: SharedString,
    },
    /// A remembered Control Center tray app whose process is not up.
    TrayPending {
        title: SharedString,
        detail: SharedString,
    },
}

/// A tile and what is on it: one item, or those of a stack.
struct Tile {
    key: SharedString,
    items: Vec<(SharedString, TileKind)>,
}

/// The tiles of a panel, in the user's order.
fn tiles(place: &Place, state: &Entity<ShellState>, cx: &App) -> Vec<Tile> {
    let read = state.read(cx);
    let menubar = &read.config.menubar;
    let here = |key: &str| menubar.place(key) == *place;
    let mut items: Vec<(SharedString, TileKind)> = Vec::new();
    if *place == Place::ControlCenter {
        items.push((DND_KEY.into(), TileKind::DoNotDisturb));
        items.push((KEYBOARD_KEY.into(), TileKind::Keyboard));
        items.push((
            FILES_KEY.into(),
            TileKind::DesktopFiles {
                on: crate::desktop_files::running(cx),
                wanted: read.config.desktop.show_files,
            },
        ));
    } else {
        if here(VOLUME_KEY) {
            items.push((VOLUME_KEY.into(), TileKind::Volume));
        }
        if here(KEYBOARD_KEY) {
            items.push((KEYBOARD_KEY.into(), TileKind::Keyboard));
        }
    }
    if let Some(battery) = read.battery.clone().filter(|_| here(BATTERY_KEY)) {
        items.push((BATTERY_KEY.into(), TileKind::Battery(battery)));
    }
    items.extend(read.tray.iter().filter(|item| here(&item.key)).map(|item| {
        (
            item.key.clone(),
            TileKind::Tray {
                id: item.id,
                icon: item.icon.clone(),
                title: crate::companions::title(&item.key, cx).map(Into::into),
                app: item.app.clone(),
                tooltip: item.tooltip.clone(),
            },
        )
    }));
    for (key, title, status) in crate::companions::placeholders(cx) {
        let detail = match status {
            crate::companions::Status::Starting => "Starting…",
            crate::companions::Status::Waiting => "Not running",
            crate::companions::Status::Failed => "Failed to start",
            crate::companions::Status::Off => "Off",
            crate::companions::Status::Up => continue,
        };
        if here(&key) {
            items.push((
                key.into(),
                TileKind::TrayPending {
                    title: title.into(),
                    detail: detail.into(),
                },
            ));
        }
    }
    let mut tiles: Vec<Tile> = Vec::new();
    for item in items {
        let key = menubar.tile_of(&item.0);
        match tiles.iter_mut().find(|t| t.key.as_ref() == key) {
            Some(tile) => tile.items.push(item),
            None => tiles.push(Tile {
                key: key.to_string().into(),
                items: vec![item],
            }),
        }
    }
    // In a stack: in the order they were put there.
    for tile in &mut tiles {
        if let Some(stack) = menubar.stack(&tile.key) {
            tile.items
                .sort_by_key(|(key, _)| stack.items.iter().position(|k| k == key.as_ref()));
        }
    }
    read.sort_tiles(&mut tiles, |tile| tile.key.as_ref());
    tiles
}

/// The name on a tile and the line below it.
fn names(kind: &TileKind, view: &ControlCenter) -> (SharedString, SharedString) {
    match kind {
        TileKind::DoNotDisturb => (
            "Do Not Disturb".into(),
            if crate::notify::do_not_disturb() {
                "On"
            } else {
                "Off"
            }
            .into(),
        ),
        TileKind::DesktopFiles { on, wanted } => (
            "Desktop Files".into(),
            match (on, wanted) {
                (true, _) => "On",
                (false, true) => "Unavailable",
                (false, false) => "Off",
            }
            .into(),
        ),
        TileKind::Keyboard => (
            "Keyboard".into(),
            view.keyboard.clone().unwrap_or_else(|| "—".into()),
        ),
        TileKind::Battery(battery) => (
            format!("Battery {}%", battery.percent()).into(),
            battery.describe().into(),
        ),
        TileKind::Volume => (
            "Sound".into(),
            match &view.audio {
                Some(audio) if audio.muted => "Muted".into(),
                Some(audio) => format!("{:.0}%", audio.volume * 100.).into(),
                None => "No output".into(),
            },
        ),
        TileKind::Tray {
            title,
            app,
            tooltip,
            ..
        } => {
            // The tooltip's first line says what the app is up to.
            let detail = tooltip
                .lines()
                .find(|l| !l.trim().is_empty() && l.trim() != app.as_ref())
                .unwrap_or_default()
                .to_string();
            let title = match title {
                Some(title) => title.clone(),
                None if app.is_empty() => tooltip
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string()
                    .into(),
                None => app.clone(),
            };
            (title, detail.into())
        }
        TileKind::TrayPending { title, detail } => (title.clone(), detail.clone()),
    }
}

/// The largest icon cell with which `n` icons fit on a stack of this size.
fn stack_cell(n: usize, size: TileSize) -> (f32, usize) {
    let (w, h) = (span(size[0], CELL_W) - 12., span(size[1], CELL_H) - 12.);
    let fits = |cell: f32| (w / cell) as usize * (h / cell) as usize;
    let cell = [54., 44., 34., 27.]
        .into_iter()
        .find(|cell| fits(*cell) >= n)
        .unwrap_or(27.);
    (cell, fits(cell))
}

pub struct ControlCenter {
    focus: FocusHandle,
    /// What it shows: Control Center or a group.
    place: Place,
    state: Entity<ShellState>,
    audio: Option<AudioState>,
    controls: ControlsState,
    keyboard: Option<SharedString>,
    /// The monitor the panel is on, and how bright that is, if it says.
    monitor: u64,
    brightness: Option<f32>,
    dragging_brightness: bool,
    dragging_volume: bool,
    /// The item being dragged, while the pointer is outside the panel: let
    /// go there, it goes back to the menu bar.
    drag_out: Option<SharedString>,
    /// The list of outputs is unfolded (folded: only the current one).
    outputs_open: bool,
    /// The tile whose corner is dragged, and its size now.
    resizing: Option<(SharedString, TileSize)>,
    /// Where the dragged item would go: beside or onto this tile.
    drop_at: Option<(SharedString, Zone)>,
    /// The group's name while it is edited; `true`: all of it selected.
    name: Option<(String, bool)>,
    /// The icons to choose from are unfolded.
    choosing_icon: bool,
    /// Waits for the menu of an icon to close; the panel stays meanwhile.
    icon_menu: Option<Task<()>>,
    /// The height there is for the panel on the display.
    room: f32,
    scroll: ScrollHandle,
    _poll: Task<()>,
}

impl ControlCenter {
    fn new(
        place: Place,
        state: Entity<ShellState>,
        audio: Option<AudioState>,
        keyboard: Option<SharedString>,
        monitor: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_window_activation(window, |view, window, cx| {
            // The menu of an icon in it took the focus: it stays below.
            if !window.is_window_active() && view.icon_menu.is_none() {
                view.finish_name(true, cx);
                window.remove_window();
            }
        })
        .detach();
        cx.observe_in(&state, window, |view, _, window, cx| {
            // The last program of the group ended: its icon is gone too.
            if view.group_id().is_some() && tiles(&view.place, &view.state, cx).is_empty() {
                window.remove_window();
                return;
            }
            view.fit(window, cx);
            cx.notify();
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // Asked once: it is slow. Until then as it was the last time.
        let brightness = BRIGHTNESS.with_borrow(|all| all.get(&monitor).copied());
        if place == Place::ControlCenter {
            cx.spawn_in(window, async move |this, cx| {
                let read = cx.background_spawn(async move { platform::brightness(monitor) });
                let level = read.await;
                let _ = this.update_in(cx, |view, window, cx| {
                    if !view.dragging_brightness {
                        view.show_brightness(level);
                        view.fit(window, cx);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        // Keep up with changes made elsewhere while open.
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let (controls, audio) = cx
                    .background_spawn(async {
                        (platform::controls_state(), platform::audio_state())
                    })
                    .await;
                let keyboard: Option<SharedString> = platform::keyboard_layout().map(Into::into);
                let alive = this.update(cx, |view, cx| {
                    view.controls = controls;
                    if !view.dragging_volume {
                        view.audio = audio;
                    }
                    view.keyboard = keyboard;
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(1)).await;
            }
        });
        ControlCenter {
            place,
            focus,
            state,
            audio,
            controls: ControlsState::default(),
            keyboard,
            monitor,
            brightness,
            dragging_brightness: false,
            dragging_volume: false,
            drag_out: None,
            outputs_open: false,
            resizing: None,
            drop_at: None,
            name: None,
            choosing_icon: false,
            icon_menu: None,
            room: f32::MAX,
            scroll: ScrollHandle::new(),
            _poll: poll,
        }
    }

    /// Folds or unfolds the output list, resizing the panel to match.
    fn set_outputs_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.outputs_open = open;
        self.fit(window, cx);
        cx.notify();
    }

    fn group_id(&self) -> Option<&str> {
        match &self.place {
            Place::Group(id) => Some(id),
            _ => None,
        }
    }

    /// Can this tile be resized, and share its place with others? In
    /// Control Center only the apps' icons.
    fn flexible(&self, tile: &str) -> bool {
        self.group_id().is_some() || !tile.starts_with("pawshell:")
    }

    /// Where the tiles are, and how many rows they take.
    fn grid(&self, tiles: &[Tile], cx: &App) -> (Vec<([u32; 2], TileSize)>, u32) {
        let menubar = &self.state.read(cx).config.menubar;
        let sizes: Vec<TileSize> = tiles
            .iter()
            .map(|tile| match &self.resizing {
                Some((key, size)) if *key == tile.key => *size,
                _ if self.flexible(&tile.key) => menubar.tile_size(&tile.key),
                _ => tiles::NORMAL,
            })
            .collect();
        let reserved = match self.place {
            Place::ControlCenter => NETWORK_CELLS,
            _ => [0, 0],
        };
        let (at, rows) = tiles::layout(&sizes, reserved);
        (at.into_iter().zip(sizes).collect(), rows)
    }

    /// The panel's height with everything in it.
    fn height(&self, cx: &App) -> f32 {
        let tiles = tiles(&self.place, &self.state, cx);
        let (_, rows) = self.grid(&tiles, cx);
        let mut height = 2. * PAD + span(rows.max(1), CELL_H);
        if self.group_id().is_some() {
            height += HEADER + GAP;
            if self.choosing_icon {
                height += self.choices_height() + GAP;
            }
            return height;
        }
        if self.brightness.is_some() {
            height += GAP + BRIGHTNESS_HEIGHT;
        }
        if let Some(audio) = &self.audio {
            let listed = if self.outputs_open {
                audio.outputs.len()
            } else {
                0
            };
            height += GAP + INNER * 2. + SOUND_HEADER + ROW + 6. + (1 + listed) as f32 * ROW;
        }
        height + GAP + NOW_PLAYING_HEIGHT
    }

    fn choices_height(&self) -> f32 {
        // The icons, and "Picture…" after them.
        (GROUP_ICONS.len() + 1).div_ceil(CHOICES_IN_ROW) as f32 * CHOICE
    }

    /// Makes the window as tall as what is in it, as the display allows.
    fn fit(&self, window: &mut Window, cx: &App) {
        let height = px(self.height(cx).min(self.room));
        if (window.bounds().size.height - height).abs() > px(0.5) {
            window.resize(size(px(WIDTH), height));
        }
    }

    /// Begins to edit the group's name, all of it selected.
    fn edit_name(&mut self, cx: &mut Context<Self>) {
        let name = self
            .group_id()
            .and_then(|id| self.state.read(cx).config.menubar.group(id))
            .map(|g| g.name.clone());
        self.name = name.map(|name| (name, true));
        cx.notify();
    }

    /// Ends editing the name; an empty one is not taken.
    fn finish_name(&mut self, keep: bool, cx: &mut Context<Self>) {
        let Some((name, _)) = self.name.take() else {
            return;
        };
        cx.notify();
        let name = name.trim().to_string();
        let Some(id) = self.group_id().map(str::to_owned) else {
            return;
        };
        if !keep || name.is_empty() {
            return;
        }
        self.state.update(cx, |state, cx| {
            state.edit_items(
                |m| {
                    if let Some(group) = m.group_mut(&id) {
                        group.name = name;
                    }
                },
                cx,
            )
        });
    }

    /// The corner was let go: its tile stays this big.
    fn finish_resizing(&mut self, cx: &mut Context<Self>) {
        if let Some((tile, size)) = self.resizing.take() {
            self.state.update(cx, |state, cx| {
                state.edit_items(|m| m.set_tile_size(&tile, size), cx)
            });
        }
    }

    /// Asks an icon's program for its menu, and keeps the panel while that
    /// is open. Afterwards it stays if the pointer is still on it and no
    /// window came up instead (what was chosen may open one).
    fn open_icon_menu(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let watch = platform::TrayMenuWatch::before_click(id);
        let active = |view: &Self, cx: &App| view.state.read(cx).active_window().map(|w| w.id);
        let before = active(self, cx);
        platform::tray_click(id, TrayClick::Secondary, window);
        self.icon_menu = Some(cx.spawn_in(window, async move |this, cx| {
            let asked = Instant::now();
            let mut opened = false;
            loop {
                cx.background_executor().timer(MENU_POLL).await;
                let open = watch.menu_open() || crate::menu::any_open();
                opened |= open;
                // Another app's window came forward: the menu is history.
                let left = this
                    .update(cx, |view, cx| {
                        active(view, cx).is_some_and(|now| Some(now) != before)
                    })
                    .unwrap_or(true);
                if left || !open && (opened || asked.elapsed() > MENU_COMES_WITHIN) {
                    break;
                }
            }
            // What was chosen gets its chance to show a window.
            cx.background_executor().timer(MENU_SETTLES).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.icon_menu = None;
                if window.is_window_active() {
                    return;
                }
                let stays =
                    active(view, cx).is_none_or(|now| Some(now) == before) && pointer_over(window);
                if stays {
                    window.activate_window();
                } else {
                    view.finish_name(true, cx);
                    window.remove_window();
                }
            });
        }));
    }

    fn change_volume(&mut self, volume: f32, muted: bool, cx: &mut Context<Self>) {
        let Some(audio) = self.audio.as_mut() else {
            return;
        };
        if audio.muted != muted {
            audio.muted = muted;
            platform::change_audio(AudioChange::Muted(muted));
        }
        if audio.volume != volume {
            audio.volume = volume;
            platform::change_audio(AudioChange::Volume(volume));
        }
        cx.notify();
    }

    fn show_brightness(&mut self, level: Option<f32>) {
        self.brightness = level;
        BRIGHTNESS.with_borrow_mut(|all| match level {
            Some(level) => all.insert(self.monitor, level),
            None => all.remove(&self.monitor),
        });
    }

    fn set_brightness_at(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let level = ((f32::from(x) - TRACK_X) / TRACK_W).clamp(0., 1.);
        self.show_brightness(Some(level));
        platform::set_brightness(self.monitor, level);
        cx.notify();
    }

    fn set_volume_at(&mut self, x: Pixels, cx: &mut Context<Self>) {
        if let Some(audio) = self.audio.as_mut() {
            let volume = ((f32::from(x) - TRACK_X) / TRACK_W).clamp(0., 1.);
            audio.volume = volume;
            audio.muted = false;
            platform::change_audio(AudioChange::Volume(volume));
            cx.notify();
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if let Some((name, selected)) = self.name.as_mut() {
            let modifiers = &keystroke.modifiers;
            let shortcut = modifiers.control || modifiers.platform;
            let typed = match keystroke.key.as_str() {
                "enter" => return self.finish_name(true, cx),
                "escape" => return self.finish_name(false, cx),
                "backspace" => {
                    if *selected {
                        name.clear();
                    } else {
                        name.pop();
                    }
                    *selected = false;
                    cx.notify();
                    return;
                }
                "a" if shortcut => {
                    *selected = true;
                    cx.notify();
                    return;
                }
                "v" if shortcut => cx.read_from_clipboard().and_then(|c| c.text()),
                "left" | "right" | "home" | "end" => {
                    *selected = false;
                    cx.notify();
                    return;
                }
                // AltGr types with Ctrl and Alt down.
                _ if shortcut && !modifiers.alt => None,
                _ => keystroke.key_char.clone(),
            };
            let typed: String = typed
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .collect();
            if !typed.is_empty() {
                if std::mem::take(selected) {
                    name.clear();
                }
                name.push_str(&typed);
                cx.notify();
            }
            return;
        }
        if matches!(event.keystroke.key.as_str(), "escape" | "enter") {
            window.remove_window();
        }
    }
}

/// Colours of the panel and its modules.
struct Palette {
    text: Hsla,
    dim: Hsla,
    tint: Hsla,
    module: Hsla,
    off: Hsla,
    accent: Hsla,
    separator: Hsla,
    /// Behind the hint over what is below it.
    hint: Hsla,
    /// Filled part of sliders.
    fill: Hsla,
}

fn palette(appearance: WindowAppearance) -> Palette {
    let menu = crate::menu::colors(appearance);
    let dark = matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    Palette {
        text: menu.text,
        dim: menu.dim,
        tint: if dark {
            hsla(0., 0., 0.12, 0.55)
        } else {
            hsla(0., 0., 0.96, 0.45)
        },
        module: if dark {
            hsla(0., 0., 1., 0.08)
        } else {
            hsla(0., 0., 1., 0.6)
        },
        off: if dark {
            hsla(0., 0., 1., 0.14)
        } else {
            hsla(0., 0., 0., 0.09)
        },
        accent: menu.accent,
        separator: menu.separator,
        hint: if dark {
            hsla(0., 0., 0.22, 0.97)
        } else {
            hsla(0., 0., 0.97, 0.97)
        },
        fill: if dark {
            hsla(0., 0., 1., 0.9)
        } else {
            hsla(0., 0., 0.25, 0.75)
        },
    }
}

fn module(p: &Palette) -> gpui::Div {
    div().rounded(px(12.)).bg(p.module).p(px(INNER))
}

/// A round button with an icon: accent-filled when `on`.
/// A slider, filled up to `level`.
fn track(id: &'static str, level: f32, p: &Palette) -> gpui::Stateful<gpui::Div> {
    let fill = div()
        .h_full()
        .w(px(TRACK_W * level).max(px(18.)))
        .rounded_full()
        .bg(p.fill);
    div()
        .id(id)
        .w(px(TRACK_W))
        .h(px(ROW))
        .relative()
        .flex()
        .items_center()
        .child(
            div()
                .w_full()
                .h(px(18.))
                .rounded_full()
                .bg(p.off)
                .overflow_hidden()
                .child(fill),
        )
}

fn round_icon(p: &Palette, icon: &'static str, on: bool, color: Option<Hsla>) -> gpui::Div {
    div()
        .size(px(28.))
        .flex_none()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(if on { color.unwrap_or(p.accent) } else { p.off })
        .child(
            svg()
                .path(paw_ui::status_icon(icon))
                .size(px(15.))
                .text_color(if on { gpui::white() } else { p.text }),
        )
}

fn labels(
    p: &Palette,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .truncate()
                .child(title.into()),
        )
        .child(
            div()
                .text_size(px(11.))
                .text_color(p.dim)
                .truncate()
                .child(detail.into()),
        )
}

fn on_off(state: Option<bool>) -> &'static str {
    match state {
        Some(true) => "On",
        Some(false) => "Off",
        None => "Not available",
    }
}

impl ControlCenter {
    fn radios(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let radio = |id: &'static str,
                     kind: RadioKind,
                     icon: &'static str,
                     title: &'static str,
                     state: Option<bool>,
                     settings: platform::SettingsPage,
                     cx: &mut Context<Self>| {
            div()
                .h(px(RADIO_ROW))
                .flex()
                .items_center()
                .gap(px(10.))
                .child(round_icon(p, icon, state == Some(true), None).id(id).when(
                    state.is_some(),
                    |d| {
                        d.on_click(cx.listener(move |view, _, _, cx| {
                            let on = !matches!(
                                match kind {
                                    RadioKind::WiFi => view.controls.wifi,
                                    RadioKind::Bluetooth => view.controls.bluetooth,
                                },
                                Some(true)
                            );
                            match kind {
                                RadioKind::WiFi => view.controls.wifi = Some(on),
                                RadioKind::Bluetooth => view.controls.bluetooth = Some(on),
                            }
                            platform::set_radio(kind, on);
                            cx.notify();
                        }))
                    },
                ))
                .child(
                    labels(p, title, on_off(state))
                        .id(SharedString::from(format!("{id}-label")))
                        .on_click(move |_, _, _| platform::open_settings_page(settings)),
                )
        };
        let network = self.controls.network.clone();
        module(p)
            .w(px(span(2, CELL_W)))
            .h(px(NETWORK_HEIGHT))
            .flex()
            .flex_col()
            .child(radio(
                "wifi",
                RadioKind::WiFi,
                "wifi",
                "Wi‑Fi",
                self.controls.wifi,
                platform::SettingsPage::WiFi,
                cx,
            ))
            .child(radio(
                "bluetooth",
                RadioKind::Bluetooth,
                "bluetooth",
                "Bluetooth",
                self.controls.bluetooth,
                platform::SettingsPage::Bluetooth,
                cx,
            ))
            .child(
                div()
                    .id("network")
                    .h(px(RADIO_ROW))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(round_icon(p, "ethernet", network.is_some(), None))
                    .child(labels(
                        p,
                        "Network",
                        network.unwrap_or_else(|| "Not connected".into()),
                    ))
                    .on_click(|_, _, _| {
                        platform::open_settings_page(platform::SettingsPage::Network)
                    }),
            )
            .into_any_element()
    }

    /// An item's icon: a circle `size` across, or for the apps' icons in a
    /// stack the icon alone.
    fn round(&self, kind: &TileKind, size: f32, bare: bool, p: &Palette) -> gpui::Div {
        let circle = |on: Option<Hsla>| {
            div()
                .size(px(size))
                .flex_none()
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .when(!bare, |d| d.bg(on.unwrap_or(p.off)))
        };
        let glyph = |path: &'static str, color: Hsla| {
            svg().path(path).size(px(size * 0.54)).text_color(color)
        };
        let lit = |on: bool| if on { gpui::white() } else { p.text };
        match kind {
            TileKind::DoNotDisturb => {
                let on = crate::notify::do_not_disturb();
                circle(on.then(|| rgb(0x5e5ce6).into()))
                    .child(glyph(paw_ui::status_icon("moon"), lit(on)))
            }
            TileKind::DesktopFiles { on, .. } => circle(on.then_some(p.accent))
                .child(glyph(paw_ui::status_icon("desktopfiles"), lit(*on))),
            TileKind::Keyboard => {
                circle(None).child(glyph(paw_ui::status_icon("keyboard"), p.text))
            }
            TileKind::Battery(battery) => circle(None).child(crate::battery::icon(battery, p.text)),
            TileKind::Volume => circle(None).child(glyph(self.volume_glyph(), p.text)),
            TileKind::Tray {
                icon: Some(icon), ..
            } => circle(None)
                .child(img(icon.clone()).size(px(size * if bare { 0.72 } else { 0.58 }))),
            // No picture: the first letter of its name.
            TileKind::Tray { icon: None, .. } => {
                let letter: String = names(kind, self).0.chars().take(1).collect();
                circle(Some(p.off))
                    .bg(p.off)
                    .text_size(px(size * 0.45))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(letter.to_uppercase())
            }
            TileKind::TrayPending { .. } => circle(None).child(glyph(
                paw_ui::status_icon("control-center"),
                p.text.opacity(0.45),
            )),
        }
    }

    fn volume_glyph(&self) -> &'static str {
        self.audio
            .as_ref()
            .map_or(paw_ui::volume_icon(0., true), |a| {
                paw_ui::volume_icon(a.volume, a.muted)
            })
    }

    fn preview(&self, kind: &TileKind) -> DragPreview {
        match kind {
            TileKind::DoNotDisturb => DragPreview::Svg(paw_ui::status_icon("moon")),
            TileKind::DesktopFiles { .. } => DragPreview::Svg(paw_ui::status_icon("desktopfiles")),
            TileKind::Keyboard => DragPreview::Svg(paw_ui::status_icon("keyboard")),
            TileKind::Battery(_) => DragPreview::Svg(paw_ui::status_icon("battery")),
            TileKind::Volume => DragPreview::Svg(self.volume_glyph()),
            TileKind::Tray { icon, .. } => DragPreview::Image(icon.clone()),
            TileKind::TrayPending { .. } => DragPreview::Svg(paw_ui::status_icon("control-center")),
        }
    }

    /// What clicks on an item do.
    fn clicks(
        &self,
        element: gpui::Stateful<gpui::Div>,
        kind: &TileKind,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        match *kind {
            TileKind::DoNotDisturb => element.on_click(cx.listener(|_, _, _, cx| {
                crate::notify::set_do_not_disturb(!crate::notify::do_not_disturb());
                cx.notify();
            })),
            TileKind::DesktopFiles { .. } => element
                .on_click(cx.listener(|view, event: &ClickEvent, _, cx| {
                    if !event.is_right_click() {
                        crate::desktop_files::change(&view.state, None, cx);
                    }
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|view, _, window, cx| {
                        crate::desktop_files::settings(view.state.clone(), cx);
                        window.remove_window();
                    }),
                ),
            // Letting go of the corner over the tile is a click on it too.
            TileKind::Keyboard => element.on_click(cx.listener(|view, _, _, cx| {
                if view.resizing.is_none() {
                    platform::next_keyboard_layout();
                    view.keyboard = None;
                    cx.notify();
                }
            })),
            TileKind::Battery(_) => element.on_click(cx.listener(|view, _, window, _| {
                if view.resizing.is_none() {
                    platform::battery_settings();
                    window.remove_window();
                }
            })),
            TileKind::Volume => element
                .on_click(cx.listener(|view, _, _, cx| {
                    if view.resizing.is_none()
                        && let Some(audio) = &view.audio
                    {
                        let (volume, muted) = (audio.volume, !audio.muted);
                        view.change_volume(volume, muted, cx);
                    }
                }))
                .on_scroll(cx.listener(|view, event: &gpui::ScrollEvent, _, cx| {
                    let dy = f32::from(event.delta.pixel_delta(px(20.)).y);
                    if let Some(audio) = &view.audio
                        && dy != 0.
                    {
                        let volume = (audio.volume + dy.signum() * 0.02).clamp(0., 1.);
                        view.change_volume(volume, false, cx);
                        cx.stop_propagation();
                    }
                })),
            TileKind::Tray { id, .. } => element
                .child(platform::tray_place(id))
                .on_click(cx.listener(move |view, event: &ClickEvent, window, _| {
                    if event.is_right_click() || view.resizing.is_some() {
                        return;
                    }
                    let kind = if event.click_count() >= 2 {
                        TrayClick::Double
                    } else {
                        TrayClick::Primary
                    };
                    platform::tray_click(id, kind, window);
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        view.open_icon_menu(id, window, cx);
                    }),
                ),
            // Not running yet: still draggable out of the panel.
            TileKind::TrayPending { .. } => element,
        }
    }

    /// One tile: an icon alone, with its name beside or below it, or the
    /// icons of a stack. Clicks act on the items; it can be dragged to the
    /// side of another tile or onto it.
    #[allow(clippy::too_many_arguments)]
    fn tile(
        &self,
        tile: Tile,
        at: [u32; 2],
        size: TileSize,
        order: Rc<Vec<String>>,
        p: &Palette,
        source: gpui::WindowId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Tile { key, items } = tile;
        let stacked = tiles::is_stack(&key);
        let flexible = self.flexible(&key);
        let dragged = |key: SharedString, preview: DragPreview| DraggedStatus {
            key,
            preview,
            color: p.text,
            source,
        };
        let zone = self
            .drop_at
            .as_ref()
            .filter(|(k, _)| *k == key && cx.has_active_drag())
            .map(|(_, zone)| *zone);
        let hover: SharedString = format!("hover-{key}").into();
        let mut element = div()
            .id(SharedString::from(format!("tile-{key}")))
            .group(hover.clone())
            .absolute()
            .left(px(at[0] as f32 * (CELL_W + GAP)))
            .top(px(at[1] as f32 * (CELL_H + GAP)))
            .w(px(span(size[0], CELL_W)))
            .h(px(span(size[1], CELL_H)))
            .rounded(px(12.))
            .bg(if zone == Some(Zone::Middle) {
                p.accent.opacity(0.3)
            } else {
                p.module
            })
            .flex()
            .items_center();
        element = if stacked {
            let (cell, room) = stack_cell(items.len(), size);
            // No room for all: the last place says how many more.
            let shown = if items.len() > room {
                room.saturating_sub(1)
            } else {
                items.len()
            };
            let more = items.len() - shown;
            let preview = self.preview(&items[0].1);
            element
                .p(px(6.))
                .flex_wrap()
                .content_center()
                .justify_center()
                .children(items.iter().take(shown).map(|(key, kind)| {
                    let icon = div()
                        .id(SharedString::from(format!("item-{key}")))
                        .size(px(cell))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(8.))
                        .hover(|s| s.bg(p.separator))
                        .child(self.round(kind, cell - 4., true, p))
                        .on_drag(
                            dragged(key.clone(), self.preview(kind)),
                            |dragged, _, _, cx| cx.new(|_| dragged.clone()),
                        );
                    self.clicks(icon, kind, cx)
                }))
                .when(more > 0, |d| {
                    d.child(
                        div()
                            .size(px(cell))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.))
                            .text_color(p.dim)
                            .child(format!("+{more}")),
                    )
                })
                .on_drag(dragged(key.clone(), preview), |dragged, _, _, cx| {
                    cx.new(|_| dragged.clone())
                })
        } else {
            let Some((_, kind)) = items.first() else {
                return div().into_any_element();
            };
            let (title, detail) = names(kind, self);
            let content = match size {
                [1, 1] => element
                    .justify_center()
                    .child(self.round(kind, 40., false, p)),
                [_, 1] => element
                    .p(px(INNER))
                    .gap(px(10.))
                    .child(self.round(kind, 28., false, p))
                    .child(labels(p, title, detail)),
                [w, h] => {
                    let icon = if w == 1 {
                        40.
                    } else if h == 2 {
                        64.
                    } else {
                        96.
                    };
                    element
                        .p(px(if w == 1 { 4. } else { INNER }))
                        .flex_col()
                        .justify_center()
                        .gap(px(8.))
                        .child(self.round(kind, icon, false, p))
                        .child(labels(p, title, detail).flex_none().w_full().text_center())
                }
            };
            let content = content.on_drag(
                dragged(key.clone(), self.preview(kind)),
                |dragged, _, _, cx| cx.new(|_| dragged.clone()),
            );
            self.clicks(content, kind, cx)
        };
        // Where a dragged item would go.
        if let Some(zone @ (Zone::Before | Zone::After)) = zone {
            let line = div()
                .absolute()
                .top(px(6.))
                .bottom(px(6.))
                .w(px(3.))
                .rounded_full()
                .bg(p.accent);
            element = element.child(match zone {
                Zone::Before => line.left(px(-6.5)),
                _ => line.right(px(-6.5)),
            });
        }
        if flexible {
            let corner = DraggedCorner {
                tile: key.clone(),
                at,
            };
            let held = self.resizing.as_ref().is_some_and(|(k, _)| *k == key);
            element = element.child(
                div()
                    .id(SharedString::from(format!("corner-{key}")))
                    .absolute()
                    .right_0()
                    .bottom_0()
                    .size(px(16.))
                    .cursor_nwse_resize()
                    .child(
                        div()
                            .absolute()
                            .right(px(4.))
                            .bottom(px(4.))
                            .size(px(8.))
                            .border_r_2()
                            .border_b_2()
                            .rounded_br(px(6.))
                            .border_color(p.dim)
                            .when(!held, |d| d.invisible().group_hover(hover, |s| s.visible())),
                    )
                    .on_drag(corner, |_, _, _, cx| cx.new(|_| Empty)),
            );
        }
        let (over, target) = (key.clone(), key);
        element
            .on_drag_move::<DraggedStatus>(cx.listener(
                move |view, event: &DragMoveEvent<DraggedStatus>, _, cx| {
                    let dragged = event.drag(cx).key.clone();
                    let position = event.event.position;
                    let now = (event.bounds.contains(&position) && dragged != over).then(|| {
                        let middle = flexible && view.flexible(&dragged);
                        let x = f32::from(position.x - event.bounds.origin.x);
                        let zone = Zone::at(x, f32::from(event.bounds.size.width), middle);
                        (over.clone(), zone)
                    });
                    let was_here = view.drop_at.as_ref().is_some_and(|(k, _)| *k == over);
                    if view.drop_at != now && (now.is_some() || was_here) {
                        view.drop_at = now;
                        cx.notify();
                    }
                },
            ))
            .on_drop(cx.listener(move |view, dragged: &DraggedStatus, _, cx| {
                view.drag_out = None;
                let Some((over, zone)) = view.drop_at.take() else {
                    return;
                };
                if over != target {
                    return;
                }
                view.state.update(cx, |state, cx| {
                    state.edit_items(|m| m.drop_tile(&dragged.key, &over, zone, &order), cx)
                });
            }))
            .into_any_element()
    }

    /// A group's icon and name, each changed by a click on it.
    fn header(&self, id: &str, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.read(cx);
        let Some(group) = state.config.menubar.group(id) else {
            return div().h(px(HEADER)).into_any_element();
        };
        let icon = match state.group_icon(group) {
            GroupIcon::Svg(path) => svg()
                .path(path)
                .size(px(16.))
                .text_color(p.text)
                .into_any_element(),
            GroupIcon::Image(image) => img(image).size(px(18.)).into_any_element(),
        };
        let name: AnyElement = match &self.name {
            Some((name, selected)) => div()
                .flex_1()
                .min_w_0()
                .h(px(22.))
                .px(px(6.))
                .rounded(px(6.))
                .border_1()
                .border_color(p.accent)
                .bg(p.module)
                .flex()
                .items_center()
                .overflow_hidden()
                .child(
                    div()
                        .when(*selected, |d| d.bg(p.accent.opacity(0.35)))
                        .child(SharedString::from(name.clone())),
                )
                .when(!selected, |d| {
                    d.child(div().w(px(1.)).h(px(14.)).flex_none().bg(p.text))
                })
                .into_any_element(),
            None => div()
                .id("group-name")
                .flex_1()
                .min_w_0()
                .h(px(22.))
                .px(px(7.))
                .rounded(px(6.))
                .flex()
                .items_center()
                .hover(|s| s.bg(p.separator))
                .child(
                    div()
                        .truncate()
                        .child(SharedString::from(group.name.clone())),
                )
                .on_click(cx.listener(|view, _, _, cx| view.edit_name(cx)))
                .into_any_element(),
        };
        div()
            .h(px(HEADER))
            .flex()
            .items_center()
            .gap(px(4.))
            .text_size(px(13.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(
                div()
                    .id("group-icon")
                    .size(px(HEADER))
                    .flex_none()
                    .rounded(px(8.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(self.choosing_icon, |d| d.bg(p.module))
                    .hover(|s| s.bg(p.separator))
                    .child(icon)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.choosing_icon = !view.choosing_icon;
                        view.fit(window, cx);
                        cx.notify();
                    })),
            )
            .child(name)
            .into_any_element()
    }

    /// The icons a group can have, and a picture of the user's.
    fn choices(&self, id: &str, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let choice = |name: &'static str, icon: &'static str| {
            div()
                .id(SharedString::from(format!("choice-{name}")))
                .w(px((WIDTH - 2. * PAD) / CHOICES_IN_ROW as f32))
                .h(px(CHOICE))
                .flex_none()
                .rounded(px(8.))
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(p.separator))
                .child(
                    svg()
                        .path(paw_ui::status_icon(icon))
                        .size(px(17.))
                        .text_color(p.text),
                )
        };
        let picture = id.to_string();
        div()
            .h(px(self.choices_height()))
            .flex()
            .flex_wrap()
            .children(GROUP_ICONS.map(|name| {
                let group = id.to_string();
                choice(name, name).on_click(cx.listener(move |view, _, window, cx| {
                    view.choosing_icon = false;
                    set_icon(&view.state, &group, name, cx);
                    view.fit(window, cx);
                }))
            }))
            .child(
                choice("own-picture", "picture").on_click(cx.listener(move |view, _, _, cx| {
                    choose_picture(view.state.clone(), picture.clone(), cx)
                })),
            )
            .into_any_element()
    }

    fn display(&self, level: f32, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        module(p)
            .child(
                div()
                    .h(px(SOUND_HEADER))
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Display"),
            )
            .child(
                div()
                    .h(px(ROW))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        svg()
                            .path(paw_ui::status_icon("sun"))
                            .size(px(20.))
                            .flex_none()
                            .text_color(p.text),
                    )
                    .child(track("brightness", level, p).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, event: &MouseDownEvent, _, cx| {
                            view.dragging_brightness = true;
                            view.set_brightness_at(event.position.x, cx);
                        }),
                    )),
            )
            .into_any_element()
    }

    fn sound(
        &self,
        audio: &AudioState,
        p: &Palette,
        source: gpui::WindowId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let volume = if audio.muted { 0. } else { audio.volume };
        let open = self.outputs_open;
        let current = audio
            .outputs
            .iter()
            .find(|o| o.default)
            .map(|o| o.name.clone())
            .unwrap_or_else(|| "No output".into());
        let mut outputs = div().flex().flex_col().mt(px(6.)).child(
            // The current output; a click unfolds the list of the others.
            div()
                .id("outputs-toggle")
                .h(px(ROW))
                .px(px(6.))
                .mx(px(-6.))
                .rounded(px(6.))
                .flex()
                .items_center()
                .gap(px(8.))
                .text_size(px(12.))
                .hover(|s| s.bg(p.separator))
                .child(
                    div()
                        .w(px(12.))
                        .flex_none()
                        .text_color(p.dim)
                        .child(if open { "▾" } else { "▸" }),
                )
                .child(div().flex_1().min_w_0().truncate().child(if open {
                    "Output".into()
                } else {
                    current
                }))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.set_outputs_open(!open, window, cx);
                })),
        );
        for (i, output) in audio.outputs.iter().enumerate().filter(|_| open) {
            let id = output.id.clone();
            outputs = outputs.child(
                div()
                    .id(("output", i))
                    .h(px(ROW))
                    .px(px(6.))
                    .mx(px(-6.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(12.))
                    .hover(|s| s.bg(p.separator))
                    .child(
                        div()
                            .w(px(12.))
                            .flex_none()
                            .when(output.default, |d| d.child("✓")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(output.name.clone()),
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if let Some(audio) = view.audio.as_mut() {
                            for o in &mut audio.outputs {
                                o.default = o.id == id;
                            }
                        }
                        platform::change_audio(AudioChange::Output(id.clone()));
                        // Chosen: fold the list again.
                        view.set_outputs_open(false, window, cx);
                    })),
            );
        }
        module(p)
            .flex()
            .flex_col()
            .child(
                // Dragged out (onto the menu bar strip), the volume item
                // goes back to the menu bar if it was moved in here.
                div()
                    .id("sound-title")
                    .h(px(SOUND_HEADER))
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Sound")
                    .on_drag(
                        DraggedStatus {
                            key: VOLUME_KEY.into(),
                            preview: DragPreview::Svg(paw_ui::volume_icon(
                                audio.volume,
                                audio.muted,
                            )),
                            color: p.text,
                            source,
                        },
                        |dragged, _, _, cx| cx.new(|_| dragged.clone()),
                    ),
            )
            .child(
                div()
                    .h(px(ROW))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .id("mute")
                            .size(px(20.))
                            .flex_none()
                            .child(
                                svg()
                                    .path(paw_ui::volume_icon(audio.volume, audio.muted))
                                    .size_full()
                                    .text_color(p.text),
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                if let Some(audio) = view.audio.as_mut() {
                                    audio.muted = !audio.muted;
                                    platform::change_audio(AudioChange::Muted(audio.muted));
                                    cx.notify();
                                }
                            })),
                    )
                    .child(track("track", volume, p).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, event: &MouseDownEvent, _, cx| {
                            view.dragging_volume = true;
                            view.set_volume_at(event.position.x, cx);
                        }),
                    )),
            )
            .child(outputs)
            .into_any_element()
    }

    fn now_playing(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let playing = self.controls.now_playing.clone();
        let button = |id: &'static str,
                      icon: &'static str,
                      command: MediaCommand,
                      cx: &mut Context<Self>| {
            div()
                .id(id)
                .size(px(30.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(p.separator))
                .child(
                    svg()
                        .path(paw_ui::status_icon(icon))
                        .size(px(16.))
                        .text_color(p.text),
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    if command == MediaCommand::PlayPause
                        && let Some(now) = view.controls.now_playing.as_mut()
                    {
                        now.playing = !now.playing;
                    }
                    platform::media(command);
                    cx.notify();
                }))
        };
        let content = match playing {
            Some(now) => div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(labels(
                    p,
                    now.title,
                    if now.artist.is_empty() {
                        now.app
                    } else {
                        format!("{} · {}", now.artist, now.app)
                    },
                ))
                .child(button("previous", "previous", MediaCommand::Previous, cx))
                .child(button(
                    "play-pause",
                    if now.playing { "pause" } else { "play" },
                    MediaCommand::PlayPause,
                    cx,
                ))
                .child(button("next", "next", MediaCommand::Next, cx)),
            None => div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(round_icon(p, "play", false, None))
                .child(labels(p, "Not Playing", "Music and videos show up here")),
        };
        module(p)
            .h(px(NOW_PLAYING_HEIGHT))
            .flex()
            .flex_col()
            .justify_center()
            .child(content)
            .into_any_element()
    }
}

impl Render for ControlCenter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Drags started here are shown only here.
        let source = window.window_handle().window_id();
        let p = palette(crate::theme::appearance(window));
        let tiles = tiles(&self.place, &self.state, cx);
        let order: Rc<Vec<String>> = Rc::new(tiles.iter().map(|t| t.key.to_string()).collect());
        let (places, rows) = self.grid(&tiles, cx);
        let group = self.group_id().map(str::to_owned);
        let mut grid = div().relative().h(px(span(rows.max(1), CELL_H)));
        if group.is_none() {
            grid = grid.child(div().absolute().left_0().top_0().child(self.radios(&p, cx)));
        }
        for (tile, (at, size)) in tiles.into_iter().zip(places) {
            grid = grid.child(self.tile(tile, at, size, order.clone(), &p, source, cx));
        }
        let mut parts: Vec<AnyElement> = Vec::new();
        if let Some(id) = &group {
            parts.push(self.header(id, &p, cx));
            if self.choosing_icon {
                parts.push(self.choices(id, &p, cx));
            }
        }
        parts.push(grid.into_any_element());
        if group.is_none() {
            if let Some(level) = self.brightness {
                parts.push(self.display(level, &p, cx));
            }
            if let Some(audio) = self.audio.clone() {
                parts.push(self.sound(&audio, &p, source, cx));
            }
            parts.push(self.now_playing(&p, cx));
        }
        let body = div()
            .id("body")
            .absolute()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(px(PAD))
            .flex()
            .flex_col()
            .gap(px(GAP))
            .children(parts.into_iter().map(|part| div().flex_none().child(part)));

        // While an item is dragged: where it goes if let go now.
        let hint = (cx.has_active_drag() && self.resizing.is_none()).then(|| {
            let out = self.drag_out.is_some();
            div()
                .absolute()
                .left(px(PAD))
                .right(px(PAD))
                // In a group over its name: its tiles may be all there is.
                .map(|d| match &group {
                    Some(_) => d.top(px(PAD - 1.)),
                    None => d.bottom(px(PAD)),
                })
                .h(px(DROP_HINT))
                .rounded(px(10.))
                .bg(if out { p.accent } else { p.hint })
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .text_color(if out { hsla(0., 0., 1., 1.) } else { p.dim })
                .child(if out {
                    "Let go to put it back in the menu bar"
                } else {
                    "Drag out of the panel to put it back in the menu bar"
                })
        });
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
                if view.dragging_brightness {
                    if event.pressed_button == Some(MouseButton::Left) {
                        view.set_brightness_at(event.position.x, cx);
                    } else {
                        view.dragging_brightness = false;
                    }
                }
                if view.dragging_volume {
                    if event.pressed_button == Some(MouseButton::Left) {
                        view.set_volume_at(event.position.x, cx);
                    } else {
                        view.dragging_volume = false;
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    view.dragging_brightness = false;
                    view.dragging_volume = false;
                    view.drag_out = None;
                    view.drop_at = None;
                    view.finish_resizing(cx);
                }),
            )
            // The pointer is held by this window while dragging: moves and
            // the release outside it still come here.
            .on_drag_move::<DraggedStatus>(cx.listener(
                |view, event: &DragMoveEvent<DraggedStatus>, _, cx| {
                    let key = event.drag(cx).key.clone();
                    let out = !event.bounds.contains(&event.event.position)
                        && !matches!(key.as_ref(), DND_KEY | FILES_KEY);
                    let drag_out = out.then_some(key);
                    if view.drag_out != drag_out {
                        view.drag_out = drag_out;
                        cx.notify();
                    }
                },
            ))
            .on_drag_move::<DraggedCorner>(cx.listener(
                |view, event: &DragMoveEvent<DraggedCorner>, window, cx| {
                    let DraggedCorner { tile, at } = event.drag(cx).clone();
                    let mut top = PAD + f32::from(view.scroll.offset().y);
                    if view.group_id().is_some() {
                        top += HEADER + GAP;
                        if view.choosing_icon {
                            top += view.choices_height() + GAP;
                        }
                    }
                    let left = PAD + at[0] as f32 * (CELL_W + GAP);
                    let top = top + at[1] as f32 * (CELL_H + GAP);
                    let to = event.event.position;
                    let size = tiles::clamp([
                        cells(f32::from(to.x) - left, CELL_W),
                        cells(f32::from(to.y) - top, CELL_H),
                    ]);
                    let now = Some((tile, size));
                    if view.resizing != now {
                        view.resizing = now;
                        view.fit(window, cx);
                        cx.notify();
                    }
                },
            ))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    view.drop_at = None;
                    view.finish_resizing(cx);
                    let Some(key) = view.drag_out.take() else {
                        return;
                    };
                    view.state
                        .update(cx, |state, cx| state.put_item(&key, &Place::MenuBar, cx));
                    window.remove_window();
                }),
            )
            .size_full()
            .relative()
            .overflow_hidden()
            .font_family(ui_font())
            .text_color(p.text)
            .child(crate::frost::see_through_layer(
                window,
                cx,
                crate::frost::PANEL_GLASS,
            ))
            .child(div().absolute().size_full().bg(p.tint))
            .child(body)
            .children(hint)
    }
}
