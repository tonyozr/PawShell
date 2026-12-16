//! XEmbed system tray on our server (`_NET_SYSTEM_TRAY_S0`).
//!
//! The older of the two tray protocols: a client sends
//! `SYSTEM_TRAY_REQUEST_DOCK` to the selection owner, and its icon window
//! is embedded. StatusNotifierItem (D-Bus) is the other one. Icons are
//! not shown as windows; the host paints what they draw.

use paw_x11::dockapp::{strings, words};

use super::{HostEvent, Layer, Outbox, SERVER_WINDOW, State};

/// An embedded tray icon.
#[derive(Clone, Debug)]
pub struct TrayApp {
    pub window: u32,
    pub instance: String,
    pub class: String,
    pub tooltip: String,
    pub command: Vec<String>,
    pub width: u32,
    pub height: u32,
}

const TRAY: &str = "_NET_SYSTEM_TRAY_S0";
const OPCODE: &str = "_NET_SYSTEM_TRAY_OPCODE";
/// Request to embed an icon window.
const REQUEST_DOCK: u32 = 0;
const ICON: u16 = 32;

fn prop<'a>(state: &'a State, window: u32, name: &str) -> Option<&'a [u8]> {
    let atom = state.atoms.find(name)?;
    state
        .properties
        .get(&(window, atom))
        .map(|(_, _, data)| data.as_slice())
}

fn text(data: &[u8]) -> String {
    String::from_utf8_lossy(data)
        .trim_end_matches('\0')
        .to_string()
}

/// XEMBED_MAPPED (bit 0 of the second word). No property: the old
/// clients, which the manager shows at once.
pub(super) fn wants_mapped(state: &State, icon: u32) -> bool {
    prop(state, icon, "_XEMBED_INFO")
        .and_then(|data| words(data).get(1).copied())
        .is_none_or(|flags| flags & 1 != 0)
}

/// A top-level the client asked to keep under every window, over the
/// desktop picture (`_NET_WM_STATE_BELOW`).
pub(super) fn is_shade(state: &State, id: u32) -> bool {
    let Some(w) = state.windows.get(&id) else {
        return false;
    };
    if w.parent != super::ROOT || state.tray.contains_key(&id) || state.dockapps.contains_key(&id) {
        return false;
    }
    let Some(below) = state.atoms.find("_NET_WM_STATE_BELOW") else {
        return false;
    };
    prop(state, id, "_NET_WM_STATE")
        .into_iter()
        .flat_map(words)
        .any(|atom| atom == below)
}

/// The tray icon `id` is, walking up from a window drawn into.
pub(super) fn icon_of(state: &State, mut id: u32) -> Option<u32> {
    for _ in 0..64 {
        if state.tray.contains_key(&id) {
            return Some(id);
        }
        id = state.windows.get(&id)?.parent;
        if id == 0 || id == super::ROOT {
            break;
        }
    }
    None
}

pub(super) fn describe(state: &State, icon: u32) -> Option<TrayApp> {
    if !state.tray.contains_key(&icon) {
        return None;
    }
    let w = state.windows.get(&icon)?;
    let class = prop(state, icon, "WM_CLASS")
        .map(strings)
        .unwrap_or_default();
    let tooltip = prop(state, icon, "_NET_WM_NAME")
        .or_else(|| prop(state, icon, "WM_NAME"))
        .map(text)
        .unwrap_or_default();
    Some(TrayApp {
        window: icon,
        instance: class.first().cloned().unwrap_or_default(),
        class: class.get(1).cloned().unwrap_or_default(),
        tooltip,
        command: prop(state, icon, "WM_COMMAND")
            .map(strings)
            .unwrap_or_default(),
        width: w.w as u32,
        height: w.h as u32,
    })
}

/// The colour of a shade window: the fill that covers it, else its
/// background. `0xAARRGGBB`.
pub(crate) fn tint(layers: &[Layer]) -> Option<u32> {
    let layer = layers.last()?;
    let mut color = layer.background.filter(|c| c >> 24 != 0);
    for op in &layer.ops {
        if let crate::draw::Op::Fill {
            x,
            y,
            w,
            h,
            color: c,
        } = op
            && *x <= 0
            && *y <= 0
            && *x + *w as i32 >= layer.width as i32
            && *y + *h as i32 >= layer.height as i32
            && c >> 24 != 0
        {
            color = Some(*c);
        }
    }
    color
}

/// Icons whose windows are gone.
pub(super) fn take_dead(state: &mut State) -> Vec<u32> {
    let dead: Vec<u32> = state
        .tray
        .keys()
        .copied()
        .filter(|id| !state.windows.contains_key(id))
        .collect();
    for id in &dead {
        state.tray.remove(id);
    }
    dead
}

