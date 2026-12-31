//! The dock: pinned and running apps, floating above all windows.
//!
//! A translucent pane with one fine rim and rounded corners; on Windows,
//! live glass under it (a window of its own, see `paw_win32::glass`).
//! Icons carry a soft shadow; under the
//! pointer an app's name floats above it; pressed, an icon darkens and
//! sinks a little; a starting app hops until its window shows; icons of
//! apps that come and go grow in and shrink out, and the dock widens and
//! narrows with them. Magnification is there too, off by default
//! (`[dock] magnification`).
//!
//! Everything moves on springs (see `motion`) and is drawn by GPUI on the
//! GPU; frames are asked for only while something moves.
//!
//! The window is larger than the pill: room above for names, hops and
//! magnified icons. While nothing happens there, the window's shape is cut
//! down to the pill, so it never catches clicks meant for windows beneath.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, BoxShadow, Context, Entity, ExternalPaths, FontWeight, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Render,
    RenderImage, SharedString, StatefulInteractiveElement, Styled, Window, div, hsla, img,
    linear_color_stop, linear_gradient, point, prelude::FluentBuilder, px,
};

use futures::{FutureExt, future::Either};
use paw_core::{MediaCommand, MenuItem, ProgressKind};

use paw_xserver::Pointer;

use crate::menu::{self, Placement};
use crate::motion::{Feel, Springs};
use crate::platform::{self, NativeHandle};
use crate::state::{DockItem, ShellState, WindowMarks};
use crate::theme::{Theme, ui_font};

/// Inside the pill, left and right of the icons.
const PAD_X: f32 = 14.;
/// Inside the pill, above the icons.
const PAD_TOP: f32 = 10.;
/// Below the icons: the running dot's room.
const DOT_SPACE: f32 = 10.;
const DOT: f32 = 4.;
const GAP: f32 = 6.;
const BORDER: f32 = 1.;
const SHADOW_PAD: f32 = 4.;
/// How much of the pill's tint stays over the live glass.
const GLASS_TINT: f32 = 0.45;
/// The separator between pinned and other apps, and its margins.
const SEPARATOR: f32 = 1.;
const SEPARATOR_PAD: f32 = 5.;

/// Pressed: the icon shrinks by this much and darkens.
const PRESS_SHRINK: f32 = 0.06;
const PRESS_DARKEN: f32 = 0.36;
/// A starting app's hop: height as a share of the icon, one hop's time.
const HOP: f32 = 0.5;
const HOP_TIME: f32 = 0.62;
/// Hops when an app asks for attention.
const CALL_HOPS: f32 = 3.;
/// Redrawing of progress with no telling how long, and how long its light
/// takes to cross (seconds).
const BUSY_FRAME: Duration = Duration::from_millis(33);
const BUSY_TIME: f32 = 1.4;
/// An app's menu waits this long to hear what the app plays.
const MEDIA_WAIT: Duration = Duration::from_millis(150);
/// The same for what it offers to do: the first time takes longest.
const TASKS_WAIT: Duration = Duration::from_millis(300);
/// Hops at most this long when no window appears (s).
const HOP_LIMIT: f32 = 5.;
/// Magnification reaches this many icons to either side.
const MAGNIFY_REACH: f32 = 3.;

/// The name above a hovered icon.
const TIP_H: f32 = 26.;
const TIP_GAP: f32 = 10.;
/// How far its shadow reaches above it.
const TIP_SHADOW: f32 = 8.;
/// Room left and right of the pill for names at its ends.
const SIDE: f32 = 90.;

const PRESS: Feel = Feel::new(0.1, 1.);
const RELEASE: Feel = Feel::new(0.32, 0.62);
const GROW: Feel = Feel::new(0.42, 0.86);
const DOT_FEEL: Feel = Feel::new(0.36, 0.55);
const MAGNIFY: Feel = Feel::new(0.22, 1.);
const TIP: Feel = Feel::new(0.16, 1.);
/// Sliding away for a full-screen app, and back.
const SLIDE: Duration = Duration::from_millis(260);
/// How often to look for a full-screen app in front.
const FULLSCREEN_POLL: Duration = Duration::from_millis(250);

const APPS: &str = "\u{0}apps";
const GAP_KEY: &str = "\u{0}gap";
const TRASH_KEY: &str = "\u{0}trash";
const SEPARATOR2_KEY: &str = "\u{0}separator2";
/// How often to look whether the Trash filled or emptied.
const TRASH_POLL: Duration = Duration::from_secs(2);
/// At most this many items in a folder's list.
const STACK_ITEMS: usize = 30;
/// A press becomes a drag past this distance (px).
const DRAG_START: f32 = 6.;
const SEPARATOR_KEY: &str = "\u{0}separator";

pub fn pill_height(icon: f32) -> f32 {
    BORDER * 2. + PAD_TOP + icon + DOT_SPACE
}

fn radius(icon: f32) -> f32 {
    (pill_height(icon) * 0.29).round()
}

/// Room above the pill: for names with their shadow, also over an icon
/// that is magnified and hops (names stand clear of the pill and the icon).
fn headroom(icon: f32, magnification: f32) -> f32 {
    let rise = icon * (magnification - 1.) + icon * HOP - PAD_TOP;
    (rise.max(0.) + TIP_GAP + TIP_H + TIP_SHADOW).ceil()
}

#[derive(Clone)]
enum Kind {
    App(DockItem),
    Apps,
    Separator,
    /// Room opened where a dragged app would land.
    Gap,
    PinFolder,
    /// A folder at the end of the dock: a click lists what is in it.
    Folder(std::path::PathBuf, SharedString),
    /// A widget (its id, its name), live, before the folders.
    Widget(String, SharedString),
    Trash,
}

/// What files dropped on a dock item do.
pub(crate) enum FileDrop {
    Pin,
    Trash,
    /// Moved into the folder.
    Into(std::path::PathBuf),
    /// Opened with the app.
    OpenWith(DockItem),
}

impl Kind {
    fn file_drop(&self) -> Option<FileDrop> {
        match self {
            Kind::PinFolder => Some(FileDrop::Pin),
            Kind::Trash => Some(FileDrop::Trash),
            Kind::Folder(path, _) => Some(FileDrop::Into(path.clone())),
            Kind::App(item) => Some(FileDrop::OpenWith(item.clone())),
            _ => None,
        }
    }

    /// The name shown above it.
    fn name(&self) -> Option<SharedString> {
        match self {
            Kind::App(item) => Some(item.name.clone()),
            Kind::Apps => Some("Apps".into()),
            Kind::Folder(_, name) | Kind::Widget(_, name) => Some(name.clone()),
            Kind::PinFolder => Some("Pin to Dock".into()),
            Kind::Trash => Some("Trash".into()),
            Kind::Separator | Kind::Gap => None,
        }
    }
}

#[derive(Clone)]
struct Slot {
    key: SharedString,
    kind: Kind,
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// An icon prepared for the dock: resampled to the pixels it is drawn at
/// (the GPU's plain filtering would alias a 128 px icon drawn at 48), with
/// its soft shadow and its silhouette (to darken it when pressed).
struct Art {
    image: Arc<RenderImage>,
    shadow: Arc<RenderImage>,
    mask: Arc<RenderImage>,
    /// The shadow's margin around the icon, as a share of its side.
    shadow_pad: f32,
    /// A small icon (the program has no large one): drawn at about its own
    /// size on a plate, not blown up. Its side as a share of the plate.
    small: Option<f32>,
}

/// Where the dock takes clicks (`None`: all of it) and what shows of it
/// without a compositor (X11), as rounded rectangles in physical px.
type ShapeKey = (
    Option<(i32, i32, i32, i32, i32)>,
    Option<(i32, i32, i32, i32, i32)>,
);

pub struct DockView {
    state: Entity<ShellState>,
    handle: NativeHandle,
    /// The monitor it is on; `None` for the primary.
    screen: Option<u64>,
    /// It was called to another one: it slides away, and out there.
    jump: Option<u64>,
    /// The pointer was at the lower edge of that one.
    edge: Option<u64>,
    /// Last frame given to the window (physical px, screen coordinates).
    frame: Option<(i32, i32, i32, i32)>,
    /// Last shape given to the window.
    shape: Option<ShapeKey>,
    /// The window's place on the screen (logical px).
    origin: (f32, f32),
    /// The live blur under the pill, and the scale it was made for.
    glass: Option<(std::rc::Rc<platform::DockGlass>, f32)>,
    /// Glass could not be made: do not try at every frame.
    glass_failed: bool,
    /// What the dock shows, leaving ones included.
    slots: Vec<Slot>,
    leaving: HashSet<SharedString>,
    first: bool,
    /// Per slot: shown (0–1), running dot (0–1), pressed (0–1).
    presence: Springs<SharedString>,
    dots: Springs<SharedString>,
    press: Springs<SharedString>,
    /// Magnification and the name's visibility, 0–1.
    ui: Springs<&'static str>,
    pointer: Option<(f32, f32)>,
    last_pointer_x: f32,
    hovered: Option<SharedString>,
    pressed: Option<SharedString>,
    /// The name shown (kept while it fades), and whether a click hid it.
    tip: Option<(SharedString, SharedString)>,
    tip_hidden: bool,
    /// Apps starting: since when, and when the hopping ends.
    launching: HashMap<SharedString, (Instant, Option<f32>)>,
    art: HashMap<(usize, u32), Art>,
    /// Badges last drawn: replaced, they give back their textures.
    badges: Vec<Arc<RenderImage>>,
    /// Progress as shown, 0-1: it glides to where it is.
    progress: Springs<SharedString>,
    began: Instant,
    /// Draws the next frame of progress with no telling how long.
    busy: Option<gpui::Task<()>>,
    /// The slots `progress` shows.
    gliding: HashSet<SharedString>,
    /// Last layout, window coordinates: the pill and each slot's icon.
    pill: Rect,
    placed: Vec<(SharedString, Rect)>,
    file_hover: Option<SharedString>,
    folder_drag: Option<bool>,
    previews: Vec<crate::desktop_files::DragPreview>,
    /// Where a press started (window coordinates): moved far enough, it
    /// becomes a drag.
    press_origin: Option<(SharedString, f32, f32)>,
    /// A drag started here, so the release is not a click.
    dragged: bool,
    /// While something is dragged over the dock: the pin index it would
    /// take.
    drop_at: Option<usize>,
    /// Pinned items' resting centres (window x) in pin order, without the
    /// dragged one or the gap: where a drop lands is measured on these.
    pin_centres: Vec<f32>,
    /// Widgets' pictures, by widget id.
    widget_painters: HashMap<String, paw_xserver::ui::Painter>,
    /// A left press on a widget that takes clicks: held back where it was
    /// (a click for it if let go without a drag; dragged, it never hears
    /// of it), or, Alt held, given to it as it is (`None`): it gets the
    /// release too.
    widget_press: Option<(String, Option<(i32, i32)>)>,
    /// Redrawn when the widgets change (once they exist).
    widgets_seen: Option<gpui::Subscription>,
    /// A full-screen app is in front on the dock's screen: it slides away.
    fullscreen: bool,
    edge_revealed: bool,
    slide_phase: f32,
    slide_frame: Option<Instant>,
    _fullscreen_poll: gpui::Task<()>,
    /// Folders' icons (`None`: loading, or none to be had).
    folder_icons: HashMap<std::path::PathBuf, Option<Arc<RenderImage>>>,
    /// The Trash: full or not, and the system's icon for that.
    trash: Option<(bool, Option<Arc<RenderImage>>)>,
    _trash_poll: gpui::Task<()>,
}

impl DockView {
    fn slide_offset(&self) -> f32 {
        let t = self.slide_phase;
        t * t * (3. - 2. * t)
    }

