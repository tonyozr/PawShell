//! Dockapps: a withdrawn leader with an icon window is shown through the
//! host as a widget (the icon window), never as windows of its own; the
//! host reads what it needs (class, command, PawShell's `_PAW_WIDGET`) and
//! can cut the client off.

use std::time::Duration;

use paw_xserver::HostEvent;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, PropMode};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// WM_HINTS flags.
const STATE_HINT: u32 = 1 << 1;
const ICON_WINDOW_HINT: u32 = 1 << 3;

fn window(conn: &RustConnection, root: u32, size: u16) -> u32 {
    let id = conn.generate_id().unwrap();
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        id,
        root,
        0,
        0,
        size,
        size,
        0,
        xproto::WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &xproto::CreateWindowAux::new().background_pixel(0x202020),
    )
    .unwrap();
    id
}

fn atom(conn: &RustConnection, name: &str) -> u32 {
    conn.intern_atom(false, name.as_bytes())
        .unwrap()
        .reply()
        .unwrap()
        .atom
}

/// The next host event, skipping repaints.
fn next(events: &async_channel::Receiver<HostEvent>) -> HostEvent {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match events.try_recv() {
            Ok(HostEvent::Damaged(_) | HostEvent::Title(_)) => {}
            Ok(event) => return event,
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(err) => panic!("no host event: {err}"),
        }
    }
}

#[test]
fn dockapp_is_a_widget() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let events = server.host_events();
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;

    // An ordinary window first: a window of its own.
    let plain = window(&conn, root, 100);
    // WM_HINTS with initial_state 0 but no StateHint: not a dockapp.
    conn.change_property32(
        PropMode::REPLACE,
        plain,
        AtomEnum::WM_HINTS,
        AtomEnum::WM_HINTS,
        &[0, 1, 0, 0, 0, 0, 0, 0, 0],
    )
    .unwrap();
    conn.map_window(plain).unwrap();
    conn.sync().unwrap();
    assert!(matches!(next(&events), HostEvent::Mapped(id) if id == plain));

    let leader = window(&conn, root, 1);
    let icon = window(&conn, root, 56);
    conn.change_property8(
        PropMode::REPLACE,
        leader,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        b"hello\0Hello\0",
    )
    .unwrap();
    conn.change_property8(
        PropMode::REPLACE,
        leader,
        AtomEnum::WM_COMMAND,
        AtomEnum::STRING,
        b"/usr/bin/hello\0--big\0",
    )
    .unwrap();
    let widget = atom(&conn, "_PAW_WIDGET");
    conn.change_property32(
        PropMode::REPLACE,
        leader,
        widget,
        AtomEnum::CARDINAL,
        &[1, 1, 0xff10_2030, 0x0101, 0x0201],
    )
    .unwrap();
    conn.change_property32(
        PropMode::REPLACE,
        leader,
        AtomEnum::WM_HINTS,
        AtomEnum::WM_HINTS,
        &[
            STATE_HINT | ICON_WINDOW_HINT,
            0,
            0,
            0,
            icon,
            0,
            0,
            0,
            leader,
        ],
    )
    .unwrap();
    conn.change_window_attributes(
        icon,
        &xproto::ChangeWindowAttributesAux::new()
            .event_mask(xproto::EventMask::EXPOSURE | xproto::EventMask::BUTTON_PRESS),
    )
    .unwrap();
    // As dockapps do: the leader is mapped, not the icon.
    conn.map_window(leader).unwrap();
    conn.sync().unwrap();
    assert!(matches!(next(&events), HostEvent::DockApp(id) if id == icon));

    let app = server.dockapp(icon).expect("described");
    assert_eq!(app.leader, leader);
    assert_eq!(
        (app.instance.as_str(), app.class.as_str()),
        ("hello", "Hello")
    );
    assert_eq!(app.command, ["/usr/bin/hello", "--big"]);
    assert_eq!((app.width, app.height), (56, 56));
    assert!(app.takes_clicks);
    let hints = app.widget.expect("_PAW_WIDGET");
    assert!(hints.resizable);
    assert_eq!(hints.plate, Some(0xff10_2030));
    assert_eq!(hints.sizes, [(1, 1), (2, 1)]);

    // The icon window was mapped for it: it is told to draw.
    let exposed = (0..10)
        .filter_map(|_| conn.wait_for_event().ok())
        .any(|e| matches!(e, x11rb::protocol::Event::Expose(e) if e.window == icon));
    assert!(exposed, "the icon window hears Expose");

    // What it draws is the widget's.
    let gc = conn.generate_id().unwrap();
    conn.create_gc(gc, icon, &xproto::CreateGCAux::new().foreground(0x40d060))
        .unwrap();
    conn.poly_fill_arc(
        icon,
        gc,
        &[xproto::Arc {
            x: 13,
            y: 13,
            width: 30,
            height: 30,
            angle1: 0,
            angle2: 360 * 64,
        }],
    )
    .unwrap();
    conn.sync().unwrap();
    assert!(!server.scene(icon)[0].ops.is_empty());

    // Tools that manage windows see a part of the desktop, not a window.
    let atoms_of = |window: u32, name: &str| -> Vec<u32> {
        conn.get_property(false, window, atom(&conn, name), AtomEnum::ATOM, 0, 32)
            .unwrap()
            .reply()
            .unwrap()
            .value32()
            .map(|v| v.collect())
            .unwrap_or_default()
    };
    for window in [icon, leader] {
        assert_eq!(
            atoms_of(window, "_NET_WM_WINDOW_TYPE"),
            [atom(&conn, "_NET_WM_WINDOW_TYPE_DESKTOP")]
        );
        let states = atoms_of(window, "_NET_WM_STATE");
        for s in ["STICKY", "BELOW", "SKIP_TASKBAR", "SKIP_PAGER"] {
            assert!(states.contains(&atom(&conn, &format!("_NET_WM_STATE_{s}"))));
        }
    }
    // An ordinary window stays one.
    assert!(atoms_of(plain, "_NET_WM_WINDOW_TYPE").is_empty());

    // Moved to the Trash: the client is cut off and its widget goes.
    assert!(server.kill_client(icon));
    let mut gone = false;
    for _ in 0..3 {
        if let HostEvent::Destroyed(id) = next(&events)
            && (id == icon || id == leader)
        {
            gone = true;
            break;
        }
    }
    assert!(gone, "the dockapp's windows go with its client");
    assert!(conn.get_input_focus().unwrap().reply().is_err());
}

#[test]
fn class_dockapp_without_icon_window() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let events = server.host_events();
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    // GTK's way: the class says it, the window itself is shown.
    let leader = window(&conn, root, 64);
    conn.change_property8(
        PropMode::REPLACE,
        leader,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        b"gtkapp\0DockApp\0",
    )
    .unwrap();
    conn.map_window(leader).unwrap();
    conn.sync().unwrap();
    assert!(matches!(next(&events), HostEvent::DockApp(id) if id == leader));
    let app = server.dockapp(leader).expect("described");
    assert_eq!(app.leader, leader);
    assert!(app.command.is_empty());
    assert!(app.widget.is_none());
    assert!(!app.takes_clicks);
}
