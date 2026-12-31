//! Notification Center: the notifications since PawShell started, newest
//! first, in a panel under the clock (a click on the clock opens it, as on
//! the Mac). A click on one opens what it is about; × or "Clear All" put
//! them away. Kept in memory only.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant, SystemTime};

use gpui::{
    App, AppContext as _, Bounds, Context, Entity, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, Pixels, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, WindowBackgroundAppearance, WindowBounds,
    WindowHandle, WindowOptions, div, img, point, prelude::FluentBuilder, px, size,
};

use crate::notify::{BUTTONS, Entry, History, button_row};
use crate::platform::{self, ShellRole};
use crate::theme::ui_font;

const WIDTH: f32 = 360.;
const PAD: f32 = 10.;
const HEADER: f32 = 40.;
const CARD: f32 = 74.;
/// More room for the text above a row of buttons.
const ABOVE_BUTTONS: f32 = 8.;
const CARD_GAP: f32 = 8.;
const EMPTY: f32 = 90.;

thread_local! {
    static OPEN: RefCell<Option<WindowHandle<NotificationCenter>>> = const { RefCell::new(None) };
    /// When the panel last closed by losing focus: a click on the clock
    /// that took the focus away should not open it again at once.
    static CLOSED_AT: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// The height of a card's text, and of all of it.
fn card_heights(entry: &Entry) -> (f32, f32) {
    match entry.buttons.is_empty() {
        true => (CARD, CARD),
        false => (CARD + ABOVE_BUTTONS, CARD + ABOVE_BUTTONS + BUTTONS),
    }
}

/// The panel's height for these notifications, at most `max`.
fn height_for(entries: &[Entry], max: f32) -> f32 {
    let body = if entries.is_empty() {
        EMPTY
    } else {
        entries
            .iter()
            .map(|e| card_heights(e).1 + CARD_GAP)
            .sum::<f32>()
            - CARD_GAP
    };
    (HEADER + body + PAD).min(max)
}

/// Closes it; false when it is not open.
pub fn close(cx: &mut App) -> bool {
    OPEN.with(|o| o.borrow_mut().take()).is_some_and(|handle| {
        handle
            .update(cx, |_, window, _| window.remove_window())
            .is_ok()
    })
}

/// Opens Notification Center under `anchor` (the clock, screen
/// coordinates), or closes it.
pub fn toggle(anchor: Bounds<Pixels>, cx: &mut App) {
    if let Some(handle) = OPEN.with(|o| o.borrow_mut().take())
        && handle
            .update(cx, |_, window, _| window.remove_window())
            .is_ok()
    {
        return;
    }
    if CLOSED_AT
        .with(|c| c.get())
        .is_some_and(|t| t.elapsed() < Duration::from_millis(300))
    {
        return;
    }
    let Some(display) = crate::screens::at(anchor.center(), cx) else {
        return;
    };
    let history = crate::notify::history(cx);
    history.update(cx, |h, cx| h.seen(cx));
    let screen = display.bounds();
    let top = anchor.origin.y + anchor.size.height + px(3.);
    let max = f32::from(screen.origin.y + screen.size.height - top) - 90.;
    let height = height_for(&history.read(cx).entries, max);
    let right = screen.origin.x + screen.size.width - px(8.);
    let x = (anchor.origin.x + anchor.size.width - px(WIDTH)).min(right - px(WIDTH));
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(x, top),
                size: size(px(WIDTH), px(height)),
            })),
            titlebar: None,
            focus: true,
            show: true,
            kind: display.panel(ShellRole::Menu, point(x, top)),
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
            cx.new(|cx| NotificationCenter::new(history, max, window, cx))
        },
    );
    cx.spawn(async move |_| match handle.await {
        Ok(handle) => OPEN.with(|o| *o.borrow_mut() = Some(handle)),
        Err(err) => log::error!("Notification Center: {err:#}"),
    })
    .detach();
}

pub struct NotificationCenter {
    history: Entity<History>,
    max_height: f32,
    focus: FocusHandle,
    hovered: Option<u64>,
}

