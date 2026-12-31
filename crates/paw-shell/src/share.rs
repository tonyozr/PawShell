//! `pawshell --share-screen`: asks the user what an app may see of the
//! screen. The desktop portal's service for our compositor
//! (`xdg-desktop-portal-wlr`) runs it as its chooser: the displays and
//! windows there are come on the standard input, a line each ("Monitor:
//! DP-1", "Window: …"); the line chosen goes to the standard output, or
//! nothing, and then nothing is shared.

use std::io::BufRead as _;

use gpui::{
    App, AppContext as _, Bounds, Context, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, TitlebarOptions, Window, WindowBounds, WindowOptions, div, prelude::FluentBuilder, px,
    size, svg,
};

use crate::theme::ui_font;

const WIDTH: f32 = 440.;
const ROW: f32 = 40.;
const GAP: f32 = 4.;
/// The text above the list and the buttons below it.
const AROUND: f32 = 152.;

struct Choice {
    line: String,
    name: SharedString,
    window: bool,
}

fn choice(line: String) -> Option<Choice> {
    let (kind, name) = line.split_once(": ")?;
    let window = match kind {
        "Monitor" => false,
        "Window" => true,
        _ => return None,
    };
    // A window's number for the portal is after its title, in brackets.
    let name = match name.trim().rsplit_once(" (") {
        Some((title, _)) if window && !title.is_empty() => title,
        _ => name.trim(),
    };
    let name = name.to_string().into();
    Some(Choice { line, name, window })
}

pub fn run() {
    let lines = std::io::stdin().lock().lines().map_while(Result::ok);
    let choices: Vec<Choice> = lines.filter_map(choice).collect();
    if choices.is_empty() {
        return;
    }
    gpui_platform::application()
        .with_assets(paw_ui::Assets)
        .run(move |cx: &mut App| {
            let rows = choices.len() as f32;
            let height = (AROUND + rows * (ROW + GAP)).min(560.);
            let bounds = Bounds::centered(None, size(px(WIDTH), px(height)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Share Screen".into()),
                    ..Default::default()
                }),
                is_resizable: false,
                is_minimizable: false,
                app_id: Some("pawshell".into()),
                ..Default::default()
            };
            let opened = cx.open_window(options, |window, cx| {
                cx.new(|cx| {
                    let focus = cx.focus_handle();
                    window.focus(&focus, cx);
                    Share {
                        choices,
                        chosen: 0,
                        focus,
                    }
                })
            });
            cx.spawn(async move |cx| {
                if let Err(err) = opened.await {
                    log::error!("cannot ask what to share: {err:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
            cx.on_window_closed(|cx, _| cx.quit()).detach();
        });
}

struct Share {
    choices: Vec<Choice>,
    chosen: usize,
    focus: FocusHandle,
}

impl Share {
    fn share(&self, cx: &mut Context<Self>) {
        println!("{}", self.choices[self.chosen].line);
        cx.quit();
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => cx.quit(),
            "enter" => self.share(cx),
            "up" => self.chosen = self.chosen.saturating_sub(1),
            "down" => self.chosen = (self.chosen + 1).min(self.choices.len() - 1),
            _ => {}
        }
        cx.notify();
    }
}

impl Render for Share {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = crate::menu::colors(crate::theme::appearance(window));
        let mut list = div()
            .id("choices")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(GAP));
        for (i, choice) in self.choices.iter().enumerate() {
            let chosen = i == self.chosen;
            let ink = if chosen { gpui::white() } else { c.text };
            let icon = if choice.window { "windows" } else { "menubar" };
            list = list.child(
                div()
                    .id(("choice", i))
                    .h(px(ROW))
                    .flex_none()
                    .px(px(12.))
                    .rounded(px(9.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .text_color(ink)
                    .map(|d| match chosen {
                        true => d.bg(c.accent),
                        false => d.bg(c.separator.opacity(0.5)).hover(|s| s.bg(c.separator)),
                    })
                    .child(
                        svg()
                            .path(paw_ui::status_icon(icon))
                            .size(px(17.))
                            .flex_none()
                            .text_color(ink),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(choice.name.clone()),
                    )
                    .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                        this.chosen = i;
                        if event.click_count() >= 2 {
                            this.share(cx);
                        }
                        cx.notify();
                    })),
            );
        }
        let button = |id: &'static str, text: &'static str, main: bool| {
            div()
                .id(id)
                .px(px(16.))
                .py(px(5.))
                .rounded(px(7.))
                .map(|d| match main {
                    true => d.bg(c.accent).text_color(gpui::white()),
                    false => d.bg(c.separator),
                })
                .hover(|s| s.opacity(0.85))
                .child(text)
        };
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .p(px(18.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .bg(gpui::Hsla {
                a: 1.,
                ..c.background
            })
            .font_family(ui_font())
            .text_size(px(13.))
            .text_color(c.text)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("An app wants to see your screen"),
                    )
                    .child("Choose what to share with it. It sees it until it stops."),
            )
            .child(list)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button("cancel", "Don’t Share", false)
                            .on_click(cx.listener(|_, _, _, cx| cx.quit())),
                    )
                    .child(
                        button("share", "Share", true)
                            .on_click(cx.listener(|this, _, _, cx| this.share(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_portals_lines() {
        let named = |line: &str| choice(line.into()).map(|c| (c.name.to_string(), c.window));
        let window = "Window: notes (old) (Q2e2W2ljyY)";
        assert_eq!(named(window), Some(("notes (old)".into(), true)));
        assert_eq!(named("Monitor: DP-1"), Some(("DP-1".into(), false)));
        assert_eq!(named("nothing"), None);
    }
}
