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

use crate::appmenu::{AppMenus, GtkMenuHints, MenuHints};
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

/// Finds the installed app a window belongs to, from its class and
/// program: the platform's list of apps knows its name ("Files" for the
/// class `org.gnome.Nautilus`) and the class that stands for it, so that
/// windows and pins of one app agree (Firefox's windows say `firefox`, its
/// desktop entry is `org.mozilla.firefox`).
pub type AppNamer = Box<dyn Fn(&str, Option<&std::path::Path>) -> Option<NamedApp> + Send + Sync>;

#[derive(Clone, Debug)]
pub struct NamedApp {
    pub name: String,
    /// The class standing for the app ([`AppId::x11_class`]).
    pub class: String,
}

struct Shared {
    conn: RustConnection,
    /// Reads apps' global menus, where the platform can.
    menus: Option<Arc<dyn AppMenus>>,
    namer: Option<AppNamer>,
    /// The namer's answers, by class: windows retitle often.
    names: std::sync::Mutex<HashMap<String, Option<NamedApp>>>,
    root: Window,
    atoms: Atoms,
    /// An EWMH window manager is running.
    ewmh: bool,
    supports_close: bool,
    /// The windows the window manager lists (`_NET_CLIENT_LIST`), shown or
    /// not: only these are described again when a property changes. A
    /// closing window leaves the list first and may change a property
    /// after (Qt's `WM_STATE`); described, it would come back into the
    /// dock, and its end, reparented under the frame, is not seen here.
    listed: std::sync::Mutex<HashSet<Window>>,
    /// Of those, the ones the shell was told of (its dock's), as told: a
    /// menu registered or changed tells it again only about these, and
    /// only as the event thread last described them. Qt registers menus
    /// for windows it never shows, and unregisters them as its windows
    /// close: described then, a window would come into the dock (with no
    /// class when already gone: an empty icon that stayed). The event
    /// thread tells the shell of a window while holding this, so the
    /// shell never hears of one after it heard it closed.
    shown: std::sync::Mutex<HashMap<Window, WindowInfo>>,
}

/// Commands for X11 windows. Cheap to clone; shares the connection with the
/// event thread (x11rb connections are thread-safe).
#[derive(Clone)]
pub struct X11Backend {
    shared: Arc<Shared>,
}

/// Connects to `display` (or `$DISPLAY`) and starts the event thread.
pub fn start(
    display: Option<&str>,
    events: EventSender,
    namer: Option<AppNamer>,
    menus: Option<Arc<dyn AppMenus>>,
) -> anyhow::Result<X11Backend> {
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
            // STRUCTURE_NOTIFY: the root's own ConfigureNotify, a new size.
            .event_mask(
                EventMask::PROPERTY_CHANGE
                    | EventMask::SUBSTRUCTURE_NOTIFY
                    | EventMask::STRUCTURE_NOTIFY,
            ),
    )?;
    conn.flush()?;

    let shared = Arc::new(Shared {
        conn,
        menus,
        namer,
        names: Default::default(),
        root,
        atoms,
        ewmh,
        supports_close,
        listed: Default::default(),
        shown: Default::default(),
    });
    let backend = X11Backend {
        shared: shared.clone(),
    };
    // A window's menu registered or changed: the shell reads it again.
    if let Some(menus) = &shared.menus {
        let s = shared.clone();
        let events = events.clone();
        menus.watch(Box::new(move |xid| {
            let Ok(shown) = s.shown.lock() else { return };
            if let Some(info) = shown.get(&xid) {
                let _ = events.try_send(ShellEvent::WindowUpserted(info.clone()));
            }
        }));
    }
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
                    } else if e.atom == s.atoms._NET_CURRENT_DESKTOP {
                        // Which of them are here now.
                        let known: Vec<Window> = self.windows.keys().copied().collect();
                        for w in known {
                            self.refresh_window(w);
                        }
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
                        a._NET_WM_DESKTOP,
                    ];
                    let menu = [
                        a._KDE_NET_WM_APPMENU_SERVICE_NAME,
                        a._KDE_NET_WM_APPMENU_OBJECT_PATH,
                        a._GTK_UNIQUE_BUS_NAME,
                        a._GTK_MENUBAR_OBJECT_PATH,
                    ];
                    if relevant.contains(&e.atom) {
                        if self.is_listed(e.window) {
                            self.refresh_window(e.window);
                        }
                    } else if menu.contains(&e.atom)
                        && let Some(info) = self.windows.get(&e.window)
                    {
                        // Same window, new menu: the shell reads it again.
                        self.send(ShellEvent::WindowUpserted(info.clone()));
                    }
                }
                Event::MapNotify(_) | Event::UnmapNotify(_) | Event::DestroyNotify(_)
                    if !s.ewmh =>
                {
                    self.refresh_list();
                }
                Event::DestroyNotify(e) => self.remove(e.window),
                Event::FocusIn(_) if !s.ewmh => self.refresh_active(),
                // The screen changed size (a new display mode): the shell
                // fits its windows and places the wallpaper again.
                Event::ConfigureNotify(e) if e.window == s.root => {
                    log::info!("X11: screen is now {}x{}", e.width, e.height);
                    self.send(ShellEvent::AppearanceChanged);
                }
                _ => {}
            }
        }
    }

    fn is_listed(&self, w: Window) -> bool {
        self.shared.listed.lock().is_ok_and(|l| l.contains(&w))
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
        if let Ok(mut listed) = self.shared.listed.lock() {
            listed.clone_from(&current);
        }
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
                    let mut shown = self.shared.shown.lock().unwrap_or_else(|e| e.into_inner());
                    shown.insert(w, info.clone());
                    self.send(ShellEvent::WindowUpserted(info));
                }
            }
            None => self.remove(w),
        }
    }

    fn remove(&mut self, w: Window) {
        if self.windows.remove(&w).is_some() {
            let shared = self.shared.clone();
            let mut shown = shared.shown.lock().unwrap_or_else(|e| e.into_inner());
            shown.remove(&w);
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
        // Our own menus and panels take the keyboard (window managers then
        // report no active window): the app stays the active one meanwhile.
        if active.is_none() && self.active.is_some() && self.focus_is_ours() {
            return;
        }
        if active != self.active {
            self.active = active;
            self.send(ShellEvent::ActiveChanged {
                backend: BackendKind::X11,
                window: active.map(window_id),
            });
        }
    }
}

