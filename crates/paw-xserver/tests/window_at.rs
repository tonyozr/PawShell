//! QueryPointer and TranslateCoordinates name the root's child under a
//! point: clients' windows as well as the platform's, by what is on top
//! and by where SHAPE lets them take the pointer.

use std::sync::{Arc, Mutex};

use paw_xserver::native::{Action, Native, NativeWindow, Rect};
use x11rb::connection::Connection;
use x11rb::properties::WmHints;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ClipOrdering, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, Rectangle,
    WindowClass,
};
use x11rb::rust_connection::RustConnection;

/// The handle of the host's window showing a client's.
const HOST: u64 = 2;

/// A platform whose screen does not start at 0, 0, with its windows.
struct Desktop {
    pointer: Mutex<(i32, i32)>,
    buttons: Mutex<u16>,
    windows: Mutex<Vec<NativeWindow>>,
}

impl Native for Desktop {
    fn screen(&self) -> Rect {
        Rect {
            x: -100,
            y: -50,
            w: 1000,
            h: 800,
        }
    }
    fn windows(&self) -> Vec<NativeWindow> {
        self.windows.lock().unwrap().clone()
    }
    fn focused(&self) -> Option<u64> {
        None
    }
    fn pointer(&self) -> (i32, i32) {
        *self.pointer.lock().unwrap()
    }
    fn buttons(&self) -> u16 {
        *self.buttons.lock().unwrap()
    }
    fn capture(&self, _window: Option<u64>, _rect: Rect) -> Option<Vec<u8>> {
        None
    }
    fn act(&self, _id: u64, _action: Action) {}
}

/// A platform window at a place on the root.
fn native(id: u64, x: i32, y: i32, w: u32, h: u32) -> NativeWindow {
    NativeWindow {
        id,
        title: format!("window {id}"),
        app: "app".into(),
        pid: 1,
        rect: Rect {
            x: x - 100,
            y: y - 50,
            w,
            h,
        },
        minimized: false,
        takes_focus: true,
        own: false,
    }
}

/// A mapped 100x100 client window.
fn window(conn: &RustConnection, root: u32, x: i16, y: i16, popup: bool) -> u32 {
    let id = conn.generate_id().unwrap();
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        id,
        root,
        x,
        y,
        100,
        100,
        0,
        WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new().override_redirect(u32::from(popup)),
    )
    .unwrap();
    conn.map_window(id).unwrap().check().unwrap();
    id
}

#[test]
fn a_window_that_takes_no_focus_says_so() {
    let keyboard = NativeWindow {
        takes_focus: false,
        ..native(2, 0, 0, 100, 100)
    };
    let desktop = Arc::new(Desktop {
        pointer: Mutex::new((0, 0)),
        buttons: Mutex::new(0),
        windows: Mutex::new(vec![native(1, 200, 200, 300, 300), keyboard]),
    });
    let server = paw_xserver::start(desktop).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    let list = conn.intern_atom(false, b"_NET_CLIENT_LIST").unwrap();
    let list = list.reply().unwrap().atom;
    let listed = conn.get_property(false, root, list, AtomEnum::WINDOW, 0, 9);
    let listed = listed.unwrap().reply().unwrap();
    let input: Vec<_> = listed
        .value32()
        .expect("windows")
        .map(|w| {
            let hints = WmHints::get(&conn, w).unwrap().reply().unwrap();
            hints.expect("WM_HINTS").input
        })
        .collect();
    assert_eq!(input, [Some(true), Some(false)]);
}

