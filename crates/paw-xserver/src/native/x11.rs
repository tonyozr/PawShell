//! Another X display as the platform (experimental): PawShell's server in
//! front of the X server the shell runs on (`x11.server` `on` or `widgets`
//! with a display there already). X clients get our server and see a root of
//! the display's size; their windows are GPUI's, drawn on that display. The
//! display's application windows are the platform's: read and managed as a
//! pager does it, through its window manager (EWMH). Its clipboard is not
//! shared.
//! Its look is: what its XSETTINGS manager publishes, our clients are told
//! through ours.

mod own;

use std::sync::Arc;

use paw_core::gestures::Swipe;
use x11rb::connection::{Connection, RequestConnection as _};
use x11rb::protocol::Event;
use x11rb::protocol::composite::ConnectionExt as _;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux,
    ConnectionExt as _, EventMask, GetPropertyReply, ImageFormat, ImageOrder, MapState, PropMode,
    StackMode, Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::{Action, Desktops, Native, NativeWindow, OwnDesktops, Rect};
use crate::xsettings::{self, Look};

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        _NET_ACTIVE_WINDOW, _NET_CLIENT_LIST, _NET_CLIENT_LIST_STACKING,
        _NET_CURRENT_DESKTOP, _NET_DESKTOP_NAMES, _NET_DESKTOP_VIEWPORT, _NET_MOVERESIZE_WINDOW,
        _NET_NUMBER_OF_DESKTOPS, _NET_SHOWING_DESKTOP, _NET_SUPPORTED, _NET_RESTACK_WINDOW,
        _NET_WM_ACTION_CHANGE_DESKTOP, _NET_WM_DESKTOP, _NET_WM_ICON, _NET_WM_ICON_GEOMETRY, _NET_WM_NAME, _NET_WM_PID, _NET_WM_STATE,
        _NET_WM_STATE_HIDDEN, _NET_WM_STATE_SKIP_TASKBAR, _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DESKTOP, _NET_WM_WINDOW_TYPE_DIALOG, _NET_WM_WINDOW_TYPE_DOCK,
        _NET_WM_WINDOW_TYPE_NORMAL, _PAW_DESKTOP, _PAW_MONITOR_DESKTOPS,
        WM_CHANGE_STATE, WM_PROTOCOLS, WM_STATE, WM_TAKE_FOCUS,
    }
}

/// EWMH's source indication of a pager: the window manager does as asked.
const PAGER: u32 = 2;
/// The most read of a window's icons, in 32-bit words (4 MiB).
const ICON_WORDS: u32 = 1 << 20;
/// ICCCM's IconicState.
const ICONIC: u32 = 3;

