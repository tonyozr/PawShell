//! The look of Windows for X clients: what PawShell reads
//! (`paw_win32::appearance`: light or dark, accent, high contrast) plus the
//! primary monitor's DPI and font smoothing (ClearType), and a hidden
//! window that hears of their changes.

use std::sync::OnceLock;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW,
    SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    TranslateMessage, WINDOW_EX_STYLE, WNDCLASSW, WS_POPUP,
};
use windows::core::w;

use crate::xsettings::{Look, Smoothing};

const SPI_GETFONTSMOOTHING: u32 = 0x004A;
const SPI_GETFONTSMOOTHINGTYPE: u32 = 0x200A;
const SPI_GETFONTSMOOTHINGORIENTATION: u32 = 0x2012;
const FE_FONTSMOOTHINGCLEARTYPE: u32 = 2;
const FE_FONTSMOOTHINGORIENTATIONBGR: u32 = 0;

const WM_SETTINGCHANGE: u32 = 0x001A;
const WM_DISPLAYCHANGE: u32 = 0x007E;
const WM_THEMECHANGED: u32 = 0x031A;
const WM_DWMCOLORIZATIONCOLORCHANGED: u32 = 0x0320;
const WM_DPICHANGED: u32 = 0x02E0;

pub(super) fn current() -> Look {
    Look {
        appearance: paw_win32::appearance::current_appearance(),
        dpi: Some(primary_dpi()),
        smoothing: Some(smoothing()),
        // Theme, icons, cursor and font: Windows has none an X client
        // knows of; the server fills in its defaults.
        ..Look::default()
    }
}

fn primary_dpi() -> u32 {
    let (mut x, mut y) = (96u32, 96u32);
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_err() {
            return 96;
        }
    }
    x.max(48)
}

fn system_parameter(action: u32) -> Option<u32> {
    let mut value = 0u32;
    unsafe {
        SystemParametersInfoW(
            SYSTEM_PARAMETERS_INFO_ACTION(action),
            0,
            Some(&mut value as *mut u32 as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .ok()?;
    }
    Some(value)
}

fn smoothing() -> Smoothing {
    if system_parameter(SPI_GETFONTSMOOTHING) == Some(0) {
        return Smoothing::None;
    }
    if system_parameter(SPI_GETFONTSMOOTHINGTYPE) != Some(FE_FONTSMOOTHINGCLEARTYPE) {
        return Smoothing::Grayscale;
    }
    match system_parameter(SPI_GETFONTSMOOTHINGORIENTATION) {
        Some(FE_FONTSMOOTHINGORIENTATIONBGR) => Smoothing::Bgr,
        _ => Smoothing::Rgb,
    }
}

static CHANGED: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

unsafe extern "system" fn proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // Theme and accent changes come as "ImmersiveColorSet", scale and
        // font smoothing as the others; the callback compares anyway.
        WM_SETTINGCHANGE
        | WM_DISPLAYCHANGE
        | WM_THEMECHANGED
        | WM_DWMCOLORIZATIONCOLORCHANGED
        | WM_DPICHANGED => {
            if let Some(changed) = CHANGED.get() {
                changed();
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, msg, wparam, lparam) },
    }
}

/// Calls `changed` from a thread of its own, for the life of the process.
/// The window is a top-level one, never shown: broadcasts do not reach
/// message-only windows.
pub(super) fn watch(changed: Box<dyn Fn() + Send + Sync>) {
    if CHANGED.set(changed).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("paw-x look".into())
        .spawn(|| unsafe {
            let Ok(module) = GetModuleHandleW(None) else {
                return;
            };
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: module.into(),
                lpszClassName: w!("PawXLook"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let Ok(_window) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("PawXLook"),
                w!("PawXLook"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(module.into()),
                None,
            ) else {
                return;
            };
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
    if let Err(err) = spawned {
        log::warn!("not watching the look of Windows: {err}");
    }
}
