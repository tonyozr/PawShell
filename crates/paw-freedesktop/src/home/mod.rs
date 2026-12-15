//! What PawShell follows on a freedesktop system, and from where: the one
//! place that knows of desktops' own stores (docs/DESKTOP-SETTINGS.md).
//! Everything else takes the resolved values from here.
//!
//! Each value comes from the most encompassing source that has one: the
//! freedesktop standard (the XDG portal's `org.freedesktop.appearance`),
//! then the desktop's own store (GNOME's GSettings, for now whatever the
//! desktop), then PawShell's defaults. A source that says "no preference"
//! does not answer.

mod gnome;
mod portal;

use std::sync::Arc;

use paw_core::appearance::DEFAULT_ACCENT;
use paw_core::{Appearance, Wallpaper};

/// Light or dark, the accent colour, high contrast.
pub fn appearance() -> Appearance {
    Appearance {
        dark: portal::dark().or_else(gnome::dark),
        accent: portal::accent()
            .or_else(gnome::accent)
            .unwrap_or(DEFAULT_ACCENT),
        // No freedesktop setting for it.
        transparency: true,
        high_contrast: portal::high_contrast()
            .or_else(gnome::high_contrast)
            .unwrap_or(false),
    }
}

/// The desktop background.
pub fn wallpaper() -> Wallpaper {
    gnome::wallpaper(appearance().dark == Some(true))
}

/// The family of the interface font: the desktop's, else fontconfig's
/// `sans-serif` (its default, not a choice of the user's).
pub fn ui_font() -> Option<String> {
    gnome::ui_font()
        .or_else(|| crate::output("fc-match", &["-f", "%{family[0]}", "sans-serif"]))
        .filter(|family| !family.is_empty())
}

/// Calls `changed` (on threads of their own) whenever a value above may
/// have changed: the portal answered or changed, or a store did.
pub fn watch(changed: impl Fn() + Send + Sync + 'static) {
    let changed: Arc<dyn Fn() + Send + Sync> = Arc::new(changed);
    portal::start(&[portal::APPEARANCE], changed.clone());
    gnome::watch(changed);
}
