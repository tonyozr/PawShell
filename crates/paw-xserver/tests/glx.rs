//! GLX as Mesa's software renderer asks it: version, strings, visual and
//! framebuffer configurations, a context.

use x11rb::connection::Connection;
use x11rb::protocol::glx::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

#[test]
fn mesa_finds_a_double_buffered_visual() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let visual = conn.setup().roots[screen].root_visual;
    let version = conn.glx_query_version(1, 4).unwrap().reply().unwrap();
    assert_eq!((version.major_version, version.minor_version), (1, 4));
    let vendor = conn.glx_query_server_string(0, 1).unwrap().reply().unwrap();
    assert_eq!(vendor.string, b"PawShell\0");

    // Visual configs: 18 values each, then pairs; the root visual is
    // RGBA, double-buffered, with depth.
    let configs = conn.glx_get_visual_configs(0).unwrap().reply().unwrap();
    let props = configs.num_properties as usize;
    assert!(props >= 18);
    let root = configs
        .property_list
        .chunks(props)
        .find(|c| c[0] == visual)
        .expect("the root visual");
    // visual, class, rgba, r, g, b, a, accum x4, double, stereo, buffer,
    // depth, stencil.
    assert_eq!((root[2], root[3], root[11], root[14]), (1, 8, 1, 24));

    // FB configs: attribute pairs; one for the root visual, double-buffered.
    let fb = conn.glx_get_fb_configs(0).unwrap().reply().unwrap();
    let per = fb.num_properties as usize * 2;
    let found = fb.property_list.chunks(per).any(|c| {
        let get = |a: u32| c.chunks(2).find(|p| p[0] == a).map(|p| p[1]);
        get(0x800B) == Some(visual) && get(5) == Some(1) && get(12) == Some(24)
    });
    assert!(
        found,
        "a double-buffered fbconfig with depth on the root visual"
    );

    // A context; direct (the client renders).
    let context = conn.generate_id().unwrap();
    conn.glx_create_context(context, visual, 0, 0, true)
        .unwrap()
        .check()
        .unwrap();
    assert!(
        conn.glx_is_direct(context)
            .unwrap()
            .reply()
            .unwrap()
            .is_direct
    );
    conn.glx_destroy_context(context).unwrap().check().unwrap();
}
