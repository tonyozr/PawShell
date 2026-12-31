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
use std::time::Instant;

use gpui::{
    AnyElement, App, IntoElement, ObjectFit, ParentElement, RenderImage, Styled, StyledImage,
    Window, div, img, rgb,
};
use paw_core::IconData;

use crate::pictures::Fade;

/// Longest side of the blurred copy: plenty, since it is all blur.
const SIZE: u32 = 480;
/// Blur radius at that size (about 60–100 px on screen).
const SIGMA: f32 = 7.;

thread_local! {
    static FROST: RefCell<Vec<Layer>> = const { RefCell::new(Vec::new()) };
}

/// A blurred wallpaper (none: plain `color`, 0xRRGGBB), fading in over the
/// one below as the wallpaper itself does.
#[derive(Clone)]
pub struct Layer {
    pub image: Option<Arc<RenderImage>>,
    pub color: u32,
    pub fade: Fade,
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

/// The blurred wallpapers, bottom to top.
pub fn set(layers: Vec<Layer>) {
    FROST.set(layers);
}

/// How much of the blurred wallpaper menus and panels keep: the rest lets
/// what is under them show through, lightly (their tints cover most of it).
/// Over the desktop the colours stay the same: the same wallpaper is below.
pub const MENU_GLASS: f32 = 0.55;
/// Panels with a lighter tint (Control Center, Apps, About): more glass,
/// so they let through about as much as menus.
pub const PANEL_GLASS: f32 = 0.72;

/// The glass under a window with a transparent background: the blurred
/// wallpaper placed as on the screen (cover-fitted to the window's display),
/// clipped by the window, letting what is under it show through a little.
/// Put it first in a `relative` root, then a tint, then the content.
pub fn see_through_layer(window: &Window, cx: &App, glass: f32) -> AnyElement {
    // The compositor blurs all that is under it, the windows too.
    if crate::platform::live_glass() {
        return div().into_any_element();
    }
    let layers = FROST.with_borrow(|f| f.clone());
    let now = Instant::now();
    let fades: Vec<f32> = layers
        .iter()
        .enumerate()
        .map(|(i, l)| if i == 0 { 1. } else { l.fade.opacity(now) })
        .collect();
    if fades.iter().skip(1).any(|f| *f < 1.) {
        window.request_animation_frame();
    }
    let color = layers
        .iter()
        .zip(&fades)
        .fold(0, |below, (l, fade)| mix(below, l.color, *fade));
    let images = layers.into_iter().zip(opacities(&fades, glass));
    let bounds = window.bounds();
    let screen = window.display(cx).map(|d| d.bounds()).unwrap_or(bounds);
    div()
        .absolute()
        .left(screen.origin.x - bounds.origin.x)
        .top(screen.origin.y - bounds.origin.y)
        .w(screen.size.width)
        .h(screen.size.height)
        .child(div().absolute().size_full().bg(rgb(color)).opacity(glass))
        .children(images.filter_map(|(layer, opacity)| {
            let image = img(layer.image?).size_full().object_fit(ObjectFit::Cover);
            Some(div().absolute().size_full().opacity(opacity).child(image))
        }))
        .into_any_element()
}

/// `over` laid on `below`, both 0xRRGGBB.
fn mix(below: u32, over: u32, opacity: f32) -> u32 {
    let [below, over] = [below, over].map(u32::to_be_bytes);
    u32::from_be_bytes(std::array::from_fn(|i| {
        let (a, b) = (below[i] as f32, over[i] as f32);
        (a + (b - a) * opacity).round() as u8
    }))
}

/// How opaque to draw each of a pile of pictures, bottom to top, so that
/// together they look like the pile (each over the lower ones by its
/// `fades`) drawn once, `glass` opaque. Simply drawing each at a part of
/// `glass` would let less through where they lie on each other.
fn opacities(fades: &[f32], glass: f32) -> Vec<f32> {
    // From the top: what the upper ones leave of the pile, and of what is
    // beneath it.
    let (mut pile, mut beneath) = (1., 1.);
    let mut out: Vec<f32> = fades
        .iter()
        .rev()
        .map(|fade| {
            let part = glass * pile * fade;
            let opacity = if beneath > 1e-4 { part / beneath } else { 1. };
            pile *= 1. - fade;
            beneath -= part;
            opacity.clamp(0., 1.)
        })
        .collect();
    out.reverse();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glass_stays_as_clear_while_fading() {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
        for fades in [vec![1.], vec![1., 0.3], vec![1., 0.8, 0.4], vec![1., 1.]] {
            for glass in [MENU_GLASS, 1.] {
                let drawn = opacities(&fades, glass);
                let through: f32 = drawn.iter().map(|o| 1. - o).product();
                assert!(near(through, 1. - glass), "{fades:?} {drawn:?}");
                // The upper one's share is that of its fade.
                let (top, fade) = (*drawn.last().unwrap(), *fades.last().unwrap());
                assert!(near(top, glass * fade));
            }
        }
        assert_eq!(opacities(&[1., 0.5], 1.), [1., 0.5]);
    }

    #[test]
    fn colours_mix() {
        assert_eq!(mix(0x000000, 0xff8000, 1.), 0xff8000);
        assert_eq!(mix(0x102030, 0xff8000, 0.), 0x102030);
        assert_eq!(mix(0x000000, 0xc86432, 0.5), 0x643219);
    }
}
