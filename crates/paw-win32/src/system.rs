//! System integration: wallpaper, launching, shell registration.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HWND, PROPERTYKEY, RECT};
use windows::Win32::Graphics::Gdi::{COLOR_BACKGROUND, GetSysColor};
use windows::Win32::Storage::FileSystem::SearchPathW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

use paw_core::AppId;

use crate::from_wide;

// Not in the Windows metadata, but exported by user32 since Windows 95.
#[link(name = "user32")]
unsafe extern "system" {
    fn SetShellWindow(hwnd: HWND) -> windows::core::BOOL;
}

/// A monitor, in physical px.
#[derive(Clone, Copy, Debug)]
pub struct Monitor {
    pub handle: u64,
    /// Its place, or a part of it.
    pub rect: RECT,
    pub whole: RECT,
    pub primary: bool,
}

/// The monitors, the primary first. Development aid: with
/// `PAWSHELL_DEMO_MONITORS` set the primary one is told as two, its halves.
pub fn monitors() -> Vec<Monitor> {
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
    };
    unsafe extern "system" fn each(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        list: LPARAM,
    ) -> windows::core::BOOL {
        let list = unsafe { &mut *(list.0 as *mut Vec<Monitor>) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            list.push(Monitor {
                handle: monitor.0 as u64,
                rect: info.rcMonitor,
                whole: info.rcMonitor,
                primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }
        true.into()
    }
    let mut list: Vec<Monitor> = Vec::new();
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(each), LPARAM(&raw mut list as isize)) };
    if let Some(hidden) = split_panel() {
        list.retain(|m| m.rect != hidden);
    }
    list.sort_by_key(|m| !m.primary);
    if std::env::var_os("PAWSHELL_DEMO_MONITORS").is_some()
        && let Some(first) = list.first_mut()
    {
        let middle = (first.rect.left + first.rect.right) / 2;
        let mut second = *first;
        second.primary = false;
        first.rect.right = middle;
        second.rect.left = middle;
        list.insert(1, second);
    }
    list
}

/// Where the panel is while Split Screen (experiments/split-screen) shows its
/// monitors on it: a monitor still, but nobody sees what is there. The window
/// of the split has the areas as its name, "x,y,w,h;…", and the panel begins
/// where they end.
fn split_panel() -> Option<RECT> {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowTextW};
    let mut name = [0; 400];
    let n = unsafe {
        let window = FindWindowW(windows::core::w!("PawSplitSession"), None).ok()?;
        GetWindowTextW(window, &mut name)
    };
    panel_of(&String::from_utf16_lossy(&name[..n as usize]))
}

fn panel_of(areas: &str) -> Option<RECT> {
    let (mut w, mut h) = (0, 0);
    for area in areas.split(';') {
        let numbers: Vec<i32> = area.split(',').filter_map(|n| n.parse().ok()).collect();
        if let [x, y, width, height] = numbers[..] {
            w = w.max(x.checked_add(width)?);
            h = h.max(y.checked_add(height)?);
        }
    }
    (w > 0 && h > 0).then_some(RECT {
        left: w,
        top: h,
        right: w.checked_mul(2)?,
        bottom: h.checked_mul(2)?,
    })
}

/// The middle of a window that is on the screen.
pub fn window_middle(raw: u64) -> Option<(i32, i32)> {
    let window = HWND(raw as usize as *mut _);
    let mut r = RECT::default();
    unsafe {
        if IsIconic(window).as_bool() {
            return None;
        }
        GetWindowRect(window, &mut r).ok()?;
    }
    Some(((r.left + r.right) / 2, (r.top + r.bottom) / 2))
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
    execute(command, &quoted(args), w!("open"))
}

