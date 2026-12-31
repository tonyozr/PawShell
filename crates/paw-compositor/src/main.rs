//! `pawland`: PawShell's Wayland compositor. It is the platform under the
//! shell, as Windows or an X server with its window manager are elsewhere:
//! it shows windows, moves them, has their title bars, and says what there
//! is. The menu bar, the dock and everything else are the shell's, a client
//! of it like others but for the socket it is given (`paw_wayland::ipc`).
//!
//! A process of its own, so that the shell can stop and start again with
//! the apps still there.

#[cfg(unix)]
mod backend;
#[cfg(unix)]
mod capture;
#[cfg(unix)]
mod clipboard;
#[cfg(unix)]
mod displays;
#[cfg(unix)]
mod effects;
#[cfg(unix)]
mod frame;
#[cfg(unix)]
mod glass;
#[cfg(unix)]
mod grabs;
#[cfg(unix)]
mod handlers;
#[cfg(unix)]
mod input;
#[cfg(unix)]
mod ipc;
#[cfg(unix)]
mod lock;
#[cfg(unix)]
mod menus;
#[cfg(unix)]
mod render;
#[cfg(unix)]
mod session;
#[cfg(unix)]
mod state;

#[cfg(unix)]
fn main() -> anyhow::Result<()> {
    session::run()
}

#[cfg(not(unix))]
fn main() {
    eprintln!("pawland is for Linux and the BSDs");
}
