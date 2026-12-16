//! Control Center: the panel behind the toggles icon of the menu bar, after
//! macOS. Fixed modules: radios and network, sound, now playing. Small
//! tiles: Do Not Disturb, keyboard layout, and one per app icon moved in
//! from the menu bar (drag it onto the toggles icon). Tiles are arranged by
//! dragging them onto one another; dragged out of the panel and let go, an
//! item goes back to the menu bar.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, Context, DragMoveEvent, Entity,
    FocusHandle, FontWeight, Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement, Pixels, Render, SharedString,
    StatefulInteractiveElement, Styled, Task, Window, WindowAppearance, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, div, hsla, img, point,
    prelude::FluentBuilder, px, rgb, size, svg,
};
use paw_core::{AudioState, ControlsState, MediaCommand, RadioKind, TrayClick};

use crate::desktop::{DragPreview, DraggedStatus, KEYBOARD_KEY, VOLUME_KEY};
use crate::platform::{self, AudioChange, ShellRole};
use crate::state::ShellState;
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
const NOW_PLAYING_HEIGHT: f32 = 64.;
/// Small tiles: two side by side, two beside the network module.
const TILE_W: f32 = (WIDTH - 2. * PAD - GAP) / 2.;
const TILE_H: f32 = (NETWORK_HEIGHT - GAP) / 2.;
const DND_KEY: &str = "pawshell:dnd";
/// The hint shown at the bottom while dragging.
const DROP_HINT: f32 = 30.;
/// The volume slider's track, in window coordinates.
const TRACK_X: f32 = PAD + INNER + 20. + 8.;
const TRACK_W: f32 = WIDTH - PAD - INNER - TRACK_X;

thread_local! {
    static OPEN: RefCell<Option<WindowHandle<ControlCenter>>> = const { RefCell::new(None) };
}

/// Opens Control Center under `anchor` (the toggles icon, screen
/// coordinates), or closes it.
pub fn toggle(
    anchor: Bounds<Pixels>,
    state: Entity<ShellState>,
    audio: Option<AudioState>,
    keyboard: Option<SharedString>,
    cx: &mut App,
) {
    if let Some(handle) = OPEN.with(|o| o.borrow_mut().take())
        && handle
            .update(cx, |_, window, _| window.remove_window())
            .is_ok()
    {
        return;
    }
    let Some(display) = cx.primary_display() else {
        return;
    };
    let tiles = tiles(&state, cx).len();
    let height = height_for(audio.as_ref(), tiles, false);
    let screen = display.bounds();
    let right = screen.origin.x + screen.size.width - px(8.);
    let x = (anchor.origin.x + anchor.size.width - px(WIDTH)).min(right - px(WIDTH));
    let origin = point(x, anchor.origin.y + anchor.size.height + px(3.));
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin,
                size: size(px(WIDTH), px(height)),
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
        |window, cx| {
            platform::apply_role(platform::native_handle(window), ShellRole::Menu);
            window.activate_window();
            cx.new(|cx| ControlCenter::new(state, audio, keyboard, window, cx))
        },
    );
    cx.spawn(async move |_| match handle.await {
        Ok(handle) => OPEN.with(|o| *o.borrow_mut() = Some(handle)),
        Err(err) => log::error!("Control Center: {err:#}"),
    })
    .detach();
}

/// Development aid: unfolds the output list of the open panel.
pub fn demo_unfold_outputs(cx: &mut App) {
    if let Some(handle) = OPEN.with(|o| *o.borrow()) {
        let _ = handle.update(cx, |view, window, cx| {
            view.set_outputs_open(true, window, cx)
        });
    }
}

