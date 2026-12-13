//! The platform's look, read and watched: the desktop background
//! ([`crate::wallpaper`]), light or dark, the accent colour, transparency
//! and high contrast ([`paw_core::Appearance`]).
//!
//! Everything lives in the registry; whatever changes it (Settings, apps,
//! `SystemParametersInfo`, our own `IDesktopWallpaper`) is noticed by
//! watching the keys, plus the folders of the pictures shown: some sources
//! rewrite the same file.

use std::path::{Path, PathBuf};
use std::time::Duration;

use paw_core::{Appearance, Wallpaper};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FindCloseChangeNotification,
    FindFirstChangeNotificationW, FindNextChangeNotification,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME,
    REG_SAM_FLAGS, RRF_RT_REG_DWORD, RegGetValueW, RegNotifyChangeKeyValue, RegOpenKeyExW,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForMultipleObjects};
use windows::core::{HSTRING, PCWSTR, w};

use crate::wallpaper::{COLORS_KEY, DESKTOP_KEY, PER_MONITOR_KEY, current, current_for, monitors};

const PERSONALIZE_KEY: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
const DWM_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\DWM");
const HIGH_CONTRAST_KEY: PCWSTR = w!("Control Panel\\Accessibility\\HighContrast");
/// Where applying a theme (Settings → Personalization → Themes) puts its
/// background. Explorer takes it from there and sets it; without Explorer
/// nobody does, so PawShell does.
const THEME_WALLPAPER_KEY: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Wallpapers");

/// The theme last applied: Settings writes its file's path here.
const THEMES_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes");

/// What says which background a theme asked for: the theme file applied,
/// and what the Settings background page recorded.
#[derive(PartialEq)]
struct ThemeChoice {
    theme: Option<String>,
    background_type: Option<u32>,
    picture: Option<String>,
}

fn theme_choice() -> ThemeChoice {
    ThemeChoice {
        theme: crate::wallpaper::registry_string(THEMES_KEY, w!("CurrentTheme")),
        background_type: registry_dword(THEME_WALLPAPER_KEY, w!("BackgroundType")),
        picture: crate::wallpaper::registry_string(THEME_WALLPAPER_KEY, w!("CurrentWallpaperPath")),
    }
}

/// Reads a `.theme` file (UTF-16 or UTF-8 ini).
fn read_theme(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    if let Some(rest) = bytes.strip_prefix(&[0xff, 0xfe]) {
        let wide: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return Some(String::from_utf16_lossy(&wide));
    }
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// The background a theme file sets: its picture (`None` for a solid
/// colour) and how it is placed. A slideshow theme names its first picture.
pub(crate) fn theme_background(
    text: &str,
) -> Option<(Option<String>, Option<paw_core::WallpaperFit>)> {
    use paw_core::WallpaperFit;
    let mut in_desktop = false;
    let mut picture = None;
    let mut fit = None;
    let mut found = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_desktop = line.eq_ignore_ascii_case("[Control Panel\\Desktop]");
            continue;
        }
        if !in_desktop {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "wallpaper" => {
                found = true;
                picture = Some(expand_env(value)).filter(|v| !v.is_empty());
            }
            "pictureposition" => {
                fit = match value {
                    "0" => Some(WallpaperFit::Center),
                    "1" => Some(WallpaperFit::Tile),
                    "2" => Some(WallpaperFit::Stretch),
                    "3" => Some(WallpaperFit::Fit),
                    "4" => Some(WallpaperFit::Fill),
                    "5" => Some(WallpaperFit::Span),
                    _ => None,
                }
            }
            _ => {}
        }
    }
    found.then_some((picture, fit))
}

