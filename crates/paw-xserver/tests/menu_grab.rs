//! A menu as Chrome opens one: an override-redirect window that grabs the
//! pointer with XIGrabDevice as the button that opened it is still down.
//! The release must reach the menu (in its coordinates), else the menu
//! takes it for a click outside and closes.

use std::time::{Duration, Instant};

use paw_xserver::Pointer;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

#[test]
fn a_chrome_menu() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    conn.xinput_xi_query_version(2, 2).unwrap().reply().unwrap();

    let window = |x: i16, y: i16, w: u16, h: u16, menu: bool| {
        let id = conn.generate_id().unwrap();
        let aux = xproto::CreateWindowAux::new().override_redirect(menu as u32);
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            id,
            root,
            x,
            y,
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
        id
    };
    let buttons = xinput::XIEventMask::BUTTON_PRESS | xinput::XIEventMask::BUTTON_RELEASE;
    let main = window(0, 0, 400, 300, false);
    conn.xinput_xi_select_events(
        main,
        &[xinput::EventMask {
            deviceid: 1,
            mask: vec![buttons],
        }],
    )
    .unwrap()
    .check()
    .unwrap();
    // Chrome selects the core events as well: it must get them only once.
    let core = xproto::EventMask::BUTTON_PRESS | xproto::EventMask::BUTTON_RELEASE;
    conn.change_window_attributes(
        main,
        &xproto::ChangeWindowAttributesAux::new().event_mask(core),
    )
    .unwrap()
    .check()
    .unwrap();
    conn.map_window(main).unwrap().check().unwrap();

    // The press opens the menu, which grabs the pointer.
    server.pointer(main, Pointer::Press(1), 60, 50, 0);
    let menu = window(50, 40, 100, 80, true);
    conn.map_window(menu).unwrap().check().unwrap();
    let grab = conn
        .xinput_xi_grab_device(
            menu,
            x11rb::CURRENT_TIME,
            x11rb::NONE,
            2u16,
            xproto::GrabMode::ASYNC,
            xproto::GrabMode::ASYNC,
            xinput::GrabOwner::NO_OWNER,
            &[u32::from(buttons)],
        )
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(grab.status, xproto::GrabStatus::SUCCESS);
    // Released over the main window: to the menu, in its coordinates.
    server.pointer(main, Pointer::Release(1), 60, 50, 0);
    // Reported by the main window (it had the mouse) but over the menu,
    // with owner events: the menu's.
    conn.xinput_xi_grab_device(
        menu,
        x11rb::CURRENT_TIME,
        x11rb::NONE,
        2u16,
        xproto::GrabMode::ASYNC,
        xproto::GrabMode::ASYNC,
        xinput::GrabOwner::OWNER,
        &[u32::from(buttons)],
    )
    .unwrap()
    .reply()
    .unwrap();
    server.pointer(main, Pointer::Press(1), 70, 60, 0);
    conn.xinput_xi_ungrab_device(x11rb::CURRENT_TIME, 2u16)
        .unwrap()
        .check()
        .unwrap();
    // Ungrabbed: the main window's again (the menu gone).
    conn.unmap_window(menu).unwrap().check().unwrap();
    server.pointer(main, Pointer::Press(1), 70, 60, 0);

    let mut seen = Vec::new();
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        match conn.poll_for_event().unwrap() {
            Some(Event::XinputButtonPress(e)) | Some(Event::XinputButtonRelease(e)) => {
                let name = if e.event == menu { "menu" } else { "main" };
                let kind = if e.event_type == 4 {
                    "press"
                } else {
                    "release"
                };
                seen.push(format!(
                    "{kind} {name} {},{}",
                    e.event_x >> 16,
                    e.event_y >> 16
                ));
            }
            Some(Event::ButtonPress(_)) | Some(Event::ButtonRelease(_)) => {
                seen.push("core event".into())
            }
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    assert_eq!(
        seen,
        [
            "press main 60,50",
            "release menu 10,10",
            "press menu 20,20",
            "press main 70,60"
        ]
    );
}
