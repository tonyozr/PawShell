//! The answer to ConvertSelection has the request's own time (ICCCM 2.2):
//! Xt, and so xterm, passes over one with another, and the paste is lost.

use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, CreateWindowAux, WindowClass};

#[test]
fn the_answer_has_the_time_asked_with() {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    // SAFETY: the only test of this program; nothing else reads the
    // environment meanwhile.
    unsafe { std::env::set_var("XAUTHORITY", &server.xauthority) };
    let (conn, screen) = x11rb::connect(Some(&server.env)).expect("connect");
    let root = conn.setup().roots[screen].root;
    let window = |class| {
        let id = conn.generate_id().unwrap();
        let aux = CreateWindowAux::new();
        conn.create_window(0, id, root, 0, 0, 1, 1, 0, class, 0, &aux)
            .unwrap()
            .check()
            .unwrap();
        id
    };
    let (asks, owns) = (
        window(WindowClass::INPUT_ONLY),
        window(WindowClass::INPUT_ONLY),
    );
    let atom = |name: &[u8]| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
    let (selection, target) = (atom(b"CLIPBOARD"), atom(b"TARGETS"));
    let into: u32 = AtomEnum::CUT_BUFFE_R0.into();

    // By the host's clipboard.
    let time = 12_345;
    conn.convert_selection(asks, selection, target, into, time)
        .unwrap()
        .check()
        .unwrap();
    let answer = loop {
        if let Event::SelectionNotify(e) = conn.wait_for_event().unwrap() {
            break e;
        }
    };
    assert_eq!((answer.time, answer.property), (time, into));

    // By a client: it is asked with that time, to answer with it.
    conn.set_selection_owner(owns, selection, x11rb::CURRENT_TIME)
        .unwrap()
        .check()
        .unwrap();
    conn.convert_selection(asks, selection, target, into, time + 1)
        .unwrap()
        .check()
        .unwrap();
    let asked = loop {
        // The server asks for the text too, for the host.
        if let Event::SelectionRequest(e) = conn.wait_for_event().unwrap()
            && e.requestor == asks
        {
            break e;
        }
    };
    assert_eq!(asked.time, time + 1);
}
