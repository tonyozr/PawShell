//! What one X client does to another is told to the activity monitor; what
//! it does in its own windows, and what widgets do, is not shown.

use std::time::Duration;

use paw_core::activity::{Deed, Report, Way, Whom, is_trusted, listen, trust};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

struct Client {
    conn: RustConnection,
    root: Window,
    window: Window,
}

fn client(env: &str, title: &str) -> Client {
    let (conn, screen) = x11rb::connect(Some(env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    let window = conn.generate_id().unwrap();
    let (class, aux) = (WindowClass::INPUT_OUTPUT, CreateWindowAux::new());
    conn.create_window(0, window, root, 0, 0, 50, 50, 0, class, 0, &aux)
        .unwrap()
        .check()
        .unwrap();
    let (name, kind) = (AtomEnum::WM_NAME, AtomEnum::STRING);
    conn.change_property8(PropMode::REPLACE, window, name, kind, title.as_bytes())
        .unwrap()
        .check()
        .unwrap();
    Client { conn, root, window }
}

#[test]
fn what_clients_do_to_each_other() {
    let reports = listen();
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    // SAFETY: the only test of this program; nothing else reads the
    // environment meanwhile.
    unsafe { std::env::set_var("XAUTHORITY", &server.xauthority) };
    let (agent, app) = (client(&server.env, "agent"), client(&server.env, "App"));
    let sync = || {
        agent.conn.get_input_focus().unwrap().reply().unwrap();
    };
    let seen = || -> Vec<(Deed, Option<String>)> {
        sync();
        let all = std::iter::from_fn(|| reports.try_recv().ok());
        let told = |r: Report| {
            assert_eq!(r.way, Way::X11);
            #[cfg(unix)]
            assert_eq!(r.who.pid, std::process::id());
            let whom = match r.whom {
                Whom::Everything => None,
                Whom::App { name, .. } => Some(name),
            };
            (r.deed, whom)
        };
        all.map(told).collect()
    };
    let app_too = |deed| vec![(deed, Some("App".to_string()))];
    assert_eq!(seen(), []);

    let picture = |of| {
        let whole = agent
            .conn
            .get_image(ImageFormat::Z_PIXMAP, of, 0, 0, 5, 5, !0);
        let _ = whole.unwrap().reply();
    };
    picture(agent.window);
    assert_eq!(seen(), []);
    picture(app.window);
    assert_eq!(seen(), app_too(Deed::Look));
    picture(agent.root);
    assert_eq!(seen(), [(Deed::Look, None)]);
    // Again at once: told once a second.
    picture(agent.root);
    assert_eq!(seen(), []);
    std::thread::sleep(Duration::from_millis(1050));
    picture(agent.root);
    assert_eq!(seen(), [(Deed::Look, None)]);

    let key = KeyPressEvent {
        response_type: KEY_PRESS_EVENT,
        detail: 38,
        sequence: 0,
        time: 0,
        root: agent.root,
        event: app.window,
        child: 0,
        root_x: 0,
        root_y: 0,
        event_x: 0,
        event_y: 0,
        state: KeyButMask::default(),
        same_screen: true,
    };
    let to = |window| {
        let sent = agent
            .conn
            .send_event(false, window, EventMask::KEY_PRESS, key);
        sent.unwrap().check().unwrap();
    };
    to(agent.window);
    assert_eq!(seen(), []);
    to(app.window);
    assert_eq!(seen(), app_too(Deed::Type));

    agent
        .conn
        .warp_pointer(0u32, agent.root, 0, 0, 0, 0, 9, 9)
        .unwrap();
    assert_eq!(seen(), [(Deed::Click, None)]);

    let moved = ConfigureWindowAux::new().x(20);
    agent.conn.configure_window(agent.window, &moved).unwrap();
    assert_eq!(seen(), []);
    agent.conn.configure_window(app.window, &moved).unwrap();
    assert_eq!(seen(), app_too(Deed::Manage));

    let keys = ChangeWindowAttributesAux::new().event_mask(EventMask::KEY_PRESS);
    agent
        .conn
        .change_window_attributes(app.window, &keys)
        .unwrap();
    assert_eq!(seen(), app_too(Deed::Listen));

    // Of a widget, all the same is told, and not shown.
    #[cfg(target_os = "linux")]
    {
        let who = paw_x11::process::party(std::process::id());
        let mut widget = who.clone();
        widget.pid = 1_000_000;
        assert!(!is_trusted(&widget));
        trust(widget.pid, None);
        assert!(is_trusted(&widget));
    }
    let _ = (is_trusted, trust);
}