impl Tracker {
    /// Whether the keyboard is in a window of this process (a pop-up of the
    /// shell that runs this backend).
    fn focus_is_ours(&self) -> bool {
        let s = &self.shared;
        let Some(focus) = s
            .conn
            .get_input_focus()
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.focus)
            .filter(|&w| w > 1 && w != s.root)
        else {
            return false;
        };
        get_u32s(
            &s.conn,
            focus,
            s.atoms._NET_WM_PID,
            AtomEnum::CARDINAL.into(),
        )
        .first()
            == Some(&std::process::id())
    }
}

/// The desktop a window is on, if that is not the current one.
fn other_desktop(s: &Shared, w: Window) -> Option<u32> {
    let desktop = |w, property| {
        get_u32s(&s.conn, w, property, AtomEnum::CARDINAL.into())
            .first()
            .copied()
    };
    let on = desktop(w, s.atoms._NET_WM_DESKTOP)?;
    let current = desktop(s.root, s.atoms._NET_CURRENT_DESKTOP)?;
    // 0xFFFFFFFF: on all of them.
    (on != current && on != u32::MAX).then_some(on)
}

fn describe(s: &Shared, w: Window) -> Option<WindowInfo> {
    let a = &s.atoms;
    // Gone already (closed while we looked): no window, not one with no
    // class, name or type, which every read of a gone window gives.
    s.conn.get_window_attributes(w).ok()?.reply().ok()?;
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

    let elsewhere = other_desktop(s, w).is_some();

    let exe_path = exe_of(s, w);
    let named = s.namer.as_ref().and_then(|namer| {
        s.names
            .lock()
            .unwrap()
            .entry(class.clone())
            .or_insert_with(|| namer(&class, exe_path.as_deref()))
            .clone()
    });
    let own = if class.is_empty() { &title } else { &class };
    let (app, app_name) = match named {
        Some(named) => (AppId::x11_class(&named.class), named.name),
        None => (AppId::x11_class(own), own.clone()),
    };
    Some(WindowInfo {
        id: window_id(w),
        app,
        app_name,
        title,
        minimized,
        elsewhere,
        exe_path,
    })
}

