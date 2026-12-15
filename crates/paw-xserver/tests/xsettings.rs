//! The server owns `_XSETTINGS_S0`; when the host's look changes, the
//! property's serial goes up and watchers hear of it. `RESOURCE_MANAGER`
//! carries `Xft.dpi`.

use std::sync::{Arc, Mutex};

use paw_xserver::native::{self, Action, Native, NativeWindow, Rect};
use paw_xserver::xsettings::Look;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{self, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

type Changed = Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>;

#[derive(Default)]
struct Fake {
    look: Arc<Mutex<Look>>,
    changed: Changed,
}

impl Native for Fake {
    fn screen(&self) -> Rect {
        native::none().screen()
    }
    fn windows(&self) -> Vec<NativeWindow> {
        Vec::new()
    }
    fn focused(&self) -> Option<u64> {
        None
    }
    fn pointer(&self) -> (i32, i32) {
        (0, 0)
    }
    fn capture(&self, _: Option<u64>, _: Rect) -> Option<Vec<u8>> {
        None
    }
    fn act(&self, _: u64, _: Action) {}
    fn look(&self) -> Look {
        self.look.lock().unwrap().clone()
    }
    fn watch_look(&self, changed: Box<dyn Fn() + Send + Sync>) {
        *self.changed.lock().unwrap() = Some(changed);
    }
}

fn serial(blob: &[u8]) -> u32 {
    u32::from_le_bytes(blob[4..8].try_into().unwrap())
}

#[test]
fn look_changes_reach_clients() {
    let fake = Fake::default();
    let (look, changed) = (fake.look.clone(), fake.changed.clone());
    let server = paw_xserver::start(Arc::new(fake)).expect("server");
    let (conn, screen) = RustConnection::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    let atom = |name: &str| {
        conn.intern_atom(false, name.as_bytes())
            .unwrap()
            .reply()
            .unwrap()
            .atom
    };
    let (selection, property) = (atom("_XSETTINGS_S0"), atom("_XSETTINGS_SETTINGS"));

    let owner = conn
        .get_selection_owner(selection)
        .unwrap()
        .reply()
        .unwrap()
        .owner;
    assert_ne!(owner, 0);
    conn.change_window_attributes(
        owner,
        &ChangeWindowAttributesAux::new().event_mask(xproto::EventMask::PROPERTY_CHANGE),
    )
    .unwrap();
    let read = |window, property| {
        conn.get_property(false, window, property, AtomEnum::ANY, 0, 4096)
            .unwrap()
            .reply()
            .unwrap()
    };
    let first = read(owner, property);
    assert_eq!(first.type_, property);
    assert_eq!(serial(&first.value), 0);

    look.lock().unwrap().dpi = Some(144);
    (changed.lock().unwrap().as_ref().unwrap())();
    loop {
        match conn.wait_for_event().unwrap() {
            Event::PropertyNotify(e) if e.window == owner && e.atom == property => break,
            _ => {}
        }
    }
    let second = read(owner, property);
    assert_eq!(serial(&second.value), 1);
    assert_ne!(first.value, second.value);

    let resources = read(root, AtomEnum::RESOURCE_MANAGER.into());
    assert!(String::from_utf8_lossy(&resources.value).contains("Xft.dpi:\t144\n"));
}