/// Opens the property sheet of a file, and returns when it is closed: the
/// sheet may live on this thread, which has to be its own.
pub fn show_properties(path: &Path) {
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Shell::{SHOP_FILEPATH, SHObjectProperties};
    use windows::core::BOOL;
    unsafe extern "system" fn visible(window: HWND, found: LPARAM) -> BOOL {
        let shown = unsafe { IsWindowVisible(window) }.as_bool();
        if shown {
            unsafe { *(found.0 as *mut bool) = true };
        }
        (!shown).into()
    }
    /// How long the sheet may take to show.
    const PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let file = HSTRING::from(path.as_os_str());
        if !SHObjectProperties(None, SHOP_FILEPATH, &file, None).as_bool() {
            log::warn!("no properties of {}", path.display());
            return;
        }
        let since = std::time::Instant::now();
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let mut open = false;
            let _ = EnumThreadWindows(
                GetCurrentThreadId(),
                Some(visible),
                LPARAM(&raw mut open as isize),
            );
            if !open && since.elapsed() > PATIENCE {
                return;
            }
            MsgWaitForMultipleObjectsEx(None, 500, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

/// Starts a program as administrator; Windows asks the user first.
pub fn launch_elevated(command: &str, args: &[String]) -> anyhow::Result<()> {
    execute(command, &quoted(args), w!("runas"))
}

/// Starts a program with arguments as they were written for it.
pub fn run(program: &str, arguments: &str) -> anyhow::Result<()> {
    execute(program, arguments, w!("open"))
}

fn quoted(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.contains(' ') && !a.starts_with('"') {
                format!("\"{a}\"")
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn execute(command: &str, params: &str, verb: windows::core::PCWSTR) -> anyhow::Result<()> {
    let elevated = verb != w!("open");
    // As ShellExecute's documentation asks; repeated calls are harmless.
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED
                | windows::Win32::System::Com::COINIT_DISABLE_OLE1DDE,
        );
    }
    // A Store app (`shell:AppsFolder\<family>!<app>`): through the
    // activation manager. ShellExecute of it needs Explorer for some apps
    // ("Class not registered").
    if params.is_empty()
        && !elevated
        && let Some(id) = command.get(17..).filter(|id| {
            command[..17].eq_ignore_ascii_case("shell:AppsFolder\\") && id.contains('!')
        })
    {
        match activate(id, "") {
            Ok(()) => return Ok(()),
            Err(err) => log::warn!("activating {id}: {err}; trying ShellExecute"),
        }
    }
    // ShellExecuteEx, without its error dialogs: so a failure (a packaged
    // app that cannot start without Explorer, say) comes back to us.
    use windows::Win32::UI::Shell::{
        SEE_MASK_FLAG_LOG_USAGE, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
        ShellExecuteExW,
    };
    let file = HSTRING::from(command);
    let params = HSTRING::from(params);
    // Programs start in the user's folder, as from Explorer (a shortcut's
    // own folder still wins), not in ours (System32 at sign-in).
    let directory = HSTRING::from(home().to_string_lossy().as_ref());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        // Counted, as what Start starts is (see `usage`).
        fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC | SEE_MASK_FLAG_LOG_USAGE,
        lpVerb: verb,
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        lpParameters: windows::core::PCWSTR(params.as_ptr()),
        lpDirectory: windows::core::PCWSTR(directory.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }
        .map_err(|err| anyhow::Error::new(err).context(format!("ShellExecuteEx({command})")))
}

/// The user's folder (`%USERPROFILE%`).
pub fn home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\"))
}

/// Starts a Store app by its id (`<family>!<app>`).
pub(crate) fn activate(id: &str, arguments: &str) -> windows::core::Result<()> {
    use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::{
        AO_NONE, ApplicationActivationManager, IApplicationActivationManager,
    };
    unsafe {
        let manager: IApplicationActivationManager =
            CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
        manager.ActivateApplication(&HSTRING::from(id), &HSTRING::from(arguments), AO_NONE)?;
    }
    Ok(())
}

// Not in the Windows metadata; as declared in Windows' own Appx PowerShell
// module, whose Invoke-CommandInDesktopPackage uses it.
#[windows::core::interface("f158268a-d5a5-45ce-99cf-00d6c3f3fc0a")]
unsafe trait IDesktopAppXActivator: windows::core::IUnknown {
    fn activate(
        &self,
        app: windows::core::PCWSTR,
        executable: windows::core::PCWSTR,
        arguments: windows::core::PCWSTR,
        process: *mut u64,
    ) -> windows::core::HRESULT;
}

/// Starts a program of a Store app's package (its path within the package)
/// as part of the app `<family>!<app>`.
pub(crate) fn activate_program(
    app: &str,
    executable: &str,
    arguments: &str,
) -> windows::core::Result<()> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    };
    const ACTIVATOR: windows::core::GUID =
        windows::core::GUID::from_u128(0x168eb462_775f_42ae_9111_d714b2306c2e);
    let (app, executable, arguments) = (
        HSTRING::from(app),
        HSTRING::from(executable),
        HSTRING::from(arguments),
    );
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let activator: IDesktopAppXActivator =
            CoCreateInstance(&ACTIVATOR, None, CLSCTX_INPROC_SERVER)?;
        let mut process = 0;
        activator
            .activate(
                windows::core::PCWSTR(app.as_ptr()),
                windows::core::PCWSTR(executable.as_ptr()),
                windows::core::PCWSTR(arguments.as_ptr()),
                &mut process,
            )
            .ok()
    }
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

