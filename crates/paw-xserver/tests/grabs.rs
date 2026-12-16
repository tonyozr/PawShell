//! Passive grabs: GrabKey on the root takes a key with its modifiers from
//! whichever window has it, GrabButton a press inside its window, each
//! until the key or the buttons are up. SHAPE: a window is drawn inside
//! its bounding region and takes the pointer where its input region and
//! its bounding region meet.

use std::time::Duration;

use paw_xserver::Pointer;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    ButtonIndex, ClipOrdering, ConnectionExt as _, CreateWindowAux, EventMask, GrabMode, ModMask,
    Rectangle, WindowClass,
};
use x11rb::rust_connection::RustConnection;

const CONTROL: u16 = 4;

/// The next key or button event a connection hears: (code, detail, event window).
fn heard(conn: &RustConnection) -> Option<(u8, u8, u32)> {
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    while std::time::Instant::now() < deadline {
        conn.flush().unwrap();
        while let Some(event) = conn.poll_for_event().unwrap() {
            match event {
                Event::KeyPress(e) => return Some((2, e.detail, e.event)),
                Event::KeyRelease(e) => return Some((3, e.detail, e.event)),
                Event::ButtonPress(e) => return Some((4, e.detail, e.event)),
                Event::ButtonRelease(e) => return Some((5, e.detail, e.event)),
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

fn keycode_of(conn: &RustConnection, keysym: u32) -> u8 {
    let setup = conn.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let map = conn
        .get_keyboard_mapping(min, max - min + 1)
        .unwrap()
        .reply()
        .unwrap();
    let per = map.keysyms_per_keycode as usize;
    let at = map
        .keysyms
        .iter()
        .position(|&k| k == keysym)
        .expect("keysym on the keyboard");
    min + (at / per) as u8
}

#[test]
fn passive_grabs_and_input_within_bounding() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let _events = server.host_events();
    let (app, screen) = RustConnection::connect(Some(&server.env)).expect("app");
    let (hotkeys, _) = RustConnection::connect(Some(&server.env)).expect("hotkeys");
    let root = app.setup().roots[screen].root;

    let window = app.generate_id().unwrap();
    app.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        window,
        root,
        10,
        10,
        100,
        80,
        0,
        WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new().event_mask(
            EventMask::KEY_PRESS
                | EventMask::KEY_RELEASE
                | EventMask::BUTTON_PRESS
                | EventMask::BUTTON_RELEASE,
        ),
    )
    .unwrap();
    app.map_window(window).unwrap();
    app.flush().unwrap();

    // Control+A, on the root, by another client.
    let a = keycode_of(&hotkeys, 0x61);
    hotkeys
        .grab_key(
            true,
            root,
            ModMask::CONTROL,
            a,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
        )
        .unwrap();
    hotkeys.get_input_focus().unwrap().reply().unwrap();

    server.key(window, "a", true, CONTROL);
    assert_eq!(
        heard(&hotkeys),
        Some((2, a, root)),
        "the grab takes the press"
    );
    server.key(window, "a", false, CONTROL);
    assert_eq!(heard(&hotkeys), Some((3, a, root)), "and its release");
    assert_eq!(heard(&app), None, "the window hears neither");

    server.key(window, "a", true, 0);
    assert_eq!(
        heard(&app),
        Some((2, a, window)),
        "without Control: the window's"
    );
    server.key(window, "a", false, 0);
    assert_eq!(heard(&app), Some((3, a, window)));

    // A button grab on the window, any modifiers.
    hotkeys
        .grab_button(
            false,
            window,
            EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            x11rb::NONE,
            x11rb::NONE,
            ButtonIndex::M1,
            ModMask::ANY,
        )
        .unwrap();
    hotkeys.get_input_focus().unwrap().reply().unwrap();
    server.pointer(window, Pointer::Press(1), 5, 5, 0);
    assert_eq!(heard(&hotkeys), Some((4, 1, window)));
    server.pointer(window, Pointer::Release(1), 5, 5, 0);
    assert_eq!(heard(&hotkeys), Some((5, 1, window)));
    assert_eq!(heard(&app), None);

    hotkeys
        .ungrab_button(ButtonIndex::M1, window, ModMask::ANY)
        .unwrap();
    hotkeys.get_input_focus().unwrap().reply().unwrap();
    server.pointer(window, Pointer::Press(1), 5, 5, 0);
    assert_eq!(heard(&app), Some((4, 1, window)), "ungrabbed: the window's");
    server.pointer(window, Pointer::Release(1), 5, 5, 0);
    assert_eq!(heard(&app), Some((5, 1, window)));

    // Input within the bounding region: a 100x80 window shaped to its left
    // half takes the pointer there only.
    app.shape_rectangles(
        shape::SO::SET,
        shape::SK::BOUNDING,
        ClipOrdering::UNSORTED,
        window,
        0,
        0,
        &[Rectangle {
            x: 0,
            y: 0,
            width: 50,
            height: 80,
        }],
    )
    .unwrap();
    app.get_input_focus().unwrap().reply().unwrap();
    assert_eq!(server.input_region(window), Some(vec![(0, 0, 50, 80)]));
    // And GPUI draws it there only: the shape is in the scene.
    let scene = server.scene(window);
    assert_eq!(scene[0].shape, Some(vec![(0, 0, 50, 80)]));
}
