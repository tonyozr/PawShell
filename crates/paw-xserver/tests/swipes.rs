//! Swipes on the touchpad as X clients hear of them (XInput 2.4), and what
//! the platform's settings give them.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use paw_core::gestures::{Assigned, Direction, Doer, Swipe};
use paw_xserver::native::{Action, Native, NativeWindow, Rect};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xinput::{self, ConnectionExt as _, XIEventMask};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, GrabMode,
};
use x11rb::rust_connection::RustConnection;

type Swiped = Box<dyn Fn(Swipe) + Send + Sync>;
type Changed = Box<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Platform {
    watch: Mutex<Option<(Swiped, Changed)>>,
    assigned: Mutex<Option<Vec<Assigned>>>,
}

impl Platform {
    fn swipe(&self, swipe: Swipe) {
        self.watch.lock().unwrap().as_ref().unwrap().0(swipe);
    }
}

impl Native for Platform {
    fn screen(&self) -> Rect {
        let (x, y, w, h) = (-100, 0, 1000, 600);
        Rect { x, y, w, h }
    }
    fn windows(&self) -> Vec<NativeWindow> {
        Vec::new()
    }
    fn focused(&self) -> Option<u64> {
        None
    }
    fn pointer(&self) -> (i32, i32) {
        (50, 60)
    }
    fn capture(&self, _: Option<u64>, _: Rect) -> Option<Vec<u8>> {
        None
    }
    fn act(&self, _: u64, _: Action) {}
    fn assigned_swipes(&self) -> Option<Vec<Assigned>> {
        self.assigned.lock().unwrap().clone()
    }
    fn watch_swipes(&self, swiped: Swiped, changed: Changed) {
        *self.watch.lock().unwrap() = Some((swiped, changed));
    }
}

