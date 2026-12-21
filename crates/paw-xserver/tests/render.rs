//! RENDER: what clients composite is what the window shows, and pictures
//! only moved or scaled stay the host's to draw.

use paw_xserver::Server;
use paw_xserver::draw::Op;
use x11rb::connection::Connection;
use x11rb::protocol::present::{self, ConnectionExt as _};
use x11rb::protocol::render::{
    self, Color, ConnectionExt as _, CreatePictureAux, Glyphinfo, Linefix, PictOp, Pointfix,
    Repeat, Transform, Trapezoid,
};
use x11rb::protocol::xproto::{self, ConnectionExt as _, Rectangle};
use x11rb::rust_connection::RustConnection;

const SIZE: u16 = 40;
const NONE: u32 = 0;

struct Setup {
    server: Server,
    conn: RustConnection,
    window: u32,
    picture: u32,
    gc: u32,
    argb: u32,
    rgb: u32,
    a8: u32,
}

/// A 32-bit window with a picture on it.
fn setup() -> Setup {
    // SAFETY: set before the server reads it; every test sets the same.
    unsafe { std::env::set_var("PAWX_RENDER", "1") };
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let screen = conn.setup().roots[screen].clone();
    let depth = screen.allowed_depths.iter().find(|d| d.depth == 32);
    let visual = depth.expect("32-bit depth").visuals[0].visual_id;
    let version = conn.render_query_version(0, 11).unwrap().reply().unwrap();
    assert_eq!((version.major_version, version.minor_version), (0, 11));
    let formats = conn.render_query_pict_formats().unwrap().reply().unwrap();
    let format = |depth: u8| {
        let found = formats.formats.iter().find(|f| f.depth == depth);
        found.expect("format").id
    };
    let of_visual = formats.screens[0]
        .depths
        .iter()
        .flat_map(|d| &d.visuals)
        .find(|v| v.visual == visual)
        .expect("the visual's format");
    assert_eq!(of_visual.format, format(32));

    let [map, window, picture, gc] = std::array::from_fn(|_| conn.generate_id().unwrap());
    conn.create_colormap(xproto::ColormapAlloc::NONE, map, screen.root, visual)
        .unwrap();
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
    conn.create_gc(
        gc,
        window,
        &xproto::CreateGCAux::new().graphics_exposures(0),
    )
    .unwrap();
    let (argb, rgb, a8) = (format(32), format(24), format(8));
    conn.render_create_picture(picture, window, argb, &CreatePictureAux::new())
        .unwrap()
        .check()
        .unwrap();
    Setup {
        server,
        conn,
        window,
        picture,
        gc,
        argb,
        rgb,
        a8,
    }
}

fn color(red: u16, green: u16, blue: u16, alpha: u16) -> Color {
    let of = |v: u16| v * 257;
    Color {
        red: of(red),
        green: of(green),
        blue: of(blue),
        alpha: of(alpha),
    }
}

fn rect(x: i16, y: i16, width: u16, height: u16) -> Rectangle {
    Rectangle {
        x,
        y,
        width,
        height,
    }
}

fn fix(v: f32) -> i32 {
    (v * 65536.) as i32
}

impl Setup {
    fn id(&self) -> u32 {
        self.conn.generate_id().unwrap()
    }

    fn sync(&self) {
        self.conn.get_input_focus().unwrap().reply().unwrap();
        while let Some(event) = self.conn.poll_for_event().unwrap() {
            if let x11rb::protocol::Event::Error(e) = event {
                panic!("{e:?}");
            }
        }
    }

    /// The window's pixel: straight B, G, R, A.
    fn pixel(&self, x: usize, y: usize) -> [u8; 4] {
        self.sync();
        let area = (0, 0, SIZE as u32, SIZE as u32);
        let shown = self.server.picture(self.window, area).expect("picture");
        let at = (y * SIZE as usize + x) * 4;
        std::array::from_fn(|i| shown[at + i])
    }

