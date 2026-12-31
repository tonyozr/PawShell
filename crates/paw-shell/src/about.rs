//! "About PawShell": a small centred panel with the paw, name and version.
//! Closes on Escape, Enter or a click elsewhere.

use std::cell::RefCell;
use std::time::Duration;

use gpui::{
    App, AppContext as _, Bounds, Context, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, Styled, Task, Window, WindowAppearance,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowOptions, div, hsla, img, point,
    px, size,
};
use paw_ui::{PAW_FRAME_MS, PAW_FRAMES};

use crate::platform::{self, ShellRole};
use crate::theme::ui_font;

const WIDTH: f32 = 320.;
const HEIGHT: f32 = 300.;

thread_local! {
    static OPEN: RefCell<Option<WindowHandle<AboutView>>> = const { RefCell::new(None) };
}

/// Shows the About panel, or closes it if it is open.
pub fn toggle(cx: &mut App) {
    if let Some(handle) = OPEN.with(|o| o.borrow_mut().take())
        && handle
            .update(cx, |_, window, _| window.remove_window())
            .is_ok()
    {
        return;
    }
    let Some(display) = crate::screens::here(cx) else {
        return;
    };
    let screen = display.bounds();
    let panel = size(px(WIDTH), px(HEIGHT));
    let origin = point(
        screen.origin.x + (screen.size.width - panel.width) / 2.,
        screen.origin.y + (screen.size.height - panel.height) * 0.4,
    );
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin,
                size: panel,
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
        |window, cx| {
            platform::apply_role(platform::native_handle(window), ShellRole::Menu);
            window.activate_window();
            cx.new(|cx| AboutView::new(window, cx))
        },
    );
    cx.spawn(async move |_| match handle.await {
        Ok(handle) => OPEN.with(|o| *o.borrow_mut() = Some(handle)),
        Err(err) => log::error!("About window: {err:#}"),
    })
    .detach();
}

pub struct AboutView {
    focus: FocusHandle,
    paw_frame: usize,
    _wave: Task<()>,
}

impl AboutView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_window_activation(window, |_, window, _| {
            if !window.is_window_active() {
                window.remove_window();
            }
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // The paw says hello once.
        let wave = cx.spawn(async move |this, cx| {
            for frame in 1..=PAW_FRAMES {
                cx.background_executor()
                    .timer(Duration::from_millis(PAW_FRAME_MS))
                    .await;
                let shown = frame % PAW_FRAMES;
                if this
                    .update(cx, |view, cx| {
                        view.paw_frame = shown;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        AboutView {
            focus,
            paw_frame: 0,
            _wave: wave,
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, _: &mut Context<Self>) {
        if matches!(event.keystroke.key.as_str(), "escape" | "enter" | "space") {
            window.remove_window();
        }
    }
}

impl Render for AboutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = matches!(
            crate::theme::appearance(window),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let (tint, text, dim) = if dark {
            (
                hsla(0., 0., 0.10, 0.55),
                hsla(0., 0., 1., 0.95),
                hsla(0., 0., 1., 0.55),
            )
        } else {
            (
                hsla(0., 0., 0.98, 0.55),
                hsla(0., 0., 0.08, 0.92),
                hsla(0., 0., 0.08, 0.5),
            )
        };
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .font_family(ui_font())
            .text_color(text)
            .relative()
            .overflow_hidden()
            .child(crate::frost::see_through_layer(
                window,
                cx,
                crate::frost::PANEL_GLASS,
            ))
            .child(div().absolute().size_full().bg(tint))
            .child(img(paw_ui::paw(self.paw_frame, 96., window)).size(px(96.)))
            .child(
                div()
                    .mt(px(10.))
                    .text_size(px(22.))
                    .font_weight(FontWeight::BOLD)
                    .child("PawShell"),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(dim)
                    .child(format!("Version {}", env!("CARGO_PKG_VERSION"))),
            )
            .child(
                div()
                    .mt(px(14.))
                    .text_size(px(12.))
                    .text_color(dim)
                    .child("A small desktop shell, written in Rust with GPUI"),
            )
    }
}
