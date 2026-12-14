//! Focus and keys as Chrome and xterm meet them.

use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{self, ConnectionExt as _, EventMask};
use x11rb::rust_connection::RustConnection;

fn window(conn: &RustConnection, parent: u32, w: u16, h: u16, mask: EventMask) -> u32 {
    let id = conn.generate_id().unwrap();
    let aux = xproto::CreateWindowAux::new().event_mask(mask);
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        id,
        parent,
        0,
        0,
        w,
        h,
        0,
        xproto::WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &aux,
    )
    .unwrap()
    .check()
    .unwrap();
    conn.map_window(id).unwrap().check().unwrap();
    id
}

fn events(conn: &RustConnection) -> Vec<String> {
    let mut seen = Vec::new();
    let until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < until {
        match conn.poll_for_event().unwrap() {
            Some(Event::FocusIn(e)) => seen.push(format!("in {:x}", e.event)),
            Some(Event::FocusOut(e)) => seen.push(format!("out {:x}", e.event)),
            Some(Event::KeyPress(e)) => seen.push(format!("key {:x}", e.event)),
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    seen
}

#[test]
fn focus_moves_between_a_clients_windows() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    let focus = EventMask::FOCUS_CHANGE;
    let (a, b) = (
        window(&conn, root, 100, 100, focus),
        window(&conn, root, 100, 100, focus),
    );
    server.activated(a, true);
    assert_eq!(events(&conn), [format!("in {a:x}")]);
    // The client moves the focus to its other window; then the host
    // deactivates the first window and activates the second.
    conn.set_input_focus(xproto::InputFocus::PARENT, b, x11rb::CURRENT_TIME)
        .unwrap()
        .check()
        .unwrap();
    server.activated(a, false);
    server.activated(b, true);
    assert_eq!(events(&conn), [format!("out {a:x}"), format!("in {b:x}")]);
    // Another app active, then back: out and in again.
    server.activated(b, false);
    server.activated(b, true);
    assert_eq!(events(&conn), [format!("out {b:x}"), format!("in {b:x}")]);
}

#[test]
fn keys_reach_the_window_that_takes_them() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    // As xterm: the shell takes no key presses, the terminal inside does.
    let shell = window(&conn, root, 300, 200, EventMask::FOCUS_CHANGE);
    let terminal = window(&conn, shell, 300, 200, EventMask::KEY_PRESS);
    server.activated(shell, true);
    events(&conn);
    // The pointer is elsewhere.
    server.key(shell, "a", true, 0);
    server.key(shell, "a", false, 0);
    assert_eq!(events(&conn), [format!("key {terminal:x}")]);
}