    pub fn new(state: Entity<ShellState>, handle: NativeHandle, cx: &mut Context<Self>) -> Self {
        let reference = DockReference(cx.weak_entity());
        cx.set_global(reference);
        DOCK_HANDLE.set(handle);
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        let drags = crate::drag::drags(cx);
        cx.observe(&drags, |this, drags, cx| this.drag_changed(drags, cx))
            .detach();
        DockView {
            state,
            handle,
            screen: None,
            jump: None,
            edge: None,
            frame: None,
            shape: None,
            origin: (0., 0.),
            glass: None,
            glass_failed: false,
            slots: Vec::new(),
            leaving: HashSet::new(),
            first: true,
            presence: Springs::new(0.),
            dots: Springs::new(0.),
            press: Springs::new(0.),
            ui: Springs::new(0.),
            pointer: None,
            last_pointer_x: 0.,
            hovered: None,
            pressed: None,
            tip: None,
            tip_hidden: false,
            launching: HashMap::new(),
            badges: Vec::new(),
            progress: Springs::new(0.),
            began: Instant::now(),
            busy: None,
            gliding: HashSet::new(),
            art: HashMap::new(),
            pill: Rect::default(),
            placed: Vec::new(),
            file_hover: None,
            folder_drag: None,
            previews: Vec::new(),
            press_origin: None,
            dragged: false,
            drop_at: None,
            pin_centres: Vec::new(),
            widget_painters: HashMap::new(),
            widget_press: None,
            widgets_seen: None,
            fullscreen: false,
            edge_revealed: false,
            // Comes in once the background is there.
            slide_phase: 1.,
            slide_frame: None,
            folder_icons: HashMap::new(),
            trash: None,
            _trash_poll: cx.spawn(async move |this, cx| {
                loop {
                    let full = cx
                        .background_executor()
                        .spawn(async { platform::trash_full() })
                        .await;
                    let known = this
                        .update(cx, |this, _| this.trash.as_ref().map(|(f, _)| *f))
                        .ok();
                    let Some(known) = known else { break };
                    if let Some(full) = full
                        && known != Some(full)
                    {
                        let icon = cx
                            .background_executor()
                            .spawn(async move { platform::trash_icon(full, 128) })
                            .await
                            .and_then(paw_ui::render_image);
                        let _ = this.update(cx, |this, cx| {
                            this.trash = Some((full, icon));
                            cx.notify();
                        });
                    }
                    cx.background_executor().timer(TRASH_POLL).await;
                }
            }),
            _fullscreen_poll: cx.spawn(async move |this, cx| {
                let mut screens = Vec::new();
                let mut exclusive = false;
                let mut checked = Instant::now();
                loop {
                    let interval = if !screens.is_empty() || platform::monitors().len() > 1 {
                        Duration::from_millis(50)
                    } else {
                        FULLSCREEN_POLL
                    };
                    cx.background_executor().timer(interval).await;
                    if screens.is_empty() || checked.elapsed() >= FULLSCREEN_POLL {
                        screens = platform::fullscreen_screens();
                        exclusive = platform::exclusive_fullscreen();
                        checked = Instant::now();
                    }
                    // A game's unseen pointer wanders to the edge by itself,
                    // and coming out over an exclusive one minimizes it.
                    let cursor = platform::cursor_position()
                        .filter(|_| !exclusive && !platform::pointer_held());
                    let alive = this.update(cx, |this, cx| {
                        this.follow_calls(cursor, cx);
                        // The bottom shadow can extend past the display at zero margin.
                        let middle = this.frame.map(|(x, y, w, h)| (x + w / 2, y + h / 2));
                        let screen = middle.and_then(|(mx, my)| {
                            let holds = |s: &&platform::Frame| {
                                mx >= s.0 && mx < s.0 + s.2 && my >= s.1 && my < s.1 + s.3
                            };
                            screens.iter().find(holds).copied()
                        });
                        let covered = screen.is_some();
                        // Keep the dock open across the bottom margin and
                        // the space used by magnified icons.
                        let revealed = covered
                            && matches!((screen, this.frame, cursor),
                                (Some((_, sy, _, sh)), Some((fx, fy, fw, _)), Some((x, y)))
                                if x >= fx && x < fx + fw && y < sy + sh
                                    && (y >= sy + sh - 3 || (this.edge_revealed && y >= fy)));
                        if covered != this.fullscreen || revealed != this.edge_revealed {
                            #[cfg(windows)]
                            if revealed && let platform::NativeHandle::Win32(hwnd) = this.handle {
                                paw_win32::shell_role::raise_dock(hwnd);
                            }
                            if let Some((glass, _)) = &this.glass {
                                glass.restack();
                            }
                            this.fullscreen = covered;
                            this.edge_revealed = revealed;
                            cx.notify();
                        }
                        // A file dragged over from another program and taken
                        // away again leaves no "mouse left" behind: check.
                        if this.pointer.is_some()
                            && let (Some((x, y)), Some((fx, fy, fw, fh))) = (cursor, this.frame)
                            && !(x >= fx && x < fx + fw && y >= fy && y < fy + fh)
                        {
                            this.pointer_left(cx);
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }),
        }
    }

    /// Whether the pointer calls the dock to another monitor, by the place
    /// where a hidden dock comes out.
    fn follow_calls(&mut self, cursor: Option<(i32, i32)>, cx: &mut Context<Self>) {
        let monitors = platform::monitors();
        if let Some(id) = self.screen
            && !monitors.is_empty()
            && !monitors.iter().any(|m| m.id == id)
        {
            // Its monitor is gone.
            (self.screen, self.jump) = (None, None);
            cx.notify();
        }
        let here = self.screen.or_else(crate::screens::primary_id);
        let called = cursor.zip(self.frame).and_then(|((x, y), dock)| {
            let id = crate::screens::under((x, y))?;
            let (mx, my, mw, mh) = crate::screens::frame(Some(id))?;
            let off = (x - (mx + mw / 2)).abs();
            (Some(id) != here && y >= my + mh - 3 && off <= dock.2 / 2).then_some(id)
        });
        let called = called.filter(|_| self.jump.is_none() && !self.dragged);
        // Seen there twice: not on the way to a monitor below.
        if called.is_some() && called == self.edge {
            self.jump = called;
            self.edge = None;
            cx.notify();
        } else {
            self.edge = called;
        }
    }

    /// Out of sight on the old monitor: over to the new one.
    fn land(&mut self) {
        let Some(id) = self.jump.take() else {
            return;
        };
        self.screen = (Some(id) != crate::screens::primary_id()).then_some(id);
        (self.fullscreen, self.edge_revealed) = (false, false);
        let handle = self.handle;
        #[cfg(windows)]
        if let platform::NativeHandle::Win32(hwnd) = handle {
            paw_win32::shell_role::raise_dock(hwnd);
        }
        let _ = handle;
    }

    /// Places the window (centred at the bottom of the display) and cuts
    /// its shape down to `shape`. Both outside of rendering: moving a
    /// window sends it messages.
    fn place(&mut self, w: f32, h: f32, shape: ShapeKey, window: &Window, cx: &mut Context<Self>) {
        let scale = window.scale_factor();
        let screen = match crate::screens::frame(self.screen) {
            Some((x, y, w, h)) => gpui::Bounds {
                origin: point(px(x as f32 / scale), px(y as f32 / scale)),
                size: gpui::size(px(w as f32 / scale), px(h as f32 / scale)),
            },
            None => match window.display(cx) {
                Some(display) => display.bounds(),
                None => return,
            },
        };
        let margin = self.state.read(cx).config.dock.bottom_margin - SHADOW_PAD;
        let x = (f32::from(screen.origin.x) + (f32::from(screen.size.width) - w) / 2.).round();
        let y = f32::from(screen.origin.y) + f32::from(screen.size.height) - margin - h;
        self.origin = (x, y);
        let frame = (
            (x * scale).round() as i32,
            (y * scale).round() as i32,
            (w * scale).round() as i32,
            (h * scale).round() as i32,
        );
        let moved = self.frame != Some(frame);
        if !moved && self.shape == Some(shape) {
            return;
        }
        self.frame = Some(frame);
        self.shape = Some(shape);
        let handle = self.handle;
        let glass = self.glass.as_ref().map(|(glass, _)| glass.clone());
        cx.spawn(async move |_, _| {
            // X11 cuts the window to the new shape before it grows, so the
            // larger window never shows undrawn parts; Windows' region is
            // relative to the new client area.
            if cfg!(windows) {
                if moved {
                    platform::set_frame(handle, frame.0, frame.1, frame.2, frame.3, 0);
                }
                platform::set_shape(handle, shape.0, shape.1);
                if let Some(glass) = glass {
                    glass.set_frame(frame);
                }
            } else {
                platform::set_shape(handle, shape.0, shape.1);
                if moved {
                    platform::set_frame(handle, frame.0, frame.1, frame.2, frame.3, 0);
                }
            }
        })
        .detach();
    }

    /// Brings the slots up to date with the apps: new ones grow in,
    /// gone ones stay (shrinking out) where they were.
    fn update_slots(&mut self, wanted: Vec<Slot>) {
        let keys: HashSet<SharedString> = wanted.iter().map(|s| s.key.clone()).collect();
        let mut merged = wanted.clone();
        let mut previous: Option<SharedString> = None;
        for slot in &self.slots {
            if keys.contains(&slot.key) {
                previous = Some(slot.key.clone());
                continue;
            }
            // Gone: keep it after the slot it followed.
            let at = previous
                .as_ref()
                .and_then(|p| merged.iter().position(|s| &s.key == p))
                .map_or(0, |i| i + 1);
            merged.insert(at, slot.clone());
            previous = Some(slot.key.clone());
            if self.leaving.insert(slot.key.clone()) {
                self.presence.go(slot.key.clone(), 0., GROW);
            }
        }
        for slot in &wanted {
            let known = self.slots.iter().any(|s| s.key == slot.key);
            if self.leaving.remove(&slot.key) || !known {
                if self.first {
                    self.presence.set(slot.key.clone(), 1.);
                } else {
                    self.presence.go(slot.key.clone(), 1., GROW);
                }
            }
        }
        self.first = false;
        // Gone for good once shrunk away.
        let presence = &self.presence;
        let leaving = &mut self.leaving;
        merged.retain(|slot| {
            let gone = leaving.contains(&slot.key) && presence.get(&slot.key) < 0.01;
            if gone {
                leaving.remove(&slot.key);
            }
            !gone
        });
        for key in self
            .slots
            .iter()
            .map(|s| s.key.clone())
            .filter(|k| !merged.iter().any(|s| &s.key == k))
            .collect::<Vec<_>>()
        {
            self.presence.remove(&key);
            self.dots.remove(&key);
            self.progress.remove(&key);
            self.press.remove(&key);
        }
        self.slots = merged;
    }

    /// The pointer moved over the window (window coordinates).
    fn pointer_moved(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        let inside = self.pill.contains(x, y) || self.placed.iter().any(|(_, r)| r.contains(x, y));
        let hovered = if inside {
            self.placed
                .iter()
                .find(|(_, r)| x >= r.x - GAP / 2. && x < r.x + r.w + GAP / 2.)
                .map(|(k, _)| k.clone())
        } else {
            None
        };
        let was_inside = self.pointer.is_some();
        self.pointer = inside.then_some((x, y));
        if inside {
            self.last_pointer_x = x;
        }
        if hovered != self.hovered {
            self.hovered = hovered;
            self.tip_hidden = false;
            cx.notify();
        } else if was_inside != inside || inside {
            cx.notify();
        }
    }

    fn pointer_left(&mut self, cx: &mut Context<Self>) {
        if self.pointer.is_some() || self.hovered.is_some() {
            self.pointer = None;
            self.hovered = None;
            cx.notify();
        }
    }

    fn press_down(&mut self, key: SharedString, at: (f32, f32), cx: &mut Context<Self>) {
        self.press_origin = Some((key.clone(), at.0, at.1));
        self.dragged = false;
        self.pressed = Some(key.clone());
        self.tip_hidden = true;
        self.press.go(key, 1., PRESS);
        cx.notify();
    }

    fn press_up(&mut self, key: SharedString, cx: &mut Context<Self>) {
        if self.pressed.as_ref() == Some(&key) {
            self.pressed = None;
        }
        self.press.go(key, 0., RELEASE);
        cx.notify();
    }

    /// The pointer, window coordinates, in screen coordinates.
    fn to_screen(&self, x: f32, y: f32) -> gpui::Point<gpui::Pixels> {
        point(px(self.origin.0 + x), px(self.origin.1 + y))
    }

    /// The pointer moved with the button down: past a few pixels, the
    /// pressed icon is picked up (a drag starts); while dragging, it
    /// follows.
    fn drag_move(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        if self.dragged {
            crate::drag::move_to(self.to_screen(x, y), cx);
            return;
        }
        let Some((key, x0, y0)) = self.press_origin.clone() else {
            return;
        };
        if (x - x0).hypot(y - y0) < DRAG_START {
            return;
        }
        let Some((payload, icon)) = self.slots.iter().find_map(|s| match &s.kind {
            Kind::App(item) if s.key == key => {
                Some((crate::drag::Payload::Dock(item.clone()), item.icon.clone()))
            }
            Kind::Folder(path, _) if s.key == key => Some((
                crate::drag::Payload::DockFolder(path.clone()),
                self.folder_icons.get(path).cloned().flatten(),
            )),
            Kind::Widget(id, _) if s.key == key => {
                Some((crate::drag::Payload::Widget { id: id.clone() }, None))
            }
            _ => None,
        }) else {
            return;
        };
        self.dragged = true;
        // Picked up: a held press is nobody's.
        if matches!(self.widget_press, Some((_, Some(_)))) {
            self.widget_press = None;
        }
        self.press_origin = None;
        self.pressed = None;
        self.press.go(key, 0., RELEASE);
        crate::drag::start(payload, icon, self.to_screen(x, y), cx);
        cx.notify();
    }

    /// The button let go anywhere (the dock holds the pointer).
    fn drag_release(&mut self, cx: &mut Context<Self>) {
        self.press_origin = None;
        if self.dragged {
            crate::drag::finish(cx);
        }
    }

    /// Something is dragged, moved or let go (from here or another
    /// window): open room where it would land, take it when let go.
    fn drag_changed(&mut self, drags: Entity<crate::drag::Drags>, cx: &mut Context<Self>) {
        let (current, dropped) = {
            let d = drags.read(cx);
            (d.current.clone(), d.dropped.is_some())
        };
        if dropped {
            // A widget let go off the dock is the desktop's to take.
            let ours = drags.read(cx).dropped.as_ref().is_some_and(|drag| {
                !matches!(drag.payload, crate::drag::Payload::Widget { .. })
                    || self.drop_index(drag.at).is_some()
                    || over_trash(drag.at)
            });
            if !ours {
                self.dragged = false;
                self.drop_at = None;
                self.close_gap();
                cx.notify();
                return;
            }
            let Some(drag) = drags.update(cx, |d, _| d.dropped.take()) else {
                return;
            };
            self.drop(drag, cx);
            return;
        }
        let Some(drag) = current else {
            if self.drop_at.take().is_some() {
                cx.notify();
            }
            return;
        };
        if matches!(drag.payload, crate::drag::Payload::DockFolder(_)) {
            let trash = self.folder_over_trash(drag.at);
            crate::drag::set_target(trash, trash.then(|| "Remove from Dock".into()), cx);
            cx.notify();
            return;
        }
        let widget = matches!(drag.payload, crate::drag::Payload::Widget { .. });
        let at = self.drop_index(drag.at);
        if widget {
            // Over the Trash: removed; elsewhere on the dock: kept there.
            let trash = over_trash(drag.at);
            let hint = trash.then(|| SharedString::from("Remove"));
            crate::drag::set_target(at.is_some() && !trash, hint, cx);
            if at != self.drop_at {
                self.drop_at = at;
            }
            cx.notify();
            return;
        }
        let pinned =
            matches!(&drag.payload, crate::drag::Payload::Dock(item) if item.pin.is_some());
        let hint = (at.is_none() && pinned).then(|| SharedString::from("Remove"));
        crate::drag::set_target(at.is_some(), hint, cx);
        if at != self.drop_at {
            self.drop_at = at;
        }
        cx.notify();
    }

    fn folder_over_trash(&self, at: ScreenPoint) -> bool {
        matches!(self.file_target(at), Some((_, FileDrop::Trash, _)))
    }

    /// The pin index a drop at `at` (screen) would take; `None` when not
    /// over the dock.
    fn drop_index(&self, at: gpui::Point<gpui::Pixels>) -> Option<usize> {
        let x = f32::from(at.x) - self.origin.0;
        let y = f32::from(at.y) - self.origin.1;
        let pill = self.pill;
        let reach = pill.h;
        let over = y >= pill.y - reach * 0.7
            && y <= pill.y + pill.h + reach * 0.5
            && x >= pill.x - reach * 0.5
            && x <= pill.x + pill.w + reach * 0.5;
        over.then(|| self.pin_centres.iter().filter(|c| **c < x).count())
    }

    /// The room opened for a drag goes.
    fn close_gap(&mut self) {
        self.slots.retain(|s| s.key.as_ref() != GAP_KEY);
        self.presence.remove(&GAP_KEY.into());
        self.leaving.remove(&SharedString::from(GAP_KEY));
    }

    /// Let go of a drag: put it where it was over, or take it off the dock.
    fn drop(&mut self, drag: crate::drag::Drag, cx: &mut Context<Self>) {
        use crate::drag::Payload;
        if let Payload::Widget { id } = &drag.payload {
            let at = self.drop_index(drag.at).or(self.drop_at);
            self.drop_at = None;
            self.dragged = false;
            self.close_gap();
            if let Some(widgets) = crate::widgets::widgets(cx) {
                let trash = over_trash(drag.at);
                widgets.update(cx, |w, cx| match at {
                    _ if trash => w.remove(id, cx),
                    Some(i) => w.put_in_dock(id, i, cx),
                    None => {}
                });
            }
            cx.notify();
            return;
        }
        let at = self.drop_index(drag.at).or(self.drop_at);
        self.drop_at = None;
        self.dragged = false;
        let key: Option<SharedString> = self.state.update(cx, |s, cx| match (&drag.payload, at) {
            (Payload::DockFolder(path), _) => {
                if self.folder_over_trash(drag.at) {
                    s.remove_folder(path, cx);
                }
                None
            }
            (Payload::App { name, target }, Some(i)) => {
                Some(s.pin_entry(name, target, i, cx).0.into())
            }
            (Payload::Dock(item), Some(i)) => match item.pin {
                Some(from) => {
                    s.move_pin(from, i, cx);
                    Some(item.app.0.clone().into())
                }
                None => s.pin_item_at(item, i, cx).map(|a| a.0.into()),
            },
            (Payload::Dock(item), None) => {
                if let Some(from) = item.pin {
                    s.unpin(from, cx);
                }
                None
            }
            (Payload::App { .. }, None) | (Payload::Widget { .. }, _) => None,
        });
        // The room opened for it becomes its place: no shrink and regrow.
        let room = self.presence.get(&GAP_KEY.into());
        self.slots.retain(|s| s.key.as_ref() != GAP_KEY);
        self.presence.remove(&GAP_KEY.into());
        self.leaving.remove(&SharedString::from(GAP_KEY));
        if let Some(key) = key
            && room > 0.
        {
            self.leaving.remove(&key);
            self.presence.set(key.clone(), room);
            self.presence.go(key, 1., GROW);
        }
        cx.notify();
    }

    /// Above the middle of a slot (screen coordinates): where its menus
    /// open.
    /// Where the dock is on the screen: where `place` put it. Not the
    /// window's bounds: on X11 the window manager frames the dock, and its
    /// position then comes relative to the frame.
    fn screen_origin(&self) -> gpui::Point<gpui::Pixels> {
        point(px(self.origin.0), px(self.origin.1))
    }

    fn anchor_of(&self, key: &SharedString) -> gpui::Point<gpui::Pixels> {
        let origin = self.screen_origin();
        let x = self
            .placed
            .iter()
            .find(|(k, _)| k == key)
            .map_or(self.pill.x + self.pill.w / 2., |(_, r)| r.x + r.w / 2.);
        point(origin.x + px(x), origin.y + px(self.pill.y) - px(6.))
    }

    /// A folder's stack: what is in it, newest first, as a list; then a
    /// way to open the folder itself.
    fn show_stack(
        &mut self,
        path: std::path::PathBuf,
        name: SharedString,
        anchor: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.tip_hidden = true;
        let entries = platform::folder_entries(&path, STACK_ITEMS);
        let mut items: Vec<MenuItem> = entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let label = if e.is_dir {
                    format!("{}/", e.name)
                } else {
                    e.name.clone()
                };
                let item = MenuItem::command(label, i as u64)
                    .icon(paw_core::MenuIcon::File(e.path.clone()));
                match e.when {
                    Some(when) => item.shortcut(short_time(when)),
                    None => item,
                }
            })
            .collect();
        if items.is_empty() {
            let mut empty = MenuItem::command("No items", u64::MAX);
            empty.enabled = false;
            items.push(empty);
        }
        let open = entries.len() as u64;
        items.push(MenuItem::separator());
        items.push(MenuItem::command(format!("Open “{name}”"), open));
        let targets: Vec<std::path::PathBuf> = entries.into_iter().map(|e| e.path).collect();
        menu::close_all(cx);
        menu::open(
            items,
            Placement::Above(anchor),
            move |id, _| match targets.get(id as usize) {
                Some(target) => platform::open_path(target),
                None if id == open => platform::open_path(&path),
                None => {}
            },
            |_| {},
            cx,
        );
    }

    fn show_folder_menu(
        &mut self,
        path: std::path::PathBuf,
        name: SharedString,
        anchor: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.tip_hidden = true;
        const OPEN: u64 = 0;
        const REMOVE: u64 = 1;
        const ADD: u64 = 2;
        let items = vec![
            MenuItem::command(format!("Open “{name}”"), OPEN),
            MenuItem::separator(),
            MenuItem::command("Remove from Dock", REMOVE),
            MenuItem::command("Add a Folder to the Dock…", ADD),
        ];
        let state = self.state.clone();
        menu::close_all(cx);
        menu::open(
            items,
            Placement::Above(anchor),
            move |id, cx| match id {
                OPEN => platform::open_path(&path),
                REMOVE => state.update(cx, |s, cx| s.remove_folder(&path, cx)),
                ADD => add_folder(state, cx),
                _ => {}
            },
            |_| {},
            cx,
        );
    }

    /// The dock's own menu (a click on the dock, not on an icon).
    fn show_dock_menu(&mut self, anchor: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        self.tip_hidden = true;
        const ADD: u64 = 0;
        const TRASH: u64 = 1;
        let shown = self.state.read(cx).config.dock.trash;
        let items = vec![
            MenuItem::command("Add a Folder to the Dock…", ADD),
            MenuItem::command("Show Trash in Dock", TRASH).checked(shown),
        ];
        let state = self.state.clone();
        menu::open(
            items,
            Placement::Above(anchor),
            move |id, cx| match id {
                ADD => add_folder(state, cx),
                TRASH => state.update(cx, |s, cx| s.set_trash(!shown, cx)),
                _ => {}
            },
            |_| {},
            cx,
        );
    }

    fn show_trash_menu(&mut self, anchor: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        self.tip_hidden = true;
        const OPEN: u64 = 0;
        const EMPTY: u64 = 1;
        const ADD: u64 = 2;
        const REMOVE: u64 = 3;
        let full = self.trash.as_ref().is_none_or(|(full, _)| *full);
        let mut empty = MenuItem::command("Empty Trash…", EMPTY);
        empty.enabled = full;
        let items = vec![
            MenuItem::command("Open", OPEN),
            empty,
            MenuItem::separator(),
            MenuItem::command("Add a Folder to the Dock…", ADD),
            MenuItem::command("Remove Trash from Dock", REMOVE),
        ];
        let state = self.state.clone();
        menu::close_all(cx);
        menu::open(
            items,
            Placement::Above(anchor),
            move |id, cx| match id {
                OPEN => platform::open_trash(),
                EMPTY => platform::empty_trash(),
                ADD => add_folder(state, cx),
                REMOVE => state.update(cx, |s, cx| s.set_trash(false, cx)),
                _ => {}
            },
            |_| {},
            cx,
        );
    }

    /// How high a starting app's icon is now, in icons (0: on the dock).
    fn hop(&mut self, key: &SharedString, running: bool, now: Instant) -> f32 {
        let Some((start, end)) = self.launching.get_mut(key) else {
            return 0.;
        };
        let t = now.saturating_duration_since(*start).as_secs_f32();
        if end.is_none() && (running || t > HOP_LIMIT) {
            *end = Some((t / HOP_TIME).ceil().max(1.) * HOP_TIME);
        }
        if end.is_some_and(|end| t >= end) {
            self.launching.remove(key);
            return 0.;
        }
        hop_height(t)
    }

    /// The prepared icon for `image` at `pixels` (device px), cached.
    fn art(&mut self, image: &Arc<RenderImage>, pixels: u32) -> Option<&Art> {
        let key = (Arc::as_ptr(image) as usize, pixels);
        match self.art.entry(key) {
            std::collections::hash_map::Entry::Occupied(e) => Some(e.into_mut()),
            std::collections::hash_map::Entry::Vacant(e) => {
                Some(e.insert(prepare_art(image, pixels)?))
            }
        }
    }

    /// Opens an app's menu, once known whether the app plays something and
    /// what it offers to do. One slow to answer does not hold the menu up.
    fn ask_context_menu(&mut self, item: DockItem, event: &MouseDownEvent, cx: &mut Context<Self>) {
        self.tip_hidden = true;
        let event = event.clone();
        let (tell, told) = async_channel::bounded(1);
        if item.is_running() {
            std::thread::spawn(move || {
                let _ = tell.send_blocking(platform::now_playing());
            });
        }
        let (window, target) = self.state.read(cx).tasks_source(&item);
        let (offer, offered) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = offer.send_blocking(platform::app_tasks(window, target.as_deref()));
        });
        cx.spawn(async move |this, cx| {
            let late = cx.background_executor().timer(MEDIA_WAIT);
            let tasks_late = cx.background_executor().timer(TASKS_WAIT);
            let playing = match futures::future::select(told.recv().boxed(), late).await {
                Either::Left((playing, _)) => playing.ok().flatten(),
                Either::Right(_) => None,
            };
            let tasks = match futures::future::select(offered.recv().boxed(), tasks_late).await {
                Either::Left((tasks, _)) => tasks.unwrap_or_default(),
                Either::Right(_) => Vec::new(),
            };
            let _ = this.update(cx, |this, cx| {
                let exe = this.state.read(cx).program_of(&item).map(|(exe, _)| exe);
                let playing = playing.filter(|p| p.is_from(&item.name, exe.as_deref()));
                this.show_context_menu(item, playing, tasks, &event, cx)
            });
        })
        .detach();
    }

