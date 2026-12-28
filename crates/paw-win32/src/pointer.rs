//! Shake the mouse and the cursor grows (`paw_pointer`), on Windows.
//!
//! A thread asks where the pointer is: seldom while it rests, at the
//! display's rate while it moves. No mouse hook, which would delay every
//! move for all programs.
//!
//! A click-through layered window with the cursor's picture follows the
//! pointer. The cursor itself is hidden meanwhile with the Magnification
//! API, as magnifiers do; `SetSystemCursor` would leave it changed for the
//! whole session if the shell died.
//!
//! It does not grow while a mouse button is held, while the cursor is
//! hidden, or where a game has it: kept inside a part of the screen, or
//! under a full-screen app (over an exclusive one any window would even
//! minimize it, see `system::exclusive_fullscreen`).

use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::Thread;
use std::time::{Duration, Instant};

use paw_pointer::{Drawing, Finder, Image, Picture, Sample, Shape, TALL};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HGDIOBJ,
    MONITOR_DEFAULTTONEAREST, MonitorFromPoint, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
};
use windows::Win32::UI::Magnification::{MagInitialize, MagShowSystemCursor};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::icon::bitmap_pixels;
use crate::system;

/// How often to look while the pointer rests.
const RESTING: Duration = Duration::from_millis(40);
/// Still for so long, it rests.
const STILL: Duration = Duration::from_millis(400);

static ENABLED: AtomicBool = AtomicBool::new(false);
/// The system's cursor is hidden by us.
static HIDDEN: AtomicBool = AtomicBool::new(false);

/// The system's cursors and their names in `Control Panel\Cursors`.
const CURSORS: [(PCWSTR, &str, Shape); 14] = [
    (IDC_ARROW, "Arrow", Shape::Arrow),
    (IDC_IBEAM, "IBeam", Shape::Beam),
    (IDC_HAND, "Hand", Shape::Other),
    (IDC_WAIT, "Wait", Shape::Other),
    (IDC_APPSTARTING, "AppStarting", Shape::Other),
    (IDC_CROSS, "Crosshair", Shape::Other),
    (IDC_HELP, "Help", Shape::Other),
    (IDC_NO, "No", Shape::Other),
    (IDC_SIZEALL, "SizeAll", Shape::Other),
    (IDC_SIZENESW, "SizeNESW", Shape::Other),
    (IDC_SIZENS, "SizeNS", Shape::Other),
    (IDC_SIZENWSE, "SizeNWSE", Shape::Other),
    (IDC_SIZEWE, "SizeWE", Shape::Other),
    (IDC_UPARROW, "UpArrow", Shape::Other),
];

/// Whether shaking the mouse makes the cursor grow. The thread starts when
/// it is first wanted.
pub fn set_shake_to_find(on: bool) {
    static THREAD: OnceLock<Option<Thread>> = OnceLock::new();
    ENABLED.store(on, Ordering::Relaxed);
    if !on && THREAD.get().is_none() {
        return;
    }
    let thread = THREAD.get_or_init(|| {
        let thread = std::thread::Builder::new()
            .name("paw-pointer".into())
            .spawn(|| match Overlay::new() {
                Ok(overlay) => watch(overlay),
                Err(err) => log::warn!("shake to find the pointer is not available: {err}"),
            });
        thread.ok().map(|handle| handle.thread().clone())
    });
    if let Some(thread) = thread {
        thread.unpark();
    }
}

/// Shows the system's cursor again, if it is hidden by us: the shell ends.
pub fn restore() {
    ENABLED.store(false, Ordering::Relaxed);
    show_cursor();
}

fn hide_cursor() {
    if !HIDDEN.swap(true, Ordering::Relaxed) && !unsafe { MagShowSystemCursor(false) }.as_bool() {
        log::debug!("the cursor cannot be hidden; it stays over the grown one");
        HIDDEN.store(false, Ordering::Relaxed);
    }
}

fn show_cursor() {
    if HIDDEN.swap(false, Ordering::Relaxed) {
        let _ = unsafe { MagShowSystemCursor(true) };
    }
}

fn watch(mut overlay: Overlay) {
    let mut finder = Finder::default();
    let mut last = None;
    let mut moved = Instant::now();
    loop {
        if !ENABLED.load(Ordering::Relaxed) {
            finder.stop();
            overlay.hide();
            std::thread::park();
            continue;
        }
        overlay.pump();
        let now = Instant::now();
        // Refused while another desktop has the input (a UAC prompt, the
        // lock screen).
        let Some(at) = system::cursor_position() else {
            finder.stop();
            overlay.hide();
            std::thread::sleep(RESTING);
            continue;
        };
        if last.replace(at) != Some(at) {
            moved = now;
        }
        let dpi = dpi_at(at);
        let sample = Sample {
            at,
            pressed: button_held(),
            unit: dpi / 96.,
        };
        let mut grown = finder.tick(now, sample, || free(at));
        if grown > 0. && !overlay.follow_cursor(dpi) {
            // Hidden meanwhile: by typing, by a game that starts.
            finder.stop();
            grown = 0.;
        }
        if grown > 0. {
            overlay.show(at, grown);
        } else {
            overlay.hide();
            if now - moved > STILL {
                std::thread::sleep(RESTING);
                continue;
            }
        }
        // Until the next frame.
        if unsafe { DwmFlush() }.is_err() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn button_held() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
        .into_iter()
        .any(|key| unsafe { GetAsyncKeyState(key.0.into()) } < 0)
}

fn dpi_at(at: (i32, i32)) -> f32 {
    let (mut x, mut y) = (96, 96);
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: at.0, y: at.1 }, MONITOR_DEFAULTTONEAREST);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
    }
    x.max(96) as f32
}

