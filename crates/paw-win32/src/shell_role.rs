//! Turns ordinary GPUI windows into shell surfaces.
//!
//! GPUI creates the windows and renders into them; here we only adjust
//! styles and subclass them to enforce the z-order and activation rules a
//! shell needs:
//!
//! * **Desktop** (wallpaper + menu bar): pinned to the bottom of the z-order,
//!   never activated, so clicking the menu bar keeps the current app active
//!   and every window can freely cover it. It reserves no screen space.
//! * **Dock**: topmost, never activated, reserves no screen space either. Its
//!   window is kept exactly the size of the dock (see [`set_client_frame`]).

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_EXCLUDED_FROM_PEEK, DWMWA_TRANSITIONS_FORCEDISABLED,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{ClientToScreen, CreateRoundRectRgn, SetWindowRgn};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShellRole {
    Desktop,
    Dock,
    /// A shell menu: topmost and out of the taskbar like the dock, but it is
    /// activated so it gets the keyboard, and DWM rounds and shadows it.
    Menu,
    /// A notification banner: rounded and shadowed like a menu, but never
    /// activated (it must not take the keyboard from what the user types in).
    Banner,
}

const SUBCLASS_ID: usize = 0x5041_5753; // "PAWS"

/// The shell's desktops and docks.
static PLACES: std::sync::Mutex<Vec<(isize, ShellRole)>> = std::sync::Mutex::new(Vec::new());

/// The windows of this process in a role (desktops, docks) that are shown.
/// Next to another shell its desktop, as far as Windows tells it.
pub fn windows_in(role: ShellRole) -> Vec<u64> {
    let mut all = PLACES.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|&(w, _)| unsafe { IsWindow(Some(HWND(w as *mut _))) }.as_bool());
    let mut found: Vec<isize> = (all.iter().filter(|(_, r)| *r == role))
        .map(|&(w, _)| w)
        .collect();
    if found.is_empty() && role == ShellRole::Desktop {
        found.push(unsafe { GetShellWindow() }.0 as isize);
    }
    found.retain(|&w| unsafe { IsWindowVisible(HWND(w as *mut _)) }.as_bool());
    found.into_iter().map(|w| w as usize as u64).collect()
}

