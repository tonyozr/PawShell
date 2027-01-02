//! Virtual desktops, the bare desktop and the host's own places, as X
//! clients know them: EWMH's root properties, and the messages a pager
//! sends the root. The platform has the desktops; the server only tells
//! and asks. Where a client manages windows here (SubstructureRedirect),
//! the messages are its to answer.

use super::{
    ATOM_ATOM, ATOM_CARDINAL, ATOM_WINDOW, Outbox, Property, ROOT, Shared, State, Target, lock,
    property_notify, target,
};
use crate::native::Action;

/// A place of the host's that is not a window: X clients ask for it with a
/// `_PAW_ACTION` message to the root (its first word one of the atoms
/// `_PAW_ACTIONS` on the root lists).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostAction {
    /// The list of all apps.
    Apps,
    /// Notification Center.
    Notifications,
    /// Lock the screen.
    Lock,
    /// The platform's settings of the touchpad.
    Touchpad,
}

impl HostAction {
    pub const ALL: [HostAction; 4] = [Self::Apps, Self::Notifications, Self::Lock, Self::Touchpad];

    pub fn atom(self) -> &'static str {
        match self {
            Self::Apps => "_PAW_ACTION_APPS",
            Self::Notifications => "_PAW_ACTION_NOTIFICATIONS",
            Self::Lock => "_PAW_ACTION_LOCK",
            Self::Touchpad => "_PAW_ACTION_TOUCHPAD",
        }
    }
}

const NUMBER: &str = "_NET_NUMBER_OF_DESKTOPS";
const CURRENT: &str = "_NET_CURRENT_DESKTOP";
const NAMES: &str = "_NET_DESKTOP_NAMES";
/// Where monitors have desktops of their own: the corner of each desktop's
/// monitor (as i3 and sway tell it), and the desktop each monitor shows, in
/// the monitors' order.
const VIEWPORT: &str = "_NET_DESKTOP_VIEWPORT";
const SHOWN: &str = "_PAW_SHOWN_DESKTOPS";
const SHOWING: &str = "_NET_SHOWING_DESKTOP";
/// A message to the root: removes the desktop its first word tells. By
/// EWMH there can only be fewer, which takes the last ones.
const REMOVE: &str = "_PAW_REMOVE_DESKTOP";
/// A message to the root, where monitors have desktops of their own: adds
/// one to the monitor whose corner its first two words are.
const ADD: &str = "_PAW_ADD_DESKTOP";
/// EWMH's word for a window that can go to another desktop. Listed as
/// supported where a `_NET_WM_DESKTOP` message moves windows.
const MOVES: &str = "_NET_WM_ACTION_CHANGE_DESKTOP";
/// Windows of the other desktops: `_NET_CLIENT_LIST` has those here only.
const ELSEWHERE: &str = "_PAW_CLIENT_LIST_ELSEWHERE";
/// The desktop itself, a window for each monitor, and the docks: in no
/// list of windows, but they can be read as those can.
const BACKDROPS: &str = "_PAW_DESKTOP_WINDOWS";
const DOCKS: &str = "_PAW_DOCK_WINDOWS";

/// Those of the properties here the root has: a platform may not tell.
pub(super) fn root_atoms(shared: &Shared) -> Vec<&'static str> {
    let mut names = Vec::new();
    if let Some(desktops) = shared.native.desktops() {
        names.extend([NUMBER, CURRENT, NAMES]);
        if desktops.own.is_some() {
            names.extend([VIEWPORT, SHOWN]);
        }
    }
    if shared.native.showing_desktop().is_some() {
        names.push(SHOWING);
    }
    names
}

/// What else can be asked of the root, which goes with no property of it.
pub(super) fn root_messages(shared: &Shared) -> Vec<&'static str> {
    let native = &shared.native;
    let mut names = Vec::new();
    if native.desktops().is_some() {
        names.extend(native.adds_to_monitors().then_some(ADD));
        names.extend(native.removes_any_desktop().then_some(REMOVE));
        names.extend(native.moves_windows().then_some(MOVES));
    }
    names
}

fn cardinal(value: u32) -> Property {
    cardinals([value].into_iter())
}

fn cardinals(values: impl Iterator<Item = u32>) -> Property {
    let bytes = values.flat_map(u32::to_le_bytes).collect();
    (ATOM_CARDINAL, 32, bytes)
}

fn list(windows: impl Iterator<Item = u32>) -> Property {
    (
        ATOM_WINDOW,
        32,
        windows.flat_map(u32::to_le_bytes).collect(),
    )
}

pub(super) fn root_property(shared: &Shared, name: &str) -> Option<Property> {
    match name {
        NUMBER => Some(cardinal(shared.native.desktops()?.names.len() as u32)),
        CURRENT => Some(cardinal(shared.native.desktops()?.current)),
        NAMES => {
            let mut text = Vec::new();
            for name in shared.native.desktops()?.names {
                text.extend(name.bytes());
                text.push(0);
            }
            let utf8 = shared.state().atoms.intern("UTF8_STRING");
            Some((utf8, 8, text))
        }
        VIEWPORT => {
            let own = shared.native.desktops()?.own?;
            let (screen, monitors) = (shared.native.screen(), shared.native.monitors());
            let corner = |&m: &usize| {
                let at = monitors.get(m).copied().unwrap_or(screen);
                [(at.x - screen.x) as u32, (at.y - screen.y) as u32]
            };
            Some(cardinals(own.monitors.iter().flat_map(corner)))
        }
        SHOWN => {
            let own = shared.native.desktops()?.own?;
            Some(cardinals(own.shown.into_iter()))
        }
        SHOWING => Some(cardinal(shared.native.showing_desktop()?.into())),
        ELSEWHERE => {
            let windows = shared.native.elsewhere();
            let mut state = shared.state();
            Some(list(windows.iter().filter_map(|w| state.listed_id(w))))
        }
        BACKDROPS | DOCKS => {
            let windows = match name {
                BACKDROPS => shared.native.backdrops(),
                _ => shared.native.docks(),
            };
            let mut state = shared.state();
            Some(list(windows.into_iter().map(|id| state.x_id(id))))
        }
        super::gestures::ASSIGNED => super::gestures::assigned(shared),
        _ => None,
    }
}

