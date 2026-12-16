//! The XEmbed tray (the older, pure X11 one) and a window kept below
//! every other (`_NET_WM_STATE_BELOW`): the host hears of both, and
//! neither is opened as a window.

use std::time::Duration;

use paw_xserver::HostEvent;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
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

#[test]
fn xembed_icon_and_shade() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let events = server.host_events();
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;

    let selection = atom(&conn, "_NET_SYSTEM_TRAY_S0");
    let owner = conn
        .get_selection_owner(selection)
        .unwrap()
        .reply()
        .unwrap()
        .owner;
    assert_ne!(owner, 0, "the server owns the XEmbed tray");

    let icon = conn.generate_id().unwrap();
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        icon,
        root,
        0,
        0,
        32,
        32,
        0,
        WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new()
            .background_pixel(0x0000ff)
            .event_mask(EventMask::BUTTON_PRESS | EventMask::EXPOSURE),
    )
    .unwrap();
    let gc = conn.generate_id().unwrap();
    conn.create_gc(
        gc,
        icon,
        &x11rb::protocol::xproto::CreateGCAux::new().foreground(0x0000ff),
    )
    .unwrap();
    conn.poly_fill_rectangle(
        icon,
        gc,
        &[x11rb::protocol::xproto::Rectangle {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        }],
    )
    .unwrap();
    conn.change_property8(
        PropMode::REPLACE,
        icon,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        b"dusk\0Dusk\0",
    )
    .unwrap();
    conn.change_property8(
        PropMode::REPLACE,
        icon,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        b"Dusk",
    )
    .unwrap();
    conn.change_property8(
        PropMode::REPLACE,
        icon,
        AtomEnum::WM_COMMAND,
        AtomEnum::STRING,
        b"dusk\0",
    )
    .unwrap();

    let opcode = atom(&conn, "_NET_SYSTEM_TRAY_OPCODE");
    conn.send_event(
        false,
        owner,
        EventMask::NO_EVENT,
        ClientMessageEvent::new(32, owner, opcode, [0, 0, icon, 0, 0]),
    )
    .unwrap();
    conn.flush().unwrap();

    assert!(
        matches!(next(&events), HostEvent::Tray(id) if id == icon),
        "the icon is a tray icon, not a window"
    );
    let app = server.tray_app(icon).expect("described");
    assert_eq!(app.instance, "dusk");
    assert_eq!(app.class, "Dusk");
    assert_eq!(app.tooltip, "Dusk");
    assert_eq!(app.command, ["dusk"]);
    let (_w, _h, bgra) = server.tray_image(icon).expect("pixels");
    assert_eq!(&bgra[..4], &[255, 0, 0, 255], "the icon is blue, as drawn");

    server.pointer(icon, paw_xserver::Pointer::Press(1), 16, 16, 0);
    server.pointer(icon, paw_xserver::Pointer::Release(1), 16, 16, 0);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut clicked = false;
    while std::time::Instant::now() < deadline && !clicked {
        while let Some(event) = conn.poll_for_event().unwrap() {
            if let x11rb::protocol::Event::ButtonPress(e) = event {
                assert_eq!(e.detail, 1);
                clicked = true;
            }
        }
        if !clicked {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert!(clicked, "a tray click reaches the icon");

    let shade = conn.generate_id().unwrap();
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        shade,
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
    let below = atom(&conn, "_NET_WM_STATE_BELOW");
    let wm_state = atom(&conn, "_NET_WM_STATE");
    conn.change_property32(PropMode::REPLACE, shade, wm_state, AtomEnum::ATOM, &[below])
        .unwrap();
    conn.map_window(shade).unwrap();
    conn.flush().unwrap();
    assert!(
        matches!(next(&events), HostEvent::Shade(id) if id == shade),
        "a BELOW window is a shade, not a window"
    );
    let color = server.shade_color(shade).expect("tint");
    assert_eq!(color, 0xff11_2233);

    conn.destroy_window(icon).unwrap();
    conn.flush().unwrap();
    assert!(matches!(next(&events), HostEvent::Destroyed(id) if id == icon));
    assert!(server.tray_app(icon).is_none());
}