pub(super) struct X11Display {
    conn: RustConnection,
    root: Window,
    atoms: Atoms,
    /// Whether windows' own pixmaps can be read (Composite).
    composite: bool,
    /// It has RandR 1.5 (monitors).
    randr: bool,
    /// Desktops of single monitors, where the window manager has none.
    own: Arc<own::Keeper>,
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

/// Hands on the swipes the display tells the root of: those over windows
/// that do not take them themselves (XInput 2.4).
fn watch_swipes(name: Option<&str>, screen: usize, swiped: &dyn Fn(Swipe)) -> anyhow::Result<()> {
    let (conn, _) = x11rb::connect(name)?;
    let there = conn.extension_information(xinput::X11_EXTENSION_NAME)?;
    anyhow::ensure!(there.is_some(), "no XInput");
    let version = conn.xinput_xi_query_version(2, 4)?.reply()?;
    let version = (version.major_version, version.minor_version);
    anyhow::ensure!(version >= (2, 4), "XInput {version:?} has no swipes");
    let events = [
        xinput::GESTURE_SWIPE_BEGIN_EVENT,
        xinput::GESTURE_SWIPE_UPDATE_EVENT,
        xinput::GESTURE_SWIPE_END_EVENT,
    ];
    let mask = events.iter().fold(0u64, |mask, event| mask | 1 << event);
    let masters = xinput::EventMask {
        deviceid: 1,
        mask: vec![(mask as u32).into(), ((mask >> 32) as u32).into()],
    };
    let root = conn.setup().roots[screen].root;
    conn.xinput_xi_select_events(root, &[masters])?.check()?;
    loop {
        swiped(match conn.wait_for_event()? {
            Event::XinputGestureSwipeBegin(e) => Swipe::Begin { fingers: e.detail },
            Event::XinputGestureSwipeUpdate(e) => Swipe::Update {
                fingers: e.detail,
                dx: f64::from(e.delta_unaccel_x) / 65536.,
                dy: f64::from(e.delta_unaccel_y) / 65536.,
            },
            Event::XinputGestureSwipeEnd(e) => Swipe::End {
                fingers: e.detail,
                cancelled: e.flags == xinput::GestureSwipeEventFlags::GESTURE_SWIPE_CANCELLED,
            },
            _ => continue,
        });
    }
}

impl X11Display {
    /// The display `name` names (`$DISPLAY` when None).
    pub(super) fn connect(name: Option<&str>) -> anyhow::Result<Arc<dyn Native>> {
        let (conn, screen) = x11rb::connect(name)?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::new(&conn)?.reply()?;
        let composite = conn
            .extension_information(x11rb::protocol::composite::X11_EXTENSION_NAME)?
            .is_some()
            && conn.composite_query_version(0, 4)?.reply().is_ok();
        let randr = conn
            .extension_information(x11rb::protocol::randr::X11_EXTENSION_NAME)?
            .is_some()
            && (conn.randr_query_version(1, 5)?.reply())
                .is_ok_and(|v| (v.major_version, v.minor_version) >= (1, 5));
        Ok(Arc::new(Self {
            conn,
            root,
            atoms,
            composite,
            randr,
            own: Arc::new(own::Keeper::connect(name, atoms, randr)?),
            name: name.map(str::to_owned),
            screen,
        }))
    }

    /// Window managers whose monitors have desktops of their own (i3, sway
    /// and others) tell where each desktop is by its viewport: the corner
    /// of its monitor. Which ones are shown besides the current is not
    /// told: it is seen by their windows.
    fn own_desktops(&self, count: u32, current: u32) -> Option<OwnDesktops> {
        let corners = self.root_words(self.atoms._NET_DESKTOP_VIEWPORT);
        let corners = corners.as_chunks::<2>().0;
        if corners.len() != count as usize || corners.iter().all(|c| *c == corners[0]) {
            return None;
        }
        let list = self.monitors();
        let at = |c: &[u32; 2]| {
            let corner = (c[0] as i32, c[1] as i32);
            list.iter().position(|m| (m.x, m.y) == corner)
        };
        let monitors: Vec<usize> = corners.iter().map(at).collect::<Option<_>>()?;
        let windows = self.root_words(self.atoms._NET_CLIENT_LIST);
        let mapped = |&&id: &&Window| {
            let asked = self.conn.get_window_attributes(id).ok();
            (asked.and_then(|c| c.reply().ok())).is_some_and(|a| a.map_state == MapState::VIEWABLE)
        };
        let seen: Vec<u32> = (windows.iter().filter(mapped))
            .filter_map(|&id| self.desktop_of(id.into()))
            .collect();
        let shown = |monitor: usize| {
            let here = |d: &u32| monitors[*d as usize] == monitor;
            Some(current)
                .filter(|&d| d < count && here(&d))
                .or_else(|| seen.iter().copied().find(|&d| d < count && here(&d)))
                .or_else(|| (0..count).find(here))
        };
        Some(OwnDesktops {
            shown: (0..list.len()).filter_map(shown).collect(),
            monitors,
        })
    }

    fn root_words(&self, property: u32) -> Vec<u32> {
        self.conn
            .get_property(false, self.root, property, AtomEnum::ANY, 0, 1 << 16)
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or(Vec::new(), |r| words(&r))
    }

