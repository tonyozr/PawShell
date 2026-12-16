//! The look of Windows for X clients: what PawShell reads
//! (`paw_win32::appearance`: light or dark, accent, high contrast) plus the
//! primary monitor's DPI and font smoothing (ClearType).
//!
//! DPI and font smoothing arrive as window messages. Light and dark, the
//! accent and high contrast live in the registry. A program that changes
//! them, the Appearance toggle included, writes those keys and sends no
//! message; the shell's own windows notice because they watch the keys.
//! This watches the same keys, so X clients hear the change through
//! XSETTINGS without the toggle knowing the server exists.

use std::sync::OnceLock;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME,
    REG_SAM_FLAGS, RegNotifyChangeKeyValue, RegOpenKeyExW,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_REMOVE,
    PeekMessageW, QS_ALLINPUT, RegisterClassW, SYSTEM_PARAMETERS_INFO_ACTION,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW, TranslateMessage, WINDOW_EX_STYLE,
    WM_QUIT, WNDCLASSW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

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

/// The keys [`paw_win32::appearance::current_appearance`] reads. Writing
/// them is the whole of a theme change; nothing broadcasts it.
const LOOK_KEYS: [PCWSTR; 3] = [
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
    w!("Software\\Microsoft\\Windows\\DWM"),
    w!("Control Panel\\Accessibility\\HighContrast"),
];

/// Calls `changed` from a thread of its own, for the life of the process.
/// The window is a top-level one, never shown: broadcasts do not reach
/// message-only windows. The registry keys are watched on the same thread.
pub(super) fn watch(changed: Box<dyn Fn() + Send + Sync>) {
    if CHANGED.set(changed).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("paw-x look".into())
        .spawn(|| {
            if let Err(err) = watch_loop() {
                log::warn!("not watching the look of Windows: {err}");
            }
        });
    if let Err(err) = spawned {
        log::warn!("not watching the look of Windows: {err}");
    }
}

fn watch_loop() -> windows::core::Result<()> {
    unsafe {
        let module = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: module.into(),
            lpszClassName: w!("PawXLook"),
            ..Default::default()
        };
        RegisterClassW(&class);
        // Kept for the thread: a top-level window, so broadcasts arrive.
        let _window = CreateWindowExW(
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
        )?;
        let keys: Vec<HKEY> = LOOK_KEYS.into_iter().filter_map(open_key).collect();
        let events = keys
            .iter()
            .map(|_| CreateEventW(None, false, false, None))
            .collect::<windows::core::Result<Vec<_>>>()?;
        let arm = |index: usize| {
            RegNotifyChangeKeyValue(
                keys[index],
                false,
                REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_CHANGE_NAME,
                Some(events[index]),
                true,
            )
            .ok()
        };
        for index in 0..keys.len() {
            arm(index)?;
        }
        loop {
            // A key written, or messages waiting (one past the events).
            let woke = MsgWaitForMultipleObjects(Some(&events), false, INFINITE, QS_ALLINPUT);
            let index = woke.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
            if index < events.len() {
                // Armed again before the look is read: a write in between
                // wakes this once more. The callback compares, so a key
                // written value by value tells clients once.
                arm(index)?;
                if let Some(changed) = CHANGED.get() {
                    changed();
                }
            } else if index > events.len() {
                return Err(windows::core::Error::from_thread());
            }
            let mut msg = MSG::default();
            while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return Ok(());
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

fn open_key(path: PCWSTR) -> Option<HKEY> {
    let mut key = HKEY::default();
    unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            path,
            None,
            REG_SAM_FLAGS(KEY_NOTIFY.0),
            &mut key,
        )
        .ok()
        .ok()?;
    }
    Some(key)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_DWORD, RegDeleteKeyValueW, RegSetKeyValueW,
    };
    use windows::core::w;

    /// A program that changes the look writes the registry and tells no
    /// one (PawShell's Appearance toggle does): the watch hears the write.
    /// The value written is one nobody reads, and it is removed again.
    #[test]
    fn hears_a_registry_write_nobody_broadcast() {
        let (tx, rx) = std::sync::mpsc::channel();
        super::watch(Box::new(move || {
            let _ = tx.send(());
        }));
        // The thread arms its notifications first.
        std::thread::sleep(Duration::from_millis(500));
        while rx.try_recv().is_ok() {}

        let (key, value) = (super::LOOK_KEYS[0], w!("PawShellLookProbe"));
        let data = 1u32;
        let written = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key,
                value,
                REG_DWORD.0,
                Some(&data as *const u32 as *const _),
                4,
            )
        };
        let heard = rx.recv_timeout(Duration::from_secs(5)).is_ok();
        unsafe {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, key, value);
        }
        assert!(written.is_ok(), "probe value not written: {written:?}");
        assert!(heard, "the registry write was not noticed");
    }
}
