//! PawShell on freedesktop systems (Linux, the BSDs): what the shell needs
//! from the desktop around it, as the XDG specifications and the usual
//! services provide it. Windows are the X11 backend's (`paw-x11`); this
//! crate is everything else.
//!
//! - [`apps`]: desktop entries (`.desktop` files): the Apps window, pins,
//!   launching, and finding a window's app.
//! - [`icons`]: icon theme lookup and rendering (PNG and SVG).
//! - [`tray`]: StatusNotifierWatcher and StatusNotifierItem host.
//! - [`notify`]: our own `org.freedesktop.Notifications` service.
//! - [`audio`]: the default sound output (PulseAudio or PipeWire, `pactl`).
//! - [`home`]: what the shell follows and from where (dark or light, accent,
//!   font, background): the XDG portal, then the desktop's own store.
//! - [`controls`]: Control Center's radios, network and media player
//!   (NetworkManager, rfkill, MPRIS).
//! - [`dnd`]: Do Not Disturb as the home desktop and our notification
//!   service expose it (GNOME show-banners, Plasma `Inhibited`, XFCE).
//! - [`openbox`]: the window manager's theme and title bars, as the home
//!   desktop has them.
//! - [`usage`]: apps used most, finding files.
//! - [`watch`]: who uses the portals, accessibility or virtual devices to
//!   look at the screen or to type, for the activity monitor.
//! - [`session`]: lock, sleep, sign out, restart, shut down (logind).
//! - [`power`]: the battery (UPower). [`brightness`]: the backlight.

#![cfg(unix)]

pub mod appmenu;
pub mod apps;
pub mod audio;
pub mod brightness;
pub mod controls;
pub mod dnd;
pub mod home;
pub mod icons;
pub mod notify;
pub mod openbox;
pub mod power;
pub mod session;
pub mod tray;
pub mod usage;
pub mod watch;

use std::process::{Command, Stdio};

/// Starts a program without waiting for it, and reaps it when it ends so
/// no zombie stays behind.
pub fn spawn(command: &mut Command) -> std::io::Result<()> {
    let mut child = command.stdin(Stdio::null()).spawn()?;
    std::thread::Builder::new()
        .name("paw-reap".into())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(())
}

/// Whether `program` is on `PATH`.
pub fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

/// Runs a command and returns its standard output, trimmed.
pub(crate) fn output(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `$XDG_DATA_HOME` and `$XDG_DATA_DIRS`, most important first.
pub(crate) fn data_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = dirs::data_dir() {
        dirs.push(home);
    }
    let system = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    for dir in system.split(':').filter(|d| !d.is_empty()) {
        let dir = std::path::PathBuf::from(dir);
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}