/// Panel height for `tiles` small tiles; the output list adds its rows
/// when unfolded.
fn height_for(audio: Option<&AudioState>, tiles: usize, outputs_open: bool) -> f32 {
    let mut height = PAD + NETWORK_HEIGHT;
    let rows_below = tiles.saturating_sub(2).div_ceil(2);
    height += rows_below as f32 * (GAP + TILE_H);
    if let Some(audio) = audio {
        let listed = if outputs_open { audio.outputs.len() } else { 0 };
        height += GAP + INNER * 2. + SOUND_HEADER + ROW + 6. + (1 + listed) as f32 * ROW;
    }
    height += GAP + NOW_PLAYING_HEIGHT;
    height + PAD
}

#[derive(Clone)]
enum TileKind {
    DesktopFiles,
    DoNotDisturb,
    Keyboard,
    /// An app's status icon, moved in from the menu bar.
    Tray {
        id: u64,
        icon: Option<Arc<gpui::RenderImage>>,
        app: SharedString,
        tooltip: SharedString,
    },
    /// A remembered Control Center tray app whose process is not up.
    TrayPending {
        title: SharedString,
        detail: SharedString,
    },
}

/// The small tiles, in the user's order.
fn tiles(state: &Entity<ShellState>, cx: &App) -> Vec<(SharedString, TileKind)> {
    let read = state.read(cx);
    let mut tiles: Vec<(SharedString, TileKind)> = vec![
        (DND_KEY.into(), TileKind::DoNotDisturb),
        (KEYBOARD_KEY.into(), TileKind::Keyboard),
        ("pawshell:desktopfiles".into(), TileKind::DesktopFiles),
    ];
    tiles.extend(
        read.tray
            .iter()
            .filter(|item| read.in_control_center(&item.key))
            .map(|item| {
                (
                    item.key.clone(),
                    TileKind::Tray {
                        id: item.id,
                        icon: item.icon.clone(),
                        app: item.app.clone(),
                        tooltip: item.tooltip.clone(),
                    },
                )
            }),
    );
    for (key, title, status) in crate::companions::placeholders(cx) {
        let detail = match status {
            crate::companions::Status::Starting => "Starting…",
            crate::companions::Status::Waiting => "Not running",
            crate::companions::Status::Failed => "Failed to start",
            crate::companions::Status::Off => "Off",
            crate::companions::Status::Up => continue,
        };
        tiles.push((
            key.into(),
            TileKind::TrayPending {
                title: title.into(),
                detail: detail.into(),
            },
        ));
    }
    read.sort_tiles(&mut tiles, |(key, _)| key.as_ref());
    tiles
}

pub struct ControlCenter {
    focus: FocusHandle,
    state: Entity<ShellState>,
    audio: Option<AudioState>,
    controls: ControlsState,
    keyboard: Option<SharedString>,
    dragging_volume: bool,
    /// The item being dragged, while the pointer is outside the panel: let
    /// go there, it goes back to the menu bar.
    drag_out: Option<SharedString>,
    /// The list of outputs is unfolded (folded: only the current one).
    outputs_open: bool,
    _poll: Task<()>,
}

