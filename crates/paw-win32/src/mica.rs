//! Mica without Explorer.
//!
//! Mica, Windows' window material, is the desktop background, heavily
//! blurred and tinted by DWM behind any window that asks for it. DWM does
//! not read the background itself: Explorer blurs it and hands it over,
//! through dwmapi's unnamed function 186. With no Explorer nobody does, and Mica is
//! a flat grey. So PawShell hands over its own.
//!
//! The function takes a visual surface and the rectangle of the screen it
//! covers. It refuses an ordinary one ("invalid argument"): the surface
//! needs a size of its own, which only the compositor's internal interface
//! ([`SURFACES`]) gives. Found by reading shell32 and dwmapi of Windows 11
//! 26300; where any of it is missing, Mica stays grey.
//!
//! The picture is blurred here, on the processor and at 1/16 of its size:
//! it changes only with the background. The blur's strength is a guess, not
//! Explorer's number.

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use paw_core::{Wallpaper, WallpaperFit};
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::Graphics::SizeInt32;
use windows::UI::Composition::{CompositionVisualSurface, Compositor};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::WinRT::Composition::{
    ICompositionDrawingSurfaceInterop, ICompositorInterop,
};
use windows::Win32::System::WinRT::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;
use windows_numerics::Vector2;

/// The compositor's internal interface that makes a visual surface with a
/// size of its own, and the place of that method in it.
const SURFACES: GUID = GUID::from_u128(0xe42fe149_110c_481f_ba46_d398ccad5c79);
const CREATE_SIZED_SURFACE: usize = 28;
type CreateSizedSurface =
    unsafe extern "system" fn(*mut c_void, SizeInt32, u32, *mut *mut c_void) -> HRESULT;
type SetBlurredWallpaper = unsafe extern "system" fn(*mut c_void, *const RECT) -> HRESULT;

/// One pixel of the picture handed over is this many of the screen's.
const REDUCE: i32 = 16;
/// How much it is blurred (deviation, screen px).
const BLUR: f32 = 120.;

const WM_CHANGED: u32 = WM_APP + 1;

/// The displays and their backgrounds, as last told.
static SHOWN: Mutex<Vec<(RECT, Wallpaper)>> = Mutex::new(Vec::new());
/// The thread that hands them over; 0 while there is none.
static THREAD: AtomicU32 = AtomicU32::new(0);

/// Begins handing the background over. Only for the shell: beside Explorer,
/// it does that.
pub fn start() {
    std::thread::Builder::new()
        .name("paw-mica".into())
        .spawn(|| {
            if let Err(err) = run() {
                log::warn!("Mica will be plain: {err}");
            }
            THREAD.store(0, Ordering::SeqCst);
        })
        .ok();
}

/// Tells what each display shows now; nothing takes the background back, and
/// Mica is plain again.
pub fn show(displays: Vec<(RECT, Wallpaper)>) {
    *SHOWN.lock().unwrap() = displays;
    let thread = THREAD.load(Ordering::SeqCst);
    if thread != 0 {
        unsafe {
            let _ = PostThreadMessageW(thread, WM_CHANGED, WPARAM(0), LPARAM(0));
        }
    }
}

fn run() -> Result<()> {
    unsafe {
        let _queue = CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_STA,
        })?;
        let compositor = Compositor::new()?;
        let set = GetProcAddress(LoadLibraryW(w!("dwmapi.dll"))?, PCSTR(186 as *const u8))
            .ok_or_else(Error::from_thread)?;
        let set: SetBlurredWallpaper = std::mem::transmute(set);

        // The queue exists from the first look at it: only then may others
        // post to it. What was told before that is taken up at once.
        let mut message = MSG::default();
        let _ = PeekMessageW(&mut message, None, WM_USER, WM_USER, PM_NOREMOVE);
        THREAD.store(GetCurrentThreadId(), Ordering::SeqCst);
        let _ = PostThreadMessageW(GetCurrentThreadId(), WM_CHANGED, WPARAM(0), LPARAM(0));

        // Kept alive while DWM shows it.
        let mut current = None;
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            if message.hwnd.is_invalid() && message.message == WM_CHANGED {
                // Several changes in a row: only the last matters.
                while PeekMessageW(&mut message, None, WM_CHANGED, WM_CHANGED, PM_REMOVE).as_bool()
                {
                }
                let displays = SHOWN.lock().unwrap().clone();
                if displays.is_empty() {
                    if current.take().is_some()
                        && let Err(err) = set(std::ptr::null_mut(), std::ptr::null()).ok()
                    {
                        log::warn!("Mica: taking the background back: {err}");
                    }
                    continue;
                }
                match hand_over(&compositor, set, &displays) {
                    Ok(surface) => {
                        if current.is_none() {
                            log::info!("Mica: the background is with DWM");
                        }
                        current = Some(surface);
                    }
                    Err(err) => log::warn!("Mica: handing the background over: {err}"),
                }
                continue;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Ok(())
}