fn cursor() -> Option<CURSORINFO> {
    let mut info = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetCursorInfo(&mut info) }.ok()?;
    (!info.hCursor.is_invalid()).then_some(info)
}

/// Whether the pointer at `at` is the user's to look for.
fn free(at: (i32, i32)) -> bool {
    // While it is grown the system's one is hidden by us, not by an app.
    let shown = |info: CURSORINFO| {
        (info.flags == CURSOR_SHOWING || HIDDEN.load(Ordering::Relaxed))
            && image(info.hCursor).is_some_and(|image| !image.is_blank())
    };
    cursor().is_some_and(shown)
        && system::pointer_confined().is_none()
        && !system::exclusive_fullscreen()
        && !system::fullscreen_monitors()
            .iter()
            .any(|r| at.0 >= r.left && at.0 < r.right && at.1 >= r.top && at.1 < r.bottom)
}

/// A cursor's pixels. Those without an alpha channel have two masks: what
/// stays of the screen, and what is drawn or inverted.
fn image(cursor: HCURSOR) -> Option<Image> {
    let mut info = ICONINFO::default();
    unsafe { GetIconInfo(cursor.into(), &mut info) }.ok()?;
    let (colour, mask) = (bitmap_pixels(info.hbmColor), bitmap_pixels(info.hbmMask));
    for bitmap in [info.hbmColor, info.hbmMask] {
        if !bitmap.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
        }
    }
    let stays = |i: usize| {
        let mask = mask.as_ref().and_then(|mask| mask.bgra.get(i * 4));
        mask.is_some_and(|c| *c > 127)
    };
    let (width, height, bgra) = match &colour {
        Some(colour) => {
            let alpha = !colour.is_fully_transparent();
            let pixels = colour.bgra.as_chunks::<4>().0.iter().enumerate();
            let bgra = pixels.flat_map(|(i, &[b, g, r, a])| {
                let a = match alpha {
                    true => a,
                    false if stays(i) => 0,
                    false => 255,
                };
                let part = |c: u8| ((u32::from(c) * u32::from(a) + 127) / 255) as u8;
                [part(b), part(g), part(r), a]
            });
            (colour.width, colour.height, bgra.collect())
        }
        None => {
            // Both masks in one bitmap, one above the other.
            let mask = mask.as_ref()?;
            let (width, height) = (mask.width, mask.height / 2);
            let count = (width * height) as usize;
            let bgra = (0..count).flat_map(|i| match (stays(i), stays(i + count)) {
                (true, false) => [0; 4],
                (false, true) => [255; 4],
                // Inverted: black, as on a light window.
                _ => [0, 0, 0, 255],
            });
            (width, height, bgra.collect())
        }
    };
    Some(Image {
        width,
        height,
        hot: (info.xHotspot as f32, info.yHotspot as f32),
        bgra,
    })
}

/// The largest picture of one of the system's cursors, from the file the
/// user's scheme has for it.
fn from_scheme(name: &str) -> Option<Drawing> {
    // Variables in it (%SystemRoot%) are put in by the call.
    let value = HSTRING::from(name);
    let key = w!("Control Panel\\Cursors");
    let path = crate::wallpaper::registry_string(key, PCWSTR(value.as_ptr()))?;
    let side = largest_side(&std::fs::read(Path::new(&path)).ok()?)?;
    unsafe {
        let file = HSTRING::from(path.as_str());
        let side = side as i32;
        let handle = LoadImageW(None, &file, IMAGE_CURSOR, side, side, LR_LOADFROMFILE).ok()?;
        let cursor = HCURSOR(handle.0);
        let image = image(cursor);
        let _ = DestroyCursor(cursor);
        image.map(Drawing::Raster)
    }
}

/// The side of the largest picture in a `.cur` file, or in the first frame
/// of an `.ani` one.
fn largest_side(file: &[u8]) -> Option<u32> {
    let start = if file.starts_with(b"RIFF") {
        file.windows(4).position(|w| w == b"icon")? + 8
    } else {
        0
    };
    let head = file.get(start..start + 6)?;
    let count = usize::from(u16::from_le_bytes([head[4], head[5]]));
    let entries = file
        .get(start + 6..)?
        .as_chunks::<16>()
        .0
        .iter()
        .take(count);
    // 0 is 256.
    entries
        .map(|e| if e[0] == 0 { 256 } else { e[0].into() })
        .max()
}

