//! Dockapps on our server: which top-levels are dockapps and what they
//! say of themselves. What a dockapp is, and `_PAW_WIDGET`:
//! `paw_x11::dockapp`.

pub use paw_x11::dockapp::{DockApp, WidgetHints};
use paw_x11::dockapp::{strings, widget_hints, words};

use super::{BUTTON_PRESS_MASK, State};

fn property<'a>(state: &'a State, window: u32, name: &str) -> Option<&'a [u8]> {
    let atom = state.atoms.find(name)?;
    state
        .properties
        .get(&(window, atom))
        .map(|(_, _, data)| data.as_slice())
}

/// The window to show if `leader` is a dockapp: its icon window, else the
/// leader itself.
pub(super) fn shown_window(state: &State, leader: u32) -> Option<u32> {
    let hints = property(state, leader, "WM_HINTS")
        .map(words)
        .unwrap_or_default();
    let class = property(state, leader, "WM_CLASS")
        .map(strings)
        .and_then(|s| s.get(1).cloned());
    let icon = paw_x11::dockapp::shown_by(&hints, class.as_deref())?;
    Some(
        Some(icon)
            .filter(|&w| w != 0 && w != leader && state.windows.contains_key(&w))
            .unwrap_or(leader),
    )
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
        .and_then(|w| widget_hints(&w));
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
