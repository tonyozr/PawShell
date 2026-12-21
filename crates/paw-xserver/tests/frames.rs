//! A client drawing frame after frame leaves one picture, not a pile of
//! them: a glxgears drawing two thousand a second hung the shell.

use paw_xserver::Server;
use x11rb::connection::Connection;
use x11rb::protocol::present::ConnectionExt as _;
use x11rb::protocol::xproto::{self, ConnectionExt as _, ImageFormat};
use x11rb::rust_connection::RustConnection;

const W: u16 = 30;
const H: u16 = 30;
const FRAMES: u32 = 300;

/// A mapped 24-bit window and a GC.
fn setup() -> (Server, RustConnection, u32, u32) {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let screen = conn.setup().roots[screen].clone();
    let [window, gc] = std::array::from_fn(|_| conn.generate_id().unwrap());
    conn.create_window(
        24,
        window,
        screen.root,
        0,
        0,
        W,
        H,
        0,
        xproto::WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &xproto::CreateWindowAux::new(),
    )
    .unwrap();
    conn.map_window(window).unwrap();
    conn.create_gc(gc, window, &xproto::CreateGCAux::new())
        .unwrap();
    (server, conn, window, gc)
}

/// Things in the window's draw list once all sent so far is drawn.
fn kept(server: &Server, conn: &RustConnection, window: u32) -> usize {
    conn.get_input_focus().unwrap().reply().unwrap();
    server.scene(window)[0].ops.len()
}

/// The blue of a point of the window.
fn blue(server: &Server, window: u32, x: usize, y: usize) -> u8 {
    let picture = server.picture(window, (0, 0, W as u32, H as u32)).unwrap();
    picture[(y * W as usize + x) * 4]
}

/// As Mesa's software GL sends them: strips wider than the window.
#[test]
fn strips_wider_than_the_window() {
    let (server, conn, window, gc) = setup();
    const WIDE: u16 = 32;
    // Blue is the column, told apart by strip.
    let strip = |h: u16, base: u8| -> Vec<u8> {
        (0..h)
            .flat_map(|_| (0..WIDE as u8).flat_map(move |x| [base + x, 0, 0, 0]))
            .collect()
    };
    let (top, bottom) = (strip(20, 0), strip(10, 100));
    let z = ImageFormat::Z_PIXMAP;
    for _ in 0..FRAMES {
        conn.put_image(z, window, gc, WIDE, 20, 0, 0, 0, 24, &top)
            .unwrap();
        conn.put_image(z, window, gc, WIDE, 10, 0, 20, 0, 24, &bottom)
            .unwrap();
    }
    assert_eq!(kept(&server, &conn, window), 1);
    assert_eq!(blue(&server, window, 7, 3), 7);
    assert_eq!(blue(&server, window, 29, 25), 129);

    // Beyond the left and top edges: its inner part, in its place.
    conn.put_image(z, window, gc, WIDE, 10, -4, -2, 0, 24, &bottom)
        .unwrap();
    // Wholly outside: nothing.
    conn.put_image(z, window, gc, WIDE, 10, 40, 0, 0, 24, &bottom)
        .unwrap();
    assert_eq!(kept(&server, &conn, window), 1);
    assert_eq!(blue(&server, window, 0, 0), 104);
    assert_eq!(blue(&server, window, 0, 8), 0);
}

#[test]
fn presented_pixmaps() {
    let (server, conn, window, gc) = setup();
    let pixmap = conn.generate_id().unwrap();
    conn.create_pixmap(24, pixmap, window, W, H).unwrap();
    for frame in 0..FRAMES {
        let color = xproto::ChangeGCAux::new().foreground(frame % 200);
        conn.change_gc(gc, &color).unwrap();
        let all = xproto::Rectangle {
            x: 0,
            y: 0,
            width: W,
            height: H,
        };
        conn.poly_fill_rectangle(pixmap, gc, &[all]).unwrap();
        conn.present_pixmap(window, pixmap, frame, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, &[])
            .unwrap();
    }
    assert_eq!(kept(&server, &conn, window), 1);
    assert_eq!(blue(&server, window, 5, 5), ((FRAMES - 1) % 200) as u8);
}