/// The monitors (physical px) with a full-screen app on top. Where the
/// active window is, it decides; on the others the topmost app window does:
/// a film goes on there while something else is worked with.
pub fn fullscreen_monitors() -> Vec<RECT> {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    let active = unsafe { GetForegroundWindow() };
    let mut found: Vec<RECT> = fullscreen_monitor().into_iter().collect();
    let all = monitors();
    if all.len() < 2 || active.0.is_null() {
        return found;
    }
    let on = |window| unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST).0 as u64 };
    let mut left: Vec<Monitor> = all;
    left.retain(|m| m.handle != on(active));
    // From the top down.
    let mut next = unsafe { GetTopWindow(None) }.ok();
    while let Some(window) = next.filter(|_| !left.is_empty()) {
        next = unsafe { GetWindow(window, GW_HWNDNEXT) }.ok();
        if !is_app_window(window) {
            continue;
        }
        let handle = on(window);
        let Some(i) = left.iter().position(|m| m.handle == handle) else {
            continue;
        };
        let covers = covers_untitled(window, &left[i].rect);
        let style = unsafe { GetWindowLongW(window, GWL_EXSTYLE) } as u32;
        if covers {
            found.push(left[i].rect);
        } else if style & WS_EX_TOPMOST.0 != 0 {
            // A small window kept above others says nothing of them.
            continue;
        }
        left.remove(i);
    }
    found
}

/// Seen, of another program, and not an overlay or a helper.
fn is_app_window(window: HWND) -> bool {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    unsafe {
        if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
            return false;
        }
        let style = GetWindowLongW(window, GWL_EXSTYLE) as u32;
        let aside = WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0;
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut pid));
        if style & aside != 0 || pid == std::process::id() {
            return false;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        cloaked == 0
    }
}

fn covers_untitled(window: HWND, screen: &RECT) -> bool {
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(window, &mut rect) }.is_err() {
        return false;
    }
    let covers = rect.left <= screen.left
        && rect.top <= screen.top
        && rect.right >= screen.right
        && rect.bottom >= screen.bottom;
    let style = unsafe { GetWindowLongW(window, GWL_STYLE) } as u32;
    covers && style & WS_CAPTION.0 != WS_CAPTION.0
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
        covers_untitled(window, &screen).then_some(screen)
    }
}

/// Whether a Direct3D app has the screen exclusively: any window raised
/// over it minimizes it.
pub fn exclusive_fullscreen() -> bool {
    use windows::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
    unsafe { SHQueryUserNotificationState() }.is_ok_and(|s| s == QUNS_RUNNING_D3D_FULL_SCREEN)
}