/// Keeps a topmost window of ours under the docks and their glass. To be
/// called on the window's thread. (Moved there once is not enough: it comes
/// to the front again as it is shown.)
pub fn put_under_docks(window: u64) {
    let window = crate::hwnd(window);
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    unsafe {
        let _ = SetWindowSubclass(window, Some(under_docks), SUBCLASS_ID, 0);
        let _ = SetWindowPos(window, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
    }
}

unsafe extern "system" fn under_docks(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if msg == WM_WINDOWPOSCHANGING
        && let Some(after) = lowest_dock()
    {
        let pos = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
        pos.hwndInsertAfter = after;
        pos.flags &= !SWP_NOZORDER;
    }
    unsafe { DefSubclassProc(window, msg, wparam, lparam) }
}

/// The lowest of the docks and the glass under them.
fn lowest_dock() -> Option<HWND> {
    let mut all = Vec::new();
    for dock in windows_in(ShellRole::Dock) {
        let dock = crate::hwnd(dock);
        all.push(dock);
        all.extend(crate::glass::under(dock));
    }
    let mut lowest = *all.first()?;
    let mut next = Some(lowest);
    while let Some(window) = next {
        if all.contains(&window) {
            lowest = window;
        }
        next = unsafe { GetWindow(window, GW_HWNDNEXT) }.ok();
    }
    Some(lowest)
}

pub fn apply(raw_hwnd: isize, role: ShellRole) {
    let window = HWND(raw_hwnd as *mut _);
    if matches!(role, ShellRole::Desktop | ShellRole::Dock) {
        let mut all = PLACES.lock().unwrap_or_else(|e| e.into_inner());
        all.push((raw_hwnd, role));
    }
    if role == ShellRole::Menu {
        apply_menu(window);
        return;
    }
    if role == ShellRole::Banner {
        apply_menu(window);
        unsafe {
            let ex = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 | WS_EX_NOACTIVATE.0;
            SetWindowLongPtrW(window, GWL_EXSTYLE, ex as isize);
            // Clicks must not activate it either; it stays topmost.
            let _ = SetWindowSubclass(
                window,
                Some(subclass_proc),
                SUBCLASS_ID,
                ShellRole::Dock as usize,
            );
        }
        return;
    }
    unsafe {
        let mut ex = WINDOW_EX_STYLE(GetWindowLongPtrW(window, GWL_EXSTYLE) as u32);
        ex &= !WS_EX_APPWINDOW;
        ex |= WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        SetWindowLongPtrW(window, GWL_EXSTYLE, ex.0 as isize);

        set_dwm(
            window,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            DWMWCP_DONOTROUND.0 as u32,
        );
        set_dwm(window, DWMWA_BORDER_COLOR, 0xFFFF_FFFE); // DWMWA_COLOR_NONE
        set_dwm(window, DWMWA_EXCLUDED_FROM_PEEK, 1);
        set_dwm(window, DWMWA_TRANSITIONS_FORCEDISABLED, 1);

        let _ = SetWindowSubclass(window, Some(subclass_proc), SUBCLASS_ID, role as usize);

        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED;
        match role {
            ShellRole::Desktop => {
                // What Explorer's has: the immersive shell takes the windows
                // with it for the background of desktops that slide by.
                let yes = windows::Win32::Foundation::HANDLE(std::ptr::dangling_mut());
                let _ = SetPropW(window, w!("DesktopWindow"), Some(yes));
                let _ = SetWindowPos(window, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
                let _ = SetWindowPos(
                    window,
                    Some(desktop_insert_after(window)),
                    0,
                    0,
                    0,
                    0,
                    flags,
                );
            }
            ShellRole::Dock | ShellRole::Menu | ShellRole::Banner => {
                leave_out_of_desktops(window);
                let _ = SetWindowPos(window, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            }
        }
    }
}

fn apply_menu(window: HWND) {
    unsafe {
        let mut ex = WINDOW_EX_STYLE(GetWindowLongPtrW(window, GWL_EXSTYLE) as u32);
        ex &= !WS_EX_APPWINDOW;
        ex |= WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        SetWindowLongPtrW(window, GWL_EXSTYLE, ex.0 as isize);
        set_dwm(
            window,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            DWMWCP_ROUND.0 as u32,
        );
        set_dwm(window, DWMWA_BORDER_COLOR, 0xFFFF_FFFE); // DWMWA_COLOR_NONE
        set_dwm(window, DWMWA_TRANSITIONS_FORCEDISABLED, 1);
        // Our own frosted backdrop is drawn in the window (see paw-shell's
        // frost.rs); the system's blur only works with Explorer running.
        disable_accent(window);
        let _ = SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED,
        );
    }
}

/// Turns off the accent policy (blur/acrylic).
fn disable_accent(window: HWND) {
    #[repr(C)]
    struct AccentPolicy {
        state: u32,
        flags: u32,
        gradient_color: u32,
        animation_id: u32,
    }
    let accent = AccentPolicy {
        state: 0, // ACCENT_DISABLED
        flags: 0,
        gradient_color: 0,
        animation_id: 0,
    };
    set_composition(window, 0x13, accent); // WCA_ACCENT_POLICY
}

/// Leaves the window out of the pictures Windows makes of whole desktops:
/// it stays where it is as they slide by, as Windows' own windows do.
pub(crate) fn leave_out_of_desktops(window: HWND) {
    set_composition(window, 0x0D, 1u32); // WCA_EXCLUDED_FROM_LIVEPREVIEW
}

/// Sets what the undocumented `SetWindowCompositionAttribute` can.
fn set_composition<T>(window: HWND, attribute: u32, mut value: T) -> bool {
    #[repr(C)]
    struct CompositionData<T> {
        attribute: u32,
        data: *mut T,
        size: usize,
    }
    type SetAttribute<T> = unsafe extern "system" fn(HWND, *mut CompositionData<T>) -> i32;
    // Undocumented, so not in the import library: look it up.
    let Some(set_attribute) = (unsafe {
        use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        let user32 = GetModuleHandleW(w!("user32.dll")).ok();
        user32.and_then(|m| GetProcAddress(m, windows::core::s!("SetWindowCompositionAttribute")))
    }) else {
        return false;
    };
    let set_attribute: SetAttribute<T> = unsafe { std::mem::transmute(set_attribute) };
    let mut data = CompositionData {
        attribute,
        data: &mut value,
        size: std::mem::size_of::<T>(),
    };
    unsafe { set_attribute(window, &mut data) != 0 }
}

/// Shows the window even if the process was started with a "hidden" show
/// command, which Windows applies to the first window shown.
pub fn ensure_shown(raw_hwnd: isize) {
    let window = HWND(raw_hwnd as *mut _);
    unsafe {
        if !IsWindowVisible(window).as_bool() {
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        }
    }
}

/// Windows can stack a fullscreen app above an already topmost dock.
pub fn raise_dock(raw_hwnd: isize) {
    unsafe {
        let _ = SetWindowPos(
            HWND(raw_hwnd as *mut _),
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// Makes the desktop cover its monitor (physical px) exactly. GPUI halves the height of
/// the invisible borders between top and bottom, while the window has them
/// only at the bottom: it came out a few pixels high, with a black strip
/// under the wallpaper.
pub fn fill_monitor(raw_hwnd: isize, (x, y, w, h): (i32, i32, i32, i32)) {
    place_client(HWND(raw_hwnd as *mut _), x, y, w, h);
}

/// Moves and sizes the window so that its client area covers exactly the
/// given screen rectangle (physical pixels). Returns how far the client
/// area is from the window's top left corner.
fn place_client(window: HWND, x: i32, y: i32, width: i32, height: i32) -> Option<(i32, i32)> {
    unsafe {
        // GPUI windows keep invisible borders around the client area.
        let mut outer = RECT::default();
        let mut inner = RECT::default();
        let mut origin = POINT::default();
        if GetWindowRect(window, &mut outer).is_err()
            || GetClientRect(window, &mut inner).is_err()
            || !ClientToScreen(window, &mut origin).as_bool()
        {
            return None;
        }
        let left = origin.x - outer.left;
        let top = origin.y - outer.top;
        let right = outer.right - (origin.x + inner.right);
        let bottom = outer.bottom - (origin.y + inner.bottom);
        let _ = SetWindowPos(
            window,
            None,
            x - left,
            y - top,
            width + left + right,
            height + top + bottom,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        Some((left, top))
    }
}

/// Moves and sizes the window so that its client area covers exactly the
/// given screen rectangle (physical pixels), and limits mouse input to a
/// rounded rectangle over it.
pub fn set_client_frame(raw_hwnd: isize, x: i32, y: i32, width: i32, height: i32, radius: i32) {
    let window = HWND(raw_hwnd as *mut _);
    let Some((left, top)) = place_client(window, x, y, width, height) else {
        return;
    };
    unsafe {
        // Region coordinates are relative to the window, not the client.
        let region = CreateRoundRectRgn(
            left,
            top,
            left + width + 1,
            top + height + 1,
            radius * 2,
            radius * 2,
        );
        // The system owns the region after this call.
        SetWindowRgn(window, Some(region), true);
    }
}

fn set_dwm(window: HWND, attribute: windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE, value: u32) {
    unsafe {
        let _ = DwmSetWindowAttribute(
            window,
            attribute,
            &value as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// Where the desktop goes in the z-order: at the very bottom, or, while
/// Explorer is running (companion mode), just above Explorer's own desktop.
fn desktop_insert_after(window: HWND) -> HWND {
    // Right above Explorer's desktop (companion mode), or at the bottom.
    match unsafe { FindWindowW(w!("Progman"), None).ok() } {
        Some(anchor) => just_above(anchor, window),
        None => HWND_BOTTOM,
    }
}

/// The `hwndInsertAfter` that puts `window` directly above `anchor`.
pub(crate) fn just_above(anchor: HWND, window: HWND) -> HWND {
    unsafe {
        match GetWindow(anchor, GW_HWNDPREV) {
            Ok(above) if above != window => above,
            Ok(_) => window, // already in place
            Err(_) => HWND_TOP,
        }
    }
}

unsafe extern "system" fn subclass_proc(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    role: usize,
) -> LRESULT {
    let role = if role == ShellRole::Desktop as usize {
        ShellRole::Desktop
    } else {
        ShellRole::Dock
    };
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_WINDOWPOSCHANGING if role == ShellRole::Desktop => {
            let pos = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
            let after = desktop_insert_after(window);
            if after == window {
                pos.flags |= SWP_NOZORDER;
            } else {
                pos.hwndInsertAfter = after;
                pos.flags &= !SWP_NOZORDER;
            }
        }
        WM_WINDOWPOSCHANGING if role == ShellRole::Dock => {
            let pos = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
            pos.hwndInsertAfter = HWND_TOPMOST;
        }
        _ => {}
    }
    unsafe { DefSubclassProc(window, msg, wparam, lparam) }
}

/// Limits where a window can be hit (and drawn) to a part of its client
/// area, in physical px from the client's top-left: a rectangle with
/// rounded corners, or the whole client area for `None`.
pub fn set_client_shape(raw_hwnd: isize, shape: Option<(i32, i32, i32, i32, i32)>) {
    let window = HWND(raw_hwnd as *mut _);
    unsafe {
        let mut outer = RECT::default();
        let mut inner = RECT::default();
        let mut origin = POINT::default();
        if GetWindowRect(window, &mut outer).is_err()
            || GetClientRect(window, &mut inner).is_err()
            || !ClientToScreen(window, &mut origin).as_bool()
        {
            return;
        }
        let left = origin.x - outer.left;
        let top = origin.y - outer.top;
        let (x, y, w, h, r) = shape.unwrap_or((0, 0, inner.right, inner.bottom, 0));
        let region = CreateRoundRectRgn(
            left + x,
            top + y,
            left + x + w + 1,
            top + y + h + 1,
            r * 2,
            r * 2,
        );
        // The system owns the region after this call.
        SetWindowRgn(window, Some(region), true);
    }
}

/// Marks a window of the shell's process as an app window of its own (the
/// Settings window): listed in the dock under its title, unlike the shell's
/// surfaces, which the window tracker leaves out.
pub fn mark_app_window(raw_hwnd: isize) {
    let window = HWND(raw_hwnd as *mut _);
    unsafe {
        let _ = SetPropW(
            window,
            APP_WINDOW_PROP,
            Some(windows::Win32::Foundation::HANDLE(std::ptr::dangling_mut())),
        );
        // A name change makes the tracker look at the window again.
        let mut title = [0u16; 256];
        let len = GetWindowTextW(window, &mut title) as usize;
        let _ = SetWindowTextW(window, windows::core::PCWSTR(title[..=len].as_ptr()));
    }
}

/// See [`mark_app_window`].
pub(crate) fn is_marked_app_window(window: HWND) -> bool {
    unsafe { !GetPropW(window, APP_WINDOW_PROP).is_invalid() }
}

const APP_WINDOW_PROP: windows::core::PCWSTR = w!("PawShell.AppWindow");

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> HWND {
        let style = (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, WS_POPUP);
        let (class, none) = (w!("STATIC"), w!(""));
        unsafe {
            CreateWindowExW(
                style.0, class, none, style.1, 0, 0, 1, 1, None, None, None, None,
            )
        }
        .unwrap()
    }

    /// What the immersive shell looks for as desktops slide by.
    #[test]
    fn ready_for_sliding_desktops() {
        let (desktop, dock, sliding) = (window(), window(), window());
        apply(desktop.0 as isize, ShellRole::Desktop);
        apply(dock.0 as isize, ShellRole::Dock);
        assert!(set_composition(dock, 0x0D, 1u32));
        ensure_shown(dock.0 as isize);
        put_under_docks(sliding.0 as usize as u64);
        ensure_shown(sliding.0 as isize);
        unsafe {
            assert!(!GetPropW(desktop, w!("DesktopWindow")).is_invalid());
            let style = GetWindowLongPtrW(sliding, GWL_EXSTYLE) as u32;
            assert_ne!(style & WS_EX_TOPMOST.0, 0);
            let mut above = GetWindow(sliding, GW_HWNDPREV);
            while let Ok(window) = above
                && window != dock
            {
                above = GetWindow(window, GW_HWNDPREV);
            }
            assert_eq!(above.ok(), Some(dock));
            for window in [desktop, dock, sliding] {
                let _ = DestroyWindow(window);
            }
        }
    }
}
