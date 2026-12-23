//! Menus of other programs, seen from outside: a program asked for its tray
//! icon's menu puts up a window without a title bar (a system menu, or one
//! drawn by its toolkit) and takes it away again. Nothing tells of either.

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

/// The popups there were before a menu was asked for.
pub struct Popups {
    before: Vec<isize>,
    /// The program asked.
    pid: u32,
}

impl Popups {
    /// To be called before asking the program `pid` for its menu.
    pub fn before_menu_of(pid: u32) -> Popups {
        let before = visible().into_iter().map(|(window, _)| window).collect();
        Popups { before, pid }
    }

    /// Whether a popup is there that was not before: of the program, or of
    /// the one in the foreground (some have a helper show their menus).
    pub fn menu_open(&self) -> bool {
        let foreground = crate::process::window_pid(unsafe { GetForegroundWindow() });
        visible().into_iter().any(|(window, pid)| {
            (pid == self.pid || pid == foreground) && !self.before.contains(&window)
        })
    }
}

/// Visible windows that look like menus, and their processes.
fn visible() -> Vec<(isize, u32)> {
    unsafe extern "system" fn each(window: HWND, found: LPARAM) -> BOOL {
        let found = unsafe { &mut *(found.0 as *mut Vec<(isize, u32)>) };
        if unsafe { is_popup(window) } {
            found.push((window.0 as isize, crate::process::window_pid(window)));
        }
        true.into()
    }
    let mut found: Vec<(isize, u32)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&raw mut found as isize));
    }
    found
}

unsafe fn is_popup(window: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(window).as_bool() {
            return false;
        }
        let style = GetWindowLongPtrW(window, GWL_STYLE) as u32;
        if style & WS_POPUP.0 == 0 || style & WS_CAPTION.0 == WS_CAPTION.0 {
            return false;
        }
        let mut rect = RECT::default();
        if GetWindowRect(window, &mut rect).is_err()
            || rect.right - rect.left < 16
            || rect.bottom - rect.top < 16
        {
            return false;
        }
        let mut class = [0u16; 32];
        let n = GetClassNameW(window, &mut class).max(0) as usize;
        if String::from_utf16_lossy(&class[..n]) == "tooltips_class32" {
            return false;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        );
        cloaked == 0
    }
}