    fn near(&self, x: usize, y: usize, want: [u8; 4]) {
        let got = self.pixel(x, y);
        let close = got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 3);
        assert!(close, "at {x}, {y}: {got:?}, not {want:?}");
    }

    fn ops(&self) -> Vec<Op> {
        self.sync();
        let layers = self.server.scene(self.window);
        layers.into_iter().flat_map(|l| l.ops).collect()
    }

    fn fill(&self, op: PictOp, picture: u32, color: Color, r: Rectangle) {
        self.conn
            .render_fill_rectangles(op, picture, color, &[r])
            .unwrap();
    }

    fn solid(&self, color: Color) -> u32 {
        let id = self.id();
        self.conn.render_create_solid_fill(id, color).unwrap();
        id
    }

    /// A pixmap and its picture; the pixmap is freed, the picture keeps it.
    fn pixmap(&self, depth: u8, format: u32, w: u16, h: u16, data: &[u8]) -> u32 {
        let (pixmap, picture, gc) = (self.id(), self.id(), self.id());
        let c = &self.conn;
        c.create_pixmap(depth, pixmap, self.window, w, h).unwrap();
        c.create_gc(gc, pixmap, &xproto::CreateGCAux::new())
            .unwrap();
        if !data.is_empty() {
            let format = xproto::ImageFormat::Z_PIXMAP;
            c.put_image(format, pixmap, gc, w, h, 0, 0, 0, depth, data)
                .unwrap();
        }
        c.render_create_picture(picture, pixmap, format, &CreatePictureAux::new())
            .unwrap();
        c.free_pixmap(pixmap).unwrap();
        picture
    }

    fn scale(&self, picture: u32, x: f32, y: f32) {
        let m = Transform {
            matrix11: fix(x),
            matrix22: fix(y),
            matrix33: fix(1.),
            ..Default::default()
        };
        self.conn.render_set_picture_transform(picture, m).unwrap();
        self.conn
            .render_set_picture_filter(picture, b"good", &[])
            .unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn composite(
        &self,
        op: PictOp,
        src: u32,
        mask: u32,
        dst: u32,
        from: (i16, i16),
        to: Rectangle,
    ) {
        self.conn
            .render_composite(
                op, src, mask, dst, from.0, from.1, 0, 0, to.x, to.y, to.width, to.height,
            )
            .unwrap();
    }
}

#[test]
fn colours_blend_and_replace() {
    let s = setup();
    s.fill(
        PictOp::SRC,
        s.picture,
        color(0, 0, 255, 255),
        rect(0, 0, 40, 40),
    );
    s.fill(
        PictOp::OVER,
        s.picture,
        color(128, 0, 0, 128),
        rect(0, 0, 20, 40),
    );
    s.near(5, 5, [127, 0, 128, 255]);
    s.near(30, 5, [255, 0, 0, 255]);
    // Src with alpha takes the place of what was there.
    s.fill(
        PictOp::SRC,
        s.picture,
        color(128, 0, 0, 128),
        rect(0, 0, 10, 40),
    );
    s.near(5, 5, [0, 0, 255, 128]);
    s.fill(
        PictOp::CLEAR,
        s.picture,
        color(0, 0, 0, 0),
        rect(0, 0, 40, 40),
    );
    assert!(s.ops().is_empty(), "{:?}", s.ops());
}

/// A window's picture flying: scaled by the host, faded, one primitive and
/// the same bitmap however many frames it has flown.
#[test]
fn a_picture_scaled_is_the_hosts_to_draw() {
    let s = setup();
    let data: Vec<u8> = (0..80 * 80)
        .flat_map(|i| {
            if i % 80 < 40 {
                [0, 0, 255, 0]
            } else {
                [255, 0, 0, 0]
            }
        })
        .collect();
    let source = s.pixmap(24, s.rgb, 80, 80, &data);
    let half = s.solid(color(0, 0, 0, 128));
    let mut ids = std::collections::HashSet::new();
    for side in [10u16, 16, 20, 32, 20] {
        let k = 80. / side as f32;
        s.scale(source, k, k);
        s.composite(
            PictOp::SRC,
            source,
            half,
            s.picture,
            (-4, -4),
            rect(0, 0, 40, 40),
        );
        let ops = s.ops();
        assert_eq!(ops.len(), 1, "{ops:?}");
        let Op::Clipped { ops, .. } = &ops[0] else {
            panic!("{ops:?}");
        };
        let Op::Picture {
            at,
            bitmap,
            opacity,
        } = &ops[0]
        else {
            panic!("{ops:?}");
        };
        assert!((at.0 - 4.).abs() < 0.01 && (at.2 - side as f32).abs() < 0.01);
        assert!((opacity - 0.5).abs() < 0.01);
        ids.insert(bitmap.id);
    }
    assert_eq!(ids.len(), 1, "the picture was sent to the host again");
    s.near(8, 8, [0, 0, 255, 128]);
    s.near(20, 8, [255, 0, 0, 128]);
    s.near(2, 2, [0; 4]);
    s.near(30, 30, [0; 4]);
}

