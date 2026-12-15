//! Dockapps, by Window Maker's convention (`docs/WIDGETS.md`, The dockapp
//! protocol): what a dockapp is and what it says of itself, as read from
//! its leader's properties. Shared by PawShell's own X server
//! (`paw-xserver`) and by the host of dockapps on another X server
//! ([`crate::dockapps`]).
//!
//! A dockapp is a top-level mapped in the withdrawn state (`WM_HINTS`:
//! `StateHint` with `initial_state` 0), or of class `DockApp`. Its icon
//! window, else the window itself, is what is shown, as a widget; the
//! leader is never shown.
//!
//! PawShell's extension, `_PAW_WIDGET` on the leader (CARDINAL, 32 bits):
//! version (1), flags, the plate's colour (0xAARRGGBB, 0: the shell's
//! own), then the sizes it can take, in 64 px cells, each `cols << 8 |
//! rows`, the first the one it starts at. Flag 1: it redraws at any of
//! them (it hears of the new size through ConfigureNotify on the window
//! shown), so the shell resizes the window instead of scaling what it
//! draws.

/// WM_HINTS flags.
const STATE_HINT: u32 = 1 << 1;
const ICON_WINDOW_HINT: u32 = 1 << 3;
const WITHDRAWN_STATE: u32 = 0;
/// `_PAW_WIDGET` flags.
const RESIZABLE: u32 = 1;

/// A dockapp shown as a widget.
#[derive(Clone, Debug)]
pub struct DockApp {
    /// The window shown (its icon window, or the leader itself).
    pub icon: u32,
    pub leader: u32,
    /// WM_CLASS: instance and class.
    pub instance: String,
    pub class: String,
    /// WM_COMMAND: how to start it again.
    pub command: Vec<String>,
    /// _NET_WM_PID and WM_CLIENT_MACHINE: whose process it is.
    pub pid: Option<u32>,
    pub machine: Option<String>,
    /// The size of the window shown.
    pub width: u32,
    pub height: u32,
    /// 32-bit: see-through where it draws nothing.
    pub argb: bool,
    /// Its windows take button presses: clicks are the app's.
    pub takes_clicks: bool,
    /// What `_PAW_WIDGET` says, if it is there.
    pub widget: Option<WidgetHints>,
}

/// PawShell's extension, from `_PAW_WIDGET`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WidgetHints {
    /// It redraws at any of its sizes.
    pub resizable: bool,
    /// The plate's colour (0xAARRGGBB), if not the shell's.
    pub plate: Option<u32>,
    /// Sizes in 64 px cells (columns, rows), the first to start with.
    pub sizes: Vec<(u8, u8)>,
}

/// 32-bit values of a property, as the server's byte order has them
/// (little-endian: ours, and every X server PawShell meets).
pub fn words(data: &[u8]) -> Vec<u32> {
    data.as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect()
}

/// NUL-separated strings (WM_CLASS, WM_COMMAND).
pub fn strings(data: &[u8]) -> Vec<String> {
    let data = data.strip_suffix(&[0]).unwrap_or(data);
    if data.is_empty() {
        return Vec::new();
    }
    data.split(|&b| b == 0)
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect()
}

/// If a window with these `WM_HINTS` (as words) and class is a dockapp's
/// leader: `Some` of its icon window (0: none, the leader is shown).
pub fn shown_by(hints: &[u32], class: Option<&str>) -> Option<u32> {
    let withdrawn = hints.len() >= 3 && hints[0] & STATE_HINT != 0 && hints[2] == WITHDRAWN_STATE;
    if !withdrawn && class != Some("DockApp") {
        return None;
    }
    Some(if hints.len() >= 5 && hints[0] & ICON_WINDOW_HINT != 0 {
        hints[4]
    } else {
        0
    })
}

/// `_PAW_WIDGET`, as words.
pub fn widget_hints(words: &[u32]) -> Option<WidgetHints> {
    (words.len() >= 3 && words[0] >= 1).then(|| WidgetHints {
        resizable: words[1] & RESIZABLE != 0,
        plate: Some(words[2]).filter(|&c| c != 0),
        sizes: words[3..]
            .iter()
            .map(|&s| ((s >> 8) as u8, s as u8))
            .filter(|&(c, r)| (1..=8).contains(&c) && (1..=8).contains(&r))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nul_separated() {
        assert_eq!(strings(b"wmclock\0WMClock\0"), ["wmclock", "WMClock"]);
        assert_eq!(strings(b"a\0\0b"), ["a", "", "b"]);
        assert!(strings(b"").is_empty());
    }

    #[test]
    fn recognised() {
        // StateHint | IconWindowHint, withdrawn, icon window 7.
        let hints = [STATE_HINT | ICON_WINDOW_HINT, 0, 0, 0, 7];
        assert_eq!(shown_by(&hints, None), Some(7));
        // Withdrawn but no StateHint: an empty field, not a dockapp.
        assert_eq!(shown_by(&[0, 0, 0], None), None);
        assert_eq!(shown_by(&[], Some("DockApp")), Some(0));
        assert_eq!(shown_by(&[STATE_HINT, 0, 1], Some("XTerm")), None);
    }

    #[test]
    fn paw_widget() {
        let h = widget_hints(&[1, 1, 0, 0x0202, 0x0101, 0x0900]).unwrap();
        assert!(h.resizable);
        assert_eq!(h.plate, None);
        assert_eq!(h.sizes, [(2, 2), (1, 1)]);
        assert_eq!(widget_hints(&[0, 1, 0]), None);
    }
}
