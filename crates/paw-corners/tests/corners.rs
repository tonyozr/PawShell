//! The program itself against PawShell's X server, with a made-up
//! platform: its tile, its corners, its windows.

use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use paw_core::gestures::{Assigned, Direction, Doer, Swipe};
use paw_xserver::draw::Op;
use paw_xserver::native::{Action, Desktops, Native, NativeWindow, OwnDesktops, Rect};
use paw_xserver::{HostAction, HostEvent, Pointer, Server};

struct Platform {
    pointer: Mutex<(i32, i32)>,
    buttons: Mutex<u16>,
    /// The desktops of windows 1 and 2.
    on: Mutex<[u32; 2]>,
    current: Mutex<u32>,
    desktops: Mutex<Vec<String>>,
    bare: Mutex<bool>,
    acted: Mutex<Vec<(u64, String)>>,
    /// The screen is two monitors, 500 wide each; window 1 is on the left
    /// one, window 2 on the right one.
    two: bool,
    /// How far window 1 was moved from its place.
    off: Mutex<i32>,
    own: Mutex<Option<OwnDesktops>>,
    /// What its settings give swipes; with a touchpad.
    assigned: Mutex<Option<Vec<Assigned>>>,
    touchpad: bool,
    swiped: Mutex<Option<Swiped>>,
}

type Swiped = Box<dyn Fn(Swipe) + Send + Sync>;

impl Platform {
    fn swipe(&self, fingers: u32, dx: f64, dy: f64) {
        let swiped = self.swiped.lock().unwrap();
        let tell = swiped.as_ref().unwrap();
        tell(Swipe::Begin { fingers });
        for _ in 0..50 {
            tell(Swipe::Update { fingers, dx, dy });
        }
        let cancelled = false;
        tell(Swipe::End { fingers, cancelled });
    }
}

impl Default for Platform {
    fn default() -> Self {
        Platform {
            pointer: Mutex::default(),
            buttons: Mutex::default(),
            on: Mutex::new([1, 1]),
            current: Mutex::default(),
            desktops: Mutex::new(vec!["Desktop 1".into(), "Desktop 2".into()]),
            bare: Mutex::default(),
            acted: Mutex::default(),
            two: false,
            off: Mutex::default(),
            own: Mutex::default(),
            assigned: Mutex::default(),
            touchpad: false,
            swiped: Mutex::default(),
        }
    }
}

