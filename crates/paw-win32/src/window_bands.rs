//! Window bands for the immersive shell's own windows.
//!
//! The immersive shell creates its windows with `CreateWindowInBand`, in
//! z-order bands above ordinary windows. Windows lets only its own,
//! specially signed executables (explorer.exe among them) use those bands:
//! anyone else gets `ERROR_ACCESS_DENIED`, which the immersive shell treats
//! as fatal and ends the process. So, as explorer7 does, the calls its
//! modules make are redirected here: the band is tried first and, when it is
//! refused, the window is created as an ordinary one instead.
//!
//! The redirection replaces the function's entry in each module's import
//! tables (both the ordinary and the delay-loaded ones), only in this
//! process.

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, GetLastError, HINSTANCE, HWND};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, SetPropW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_EX_TOOLWINDOW,
};
use windows::core::{HSTRING, PCSTR, PCWSTR, s, w};

/// The immersive shell's modules that create windows in bands.
const MODULES: &[&str] = &[
    "twinui.pcshell.dll",
    "twinui.dll",
    "windows.immersiveshell.serviceprovider.dll",
    "Windows.UI.Immersive.dll",
    "twinapi.dll",
    "Windows.UI.dll",
];

type CreateWindowInBand = unsafe extern "system" fn(
    u32,
    PCWSTR,
    PCWSTR,
    u32,
    i32,
    i32,
    i32,
    i32,
    HWND,
    HMENU,
    HINSTANCE,
    *const c_void,
    u32,
) -> HWND;
type CreateWindowInBandEx = unsafe extern "system" fn(
    u32,
    PCWSTR,
    PCWSTR,
    u32,
    i32,
    i32,
    i32,
    i32,
    HWND,
    HMENU,
    HINSTANCE,
    *const c_void,
    u32,
    u32,
) -> HWND;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_EX: AtomicUsize = AtomicUsize::new(0);

/// Loads the immersive shell's modules and redirects their band calls.
/// Returns how many import entries were redirected.
pub fn redirect() -> usize {
    unsafe {
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else {
            return 0;
        };
        if let Some(f) = GetProcAddress(user32, s!("CreateWindowInBand")) {
            ORIGINAL.store(f as usize, Ordering::Relaxed);
        }
        if let Some(f) = GetProcAddress(user32, s!("CreateWindowInBandEx")) {
            ORIGINAL_EX.store(f as usize, Ordering::Relaxed);
        }
        let mut patched = 0;
        for name in MODULES {
            let Ok(module) = LoadLibraryW(&HSTRING::from(*name)) else {
                log::debug!("window bands: {name} not loaded");
                continue;
            };
            let base = module.0 as *mut u8;
            let n = patch_module(base);
            if n > 0 {
                log::info!("window bands: {n} import(s) redirected in {name}");
            }
            patched += n;
        }
        patched
    }
}

/// Replaces the band functions in one module's import tables.
unsafe fn patch_module(base: *mut u8) -> usize {
    unsafe {
        let rd32 = |offset: usize| (base.add(offset) as *const u32).read_unaligned() as usize;
        let nt = rd32(0x3C);
        if rd32(nt) != 0x4550 {
            return 0;
        }
        // PE32+: the data directories start 112 bytes into the optional
        // header, which follows the 4-byte signature and 20-byte file header.
        let directory = |index: usize| {
            let at = nt + 24 + 112 + index * 8;
            (rd32(at), rd32(at + 4))
        };
        let mut patched = 0;
        // Ordinary imports: IMAGE_IMPORT_DESCRIPTOR, 20 bytes each.
        let (imports, size) = directory(1);
        if imports != 0 && size != 0 {
            let mut descriptor = imports;
            while rd32(descriptor + 12) != 0 {
                let names = match rd32(descriptor) {
                    0 => rd32(descriptor + 16),
                    rva => rva,
                };
                patched += patch_thunks(base, names, rd32(descriptor + 16));
                descriptor += 20;
            }
        }
        // Delay-loaded imports: ImgDelayDescr, 32 bytes each.
        let (delayed, size) = directory(13);
        if delayed != 0 && size != 0 {
            let mut descriptor = delayed;
            while rd32(descriptor + 4) != 0 {
                patched += patch_thunks(base, rd32(descriptor + 16), rd32(descriptor + 12));
                descriptor += 32;
            }
        }
        patched
    }
}

