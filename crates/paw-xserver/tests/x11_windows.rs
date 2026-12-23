//! In front of another X display, that display's application windows are
//! the platform's: X clients list, read and manage them as they do native
//! windows elsewhere. The display here is a server of ours too, with
//! windows made up, and a client in the window manager's place.

#![cfg(unix)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use paw_xserver::native::{Action, Desktops, Native, NativeWindow, Rect, x11_display};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux,
    ConnectionExt as _, CreateWindowAux, EventMask, ImageFormat, InputFocus, MapState, PropMode,
    StackMode, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

struct Display {
    windows: Mutex<Vec<NativeWindow>>,
    shown: Mutex<Vec<u64>>,
}

impl Native for Display {
    fn screen(&self) -> Rect {
        let (w, h) = (800, 600);
        Rect { x: 0, y: 0, w, h }
    }
    fn monitors(&self) -> Vec<Rect> {
        let half = |x| Rect {
            x,
            y: 0,
            w: 400,
            h: 600,
        };
        vec![half(0), half(400)]
    }
    fn windows(&self) -> Vec<NativeWindow> {
        self.windows.lock().unwrap().clone()
    }
    fn focused(&self) -> Option<u64> {
        Some(2)
    }
    fn pointer(&self) -> (i32, i32) {
        (0, 0)
    }
    /// Each pixel says its window and where in it it is.
    fn capture(&self, window: Option<u64>, r: Rect) -> Option<Vec<u8>> {
        let id = window? as u8;
        let rows = r.y..r.y + r.h as i32;
        let pixel = |y| (r.x..r.x + r.w as i32).flat_map(move |x| [x as u8, y as u8, id, 0]);
        Some(rows.flat_map(pixel).collect())
    }
    fn act(&self, id: u64, action: Action) {
        if let Action::Show = action {
            self.shown.lock().unwrap().push(id);
        }
    }
}

fn atom(conn: &RustConnection, name: &str) -> u32 {
    let cookie = conn.intern_atom(false, name.as_bytes()).unwrap();
    cookie.reply().unwrap().atom
}

fn property(conn: &RustConnection, window: u32, name: &str) -> (Vec<u32>, String) {
    let name = atom(conn, name);
    let reply = conn
        .get_property(false, window, name, AtomEnum::ANY, 0, 1024)
        .unwrap()
        .reply()
        .unwrap();
    let text = String::from_utf8_lossy(&reply.value).into_owned();
    (
        reply.value32().map(|v| v.collect()).unwrap_or_default(),
        text,
    )
}