#[cfg(target_os = "linux")]
fn exe_of(s: &Shared, w: Window) -> Option<std::path::PathBuf> {
    let pid = *get_u32s(&s.conn, w, s.atoms._NET_WM_PID, AtomEnum::CARDINAL.into()).first()?;
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

/// FreeBSD: the kernel's record of the image (`kern.proc.pathname.<pid>`);
/// procfs is not mounted there by default.
#[cfg(target_os = "freebsd")]
fn exe_of(s: &Shared, w: Window) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStringExt as _;
    let pid = *get_u32s(&s.conn, w, s.atoms._NET_WM_PID, AtomEnum::CARDINAL.into()).first()?;
    let mib = [
        libc::CTL_KERN,
        libc::KERN_PROC,
        libc::KERN_PROC_PATHNAME,
        pid as libc::c_int,
    ];
    let mut path = vec![0u8; libc::PATH_MAX as usize];
    let mut len = path.len();
    // SAFETY: the buffer and its length are ours; the kernel writes at
    // most `len` bytes and reports how many.
    let found = unsafe {
        libc::sysctl(
            mib.as_ptr(),
            mib.len() as libc::c_uint,
            path.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null(),
            0,
        )
    } == 0;
    // `len` counts the closing NUL.
    path.truncate(len.saturating_sub(1));
    (found && !path.is_empty()).then(|| std::ffi::OsString::from_vec(path).into())
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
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

/// A UTF-8 (or Latin-1) string property; `None` when unset or empty.
fn get_string(s: &Shared, w: Window, prop: u32) -> Option<String> {
    let bytes = get_bytes(&s.conn, w, prop, AtomEnum::ANY.into());
    let text = String::from_utf8_lossy(&bytes)
        .trim_end_matches('\0')
        .to_string();
    (!text.is_empty()).then_some(text)
}

/// Where the window's properties say its menus are.
fn menu_hints(s: &Shared, w: Window) -> MenuHints {
    let a = &s.atoms;
    let dbusmenu = get_string(s, w, a._KDE_NET_WM_APPMENU_SERVICE_NAME).zip(get_string(
        s,
        w,
        a._KDE_NET_WM_APPMENU_OBJECT_PATH,
    ));
    let gtk = get_string(s, w, a._GTK_UNIQUE_BUS_NAME).map(|bus_name| GtkMenuHints {
        bus_name,
        menubar_path: get_string(s, w, a._GTK_MENUBAR_OBJECT_PATH),
        app_menu_path: get_string(s, w, a._GTK_APP_MENU_OBJECT_PATH),
        application_path: get_string(s, w, a._GTK_APPLICATION_OBJECT_PATH),
        window_path: get_string(s, w, a._GTK_WINDOW_OBJECT_PATH),
    });
    MenuHints { dbusmenu, gtk }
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

    fn menu_titles(&self, window: WindowId) -> Vec<String> {
        let s = &self.shared;
        let Some(menus) = &s.menus else {
            return Vec::new();
        };
        let w = window.raw as Window;
        menus.titles(w, &menu_hints(s, w))
    }

    fn menu_items(&self, window: WindowId, index: usize) -> paw_core::MenuOpen {
        let s = &self.shared;
        let Some(menus) = &s.menus else {
            return paw_core::MenuOpen::Nothing;
        };
        let w = window.raw as Window;
        menus.items(w, &menu_hints(s, w), index)
    }

    fn invoke_menu(&self, window: WindowId, command: u64) {
        if let Some(menus) = &self.shared.menus {
            menus.invoke(window.raw as Window, command);
        }
    }

    fn menu_all(&self, window: WindowId) -> Vec<paw_core::MenuItem> {
        let s = &self.shared;
        let Some(menus) = &s.menus else {
            return Vec::new();
        };
        let w = window.raw as Window;
        menus.all(w, &menu_hints(s, w))
    }

    fn menu_search(&self, window: WindowId) -> Vec<paw_core::MenuSearchEntry> {
        let mut entries = Vec::new();
        paw_core::menu::collect_search_entries(
            &self.menu_all(window),
            &mut Vec::new(),
            &mut entries,
        );
        entries
    }

    fn activate(&self, window: WindowId) {
        let w = window.raw as Window;
        let s = &self.shared;
        if s.ewmh {
            // There first: window managers (Openbox) do not go to another
            // desktop for a window, they only mark it as urgent.
            if let Some(desktop) = other_desktop(s, w) {
                let data = [desktop, CURRENT_TIME, 0, 0, 0];
                self.client_message(s.root, s.atoms._NET_CURRENT_DESKTOP, data);
            }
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

    fn force_quit(&self, window: WindowId) {
        let s = &self.shared;
        let Some(&pid) = get_u32s(
            &s.conn,
            window.raw as Window,
            s.atoms._NET_WM_PID,
            AtomEnum::CARDINAL.into(),
        )
        .first() else {
            // No process to end: cut the client off the server instead.
            let _ = s.conn.kill_client(window.raw as Window);
            let _ = s.conn.flush();
            return;
        };
        // Never ourselves. (On Windows, against an X server there, the
        // pid is not one of ours to end.)
        #[cfg(unix)]
        if pid != std::process::id() && pid != 0 {
            // SAFETY: plain syscall; the pid comes from the window's own claim.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
        #[cfg(not(unix))]
        let _ = pid;
    }

    fn zoom(&self, window: WindowId) {
        let a = &self.shared.atoms;
        // _NET_WM_STATE_TOGGLE = 2; source indication 2 (pager).
        self.client_message(
            window.raw as Window,
            a._NET_WM_STATE,
            [
                2,
                a._NET_WM_STATE_MAXIMIZED_VERT,
                a._NET_WM_STATE_MAXIMIZED_HORZ,
                2,
                0,
            ],
        );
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