#[test]
fn the_child_under_a_point_may_be_a_clients_window() {
    let desktop = Arc::new(Desktop {
        pointer: Mutex::new((0, 0)),
        buttons: Mutex::new(0),
        windows: Mutex::new(vec![native(1, 200, 200, 300, 300)]),
    });
    let server = paw_xserver::start(desktop.clone()).expect("server");
    let _events = server.host_events();
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    // What is at a point of the root, by both requests.
    let at = |x: i16, y: i16| {
        *desktop.pointer.lock().unwrap() = (x as i32 - 100, y as i32 - 50);
        let pointer = conn.query_pointer(root).unwrap().reply().unwrap();
        assert_eq!((pointer.root_x, pointer.root_y), (x, y));
        let there = conn.translate_coordinates(root, root, x, y).unwrap();
        assert_eq!(there.reply().unwrap().child, pointer.child);
        pointer.child
    };

    let platform = at(300, 300);
    assert_ne!(platform, 0, "the platform's window");
    assert_eq!(at(10, 10), 0, "nothing there");

    // A popup is over the platform's windows, to its last pixel.
    let popup = window(&conn, root, 150, 250, true);
    assert_eq!(at(150, 250), popup);
    assert_eq!(at(249, 349), popup, "over the platform's window");
    assert_eq!(at(250, 349), platform);
    // The later one is on top, until restacked.
    let over = window(&conn, root, 150, 250, true);
    assert_eq!(at(210, 300), over);
    conn.configure_window(
        popup,
        &ConfigureWindowAux::new().stack_mode(x11rb::protocol::xproto::StackMode::ABOVE),
    )
    .unwrap();
    assert_eq!(at(210, 300), popup);
    conn.unmap_window(over).unwrap();

    // Passed through where it takes no pointer.
    let shape = |rects: &[Rectangle]| {
        let (set, input) = (shape::SO::SET, shape::SK::INPUT);
        conn.shape_rectangles(set, input, ClipOrdering::UNSORTED, popup, 0, 0, rects)
            .unwrap();
    };
    shape(&[Rectangle {
        x: 0,
        y: 0,
        width: 100,
        height: 20,
    }]);
    assert_eq!(at(210, 260), popup);
    assert_eq!(at(210, 300), platform);
    shape(&[]);
    assert_eq!(at(210, 260), platform);
    conn.unmap_window(popup).unwrap();

    // A client's ordinary window the platform does not list: under its own.
    let plain = window(&conn, root, 150, 250, false);
    assert_eq!(at(160, 300), plain);
    assert_eq!(at(210, 300), platform);
    // Listed, it is where the platform has it, as the client's window.
    server.set_handle(plain, HOST);
    let shown = native(HOST, 150, 250, 100, 100);
    desktop.windows.lock().unwrap().push(shown);
    assert_eq!(at(210, 300), plain);
    desktop.windows.lock().unwrap().reverse();
    assert_eq!(at(210, 300), platform);

    conn.destroy_window(plain).unwrap();
    desktop.windows.lock().unwrap().retain(|w| w.id != HOST);
    assert_eq!(at(160, 300), 0, "gone");
}

#[test]
fn a_button_held_over_a_platforms_window_is_told() {
    let desktop = Arc::new(Desktop {
        pointer: Mutex::new((0, 0)),
        buttons: Mutex::new(0),
        windows: Mutex::new(vec![native(1, 200, 200, 300, 300)]),
    });
    let server = paw_xserver::start(desktop.clone()).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    let held = || u16::from(conn.query_pointer(root).unwrap().reply().unwrap().mask);
    assert_eq!(held(), 0);
    *desktop.buttons.lock().unwrap() = 0x100;
    assert_eq!(held(), 0x100);
    *desktop.buttons.lock().unwrap() = 0;
    assert_eq!(held(), 0);
}

#[test]
fn a_click_reaches_the_card_through_a_stage_animation() {
    use paw_xserver::Pointer;
    use x11rb::protocol::{
        Event,
        xproto::{ChangeWindowAttributesAux, EventMask},
    };

    let server = paw_xserver::start(paw_xserver::native::none()).unwrap();
    let (conn, screen) = RustConnection::connect(Some(&server.env)).unwrap();
    let root = conn.setup().roots[screen].root;
    let card = window(&conn, root, 10, 20, true);
    let buttons = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE;
    conn.change_window_attributes(card, &ChangeWindowAttributesAux::new().event_mask(buttons))
        .unwrap();
    let overlay = window(&conn, root, 0, 0, true);
    conn.shape_rectangles(
        shape::SO::SET,
        shape::SK::INPUT,
        ClipOrdering::UNSORTED,
        overlay,
        0,
        0,
        &[],
    )
    .unwrap()
    .check()
    .unwrap();
    server.pointer(card, Pointer::Press(1), 30, 40, 0);
    server.pointer(card, Pointer::Release(1), 30, 40, 0);
    conn.get_input_focus().unwrap().reply().unwrap();
    assert!(
        matches!(conn.poll_for_event().unwrap(), Some(Event::ButtonPress(e)) if e.event == card)
    );
    assert!(
        matches!(conn.poll_for_event().unwrap(), Some(Event::ButtonRelease(e)) if e.event == card)
    );
}