/// The next message to the display's window manager: window, name, data.
#[track_caller]
fn asked(wm: &RustConnection) -> (u32, String, [u32; 5]) {
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if let Some(Event::ClientMessage(e)) = wm.poll_for_event().unwrap() {
            let name = wm.get_atom_name(e.type_).unwrap().reply().unwrap().name;
            return (
                e.window,
                String::from_utf8(name).unwrap(),
                e.data.as_data32(),
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the window manager was asked nothing");
}

#[test]
fn a_displays_windows_are_listed_and_managed() {
    let window = |id: u64, title: &str, x, minimized| NativeWindow {
        id,
        title: title.into(),
        app: "editor".into(),
        pid: 40 + id as u32,
        rect: Rect {
            x,
            y: 50,
            w: 200,
            h: 100,
        },
        minimized,
        takes_focus: true,
        own: false,
    };
    let display = Arc::new(Display {
        windows: Mutex::new(vec![
            window(1, "Заметки", 30, true),
            window(2, "Notes", 700, false),
            window(3, "Panel", 0, false),
            window(4, "Elsewhere", 0, false),
        ]),
        shown: Mutex::default(),
    });
    let host = paw_xserver::start(display.clone()).expect("the display");
    let (wm, screen) = RustConnection::connect(Some(&host.env)).expect("window manager");
    let host_root = wm.setup().roots[screen].root;
    let redirect = ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_REDIRECT);
    wm.change_window_attributes(host_root, &redirect)
        .unwrap()
        .check()
        .unwrap();
    let (on_host, _) = property(&wm, host_root, "_NET_CLIENT_LIST");
    // A panel, and a window on another desktop: a taskbar has neither.
    let set = |window, name: &str, kind: AtomEnum, value: u32| {
        wm.change_property32(PropMode::REPLACE, window, atom(&wm, name), kind, &[value])
            .unwrap()
            .check()
            .unwrap();
    };
    let dock = atom(&wm, "_NET_WM_WINDOW_TYPE_DOCK");
    set(on_host[2], "_NET_WM_WINDOW_TYPE", AtomEnum::ATOM, dock);
    set(host_root, "_NET_CURRENT_DESKTOP", AtomEnum::CARDINAL, 0);
    set(on_host[3], "_NET_WM_DESKTOP", AtomEnum::CARDINAL, 1);
    set(on_host[1], "_NET_WM_DESKTOP", AtomEnum::CARDINAL, u32::MAX);

    let native = x11_display(Some(&host.env)).expect("connect to the display");
    let server = paw_xserver::start(native).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;

    let (list, _) = property(&conn, root, "_NET_CLIENT_LIST");
    let &[hidden, notes] = &list[..] else {
        panic!("{list:x?}: the two application windows");
    };
    assert_eq!(property(&conn, root, "_NET_ACTIVE_WINDOW").0, [notes]);
    assert_eq!(property(&conn, hidden, "_NET_WM_NAME").1, "Заметки");
    assert_eq!(property(&conn, notes, "WM_CLASS").1, "Editor\0Editor\0");
    assert_eq!(property(&conn, notes, "_NET_WM_PID").0, [42]);
    let is_hidden = atom(&conn, "_NET_WM_STATE_HIDDEN");
    assert_eq!(property(&conn, hidden, "_NET_WM_STATE").0, [is_hidden]);
    assert!(property(&conn, notes, "_NET_WM_STATE").0.is_empty());
    let shown = |w| {
        let cookie = conn.get_window_attributes(w).unwrap();
        cookie.reply().unwrap().map_state
    };
    assert_eq!(shown(hidden), MapState::UNMAPPED);
    assert_eq!(shown(notes), MapState::VIEWABLE);
    let g = conn.get_geometry(notes).unwrap().reply().unwrap();
    assert_eq!((g.width, g.height), (200, 100));
    let at = conn.translate_coordinates(notes, root, 0, 0).unwrap();
    let at = at.reply().unwrap();
    assert_eq!((at.dst_x, at.dst_y), (700, 50));

    // Its pixels; what is off the display (x from 100 on) is black.
    let image = conn
        .get_image(ImageFormat::Z_PIXMAP, notes, 98, 7, 4, 2, !0)
        .unwrap();
    let pixels = image.reply().unwrap().data;
    let colours: Vec<_> = pixels.chunks(4).map(|p| (p[0], p[1], p[2])).collect();
    let off = (0, 0, 0);
    let expected = [
        (98, 7, 2),
        (99, 7, 2),
        off,
        off,
        (98, 8, 2),
        (99, 8, 2),
        off,
        off,
    ];
    assert_eq!(colours, expected);

    // Its icon: every size, as the display has it now, also in parts.
    let theirs = on_host[1];
    let card = |conn: &RustConnection, window, name: &str, value: &[u32]| {
        let name = atom(conn, name);
        conn.change_property32(PropMode::REPLACE, window, name, AtomEnum::CARDINAL, value)
            .unwrap()
            .check()
            .unwrap();
    };
    let listed = |window, name: &str| {
        let list = conn.list_properties(window).unwrap().reply().unwrap().atoms;
        list.contains(&atom(&conn, name))
    };
    let icon = "_NET_WM_ICON";
    assert!(property(&conn, notes, icon).0.is_empty(), "no icon");
    assert!(!listed(notes, icon));
    let sizes = [1, 2, 0xff112233, 0x80445566, 2, 1, 7, 8];
    card(&wm, theirs, icon, &sizes);
    assert_eq!(property(&conn, notes, icon).0, sizes);
    assert!(listed(notes, icon));
    assert!(
        property(&conn, hidden, icon).0.is_empty(),
        "another window's"
    );
    let part = conn
        .get_property(false, notes, atom(&conn, icon), AtomEnum::CARDINAL, 3, 2)
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(part.value32().unwrap().collect::<Vec<_>>(), sizes[3..5]);
    assert_eq!(part.bytes_after, 3 * 4);
    card(&wm, theirs, icon, &[1, 1, 9]);
    assert_eq!(property(&conn, notes, icon).0, [1, 1, 9], "changed");

    // Where it is restored from: the display's property, whoever sets it.
    let geometry = "_NET_WM_ICON_GEOMETRY";
    card(&conn, notes, geometry, &[10, 20, 30, 40]);
    assert_eq!(property(&wm, theirs, geometry).0, [10, 20, 30, 40]);
    assert!(listed(notes, geometry));
    card(&wm, theirs, geometry, &[1, 2, 3, 4]);
    assert_eq!(property(&conn, notes, geometry).0, [1, 2, 3, 4], "a dock's");
    let named = atom(&conn, geometry);
    conn.delete_property(notes, named).unwrap().check().unwrap();
    assert!(property(&wm, theirs, geometry).0.is_empty(), "deleted");
    assert!(property(&conn, notes, geometry).0.is_empty());
    assert!(!listed(notes, geometry));
    // No other property goes through.
    card(&conn, notes, "_MY_NOTE", &[5]);
    assert_eq!(property(&conn, notes, "_MY_NOTE").0, [5]);
    assert!(property(&wm, theirs, "_MY_NOTE").0.is_empty());

    // A client's own window is read from the host's window showing it.
    let create = |parent, x, y| {
        let id = conn.generate_id().unwrap();
        let (class, aux) = (WindowClass::INPUT_OUTPUT, CreateWindowAux::new());
        conn.create_window(0, id, parent, x, y, 60, 60, 0, class, 0, &aux)
            .unwrap();
        conn.map_window(id).unwrap().check().unwrap();
        id
    };
    let top = create(root, 0, 0);
    let inner = create(top, 5, 9);
    server.set_handle(top, theirs as u64);
    for (window, x, y) in [(top, 3, 4), (inner, 8, 13)] {
        let image = conn
            .get_image(ImageFormat::Z_PIXMAP, window, 3, 4, 2, 1, !0)
            .unwrap();
        let expected = [x, y, 2, 0, x + 1, y, 2, 0];
        assert_eq!(image.reply().unwrap().data, expected);
    }
    conn.destroy_window(top).unwrap().check().unwrap();

    // A stage card draws its own shadow. Preserve its dock type on the
    // host without changing the type of ordinary override-redirect menus.
    let kind = "_NET_WM_WINDOW_TYPE";
    let notification = atom(&wm, "_NET_WM_WINDOW_TYPE_NOTIFICATION");
    for is_dock in [false, true] {
        let popup = conn.generate_id().unwrap();
        let aux = CreateWindowAux::new().override_redirect(1);
        let class = WindowClass::INPUT_OUTPUT;
        conn.create_window(0, popup, root, 0, 0, 60, 60, 0, class, 0, &aux)
            .unwrap();
        if is_dock {
            let client_dock = atom(&conn, "_NET_WM_WINDOW_TYPE_DOCK");
            conn.change_property32(
                PropMode::REPLACE,
                popup,
                atom(&conn, kind),
                AtomEnum::ATOM,
                &[client_dock],
            )
            .unwrap();
        }
        conn.map_window(popup).unwrap().check().unwrap();
        set(on_host[2], kind, AtomEnum::ATOM, notification);
        server.set_handle(popup, on_host[2] as u64);
        // Round trip on the backend connection before reading on the WM's.
        property(&conn, root, "_NET_CLIENT_LIST");
        let expected = if is_dock { dock } else { notification };
        assert_eq!(property(&wm, on_host[2], kind).0, [expected]);
        conn.destroy_window(popup).unwrap().check().unwrap();
    }

    // Managed by the display's window manager, asked as a pager asks.
    let message = |name: &str, data| (theirs, name.to_string(), data);
    conn.unmap_window(notes).unwrap().check().unwrap();
    assert_eq!(asked(&wm), message("WM_CHANGE_STATE", [3, 0, 0, 0, 0]));
    conn.set_input_focus(InputFocus::PARENT, notes, 0u32)
        .unwrap()
        .check()
        .unwrap();
    assert_eq!(asked(&wm), message("_NET_ACTIVE_WINDOW", [2, 0, 0, 0, 0]));
    let place = ConfigureWindowAux::new().x(-5).width(300);
    conn.configure_window(notes, &place).unwrap();
    conn.flush().unwrap();
    // Static gravity, x and width given, from a pager.
    let flags = 10 | 1 << 8 | 1 << 10 | 2 << 12;
    let x = -5i32 as u32;
    let moved = message("_NET_MOVERESIZE_WINDOW", [flags, x, 0, 300, 1]);
    assert_eq!(asked(&wm), moved);
    let above = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
    conn.configure_window(notes, &above).unwrap();
    conn.flush().unwrap();
    assert_eq!(asked(&wm), message("_NET_RESTACK_WINDOW", [2, 0, 0, 0, 0]));
    card(&conn, hidden, geometry, &[6, 7, 8, 9]);
    conn.map_window(hidden).unwrap().check().unwrap();
    assert_eq!(property(&wm, on_host[0], geometry).0, [6, 7, 8, 9]);
    let until = Instant::now() + Duration::from_secs(5);
    while display.shown.lock().unwrap().is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(*display.shown.lock().unwrap(), [1], "restored");

    // A closed window is no longer there.
    display.windows.lock().unwrap().remove(1);
    assert_eq!(property(&conn, root, "_NET_CLIENT_LIST").0, [hidden]);
}

#[test]
fn a_displays_desktops_are_followed_and_switched() {
    let display = Arc::new(Display {
        windows: Mutex::new(vec![NativeWindow {
            id: 1,
            title: "Notes".into(),
            app: "editor".into(),
            pid: 41,
            rect: Rect {
                x: 30,
                y: 50,
                w: 200,
                h: 100,
            },
            minimized: false,
            takes_focus: true,
            own: false,
        }]),
        shown: Mutex::default(),
    });
    let host = paw_xserver::start(display).expect("the display");
    let (wm, screen) = RustConnection::connect(Some(&host.env)).expect("window manager");
    let host_root = wm.setup().roots[screen].root;
    let redirect = ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_REDIRECT);
    wm.change_window_attributes(host_root, &redirect)
        .unwrap()
        .check()
        .unwrap();
    let set = |name: &str, value: u32| {
        let (name, kind) = (atom(&wm, name), AtomEnum::CARDINAL);
        wm.change_property32(PropMode::REPLACE, host_root, name, kind, &[value])
            .unwrap()
            .check()
            .unwrap();
    };
    set("_NET_NUMBER_OF_DESKTOPS", 3);
    set("_NET_CURRENT_DESKTOP", 1);
    // Fewer names than desktops, as window managers may have it, and one
    // made up as Openbox does.
    let (names, text) = (atom(&wm, "_NET_DESKTOP_NAMES"), atom(&wm, "UTF8_STRING"));
    wm.change_property8(
        PropMode::REPLACE,
        host_root,
        names,
        text,
        "Дом\0desktop 2\0".as_bytes(),
    )
    .unwrap()
    .check()
    .unwrap();

    let native = x11_display(Some(&host.env)).expect("connect to the display");
    let server = paw_xserver::start(native).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    assert_eq!(property(&conn, root, "_NET_NUMBER_OF_DESKTOPS").0, [3]);
    assert_eq!(property(&conn, root, "_NET_CURRENT_DESKTOP").0, [1]);
    let names = property(&conn, root, "_NET_DESKTOP_NAMES").1;
    assert_eq!(names, "Дом\0Desktop 2\0Desktop 3\0");

    // Asked here, the display's window manager is.
    let current = atom(&conn, "_NET_CURRENT_DESKTOP");
    let mask = EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT;
    for (name, value) in [("_NET_CURRENT_DESKTOP", 2), ("_NET_NUMBER_OF_DESKTOPS", 4)] {
        let words = [value, 0, 0, 0, 0];
        let event = ClientMessageEvent::new(32, root, atom(&conn, name), words);
        conn.send_event(false, root, mask, event)
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(asked(&wm), (host_root, name.to_string(), words));
    }
    // A window to another desktop, likewise.
    let on_host = property(&wm, host_root, "_NET_CLIENT_LIST").0[0];
    let notes = property(&conn, root, "_NET_CLIENT_LIST").0[0];
    let moves = atom(&conn, "_NET_WM_DESKTOP");
    let event = ClientMessageEvent::new(32, notes, moves, [2, 2, 0, 0, 0]);
    conn.send_event(false, root, mask, event)
        .unwrap()
        .check()
        .unwrap();
    let words = [2, 2, 0, 0, 0];
    assert_eq!(asked(&wm), (on_host, "_NET_WM_DESKTOP".to_string(), words));
    // By EWMH only the last can be removed: nothing more is offered.
    let supported = property(&conn, root, "_NET_SUPPORTED").0;
    assert!(supported.contains(&atom(&conn, "_NET_NUMBER_OF_DESKTOPS")));
    assert!(!supported.contains(&atom(&conn, "_PAW_REMOVE_DESKTOP")));
    // Nor that windows move, where the window manager does not say so.
    let change = atom(&conn, "_NET_WM_ACTION_CHANGE_DESKTOP");
    assert!(!supported.contains(&change));

    // It switches, and that is told on.
    let listen = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    conn.change_window_attributes(root, &listen)
        .unwrap()
        .check()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    let mut to = 2;
    loop {
        // Again until it is seen: the display may not be watched yet.
        set("_NET_CURRENT_DESKTOP", to);
        std::thread::sleep(Duration::from_millis(50));
        if let Some(Event::PropertyNotify(e)) = conn.poll_for_event().unwrap()
            && e.atom == current
        {
            break;
        }
        assert!(Instant::now() < until, "nobody told");
        to = if to == 2 { 0 } else { 2 };
    }
    assert_eq!(property(&conn, root, "_NET_CURRENT_DESKTOP").0, [to]);

    // Desktops of single monitors, as i3 has them: known by the corners,
    // and the current one is shown on its monitor.
    assert!(property(&conn, root, "_PAW_SHOWN_DESKTOPS").0.is_empty());
    let (view, kind) = (atom(&wm, "_NET_DESKTOP_VIEWPORT"), AtomEnum::CARDINAL);
    let corners = [0, 0, 400, 0, 400, 0];
    wm.change_property32(PropMode::REPLACE, host_root, view, kind, &corners)
        .unwrap()
        .check()
        .unwrap();
    for (current, shown) in [(2, [0, 2]), (1, [0, 1])] {
        set("_NET_CURRENT_DESKTOP", current);
        assert_eq!(property(&conn, root, "_PAW_SHOWN_DESKTOPS").0, shown);
    }
    assert_eq!(property(&conn, root, "_NET_DESKTOP_VIEWPORT").0, corners);
}

