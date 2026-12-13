//! The Windows desktop background (watched by [`crate::appearance`]).
//!
//! Windows keeps it in `HKCU\Control Panel\Desktop` (`WallPaper`,
//! `WallpaperStyle`, `TileWallpaper`) and the solid colour in
//! `HKCU\Control Panel\Colors`. Whatever changes it (Settings,
//! `SystemParametersInfo`, apps such as WinDynamicDesktop, our own
//! `IDesktopWallpaper`) ends up there, so those keys are watched, and the
//! picture's folder too: some sources rewrite the same file.

use std::path::PathBuf;

use paw_core::{Wallpaper, WallpaperFit};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::core::{HSTRING, PCWSTR, w};

pub(crate) const DESKTOP_KEY: PCWSTR = w!("Control Panel\\Desktop");
pub(crate) const COLORS_KEY: PCWSTR = w!("Control Panel\\Colors");

/// The background Windows is set to show.
pub fn current() -> Wallpaper {
    let image = registry_string(DESKTOP_KEY, w!("WallPaper"))
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .and_then(|path| {
            if path.is_file() {
                return Some(path);
            }
            // The picture was moved or deleted: Windows still shows its
            // own copy.
            let copy = transcoded();
            copy.is_file().then_some(copy)
        });
    let style = registry_string(DESKTOP_KEY, w!("WallpaperStyle")).unwrap_or_default();
    let tile = registry_string(DESKTOP_KEY, w!("TileWallpaper")).unwrap_or_default();
    Wallpaper {
        image,
        fit: fit_from(style.trim(), tile.trim()),
        color: crate::system::desktop_color(),
    }
}

/// Windows' own copy of the current picture.
fn transcoded() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("Microsoft\\Windows\\Themes\\TranscodedWallpaper")
}

/// `WallpaperStyle` and `TileWallpaper` as Windows writes them.
pub fn fit_from(style: &str, tile: &str) -> WallpaperFit {
    match style {
        "10" => WallpaperFit::Fill,
        "6" => WallpaperFit::Fit,
        "2" => WallpaperFit::Stretch,
        "22" => WallpaperFit::Span,
        "0" if tile == "1" => WallpaperFit::Tile,
        "0" => WallpaperFit::Center,
        _ => WallpaperFit::Fill,
    }
}

/// Records how the picture is placed (`WallpaperStyle`, `TileWallpaper`);
/// it takes effect when the picture is next set.
pub(crate) fn write_fit(fit: WallpaperFit) {
    use windows::Win32::System::Registry::{
        HKEY, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW,
        RegSetValueExW,
    };
    let (style, tile) = fit_to(fit);
    unsafe {
        let mut key = HKEY::default();
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            DESKTOP_KEY,
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
        .is_err()
        {
            return;
        }
        for (name, value) in [(w!("WallpaperStyle"), style), (w!("TileWallpaper"), tile)] {
            let wide: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            let _ = RegSetValueExW(key, name, None, REG_SZ, Some(bytes));
        }
        let _ = RegCloseKey(key);
    }
}

/// The reverse of [`fit_from`]: (`WallpaperStyle`, `TileWallpaper`).
pub fn fit_to(fit: WallpaperFit) -> (&'static str, &'static str) {
    match fit {
        WallpaperFit::Fill => ("10", "0"),
        WallpaperFit::Fit => ("6", "0"),
        WallpaperFit::Stretch => ("2", "0"),
        WallpaperFit::Span => ("22", "0"),
        WallpaperFit::Tile => ("0", "1"),
        WallpaperFit::Center => ("0", "0"),
    }
}

pub(crate) fn registry_string(key: PCWSTR, value: PCWSTR) -> Option<String> {
    unsafe {
        let mut size = 0u32;
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            value,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
        .ok()
        .ok()?;
        let mut buf = vec![0u16; size as usize / 2 + 1];
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            value,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
        .ok()
        .ok()?;
        Some(crate::from_wide(&buf))
    }
}

/// Where PawShell keeps the pictures chosen for single displays (through
/// `IDesktopWallpaper`): one value per display, named by its device path.
pub(crate) const PER_MONITOR_KEY: PCWSTR = w!("Software\\PawShell\\Wallpapers");

/// The background of one display: its own picture if one was chosen for
/// it, otherwise the common one.
pub fn current_for(monitor: Option<&str>) -> Wallpaper {
    let mut wallpaper = current();
    if let Some(image) = monitor
        .and_then(|id| registry_string(PER_MONITOR_KEY, PCWSTR(HSTRING::from(id).as_ptr())))
        .map(PathBuf::from)
        .filter(|path| path.is_file())
    {
        wallpaper.image = Some(image);
    }
    wallpaper
}

/// The displays, as `IDesktopWallpaper` names them (device interface paths
/// such as `\\?\DISPLAY#...`), with their rectangles, primary first.
pub fn monitors() -> Vec<(String, windows::Win32::Foundation::RECT)> {
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
    unsafe extern "system" fn each(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        data: LPARAM,
    ) -> windows::core::BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<(String, RECT, bool)>) };
        if let Some(entry) = describe(monitor) {
            list.push(entry);
        }
        true.into()
    }
    let mut list: Vec<(String, RECT, bool)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut list as *mut _ as isize));
    }
    list.sort_by_key(|(_, _, primary)| !primary);
    list.into_iter().map(|(id, rect, _)| (id, rect)).collect()
}

/// The display a window is on, named as in [`monitors`].
pub fn monitor_of(hwnd: isize) -> Option<String> {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    let monitor = unsafe {
        MonitorFromWindow(
            windows::Win32::Foundation::HWND(hwnd as *mut _),
            MONITOR_DEFAULTTONEAREST,
        )
    };
    describe(monitor).map(|(id, _, _)| id)
}

/// Device interface path, rectangle and whether it is the primary display.
fn describe(
    monitor: windows::Win32::Graphics::Gdi::HMONITOR,
) -> Option<(String, windows::Win32::Foundation::RECT, bool)> {
    use windows::Win32::Graphics::Gdi::{
        DISPLAY_DEVICEW, EnumDisplayDevicesW, GetMonitorInfoW, MONITORINFO, MONITORINFOEXW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EDD_GET_DEVICE_INTERFACE_NAME, MONITORINFOF_PRIMARY,
    };
    unsafe {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        GetMonitorInfoW(monitor, &mut info as *mut _ as *mut MONITORINFO)
            .ok()
            .ok()?;
        let mut device = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        EnumDisplayDevicesW(
            PCWSTR(info.szDevice.as_ptr()),
            0,
            &mut device,
            EDD_GET_DEVICE_INTERFACE_NAME,
        )
        .ok()
        .ok()?;
        let id = crate::from_wide(&device.DeviceID);
        let primary = info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0;
        (!id.is_empty()).then_some((id, info.monitorInfo.rcMonitor, primary))
    }
}
