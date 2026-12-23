//! Splits one screen into several monitors that are real for every program.
//!
//! The editor is the same everywhere: the pointer cuts the screen, and
//! nothing changes until Enter. What makes the monitors is the platform's:
//! a driver on Windows, RandR on X11.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod knife;
mod layout;
#[cfg(windows)]
mod win;
#[cfg(not(windows))]
mod x11;

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    win::main()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    x11::main()
}