impl NotificationCenter {
    fn new(
        history: Entity<History>,
        max_height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_window_activation(window, |_, window, _| {
            if !window.is_window_active() {
                CLOSED_AT.with(|c| c.set(Some(Instant::now())));
                window.remove_window();
            }
        })
        .detach();
        // New ones arrive while open: they show, and count as seen.
        cx.observe_in(&history, window, |this, history, window, cx| {
            let height = height_for(&history.read(cx).entries, this.max_height);
            window.resize(size(px(WIDTH), px(height)));
            history.update(cx, |h, cx| h.seen(cx));
            cx.notify();
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        NotificationCenter {
            history,
            max_height,
            focus,
            hovered: None,
        }
    }

    fn open(&mut self, entry: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        platform::open_notification(&entry.target);
        let id = entry.id;
        self.history.update(cx, |h, cx| h.remove(id, cx));
        window.remove_window();
    }
}

/// When a notification came, briefly: "now", minutes, the time today,
/// else the day.
pub fn when_text(when: SystemTime) -> String {
    let age = SystemTime::now()
        .duration_since(when)
        .unwrap_or_default()
        .as_secs();
    if age < 60 {
        return "now".into();
    }
    if age < 3600 {
        return format!("{}m ago", age / 60);
    }
    let Ok(stamp) = jiff::Timestamp::try_from(when) else {
        return String::new();
    };
    let zone = jiff::tz::TimeZone::system();
    let then = stamp.to_zoned(zone.clone());
    let now = jiff::Timestamp::now().to_zoned(zone);
    if then.date() == now.date() {
        format!("{:02}:{:02}", then.hour(), then.minute())
    } else if now.date().yesterday().ok() == Some(then.date()) {
        "Yesterday".into()
    } else {
        format!("{:02}.{:02}", then.day(), then.month())
    }
}

impl Render for NotificationCenter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = crate::menu::colors(crate::theme::appearance(window));
        let entries = self.history.read(cx).entries.clone();
        let card_bg = c.separator.opacity(0.45);

        let header = div()
            .h(px(HEADER))
            .flex_none()
            .px(px(PAD + 4.))
            .flex()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Notifications"),
            )
            .when(!entries.is_empty(), |d| {
                d.child(
                    div()
                        .id("clear-all")
                        .px(px(9.))
                        .py(px(3.))
                        .rounded_full()
                        .text_size(px(12.))
                        .text_color(c.dim)
                        .bg(card_bg)
                        .hover(|s| s.text_color(c.text))
                        .child("Clear All")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.history.update(cx, |h, cx| h.clear(cx));
                            window.remove_window();
                        })),
                )
            });

        let mut list = div()
            .id("notifications")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(PAD))
            .pb(px(PAD))
            .flex()
            .flex_col()
            .gap(px(CARD_GAP));
        if entries.is_empty() {
            list = list.child(
                div()
                    .h(px(EMPTY))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.))
                    .text_color(c.dim)
                    .child("No Notifications"),
            );
        }
        for entry in entries {
            let id = entry.id;
            let hovered = self.hovered == Some(id);
            let title: SharedString = if entry.title.is_empty() {
                entry.app.clone()
            } else {
                entry.title.clone()
            };
            let app = (!entry.title.is_empty()).then(|| entry.app.clone());
            let open_entry = entry.clone();
            let (text_height, height) = card_heights(&entry);
            list = list.child(
                div()
                    .id(("note", id as usize))
                    .relative()
                    .h(px(height))
                    .flex_none()
                    .rounded(px(12.))
                    .bg(card_bg)
                    .hover(|s| s.bg(c.separator.opacity(0.7)))
                    .child(
                        div()
                            .h(px(text_height))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .gap(px(11.))
                            .child(match &entry.icon {
                                Some(icon) => img(icon.clone())
                                    .size(px(32.))
                                    .flex_none()
                                    .into_any_element(),
                                None => img(paw_ui::paw(0, 32., window))
                                    .size(px(32.))
                                    .flex_none()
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
                                            .items_baseline()
                                            .gap(px(6.))
                                            .text_size(px(13.))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(title),
                                            )
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .text_size(px(11.))
                                                    .text_color(c.dim)
                                                    // Room for the × while hovered.
                                                    .mr(px(if hovered { 18. } else { 0. }))
                                                    .child(when_text(entry.when)),
                                            ),
                                    )
                                    .when_some(app, |d, app| {
                                        d.child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(c.dim)
                                                .truncate()
                                                .child(app),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .line_height(px(16.))
                                            .max_h(px(32.))
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .line_clamp(2)
                                            .child(entry.body.clone()),
                                    ),
                            ),
                    )
                    .when(!entry.buttons.is_empty(), |d| {
                        let center = cx.entity();
                        d.child(button_row(
                            &entry,
                            c.separator,
                            px(12.),
                            move |link, window, cx| {
                                platform::open_link(link);
                                center.update(cx, |this, cx| {
                                    this.history.update(cx, |h, cx| h.remove(id, cx));
                                });
                                window.remove_window();
                            },
                        ))
                    })
                    .when(hovered, |d| {
                        d.child(
                            div()
                                .id(("dismiss", id as usize))
                                .absolute()
                                .top(px(6.))
                                .right(px(7.))
                                .size(px(18.))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(11.))
                                .text_color(c.dim)
                                .hover(|s| s.bg(c.separator))
                                .child("✕")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.history.update(cx, |h, cx| h.remove(id, cx));
                                    }),
                                ),
                        )
                    })
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.hovered = Some(id);
                        } else if this.hovered == Some(id) {
                            this.hovered = None;
                        }
                        cx.notify();
                    }))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open(&open_entry, window, cx)),
                    ),
            );
        }

        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, window, _| {
                if event.keystroke.key == "escape" {
                    window.remove_window();
                }
            }))
            .size_full()
            .relative()
            .overflow_hidden()
            .rounded(px(12.))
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
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(list),
            )
    }
}
