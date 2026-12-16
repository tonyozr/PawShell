//! XDND source for a desktop icon. GPUI retains the original button grab;
//! our own unmapped window owns XdndSelection and serves text/uri-list.
use std::{
    path::Path,
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{Event, xproto::*},
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

x11rb::atom_manager! {
    Atoms: Cookies {
        XdndAware, XdndEnter, XdndLeave, XdndPosition, XdndStatus,
        XdndSelection, XdndActionCopy, XdndActionMove, XdndDrop, XdndFinished,
        TARGETS,
    }
}

fn file_uri(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut uri = String::from("file://");
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char)
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri.push_str("\r\n");
    uri
}

pub struct FileDrag {
    conn: RustConnection,
    atoms: Atoms,
    root: Window,
    source: Window,
    desktop: Window,
    dock: Window,
    uri_type: Atom,
    uri: String,
    target: Window,
    accepted: Option<bool>,
    outside: bool,
    offered: bool,
}

impl FileDrag {
    pub fn new(desktop: Window, dock: Window, path: &Path) -> anyhow::Result<Self> {
        let (conn, index) = RustConnection::connect(None)?;
        let root = conn.setup().roots[index].root;
        let atoms = Atoms::new(&conn)?.reply()?;
        let source = conn.generate_id()?;
        conn.create_window(
            0,
            source,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new(),
        )?;
        let uri_type = conn.intern_atom(false, b"text/uri-list")?.reply()?.atom;
        Ok(Self {
            conn,
            atoms,
            root,
            source,
            desktop,
            dock,
            uri_type,
            uri: file_uri(path.as_os_str().as_encoded_bytes()),
            target: 0,
            accepted: None,
            outside: false,
            offered: false,
        })
    }

    fn send(&self, kind: Atom, data: [u32; 5]) -> anyhow::Result<()> {
        let event = ClientMessageEvent::new(32, self.target, kind, data);
        self.conn
            .send_event(false, self.target, EventMask::NO_EVENT, event)?;
        self.conn.flush()?;
        Ok(())
    }

    /// Walk through a reparenting WM's frame to the actual XDND client.
    pub fn update(&mut self, copy: bool) -> anyhow::Result<()> {
        self.poll()?;
        let pointer = self.conn.query_pointer(self.root)?.reply()?;
        let mut window = pointer.child;
        let mut target = 0;
        let mut version = 0;
        self.outside = false;
        for _ in 0..16 {
            if window == 0 || window == self.desktop || window == self.dock {
                self.outside = false;
                break;
            }
            self.outside = true;
            let info = self
                .conn
                .get_property(false, window, self.atoms.XdndAware, AtomEnum::ANY, 0, 1)?
                .reply()?;
            if let Some(v) = info.value32().and_then(|mut data| data.next())
                && v >= 3
            {
                target = window;
                version = v.min(5);
                break;
            }
            window = self.conn.query_pointer(window)?.reply()?.child;
            if window == 0 {
                break;
            }
        }
        if target != self.target {
            self.leave();
            self.target = target;
            if target != 0 {
                self.conn.set_selection_owner(
                    self.source,
                    self.atoms.XdndSelection,
                    x11rb::CURRENT_TIME,
                )?;
                self.send(
                    self.atoms.XdndEnter,
                    [self.source, version << 24, self.uri_type, 0, 0],
                )?;
            }
        }
        if target != 0 {
            let xy = ((pointer.root_x as u16 as u32) << 16) | pointer.root_y as u16 as u32;
            let action = if copy {
                self.atoms.XdndActionCopy
            } else {
                self.atoms.XdndActionMove
            };
            self.send(
                self.atoms.XdndPosition,
                [self.source, 0, xy, x11rb::CURRENT_TIME, action],
            )?;
        }
        Ok(())
    }

    fn leave(&mut self) {
        if self.target != 0 && !self.offered {
            let _ = self.send(self.atoms.XdndLeave, [self.source, 0, 0, 0, 0]);
        }
        self.target = 0;
        self.accepted = None;
    }

    pub fn outside(&self) -> bool {
        self.outside
    }

    pub fn poll(&mut self) -> anyhow::Result<bool> {
        while let Some(event) = self.conn.poll_for_event()? {
            match event {
                Event::ClientMessage(e)
                    if e.window == self.source && e.data.as_data32()[0] == self.target =>
                {
                    if e.type_ == self.atoms.XdndStatus {
                        self.accepted = Some(e.data.as_data32()[1] & 1 != 0)
                    }
                    if e.type_ == self.atoms.XdndFinished {
                        return Ok(true);
                    }
                }
                Event::SelectionClear(_) => return Ok(true),
                Event::SelectionRequest(e)
                    if e.selection == self.atoms.XdndSelection && self.target != 0 =>
                {
                    let mut property = if e.property == 0 {
                        e.target
                    } else {
                        e.property
                    };
                    if e.target == self.uri_type {
                        self.conn.change_property8(
                            PropMode::REPLACE,
                            e.requestor,
                            property,
                            self.uri_type,
                            self.uri.as_bytes(),
                        )?;
                    } else if e.target == self.atoms.TARGETS {
                        self.conn.change_property32(
                            PropMode::REPLACE,
                            e.requestor,
                            property,
                            AtomEnum::ATOM,
                            &[self.uri_type, self.atoms.TARGETS],
                        )?;
                    } else {
                        property = 0
                    }
                    self.conn.send_event(
                        false,
                        e.requestor,
                        EventMask::NO_EVENT,
                        SelectionNotifyEvent {
                            response_type: SELECTION_NOTIFY_EVENT,
                            sequence: 0,
                            time: e.time,
                            requestor: e.requestor,
                            selection: e.selection,
                            target: e.target,
                            property,
                        },
                    )?;
                    self.conn.flush()?;
                }
                _ => {}
            }
        }
        Ok(false)
    }

    /// A target may ask for the file URI only after receiving XdndDrop.
    /// The receiving file manager performs the move. Never unlink the source.
    pub fn finish(mut self) -> anyhow::Result<()> {
        if self.target == 0 {
            return Ok(());
        }
        let start = Instant::now();
        while self.accepted.is_none() && start.elapsed() < Duration::from_millis(350) {
            if self.poll()? {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if self.accepted != Some(true) {
            return Ok(());
        }
        self.send(
            self.atoms.XdndDrop,
            [self.source, 0, x11rb::CURRENT_TIME, 0, 0],
        )?;
        self.offered = true;
        while start.elapsed() < Duration::from_secs(8) {
            if self.poll()? {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}
impl Drop for FileDrag {
    fn drop(&mut self) {
        self.leave();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn uri_escapes_special_bytes() {
        assert_eq!(
            super::file_uri("/tmp/я #%.txt".as_bytes()),
            "file:///tmp/%D1%8F%20%23%25.txt\r\n"
        );
    }
}
