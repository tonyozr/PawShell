use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use paw_core::{
    AppId, BackendKind, EventSender, IconData, ShellEvent, WindowBackend, WindowId, WindowInfo,
};
use x11rb::CURRENT_TIME;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux, ConnectionExt,
    EventMask, InputFocus, MapState, StackMode, Window,
};
use x11rb::rust_connection::RustConnection;

use crate::atoms::Atoms;

/// Window types that never get a dock entry.
fn is_ignored_type(atoms: &Atoms, ty: u32) -> bool {
    [
        atoms._NET_WM_WINDOW_TYPE_DESKTOP,
        atoms._NET_WM_WINDOW_TYPE_DOCK,
        atoms._NET_WM_WINDOW_TYPE_TOOLBAR,
        atoms._NET_WM_WINDOW_TYPE_MENU,
        atoms._NET_WM_WINDOW_TYPE_UTILITY,
        atoms._NET_WM_WINDOW_TYPE_SPLASH,
        atoms._NET_WM_WINDOW_TYPE_NOTIFICATION,
        atoms._NET_WM_WINDOW_TYPE_DROPDOWN_MENU,
        atoms._NET_WM_WINDOW_TYPE_POPUP_MENU,
        atoms._NET_WM_WINDOW_TYPE_TOOLTIP,
    ]
    .contains(&ty)
}

struct Shared {
    conn: RustConnection,
    root: Window,
    atoms: Atoms,
    /// An EWMH window manager is running.
    ewmh: bool,
    supports_close: bool,
}

/// Commands for X11 windows. Cheap to clone; shares the connection with the
/// event thread (x11rb connections are thread-safe).
#[derive(Clone)]
pub struct X11Backend {
    shared: Arc<Shared>,
}

/// Connects to `display` (or `$DISPLAY`) and starts the event thread.
pub fn start(display: Option<&str>, events: EventSender) -> anyhow::Result<X11Backend> {
    let (conn, screen) = RustConnection::connect(display)?;
    let root = conn.setup().roots[screen].root;
    let atoms = Atoms::new(&conn)?.reply()?;

    let supported = get_atoms(&conn, root, atoms._NET_SUPPORTED, AtomEnum::ATOM.into());
    let ewmh = supported.contains(&atoms._NET_CLIENT_LIST);
    let supports_close = supported.contains(&atoms._NET_CLOSE_WINDOW);
    log::info!(
        "X11: connected to {}, EWMH window manager: {ewmh}",
        display
            .map(str::to_owned)
            .or_else(|| std::env::var("DISPLAY").ok())
            .unwrap_or_default()
    );

    conn.change_window_attributes(
        root,
        &ChangeWindowAttributesAux::new()
            .event_mask(EventMask::PROPERTY_CHANGE | EventMask::SUBSTRUCTURE_NOTIFY),
    )?;
    conn.flush()?;

    let shared = Arc::new(Shared {
        conn,
        root,
        atoms,
        ewmh,
        supports_close,
    });
    let backend = X11Backend {
        shared: shared.clone(),
    };
    std::thread::Builder::new()
        .name("paw-x11-events".into())
        .spawn(move || {
            let mut tracker = Tracker {
                shared,
                events,
                windows: HashMap::new(),
                active: None,
            };
            if let Err(err) = tracker.run() {
                log::error!("X11 event thread stopped: {err:#}");
            }
            // Whatever we showed is gone with the connection.
            for id in tracker.windows.keys() {
                let _ = tracker
                    .events
                    .try_send(ShellEvent::WindowRemoved(window_id(*id)));
            }
        })?;
    Ok(backend)
}

fn window_id(xid: Window) -> WindowId {
    WindowId {
        backend: BackendKind::X11,
        raw: xid as u64,
    }
}

struct Tracker {
    shared: Arc<Shared>,
    events: EventSender,
    windows: HashMap<Window, WindowInfo>,
    active: Option<Window>,
}

impl Tracker {
    fn run(&mut self) -> anyhow::Result<()> {
        self.refresh_list();
        self.refresh_active();
        loop {
            let event = self.shared.conn.wait_for_event()?;
            let s = &self.shared;
            match event {
                Event::PropertyNotify(e) if e.window == s.root => {
                    if e.atom == s.atoms._NET_CLIENT_LIST {
                        self.refresh_list();
                    } else if e.atom == s.atoms._NET_ACTIVE_WINDOW {
                        self.refresh_active();
                    }
                }
                Event::PropertyNotify(e) => {
                    let a = &s.atoms;
                    let relevant = [
                        a._NET_WM_NAME,
                        AtomEnum::WM_NAME.into(),
                        a._NET_WM_STATE,
                        a.WM_STATE,
                        AtomEnum::WM_CLASS.into(),
                        a._NET_WM_WINDOW_TYPE,
                    ];
                    if relevant.contains(&e.atom) {
                        self.refresh_window(e.window);
                    }
                }
                Event::MapNotify(_) | Event::UnmapNotify(_) | Event::DestroyNotify(_)
                    if !s.ewmh =>
                {
                    self.refresh_list();
                }
                Event::DestroyNotify(e) => self.remove(e.window),
                Event::FocusIn(_) if !s.ewmh => self.refresh_active(),
                _ => {}
            }
        }
    }