impl Native for Platform {
    fn screen(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            w: 1000,
            h: 600,
        }
    }
    fn monitors(&self) -> Vec<Rect> {
        let half = |x| Rect {
            x,
            y: 0,
            w: 500,
            h: 600,
        };
        match self.two {
            true => vec![half(0), half(500)],
            false => vec![self.screen()],
        }
    }
    fn windows(&self) -> Vec<NativeWindow> {
        let window = |id: u64, app: &str| NativeWindow {
            id,
            title: format!("Окно {id}"),
            app: app.into(),
            pid: 7,
            rect: Rect {
                x: if self.two {
                    let off = if id == 1 {
                        *self.off.lock().unwrap()
                    } else {
                        0
                    };
                    500 * id as i32 - 400 + off
                } else {
                    100 * id as i32
                },
                y: 50,
                w: 300,
                h: 200,
            },
            // Shown in the overview all the same.
            minimized: id == 2,
            takes_focus: true,
            own: false,
        };
        vec![window(1, "editor"), window(2, "mail")]
    }
    /// The desktop itself, and a dock.
    fn backdrops(&self) -> Vec<u64> {
        vec![8]
    }
    fn docks(&self) -> Vec<u64> {
        vec![9]
    }
    fn window(&self, id: u64) -> Option<NativeWindow> {
        let (y, w, h) = match id {
            8 => (0, 1000, 600),
            9 => (540, 1000, 60),
            _ => return self.windows().into_iter().find(|w| w.id == id),
        };
        let mut window = self.windows().remove(0);
        window.id = id;
        window.rect = Rect { x: 0, y, w, h };
        Some(window)
    }
    fn desktop_of(&self, id: u64) -> Option<u32> {
        self.on.lock().unwrap().get(id as usize - 1).copied()
    }
    fn moves_windows(&self) -> bool {
        true
    }
    fn move_to_desktop(&self, id: u64, index: u32) {
        self.on.lock().unwrap()[id as usize - 1] = index;
    }
    fn buttons(&self) -> u16 {
        *self.buttons.lock().unwrap()
    }
    fn desktops(&self) -> Option<Desktops> {
        Some(Desktops {
            current: *self.current.lock().unwrap(),
            names: self.desktops.lock().unwrap().clone(),
            own: self.own.lock().unwrap().clone(),
        })
    }
    fn set_desktop_count(&self, count: u32) {
        let mut all = self.desktops.lock().unwrap();
        while all.len() < count as usize {
            let name = format!("Desktop {}", all.len() + 1);
            all.push(name);
        }
    }
    fn removes_any_desktop(&self) -> bool {
        true
    }
    fn remove_desktop(&self, index: u32) {
        self.desktops.lock().unwrap().remove(index as usize);
        let mut current = self.current.lock().unwrap();
        if *current > index {
            *current -= 1;
        }
    }
    fn switch_desktop(&self, index: u32) {
        *self.current.lock().unwrap() = index;
    }
    fn showing_desktop(&self) -> Option<bool> {
        Some(*self.bare.lock().unwrap())
    }
    fn show_desktop(&self, show: bool) {
        *self.bare.lock().unwrap() = show;
    }
    fn has_touchpad(&self) -> bool {
        self.touchpad
    }
    fn assigned_swipes(&self) -> Option<Vec<Assigned>> {
        self.assigned.lock().unwrap().clone()
    }
    fn watch_swipes(&self, swiped: Swiped, _: Box<dyn Fn() + Send + Sync>) {
        *self.swiped.lock().unwrap() = Some(swiped);
    }
    fn focused(&self) -> Option<u64> {
        Some(2)
    }
    fn pointer(&self) -> (i32, i32) {
        *self.pointer.lock().unwrap()
    }
    fn capture(&self, _: Option<u64>, r: Rect) -> Option<Vec<u8>> {
        Some(vec![0x80; r.w as usize * r.h as usize * 4])
    }
    fn act(&self, id: u64, action: Action) {
        if let (1, Action::Configure { x: Some(x), .. }) = (id, &action) {
            *self.off.lock().unwrap() = x - 100;
        }
        self.acted.lock().unwrap().push((id, format!("{action:?}")));
    }
}

struct Program(Child);

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if let Some(found) = f() {
            return found;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("not in time: {what}");
}

fn click(server: &Server, window: u32, button: u8, x: i32, y: i32) {
    for what in [
        Pointer::Move,
        Pointer::Press(button),
        Pointer::Release(button),
    ] {
        server.pointer(window, what, x, y, 0);
    }
}

/// The texts a window shows, and how many pictures.
fn shown(server: &Server, window: u32) -> (String, usize) {
    fn look(op: &Op, found: &mut (String, usize)) {
        match op {
            Op::Text { text, .. } => {
                found.0.push_str(text);
                found.0.push('\n');
            }
            Op::Image { .. } | Op::Picture { .. } => found.1 += 1,
            Op::Clipped { ops, .. } => ops.iter().for_each(|op| look(op, found)),
            Op::Copy { ops, .. } => ops.iter().for_each(|op| look(op, found)),
            _ => {}
        }
    }
    let mut found = Default::default();
    for layer in server.scene(window) {
        layer.ops.iter().for_each(|op| look(op, &mut found));
    }
    found
}

