//! The look X clients are told of: the XSETTINGS blob (freedesktop.org
//! "XSETTINGS" spec, owned through the selection `_XSETTINGS_S0`) and the
//! root's `RESOURCE_MANAGER` text (`Xft.dpi` and the like).
//!
//! The values come from the host: [`paw_core::Appearance`] (light or dark,
//! accent colour, high contrast: what PawShell itself follows) plus what X
//! toolkits want that it does not say, the DPI and font smoothing.

use paw_core::Appearance;

/// How the host smooths text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Smoothing {
    None,
    Grayscale,
    /// ClearType, subpixels red-green-blue (left to right).
    Rgb,
    /// ClearType, blue-green-red.
    Bgr,
}

/// Everything told to X clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub appearance: Appearance,
    /// Of the primary monitor, dots per inch.
    pub dpi: u32,
    pub smoothing: Smoothing,
}

impl Default for Look {
    fn default() -> Self {
        Look {
            appearance: Appearance::default(),
            dpi: 96,
            smoothing: Smoothing::Grayscale,
        }
    }
}

impl Look {
    fn rgba(&self) -> &'static str {
        match self.smoothing {
            Smoothing::Rgb => "rgb",
            Smoothing::Bgr => "bgr",
            _ => "none",
        }
    }

    fn dark(&self) -> bool {
        self.appearance.dark == Some(true)
    }

    fn cursor_size(&self) -> i32 {
        (24 * self.dpi as i32 / 96).max(16)
    }
}

enum Value {
    Int(i32),
    Str(String),
    /// 0xRRGGBB, opaque.
    Color(u32),
}

/// The settings, sorted by name as the spec's examples are.
fn settings(look: &Look) -> Vec<(&'static str, Value)> {
    use Value::{Color, Int, Str};
    let aa = look.smoothing != Smoothing::None;
    let theme = if look.dark() { "Adwaita-dark" } else { "Adwaita" };
    let mut list = vec![
        ("Gdk/UnscaledDPI", Int(look.dpi as i32 * 1024)),
        // Fractional scaling is Xft/DPI's job, as on KDE and GNOME's X11.
        ("Gdk/WindowScalingFactor", Int(1)),
        ("Gtk/ApplicationPreferDarkTheme", Int(look.dark() as i32)),
        ("Gtk/CursorThemeName", Str("Adwaita".into())),
        ("Gtk/CursorThemeSize", Int(look.cursor_size())),
        ("Gtk/FontName", Str("Sans 10".into())),
        ("Net/IconThemeName", Str("Adwaita".into())),
        ("Net/ThemeName", Str(theme.into())),
        // Not standard: there is no XSETTINGS key for these; the portal's
        // `color-scheme` (1 dark, 2 light) and `accent-color`.
        ("Paw/ColorScheme", Int(if look.dark() { 1 } else { 2 })),
        ("Paw/Contrast", Int(look.appearance.high_contrast as i32)),
        ("Paw/AccentColor", Color(look.appearance.accent)),
        ("Xft/Antialias", Int(aa as i32)),
        ("Xft/DPI", Int(look.dpi as i32 * 1024)),
        ("Xft/Hinting", Int(1)),
        ("Xft/HintStyle", Str(if aa { "hintslight" } else { "hintfull" }.into())),
        ("Xft/RGBA", Str(look.rgba().into())),
    ];
    list.sort_by_key(|(name, _)| *name);
    list
}

