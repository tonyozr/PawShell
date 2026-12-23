//! Win32 top-level windows for X clients: the windows a taskbar would list.

use std::ffi::c_void;

use paw_win32::desktops::{self, Place};
use paw_win32::shell_role::{self, ShellRole};
use windows::Win32::Foundation::WPARAM;
use windows::Win32::Foundation::{
    CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, POINT, RECT,
};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_VISIBLE,
    DWMWA_CLOAK, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute, DwmRegisterThumbnail,
    DwmSetWindowAttribute, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, ClientToScreen, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HDC, HGDIOBJ,
    ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateBitmap, CreateRectRgn, HBITMAP, HRGN, RGN_OR, SetWindowRgn,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSORINFO, CreateIconIndirect, CreateWindowExW, DestroyIcon, DestroyWindow, GetClipCursor,
    GetCursorInfo, HICON, ICON_BIG, ICON_SMALL, ICONINFO, SM_CXICON, SM_CXSMICON, SMTO_ABORTIFHUNG,
    SendMessageTimeoutW, WM_SETICON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetCursorPos,
    GetForegroundWindow, GetSystemMetrics, GetWindow, GetWindowLongPtrW, GetWindowPlacement,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HWND_TOP,
    HWND_TOPMOST, IsIconic, IsWindow, IsWindowVisible, SM_CXPADDEDBORDER, SM_CXSIZEFRAME,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_SWAPBUTTON, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, SWP_ASYNCWINDOWPOS, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetCursorPos, SetWindowLongPtrW, SetWindowPlacement,
    SetWindowPos, ShowWindow, ShowWindowAsync, WINDOW_EX_STYLE, WINDOWPLACEMENT,
    WINDOWPLACEMENT_FLAGS, WPF_RESTORETOMAXIMIZED, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP, WS_THICKFRAME, WS_VISIBLE,
};
use windows::core::{BOOL, PWSTR};

use super::{Action, Desktops, Native, NativeWindow, Rect, look};
use crate::xsettings::Look;

/// Popups (override-redirect windows) are clicked without being activated.
unsafe extern "system" fn no_activate(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{MA_NOACTIVATE, WM_MOUSEACTIVATE};
    if message == WM_MOUSEACTIVATE {
        return windows::Win32::Foundation::LRESULT(MA_NOACTIVATE as isize);
    }
    unsafe { windows::Win32::UI::Shell::DefSubclassProc(window, message, wparam, lparam) }
}

/// PrintWindow: draw DirectComposition/DirectX content too.
const PW_RENDERFULLCONTENT: u32 = 2;
/// PrintWindow: the client area only.
const PW_CLIENTONLY: u32 = 1;

pub(super) struct Win32Windows;

/// What to call an X app: its class, or of a reverse-DNS one (Flatpak
/// style, `dev.zed.Zed`) the last part.
fn x11_app_name(class: &str) -> &str {
    match class.rsplit_once('.') {
        Some((_, last)) if !last.is_empty() && !class.contains(' ') => last,
        _ => class,
    }
}

/// The start of the AppUserModelID of X clients' windows (then their
/// WM_CLASS); PawShell's dock reads it as the taskbar does.
const X11_APP_PREFIX: &str = "PawShell.X11.";

fn hwnd(id: u64) -> HWND {
    HWND(id as usize as *mut c_void)
}

fn id_of(window: HWND) -> u64 {
    window.0 as usize as u64
}

fn rect_of(r: RECT) -> Rect {
    Rect {
        x: r.left,
        y: r.top,
        w: (r.right - r.left).max(0) as u32,
        h: (r.bottom - r.top).max(0) as u32,
    }
}

/// The window's full rectangle and its visible frame (without the
/// invisible resize borders of Windows 10 and later).
fn bounds(window: HWND) -> Option<(RECT, RECT)> {
    let mut full = RECT::default();
    unsafe { GetWindowRect(window, &mut full) }.ok()?;
    let mut visible = RECT::default();
    let ok = unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut visible as *mut RECT as *mut c_void,
            size_of::<RECT>() as u32,
        )
    };
    if ok.is_err() || visible.right <= visible.left {
        visible = full;
    }
    Some((full, visible))
}

/// The taskbar's rules: visible, unowned, not a tool window; and where the
/// compositor has a window that passes them.
fn app_window(window: HWND) -> Option<Place> {
    let listed = unsafe {
        if !IsWindowVisible(window).as_bool() || GetAncestor(window, GA_ROOT) != window {
            return None;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(window, GWL_EXSTYLE) as u32);
        let app_window = ex.contains(WS_EX_APPWINDOW);
        if (ex.contains(WS_EX_TOOLWINDOW) || ex.contains(WS_EX_NOACTIVATE)) && !app_window {
            return None;
        }
        let owner = GetWindow(window, GW_OWNER).unwrap_or_default();
        if !owner.is_invalid() && !app_window {
            return None;
        }
        GetWindowTextLengthW(window) > 0
    };
    listed.then(|| desktops::place(id_of(window)))
}

