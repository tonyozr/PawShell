//! Icon extraction: shell images for files, HICON for windows.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use paw_core::IconData;
use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GCLP_HICON, GetClassLongPtrW, GetIconInfo, HICON, ICON_BIG, ICONINFO, SMTO_ABORTIFHUNG,
    SendMessageTimeoutW, WM_GETICON,
};
use windows::core::HSTRING;

/// The shell's icon for a file (an `.exe`, a folder...) at about `size` px.
/// Uses `IShellItemImageFactory`, which returns the large, alpha-blended
/// variants (up to 256 px) that classic `ExtractIcon` cannot.
pub fn file_icon(path: &Path, size: u32) -> Option<IconData> {
    let name = HSTRING::from(path.as_os_str());
    let app = path
        .as_os_str()
        .to_string_lossy()
        .get(..17)
        .is_some_and(|p| p.eq_ignore_ascii_case("shell:AppsFolder\\"))
        || path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
    if !app {
        return shell_item_icon(&name, size);
    }
    // Without an answer, the icon of the program behind it.
    app_icon(name, size).or_else(|| {
        let program = crate::apps::executable_of(path)?;
        shell_item_icon(&HSTRING::from(program.as_os_str()), size)
    })
}

/// Icon of a packaged (MSIX/Store) app, looked up by its AppUserModelID in
/// the Apps folder: the files under `WindowsApps` are not readable to us
/// and their embedded icons are tiny anyway.
pub fn packaged_app_icon(pid: u32, size: u32) -> Option<IconData> {
    let aumid = crate::process::app_user_model_id(pid)?;
    app_icon(HSTRING::from(format!("shell:AppsFolder\\{aumid}")), size)
}

/// Icon of an app by its AppUserModelID (`shell:AppsFolder\<id>`).
pub(crate) fn app_id_icon(app_id: &str, size: u32) -> Option<IconData> {
    app_icon(HSTRING::from(format!("shell:AppsFolder\\{app_id}")), size)
}

/// The logo in a Store app's package (`app_id`: `<family>!<app>`), for when
/// Windows gives no icon; `themed`: only if it has one for light and one for
/// dark.
fn package_logo(app_id: &str, size: u32, themed: bool) -> Option<IconData> {
    let (family, app) = app_id.split_once('!')?;
    let package = crate::apps::package_path(family)?;
    let manifest = std::fs::read_to_string(package.join("AppxManifest.xml")).ok()?;
    let logo = package.join(crate::apps::manifest_logo(&manifest, app)?);
    // The manifest names a picture that is there in many sizes.
    let names: Vec<String> = std::fs::read_dir(logo.parent()?)
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let stem = logo.file_stem()?.to_str()?;
    if themed && !has_both(&names, stem) {
        return None;
    }
    let light = crate::appearance::current_appearance().dark != Some(true);
    let best = best_logo(&names, stem, size, light)?;
    let mut picture = image::open(logo.with_file_name(best)).ok()?;
    if picture.width() > size {
        picture = picture.resize(size, size, image::imageops::FilterType::Lanczos3);
    }
    let picture = picture.to_rgba8();
    let (width, height) = picture.dimensions();
    let mut bgra = picture.into_raw();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some(IconData {
        width,
        height,
        bgra,
    })
}

/// The logo without a plate for a dark background, and the one for a light.
const FOR_DARK: &str = "altform-unplated";
const FOR_LIGHT: &str = "altform-lightunplated";

/// Whether a logo comes in both.
fn has_both(names: &[String], logo: &str) -> bool {
    let start = format!("{}.", logo.to_ascii_lowercase());
    [FOR_DARK, FOR_LIGHT].iter().all(|form| {
        let mut names = names.iter().map(|name| name.to_ascii_lowercase());
        names.any(|name| name.starts_with(&start) && name.contains(form))
    })
}

