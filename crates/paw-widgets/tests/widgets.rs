//! Each widget we ship, started as the shell starts it, against our X
//! server: it is a dockapp of the class the catalog says, draws, redraws
//! at a new size if it is a modern one, takes clicks if it says so, and
//! ends when cut off (moved to the Trash).

use std::process::Child;
use std::time::{Duration, Instant};

use paw_core::widgets::BUILT_IN;
use paw_xserver::draw::Op;
use paw_xserver::{HostEvent, Pointer, Server};

const PROGRAM: &str = env!("CARGO_BIN_EXE_paw-widgets");

fn start(name: &str) -> (Server, Child, u32) {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let events = server.host_events();
    let child = std::process::Command::new(PROGRAM)
        .arg(name)
        .env("DISPLAY", &server.env)
        .env("XAUTHORITY", &server.xauthority)
        .spawn()
        .expect("paw-widgets starts");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match events.try_recv() {
            Ok(HostEvent::DockApp(icon)) => return (server, child, icon),
            Ok(HostEvent::Mapped(id)) => panic!("{name}: shown as a window: 0x{id:x}"),
            Ok(_) => {}
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => panic!("{name}: no dockapp came up"),
        }
    }
}

fn until(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// How wide what is drawn is (paths, images, and where texts begin: on a
/// Monday the calendar has no shape but the mark in its first column).
fn extent(server: &Server, icon: u32) -> f32 {
    fn walk(ops: &[Op], hi: &mut f32) {
        for op in ops {
            match op {
                Op::Polygon { points, .. } | Op::Stroke { points, .. } => {
                    points.iter().for_each(|p| *hi = hi.max(p.0))
                }
                Op::Image { x, bitmap, .. } => *hi = hi.max((*x + bitmap.width as i32) as f32),
                Op::Text { x, .. } => *hi = hi.max(*x as f32),
                Op::Clipped { ops, .. } => walk(ops, hi),
                _ => {}
            }
        }
    }
    let mut hi = 0.;
    for layer in server.scene(icon) {
        walk(&layer.ops, &mut hi);
    }
    hi
}

fn ends_when_cut_off(server: &Server, mut child: Child, icon: u32) {
    assert!(server.kill_client(icon));
    until("it ends when cut off", || {
        child.try_wait().unwrap().is_some()
    });
    assert!(child.wait().unwrap().success(), "it ends quietly");
}

#[test]
fn every_widget_comes_up_as_its_catalog_says() {
    for built_in in BUILT_IN {
        let (server, child, icon) = start(built_in.name);
        let app = server.dockapp(icon).expect("described");
        assert_eq!(
            (app.instance.as_str(), app.class.as_str()),
            (built_in.instance, built_in.class),
            "{}",
            built_in.name
        );
        assert_eq!(app.pid, Some(child.id()));
        assert_eq!(
            app.command[0],
            PROGRAM.replace('/', std::path::MAIN_SEPARATOR_STR)
        );
        assert_eq!(app.command[1], built_in.name);
        let resizable = app.widget.as_ref().is_some_and(|h| h.resizable);
        assert_eq!(resizable, !built_in.classic, "{}", built_in.name);
        if built_in.classic {
            assert_eq!((app.width, app.height), (64, 64));
        }
        until(&format!("{} draws", built_in.name), || {
            extent(&server, icon) > 30.
        });
        if resizable {
            let before = extent(&server, icon);
            let (c, r) = app.widget.unwrap().sizes[0];
            server.resized(icon, c as u32 * 64 * 2, r as u32 * 64 * 2);
            until(&format!("{} redraws larger", built_in.name), || {
                extent(&server, icon) > before * 1.5
            });
        }
        ends_when_cut_off(&server, child, icon);
    }
}

#[test]
fn hello_takes_clicks() {
    let (server, child, icon) = start("hello");
    let app = server.dockapp(icon).expect("described");
    assert!(app.takes_clicks);
    let color = |server: &Server| {
        server.scene(icon)[0].ops.iter().find_map(|op| match op {
            Op::Polygon { color, .. } => Some(*color),
            _ => None,
        })
    };
    until("it draws", || color(&server).is_some());
    let red = color(&server);
    server.moved(icon, 100, 100);
    server.pointer(icon, Pointer::Press(1), 28, 28, 0);
    server.pointer(icon, Pointer::Release(1), 28, 28, 0);
    until("a click turns it green", || color(&server) != red);
    ends_when_cut_off(&server, child, icon);
}