fn title(window: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(window, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// The program's file name without `.exe`.
fn app_name(pid: u32) -> String {
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return String::new();
    };
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    let _ = unsafe { CloseHandle(process) };
    if ok.is_err() {
        return String::new();
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    let file = path.rsplit(['\\', '/']).next().unwrap_or_default();
    file.strip_suffix(".exe")
        .or_else(|| file.strip_suffix(".EXE"))
        .unwrap_or(file)
        .to_string()
}

/// The windows minimized to show the desktop, bottom to top.
static PUT_AWAY: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

/// Minimized windows of other desktops that are to be shown again. Windows
/// takes the user to the desktop of a window that is restored, activated or
/// not: these wait until the user goes there.
static LATER: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

/// Shows those that waited for the desktop shown now.
fn show_waiting() {
    let mut later = LATER.lock().unwrap_or_else(|e| e.into_inner());
    if later.is_empty() {
        return;
    }
    let now = desktops::read();
    later.retain(|&id| {
        let window = hwnd(id);
        if !unsafe { IsWindow(Some(window)) }.as_bool() {
            return false;
        }
        // None: put on every desktop meanwhile.
        let here = now.of_window(id).is_none_or(|d| d == now.current);
        if here && unsafe { IsIconic(window) }.as_bool() {
            let _ = unsafe { ShowWindowAsync(window, SW_SHOWNOACTIVATE) };
        }
        !here
    });
}

/// Of each window last seen on the screen: its place to be restored to,
/// and its visible frame then.
static SEEN: std::sync::Mutex<std::collections::BTreeMap<isize, (RECT, RECT)>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Where a minimized window's visible frame comes back: where it was last
/// seen if it has not been moved since. Its place to be restored to is the
/// whole window, with the invisible resize borders, which would be larger
/// than what then shows.
fn restored(window: HWND, normal: RECT, flags: WINDOWPLACEMENT_FLAGS) -> RECT {
    let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&(was, visible)) = seen.get(&(window.0 as isize))
        && (was == normal || flags.contains(WPF_RESTORETOMAXIMIZED))
    {
        return visible;
    }
    let style = unsafe { GetWindowLongPtrW(window, GWL_STYLE) } as u32;
    if style & WS_THICKFRAME.0 == 0 {
        return normal;
    }
    // Windows 10 and later draw no frame left, right and below.
    let dpi = unsafe { GetDpiForWindow(window) };
    let metric = |m| unsafe { GetSystemMetricsForDpi(m, dpi) };
    let border = metric(SM_CXSIZEFRAME) + metric(SM_CXPADDEDBORDER);
    RECT {
        left: normal.left + border,
        right: (normal.right - border).max(normal.left + border),
        bottom: normal.bottom - border,
        ..normal
    }
}

/// Changes where a minimized window comes back; it stays minimized. Moving
/// the window itself would only move what is parked off screen.
fn place_minimized(window: HWND, [x, y]: [Option<i32>; 2], [w, h]: [Option<u32>; 2]) {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    if unsafe { GetWindowPlacement(window, &mut placement) }.is_err() {
        return;
    }
    let normal = placement.rcNormalPosition;
    let was = restored(window, normal, placement.flags);
    let (left, top) = (x.unwrap_or(was.left), y.unwrap_or(was.top));
    let to = RECT {
        left,
        top,
        right: left + w.map_or(was.right - was.left, |w| w as i32),
        bottom: top + h.map_or(was.bottom - was.top, |h| h as i32),
    };
    placement.rcNormalPosition = if placement.flags.contains(WPF_RESTORETOMAXIMIZED) {
        // It comes back maximized on the monitor its normal place is on:
        // that keeps its size, and goes within.
        let (w, h) = (normal.right - normal.left, normal.bottom - normal.top);
        let left = (normal.left + to.left - was.left).min(to.right - w);
        let top = (normal.top + to.top - was.top).min(to.bottom - h);
        let (left, top) = (left.max(to.left), top.max(to.top));
        RECT {
            left,
            top,
            right: left + w,
            bottom: top + h,
        }
    } else {
        RECT {
            left: normal.left + to.left - was.left,
            top: normal.top + to.top - was.top,
            right: normal.right + to.right - was.right,
            bottom: normal.bottom + to.bottom - was.bottom,
        }
    };
    placement.showCmd = SW_SHOWMINNOACTIVE.0 as u32;
    if unsafe { SetWindowPlacement(window, &placement) }.is_ok()
        && unsafe { GetWindowPlacement(window, &mut placement) }.is_ok()
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        seen.insert(window.0 as isize, (placement.rcNormalPosition, to));
    }
}

