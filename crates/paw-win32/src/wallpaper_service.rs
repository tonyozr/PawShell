//! `IDesktopWallpaper` for other programs, while PawShell is the shell.
//!
//! Explorer registers the "Desktop Wallpaper" class (CLSID_DesktopWallpaper)
//! while it runs: Settings, apps such as WinDynamicDesktop and scripts set
//! the background through it, and without Explorer they fail with "class
//! not registered". PawShell registers its own, which writes where Windows
//! keeps the background (`SystemParametersInfo`, `HKCU\Control Panel`), or,
//! for a single display, where [`crate::wallpaper`] looks for it; the
//! wallpaper watcher then sees the change like any other.
//!
//! HEIC pictures are recorded in the same places, but without asking
//! Windows to load them: it can only with extensions from its Store, and
//! would keep one still picture of a dynamic wallpaper. PawShell shows them
//! itself, from the file.
//!
//! Slideshows are not supported yet.

use std::path::PathBuf;

use windows::Win32::Foundation::{COLORREF, E_INVALIDARG, E_NOTIMPL, E_POINTER, RECT};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoGetClassObject, CoInitializeEx,
    CoRegisterClassObject, CoTaskMemAlloc, IClassFactory, IClassFactory_Impl, REGCLS_MULTIPLEUSE,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegSetValueExW,
};
use windows::Win32::UI::Shell::{
    DESKTOP_SLIDESHOW_DIRECTION, DESKTOP_SLIDESHOW_OPTIONS, DESKTOP_SLIDESHOW_STATE,
    DESKTOP_WALLPAPER_POSITION, DSS_ENABLED, DWPOS_CENTER, DWPOS_FILL, DWPOS_FIT, DWPOS_SPAN,
    DWPOS_STRETCH, DWPOS_TILE, DesktopWallpaper, IDesktopWallpaper, IDesktopWallpaper_Impl,
    IShellItemArray,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SystemParametersInfoW,
};
use windows::core::{BOOL, GUID, HSTRING, IUnknown, Interface, PCWSTR, PWSTR, Ref, implement, w};

use paw_core::WallpaperFit;

/// Registers the class, unless someone (Explorer) already provides it.
/// Keeps it registered for the life of the process.
pub fn start() {
    std::thread::Builder::new()
        .name("paw-wallpaper-service".into())
        .spawn(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            if CoGetClassObject::<IUnknown>(&DesktopWallpaper, CLSCTX_LOCAL_SERVER, None).is_ok() {
                log::info!("IDesktopWallpaper already provided; not registering ours");
                return;
            }
            let factory: IClassFactory = Factory.into();
            match CoRegisterClassObject(
                &DesktopWallpaper,
                &factory,
                CLSCTX_LOCAL_SERVER,
                REGCLS_MULTIPLEUSE,
            ) {
                Ok(_cookie) => {
                    log::info!("IDesktopWallpaper registered");
                    // An MTA needs no message loop; the registration lives
                    // as long as this thread's apartment.
                    loop {
                        std::thread::park();
                    }
                }
                Err(err) => log::warn!("registering IDesktopWallpaper: {err}"),
            }
        })
        .ok();
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        iid: *const GUID,
        object: *mut *mut core::ffi::c_void,
    ) -> windows::core::Result<()> {
        if object.is_null() || iid.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *object = std::ptr::null_mut() };
        if outer.is_some() {
            return Err(windows::Win32::Foundation::CLASS_E_NOAGGREGATION.into());
        }
        let wallpaper: IDesktopWallpaper = Service.into();
        unsafe { wallpaper.query(iid, object).ok() }
    }

    fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

#[implement(IDesktopWallpaper)]
struct Service;

/// A string for the caller to free with `CoTaskMemFree`.
fn co_string(text: &str) -> windows::core::Result<PWSTR> {
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let memory = CoTaskMemAlloc(wide.len() * 2) as *mut u16;
        if memory.is_null() {
            return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), memory, wide.len());
        Ok(PWSTR(memory))
    }
}

fn text(value: &PCWSTR) -> Option<String> {
    if value.is_null() {
        return None;
    }
    unsafe { value.to_string() }.ok().filter(|s| !s.is_empty())
}

/// Sets the common picture (and so tells every listener).
pub(crate) fn set_common(path: &str) -> windows::core::Result<()> {
    if paw_wallpaper::heif::is_heif_file(std::path::Path::new(path)) {
        return record_common(path);
    }
    let wide = HSTRING::from(path);
    unsafe {
        SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            Some(wide.as_ptr() as *mut _),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
    }
}

