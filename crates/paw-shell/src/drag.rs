//! Dragging things between the shell's own windows: an app from the Apps
//! window to the dock, an icon within the dock or out of it.
//!
//! GPUI's drag and drop stays inside one window, so this one is the
//! shell's: the window a drag starts in holds the pointer (it keeps getting
//! moves and the release, also outside its bounds) and reports them here;
//! the dragged picture follows the pointer in a small window of its own
//! (the ghost); windows that take drops (the dock) observe [`Drags`], show
//! where it would land, and take it when it is let go.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, FontWeight, IntoElement,
    ParentElement, Pixels, Point, Render, RenderImage, SharedString, Styled, Window,
    WindowBackgroundAppearance, WindowBounds, WindowOptions, div, hsla, img, point,
    prelude::FluentBuilder, px, size,
};

use crate::platform::{self, NativeHandle, ShellRole};
use crate::state::DockItem;
use crate::theme::ui_font;

/// What is dragged.
#[derive(Clone)]
pub enum Payload {
    /// An app from the Apps window.
    App { name: String, target: PathBuf },
    /// An item of the dock.
    Dock(DockItem),
    /// A dock shortcut, never a filesystem drag.
    DockFolder(PathBuf),
    /// A widget (its id): out of the dock, or over it from the desktop.
    Widget { id: String },
}

#[derive(Clone)]
pub struct Drag {
    pub payload: Payload,
    pub icon: Option<Arc<RenderImage>>,
    /// The pointer, in screen coordinates (logical px).
    pub at: Point<Pixels>,
    /// Said under the picture: what letting go here does ("Remove").
    pub hint: Option<SharedString>,
    /// Over a place that takes it (set by that place).
    pub over_target: bool,
}

#[derive(Default)]
pub struct Drags {
    pub current: Option<Drag>,
    /// Let go, not taken yet: the window it was let go over takes it.
    pub dropped: Option<Drag>,
    ghost: Option<AnyWindowHandle>,
    /// The ghost's native window and scale, once it exists.
    ghost_native: Option<(NativeHandle, f32)>,
    /// Counts drags: a ghost that comes up after its drag ended goes.
    generation: u64,
}

/// The ghost window: the picture centred on the pointer, a hint below.
const GHOST_W: f32 = 140.;
const GHOST_H: f32 = 140.;
const GHOST_ICON: f32 = 56.;
/// The picture's centre, from the ghost window's top-left.
const GHOST_CENTRE: (f32, f32) = (GHOST_W / 2., 40. + GHOST_ICON / 2.);

thread_local! {
    static DRAGS: RefCell<Option<Entity<Drags>>> = const { RefCell::new(None) };
}

pub fn drags(cx: &mut App) -> Entity<Drags> {
    if let Some(drags) = DRAGS.with(|d| d.borrow().clone()) {
        return drags;
    }
    let drags = cx.new(|_| Drags::default());
    DRAGS.with(|d| *d.borrow_mut() = Some(drags.clone()));
    drags
}

/// Starts a drag at `at` (screen coordinates).
pub fn start(payload: Payload, icon: Option<Arc<RenderImage>>, at: Point<Pixels>, cx: &mut App) {
    let drags = drags(cx);
    close_ghost(&drags, cx);
    let generation = drags.update(cx, |d, _| {
        d.generation += 1;
        d.generation
    });
    let Some(display) = crate::screens::at(at, cx) else {
        return;
    };
    let bounds = Bounds {
        origin: point(at.x - px(GHOST_CENTRE.0), at.y - px(GHOST_CENTRE.1)),
        size: size(px(GHOST_W), px(GHOST_H)),
    };
    let ghost = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: false,
            show: true,
            kind: display.panel(ShellRole::Dock, bounds.origin),
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            display_id: Some(display.id()),
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("pawshell".into()),
            ..Default::default()
        },
        {
            let drags = drags.clone();
            move |window, cx| {
                let native = platform::native_handle(window);
                // Topmost, never activated (like the dock).
                platform::apply_role(native, ShellRole::Dock);
                let scale = window.scale_factor();
                drags.update(cx, |d, _| {
                    if d.generation == generation {
                        d.ghost_native = Some((native, scale));
                    }
                });
                cx.new(|cx| GhostView::new(drags.clone(), cx))
            }
        },
    );
    drags.update(cx, |d, cx| {
        d.current = Some(Drag {
            payload,
            icon,
            at,
            hint: None,
            over_target: false,
        });
        d.dropped = None;
        cx.notify();
    });
    cx.spawn(async move |cx| {
        let Ok(window) = ghost.await else {
            return;
        };
        let window: AnyWindowHandle = window.into();
        let keep = drags.update(cx, |d, _| {
            let keep = d.generation == generation && d.current.is_some();
            if keep {
                d.ghost = Some(window);
            }
            keep
        });
        if keep {
            cx.update(|cx| move_ghost(&drags, cx));
        } else {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    })
    .detach();
}