fn describe(window: HWND) -> Option<NativeWindow> {
    let minimized = unsafe { IsIconic(window) }.as_bool();
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(window, &mut placement) }.ok()?;
    let normal = placement.rcNormalPosition;
    let rect = if minimized {
        // Parked far off screen: the place it comes back to instead.
        rect_of(restored(window, normal, placement.flags))
    } else {
        let visible = bounds(window)?.1;
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.insert(window.0 as isize, (normal, visible)).is_none() {
            // A new one: those closed are forgotten.
            seen.retain(|&w, _| unsafe { IsWindow(Some(HWND(w as *mut c_void))) }.as_bool());
        }
        rect_of(visible)
    };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    Some(NativeWindow {
        id: id_of(window),
        title: title(window),
        app: app_name(pid),
        pid,
        rect,
        minimized,
        takes_focus: unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32 & WS_EX_NOACTIVATE.0
            == 0,
        own: pid == std::process::id(),
    })
}

unsafe extern "system" fn collect(window: HWND, list: LPARAM) -> BOOL {
    let list = unsafe { &mut *(list.0 as *mut Vec<(HWND, Place)>) };
    if let Some(place) = app_window(window) {
        list.push((window, place));
    }
    BOOL(1)
}

/// The app windows there.
fn windows_at(place: Place) -> Vec<NativeWindow> {
    let mut list: Vec<(HWND, Place)> = Vec::new();
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&mut list as *mut _ as isize)) };
    // EnumWindows goes top to bottom; X stacks bottom to top.
    (list.into_iter().rev())
        .filter(|&(_, at)| at == place)
        .filter_map(|(window, _)| describe(window))
        .collect()
}

/// A 32-bit top-down DIB selected into a memory DC; freed on drop.
struct Canvas {
    dc: HDC,
    bitmap: HGDIOBJ,
    old: HGDIOBJ,
    bits: *mut u8,
    w: u32,
    h: u32,
}

impl Canvas {
    fn new(w: u32, h: u32) -> Option<Canvas> {
        if w == 0 || h == 0 {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(dc);
                return None;
            };
            let old = SelectObject(dc, bitmap.into());
            Some(Canvas {
                dc,
                bitmap: bitmap.into(),
                old,
                bits: bits as *mut u8,
                w,
                h,
            })
        }
    }

    /// `rect` of the canvas (may stick out: black there), as BGRX rows.
    fn crop(&self, rect: Rect) -> Vec<u8> {
        let _ = unsafe { GdiFlush() };
        let mut out = vec![0u8; rect.w as usize * rect.h as usize * 4];
        // SAFETY: the DIB holds w*h 32-bit pixels while the canvas lives.
        let src =
            unsafe { std::slice::from_raw_parts(self.bits, self.w as usize * self.h as usize * 4) };
        for row in 0..rect.h as i32 {
            let sy = rect.y + row;
            if sy < 0 || sy >= self.h as i32 {
                continue;
            }
            let x0 = rect.x.max(0);
            let x1 = (rect.x + rect.w as i32).min(self.w as i32);
            if x1 <= x0 {
                continue;
            }
            let from = (sy as usize * self.w as usize + x0 as usize) * 4;
            let to = (row as usize * rect.w as usize + (x0 - rect.x) as usize) * 4;
            let n = (x1 - x0) as usize * 4;
            out[to..to + n].copy_from_slice(&src[from..from + n]);
        }
        out
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.dc);
        }
    }
}

/// What a minimized window showed last, `w` x `h`. It draws nothing itself
/// then, but the compositor keeps its picture for taskbars: that is put into
/// a window of ours nobody sees, which can be read.
fn capture_minimized(source: HWND, w: u32, h: u32) -> Option<Canvas> {
    let canvas = Canvas::new(w, h)?;
    unsafe {
        let host = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            windows::core::w!("STATIC"),
            None,
            WS_POPUP,
            0,
            0,
            w as i32,
            h as i32,
            None,
            None,
            None,
            None,
        )
        .ok()?;
        let picture = || -> windows::core::Result<bool> {
            // Before it is shown.
            let cloak = BOOL(1);
            let size = size_of::<BOOL>() as u32;
            DwmSetWindowAttribute(host, DWMWA_CLOAK, (&raw const cloak).cast(), size)?;
            let _ = ShowWindow(host, SW_SHOWNOACTIVATE);
            let thumbnail = DwmRegisterThumbnail(host, source)?;
            let all = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
                rcDestination: RECT {
                    left: 0,
                    top: 0,
                    right: w as i32,
                    bottom: h as i32,
                },
                opacity: 255,
                fVisible: true.into(),
                ..Default::default()
            };
            let printed = DwmUpdateThumbnailProperties(thumbnail, &all).map(|_| {
                PrintWindow(host, canvas.dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool()
            });
            let _ = DwmUnregisterThumbnail(thumbnail);
            printed
        }();
        let _ = DestroyWindow(host);
        picture.ok()?.then_some(canvas)
    }
}