unsafe fn hand_over(
    compositor: &Compositor,
    set: SetBlurredWallpaper,
    displays: &[(RECT, Wallpaper)],
) -> Result<CompositionVisualSurface> {
    let all = union(displays.iter().map(|(rect, _)| *rect));
    let picture = Picture::of(displays, all);
    let size = SizeInt32 {
        Width: picture.width,
        Height: picture.height,
    };
    unsafe {
        // The software device: nothing is drawn with it, only copied.
        let mut device = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let device: ID3D11Device = device.ok_or(E_FAIL)?;
        let graphics = compositor
            .cast::<ICompositorInterop>()?
            .CreateGraphicsDevice(&device)?;
        let drawing = graphics.CreateDrawingSurface2(
            size,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let interop: ICompositionDrawingSurfaceInterop = drawing.cast()?;
        let mut at = POINT::default();
        let texture: ID3D11Texture2D = interop.BeginDraw(None, &mut at)?;
        let bytes: Vec<u8> = picture
            .pixels
            .iter()
            .flat_map(|[b, g, r]| [*b as u8, *g as u8, *r as u8, 255])
            .collect();
        device.GetImmediateContext()?.UpdateSubresource(
            &texture,
            0,
            Some(&D3D11_BOX {
                left: at.x as u32,
                top: at.y as u32,
                front: 0,
                right: (at.x + size.Width) as u32,
                bottom: (at.y + size.Height) as u32,
                back: 1,
            }),
            bytes.as_ptr() as *const _,
            size.Width as u32 * 4,
            0,
        );
        interop.EndDraw()?;

        let extent = Vector2 {
            X: size.Width as f32,
            Y: size.Height as f32,
        };
        let visual = compositor.CreateSpriteVisual()?;
        visual.SetSize(extent)?;
        visual.SetBrush(&compositor.CreateSurfaceBrushWithSurface(&drawing)?)?;
        let surface = sized_surface(compositor, size)?;
        surface.SetSourceVisual(&visual)?;
        surface.SetSourceSize(extent)?;
        set(surface.as_raw(), &all).ok()?;
        Ok(surface)
    }
}

unsafe fn sized_surface(
    compositor: &Compositor,
    size: SizeInt32,
) -> Result<CompositionVisualSurface> {
    unsafe {
        let mut raw = std::ptr::null_mut();
        compositor
            .cast::<IUnknown>()?
            .query(&SURFACES, &mut raw)
            .ok()?;
        let surfaces = IUnknown::from_raw(raw);
        let table = *(surfaces.as_raw() as *const *const usize);
        let create: CreateSizedSurface = std::mem::transmute(*table.add(CREATE_SIZED_SURFACE));
        let mut surface = std::ptr::null_mut();
        create(surfaces.as_raw(), size, 0, &mut surface).ok()?;
        if surface.is_null() {
            return Err(E_POINTER.into());
        }
        IUnknown::from_raw(surface).cast()
    }
}

fn union(rects: impl Iterator<Item = RECT>) -> RECT {
    rects
        .reduce(|a, b| RECT {
            left: a.left.min(b.left),
            top: a.top.min(b.top),
            right: a.right.max(b.right),
            bottom: a.bottom.max(b.bottom),
        })
        .unwrap_or_default()
}

/// Blue, green, red: 0 to 255.
type Pixel = [f32; 3];

/// The displays' backgrounds together, reduced and blurred.
struct Picture {
    width: i32,
    height: i32,
    pixels: Vec<Pixel>,
}

impl Picture {
    fn of(displays: &[(RECT, Wallpaper)], all: RECT) -> Self {
        let width = ((all.right - all.left) / REDUCE).max(1);
        let height = ((all.bottom - all.top) / REDUCE).max(1);
        let mut picture = Self {
            width,
            height,
            pixels: vec![[0.; 3]; (width * height) as usize],
        };
        for (rect, wallpaper) in displays {
            picture.paint(*rect, wallpaper, all);
        }
        picture
    }

    /// Paints one display. Each is blurred by itself: the neighbour's
    /// colours do not run into it.
    fn paint(&mut self, rect: RECT, wallpaper: &Wallpaper, all: RECT) {
        let left = (rect.left - all.left) / REDUCE;
        let top = (rect.top - all.top) / REDUCE;
        let w = ((rect.right - all.left) / REDUCE).min(self.width) - left;
        let h = ((rect.bottom - all.top) / REDUCE).min(self.height) - top;
        if w <= 0 || h <= 0 {
            return;
        }
        let [_, r, g, b] = wallpaper.color.to_be_bytes();
        let color = [b as f32, g as f32, r as f32];
        let mut part = vec![color; (w * h) as usize];
        if let Some(path) = &wallpaper.image {
            match Scaled::load(&HSTRING::from(path.as_path()), |size| {
                place(wallpaper.fit, rect, all, size)
            }) {
                Ok(image) => {
                    for y in 0..h {
                        for x in 0..w {
                            let at = (
                                (rect.left + x * REDUCE + REDUCE / 2) as f32,
                                (rect.top + y * REDUCE + REDUCE / 2) as f32,
                            );
                            let tiled = wallpaper.fit == WallpaperFit::Tile;
                            if let Some([b, g, r, a]) = image.at(at, tiled) {
                                let under = 1. - a / 255.;
                                let pixel = &mut part[(y * w + x) as usize];
                                *pixel = [
                                    b + pixel[0] * under,
                                    g + pixel[1] * under,
                                    r + pixel[2] * under,
                                ];
                            }
                        }
                    }
                }
                Err(err) => log::warn!("Mica: reading {}: {err}", path.display()),
            }
        }
        blur(&mut part, w as usize, h as usize, BLUR / REDUCE as f32);
        for y in 0..h {
            let from = (y * w) as usize;
            let to = ((top + y) * self.width + left) as usize;
            self.pixels[to..to + w as usize].copy_from_slice(&part[from..from + w as usize]);
        }
    }
}

/// Where a picture goes on the screen, in its px: x, y, width, height.
type Place = (f32, f32, f32, f32);

/// Places a picture on a display as the desktop does.
fn place(fit: WallpaperFit, display: RECT, all: RECT, (iw, ih): (f32, f32)) -> Place {
    let on = if fit == WallpaperFit::Span {
        all
    } else {
        display
    };
    let (x, y) = (on.left as f32, on.top as f32);
    let (w, h) = ((on.right - on.left) as f32, (on.bottom - on.top) as f32);
    let scale = match fit {
        WallpaperFit::Stretch => return (x, y, w, h),
        WallpaperFit::Tile => return (x, y, iw, ih),
        WallpaperFit::Fill | WallpaperFit::Span => (w / iw).max(h / ih),
        WallpaperFit::Fit => (w / iw).min(h / ih),
        WallpaperFit::Center => 1.,
    };
    let (pw, ph) = (iw * scale, ih * scale);
    (x + (w - pw) / 2., y + (h - ph) / 2., pw, ph)
}

/// A picture reduced to where it goes.
struct Scaled {
    place: Place,
    width: u32,
    height: u32,
    /// Premultiplied BGRA.
    bytes: Vec<u8>,
}

impl Scaled {
    fn load(path: &HSTRING, place: impl Fn((f32, f32)) -> Place) -> Result<Self> {
        unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let frame = factory
                .CreateDecoderFromFilename(
                    path,
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )?
                .GetFrame(0)?;
            let (mut w, mut h) = (0, 0);
            frame.GetSize(&mut w, &mut h)?;
            let place = place((w.max(1) as f32, h.max(1) as f32));
            let reduced = |length: f32| ((length / REDUCE as f32).round() as u32).max(1);
            let (width, height) = (reduced(place.2), reduced(place.3));
            let converter = factory.CreateFormatConverter()?;
            converter.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.,
                WICBitmapPaletteTypeCustom,
            )?;
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&converter, width, height, WICBitmapInterpolationModeFant)?;
            let mut bytes = vec![0; (width * height * 4) as usize];
            scaler.CopyPixels(std::ptr::null(), width * 4, &mut bytes)?;
            Ok(Self {
                place,
                width,
                height,
                bytes,
            })
        }
    }

    /// Its colour at a point of the screen, if it is there.
    fn at(&self, (x, y): (f32, f32), tiled: bool) -> Option<[f32; 4]> {
        let (left, top, w, h) = self.place;
        let (mut u, mut v) = ((x - left) / w, (y - top) / h);
        if tiled {
            (u, v) = (u.rem_euclid(1.), v.rem_euclid(1.));
        }
        if !(0. ..1.).contains(&u) || !(0. ..1.).contains(&v) {
            return None;
        }
        let column = ((u * self.width as f32) as u32).min(self.width - 1);
        let row = ((v * self.height as f32) as u32).min(self.height - 1);
        let from = ((row * self.width + column) * 4) as usize;
        let pixel = &self.bytes[from..from + 4];
        Some([0, 1, 2, 3].map(|i| pixel[i] as f32))
    }
}

