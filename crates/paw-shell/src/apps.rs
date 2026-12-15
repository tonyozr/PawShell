//! The Apps window: every installed app in one searchable grid.
//!
//! Opened from the paw menu, or by tapping the Windows key in shell mode.
//! Typing filters at once (also when typed in the wrong keyboard layout:
//! "ntrcn" finds "текст", "сркщьу" finds "chrome"); arrows move, Enter
//! starts, Escape clears, then closes. The list and its icons are cached
//! and refreshed in the background, so the window opens instantly.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Bounds, Context, Entity, FocusHandle, FontWeight, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, RenderImage,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Window, WindowAppearance,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, hsla,
    img, point, prelude::FluentBuilder, px, size,
};
use paw_core::AppEntry;

use crate::platform::{self, ShellRole};
use crate::theme::ui_font;

const COLUMNS: usize = 7;
const CELL_W: f32 = 116.;
const CELL_H: f32 = 108.;
const ICON: f32 = 56.;
const PAD: f32 = 22.;
const HEADER: f32 = 58.;
const WIDTH: f32 = CELL_W * COLUMNS as f32 + PAD * 2.;
const HEIGHT: f32 = 640.;
/// The scrollbar thumb: a thin pill in the list's right padding.
const THUMB_MIN: f32 = 28.;
const THUMB_W: f32 = 4.;
const THUMB_INSET: f32 = 4.;
/// Space the thumb keeps clear of the top and bottom of the list.
const THUMB_EDGE: f32 = 6.;
/// Pixels fetched per icon; drawn at `ICON`, sharp up to 200% scaling.
const ICON_FETCH: u32 = 128;

/// Installed apps and their icons, kept between openings.
pub struct Catalog {
    apps: Vec<AppEntry>,
    icons: HashMap<PathBuf, Option<Arc<RenderImage>>>,
    refreshing: bool,
}

thread_local! {
    static CATALOG: RefCell<Option<Entity<Catalog>>> = const { RefCell::new(None) };
    static OPEN: RefCell<Option<WindowHandle<AppsView>>> = const { RefCell::new(None) };
}

fn catalog(cx: &mut App) -> Entity<Catalog> {
    if let Some(catalog) = CATALOG.with(|c| c.borrow().clone()) {
        return catalog;
    }
    let catalog = cx.new(|_| Catalog {
        apps: Vec::new(),
        icons: HashMap::new(),
        refreshing: false,
    });
    CATALOG.with(|c| *c.borrow_mut() = Some(catalog.clone()));
    catalog
}

/// Re-reads the app list, then loads the icons still missing.
pub fn refresh(cx: &mut App) {
    let catalog = catalog(cx);
    if catalog.read(cx).refreshing {
        return;
    }
    catalog.update(cx, |c, _| c.refreshing = true);
    cx.spawn(async move |cx| {
        let apps = cx
            .background_spawn(async { platform::launchable_apps() })
            .await;
        let missing: Vec<PathBuf> = catalog.update(cx, |c, cx| {
            c.apps = apps;
            cx.notify();
            c.apps
                .iter()
                .filter(|a| !c.icons.contains_key(&a.target))
                .map(|a| a.target.clone())
                .collect()
        });
        // A few loaders side by side: shell icon extraction is mostly
        // waiting on disk and COM.
        const LOADERS: usize = 4;
        let loaders = (0..LOADERS).map(|n| {
            let mine: Vec<PathBuf> = missing.iter().skip(n).step_by(LOADERS).cloned().collect();
            let catalog = catalog.clone();
            let cx = cx.clone();
            async move {
                for chunk in mine.chunks(12) {
                    let chunk = chunk.to_vec();
                    let loaded = cx
                        .background_spawn(async move {
                            chunk
                                .into_iter()
                                .map(|target| {
                                    let icon = platform::file_icon(&target, ICON_FETCH)
                                        .and_then(paw_ui::render_image);
                                    (target, icon)
                                })
                                .collect::<Vec<_>>()
                        })
                        .await;
                    catalog.update(&mut cx.clone(), |c, cx| {
                        c.icons.extend(loaded);
                        cx.notify();
                    });
                }
            }
        });
        futures::future::join_all(loaders).await;
        catalog.update(cx, |c, _| c.refreshing = false);
    })
    .detach();
}

