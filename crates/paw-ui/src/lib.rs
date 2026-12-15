//! GPUI pieces shared by the PawShell binaries.

pub mod assets;
pub mod crash;
mod gear;
mod sparkle;

use std::sync::Arc;

use gpui::RenderImage;
use paw_core::IconData;

pub use assets::{
    Assets, PAW_FRAME_MS, PAW_FRAMES, paw_frame, paw_image, round_paw_image, status_icon,
    volume_icon,
};
pub use gear::settings_icon;
pub use sparkle::discover_icon;

/// The paw clipped to a circle (toes and pad, the wrist cut off), for the
/// menu bar and menus, `size` logical pixels square in `window`.
pub fn round_paw(index: usize, size: f32, window: &gpui::Window) -> Arc<RenderImage> {
    round_paw_image(index, (size * window.scale_factor()).round() as u32)
}

/// The paw for an element `size` logical pixels square in `window`.
pub fn paw(index: usize, size: f32, window: &gpui::Window) -> Arc<RenderImage> {
    paw_image(index, (size * window.scale_factor()).round() as u32)
}

/// Uploads a platform icon as a GPUI image.
pub fn render_image(icon: IconData) -> Option<Arc<RenderImage>> {
    // GPUI expects BGRA in an RgbaImage container.
    let buffer = image::RgbaImage::from_raw(icon.width, icon.height, icon.bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}