    /// The application windows among `ids`, as the taskbar has them:
    /// normal ones and dialogs, titled, on the desktops shown (or `which`
    /// others). All is asked at once: one round trip, however many there
    /// are.
    fn describe(&self, ids: &[Window], which: Which) -> Vec<NativeWindow> {
        let a = &self.atoms;
        let any = which != Which::Here;
        let desktops = if any { None } else { self.desktops() };
        // Known even where their number is not told.
        let current = self.root_words(a._NET_CURRENT_DESKTOP).first().copied();
        let asked: Vec<_> = ids
            .iter()
            .filter_map(|&id| {
                let get = |property: u32| {
                    self.conn
                        .get_property(false, id, property, AtomEnum::ANY, 0, 1024)
                        .ok()
                };
                Some((
                    id,
                    self.conn.get_geometry(id).ok()?,
                    self.conn.translate_coordinates(id, self.root, 0, 0).ok()?,
                    [
                        a._NET_WM_WINDOW_TYPE,
                        a._NET_WM_STATE,
                        a.WM_STATE,
                        a._NET_WM_DESKTOP,
                        a._NET_WM_PID,
                        a._NET_WM_NAME,
                        AtomEnum::WM_NAME.into(),
                        AtomEnum::WM_CLASS.into(),
                        AtomEnum::WM_HINTS.into(),
                        a.WM_PROTOCOLS,
                    ]
                    .map(get),
                ))
            })
            .collect();
        let mut windows = Vec::new();
        for (id, geometry, corner, properties) in asked {
            // Every reply is taken, also of a window that is gone.
            let [
                kind,
                state,
                wm_state,
                on,
                pid,
                name,
                old_name,
                class,
                hints,
                protocols,
            ] = properties.map(|c| c.and_then(|c| c.reply().ok()));
            let (Ok(geometry), Ok(corner)) = (geometry.reply(), corner.reply()) else {
                continue;
            };
            let list = |r: &Option<GetPropertyReply>| r.as_ref().map(words).unwrap_or_default();
            let first = |r| list(r).first().copied();
            let states = list(&state);
            let kind = first(&kind);
            let application = kind.is_none_or(|k| {
                k == a._NET_WM_WINDOW_TYPE_NORMAL || k == a._NET_WM_WINDOW_TYPE_DIALOG
            });
            let shell = which == Which::Shell
                && kind.is_some_and(|k| {
                    k == a._NET_WM_WINDOW_TYPE_DESKTOP || k == a._NET_WM_WINDOW_TYPE_DOCK
                });
            let on = self.own.home(id).or(first(&on));
            let here = match (on, &desktops, current) {
                (Some(on), _, _) if any || on == u32::MAX => true,
                (Some(on), Some(all), _) => all.is_shown(on),
                (Some(on), None, Some(current)) => on == current,
                _ => true,
            };
            let title = [name, old_name]
                .into_iter()
                .flatten()
                .map(|r| String::from_utf8_lossy(&r.value).into_owned())
                .find(|t| !t.is_empty());
            let title = title.or(shell.then(String::new));
            let Some(title) = title else {
                continue;
            };
            let listed = application && !states.contains(&a._NET_WM_STATE_SKIP_TASKBAR);
            if !here || !(listed || shell) {
                continue;
            }
            // The class, else the instance before it.
            let class = class.map(|r| r.value).unwrap_or_default();
            let app = class
                .split(|&b| b == 0)
                .take(2)
                .filter(|s| !s.is_empty())
                .last()
                .map_or(String::new(), |s| String::from_utf8_lossy(s).into_owned());
            // ICCCM's "No Input": says so in WM_HINTS (flags, then input),
            // and does not take the focus by itself either.
            let no_input = matches!(list(&hints)[..], [flags, 0, ..] if flags & 1 != 0)
                && !list(&protocols).contains(&a.WM_TAKE_FOCUS);
            windows.push(NativeWindow {
                id: id as u64,
                title,
                app,
                pid: first(&pid).unwrap_or(0),
                rect: Rect {
                    x: corner.dst_x as i32,
                    y: corner.dst_y as i32,
                    w: geometry.width as u32,
                    h: geometry.height as u32,
                },
                minimized: states.contains(&a._NET_WM_STATE_HIDDEN)
                    || first(&wm_state) == Some(ICONIC),
                takes_focus: !no_input,
                own: false,
            });
        }
        windows
    }