/// Something dragged within a window of its own (a widget on the
/// desktop) is at `at`: other windows (the dock) hear of it as of a drag,
/// with no ghost (that window draws it).
pub fn hover(payload: Payload, at: Point<Pixels>, cx: &mut App) {
    let drags = drags(cx);
    drags.update(cx, |d, cx| {
        match d.current.as_mut() {
            Some(drag) => {
                if drag.at == at {
                    return;
                }
                drag.at = at;
            }
            None => {
                d.generation += 1;
                d.current = Some(Drag {
                    payload,
                    icon: None,
                    at,
                    hint: None,
                    over_target: false,
                });
                d.dropped = None;
            }
        }
        cx.notify();
    });
}

/// The drag ends with nothing taking it.
pub fn cancel(cx: &mut App) {
    let drags = drags(cx);
    close_ghost(&drags, cx);
    drags.update(cx, |d, cx| {
        if d.current.take().is_some() {
            cx.notify();
        }
    });
}

/// The pointer moved to `at` (screen coordinates).
pub fn move_to(at: Point<Pixels>, cx: &mut App) {
    let drags = drags(cx);
    let moved = drags.update(cx, |d, cx| {
        let Some(drag) = d.current.as_mut() else {
            return false;
        };
        drag.at = at;
        cx.notify();
        true
    });
    if moved {
        move_ghost(&drags, cx);
    }
}

/// Set by a place that takes drops: whether the pointer is over it, and
/// what letting go would do.
pub fn set_target(over: bool, hint: Option<SharedString>, cx: &mut App) {
    let drags = drags(cx);
    drags.update(cx, |d, cx| {
        if let Some(drag) = d.current.as_mut()
            && (drag.over_target != over || drag.hint != hint)
        {
            drag.over_target = over;
            drag.hint = hint;
            cx.notify();
        }
    });
}

/// Let go: the drag becomes `dropped` for its target to take; the ghost
/// goes (puffs away if letting go removes something). Returns whether it
/// was over a target.
pub fn finish(cx: &mut App) -> bool {
    let drags = drags(cx);
    let Some(drag) = drags.update(cx, |d, _| d.current.take()) else {
        return false;
    };
    let over = drag.over_target;
    let puff = drag.hint.is_some();
    if puff {
        drags.update(cx, |d, cx| {
            if let Some(ghost) = &d.ghost {
                let _ = ghost.update(cx, |view, _, cx| {
                    if let Ok(view) = view.downcast::<GhostView>() {
                        view.update(cx, |g, cx| g.puff(cx));
                    }
                });
            }
        });
        let window = drags.update(cx, |d, _| {
            d.ghost_native = None;
            d.ghost.take()
        });
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(260))
                .await;
            if let Some(window) = window {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        })
        .detach();
    } else {
        close_ghost(&drags, cx);
    }
    drags.update(cx, |d, cx| {
        d.dropped = Some(drag);
        cx.notify();
    });
    over
}

fn close_ghost(drags: &Entity<Drags>, cx: &mut App) {
    let ghost = drags.update(cx, |d, _| {
        d.ghost_native = None;
        d.ghost.take()
    });
    if let Some(ghost) = ghost {
        let _ = ghost.update(cx, |_, window, _| window.remove_window());
    }
}

