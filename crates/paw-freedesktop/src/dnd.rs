//! System Do Not Disturb on freedesktop desktops.
//!
//! There is no single standard. We follow, in order:
//! 1. Our own notification service's user DND, when we own the bus name
//! 2. `org.freedesktop.Notifications.Inhibited` (Plasma and others)
//! 3. GNOME: `org.gnome.desktop.notifications show-banners` (inverted)
//! 4. XFCE: `xfce4-notifyd` `/do-not-disturb` through xfconf
//!
//! Setting writes our own flag when we show notifications, and mirrors to
//! GNOME / XFCE settings when those tools are present so their panels stay
//! in step.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use zbus::blocking::Connection;

/// User Do Not Disturb while we own `org.freedesktop.Notifications`.
static OWNED_DND: AtomicBool = AtomicBool::new(false);
/// Whether we successfully claimed the notification bus name.
static OWN_SERVICE: AtomicBool = AtomicBool::new(false);
static NEXT_INHIBIT: AtomicU32 = AtomicU32::new(1);
static APP_INHIBITS: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();

type Watcher = Box<dyn Fn(bool) + Send>;
type WatcherList = Mutex<Vec<Watcher>>;

static WATCHERS: OnceLock<WatcherList> = OnceLock::new();

fn watchers() -> &'static WatcherList {
    WATCHERS.get_or_init(|| Mutex::new(Vec::new()))
}

fn app_inhibits() -> &'static Mutex<HashSet<u32>> {
    APP_INHIBITS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Called from [`crate::notify`] when the session bus name is ours.
pub fn set_owned_service(owned: bool) {
    if owned {
        // Take over the host desktop's current value before we become the
        // source of truth for `Inhibited`.
        if let Some(on) = gnome_dnd().or_else(xfce_dnd) {
            set_owned_dnd(on);
        }
    }
    OWN_SERVICE.store(owned, Ordering::SeqCst);
}

/// Our user DND flag (also exposed as `Inhibited` when we own the service).
pub fn owned_dnd() -> bool {
    OWNED_DND.load(Ordering::SeqCst)
}

/// `Inhibited` for the notification service: user DND or an app Inhibit.
pub fn inhibited() -> bool {
    owned_dnd() || app_inhibited()
}

/// An application holds an `Inhibit` cookie (presentation mode, etc.).
pub fn app_inhibited() -> bool {
    app_inhibits().lock().is_ok_and(|s| !s.is_empty())
}

/// An application asked to inhibit banners (`Inhibit`).
pub fn add_inhibit() -> u32 {
    let cookie = NEXT_INHIBIT.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut set) = app_inhibits().lock() {
        set.insert(cookie);
    }
    cookie
}

/// Drops an [`add_inhibit`] cookie.
pub fn remove_inhibit(cookie: u32) {
    if let Ok(mut set) = app_inhibits().lock() {
        set.remove(&cookie);
    }
}

fn set_owned_dnd(on: bool) {
    OWNED_DND.store(on, Ordering::SeqCst);
}

fn notify_watchers(on: bool) {
    if let Ok(list) = watchers().lock() {
        for f in list.iter() {
            f(on);
        }
    }
}

/// Whether Do Not Disturb is on (`None` if nothing we know how to read).
pub fn is_on() -> Option<bool> {
    if OWN_SERVICE.load(Ordering::SeqCst) {
        return Some(owned_dnd());
    }
    if let Some(on) = inhibited_property() {
        return Some(on);
    }
    if let Some(on) = gnome_dnd() {
        return Some(on);
    }
    xfce_dnd()
}

/// Turns Do Not Disturb on or off where we can. Always updates our owned
/// flag so banners stay consistent even when the host desktop has no API.
pub fn set(on: bool) {
    set_owned_dnd(on);
    if OWN_SERVICE.load(Ordering::SeqCst) {
        notify_watchers(on);
    }
    let _ = set_gnome_dnd(on);
    let _ = set_xfce_dnd(on);
    // Plasma: Inhibit only when we do not own the service and want DND on.
    // Clearing user DND cannot undo another client's Inhibit cookie.
    if !OWN_SERVICE.load(Ordering::SeqCst) && on {
        let _ = inhibit_notifications();
    }
}

/// Follows system DND and calls each registered callback when it flips.
pub fn watch(changed: impl Fn(bool) + Send + 'static) {
    watchers()
        .lock()
        .expect("dnd watchers")
        .push(Box::new(changed));
    start_poll();
}

static POLL_STARTED: AtomicBool = AtomicBool::new(false);

fn start_poll() {
    if POLL_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    // GNOME: follow show-banners without waiting for the poll tick.
    if crate::on_path("gsettings") {
        let _ = std::thread::Builder::new()
            .name("paw-dnd-gnome".into())
            .spawn(|| {
                let mut child = match std::process::Command::new("gsettings")
                    .args(["monitor", "org.gnome.desktop.notifications", "show-banners"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                {
                    Ok(c) => c,
                    Err(_) => return,
                };
                let Some(stdout) = child.stdout.take() else {
                    return;
                };
                use std::io::{BufRead, BufReader};
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    // Keep our flag (and Control Center) in step with GNOME
                    // Settings even when we own the notification name.
                    let on = line.trim() == "false";
                    set_owned_dnd(on);
                    notify_watchers(on);
                }
            });
    }
    let spawned = std::thread::Builder::new()
        .name("paw-dnd".into())
        .spawn(|| {
            let mut last = is_on();
            if let Some(on) = last {
                notify_watchers(on);
            }
            loop {
                std::thread::sleep(Duration::from_millis(1500));
                let now = is_on();
                if now != last {
                    if let Some(on) = now {
                        log::info!("Do Not Disturb {}", if on { "on" } else { "off" });
                        notify_watchers(on);
                    }
                    last = now;
                }
            }
        });
    if let Err(err) = spawned {
        log::error!("Do Not Disturb watch: {err}");
    }
}

fn session() -> Option<Connection> {
    Connection::session().ok()
}

/// KDE-compatible extension on the notification daemon.
fn inhibited_property() -> Option<bool> {
    let conn = session()?;
    let proxy = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )
    .ok()?;
    proxy.get_property("Inhibited").ok()
}

fn inhibit_notifications() -> Option<()> {
    let conn = session()?;
    let proxy = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )
    .ok()?;
    let _: u32 = proxy
        .call("Inhibit", &("pawshell", "Do Not Disturb"))
        .ok()?;
    Some(())
}

fn gnome_dnd() -> Option<bool> {
    let value = crate::output(
        "gsettings",
        &["get", "org.gnome.desktop.notifications", "show-banners"],
    )?;
    match value.as_str() {
        "true" => Some(false),
        "false" => Some(true),
        _ => None,
    }
}

fn set_gnome_dnd(on: bool) -> Option<()> {
    let banners = if on { "false" } else { "true" };
    crate::output(
        "gsettings",
        &[
            "set",
            "org.gnome.desktop.notifications",
            "show-banners",
            banners,
        ],
    )?;
    Some(())
}

fn xfce_dnd() -> Option<bool> {
    let value = crate::output(
        "xfconf-query",
        &["-c", "xfce4-notifyd", "-p", "/do-not-disturb"],
    )?;
    match value.as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn set_xfce_dnd(on: bool) -> Option<()> {
    let value = if on { "true" } else { "false" };
    crate::output(
        "xfconf-query",
        &[
            "-c",
            "xfce4-notifyd",
            "-p",
            "/do-not-disturb",
            "-n",
            "-t",
            "bool",
            "-s",
            value,
        ],
    )?;
    Some(())
}
