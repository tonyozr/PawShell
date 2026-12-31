//! PawShell's Wayland platform, seen from the shell.
//!
//! Wayland itself does not let a client list windows, place its own or read
//! pixels. The compositor under the shell is ours (`paw-compositor`,
//! `pawland`), so it tells and does those things over a socket of its own,
//! beside the Wayland one: apps, sandboxed ones above all, are never given
//! it. [`ipc`] is what is said there, [`Client`] the shell's end of it,
//! [`backend`] the windows for the dock and the menu bar.
#![cfg(unix)]

pub mod backend;
mod client;
pub mod ipc;
pub mod keys;
mod surface;

pub use client::{ClickWatch, Client, client};
pub use surface::surface_id;