    /// Windows of this type among those the window manager lists.
    fn of_type(&self, kind: u32) -> Vec<u64> {
        let property = self.atoms._NET_WM_WINDOW_TYPE;
        let asked: Vec<_> = (self.root_words(self.atoms._NET_CLIENT_LIST).into_iter())
            .filter_map(|id| {
                let any = AtomEnum::ANY;
                let get = self.conn.get_property(false, id, property, any, 0, 8);
                Some((id, get.ok()?))
            })
            .collect();
        let is = |get: x11rb::cookie::Cookie<_, GetPropertyReply>| {
            get.reply().is_ok_and(|r| words(&r).first() == Some(&kind))
        };
        (asked.into_iter())
            .filter_map(|(id, get)| is(get).then_some(id.into()))
            .collect()
    }

    /// Asks the window manager something about a window.
    fn ask(&self, window: Window, message: u32, data: [u32; 5]) {
        let event = ClientMessageEvent::new(32, window, message, data);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        if let Ok(sent) = self.conn.send_event(false, self.root, mask, event) {
            sent.ignore_error();
        }
    }

    /// `rect` of a drawable, every pixel of which is there to read.
    fn image(&self, drawable: u32, rect: Rect) -> Option<Vec<u8>> {
        let image = self
            .conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                drawable,
                rect.x.try_into().ok()?,
                rect.y.try_into().ok()?,
                rect.w.try_into().ok()?,
                rect.h.try_into().ok()?,
                !0,
            )
            .ok()?
            .reply()
            .ok()?;
        let setup = self.conn.setup();
        let read = setup.image_byte_order == ImageOrder::LSB_FIRST
            && setup
                .pixmap_formats
                .iter()
                .any(|f| f.depth == image.depth && f.bits_per_pixel == 32)
            && image.data.len() == rect.w as usize * rect.h as usize * 4;
        read.then_some(image.data)
    }

    /// From the pixmap a compositing manager has the window drawn into
    /// (its frame's): whole, whatever covers it. None without one.
    fn composited(&self, window: Window, rect: Rect) -> Option<Vec<u8>> {
        if !self.composite {
            return None;
        }
        let mut frame = window;
        loop {
            let tree = self.conn.query_tree(frame).ok()?.reply().ok()?;
            if tree.parent == self.root || tree.parent == x11rb::NONE {
                break;
            }
            frame = tree.parent;
        }
        let border = self.conn.get_geometry(frame).ok()?;
        let inside = self.conn.translate_coordinates(window, frame, 0, 0).ok()?;
        let border = border.reply().ok()?.border_width as i32;
        let inside = inside.reply().ok()?;
        let pixmap = self.conn.generate_id().ok()?;
        self.conn
            .composite_name_window_pixmap(frame, pixmap)
            .ok()?
            .check()
            .ok()?;
        let data = self.image(
            pixmap,
            Rect {
                x: rect.x + inside.dst_x as i32 + border,
                y: rect.y + inside.dst_y as i32 + border,
                ..rect
            },
        );
        if let Ok(freed) = self.conn.free_pixmap(pixmap) {
            freed.ignore_error();
        }
        data
    }
}

/// The monitors by RandR, with their names, the primary one first. None
/// where it does not tell.
fn monitors_of(conn: &RustConnection, root: Window, randr: bool) -> Vec<(u32, Rect)> {
    let mut list = (randr)
        .then(|| conn.randr_get_monitors(root, true).ok())
        .flatten()
        .and_then(|c| c.reply().ok())
        .map_or(Vec::new(), |r| r.monitors);
    list.sort_by_key(|m| !m.primary);
    let known = |m: x11rb::protocol::randr::MonitorInfo| {
        let rect = Rect {
            x: m.x.into(),
            y: m.y.into(),
            w: m.width.into(),
            h: m.height.into(),
        };
        (m.name, rect)
    };
    list.into_iter().map(known).collect()
}

/// A desktop's name. Those Openbox makes up itself ("desktop 2", also in
/// other languages) begin with a capital, as all others do.
fn made_up(name: &str, number: u32) -> String {
    let mut letters = name.chars();
    match letters.next() {
        Some(first) if name.ends_with(&format!(" {number}")) => {
            first.to_uppercase().chain(letters).collect()
        }
        _ => name.to_owned(),
    }
}