/// Writes the common picture where `SystemParametersInfo` would, and tells
/// everyone as it does, without Windows opening the file. Whatever sets
/// another picture later, by whichever way, simply replaces it.
fn record_common(path: &str) -> windows::core::Result<()> {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_BROADCAST, SendNotifyMessageW, WM_SETTINGCHANGE,
    };
    let mut key = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            crate::wallpaper::DESKTOP_KEY,
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
        .ok()?;
        let result = set_registry_string(key, w!("WallPaper"), path);
        let _ = RegCloseKey(key);
        result?;
        // Without a text: it would have to outlive the call.
        SendNotifyMessageW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(SPI_SETDESKWALLPAPER.0 as usize),
            LPARAM(0),
        )
    }
}

fn per_monitor_key() -> windows::core::Result<HKEY> {
    let mut key = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\PawShell\\Wallpapers"),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE
                | windows::Win32::System::Registry::KEY_QUERY_VALUE
                | windows::Win32::System::Registry::KEY_ENUMERATE_SUB_KEYS
                | windows::Win32::System::Registry::REG_SAM_FLAGS(0x0001_0000),
            None,
            &mut key,
            None,
        )
        .ok()?;
    }
    Ok(key)
}

fn set_registry_string(key: HKEY, name: PCWSTR, value: &str) -> windows::core::Result<()> {
    let wide: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    unsafe {
        RegSetValueExW(
            key,
            name,
            None,
            REG_SZ,
            Some(std::slice::from_raw_parts(
                wide.as_ptr() as *const u8,
                wide.len() * 2,
            )),
        )
        .ok()
    }
}

fn position_of(fit: WallpaperFit) -> DESKTOP_WALLPAPER_POSITION {
    match fit {
        WallpaperFit::Center => DWPOS_CENTER,
        WallpaperFit::Tile => DWPOS_TILE,
        WallpaperFit::Stretch => DWPOS_STRETCH,
        WallpaperFit::Fit => DWPOS_FIT,
        WallpaperFit::Fill => DWPOS_FILL,
        WallpaperFit::Span => DWPOS_SPAN,
    }
}

impl IDesktopWallpaper_Impl for Service_Impl {
    fn SetWallpaper(&self, monitor: &PCWSTR, wallpaper: &PCWSTR) -> windows::core::Result<()> {
        let path = text(wallpaper).ok_or(windows::core::Error::from(E_INVALIDARG))?;
        log::info!("IDesktopWallpaper: {path} for {:?}", text(monitor));
        let monitors = crate::wallpaper::monitors();
        match text(monitor) {
            // A single display, when there are several: kept for it alone.
            Some(id) if monitors.len() > 1 => {
                // Choices of before that no longer hold must not come back
                // with this one.
                let others: Vec<_> = monitors
                    .iter()
                    .filter(|(other, _)| *other != id)
                    .map(|(other, _)| (other, crate::wallpaper::own_picture(other)))
                    .collect();
                // The primary display's picture is also the common one, for
                // whoever reads Windows' setting.
                if monitors.first().is_some_and(|(primary, _)| *primary == id) {
                    set_common(&path)?;
                }
                let common = crate::wallpaper::common_value().unwrap_or_default();
                let key = per_monitor_key()?;
                let write = || {
                    for (other, own) in others {
                        let name = HSTRING::from(other);
                        match own {
                            Some(own) => set_registry_string(
                                key,
                                PCWSTR(name.as_ptr()),
                                &own.to_string_lossy(),
                            )?,
                            None => unsafe {
                                let _ = RegDeleteValueW(key, PCWSTR(name.as_ptr()));
                            },
                        }
                    }
                    let name = HSTRING::from(&id);
                    set_registry_string(key, PCWSTR(name.as_ptr()), &path)?;
                    set_registry_string(key, crate::wallpaper::CHOSEN_BESIDE, &common)
                };
                let result = write();
                unsafe {
                    let _ = RegCloseKey(key);
                }
                result
            }
            _ => {
                // Every display: forget the single-display choices (the key
                // itself stays: it is being watched).
                if let Ok(key) = per_monitor_key() {
                    unsafe {
                        let _ = RegDeleteTreeW(key, None);
                        let _ = RegCloseKey(key);
                    }
                }
                set_common(&path)
            }
        }
    }

