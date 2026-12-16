//! Windows of the desktop: top-levels whose `_NET_WM_WINDOW_TYPE` is
//! `_NET_WM_WINDOW_TYPE_DESKTOP`.
//!
//! The shell's desktop is one surface: the wallpaper at the bottom, the
//! menu bar on top. On another X server a client's desktop window can only
//! go over that surface or under it. Here the server is the compositor, so
//! it gives them to the host to lay into the surface: over the picture,
//! under the menu bar, in their stacking order. They are drawn whole, as
//! any window is; nothing is read from what they draw.

use paw_x11::dockapp::words;

use super::{ROOT, State};

/// A mapped or unmapped top-level is of the desktop type.
pub(super) fn is_desktop(state: &State, id: u32) -> bool {
    let Some(w) = state.windows.get(&id) else {
        return false;
    };
    if w.parent != ROOT
        || w.override_redirect
        || state.tray.contains_key(&id)
        || super::dockapp::is_dockapp_window(state, id)
    {
        return false;
    }
    let (Some(kind), Some(desktop)) = (
        state.atoms.find("_NET_WM_WINDOW_TYPE"),
        state.atoms.find("_NET_WM_WINDOW_TYPE_DESKTOP"),
    ) else {
        return false;
    };
    state
        .properties
        .get(&(id, kind))
        .is_some_and(|(_, _, data)| words(data).contains(&desktop))
}

/// The mapped desktop windows, bottom to top.
pub(super) fn stacked(state: &State) -> Vec<u32> {
    let mut list: Vec<(u64, u32)> = state
        .windows
        .iter()
        .filter(|(_, w)| w.mapped)
        .filter(|&(&id, _)| is_desktop(state, id))
        .map(|(&id, w)| (w.order, id))
        .collect();
    list.sort_unstable();
    list.into_iter().map(|(_, id)| id).collect()
}
