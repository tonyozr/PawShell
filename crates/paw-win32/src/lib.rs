//! Win32 backend of PawShell.
//!
//! Deliberately built on the classic shell APIs (WinEvent hooks, HMENU,
//! ShellExecute, SetShellWindow...) so it works both next to Explorer
//! ("companion mode", handy for development) and as the replacement shell
//! started by Winlogon instead of `explorer.exe` ("shell mode").
#![cfg(windows)]

pub mod activity;
mod app_groups;
mod app_keys;
pub mod appearance;
pub mod apps;
pub mod audio;
pub mod brightness;
pub mod click_watch;
pub mod controls;
mod desktop_views;
pub mod desktops;
pub mod detached_menu;
pub mod dnd;
mod eject_key;
pub mod glass;
mod icon;
pub mod immersive;
pub mod instance;
mod menu;
pub mod menu_extras;
pub mod mica;
pub mod pointer;
pub mod popups;
pub mod power;
mod process;
pub mod programs;
pub mod session;
pub mod shell_role;
pub mod shell_windows;
pub mod startup;
pub mod system;
pub mod taskbar;
pub mod toasts;
pub mod touchpad;
mod tracker;
pub mod trash;
pub mod tray;
pub mod uninstall;
pub mod usage;
pub mod wallpaper;
pub mod wallpaper_service;
pub mod win_key;
mod window_bands;

pub use icon::{file_icon, set_window_icon};
pub use tracker::{Win32Backend, hand_focus_on, present_window, set_minimized, start};

use windows::Win32::Foundation::HWND;

pub(crate) fn hwnd(raw: u64) -> HWND {
    HWND(raw as usize as *mut _)
}

/// Null-terminated UTF-16 buffer to `String`.
pub(crate) fn from_wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// For the `icons` example: a window icon as the handle gives it, and the
/// same icon loaded at `size` px from its resource.
#[doc(hidden)]
pub fn probe_icon(
    hicon: isize,
    size: i32,
) -> (Option<paw_core::IconData>, Option<paw_core::IconData>) {
    let icon = windows::Win32::UI::WindowsAndMessaging::HICON(hicon as *mut _);
    (
        icon::hicon_pixels(icon),
        icon::hicon_resource_pixels(icon, size),
    )
}

/// For the `icons` example: how far a small icon is from the icon of the
/// executable at `path` (see `tray`).
#[doc(hidden)]
pub fn probe_difference(small: &paw_core::IconData, path: &std::path::Path) -> Option<f32> {
    let big = icon::file_icon(path, 32)?;
    Some(icon::difference(small, &big))
}

/// Ends a process at once (never this one).
pub fn terminate_process(pid: u32) -> bool {
    process::terminate(pid)
}

/// Makes a process this one started end when this one does, however it
/// ends; what that process starts from then on, too.
pub fn end_with_us(process: &std::process::Child) -> std::io::Result<()> {
    process::end_with_us(process).map_err(std::io::Error::from)
}

pub use process::{app_display_name, party};

#[doc(hidden)]
pub fn process_image_path(pid: u32) -> Option<std::path::PathBuf> {
    process::image_path(pid)
}
