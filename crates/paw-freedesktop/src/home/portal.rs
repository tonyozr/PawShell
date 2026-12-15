//! The XDG desktop portal's settings (`org.freedesktop.portal.Settings`):
//! the freedesktop standard for the look, `org.freedesktop.appearance`,
//! answered by whichever backend the session's desktop names (KDE's from
//! `kdeglobals`, GTK's from GSettings).
//!
//! Read on a thread of its own and kept: the portal is started on demand
//! and may take long to answer (a missing backend: the bus' 25 s timeout),
//! so nothing waits for it; values arrive, and change, through `changed`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use zbus::zvariant::OwnedValue;

const DESTINATION: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const INTERFACE: &str = "org.freedesktop.portal.Settings";
pub(super) const APPEARANCE: &str = "org.freedesktop.appearance";

type Settings = HashMap<(String, String), OwnedValue>;

fn settings() -> &'static Mutex<Settings> {
    static SETTINGS: OnceLock<Mutex<Settings>> = OnceLock::new();
    SETTINGS.get_or_init(Default::default)
}

/// A value the portal said, if it did.
pub(super) fn value(namespace: &str, key: &str) -> Option<OwnedValue> {
    settings()
        .lock()
        .ok()?
        .get(&(namespace.to_string(), key.to_string()))
        .and_then(|v| v.try_clone().ok())
}

/// `color-scheme`: 1 prefer dark, 2 prefer light; 0 (no preference) is
/// not an answer.
pub(super) fn dark() -> Option<bool> {
    match u32::try_from(value(APPEARANCE, "color-scheme")?).ok()? {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// `accent-color`: sRGB in 0..1; out of range means none.
pub(super) fn accent() -> Option<u32> {
    let (r, g, b) = <(f64, f64, f64)>::try_from(value(APPEARANCE, "accent-color")?).ok()?;
    let byte = |c: f64| (0.0..=1.0).contains(&c).then(|| (c * 255.0).round() as u32);
    Some(byte(r)? << 16 | byte(g)? << 8 | byte(b)?)
}

/// `contrast`: 1 higher; 0 normal.
pub(super) fn high_contrast() -> Option<bool> {
    match u32::try_from(value(APPEARANCE, "contrast")?).ok()? {
        1 => Some(true),
        0 => Some(false),
        _ => None,
    }
}

/// Reads the namespaces and follows their changes, calling `changed` after
/// the first answer and after each change. Once per process.
pub(super) fn start(namespaces: &'static [&'static str], changed: Arc<dyn Fn() + Send + Sync>) {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("paw-portal".into())
        .spawn(move || {
            if let Err(err) = follow(namespaces, &*changed) {
                log::info!("portal settings: {err:#}");
            }
        });
    if let Err(err) = spawned {
        log::warn!("portal thread: {err}");
    }
}

fn follow(namespaces: &[&str], changed: &(dyn Fn() + Send + Sync)) -> anyhow::Result<()> {
    let bus = zbus::blocking::Connection::session()?;
    let proxy = zbus::blocking::Proxy::new(&bus, DESTINATION, PATH, INTERFACE)?;
    // Listening first, so that no change between the read and this is lost.
    let signals = proxy.receive_signal("SettingChanged")?;
    let read_all = || -> anyhow::Result<()> {
        let all: HashMap<String, HashMap<String, OwnedValue>> =
            proxy.call("ReadAll", &(namespaces,))?;
        let mut settings = settings().lock().unwrap_or_else(|e| e.into_inner());
        for (namespace, values) in all {
            for (key, value) in values {
                settings.insert((namespace.clone(), key), value);
            }
        }
        Ok(())
    };
    read_all()?;
    log::info!("portal settings: following {}", namespaces.join(", "));
    changed();
    for signal in signals {
        let Ok((namespace, key, value)) =
            signal.body().deserialize::<(String, String, OwnedValue)>()
        else {
            continue;
        };
        if namespaces.contains(&namespace.as_str()) {
            settings()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert((namespace, key), value);
        } else {
            // A backend's own namespace changed (KDE's `kdeglobals`):
            // what it derives the standard keys from. Seen without a
            // Plasma session, KDE's backend announced its colour scheme
            // but not `color-scheme`: read them again rather than wait.
            if let Err(err) = read_all() {
                log::info!("portal settings: {err:#}");
                continue;
            }
        }
        changed();
    }
    Ok(())
}
