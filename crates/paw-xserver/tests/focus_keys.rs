//! Focus and keys as Chrome and xterm meet them.

use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xinput::{self, ConnectionExt as _, XIEventMask};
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
            Some(Event::XinputFocusIn(e)) => seen.push(format!("xi in {:x}", e.event)),
            Some(Event::XinputFocusOut(e)) => seen.push(format!("xi out {:x}", e.event)),
            Some(Event::XinputKeyPress(e)) => {
                assert_eq!(e.deviceid, 3, "the master keyboard");
                let (key, mods) = (e.detail, e.mods.effective);
                seen.push(format!("xi key {key} {mods:x} {:x}", e.event));
            }
            Some(Event::XinputKeyRelease(e)) => {
                seen.push(format!("xi release {} {:x}", e.detail, e.event));
            }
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

/// Selects XInput 2 events on a window, for the master devices (as GTK).
fn select(conn: &RustConnection, window: u32, mask: XIEventMask) {
    let masks = [xinput::EventMask {
        deviceid: 1,
        mask: vec![mask],
    }];
    conn.xinput_xi_select_events(window, &masks)
        .unwrap()
        .check()
        .unwrap();
}

#[test]
fn keys_and_focus_reach_xinput_2_clients() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let (other, _) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    let keys = XIEventMask::KEY_PRESS | XIEventMask::KEY_RELEASE;
    let focus = XIEventMask::FOCUS_IN | XIEventMask::FOCUS_OUT;

    // As GTK 4: XInput 2 on the top-level, and a small window of its own it
    // moves the focus to. Core keys selected as well come once.
    let top = window(&conn, root, 300, 200, EventMask::KEY_PRESS);
    select(&conn, top, keys | focus);
    let inner = window(&conn, top, 1, 1, EventMask::NO_EVENT);
    select(&conn, inner, keys | focus);
    server.activated(top, true);
    assert_eq!(events(&conn), [format!("xi in {top:x}")]);
    server.key(top, "a", true, 1);
    server.key(top, "a", false, 1);
    let typed = [
        format!("xi key 38 1 {top:x}"),
        format!("xi release 38 {top:x}"),
    ];
    assert_eq!(events(&conn), typed);

    conn.set_input_focus(xproto::InputFocus::PARENT, inner, x11rb::CURRENT_TIME)
        .unwrap()
        .check()
        .unwrap();
    server.key(top, "enter", true, 0);
    let moved = [
        format!("xi out {top:x}"),
        format!("xi in {inner:x}"),
        format!("xi key 36 0 {inner:x}"),
    ];
    assert_eq!(events(&conn), moved);
    server.activated(top, false);
    server.activated(top, true);
    let back = [format!("xi out {inner:x}"), format!("xi in {inner:x}")];
    assert_eq!(events(&conn), back);

    // Another client's core selection on the same window is served too.
    let aux = xproto::ChangeWindowAttributesAux::new().event_mask(EventMask::KEY_PRESS);
    other
        .change_window_attributes(inner, &aux)
        .unwrap()
        .check()
        .unwrap();
    server.key(top, "b", true, 0);
    assert_eq!(events(&conn), [format!("xi key 56 0 {inner:x}")]);
    assert_eq!(events(&other), [format!("key {inner:x}")]);

    // XIGrabDevice (menus): the keys go to the grab window, or, with owner
    // events, where they would have gone in that client.
    let menu = window(&conn, root, 50, 50, EventMask::NO_EVENT);
    let grab = |owner| {
        let (sync, mask) = (xproto::GrabMode::ASYNC, [u32::from(keys)]);
        conn.xinput_xi_grab_device(menu, 0u32, 0u32, 3u16, sync, sync, owner, &mask)
            .unwrap()
            .reply()
            .unwrap();
        server.key(top, "c", true, 0);
        events(&conn)
    };
    let (own, no_own) = (xinput::GrabOwner::OWNER, xinput::GrabOwner::NO_OWNER);
    assert_eq!(grab(no_own), [format!("xi key 54 0 {menu:x}")]);
    assert_eq!(grab(own), [format!("xi key 54 0 {inner:x}")]);
    assert!(events(&other).is_empty(), "grabbed");
    conn.xinput_xi_ungrab_device(0u32, 3u16)
        .unwrap()
        .check()
        .unwrap();
    server.key(top, "d", true, 0);
    assert_eq!(events(&conn), [format!("xi key 40 0 {inner:x}")]);
}