fn connect(env: &str) -> (RustConnection, u32) {
    let (conn, screen) = RustConnection::connect(Some(env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    (conn, root)
}

/// What came until now, as far as the server has sent it.
fn heard(conn: &RustConnection) -> Vec<Event> {
    conn.get_input_focus().unwrap().reply().unwrap();
    std::iter::from_fn(|| conn.poll_for_event().unwrap()).collect()
}

/// The three events there are: bits 30 to 32.
fn swipes() -> Vec<u32> {
    vec![0b11 << 30, 1]
}

fn select(conn: &RustConnection, root: u32, mask: Vec<u32>) {
    let mask = mask.into_iter().map(XIEventMask::from).collect();
    let all = xinput::EventMask { deviceid: 1, mask };
    conn.xinput_xi_select_events(root, &[all]).unwrap();
}

fn grab(conn: &RustConnection, root: u32) -> usize {
    let (mask, any) = (swipes(), [1 << 31]);
    conn.xinput_xi_passive_grab_device(
        x11rb::CURRENT_TIME,
        root,
        x11rb::NONE,
        0,
        1u16,
        xinput::GrabType::GESTURE_SWIPE_BEGIN,
        xinput::GrabMode22::ASYNC,
        GrabMode::ASYNC,
        xinput::GrabOwner::NO_OWNER,
        &mask,
        &any,
    )
    .unwrap()
    .reply()
    .unwrap()
    .modifiers
    .len()
}

#[test]
fn clients_hear_of_swipes() {
    let platform = Arc::new(Platform::default());
    let server = paw_xserver::start(platform.clone()).expect("server");
    let (a, root) = connect(&server.env);
    let (b, _) = connect(&server.env);
    let version = a.xinput_xi_query_version(2, 4).unwrap().reply().unwrap();
    assert_eq!((version.major_version, version.minor_version), (2, 4));

    select(&a, root, swipes());
    let selected = a.xinput_xi_get_selected_events(root).unwrap();
    let selected = selected.reply().unwrap().masks;
    assert_eq!(selected.len(), 1);
    let words: Vec<u32> = selected[0].mask.iter().map(|m| u32::from(*m)).collect();
    assert_eq!(words, swipes());

    let play = |fingers| {
        platform.swipe(Swipe::Begin { fingers });
        let (dx, dy) = (1.5, -20.25);
        platform.swipe(Swipe::Update { fingers, dx, dy });
        let cancelled = true;
        platform.swipe(Swipe::End { fingers, cancelled });
    };
    heard(&b);
    play(3);
    let [
        Event::XinputGestureSwipeBegin(begin),
        Event::XinputGestureSwipeUpdate(update),
        Event::XinputGestureSwipeEnd(end),
    ] = &heard(&a)[..]
    else {
        panic!("not a swipe");
    };
    assert_eq!((begin.detail, begin.event, begin.root), (3, root, root));
    // The screen begins at -100.
    assert_eq!((begin.root_x >> 16, begin.root_y >> 16), (150, 60));
    assert_eq!((update.delta_x, update.delta_y), (3 << 15, -81 << 14));
    let cancelled = xinput::GestureSwipeEventFlags::GESTURE_SWIPE_CANCELLED;
    assert!(u32::from(begin.flags) == 0 && end.flags == cancelled);
    assert!(heard(&b).is_empty(), "it asked for nothing");

    // All three events or none, and one client for a window, as Xorg has it.
    for (mask, error) in [(vec![1 << 30], "Value"), (swipes(), "Access")] {
        let mask = mask.into_iter().map(XIEventMask::from).collect();
        let deviceid = 1;
        let all = xinput::EventMask { deviceid, mask };
        let asked = b.xinput_xi_select_events(root, &[all]).unwrap().check();
        assert!(format!("{asked:?}").contains(error), "{asked:?}");
    }

    // Grabbed ones go to that client only, and can be grabbed once.
    assert_eq!(grab(&b, root), 0);
    assert_eq!(grab(&a, root), 1);
    play(4);
    assert!(heard(&a).is_empty());
    assert_eq!(heard(&b).len(), 3);
    let kind = xinput::GrabType::GESTURE_SWIPE_BEGIN;
    b.xinput_xi_passive_ungrab_device(root, 0, 1u16, kind, &[1 << 31])
        .unwrap();
    heard(&b);
    play(4);
    assert_eq!(heard(&a).len(), 3);
    assert!(heard(&b).is_empty());

    // Until it wants no more.
    select(&a, root, vec![0]);
    heard(&a);
    play(3);
    assert!(heard(&a).is_empty());
}

#[test]
fn clients_read_what_swipes_do() {
    let platform = Arc::new(Platform::default());
    let server = paw_xserver::start(platform.clone()).expect("server");
    let (conn, root) = connect(&server.env);
    let mask = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    conn.change_window_attributes(root, &mask).unwrap();
    heard(&conn);
    let name = conn.intern_atom(false, b"_PAW_TOUCHPAD_SWIPES").unwrap();
    let name = name.reply().unwrap().atom;
    let read = || {
        let all = conn.get_property(false, root, name, AtomEnum::ANY, 0, 1024);
        let all = all.unwrap().reply().unwrap();
        (all.format == 8).then(|| String::from_utf8(all.value).unwrap())
    };
    assert_eq!(read(), None, "no touchpad");

    let it = |direction, by, label: &str| Assigned {
        fingers: 3,
        direction,
        by,
        label: label.into(),
    };
    *platform.assigned.lock().unwrap() = Some(vec![
        it(Direction::Up, Doer::Overview, "Task View"),
        it(Direction::Left, Doer::Platform, "Switch Apps"),
    ]);
    platform.watch.lock().unwrap().as_ref().unwrap().1();
    let until = Instant::now() + Duration::from_secs(5);
    while !(heard(&conn).iter()).any(|e| matches!(e, Event::PropertyNotify(e) if e.atom == name)) {
        assert!(Instant::now() < until, "nobody told");
    }
    let told = "3 up overview Task View\x003 left - Switch Apps\0";
    assert_eq!(read().as_deref(), Some(told));
}