/// An icon from ARGB pixels (alpha as given).
fn make_icon(w: u32, h: u32, argb: &[u32]) -> Option<HICON> {
    let canvas = Canvas::new(w, h)?;
    // The canvas is BGRA rows, top to bottom: ARGB little-endian is that.
    unsafe {
        std::ptr::copy_nonoverlapping(argb.as_ptr(), canvas.bits as *mut u32, argb.len());
    }
    let mask = unsafe { CreateBitmap(w as i32, h as i32, 1, 1, None) };
    let info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask,
        hbmColor: HBITMAP(canvas.bitmap.0),
    };
    let icon = unsafe { CreateIconIndirect(&info) }.ok();
    let _ = unsafe { DeleteObject(HGDIOBJ(mask.0)) };
    icon
}

/// Where an app has the pointer to itself: a game turning the view with
/// the mouse hides the cursor and only keeps it from leaving the screen, so
/// it wanders to the edges with nobody pointing there.
fn pointer_held(screen: Rect) -> Option<RECT> {
    let mut cursor = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetCursorInfo(&mut cursor) }.ok()?;
    // Not when merely suppressed (touch, a pen).
    if cursor.flags.0 != 0 {
        return None;
    }
    let mut clip = RECT::default();
    let confined = unsafe { GetClipCursor(&mut clip) }.is_ok()
        && (clip.left > screen.x
            || clip.top > screen.y
            || clip.right < screen.x + screen.w as i32
            || clip.bottom < screen.y + screen.h as i32);
    // Hidden alone is not enough: typing hides it too.
    if confined {
        Some(clip)
    } else {
        paw_win32::system::fullscreen_monitor()
    }
}

/// The pointer as X clients are told it: `at`, in the middle of where an app
/// holds it, or where it `last` was when Windows does not say.
fn pointer_told(at: Option<(i32, i32)>, held: Option<RECT>, last: (i32, i32)) -> (i32, i32) {
    match (at, held) {
        (None, _) => last,
        (Some(_), Some(r)) => ((r.left + r.right) / 2, (r.top + r.bottom) / 2),
        (Some(at), None) => at,
    }
}

impl Native for Win32Windows {
    fn screen(&self) -> Rect {
        unsafe {
            Rect {
                x: GetSystemMetrics(SM_XVIRTUALSCREEN),
                y: GetSystemMetrics(SM_YVIRTUALSCREEN),
                w: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as u32,
                h: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as u32,
            }
        }
    }

    fn monitors(&self) -> Vec<Rect> {
        let list = paw_win32::system::monitors();
        if list.is_empty() {
            return vec![self.screen()];
        }
        list.into_iter().map(|m| rect_of(m.rect)).collect()
    }

    fn desktops(&self) -> Option<Desktops> {
        let all = desktops::read();
        Some(Desktops {
            current: all.current as u32,
            names: all.names,
            // Windows has one set of desktops for all monitors.
            own: None,
        })
    }

    fn desktop_of(&self, id: u64) -> Option<u32> {
        desktops::read().of_window(id).map(|n| n as u32)
    }

    fn switch_desktop(&self, index: u32) {
        desktops::switch_to(index as usize);
    }

    fn set_desktop_count(&self, count: u32) {
        desktops::set_count(count as usize);
    }

    fn removes_any_desktop(&self) -> bool {
        true
    }

    fn remove_desktop(&self, index: u32) {
        desktops::remove_desktop(index as usize);
    }

    fn moves_windows(&self) -> bool {
        desktops::moves_windows()
    }

    fn move_to_desktop(&self, id: u64, index: u32) {
        desktops::move_window(id, index as usize);
    }

    fn watch_desktops(&self, changed: Box<dyn Fn() + Send + Sync>) {
        desktops::watch(move || {
            show_waiting();
            changed();
            true
        });
    }

    fn showing_desktop(&self) -> Option<bool> {
        let put_away = PUT_AWAY.lock().unwrap_or_else(|e| e.into_inner());
        let windows = self.windows();
        Some(
            windows.iter().all(|w| w.minimized) && windows.iter().any(|w| put_away.contains(&w.id)),
        )
    }

    /// Windows' own way (Win+D) is Explorer's, and there may be none.
    fn show_desktop(&self, show: bool) {
        let mut put_away = PUT_AWAY.lock().unwrap_or_else(|e| e.into_inner());
        let windows = self.windows();
        if show {
            let shown: Vec<u64> = (windows.iter().filter(|w| !w.minimized))
                .map(|w| w.id)
                .collect();
            if shown.is_empty() {
                return;
            }
            // Those of other desktops stay to be brought back there.
            put_away.retain(|&id| desktops::place(id) == Place::Elsewhere);
            // The top one last: each that goes activates the next.
            for &id in &shown {
                paw_win32::set_minimized(id, true);
            }
            put_away.extend(shown);
        } else {
            let here = |id: &u64| windows.iter().any(|w| w.id == *id);
            let back: Vec<u64> = put_away.extract_if(.., |id| here(id)).collect();
            for &id in &back {
                paw_win32::set_minimized(id, false);
            }
            if let Some(&top) = back.last() {
                paw_win32::present_window(top);
            }
        }
    }