/// Walks one import table: `names` holds the hint/name entries, `slots` the
/// addresses the module calls through.
unsafe fn patch_thunks(base: *mut u8, names: usize, slots: usize) -> usize {
    unsafe {
        let mut patched = 0;
        let mut index = 0;
        loop {
            let name = (base.add(names + index * 8) as *const u64).read_unaligned();
            if name == 0 {
                break;
            }
            // Imports by ordinal have the high bit set and no name.
            if name & (1 << 63) == 0 {
                let function = PCSTR(base.add(name as usize + 2));
                let replacement = match function.as_bytes() {
                    b"CreateWindowInBand" => {
                        Some(create_window_in_band as CreateWindowInBand as usize)
                    }
                    b"CreateWindowInBandEx" => {
                        Some(create_window_in_band_ex as CreateWindowInBandEx as usize)
                    }
                    _ => None,
                };
                if let Some(replacement) = replacement {
                    let slot = base.add(slots + index * 8) as *mut usize;
                    let mut old = PAGE_PROTECTION_FLAGS(0);
                    if VirtualProtect(slot as *const c_void, 8, PAGE_READWRITE, &mut old).is_ok() {
                        slot.write_unaligned(replacement);
                        let _ = VirtualProtect(slot as *const c_void, 8, old, &mut old);
                        patched += 1;
                    }
                }
            }
            index += 1;
        }
        patched
    }
}

/// The band was refused: create the window as an ordinary one.
#[allow(clippy::too_many_arguments)]
unsafe fn ordinary_window(
    ex_style: u32,
    class: PCWSTR,
    title: PCWSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
    band: u32,
) -> HWND {
    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(ex_style) | WS_EX_TOOLWINDOW,
            class,
            title,
            WINDOW_STYLE(style),
            x,
            y,
            width,
            height,
            (!parent.is_invalid()).then_some(parent),
            (!menu.is_invalid()).then_some(menu),
            (!instance.is_invalid()).then_some(instance),
            (!param.is_null()).then_some(param),
        );
        match hwnd {
            Ok(hwnd) => {
                let _ = SetPropW(
                    hwnd,
                    w!("PawShell.WindowBand"),
                    Some(windows::Win32::Foundation::HANDLE(band as usize as *mut _)),
                );
                // Desktops slide by in it: over all windows, which are in
                // its pictures, but not over the docks, which are not.
                if class_name(class) == "VirtualDesktopGestureSwitcher" {
                    crate::shell_role::put_under_docks(hwnd.0 as usize as u64);
                }
                hwnd
            }
            Err(err) => {
                log::warn!("window bands: creating a window for band {band}: {err}");
                HWND::default()
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn create_window_in_band(
    ex_style: u32,
    class: PCWSTR,
    title: PCWSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
    band: u32,
) -> HWND {
    unsafe {
        let original = ORIGINAL.load(Ordering::Relaxed);
        if original != 0 {
            let original: CreateWindowInBand = std::mem::transmute(original);
            let hwnd = original(
                ex_style, class, title, style, x, y, width, height, parent, menu, instance, param,
                band,
            );
            if !hwnd.is_invalid() || GetLastError() != ERROR_ACCESS_DENIED {
                return hwnd;
            }
        }
        log_fallback(band, class);
        ordinary_window(
            ex_style, class, title, style, x, y, width, height, parent, menu, instance, param, band,
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn create_window_in_band_ex(
    ex_style: u32,
    class: PCWSTR,
    title: PCWSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
    band: u32,
    flags: u32,
) -> HWND {
    unsafe {
        let original = ORIGINAL_EX.load(Ordering::Relaxed);
        if original != 0 {
            let original: CreateWindowInBandEx = std::mem::transmute(original);
            let hwnd = original(
                ex_style, class, title, style, x, y, width, height, parent, menu, instance, param,
                band, flags,
            );
            if !hwnd.is_invalid() || GetLastError() != ERROR_ACCESS_DENIED {
                return hwnd;
            }
        }
        log_fallback(band, class);
        ordinary_window(
            ex_style, class, title, style, x, y, width, height, parent, menu, instance, param, band,
        )
    }
}

fn class_name(class: PCWSTR) -> String {
    // A class given as an atom is not a pointer.
    if (class.0 as usize) >> 16 == 0 {
        format!("#{}", class.0 as usize)
    } else {
        unsafe { class.to_string() }.unwrap_or_default()
    }
}

fn log_fallback(band: u32, class: PCWSTR) {
    let name = class_name(class);
    let line =
        format!("window bands: band {band} refused for {name}; created as an ordinary window");
    crate::immersive::debug_line(&line);
    log::info!("{line}");
}
