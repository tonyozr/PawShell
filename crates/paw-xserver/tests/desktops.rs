//! Virtual desktops of the platform as X clients see and switch them
//! (EWMH), the bare desktop, monitors, and the host's own places.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use paw_xserver::native::{Action, Desktops, Native, NativeWindow, OwnDesktops, Rect};
use paw_xserver::{HostAction, HostEvent};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux,
    ConnectionExt as _, CreateWindowAux, EventMask, StackMode, WindowClass,
};
use x11rb::rust_connection::RustConnection;

type Changed = Box<dyn Fn() + Send + Sync>;

/// Two desktops with a window on each, and one on both.
#[derive(Default)]
struct Platform {
    current: Mutex<u32>,
    bare: Mutex<bool>,
    own: Mutex<Option<OwnDesktops>>,
    /// What was asked about their number, and of removing one.
    asked: Mutex<Vec<(&'static str, u32)>>,
    changed: Mutex<Option<Changed>>,
    acted: Mutex<Vec<(u64, String)>>,
}

impl Native for Platform {
    fn screen(&self) -> Rect {
        Rect {
            x: -800,
            y: 0,
            w: 1800,
            h: 600,
        }
    }
    fn monitors(&self) -> Vec<Rect> {
        let (y, h) = (0, 600);
        vec![
            Rect {
                x: 0,
                y,
                w: 1000,
                h,
            },
            Rect {
                x: -800,
                y,
                w: 800,
                h,
            },
        ]
    }
    fn windows(&self) -> Vec<NativeWindow> {
        let current = *self.current.lock().unwrap();
        (1..=3)
            .filter(|&id| self.desktop_of(id).is_none_or(|d| d == current))
            .filter_map(|id| self.window(id))
            .collect()
    }
    fn elsewhere(&self) -> Vec<NativeWindow> {
        let current = *self.current.lock().unwrap();
        (1..=3)
            .filter(|&id| self.desktop_of(id).is_some_and(|d| d != current))
            .filter_map(|id| self.window(id))
            .collect()
    }
    fn backdrops(&self) -> Vec<u64> {
        vec![4]
    }
    fn window(&self, id: u64) -> Option<NativeWindow> {
        (1..=4).contains(&id).then(|| NativeWindow {
            id,
            title: format!("Window {id}"),
            app: "editor".into(),
            pid: 7,
            rect: Rect {
                x: 10,
                y: 10,
                w: 100,
                h: 100,
            },
            minimized: false,
            takes_focus: true,
            own: false,
        })
    }
    fn desktops(&self) -> Option<Desktops> {
        Some(Desktops {
            current: *self.current.lock().unwrap(),
            names: vec!["Work".into(), "Дом".into()],
            own: self.own.lock().unwrap().clone(),
        })
    }
    fn desktop_of(&self, id: u64) -> Option<u32> {
        [Some(0), Some(1), None][id as usize - 1]
    }
    fn switch_desktop(&self, index: u32) {
        *self.current.lock().unwrap() = index;
        if let Some(changed) = &*self.changed.lock().unwrap() {
            changed();
        }
    }
    fn set_desktop_count(&self, count: u32) {
        self.asked.lock().unwrap().push(("count", count));
    }
    fn removes_any_desktop(&self) -> bool {
        true
    }
    fn remove_desktop(&self, index: u32) {
        self.asked.lock().unwrap().push(("remove", index));
    }
    fn moves_windows(&self) -> bool {
        true
    }
    fn move_to_desktop(&self, id: u64, index: u32) {
        self.acted.lock().unwrap().push((id, format!("to {index}")));
    }
    fn watch_desktops(&self, changed: Changed) {
        *self.changed.lock().unwrap() = Some(changed);
    }
    fn showing_desktop(&self) -> Option<bool> {
        Some(*self.bare.lock().unwrap())
    }
    fn show_desktop(&self, show: bool) {
        *self.bare.lock().unwrap() = show;
    }
    fn focused(&self) -> Option<u64> {
        None
    }
    fn pointer(&self) -> (i32, i32) {
        (0, 0)
    }
    /// All but the first can be had.
    fn capture(&self, id: Option<u64>, r: Rect) -> Option<Vec<u8>> {
        (id != Some(1)).then(|| vec![0; r.w as usize * r.h as usize * 4])
    }
    fn stack_own(&self, handle: u64, under: Option<u64>) {
        let mut acted = self.acted.lock().unwrap();
        acted.push((handle, format!("under {under:?}")));
    }
    fn act(&self, id: u64, action: Action) {
        self.acted.lock().unwrap().push((id, format!("{action:?}")));
    }
}

struct Client {
    conn: RustConnection,
    root: u32,
}

impl Client {
    fn atom(&self, name: &str) -> u32 {
        let cookie = self.conn.intern_atom(false, name.as_bytes()).unwrap();
        cookie.reply().unwrap().atom
    }
    fn bytes(&self, window: u32, name: &str) -> Vec<u8> {
        let atom = self.atom(name);
        self.conn
            .get_property(false, window, atom, AtomEnum::ANY, 0, 1024)
            .unwrap()
            .reply()
            .unwrap()
            .value
    }
    fn words(&self, window: u32, name: &str) -> Vec<u32> {
        let bytes = self.bytes(window, name);
        let words = bytes.as_chunks::<4>().0;
        words.iter().map(|b| u32::from_le_bytes(*b)).collect()
    }
    fn ask(&self, window: u32, message: &str, first: u32) {
        let mask = EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT;
        let event = ClientMessageEvent::new(32, window, self.atom(message), [first, 0, 0, 0, 0]);
        self.conn
            .send_event(false, self.root, mask, event)
            .unwrap()
            .check()
            .unwrap();
    }
    /// Waits for the root to say that this changed.
    fn told(&self, name: &str) {
        let atom = self.atom(name);
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            match self.conn.poll_for_event().unwrap() {
                Some(Event::PropertyNotify(e)) if e.atom == atom => return,
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        panic!("nothing told of {name}");
    }
}

#[test]
fn desktops_are_told_and_switched() {
    let platform = Arc::new(Platform::default());
    let server = paw_xserver::start(platform.clone()).expect("server");
    let events = server.host_events();
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    let c = Client { conn, root };
    let mask = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    c.conn.change_window_attributes(root, &mask).unwrap();

    let supported = c.words(root, "_NET_SUPPORTED");
    for name in [
        "_NET_CURRENT_DESKTOP",
        "_NET_SHOWING_DESKTOP",
        "_PAW_REMOVE_DESKTOP",
        "_NET_WM_ACTION_CHANGE_DESKTOP",
    ] {
        assert!(supported.contains(&c.atom(name)), "{name}");
    }
    assert_eq!(c.words(root, "_NET_NUMBER_OF_DESKTOPS"), [2]);
    assert_eq!(c.words(root, "_NET_CURRENT_DESKTOP"), [0]);
    let names = String::from_utf8(c.bytes(root, "_NET_DESKTOP_NAMES")).unwrap();
    assert_eq!(names, "Work\0Дом\0");

    // They span the monitors, or are of one each: told as i3 does.
    assert!(!supported.contains(&c.atom("_NET_DESKTOP_VIEWPORT")));
    assert!(c.words(root, "_NET_DESKTOP_VIEWPORT").is_empty());
    *platform.own.lock().unwrap() = Some(OwnDesktops {
        monitors: vec![0, 1],
        shown: vec![0, 1],
    });
    assert_eq!(c.words(root, "_NET_DESKTOP_VIEWPORT"), [800, 0, 0, 0]);
    assert_eq!(c.words(root, "_PAW_SHOWN_DESKTOPS"), [0, 1]);
    *platform.own.lock().unwrap() = None;

    // The list is of the desktop shown; the others' windows stay.
    let [first, both] = c.words(root, "_NET_CLIENT_LIST")[..] else {
        panic!("two windows here");
    };
    assert_eq!(c.words(first, "_NET_WM_DESKTOP"), [0]);
    assert_eq!(c.words(both, "_NET_WM_DESKTOP"), [u32::MAX]);
    c.ask(root, "_NET_CURRENT_DESKTOP", 1);
    c.told("_NET_CURRENT_DESKTOP");
    assert_eq!(c.words(root, "_NET_CURRENT_DESKTOP"), [1]);
    let [second, same] = c.words(root, "_NET_CLIENT_LIST")[..] else {
        panic!("two windows there");
    };
    assert_eq!(same, both);
    assert_ne!(second, first);
    // They are listed apart, as the desktop itself is, and can be read.
    let elsewhere = c.words(root, "_PAW_CLIENT_LIST_ELSEWHERE");
    assert_eq!(elsewhere, [first]);
    let [backdrop] = c.words(root, "_PAW_DESKTOP_WINDOWS")[..] else {
        panic!("one desktop");
    };
    assert!(![first, second, both].contains(&backdrop));
    for window in [first, backdrop] {
        let g = c.conn.get_geometry(window).unwrap().reply().unwrap();
        assert_eq!((g.width, g.height), (100, 100));
    }
    // One the platform has no picture of is an error, not a black one.
    let (pixmap, gc) = (c.conn.generate_id().unwrap(), c.conn.generate_id().unwrap());
    c.conn.create_pixmap(24, pixmap, root, 10, 10).unwrap();
    c.conn.create_gc(gc, pixmap, &Default::default()).unwrap();
    for (window, had) in [(first, false), (backdrop, true)] {
        let copied = c.conn.copy_area(window, pixmap, gc, 0, 0, 0, 0, 10, 10);
        assert_eq!(copied.unwrap().check().is_ok(), had);
    }
    assert!(c.words(root, "_PAW_DOCK_WINDOWS").is_empty());
    assert_eq!(c.words(first, "_NET_WM_DESKTOP"), [0], "known elsewhere");

    c.ask(root, "_NET_SHOWING_DESKTOP", 1);
    c.told("_NET_SHOWING_DESKTOP");
    assert_eq!(c.words(root, "_NET_SHOWING_DESKTOP"), [1]);
    c.ask(root, "_NET_SHOWING_DESKTOP", 0);
    c.told("_NET_SHOWING_DESKTOP");
    assert_eq!(c.words(root, "_NET_SHOWING_DESKTOP"), [0]);

    // One more, none (which cannot be), and the first one away.
    c.ask(root, "_NET_NUMBER_OF_DESKTOPS", 3);
    c.ask(root, "_NET_NUMBER_OF_DESKTOPS", 0);
    c.ask(root, "_PAW_REMOVE_DESKTOP", 0);
    assert_eq!(c.words(root, "_NET_NUMBER_OF_DESKTOPS"), [2]);
    let asked = platform.asked.lock().unwrap().clone();
    assert_eq!(asked, [("count", 3), ("remove", 0)]);

    c.ask(first, "_NET_ACTIVE_WINDOW", 2);
    assert_eq!(c.words(root, "_NET_NUMBER_OF_DESKTOPS"), [2]);
    assert_eq!(*platform.acted.lock().unwrap(), [(1, "Focus".to_string())]);

    // A window to the other desktop, and to one there is not.
    platform.acted.lock().unwrap().clear();
    c.ask(first, "_NET_WM_DESKTOP", 1);
    c.ask(first, "_NET_WM_DESKTOP", 2);
    c.ask(root, "_NET_WM_DESKTOP", 1);
    assert_eq!(c.words(root, "_NET_NUMBER_OF_DESKTOPS"), [2]);
    assert_eq!(*platform.acted.lock().unwrap(), [(1, "to 1".to_string())]);

    // A popup goes under a window, and is over all again when asked.
    let popup = c.conn.generate_id().unwrap();
    let frameless = CreateWindowAux::new().override_redirect(1);
    c.conn
        .create_window(
            0,
            popup,
            root,
            0,
            0,
            9,
            9,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &frameless,
        )
        .unwrap()
        .check()
        .unwrap();
    server.set_handle(popup, 77);
    platform.acted.lock().unwrap().clear();
    let above = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
    let below = (ConfigureWindowAux::new().sibling(first)).stack_mode(StackMode::BELOW);
    for place in [&above, &below, &above, &above] {
        let sent = c.conn.configure_window(popup, place).unwrap();
        sent.check().unwrap();
    }
    let told = ["under Some(1)", "under None"].map(|s| (77, s.to_string()));
    assert_eq!(*platform.acted.lock().unwrap(), told);

    // The host's places: those it says it has.
    assert!(c.words(root, "_PAW_ACTIONS").is_empty());
    server.set_actions(&[HostAction::Apps]);
    c.told("_PAW_ACTIONS");
    let apps = c.atom("_PAW_ACTION_APPS");
    assert_eq!(c.words(root, "_PAW_ACTIONS"), [apps]);
    c.ask(root, "_PAW_ACTION", apps);
    assert_eq!(c.words(root, "_PAW_ACTIONS"), [apps]);
    let told: Vec<HostEvent> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(told.contains(&HostEvent::Action(HostAction::Apps)));

    // Monitors in the root's coordinates, the primary one first.
    let monitors = c.conn.randr_get_monitors(root, true).unwrap();
    let monitors = monitors.reply().unwrap().monitors;
    let places: Vec<_> = (monitors.iter())
        .map(|m| (m.primary, m.x, m.y, m.width, m.height))
        .collect();
    assert_eq!(places, [(true, 800, 0, 1000, 600), (false, 0, 0, 800, 600)]);
}

#[test]
fn a_platform_without_desktops_says_nothing_of_them() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    let c = Client { conn, root };
    let supported = c.words(root, "_NET_SUPPORTED");
    assert!(supported.contains(&c.atom("_NET_CLIENT_LIST")));
    assert!(!supported.contains(&c.atom("_NET_CURRENT_DESKTOP")));
    assert!(!supported.contains(&c.atom("_PAW_REMOVE_DESKTOP")));
    assert!(!supported.contains(&c.atom("_NET_WM_ACTION_CHANGE_DESKTOP")));
    assert!(c.words(root, "_NET_CURRENT_DESKTOP").is_empty());
    assert!(c.words(root, "_NET_SHOWING_DESKTOP").is_empty());
}