/// A display whose window manager has desktops that span all monitors, with
/// a window on each monitor. Its lists have the windows of all desktops.
#[derive(Default)]
struct Spanning {
    /// How many, and the current one.
    desktops: Mutex<(u32, u32)>,
    /// The desktop of each window; `u32::MAX` is all.
    on: Mutex<[u32; 2]>,
    changed: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl Spanning {
    /// The window manager did something: it tells.
    fn does(&self, desktops: (u32, u32), on: [u32; 2]) {
        *self.desktops.lock().unwrap() = desktops;
        *self.on.lock().unwrap() = on;
        if let Some(changed) = &*self.changed.lock().unwrap() {
            changed();
        }
    }
}

impl Native for Spanning {
    fn screen(&self) -> Rect {
        let (w, h) = (800, 600);
        Rect { x: 0, y: 0, w, h }
    }
    fn monitors(&self) -> Vec<Rect> {
        let (y, w, h) = (0, 400, 600);
        [0, 400].map(|x| Rect { x, y, w, h }).to_vec()
    }
    fn windows(&self) -> Vec<NativeWindow> {
        [1, 2]
            .into_iter()
            .filter_map(|id| self.window(id))
            .collect()
    }
    fn window(&self, id: u64) -> Option<NativeWindow> {
        let x = [30, 500][id.checked_sub(1)? as usize];
        let (y, w, h) = (50, 200, 100);
        Some(NativeWindow {
            id,
            title: format!("Window {id}"),
            app: "editor".into(),
            pid: 41,
            rect: Rect { x, y, w, h },
            minimized: false,
            takes_focus: true,
            own: false,
        })
    }
    fn focused(&self) -> Option<u64> {
        None
    }
    fn pointer(&self) -> (i32, i32) {
        (0, 0)
    }
    /// It has no picture of any window.
    fn capture(&self, _window: Option<u64>, _r: Rect) -> Option<Vec<u8>> {
        None
    }
    fn act(&self, _id: u64, _action: Action) {}
    fn desktops(&self) -> Option<Desktops> {
        let (count, current) = *self.desktops.lock().unwrap();
        Some(Desktops {
            current,
            names: (0..count).map(|n| format!("Desktop {n}")).collect(),
            own: None,
        })
    }
    fn desktop_of(&self, id: u64) -> Option<u32> {
        Some(self.on.lock().unwrap()[id as usize - 1]).filter(|&d| d != u32::MAX)
    }
    fn moves_windows(&self) -> bool {
        true
    }
    fn watch_desktops(&self, changed: Box<dyn Fn() + Send + Sync>) {
        *self.changed.lock().unwrap() = Some(changed);
    }
}

/// Such desktops are shared out among the monitors.
#[test]
fn desktops_that_span_monitors_are_shared_out() {
    const ALL: u32 = u32::MAX;
    let display = Arc::new(Spanning::default());
    display.does((1, 0), [0, 0]);
    let host = paw_xserver::start(display.clone()).expect("the display");
    let (wm, screen) = RustConnection::connect(Some(&host.env)).expect("window manager");
    let host_root = wm.setup().roots[screen].root;
    let redirect = ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_REDIRECT);
    wm.change_window_attributes(host_root, &redirect)
        .unwrap()
        .check()
        .unwrap();
    let ids = property(&wm, host_root, "_NET_CLIENT_LIST").0;
    let (left, right) = (ids[0], ids[1]);
    let native = x11_display(Some(&host.env)).expect("connect to the display");
    let server = paw_xserver::start(native).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;

