//! Notification banners: the same on every platform. They stack in the top
//! right corner under the menu bar, newest on top, and go away by
//! themselves (not while the pointer is over them). A click opens what the
//! notification is about; the × dismisses it. Buttons, if it has any, open
//! links.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Pixels, Render, RenderImage, SharedString,
    StatefulInteractiveElement, Styled, Task, Window, WindowBackgroundAppearance, WindowBounds,
    WindowOptions, div, img, point, prelude::FluentBuilder, px, size,
};
use paw_core::{Notification, NotificationButton, NotificationTarget};

use crate::platform::{self, ShellRole};
use crate::theme::ui_font;

const WIDTH: f32 = 360.;
const HEIGHT: f32 = 76.;
/// What a row of buttons adds to it.
pub const BUTTONS: f32 = 32.;
/// Gap between banners, and from the screen edge / menu bar.
const GAP: f32 = 10.;
const MARGIN: f32 = 12.;
/// How long a banner stays.
const SHOWN_FOR: Duration = Duration::from_secs(6);
/// Older banners beyond this many are dropped.
const MAX_SHOWN: usize = 4;

thread_local! {
    /// Banners on screen and their heights, newest first.
    static SHOWN: RefCell<Vec<(AnyWindowHandle, f32)>> = const { RefCell::new(Vec::new()) };
}

thread_local! {
    static DO_NOT_DISTURB: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// "Do Not Disturb" (Control Center): no banners while on. Kept in step
/// with the platform's own switch (Focus Assist, GNOME, Plasma, …).
pub fn do_not_disturb() -> bool {
    if DO_NOT_DISTURB.with(|d| d.get()) {
        return true;
    }
    // Apps can Inhibit our notification service without flipping the tile.
    #[cfg(not(windows))]
    {
        return paw_freedesktop::dnd::app_inhibited();
    }
    #[cfg(windows)]
    {
        false
    }
}

/// Applies a change that came from the system (or from our first read).
pub fn apply_system(on: bool) {
    DO_NOT_DISTURB.with(|d| d.set(on));
}

/// Control Center toggle: our banners and the system switch together.
pub fn set_do_not_disturb(on: bool) {
    DO_NOT_DISTURB.with(|d| d.set(on));
    platform::set_do_not_disturb(on);
}

/// Reads the platform once at start, before any banners arrive.
pub fn sync_from_system() {
    if let Some(on) = platform::do_not_disturb() {
        apply_system(on);
    }
}

/// Most notifications kept for Notification Center.
const HISTORY_LIMIT: usize = 100;

/// A notification as kept for Notification Center (in memory only: what
/// apps say is not written to disk).
#[derive(Clone)]
pub struct Entry {
    pub id: u64,
    pub app: SharedString,
    pub title: SharedString,
    pub body: SharedString,
    pub icon: Option<Arc<RenderImage>>,
    pub target: NotificationTarget,
    pub buttons: Vec<NotificationButton>,
    pub when: std::time::SystemTime,
}

/// The buttons of a notification: compartments along its bottom edge, set
/// apart by hairlines. `corner` is how round the notification's corners are;
/// `press` is told the link.
pub fn button_row(
    entry: &Entry,
    line: Hsla,
    corner: Pixels,
    press: impl Fn(&str, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let press = Rc::new(press);
    let last = entry.buttons.len().saturating_sub(1);
    div()
        .h(px(BUTTONS))
        .flex_none()
        .w_full()
        .flex()
        .border_t_1()
        .border_color(line)
        .children(entry.buttons.iter().enumerate().map(|(i, button)| {
            let (press, link) = (press.clone(), button.link.clone());
            div()
                .id(("button", i))
                .h_full()
                .flex_1()
                .min_w_0()
                .px(px(8.))
                .when(i > 0, |d| d.border_l_1().border_color(line))
                .when(i == 0, |d| d.rounded_bl(corner))
                .when(i == last, |d| d.rounded_br(corner))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .hover(|s| s.bg(line))
                .child(div().truncate().child(SharedString::from(&button.label)))
                // Not a click on the notification itself.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    press(&link, window, cx);
                })
        }))
}

/// Notifications since PawShell started, newest first.
#[derive(Default)]
pub struct History {
    pub entries: Vec<Entry>,
    next_id: u64,
    /// Arrived since Notification Center was last looked at.
    pub unseen: usize,
}

impl History {
    pub fn remove(&mut self, id: u64, cx: &mut Context<Self>) {
        self.entries.retain(|e| e.id != id);
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.entries.clear();
        self.unseen = 0;
        cx.notify();
        cx.defer(dismiss_all);
    }

    pub fn seen(&mut self, cx: &mut Context<Self>) {
        if self.unseen != 0 {
            self.unseen = 0;
            cx.notify();
        }
    }
}

struct HistoryGlobal(gpui::Entity<History>);
impl gpui::Global for HistoryGlobal {}