/// Where the mouse pointer is (physical px, virtual screen).
pub fn cursor_position() -> Option<(i32, i32)> {
    let mut at = windows::Win32::Foundation::POINT::default();
    unsafe { GetCursorPos(&mut at).ok()? };
    Some((at.x, at.y))
}

/// Where an app has the pointer to itself: a game turning the view with
/// the mouse hides the cursor and only keeps it from leaving the screen, so
/// it wanders to the edges with nobody pointing there.
pub fn pointer_held() -> Option<RECT> {
    let mut cursor = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetCursorInfo(&mut cursor) }.ok()?;
    // Hidden, or shown with no picture (`SetCursor(NULL)`); not when merely
    // suppressed (touch, a pen).
    let hidden =
        cursor.flags.0 == 0 || (cursor.flags == CURSOR_SHOWING && cursor.hCursor.is_invalid());
    if !hidden {
        return None;
    }
    // Hidden alone is not enough: typing hides it too.
    pointer_confined().or_else(fullscreen_monitor)
}

/// Where an app keeps the pointer from leaving, if one does.
pub fn pointer_confined() -> Option<RECT> {
    let (left, top, w, h) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let mut clip = RECT::default();
    let confined = unsafe { GetClipCursor(&mut clip) }.is_ok()
        && (clip.left > left || clip.top > top || clip.right < left + w || clip.bottom < top + h);
    confined.then_some(clip)
}

/// Mouse capture keeps delivering moves to the desktop even over another app.
pub fn pointer_left_desktop(desktop: isize, dock: isize) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    let mut at = windows::Win32::Foundation::POINT::default();
    unsafe {
        if GetAsyncKeyState(VK_LBUTTON.0 as i32) >= 0 || GetCursorPos(&mut at).is_err() {
            return false;
        }
        let target = WindowFromPoint(at);
        !target.0.is_null()
            && GetAncestor(target, GA_ROOT) != GetAncestor(HWND(desktop as *mut _), GA_ROOT)
            && GetAncestor(target, GA_ROOT) != HWND(dock as *mut _)
    }
}

/// The arguments to start a window's program with again, for pinning it:
/// its relaunch command when it sets one for its own program (as the
/// taskbar takes it), else those it was started with. Files and URLs among
/// them are left out: a pin starts the program, not a document.
/// (`mintty -`, a login shell, keeps its `-`.)
pub fn relaunch_args(window: u64, exe: &Path) -> Vec<String> {
    let hwnd = HWND(window as *mut _);
    let same_program = |argv: &[String]| {
        let Some(first) = argv.first() else {
            return false;
        };
        let first = Path::new(first.trim_matches('"'));
        first == exe
            || first
                .file_name()
                .zip(exe.file_name())
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
    };
    let argv = relaunch_command(hwnd)
        .map(|c| split_command_line(&c))
        .filter(|argv| same_program(argv))
        .or_else(|| {
            process_command_line(crate::process::window_pid(hwnd))
                .map(|c| split_command_line(&c))
                .filter(|argv| same_program(argv))
        })
        .unwrap_or_default();
    argv.into_iter()
        .skip(1)
        .filter(|a| !a.contains("://") && !Path::new(a).exists())
        .collect()
}

fn relaunch_command(window: HWND) -> Option<String> {
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_RelaunchCommand;
    window_property(window, &PKEY_AppUserModel_RelaunchCommand)
}

/// Whether a window asks not to be kept in the taskbar, and so the dock: what
/// it shows cannot be started by itself.
pub fn prevents_pinning(window: u64) -> bool {
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_PreventPinning;
    use windows::Win32::System::Com::StructuredStorage::PropVariantToBoolean;
    use windows::Win32::UI::Shell::PropertiesSystem::{
        IPropertyStore, SHGetPropertyStoreForWindow,
    };
    unsafe {
        SHGetPropertyStoreForWindow::<IPropertyStore>(HWND(window as *mut _))
            .and_then(|store| store.GetValue(&PKEY_AppUserModel_PreventPinning))
            .and_then(|value| PropVariantToBoolean(&value))
            .is_ok_and(|yes| yes.as_bool())
    }
}

