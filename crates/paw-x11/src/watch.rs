//! Which X clients look into others' windows or act on them, for the
//! activity monitor (`paw_core::activity`), on the X server the shell runs
//! on. RECORD brings the requests worth looking at, of all clients, and
//! nothing else: no keys, no drawing. X-Resource says whose a client is.
//!
//! Not to be seen this way: CopyArea of the root (too frequent to be
//! recorded), and those who read the display beside the X server.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use paw_core::activity::x::{self, CORE, Display, EXTENSIONS, Extension, Owner};
use paw_core::activity::{Party, Report, Way, Whom, report};
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::record::{self, ConnectionExt as _};
use x11rb::protocol::res::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, Window};
use x11rb::rust_connection::RustConnection;

/// What a piece of the record is.
const FROM_CLIENT: u8 = 1;
const CLIENT_STARTED: u8 = 2;
const CLIENT_DIED: u8 = 3;

/// The window manager and the compositor are asked for no more often.
const MANAGERS: Duration = Duration::from_secs(5);

/// Looks from now on, on a thread of its own.
pub fn start(display: Option<&str>) -> anyhow::Result<()> {
    let watch = Watch::new(display)?;
    std::thread::Builder::new()
        .name("paw-x11-watch".into())
        .spawn(move || {
            if let Err(err) = watch.run() {
                log::info!("X11: who looks at whom is not followed any more: {err:#}");
            }
        })?;
    Ok(())
}

struct Watch {
    /// Where the record comes on: it answers nothing else.
    record: RustConnection,
    ask: RustConnection,
    root: Window,
    /// The bits of an id that are the client's to choose.
    mask: u32,
    context: u32,
    /// Extensions by major opcode.
    extensions: HashMap<u8, Extension>,
    clients: RefCell<HashMap<u32, Party>>,
    atoms: RefCell<HashMap<u32, String>>,
    managers: RefCell<Option<(Instant, Vec<u32>)>>,
}

struct Sender<'a> {
    watch: &'a Watch,
    base: u32,
}

impl Display for Sender<'_> {
    fn owner(&self, id: u32) -> Owner {
        let base = id & !self.watch.mask;
        if id == self.watch.root {
            Owner::Root
        } else if base == self.base {
            Owner::Own
        } else if base == 0 {
            Owner::None
        } else {
            Owner::Other
        }
    }

    fn atom(&self, atom: u32) -> Option<String> {
        if let Some(name) = self.watch.atoms.borrow().get(&atom) {
            return Some(name.clone());
        }
        let reply = self.watch.ask.get_atom_name(atom).ok()?.reply().ok()?;
        let name = String::from_utf8_lossy(&reply.name).into_owned();
        self.watch.atoms.borrow_mut().insert(atom, name.clone());
        Some(name)
    }

    fn has_focus(&self) -> bool {
        let focus = self.watch.ask.get_input_focus().ok();
        let focus = focus.and_then(|c| c.reply().ok()).map(|r| r.focus);
        focus.is_some_and(|w| w & !self.watch.mask == self.base)
    }
}

impl Watch {
    fn new(display: Option<&str>) -> anyhow::Result<Watch> {
        let (record, _) = RustConnection::connect(display)?;
        let (ask, screen) = RustConnection::connect(display)?;
        ask.record_query_version(1, 13)?.reply()?;
        ask.res_query_version(1, 2)?.reply()?;
        let mut extensions = HashMap::new();
        let mut ranges: Vec<record::Range> = Vec::new();
        for major in CORE {
            ranges.push(record::Range {
                core_requests: record::Range8 {
                    first: *major,
                    last: *major,
                },
                ..Default::default()
            });
        }
        for (extension, minor) in EXTENSIONS {
            let name = match extension {
                Extension::Shm => "MIT-SHM",
                Extension::Composite => "Composite",
                Extension::Render => "RENDER",
                Extension::XInput => "XInputExtension",
                Extension::XTest => "XTEST",
                Extension::Record => "RECORD",
            };
            let Some(info) = ask.extension_information(name)? else {
                continue;
            };
            let major = info.major_opcode;
            extensions.insert(major, *extension);
            ranges.push(record::Range {
                ext_requests: record::ExtRange {
                    major: record::Range8 {
                        first: major,
                        last: major,
                    },
                    minor: record::Range16 {
                        first: u16::from(*minor),
                        last: u16::from(*minor),
                    },
                },
                ..Default::default()
            });
        }
        ranges.push(record::Range {
            client_started: true,
            client_died: true,
            ..Default::default()
        });
        let context = ask.generate_id()?;
        let all = [record::CS::ALL_CLIENTS.into()];
        ask.record_create_context(context, 0, &all, &ranges)?
            .check()?;
        let setup = ask.setup();
        let (root, mask) = (setup.roots[screen].root, setup.resource_id_mask);
        Ok(Watch {
            record,
            ask,
            root,
            mask,
            context,
            extensions,
            clients: RefCell::default(),
            atoms: RefCell::default(),
            managers: RefCell::default(),
        })
    }