/// Which windows are meant.
#[derive(Clone, Copy, PartialEq)]
enum Which {
    /// Applications' on the desktops shown.
    Here,
    /// Applications' on any desktop.
    Any,
    /// The shell's too: the desktop itself and the docks.
    Shell,
}

/// A property's 32-bit values.
fn words(reply: &GetPropertyReply) -> Vec<u32> {
    reply.value32().map(Iterator::collect).unwrap_or_default()
}

/// The whole images at the start of a `_NET_WM_ICON`: what a cut or broken
/// one has after them is left out.
fn whole_icons(mut icon: Vec<u32>) -> Vec<u32> {
    let mut end = 0;
    while let Some(&[w, h]) = icon.get(end..end + 2) {
        let next = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_add(end + 2))
            .filter(|&next| w != 0 && h != 0 && next <= icon.len());
        let Some(next) = next else {
            break;
        };
        end = next;
    }
    icon.truncate(end);
    icon
}

/// What two rectangles share.
fn shared(a: Rect, b: Rect) -> Option<Rect> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let w = (a.x + a.w as i32).min(b.x + b.w as i32) - x;
    let h = (a.y + a.h as i32).min(b.y + b.h as i32) - y;
    (w > 0 && h > 0).then_some(Rect {
        x,
        y,
        w: w as u32,
        h: h as u32,
    })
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
        let mut ids = self.root_words(self.atoms._NET_CLIENT_LIST_STACKING);
        if ids.is_empty() {
            ids = self.root_words(self.atoms._NET_CLIENT_LIST);
        }
        self.describe(&ids, Which::Here)
    }
    fn elsewhere(&self) -> Vec<NativeWindow> {
        let Some(desktops) = self.desktops() else {
            return Vec::new();
        };
        let mut ids = self.root_words(self.atoms._NET_CLIENT_LIST_STACKING);
        if ids.is_empty() {
            ids = self.root_words(self.atoms._NET_CLIENT_LIST);
        }
        ids.retain(|&id| {
            let on = self.desktop_of(id.into());
            on.is_some_and(|on| !desktops.is_shown(on))
        });
        self.describe(&ids, Which::Any)
    }
    fn window(&self, id: u64) -> Option<NativeWindow> {
        self.describe(&[id.try_into().ok()?], Which::Shell).pop()
    }
    fn backdrops(&self) -> Vec<u64> {
        self.of_type(self.atoms._NET_WM_WINDOW_TYPE_DESKTOP)
    }
    fn docks(&self) -> Vec<u64> {
        self.of_type(self.atoms._NET_WM_WINDOW_TYPE_DOCK)
    }
    fn monitors(&self) -> Vec<Rect> {
        let list = monitors_of(&self.conn, self.root, self.randr);
        if list.is_empty() {
            return vec![self.screen()];
        }
        list.into_iter().map(|m| m.1).collect()
    }
    fn desktops(&self) -> Option<Desktops> {
        let first = |property| self.root_words(property).first().copied();
        let mut count = first(self.atoms._NET_NUMBER_OF_DESKTOPS)?.min(1000);
        let mut current = first(self.atoms._NET_CURRENT_DESKTOP)?;
        let own = self.own.desktops();
        if let Some((own, asked)) = &own {
            // The window manager may still be at it.
            count = own.monitors.len() as u32;
            current = asked.unwrap_or(current);
        }
        let names = self
            .conn
            .get_property(
                false,
                self.root,
                self.atoms._NET_DESKTOP_NAMES,
                AtomEnum::ANY,
                0,
                1 << 16,
            )
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or(Vec::new(), |r| r.value);
        // There may be fewer names than desktops, or more.
        let mut names = names.split(|&b| b == 0);
        let names = (1..=count).map(|n| {
            (names.next().filter(|name| !name.is_empty())).map_or_else(
                || format!("Desktop {n}"),
                |name| made_up(&String::from_utf8_lossy(name), n),
            )
        });
        Some(Desktops {
            current,
            names: names.collect(),
            own: (own.map(|(own, _)| own)).or_else(|| self.own_desktops(count, current)),
        })
    }
    fn desktop_of(&self, id: u64) -> Option<u32> {
        if let Some(home) = self.own.home(id.try_into().ok()?) {
            return Some(home);
        }
        let property = self.atoms._NET_WM_DESKTOP;
        let on = self
            .conn
            .get_property(false, id.try_into().ok()?, property, AtomEnum::ANY, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        words(&on).first().copied().filter(|&n| n != u32::MAX)
    }
    fn switch_desktop(&self, index: u32) {
        if self.own.switch(index) {
            return;
        }
        self.ask(
            self.root,
            self.atoms._NET_CURRENT_DESKTOP,
            [index, x11rb::CURRENT_TIME, 0, 0, 0],
        );
        let _ = self.conn.flush();
    }
    fn set_desktop_count(&self, count: u32) {
        self.ask(
            self.root,
            self.atoms._NET_NUMBER_OF_DESKTOPS,
            [count, 0, 0, 0, 0],
        );
        let _ = self.conn.flush();
    }
    fn adds_to_monitors(&self) -> bool {
        self.own.is_active()
    }
    fn add_desktop(&self, monitor: usize) {
        self.own.add(monitor);
    }
    fn removes_any_desktop(&self) -> bool {
        self.own.is_active()
    }
    fn remove_desktop(&self, index: u32) {
        self.own.remove(index);
    }
    fn moves_windows(&self) -> bool {
        self.root_words(self.atoms._NET_SUPPORTED)
            .contains(&self.atoms._NET_WM_ACTION_CHANGE_DESKTOP)
    }
    fn move_to_desktop(&self, id: u64, index: u32) {
        if let Ok(window) = id.try_into()
            && !self.own.send(window, index)
        {
            let data = [index, PAGER, 0, 0, 0];
            self.ask(window, self.atoms._NET_WM_DESKTOP, data);
            let _ = self.conn.flush();
        }
    }
    fn watch_desktops(&self, changed: Box<dyn Fn() + Send + Sync>) {
        let own = self.own.clone();
        let spawned = std::thread::Builder::new()
            .name("paw-x display desktops".into())
            .spawn(move || {
                if let Err(err) = own.watch(&changed) {
                    log::warn!("X display's desktops no longer followed: {err}");
                }
            });
        if let Err(err) = spawned {
            log::warn!("X display's desktops not followed: {err}");
        }
    }
    fn showing_desktop(&self) -> Option<bool> {
        let showing = self.atoms._NET_SHOWING_DESKTOP;
        self.root_words(self.atoms._NET_SUPPORTED)
            .contains(&showing)
            .then(|| self.root_words(showing).first() == Some(&1))
    }
    fn show_desktop(&self, show: bool) {
        self.ask(
            self.root,
            self.atoms._NET_SHOWING_DESKTOP,
            [show.into(), 0, 0, 0, 0],
        );
        let _ = self.conn.flush();
    }
    fn focused(&self) -> Option<u64> {
        self.root_words(self.atoms._NET_ACTIVE_WINDOW)
            .first()
            .filter(|&&id| id != x11rb::NONE)
            .map(|&id| id as u64)
    }
    fn pointer(&self) -> (i32, i32) {
        self.conn
            .query_pointer(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or((0, 0), |p| (p.root_x as i32, p.root_y as i32))
    }
    fn buttons(&self) -> u16 {
        self.conn
            .query_pointer(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or(0, |p| u16::from(p.mask) & 0x1f00)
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
    fn capture(&self, window: Option<u64>, rect: Rect) -> Option<Vec<u8>> {
        let mut out = vec![0; rect.w as usize * rect.h as usize * 4];
        // The screen itself is not shown.
        let Some(window) = window else {
            return Some(out);
        };
        let window = Window::try_from(window).ok()?;
        let attributes = self.conn.get_window_attributes(window).ok()?;
        let geometry = self.conn.get_geometry(window).ok()?;
        let corner = self
            .conn
            .translate_coordinates(window, self.root, 0, 0)
            .ok()?;
        let viewable = attributes.reply().ok()?.map_state == MapState::VIEWABLE;
        let (geometry, corner) = (geometry.reply().ok()?, corner.reply().ok()?);
        if !viewable {
            return None;
        }
        let whole = Rect {
            x: 0,
            y: 0,
            w: geometry.width as u32,
            h: geometry.height as u32,
        };
        let Some(mut part) = shared(rect, whole) else {
            return Some(out);
        };
        let data = self.composited(window, part).or_else(|| {
            // Off the screen, only a pixmap has it.
            let screen = self.screen();
            part = shared(
                part,
                Rect {
                    x: -(corner.dst_x as i32),
                    y: -(corner.dst_y as i32),
                    ..screen
                },
            )?;
            self.image(window, part)
        })?;
        let (row, line) = (rect.w as usize * 4, part.w as usize * 4);
        let left = (part.x - rect.x) as usize * 4;
        for (i, pixels) in data.chunks(line).enumerate() {
            let at = ((part.y - rect.y) as usize + i) * row + left;
            out[at..at + line].copy_from_slice(pixels);
        }
        Some(out)
    }
    fn act(&self, id: u64, action: Action) {
        let Ok(window) = Window::try_from(id) else {
            return;
        };
        let a = &self.atoms;
        match action {
            Action::Configure { x, y, w, h } => {
                // Which of them are given, and static gravity: the place is
                // the window's own, not its frame's.
                let given = [x.is_some(), y.is_some(), w.is_some(), h.is_some()];
                let flags = given
                    .iter()
                    .enumerate()
                    .fold(10 | PAGER << 12, |f, (i, &g)| f | u32::from(g) << (8 + i));
                let place = |v: Option<i32>| v.unwrap_or(0) as u32;
                let data = [
                    flags,
                    place(x),
                    place(y),
                    w.unwrap_or(0).max(1),
                    h.unwrap_or(0).max(1),
                ];
                self.ask(window, a._NET_MOVERESIZE_WINDOW, data);
            }
            Action::Raise => self.ask(window, a._NET_RESTACK_WINDOW, [PAGER, 0, 0, 0, 0]),
            // The window manager takes it as a request to restore.
            Action::Show => {
                if let Ok(sent) = self.conn.map_window(window) {
                    sent.ignore_error();
                }
            }
            Action::Minimize => self.ask(window, a.WM_CHANGE_STATE, [ICONIC, 0, 0, 0, 0]),
            Action::Focus => {
                // There first: window managers (Openbox) do not go to
                // another desktop for a window, they only mark it as urgent.
                if let (Some(on), Some(desktops)) = (self.desktop_of(id), self.desktops()) {
                    let shown = match &desktops.own {
                        Some(own) => own.shown.contains(&on),
                        None => on == desktops.current,
                    };
                    if !shown {
                        self.switch_desktop(on);
                        // It may have been asked on the other connection.
                        self.own.sync();
                    }
                }
                self.ask(window, a._NET_ACTIVE_WINDOW, [PAGER, 0, 0, 0, 0])
            }
        }
        let _ = self.conn.flush();
    }

    fn icon(&self, id: u64) -> Option<Vec<u32>> {
        let property = self.atoms._NET_WM_ICON;
        let icon = self
            .conn
            .get_property(
                false,
                id.try_into().ok()?,
                property,
                AtomEnum::CARDINAL,
                0,
                ICON_WORDS,
            )
            .ok()?
            .reply()
            .ok()?;
        Some(whole_icons(words(&icon))).filter(|i| !i.is_empty())
    }
    fn icon_geometry(&self, id: u64) -> Option<[u32; 4]> {
        let property = self.atoms._NET_WM_ICON_GEOMETRY;
        let geometry = self
            .conn
            .get_property(
                false,
                id.try_into().ok()?,
                property,
                AtomEnum::CARDINAL,
                0,
                5,
            )
            .ok()?
            .reply()
            .ok()?;
        words(&geometry).try_into().ok()
    }
    fn set_icon_geometry(&self, id: u64, geometry: Option<[u32; 4]>) -> bool {
        let Ok(window) = Window::try_from(id) else {
            return false;
        };
        let property = self.atoms._NET_WM_ICON_GEOMETRY;
        // On the connection `act` asks on: there before a MapWindow after it.
        let sent = match geometry {
            Some(geometry) => self.conn.change_property32(
                PropMode::REPLACE,
                window,
                property,
                AtomEnum::CARDINAL,
                &geometry,
            ),
            None => self.conn.delete_property(window, property),
        };
        if let Ok(sent) = sent {
            sent.ignore_error();
        }
        let _ = self.conn.flush();
        true
    }

    /// GPUI's window, read as any other.
    fn capture_own(&self, handle: u64, rect: Rect) -> Option<Vec<u8>> {
        self.capture(Some(handle), rect)
    }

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

    fn has_touchpad(&self) -> bool {
        // Classes of gestures are only told to who knows them.
        let ask = || {
            let there = (self.conn).extension_information(xinput::X11_EXTENSION_NAME);
            there.ok().flatten()?;
            let asked = self.conn.xinput_xi_query_version(2, 4).ok()?;
            asked.reply().ok()?;
            self.conn.xinput_xi_query_device(0u16).ok()?.reply().ok()
        };
        let devices = ask().map_or(Vec::new(), |r| r.infos);
        let mut classes = devices.iter().flat_map(|d| &d.classes);
        classes.any(|c| c.data.as_gesture().is_some())
    }

    fn watch_swipes(
        &self,
        swiped: Box<dyn Fn(Swipe) + Send + Sync>,
        _changed: Box<dyn Fn() + Send + Sync>,
    ) {
        let (name, screen) = (self.name.clone(), self.screen);
        let spawned = std::thread::Builder::new()
            .name("paw-x display swipes".into())
            .spawn(move || {
                if let Err(err) = watch_swipes(name.as_deref(), screen, &swiped) {
                    log::info!("X display's swipes not followed: {err}");
                }
            });
        if let Err(err) = spawned {
            log::warn!("X display's swipes not followed: {err}");
        }
    }

    fn place_own(&self, handle: u64, x: i32, y: i32) {
        let _ = self
            .conn
            .configure_window(handle as Window, &ConfigureWindowAux::new().x(x).y(y));
        let _ = self.conn.flush();
    }

    fn stack_own(&self, handle: u64, under: Option<u64>) {
        let over = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
        let place = match under {
            // Siblings only: a window manager's frame, not what is in it.
            Some(window) => {
                let mut frame = window as Window;
                loop {
                    let asked = self.conn.query_tree(frame).ok();
                    match asked.and_then(|c| c.reply().ok()) {
                        Some(t) if t.parent == t.root => break,
                        Some(t) if t.parent != x11rb::NONE => frame = t.parent,
                        _ => return,
                    }
                }
                over.sibling(frame).stack_mode(StackMode::BELOW)
            }
            None => over,
        };
        if let Ok(sent) = self.conn.configure_window(handle as Window, &place) {
            sent.ignore_error();
        }
        let _ = self.conn.flush();
    }

    fn own_popup(&self, handle: u64, rect: Rect, dock: bool) {
        // GPUI made it override-redirect (a pop-up): placed by us.
        let window = handle as Window;
        // GPUI labels popups as notifications. A dock draws its own
        // shadow, so the compositor must see the client's dock type.
        if dock {
            let _ = self.conn.change_property32(
                PropMode::REPLACE,
                window,
                self.atoms._NET_WM_WINDOW_TYPE,
                AtomEnum::ATOM,
                &[self.atoms._NET_WM_WINDOW_TYPE_DOCK],
            );
        }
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
            self.atoms._NET_WM_ICON,
            AtomEnum::CARDINAL,
            &data,
        );
        let _ = self.conn.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::whole_icons;

    #[test]
    fn icons_are_whole() {
        let two = vec![1, 1, 7, 2, 1, 8, 9];
        assert_eq!(whole_icons(two.clone()), two);
        assert_eq!(whole_icons(two[..6].to_vec()), [1, 1, 7], "the second cut");
        assert!(whole_icons(vec![u32::MAX, u32::MAX, 1]).is_empty());
        assert!(whole_icons(vec![0, 4, 1, 1, 5]).is_empty());
        assert!(whole_icons(vec![1]).is_empty());
    }
}
