//! X11 backend of PawShell.
//!
//! Speaks EWMH to whatever window manager runs (`_NET_CLIENT_LIST`,
//! `_NET_ACTIVE_WINDOW`, ...). When no EWMH window manager is present, as
//! with VcXsrv/Xming in multiwindow mode on Windows, it falls back to
//! walking the root window's children and to core protocol requests.
//!
//! The crate is pure Rust and connects over TCP or Unix sockets, so the same
//! code serves FreeBSD/Linux desktops and X11 apps shown on a Windows host.

pub mod appmenu;
mod atoms;
mod backend;
pub mod dockapp;
#[cfg(unix)]
pub mod dockapps;
pub mod file_drag;
pub mod input;
#[cfg(unix)]
pub mod pointer;
pub mod process;
pub mod roles;
#[cfg(unix)]
pub mod watch;
pub mod xsettings;

pub use backend::{AppNamer, NamedApp, X11Backend, start};
#[cfg(unix)]
pub use dockapp::process_command;