    // What it was asked just before may come again until it is done.
    let before = Mutex::new(Vec::new());
    let next = || {
        let mut before = before.lock().unwrap();
        loop {
            let (window, name, data) = asked(&wm);
            let message = (window, name, data[0]);
            if !before.iter().rev().take(3).any(|m| *m == message) {
                before.push(message.clone());
                return message;
            }
        }
    };
    let ask = |name: &str, data: [u32; 5]| {
        let event = ClientMessageEvent::new(32, root, atom(&conn, name), data);
        let mask = EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT;
        conn.send_event(false, root, mask, event)
            .unwrap()
            .check()
            .unwrap();
    };
    let is = |name: &str, value: &[u32]| {
        let until = Instant::now() + Duration::from_secs(5);
        while property(&conn, root, name).0 != value {
            let now = property(&conn, root, name).0;
            assert!(Instant::now() < until, "{name}: {now:?}, not {value:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let (count, current) = ("_NET_NUMBER_OF_DESKTOPS", "_NET_CURRENT_DESKTOP");
    let (on, shown) = ("_NET_WM_DESKTOP", "_PAW_SHOWN_DESKTOPS");

    // One for the other monitor, and the windows in sight on all.
    assert_eq!(next(), (host_root, count.into(), 2));
    assert_eq!(next(), (left, on.into(), ALL));
    assert_eq!(next(), (right, on.into(), ALL));
    display.does((2, 0), [ALL, ALL]);
    is(shown, &[0, 1]);
    is("_NET_DESKTOP_VIEWPORT", &[0, 0, 400, 0]);
    // Each belongs to its monitor's.
    let listed = property(&conn, root, "_NET_CLIENT_LIST").0;
    let home = |w: &u32| property(&conn, *w, on).0[0];
    assert_eq!(listed.iter().map(home).collect::<Vec<_>>(), [0, 1]);

    // One more on the right, and there: the left window stays in sight.
    ask("_PAW_ADD_DESKTOP", [400, 0, 0, 0, 0]);
    assert_eq!(next(), (host_root, count.into(), 3));
    display.does((3, 0), [ALL, ALL]);
    ask(current, [2, 0, 0, 0, 0]);
    assert_eq!(next(), (host_root, current.into(), 2));
    assert_eq!(next(), (right, on.into(), 1));
    display.does((3, 2), [ALL, 1]);
    is(shown, &[0, 2]);
    is("_NET_CLIENT_LIST", &listed[..1]);

    // To a window out of sight: its desktop first, then the window.
    let event = ClientMessageEvent::new(32, listed[1], atom(&conn, "_NET_ACTIVE_WINDOW"), [2; 5]);
    let mask = EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT;
    conn.send_event(false, root, mask, event).unwrap();
    conn.flush().unwrap();
    assert_eq!(next(), (right, on.into(), ALL));
    assert_eq!(next(), (host_root, current.into(), 1));
    assert_eq!(next(), (right, "_NET_ACTIVE_WINDOW".into(), 2));
    display.does((3, 1), [ALL, ALL]);
    is(shown, &[0, 1]);
    // And back.
    ask(current, [2, 0, 0, 0, 0]);
    assert_eq!(next(), (host_root, current.into(), 2));
    assert_eq!(next(), (right, on.into(), 1));
    display.does((3, 2), [ALL, 1]);
    is(shown, &[0, 2]);

    // The one in sight removed: back to the other.
    ask("_PAW_REMOVE_DESKTOP", [2, 0, 0, 0, 0]);
    assert_eq!(next(), (right, on.into(), ALL));
    assert_eq!(next(), (host_root, current.into(), 1));
    assert_eq!(next(), (host_root, count.into(), 2));
    display.does((2, 1), [ALL, ALL]);
    is(shown, &[0, 1]);
    is("_NET_CLIENT_LIST", &listed);
}