/// `_NET_WM_DESKTOP` of a platform's window, where there are desktops.
pub(super) fn window_property(shared: &Shared, id: u64) -> Option<Property> {
    shared.native.desktops()?;
    Some(cardinal(shared.native.desktop_of(id).unwrap_or(u32::MAX)))
}

/// Tells who watches the root: other windows are listed now too.
pub(crate) fn changed(shared: &Shared) {
    let mut out = Outbox::new();
    {
        let mut state = shared.state();
        let names = [
            NUMBER,
            NAMES,
            CURRENT,
            VIEWPORT,
            SHOWN,
            "_NET_CLIENT_LIST",
            "_NET_CLIENT_LIST_STACKING",
        ];
        for name in names {
            notify(shared, &mut state, name, &mut out);
        }
    }
    shared.send(out);
}

pub(super) fn notify(shared: &Shared, state: &mut State, name: &str, out: &mut Outbox) {
    let atom = state.atoms.intern(name);
    property_notify(state, ROOT, atom, 0, shared.time(), out);
}

/// Which of its places the host opens for clients.
pub(crate) fn set_actions(shared: &Shared, actions: &[HostAction]) {
    let mut out = Outbox::new();
    {
        let mut state = shared.state();
        let atoms: Vec<u8> = (actions.iter())
            .flat_map(|a| state.atoms.intern(a.atom()).to_le_bytes())
            .collect();
        let list = state.atoms.intern("_PAW_ACTIONS");
        state
            .properties
            .insert((ROOT, list), (ATOM_ATOM, 32, atoms));
        notify(shared, &mut state, "_PAW_ACTIONS", &mut out);
    }
    shared.send(out);
}

/// The platform's window a client means: its own there, or another's.
fn handle_of(shared: &Shared, window: u32) -> Option<u64> {
    match target(shared, window) {
        Some(Target::Native(w)) => Some(w.id),
        Some(Target::Client(id)) => shared.state().handles.get(&id).copied(),
        _ => None,
    }
}

/// A client's message to the root: done here if it is one of a pager's.
pub(super) fn message(shared: &Shared, event: &[u8; 32], out: &mut Outbox) {
    const CLIENT_MESSAGE: u8 = 33;
    const SUBSTRUCTURE_REDIRECT: u32 = 1 << 20;
    if event[0] & 0x7f != CLIENT_MESSAGE {
        return;
    }
    let word = |at: usize| u32::from_le_bytes(event[at..at + 4].try_into().expect("4 bytes"));
    let (window, first) = (word(4), word(12));
    let name = {
        let state = shared.state();
        let managed = (state.root_masks.values()).any(|m| m & SUBSTRUCTURE_REDIRECT != 0);
        match state.atoms.name(word(8)) {
            // The host's, whoever manages windows.
            Some(name) if !managed || name == "_PAW_ACTION" => name.to_string(),
            _ => return,
        }
    };
    match name.as_str() {
        CURRENT => shared.native.switch_desktop(first),
        // None at all is nothing a desktop can be.
        NUMBER if first > 0 => shared.native.set_desktop_count(first),
        REMOVE => shared.native.remove_desktop(first),
        ADD => {
            let corner = (first as i32, word(16) as i32);
            let (screen, monitors) = (shared.native.screen(), shared.native.monitors());
            let at = |m: &crate::native::Rect| (m.x - screen.x, m.y - screen.y) == corner;
            if let Some(monitor) = monitors.iter().position(at) {
                shared.native.add_desktop(monitor);
            }
        }
        SHOWING => {
            shared.native.show_desktop(first != 0);
            notify(shared, &mut shared.state(), SHOWING, out);
        }
        "_NET_WM_DESKTOP" => {
            // All desktops at once is nothing it is asked for here.
            let count = shared.native.desktops().map_or(0, |d| d.names.len());
            if (first as usize) < count
                && let Some(handle) = handle_of(shared, window)
            {
                shared.native.move_to_desktop(handle, first);
            }
        }
        "_NET_ACTIVE_WINDOW" => {
            if let Some(handle) = handle_of(shared, window) {
                shared.native.act(handle, Action::Focus);
            }
        }
        "_PAW_ACTION" => {
            let state = shared.state();
            let asked = state.atoms.name(first);
            let action = HostAction::ALL
                .into_iter()
                .find(|a| Some(a.atom()) == asked);
            drop(state);
            if let (Some(action), Some(host)) = (action, &*lock(&shared.host)) {
                let _ = host.try_send(super::HostEvent::Action(action));
            }
        }
        _ => {}
    }
}