    fn GetWallpaper(&self, monitor: &PCWSTR) -> windows::core::Result<PWSTR> {
        let wallpaper = crate::wallpaper::current_for(text(monitor).as_deref());
        co_string(
            &wallpaper
                .image
                .map(|p: PathBuf| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )
    }

    fn GetMonitorDevicePathAt(&self, index: u32) -> windows::core::Result<PWSTR> {
        let monitors = crate::wallpaper::monitors();
        let (id, _) = monitors
            .get(index as usize)
            .ok_or(windows::core::Error::from(E_INVALIDARG))?;
        co_string(id)
    }

    fn GetMonitorDevicePathCount(&self) -> windows::core::Result<u32> {
        Ok(crate::wallpaper::monitors().len() as u32)
    }

    fn GetMonitorRECT(&self, monitor: &PCWSTR) -> windows::core::Result<RECT> {
        let id = text(monitor).ok_or(windows::core::Error::from(E_INVALIDARG))?;
        crate::wallpaper::monitors()
            .into_iter()
            .find(|(m, _)| *m == id)
            .map(|(_, rect)| rect)
            .ok_or(E_INVALIDARG.into())
    }

    fn SetBackgroundColor(&self, color: COLORREF) -> windows::core::Result<()> {
        use windows::Win32::Graphics::Gdi::{COLOR_BACKGROUND, SetSysColors};
        let (r, g, b) = (
            color.0 & 0xff,
            (color.0 >> 8) & 0xff,
            (color.0 >> 16) & 0xff,
        );
        unsafe {
            SetSysColors(1, &COLOR_BACKGROUND.0, &color)?;
        }
        // SetSysColors lasts for the session; the registry keeps it.
        let mut key = HKEY::default();
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                w!("Control Panel\\Colors"),
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
            .ok()?;
            let result = set_registry_string(key, w!("Background"), &format!("{r} {g} {b}"));
            let _ = RegCloseKey(key);
            result
        }
    }

    fn GetBackgroundColor(&self) -> windows::core::Result<COLORREF> {
        let rgb = crate::system::desktop_color();
        Ok(COLORREF(
            ((rgb & 0xff) << 16) | (rgb & 0xff00) | ((rgb >> 16) & 0xff),
        ))
    }

    fn SetPosition(&self, position: DESKTOP_WALLPAPER_POSITION) -> windows::core::Result<()> {
        let fit = match position {
            DWPOS_CENTER => WallpaperFit::Center,
            DWPOS_TILE => WallpaperFit::Tile,
            DWPOS_STRETCH => WallpaperFit::Stretch,
            DWPOS_FIT => WallpaperFit::Fit,
            DWPOS_FILL => WallpaperFit::Fill,
            DWPOS_SPAN => WallpaperFit::Span,
            _ => return Err(E_INVALIDARG.into()),
        };
        let (style, tile) = crate::wallpaper::fit_to(fit);
        let mut key = HKEY::default();
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                w!("Control Panel\\Desktop"),
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
            .ok()?;
            let result = set_registry_string(key, w!("WallpaperStyle"), style)
                .and_then(|_| set_registry_string(key, w!("TileWallpaper"), tile));
            let _ = RegCloseKey(key);
            result?;
        }
        // Applying the same picture again makes Windows take the new
        // position and tell everyone.
        match crate::wallpaper::current().image {
            Some(path) => set_common(&path.to_string_lossy()),
            None => Ok(()),
        }
    }

    fn GetPosition(&self) -> windows::core::Result<DESKTOP_WALLPAPER_POSITION> {
        Ok(position_of(crate::wallpaper::current().fit))
    }

    fn SetSlideshow(&self, _items: Ref<IShellItemArray>) -> windows::core::Result<()> {
        // Themes with several pictures: the appearance watcher puts the
        // theme's first picture up instead.
        log::info!("IDesktopWallpaper: slideshow asked for (not supported)");
        Err(E_NOTIMPL.into())
    }

    fn GetSlideshow(&self) -> windows::core::Result<IShellItemArray> {
        Err(E_NOTIMPL.into())
    }

    fn SetSlideshowOptions(
        &self,
        _options: DESKTOP_SLIDESHOW_OPTIONS,
        _tick: u32,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetSlideshowOptions(
        &self,
        options: *mut DESKTOP_SLIDESHOW_OPTIONS,
        tick: *mut u32,
    ) -> windows::core::Result<()> {
        unsafe {
            if let Some(options) = options.as_mut() {
                *options = DESKTOP_SLIDESHOW_OPTIONS(0);
            }
            if let Some(tick) = tick.as_mut() {
                *tick = 0;
            }
        }
        Ok(())
    }

    fn AdvanceSlideshow(
        &self,
        _monitor: &PCWSTR,
        _direction: DESKTOP_SLIDESHOW_DIRECTION,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetStatus(&self) -> windows::core::Result<DESKTOP_SLIDESHOW_STATE> {
        Ok(DSS_ENABLED)
    }

    fn Enable(&self, _enable: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}
