//! Menus of other programs, seen from outside: a program asked for its tray
//! icon's menu puts up a window without a title bar (a system menu, or one
//! drawn by its toolkit) and takes it away again. Nothing tells of either.
//!
//! Many programs open that menu upwards from the pointer, made for a taskbar
//! at the bottom. Below a menu bar there is no room for it, and Windows
//! pushes it to the edge of the screen, over the bar: [`keep_below`] moves
//! such a menu under the pointer.

use std::cell::Cell;
use std::sync::mpsc;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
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

/// How long a program may take to show its menu.
const MENU_COMES_WITHIN: Duration = Duration::from_millis(1500);

/// Where the menu waited for belongs.
#[derive(Clone, Copy)]
struct Below {
    /// Top of the screen the click was on.
    screen_top: i32,
    screen_bottom: i32,
    /// The pointer when it was clicked.
    click_y: i32,
}

thread_local! {
    static BELOW: Cell<Option<Below>> = const { Cell::new(None) };
}

/// Watches for the system menu the program `pid` is about to open for its
/// icon, clicked at `click`. If there was no room above the pointer and the
/// menu was pushed to the top of the screen, moves it under the pointer. To
/// be called before the click is passed on.
pub fn keep_below(pid: u32, click: POINT) {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let monitor = unsafe { MonitorFromPoint(click, MONITOR_DEFAULTTONEAREST) };
    if pid == 0 || !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return;
    }
    let screen = info.rcMonitor;
    let below = Below {
        screen_top: screen.top,
        screen_bottom: screen.bottom,
        click_y: click.y,
    };
    let (ready, listening) = mpsc::channel();
    let watch = move || unsafe {
        BELOW.set(Some(below));
        let hook = SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            None,
            Some(shown),
            pid,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        let _ = ready.send(());
        if hook.is_invalid() {
            return;
        }
        SetTimer(None, 0, MENU_COMES_WITHIN.as_millis() as u32, None);
        let mut msg = MSG::default();
        while BELOW.get().is_some() && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER {
                break;
            }
            DispatchMessageW(&msg);
        }
        let _ = UnhookWinEvent(hook);
    };
    if std::thread::Builder::new()
        .name("paw-tray-menu".into())
        .spawn(watch)
        .is_ok()
    {
        let _ = listening.recv_timeout(Duration::from_millis(100));
    }
}

unsafe extern "system" fn shown(
    _: HWINEVENTHOOK,
    _: u32,
    window: HWND,
    object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if object != OBJID_WINDOW.0 || class_name(window) != "#32768" {
        return;
    }
    let Some(below) = BELOW.take() else {
        return;
    };
    // Only the first: what opens later are its submenus.
    unsafe {
        let mut menu = RECT::default();
        if GetWindowRect(window, &mut menu).is_ok()
            && let Some(top) = moved_top(&below, menu.top, menu.bottom)
            && let Err(err) = SetWindowPos(
                window,
                None,
                menu.left,
                top,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            )
        {
            log::debug!("moving a tray menu: {err}");
        }
        // The message loop waits for a message to look again.
        PostThreadMessageW(
            windows::Win32::System::Threading::GetCurrentThreadId(),
            WM_NULL,
            Default::default(),
            Default::default(),
        )
        .ok();
    }
}

/// The new top of a menu that was pushed to the top of the screen, over what
/// was clicked. `None`: it is where the program wanted it.
fn moved_top(below: &Below, top: i32, bottom: i32) -> Option<i32> {
    let pushed = top <= below.screen_top && bottom > below.click_y;
    // A menu too tall for the rest of the screen ends at its bottom.
    let new = below.click_y.min(below.screen_bottom - (bottom - top));
    (pushed && new > top).then_some(new)
}

fn class_name(window: HWND) -> String {
    let mut class = [0u16; 32];
    let n = unsafe { GetClassNameW(window, &mut class) }.max(0) as usize;
    String::from_utf16_lossy(&class[..n])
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
        if class_name(window) == "tooltips_class32" {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_pushed_to_the_top_go_below() {
        let bar = Below {
            screen_top: 0,
            screen_bottom: 1000,
            click_y: 14,
        };
        // Pushed over the bar.
        assert_eq!(moved_top(&bar, 0, 300), Some(14));
        // Opened downwards from the pointer: fine as it is.
        assert_eq!(moved_top(&bar, 14, 314), None);
        assert_eq!(moved_top(&bar, 0, 990), Some(10));
        assert_eq!(moved_top(&bar, 0, 1000), None);

        let tile = Below {
            click_y: 200,
            ..bar
        };
        assert_eq!(moved_top(&tile, 0, 300), Some(200));
        // Just fits above the pointer.
        assert_eq!(moved_top(&tile, 0, 200), None);
    }
}