    fn run(&self) -> anyhow::Result<()> {
        for reply in self.record.record_enable_context(self.context)? {
            let reply = reply?;
            let base = reply.xid_base;
            match reply.category {
                // Known at once: it may be gone before it does anything.
                CLIENT_STARTED => drop(self.client(base)),
                CLIENT_DIED => drop(self.clients.borrow_mut().remove(&base)),
                // Of the other byte order: from another machine.
                FROM_CLIENT if !reply.client_swapped => self.requests(base, &reply.data),
                _ => {}
            }
        }
        anyhow::bail!("the record ended")
    }

    fn client(&self, base: u32) -> Party {
        if let Some(known) = self.clients.borrow().get(&base) {
            return known.clone();
        }
        let party = self.pid(base).map(crate::process::party);
        let party = party.unwrap_or_default();
        // One of another machine, or not said yet.
        if party.pid != 0 {
            self.clients.borrow_mut().insert(base, party.clone());
        }
        party
    }

    /// The process a client, or a window's client, is.
    fn pid(&self, id: u32) -> Option<u32> {
        let spec = res::ClientIdSpec {
            client: id,
            mask: res::ClientIdMask::LOCAL_CLIENT_PID,
        };
        let reply = self.ask.res_query_client_ids(&[spec]).ok()?.reply().ok()?;
        let pid = reply.ids.first()?.value.first().copied()?;
        (pid > 0).then_some(pid)
    }

    /// One request after another, as they were sent.
    fn requests(&self, base: u32, mut data: &[u8]) {
        while data.len() >= 4 {
            let word = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
            let (major, minor) = (data[0], data[1]);
            let short = usize::from(u16::from_le_bytes([data[2], data[3]]));
            // BIG-REQUESTS: the length follows.
            let (units, head) = match short {
                0 if data.len() >= 8 => (word(4) as usize, 8),
                0 => return,
                units => (units, 4),
            };
            let len = (units * 4).clamp(head, data.len());
            self.request(base, major, minor, &data[head..len]);
            data = &data[len..];
        }
    }

    fn request(&self, base: u32, major: u8, minor: u8, body: &[u8]) {
        let sender = Sender { watch: self, base };
        let extension = self.extensions.get(&major).copied();
        let Some(seen) = x::look(&sender, extension, major, minor, body) else {
            return;
        };
        if self.is_manager(base) {
            return;
        }
        let whom = match seen.window {
            Some(window) => Whom::App {
                pid: self.pid(window).unwrap_or(0),
                name: self.name(window),
            },
            None => Whom::Everything,
        };
        report(Report {
            who: self.client(base),
            deed: seen.deed,
            whom,
            way: Way::X11,
        });
    }

    /// The window manager and the compositor: it is their work.
    fn is_manager(&self, base: u32) -> bool {
        let mut known = self.managers.borrow_mut();
        if known.as_ref().is_none_or(|(at, _)| at.elapsed() > MANAGERS) {
            let owner = |name: &str| {
                let atom = self.ask.intern_atom(false, name.as_bytes()).ok()?;
                let atom = atom.reply().ok()?.atom;
                let owner = self.ask.get_selection_owner(atom).ok()?.reply().ok()?.owner;
                (owner != 0).then_some(owner)
            };
            let check = || {
                let atom = self.ask.intern_atom(false, b"_NET_SUPPORTING_WM_CHECK");
                let atom = atom.ok()?.reply().ok()?.atom;
                let kind = AtomEnum::WINDOW;
                let window = self.ask.get_property(false, self.root, atom, kind, 0, 1);
                window.ok()?.reply().ok()?.value32()?.next()
            };
            let all = [owner("WM_S0"), owner("_NET_WM_CM_S0"), check()];
            let bases = all.into_iter().flatten().map(|w| w & !self.mask).collect();
            *known = Some((Instant::now(), bases));
        }
        known.as_ref().is_some_and(|(_, all)| all.contains(&base))
    }

    /// The title of the window something is in.
    fn name(&self, mut window: Window) -> String {
        for _ in 0..6 {
            let title =
                self.ask
                    .get_property(false, window, AtomEnum::WM_NAME, AtomEnum::ANY, 0, 64);
            let title = title.ok().and_then(|c| c.reply().ok());
            if let Some(title) = title.filter(|t| !t.value.is_empty()) {
                return String::from_utf8_lossy(&title.value).into_owned();
            }
            let up = self
                .ask
                .query_tree(window)
                .ok()
                .and_then(|c| c.reply().ok());
            match up {
                Some(tree) if tree.parent != self.root && tree.parent != 0 => window = tree.parent,
                _ => break,
            }
        }
        String::new()
    }
}
