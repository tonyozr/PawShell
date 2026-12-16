//! Another X display as the platform (experimental): PawShell's server in
//! front of the X server the shell runs on (`x11.server` `on` or `widgets`
//! with a display there already). X clients get our server and see an empty root
//! of the display's size; their windows are GPUI's, drawn on that display.
//! The display's own windows are not shown to them, nor its clipboard.
//! Its look is: what its XSETTINGS manager publishes, our clients are told
//! through ours.

use std::sync::Arc;

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt as _, EventMask,
    PropMode, Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::{Action, Native, NativeWindow, Rect};
use crate::xsettings::{self, Look};

pub(super) struct X11Display {
    conn: RustConnection,
    root: Window,
    net_wm_icon: u32,
    /// To connect again (the look is watched on a connection of its own).
    name: Option<String>,
    screen: usize,
}

/// The display's XSETTINGS atoms: the selection of `screen`, the property.
fn settings_atoms(conn: &RustConnection, screen: usize) -> Option<(u32, u32)> {
    let selection = format!("_XSETTINGS_S{screen}");
    let selection = conn
        .intern_atom(false, selection.as_bytes())
        .ok()?
        .reply()
        .ok()?
        .atom;
    let settings = conn
        .intern_atom(false, b"_XSETTINGS_SETTINGS")
        .ok()?
        .reply()
        .ok()?
        .atom;
    Some((selection, settings))
}

/// What the display's XSETTINGS manager publishes; nothing without one.
fn read_look(conn: &RustConnection, screen: usize) -> Option<Look> {
    let (selection, settings) = settings_atoms(conn, screen)?;
    let owner = conn
        .get_selection_owner(selection)
        .ok()?
        .reply()
        .ok()?
        .owner;
    if owner == 0 {
        return None;
    }
    let value = conn
        .get_property(false, owner, settings, AtomEnum::ANY, 0, u32::MAX / 4)
        .ok()?
        .reply()
        .ok()?
        .value;
    Some(xsettings::decode(&value))
}

/// Calls `changed` whenever the display's XSETTINGS may say something
/// else: the manager's property changes, or a manager comes or goes.
fn watch(name: Option<String>, screen: usize, changed: Box<dyn Fn() + Send + Sync>) {
    let Ok((conn, _)) = x11rb::connect(name.as_deref()) else {
        log::warn!("X display's look not followed: cannot connect again");
        return;
    };
    let Some((selection, settings)) = settings_atoms(&conn, screen) else {
        return;
    };
    let Ok(manager) = conn.intern_atom(false, b"MANAGER").map(|c| c.reply()) else {
        return;
    };
    let Ok(manager) = manager.map(|r| r.atom) else {
        return;
    };
    let root = conn.setup().roots[screen].root;
    // A new manager says so to the root (MANAGER, StructureNotify).
    let _ = conn.change_window_attributes(
        root,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
    );
    let follow = |conn: &RustConnection| -> u32 {
        let owner = conn
            .get_selection_owner(selection)
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or(0, |r| r.owner);
        if owner != 0 {
            let _ = conn.change_window_attributes(
                owner,
                &ChangeWindowAttributesAux::new()
                    .event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
            );
        }
        let _ = conn.flush();
        owner
    };
    let mut owner = follow(&conn);
    loop {
        match conn.wait_for_event() {
            Ok(Event::PropertyNotify(e)) if e.window == owner && e.atom == settings => changed(),
            Ok(Event::ClientMessage(e))
                if e.type_ == manager && e.data.as_data32()[1] == selection =>
            {
                owner = follow(&conn);
                changed();
            }
            Ok(Event::DestroyNotify(e)) if e.window == owner => {
                owner = follow(&conn);
                changed();
            }
            Ok(_) => {}
            Err(err) => {
                log::warn!("X display's look no longer followed: {err}");
                return;
            }
        }
    }
}