fn pad(out: &mut Vec<u8>) {
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

/// The value of `_XSETTINGS_SETTINGS` (little-endian, as the server is).
pub fn encode(look: &Look, serial: u32) -> Vec<u8> {
    let list = settings(look);
    let mut out = vec![0u8, 0, 0, 0]; // byte order: LSBFirst
    out.extend(serial.to_le_bytes());
    out.extend((list.len() as u32).to_le_bytes());
    for (name, value) in list {
        out.push(match value {
            Value::Int(_) => 0,
            Value::Str(_) => 1,
            Value::Color(_) => 2,
        });
        out.push(0);
        out.extend((name.len() as u16).to_le_bytes());
        out.extend(name.bytes());
        pad(&mut out);
        out.extend(serial.to_le_bytes()); // last change
        match value {
            Value::Int(v) => out.extend(v.to_le_bytes()),
            Value::Str(s) => {
                out.extend((s.len() as u32).to_le_bytes());
                out.extend(s.bytes());
                pad(&mut out);
            }
            Value::Color(rgb) => {
                for shift in [16, 8, 0] {
                    let c = ((rgb >> shift) & 0xff) as u16;
                    out.extend((c * 257).to_le_bytes());
                }
                out.extend(0xffffu16.to_le_bytes());
            }
        }
    }
    out
}

/// The root's `RESOURCE_MANAGER`. Cursors stay the cursor font's: there is
/// no RENDER for themes' image cursors.
pub fn resources(look: &Look) -> Vec<u8> {
    let aa = look.smoothing != Smoothing::None;
    format!(
        "Xcursor.theme:\tcore\nXcursor.size:\t{}\nXft.dpi:\t{}\nXft.antialias:\t{}\n\
         Xft.hinting:\t1\nXft.hintstyle:\t{}\nXft.rgba:\t{}\n",
        look.cursor_size(),
        look.dpi,
        aa as i32,
        if aa { "hintslight" } else { "hintfull" },
        look.rgba(),
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u32_at(b: &[u8], p: usize) -> u32 {
        u32::from_le_bytes(b[p..p + 4].try_into().unwrap())
    }

    /// Parses the blob the way a client does: (name, type, serial, value).
    fn parse(b: &[u8]) -> (u32, Vec<(String, u8, u32, Vec<u8>)>) {
        assert_eq!(b[0], 0);
        let (serial, n) = (u32_at(b, 4), u32_at(b, 8) as usize);
        let mut p = 12;
        let mut out = Vec::new();
        for _ in 0..n {
            let kind = b[p];
            let len = u16::from_le_bytes([b[p + 2], b[p + 3]]) as usize;
            let name = String::from_utf8(b[p + 4..p + 4 + len].to_vec()).unwrap();
            p += 4 + len.next_multiple_of(4);
            let changed = u32_at(b, p);
            p += 4;
            let size = match kind {
                0 => 4,
                1 => 4 + (u32_at(b, p) as usize).next_multiple_of(4),
                _ => 8,
            };
            out.push((name, kind, changed, b[p..p + size].to_vec()));
            p += size;
        }
        assert_eq!(p, b.len());
        (serial, out)
    }

    #[test]
    fn blob_parses_back() {
        let look = Look {
            appearance: Appearance {
                dark: Some(true),
                accent: 0x2f7bf5,
                ..Appearance::default()
            },
            dpi: 144,
            smoothing: Smoothing::Rgb,
        };
        let (serial, list) = parse(&encode(&look, 7));
        assert_eq!(serial, 7);
        let get = |name: &str| list.iter().find(|s| s.0 == name).unwrap();
        assert_eq!(get("Xft/DPI").3, (144 * 1024i32).to_le_bytes());
        assert_eq!(&get("Net/ThemeName").3[4..16], b"Adwaita-dark");
        assert_eq!(&get("Xft/RGBA").3[4..7], b"rgb");
        let accent = get("Paw/AccentColor");
        assert_eq!(accent.1, 2);
        assert_eq!(accent.3[..2], (0x2f * 257u16).to_le_bytes());
        assert_eq!(accent.3[6..], [0xff, 0xff]);
        assert!(list.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn resources_carry_dpi_and_smoothing() {
        let text = String::from_utf8(resources(&Look {
            dpi: 120,
            smoothing: Smoothing::None,
            ..Look::default()
        }))
        .unwrap();
        assert!(text.contains("Xft.dpi:\t120\n"));
        assert!(text.contains("Xft.antialias:\t0\n"));
        assert!(text.contains("Xcursor.theme:\tcore\n"));
    }
}
