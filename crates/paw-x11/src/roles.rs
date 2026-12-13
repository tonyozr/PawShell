//! Turns the shell's own (GPUI-created) X11 windows into shell surfaces:
//! `_NET_WM_WINDOW_TYPE_DESKTOP` below everything for wallpaper + menu bar,
//! `_NET_WM_WINDOW_TYPE_DOCK` above everything for the dock. Neither sets
//! `_NET_WM_STRUT`, so maximized windows keep the whole screen.

use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ClipOrdering, ConfigureWindowAux, ConnectionExt, EventMask,
    PropMode, Rectangle, Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::atoms::Atoms;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShellRole {
    Desktop,
    Dock,
}

pub struct RoleClient {
    conn: RustConnection,
    root: Window,
    atoms: Atoms,
}

impl RoleClient {
    pub fn connect(display: Option<&str>) -> anyhow::Result<Self> {
        let (conn, screen) = RustConnection::connect(display)?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::new(&conn)?.reply()?;
        Ok(Self { conn, root, atoms })
    }

    pub fn apply(&self, window: Window, role: ShellRole) -> anyhow::Result<()> {
        let a = &self.atoms;
        let ty = match role {
            ShellRole::Desktop => a._NET_WM_WINDOW_TYPE_DESKTOP,
            ShellRole::Dock => a._NET_WM_WINDOW_TYPE_DOCK,
        };
        self.conn.change_property32(
            PropMode::REPLACE,
            window,
            a._NET_WM_WINDOW_TYPE,
            AtomEnum::ATOM,
            &[ty],
        )?;
        // On all workspaces.
        self.conn.change_property32(
            PropMode::REPLACE,
            window,
            a._NET_WM_DESKTOP,
            AtomEnum::CARDINAL,
            &[u32::MAX],
        )?;
        let layer = match role {
            ShellRole::Desktop => a._NET_WM_STATE_BELOW,
            ShellRole::Dock => a._NET_WM_STATE_ABOVE,
        };
        // The window is already mapped, so ask the WM rather than writing
        // _NET_WM_STATE directly (EWMH: 1 = _NET_WM_STATE_ADD).
        for pair in [
            [a._NET_WM_STATE_SKIP_TASKBAR, a._NET_WM_STATE_SKIP_PAGER],
            [a._NET_WM_STATE_STICKY, layer],
        ] {
            let event =
                ClientMessageEvent::new(32, window, a._NET_WM_STATE, [1, pair[0], pair[1], 1, 0]);
            self.conn.send_event(
                false,
                self.root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                event,
            )?;
        }
        self.conn.flush()?;
        Ok(())
    }

    /// Moves and resizes a window (physical px, root coordinates).
    pub fn configure(&self, window: Window, x: i32, y: i32, w: u32, h: u32) -> anyhow::Result<()> {
        self.conn.configure_window(
            window,
            &ConfigureWindowAux::new().x(x).y(y).width(w).height(h),
        )?;
        self.conn.flush()?;
        Ok(())
    }

    /// Restricts mouse input to a rectangle (window-relative, physical px);
    /// the rest of the window lets clicks through to what lies below.
    pub fn set_input_region(
        &self,
        window: Window,
        x: i16,
        y: i16,
        w: u16,
        h: u16,
    ) -> anyhow::Result<()> {
        self.conn.shape_rectangles(
            shape::SO::SET,
            shape::SK::INPUT,
            ClipOrdering::UNSORTED,
            window,
            0,
            0,
            &[Rectangle {
                x,
                y,
                width: w,
                height: h,
            }],
        )?;
        self.conn.flush()?;
        Ok(())
    }

    /// The active window's place (root coordinates, physical px) if it is
    /// full screen (`_NET_WM_STATE_FULLSCREEN`): docks step aside for it.
    pub fn fullscreen_active(&self) -> anyhow::Result<Option<(i32, i32, i32, i32)>> {
        let a = &self.atoms;
        let active = self
            .conn
            .get_property(
                false,
                self.root,
                a._NET_ACTIVE_WINDOW,
                AtomEnum::WINDOW,
                0,
                1,
            )?
            .reply()?
            .value32()
            .and_then(|mut v| v.next());
        let Some(window) = active.filter(|w| *w != 0) else {
            return Ok(None);
        };
        let full = self
            .conn
            .get_property(false, window, a._NET_WM_STATE, AtomEnum::ATOM, 0, 64)?
            .reply()?
            .value32()
            .is_some_and(|mut states| states.any(|s| s == a._NET_WM_STATE_FULLSCREEN));
        if !full {
            return Ok(None);
        }
        let geometry = self.conn.get_geometry(window)?.reply()?;
        let at = self
            .conn
            .translate_coordinates(window, self.root, 0, 0)?
            .reply()?;
        Ok(Some((
            at.dst_x as i32,
            at.dst_y as i32,
            geometry.width as i32,
            geometry.height as i32,
        )))
    }
}