    fn show_context_menu(
        &mut self,
        item: DockItem,
        playing: Option<paw_core::NowPlaying>,
        tasks: Vec<platform::AppTask>,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        let origin = self.screen_origin();
        let anchor = point(
            origin.x + event.position.x,
            origin.y + px(self.pill.y) - px(6.),
        );
        self.tip_hidden = true;
        let state = self.state.clone();

        enum Action {
            Focus(paw_core::WindowId),
            Media(MediaCommand),
            Press(paw_core::WindowId, u32),
            Task(platform::AppTask),
            Open,
            OpenElevated,
            TogglePin,
            Hide,
            Quit,
            ForceQuit,
            OpenAtLogin(bool),
            NeverAtLogin(bool),
        }
        // As on the Mac: holding Alt (Option) turns Quit into Force Quit,
        // and an app that stopped answering offers it anyway.
        let hung = state.read(cx).any_hung(&item.windows);
        let force = hung;
        let mut items = Vec::new();
        if hung {
            let mut note = MenuItem::command("Application Not Responding", u64::MAX);
            note.enabled = false;
            items.push(note);
            items.push(MenuItem::separator());
        }
        let mut actions = Vec::new();
        let mut add = |items: &mut Vec<MenuItem>, label: String, action: Action| {
            items.push(MenuItem::command(label, actions.len() as u64));
            actions.push(action);
        };
        {
            let s = state.read(cx);
            for id in item.windows.iter().take(12) {
                let title = s.window_title(*id).unwrap_or_default();
                let title = if title.is_empty() {
                    item.name.to_string()
                } else {
                    title.to_string()
                };
                add(&mut items, title, Action::Focus(*id));
            }
        }
        if !items.is_empty() {
            items.push(MenuItem::separator());
        }
        // Buttons the app itself offers for its windows.
        let offered: Vec<_> = {
            let s = state.read(cx);
            item.windows
                .iter()
                .map(|&id| (id, s.window_buttons(id).to_vec()))
                .filter(|(_, buttons)| !buttons.is_empty())
                .collect()
        };
        let mut own = Vec::new();
        for (id, buttons) in &offered {
            if offered.len() > 1 {
                let title = state.read(cx).window_title(*id).unwrap_or_default();
                let mut heading = MenuItem::command(title.to_string(), u64::MAX);
                heading.enabled = false;
                own.push(heading);
            }
            for button in buttons {
                add(
                    &mut own,
                    button.label.clone(),
                    Action::Press(*id, button.id),
                );
                if let Some(row) = own.last_mut() {
                    row.enabled = button.enabled;
                }
            }
            own.push(MenuItem::separator());
        }
        // What it plays, as in the menus of players on the Mac. A player's
        // own buttons do the same and more.
        if let Some(now) = playing {
            let mut song = MenuItem::command(now.title, u64::MAX);
            song.enabled = false;
            items.push(song);
            let ours = own.is_empty();
            let toggle = if now.playing { "Pause" } else { "Play" };
            for (label, command) in [
                (toggle, MediaCommand::PlayPause),
                ("Next", MediaCommand::Next),
                ("Previous", MediaCommand::Previous),
            ] {
                if ours {
                    add(&mut items, label.into(), Action::Media(command));
                }
            }
            if ours {
                items.push(MenuItem::separator());
            }
        }
        items.append(&mut own);
        let open_label = if item.windows.is_empty() {
            "Open"
        } else {
            "New Window"
        };
        // What the app itself offers to do, but for what the row below does.
        let same = |task: &platform::AppTask| {
            item.pin.is_some() && task.title.eq_ignore_ascii_case(open_label)
        };
        let tasks: Vec<_> = tasks.into_iter().filter(|t| !same(t)).collect();
        let any = !tasks.is_empty();
        for task in tasks {
            add(&mut items, task.title.clone(), Action::Task(task));
        }
        if any {
            items.push(MenuItem::separator());
        }
        if let Some(pin) = item.pin {
            add(&mut items, open_label.into(), Action::Open);
            // While Alt is held.
            if state.read(cx).can_elevate(pin) {
                let mut row = Vec::new();
                let label = format!("{open_label} as Administrator");
                add(&mut row, label, Action::OpenElevated);
                if let (Some(open), Some(elevated)) = (items.pop(), row.pop()) {
                    items.push(open.alternate(elevated));
                }
            }
        }
        if item.pin.is_some() {
            add(&mut items, "Remove from Dock".into(), Action::TogglePin);
        } else if state.read(cx).may_pin(&item) {
            add(&mut items, "Keep in Dock".into(), Action::TogglePin);
        }
        // As on the Mac: Options ▸ Open at Login; and, the shell's own,
        // never at login, whatever the system says.
        let program = state.read(cx).program_of(&item);
        if let Some((exe, _)) = &program
            && let Some(opens) = platform::opens_at_login(exe)
        {
            let blocked = state.read(cx).login_blocked(exe);
            let mut options = Vec::new();
            add(
                &mut options,
                "Open at Login".into(),
                Action::OpenAtLogin(!(opens && !blocked)),
            );
            if let Some(row) = options.last_mut() {
                *row = row.clone().checked(opens && !blocked);
            }
            add(
                &mut options,
                "Never Open at Login".into(),
                Action::NeverAtLogin(!blocked),
            );
            if let Some(row) = options.last_mut() {
                *row = row.clone().checked(blocked);
            }
            items.push(MenuItem::submenu("Options", options));
        }
        if item.is_running() {
            items.push(MenuItem::separator());
            if !item.windows.is_empty() {
                add(&mut items, "Hide".into(), Action::Hide);
            }
            if force {
                add(&mut items, "Force Quit".into(), Action::ForceQuit);
            } else {
                // Force Quit while Alt is held (also when it is pressed
                // with the menu open).
                add(&mut items, "Quit".into(), Action::Quit);
                let mut force_row = Vec::new();
                add(&mut force_row, "Force Quit".into(), Action::ForceQuit);
                if let (Some(quit), Some(force)) = (items.pop(), force_row.pop()) {
                    items.push(quit.alternate(force));
                }
            }
        }

        menu::close_all(cx);
        menu::open(
            items,
            Placement::Above(anchor),
            move |id, cx| {
                let Some(action) = actions.into_iter().nth(id as usize) else {
                    return;
                };
                state.update(cx, |s, cx| match action {
                    Action::Focus(id) => s.activate_window(id),
                    Action::Media(command) => platform::media(command),
                    Action::Press(id, button) => s.press_window_button(id, button),
                    Action::Open => {
                        if let Some(i) = item.pin {
                            s.launch_pin(i)
                        }
                    }
                    Action::Task(task) => platform::run_app_task(task),
                    Action::OpenElevated => {
                        if let Some(i) = item.pin {
                            s.launch_pin_elevated(i)
                        }
                    }
                    Action::TogglePin => s.toggle_pin(&item, cx),
                    Action::Hide => s.minimize_windows(&item.windows),
                    Action::Quit if item.windows.is_empty() => s.quit_in_background(&item, false),
                    Action::ForceQuit if item.windows.is_empty() => {
                        s.quit_in_background(&item, true)
                    }
                    Action::Quit => s.close_windows(&item.windows),
                    Action::ForceQuit => s.force_quit_windows(&item.windows),
                    Action::OpenAtLogin(on) => {
                        let Some((exe, args)) = program.clone() else {
                            return;
                        };
                        if on {
                            s.set_login_blocked(&platform::program_name(&exe), false, cx);
                        }
                        let name = item.name.to_string();
                        // Registry and shortcuts: off the UI thread.
                        std::thread::spawn(move || {
                            if let Err(err) = platform::set_opens_at_login(&exe, &args, &name, on) {
                                log::error!("{name} at login: {err:#}");
                            }
                        });
                    }
                    Action::NeverAtLogin(on) => {
                        if let Some((exe, _)) = &program {
                            s.set_login_blocked(&platform::program_name(exe), on, cx);
                        }
                    }
                })
            },
            |_| {},
            cx,
        );
    }