    fn windows(&self) -> Vec<NativeWindow> {
        windows_at(Place::Here)
    }

    fn elsewhere(&self) -> Vec<NativeWindow> {
        windows_at(Place::Elsewhere)
    }

    fn backdrops(&self) -> Vec<u64> {
        shell_role::windows_in(ShellRole::Desktop)
    }

    fn docks(&self) -> Vec<u64> {
        shell_role::windows_in(ShellRole::Dock)
    }

    fn put_under_docks(&self, handle: u64) {
        shell_role::put_under_docks(handle);
    }

    fn window(&self, id: u64) -> Option<NativeWindow> {
        let window = hwnd(id);
        let listed = app_window(window).is_some_and(|place| place != Place::Hidden);
        (listed || self.backdrops().contains(&id) || self.docks().contains(&id))
            .then(|| describe(window))?
    }

    fn focused(&self) -> Option<u64> {
        let window = unsafe { GetForegroundWindow() };
        (!window.is_invalid()).then(|| id_of(window))
    }

    fn pointer(&self) -> (i32, i32) {
        static LAST: std::sync::Mutex<(i32, i32)> = std::sync::Mutex::new((0, 0));
        let held = pointer_held(self.screen());
        let mut p = POINT::default();
        // Refused while another desktop has the input (a UAC prompt, the
        // lock screen).
        let at = unsafe { GetCursorPos(&mut p) }.ok().map(|_| (p.x, p.y));
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        *last = pointer_told(at, held, *last);
        *last
    }

    fn buttons(&self) -> u16 {
        // These tell the physical buttons, X the logical ones.
        let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
        let (first, third) = if swapped {
            (VK_RBUTTON, VK_LBUTTON)
        } else {
            (VK_LBUTTON, VK_RBUTTON)
        };
        [(first, 0x100), (VK_MBUTTON, 0x200), (third, 0x400)]
            .into_iter()
            .filter(|(key, _)| unsafe { GetAsyncKeyState(key.0.into()) } < 0)
            .fold(0, |held, (_, mask)| held | mask)
    }

    fn warp_pointer(&self, x: i32, y: i32) {
        let _ = unsafe { SetCursorPos(x, y) };
    }

