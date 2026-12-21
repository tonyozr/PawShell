//! Clients' windows are among those that window tools (taskbars, stage
//! managers) list, minimize and bring back, as the platform's are.

use std::sync::{Arc, Mutex};

use paw_xserver::native::{Action, Native, NativeWindow, Rect};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, WindowClass,
};
use x11rb::rust_connection::RustConnection;

/// The handles: a platform's window, the client's, one of the shell's.
const OTHER: u64 = 1;
const CLIENT: u64 = 2;
const SHELL: u64 = 3;

struct Desktop(Mutex<Vec<NativeWindow>>);

impl Native for Desktop {
    fn screen(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            w: 1000,
            h: 800,
        }
    }
    fn windows(&self) -> Vec<NativeWindow> {
        self.0.lock().unwrap().clone()
    }
    fn focused(&self) -> Option<u64> {
        Some(CLIENT)
    }
    fn pointer(&self) -> (i32, i32) {
        (0, 0)
    }
    fn capture(&self, _window: Option<u64>, _rect: Rect) -> Option<Vec<u8>> {
        None
    }
    fn act(&self, id: u64, action: Action) {
        let mut windows = self.0.lock().unwrap();
        let window = windows.iter_mut().find(|w| w.id == id).unwrap();
        match action {
            Action::Minimize => window.minimized = true,
            Action::Show => window.minimized = false,
            _ => {}
        }
    }
}

fn window(id: u64) -> NativeWindow {
    NativeWindow {
        id,
        title: format!("window {id}"),
        app: "app".into(),
        pid: 1,
        rect: Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 100,
        },
        minimized: false,
        takes_focus: true,
        own: id != OTHER,
    }
}

#[test]
fn a_clients_window_is_listed_minimized_and_restored() {
    let desktop = Arc::new(Desktop(Mutex::new(
        [OTHER, CLIENT, SHELL].map(window).into(),
    )));
    let server = paw_xserver::start(desktop.clone()).expect("server");
    let _events = server.host_events();
    let (app, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = app.setup().roots[screen].root;
    let id = app.generate_id().unwrap();
    let (class, plain) = (WindowClass::INPUT_OUTPUT, CreateWindowAux::new());
    app.create_window(0, id, root, 0, 0, 100, 100, 0, class, 0, &plain)
        .unwrap();
    app.map_window(id).unwrap().check().unwrap();
    server.set_handle(id, CLIENT);

    // A window tool, another client.
    let (tool, _) = RustConnection::connect(Some(&server.env)).expect("connect");
    let atom = |name: &str| {
        let asked = tool.intern_atom(false, name.as_bytes()).unwrap();
        asked.reply().unwrap().atom
    };
    let values = |window, name| -> Vec<u32> {
        let asked = tool.get_property(false, window, atom(name), AtomEnum::ANY, 0, 64);
        let got = asked.unwrap().reply().unwrap();
        got.value32().map(|v| v.collect()).unwrap_or_default()
    };
    let list = values(root, "_NET_CLIENT_LIST");
    let &[other, listed] = &list[..] else {
        panic!("{list:x?}: the shell's own is not for clients");
    };
    assert_eq!(listed, id, "by its own id");
    assert_eq!(values(root, "_NET_ACTIVE_WINDOW"), [id]);
    let children = tool.query_tree(root).unwrap().reply().unwrap().children;
    assert_eq!(children, [other, id], "each once");
    assert!(values(id, "_NET_WM_STATE").is_empty());

    for (window, handle) in [(id, CLIENT), (other, OTHER)] {
        let minimized = || desktop.window(handle).unwrap().minimized;
        let iconify = ClientMessageEvent::new(32, window, atom("WM_CHANGE_STATE"), [3, 0, 0, 0, 0]);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        tool.send_event(false, root, mask, iconify)
            .unwrap()
            .check()
            .unwrap();
        assert!(minimized());
        let hidden = [atom("_NET_WM_STATE_HIDDEN")];
        assert_eq!(values(window, "_NET_WM_STATE"), hidden);
        assert_eq!(values(root, "_NET_CLIENT_LIST"), list);
        tool.map_window(window).unwrap().check().unwrap();
        assert!(!minimized());
        assert!(values(window, "_NET_WM_STATE").is_empty());
    }
}