    /// One app (or the Apps button): its shadow, picture, pressed shade and
    /// running dot, in a box that takes its clicks.
    #[allow(clippy::too_many_arguments)]
    fn render_slot(
        &mut self,
        slot: &Slot,
        at: Rect,
        draw: Rect,
        dot: f32,
        mark: &WindowMarks,
        presence: f32,
        press: f32,
        icon: f32,
        pixels: u32,
        theme: Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let local = |r: Rect| (r.x - at.x, r.y - at.y);
        let (dx, dy) = local(draw);
        let trash_lit = matches!(slot.kind, Kind::Trash)
            && (self.state.read(cx).trash_lit
                || crate::drag::drags(cx)
                    .read(cx)
                    .current
                    .as_ref()
                    .is_some_and(|d| {
                        matches!(d.payload, crate::drag::Payload::DockFolder(_)) && d.over_target
                    }));
        if matches!(slot.kind, Kind::Trash) {
            let origin = window.bounds().origin;

            TRASH_ON_SCREEN.set(Some(gpui::Bounds {
                origin: gpui::point(origin.x + px(at.x), origin.y + px(at.y)),
                size: gpui::size(px(at.w), px(at.h)),
            }));
        }
        let shade = PRESS_DARKEN * press * presence;
        let mut el = div()
            .id(slot.key.clone())
            .absolute()
            .left(px(at.x))
            .top(px(at.y))
            .w(px(at.w))
            .h(px(at.h));
        // Files dragged in from other programs: what a drop here does.
        let drop = slot.kind.file_drop();
        if trash_lit || self.file_hover.as_ref() == Some(&slot.key) {
            // A tray icon held over it (dragged from the menu bar).
            let (lit_x, lit_y, lit_w) = (draw.x - at.x, draw.y - at.y, draw.w);
            el = el.child(
                div()
                    .absolute()
                    .left(px(lit_x - 4.))
                    .top(px(lit_y - 4.))
                    .size(px(lit_w + 8.))
                    .rounded(px((lit_w + 8.) * 0.24))
                    .bg(hsla(0., 0., 1., 0.28)),
            );
        }
        if let Some(drop) = drop {
            let (lit_x, lit_y, lit_w) = (draw.x - at.x, draw.y - at.y, draw.w);
            el = el
                .drag_over::<ExternalPaths>(|style, _, _, _| style)
                .child(
                    // Lit up while files are held over it.
                    div()
                        .id(SharedString::from(format!("{}-lit", slot.key)))
                        .absolute()
                        .left(px(lit_x - 4.))
                        .top(px(lit_y - 4.))
                        .size(px(lit_w + 8.))
                        .rounded(px((lit_w + 8.) * 0.24))
                        .drag_over::<ExternalPaths>(|style, _, _, _| {
                            style.bg(hsla(0., 0., 1., 0.28))
                        }),
                )
                .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                    cx.stop_propagation();
                    this.pointer_left(cx);
                    this.folder_drag = None;
                    cx.notify();
                    let files = paths.paths().to_vec();
                    match &drop {
                        FileDrop::Pin => pin_folders(&this.state, &files, cx),
                        FileDrop::Trash => platform::trash_files(files),
                        FileDrop::Into(folder) => platform::move_files_into(files, folder.clone()),
                        FileDrop::OpenWith(item) => {
                            this.state.read(cx).open_files_with(item, &files)
                        }
                    }
                }));
        }
        let (picture_icon, name) = match &slot.kind {
            Kind::App(item) => (item.icon.clone(), item.name.clone()),
            Kind::Folder(path, name) => {
                (self.folder_icons.get(path).cloned().flatten(), name.clone())
            }
            Kind::Trash => (
                self.trash.as_ref().and_then(|(_, i)| i.clone()),
                "Trash".into(),
            ),
            _ => (None, SharedString::default()),
        };
        // A widget: where its picture is in the tile, and whether it takes
        // clicks.
        let mut widget_tile: Option<(Option<WidgetPicture>, bool)> = None;
        let picture: AnyElement = match &slot.kind {
            Kind::Widget(id, _) => {
                let widgets = crate::widgets::widgets(cx);
                let painter = self.widget_painters.entry(id.clone()).or_default();
                let tile = widgets.as_ref().and_then(|w| {
                    crate::widgets::small_tile(w.read(cx), id, draw.w, painter, window)
                });
                match tile {
                    Some(tile) => {
                        if let (Some(w), Some(((ix, iy), _))) = (&widgets, tile.picture) {
                            let x = self.origin.0 + draw.x + ix;
                            let y = self.origin.1 + draw.y + iy;
                            w.read(cx).show_at(id, x, y, tile.window);
                        }
                        widget_tile = Some((tile.picture, tile.takes_clicks));
                        div()
                            .absolute()
                            .left(px(dx))
                            .top(px(dy))
                            .size(px(draw.w))
                            .opacity(presence)
                            .child(tile.element)
                            .when(shade > 0.005, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .size_full()
                                        .rounded(px(draw.w * 0.225))
                                        .bg(hsla(0., 0., 0., shade)),
                                )
                            })
                            .into_any_element()
                    }
                    None => div().into_any_element(),
                }
            }
            Kind::App(_) | Kind::Folder(..) | Kind::Trash => {
                match picture_icon.as_ref().and_then(|image| {
                    self.art(image, pixels).map(|a| {
                        (
                            a.image.clone(),
                            a.shadow.clone(),
                            a.mask.clone(),
                            a.shadow_pad,
                            a.small,
                        )
                    })
                }) {
                    Some((image, _, _, _, Some(share))) => tile(
                        draw,
                        dx,
                        dy,
                        presence,
                        shade,
                        theme,
                        img(image).size(px(draw.w * share)),
                        theme.dock_tile,
                    ),
                    Some((image, shadow, mask, pad, None)) => {
                        let side = draw.w * (1. + 2. * pad);
                        div()
                            .absolute()
                            .left(px(dx))
                            .top(px(dy))
                            .size(px(draw.w))
                            .child(
                                img(shadow)
                                    .absolute()
                                    .left(px(-draw.w * pad))
                                    .top(px(-draw.w * pad + icon * 0.035))
                                    .size(px(side))
                                    .opacity(theme.dock_shadow * presence),
                            )
                            .child(img(image).absolute().size(px(draw.w)).opacity(presence))
                            .when(shade > 0.005, |d| {
                                d.child(img(mask).absolute().size(px(draw.w)).opacity(shade))
                            })
                            .into_any_element()
                    }
                    None => tile(
                        draw,
                        dx,
                        dy,
                        presence,
                        shade,
                        theme,
                        div()
                            .text_size(px(draw.w * 0.45))
                            .text_color(theme.tooltip_text)
                            .child(initial(&name)),
                        theme.dock_tile,
                    ),
                }
            }
            Kind::Apps => tile(
                draw,
                dx,
                dy,
                presence,
                shade,
                theme,
                // One paw picture at the resting size; the GPU scales it a
                // little while the tile moves.
                img(paw_ui::paw(0, icon * 0.74, window)).size(px(draw.w * 0.74)),
                theme.dock_tile,
            ),
            Kind::PinFolder => tile(
                draw,
                dx,
                dy,
                presence,
                shade,
                theme,
                div()
                    .text_size(px(draw.w * 0.72))
                    .text_color(gpui::rgb(0xffffff))
                    .child("+"),
                theme.dock_tile,
            ),
            Kind::Separator | Kind::Gap => div().into_any_element(),
        };
        el = el.child(picture);
        let at_icon = |x: f32, y: f32, w: f32, h: f32| {
            div()
                .absolute()
                .left(px(dx + draw.w * x))
                .top(px(dy + draw.w * y))
                .w(px(draw.w * w))
                .h(px(draw.w * h))
                .opacity(presence)
        };
        if let Some(drawn) = &mark.over_icon {
            el = el.child(at_icon(0., 0., 1., 1.).child(img(drawn.clone()).size_full()));
        }
        if let Some(badge) = &mark.corner {
            let side = 0.4;
            el = el.child(
                at_icon(1.04 - side, -0.04, side, side).child(img(badge.clone()).size_full()),
            );
        }
        if let Some(progress) = mark.progress {
            let (width, height) = (0.84, 0.13);
            let track = draw.w * height;
            let inset = (track * 0.2).max(1.);
            let room = draw.w * width - 2. * inset;
            let thick = track - 2. * inset;
            let (from, length) = if progress.kind == ProgressKind::Busy {
                // A light crossing over and over.
                let t = (self.began.elapsed().as_secs_f32() / BUSY_TIME).fract();
                let (a, b) = (t * 1.35 - 0.35, t * 1.35);
                (room * a.max(0.), room * (b.min(1.) - a.max(0.)))
            } else {
                let value = self.progress.get(&slot.key).clamp(0., 1.);
                (0., thick + (room - thick) * value)
            };
            let color: gpui::Hsla = match progress.kind {
                ProgressKind::Busy | ProgressKind::Normal => gpui::rgb(0xffffff).into(),
                ProgressKind::Paused => gpui::rgb(0xffc533).into(),
                ProgressKind::Failed => gpui::rgb(0xff5147).into(),
            };
            el = el.child(
                at_icon((1. - width) / 2., 0.8, width, height)
                    .rounded_full()
                    .bg(hsla(0., 0., 0., 0.62))
                    .child(
                        div()
                            .absolute()
                            .left(px(inset + from))
                            .top(px(inset))
                            .w(px(length.max(0.)))
                            .h(px(thick))
                            .rounded_full()
                            .bg(color),
                    ),
            );
        }
        // The running dot, centred under the icon; larger and coloured
        // while the app asks for attention.
        if dot > 0.001 {
            let d = DOT * dot * if mark.attention { 1.5 } else { 1. };
            let (cx_, _) = local(Rect {
                x: draw.x + draw.w / 2.,
                ..draw
            });
            el = el.child(
                div()
                    .absolute()
                    .left(px(cx_ - d / 2.))
                    .top(px(at.h - BORDER - DOT_SPACE / 2. - d / 2.))
                    .size(px(d))
                    .rounded_full()
                    .bg(if mark.attention {
                        // Not the accent colour: that may be grey.
                        gpui::rgb(0xff9500).into()
                    } else {
                        theme.dock_indicator
                    })
                    .opacity(dot.clamp(0., 1.) * presence),
            );
        }
        if self.leaving.contains(&slot.key) {
            return el.into_any_element();
        }
        let key = slot.key.clone();
        let (down, up, out) = (key.clone(), key.clone(), key.clone());
        el = el
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| this.press_up(up.clone(), cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| this.press_up(out.clone(), cx)),
            );
        match &slot.kind {
            Kind::Apps => el
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        menu::close_all(cx);
                        crate::apps::toggle(cx);
                        let p = event.position;
                        this.press_down(down.clone(), (f32::from(p.x), f32::from(p.y)), cx)
                    }),
                )
                .into_any_element(),
            Kind::App(item) => {
                let click_item = item.clone();
                let menu_item = item.clone();
                let pin = item.pin;
                el.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        let p = event.position;
                        this.press_down(down.clone(), (f32::from(p.x), f32::from(p.y)), cx)
                    }),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    // Picked up and moved: not a click.
                    if this.dragged {
                        return;
                    }
                    let item = click_item.clone();
                    if item.windows.is_empty() && item.pin.is_some() {
                        this.launching
                            .entry(key.clone())
                            .or_insert((Instant::now(), None));
                        cx.notify();
                    }
                    this.state.update(cx, |s, _| s.activate_item(&item));
                }))
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        if let Some(i) = pin {
                            this.state.read(cx).launch_pin(i);
                        }
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.ask_context_menu(menu_item.clone(), event, cx)
                    }),
                )
                .into_any_element()
            }
            Kind::Folder(path, name) => {
                let (path, name) = (path.clone(), name.clone());
                let (menu_path, menu_name) = (path.clone(), name.clone());
                let (click_key, menu_key) = (key.clone(), key.clone());
                el.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        let p = event.position;
                        this.press_down(down.clone(), (f32::from(p.x), f32::from(p.y)), cx)
                    }),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let anchor = this.anchor_of(&click_key);
                    if !this.dragged {
                        this.show_stack(path.clone(), name.clone(), anchor, cx)
                    }
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let anchor = this.anchor_of(&menu_key);
                        this.show_folder_menu(menu_path.clone(), menu_name.clone(), anchor, cx)
                    }),
                )
                .into_any_element()
            }
            Kind::Trash => {
                let menu_key = key.clone();
                el.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        let p = event.position;
                        this.press_down(down.clone(), (f32::from(p.x), f32::from(p.y)), cx)
                    }),
                )
                .on_click(|_, _, _| platform::open_trash())
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let anchor = this.anchor_of(&menu_key);
                        this.show_trash_menu(anchor, cx)
                    }),
                )
                .into_any_element()
            }
            Kind::Widget(id, _) => {
                let (picture, takes) = widget_tile.unwrap_or((None, false));
                let (ox, oy) = (draw.x, draw.y);
                // The pointer in the widget's window.
                let inside = move |p: gpui::Point<gpui::Pixels>| -> Option<(i32, i32)> {
                    let ((ix, iy), s) = picture?;
                    Some((
                        ((f32::from(p.x) - ox - ix) / s).floor() as i32,
                        ((f32::from(p.y) - oy - iy) / s).floor() as i32,
                    ))
                };
                let (press_id, up_id, out_id) = (id.clone(), id.clone(), id.clone());
                let (click_id, menu_id, menu_key) = (id.clone(), id.clone(), key.clone());
                el.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        // Its own clicks: held back, a click if not
                        // dragged; Alt held, the press is its own as it is.
                        if takes && let Some((x, y)) = inside(event.position) {
                            if event.modifiers.alt {
                                if let Some(w) = crate::widgets::widgets(cx) {
                                    w.read(cx).pointer(&press_id, Pointer::Press(1), x, y, 0);
                                }
                                this.widget_press = Some((press_id.clone(), None));
                                return;
                            }
                            this.widget_press = Some((press_id.clone(), Some((x, y))));
                        }
                        let p = event.position;
                        this.press_down(down.clone(), (f32::from(p.x), f32::from(p.y)), cx)
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                        this.widget_release(&up_id, inside(event.position), cx)
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                        this.widget_release(&out_id, inside(event.position), cx)
                    }),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    // Not running: a click starts it.
                    if this.dragged {
                        return;
                    }
                    if let Some(w) = crate::widgets::widgets(cx)
                        && w.read(cx).status(&click_id) != crate::widgets::Status::Up
                    {
                        w.update(cx, |w, cx| w.retry(&click_id, cx));
                    }
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.tip_hidden = true;
                        let anchor = this.anchor_of(&menu_key);
                        let Some(widgets) = crate::widgets::widgets(cx) else {
                            return;
                        };
                        let items = widgets.read(cx).small_menu(&menu_id);
                        let id = menu_id.clone();
                        menu::close_all(cx);
                        menu::open(
                            items,
                            Placement::Above(anchor),
                            move |command, cx| {
                                widgets.update(cx, |w, cx| w.run_menu(&id, command, cx))
                            },
                            |_| {},
                            cx,
                        );
                    }),
                )
                .into_any_element()
            }
            Kind::PinFolder | Kind::Separator | Kind::Gap => el.into_any_element(),
        }
    }

    /// The button let go after it was pressed on a widget that takes
    /// clicks: a held press becomes a click (let go on it), one given as
    /// it was gets its release.
    fn widget_release(&mut self, id: &str, at: Option<(i32, i32)>, cx: &mut Context<Self>) {
        let Some((pressed, held)) = self.widget_press.take() else {
            return;
        };
        if pressed != id {
            self.widget_press = Some((pressed, held));
            return;
        }
        let Some(w) = crate::widgets::widgets(cx) else {
            return;
        };
        match (held, at) {
            (Some((px, py)), Some((x, y))) => {
                w.read(cx).pointer(id, Pointer::Press(1), px, py, 0);
                w.read(cx).pointer(id, Pointer::Release(1), x, y, 0);
            }
            (Some(_), None) => {}
            (None, at) => {
                let (x, y) = at.unwrap_or((-1, -1));
                w.read(cx).pointer(id, Pointer::Release(1), x, y, 0);
            }
        }
    }
}