/// Opens the Apps window, or closes it if it is open.
pub fn toggle(cx: &mut App) {
    if let Some(handle) = OPEN.with(|o| o.borrow_mut().take())
        && handle
            .update(cx, |_, window, _| window.remove_window())
            .is_ok()
    {
        return;
    }
    open(cx);
}

fn open(cx: &mut App) {
    open_with_query(String::new(), cx);
}

pub fn open_with_query(query: String, cx: &mut App) {
    let catalog = catalog(cx);
    refresh(cx);
    let Some(display) = cx.primary_display() else {
        return;
    };
    let screen = display.bounds();
    let window_size = size(px(WIDTH), px(HEIGHT).min(screen.size.height - px(80.)));
    let origin = point(
        screen.origin.x + (screen.size.width - window_size.width) / 2.,
        screen.origin.y + (screen.size.height - window_size.height) * 0.42,
    );
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin,
                size: window_size,
            })),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            display_id: Some(display.id()),
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("pawshell".into()),
            ..Default::default()
        },
        move |window, cx| {
            // Same window behaviour as a menu: on top, takes the keyboard.
            platform::apply_role(platform::native_handle(window), ShellRole::Menu);
            window.activate_window();
            cx.new(|cx| {
                let mut view = AppsView::new(catalog, window, cx);
                view.query = query;
                view
            })
        },
    );
    cx.spawn(async move |_| match handle.await {
        Ok(handle) => OPEN.with(|o| *o.borrow_mut() = Some(handle)),
        Err(err) => log::error!("Apps window: {err:#}"),
    })
    .detach();
}

pub struct AppsView {
    catalog: Entity<Catalog>,
    query: String,
    selected: usize,
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// A press on an app (where, window coordinates): moved far enough,
    /// the app is picked up and can be dropped on the dock.
    press: Option<(AppEntry, f32, f32)>,
    dragging: bool,
    /// While the scrollbar is dragged: where in the thumb the pointer
    /// grabbed (px below its top), so the thumb stays under the cursor.
    scroll_grab: Option<f32>,
    /// Whether the last layout overflowed. The thumb is drawn from the
    /// previous frame's scroll bounds, so a change asks for another draw.
    scroll_overflow: bool,
}

impl AppsView {
    fn new(catalog: Entity<Catalog>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&catalog, |_, _, cx| cx.notify()).detach();
        // Clicking elsewhere closes it, like a menu.
        cx.observe_window_activation(window, |_, window, _| {
            if !window.is_window_active() {
                window.remove_window();
            }
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        AppsView {
            catalog,
            query: String::new(),
            selected: 0,
            focus,
            scroll: ScrollHandle::new(),
            press: None,
            dragging: false,
            scroll_grab: None,
            scroll_overflow: false,
        }
    }

    /// Apps matching the query, best matches first.
    fn matches(&self, cx: &App) -> Vec<AppEntry> {
        let apps = &self.catalog.read(cx).apps;
        let query = self.query.trim().to_lowercase();
        if query.is_empty() {
            return apps.clone();
        }
        let alternate = switch_layout(&query);
        let mut ranked: Vec<(u8, &AppEntry)> = apps
            .iter()
            .filter_map(|app| {
                let name = app.name.to_lowercase();
                let rank = rank(&name, &query)
                    .into_iter()
                    .chain(alternate.as_deref().and_then(|alt| rank(&name, alt)))
                    .min()?;
                Some((rank, app))
            })
            .collect();
        ranked.sort_by_key(|(rank, app)| (*rank, app.name.to_lowercase()));
        ranked.into_iter().map(|(_, app)| app.clone()).collect()
    }

    /// The pointer moved with the button down (anywhere: the window holds
    /// the pointer). `at`: window coordinates.
    fn drag_move(
        &mut self,
        at: gpui::Point<gpui::Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let screen = window.bounds().origin + at;
        if self.dragging {
            crate::drag::move_to(screen, cx);
            return;
        }
        let Some((app, x0, y0)) = self.press.clone() else {
            return;
        };
        if (f32::from(at.x) - x0).hypot(f32::from(at.y) - y0) < 6. {
            return;
        }
        self.dragging = true;
        self.press = None;
        let icon = self
            .catalog
            .read(cx)
            .icons
            .get(&app.target)
            .cloned()
            .flatten();
        crate::drag::start(
            crate::drag::Payload::App {
                name: app.name.clone(),
                target: app.target.clone(),
            },
            icon,
            screen,
            cx,
        );
        cx.notify();
    }

    /// A press on the scrollbar. On the thumb, drag from that spot; on the
    /// track, jump so the thumb's middle meets the pointer.
    fn scroll_press(&mut self, at: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let bounds = self.scroll.bounds();
        let viewport = f32::from(bounds.size.height);
        let max = f32::from(self.scroll.max_offset().y);
        let Some(thumb) = thumb(viewport, max, f32::from(self.scroll.offset().y)) else {
            return;
        };
        let local = f32::from(at.y) - f32::from(bounds.origin.y);
        let grab = if local >= thumb.top && local <= thumb.top + thumb.height {
            local - thumb.top
        } else {
            thumb.height * 0.5
        };
        self.scroll_grab = Some(grab);
        self.place_thumb(local - grab, cx);
    }

    fn scroll_move(&mut self, at: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let Some(grab) = self.scroll_grab else {
            return;
        };
        let top = f32::from(self.scroll.bounds().origin.y);
        self.place_thumb(f32::from(at.y) - top - grab, cx);
    }

    fn place_thumb(&mut self, top: f32, cx: &mut Context<Self>) {
        let bounds = self.scroll.bounds();
        let Some(y) = offset_from_thumb(
            f32::from(bounds.size.height),
            f32::from(self.scroll.max_offset().y),
            top,
        ) else {
            return;
        };
        self.scroll.set_offset(point(px(0.), px(y)));
        cx.notify();
    }

    /// Let go: dropped on the dock, the app is pinned there (and this
    /// window, its job done, goes).
    fn drag_release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.press = None;
        if !self.dragging {
            return;
        }
        self.dragging = false;
        if crate::drag::finish(cx) {
            window.remove_window();
        }
    }

