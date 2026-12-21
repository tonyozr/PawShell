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
/// How much of the blurred wallpaper menus and panels keep: the rest lets
/// what is under them show through, lightly (their tints cover most of it).
/// Over the desktop the colours stay the same: the same wallpaper is below.
pub const MENU_GLASS: f32 = 0.55;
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
