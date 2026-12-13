//! Frosted glass for menus and panels, drawn by us.
//!
//! The system's blur (accent-policy acrylic, DWM system backdrops) only
//! samples the wallpaper texture Explorer hands to DWM: without Explorer it
//! comes out dark grey, and it never sees GPUI's own DirectComposition
//! windows anyway. So we do what it does, ourselves: keep a small, blurred
//! copy of the wallpaper, and paint under each menu or panel the part of it
//! that lies beneath the window. A tint on top makes it the glass.

use std::cell::RefCell;
use std::sync::Arc;

use gpui::{
    AnyElement, App, IntoElement, ObjectFit, ParentElement, RenderImage, Styled, StyledImage,
    Window, div, img, prelude::FluentBuilder, rgb,
};
use paw_core::IconData;

/// Longest side of the blurred copy: plenty, since it is all blur.
const SIZE: u32 = 480;
/// Blur radius at that size (about 60–100 px on screen).
const SIGMA: f32 = 7.;

thread_local! {
    static FROST: RefCell<(Option<Arc<RenderImage>>, u32)> = const { RefCell::new((None, 0)) };
}

/// Shrinks and blurs the wallpaper (run it off the UI thread).
pub fn prepare(wallpaper: &image::DynamicImage) -> IconData {
    let small = wallpaper.thumbnail(SIZE, SIZE).to_rgba8();
    let blurred = image::imageops::blur(&small, SIGMA);
    let (width, height) = blurred.dimensions();
    let mut bgra = blurred.into_raw();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        px[3] = 255;
    }
    IconData {
        width,
        height,
        bgra,
    }
}

/// The blurred wallpaper (none: plain `color`, 0xRRGGBB).
pub fn set(image: Option<Arc<RenderImage>>, color: u32) {
    FROST.with(|f| *f.borrow_mut() = (image, color));
}

/// The glass under a window: the blurred wallpaper placed as on the screen
/// (cover-fitted to the window's display), clipped by the window. Put it
/// first in a `relative` root, then a tint, then the content.
/// How much of the blurred wallpaper menus, panels and the dock keep: the rest lets
/// what is under them show through, lightly (their tints cover most of it).
/// Over the desktop the colours stay the same: the same wallpaper is below.
pub const MENU_GLASS: f32 = 0.55;
pub const DOCK_GLASS: f32 = 0.70;
/// Panels with a lighter tint (Control Center, Apps, About): more glass,
/// so they let through about as much as menus.
pub const PANEL_GLASS: f32 = 0.72;

/// [`layer`], letting what is under the window show through a little: for
/// windows with a transparent background.
pub fn see_through_layer(window: &Window, cx: &App, glass: f32) -> AnyElement {
    div()
        .absolute()
        .size_full()
        .opacity(glass)
        .child(layer(window, cx))
        .into_any_element()
}

pub fn layer(window: &Window, cx: &App) -> AnyElement {
    let (image, color) = FROST.with(|f| f.borrow().clone());
    let bounds = window.bounds();
    let screen = window.display(cx).map(|d| d.bounds()).unwrap_or(bounds);
    div()
        .absolute()
        .left(screen.origin.x - bounds.origin.x)
        .top(screen.origin.y - bounds.origin.y)
        .w(screen.size.width)
        .h(screen.size.height)
        .bg(rgb(color))
        .when_some(image, |d, image| {
            d.child(img(image).size_full().object_fit(ObjectFit::Cover))
        })
        .into_any_element()
}

/// The glass for an element with rounded corners: the blurred wallpaper
/// under `area` (logical px, screen coordinates), cut out and resampled to
/// a picture of its own, so the element can round its corners (GPUI clips
/// only to rectangles; an image rounds its own corners, antialiased).
///
/// Cached: a new picture only when the area or the wallpaper changes (one
/// at a time: for the dock).
pub fn cut(
    area: gpui::Bounds<gpui::Pixels>,
    window: &mut Window,
    cx: &App,
) -> Option<Arc<RenderImage>> {
    type Key = (usize, [i32; 4], [i32; 4]);
    thread_local! {
        static CUT: RefCell<Option<(Key, Arc<RenderImage>)>> = const { RefCell::new(None) };
    }
    let (image, _) = FROST.with(|f| f.borrow().clone());
    let image = image?;
    let screen = window.display(cx)?.bounds();
    let r = |b: gpui::Bounds<gpui::Pixels>| {
        [
            f32::from(b.origin.x).round() as i32,
            f32::from(b.origin.y).round() as i32,
            f32::from(b.size.width).round() as i32,
            f32::from(b.size.height).round() as i32,
        ]
    };
    let key = (Arc::as_ptr(&image) as usize, r(area), r(screen));
    if let Some(hit) = CUT.with(|c| {
        c.borrow()
            .as_ref()
            .filter(|(k, _)| *k == key)
            .map(|(_, i)| i.clone())
    }) {
        return Some(hit);
    }
    let size = image.size(0);
    let (iw, ih) = (size.width.0 as f32, size.height.0 as f32);
    let bytes = image.as_bytes(0)?;
    // Cover-fit of the picture to the screen, as `layer` draws it.
    let (sw, sh) = (f32::from(screen.size.width), f32::from(screen.size.height));
    let scale = (sw / iw).max(sh / ih);
    let (ox, oy) = ((sw - iw * scale) / 2., (sh - ih * scale) / 2.);
    let x0 = (f32::from(area.origin.x - screen.origin.x) - ox) / scale;
    let y0 = (f32::from(area.origin.y - screen.origin.y) - oy) / scale;
    let (aw, ah) = (f32::from(area.size.width), f32::from(area.size.height));
    // It is all blur: a quarter of the logical size is plenty.
    let (w, h) = (
        ((aw / 4.).ceil() as u32).max(2),
        ((ah / 4.).ceil() as u32).max(2),
    );
    let texel = |x: i32, y: i32| {
        let x = x.clamp(0, iw as i32 - 1) as usize;
        let y = y.clamp(0, ih as i32 - 1) as usize;
        let i = (y * iw as usize + x) * 4;
        [bytes[i] as f32, bytes[i + 1] as f32, bytes[i + 2] as f32]
    };
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let u = x0 + (x as f32 + 0.5) / w as f32 * aw / scale - 0.5;
            let v = y0 + (y as f32 + 0.5) / h as f32 * ah / scale - 0.5;
            let (fx, fy) = (u.floor(), v.floor());
            let (tx, ty) = (u - fx, v - fy);
            let (a, b) = (texel(fx as i32, fy as i32), texel(fx as i32 + 1, fy as i32));
            let (c, d) = (
                texel(fx as i32, fy as i32 + 1),
                texel(fx as i32 + 1, fy as i32 + 1),
            );
            for k in 0..3 {
                let top = a[k] + (b[k] - a[k]) * tx;
                let bottom = c[k] + (d[k] - c[k]) * tx;
                out.push((top + (bottom - top) * ty).round() as u8);
            }
            out.push(255);
        }
    }
    let buffer = image::RgbaImage::from_raw(w, h, out)?;
    let cut = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
    // The one it replaces gives back its texture.
    if let Some((_, old)) = CUT.with(|c| c.borrow_mut().replace((key, cut.clone()))) {
        let _ = window.drop_image(old);
    }
    Some(cut)
}