/// How high an icon hops, in icons, `t` seconds after it began: up fast, a
/// moment at the top, down as if falling.
fn hop_height(t: f32) -> f32 {
    let phase = (t / HOP_TIME).fract();
    HOP * (4. * phase * (1. - phase)).powf(0.85)
}

/// Does an app that asked for attention at `called` still hop?
fn still_hopping(now: Instant, called: Instant) -> bool {
    now.saturating_duration_since(called).as_secs_f32() < CALL_HOPS * HOP_TIME
}

/// A drawn tile in place of an icon (the Apps button, apps without one):
/// rounded like app icons, with a soft shadow.
#[allow(clippy::too_many_arguments)]
fn tile(
    draw: Rect,
    dx: f32,
    dy: f32,
    presence: f32,
    shade: f32,
    theme: Theme,
    content: impl IntoElement,
    (top, bottom, border): (gpui::Hsla, gpui::Hsla, gpui::Hsla),
) -> AnyElement {
    let radius = draw.w * 0.225;
    div()
        .absolute()
        .left(px(dx))
        .top(px(dy))
        .size(px(draw.w))
        .rounded(px(radius))
        .flex()
        .items_center()
        .justify_center()
        .bg(linear_gradient(
            180.,
            linear_color_stop(top, 0.),
            linear_color_stop(bottom, 1.),
        ))
        .border_1()
        .border_color(border)
        .shadow(vec![BoxShadow {
            color: hsla(0., 0., 0., theme.dock_shadow * 0.7),
            offset: point(px(0.), px(draw.w * 0.03)),
            blur_radius: px(draw.w * 0.07),
            spread_radius: px(0.),
            inset: false,
        }])
        .opacity(presence)
        .child(content)
        .when(shade > 0.005, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .rounded(px(radius))
                    .bg(hsla(0., 0., 0., shade)),
            )
        })
        .into_any_element()
}