impl ControlCenter {
    fn new(
        state: Entity<ShellState>,
        audio: Option<AudioState>,
        keyboard: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_window_activation(window, |_, window, _| {
            if !window.is_window_active() {
                window.remove_window();
            }
        })
        .detach();
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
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
            focus,
            state,
            audio,
            controls: ControlsState::default(),
            keyboard,
            dragging_volume: false,
            drag_out: None,
            outputs_open: false,
            _poll: poll,
        }
    }

    /// Folds or unfolds the output list, resizing the panel to match.
    fn set_outputs_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.outputs_open = open;
        let tiles = tiles(&self.state, cx).len();
        let height = height_for(self.audio.as_ref(), tiles, open);
        window.resize(size(px(WIDTH), px(height)));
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

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, _: &mut Context<Self>) {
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
            .w(px(152.))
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

    /// One small tile: a round icon, a title and a detail line. Clicks
    /// act on it; it can be dragged onto another tile to take its place.
    fn tile(
        &self,
        key: SharedString,
        kind: TileKind,
        order: Rc<Vec<String>>,
        p: &Palette,
        source: gpui::WindowId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (round, title, detail, preview): (gpui::Div, SharedString, SharedString, DragPreview) =
            match &kind {
                TileKind::DoNotDisturb => {
                    let on = crate::notify::do_not_disturb();
                    (
                        round_icon(p, "moon", on, Some(rgb(0x5e5ce6).into())),
                        "Do Not Disturb".into(),
                        if on { "On" } else { "Off" }.into(),
                        DragPreview::Svg(paw_ui::status_icon("moon")),
                    )
                }
                TileKind::DesktopFiles => {
                    let on = crate::desktop_files::running(cx);
                    (
                        round_icon(p, "desktopfiles", on, None),
                        "Desktop Files".into(),
                        if on {
                            "On"
                        } else if self.state.read(cx).config.desktop.show_files {
                            "Unavailable"
                        } else {
                            "Off"
                        }
                        .into(),
                        DragPreview::Svg(paw_ui::status_icon("desktopfiles")),
                    )
                }
                TileKind::Keyboard => (
                    round_icon(p, "keyboard", false, None),
                    "Keyboard".into(),
                    self.keyboard.clone().unwrap_or_else(|| "—".into()),
                    DragPreview::Svg(paw_ui::status_icon("keyboard")),
                ),
                TileKind::Tray {
                    icon, app, tooltip, ..
                } => {
                    // The tooltip's first line says what the app is up to.
                    let detail: SharedString = tooltip
                        .lines()
                        .find(|l| !l.trim().is_empty() && l.trim() != app.as_ref())
                        .unwrap_or_default()
                        .to_string()
                        .into();
                    let title = if app.is_empty() {
                        tooltip
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .to_string()
                            .into()
                    } else {
                        app.clone()
                    };
                    (
                        div()
                            .size(px(28.))
                            .flex_none()
                            .rounded_full()
                            .bg(p.off)
                            .flex()
                            .items_center()
                            .justify_center()
                            .when_some(icon.clone(), |d, icon| d.child(img(icon).size(px(16.)))),
                        title,
                        detail,
                        DragPreview::Image(icon.clone()),
                    )
                }
                TileKind::TrayPending { title, detail } => (
                    div()
                        .size(px(28.))
                        .flex_none()
                        .rounded_full()
                        .bg(p.off)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            svg()
                                .path(paw_ui::status_icon("control-center"))
                                .size(px(14.))
                                .text_color(p.text.opacity(0.45)),
                        ),
                    title.clone(),
                    detail.clone(),
                    DragPreview::Svg(paw_ui::status_icon("control-center")),
                ),
            };
        let dragged = DraggedStatus {
            key: key.clone(),
            preview,
            color: p.text,
            source,
        };
        let state = self.state.clone();
        let target = key.clone();
        let accent = p.accent;
        let mut tile = module(p)
            .id(SharedString::from(format!("tile-{key}")))
            .w(px(TILE_W))
            .h(px(TILE_H))
            .flex()
            .items_center()
            .gap(px(10.))
            .child(round)
            .child(labels(p, title, detail))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .drag_over::<DraggedStatus>(move |style, _, _, _| style.bg(accent.opacity(0.18)))
            .on_drop(move |dragged: &DraggedStatus, _, cx| {
                if dragged.key == target {
                    return;
                }
                state.update(cx, |state, cx| {
                    state.move_tile(&dragged.key, Some(&target), &order);
                    cx.notify();
                });
            });
        tile = match kind {
            TileKind::DoNotDisturb => tile.on_click(cx.listener(|_, _, _, cx| {
                crate::notify::set_do_not_disturb(!crate::notify::do_not_disturb());
                cx.notify();
            })),
            TileKind::DesktopFiles => tile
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
            TileKind::Keyboard => tile.on_click(cx.listener(|view, _, _, cx| {
                platform::next_keyboard_layout();
                view.keyboard = None;
                cx.notify();
            })),
            TileKind::Tray { id, .. } => tile
                .on_click(move |event: &ClickEvent, window, _| {
                    if event.is_right_click() {
                        return;
                    }
                    let kind = if event.click_count() >= 2 {
                        TrayClick::Double
                    } else {
                        TrayClick::Primary
                    };
                    platform::tray_click(id, kind, window);
                })
                .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                    cx.stop_propagation();
                    platform::tray_click(id, TrayClick::Secondary, window);
                }),
            // Not running yet: still draggable out of Control Center.
            TileKind::TrayPending { .. } => tile,
        };
        tile.into_any_element()
    }

    fn sound(
        &self,
        audio: &AudioState,
        p: &Palette,
        source: gpui::WindowId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let volume = if audio.muted { 0. } else { audio.volume };
        let fill = px(TRACK_W * volume);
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
                    .child(
                        div()
                            .id("track")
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
                                    .child(
                                        div()
                                            .h_full()
                                            .w(fill.max(px(18.)))
                                            .rounded_full()
                                            .bg(p.fill),
                                    ),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                                    view.dragging_volume = true;
                                    view.set_volume_at(event.position.x, cx);
                                }),
                            ),
                    ),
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
        let tiles = tiles(&self.state, cx);
        let order: Rc<Vec<String>> = Rc::new(tiles.iter().map(|(k, _)| k.to_string()).collect());
        let mut tiles = tiles
            .into_iter()
            .map(|(key, kind)| self.tile(key, kind, order.clone(), &p, source, cx))
            .collect::<Vec<_>>()
            .into_iter();
        // Two tiles beside the network module, the rest two by two below.
        let beside = div()
            .flex()
            .flex_col()
            .gap(px(GAP))
            .children(tiles.by_ref().take(2));
        let mut body = div()
            .absolute()
            .size_full()
            .p(px(PAD))
            .flex()
            .flex_col()
            .gap(px(GAP))
            .child(
                div()
                    .flex()
                    .gap(px(GAP))
                    .child(self.radios(&p, cx))
                    .child(beside),
            );
        loop {
            let row: Vec<AnyElement> = tiles.by_ref().take(2).collect();
            if row.is_empty() {
                break;
            }
            body = body.child(div().flex().gap(px(GAP)).children(row));
        }
        if let Some(audio) = self.audio.clone() {
            body = body.child(self.sound(&audio, &p, source, cx));
        }
        body = body.child(self.now_playing(&p, cx));

        // While an item is dragged: where it goes if let go now.
        let hint = cx.has_active_drag().then(|| {
            let out = self.drag_out.is_some();
            div()
                .absolute()
                .left(px(PAD))
                .right(px(PAD))
                .bottom(px(PAD))
                .h(px(DROP_HINT))
                .rounded(px(10.))
                .bg(if out { p.accent } else { p.module })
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
                cx.listener(|view, _, _, _| {
                    view.dragging_volume = false;
                    view.drag_out = None;
                }),
            )
            // The pointer is held by this window while dragging: moves and
            // the release outside it still come here.
            .on_drag_move::<DraggedStatus>(cx.listener(
                |view, event: &DragMoveEvent<DraggedStatus>, _, cx| {
                    let key = event.drag(cx).key.clone();
                    let out = !event.bounds.contains(&event.event.position)
                        && !matches!(key.as_ref(), DND_KEY | "pawshell:desktopfiles");
                    let drag_out = out.then_some(key);
                    if view.drag_out != drag_out {
                        view.drag_out = drag_out;
                        cx.notify();
                    }
                },
            ))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    let Some(key) = view.drag_out.take() else {
                        return;
                    };
                    view.state.update(cx, |state, cx| {
                        state.set_in_control_center(&key, false, cx);
                        cx.notify();
                    });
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
