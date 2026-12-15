//! Openbox, the session's window manager, dressed as the home desktop
//! dresses its windows: the title bars' colours, font and buttons, light
//! or dark, the accent in its menus ([`crate::home::window_look`]).
//!
//! pawshell-session names the two places (without them Openbox is not
//! ours, and this does nothing):
//! - `PAWSHELL_OPENBOX_RC`: the user's copy of PawShell's `rc.xml`, in which
//!   only the theme's name, the title layout and the fonts' family and size
//!   are kept up to date here; the rest is the user's;
//! - `PAWSHELL_OPENBOX_DATA`: a data folder Openbox looks in first, where
//!   the theme `PawShell` is written (`themes/PawShell/openbox-3`).
//!
//! The session writes both before Openbox starts (`pawshell --openbox`), and
//! the shell again when the look changes, then asks Openbox to reload.

use std::path::{Path, PathBuf};

use crate::home::{FrameColors, TitleButton, WindowLook};

const THEME: &str = "PawShell";

/// The title bar buttons' pictures (10×10 bitmaps, coloured by the theme).
const BUTTONS: [(&str, &[u8]); 6] = [
    ("close.xbm", include_bytes!("close.xbm")),
    ("desk.xbm", include_bytes!("desk.xbm")),
    ("iconify.xbm", include_bytes!("iconify.xbm")),
    ("max.xbm", include_bytes!("max.xbm")),
    ("max_toggled.xbm", include_bytes!("max_toggled.xbm")),
    ("shade.xbm", include_bytes!("shade.xbm")),
];

fn places() -> Option<(PathBuf, PathBuf)> {
    let rc = std::env::var_os("PAWSHELL_OPENBOX_RC")?;
    let data = std::env::var_os("PAWSHELL_OPENBOX_DATA")?;
    Some((PathBuf::from(rc), PathBuf::from(data)))
}

/// Writes the theme and the managed parts of `rc.xml` for `look`. Returns
/// whether anything changed (then Openbox has to [`reconfigure`]); `false`
/// when Openbox is not the session's.
pub fn apply(look: &WindowLook) -> anyhow::Result<bool> {
    let Some((rc, data)) = places() else {
        return Ok(false);
    };
    let dir = data.join("themes").join(THEME).join("openbox-3");
    std::fs::create_dir_all(&dir)?;
    let mut changed = write_if_changed(&dir.join("themerc"), themerc(look).as_bytes())?;
    for (name, bits) in BUTTONS {
        changed |= write_if_changed(&dir.join(name), bits)?;
    }
    let text = std::fs::read_to_string(&rc)?;
    let font = look
        .font
        .as_ref()
        .map(|(family, size)| (family.as_str(), *size));
    let edited = with_dock(&edit_rc(&text, THEME, &layout(look), font));
    changed |= write_if_changed(&rc, edited.as_bytes())?;
    Ok(changed)
}

/// Asks the running Openbox to read its configuration and theme again.
pub fn reconfigure() {
    let mut command = std::process::Command::new("openbox");
    command.arg("--reconfigure");
    if let Err(err) = crate::spawn(&mut command) {
        log::warn!("openbox --reconfigure: {err}");
    }
}