    fn launch(&mut self, app: &AppEntry, window: &mut Window) {
        platform::open_path(&app.target);
        window.remove_window();
    }

    fn select(&mut self, index: usize, count: usize, cx: &mut Context<Self>) {
        if count == 0 {
            return;
        }
        self.selected = index.min(count - 1);
        self.scroll.scroll_to_item(self.selected / COLUMNS);
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        let count = self.matches(cx).len();
        match keystroke.key.as_str() {
            "escape" => {
                if self.query.is_empty() {
                    window.remove_window();
                } else {
                    self.query.clear();
                    self.selected = 0;
                    self.scroll.scroll_to_item(0);
                }
            }
            "enter" => {
                if let Some(app) = self.matches(cx).get(self.selected).cloned() {
                    self.launch(&app, window);
                }
                return;
            }
            "backspace" => {
                if modifiers.control {
                    self.query.clear();
                } else {
                    self.query.pop();
                }
                self.selected = 0;
            }
            "left" => self.select(self.selected.saturating_sub(1), count, cx),
            "right" => self.select(self.selected + 1, count, cx),
            "up" => self.select(self.selected.saturating_sub(COLUMNS), count, cx),
            "down" => self.select(self.selected + COLUMNS, count, cx),
            "home" => self.select(0, count, cx),
            "end" => self.select(count.saturating_sub(1), count, cx),
            _ => {
                let typed = keystroke
                    .key_char
                    .as_ref()
                    .filter(|_| !modifiers.control && !modifiers.alt && !modifiers.platform);
                match typed {
                    Some(text) if !text.chars().any(char::is_control) => {
                        self.query.push_str(text);
                        self.selected = 0;
                        self.scroll.scroll_to_item(0);
                    }
                    _ => return,
                }
            }
        }
        cx.notify();
    }
}

/// 0: name starts with the query; 1: a word does; 2: contains it;
/// 3: its letters appear in order ("vsc" → "Visual Studio Code").
fn rank(name: &str, query: &str) -> Option<u8> {
    if name.starts_with(query) {
        Some(0)
    } else if name
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| word.starts_with(query))
    {
        Some(1)
    } else if name.contains(query) {
        Some(2)
    } else {
        // Letters in order, starting at a word start: "vsc" finds "Visual
        // Studio Code", but random letters scattered in long names do not.
        let query: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).collect();
        let first = *query.first()?;
        let starts = name.char_indices().filter(|&(i, c)| {
            c == first && (i == 0 || !name[..i].ends_with(char::is_alphanumeric))
        });
        starts
            .into_iter()
            .any(|(i, _)| {
                let mut letters = name[i..].chars();
                query.iter().all(|q| letters.any(|c| c == *q))
            })
            .then_some(3)
    }
}

