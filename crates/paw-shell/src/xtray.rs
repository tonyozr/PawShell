//! Tray icons and desktop windows from X clients of our own X server.
//!
//! The icon is the XEmbed one (the older, pure X11 tray). Desktop windows
//! are laid into the desktop by `xdesktop`.

use std::sync::OnceLock;

use gpui::{App, Entity};
use paw_core::{IconData, ShellEvent, TrayClick, TrayIcon};
use paw_xserver::ui::XHostEvent;
use paw_xserver::{HostAction, Pointer, Server};

use crate::state::ShellState;

static SERVER: OnceLock<Server> = OnceLock::new();

pub fn set_server(server: Server) {
    let _ = SERVER.set(server);
}

/// Our own X server, when the shell runs one.
pub fn server() -> Option<&'static Server> {
    SERVER.get()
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

pub fn apply(state: &Entity<ShellState>, event: XHostEvent, cx: &mut App) {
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
        XHostEvent::Action(action) => match action {
            HostAction::Apps => crate::apps::toggle(cx),
            HostAction::Notifications => crate::desktop::toggle_center(cx),
            HostAction::Lock => crate::platform::power(crate::platform::Power::Lock),
            HostAction::Touchpad => crate::platform::touchpad_settings(),
        },
        XHostEvent::Desktop(_) | XHostEvent::DesktopGone(_) => {
            let ids = SERVER
                .get()
                .map(|server| server.desktop_windows())
                .unwrap_or_default();
            state.update(cx, |state, cx| state.set_x_desktop(ids, cx));
        }
    }
}