    fn send(&self, event: ShellEvent) {
        let _ = self.events.try_send(event);
    }

    fn client_list(&self) -> Vec<Window> {
        let s = &self.shared;
        if s.ewmh {
            return get_atoms(
                &s.conn,
                s.root,
                s.atoms._NET_CLIENT_LIST,
                AtomEnum::WINDOW.into(),
            );
        }
        // No window manager: top-level, mapped, managed-looking windows.
        let Ok(Ok(tree)) = s.conn.query_tree(s.root).map(|c| c.reply()) else {
            return Vec::new();
        };
        tree.children
            .into_iter()
            .filter(|&w| {
                s.conn
                    .get_window_attributes(w)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .is_some_and(|a| a.map_state == MapState::VIEWABLE && !a.override_redirect)
            })
            .collect()
    }

    fn refresh_list(&mut self) {
        let current: HashSet<Window> = self.client_list().into_iter().collect();
        let gone: Vec<Window> = self
            .windows
            .keys()
            .filter(|w| !current.contains(w))
            .copied()
            .collect();
        for w in gone {
            self.remove(w);
        }
        for w in current {
            if !self.windows.contains_key(&w) {
                let _ = self.shared.conn.change_window_attributes(
                    w,
                    &ChangeWindowAttributesAux::new()
                        .event_mask(EventMask::PROPERTY_CHANGE | EventMask::FOCUS_CHANGE),
                );
                self.refresh_window(w);
            }
        }
        let _ = self.shared.conn.flush();
    }

    fn refresh_window(&mut self, w: Window) {
        match describe(&self.shared, w) {
            Some(info) => {
                if self.windows.get(&w) != Some(&info) {
                    self.windows.insert(w, info.clone());
                    self.send(ShellEvent::WindowUpserted(info));
                }
            }
            None => self.remove(w),
        }
    }

    fn remove(&mut self, w: Window) {
        if self.windows.remove(&w).is_some() {
            if self.active == Some(w) {
                self.active = None;
                self.send(ShellEvent::ActiveChanged {
                    backend: BackendKind::X11,
                    window: None,
                });
            }
            self.send(ShellEvent::WindowRemoved(window_id(w)));
        }
    }

    fn refresh_active(&mut self) {
        let s = &self.shared;
        let active = if s.ewmh {
            get_atoms(
                &s.conn,
                s.root,
                s.atoms._NET_ACTIVE_WINDOW,
                AtomEnum::WINDOW.into(),
            )
            .first()
            .copied()
        } else {
            s.conn
                .get_input_focus()
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| r.focus)
        };
        let active = active.filter(|w| self.windows.contains_key(w));
        if active != self.active {
            self.active = active;
            self.send(ShellEvent::ActiveChanged {
                backend: BackendKind::X11,
                window: active.map(window_id),
            });
        }
    }
}

fn describe(s: &Shared, w: Window) -> Option<WindowInfo> {
    let a = &s.atoms;
    let types = get_atoms(&s.conn, w, a._NET_WM_WINDOW_TYPE, AtomEnum::ATOM.into());
    if types.iter().any(|&t| is_ignored_type(a, t)) {
        return None;
    }
    let states = get_atoms(&s.conn, w, a._NET_WM_STATE, AtomEnum::ATOM.into());
    if states.contains(&a._NET_WM_STATE_SKIP_TASKBAR) {
        return None;
    }
    // Transient windows (dialogs) belong to their parent's entry.
    if !get_atoms(
        &s.conn,
        w,
        AtomEnum::WM_TRANSIENT_FOR.into(),
        AtomEnum::WINDOW.into(),
    )
    .is_empty()
    {
        return None;
    }

    let class = get_bytes(
        &s.conn,
        w,
        AtomEnum::WM_CLASS.into(),
        AtomEnum::STRING.into(),
    );
    let mut parts = class
        .split(|&b| b == 0)
        .map(|p| String::from_utf8_lossy(p).into_owned());
    let instance = parts.next().unwrap_or_default();
    let class = parts.next().filter(|c| !c.is_empty()).unwrap_or(instance);

    let mut title =
        String::from_utf8_lossy(&get_bytes(&s.conn, w, a._NET_WM_NAME, a.UTF8_STRING)).into_owned();
    if title.is_empty() {
        title = String::from_utf8_lossy(&get_bytes(
            &s.conn,
            w,
            AtomEnum::WM_NAME.into(),
            AtomEnum::ANY.into(),
        ))
        .into_owned();
    }
    let wm_state = get_u32s(&s.conn, w, a.WM_STATE, a.WM_STATE);
    let minimized =
        states.contains(&a._NET_WM_STATE_HIDDEN) || wm_state.first() == Some(&3 /* Iconic */);

    let app_name = if class.is_empty() {
        title.clone()
    } else {
        class.clone()
    };
    Some(WindowInfo {
        id: window_id(w),
        app: AppId::x11_class(if class.is_empty() { &title } else { &class }),
        app_name,
        title,
        minimized,
        exe_path: exe_of(s, w),
    })
}

