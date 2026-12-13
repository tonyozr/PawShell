//! Visual constants. One place to tune the look.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

use gpui::{Hsla, Rgba, Window, WindowAppearance, hsla, rgb, rgba};

/// The interface font: the platform's own, read once at start.
pub fn ui_font() -> gpui::SharedString {
    static FAMILY: std::sync::OnceLock<gpui::SharedString> = std::sync::OnceLock::new();
    FAMILY
        .get_or_init(|| {
            crate::platform::ui_font_family()
                .map(Into::into)
                .unwrap_or_else(|| ".SystemUIFont".into())
        })
        .clone()
}

// The platform's look (`paw_core::Appearance`), set by the shell's state
// whenever the platform reports a change, read by every surface.
static ACCENT: AtomicU32 = AtomicU32::new(paw_core::appearance::DEFAULT_ACCENT);
/// 0: the platform does not say; 1: light; 2: dark.
static DARK: AtomicU8 = AtomicU8::new(0);
static TRANSPARENCY: AtomicBool = AtomicBool::new(true);

/// Adopts the platform's look. Returns whether it changed.
pub fn set_appearance(appearance: &paw_core::Appearance) -> bool {
    let dark = match appearance.dark {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    let transparency = appearance.transparency && !appearance.high_contrast;
    let changed = ACCENT.swap(appearance.accent, Ordering::Relaxed) != appearance.accent;
    let changed = (DARK.swap(dark, Ordering::Relaxed) != dark) | changed;
    (TRANSPARENCY.swap(transparency, Ordering::Relaxed) != transparency) | changed
}

/// Light or dark, as the platform says; else as the toolkit sees it.
pub fn appearance(window: &Window) -> WindowAppearance {
    match DARK.load(Ordering::Relaxed) {
        1 => WindowAppearance::Light,
        2 => WindowAppearance::Dark,
        _ => window.appearance(),
    }
}

/// The platform's accent colour.
pub fn accent() -> Hsla {
    rgb(ACCENT.load(Ordering::Relaxed)).into()
}

/// Glass is see-through unless the user turned transparency (or on high
/// contrast) off: then `color` is drawn nearly opaque.
pub fn glass(color: Hsla) -> Hsla {
    if TRANSPARENCY.load(Ordering::Relaxed) {
        color
    } else {
        Hsla { a: 0.97, ..color }
    }
}

#[derive(Clone, Copy)]
pub struct Theme {
    /// Dock: a glass pane (over the blurred wallpaper), lighter at the top.
    pub dock_tint_top: Hsla,
    pub dock_tint_bottom: Hsla,
    pub dock_border: Rgba,
    /// Light on the upper half of the glass, fading downwards.
    pub dock_sheen: Hsla,
    /// The bright line along the top rim.
    pub dock_rim: Hsla,
    /// Icons' shadows (opacity), and the name above a hovered icon.
    pub dock_shadow: f32,
    pub dock_tip: Hsla,
    pub dock_tip_border: Hsla,
    /// Drawn icon tiles (the Apps button, apps without an icon): top and
    /// bottom of the gradient, and the edge. Dark in the dark theme, so
    /// the white paw stands out instead of a white square glaring.
    pub dock_tile: (Hsla, Hsla, Hsla),
    pub dock_indicator: Hsla,
    pub dock_separator: Rgba,
    pub tooltip_text: Hsla,
}

/// Menu bar colours. Like macOS 27 it has no backdrop at all: plain text
/// and symbols over the wallpaper, light or dark by what is under them.
#[derive(Clone, Copy)]
pub struct MenuBarColors {
    pub text: Hsla,
    /// Capsule behind the title whose menu is open.
    pub highlight: Hsla,
}

impl MenuBarColors {
    pub fn over(bright_wallpaper: bool) -> Self {
        if bright_wallpaper {
            MenuBarColors {
                text: hsla(0., 0., 0.06, 0.92),
                highlight: hsla(0., 0., 0., 0.10),
            }
        } else {
            MenuBarColors {
                text: hsla(0., 0., 1., 0.97),
                highlight: hsla(0., 0., 1., 0.22),
            }
        }
    }
}

impl Theme {
    pub fn for_appearance(appearance: WindowAppearance) -> Self {
        let dark = matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        if dark {
            Theme {
                dock_tint_top: hsla(240. / 360., 0.06, 0.24, 0.40),
                dock_tint_bottom: hsla(240. / 360., 0.06, 0.12, 0.52),
                dock_border: rgba(0xffff_ff2a),
                dock_sheen: hsla(0., 0., 1., 0.10),
                dock_rim: hsla(0., 0., 1., 0.22),
                dock_shadow: 0.5,
                dock_tip: hsla(240. / 360., 0.05, 0.17, 0.94),
                dock_tip_border: hsla(0., 0., 1., 0.12),
                dock_tile: (
                    hsla(240. / 360., 0.07, 0.33, 1.),
                    hsla(240. / 360., 0.08, 0.19, 1.),
                    hsla(0., 0., 1., 0.14),
                ),
                dock_indicator: hsla(0., 0., 1., 0.85),
                dock_separator: rgba(0xffff_ff30),
                tooltip_text: hsla(0., 0., 1., 0.95),
            }
        } else {
            Theme {
                dock_tint_top: hsla(0., 0., 1., 0.42),
                dock_tint_bottom: hsla(0., 0., 0.97, 0.28),
                dock_border: rgba(0xffff_ff90),
                dock_sheen: hsla(0., 0., 1., 0.22),
                dock_rim: hsla(0., 0., 1., 0.7),
                dock_shadow: 0.32,
                dock_tip: hsla(0., 0., 0.99, 0.95),
                dock_tip_border: hsla(0., 0., 0., 0.08),
                dock_tile: (
                    hsla(0., 0., 1., 1.),
                    hsla(240. / 360., 0.1, 0.93, 1.),
                    hsla(0., 0., 0., 0.07),
                ),
                dock_indicator: hsla(0., 0., 0.1, 0.8),
                dock_separator: rgba(0x0000_0024),
                tooltip_text: hsla(0., 0., 0.1, 0.95),
            }
        }
    }
}

/// Tones a notification-area icon down: Windows' icons are small, loud
/// and full of saturated colour; next to the plain text of the menu bar
/// they shout. Keeps a third of the saturation and fades it slightly; the
/// original shows on hover.
pub fn mute_icon(mut icon: paw_core::IconData) -> paw_core::IconData {
    const SATURATION: f32 = 0.35;
    const OPACITY: f32 = 0.8;
    for px in icon.bgra.as_chunks_mut::<4>().0 {
        let [b, g, r, a] = px.map(f32::from);
        let gray = 0.299 * r + 0.587 * g + 0.114 * b;
        let tone = |c: f32| (gray + (c - gray) * SATURATION).round().clamp(0., 255.) as u8;
        *px = [tone(b), tone(g), tone(r), (a * OPACITY).round() as u8];
    }
    icon
}