/// The program a window says it belongs to, whichever process it is of
/// (Steam's are `steamwebhelper.exe`'s and name `steam.exe`): that of its
/// relaunch command, which counts only next to an AppUserModelID, as for the
/// taskbar. Whether there is such a program is not looked at.
pub(crate) fn marked_program(window: HWND) -> Option<PathBuf> {
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
    window_property(window, &PKEY_AppUserModel_ID)?;
    program_alone(&relaunch_command(window)?)
}

/// An app of its own whose windows are another program's.
pub struct HostedApp {
    pub app: AppId,
    pub name: Option<String>,
    /// What starts it: a program whose arguments say which app, or an Apps
    /// folder entry.
    pub program: PathBuf,
    pub icon: Option<PathBuf>,
}

/// Whether a window of `process` that `command` starts again is of another
/// app: Claude's artifacts, Chrome's web apps (`chrome_proxy.exe --app-id=…`).
/// Not when the command starts the program itself: it does so, or tells a
/// launcher to (Discord's `Update.exe --processStart Discord.exe`,
/// Sandboxie's `Start.exe`).
fn is_hosted(process: &Path, command: &[String]) -> bool {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    let own = name(process);
    let Some((launcher, args)) = command.split_first() else {
        return false;
    };
    let launcher = Path::new(launcher);
    if !launcher.is_absolute() || name(launcher).is_none_or(|n| !n.ends_with(".exe")) {
        return false;
    }
    if name(launcher) == own {
        // A browser that starts its web apps without a launcher.
        return args.iter().any(|a| crate::apps::names_app(a));
    }
    !args.is_empty() && !args.iter().any(|a| name(Path::new(a)) == own)
}

/// The app of its own a window is of, as the window tells the taskbar, when
/// its process is another app's. Such a window has a name and an icon to show
/// besides its id and command; or only the id, of an app's shortcut (Chrome's
/// web apps).
pub fn hosted_app(window: u64) -> Option<HostedApp> {
    use windows::Win32::Storage::EnhancedStorage::{
        PKEY_AppUserModel_ID, PKEY_AppUserModel_RelaunchDisplayNameResource,
        PKEY_AppUserModel_RelaunchIconResource,
    };
    let hwnd = HWND(window as *mut _);
    let id = window_property(hwnd, &PKEY_AppUserModel_ID)?;
    let Some(command) = relaunch_command(hwnd) else {
        let entry = PathBuf::from(format!("shell:AppsFolder\\{id}"));
        return Some(HostedApp {
            app: AppId::win32_app(&id),
            name: Some(crate::apps::hosted_name(&entry)?),
            program: entry,
            icon: None,
        });
    };
    let command = split_command_line(&command);
    let name = window_property(hwnd, &PKEY_AppUserModel_RelaunchDisplayNameResource)?;
    let icon = window_property(hwnd, &PKEY_AppUserModel_RelaunchIconResource)?;
    let pid = crate::process::window_pid(hwnd);
    if !is_hosted(&crate::process::image_path(pid)?, &command)
        || crate::process::app_user_model_id(pid).is_some_and(|own| own.eq_ignore_ascii_case(&id))
    {
        return None;
    }
    Some(HostedApp {
        app: AppId::win32_app(&id),
        name: Some(name).filter(|name| !name.starts_with('@')),
        program: command.into_iter().next()?.into(),
        icon: Some(icon_file(&icon)),
    })
}

/// The file of an icon resource (`C:\\app.ico,0`).
fn icon_file(resource: &str) -> PathBuf {
    match resource.rsplit_once(',') {
        Some((file, index)) if index.trim().parse::<i32>().is_ok() => file.into(),
        _ => resource.into(),
    }
}

