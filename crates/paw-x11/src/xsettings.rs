//! The look X clients are told of: the XSETTINGS blob (freedesktop.org
//! "XSETTINGS" spec, owned through the selection `_XSETTINGS_S0`) and the
//! root's `RESOURCE_MANAGER` text (`Xft.dpi` and the like).
//!
//! Shared by the two places that tell it: `paw-xserver`, PawShell's own X
//! server (the look of Windows), and [`Manager`], which owns the selection
//! on another X server (PawShell's session on a freedesktop system).
//!
//! Every value is optional: a key without one is not published, so that a
//! client keeps what it would take otherwise (GTK: `settings.ini`), where a
//! made-up default would override it. [`Look::or_defaults`] fills them in
//! for a server that has to say everything.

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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Look {
    pub appearance: Appearance,
    /// Of the primary monitor, dots per inch.
    pub dpi: Option<u32>,
    pub smoothing: Option<Smoothing>,
    /// The GTK theme, as published: already its dark variant for a dark
    /// look (`Adwaita-dark`, `Breeze-Dark`).
    pub theme: Option<String>,
    pub icon_theme: Option<String>,
    pub cursor_theme: Option<String>,
    /// Pixels; without it, 24 at 96 dpi scaled to the DPI, when that is
    /// known.
    pub cursor_size: Option<u32>,
    /// Pango's form: family, then size (`Sans 10`).
    pub font: Option<String>,
}

impl Look {
    /// The look with every value set: what was not known, PawShell's
    /// defaults (Adwaita, `Sans 10`, 96 dpi, grayscale smoothing).
    pub fn or_defaults(self) -> Look {
        let dark = self.dark();
        Look {
            dpi: self.dpi.or(Some(96)),
            smoothing: self.smoothing.or(Some(Smoothing::Grayscale)),
            theme: self
                .theme
                .or_else(|| Some(if dark { "Adwaita-dark" } else { "Adwaita" }.into())),
            icon_theme: self.icon_theme.or_else(|| Some("Adwaita".into())),
            cursor_theme: self.cursor_theme.or_else(|| Some("Adwaita".into())),
            font: self.font.or_else(|| Some("Sans 10".into())),
            ..self
        }
    }

    fn rgba(smoothing: Smoothing) -> &'static str {
        match smoothing {
            Smoothing::Rgb => "rgb",
            Smoothing::Bgr => "bgr",
            _ => "none",
        }
    }

    fn dark(&self) -> bool {
        self.appearance.dark == Some(true)
    }

    fn cursor_size(&self) -> Option<i32> {
        self.cursor_size
            .map(|s| s as i32)
            .or_else(|| self.dpi.map(|dpi| (24 * dpi as i32 / 96).max(16)))
    }
}

enum Value {
    Int(i32),
    Str(String),
    /// 0xRRGGBB, opaque.
    Color(u32),
}

/// The settings that have a value, sorted by name as the spec's examples
/// are.
fn settings(look: &Look) -> Vec<(&'static str, Value)> {
    use Value::{Color, Int, Str};
    let mut list = vec![
        // Not standard: there is no XSETTINGS key for these; the portal's
        // `contrast` (1 higher) and `accent-color`.
        ("Paw/Contrast", Int(look.appearance.high_contrast as i32)),
        ("Paw/AccentColor", Color(look.appearance.accent)),
    ];
    if let Some(dark) = look.appearance.dark {
        list.push(("Gtk/ApplicationPreferDarkTheme", Int(dark as i32)));
        // The portal's `color-scheme`: 1 dark, 2 light.
        list.push(("Paw/ColorScheme", Int(if dark { 1 } else { 2 })));
    }
    if let Some(dpi) = look.dpi {
        list.push(("Gdk/UnscaledDPI", Int(dpi as i32 * 1024)));
        // Fractional scaling is Xft/DPI's job, as on KDE and GNOME's X11.
        list.push(("Gdk/WindowScalingFactor", Int(1)));
        list.push(("Xft/DPI", Int(dpi as i32 * 1024)));
    }
    if let Some(smoothing) = look.smoothing {
        let aa = smoothing != Smoothing::None;
        list.push(("Xft/Antialias", Int(aa as i32)));
        list.push(("Xft/Hinting", Int(1)));
        list.push((
            "Xft/HintStyle",
            Str(if aa { "hintslight" } else { "hintfull" }.into()),
        ));
        list.push(("Xft/RGBA", Str(Look::rgba(smoothing).into())));
    }
    for (name, value) in [
        ("Net/ThemeName", &look.theme),
        ("Net/IconThemeName", &look.icon_theme),
        ("Gtk/CursorThemeName", &look.cursor_theme),
        ("Gtk/FontName", &look.font),
    ] {
        if let Some(value) = value {
            list.push((name, Str(value.clone())));
        }
    }
    if let Some(size) = look.cursor_size() {
        list.push(("Gtk/CursorThemeSize", Int(size)));
    }
    list.sort_by_key(|(name, _)| *name);
    list
}

