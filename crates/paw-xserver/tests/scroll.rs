//! A terminal scrolling: CopyArea of the window onto itself, a line up,
//! then the new line drawn. Held Enter in xterm did it a thousand times and
//! the draw list held every copy inside the next (gigabytes).

use paw_xserver::draw::Op;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

fn count(ops: &[Op]) -> usize {
    ops.iter()
        .map(|op| match op {
            Op::Copy { ops, .. } => 1 + count(ops),
            Op::Clipped { ops, .. } => 1 + count(ops),
            _ => 1,
        })
        .sum()
}

#[test]
fn scrolling_stays_small() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let screen = &conn.setup().roots[screen];
    let window = conn.generate_id().unwrap();
    let aux = xproto::CreateWindowAux::new().background_pixel(screen.white_pixel);
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        window,
        screen.root,
        0,
        0,
        200,
        160,
        0,
        xproto::WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &aux,
    )
    .unwrap();
    conn.map_window(window).unwrap();
    let gc = conn.generate_id().unwrap();
    conn.create_gc(
        gc,
        window,
        &xproto::CreateGCAux::new()
            .foreground(screen.black_pixel)
            .background(screen.white_pixel)
            .graphics_exposures(0),
    )
    .unwrap();
    for _ in 0..2000 {
        conn.copy_area(window, window, gc, 0, 16, 0, 0, 200, 144)
            .unwrap();
        conn.poly_fill_rectangle(
            window,
            gc,
            &[xproto::Rectangle {
                x: 10,
                y: 146,
                width: 50,
                height: 12,
            }],
        )
        .unwrap();
        // And a line of text (xterm draws ImageText).
        conn.image_text8(window, gc, 70, 156, b"line").unwrap();
    }
    // Scrolled back (the wheel): copied down instead.
    for _ in 0..2000 {
        conn.copy_area(window, window, gc, 0, 0, 0, 16, 200, 144)
            .unwrap();
        // The new top line cleared, then written (as xterm does).
        conn.clear_area(false, window, 0, 0, 200, 16).unwrap();
        conn.image_text8(window, gc, 70, 12, b"back").unwrap();
    }
    conn.get_input_focus().unwrap().reply().unwrap();
    let ops: usize = server.scene(window).iter().map(|l| count(&l.ops)).sum();
    assert!(ops < 200, "{ops} ops after 4000 lines");
    // What shows: the boxes not yet scrolled out at the bottom (none: two
    // thousand lines back pushed them all out).
    let flat = paw_xserver::draw::flatten(
        &server
            .scene(window)
            .iter()
            .flat_map(|l| l.ops.clone())
            .collect::<Vec<_>>(),
        (0, 0, 200, 160),
    );
    let boxes = flat
        .iter()
        .filter(|op| matches!(op, Op::Fill { w: 50, .. }))
        .count();
    assert_eq!(boxes, 0, "{boxes} line boxes show");
}

/// A browser drawing: images into an off-screen pixmap through clip
/// rectangles, the pixmap copied to the window. A thousand frames keep one
/// picture of the pixmap, not a thousand images.
#[test]
fn clipped_images_stay_one_picture() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let screen = &conn.setup().roots[screen];
    let window = conn.generate_id().unwrap();
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        window,
        screen.root,
        0,
        0,
        200,
        160,
        0,
        xproto::WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &xproto::CreateWindowAux::new(),
    )
    .unwrap();
    conn.map_window(window).unwrap();
    let pixmap = conn.generate_id().unwrap();
    conn.create_pixmap(24, pixmap, window, 200, 160).unwrap();
    let gc = conn.generate_id().unwrap();
    conn.create_gc(
        gc,
        pixmap,
        &xproto::CreateGCAux::new().graphics_exposures(0),
    )
    .unwrap();
    let pixels = vec![0x80u8; 100 * 80 * 4];
    for i in 0..1000i16 {
        let (x, y) = ((i % 4) * 25, (i % 3) * 20);
        conn.set_clip_rectangles(
            xproto::ClipOrdering::UNSORTED,
            gc,
            0,
            0,
            &[xproto::Rectangle {
                x: x + 5,
                y: y + 5,
                width: 60,
                height: 40,
            }],
        )
        .unwrap();
        conn.put_image(
            xproto::ImageFormat::Z_PIXMAP,
            pixmap,
            gc,
            100,
            80,
            x,
            y,
            0,
            24,
            &pixels,
        )
        .unwrap();
        conn.copy_area(pixmap, window, gc, 0, 0, 0, 0, 200, 160)
            .unwrap();
    }
    conn.get_input_focus().unwrap().reply().unwrap();
    let images = |ops: &[Op]| {
        fn walk(ops: &[Op], n: &mut usize) {
            for op in ops {
                match op {
                    Op::Image { bitmap, .. } => *n += (bitmap.width * bitmap.height) as usize,
                    Op::Clipped { ops, .. } => walk(ops, n),
                    Op::Copy { ops, .. } => walk(ops, n),
                    _ => {}
                }
            }
        }
        let mut n = 0;
        walk(ops, &mut n);
        n
    };
    let n: usize = server.scene(window).iter().map(|l| images(&l.ops)).sum();
    // Pixels kept for the window: about the window's own.
    assert!(n <= 2 * 200 * 160, "{n} pixels kept");
}
