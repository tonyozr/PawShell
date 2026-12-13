//! System integration: wallpaper, launching, shell registration.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{COLOR_BACKGROUND, GetSysColor};
use windows::Win32::Storage::FileSystem::SearchPathW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

use crate::from_wide;

// Not in the Windows metadata, but exported by user32 since Windows 95.
#[link(name = "user32")]
unsafe extern "system" {
    fn SetShellWindow(hwnd: HWND) -> windows::core::BOOL;
}

/// The wallpaper Windows is configured to show, if it is an image file.
pub fn wallpaper_path() -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            Some(buf.as_mut_ptr() as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .ok()?;
    }
    let path = PathBuf::from(from_wide(&buf));
    path.is_file().then_some(path)
}

/// Solid desktop colour as 0xRRGGBB.
pub fn desktop_color() -> u32 {
    let bgr = unsafe { GetSysColor(COLOR_BACKGROUND) };
    let (r, g, b) = (bgr & 0xff, (bgr >> 8) & 0xff, (bgr >> 16) & 0xff);
    (r << 16) | (g << 8) | b
}

/// Opens a program, document, folder or URL the way Explorer would.
///
/// Runs a nested message loop: call it on a worker thread, not a UI thread.
pub fn launch(command: &str, args: &[String]) -> anyhow::Result<()> {
    // As ShellExecute's documentation asks; repeated calls are harmless.
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED
                | windows::Win32::System::Com::COINIT_DISABLE_OLE1DDE,
        );
    }
    let params = args
        .iter()
        .map(|a| {
            if a.contains(' ') && !a.starts_with('"') {
                format!("\"{a}\"")
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    // ShellExecuteEx, without its error dialogs: so a failure (a packaged
    // app that cannot start without Explorer, say) comes back to us.
    use windows::Win32::UI::Shell::{
        SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    let file = HSTRING::from(command);
    let params = HSTRING::from(params);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
        lpVerb: w!("open"),
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        lpParameters: windows::core::PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }
        .map_err(|err| anyhow::anyhow!("ShellExecuteEx({command}): {err}"))
}

/// Full path of an executable given by path or by name on `PATH`.
pub fn resolve_executable(command: &str) -> Option<PathBuf> {
    let path = Path::new(command);
    if path.is_absolute() {
        return path.exists().then(|| path.to_path_buf());
    }
    let mut buf = [0u16; 1024];
    let n = unsafe {
        SearchPathW(
            None,
            &HSTRING::from(command),
            w!(".exe"),
            Some(&mut buf),
            None,
        )
    } as usize;
    (n > 0 && n < buf.len()).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n])))
}

/// Is Explorer's taskbar up? Then we run in companion mode.
pub fn explorer_shell_running() -> bool {
    unsafe {
        let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), None) else {
            return false;
        };
        // Our own notification area (shell mode) does not count.
        let mut pid = 0u32;
        GetWindowThreadProcessId(tray, Some(&mut pid));
        pid != windows::Win32::System::Threading::GetCurrentProcessId()
    }
}

/// Takes over the duties Explorer has as the shell. Only meaningful when no
/// other shell runs (PawShell started by Winlogon instead of explorer.exe).
/// Returns whether the desktop became the shell window (false when another
/// shell, such as Explorer, already has one).
pub fn enter_shell_mode(desktop_hwnd: isize) -> bool {
    unsafe {
        let desktop = HWND(desktop_hwnd as *mut _);
        let is_shell = SetShellWindow(desktop).as_bool();
        if !is_shell {
            log::warn!("SetShellWindow failed: another shell window exists");
        }

        // Minimized windows would otherwise be parked as tiny title bars in
        // the bottom-left corner; the dock represents them instead.
        let mut metrics = MINIMIZEDMETRICS {
            cbSize: std::mem::size_of::<MINIMIZEDMETRICS>() as u32,
            ..Default::default()
        };
        let _ = SystemParametersInfoW(
            SPI_GETMINIMIZEDMETRICS,
            metrics.cbSize,
            Some(&mut metrics as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        metrics.iArrange = MINIMIZEDMETRICS_ARRANGE(ARW_HIDE);
        let _ = SystemParametersInfoW(
            SPI_SETMINIMIZEDMETRICS,
            metrics.cbSize,
            Some(&mut metrics as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );

        // Neither the menu bar nor the dock reserves space: windows may use
        // the whole screen.
        let mut work_area = RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        };
        let _ = SystemParametersInfoW(
            SPI_SETWORKAREA,
            0,
            Some(&mut work_area as *mut _ as *mut _),
            SPIF_SENDCHANGE,
        );
        is_shell
    }
}

/// Short name of the foreground window's keyboard layout ("EN", "RU").
pub fn keyboard_layout() -> Option<String> {
    use windows::Win32::Globalization::{GetLocaleInfoW, LOCALE_SISO639LANGNAME};
    use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;
    unsafe {
        let window = GetForegroundWindow();
        let thread = GetWindowThreadProcessId(window, None);
        let layout = GetKeyboardLayout(thread);
        let lang = (layout.0 as usize & 0xffff) as u32;
        let mut buf = [0u16; 16];
        let n = GetLocaleInfoW(lang, LOCALE_SISO639LANGNAME, Some(&mut buf));
        (n > 1).then(|| from_wide(&buf).to_uppercase())
    }
}

/// Switches the foreground window to the next keyboard layout.
pub fn next_keyboard_layout() {
    const INPUTLANGCHANGE_FORWARD: usize = 0x2;
    unsafe {
        let window = GetForegroundWindow();
        if !window.is_invalid() {
            let _ = PostMessageW(
                Some(window),
                WM_INPUTLANGCHANGEREQUEST,
                windows::Win32::Foundation::WPARAM(INPUTLANGCHANGE_FORWARD),
                windows::Win32::Foundation::LPARAM(0),
            );
        }
    }
}

/// The monitor (its rectangle, physical px) a full-screen app is in front
/// on: a game, a video, a browser in full screen, a presentation. The
/// taskbar steps aside for these, and so does the dock.
///
/// Like Explorer's own check: the foreground window covers its whole
/// monitor and has no title bar (a maximized window keeps its title bar,
/// and with no taskbar it covers the screen too); or the shell says a
/// Direct3D full-screen app or a presentation is running.
pub fn fullscreen_monitor() -> Option<RECT> {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows::Win32::UI::Shell::{
        QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
    };
    unsafe {
        let window = GetForegroundWindow();
        if window.0.is_null() || IsIconic(window).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut pid));
        if pid == std::process::id() {
            return None;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(window, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd") {
            return None;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return None;
        }
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let screen = info.rcMonitor;
        let exclusive = matches!(
            SHQueryUserNotificationState(),
            Ok(state) if state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE
        );
        if exclusive {
            return Some(screen);
        }
        let mut rect = RECT::default();
        GetWindowRect(window, &mut rect).ok()?;
        let covers = rect.left <= screen.left
            && rect.top <= screen.top
            && rect.right >= screen.right
            && rect.bottom >= screen.bottom;
        let style = GetWindowLongW(window, GWL_STYLE) as u32;
        let titled = style & WS_CAPTION.0 == WS_CAPTION.0;
        (covers && !titled).then_some(screen)
    }
}

/// Where the mouse pointer is (physical px, virtual screen).
pub fn cursor_position() -> Option<(i32, i32)> {
    let mut at = windows::Win32::Foundation::POINT::default();
    unsafe { GetCursorPos(&mut at).ok()? };
    Some((at.x, at.y))
}
