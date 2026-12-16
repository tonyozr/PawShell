//! Windows of the desktop (`_NET_WM_WINDOW_TYPE_DESKTOP`) go to the host
//! to lay into its desktop, in their stacking order; other windows,
//! `_NET_WM_STATE_BELOW` ones too, stay windows. SHAPE's input region
//! says where a window takes the pointer.

use std::time::Duration;

use paw_xserver::HostEvent;
use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, PropMode, StackMode,
    WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

fn atom(conn: &RustConnection, name: &str) -> u32 {
    conn.intern_atom(false, name.as_bytes())
        .unwrap()
        .reply()
        .unwrap()
        .atom
}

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

fn window(conn: &RustConnection, root: u32) -> u32 {
    let id = conn.generate_id().unwrap();
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        id,
        root,
        0,
        0,
        40,
        30,
        0,
        WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new().background_pixel(0x112233),
    )
    .unwrap();
    id
}

#[test]
fn desktop_windows_are_laid_into_the_desktop() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let events = server.host_events();
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    let kind = atom(&conn, "_NET_WM_WINDOW_TYPE");
    let desktop = atom(&conn, "_NET_WM_WINDOW_TYPE_DESKTOP");

    let (a, b) = (window(&conn, root), window(&conn, root));
    for id in [a, b] {
        conn.change_property32(PropMode::REPLACE, id, kind, AtomEnum::ATOM, &[desktop])
            .unwrap();
        conn.map_window(id).unwrap();
        conn.flush().unwrap();
        assert!(
            matches!(next(&events), HostEvent::Desktop(got) if got == id),
            "a desktop window goes to the host's desktop"
        );
    }
    assert_eq!(server.desktop_windows(), vec![a, b], "bottom to top");

    // Restacked by the usual request.
    conn.configure_window(b, &ConfigureWindowAux::new().stack_mode(StackMode::BELOW))
        .unwrap();
    conn.get_input_focus().unwrap().reply().unwrap();
    assert_eq!(server.desktop_windows(), vec![b, a]);
    conn.configure_window(b, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))
        .unwrap();
    conn.get_input_focus().unwrap().reply().unwrap();
    assert_eq!(server.desktop_windows(), vec![a, b]);

    // A window kept below others is a window all the same.
    let below = window(&conn, root);
    let state = atom(&conn, "_NET_WM_STATE");
    let below_atom = atom(&conn, "_NET_WM_STATE_BELOW");
    conn.change_property32(
        PropMode::REPLACE,
        below,
        state,
        AtomEnum::ATOM,
        &[below_atom],
    )
    .unwrap();
    conn.map_window(below).unwrap();
    conn.flush().unwrap();
    assert!(matches!(next(&events), HostEvent::Mapped(got) if got == below));

    // SHAPE: the whole window takes the pointer until the input region is
    // set; an empty one takes nothing.
    let version = conn.shape_query_version().unwrap().reply().unwrap();
    assert_eq!((version.major_version, version.minor_version), (1, 1));
    assert_eq!(server.input_region(a), Some(vec![(0, 0, 40, 30)]));
    conn.shape_rectangles(
        shape::SO::SET,
        shape::SK::INPUT,
        x11rb::protocol::xproto::ClipOrdering::UNSORTED,
        a,
        0,
        0,
        &[],
    )
    .unwrap();
    let rects = conn
        .shape_get_rectangles(a, shape::SK::INPUT)
        .unwrap()
        .reply()
        .unwrap();
    assert!(rects.rectangles.is_empty());
    assert_eq!(server.input_region(a), Some(Vec::new()));

    // No longer of the desktop: a window.
    conn.change_property32(PropMode::REPLACE, a, kind, AtomEnum::ATOM, &[])
        .unwrap();
    conn.flush().unwrap();
    assert!(matches!(next(&events), HostEvent::Unmapped(got) if got == a));
    assert!(matches!(next(&events), HostEvent::Mapped(got) if got == a));
    assert_eq!(server.desktop_windows(), vec![b]);

    conn.destroy_window(b).unwrap();
    conn.flush().unwrap();
    assert!(matches!(next(&events), HostEvent::Destroyed(got) if got == b));
    assert!(server.desktop_windows().is_empty());
}