/// The notification history (one per shell).
pub fn history(cx: &mut App) -> gpui::Entity<History> {
    if let Some(h) = cx.try_global::<HistoryGlobal>() {
        return h.0.clone();
    }
    let h = cx.new(|_| History::default());
    cx.set_global(HistoryGlobal(h.clone()));
    h
}

/// Shows a banner for `notification`, and keeps it in the history.
pub fn show(notification: Notification, cx: &mut App) {
    present(notification, do_not_disturb(), cx);
}

/// The same, Do Not Disturb or not.
pub fn show_anyway(notification: Notification, cx: &mut App) {
    present(notification, false, cx);
}

fn present(notification: Notification, held_back: bool, cx: &mut App) {
    let entry = history(cx).update(cx, |h, cx| {
        let entry = Entry {
            id: h.next_id,
            app: notification.app.into(),
            title: notification.title.into(),
            body: notification.body.into(),
            icon: notification.icon.and_then(paw_ui::render_image),
            target: notification.target,
            buttons: notification.buttons,
            when: std::time::SystemTime::now(),
        };
        h.next_id += 1;
        h.entries.insert(0, entry.clone());
        h.entries.truncate(HISTORY_LIMIT);
        h.unseen += 1;
        cx.notify();
        entry
    });
    if held_back {
        log::info!("notification from {} held back (Do Not Disturb)", entry.app);
        return;
    }
    let Some(display) = crate::screens::primary(cx) else {
        return;
    };
    let height = match entry.buttons.is_empty() {
        true => HEIGHT,
        false => HEIGHT + BUTTONS,
    };
    let menubar = px(cx.try_global::<MenuBarHeight>().map_or(28., |h| h.0));
    let screen = display.bounds();
    let origin = point(
        screen.origin.x + screen.size.width - px(WIDTH + MARGIN),
        screen.origin.y + menubar + px(GAP),
    );
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin,
                size: size(px(WIDTH), px(height)),
            })),
            titlebar: None,
            focus: false,
            // Shown without activation once it has its role.
            show: false,
            kind: display.panel(ShellRole::Banner, origin),
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            display_id: Some(display.id()),
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("pawshell".into()),
            ..Default::default()
        },
        |window, cx| {
            // The role (which also shows it) is applied once GPUI is done
            // creating it: showing sends the window messages GPUI must not
            // receive in the middle of an update.
            let handle = window.window_handle();
            cx.new(|cx| Banner::new(entry, handle, cx))
        },
    );
    cx.spawn(async move |cx| match handle.await {
        Ok(handle) => {
            // Its place at the top of the stack, in physical pixels: set
            // before it is shown, or it flashes up at the size Windows
            // gave it (nearly the whole screen).
            let placed = handle.update(cx, |_, window, _| {
                let scale = window.scale_factor();
                let physical = |p: Pixels| (f32::from(p) * scale).round() as i32;
                (
                    platform::native_handle(window),
                    physical(origin.x),
                    physical(origin.y),
                    physical(px(WIDTH)),
                    physical(px(height)),
                )
            });
            if let Ok((native, x, y, w, h)) = placed {
                cx.background_executor().timer(Duration::ZERO).await;
                platform::set_frame(native, x, y, w, h, 0);
                platform::apply_role(native, ShellRole::Banner);
            }
            let dropped = SHOWN.with(|shown| {
                let mut shown = shown.borrow_mut();
                shown.insert(0, (handle.into(), height));
                let keep = MAX_SHOWN.min(shown.len());
                shown.split_off(keep)
            });
            cx.update(|cx| {
                for (old, _) in dropped {
                    let _ = old.update(cx, |_, window, _| window.remove_window());
                }
                restack(cx);
            });
        }
        Err(err) => log::error!("notification banner: {err:#}"),
    })
    .detach();
}

/// The menu bar's height, so banners start under it.
pub struct MenuBarHeight(pub f32);
impl gpui::Global for MenuBarHeight {}

fn dismiss(handle: AnyWindowHandle, cx: &mut App) {
    SHOWN.with(|shown| shown.borrow_mut().retain(|(h, _)| *h != handle));
    let _ = handle.update(cx, |_, window, _| window.remove_window());
    restack(cx);
}