#[test]
fn masks_and_trapezoids() {
    let s = setup();
    let red = s.solid(color(255, 0, 0, 255));
    // A mask drawn with a triangle's worth of trapezoid, half a pixel in.
    let mask = s.pixmap(8, s.a8, SIZE, SIZE, &[]);
    s.fill(PictOp::CLEAR, mask, color(0, 0, 0, 0), rect(0, 0, 40, 40));
    let line = |x: f32| Linefix {
        p1: Pointfix { x: fix(x), y: 0 },
        p2: Pointfix {
            x: fix(x),
            y: fix(40.),
        },
    };
    let trap = |left: f32, right: f32| Trapezoid {
        top: fix(0.),
        bottom: fix(20.),
        left: line(left),
        right: line(right),
    };
    let white = s.solid(color(255, 255, 255, 255));
    // Two that share an edge inside a pixel: no seam.
    s.conn
        .render_trapezoids(
            PictOp::ADD,
            white,
            mask,
            s.a8,
            0,
            0,
            &[trap(2.5, 10.25), trap(10.25, 20.)],
        )
        .unwrap();
    s.composite(
        PictOp::OVER,
        red,
        mask,
        s.picture,
        (0, 0),
        rect(0, 0, 40, 40),
    );
    s.near(2, 5, [0, 0, 255, 128]);
    s.near(10, 5, [0, 0, 255, 255]);
    s.near(19, 5, [0, 0, 255, 255]);
    s.near(20, 5, [0; 4]);
    s.near(5, 20, [0; 4]);
}

#[test]
fn glyphs_and_clips() {
    let s = setup();
    let set = s.id();
    s.conn.render_create_glyph_set(set, s.a8).unwrap();
    // A 3 by 2 glyph (rows padded to 4), its origin at its lower left.
    let info = Glyphinfo {
        width: 3,
        height: 2,
        x: 0,
        y: 2,
        x_off: 4,
        y_off: 0,
    };
    let data = [255, 255, 128, 0, 255, 0, 0, 0];
    s.conn
        .render_add_glyphs(set, &[65], &[info], &data)
        .unwrap();
    s.conn
        .render_set_picture_clip_rectangles(s.picture, 0, 0, &[rect(0, 0, 14, 40)])
        .unwrap();
    let green = s.solid(color(0, 255, 0, 255));
    // Two glyphs from 10, 12 on.
    let mut text = vec![2, 0, 0, 0, 10, 0, 12, 0];
    text.extend([65, 65, 0, 0]);
    s.conn
        .render_composite_glyphs8(PictOp::OVER, green, s.picture, s.a8, set, 0, 0, &text)
        .unwrap();
    s.near(10, 10, [0, 255, 0, 255]);
    s.near(12, 10, [0, 255, 0, 128]);
    s.near(11, 11, [0; 4]);
    // The second one is outside the clip.
    s.near(14, 10, [0; 4]);
}

#[test]
fn gradients_and_reading_back() {
    let s = setup();
    let gradient = s.id();
    let p = |x: f32| Pointfix { x: fix(x), y: 0 };
    s.conn
        .render_create_linear_gradient(
            gradient,
            p(0.),
            p(40.),
            &[0, fix(1.)],
            &[color(0, 0, 0, 255), color(255, 255, 255, 255)],
        )
        .unwrap();
    s.composite(
        PictOp::SRC,
        gradient,
        NONE,
        s.picture,
        (0, 0),
        rect(0, 0, 40, 40),
    );
    s.near(20, 5, [130, 130, 130, 255]);
    // An operator that reads what is there.
    let white = s.solid(color(255, 255, 255, 255));
    let difference = PictOp::from(0x39u8);
    s.composite(
        difference,
        white,
        NONE,
        s.picture,
        (0, 0),
        rect(0, 0, 40, 20),
    );
    s.near(5, 5, [220, 220, 220, 255]);
    s.near(5, 25, [35, 35, 35, 255]);

    // GetImage of a pixmap: premultiplied, as it was drawn.
    let (pixmap, picture) = (s.id(), s.id());
    s.conn.create_pixmap(32, pixmap, s.window, 2, 1).unwrap();
    s.conn
        .render_create_picture(picture, pixmap, s.argb, &CreatePictureAux::new())
        .unwrap();
    s.fill(PictOp::SRC, picture, color(64, 0, 0, 128), rect(0, 0, 1, 1));
    let image = s
        .conn
        .get_image(xproto::ImageFormat::Z_PIXMAP, pixmap, 0, 0, 2, 1, !0)
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(
        (image.depth, image.data),
        (32, vec![0, 0, 64, 128, 0, 0, 0, 0])
    );
}