    fn capture(&self, window: Option<u64>, rect: Rect) -> Option<Vec<u8>> {
        match window {
            None => {
                let canvas = Canvas::new(rect.w, rect.h)?;
                unsafe {
                    let screen = GetDC(None);
                    let ok = BitBlt(
                        canvas.dc,
                        0,
                        0,
                        rect.w as i32,
                        rect.h as i32,
                        Some(screen),
                        rect.x,
                        rect.y,
                        SRCCOPY | CAPTUREBLT,
                    );
                    ReleaseDC(None, screen);
                    ok.ok()?;
                }
                Some(canvas.crop(Rect { x: 0, y: 0, ..rect }))
            }
            Some(id) => {
                let window = hwnd(id);
                if unsafe { IsIconic(window) }.as_bool() {
                    let shown = describe(window)?.rect;
                    return Some(capture_minimized(window, shown.w, shown.h)?.crop(rect));
                }
                let (full, visible) = bounds(window)?;
                let full_rect = rect_of(full);
                let canvas = Canvas::new(full_rect.w, full_rect.h)?;
                // Drawn by the window itself: covered windows come out whole.
                if !unsafe {
                    PrintWindow(window, canvas.dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT))
                }
                .as_bool()
                {
                    return None;
                }
                Some(canvas.crop(Rect {
                    x: visible.left - full.left + rect.x,
                    y: visible.top - full.top + rect.y,
                    ..rect
                }))
            }
        }
    }

    fn capture_own(&self, handle: u64, rect: Rect) -> Option<Vec<u8>> {
        let window = hwnd(handle);
        let mut client = RECT::default();
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut client) }
            .ok()?;
        let canvas = Canvas::new(client.right.max(1) as u32, client.bottom.max(1) as u32)?;
        let flags = PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT | PW_CLIENTONLY);
        if !unsafe { PrintWindow(window, canvas.dc, flags) }.as_bool() {
            return None;
        }
        Some(canvas.crop(rect))
    }

    fn place_own(&self, handle: u64, x: i32, y: i32) {
        let window = hwnd(handle);
        // Frameless: the window is its client area.
        let mut origin = POINT::default();
        let _ = unsafe { ClientToScreen(window, &mut origin) };
        let Some((full, _)) = bounds(window) else {
            return;
        };
        let (dx, dy) = (origin.x - full.left, origin.y - full.top);
        let _ = unsafe {
            SetWindowPos(
                window,
                None,
                x - dx,
                y - dy,
                0,
                0,
                // Not waiting for the window's thread.
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            )
        };
    }

    fn stack_own(&self, handle: u64, under: Option<u64>) {
        // Under a window that is not topmost, it is not topmost either.
        let after = under.map_or(HWND_TOPMOST, hwnd);
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
        let _ = unsafe { SetWindowPos(hwnd(handle), Some(after), 0, 0, 0, 0, flags) };
    }

    fn own_popup(&self, handle: u64, rect: Rect, _dock: bool) {
        let window = hwnd(handle);
        unsafe {
            // A plain popup: no frame, so no smallest size either.
            let style = GetWindowLongPtrW(window, GWL_STYLE) as u32;
            let popup = (style & WS_VISIBLE.0) | WS_POPUP.0;
            SetWindowLongPtrW(window, GWL_STYLE, popup as isize);
            // Never the active window: a menu clicked so took the focus
            // from its own window, and Chrome closed it. GPUI answers
            // WM_MOUSEACTIVATE with "activate", so that is answered first.
            let ex = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
            SetWindowLongPtrW(window, GWL_EXSTYLE, (ex | WS_EX_NOACTIVATE.0) as isize);
            let _ = windows::Win32::UI::Shell::SetWindowSubclass(window, Some(no_activate), 1, 0);
            let _ = SetWindowPos(
                window,
                None,
                rect.x,
                rect.y,
                rect.w as i32,
                rect.h as i32,
                SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        }
    }

    fn shape_own(&self, handle: u64, bounding: Option<&[Rect]>, _input: Option<&[Rect]>) {
        // Windows has no input-only shape: a window region clips clicks
        // and the picture both. It is the bounding region, inside which
        // GPUI draws the same, so the picture is not changed by it; an
        // input region alone (an empty one, clicks through) is not told.
        let window = hwnd(handle);
        unsafe {
            let Some(rects) = bounding else {
                let _ = SetWindowRgn(window, None, true);
                return;
            };
            // The region is in the window's own pixels, frame included:
            // what is above the client area (the title bar) is kept, the
            // client area takes the shape.
            let mut frame = RECT::default();
            let _ = GetWindowRect(window, &mut frame);
            let mut client = POINT::default();
            let _ = ClientToScreen(window, &mut client);
            let (cx, cy) = (client.x - frame.left, client.y - frame.top);
            let scale = GetDpiForWindow(window).max(96) as f32 / 96.;
            let px = |v: i32| (v as f32 * scale).round() as i32;
            let region: HRGN = CreateRectRgn(0, 0, frame.right - frame.left, cy);
            for r in rects {
                let (x, y) = (cx + px(r.x), cy + px(r.y));
                let part = CreateRectRgn(x, y, x + px(r.w as i32), y + px(r.h as i32));
                let _ = CombineRgn(Some(region), Some(region), Some(part), RGN_OR);
                let _ = DeleteObject(part.into());
            }
            // The system owns the region from here on.
            let _ = SetWindowRgn(window, Some(region), true);
        }
    }

    fn set_own_icon(&self, handle: u64, icons: &[(u32, u32, Vec<u32>)]) {
        let window = hwnd(handle);
        // The size nearest each slot: small (title bar), big (Alt+Tab).
        let small = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as u32;
        let big = unsafe { GetSystemMetrics(SM_CXICON) }.max(32) as u32;
        for (slot, want) in [(ICON_SMALL, small), (ICON_BIG, big)] {
            let Some((w, h, pixels)) = icons
                .iter()
                .filter(|(w, h, p)| *w > 0 && *h > 0 && p.len() == (*w * *h) as usize)
                .min_by_key(|(w, ..)| (*w as i64 - want as i64).abs() * 2 + (*w < want) as i64)
            else {
                return;
            };
            let Some(icon) = make_icon(*w, *h, pixels) else {
                continue;
            };
            let mut old = 0usize;
            let sent = unsafe {
                SendMessageTimeoutW(
                    window,
                    WM_SETICON,
                    WPARAM(slot as usize),
                    LPARAM(icon.0 as isize),
                    SMTO_ABORTIFHUNG,
                    500,
                    Some(&mut old),
                )
            };
            if sent.0 != 0 && old != 0 {
                let _ = unsafe { DestroyIcon(HICON(old as *mut c_void)) };
            }
        }
    }

    fn mark_own(&self, handle: u64, class: &str) {
        use windows::Win32::Storage::EnhancedStorage::{
            PKEY_AppUserModel_ID, PKEY_AppUserModel_PreventPinning,
            PKEY_AppUserModel_RelaunchDisplayNameResource,
        };
        use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemAlloc};
        use windows::Win32::System::Variant::{VT_BOOL, VT_LPWSTR};
        use windows::Win32::UI::Accessibility::NotifyWinEvent;
        use windows::Win32::UI::Shell::PropertiesSystem::{
            IPropertyStore, SHGetPropertyStoreForWindow,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            CHILDID_SELF, EVENT_OBJECT_NAMECHANGE, OBJID_WINDOW,
        };
        let window = hwnd(handle);
        // An app of its own for the taskbar (and the shell's dock): its
        // own button, with the icon the window has.
        let id: String = class
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .take(100)
            .collect();
        // A PROPVARIANT owns its string (CoTaskMem; PropVariantClear frees it).
        let text = |text: &str| -> Option<PROPVARIANT> {
            let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
            let mut value = PROPVARIANT::default();
            unsafe {
                let buffer = CoTaskMemAlloc(wide.len() * 2) as *mut u16;
                if buffer.is_null() {
                    return None;
                }
                std::ptr::copy_nonoverlapping(wide.as_ptr(), buffer, wide.len());
                let inner = &mut *value.Anonymous.Anonymous;
                inner.vt = VT_LPWSTR;
                inner.Anonymous.pwszVal = windows::core::PWSTR(buffer);
            }
            Some(value)
        };
        let mut yes = PROPVARIANT::default();
        unsafe {
            let inner = &mut *yes.Anonymous.Anonymous;
            inner.vt = VT_BOOL;
            inner.Anonymous.boolVal = windows::Win32::Foundation::VARIANT_TRUE;
        }
        unsafe {
            // Client threads have no COM yet; the UI thread has it already.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let Ok(store) = SHGetPropertyStoreForWindow::<IPropertyStore>(window) else {
                return;
            };
            let values = [
                // Nothing to relaunch it with: not pinnable.
                (PKEY_AppUserModel_PreventPinning, Some(yes)),
                (
                    PKEY_AppUserModel_RelaunchDisplayNameResource,
                    text(x11_app_name(class)),
                ),
                (PKEY_AppUserModel_ID, text(&format!("{X11_APP_PREFIX}{id}"))),
            ];
            for (key, value) in values {
                if let Some(mut value) = value {
                    if let Err(err) = store.SetValue(&key, &value) {
                        log::debug!("window property: {err}");
                    }
                    let _ = PropVariantClear(&mut value);
                }
            }
            let _ = store.Commit();
            // The shell's tracker looks at the window again.
            NotifyWinEvent(
                EVENT_OBJECT_NAMECHANGE,
                window,
                OBJID_WINDOW.0,
                CHILDID_SELF as i32,
            );
        }
    }

    fn look(&self) -> Look {
        look::current()
    }

    fn watch_look(&self, changed: Box<dyn Fn() + Send + Sync>) {
        look::watch(changed);
    }

    fn clipboard_text(&self) -> Option<String> {
        unsafe {
            IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).ok()?;
            OpenClipboard(None).ok()?;
            let text = (|| {
                let data = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
                let memory = HGLOBAL(data.0);
                let p = GlobalLock(memory) as *const u16;
                if p.is_null() {
                    return None;
                }
                let mut len = 0;
                while *p.add(len) != 0 {
                    len += 1;
                }
                let text = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
                let _ = GlobalUnlock(memory);
                Some(text)
            })();
            let _ = CloseClipboard();
            text
        }
    }

    fn set_clipboard_text(&self, text: &str) {
        let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        unsafe {
            if OpenClipboard(None).is_err() {
                return;
            }
            let _ = EmptyClipboard();
            if let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) {
                let p = GlobalLock(memory) as *mut u16;
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
                    let _ = GlobalUnlock(memory);
                    // The clipboard owns it now, unless it refused.
                    if SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(memory.0))).is_err() {
                        let _ = GlobalFree(Some(memory));
                    }
                } else {
                    let _ = GlobalFree(Some(memory));
                }
            }
            let _ = CloseClipboard();
        }
    }

    fn act(&self, id: u64, action: Action) {
        let window = hwnd(id);
        if !unsafe { IsWindow(Some(window)) }.as_bool() {
            return;
        }
        unsafe {
            match action {
                Action::Configure { x, y, w, h } if IsIconic(window).as_bool() => {
                    place_minimized(window, [x, y], [w, h]);
                }
                Action::Configure { x, y, w, h } => {
                    let Some((full, visible)) = bounds(window) else {
                        return;
                    };
                    // The visible frame goes where asked; the invisible
                    // borders around it follow.
                    let (left, top) = (visible.left - full.left, visible.top - full.top);
                    let (right, bottom) =
                        (full.right - visible.right, full.bottom - visible.bottom);
                    let mut flags = SWP_NOZORDER | SWP_NOACTIVATE;
                    if x.is_none() && y.is_none() {
                        flags |= SWP_NOMOVE;
                    }
                    if w.is_none() && h.is_none() {
                        flags |= SWP_NOSIZE;
                    }
                    let vw = w.map_or(visible.right - visible.left, |w| w as i32);
                    let vh = h.map_or(visible.bottom - visible.top, |h| h as i32);
                    let _ = SetWindowPos(
                        window,
                        None,
                        x.unwrap_or(visible.left) - left,
                        y.unwrap_or(visible.top) - top,
                        vw + left + right,
                        vh + top + bottom,
                        flags,
                    );
                }
                Action::Raise => {
                    let _ = SetWindowPos(
                        window,
                        Some(HWND_TOP),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                Action::Show if desktops::place(id) == Place::Elsewhere => {
                    let mut later = LATER.lock().unwrap_or_else(|e| e.into_inner());
                    if IsIconic(window).as_bool() && !later.contains(&id) {
                        later.push(id);
                    }
                }
                Action::Show => paw_win32::set_minimized(id, false),
                Action::Minimize => {
                    let mut later = LATER.lock().unwrap_or_else(|e| e.into_inner());
                    later.retain(|&w| w != id);
                    drop(later);
                    paw_win32::set_minimized(id, true)
                }
                Action::Focus => {
                    paw_win32::present_window(id);
                }
            }
        }
    }
}

#[cfg(test)]
mod name_tests {
    #[test]
    fn pointer_told_to_clients() {
        use super::{RECT, pointer_told};
        let held = RECT {
            left: 1,
            top: 1,
            right: 5119,
            bottom: 1439,
        };
        assert_eq!(pointer_told(Some((1, 700)), None, (9, 9)), (1, 700));
        assert_eq!(
            pointer_told(Some((1, 700)), Some(held), (9, 9)),
            (2560, 720)
        );
        assert_eq!(pointer_told(None, None, (9, 9)), (9, 9));
    }

    /// A minimized window given another place comes back there, and one
    /// that was maximized, maximized on that monitor.
    #[test]
    fn a_minimized_window_is_moved() {
        use super::*;
        use windows::Win32::UI::WindowsAndMessaging::{
            IsZoomed, SW_MAXIMIZE, SW_RESTORE, WS_OVERLAPPEDWINDOW,
        };
        let monitors = Win32Windows.monitors();
        let first = monitors[0];
        let other = *monitors.last().unwrap();
        let window = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                windows::core::w!("STATIC"),
                None,
                WS_OVERLAPPEDWINDOW,
                first.x + 100,
                first.y + 100,
                500,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        // Not seen on the screen.
        let cloak = BOOL(1);
        let size = size_of::<BOOL>() as u32;
        unsafe { DwmSetWindowAttribute(window, DWMWA_CLOAK, (&raw const cloak).cast(), size) }
            .unwrap();
        let show = |how| {
            let _ = unsafe { ShowWindow(window, how) };
        };
        let place = || rect_of(bounds(window).unwrap().1);
        let told = || describe(window).unwrap().rect;
        let configure = |to: Rect, sized: bool| {
            let action = Action::Configure {
                x: Some(to.x),
                y: Some(to.y),
                w: sized.then_some(to.w),
                h: sized.then_some(to.h),
            };
            Win32Windows.act(id_of(window), action);
            assert!(unsafe { IsIconic(window) }.as_bool(), "stays minimized");
        };

        show(SW_SHOWNOACTIVATE);
        let was = told();
        show(SW_SHOWMINNOACTIVE);
        let to = Rect {
            x: other.x + 160,
            y: other.y + 140,
            ..was
        };
        configure(to, false);
        assert_eq!(told(), to);
        show(SW_SHOWNOACTIVATE);
        assert_eq!(place(), to);

        show(SW_SHOWMINNOACTIVE);
        let to = Rect {
            x: first.x + 120,
            y: first.y + 130,
            w: was.w + 40,
            h: was.h - 30,
        };
        configure(to, true);
        show(SW_SHOWNOACTIVATE);
        assert_eq!(place(), to);

        show(SW_MAXIMIZE);
        let was = told();
        show(SW_SHOWMINNOACTIVE);
        let to = Rect {
            x: was.x + other.x - first.x,
            y: was.y + other.y - first.y,
            ..was
        };
        configure(to, false);
        assert_eq!(told(), to);
        show(SW_RESTORE);
        assert!(unsafe { IsZoomed(window) }.as_bool(), "maximized again");
        let back = place();
        assert!(other.contains(back.x + back.w as i32 / 2, back.y + back.h as i32 / 2));
        let _ = unsafe { DestroyWindow(window) };
    }

    #[test]
    fn app_names() {
        assert_eq!(super::x11_app_name("dev.zed.Zed"), "Zed");
        assert_eq!(super::x11_app_name("org.gnome.TextEditor"), "TextEditor");
        assert_eq!(super::x11_app_name("Grab"), "Grab");
        assert_eq!(super::x11_app_name("Firefox"), "Firefox");
    }
}