/// `SYSTEM_TRAY_REQUEST_DOCK` aimed at our selection: embed `icon`.
/// `Some` when it was ours to take, with whether the icon is shown.
pub(super) fn dock_request(
    state: &mut State,
    destination: u32,
    event: &[u8],
    out: &mut Outbox,
    time: u32,
) -> Option<(u32, bool)> {
    if event.first().copied().unwrap_or(0) & 0x7f != super::CLIENT_MESSAGE
        || event.get(1) != Some(&32)
        || event.len() < 32
    {
        return None;
    }
    let word = |at: usize| {
        event
            .get(at..at + 4)
            .and_then(|b| b.try_into().ok())
            .map(u32::from_le_bytes)
    };
    let kind = word(8)?;
    let opcode = state.atoms.find(OPCODE)?;
    if kind != opcode {
        return None;
    }
    let selection = state.atoms.find(TRAY)?;
    let owner = state.selections.get(&selection).map(|(w, _)| *w)?;
    if owner != SERVER_WINDOW || (destination != owner && word(4) != Some(owner)) {
        return None;
    }
    // data.l[1] is the opcode, data.l[2] the icon window.
    if word(16) != Some(REQUEST_DOCK) {
        return None;
    }
    let icon = word(20)?;
    let shown = embed(state, icon, out, time)?;
    Some((icon, shown))
}

fn embed(state: &mut State, icon: u32, out: &mut Outbox, time: u32) -> Option<bool> {
    let w = state.windows.get(&icon)?;
    if icon == SERVER_WINDOW || state.tray.contains_key(&icon) {
        return None;
    }
    if w.parent != super::ROOT && w.parent != SERVER_WINDOW {
        return None;
    }
    let owner = w.owner;
    let show = wants_mapped(state, icon);
    let w = state.windows.get_mut(&icon)?;
    w.parent = SERVER_WINDOW;
    w.x = 0;
    w.y = 0;
    w.w = ICON;
    w.h = ICON;
    w.mapped = show;
    state.tray.insert(icon, show);
    super::configure_notify(state, icon, out);
    out.push((owner, reparent(icon, SERVER_WINDOW).into()));
    let embedder = state.atoms.intern("_XEMBED");
    out.push((
        owner,
        client_message(icon, embedder, [time, 0, 0, SERVER_WINDOW, 0]).into(),
    ));
    if show {
        super::expose_tree(state, icon, out);
    }
    log::info!("XEmbed tray icon 0x{icon:x}");
    Some(show)
}

fn reparent(window: u32, parent: u32) -> [u8; 32] {
    let mut e = [0u8; 32];
    e[0] = 21; // ReparentNotify
    e[4..8].copy_from_slice(&window.to_le_bytes());
    e[8..12].copy_from_slice(&window.to_le_bytes());
    e[12..16].copy_from_slice(&parent.to_le_bytes());
    e
}

fn client_message(window: u32, kind: u32, data: [u32; 5]) -> [u8; 32] {
    let mut e = [0u8; 32];
    e[0] = super::CLIENT_MESSAGE;
    e[1] = 32;
    e[4..8].copy_from_slice(&window.to_le_bytes());
    e[8..12].copy_from_slice(&kind.to_le_bytes());
    for (i, v) in data.into_iter().enumerate() {
        e[12 + i * 4..16 + i * 4].copy_from_slice(&v.to_le_bytes());
    }
    e
}

/// Published with the XSETTINGS manager window, the first time it exists.
pub(super) fn claim(state: &mut State) {
    let selection = state.atoms.intern(TRAY);
    state.selections.insert(selection, (SERVER_WINDOW, 0));
    let visual = state.atoms.intern("_NET_SYSTEM_TRAY_VISUAL");
    let orient = state.atoms.intern("_NET_SYSTEM_TRAY_ORIENTATION");
    // VISUALID is predefined atom 32.
    state.properties.insert(
        (SERVER_WINDOW, visual),
        (32, 32, super::VISUAL32.to_le_bytes().to_vec()),
    );
    state.properties.insert(
        (SERVER_WINDOW, orient),
        (super::ATOM_CARDINAL, 32, 0u32.to_le_bytes().to_vec()),
    );
    log::info!("XEmbed system tray ready");
}

/// So a redraw of an icon can be told apart from a shade's.
pub(super) fn note(icon: u32, shown: bool) -> HostEvent {
    if shown {
        HostEvent::Tray(icon)
    } else {
        HostEvent::Unmapped(icon)
    }
}
