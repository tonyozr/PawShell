//! XEmbed system tray. A separate connection keeps tray clients out of
//! the widget list while sharing the Composite, Damage and input code.
use super::*;
use paw_core::{EventSender, IconData, ShellEvent, TrayClick, TrayIcon};
use std::sync::OnceLock;
use x11rb::protocol::xproto::{ClientMessageEvent, PropMode};
use x11rb::wrapper::ConnectionExt as _;

static HOST: OnceLock<DockHost> = OnceLock::new();
const SIZE: u32 = 32;

pub(super) struct Manager {
    pub(super) selection: u32,
    owner: Window,
    opcode: u32,
    embed: u32,
    pub(super) info: u32,
}

impl Manager {
    pub(super) fn claim(c: &RustConnection, screen: usize) -> anyhow::Result<Self> {
        let s = &c.setup().roots[screen];
        let atom = |name: &str| -> anyhow::Result<u32> {
            Ok(c.intern_atom(false, name.as_bytes())?.reply()?.atom)
        };
        let selection = atom(&format!("_NET_SYSTEM_TRAY_S{screen}"))?;
        let owner = c.generate_id()?;
        c.create_window(
            0,
            owner,
            s.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().override_redirect(1),
        )?;
        let visual = s
            .allowed_depths
            .iter()
            .find(|d| d.depth == 32)
            .and_then(|d| d.visuals.first())
            .map_or(s.root_visual, |v| v.visual_id);
        c.change_property32(
            PropMode::REPLACE,
            owner,
            atom("_NET_SYSTEM_TRAY_VISUAL")?,
            AtomEnum::VISUALID,
            &[visual],
        )?;
        c.change_property32(
            PropMode::REPLACE,
            owner,
            atom("_NET_SYSTEM_TRAY_ORIENTATION")?,
            AtomEnum::CARDINAL,
            &[0],
        )?;
        // Check and claim atomically. An error drops this connection.
        c.grab_server()?;
        anyhow::ensure!(
            c.get_selection_owner(selection)?.reply()?.owner == NONE,
            "another tray is running"
        );
        c.set_selection_owner(owner, selection, CURRENT_TIME)?;
        c.ungrab_server()?;
        anyhow::ensure!(
            c.get_selection_owner(selection)?.reply()?.owner == owner,
            "lost tray selection"
        );
        c.send_event(
            false,
            s.root,
            EventMask::STRUCTURE_NOTIFY,
            ClientMessageEvent::new(
                32,
                s.root,
                atom("MANAGER")?,
                [CURRENT_TIME, selection, owner, 0, 0],
            ),
        )?;
        Ok(Self {
            selection,
            owner,
            opcode: atom("_NET_SYSTEM_TRAY_OPCODE")?,
            embed: atom("_XEMBED")?,
            info: atom("_XEMBED_INFO")?,
        })
    }
}

impl Shared {
    /// XEMBED_MAPPED is bit zero of the second word. Old clients
    /// without the property expect the manager to show them immediately.
    pub(super) fn sync_mapped(&self, icon: Window) {
        let Some(t) = &self.tray else { return };
        let mapped = self
            .property(icon, t.info, 2)
            .and_then(|v| dockapp::words(&v).get(1).copied())
            .is_none_or(|flags| flags & 1 != 0);
        let mut apps = self.apps();
        let Some(h) = apps.get_mut(&icon) else { return };
        if h.mapped == mapped {
            return;
        }
        h.mapped = mapped;
        h.frame = None;
        if mapped {
            h.dirty = true;
            let _ = self.conn.map_window(icon);
        } else {
            let _ = self.conn.unmap_window(icon);
            self.send(DockEvent::Gone(icon));
        }
    }

    pub(super) fn dock_tray(&self, e: ClientMessageEvent) -> anyhow::Result<()> {
        let Some(t) = &self.tray else { return Ok(()) };
        let [time, opcode, icon, _, _] = e.data.as_data32();
        if e.window != t.owner
            || e.type_ != t.opcode
            || e.format != 32
            || icon == t.owner
            || opcode != 0
            || self.apps().contains_key(&icon)
        {
            return Ok(());
        }
        let c = &self.conn;
        if c.get_selection_owner(t.selection)?.reply()?.owner != t.owner
            || c.query_tree(icon)?.reply()?.parent != self.root
        {
            return Ok(());
        }
        c.configure_window(icon, &ConfigureWindowAux::new().width(SIZE).height(SIZE))?;
        self.adopt(icon, icon)?;
        c.change_window_attributes(
            icon,
            &ChangeWindowAttributesAux::new()
                .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE),
        )?;
        self.sync_mapped(icon);
        let holder = self.apps()[&icon].holder;
        // XEMBED_EMBEDDED_NOTIFY, protocol version 0.
        c.send_event(
            false,
            icon,
            EventMask::NO_EVENT,
            ClientMessageEvent::new(32, icon, t.embed, [time, 0, 0, holder, 0]),
        )?;
        Ok(())
    }
}