fn pad(out: &mut Vec<u8>) {
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

/// The value of `_XSETTINGS_SETTINGS`, little-endian (its first byte says
/// so; clients read either order).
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

/// The look an `_XSETTINGS_SETTINGS` value tells (either byte order):
/// what [`encode`] writes, read back, and the standard keys another
/// manager writes. Keys it lacks stay unknown.
pub fn decode(blob: &[u8]) -> Look {
    let mut look = Look::default();
    let Some(&order) = blob.first() else {
        return look;
    };
    let big = order != 0;
    let u16_at = |p: usize| -> Option<u16> {
        let b: [u8; 2] = blob.get(p..p + 2)?.try_into().ok()?;
        Some(if big {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        })
    };
    let u32_at = |p: usize| -> Option<u32> {
        let b: [u8; 4] = blob.get(p..p + 4)?.try_into().ok()?;
        Some(if big {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    };
    let Some(count) = u32_at(8) else {
        return look;
    };
    let mut ints = std::collections::HashMap::new();
    let mut strs = std::collections::HashMap::new();
    let mut colors = std::collections::HashMap::new();
    let mut p = 12;
    for _ in 0..count {
        let (Some(&kind), Some(len)) = (blob.get(p), u16_at(p + 2)) else {
            break;
        };
        let Some(name) = blob.get(p + 4..p + 4 + len as usize) else {
            break;
        };
        let name = String::from_utf8_lossy(name).into_owned();
        p += 4 + (len as usize).next_multiple_of(4) + 4; // and the serial
        match kind {
            0 => {
                let Some(v) = u32_at(p) else { break };
                ints.insert(name, v as i32);
                p += 4;
            }
            1 => {
                let Some(n) = u32_at(p) else { break };
                let Some(v) = blob.get(p + 4..p + 4 + n as usize) else {
                    break;
                };
                strs.insert(name, String::from_utf8_lossy(v).into_owned());
                p += 4 + (n as usize).next_multiple_of(4);
            }
            2 => {
                let (Some(r), Some(g), Some(b)) = (u16_at(p), u16_at(p + 2), u16_at(p + 4)) else {
                    break;
                };
                let c = |v: u16| (v >> 8) as u32;
                colors.insert(name, c(r) << 16 | c(g) << 8 | c(b));
                p += 8;
            }
            _ => break,
        }
    }
    let theme = strs.get("Net/ThemeName").cloned();
    look.appearance.dark = match ints.get("Paw/ColorScheme") {
        Some(1) => Some(true),
        Some(2) => Some(false),
        _ => ints
            .get("Gtk/ApplicationPreferDarkTheme")
            .map(|&v| v == 1)
            // A dark theme's name says so; another name says nothing
            // (GNOME keeps "Adwaita" and says dark elsewhere).
            .or_else(|| {
                theme
                    .as_ref()
                    .filter(|t| t.to_ascii_lowercase().ends_with("-dark"))
                    .map(|_| true)
            }),
    };
    if let Some(&accent) = colors.get("Paw/AccentColor") {
        look.appearance.accent = accent;
    }
    if let Some(&contrast) = ints.get("Paw/Contrast") {
        look.appearance.high_contrast = contrast != 0;
    }
    look.dpi = ints
        .get("Xft/DPI")
        .filter(|&&v| v > 0)
        .map(|&v| (v / 1024) as u32);
    look.smoothing = ints.get("Xft/Antialias").map(|&aa| {
        if aa == 0 {
            return Smoothing::None;
        }
        match strs.get("Xft/RGBA").map(String::as_str) {
            Some("rgb") => Smoothing::Rgb,
            Some("bgr") => Smoothing::Bgr,
            _ => Smoothing::Grayscale,
        }
    });
    look.theme = theme;
    look.icon_theme = strs.get("Net/IconThemeName").cloned();
    look.cursor_theme = strs.get("Gtk/CursorThemeName").cloned();
    look.cursor_size = ints
        .get("Gtk/CursorThemeSize")
        .filter(|&&v| v > 0)
        .map(|&v| v as u32);
    look.font = strs.get("Gtk/FontName").cloned();
    look
}

/// `RESOURCE_MANAGER` lines for what has a value (`Xft.*`, `Xcursor.*`).
pub fn resources(look: &Look) -> Vec<u8> {
    let mut text = String::new();
    if let Some(theme) = &look.cursor_theme {
        text += &format!("Xcursor.theme:\t{theme}\n");
    }
    if let Some(size) = look.cursor_size() {
        text += &format!("Xcursor.size:\t{size}\n");
    }
    if let Some(dpi) = look.dpi {
        text += &format!("Xft.dpi:\t{dpi}\n");
    }
    if let Some(smoothing) = look.smoothing {
        let aa = smoothing != Smoothing::None;
        text += &format!(
            "Xft.antialias:\t{}\nXft.hinting:\t1\nXft.hintstyle:\t{}\nXft.rgba:\t{}\n",
            aa as i32,
            if aa { "hintslight" } else { "hintfull" },
            Look::rgba(smoothing),
        );
    }
    text.into_bytes()
}

/// Whether to take the selection from another manager (a desktop's own
/// daemon: gsd-xsettings, xfsettingsd, xsettingsd).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takeover {
    /// Only when no one holds it.
    IfFree,
    /// Even from another manager, which then stops.
    Always,
}

/// Owns `_XSETTINGS_S<screen>` on an X server and publishes a [`Look`]
/// there. The selection is ours as long as the connection lives (the
/// manager is dropped, PawShell ends) or another manager takes it.
pub struct Manager {
    conn: std::sync::Arc<x11rb::rust_connection::RustConnection>,
    window: u32,
    settings: u32,
    serial: std::sync::Mutex<u32>,
    owned: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Manager {
    /// Takes the selection and publishes `look`. `None`: another manager
    /// holds it and `takeover` says to leave it.
    pub fn start(
        display: Option<&str>,
        takeover: Takeover,
        look: &Look,
    ) -> anyhow::Result<Option<Manager>> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use x11rb::connection::Connection as _;
        use x11rb::protocol::Event;
        use x11rb::protocol::xproto::{
            ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
            WindowClass,
        };
        use x11rb::wrapper::ConnectionExt as _;

        let (conn, screen) = x11rb::rust_connection::RustConnection::connect(display)?;
        let root = conn.setup().roots[screen].root;
        let intern = |name: &str| -> anyhow::Result<u32> {
            Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
        };
        let selection = intern(&format!("_XSETTINGS_S{screen}"))?;
        let settings = intern("_XSETTINGS_SETTINGS")?;
        let manager = intern("MANAGER")?;

        let holder = conn.get_selection_owner(selection)?.reply()?.owner;
        if holder != x11rb::NONE && takeover == Takeover::IfFree {
            log::info!("XSETTINGS: another manager holds _XSETTINGS_S{screen}; leaving it");
            return Ok(None);
        }

        // The owner window: never mapped. PropertyChange: the timestamp
        // the selection is taken at (ICCCM: not CurrentTime).
        let window = conn.generate_id()?;
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new()
                .override_redirect(1)
                .event_mask(EventMask::PROPERTY_CHANGE),
        )?;
        conn.change_property8(
            PropMode::REPLACE,
            window,
            settings,
            settings,
            &encode(look, 0),
        )?;
        conn.flush()?;
        let time = loop {
            if let Event::PropertyNotify(e) = conn.wait_for_event()?
                && e.window == window
            {
                break e.time;
            }
        };
        conn.set_selection_owner(window, selection, time)?;
        let got = conn.get_selection_owner(selection)?.reply()?.owner;
        anyhow::ensure!(got == window, "could not take _XSETTINGS_S{screen}");
        // Clients waiting for a manager hear of the new one.
        let announce = ClientMessageEvent::new(32, root, manager, [time, selection, window, 0, 0]);
        conn.send_event(false, root, EventMask::STRUCTURE_NOTIFY, announce)?;
        conn.flush()?;
        log::info!("XSETTINGS: managing _XSETTINGS_S{screen}");

        let conn = Arc::new(conn);
        let owned = Arc::new(AtomicBool::new(true));
        {
            let (conn, owned) = (conn.clone(), owned.clone());
            std::thread::Builder::new()
                .name("paw-xsettings".into())
                .spawn(move || {
                    while let Ok(event) = conn.wait_for_event() {
                        if let Event::SelectionClear(e) = event
                            && e.selection == selection
                        {
                            owned.store(false, Ordering::Relaxed);
                            log::info!("XSETTINGS: another manager took over");
                        }
                    }
                })?;
        }
        Ok(Some(Manager {
            conn,
            window,
            settings,
            serial: std::sync::Mutex::new(0),
            owned,
        }))
    }

    /// Publishes a new look (a new serial; clients watching the property
    /// read it again). Nothing once another manager took over.
    pub fn publish(&self, look: &Look) {
        use std::sync::atomic::Ordering;
        use x11rb::connection::Connection as _;
        use x11rb::protocol::xproto::PropMode;
        use x11rb::wrapper::ConnectionExt as _;

        if !self.owned.load(Ordering::Relaxed) {
            return;
        }
        let mut serial = self.serial.lock().unwrap_or_else(|e| e.into_inner());
        *serial += 1;
        let data = encode(look, *serial);
        let sent = self
            .conn
            .change_property8(
                PropMode::REPLACE,
                self.window,
                self.settings,
                self.settings,
                &data,
            )
            .map(|_| ())
            .and_then(|()| self.conn.flush());
        if let Err(err) = sent {
            log::warn!("XSETTINGS: cannot publish: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u32_at(b: &[u8], p: usize) -> u32 {
        u32::from_le_bytes(b[p..p + 4].try_into().unwrap())
    }

    /// Parses the blob the way a client does: (name, type, serial, value).
    /// Name, type, serial and value.
    type Setting = (String, u8, u32, Vec<u8>);

    fn parse(b: &[u8]) -> (u32, Vec<Setting>) {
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
    fn decode_reads_back_what_encode_wrote() {
        let look = Look {
            appearance: Appearance {
                dark: Some(true),
                accent: 0x2f7bf5,
                high_contrast: false,
                ..Appearance::default()
            },
            dpi: Some(144),
            smoothing: Some(Smoothing::Rgb),
            theme: Some("Adwaita-dark".into()),
            icon_theme: Some("Adwaita".into()),
            cursor_theme: Some("Adwaita".into()),
            cursor_size: Some(36),
            font: Some("Sans 10".into()),
        };
        assert_eq!(decode(&encode(&look, 3)), look);
        assert_eq!(decode(&encode(&Look::default(), 1)).appearance.dark, None);
    }

    #[test]
    fn blob_parses_back() {
        let look = Look {
            appearance: Appearance {
                dark: Some(true),
                accent: 0x2f7bf5,
                ..Appearance::default()
            },
            dpi: Some(144),
            smoothing: Some(Smoothing::Rgb),
            ..Look::default()
        }
        .or_defaults();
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
    fn only_known_values_are_published() {
        let (_, list) = parse(&encode(&Look::default(), 1));
        let names: Vec<&str> = list.iter().map(|s| s.0.as_str()).collect();
        // No theme, font, DPI or smoothing: a client keeps its own.
        assert_eq!(names, ["Paw/AccentColor", "Paw/Contrast"]);
        assert!(resources(&Look::default()).is_empty());
    }

    #[test]
    fn resources_carry_dpi_and_smoothing() {
        let text = String::from_utf8(resources(&Look {
            dpi: Some(120),
            smoothing: Some(Smoothing::None),
            ..Look::default()
        }))
        .unwrap();
        assert!(text.contains("Xft.dpi:\t120\n"));
        assert!(text.contains("Xft.antialias:\t0\n"));
        assert!(text.contains("Xcursor.size:\t30\n"));
        assert!(!text.contains("Xcursor.theme"));
    }
}
