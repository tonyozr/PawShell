//! Tray icons and wallpaper tints from X clients of our own X server.
//!
//! The icon is the XEmbed one (the older, pure X11 tray). A window with
//! `_NET_WM_STATE_BELOW` is not opened: its colour is laid over the
//! wallpaper, under the menu bar.

use std::sync::{Mutex, OnceLock};

use gpui::{App, Entity};
use paw_core::{IconData, ShellEvent, TrayClick, TrayIcon};
use paw_xserver::ui::XHostEvent;
use paw_xserver::{Pointer, Server};

use crate::state::ShellState;

static SERVER: OnceLock<Server> = OnceLock::new();

pub fn set_server(server: Server) {
    let _ = SERVER.set(server);
}

/// A click on an XEmbed icon of our server. False when `id` is not one.
pub fn click(id: u64, kind: TrayClick) -> bool {
    let Some(server) = SERVER.get() else {
        return false;
    };
    let Ok(window) = u32::try_from(id) else {
        return false;
    };
    if server.tray_app(window).is_none() {
        return false;
    }
    let button = if matches!(kind, TrayClick::Secondary) {
        3
    } else {
        1
    };
    for what in [
        Pointer::Move,
        Pointer::Press(button),
        Pointer::Release(button),
        Pointer::Leave,
    ] {
        server.pointer(window, what, 16, 16, 0);
    }
    true
}

pub fn apply(
    state: &Entity<ShellState>,
    shades: &Mutex<Vec<u32>>,
    event: XHostEvent,
    cx: &mut App,
) {
    match event {
        XHostEvent::Tray(id) => {
            let Some(server) = SERVER.get() else {
                return;
            };
            let Some(app) = server.tray_app(id) else {
                return;
            };
            let icon = server.tray_image(id).map(|(width, height, bgra)| IconData {
                width,
                height,
                bgra,
            });
            let name = if app.class.is_empty() {
                app.instance.clone()
            } else {
                app.class.clone()
            };
            let tooltip = if app.tooltip.is_empty() {
                name.clone()
            } else {
                app.tooltip
            };
            state.update(cx, |state, cx| {
                state.apply(
                    ShellEvent::TrayUpserted(TrayIcon {
                        id: u64::from(id),
                        key: format!("xembed:{name}#{}", app.instance),
                        app: name,
                        tooltip,
                        icon,
                        command: (!app.command.is_empty()).then_some(app.command),
                    }),
                    cx,
                );
            });
        }
        XHostEvent::TrayGone(id) => {
            state.update(cx, |state, cx| {
                state.apply(ShellEvent::TrayRemoved(u64::from(id)), cx);
            });
        }
        XHostEvent::Shade(id) => {
            let mut list = shades.lock().unwrap_or_else(|e| e.into_inner());
            // Shown first, or drawn again: it keeps its place.
            if !list.contains(&id) {
                list.push(id);
            }
            let colors = tints(&list);
            drop(list);
            state.update(cx, |state, cx| state.set_shades(colors, cx));
        }
        XHostEvent::ShadeGone(id) => {
            let mut list = shades.lock().unwrap_or_else(|e| e.into_inner());
            list.retain(|s| *s != id);
            let colors = tints(&list);
            drop(list);
            state.update(cx, |state, cx| state.set_shades(colors, cx));
        }
    }
}

/// The colours of the shade windows, bottom to top.
fn tints(ids: &[u32]) -> Vec<u32> {
    let Some(server) = SERVER.get() else {
        return Vec::new();
    };
    ids.iter()
        .filter_map(|id| server.shade_color(*id))
        .collect()
}