/// Of the files of a logo (`Logo.targetsize-48_altform-unplated.png`,
/// `Logo.scale-200.png`), the smallest one that is `size` px, else the
/// largest; without a plate if there is one, for what it is shown on.
fn best_logo<'a>(names: &'a [String], logo: &str, size: u32, light: bool) -> Option<&'a str> {
    /// What the logo is at scale 100.
    const SIDE: u32 = 44;
    let of = |name: &str| -> Option<(bool, i64, u8)> {
        let lower = name.to_ascii_lowercase();
        let rest = lower
            .strip_prefix(&logo.to_ascii_lowercase())?
            .strip_suffix(".png")?;
        if !(rest.is_empty() || rest.starts_with('.')) || rest.contains("contrast-") {
            return None;
        }
        let number = |key: &str| -> Option<u32> {
            let at = rest.find(key)? + key.len();
            let digits = rest[at..].split(|c: char| !c.is_ascii_digit()).next()?;
            digits.parse().ok()
        };
        let side = number("targetsize-")
            .or_else(|| Some(number("scale-")? * SIDE / 100))
            .unwrap_or(SIDE);
        let enough = side >= size;
        let near = if enough {
            -i64::from(side)
        } else {
            side.into()
        };
        let form = match (rest.contains(FOR_DARK), rest.contains(FOR_LIGHT)) {
            (false, true) if light => 3,
            (true, false) => 2,
            (false, false) => 1,
            _ => 0,
        };
        Some((enough, near, form))
    };
    (names.iter())
        .filter_map(|name| Some((of(name)?, name.as_str())))
        .max_by_key(|(fit, _)| *fit)
        .map(|(_, name)| name)
}

/// How long the Apps folder may take for one icon (usually 10 to 100 ms).
const APP_ICON_WAIT: Duration = Duration::from_secs(3);

/// Requests given up on that have not come back yet.
static STUCK: AtomicUsize = AtomicUsize::new(0);

/// An icon from the Apps folder. Windows' code behind it (appresolver.dll)
/// sometimes waits for its own background work forever, whatever thread
/// asks: so each request has a thread of its own and a time limit, and
/// while one is stuck no more are made. Store apps' logos are then taken
/// from their packages.
fn app_icon(parsing_name: HSTRING, size: u32) -> Option<IconData> {
    let name = parsing_name.to_string();
    let id = crate::apps::folder_id(Path::new(&name));
    // Of a logo for light and one for dark Windows gives the same one
    // whatever the theme is.
    id.and_then(|id| package_logo(id, size, true))
        .or_else(|| shell_app_icon(parsing_name, size))
        .or_else(|| package_logo(id?, size, false))
}

fn shell_app_icon(parsing_name: HSTRING, size: u32) -> Option<IconData> {
    #[derive(Default)]
    struct Request {
        answer: Option<Option<IconData>>,
        given_up: bool,
    }
    if STUCK.load(Ordering::Relaxed) > 0 {
        return None;
    }
    let request = Arc::new((Mutex::new(Request::default()), Condvar::new()));
    let theirs = request.clone();
    let name = parsing_name.clone();
    std::thread::Builder::new()
        .name("paw-app-icon".into())
        .spawn(move || {
            let icon = shell_item_icon(&name, size);
            let mut request = theirs.0.lock().unwrap();
            if request.given_up {
                STUCK.fetch_sub(1, Ordering::Relaxed);
            }
            request.answer = Some(icon);
            theirs.1.notify_one();
        })
        .ok()?;
    let (mut request, _) = request
        .1
        .wait_timeout_while(request.0.lock().unwrap(), APP_ICON_WAIT, |r| {
            r.answer.is_none()
        })
        .unwrap();
    if request.answer.is_none() {
        request.given_up = true;
        STUCK.fetch_add(1, Ordering::Relaxed);
        log::warn!("no answer from Windows for the icon of {parsing_name}");
    }
    request.answer.take().flatten()
}