/// Gaussian blur; beyond the edges the outermost pixels go on.
fn blur(pixels: &mut Vec<Pixel>, width: usize, height: usize, deviation: f32) {
    let reach = (deviation * 3.).ceil() as isize;
    let mut kernel: Vec<f32> = (-reach..=reach)
        .map(|i| (-((i * i) as f32) / (2. * deviation * deviation)).exp())
        .collect();
    let sum: f32 = kernel.iter().sum();
    kernel.iter_mut().for_each(|k| *k /= sum);
    for (dx, dy) in [(1, 0), (0, 1)] {
        let from = std::mem::take(pixels);
        *pixels = (0..width * height)
            .map(|i| {
                let (x, y) = ((i % width) as isize, (i / width) as isize);
                let mut out = [0.; 3];
                for (k, step) in kernel.iter().zip(-reach..=reach) {
                    let x = (x + step * dx).clamp(0, width as isize - 1) as usize;
                    let y = (y + step * dy).clamp(0, height as isize - 1) as usize;
                    let pixel = from[y * width + x];
                    (0..3).for_each(|c| out[c] += k * pixel[c]);
                }
                out
            })
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: RECT = RECT {
        left: 0,
        top: 0,
        right: 1600,
        bottom: 800,
    };
    const BOTH: RECT = RECT {
        left: 0,
        top: 0,
        right: 3200,
        bottom: 800,
    };

    #[test]
    fn places_the_picture_as_the_desktop_does() {
        let at = |fit| place(fit, LEFT, BOTH, (800., 800.));
        assert_eq!(at(WallpaperFit::Fill), (0., -400., 1600., 1600.));
        assert_eq!(at(WallpaperFit::Fit), (400., 0., 800., 800.));
        assert_eq!(at(WallpaperFit::Stretch), (0., 0., 1600., 800.));
        assert_eq!(at(WallpaperFit::Center), (400., 0., 800., 800.));
        assert_eq!(at(WallpaperFit::Tile), (0., 0., 800., 800.));
        assert_eq!(at(WallpaperFit::Span), (0., -1200., 3200., 3200.));
    }

    #[test]
    fn displays_keep_their_colours_to_themselves() {
        let plain = |color| Wallpaper {
            image: None,
            fit: WallpaperFit::Fill,
            color,
        };
        let right = RECT { left: 1600, ..BOTH };
        let picture = Picture::of(&[(LEFT, plain(0xff0000)), (right, plain(0x0000ff))], BOTH);
        assert_eq!((picture.width, picture.height), (200, 50));
        let near = |a: Pixel, b: Pixel| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.1);
        assert!(near(picture.pixels[99], [0., 0., 255.]));
        assert!(near(picture.pixels[100], [255., 0., 0.]));
    }
}