/// `%USERPROFILE%\...` and the like.
fn expand_env(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                match std::env::var(name) {
                    Ok(value) => out.push_str(&value),
                    Err(_) => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Applies the background a theme (or the Settings background page) asked
/// for, the way Explorer would: Explorer does it itself, and without it
/// nobody does.
fn apply_theme_choice(now: &ThemeChoice, before: &ThemeChoice) {
    let (picture, fit) = if now.theme != before.theme {
        let Some(found) = now
            .theme
            .as_deref()
            .and_then(|t| read_theme(Path::new(t)))
            .and_then(|text| theme_background(&text))
        else {
            return;
        };
        found
    } else if now.background_type == Some(1) {
        // A solid colour: no picture.
        (None, None)
    } else {
        (now.picture.clone(), None)
    };
    if let Some(fit) = fit {
        crate::wallpaper::write_fit(fit);
    }
    let path = match picture {
        Some(p) if Path::new(&p).is_file() => p,
        Some(p) => {
            log::warn!("theme background {p:?} is not there");
            return;
        }
        None => String::new(),
    };
    log::info!("theme background: {path:?}");
    if let Err(err) = crate::wallpaper_service::set_common(&path) {
        log::warn!("applying the theme's background: {err}");
    }
}

/// The look Windows is set to.
pub fn current_appearance() -> Appearance {
    let light = registry_dword(PERSONALIZE_KEY, w!("SystemUsesLightTheme"));
    // 0xAABBGGRR.
    let accent = registry_dword(DWM_KEY, w!("AccentColor"))
        .map(|abgr| ((abgr & 0xff) << 16) | (abgr & 0xff00) | ((abgr >> 16) & 0xff))
        .unwrap_or(paw_core::appearance::DEFAULT_ACCENT);
    Appearance {
        dark: light.map(|light| light == 0),
        accent,
        transparency: registry_dword(PERSONALIZE_KEY, w!("EnableTransparency")) != Some(0),
        high_contrast: high_contrast(),
    }
}

fn high_contrast() -> bool {
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut info = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            info.cbSize,
            Some(&mut info as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
            && info.dwFlags.contains(HCF_HIGHCONTRASTON)
    }
}

fn registry_dword(key: PCWSTR, value: PCWSTR) -> Option<u32> {
    let mut data = 0u32;
    let mut size = 4u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            value,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut _ as *mut _),
            Some(&mut size),
        )
        .ok()
        .ok()?;
    }
    Some(data)
}

/// Calls `changed` whenever the background or the look changes, from a
/// thread of its own, for the life of the process.
pub fn watch(changed: impl Fn(Wallpaper, Appearance) + Send + 'static) {
    std::thread::Builder::new()
        .name("paw-appearance".into())
        .spawn(move || {
            if let Err(err) = watch_loop(&changed) {
                log::warn!("not watching the appearance: {err:#}");
            }
        })
        .ok();
}

fn open_key(path: PCWSTR) -> windows::core::Result<HKEY> {
    let mut key = HKEY::default();
    unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            path,
            None,
            REG_SAM_FLAGS(KEY_NOTIFY.0),
            &mut key,
        )
        .ok()?;
    }
    Ok(key)
}

/// A folder watched for written or renamed files.
struct FolderWatch {
    folder: PathBuf,
    handle: HANDLE,
}

impl FolderWatch {
    fn open(folder: &Path) -> Option<Self> {
        let handle = unsafe {
            FindFirstChangeNotificationW(
                &HSTRING::from(folder),
                false,
                FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_FILE_NAME,
            )
        }
        .ok()?;
        Some(Self {
            folder: folder.to_path_buf(),
            handle,
        })
    }
}

impl Drop for FolderWatch {
    fn drop(&mut self) {
        unsafe {
            let _ = FindCloseChangeNotification(self.handle);
        }
    }
}

/// A picture file and its modification time.
type PictureVersion = (PathBuf, Option<std::time::SystemTime>);

/// The common background and each display's, with the pictures'
/// modification times: what is compared to notice a change.
fn snapshot() -> (Appearance, Vec<(Wallpaper, Option<PictureVersion>)>) {
    let wallpapers = std::iter::once(current())
        .chain(monitors().into_iter().map(|(id, _)| current_for(Some(&id))))
        .map(|w| {
            let version = w.version();
            (w, version)
        })
        .collect();
    (current_appearance(), wallpapers)
}