fn shell_item_icon(parsing_name: &HSTRING, size: u32) -> Option<IconData> {
    unsafe {
        // Icon extraction runs on worker threads; make sure COM is up there.
        // A second call on the same thread only bumps a refcount.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(parsing_name, None).ok()?;
        let side = size as i32;
        let bitmap = factory
            .GetImage(
                SIZE { cx: side, cy: side },
                SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?;
        let mut icon = bitmap_pixels(bitmap);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        if let Some(icon) = &mut icon {
            icon.unpremultiply();
            strip_shell_frame(icon);
        }
        icon.filter(|i| !i.is_fully_transparent())
    }
}

/// Programs with only small icons come back from the shell as that icon
/// in the middle of a large square with a thin, faint frame (how Explorer
/// shows them in large views). Takes the frame off and crops to the icon,
/// so the caller sees a small icon and can draw it as one.
pub fn strip_shell_frame(icon: &mut IconData) {
    let (w, h) = (icon.width as usize, icon.height as usize);
    if w != h || w < 48 {
        return;
    }
    let alpha = |x: usize, y: usize| icon.bgra[(y * w + x) * 4 + 3];
    let ring = |inset: usize| {
        let last = w - 1 - inset;
        (inset..=last).flat_map(move |i| [(i, inset), (i, last), (inset, i), (last, i)])
    };
    // The frame: a faint line one pixel in from the edge...
    let ring1: Vec<u8> = ring(1).map(|(x, y)| alpha(x, y)).collect();
    let faint = ring1.iter().filter(|a| (30..=110).contains(*a)).count();
    // ...and nothing just inside it.
    let ring4: Vec<u8> = ring(4).map(|(x, y)| alpha(x, y)).collect();
    let empty = ring4.iter().filter(|a| **a < 8).count();
    if faint * 10 < ring1.len() * 9 || empty * 50 < ring4.len() * 49 {
        return;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 4..h - 4 {
        for x in 4..w - 4 {
            if alpha(x, y) > 0 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    if x0 > x1 {
        return;
    }
    // A square around the icon, centred as it was.
    let side = (x1 - x0 + 1).max(y1 - y0 + 1);
    let cx = (x0 + x1).div_ceil(2);
    let cy = (y0 + y1).div_ceil(2);
    let left = cx.saturating_sub(side / 2).min(w - side);
    let top = cy.saturating_sub(side / 2).min(h - side);
    let mut out = vec![0u8; side * side * 4];
    for y in 0..side {
        let from = ((top + y) * w + left) * 4;
        out[y * side * 4..(y + 1) * side * 4].copy_from_slice(&icon.bgra[from..from + side * 4]);
    }
    *icon = IconData {
        width: side as u32,
        height: side as u32,
        bgra: out,
    };
}

/// The icon a window advertises through `WM_GETICON` or its class.
pub fn window_hicon(hwnd: HWND) -> Option<IconData> {
    unsafe {
        let mut result = 0usize;
        let _ = SendMessageTimeoutW(
            hwnd,
            WM_GETICON,
            WPARAM(ICON_BIG as usize),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            100,
            Some(&mut result),
        );
        if result == 0 {
            result = GetClassLongPtrW(hwnd, GCLP_HICON);
        }
        if result == 0 {
            return None;
        }
        hicon_pixels(HICON(result as *mut _))
    }
}

pub(crate) fn hicon_pixels(icon: HICON) -> Option<IconData> {
    unsafe {
        let mut info = ICONINFO::default();
        GetIconInfo(icon, &mut info).ok()?;
        let pixels = bitmap_pixels(info.hbmColor);
        if !info.hbmColor.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
        }
        if !info.hbmMask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
        }
        let mut pixels = pixels?;
        // Old icons have no alpha channel: treat them as opaque.
        if pixels.is_fully_transparent() {
            for px in pixels.bgra.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
        }
        Some(pixels)
    }
}

/// Reads a bitmap as 32-bit top-down BGRA.
pub(crate) fn bitmap_pixels(bitmap: HBITMAP) -> Option<IconData> {
    if bitmap.is_invalid() {
        return None;
    }
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(
            HGDIOBJ(bitmap.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut BITMAP as *mut _),
        ) == 0
        {
            return None;
        }
        let (width, height) = (bm.bmWidth, bm.bmHeight.abs());
        if width <= 0 || height <= 0 {
            return None;
        }
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (width * height * 4) as usize];
        let dc = GetDC(None);
        let lines = GetDIBits(
            dc,
            bitmap,
            0,
            height as u32,
            Some(bgra.as_mut_ptr() as *mut _),
            &mut info,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        (lines != 0).then_some(IconData {
            width: width as u32,
            height: height as u32,
            bgra,
        })
    }
}

/// The same icon at about `size` px, when it was loaded from a module's
/// resources (Windows remembers the module and resource id): apps hand the
/// notification area a 16 px icon, while the resource usually also holds
/// 32/48 px versions drawn with care. Icons made at run time (status
/// badges, progress) have no resource: `None`, use the handle's pixels.
pub(crate) fn hicon_resource_pixels(icon: HICON, size: i32) -> Option<IconData> {
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, GetIconInfoExW, ICONINFOEXW, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW,
    };
    use windows::core::PCWSTR;

    unsafe {
        let mut info = ICONINFOEXW {
            cbSize: std::mem::size_of::<ICONINFOEXW>() as u32,
            ..Default::default()
        };
        if !GetIconInfoExW(icon, &mut info).as_bool() {
            return None;
        }
        for bitmap in [info.hbmColor, info.hbmMask] {
            if !bitmap.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
            }
        }
        let text = |w: &[u16]| {
            String::from_utf16_lossy(&w[..w.iter().position(|&c| c == 0).unwrap_or(w.len())])
        };
        let module = text(&info.szModName);
        if module.is_empty() {
            return None;
        }
        let name = text(&info.szResName);
        if info.wResID == 0 && name.is_empty() {
            return None;
        }
        let library = LoadLibraryExW(
            &HSTRING::from(module.as_str()),
            None,
            LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
        )
        .ok()?;
        let name_w = HSTRING::from(name.as_str());
        let resource = if info.wResID != 0 {
            PCWSTR(info.wResID as usize as *const u16) // MAKEINTRESOURCE
        } else {
            PCWSTR(name_w.as_ptr())
        };
        let loaded = LoadImageW(
            Some(library.into()),
            resource,
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR,
        );
        let pixels = loaded.ok().and_then(|handle| {
            let big = HICON(handle.0);
            let pixels = hicon_pixels(big);
            let _ = DestroyIcon(big);
            pixels
        });
        let _ = FreeLibrary(library);
        pixels
    }
}

