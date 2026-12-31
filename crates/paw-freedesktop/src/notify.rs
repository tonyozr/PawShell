//! Our own `org.freedesktop.Notifications` service (the Desktop
//! Notifications specification): what apps send with libnotify,
//! `notify-send` or the portal comes to the shell's banners.
//!
//! Only one program per session can own the name. Under another desktop
//! (GNOME Shell, a running notification daemon) the service stays off and
//! that desktop keeps showing them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};

use paw_core::{EventSender, IconData, Notification, NotificationTarget, ShellEvent};
use zbus::zvariant::{OwnedValue, Structure, Value};

struct Service {
    events: EventSender,
    next_id: AtomicU32,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Service {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        _actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        _expire_timeout: i32,
    ) -> u32 {
        let id = if replaces_id != 0 {
            replaces_id
        } else {
            self.next_id.fetch_add(1, Ordering::Relaxed)
        };
        let desktop_entry = hint_str(&hints, "desktop-entry");
        let entry = desktop_entry.as_deref().and_then(crate::apps::for_command);
        let app = if app_name.is_empty() {
            entry.as_ref().map(|e| e.name.clone()).unwrap_or_default()
        } else {
            app_name
        };
        let icon = ["image-data", "image_data", "icon_data"]
            .iter()
            .find_map(|key| hints.get(*key).and_then(image_from_hint))
            .or_else(|| {
                let path = hint_str(&hints, "image-path")
                    .or_else(|| hint_str(&hints, "image_path"))
                    .unwrap_or_else(|| app_icon.clone());
                let path = path.strip_prefix("file://").unwrap_or(&path).to_string();
                (!path.is_empty())
                    .then(|| crate::icons::load(&[&path], 64))
                    .flatten()
            })
            .or_else(|| {
                let name = entry.as_ref()?.icon.clone()?;
                crate::icons::load(&[&name], 64)
            });
        let target = match &entry {
            Some(e) => NotificationTarget::Launch(e.path.to_string_lossy().into_owned()),
            None => NotificationTarget::None,
        };
        let _ = self.events.try_send(ShellEvent::Notification(Notification {
            buttons: Vec::new(),
            app,
            title: summary,
            body: strip_markup(&body),
            icon,
            target,
        }));
        id
    }

    fn close_notification(&self, _id: u32) {}

    fn get_capabilities(&self) -> Vec<String> {
        vec![
            "body".into(),
            "icon-static".into(),
            "persistence".into(),
            "inhibitions".into(),
        ]
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        (
            "PawShell".into(),
            "PawShell".into(),
            env!("CARGO_PKG_VERSION").into(),
            "1.2".into(),
        )
    }

    /// KDE-compatible: apps and panels read this for Do Not Disturb.
    #[zbus(property)]
    fn inhibited(&self) -> bool {
        crate::dnd::inhibited()
    }

    /// Holds banners back until [`Self::un_inhibit`] (Notifications 1.2).
    fn inhibit(&self, _desktop_entry: String, _reason: String) -> u32 {
        crate::dnd::add_inhibit()
    }

    fn un_inhibit(&self, cookie: u32) {
        crate::dnd::remove_inhibit(cookie);
    }
}

fn hint_str(hints: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    match &**hints.get(key)? {
        Value::Str(s) => Some(s.to_string()),
        _ => None,
    }
}

/// The `image-data` hint: `(iiibiiay)` width, height, row stride, alpha,
/// bits per sample, channels, pixels (RGB or RGBA).
fn image_from_hint(value: &OwnedValue) -> Option<IconData> {
    let Value::Structure(s) = &**value else {
        return None;
    };
    let fields = Structure::fields(s);
    let int = |i: usize| match fields.get(i)? {
        Value::I32(v) => Some(*v),
        _ => None,
    };
    let (width, height, stride) = (int(0)?, int(1)?, int(2)?);
    let channels = int(5)?;
    let Value::Array(pixels) = fields.get(6)? else {
        return None;
    };
    let bytes: Vec<u8> = pixels
        .iter()
        .filter_map(|v| match v {
            Value::U8(b) => Some(*b),
            _ => None,
        })
        .collect();
    if width <= 0 || height <= 0 || !(channels == 3 || channels == 4) {
        return None;
    }
    let (w, h, stride, ch) = (
        width as usize,
        height as usize,
        stride as usize,
        channels as usize,
    );
    if bytes.len() < stride * (h - 1) + w * ch {
        return None;
    }
    let mut bgra = Vec::with_capacity(w * h * 4);
    for row in 0..h {
        for col in 0..w {
            let p = &bytes[row * stride + col * ch..];
            bgra.extend_from_slice(&[p[2], p[1], p[0], if ch == 4 { p[3] } else { 255 }]);
        }
    }
    Some(IconData {
        width: w as u32,
        height: h as u32,
        bgra,
    })
}

/// Bodies may carry a little markup (`<b>`, `<i>`, `<a href>`) and
/// entities: the banner shows plain text.
fn strip_markup(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut in_tag = false;
    for c in body.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Takes the notification service on the session bus and keeps it on a
/// thread of its own; gives up (with a note in the log) when another
/// program already has it.
pub fn start(events: EventSender) {
    let spawned = std::thread::Builder::new()
        .name("paw-notifications".into())
        .spawn(move || {
            let service = Service {
                events,
                next_id: AtomicU32::new(1),
            };
            let connection = zbus::blocking::connection::Builder::session()
                .and_then(|b| b.serve_at("/org/freedesktop/Notifications", service))
                .and_then(|b| {
                    b.name("org.freedesktop.Notifications")?
                        .replace_existing_names(false)
                        .allow_name_replacements(false)
                        .build()
                });
            match connection {
                Ok(connection) => {
                    crate::dnd::set_owned_service(true);
                    log::info!("showing the session's notifications");
                    // The connection serves on its own executor; keep it.
                    loop {
                        std::thread::park();
                        let _ = &connection;
                    }
                }
                Err(err) => log::info!(
                    "notification service not started (another program shows them?): {err}"
                ),
            }
        });
    if let Err(err) = spawned {
        log::error!("notifications thread: {err}");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn markup() {
        assert_eq!(
            super::strip_markup("<b>Hi</b> &amp; <a href=\"x\">bye</a>"),
            "Hi & bye"
        );
    }
}
