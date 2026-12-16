//! Passive grabs: GrabKey and GrabButton. A press that matches one (the
//! key or button, the modifiers) inside its window makes it active, as
//! GrabKeyboard or GrabPointer would, until that key or every button is up.
//! The outermost matching window wins, as in X.
//!
//! Keys reach the server only while one of its windows has the host's
//! keyboard: a grab on the root catches a key in any of them, not in the
//! platform's other windows.

use super::{CursorShape, ROOT, State};

/// AnyKey / AnyButton.
const ANY: u8 = 0;
const ANY_MODIFIER: u16 = 0x8000;
/// The modifier bits (Shift, Lock, Control, Mod1-5); buttons do not count.
const MODIFIERS: u16 = 0xff;

#[derive(Clone, Debug)]
pub(super) struct KeyGrab {
    pub window: u32,
    pub client: u32,
    pub key: u8,
    pub modifiers: u16,
    /// Kept as asked; events go to the grab window either way.
    #[allow(dead_code)]
    pub owner_events: bool,
}

#[derive(Clone, Debug)]
pub(super) struct ButtonGrab {
    pub window: u32,
    pub client: u32,
    pub button: u8,
    pub modifiers: u16,
    pub mask: u32,
    #[allow(dead_code)]
    pub owner_events: bool,
    pub cursor: Option<CursorShape>,
}

fn matches(want: u8, want_mods: u16, got: u8, mods: u16) -> bool {
    (want == ANY || want == got) && (want_mods == ANY_MODIFIER || want_mods == mods & MODIFIERS)
}

/// False when another client holds that same grab (BadAccess).
pub(super) fn grab_key(state: &mut State, grab: KeyGrab) -> bool {
    let same =
        |g: &KeyGrab| g.window == grab.window && g.key == grab.key && g.modifiers == grab.modifiers;
    if state
        .key_grabs
        .iter()
        .any(|g| same(g) && g.client != grab.client)
    {
        return false;
    }
    state.key_grabs.retain(|g| !same(g));
    state.key_grabs.push(grab);
    true
}

pub(super) fn ungrab_key(state: &mut State, client: u32, window: u32, key: u8, modifiers: u16) {
    state.key_grabs.retain(|g| {
        !(g.client == client
            && g.window == window
            && (key == ANY || g.key == key)
            && (modifiers == ANY_MODIFIER || g.modifiers == modifiers))
    });
}

/// False when another client holds that same grab (BadAccess).
pub(super) fn grab_button(state: &mut State, grab: ButtonGrab) -> bool {
    let same = |g: &ButtonGrab| {
        g.window == grab.window && g.button == grab.button && g.modifiers == grab.modifiers
    };
    if state
        .button_grabs
        .iter()
        .any(|g| same(g) && g.client != grab.client)
    {
        return false;
    }
    state.button_grabs.retain(|g| !same(g));
    state.button_grabs.push(grab);
    true
}

pub(super) fn ungrab_button(
    state: &mut State,
    client: u32,
    window: u32,
    button: u8,
    modifiers: u16,
) {
    state.button_grabs.retain(|g| {
        !(g.client == client
            && g.window == window
            && (button == ANY || g.button == button)
            && (modifiers == ANY_MODIFIER || g.modifiers == modifiers))
    });
}

/// The root, then `window`'s ancestors from its top-level down to it.
fn outermost_first(state: &State, window: u32) -> Vec<u32> {
    let mut chain = Vec::new();
    let mut id = window;
    for _ in 0..64 {
        chain.insert(0, id);
        match state.windows.get(&id) {
            Some(w) if w.parent != ROOT => id = w.parent,
            _ => break,
        }
    }
    chain.insert(0, ROOT);
    chain
}

/// The key grab a press of `key` with `mods` activates, the focus being
/// in `focus`: (window, client).
pub(super) fn key_grab_for(state: &State, focus: u32, key: u8, mods: u16) -> Option<(u32, u32)> {
    outermost_first(state, focus).into_iter().find_map(|w| {
        state
            .key_grabs
            .iter()
            .find(|g| g.window == w && matches(g.key, g.modifiers, key, mods))
            .map(|g| (g.window, g.client))
    })
}

/// The button grab a press of `button` with `mods` activates along `path`
/// (the top-level down to the deepest window under the pointer).
pub(super) fn button_grab_for(
    state: &State,
    path: &[u32],
    button: u8,
    mods: u16,
) -> Option<ButtonGrab> {
    std::iter::once(ROOT)
        .chain(path.iter().copied())
        .find_map(|w| {
            state
                .button_grabs
                .iter()
                .find(|g| g.window == w && matches(g.button, g.modifiers, button, mods))
        })
        .cloned()
}

/// Grabs of clients and windows that are gone.
pub(super) fn forget(state: &mut State, client: Option<u32>) {
    let State {
        key_grabs,
        button_grabs,
        windows,
        ..
    } = state;
    let alive = |window: u32, owner: u32| {
        (window == ROOT || windows.contains_key(&window)) && Some(owner) != client
    };
    key_grabs.retain(|g| alive(g.window, g.client));
    button_grabs.retain(|g| alive(g.window, g.client));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_key_and_any_modifier_match() {
        assert!(matches(ANY, ANY_MODIFIER, 38, 0x45));
        assert!(matches(38, 0x40, 38, 0x40 | 0x100)); // a button held
        assert!(!matches(38, 0x40, 38, 0x41));
        assert!(!matches(39, ANY_MODIFIER, 38, 0));
    }
}