#[cfg(target_os = "linux")]
fn exe_of(s: &Shared, w: Window) -> Option<std::path::PathBuf> {
    let pid = *get_u32s(&s.conn, w, s.atoms._NET_WM_PID, AtomEnum::CARDINAL.into()).first()?;
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

#[cfg(not(target_os = "linux"))]
fn exe_of(_: &Shared, _: Window) -> Option<std::path::PathBuf> {
    None
}

fn get_bytes(conn: &RustConnection, w: Window, prop: u32, ty: u32) -> Vec<u8> {
    conn.get_property(false, w, prop, ty, 0, 4096)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.value)
        .unwrap_or_default()
}

fn get_u32s(conn: &RustConnection, w: Window, prop: u32, ty: u32) -> Vec<u32> {
    conn.get_property(false, w, prop, ty, 0, u32::MAX / 4)
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|r| r.value32().map(|v| v.collect()))
        .unwrap_or_default()
}

fn get_atoms(conn: &RustConnection, w: Window, prop: u32, ty: u32) -> Vec<u32> {
    get_u32s(conn, w, prop, ty)
}

impl X11Backend {
    fn client_message(&self, window: Window, message_type: u32, data: [u32; 5]) {
        let s = &self.shared;
        let event = ClientMessageEvent::new(32, window, message_type, data);
        let _ = s.conn.send_event(
            false,
            s.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        );
        let _ = s.conn.flush();
    }
}

impl WindowBackend for X11Backend {
    fn kind(&self) -> BackendKind {
        BackendKind::X11
    }

    fn activate(&self, window: WindowId) {
        let w = window.raw as Window;
        let s = &self.shared;
        if s.ewmh {
            // Source indication 2: request from a pager/taskbar.
            self.client_message(w, s.atoms._NET_ACTIVE_WINDOW, [2, CURRENT_TIME, 0, 0, 0]);
        } else {
            let _ = s.conn.map_window(w);
            let _ = s
                .conn
                .configure_window(w, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
            let _ = s.conn.set_input_focus(InputFocus::PARENT, w, CURRENT_TIME);
            let _ = s.conn.flush();
        }
    }

    fn minimize(&self, window: WindowId) {
        // ICCCM 4.1.4: ask the WM to iconify.
        self.client_message(
            window.raw as Window,
            self.shared.atoms.WM_CHANGE_STATE,
            [3, 0, 0, 0, 0],
        );
    }

    fn close(&self, window: WindowId) {
        let w = window.raw as Window;
        let s = &self.shared;
        if s.supports_close {
            self.client_message(w, s.atoms._NET_CLOSE_WINDOW, [CURRENT_TIME, 2, 0, 0, 0]);
            return;
        }
        let protocols = get_atoms(&s.conn, w, s.atoms.WM_PROTOCOLS, AtomEnum::ATOM.into());
        if protocols.contains(&s.atoms.WM_DELETE_WINDOW) {
            let event = ClientMessageEvent::new(
                32,
                w,
                s.atoms.WM_PROTOCOLS,
                [s.atoms.WM_DELETE_WINDOW, CURRENT_TIME, 0, 0, 0],
            );
            let _ = s.conn.send_event(false, w, EventMask::NO_EVENT, event);
        } else {
            let _ = s.conn.kill_client(w);
        }
        let _ = s.conn.flush();
    }

    fn window_icon(&self, window: WindowId, size: u32) -> Option<IconData> {
        let s = &self.shared;
        let data = get_u32s(
            &s.conn,
            window.raw as Window,
            s.atoms._NET_WM_ICON,
            AtomEnum::CARDINAL.into(),
        );
        // A sequence of [width, height, width*height ARGB pixels].
        let mut best: Option<(u32, u32, &[u32])> = None;
        let mut rest = &data[..];
        while rest.len() >= 2 {
            let (w, h) = (rest[0], rest[1]);
            let len = (w as usize).saturating_mul(h as usize);
            if w == 0 || h == 0 || rest.len() < 2 + len {
                break;
            }
            let pixels = &rest[2..2 + len];
            rest = &rest[2 + len..];
            let better = match best {
                None => true,
                // Prefer the smallest icon that is at least `size`, else the largest.
                Some((bw, _, _)) => (w >= size && (bw < size || w < bw)) || (bw < size && w > bw),
            };
            if better {
                best = Some((w, h, pixels));
            }
        }
        let (width, height, pixels) = best?;
        let mut bgra = Vec::with_capacity(pixels.len() * 4);
        for &argb in pixels {
            // ARGB as a native u32 is B, G, R, A in little-endian memory order.
            bgra.extend_from_slice(&[
                argb as u8,
                (argb >> 8) as u8,
                (argb >> 16) as u8,
                (argb >> 24) as u8,
            ]);
        }
        Some(IconData {
            width,
            height,
            bgra,
        })
    }
}