/// Asks for a folder and adds it to the end of the dock.
fn add_folder(state: Entity<ShellState>, cx: &mut gpui::App) {
    platform::pick_folder(cx, move |path, cx| {
        state.update(cx, |s, cx| s.add_folder(path, cx))
    });
}

/// When something arrived, briefly: the time today, else the day.
fn short_time(when: std::time::SystemTime) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let Ok(stamp) = jiff::Timestamp::try_from(when) else {
        return String::new();
    };
    let zone = jiff::tz::TimeZone::system();
    let then = stamp.to_zoned(zone.clone());
    let now = jiff::Timestamp::now().to_zoned(zone);
    let month = MONTHS[(then.month() as usize).saturating_sub(1).min(11)];
    if then.date() == now.date() {
        format!("{:02}:{:02}", then.hour(), then.minute())
    } else if then.year() == now.year() {
        format!("{} {month}", then.day())
    } else {
        format!("{} {month} {}", then.day(), then.year())
    }
}

fn initial(name: &SharedString) -> SharedString {
    name.chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default()
        .into()
}

/// Resamples `image` to `pixels` square (premultiplied, so edges do not
/// fringe) and makes its shadow and silhouette.
fn prepare_art(image: &RenderImage, pixels: u32) -> Option<Art> {
    let size = image.size(0);
    let (w, h) = (size.width.0 as u32, size.height.0 as u32);
    // BGRA, but resampling treats every channel alike.
    let mut source = image::RgbaImage::from_raw(w, h, image.as_bytes(0)?.to_vec())?;
    premultiply(&mut source, true);
    // Icons are fetched at 128 px; one much smaller is a program's small
    // icon: kept about its own size (at most 3/5 of the plate it sits on)
    // rather than blown up and blurred.
    let small = (w < 80).then(|| (w as f32 / pixels as f32).clamp(0.3, 0.6));
    let n = match small {
        Some(share) => (pixels as f32 * share).round() as u32,
        None => pixels,
    }
    .clamp(1, 1024);
    let filter = if n < w {
        image::imageops::FilterType::Triangle
    } else {
        image::imageops::FilterType::CatmullRom
    };
    let mut out = image::imageops::resize(&source, n, n, filter);
    premultiply(&mut out, false);
    let mut mask = image::RgbaImage::new(n, n);
    for (m, p) in mask.pixels_mut().zip(out.pixels()) {
        *m = image::Rgba([0, 0, 0, p.0[3]]);
    }
    let pad = ((n as f32) * 0.1).ceil() as u32;
    let mut shadow = image::RgbaImage::new(n + 2 * pad, n + 2 * pad);
    image::imageops::overlay(&mut shadow, &mask, pad as i64, pad as i64);
    let shadow = image::imageops::blur(&shadow, (n as f32 * 0.035).max(1.));
    let wrap = |i: image::RgbaImage| Arc::new(RenderImage::new(vec![image::Frame::new(i)]));
    Some(Art {
        image: wrap(out),
        shadow: wrap(shadow),
        mask: wrap(mask),
        shadow_pad: pad as f32 / n as f32,
        small,
    })
}

fn paint_rim(
    bounds: gpui::Bounds<gpui::Pixels>,
    r: f32,
    (x, y, strength): (f32, f32, f32),
    window: &mut Window,
) {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let mut paint = |left, top, width, height, alpha: f32| {
        let mask = gpui::ContentMask {
            bounds: gpui::Bounds {
                origin: bounds.origin + point(px(left), px(top)),
                size: gpui::size(px(width), px(height)),
            },
        };
        window.with_content_mask(Some(mask), |window| {
            window.paint_quad(gpui::quad(
                bounds,
                px(r),
                hsla(0., 0., 1., 0.),
                px(BORDER),
                hsla(0., 0., 1., alpha),
                gpui::BorderStyle::Solid,
            ));
        });
    };
    // Ambient light from above and the left, even without the pointer.
    paint(0., 0., w, h * 0.5, 0.12);
    paint(0., 0., r, h, 0.06);
    if strength < 0.001 {
        return;
    }
    // Sample only the rim near the cursor. Every piece clips the same
    // rounded outline, so the highlight stays on the curve at the ends.
    let intensity = |dx: f32, dy: f32| {
        let d = (dx / (1.45 * h)).powi(2) + (dy / (0.85 * h)).powi(2);
        strength * 0.72 * (1. - d).max(0.).powi(3)
    };
    let start = (x - 1.45 * h).max(r);
    let end = (x + 1.45 * h).min(w - r);
    let step = (end - start) / 40.;
    if step > 0. {
        for i in 0..40 {
            let left = start + i as f32 * step;
            for top in [0., h - BORDER] {
                let a = intensity(left + step * 0.5 - x, top - y);
                if a > 0.003 {
                    paint(left, top, step, BORDER, a);
                }
            }
        }
    }
    for left in [0., w - r] {
        if x < left - 1.45 * h || x > left + r + 1.45 * h {
            continue;
        }
        let step = h / 32.;
        for i in 0..32 {
            let top = i as f32 * step;
            let cy = top + step * 0.5;
            let dy = (cy - cy.clamp(r, h - r)).abs();
            let inset = r - (r * r - dy * dy).max(0.).sqrt();
            let edge = if left == 0. { inset } else { w - inset };
            let a = intensity(edge - x, cy - y);
            if a > 0.003 {
                paint(left, top, r, step, a);
            }
        }
    }
}

fn premultiply(image: &mut image::RgbaImage, forward: bool) {
    for p in image.pixels_mut() {
        let a = p.0[3] as u32;
        for c in &mut p.0[..3] {
            *c = if forward {
                ((*c as u32 * a + 127) / 255) as u8
            } else {
                (*c as u32 * 255 + a / 2)
                    .checked_div(a)
                    .map_or(0, |v| v.min(255) as u8)
            };
        }
    }
}

