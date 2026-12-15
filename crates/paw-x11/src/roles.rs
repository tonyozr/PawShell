//! Turns the shell's own (GPUI-created) X11 windows into shell surfaces:
//! `_NET_WM_WINDOW_TYPE_DESKTOP` below everything for wallpaper + menu bar,
//! `_NET_WM_WINDOW_TYPE_DOCK` above everything for the dock. Neither sets
//! `_NET_WM_STRUT`, so maximized windows keep the whole screen.

use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClipOrdering, ConfigureWindowAux, ConnectionExt, Gravity,
    InputFocus, MapState, PropMode, Rectangle, Window,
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
    /// The XKB extension answered (keyboard layouts).
    xkb: bool,
}

impl RoleClient {
    pub fn connect(display: Option<&str>) -> anyhow::Result<Self> {
        let (conn, screen) = RustConnection::connect(display)?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::new(&conn)?.reply()?;
        let xkb = conn
            .xkb_use_extension(1, 0)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.supported);
        Ok(Self {
            conn,
            root,
            atoms,
            xkb,
        })
    }

    pub fn apply(&self, window: Window, role: ShellRole) -> anyhow::Result<()> {
        let a = &self.atoms;
        let ty = match role {
            ShellRole::Desktop => a._NET_WM_WINDOW_TYPE_DESKTOP,
            ShellRole::Dock => a._NET_WM_WINDOW_TYPE_DOCK,
        };
        let layer = match role {
            ShellRole::Desktop => a._NET_WM_STATE_BELOW,
            ShellRole::Dock => a._NET_WM_STATE_ABOVE,
        };
        // GPUI maps its pop-ups override-redirect, invisible to the window
        // manager: withdraw the window and hand it over as an ordinary one,
        // typed before it is mapped again.
        self.conn.unmap_window(window)?;
        // On a resize what is drawn stays where it is on the screen (the
        // dock grows and shrinks about its middle) until GPUI draws the new
        // size. What is uncovered: with a compositor, pixel 0 of a 32-bit
        // visual, transparent; without one, left alone (whatever showed
        // there; a fill would come out black).
        let attributes = ChangeWindowAttributesAux::new()
            .override_redirect(0)
            .bit_gravity(Gravity::STATIC);
        let attributes = if self.compositing() {
            attributes.background_pixel(0)
        } else {
            attributes.background_pixmap(x11rb::NONE)
        };
        self.conn.change_window_attributes(window, &attributes)?;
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
        // While withdrawn the client writes its own state (EWMH).
        self.conn.change_property32(
            PropMode::REPLACE,
            window,
            a._NET_WM_STATE,
            AtomEnum::ATOM,
            &[
                a._NET_WM_STATE_SKIP_TASKBAR,
                a._NET_WM_STATE_SKIP_PAGER,
                a._NET_WM_STATE_STICKY,
                layer,
            ],
        )?;
        // ICCCM WM_HINTS: flags = InputHint, input = False. A click on the
        // wallpaper or the dock never takes the focus from the app.
        self.conn.change_property32(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_HINTS,
            AtomEnum::WM_HINTS,
            &[1, 0, 0, 0, 0, 0, 0, 0, 0],
        )?;
        self.conn.change_property8(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"pawshell\0PawShell\0",
        )?;
        // The window manager stacks it by its type and state (restacking it
        // here would only move it inside the window manager's frame).
        self.conn.map_window(window)?;
        self.conn.flush()?;
        Ok(())
    }

    /// Gives the keyboard to one of our pop-ups (menus, panels: override-
    /// redirect, so no window manager focuses them), and gives it back to
    /// the window that had it once the pop-up is gone.
    pub fn take_focus(&'static self, window: Window) {
        let previous = self
            .conn
            .get_input_focus()
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.focus)
            .filter(|&w| w > 1 && w != self.root);
        let spawned = std::thread::Builder::new()
            .name("paw-x11-focus".into())
            .spawn(move || {
                let viewable = || {
                    self.conn
                        .get_window_attributes(window)
                        .ok()
                        .and_then(|c| c.reply().ok())
                        .is_some_and(|a| a.map_state == MapState::VIEWABLE)
                };
                // GPUI maps the window on its own connection: wait for it.
                let mut tries = 0;
                while !viewable() {
                    tries += 1;
                    if tries > 50 {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                let _ = self
                    .conn
                    .set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME);
                let _ = self.conn.flush();
                while viewable() {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                // Gone: the keyboard went to its parent, the root. Give it
                // back, unless something else took it meanwhile.
                let focus = self
                    .conn
                    .get_input_focus()
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| r.focus);
                let lost = focus.is_none_or(|f| f <= 1 || f == self.root || f == window);
                if lost && let Some(previous) = previous {
                    let _ = self.conn.set_input_focus(
                        InputFocus::PARENT,
                        previous,
                        x11rb::CURRENT_TIME,
                    );
                    let _ = self.conn.flush();
                }
            });
        if let Err(err) = spawned {
            log::warn!("focus thread: {err}");
        }
    }

    /// True when a compositing manager runs (`_NET_WM_CM_Sn` is owned):
    /// only then do transparent pixels let what is below show through.
    pub fn compositing(&self) -> bool {
        self.conn
            .get_selection_owner(self.atoms._NET_WM_CM_S0)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.owner != x11rb::NONE)
    }

    /// Gives a window its shapes, rounded rectangles (window-relative,
    /// physical px): `input`, where it takes clicks (`None`: everywhere),
    /// and `visible`, what shows of it. The visible shape matters only
    /// without a compositor, where transparent pixels come out black: there
    /// the window is cut down to it (what is drawn beyond, such as names
    /// above the dock's icons, is cut off rather than shown on black).
    pub fn set_shape(
        &self,
        window: Window,
        input: Option<(i32, i32, i32, i32, i32)>,
        visible: Option<(i32, i32, i32, i32, i32)>,
    ) -> anyhow::Result<()> {
        let set = |kind: shape::SK, rect: Option<(i32, i32, i32, i32, i32)>| match rect {
            None => self
                .conn
                .shape_mask(shape::SO::SET, kind, window, 0, 0, x11rb::NONE)
                .map(drop),
            Some((x, y, w, h, r)) => self
                .conn
                .shape_rectangles(
                    shape::SO::SET,
                    kind,
                    ClipOrdering::YX_BANDED,
                    window,
                    0,
                    0,
                    &rounded_rect(x, y, w, h, r),
                )
                .map(drop),
        };
        set(shape::SK::INPUT, input)?;
        let visible = if self.compositing() { None } else { visible };
        set(shape::SK::BOUNDING, visible)?;
        self.conn.flush()?;
        Ok(())
    }

    /// Gives a window of ours its icons (`_NET_WM_ICON`): each straight
    /// BGRA, as many sizes as given.
    pub fn set_icon(&self, window: Window, icons: &[(u32, u32, &[u8])]) -> anyhow::Result<()> {
        let mut data: Vec<u32> = Vec::new();
        for &(w, h, bgra) in icons {
            data.push(w);
            data.push(h);
            // ARGB in a CARDINAL each: BGRA bytes read little-endian.
            data.extend(
                bgra.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| u32::from_le_bytes(*p)),
            );
        }
        self.conn.change_property32(
            PropMode::REPLACE,
            window,
            self.atoms._NET_WM_ICON,
            AtomEnum::CARDINAL,
            &data,
        )?;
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

    /// Where the pointer is (root coordinates, physical px).
    pub fn cursor_position(&self) -> Option<(i32, i32)> {
        let r = self.conn.query_pointer(self.root).ok()?.reply().ok()?;
        Some((r.root_x as i32, r.root_y as i32))
    }

    /// The keyboard layouts set up (`_XKB_RULES_NAMES`: "us,ru") and the
    /// index of the one in use.
    fn layouts(&self) -> Option<(Vec<String>, usize)> {
        if !self.xkb {
            return None;
        }
        let names = self
            .conn
            .get_property(
                false,
                self.root,
                self.atoms._XKB_RULES_NAMES,
                AtomEnum::STRING,
                0,
                1024,
            )
            .ok()?
            .reply()
            .ok()?
            .value;
        // rules, model, layouts, variants, options.
        let layouts: Vec<String> = String::from_utf8_lossy(names.split(|&b| b == 0).nth(2)?)
            .split(',')
            .map(|l| l.trim().to_string())
            .collect();
        let state = self
            .conn
            .xkb_get_state(xkb::ID::USE_CORE_KBD.into())
            .ok()?
            .reply()
            .ok()?;
        Some((layouts, u8::from(state.group) as usize))
    }

    /// Short name of the layout in use ("RU"), when there are several.
    pub fn keyboard_layout(&self) -> Option<String> {
        let (layouts, group) = self.layouts()?;
        if layouts.len() < 2 {
            return None;
        }
        layouts.get(group).map(|l| l.to_uppercase())
    }

    /// Switches to the next keyboard layout.
    pub fn next_keyboard_layout(&self) {
        let Some((layouts, group)) = self.layouts() else {
            return;
        };
        if layouts.len() < 2 {
            return;
        }
        let next = xkb::Group::from(((group + 1) % layouts.len()) as u8);
        let _ = self.conn.xkb_latch_lock_state(
            xkb::ID::USE_CORE_KBD.into(),
            Default::default(),
            Default::default(),
            true,
            next,
            Default::default(),
            false,
            0,
        );
        let _ = self.conn.flush();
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

/// A rounded rectangle as one band of rectangles per row of the corners.
fn rounded_rect(x: i32, y: i32, w: i32, h: i32, r: i32) -> Vec<Rectangle> {
    let r = r.clamp(0, w.min(h) / 2);
    let rect = |x: i32, y: i32, w: i32, h: i32| Rectangle {
        x: x as i16,
        y: y as i16,
        width: w.max(0) as u16,
        height: h.max(0) as u16,
    };
    let mut rects = Vec::with_capacity(2 * r as usize + 1);
    // Inset of each corner row: the circle's x at the middle of the row.
    let inset = |row: i32| {
        let dy = r as f32 - row as f32 - 0.5;
        (r as f32 - (r as f32 * r as f32 - dy * dy).max(0.).sqrt()).round() as i32
    };
    for row in 0..r {
        let i = inset(row);
        rects.push(rect(x + i, y + row, w - 2 * i, 1));
    }
    rects.push(rect(x, y + r, w, h - 2 * r));
    for row in (0..r).rev() {
        let i = inset(row);
        rects.push(rect(x + i, y + h - 1 - row, w - 2 * i, 1));
    }
    rects
}