/// How different a small icon is from a larger one scaled down to its size:
/// mean difference of premultiplied colour and alpha, 0 (same) to 1.
pub(crate) fn difference(small: &IconData, big: &IconData) -> f32 {
    let (sw, sh) = (small.width as usize, small.height as usize);
    let (bw, bh) = (big.width as usize, big.height as usize);
    if sw == 0 || sh == 0 || bw < sw || bh < sh {
        return 1.;
    }
    let premultiplied = |px: &[u8]| {
        let a = px[3] as f32 / 255.;
        [
            px[0] as f32 / 255. * a,
            px[1] as f32 / 255. * a,
            px[2] as f32 / 255. * a,
            a,
        ]
    };
    let mut total = 0.;
    for y in 0..sh {
        for x in 0..sw {
            // Average of the big pixels this small pixel covers.
            let (x0, x1) = (x * bw / sw, ((x + 1) * bw / sw).max(x * bw / sw + 1));
            let (y0, y1) = (y * bh / sh, ((y + 1) * bh / sh).max(y * bh / sh + 1));
            let mut sum = [0f32; 4];
            for by in y0..y1 {
                for bx in x0..x1 {
                    let i = (by * bw + bx) * 4;
                    let p = premultiplied(&big.bgra[i..i + 4]);
                    for c in 0..4 {
                        sum[c] += p[c];
                    }
                }
            }
            let n = ((x1 - x0) * (y1 - y0)) as f32;
            let i = (y * sw + x) * 4;
            let p = premultiplied(&small.bgra[i..i + 4]);
            for c in 0..4 {
                total += (sum[c] / n - p[c]).abs();
            }
        }
    }
    total / (sw * sh * 4) as f32
}

