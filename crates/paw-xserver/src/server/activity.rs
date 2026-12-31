//! Clients that look into others' windows or act on them, for the shell's
//! activity monitor (`paw_core::activity`). Only looked at, never hindered.

use paw_core::activity::x::{self, COPIES, CORE, Display, Extension, Owner};
use paw_core::activity::{Party, Report, Way, Whom, report, wanted};

use super::{CLIENT_ID_MASK, RENDER, ROOT, Shared, State, XINPUT};

struct Sender<'a> {
    state: &'a State,
    client: u32,
}

impl Display for Sender<'_> {
    fn owner(&self, id: u32) -> Owner {
        if id == ROOT {
            Owner::Root
        } else if let Some(window) = self.state.windows.get(&id) {
            if window.owner == self.client {
                Owner::Own
            } else {
                Owner::Other
            }
        } else if self.state.x_to_native.contains_key(&id)
            || (self.state.pixmaps.contains_key(&id)
                && id & !CLIENT_ID_MASK != self.client * (CLIENT_ID_MASK + 1))
        {
            Owner::Other
        } else {
            Owner::None
        }
    }

    fn atom(&self, atom: u32) -> Option<String> {
        self.state.atoms.name(atom).map(str::to_string)
    }

    fn has_focus(&self) -> bool {
        let focus = self.state.focus.and_then(|id| self.state.windows.get(&id));
        focus.is_some_and(|w| w.owner == self.client)
    }
}

pub(super) fn look(shared: &Shared, client: u32, who: &Party, major: u8, minor: u8, body: &[u8]) {
    let extension = match (major, minor) {
        (RENDER, 4) => Some(Extension::Render),
        (XINPUT, 46) => Some(Extension::XInput),
        _ if CORE.contains(&major) || COPIES.contains(&major) => None,
        _ => return,
    };
    if !wanted() {
        return;
    }
    let state = shared.state();
    let sender = Sender {
        state: &state,
        client,
    };
    let Some(seen) = x::look(&sender, extension, major, minor, body) else {
        return;
    };
    let mut handle = None;
    let mut whom = Whom::Everything;
    if let Some(id) = seen.window {
        handle = state.x_to_native.get(&id).copied();
        let top = state.toplevel(id).unwrap_or(id);
        let cardinal = |(kind, _, data): &(u32, u8, Vec<u8>)| {
            let data = data.get(..4)?.try_into().ok()?;
            (*kind == super::ATOM_CARDINAL).then(|| u32::from_le_bytes(data))
        };
        let pid = (state.atoms.find("_NET_WM_PID"))
            .and_then(|atom| state.properties.get(&(top, atom)))
            .and_then(cardinal);
        let name = (state.property_text(top, "_NET_WM_NAME"))
            .or_else(|| state.property_text(top, "WM_NAME"));
        // A window of the shell's own, or of the same program on another
        // connection.
        if pid.is_some_and(|p| p == who.pid) {
            return;
        }
        whom = Whom::App {
            pid: pid.unwrap_or(0),
            name: name.unwrap_or_default(),
        };
    }
    drop(state);
    if let Some(window) = handle.and_then(|h| shared.native.window(h)) {
        if window.pid == who.pid {
            return;
        }
        whom = Whom::App {
            pid: window.pid,
            name: window.title,
        };
    }
    report(Report {
        who: who.clone(),
        deed: seen.deed,
        whom,
        way: Way::X11,
    });
}