fn watch_loop(changed: &dyn Fn(Wallpaper, Appearance)) -> anyhow::Result<()> {
    // Keys that may be missing are skipped (DWM's appears with the first
    // accent colour).
    let keys: Vec<HKEY> = [
        open_key(DESKTOP_KEY),
        open_key(COLORS_KEY),
        create_key(PER_MONITOR_KEY),
        open_key(PERSONALIZE_KEY),
        open_key(DWM_KEY),
        open_key(HIGH_CONTRAST_KEY),
        open_key(THEME_WALLPAPER_KEY),
        open_key(THEMES_KEY),
    ]
    .into_iter()
    .filter_map(Result::ok)
    .collect();
    let events = keys
        .iter()
        .map(|_| unsafe { CreateEventW(None, false, false, None) })
        .collect::<windows::core::Result<Vec<_>>>()?;
    let arm = |index: usize| unsafe {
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

    let mut last = snapshot();
    // Only a change counts: at start the background may well be set by
    // something else since (an app, the picture page).
    let mut last_theme = theme_choice();
    let mut folders: Vec<FolderWatch> = Vec::new();
    loop {
        // Follow the folders of the pictures shown now.
        let mut want: Vec<PathBuf> = last
            .1
            .iter()
            .filter_map(|(w, _)| w.image.as_deref().and_then(Path::parent))
            .map(Path::to_path_buf)
            .collect();
        want.sort();
        want.dedup();
        folders.retain(|f| want.contains(&f.folder));
        for folder in want {
            if !folders.iter().any(|f| f.folder == folder)
                && let Some(watch) = FolderWatch::open(&folder)
            {
                folders.push(watch);
            }
        }
        let mut handles = events.clone();
        handles.extend(folders.iter().map(|f| f.handle));
        let woke = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        let index = woke.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
        if index < keys.len() {
            arm(index)?;
        } else if let Some(folder) = folders.get(index - keys.len()) {
            unsafe {
                let _ = FindNextChangeNotification(folder.handle);
            }
        } else {
            anyhow::bail!("waiting failed: {woke:?}");
        }
        // Writers set several values, or write a file in pieces: let them
        // finish.
        std::thread::sleep(Duration::from_millis(300));
        let theme = theme_choice();
        if theme != last_theme {
            apply_theme_choice(&theme, &last_theme);
            last_theme = theme;
        }
        let now = snapshot();
        if now != last {
            let common = now.1[0].0.clone();
            if now.1 != last.1 {
                log::info!(
                    "wallpaper changed: {} ({:?})",
                    common
                        .image
                        .as_deref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "none".into()),
                    common.fit
                );
            }
            if now.0 != last.0 {
                log::info!("appearance changed: {:?}", now.0);
            }
            changed(common, now.0);
            last = now;
        }
    }
}

fn create_key(path: PCWSTR) -> windows::core::Result<HKEY> {
    use windows::Win32::System::Registry::{REG_OPTION_NON_VOLATILE, RegCreateKeyExW};
    let mut key = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            path,
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            REG_SAM_FLAGS(KEY_NOTIFY.0),
            None,
            &mut key,
            None,
        )
        .ok()?;
    }
    Ok(key)
}

#[cfg(test)]
mod theme_tests {
    use super::*;

    #[test]
    fn reads_a_theme_background() {
        let text = "[Theme]\r\nDisplayName=x\r\n[Control Panel\\Desktop]\r\nWallpaper=%SYSTEMROOT%\\Web\\a.jpg\r\nPicturePosition=4\r\n[Slideshow]\r\nInterval=1800000\r\n";
        let (picture, fit) = theme_background(text).unwrap();
        assert!(picture.unwrap().ends_with("\\Web\\a.jpg"));
        assert_eq!(fit, Some(paw_core::WallpaperFit::Fill));
        let solid = "[Control Panel\\Desktop]\nWallpaper=\n";
        assert_eq!(theme_background(solid).unwrap().0, None);
        assert!(theme_background("[Theme]\n").is_none());
    }
}