impl Render for DockView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let theme = Theme::for_appearance(crate::theme::appearance(window));
        let (items, icon, magnification, folders, show_trash) = {
            let s = self.state.read(cx);
            let dock = &s.config.dock;
            (
                s.dock_items(),
                dock.icon_size,
                dock.magnification.clamp(1., 3.),
                dock.folders.clone(),
                dock.trash,
            )
        };
        let magnify_on = magnification > 1.001;
        // The dock's widgets (once there are widgets at all).
        let widgets = crate::widgets::widgets(cx);
        if self.widgets_seen.is_none()
            && let Some(w) = &widgets
        {
            self.widgets_seen = Some(cx.observe(w, |_, _, cx| cx.notify()));
        }
        // Widgets' pictures: kept for those in the dock.
        let docked: HashSet<String> = items.iter().filter_map(|i| i.widget.clone()).collect();
        self.widget_painters.retain(|id, _| docked.contains(id));

        // What to show: the Apps button after the file manager (or
        // first), a separator between pinned and other apps.
        let pinned = items.iter().filter(|i| i.pin.is_some()).count();
        let has_separator = pinned > 0 && pinned < items.len();
        let apps_after = items
            .iter()
            .position(|item| platform::is_file_manager(&item.app));
        let apps = || Slot {
            key: APPS.into(),
            kind: Kind::Apps,
        };
        let mut wanted = Vec::new();
        if apps_after.is_none() {
            wanted.push(apps());
        }
        for (i, item) in items.into_iter().enumerate() {
            if has_separator && i == pinned {
                wanted.push(Slot {
                    key: SEPARATOR_KEY.into(),
                    kind: Kind::Separator,
                });
            }
            match item.widget.clone() {
                Some(id) => wanted.push(Slot {
                    key: widget_key(&id),
                    kind: Kind::Widget(id, item.name.clone()),
                }),
                None => wanted.push(Slot {
                    key: item.app.0.clone().into(),
                    kind: Kind::App(item),
                }),
            }
            if apps_after == Some(i) {
                wanted.push(apps());
            }
        }
        // Folders and the Trash at the end, past a line of their own.
        if !folders.is_empty() || show_trash || self.folder_drag == Some(true) {
            wanted.push(Slot {
                key: SEPARATOR2_KEY.into(),
                kind: Kind::Separator,
            });
        }
        for folder in folders {
            let name: SharedString = folder
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| folder.display().to_string())
                .into();
            if !self.folder_icons.contains_key(&folder) {
                self.folder_icons.insert(folder.clone(), None);
                let path = folder.clone();
                cx.spawn(async move |this, cx| {
                    let icon = cx
                        .background_executor()
                        .spawn({
                            let path = path.clone();
                            async move { platform::file_icon(&path, 128) }
                        })
                        .await
                        .and_then(paw_ui::render_image);
                    let _ = this.update(cx, |this, cx| {
                        this.folder_icons.insert(path, icon);
                        cx.notify();
                    });
                })
                .detach();
            }
            wanted.push(Slot {
                key: format!("\u{0}folder:{}", folder.display()).into(),
                kind: Kind::Folder(folder, name),
            });
        }
        if self.folder_drag == Some(true) {
            wanted.push(Slot {
                key: "desktop-pin".into(),
                kind: Kind::PinFolder,
            });
        }
        if show_trash {
            wanted.push(Slot {
                key: TRASH_KEY.into(),
                kind: Kind::Trash,
            });
        }
        // While an icon is dragged: it is out of the row, and room opens
        // where it would land.
        let drag = crate::drag::drags(cx).read(cx).current.clone();
        let dragged_key = match drag.as_ref().map(|d| &d.payload) {
            Some(crate::drag::Payload::Dock(item)) => Some(item.app.0.clone().into()),
            Some(crate::drag::Payload::Widget { id }) => Some(widget_key(id)),
            _ => None,
        };
        if let Some(key) = dragged_key {
            wanted.retain(|s| s.key != key);
        }
        if let Some(at) = self.drop_at.filter(|_| drag.is_some()) {
            let (mut seen, mut pos, mut last_pinned) = (0, None, None);
            for (i, slot) in wanted.iter().enumerate() {
                if is_pinned(&slot.kind) {
                    if seen == at && pos.is_none() {
                        pos = Some(i);
                    }
                    seen += 1;
                    last_pinned = Some(i);
                }
            }
            let pos = pos.unwrap_or_else(|| last_pinned.map_or(0, |i| i + 1));
            wanted.insert(
                pos,
                Slot {
                    key: GAP_KEY.into(),
                    kind: Kind::Gap,
                },
            );
        }
        self.update_slots(wanted);

        // Targets.
        let mut marks: HashMap<SharedString, WindowMarks> = HashMap::new();
        let glided_before = std::mem::take(&mut self.gliding);
        let (mut calling, mut endless) = (false, false);
        for slot in &self.slots {
            if let Kind::App(item) = &slot.kind
                && !self.leaving.contains(&slot.key)
            {
                let running = item.is_running();
                self.dots
                    .go(slot.key.clone(), if running { 1. } else { 0. }, DOT_FEEL);
                let m = self.state.read(cx).marks(&item.windows);
                calling |= m.called.is_some_and(|t| still_hopping(now, t));
                match m.progress {
                    Some(p) if p.kind != ProgressKind::Busy => {
                        // Begins where it is, then glides.
                        if glided_before.contains(&slot.key) {
                            self.progress.go(slot.key.clone(), p.value, GROW);
                        } else {
                            self.progress.set(slot.key.clone(), p.value);
                        }
                        self.gliding.insert(slot.key.clone());
                    }
                    Some(_) => endless = true,
                    None => self.progress.remove(&slot.key),
                }
                marks.insert(slot.key.clone(), m);
            }
        }
        let magnify_target = if self.pointer.is_some() && magnify_on {
            1.
        } else {
            0.
        };
        self.ui.go("magnify", magnify_target, MAGNIFY);
        if let Some((x, y)) = self.pointer {
            for (key, value) in [("light_x", x), ("light_y", y)] {
                if self.ui.get(&"light") < 0.001 {
                    self.ui.set(key, value);
                } else {
                    self.ui.go(key, value, Feel::new(0.14, 1.));
                }
            }
        }
        self.ui.go(
            "light",
            if self.pointer.is_some() { 1. } else { 0. },
            MAGNIFY,
        );
        if self.slide_phase >= 1. {
            self.land();
        }
        let waiting = self.state.read(cx).bars_since().is_none();
        let away = waiting || (self.fullscreen && !self.edge_revealed && !self.dragged);
        let hide_target = if away || self.jump.is_some() { 1. } else { 0. };
        // Reverse along the same curve if the pointer leaves mid-slide.
        if let Some(last) = self.slide_frame {
            let haste = if self.jump.is_some() { 2. } else { 1. };
            let step =
                haste * now.saturating_duration_since(last).as_secs_f32() / SLIDE.as_secs_f32();
            self.slide_phase += (hide_target - self.slide_phase).clamp(-step, step);
        }
        let going = self.slide_phase != hide_target || self.jump.is_some();
        self.slide_frame = going.then_some(now);
        let hide = self.slide_offset();
        let busy =
            self.tip_hidden || self.pressed.is_some() || self.dragged || self.drop_at.is_some();
        let tip_key = match (&self.hovered, busy) {
            (Some(key), false) => Some(key.clone()),
            _ => None,
        };
        match tip_key.and_then(|key| {
            let slot = self.slots.iter().find(|s| s.key == key)?;
            Some((key, slot.kind.name()?))
        }) {
            Some(tip) => {
                self.tip = Some(tip);
                self.ui.go("tip", 1., TIP);
            }
            None => self.ui.go("tip", 0., TIP),
        }
        let moving = self.presence.step(now)
            | self.dots.step(now)
            | self.progress.step(now)
            | self.press.step(now)
            | self.ui.step(now)
            | self.slide_frame.is_some();

        // Layout, window coordinates. Magnification measures the pointer
        // against the resting places, so icons growing never feed back.
        let scale_factor = window.scale_factor();
        let pill_h = pill_height(icon);
        let head = headroom(icon, magnification);
        let r = radius(icon);
        let width_of = |slot: &Slot| match slot.kind {
            Kind::Separator => SEPARATOR + 2. * SEPARATOR_PAD,
            Kind::Gap => icon,
            _ => icon,
        };
        let content = |widths: &[(f32, f32)]| {
            (widths.iter().map(|(w, p)| p * (w + GAP)).sum::<f32>() - GAP).max(0.)
        };
        let all: Vec<(f32, f32)> = self.slots.iter().map(|s| (width_of(s), 1.)).collect();
        let win_w = (content(&all)
            + 2. * (PAD_X + BORDER)
            + icon * (magnification - 1.) * MAGNIFY_REACH
            + 2. * SIDE)
            .ceil();
        let win_h = head + pill_h + SHADOW_PAD;
        let rest: Vec<(f32, f32)> = self
            .slots
            .iter()
            .map(|s| (width_of(s), self.presence.get(&s.key).max(0.)))
            .collect();
        let rest_w = content(&rest) + 2. * (PAD_X + BORDER);
        // Where drops land: pinned apps' centres as if no room were open.
        let base: Vec<(f32, f32)> = self
            .slots
            .iter()
            .zip(&rest)
            .map(|(s, (w, p))| (*w, if matches!(s.kind, Kind::Gap) { 0. } else { *p }))
            .collect();
        let mut cursor = (win_w - content(&base) - 2. * (PAD_X + BORDER)) / 2. + BORDER + PAD_X;
        self.pin_centres = self
            .slots
            .iter()
            .zip(&base)
            .filter_map(|(slot, (w, p))| {
                let centre = cursor + p * w / 2.;
                cursor += p * (w + GAP);
                (is_pinned(&slot.kind) && !self.leaving.contains(&slot.key)).then_some(centre)
            })
            .collect();
        let magnify = self.ui.get(&"magnify");
        let reach = MAGNIFY_REACH * (icon + GAP);
        let mut cursor = (win_w - rest_w) / 2. + BORDER + PAD_X;
        let scales: Vec<f32> = self
            .slots
            .iter()
            .zip(&rest)
            .map(|(slot, (w, p))| {
                let centre = cursor + p * w / 2.;
                cursor += p * (w + GAP);
                if matches!(slot.kind, Kind::Separator) || magnify < 1e-3 {
                    return 1.;
                }
                let d = (self.last_pointer_x - centre).abs();
                let near = if d < reach {
                    (1. + (std::f32::consts::PI * d / reach).cos()) / 2.
                } else {
                    0.
                };
                1. + (magnification - 1.) * magnify * near
            })
            .collect();
        let grown: Vec<(f32, f32)> = rest
            .iter()
            .zip(&scales)
            .map(|((w, p), s)| (w * s, *p))
            .collect();
        // Keep enlarged end icons clear of the curved shoulders. The
        // resting centres above stay fixed as the extra space opens up.
        let edge_pad = PAD_X + (r - PAD_X).max(0.) * magnify.clamp(0., 1.);
        let pill_w = content(&grown) + 2. * (edge_pad + BORDER);
        let pill = Rect {
            x: (win_w - pill_w) / 2.,
            y: head,
            w: pill_w,
            h: pill_h,
        };
        let baseline = head + BORDER + PAD_TOP + icon;

        // The window, and its shape: just the pill while nothing happens
        // above it.
        let active = self.pointer.is_some()
            || self.dragged
            || self.drop_at.is_some()
            || self.pressed.is_some()
            || moving
            || !self.launching.is_empty()
            || calling
            || self.ui.get(&"tip") > 0.01;
        // Away for a full-screen app, or not there yet: nothing to draw or
        // click.
        let hidden = (self.fullscreen || waiting) && hide > 0.995;
        let pill_shape = if hidden {
            (0, 0, 1, 1, 0)
        } else {
            let s = scale_factor;
            (
                ((pill.x - SHADOW_PAD) * s).floor() as i32,
                ((pill.y - SHADOW_PAD) * s).floor() as i32,
                ((pill.w + 2. * SHADOW_PAD) * s).ceil() as i32,
                ((pill.h + 2. * SHADOW_PAD) * s).ceil() as i32,
                ((r - 6.).max(0.) * s).round() as i32,
            )
        };
        let input = (hidden || !active).then_some(pill_shape);
        // Only X11 has use for the visible shape: no need to reshape the
        // window for every frame of an animation elsewhere.
        let visible = (!cfg!(windows)).then_some(pill_shape);
        // Made for one scale; the new one is then placed like the old.
        if !self.state.read(cx).config.dock.blur {
            self.glass = None;
        } else if self.glass.as_ref().is_none_or(|(_, s)| *s != scale_factor) && !self.glass_failed
        {
            self.glass = platform::DockGlass::new(self.handle, scale_factor)
                .map(|glass| (std::rc::Rc::new(glass), scale_factor));
            self.glass_failed = self.glass.is_none();
            self.frame = None;
        }
        self.place(win_w, win_h, (input, visible), window, cx);
        // Slid down out of the window (and faded a little) when away.
        let drop_by = hide * (pill_h + 2. * SHADOW_PAD);
        if let Some((glass, _)) = &self.glass {
            let s = scale_factor;
            glass.set_pane((!hidden).then_some(platform::GlassPane {
                x: pill.x * s,
                y: (pill.y + drop_by) * s,
                width: pill.w * s,
                height: pill.h * s,
                radius: r * s,
                opacity: 1. - 0.4 * hide.min(1.),
            }));
        }
        self.pill = pill;

        // The slots.
        let pixels = (icon * magnification * scale_factor).round() as u32;
        let mut children: Vec<AnyElement> = Vec::new();
        let mut placed = Vec::new();
        let mut badges = Vec::new();
        let mut cursor = pill.x + BORDER + edge_pad;
        let slots = self.slots.clone();
        for (slot, ((w, p), s)) in slots.iter().zip(rest.iter().zip(&scales)) {
            let x = cursor;
            cursor += p * (w * s + GAP);
            if *p < 0.002 {
                continue;
            }
            let centre = x + p * w * s / 2.;
            if let Kind::Gap = slot.kind {
                continue;
            }
            if let Kind::Separator = slot.kind {
                let h = pill_h * 0.56 * p;
                children.push(
                    div()
                        .absolute()
                        .left(px(centre - SEPARATOR / 2.))
                        .top(px(pill.y + (pill_h - h) / 2. - DOT_SPACE * 0.25))
                        .w(px(SEPARATOR))
                        .h(px(h))
                        .bg(theme.dock_separator)
                        .opacity(p.clamp(0., 1.))
                        .into_any_element(),
                );
                continue;
            }
            let running = matches!(&slot.kind, Kind::App(i) if !i.windows.is_empty());
            let mark = marks.remove(&slot.key).unwrap_or_default();
            let mut hop = self.hop(&slot.key, running, now);
            if let Some(called) = mark.called.filter(|&t| still_hopping(now, t)) {
                hop = hop.max(hop_height(now.duration_since(called).as_secs_f32()));
            }
            let hop = hop * icon;
            let press = self.press.get(&slot.key).clamp(0., 1.2);
            let size = icon * s * p.max(0.);
            let side = size * (1. - PRESS_SHRINK * press);
            let draw = Rect {
                x: centre - side / 2.,
                y: baseline - size + (size - side) / 2. - hop,
                w: side,
                h: side,
            };
            let top = draw.y.min(pill.y);
            let at = Rect {
                x: centre - size.max(icon * p) / 2.,
                y: top,
                w: size.max(icon * p),
                h: pill.y + pill.h - top,
            };
            if !self.leaving.contains(&slot.key) {
                placed.push((slot.key.clone(), at));
            }
            let dot = self.dots.get(&slot.key);
            children.push(self.render_slot(
                slot,
                at,
                draw,
                dot,
                &mark,
                p.clamp(0., 1.),
                press,
                icon,
                pixels,
                theme,
                window,
                cx,
            ));
            badges.extend([mark.corner, mark.over_icon].into_iter().flatten());
        }
        self.placed = placed;
        for old in std::mem::replace(&mut self.badges, badges) {
            if !self.badges.iter().any(|b| Arc::ptr_eq(b, &old)) {
                let _ = window.drop_image(old);
            }
        }
        self.busy = (endless && !hidden).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(BUSY_FRAME).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });

        // Icons not shown any more give back their textures.
        let used: HashSet<usize> = self
            .slots
            .iter()
            .filter_map(|s| match &s.kind {
                Kind::App(item) => item.icon.as_ref().map(|i| Arc::as_ptr(i) as usize),
                Kind::Folder(path, _) => self
                    .folder_icons
                    .get(path)
                    .cloned()
                    .flatten()
                    .map(|i| Arc::as_ptr(&i) as usize),
                Kind::Trash => self
                    .trash
                    .as_ref()
                    .and_then(|(_, i)| i.as_ref())
                    .map(|i| Arc::as_ptr(i) as usize),
                _ => None,
            })
            .collect();
        let stale: Vec<(usize, u32)> = self
            .art
            .keys()
            .filter(|(ptr, px_)| !used.contains(ptr) || *px_ != pixels)
            .copied()
            .collect();
        for key in stale {
            if let Some(art) = self.art.remove(&key) {
                for image in [art.image, art.shadow, art.mask] {
                    let _ = window.drop_image(image);
                }
            }
        }

        // The name above the hovered icon.
        let tip_amount = self.ui.get(&"tip").clamp(0., 1.);
        let tip = self.tip.clone().and_then(|(key, name)| {
            let (_, at) = self.placed.iter().find(|(k, _)| *k == key)?;
            Some((name, *at))
        });
        if tip.is_none() && tip_amount < 0.01 {
            self.tip = None;
        }
        let tip = tip.filter(|_| tip_amount > 0.01).map(|(name, at)| {
            let bottom = at.y - TIP_GAP + (1. - tip_amount) * 4.;
            div()
                .absolute()
                .left(px(at.x + at.w / 2. - 160.))
                .w(px(320.))
                .top(px(bottom - TIP_H))
                .h(px(TIP_H))
                .flex()
                .justify_center()
                .opacity(tip_amount)
                .child(
                    div()
                        .h(px(TIP_H))
                        .px(px(11.))
                        .flex()
                        .items_center()
                        .rounded(px(9.))
                        .bg(theme.dock_tip)
                        .border_1()
                        .border_color(theme.dock_tip_border)
                        .shadow(vec![BoxShadow {
                            color: hsla(0., 0., 0., 0.22),
                            offset: point(px(0.), px(3.)),
                            blur_radius: px(10.),
                            spread_radius: px(0.),
                            inset: false,
                        }])
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.tooltip_text)
                        .whitespace_nowrap()
                        .child(name),
                )
        });

        if moving || calling || !self.launching.is_empty() {
            window.request_animation_frame();
        }

        // Draw the fill and edge on the same rounded quad so they share
        // the exact corner contour at every scale.
        let light = (
            self.ui.get(&"light_x") - pill.x,
            self.ui.get(&"light_y") - pill.y - drop_by,
            self.ui.get(&"light").clamp(0., 1.),
        );
        let pill_el = div()
            .absolute()
            .left(px(pill.x))
            .top(px(pill.y))
            .w(px(pill.w))
            .h(px(pill.h))
            .rounded(px(r))
            .border(px(BORDER))
            .border_color(theme.dock_border)
            // Over the live glass a lighter tint does.
            .bg(if self.glass.is_some() {
                theme.dock_tint.opacity(GLASS_TINT)
            } else {
                theme.dock_tint
            })
            .shadow(vec![BoxShadow {
                color: hsla(0., 0., 0., 0.14),
                offset: point(px(0.), px(1.)),
                blur_radius: px(3.),
                spread_radius: px(0.),
                inset: false,
            }])
            .when(self.file_hover.as_deref() == Some("desktop-pin"), |d| {
                d.border_color(hsla(0., 0., 1., 0.85))
                    .bg(hsla(0., 0., 1., 0.32))
            });

        div()
            .id("dock")
            .relative()
            .size_full()
            .font_family(ui_font())
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(drop_by))
                    .size_full()
                    .opacity(1. - 0.4 * hide.min(1.))
                    .child(pill_el)
                    .child(
                        gpui::canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                paint_rim(bounds, r, light, window);
                            },
                        )
                        .absolute()
                        .left(px(pill.x))
                        .top(px(pill.y))
                        .w(px(pill.w))
                        .h(px(pill.h)),
                    )
                    .children(children)
                    .children(tip),
            )
            .children(self.previews.iter().map(|p| p.render(self.screen_origin())))
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                let p = event.position;
                this.pointer_moved(f32::from(p.x), f32::from(p.y), cx)
            }))
            // While pressed or dragging the dock holds the pointer: moves
            // outside the window come too, but only to a window-wide
            // listener.
            .when(self.press_origin.is_some() || self.dragged, |d| {
                let view = cx.entity();
                d.child(
                    gpui::canvas(
                        |_, _, _| {},
                        move |_, _, window, _| {
                            let view = view.clone();
                            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                if phase != gpui::DispatchPhase::Bubble
                                    || event.pressed_button != Some(MouseButton::Left)
                                {
                                    return;
                                }
                                let p = event.position;
                                view.update(cx, |this, cx| {
                                    this.drag_move(f32::from(p.x), f32::from(p.y), cx)
                                });
                            });
                        },
                    )
                    .absolute()
                    .size_full(),
                )
            })
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.drag_release(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.drag_release(cx)),
            )
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered {
                    this.pointer_left(cx)
                }
            }))
            // Any other click on the dock dismisses open menus.
            .on_mouse_down(MouseButton::Left, |_, _, cx| menu::close_all(cx))
            .on_drag_move::<ExternalPaths>(cx.listener(
                |this, event: &gpui::DragMoveEvent<ExternalPaths>, _, cx| {
                    // Check the filesystem only once per incoming drag.
                    if this.folder_drag.is_none() {
                        this.folder_drag = Some(event.drag(cx).paths().iter().any(|p| p.is_dir()));
                        cx.notify();
                    }
                },
            ))
            .on_file_drop_exit(cx.listener(|this, _, _, cx| {
                this.folder_drag = None;
                cx.notify();
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.folder_drag = None;
                cx.notify();
                // Folders dropped on the dock (not on an icon) stay in it.
                this.pointer_left(cx);
                pin_folders(&this.state, paths.paths(), cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    menu::close_all(cx);
                    let (x, y) = (f32::from(event.position.x), f32::from(event.position.y));
                    let pill = this.pill;
                    if x >= pill.x && x <= pill.x + pill.w && y >= pill.y {
                        let origin = this.screen_origin();
                        let anchor =
                            point(origin.x + event.position.x, origin.y + px(pill.y) - px(6.));
                        this.show_dock_menu(anchor, cx);
                    }
                }),
            )
    }
}