/// A client drawing its text and patterns into a pixmap, then showing it,
/// keeps one picture of it, however much it draws.
#[test]
fn drawing_into_pixmaps_stays_small() {
    let s = setup();
    let buffer = s.pixmap(32, s.argb, SIZE, SIZE, &[]);
    let tile = s.pixmap(32, s.argb, 2, 2, &[255; 16]);
    s.conn
        .render_change_picture(
            tile,
            &render::ChangePictureAux::new().repeat(Repeat::NORMAL),
        )
        .unwrap();
    for i in 0..300 {
        s.composite(
            PictOp::OVER,
            tile,
            NONE,
            buffer,
            (0, 0),
            rect(i % 30, 0, 9, 9),
        );
        s.fill(
            PictOp::OVER,
            buffer,
            color(9, 9, 9, 99),
            rect(i % 7, 20, 9, 9),
        );
        s.composite(
            PictOp::SRC,
            buffer,
            NONE,
            s.picture,
            (0, 0),
            rect(0, 0, 40, 40),
        );
    }
    assert_eq!(s.ops().len(), 1);
    s.near(5, 5, [255; 4]);
}

#[test]
fn wrong_requests_say_so() {
    let s = setup();
    let error = |cookie: Result<x11rb::cookie::VoidCookie<_>, _>| {
        let cookie: x11rb::cookie::VoidCookie<RustConnection> = cookie.unwrap();
        match cookie.check() {
            Err(x11rb::errors::ReplyError::X11Error(e)) => e.error_kind,
            other => panic!("{other:?}"),
        }
    };
    use x11rb::protocol::ErrorKind;
    let c = &s.conn;
    let r = rect(0, 0, 1, 1);
    let black = color(0, 0, 0, 0);
    assert_eq!(
        error(c.render_fill_rectangles(PictOp::SRC, 99, black, &[r])),
        ErrorKind::RenderPicture
    );
    assert_eq!(
        error(c.render_fill_rectangles(PictOp::from(0x3fu8), s.picture, black, &[r])),
        ErrorKind::RenderPictOp
    );
    let id = s.id();
    assert_eq!(
        error(c.render_create_picture(id, s.window, 5, &CreatePictureAux::new())),
        ErrorKind::RenderPictFormat
    );
    let filters = c.render_query_filters(s.window).unwrap().reply().unwrap();
    assert!(filters.filters.iter().any(|f| f.name == b"bilinear"));
}

/// NotifyMSC is answered by the window's next frame, when the host says so.
#[test]
fn frames_are_waited_for() {
    let s = setup();
    let host = s.server.host_events();
    let events = s.id();
    let mask = present::EventMask::COMPLETE_NOTIFY;
    s.conn.present_query_version(1, 2).unwrap().reply().unwrap();
    s.conn.present_select_input(events, s.window, mask).unwrap();
    s.conn.present_notify_msc(s.window, 7, 0, 1, 0).unwrap();
    s.conn.flush().unwrap();
    let asked = std::iter::repeat_with(|| host.recv_blocking().unwrap())
        .find(|e| matches!(e, paw_xserver::HostEvent::Frame(_)));
    assert_eq!(asked, Some(paw_xserver::HostEvent::Frame(s.window)));
    s.server.frame(s.window);
    let x11rb::protocol::Event::PresentCompleteNotify(e) = s.conn.wait_for_event().unwrap() else {
        panic!("not a CompleteNotify");
    };
    assert_eq!((e.serial, e.msc, e.window), (7, 1, s.window));
    // Hidden: no frame comes, but the client is not left waiting.
    s.conn.present_notify_msc(s.window, 8, 0, 1, 0).unwrap();
    s.conn.flush().unwrap();
    let x11rb::protocol::Event::PresentCompleteNotify(e) = s.conn.wait_for_event().unwrap() else {
        panic!("not a CompleteNotify");
    };
    assert_eq!((e.serial, e.msc), (8, 2));
}

/// Text put with a GC into a window that also has pictures is not lost.
#[test]
fn core_drawing_goes_along() {
    let s = setup();
    s.conn
        .change_gc(s.gc, &xproto::ChangeGCAux::new().foreground(0xff00_ff00))
        .unwrap();
    s.conn
        .poly_fill_rectangle(s.window, s.gc, &[rect(0, 0, 40, 40)])
        .unwrap();
    s.conn.image_text8(s.window, s.gc, 2, 12, b"x").unwrap();
    s.fill(
        PictOp::OVER,
        s.picture,
        color(0, 0, 128, 128),
        rect(20, 20, 20, 20),
    );
    s.near(30, 30, [128, 127, 0, 255]);
    s.near(30, 5, [0, 255, 0, 255]);
    assert!(s.ops().iter().any(|op| matches!(op, Op::Text { .. })));
}