fn write_if_changed(path: &Path, contents: &[u8]) -> std::io::Result<bool> {
    if std::fs::read(path).is_ok_and(|old| old == contents) {
        return Ok(false);
    }
    let tmp = path.with_extension("paw-tmp");
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

/// Openbox's title layout: the buttons' letters around the title (`L`).
fn layout(look: &WindowLook) -> String {
    let letter = |button: &TitleButton| match button {
        TitleButton::Menu => 'N',
        TitleButton::Minimize => 'I',
        TitleButton::Maximize => 'M',
        TitleButton::Close => 'C',
        TitleButton::Shade => 'S',
        TitleButton::AllDesktops => 'D',
    };
    let mut out = String::new();
    for button in &look.buttons.left {
        let c = letter(button);
        if !out.contains(c) {
            out.push(c);
        }
    }
    out.push('L');
    for button in &look.buttons.right {
        let c = letter(button);
        if !out.contains(c) {
            out.push(c);
        }
    }
    out
}

/// `rc.xml` with the theme's name, the title layout and the fonts set,
/// everything else as it was.
fn edit_rc(rc: &str, theme: &str, layout: &str, font: Option<(&str, f32)>) -> String {
    let Some(start) = rc.find("<theme>") else {
        return rc.to_string();
    };
    let Some(end) = rc[start..].find("</theme>").map(|e| start + e) else {
        return rc.to_string();
    };
    let section = &rc[start..end];
    // The theme's own <name> comes before its fonts (which have names too).
    let fonts_at = section.find("<font").unwrap_or(section.len());
    let mut out = replace_element(&section[..fonts_at], "name", theme);
    out = replace_element(&out, "titleLayout", layout);
    let mut rest = &section[fonts_at..];
    while let Some(open) = rest.find("<font") {
        out.push_str(&rest[..open]);
        let close = rest[open..]
            .find("</font>")
            .map_or(rest.len(), |c| open + c + "</font>".len());
        let mut block = rest[open..close].to_string();
        if let Some((family, size)) = font {
            let size = if block.contains("\"MenuHeader\"") {
                size - 1.0
            } else {
                size
            };
            block = replace_element(&block, "name", family);
            block = replace_element(&block, "size", &format!("{}", size.round() as i32));
        }
        out.push_str(&block);
        rest = &rest[close..];
    }
    out.push_str(rest);
    format!("{}{}{}", &rc[..start], out, &rc[end..])
}

/// Openbox's dock, for dockapps, which are PawShell's widgets: the shell
/// takes them out of it as they come. Till then it must take no room: a
/// strut moves the desktop (placed while the first widgets start) aside.
/// Copies made before there was one get PawShell's;
/// one of the user's own keeps all but its strut.
const DOCK: &str = "  <!-- Dockapps are PawShell's widgets: the shell takes them out of this
       dock as they come. Till then the dock takes no room (no strut: the
       desktop is not placed around it; a floating dock would take some
       anyway), under windows. Not hidden: Openbox then places the
       desktop aside of the dock's edge. -->
  <dock>
    <position>TopRight</position>
    <noStrut>yes</noStrut>
    <stacking>Below</stacking>
  </dock>
";

fn with_dock(rc: &str) -> String {
    let Some(start) = rc.find("<dock>") else {
        return match rc.rfind("</openbox_config>") {
            Some(end) => format!("{}{DOCK}{}", &rc[..end], &rc[end..]),
            None => rc.to_string(),
        };
    };
    let Some(end) = rc[start..].find("</dock>").map(|e| start + e) else {
        return rc.to_string();
    };
    let section = &rc[start..end];
    let section = if section.contains("<noStrut>") {
        replace_element(section, "noStrut", "yes")
    } else {
        section.replacen("<dock>", "<dock>\n    <noStrut>yes</noStrut>", 1)
    };
    format!("{}{section}{}", &rc[..start], &rc[end..])
}

/// The first `<tag>…</tag>` in `text` with `value` inside (escaped).
fn replace_element(text: &str, tag: &str, value: &str) -> String {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let Some(a) = text.find(&open) else {
        return text.to_string();
    };
    let Some(b) = text[a..].find(&close).map(|b| a + b) else {
        return text.to_string();
    };
    let value = value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!("{}{open}{value}{}", &text[..a], &text[b..])
}

/// `a` moved towards `b` by `t` (0..1), per channel.
fn mix(a: u32, b: u32, t: f32) -> u32 {
    let channel = |shift: u32| {
        let (x, y) = ((a >> shift & 0xff) as f32, (b >> shift & 0xff) as f32);
        ((x + (y - x) * t).round() as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

fn light(color: u32) -> bool {
    let [_, r, g, b] = color.to_be_bytes();
    0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32 >= 140.0
}

/// The theme: the home desktop's frame colours, else PawShell's (those of
/// libadwaita's windows), with the accent in menus and the switcher.
fn themerc(look: &WindowLook) -> String {
    let c = look.colors.unwrap_or(if look.dark {
        FrameColors {
            title: [0x303030, 0x242424],
            text: [0xffffff, 0x8b8b8b],
            menu: 0x383838,
            menu_text: 0xffffff,
        }
    } else {
        FrameColors {
            title: [0xebebeb, 0xfafafa],
            text: [0x2e2e2e, 0x9a9a9a],
            menu: 0xffffff,
            menu_text: 0x2e2e2e,
        }
    });
    let dark_title = !light(c.title[0]);
    let border = mix(c.title[0], 0, if dark_title { 0.4 } else { 0.15 });
    let accent_text = if light(look.accent) {
        0x000000
    } else {
        0xffffff
    };
    let hex = |color: u32| format!("#{color:06x}");
    let vars = [
        ("BORDER", hex(border)),
        ("TITLE_ACTIVE", hex(c.title[0])),
        ("TITLE_INACTIVE", hex(c.title[1])),
        ("TEXT_ACTIVE", hex(c.text[0])),
        ("TEXT_INACTIVE", hex(c.text[1])),
        ("BUTTON_ACTIVE", hex(mix(c.text[0], c.title[0], 0.1))),
        ("BUTTON_INACTIVE", hex(mix(c.text[1], c.title[1], 0.1))),
        ("HOVER", hex(mix(c.title[0], c.text[0], 0.15))),
        ("PRESSED", hex(mix(c.title[0], c.text[0], 0.25))),
        ("DISABLED", hex(mix(c.title[0], c.text[0], 0.45))),
        ("MENU", hex(c.menu)),
        ("MENU_TEXT", hex(c.menu_text)),
        ("MENU_DIM", hex(mix(c.menu, c.menu_text, 0.5))),
        ("MENU_LINE", hex(mix(c.menu, c.menu_text, 0.15))),
        ("ACCENT", hex(look.accent)),
        ("ACCENT_TEXT", hex(accent_text)),
    ];
    let mut out = include_str!("themerc").to_string();
    for (name, value) in vars {
        out = out.replace(&format!("{{{name}}}"), &value);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::TitleButtons;

    const RC: &str = r#"<openbox_config>
  <theme>
    <name>PawShell-Dark</name>
    <titleLayout>LIMC</titleLayout>
    <font place="ActiveWindow">
      <name>Adwaita Sans</name>
      <size>10</size>
      <weight>bold</weight>
    </font>
    <font place="MenuHeader">
      <name>Adwaita Sans</name>
      <size>9</size>
    </font>
  </theme>
  <desktops><names><name>Desktop</name></names></desktops>
</openbox_config>
"#;

    #[test]
    fn rc_keeps_all_but_what_is_managed() {
        let out = edit_rc(RC, "PawShell", "NDLIMC", Some(("Noto Sans", 11.0)));
        assert!(out.contains("<name>PawShell</name>\n    <titleLayout>NDLIMC</titleLayout>"));
        assert!(out.contains("<name>Noto Sans</name>\n      <size>11</size>\n      <weight>bold"));
        assert!(
            out.contains("\"MenuHeader\">\n      <name>Noto Sans</name>\n      <size>10</size>")
        );
        // Outside <theme>: untouched.
        assert!(out.contains("<names><name>Desktop</name></names>"));
        // No font known: the fonts stay.
        let same = edit_rc(RC, "PawShell-Dark", "LIMC", None);
        assert_eq!(same, RC);
    }

    #[test]
    fn dock_takes_no_room() {
        // None yet: PawShell's, before the end.
        let out = with_dock(RC);
        assert!(out.contains("<noStrut>yes</noStrut>"));
        assert!(out.ends_with("  </dock>\n</openbox_config>\n"));
        // Once there, left as it is.
        assert_eq!(with_dock(&out), out);
        // The user's own: only its strut.
        let own = "<openbox_config><dock><position>Left</position><noStrut>no</noStrut></dock></openbox_config>";
        assert_eq!(
            with_dock(own),
            "<openbox_config><dock><position>Left</position><noStrut>yes</noStrut></dock></openbox_config>"
        );
        let bare = "<openbox_config><dock><position>Left</position></dock></openbox_config>";
        assert!(with_dock(bare).contains("<dock>\n    <noStrut>yes</noStrut><position>Left"));
    }

    #[test]
    fn layouts() {
        use TitleButton::*;
        let look = |left: Vec<TitleButton>, right: Vec<TitleButton>| WindowLook {
            dark: false,
            accent: 0x3584e4,
            font: None,
            buttons: TitleButtons { left, right },
            colors: None,
        };
        assert_eq!(
            layout(&look(
                vec![Menu, AllDesktops],
                vec![Minimize, Maximize, Close]
            )),
            "NDLIMC"
        );
        assert_eq!(layout(&look(vec![], vec![Close])), "LC");
    }

    #[test]
    fn theme_has_every_colour() {
        for dark in [false, true] {
            let look = WindowLook {
                dark,
                accent: 0x3daee9,
                font: None,
                buttons: TitleButtons::default(),
                colors: None,
            };
            let theme = themerc(&look);
            assert!(!theme.contains('{'), "unfilled: {theme}");
            assert!(theme.contains("menu.items.active.bg.color: #3daee9"));
        }
    }
}