impl X11Display {
    /// The display `name` names (`$DISPLAY` when None).
    pub(super) fn connect(name: Option<&str>) -> anyhow::Result<Arc<dyn Native>> {
        let (conn, screen) = x11rb::connect(name)?;
        let root = conn.setup().roots[screen].root;
        let net_wm_icon = conn.intern_atom(false, b"_NET_WM_ICON")?.reply()?.atom;
        Ok(Arc::new(Self {
            conn,
            root,
            net_wm_icon,
            name: name.map(str::to_owned),
            screen,
        }))
    }
}

impl Native for X11Display {
    fn screen(&self) -> Rect {
        let (w, h) = self
            .conn
            .get_geometry(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or((1920, 1080), |g| (g.width as u32, g.height as u32));
        Rect { x: 0, y: 0, w, h }
    }
    fn windows(&self) -> Vec<NativeWindow> {
        Vec::new()
    }
    fn focused(&self) -> Option<u64> {
        None
    }
    fn pointer(&self) -> (i32, i32) {
        self.conn
            .query_pointer(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or((0, 0), |p| (p.root_x as i32, p.root_y as i32))
    }
    fn warp_pointer(&self, x: i32, y: i32) {
        let _ = self.conn.warp_pointer(
            x11rb::NONE,
            self.root,
            0,
            0,
            0,
            0,
            x.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            y.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        );
        let _ = self.conn.flush();
    }
    fn capture(&self, _window: Option<u64>, rect: Rect) -> Option<Vec<u8>> {
        Some(vec![0; rect.w as usize * rect.h as usize * 4])
    }
    fn act(&self, _id: u64, _action: Action) {}

    fn look(&self) -> Look {
        read_look(&self.conn, self.screen).unwrap_or_default()
    }

    fn watch_look(&self, changed: Box<dyn Fn() + Send + Sync>) {
        let (name, screen) = (self.name.clone(), self.screen);
        let spawned = std::thread::Builder::new()
            .name("paw-x display look".into())
            .spawn(move || watch(name, screen, changed));
        if let Err(err) = spawned {
            log::warn!("X display's look not followed: {err}");
        }
    }

    fn place_own(&self, handle: u64, x: i32, y: i32) {
        let _ = self
            .conn
            .configure_window(handle as Window, &ConfigureWindowAux::new().x(x).y(y));
        let _ = self.conn.flush();
    }

    fn own_popup(&self, handle: u64, rect: Rect) {
        // GPUI made it override-redirect (a pop-up): placed by us.
        let window = handle as Window;
        let _ = self.conn.configure_window(
            window,
            &ConfigureWindowAux::new()
                .x(rect.x)
                .y(rect.y)
                .width(rect.w.max(1))
                .height(rect.h.max(1)),
        );
        let _ = self.conn.flush();
    }

    fn shape_own(&self, handle: u64, _bounding: Option<&[Rect]>, input: Option<&[Rect]>) {
        // SHAPE's input kind: the picture stays GPUI's, clicks outside go
        // to the windows under.
        use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
        let window = handle as Window;
        match input {
            None => {
                let _ = self
                    .conn
                    .shape_mask(SO::SET, SK::INPUT, window, 0, 0, x11rb::NONE);
            }
            Some(rects) => {
                let rects: Vec<_> = rects
                    .iter()
                    .map(|r| x11rb::protocol::xproto::Rectangle {
                        x: r.x as i16,
                        y: r.y as i16,
                        width: r.w as u16,
                        height: r.h as u16,
                    })
                    .collect();
                let _ = self.conn.shape_rectangles(
                    SO::SET,
                    SK::INPUT,
                    x11rb::protocol::xproto::ClipOrdering::UNSORTED,
                    window,
                    0,
                    0,
                    &rects,
                );
            }
        }
        let _ = self.conn.flush();
    }

    fn set_own_icon(&self, handle: u64, icons: &[(u32, u32, Vec<u32>)]) {
        let mut data = Vec::new();
        for (w, h, pixels) in icons {
            data.extend([*w, *h]);
            data.extend(pixels);
        }
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            handle as Window,
            self.net_wm_icon,
            AtomEnum::CARDINAL,
            &data,
        );
        let _ = self.conn.flush();
    }
}
