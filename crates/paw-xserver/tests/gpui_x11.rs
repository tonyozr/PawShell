//! What GPUI's X11 backend (Zed's, over `ssh -X` too) asks of a server
//! when it starts and opens a window, in its order, with x11rb as GPUI
//! uses it; then a frame as Mesa's software Vulkan sends it, the pointer
//! and a key as the host gives them.

use std::time::Duration;

use paw_xserver::Pointer;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::present::{self, ConnectionExt as _};
use x11rb::protocol::sync;
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

#[test]
fn a_gpui_window() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    for name in [
        xkb::X11_EXTENSION_NAME,
        xinput::X11_EXTENSION_NAME,
        sync::X11_EXTENSION_NAME,
        present::X11_EXTENSION_NAME,
    ] {
        assert!(
            conn.extension_information(name).unwrap().is_some(),
            "{name}"
        );
    }

    // X11Client::attach
    let version = conn.xinput_xi_query_version(2, 4).unwrap().reply().unwrap();
    assert!(version.major_version >= 2);
    let devices = conn.xinput_xi_query_device(0u16).unwrap().reply().unwrap();
    assert!(!devices.infos.is_empty());
    let root = conn.setup().roots[screen].root;
    let cm = conn
        .intern_atom(false, b"_NET_WM_CM_S0")
        .unwrap()
        .reply()
        .unwrap();
    let owner = conn.get_selection_owner(cm.atom).unwrap().reply().unwrap();
    assert_ne!(owner.owner, 0, "a compositor: GPUI draws see-through");

    let use_ext = conn.xkb_use_extension(1, 0).unwrap().reply().unwrap();
    assert!(use_ext.supported);
    let events = xkb::EventType::STATE_NOTIFY
        | xkb::EventType::MAP_NOTIFY
        | xkb::EventType::NEW_KEYBOARD_NOTIFY;
    let parts = xkb::MapPart::KEY_TYPES
        | xkb::MapPart::KEY_SYMS
        | xkb::MapPart::MODIFIER_MAP
        | xkb::MapPart::EXPLICIT_COMPONENTS
        | xkb::MapPart::KEY_ACTIONS
        | xkb::MapPart::KEY_BEHAVIORS
        | xkb::MapPart::VIRTUAL_MODS
        | xkb::MapPart::VIRTUAL_MOD_MAP;
    conn.xkb_select_events(
        xkb::ID::USE_CORE_KBD.into(),
        0u8.into(),
        events,
        parts,
        parts,
        &xkb::SelectEventsAux::new(),
    )
    .unwrap()
    .check()
    .unwrap();

    // xkbcommon-x11: the core keyboard's device, its keymap, its state.
    let info = conn
        .xkb_get_device_info(
            xkb::ID::USE_CORE_KBD.into(),
            0u16.into(),
            false,
            0,
            0,
            xkb::LedClass::from(0u16),
            0u16,
        )
        .unwrap()
        .reply()
        .unwrap();
    let device = info.device_id as u16;
    let required = xkb::MapPart::KEY_TYPES
        | xkb::MapPart::KEY_SYMS
        | xkb::MapPart::MODIFIER_MAP
        | xkb::MapPart::EXPLICIT_COMPONENTS
        | xkb::MapPart::KEY_ACTIONS
        | xkb::MapPart::VIRTUAL_MODS
        | xkb::MapPart::VIRTUAL_MOD_MAP;
    let map = conn
        .xkb_get_map(
            device,
            required,
            0u16.into(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0u16.into(),
            0,
            0,
            0,
            0,
            0,
            0,
        )
        .unwrap()
        .reply()
        .unwrap();
    // Every part libxkbcommon requires came.
    assert!(map.map.types_rtrn.is_some() && map.map.syms_rtrn.is_some());
    assert!(map.map.key_actions.is_some() && map.map.modmap_rtrn.is_some());
    assert!(map.map.explicit_rtrn.is_some() && map.map.vmods_rtrn.is_some());
    assert!(map.map.vmodmap_rtrn.is_some());
    conn.xkb_get_indicator_map(device, u32::MAX)
        .unwrap()
        .reply()
        .unwrap();
    conn.xkb_get_compat_map(device, 0u8.into(), true, 0, 0)
        .unwrap()
        .reply()
        .unwrap();
    let names = conn
        .xkb_get_names(device, xkb::NameDetail::from(0x1fffu32))
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(names.n_types, map.n_types);
    let controls = conn.xkb_get_controls(device).unwrap().reply().unwrap();
    assert!((1..=4).contains(&controls.num_groups));
    conn.xkb_get_state(device).unwrap().reply().unwrap();

    // X11Window::new: a 32-bit visual, SYNC, XInput 2 selection.
    let screen = &conn.setup().roots[screen];
    let visual = screen
        .allowed_depths
        .iter()
        .find(|d| d.depth == 32)
        .and_then(|d| d.visuals.first())
        .expect("a 32-bit visual")
        .visual_id;
    let colormap = conn.generate_id().unwrap();
    conn.create_colormap(xproto::ColormapAlloc::NONE, colormap, root, visual)
        .unwrap()
        .check()
        .unwrap();
    let window = conn.generate_id().unwrap();
    let aux = xproto::CreateWindowAux::new()
        .border_pixel(screen.black_pixel)
        .colormap(colormap)
        .event_mask(
            xproto::EventMask::EXPOSURE
                | xproto::EventMask::STRUCTURE_NOTIFY
                | xproto::EventMask::FOCUS_CHANGE
                | xproto::EventMask::KEY_PRESS
                | xproto::EventMask::KEY_RELEASE
                | xproto::EventMask::PROPERTY_CHANGE
                | xproto::EventMask::VISIBILITY_CHANGE,
        );
    conn.create_window(
        32,
        window,
        root,
        2,
        0,
        200,
        100,
        0,
        xproto::WindowClass::INPUT_OUTPUT,
        visual,
        &aux,
    )
    .unwrap()
    .check()
    .unwrap();
    let sync_version = sync::initialize(&conn, 3, 1).unwrap().reply().unwrap();
    assert_eq!(sync_version.major_version, 3);
    let counter = conn.generate_id().unwrap();
    sync::create_counter(&conn, counter, sync::Int64 { lo: 0, hi: 0 })
        .unwrap()
        .check()
        .unwrap();
    let mask = xinput::XIEventMask::MOTION
        | xinput::XIEventMask::BUTTON_PRESS
        | xinput::XIEventMask::BUTTON_RELEASE
        | xinput::XIEventMask::ENTER
        | xinput::XIEventMask::LEAVE;
    conn.xinput_xi_select_events(
        window,
        &[xinput::EventMask {
            deviceid: 1,
            mask: vec![mask],
        }],
    )
    .unwrap()
    .check()
    .unwrap();
    // Then, as GPUI does, hierarchy changes for all devices: a second
    // selection, for another device, that must not undo the first.
    conn.xinput_xi_select_events(
        window,
        &[xinput::EventMask {
            deviceid: 0,
            mask: vec![xinput::XIEventMask::HIERARCHY | xinput::XIEventMask::DEVICE_CHANGED],
        }],
    )
    .unwrap()
    .check()
    .unwrap();
    let selected = conn
        .xinput_xi_get_selected_events(window)
        .unwrap()
        .reply()
        .unwrap();
    let devices: Vec<u16> = selected.masks.iter().map(|m| m.deviceid).collect();
    assert_eq!(devices, [0, 1]);

    // GPUI's refresh loop: started only once the window's screen
    // resources and CRTC give a mode (else it draws one frame, ever).
    use x11rb::protocol::randr::ConnectionExt as _;
    let version = conn.randr_query_version(1, 6).unwrap().reply().unwrap();
    assert_eq!((version.major_version, version.minor_version), (1, 5));
    let monitors = conn
        .randr_get_monitors(root, true)
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(
        monitors.monitors[0].width_in_millimeters, 0,
        "scale stays 1"
    );
    let resources = conn
        .randr_get_screen_resources_current(window)
        .unwrap()
        .reply()
        .unwrap();
    let crtc = conn
        .randr_get_crtc_info(resources.crtcs[0], x11rb::CURRENT_TIME)
        .unwrap()
        .reply()
        .unwrap();
    let mode = resources.modes.iter().find(|m| m.id == crtc.mode).unwrap();
    let hz = mode.dot_clock as f64 / (mode.htotal as f64 * mode.vtotal as f64);
    assert_eq!(hz, 60.0);

    // Mesa's software swapchain: Present, then the frame by PutImage.
    conn.present_query_version(1, 4).unwrap().reply().unwrap();
    let eid = conn.generate_id().unwrap();
    conn.present_select_input(
        eid,
        window,
        present::EventMask::CONFIGURE_NOTIFY | present::EventMask::COMPLETE_NOTIFY,
    )
    .unwrap()
    .check()
    .unwrap();
    conn.present_query_capabilities(window)
        .unwrap()
        .reply()
        .unwrap();
    conn.map_window(window).unwrap().check().unwrap();
    let gc = conn.generate_id().unwrap();
    conn.create_gc(gc, window, &xproto::CreateGCAux::new())
        .unwrap()
        .check()
        .unwrap();
    let frame = vec![0xff; 200 * 100 * 4];
    conn.put_image(
        xproto::ImageFormat::Z_PIXMAP,
        window,
        gc,
        200,
        100,
        0,
        0,
        0,
        32,
        &frame,
    )
    .unwrap()
    .check()
    .unwrap();
    // A changed part, one row at a time (Mesa with damage rectangles).
    for y in 10..20 {
        conn.put_image(
            xproto::ImageFormat::Z_PIXMAP,
            window,
            gc,
            50,
            1,
            5,
            y,
            0,
            32,
            &frame[..200],
        )
        .unwrap();
    }
    sync::set_counter(&conn, counter, sync::Int64 { lo: 1, hi: 0 })
        .unwrap()
        .check()
        .unwrap();
    let layers = server.scene(window);
    let ops: usize = layers.iter().map(|l| l.ops.len()).sum();
    assert_eq!(ops, 1, "one picture, whatever came in strips");

    // The host: the pointer moves in, presses; a key in the Russian layout.
    server.pointer(window, Pointer::Move, 10, 20, 0);
    server.pointer(window, Pointer::Press(1), 10, 20, 0);
    server.pointer(window, Pointer::Release(1), 10, 20, 0);
    server.key(window, "ф", true, 0);
    conn.flush().unwrap();

    let mut seen = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline && seen.len() < 6 {
        match conn.poll_for_event().unwrap() {
            Some(Event::XinputEnter(e)) => seen.push(format!("enter {}", e.event_x >> 16)),
            Some(Event::XinputMotion(e)) => {
                assert_ne!(e.valuator_mask[0] & 3, 0, "x and y valuators");
                seen.push(format!("motion {},{}", e.event_x >> 16, e.event_y >> 16));
            }
            Some(Event::XinputButtonPress(e)) => seen.push(format!("press {}", e.detail)),
            Some(Event::XinputButtonRelease(e)) => seen.push(format!("release {}", e.detail)),
            Some(Event::XkbStateNotify(e)) => {
                seen.push(format!("group {}", u8::from(e.group)));
            }
            Some(Event::KeyPress(e)) => {
                seen.push(format!(
                    "key {} group {}",
                    e.detail,
                    u16::from(e.state) >> 13
                ));
            }
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    assert_eq!(
        seen,
        [
            "enter 10",
            "motion 10,20",
            "press 1",
            "release 1",
            "group 1",
            "key 38 group 1"
        ]
    );

    // GPUI's cursors: x11rb, from the resources' theme ("core": from the
    // cursor font, with a shape index for a glyph, the font then closed).
    let resources = x11rb::resource_manager::new_from_default(&conn).unwrap();
    let cursors = x11rb::cursor::Handle::new(&conn, 0, &resources)
        .unwrap()
        .reply()
        .unwrap();
    let load = |names: &[&str]| {
        names
            .iter()
            .map(|name| cursors.load_cursor(&conn, name).unwrap())
            .find(|&c| c != x11rb::NONE)
            .expect("a cursor")
    };
    for (names, shape) in [
        (&["text", "xterm"][..], paw_xserver::CursorShape::IBeam),
        (
            &["pointer", "hand", "hand2"][..],
            paw_xserver::CursorShape::Hand,
        ),
        (&["left_ptr"][..], paw_xserver::CursorShape::Arrow),
    ] {
        let cursor = load(names);
        conn.change_window_attributes(
            window,
            &xproto::ChangeWindowAttributesAux::new().cursor(cursor),
        )
        .unwrap()
        .check()
        .unwrap();
        assert_eq!(server.cursor(window), shape, "{names:?}");
    }
}