/// Where a widget's picture is in its tile, and how much it is scaled.
type WidgetPicture = ((f32, f32), f32);

/// An entry of the dock's own (`[[dock.pinned]]`): a kept app or a widget.
fn is_pinned(kind: &Kind) -> bool {
    match kind {
        Kind::App(item) => item.pin.is_some(),
        Kind::Widget(..) => true,
        _ => false,
    }
}

fn widget_key(id: &str) -> SharedString {
    format!("\u{0}widget:{id}").into()
}

thread_local! {
    /// Where the Trash is on the screen, for drops from other windows of
    /// ours (a tray icon dragged from the menu bar).
    static DOCK_HANDLE: std::cell::Cell<platform::NativeHandle> = const {std::cell::Cell::new(platform::NativeHandle::Unknown)};
    static TRASH_ON_SCREEN: std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>> =
        const { std::cell::Cell::new(None) };
}

/// Whether a point on the screen is over the dock's Trash.
pub(crate) fn over_trash(at: gpui::Point<gpui::Pixels>) -> bool {
    TRASH_ON_SCREEN.get().is_some_and(|b| b.contains(&at))
}

pub(crate) fn handle() -> platform::NativeHandle {
    DOCK_HANDLE.get()
}

struct DockReference(gpui::WeakEntity<DockView>);
impl gpui::Global for DockReference {}

type ScreenPoint = gpui::Point<gpui::Pixels>;

// The desktop owns mouse capture. Hit-test the dock's actual animated
// rectangles, using the same actions as an ExternalPaths drop.
impl DockView {
    fn file_target(&self, point: ScreenPoint) -> Option<(SharedString, FileDrop, ScreenPoint)> {
        let at = point - self.screen_origin();
        let x = f32::from(at.x);
        let y = f32::from(at.y) - self.slide_offset() * (self.pill.h + 2. * SHADOW_PAD);
        let (key, action, rect) = hit_file_target(self.pill, &self.placed, &self.slots, x, y)?;
        let center = self.to_screen(rect.x + rect.w / 2., rect.y + rect.h / 2.);
        Some((key, action, center))
    }
}

fn hit_file_target(
    pill: Rect,
    placed: &[(SharedString, Rect)],
    slots: &[Slot],
    x: f32,
    y: f32,
) -> Option<(SharedString, FileDrop, Rect)> {
    for (key, r) in placed {
        if r.contains(x, y)
            && let Some(drop) = slots
                .iter()
                .find(|s| &s.key == key)
                .and_then(|s| s.kind.file_drop())
        {
            return Some((key.clone(), drop, *r));
        }
    }
    pill.contains(x, y)
        .then(|| ("desktop-pin".into(), FileDrop::Pin, pill))
}

pub(crate) fn file_target(at: ScreenPoint, cx: &gpui::App) -> Option<(FileDrop, ScreenPoint)> {
    let dock = cx.try_global::<DockReference>()?.0.upgrade()?;
    dock.read(cx)
        .file_target(at)
        .map(|(_, action, center)| (action, center))
}

pub(crate) fn drag_previews(previews: Vec<crate::desktop_files::DragPreview>, cx: &mut gpui::App) {
    let Some(dock) = cx.try_global::<DockReference>().and_then(|v| v.0.upgrade()) else {
        return;
    };
    if previews.is_empty() && dock.read(cx).previews.is_empty() {
        return;
    }
    dock.update(cx, |v, cx| {
        v.previews = previews;
        cx.notify();
    });
}

pub(crate) fn file_hover(at: Option<ScreenPoint>, folder: bool, cx: &mut gpui::App) {
    let Some(dock) = cx.try_global::<DockReference>().and_then(|v| v.0.upgrade()) else {
        return;
    };
    let hovered = at
        .and_then(|p| dock.read(cx).file_target(p))
        .filter(|(_, action, _)| folder || !matches!(action, FileDrop::Pin))
        .map(|(key, _, _)| key);
    let folder = at.map(|_| folder);
    if dock.read(cx).file_hover != hovered || dock.read(cx).folder_drag != folder {
        dock.update(cx, |v, cx| {
            v.folder_drag = folder;
            v.file_hover = hovered;
            cx.notify();
        });
    }
}

fn pin_folders(state: &Entity<ShellState>, paths: &[std::path::PathBuf], cx: &mut gpui::App) {
    for path in paths.iter().filter(|p| p.is_dir()) {
        state.update(cx, |s, cx| s.add_folder(path.clone(), cx));
    }
}

#[cfg(test)]
mod file_tests {
    use super::{FileDrop, Kind, Rect, Slot, hit_file_target};
    #[test]
    fn desktop_drop_distinguishes_empty_space_folder_and_trash() {
        let pill = Rect {
            x: 0.,
            y: 10.,
            w: 240.,
            h: 70.,
        };
        let slots = [
            Slot {
                key: "desktop-pin".into(),
                kind: Kind::PinFolder,
            },
            Slot {
                key: "folder".into(),
                kind: Kind::Folder("docs".into(), "Docs".into()),
            },
            Slot {
                key: "trash".into(),
                kind: Kind::Trash,
            },
        ];
        let placed = [
            (
                "desktop-pin".into(),
                Rect {
                    x: 115.,
                    y: 4.,
                    w: 42.,
                    h: 76.,
                },
            ),
            (
                "folder".into(),
                Rect {
                    x: 60.,
                    y: 4.,
                    w: 54.,
                    h: 76.,
                },
            ),
            (
                "trash".into(),
                Rect {
                    x: 160.,
                    y: 10.,
                    w: 52.,
                    h: 70.,
                },
            ),
        ];
        let action = |x, y| hit_file_target(pill, &placed, &slots, x, y).map(|(_, a, _)| a);
        assert!(matches!(action(135., 5.), Some(FileDrop::Pin)));
        assert!(matches!(action(28., 25.), Some(FileDrop::Pin)));
        assert!(
            matches!(action(80.,5.),Some(FileDrop::Into(path)) if path==std::path::Path::new("docs"))
        );
        assert!(matches!(action(174., 35.), Some(FileDrop::Trash)));
        assert!(action(174., 8.).is_none());
    }
}