fn config(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("paw-corners-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn the_tile_turns_corners_on_and_they_act() {
    let platform = Arc::new(Platform::default());
    let move_to = |x, y| *platform.pointer.lock().unwrap() = (x, y);
    move_to(500, 300);
    let server = paw_xserver::start(platform.clone()).expect("server");
    let events = server.host_events();
    let mapped = |title: &str| {
        until(title, || match events.try_recv() {
            Ok(HostEvent::Mapped(id)) => {
                let top = server.toplevel(id)?;
                (top.title == title).then_some((id, top))
            }
            _ => None,
        })
    };
    let dir = config("acts");
    let file = dir.join("hot-corners.toml");
    std::fs::write(&file, "bottom-right = \"next-desktop\"\n").unwrap();
    let start = || {
        Command::new(env!("CARGO_BIN_EXE_paw-corners"))
            .env("DISPLAY", &server.env)
            .env("XAUTHORITY", &server.xauthority)
            .env("PAWSHELL_CONFIG", dir.join("config.toml"))
            .spawn()
            .unwrap()
    };
    let _program = Program(start());
    let icon = until("a tray icon", || match events.try_recv() {
        Ok(HostEvent::Tray(id)) => Some(id),
        _ => None,
    });
    // The key PawShell knows its tile by.
    let app = until("a named icon", || {
        server.tray_app(icon).filter(|a| !a.class.is_empty())
    });
    assert_eq!(
        format!("tray:xembed:{}#{}", app.class, app.instance),
        paw_core::tray::HOT_CORNERS.key
    );
    assert_eq!(app.tooltip, "Disabled");
    assert_eq!(app.command.len(), 1);

    // Another one leaves at once.
    assert!(start().wait().unwrap().success());

    // Off: corners do nothing.
    move_to(999, 599);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(*platform.current.lock().unwrap(), 0);

    // On, with the pointer in the corner already: not before it has been
    // away.
    click(&server, icon, 1, 16, 16);
    until("enabled", || {
        (server.tray_app(icon)?.tooltip == "Enabled").then_some(())
    });
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("enabled = true")
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(*platform.current.lock().unwrap(), 0);
    move_to(500, 300);
    std::thread::sleep(Duration::from_millis(200));
    move_to(999, 599);
    until("the next desktop", || {
        (*platform.current.lock().unwrap() == 1).then_some(())
    });

    // The overview: a window is chosen in it.
    move_to(500, 300);
    std::thread::sleep(Duration::from_millis(200));
    move_to(0, 599);
    let (view, top) = mapped("Hot Corners overview");
    assert_eq!((top.width, top.height), (1000, 600));
    let drawn = until("the windows' titles", || {
        let (text, pictures) = shown(&server, view);
        (text.contains("Окно 1") && text.contains("Desktop 2")).then_some((text, pictures))
    });
    assert!(drawn.0.contains("Окно 2"));
    // The desktop and its windows, and again in the panel, where the other
    // desktop has no windows.
    assert_eq!(drawn.1, 3 + 3 + 1);
    move_to(300, 320);
    click(&server, view, 1, 300, 320);
    until("the window chosen", || {
        let acted = platform.acted.lock().unwrap();
        acted.contains(&(1, "Focus".to_string())).then_some(())
    });
    until("the overview gone", || {
        server.toplevel(view).is_none().then_some(())
    });

    // Again: now a desktop, in the panel.
    move_to(500, 300);
    std::thread::sleep(Duration::from_millis(200));
    move_to(0, 599);
    let (view, _) = mapped("Hot Corners overview");
    until("the panel", || {
        shown(&server, view).0.contains("Desktop 1").then_some(())
    });
    std::thread::sleep(Duration::from_millis(400));
    // One more, by the plus after the last.
    let press = |x, y| {
        move_to(x, y);
        std::thread::sleep(Duration::from_millis(100));
        click(&server, view, 1, x, y);
    };
    press(636, 50);
    until("a third desktop", || {
        shown(&server, view).0.contains("Desktop 3").then_some(())
    });
    assert_eq!(*platform.current.lock().unwrap(), 1);
    std::thread::sleep(Duration::from_millis(800));
    // The first away, by its cross: the one shown stays.
    press(369, 29);
    until("the first desktop gone", || {
        (!shown(&server, view).0.contains("Desktop 1")).then_some(())
    });
    assert_eq!(
        *platform.desktops.lock().unwrap(),
        ["Desktop 2", "Desktop 3"]
    );
    assert_eq!(*platform.current.lock().unwrap(), 0);
    std::thread::sleep(Duration::from_millis(800));
    // And to the other one.
    press(530, 60);
    until("the other desktop", || {
        (*platform.current.lock().unwrap() == 1).then_some(())
    });
    until("the overview gone again", || {
        server.toplevel(view).is_none().then_some(())
    });

    // Its menu, and the settings from it.
    click(&server, icon, 3, 16, 16);
    let (menu, _) = mapped("Hot Corners menu");
    click(&server, menu, 1, 60, 15);
    let (panel, top) = mapped("Hot Corners");
    assert!(!top.override_redirect);
    until("the settings drawn", || {
        (shown(&server, panel).0)
            .contains("Next Desktop")
            .then_some(())
    });
    // The upper left corner: its menu has only what can be done here (no
    // Lock Screen: nobody offers it).
    click(&server, panel, 1, 60, 85);
    let (menu, _) = mapped("Hot Corners menu");
    let text = until("the actions", || {
        let (text, _) = shown(&server, menu);
        text.contains("Show Desktop").then_some(text)
    });
    assert!(!text.contains("Lock Screen"));
    // The third: Show Desktop.
    click(&server, menu, 1, 60, 5 + 2 * 26 + 10);
    until("the choice kept", || {
        std::fs::read_to_string(&file)
            .unwrap_or_default()
            .contains("top-left = \"desktop\"")
            .then_some(())
    });
    move_to(0, 0);
    until("the desktop shown", || {
        platform.bare.lock().unwrap().then_some(())
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn windows_are_dragged_between_desktops() {
    let platform = Arc::new(Platform::default());
    let move_to = |x, y| *platform.pointer.lock().unwrap() = (x, y);
    move_to(500, 300);
    let server = paw_xserver::start(platform.clone()).expect("server");
    let events = server.host_events();
    let dir = config("drags");
    std::fs::write(dir.join("hot-corners.toml"), "enabled = true\n").unwrap();
    let _program = Program(
        Command::new(env!("CARGO_BIN_EXE_paw-corners"))
            .env("DISPLAY", &server.env)
            .env("XAUTHORITY", &server.xauthority)
            .env("PAWSHELL_CONFIG", dir.join("config.toml"))
            .spawn()
            .unwrap(),
    );
    until("a tray icon", || match events.try_recv() {
        Ok(HostEvent::Tray(id)) => Some(id),
        _ => None,
    });
    std::thread::sleep(Duration::from_millis(300));
    move_to(0, 599);
    let view = until("the overview", || match events.try_recv() {
        Ok(HostEvent::Mapped(id)) => server
            .toplevel(id)
            .filter(|top| top.title == "Hot Corners overview")
            .map(|_| id),
        _ => None,
    });
    until("the panel", || {
        shown(&server, view).0.contains("Desktop 2").then_some(())
    });
    std::thread::sleep(Duration::from_millis(400));
    let titled = |title: &str| shown(&server, view).0.contains(title);
    assert!(titled("No open windows"));

    let pointer = |what, (x, y)| server.pointer(view, what, x, y, 0);
    let drag = |from: (i32, i32), to: (i32, i32)| {
        // The last one is settled.
        std::thread::sleep(Duration::from_millis(900));
        move_to(from.0, from.1);
        pointer(Pointer::Move, from);
        *platform.buttons.lock().unwrap() = 0x100;
        pointer(Pointer::Press(1), from);
        std::thread::sleep(Duration::from_millis(100));
        move_to(to.0, to.1);
        pointer(Pointer::Move, to);
        std::thread::sleep(Duration::from_millis(150));
        *platform.buttons.lock().unwrap() = 0;
        pointer(Pointer::Release(1), to);
    };
    let on = |want: [u32; 2]| {
        until(&format!("windows on {want:?}"), || {
            (*platform.on.lock().unwrap() == want).then_some(())
        });
    };
    // The upper window out of the other desktop's picture, to the one shown.
    drag((490, 30), (500, 400));
    on([0, 1]);
    until("its title", || titled("Окно 1").then_some(()));
    assert!(!titled("Окно 2"));
    // Dropped where it is already: nothing.
    drag((500, 330), (700, 480));
    std::thread::sleep(Duration::from_millis(300));
    on([0, 1]);
    // Back, onto the picture.
    drag((500, 330), (530, 60));
    on([1, 1]);
    until("none here", || titled("No open windows").then_some(()));
    // Onto the plus: a desktop is made for it.
    drag((490, 30), (636, 50));
    until("a third desktop", || titled("Desktop 3").then_some(()));
    on([2, 1]);
    // None of it changed the desktop, or chose anything.
    assert_eq!(*platform.current.lock().unwrap(), 0);
    assert!(server.toplevel(view).is_some());
    let acted = platform.acted.lock().unwrap().clone();
    assert!(acted.iter().all(|(_, what)| what == "Raise"), "{acted:?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Two monitors: an overview on each, with the windows and the desktops
/// there; they go together.
#[test]
fn every_monitor_has_its_overview() {
    let platform = Arc::new(Platform {
        two: true,
        on: Mutex::new([0, 0]),
        // They are short: the pictures are small.
        desktops: Mutex::new(vec!["One".into(), "Two".into()]),
        ..Platform::default()
    });
    let move_to = |x, y| *platform.pointer.lock().unwrap() = (x, y);
    move_to(300, 300);
    let server = paw_xserver::start(platform.clone()).expect("server");
    let events = server.host_events();
    let dir = config("monitors");
    std::fs::write(dir.join("hot-corners.toml"), "enabled = true\n").unwrap();
    let _program = Program(
        Command::new(env!("CARGO_BIN_EXE_paw-corners"))
            .env("DISPLAY", &server.env)
            .env("XAUTHORITY", &server.xauthority)
            .env("PAWSHELL_CONFIG", dir.join("config.toml"))
            .spawn()
            .unwrap(),
    );
    until("a tray icon", || match events.try_recv() {
        Ok(HostEvent::Tray(id)) => Some(id),
        _ => None,
    });
    let open = || {
        move_to(300, 300);
        std::thread::sleep(Duration::from_millis(300));
        move_to(0, 599);
        let mut views = Vec::new();
        until("two overviews", || {
            if let Ok(HostEvent::Mapped(id)) = events.try_recv()
                && let Some(top) = server.toplevel(id)
                && top.title == "Hot Corners overview"
            {
                assert_eq!((top.width, top.height), (500, 600));
                views.push(id);
            }
            (views.len() == 2).then_some(())
        });
        std::thread::sleep(Duration::from_millis(500));
        let texts = [views[0], views[1]].map(|v| shown(&server, v).0);
        // First the one asked for.
        ([views[0], views[1]], texts)
    };
    let gone = |views: [u32; 2]| {
        until("both gone", || {
            (views.iter().all(|&v| server.toplevel(v).is_none())).then_some(())
        });
    };
    // Desktops of all monitors: both show them, each its own windows.
    let (views, [left, right]) = open();
    assert!(
        left.contains("Окно 1") && !left.contains("Окно 2"),
        "{left}"
    );
    assert!(
        right.contains("Окно 2") && !right.contains("Окно 1"),
        "{right}"
    );
    for text in [&left, &right] {
        assert!(text.contains("One") && text.contains("Two"));
    }
    // Something chosen in one is it for both.
    click(&server, views[1], 1, 250, 330);
    gone(views);
    let acted = platform.acted.lock().unwrap().clone();
    assert!(acted.contains(&(2, "Focus".to_string())), "{acted:?}");

    // Monitors with desktops of their own: 1 and 3 on the left, 2 right.
    platform.desktops.lock().unwrap().push("Tri".into());
    *platform.own.lock().unwrap() = Some(OwnDesktops {
        monitors: vec![0, 1, 0],
        shown: vec![0, 1],
    });
    *platform.on.lock().unwrap() = [2, 1];
    let (views, [left, right]) = open();
    assert!(left.contains("One") && left.contains("Tri"), "{left}");
    assert!(!left.contains("Two") && left.contains("No open windows"));
    assert!(
        !right.contains("One") && right.contains("Окно 2"),
        "{right}"
    );
    // The left one's second picture is the third desktop.
    click(&server, views[0], 1, 290, 50);
    until("the third desktop", || {
        (*platform.current.lock().unwrap() == 2).then_some(())
    });
    platform.own.lock().unwrap().as_mut().unwrap().shown[0] = 2;
    gone(views);

    // The left window is dragged to the right monitor: it goes there, and
    // to the desktop shown there.
    let (views, [left, _]) = open();
    assert!(left.contains("Окно 1"), "{left}");
    // Settled.
    std::thread::sleep(Duration::from_millis(500));
    let root = |x, y| {
        move_to(x, y);
        server.pointer(views[0], Pointer::Move, x, y, 0);
    };
    root(250, 330);
    *platform.buttons.lock().unwrap() = 0x100;
    server.pointer(views[0], Pointer::Press(1), 250, 330, 0);
    std::thread::sleep(Duration::from_millis(100));
    let before = shown(&server, views[1]).1;
    root(760, 400);
    // On the way it is seen on both.
    until("the window over the other monitor", || {
        (shown(&server, views[1]).1 > before).then_some(())
    });
    *platform.buttons.lock().unwrap() = 0;
    server.pointer(views[0], Pointer::Release(1), 760, 400, 0);
    until("the window on the other monitor", || {
        (*platform.on.lock().unwrap() == [1, 1] && *platform.off.lock().unwrap() == 500)
            .then_some(())
    });
    until("both overviews to show it", || {
        let texts = [views[0], views[1]].map(|v| shown(&server, v).0);
        (texts[0].contains("No open windows") && texts[1].contains("Окно 1")).then_some(())
    });
    // It stays so.
    std::thread::sleep(Duration::from_millis(900));
    let texts = [views[0], views[1]].map(|v| shown(&server, v).0);
    assert!(texts[1].contains("Окно 1") && texts[1].contains("Окно 2"));
    assert!(texts[0].contains("No open windows"), "{}", texts[0]);
    let _ = std::fs::remove_dir_all(dir);
}

/// The shell's keyboard shortcuts ask for what corners do.
#[test]
fn actions_are_asked_for() {
    let platform = Arc::new(Platform::default());
    *platform.pointer.lock().unwrap() = (500, 300);
    let server = paw_xserver::start(platform.clone()).expect("server");
    let events = server.host_events();
    let dir = config("asked");
    let start = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_paw-corners"))
            .args(args)
            .env("DISPLAY", &server.env)
            .env("XAUTHORITY", &server.xauthority)
            .env("PAWSHELL_CONFIG", dir.join("config.toml"))
            .spawn()
            .unwrap()
    };
    let overview = |tile: bool| {
        until("an overview", || match events.try_recv() {
            Ok(HostEvent::Mapped(id)) => {
                (server.toplevel(id)?.title == "Hot Corners overview").then_some(id)
            }
            Ok(HostEvent::Tray(_)) if !tile => panic!("a tile nobody asked for"),
            _ => None,
        })
    };
    let gone = |view| {
        until("no overview", || {
            server.toplevel(view).is_none().then_some(())
        })
    };

    // None runs: one comes for this only, without a tile.
    let mut alone = Program(start(&["--do", "overview"]));
    let view = overview(false);
    std::thread::sleep(Duration::from_millis(500));
    click(&server, view, 1, 300, 320);
    gone(view);
    assert!(until("its end", || alone.0.try_wait().unwrap()).success());
    assert!(start(&["--do", "next-desktop"]).wait().unwrap().success());
    until("the next desktop", || {
        (*platform.current.lock().unwrap() == 1).then_some(())
    });

    // One runs, its corners off: it does it, and the other leaves.
    let _program = Program(start(&[]));
    until("a tray icon", || match events.try_recv() {
        Ok(HostEvent::Tray(id)) => Some(id),
        _ => None,
    });
    assert!(start(&["--do", "app-windows"]).wait().unwrap().success());
    let view = overview(true);
    // Again: it goes.
    std::thread::sleep(Duration::from_millis(500));
    assert!(start(&["--do", "app-windows"]).wait().unwrap().success());
    gone(view);
}

/// Swipes on the touchpad: as the platform's settings have them, then the
/// user's own; the corners are off all the while.
#[test]
fn swipes_act() {
    let it = |direction, by, label: &str| Assigned {
        fingers: 3,
        direction,
        by,
        label: label.into(),
    };
    let platform = Arc::new(Platform {
        pointer: Mutex::new((500, 300)),
        touchpad: true,
        assigned: Mutex::new(Some(vec![
            it(Direction::Up, Doer::Overview, "Task View"),
            it(Direction::Down, Doer::Desktop, "Show the Desktop"),
            it(Direction::Left, Doer::Platform, "Switch Apps"),
        ])),
        ..Platform::default()
    });
    let server = paw_xserver::start(platform.clone()).expect("server");
    server.set_actions(&[HostAction::Apps, HostAction::Touchpad]);
    let events = server.host_events();
    let dir = config("swipes");
    let file = dir.join("hot-corners.toml");
    let _program = Program(
        Command::new(env!("CARGO_BIN_EXE_paw-corners"))
            .arg("--configure")
            .env("DISPLAY", &server.env)
            .env("XAUTHORITY", &server.xauthority)
            .env("PAWSHELL_CONFIG", dir.join("config.toml"))
            .spawn()
            .unwrap(),
    );
    let mapped = |title: &str| {
        until(title, || match events.try_recv() {
            Ok(HostEvent::Mapped(id)) => (server.toplevel(id)?.title == title).then_some(id),
            _ => None,
        })
    };
    let asked = |action: HostAction| {
        until("the host asked", || match events.try_recv() {
            Ok(HostEvent::Action(a)) => (a == action).then_some(()),
            _ => None,
        });
    };
    let gone = |view| {
        until("no overview", || {
            server.toplevel(view).is_none().then_some(())
        });
    };
    let bare = |want| {
        until("the desktop, or not", || {
            (*platform.bare.lock().unwrap() == want).then_some(())
        });
    };
    let panel = mapped("Hot Corners");
    until("what the platform does", || {
        let text = shown(&server, panel).0;
        (text.contains("Show the Desktop") && text.contains("Switch Apps")).then_some(())
    });

    // What the platform leaves to us, and no more.
    platform.swipe(3, 0.5, -20.);
    let view = mapped("Hot Corners overview");
    std::thread::sleep(Duration::from_millis(500));
    platform.swipe(3, 0., 20.);
    gone(view);
    assert!(!*platform.bare.lock().unwrap(), "only that");
    platform.swipe(3, 0., 20.);
    bare(true);
    // Again changes nothing, the other way does.
    platform.swipe(3, 0., 20.);
    std::thread::sleep(Duration::from_millis(200));
    bare(true);
    platform.swipe(3, 0., -20.);
    bare(false);
    // Not far enough; not ours.
    platform.swipe(3, 0., 4.);
    platform.swipe(3, -20., 0.);
    std::thread::sleep(Duration::from_millis(200));
    bare(false);

    // Own ones: three fingers left open Apps, which the platform has too.
    click(&server, panel, 1, 510, 344);
    until("own ones", || {
        let text = shown(&server, panel).0;
        (!text.contains("Switch Apps") && !text.contains("marked")).then_some(())
    });
    click(&server, panel, 1, 150, 400 + 2 * 36 + 15);
    let menu = mapped("Hot Corners menu");
    let text = until("the actions", || {
        let (text, _) = shown(&server, menu);
        text.contains("Show Desktop").then_some(text)
    });
    assert!(!text.contains("Next Desktop"), "the platform's business");
    // The fourth: All Windows, App Windows, Show Desktop, Apps.
    click(&server, menu, 1, 60, 5 + 3 * 26 + 10);
    until("the choice kept", || {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        (text.contains("left = \"apps\"") && text.contains("own = true")).then_some(())
    });
    until("a warning", || {
        shown(&server, panel).0.contains("marked").then_some(())
    });
    platform.swipe(3, -20., 0.);
    asked(HostAction::Apps);
    click(&server, panel, 1, 500, 570);
    asked(HostAction::Touchpad);
    let _ = std::fs::remove_dir_all(dir);
}
