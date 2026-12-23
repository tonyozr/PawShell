//! Turns the shell's own (GPUI-created) X11 windows into shell surfaces:
//! `_NET_WM_WINDOW_TYPE_DESKTOP` below everything for wallpaper + menu bar,
//! `_NET_WM_WINDOW_TYPE_DOCK` above everything for the dock. Neither sets
//! `_NET_WM_STRUT`, so maximized windows keep the whole screen.

use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClipOrdering, ConfigureWindowAux, ConnectionExt, Gravity,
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

    /// The monitors (RandR), by their names: where they are and whether
    /// one is the primary; and the size of all.
    #[allow(clippy::type_complexity)]
    pub fn monitors(&self) -> Option<(Vec<(u32, (i32, i32, i32, i32), bool)>, (i32, i32))> {
        let version = self.conn.randr_query_version(1, 5).ok()?.reply().ok()?;
        if (version.major_version, version.minor_version) < (1, 5) {
            return None;
        }
        let root = self.conn.get_geometry(self.root).ok()?.reply().ok()?;
        let all = self.conn.randr_get_monitors(self.root, true).ok()?;
        let mut found: Vec<(u32, (i32, i32, i32, i32), bool)> = Vec::new();
        for m in all.reply().ok()?.monitors {
            let at = (m.x.into(), m.y.into(), m.width.into(), m.height.into());
            // Two may show the same.
            if !found.iter().any(|(_, known, _)| *known == at) {
                found.push((m.name, at, m.primary));
            }
        }
        // Nobody has to say which is the primary.
        if !found.iter().any(|m| m.2)
            && let Some(first) = found.first_mut()
        {
            first.2 = true;
        }
        Some((found, (root.width.into(), root.height.into())))
    }

    /// The middle of a window (root coordinates, physical px).
    pub fn window_middle(&self, window: Window) -> Option<(i32, i32)> {
        let size = self.conn.get_geometry(window).ok()?;
        let at = self.conn.translate_coordinates(window, self.root, 0, 0);
        let (at, size) = (at.ok()?.reply().ok()?, size.reply().ok()?);
        let middle = |start: i16, length: u16| i32::from(start) + i32::from(length) / 2;
        Some((middle(at.dst_x, size.width), middle(at.dst_y, size.height)))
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

    /// The places (root coordinates, physical px) of full-screen windows
    /// (`_NET_WM_STATE_FULLSCREEN`) on top of their monitors: docks step
    /// aside for them. Where the active window is, it decides; on the other
    /// monitors the topmost window does.
    pub fn fullscreen(&self) -> anyhow::Result<Vec<(i32, i32, i32, i32)>> {
        let a = &self.atoms;
        let windows = |property| -> anyhow::Result<Vec<Window>> {
            let all = AtomEnum::WINDOW;
            let get = self
                .conn
                .get_property(false, self.root, property, all, 0, 4096)?;
            let reply = get.reply()?;
            Ok(reply.value32().map(|v| v.collect()).unwrap_or_default())
        };
        let mut found = Vec::new();
        let active = windows(a._NET_ACTIVE_WINDOW)?.first().copied();
        let Some(active) = active.filter(|w| *w != 0) else {
            return Ok(found);
        };
        if self.states(active)?.contains(&a._NET_WM_STATE_FULLSCREEN) {
            found.push(self.place_of(active)?);
        }
        let mut left = self.monitors().map(|m| m.0).unwrap_or_default();
        if left.len() < 2 {
            return Ok(found);
        }
        let holds = |r: (i32, i32, i32, i32), (x, y): (i32, i32)| {
            x >= r.0 && x < r.0 + r.2 && y >= r.1 && y < r.1 + r.3
        };
        if let Some(at) = self.window_middle(active) {
            left.retain(|m| !holds(m.1, at));
        }
        for window in windows(a._NET_CLIENT_LIST_STACKING)?.into_iter().rev() {
            if left.is_empty() {
                break;
            }
            // Gone meanwhile, or of another desktop.
            let shown = self.conn.get_window_attributes(window)?.reply();
            if !shown.is_ok_and(|w| w.map_state == x11rb::protocol::xproto::MapState::VIEWABLE) {
                continue;
            }
            let on = self.window_middle(window);
            let Some(i) = on.and_then(|at| left.iter().position(|m| holds(m.1, at))) else {
                continue;
            };
            let Ok(states) = self.states(window) else {
                continue;
            };
            if states.contains(&a._NET_WM_STATE_FULLSCREEN) {
                found.push(left[i].1);
            } else if states.contains(&a._NET_WM_STATE_ABOVE)
                || states.contains(&a._NET_WM_STATE_BELOW)
                || states.contains(&a._NET_WM_STATE_SKIP_TASKBAR)
            {
                // Docks, desktops, small windows kept above others.
                continue;
            }
            left.remove(i);
        }
        Ok(found)
    }

    fn states(&self, window: Window) -> anyhow::Result<Vec<u32>> {
        let (state, atom) = (self.atoms._NET_WM_STATE, AtomEnum::ATOM);
        let get = self.conn.get_property(false, window, state, atom, 0, 64)?;
        let reply = get.reply()?;
        Ok(reply.value32().map(|v| v.collect()).unwrap_or_default())
    }

    fn place_of(&self, window: Window) -> anyhow::Result<(i32, i32, i32, i32)> {
        let size = self.conn.get_geometry(window)?.reply()?;
        let at = self.conn.translate_coordinates(window, self.root, 0, 0)?;
        let at = at.reply()?;
        let (w, h) = (size.width.into(), size.height.into());
        Ok((at.dst_x.into(), at.dst_y.into(), w, h))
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