pub fn start(display: Option<&str>, events: EventSender) -> anyhow::Result<()> {
    let (host, rx) = connect(display, true)?;
    let _ = HOST.set(host.clone());
    std::thread::Builder::new()
        .name("paw-xembed".into())
        .spawn(move || {
            while let Ok(event) = rx.recv_blocking() {
                let event = match event {
                    DockEvent::Gone(w) => ShellEvent::TrayRemoved(w.into()),
                    DockEvent::Added(w) | DockEvent::Changed(w) => {
                        let (Some(app), Some(frame)) = (host.dockapp(w), host.frame(w)) else {
                            continue;
                        };
                        let mut bgra = frame.bgra.clone();
                        for [b, g, r, a] in bgra.as_chunks_mut::<4>().0 {
                            if *a != 0 && *a != 255 {
                                for channel in [b, g, r] {
                                    *channel = ((*channel as u16 * 255) / *a as u16).min(255) as u8;
                                }
                            }
                        }
                        let name = if app.class.is_empty() {
                            app.instance.clone()
                        } else {
                            app.class
                        };
                        ShellEvent::TrayUpserted(TrayIcon {
                            id: w.into(),
                            key: format!("xembed:{name}#{}", app.instance),
                            tooltip: name.clone(),
                            app: name,
                            icon: Some(IconData {
                                width: frame.width,
                                height: frame.height,
                                bgra,
                            }),
                            command: if !app.command.is_empty() {
                                Some(app.command.clone())
                            } else {
                                app.pid.and_then(crate::dockapp::process_command)
                            },
                        })
                    }
                };
                if events.send_blocking(event).is_err() {
                    break;
                }
            }
        })?;
    Ok(())
}

pub fn click(icon: u32, kind: TrayClick) {
    if let Some(host) = HOST.get() {
        let button = if matches!(kind, TrayClick::Secondary) {
            3
        } else {
            1
        };
        for what in [
            Pointer::Move,
            Pointer::Press(button),
            Pointer::Release(button),
            Pointer::Leave,
        ] {
            host.pointer(icon, what, 16, 16, 0);
        }
    }
}

#[test]
#[ignore = "run on an isolated X server with Composite and Damage"]
fn embed_and_remove() -> anyhow::Result<()> {
    let (tx, rx) = async_channel::unbounded();
    start(None, tx.clone())?;
    assert!(start(None, tx).is_err());
    let (c, screen) = RustConnection::connect(None)?;
    let root = c.setup().roots[screen].root;
    let selection = c
        .intern_atom(false, format!("_NET_SYSTEM_TRAY_S{screen}").as_bytes())?
        .reply()?
        .atom;
    let owner = c.get_selection_owner(selection)?.reply()?.owner;
    let opcode = c
        .intern_atom(false, b"_NET_SYSTEM_TRAY_OPCODE")?
        .reply()?
        .atom;
    let embed = c.intern_atom(false, b"_XEMBED")?.reply()?.atom;
    let w = c.generate_id()?;
    c.create_window(
        0,
        w,
        root,
        0,
        0,
        20,
        20,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new()
            .background_pixel(0xff0000)
            .event_mask(EventMask::BUTTON_PRESS),
    )?;
    c.send_event(
        false,
        owner,
        EventMask::NO_EVENT,
        ClientMessageEvent::new(32, owner, opcode, [0, 0, w, 0, 0]),
    )?;
    c.flush()?;
    let until = Instant::now() + Duration::from_secs(5);
    let mut embedded = false;
    let info = c.intern_atom(false, b"_XEMBED_INFO")?.reply()?.atom;
    let mut hiding = false;
    let mut restored = false;
    let mut sent = false;
    let mut clicked = false;
    while Instant::now() < until {
        while let Some(event) = c.poll_for_event()? {
            match event {
                Event::ClientMessage(e) if e.type_ == embed => {
                    assert_eq!(e.data.as_data32()[3], c.query_tree(w)?.reply()?.parent);
                    embedded = true;
                }
                Event::ButtonPress(e) => {
                    assert_eq!(e.detail, 3);
                    c.destroy_window(w)?;
                    c.flush()?;
                    clicked = true;
                }
                _ => {}
            }
        }
        while let Ok(event) = rx.try_recv() {
            match event {
                ShellEvent::TrayUpserted(item) if !sent => {
                    assert_eq!(item.id, u64::from(w));
                    assert_eq!(&item.icon.unwrap().bgra[..4], &[0, 0, 255, 255]);
                    if !hiding {
                        c.change_property32(PropMode::REPLACE, w, info, info, &[0, 0])?;
                        c.flush()?;
                        hiding = true;
                    } else if restored {
                        click(w, TrayClick::Secondary);
                        sent = true;
                    }
                }
                ShellEvent::TrayRemoved(id) if id == u64::from(w) && hiding && !restored => {
                    c.change_property32(PropMode::REPLACE, w, info, info, &[0, 1])?;
                    c.flush()?;
                    restored = true;
                }
                ShellEvent::TrayRemoved(id) if id == u64::from(w) && clicked && embedded => {
                    return Ok(());
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    anyhow::bail!("tray timed out: embedded={embedded}, clicked={clicked}")
}