/// The size of the system's cursors set in Settings, before scaling.
fn base_size() -> f32 {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\Cursors"),
            w!("CursorBaseSize"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    if read.is_ok() && (32..=256).contains(&value) {
        value as f32
    } else {
        32.
    }
}

/// A cursor ready to grow. `None`: there is nothing to see of it.
fn picture(cursor: HCURSOR, dpi: f32) -> Option<Picture> {
    let image = image(cursor)?;
    let known = CURSORS.iter().find(|(id, ..)| {
        // Shared: the same handle for every program.
        unsafe { LoadCursorW(None, *id) }.is_ok_and(|c| c == cursor)
    });
    let tall = TALL * dpi / 96.;
    match known {
        Some((_, name, shape)) => {
            // The handle has the size of the cursor before it is scaled.
            let unit = (base_size() * dpi / 96. / image.width as f32).max(1.);
            Picture::new(&image, unit, *shape, from_scheme(name), tall)
        }
        None => Picture::new(&image, 1., image.shape(), None, tall),
    }
}

/// The window with the grown cursor.
struct Overlay {
    window: HWND,
    picture: Option<(HCURSOR, f32, Picture)>,
    shown: bool,
    /// What the window shows, and where.
    drawn: Option<f32>,
    at: Option<(i32, i32)>,
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

impl Overlay {
    fn new() -> windows::core::Result<Self> {
        unsafe {
            if !MagInitialize().as_bool() {
                log::info!("no Magnification API: the cursor stays over the grown one");
            }
            let module = GetModuleHandleW(None)?.into();
            let name = w!("PawShellPointer");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: module,
                lpszClassName: name,
                ..Default::default()
            });
            let style = WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE;
            let window = CreateWindowExW(
                style,
                name,
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(module),
                None,
            )?;
            Ok(Self {
                window,
                picture: None,
                shown: false,
                drawn: None,
                at: None,
            })
        }
    }

    fn pump(&self) {
        let mut message = MSG::default();
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
        }
    }

    /// Takes the picture of the cursor as it is now. False: it is hidden.
    fn follow_cursor(&mut self, dpi: f32) -> bool {
        let Some(info) = cursor() else {
            return false;
        };
        let same =
            |(cursor, at, _): &(HCURSOR, f32, Picture)| *cursor == info.hCursor && *at == dpi;
        if !self.picture.as_ref().is_some_and(same) {
            let picture = picture(info.hCursor, dpi);
            self.picture = picture.map(|picture| (info.hCursor, dpi, picture));
            self.drawn = None;
        }
        self.picture.is_some()
    }

    fn show(&mut self, at: (i32, i32), grown: f32) {
        let Some((_, _, picture)) = &self.picture else {
            return;
        };
        let hot = picture.hot();
        let place = (at.0 - hot.0, at.1 - hot.1);
        if self.drawn != Some(grown) {
            let bgra = picture.draw(grown);
            if let Err(err) = draw(self.window, place, picture.size(), &bgra) {
                log::debug!("the grown cursor: {err}");
                return;
            }
        } else if self.at == Some(place) {
            return;
        }
        let flags = SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOOWNERZORDER;
        let _ = unsafe {
            SetWindowPos(
                self.window,
                Some(HWND_TOPMOST),
                place.0,
                place.1,
                0,
                0,
                flags,
            )
        };
        if !self.shown {
            hide_cursor();
        }
        (self.shown, self.drawn, self.at) = (true, Some(grown), Some(place));
    }

    fn hide(&mut self) {
        if self.shown {
            // The cursor first: it is never missing.
            show_cursor();
            let _ = unsafe { ShowWindow(self.window, SW_HIDE) };
        }
        (self.shown, self.drawn, self.at) = (false, None, None);
        self.picture = None;
    }
}

/// Gives the window its pixels (premultiplied BGRA), place and size at once.
fn draw(
    window: HWND,
    place: (i32, i32),
    size: (u32, u32),
    bgra: &[u8],
) -> windows::core::Result<()> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size.0 as i32,
            biHeight: -(size.1 as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits.cast(), bgra.len());
        let dc = CreateCompatibleDC(None);
        let before = SelectObject(dc, HGDIOBJ(bitmap.0));
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let at = POINT {
            x: place.0,
            y: place.1,
        };
        let size = SIZE {
            cx: size.0 as i32,
            cy: size.1 as i32,
        };
        let updated = UpdateLayeredWindow(
            window,
            None,
            Some(&at),
            Some(&size),
            Some(dc),
            Some(&POINT::default()),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        SelectObject(dc, before);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        updated
    }
}

#[cfg(test)]
mod tests {
    use super::largest_side;

    #[test]
    fn sizes_in_cursor_files() {
        let mut cur = vec![0, 0, 2, 0, 3, 0];
        for side in [32u8, 96, 48] {
            cur.extend([side, side]);
            cur.extend([0; 14]);
        }
        assert_eq!(largest_side(&cur), Some(96));
        cur[6] = 0;
        assert_eq!(largest_side(&cur), Some(256));
        let ani = [&b"RIFF....ACONLIST....framicon...."[..], &cur].concat();
        assert_eq!(largest_side(&ani), Some(256));
        assert_eq!(largest_side(b"no"), None);
    }
}