/// Closes every banner still on screen.
fn dismiss_all(cx: &mut App) {
    let shown = SHOWN.with(|shown| std::mem::take(&mut *shown.borrow_mut()));
    for (handle, _) in shown {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}

/// Puts the banners one under the other, newest on top. Moving windows
/// sends them messages synchronously, so it happens in a task of its own,
/// outside the current update.
fn restack(cx: &mut App) {
    let Some(display) = crate::screens::primary(cx) else {
        return;
    };
    let menubar = cx.try_global::<MenuBarHeight>().map_or(28., |h| h.0);
    let screen = display.bounds();
    let shown = SHOWN.with(|shown| shown.borrow().clone());
    let mut frames = Vec::new();
    let mut y = screen.origin.y + px(menubar + GAP);
    for (handle, height) in shown {
        let x = screen.origin.x + screen.size.width - px(WIDTH + MARGIN);
        let _ = handle.update(cx, |_, window, _| {
            let scale = window.scale_factor();
            let physical = |p: Pixels| (f32::from(p) * scale).round() as i32;
            frames.push((
                platform::native_handle(window),
                physical(x),
                physical(y),
                physical(px(WIDTH)),
                physical(px(height)),
            ));
        });
        y += px(height + GAP);
    }
    cx.spawn(async move |_| {
        for (native, x, y, w, h) in frames {
            platform::set_frame(native, x, y, w, h, 0);
        }
    })
    .detach();
}

pub struct Banner {
    handle: AnyWindowHandle,
    entry: Entry,
    hovered: bool,
    _expire: Option<Task<()>>,
}

impl Banner {
    fn new(entry: Entry, handle: AnyWindowHandle, cx: &mut Context<Self>) -> Self {
        let mut banner = Banner {
            handle,
            entry,
            hovered: false,
            _expire: None,
        };
        banner.schedule_expiry(cx);
        banner
    }

    fn schedule_expiry(&mut self, cx: &mut Context<Self>) {
        self._expire = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SHOWN_FOR).await;
            let _ = this.update(cx, |banner, cx| {
                if !banner.hovered {
                    close(banner, cx);
                }
            });
        }));
    }
}

/// Seen to: no longer waiting in Notification Center.
fn done(banner: &Banner, cx: &mut Context<Banner>) {
    let id = banner.entry.id;
    history(cx).update(cx, |h, cx| {
        h.remove(id, cx);
        h.unseen = h.unseen.saturating_sub(1);
    });
    close(banner, cx);
}

/// Closes the banner (deferred: not inside its own update).
fn close(banner: &Banner, cx: &mut Context<Banner>) {
    let handle = banner.handle;
    cx.defer(move |cx| dismiss(handle, cx));
}

impl Render for Banner {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = crate::menu::colors(crate::theme::appearance(window));
        let hovered = self.hovered;
        div()
            .id("banner")
            .size_full()
            .relative()
            .overflow_hidden()
            .font_family(ui_font())
            .text_color(c.text)
            .child(crate::frost::see_through_layer(
                window,
                cx,
                crate::frost::MENU_GLASS,
            ))
            .child(div().absolute().size_full().bg(c.background))
            .child(
                div()
                    .absolute()
                    .w_full()
                    .h(px(HEIGHT))
                    .px(px(14.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(match &self.entry.icon {
                        Some(icon) => img(icon.clone())
                            .size(px(36.))
                            .flex_none()
                            .into_any_element(),
                        None => div()
                            .size(px(36.))
                            .flex_none()
                            .child(img(paw_ui::paw(0, 36., window)).size_full())
                            .into_any_element(),
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.))
                                    .text_size(px(13.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(if self.entry.title.is_empty() {
                                                self.entry.app.clone()
                                            } else {
                                                self.entry.title.clone()
                                            }),
                                    )
                                    .when(
                                        !self.entry.app.is_empty() && !self.entry.title.is_empty(),
                                        |d| {
                                            d.child(
                                                div()
                                                    .flex_none()
                                                    .max_w(px(120.))
                                                    .truncate()
                                                    .text_size(px(11.))
                                                    .text_color(c.dim)
                                                    .child(self.entry.app.clone()),
                                            )
                                        },
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .max_h(px(32.))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .line_clamp(2)
                                    .child(self.entry.body.clone()),
                            ),
                    ),
            )
            .when(!self.entry.buttons.is_empty(), |d| {
                let banner = cx.entity();
                d.child(div().absolute().top(px(HEIGHT)).w_full().child(button_row(
                    &self.entry,
                    c.separator,
                    px(0.),
                    move |link, _, cx| {
                        platform::open_link(link);
                        banner.update(cx, |banner, cx| done(banner, cx));
                    },
                )))
            })
            // Dismiss, top right, while the pointer is over the banner.
            .when(hovered, |d| {
                d.child(
                    div()
                        .id("dismiss")
                        .absolute()
                        .top(px(5.))
                        .right(px(6.))
                        .size(px(18.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.))
                        .text_color(c.dim)
                        .hover(|s| s.bg(c.separator))
                        .child("✕")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|banner, _, _, cx| {
                                cx.stop_propagation();
                                close(banner, cx);
                            }),
                        ),
                )
            })
            .on_hover(cx.listener(|banner, hovered: &bool, _, cx| {
                banner.hovered = *hovered;
                if !*hovered {
                    // Leaving: the full time again.
                    banner.schedule_expiry(cx);
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|banner, _, _, cx| {
                    platform::open_notification(&banner.entry.target);
                    done(banner, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|banner, _, _, cx| close(banner, cx)),
            )
    }
}
