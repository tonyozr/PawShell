//! The sound panel under the volume item of the menu bar: a volume slider
//! with mute, the output devices to choose from, and the sound settings.

use std::cell::RefCell;

use gpui::{
    App, AppContext as _, Bounds, Context, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, Pixels,
    Render, StatefulInteractiveElement, Styled, Window, WindowBackgroundAppearance, WindowBounds,
    WindowHandle, WindowOptions, div, point, prelude::FluentBuilder, px, size, svg,
};
use paw_core::AudioState;

use crate::platform::{self, AudioChange, ShellRole};
use crate::theme::ui_font;

const WIDTH: f32 = 300.;
const PAD: f32 = 14.;
/// Slider geometry, in window coordinates: after the mute button.
const ICON: f32 = 20.;
const TRACK_X: f32 = PAD + ICON + 10.;
const TRACK_W: f32 = WIDTH - TRACK_X - PAD;
const ROW: f32 = 26.;

thread_local! {
    static OPEN: RefCell<Option<WindowHandle<SoundPanel>>> = const { RefCell::new(None) };
}

/// Opens the panel under `anchor` (the menu bar item, screen coordinates),
/// or closes it if it is open.
pub fn toggle(anchor: Bounds<Pixels>, audio: AudioState, cx: &mut App) {
    if let Some(handle) = OPEN.with(|o| o.borrow_mut().take())
        && handle
            .update(cx, |_, window, _| window.remove_window())
            .is_ok()
    {
        return;
    }
    let Some(display) = crate::screens::at(anchor.center(), cx) else {
        return;
    };
    let screen = display.bounds();
    let height = px(height_for(&audio));
    let right = screen.origin.x + screen.size.width - px(8.);
    let x = (anchor.origin.x + anchor.size.width / 2. - px(WIDTH / 2.)).min(right - px(WIDTH));
    let origin = point(x, anchor.origin.y + anchor.size.height + px(3.));
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin,
                size: size(px(WIDTH), height),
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
            cx.new(|cx| SoundPanel::new(audio, window, cx))
        },
    );
    cx.spawn(async move |_| match handle.await {
        Ok(handle) => OPEN.with(|o| *o.borrow_mut() = Some(handle)),
        Err(err) => log::error!("sound panel: {err:#}"),
    })
    .detach();
}

fn height_for(audio: &AudioState) -> f32 {
    // Title, slider, "Output" label, devices, separator, settings.
    PAD + 20. + 8. + ROW + 10. + 20. + audio.outputs.len() as f32 * ROW + 9. + ROW + PAD - 4.
}

pub struct SoundPanel {
    focus: FocusHandle,
    audio: AudioState,
    dragging: bool,
}

impl SoundPanel {
    fn new(audio: AudioState, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_window_activation(window, |_, window, _| {
            if !window.is_window_active() {
                window.remove_window();
            }
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        SoundPanel {
            focus,
            audio,
            dragging: false,
        }
    }

    fn set_volume_at(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let volume = ((f32::from(x) - TRACK_X) / TRACK_W).clamp(0., 1.);
        self.audio.volume = volume;
        self.audio.muted = false;
        platform::change_audio(AudioChange::Volume(volume));
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let step = match event.keystroke.key.as_str() {
            "escape" | "enter" => {
                window.remove_window();
                return;
            }
            "right" | "up" => 0.05,
            "left" | "down" => -0.05,
            _ => return,
        };
        let volume = (self.audio.volume + step).clamp(0., 1.);
        self.audio.volume = volume;
        self.audio.muted = false;
        platform::change_audio(AudioChange::Volume(volume));
        cx.notify();
    }
}

impl Render for SoundPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = crate::menu::colors(crate::theme::appearance(window));
        let volume = if self.audio.muted {
            0.
        } else {
            self.audio.volume
        };
        let fill = px(TRACK_W * volume);

        let slider = div()
            .h(px(ROW))
            .flex()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .id("mute")
                    .size(px(ICON))
                    .flex_none()
                    .rounded(px(4.))
                    .hover(|s| s.bg(c.separator))
                    .child(
                        svg()
                            .path(paw_ui::volume_icon(self.audio.volume, self.audio.muted))
                            .size_full()
                            .text_color(c.text),
                    )
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.audio.muted = !panel.audio.muted;
                        platform::change_audio(AudioChange::Muted(panel.audio.muted));
                        cx.notify();
                    })),
            )
            .child(
                // The track: a rounded bar, filled up to the volume, with a
                // round knob. Drag or click anywhere on it.
                div()
                    .id("track")
                    .w(px(TRACK_W))
                    .h(px(ROW))
                    .flex()
                    .items_center()
                    .relative()
                    .child(
                        div()
                            .w_full()
                            .h(px(4.))
                            .rounded_full()
                            .bg(c.separator)
                            .child(div().h_full().w(fill).rounded_full().bg(c.accent)),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(fill - px(8.))
                            .size(px(16.))
                            .rounded_full()
                            .bg(gpui::white())
                            .border_1()
                            .border_color(c.border)
                            .shadow_sm(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|panel, event: &MouseDownEvent, _, cx| {
                            panel.dragging = true;
                            panel.set_volume_at(event.position.x, cx);
                        }),
                    ),
            );

        let mut outputs = div().flex().flex_col();
        for (i, output) in self.audio.outputs.iter().enumerate() {
            let id = output.id.clone();
            outputs = outputs.child(
                div()
                    .id(("output", i))
                    .h(px(ROW))
                    .px(px(6.))
                    .mx(px(-6.))
                    .rounded(px(5.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .hover(|s| s.bg(c.accent).text_color(gpui::white()))
                    .child(
                        div()
                            .w(px(12.))
                            .flex_none()
                            .text_size(px(12.))
                            .when(output.default, |d| d.child("✓")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(output.name.clone()),
                    )
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        for o in &mut panel.audio.outputs {
                            o.default = o.id == id;
                        }
                        platform::change_audio(AudioChange::Output(id.clone()));
                        cx.notify();
                    })),
            );
        }

        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_move(cx.listener(|panel, event: &MouseMoveEvent, _, cx| {
                if panel.dragging {
                    if event.pressed_button == Some(MouseButton::Left) {
                        panel.set_volume_at(event.position.x, cx);
                    } else {
                        panel.dragging = false;
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|panel, _, _, _| panel.dragging = false),
            )
            .size_full()
            .relative()
            .overflow_hidden()
            .font_family(ui_font())
            .text_size(px(13.))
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
                    .p(px(PAD))
                    .pt(px(PAD - 2.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Sound"),
                    )
                    .child(div().h(px(8.)))
                    .child(slider)
                    .child(div().h(px(10.)))
                    .child(
                        div()
                            .h(px(20.))
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.dim)
                            .child("Output"),
                    )
                    .child(outputs)
                    .child(div().my(px(4.)).h(px(1.)).bg(c.separator))
                    .child(
                        div()
                            .id("settings")
                            .h(px(ROW))
                            .px(px(6.))
                            .mx(px(-6.))
                            .rounded(px(5.))
                            .flex()
                            .items_center()
                            .pl(px(26.))
                            .hover(|s| s.bg(c.accent).text_color(gpui::white()))
                            .child("Sound Settings…")
                            .on_click(cx.listener(|_, _, window, _| {
                                platform::open_sound_settings();
                                window.remove_window();
                            })),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .size_full()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(c.border),
            )
    }
}