/// The program of a command that is nothing but its path, in quotes or not
/// (Steam's has spaces and no quotes). One with arguments may be of a
/// launcher that stands for many apps: `chrome_proxy.exe --app-id=…`,
/// `Update.exe --processStart …`, Sandboxie's `Start.exe /box:…`.
fn program_alone(command: &str) -> Option<PathBuf> {
    let command = command.trim();
    let path = command
        .strip_prefix('"')
        .and_then(|c| c.strip_suffix('"'))
        .unwrap_or(command);
    let program = Path::new(path);
    // A quote, a second drive or something after the program: arguments.
    let one = !path.contains('"')
        && path.matches(':').count() == 1
        && !path.to_lowercase().contains(".exe ");
    (one && program.is_absolute()
        && program
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("exe")))
    .then(|| program.to_path_buf())
}

/// A text among the properties a window has set for the taskbar.
pub(crate) fn window_property(window: HWND, key: &PROPERTYKEY) -> Option<String> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::UI::Shell::PropertiesSystem::{
        IPropertyStore, SHGetPropertyStoreForWindow,
    };
    unsafe {
        let store = SHGetPropertyStoreForWindow::<IPropertyStore>(window).ok()?;
        let value = store.GetValue(key).ok()?;
        let text = PropVariantToStringAlloc(&value).ok()?;
        let out = text.to_string().ok();
        CoTaskMemFree(Some(text.0 as *const _));
        out.filter(|s| !s.trim().is_empty())
    }
}

/// The command line a process was started with.
pub(crate) fn process_command_line(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(
            process: HANDLE,
            class: u32,
            info: *mut u8,
            len: u32,
            returned: *mut u32,
        ) -> i32;
    }
    /// ProcessCommandLineInformation: a UNICODE_STRING and its text.
    const COMMAND_LINE: u32 = 60;
    if pid == 0 {
        return None;
    }
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        // Pointer-aligned, for the UNICODE_STRING at its start.
        let mut buffer = vec![0u64; 8192];
        let mut returned = 0u32;
        let status = NtQueryInformationProcess(
            process,
            COMMAND_LINE,
            buffer.as_mut_ptr() as *mut u8,
            (buffer.len() * 8) as u32,
            &mut returned,
        );
        let _ = CloseHandle(process);
        if status < 0 {
            return None;
        }
        // UNICODE_STRING: length in bytes (u16), capacity (u16), pointer.
        let length = *(buffer.as_ptr() as *const u16) as usize / 2;
        let text = *(buffer.as_ptr().add(1) as *const *const u16);
        if text.is_null() {
            return None;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(
            text, length,
        )))
    }
}

/// A command line split as programs see it.
pub(crate) fn split_command_line(line: &str) -> Vec<String> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::UI::Shell::CommandLineToArgvW;
    let mut count = 0;
    unsafe {
        let argv = CommandLineToArgvW(&HSTRING::from(line), &mut count);
        if argv.is_null() {
            return Vec::new();
        }
        let out = (0..count as usize)
            .filter_map(|i| (*argv.add(i)).to_string().ok())
            .collect();
        let _ = LocalFree(Some(HLOCAL(argv as *mut _)));
        out
    }
}

#[cfg(test)]
mod marked_program_tests {
    use super::*;

