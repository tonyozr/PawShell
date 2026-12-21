//! CopyArea between 32-bit drawables puts pixels in the place of others,
//! see-through ones as well: a window drawn again from its pixmap shows the
//! new picture alone, not laid over the one before.

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{self, ConnectionExt as _, Rectangle};
use x11rb::rust_connection::RustConnection;

const SIZE: u16 = 20;

fn area(x: i16, y: i16, width: u16, height: u16) -> Rectangle {
    Rectangle {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn a_copy_with_alpha_replaces() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let screen = &conn.setup().roots[screen];
    let visual = screen
        .allowed_depths
        .iter()
        .find(|d| d.depth == 32)
        .expect("32-bit depth")
        .visuals[0]
        .visual_id;
    let map = conn.generate_id().unwrap();
    conn.create_colormap(xproto::ColormapAlloc::NONE, map, screen.root, visual)
        .unwrap();
    let window = conn.generate_id().unwrap();
    conn.create_window(
        32,
        window,
        screen.root,
        0,
        0,
        SIZE,
        SIZE,
        0,
        xproto::WindowClass::INPUT_OUTPUT,
        visual,
        &xproto::CreateWindowAux::new()
            .background_pixel(0)
            .border_pixel(0)
            .colormap(map),
    )
    .unwrap();
    conn.map_window(window).unwrap();
    let pixmap = conn.generate_id().unwrap();
    conn.create_pixmap(32, pixmap, window, SIZE, SIZE).unwrap();
    let gc = conn.generate_id().unwrap();
    conn.create_gc(
        gc,
        pixmap,
        &xproto::CreateGCAux::new().graphics_exposures(0),
    )
    .unwrap();
    let fill = |drawable, color, r| {
        conn.change_gc(gc, &xproto::ChangeGCAux::new().foreground(color))
            .unwrap();
        conn.poly_fill_rectangle(drawable, gc, &[r]).unwrap();
    };
    // Alpha at a point of the window.
    let alpha = |x: usize, y: usize| {
        conn.get_input_focus().unwrap().reply().unwrap();
        let picture = server
            .picture(window, (0, 0, SIZE as u32, SIZE as u32))
            .expect("picture");
        picture[(y * SIZE as usize + x) * 4 + 3]
    };

    // The same half see-through picture many times: no darker.
    let whole = area(0, 0, SIZE, SIZE);
    fill(pixmap, 0, whole);
    fill(pixmap, 0x8000_0000, area(0, 0, 10, SIZE));
    for _ in 0..50 {
        conn.copy_area(pixmap, window, gc, 0, 0, 0, 0, SIZE, SIZE)
            .unwrap();
    }
    assert_eq!((alpha(5, 5), alpha(15, 5)), (0x80, 0));
    let ops: usize = server.scene(window).iter().map(|l| l.ops.len()).sum();
    assert_eq!(ops, 1, "copies hidden by the last are kept");

    // Part of the window: the rest stays.
    fill(window, 0xffff_ffff, whole);
    conn.copy_area(pixmap, window, gc, 10, 0, 4, 4, 6, 6)
        .unwrap();
    assert_eq!((alpha(5, 5), alpha(3, 5), alpha(10, 5)), (0, 255, 255));

    // More than the pixmap has: nothing past its edge is touched.
    fill(window, 0xffff_ffff, whole);
    conn.copy_area(pixmap, window, gc, 15, 0, 0, 0, SIZE, SIZE)
        .unwrap();
    assert_eq!((alpha(2, 2), alpha(8, 2)), (0, 255));
}
