//! Dockapps, by Window Maker's convention (`docs/WIDGETS.md`, The dockapp protocol): a
//! top-level mapped in the withdrawn state (`WM_HINTS`: `StateHint` with
//! `initial_state` 0), or of class `DockApp`. Its icon window, else the
//! window itself, is what is shown, by the host, as a widget; the leader
//! is never shown.
//!
//! PawShell's extension, `_PAW_WIDGET` on the leader (CARDINAL, 32 bits):
//! version (1), flags, the plate's colour (0xAARRGGBB, 0: the shell's
//! own), then the sizes it can take, in 64 px cells, each `cols << 8 |
//! rows`, the first the one it starts at. Flag 1: it redraws at any of
//! them (it hears of the new size through ConfigureNotify on the window
//! shown), so the shell resizes the window instead of scaling what it
//! draws.

use super::{BUTTON_PRESS_MASK, State};

/// WM_HINTS flags.
const STATE_HINT: u32 = 1 << 1;
const ICON_WINDOW_HINT: u32 = 1 << 3;
const WITHDRAWN_STATE: u32 = 0;
/// `_PAW_WIDGET` flags.
const RESIZABLE: u32 = 1;

/// A dockapp the server shows through the host.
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

fn words(data: &[u8]) -> Vec<u32> {
    data.as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect()
}

fn property<'a>(state: &'a State, window: u32, name: &str) -> Option<&'a [u8]> {
    let atom = state.atoms.find(name)?;
    state
        .properties
        .get(&(window, atom))
        .map(|(_, _, data)| data.as_slice())
}

/// NUL-separated strings (WM_CLASS, WM_COMMAND).
fn strings(data: &[u8]) -> Vec<String> {
    let data = data.strip_suffix(&[0]).unwrap_or(data);
    if data.is_empty() {
        return Vec::new();
    }
    data.split(|&b| b == 0)
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect()
}

/// The window to show if `leader` is a dockapp: its icon window, else the
/// leader itself.
pub(super) fn shown_window(state: &State, leader: u32) -> Option<u32> {
    let hints = property(state, leader, "WM_HINTS")
        .map(words)
        .unwrap_or_default();
    let withdrawn = hints.len() >= 3 && hints[0] & STATE_HINT != 0 && hints[2] == WITHDRAWN_STATE;
    let class = property(state, leader, "WM_CLASS")
        .map(strings)
        .and_then(|s| s.get(1).cloned());
    if !withdrawn && class.as_deref() != Some("DockApp") {
        return None;
    }
    let icon = (hints.len() >= 5 && hints[0] & ICON_WINDOW_HINT != 0)
        .then(|| hints[4])
        .filter(|&w| w != 0 && w != leader && state.windows.contains_key(&w));
    Some(icon.unwrap_or(leader))
}

/// What a dockapp's windows say of themselves (`_NET_WM_STATE`), with
/// `_NET_WM_WINDOW_TYPE_DESKTOP` and every desktop: always there, in
/// their place, under windows; no taskbar, pager or window manager takes
/// them for windows.
pub(super) const WIDGET_STATE: [&str; 4] = [
    "_NET_WM_STATE_STICKY",
    "_NET_WM_STATE_BELOW",
    "_NET_WM_STATE_SKIP_TASKBAR",
    "_NET_WM_STATE_SKIP_PAGER",
];

/// Whether a window is a dockapp's: the one shown, or its leader.
pub(super) fn is_dockapp_window(state: &State, id: u32) -> bool {
    state.dockapps.contains_key(&id) || state.dockapps.values().any(|&l| l == id)
}

/// The leader whose icon window `id` is, if that leader is a dockapp.
pub(super) fn leader_of_icon(state: &State, id: u32) -> Option<u32> {
    let atom = state.atoms.find("WM_HINTS")?;
    state
        .properties
        .iter()
        .filter(|((w, a), _)| *a == atom && *w != id)
        .map(|((w, _), _)| *w)
        .find(|&leader| shown_window(state, leader) == Some(id))
}

/// Whether a window or one inside it takes button presses.
fn takes_clicks(state: &State, id: u32) -> bool {
    let Some(w) = state.windows.get(&id) else {
        return false;
    };
    w.masks.values().any(|m| m & BUTTON_PRESS_MASK != 0)
        || !w.xi_masks.is_empty()
        || state
            .children(id)
            .into_iter()
            .any(|c| takes_clicks(state, c))
}

pub(super) fn describe(state: &State, icon: u32) -> Option<DockApp> {
    let leader = *state.dockapps.get(&icon)?;
    let w = state.windows.get(&icon)?;
    let class = property(state, leader, "WM_CLASS")
        .map(strings)
        .unwrap_or_default();
    let widget = property(state, leader, "_PAW_WIDGET")
        .map(words)
        .filter(|w| w.len() >= 3 && w[0] >= 1)
        .map(|w| WidgetHints {
            resizable: w[1] & RESIZABLE != 0,
            plate: Some(w[2]).filter(|&c| c != 0),
            sizes: w[3..]
                .iter()
                .map(|&s| ((s >> 8) as u8, s as u8))
                .filter(|&(c, r)| (1..=8).contains(&c) && (1..=8).contains(&r))
                .collect(),
        });
    Some(DockApp {
        icon,
        leader,
        instance: class.first().cloned().unwrap_or_default(),
        class: class.get(1).cloned().unwrap_or_default(),
        command: property(state, leader, "WM_COMMAND")
            .map(strings)
            .unwrap_or_default(),
        pid: property(state, leader, "_NET_WM_PID")
            .map(words)
            .and_then(|w| w.first().copied()),
        machine: property(state, leader, "WM_CLIENT_MACHINE")
            .map(strings)
            .and_then(|s| s.into_iter().next()),
        width: w.w as u32,
        height: w.h as u32,
        argb: w.argb,
        takes_clicks: takes_clicks(state, icon),
        widget,
    })
}

#[cfg(test)]
mod tests {
    use super::strings;

    #[test]
    fn nul_separated() {
        assert_eq!(strings(b"wmclock\0WMClock\0"), ["wmclock", "WMClock"]);
        assert_eq!(strings(b"a\0\0b"), ["a", "", "b"]);
        assert!(strings(b"").is_empty());
    }
}