    #[test]
    fn a_window_may_ask_not_to_be_pinned() {
        use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_PreventPinning;
        use windows::Win32::UI::Shell::PropertiesSystem::{
            IPropertyStore, SHGetPropertyStoreForWindow,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
        };
        use windows::core::w;
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
            let (class, style) = (w!("STATIC"), WINDOW_EX_STYLE(0));
            let window = CreateWindowExW(
                style, class, None, WS_POPUP, 0, 0, 1, 1, None, None, None, None,
            )
            .unwrap();
            assert!(!super::prevents_pinning(window.0 as u64));
            let store: IPropertyStore = SHGetPropertyStoreForWindow(window).unwrap();
            let key = &PKEY_AppUserModel_PreventPinning;
            store.SetValue(key, &true.into()).unwrap();
            assert!(super::prevents_pinning(window.0 as u64));
            store.SetValue(key, &Default::default()).unwrap();
            let _ = DestroyWindow(window);
        }
    }

    #[test]
    fn a_command_without_arguments_names_the_app() {
        let steam = r"C:\Program Files (x86)\Steam\steam.exe";
        assert_eq!(program_alone(steam), Some(PathBuf::from(steam)));
        assert_eq!(
            program_alone(&format!(" \"{steam}\" ")),
            Some(PathBuf::from(steam))
        );
    }

    #[test]
    fn a_window_may_be_of_an_app_inside_another() {
        let hosted = |process: &str, command: &str| {
            is_hosted(Path::new(process), &split_command_line(command))
        };
        assert!(hosted(
            r"C:\Program Files\WindowsApps\Claude_1_x64__h\app\claude.exe",
            r#""C:\Users\me\WindowsApps\Claude_h\claude-desktop.exe" --artifact-app=a0"#,
        ));
        let chrome = r"C:\Program Files\Chrome\Application\chrome.exe";
        for program in ["chrome_proxy.exe", "chrome.exe"] {
            assert!(hosted(
                chrome,
                &format!(
                    r#""C:\Program Files\Chrome\Application\{program}" --profile-directory=Default --app-id=abc"#
                ),
            ));
        }
        let discord = r"C:\Users\me\Discord\app-1.0\Discord.exe";
        for (process, command) in [
            (
                chrome,
                r#""C:\Program Files\Chrome\Application\chrome.exe" --profile-directory=Default"#,
            ),
            (
                discord,
                r"C:\Users\me\Discord\Update.exe --processStart Discord.exe",
            ),
            (
                discord,
                r#""C:\Sandboxie\Start.exe" /box:D "C:\Users\me\Discord\app-1.0\Discord.exe""#,
            ),
            // `marked_program`'s, and nothing to go by.
            (chrome, r"C:\Other\other.exe"),
            (chrome, "other.exe --app"),
            (chrome, ""),
        ] {
            assert!(!hosted(process, command), "{command}");
        }
    }

    #[test]
    fn an_icon_resource_names_its_file() {
        assert_eq!(icon_file(r"C:\a\b.ico,0"), Path::new(r"C:\a\b.ico"));
        assert_eq!(icon_file(r"C:\a\b.exe,-12"), Path::new(r"C:\a\b.exe"));
        assert_eq!(icon_file(r"C:\a, b\c.ico"), Path::new(r"C:\a, b\c.ico"));
    }

    #[test]
    fn launchers_and_other_commands_do_not() {
        for command in [
            r#""C:\Chrome\chrome_proxy.exe" --profile-directory=Default --app-id=abc"#,
            r"C:\Discord\Update.exe --processStart Discord.exe",
            r#""C:\Sandboxie-Plus\Start.exe" /box:Discord "C:\Discord\Discord.exe""#,
            r"C:\Launcher\start.exe C:\App\app.exe",
            "steam.exe",
            "steam://open/main",
            "",
        ] {
            assert_eq!(program_alone(command), None, "{command}");
        }
    }
}

#[cfg(test)]
mod split_tests {
    use super::*;

    #[test]
    fn the_split_panel_begins_where_the_areas_end() {
        let r = panel_of("0,0,2560,1440;2560,0,2560,720;2560,720,2560,720;tear").unwrap();
        assert_eq!(
            (r.left, r.top, r.right, r.bottom),
            (5120, 1440, 10240, 2880)
        );
        assert!(panel_of("PawSplitSession").is_none());
        assert!(panel_of("2147483647,0,2147483647,5").is_none());
    }
}
