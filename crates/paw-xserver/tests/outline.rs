//! A copy of a native window with round corners keeps them when RENDER
//! draws it, as a stage manager does with its pictures of windows; to the
//! core protocol it is square.

use std::sync::Arc;

use paw_xserver::native::{Action, Native, NativeWindow, Rect};
use x11rb::connection::Connection;
use x11rb::protocol::render::{ConnectionExt as _, CreatePictureAux, PictOp};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;

const SIZE: u16 = 16;
const WINDOW: Rect = Rect {
    x: 5,
    y: 5,
    w: SIZE as u32,
    h: SIZE as u32,
};

struct Display;

impl Native for Display {
    fn screen(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            w: 800,
            h: 600,
        }
    }
    fn windows(&self) -> Vec<NativeWindow> {
        vec![NativeWindow {
            id: 1,
            title: "Notes".into(),
            app: "editor".into(),
            pid: 0,
            rect: WINDOW,
            minimized: false,
            takes_focus: true,
            own: false,
        }]
    }
    fn focused(&self) -> Option<u64> {
        Some(1)
    }
    fn pointer(&self) -> (i32, i32) {
        (0, 0)
    }
    /// Red, its corners 4 pixels cut.
    fn capture(&self, _: Option<u64>, r: Rect) -> Option<Vec<u8>> {
        let last = SIZE as i32 - 1;
        let cut = |v: i32| v < 4 || v > last - 4;
        let row = |y| (r.x..r.x + r.w as i32).map(move |x| (x, y));
        let all = (r.y..r.y + r.h as i32).flat_map(row);
        let pixel = |(x, y)| [0, 0, 255, if cut(x) && cut(y) { 0 } else { 255 }];
        Some(all.flat_map(pixel).collect())
    }
    fn outlines(&self) -> bool {
        true
    }
    fn act(&self, _: u64, _: Action) {}
}

#[test]
fn pictures_of_windows_keep_their_corners() {
    let server = paw_xserver::start(Arc::new(Display)).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    let tree = conn.query_tree(root).unwrap().reply().unwrap();
    let window = tree.children[0];

    let all = conn.render_query_pict_formats().unwrap().reply().unwrap();
    let format = |depth| all.formats.iter().find(|f| f.depth == depth).unwrap().id;
    let gc = conn.generate_id().unwrap();
    let values = CreateGCAux::new().graphics_exposures(0);
    conn.create_gc(gc, root, &values).unwrap();
    let pixmap = |depth, size| {
        let (pixmap, picture) = (conn.generate_id().unwrap(), conn.generate_id().unwrap());
        conn.create_pixmap(depth, pixmap, root, size, size).unwrap();
        let none = CreatePictureAux::new();
        conn.render_create_picture(picture, pixmap, format(depth), &none)
            .unwrap();
        (pixmap, picture)
    };
    let compose = |from, to, size| {
        conn.render_composite(PictOp::SRC, from, 0u32, to, 0, 0, 0, 0, 0, 0, size, size)
            .unwrap();
    };
    let pixel = |drawable, x, y| {
        let image = conn.get_image(ImageFormat::Z_PIXMAP, drawable, x, y, 1, 1, !0);
        let data = image.unwrap().reply().unwrap().data;
        [data[0], data[1], data[2], data[3]]
    };
    let red = [0, 0, 255, 255];

    let (shot, picture) = pixmap(24, SIZE);
    conn.copy_area(window, shot, gc, 0, 0, 0, 0, SIZE, SIZE)
        .unwrap();
    let (card, on_card) = pixmap(32, SIZE);
    compose(picture, on_card, SIZE);
    assert_eq!((pixel(card, 0, 0), pixel(card, 8, 8)), ([0; 4], red));

    // A copy of the copy, as for a small picture.
    let (_, small) = pixmap(24, SIZE);
    compose(picture, small, SIZE);
    compose(small, on_card, SIZE);
    assert_eq!((pixel(card, 0, 0), pixel(card, 8, 8)), ([0; 4], red));

    // Without RENDER there are no corners, and nothing black.
    assert_eq!(pixel(shot, 0, 0), red);
    let (copy, _) = pixmap(24, SIZE);
    conn.copy_area(shot, copy, gc, 0, 0, 0, 0, SIZE, SIZE)
        .unwrap();
    assert_eq!(pixel(copy, 0, 0), red);
}