/// Gives a window of ours its own icon (title bar, Alt+Tab, taskbar):
/// `small` for the title bar, `big` for the rest. The handles live as long
/// as the process, as such window icons usually do.
pub fn set_window_icon(hwnd: isize, small: &IconData, big: &IconData) {
    use windows::Win32::UI::WindowsAndMessaging::{ICON_SMALL, SendMessageW, WM_SETICON};
    let window = HWND(hwnd as *mut _);
    for (kind, icon) in [(ICON_SMALL, small), (ICON_BIG, big)] {
        match make_hicon(icon) {
            Some(handle) => unsafe {
                SendMessageW(
                    window,
                    WM_SETICON,
                    Some(WPARAM(kind as usize)),
                    Some(LPARAM(handle.0 as isize)),
                );
            },
            None => log::warn!("window icon: cannot make a {} px icon", icon.width),
        }
    }
}

/// An HICON from straight BGRA pixels.
fn make_hicon(icon: &IconData) -> Option<HICON> {
    use windows::Win32::Graphics::Gdi::{CreateBitmap, CreateDIBSection};
    use windows::Win32::UI::WindowsAndMessaging::CreateIconIndirect;
    let (w, h) = (icon.width as i32, icon.height as i32);
    if w <= 0 || h <= 0 || icon.bgra.len() != (w * h * 4) as usize {
        return None;
    }
    unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(color.0));
            return None;
        }
        std::ptr::copy_nonoverlapping(icon.bgra.as_ptr(), bits as *mut u8, icon.bgra.len());
        // The alpha channel does the masking; the mask only has to exist.
        let mask_bytes = vec![0u8; (((w + 15) / 16) * 2 * h) as usize];
        let mask = CreateBitmap(w, h, 1, 1, Some(mask_bytes.as_ptr() as *const _));
        let made = CreateIconIndirect(&ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        });
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        made.ok()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn picks_a_logo_for_the_theme() {
        let (dark, light) = (
            "Logo.targetsize-48_altform-unplated.png",
            "Logo.targetsize-48_altform-lightunplated.png",
        );
        let names = [light, "Logo.targetsize-48.png", dark].map(String::from);
        assert_eq!(super::best_logo(&names, "Logo", 48, true), Some(light));
        assert_eq!(super::best_logo(&names, "Logo", 48, false), Some(dark));
        assert!(super::has_both(&names, "logo"));
        assert!(!super::has_both(&names[..2], "logo"));
        assert!(!super::has_both(&names, "Log"));
    }

    #[test]
    fn picks_a_logo() {
        let names = |list: &[&str]| -> Vec<String> { list.iter().map(|n| n.to_string()).collect() };
        let all = names(&[
            "Logo.scale-400.png",
            "Logo.targetsize-48_altform-unplated.png",
            "Logo.targetsize-256.png",
            "Logo.targetsize-256_altform-unplated.png",
            "Logo.targetsize-256_contrast-black.png",
            "LogoWide.targetsize-256.png",
        ]);
        let best = |size| super::best_logo(&all, "Logo", size, true);
        assert_eq!(best(48), Some("Logo.targetsize-48_altform-unplated.png"));
        assert_eq!(best(128), Some("Logo.scale-400.png"));
        assert_eq!(best(200), Some("Logo.targetsize-256_altform-unplated.png"));
        // None that large: the largest.
        assert_eq!(best(512), Some("Logo.targetsize-256_altform-unplated.png"));
        assert_eq!(
            super::best_logo(&names(&["logo.png"]), "Logo", 128, true),
            Some("logo.png")
        );
        assert_eq!(super::best_logo(&all, "Other", 128, true), None);
    }

    #[test]
    #[ignore = "looks at the apps of this computer"]
    fn logos_of_packages() {
        for id in [
            "Microsoft.SecHealthUI_8wekyb3d8bbwe!SecHealthUI",
            "Microsoft.WindowsStore_8wekyb3d8bbwe!App",
        ] {
            let icon = super::package_logo(id, 128, false).unwrap();
            assert_eq!((icon.width, icon.height), (128, 128), "{id}");
            assert!(!icon.is_fully_transparent(), "{id}");
        }
    }
}
