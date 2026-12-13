//! The platform's look: light or dark, accent colour, and what the user
//! asked for (no transparency, high contrast). PawShell follows it.
//!
//! Where each platform keeps it:
//! - Windows: `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`
//!   (`SystemUsesLightTheme`, `EnableTransparency`),
//!   `HKCU\Software\Microsoft\Windows\DWM` (`AccentColor`), high contrast
//!   through `SPI_GETHIGHCONTRAST` (paw-win32 `appearance`).
//! - freedesktop (Linux, BSD): the XDG desktop portal's Settings interface,
//!   namespace `org.freedesktop.appearance`: `color-scheme`,
//!   `accent-color`, `contrast` and `reduced-motion`, with `SettingChanged`
//!   signals. Not implemented yet.
//! - macOS: `NSApp.effectiveAppearance`, `NSColor.controlAccentColor`,
//!   `accessibilityDisplayShouldReduceTransparency`; changes are announced
//!   by `AppleInterfaceThemeChangedNotification` and
//!   `AppleColorPreferencesChangedNotification`. Not implemented yet.

/// What PawShell shows when the platform says nothing.
pub const DEFAULT_ACCENT: u32 = 0x2f7bf5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Appearance {
    /// Dark system surfaces (menus, panels, the dock); `None`: the platform
    /// does not say, follow the windowing toolkit.
    pub dark: Option<bool>,
    /// Accent colour, 0xRRGGBB.
    pub accent: u32,
    /// The user turned transparency effects off: draw panels opaque.
    pub transparency: bool,
    pub high_contrast: bool,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            dark: None,
            accent: DEFAULT_ACCENT,
            transparency: true,
            high_contrast: false,
        }
    }
}