/// The query as if typed with the other layout (ЙЦУКЕН ↔ QWERTY).
pub(crate) fn switch_layout(query: &str) -> Option<String> {
    const EN: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.`";
    const RU: &str = "йцукенгшщзхъфывапролджэячсмитьбюё";
    let en: Vec<char> = EN.chars().collect();
    let ru: Vec<char> = RU.chars().collect();
    let switched: String = query
        .chars()
        .map(|c| {
            if let Some(i) = en.iter().position(|&e| e == c) {
                ru[i]
            } else if let Some(i) = ru.iter().position(|&r| r == c) {
                en[i]
            } else {
                c
            }
        })
        .collect();
    (switched != query).then_some(switched)
}

struct Colors {
    tint: Hsla,
    text: Hsla,
    dim: Hsla,
    line: Hsla,
    selected: Hsla,
    hover: Hsla,
    /// The scrollbar thumb, and the same thumb under the pointer.
    thumb: Hsla,
    thumb_hot: Hsla,
}

fn colors(appearance: WindowAppearance) -> Colors {
    if matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    ) {
        Colors {
            tint: hsla(0., 0., 0.10, 0.55),
            text: hsla(0., 0., 1., 0.95),
            dim: hsla(0., 0., 1., 0.5),
            line: hsla(0., 0., 1., 0.12),
            selected: hsla(0., 0., 1., 0.20),
            hover: hsla(0., 0., 1., 0.10),
            thumb: hsla(0., 0., 1., 0.38),
            thumb_hot: hsla(0., 0., 1., 0.62),
        }
    } else {
        Colors {
            tint: hsla(0., 0., 0.98, 0.55),
            text: hsla(0., 0., 0.08, 0.92),
            dim: hsla(0., 0., 0.08, 0.45),
            line: hsla(0., 0., 0., 0.10),
            selected: hsla(0., 0., 0., 0.10),
            hover: hsla(0., 0., 0., 0.05),
            thumb: hsla(0., 0., 0., 0.32),
            thumb_hot: hsla(0., 0., 0., 0.52),
        }
    }
}

/// Where the thin scrollbar's thumb sits in the list. `None` when the list
/// fits, so no bar is drawn.
struct Thumb {
    top: f32,
    height: f32,
}

fn thumb_metrics(viewport: f32, max_offset: f32) -> Option<(f32, f32)> {
    let lane = viewport - THUMB_EDGE * 2.;
    if lane < 8. || max_offset < 1. {
        return None;
    }
    let content = viewport + max_offset;
    let height = (viewport * viewport / content).clamp(THUMB_MIN.min(lane), lane);
    Some((height, lane - height))
}

fn thumb(viewport: f32, max_offset: f32, offset: f32) -> Option<Thumb> {
    let (height, travel) = thumb_metrics(viewport, max_offset)?;
    let shown = (-offset).clamp(0., max_offset);
    let top = THUMB_EDGE
        + if travel <= 0. {
            0.
        } else {
            shown / max_offset * travel
        };
    Some(Thumb { top, height })
}

/// Scroll offset (negative, as GPUI keeps it) that puts the thumb at `top`.
fn offset_from_thumb(viewport: f32, max_offset: f32, top: f32) -> Option<f32> {
    let (_, travel) = thumb_metrics(viewport, max_offset)?;
    if travel <= 0. {
        return Some(0.);
    }
    let fraction = ((top - THUMB_EDGE) / travel).clamp(0., 1.);
    Some(-fraction * max_offset)
}

impl Render for AppsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(crate::theme::appearance(window));
        let apps = self.matches(cx);
        let total = self.catalog.read(cx).apps.len();
        let selected = self.selected.min(apps.len().saturating_sub(1));

        let search: SharedString = if self.query.is_empty() {
            "Search apps".into()
        } else {
            self.query.clone().into()
        };
        let header =
            div()
                .h(px(HEADER))
                .flex_none()
                .px(px(PAD))
                .flex()
                .items_center()
                .gap(px(12.))
                .child(img(paw_ui::paw(0, 22., window)).size(px(22.)))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .text_size(px(22.))
                        .when(self.query.is_empty(), |d| {
                            d.child(div().w(px(2.)).h(px(24.)).mr(px(4.)).bg(c.text))
                                .child(div().text_color(c.dim).child(search.clone()))
                        })
                        .when(!self.query.is_empty(), |d| {
                            d.child(search.clone())
                                .child(div().w(px(2.)).h(px(24.)).ml(px(1.)).bg(c.text))
                        }),
                )
                .child(div().text_size(px(12.)).text_color(c.dim).child(
                    if self.query.is_empty() {
                        format!("{total} apps")
                    } else {
                        format!("{} of {total}", apps.len())
                    },
                ));

        let catalog = self.catalog.read(cx);
        let mut grid = div()
            .id("apps-grid")
            .track_scroll(&self.scroll)
            .flex_1()
            .overflow_y_scroll()
            .px(px(PAD))
            .py(px(10.))
            .flex()
            .flex_col();
        for (row, chunk) in apps.chunks(COLUMNS).enumerate() {
            let mut line = div().flex().flex_none().h(px(CELL_H));
            for (col, app) in chunk.iter().enumerate() {
                let index = row * COLUMNS + col;
                let icon = catalog.icons.get(&app.target).cloned().flatten();
                let name: SharedString = app.name.clone().into();
                let app = app.clone();
                line = line.child(
                    div()
                        .id(("app", index))
                        .w(px(CELL_W))
                        .h(px(CELL_H))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(7.))
                        .px(px(4.))
                        .rounded(px(14.))
                        .when(index == selected && !apps.is_empty(), |d| d.bg(c.selected))
                        .hover(|s| s.bg(c.hover))
                        .child(match icon {
                            // A program with only a small icon: kept small,
                            // on a plate, rather than blown up.
                            Some(icon)
                                if (icon.size(0).width.0 as f32) < ICON_FETCH as f32 * 0.6 =>
                            {
                                let side = (icon.size(0).width.0 as f32 / window.scale_factor())
                                    .min(ICON * 0.6);
                                div()
                                    .size(px(ICON))
                                    .rounded(px(ICON * 0.225))
                                    .bg(c.line)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(img(icon).size(px(side)))
                                    .into_any_element()
                            }
                            Some(icon) => img(icon).size(px(ICON)).into_any_element(),
                            None => div()
                                .size(px(ICON))
                                .rounded(px(ICON * 0.22))
                                .bg(c.line)
                                .into_any_element(),
                        })
                        .child(
                            div()
                                .w_full()
                                .text_size(px(12.))
                                .text_center()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(name),
                        )
                        .on_mouse_down(gpui::MouseButton::Left, {
                            let app = app.clone();
                            cx.listener(move |view, event: &gpui::MouseDownEvent, _, cx| {
                                let p = event.position;
                                view.press = Some((app.clone(), f32::from(p.x), f32::from(p.y)));
                                // Drawn again: with the window-wide move listener.
                                cx.notify();
                            })
                        })
                        .on_click(cx.listener(move |view, _, window, _| {
                            // Picked up and moved: not a click.
                            if !view.dragging {
                                view.launch(&app, window)
                            }
                        })),
                );
            }
            grid = grid.child(line);
        }
        if apps.is_empty() {
            grid = grid.child(
                div()
                    .pt(px(60.))
                    .flex()
                    .justify_center()
                    .text_color(c.dim)
                    .child(if total == 0 {
                        "Loading…".to_string()
                    } else {
                        format!("No apps match “{}”", self.query)
                    }),
            );
        }

        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .flex()
            .flex_col()
            .font_family(ui_font())
            .text_color(c.text)
            .relative()
            .overflow_hidden()
            .child(crate::frost::see_through_layer(
                window,
                cx,
                crate::frost::PANEL_GLASS,
            ))
            .child(div().absolute().size_full().bg(c.tint))
            .child(header.font_weight(FontWeight::NORMAL))
            .child(div().h(px(1.)).mx(px(PAD)).bg(c.line))
            .child(grid)
            .child(self.scroll_watch(cx))
            // GPUI scrolls without painting a bar. A thin one sits in the
            // list's right padding, and only while the list overflows.
            .when_some(self.scrollbar(&c, cx), |d, bar| d.child(bar))
            // Pressed or dragging, the window holds the pointer: moves
            // outside it come too, but only to a window-wide listener.
            .when(
                self.press.is_some() || self.dragging || self.scroll_grab.is_some(),
                |d| {
                    let view = cx.entity();
                    d.child(
                        gpui::canvas(
                            |_, _, _| {},
                            move |_, _, window, _| {
                                let view = view.clone();
                                window.on_mouse_event(
                                    move |event: &gpui::MouseMoveEvent, phase, window, cx| {
                                        if phase != gpui::DispatchPhase::Bubble
                                            || event.pressed_button != Some(gpui::MouseButton::Left)
                                        {
                                            return;
                                        }
                                        view.update(cx, |this, cx| {
                                            this.drag_move(event.position, window, cx);
                                            this.scroll_move(event.position, cx);
                                        });
                                    },
                                );
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                },
            )
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|view, _, window, cx| view.pointer_up(window, cx)),
            )
            .on_mouse_up_out(
                gpui::MouseButton::Left,
                cx.listener(|view, _, window, cx| view.pointer_up(window, cx)),
            )
    }
}

impl AppsView {
    /// The thin scrollbar, in the list's right padding. `None` when every
    /// app fits, so nothing is drawn.
    fn scrollbar(&self, c: &Colors, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let bounds = self.scroll.bounds();
        let thumb = thumb(
            f32::from(bounds.size.height),
            f32::from(self.scroll.max_offset().y),
            f32::from(self.scroll.offset().y),
        )?;
        let hot = c.thumb_hot;
        Some(
            div()
                .id("apps-scroll")
                .group("apps-scroll")
                // Clicks land here; the wheel still scrolls the list beneath.
                .block_mouse_except_scroll()
                .absolute()
                .top(bounds.origin.y)
                .left(bounds.right() - px(PAD))
                .w(px(PAD))
                .h(bounds.size.height)
                .child(
                    div()
                        .absolute()
                        .top(px(thumb.top))
                        .right(px(THUMB_INSET))
                        .w(px(THUMB_W))
                        .h(px(thumb.height))
                        .rounded_full()
                        .bg(c.thumb)
                        .group_hover("apps-scroll", move |s| s.bg(hot)),
                )
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|view, event: &gpui::MouseDownEvent, _, cx| {
                        view.scroll_press(event.position, cx);
                    }),
                )
                .into_any_element(),
        )
    }

    fn pointer_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scrolling = self.scroll_grab.take().is_some();
        self.drag_release(window, cx);
        if scrolling {
            cx.notify();
        }
    }

    /// After the list is laid out, draw again if overflow appeared or went
    /// away: the thumb is positioned from the previous frame's bounds.
    fn scroll_watch(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        gpui::canvas(
            move |_, _, cx| {
                view.update(cx, |this, cx| {
                    let overflows = f32::from(this.scroll.max_offset().y) >= 1.;
                    if overflows != this.scroll_overflow {
                        this.scroll_overflow = overflows;
                        cx.notify();
                    }
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size(px(0.))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranking() {
        assert_eq!(rank("chrome", "chr"), Some(0));
        assert_eq!(rank("google chrome", "chr"), Some(1));
        assert_eq!(rank("notepad++", "pad"), Some(2));
        assert_eq!(rank("visual studio code", "vsc"), Some(3));
        assert_eq!(rank("calculator", "xyz"), None);
        assert_eq!(rank("диагностика соединения", "chrome"), None);
        assert_eq!(rank("some app", "omp"), None);
    }

    #[test]
    fn wrong_layout() {
        assert_eq!(switch_layout("сркщьу").as_deref(), Some("chrome"));
        assert_eq!(switch_layout("ntrcn").as_deref(), Some("текст"));
        assert_eq!(switch_layout("123"), None);
    }

    #[test]
    fn scrollbar_hidden_when_the_list_fits() {
        assert!(thumb(500., 0., 0.).is_none());
        assert!(thumb(500., 0.4, 0.).is_none());
    }

    #[test]
    fn scrollbar_tracks_the_list() {
        let viewport = 500.;
        let max = 1000.;
        let top = thumb(viewport, max, 0.).unwrap();
        assert_eq!(top.top, THUMB_EDGE);
        let bottom = thumb(viewport, max, -max).unwrap();
        let (_, travel) = thumb_metrics(viewport, max).unwrap();
        assert!((bottom.top - (THUMB_EDGE + travel)).abs() < 0.01);
        // Dragging the thumb back to where it was restores the offset.
        let at = thumb(viewport, max, -400.).unwrap();
        let back = offset_from_thumb(viewport, max, at.top).unwrap();
        assert!((back + 400.).abs() < 0.01);
    }

    #[test]
    fn scrollbar_thumb_stays_short_of_the_lane() {
        let viewport = 400.;
        let huge = thumb(viewport, 20_000., 0.).unwrap();
        assert!((huge.height - THUMB_MIN).abs() < 0.01);
        let lane = viewport - THUMB_EDGE * 2.;
        assert!(huge.height <= lane);
    }
}