/// Puts the ghost under the pointer (outside of the current event: moving
/// a window sends it messages).
fn move_ghost(drags: &Entity<Drags>, cx: &mut App) {
    let d = drags.read(cx);
    let (Some(drag), Some((native, scale))) = (&d.current, d.ghost_native) else {
        return;
    };
    let x = ((f32::from(drag.at.x) - GHOST_CENTRE.0) * scale).round() as i32;
    let y = ((f32::from(drag.at.y) - GHOST_CENTRE.1) * scale).round() as i32;
    let (w, h) = (
        (GHOST_W * scale).round() as i32,
        (GHOST_H * scale).round() as i32,
    );
    cx.spawn(async move |_| platform::set_frame(native, x, y, w, h, 0))
        .detach();
}

struct GhostView {
    drags: Entity<Drags>,
    /// A widget's live picture.
    painter: paw_xserver::ui::Painter,
    widget: Option<String>,
    /// Shown last (kept for the puff after the drag ended).
    shown: Option<(Option<Arc<RenderImage>>, Option<SharedString>)>,
    puff: Option<std::time::Instant>,
}

impl GhostView {
    fn new(drags: Entity<Drags>, cx: &mut Context<Self>) -> Self {
        cx.observe(&drags, |_, _, cx| cx.notify()).detach();
        // A widget carried keeps showing what it draws.
        if let Some(widgets) = crate::widgets::widgets(cx) {
            cx.observe(&widgets, |_, _, cx| cx.notify()).detach();
        }
        GhostView {
            drags,
            shown: None,
            painter: Default::default(),
            widget: None,
            puff: None,
        }
    }

    fn puff(&mut self, cx: &mut Context<Self>) {
        self.puff = Some(std::time::Instant::now());
        cx.notify();
    }
}

impl Render for GhostView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(drag) = &self.drags.read(cx).current {
            self.shown = Some((drag.icon.clone(), drag.hint.clone()));
            if let Payload::Widget { id } = &drag.payload {
                self.widget = Some(id.clone());
            }
        }
        // At the bottom edge there is no space below the Trash.
        let hint_above = self
            .drags
            .read(cx)
            .current
            .as_ref()
            .is_some_and(|d| matches!(d.payload, Payload::DockFolder(_)));
        // A widget: its live picture.
        let widget = self.widget.clone().and_then(|id| {
            let widgets = crate::widgets::widgets(cx)?;
            let tile = crate::widgets::small_tile(
                widgets.read(cx),
                &id,
                GHOST_ICON,
                &mut self.painter,
                window,
            )?;
            Some(tile.element)
        });
        let (icon, hint) = self.shown.clone().unwrap_or((None, None));
        // Removed: it swells a little and fades, like a puff of smoke.
        let t = self
            .puff
            .map(|start| (start.elapsed().as_secs_f32() / 0.24).min(1.));
        if t.is_some_and(|t| t < 1.) {
            window.request_animation_frame();
        }
        let (grow, fade) = t.map_or((1., 1.), |t| (1. + 0.35 * t, 1. - t));
        let side = GHOST_ICON * grow;
        let dark = matches!(
            crate::theme::appearance(window),
            gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
        );
        div()
            .size_full()
            .relative()
            .font_family(ui_font())
            .opacity(fade)
            .child(
                div()
                    .absolute()
                    .left(px(GHOST_CENTRE.0 - side / 2.))
                    .top(px(GHOST_CENTRE.1 - side / 2.))
                    .size(px(side))
                    .when_some(icon, |d, icon| d.child(img(icon).size_full()))
                    .when_some(widget, |d, w| d.child(w))
                    .opacity(if hint.is_some() { 0.55 } else { 0.92 }),
            )
            .when_some(hint.filter(|_| t.is_none()), |d, hint| {
                d.child(
                    div()
                        .absolute()
                        .top(px(if hint_above {
                            4.
                        } else {
                            GHOST_CENTRE.1 + GHOST_ICON / 2. + 6.
                        }))
                        .left_0()
                        .w_full()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .px(px(9.))
                                .py(px(3.))
                                .rounded(px(7.))
                                .bg(if dark {
                                    hsla(240. / 360., 0.05, 0.17, 0.94)
                                } else {
                                    hsla(0., 0., 0.99, 0.95)
                                })
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if dark {
                                    hsla(0., 0., 1., 0.95)
                                } else {
                                    hsla(0., 0., 0.1, 0.95)
                                })
                                .child(hint),
                        ),
                )
            })
    }
}
