//! Widgets: dockapps (X11, Window Maker's kind) shown on the desktop in
//! a tile of ours, as macOS shows its widgets (see `docs/WIDGETS.md`).
//!
//! The X server tells which X clients are dockapps: ours
//! (`paw_xserver::ui`, `DockAppEvent`), or on Unix the X server the shell
//! runs on, through `paw_x11::dockapps` (`Host`). `Widgets` keeps them (`widgets.toml`: how to start
//! each again, where it is) and starts them with the shell. Each desktop
//! draws its display's widgets (`WidgetsView`), under every window:
//! stacked on the left, right or top rail, or anywhere, kept in proportion
//! to the screen. Dragged near a rail, a widget shows where it will land;
//! dropped on the dock's Trash, it is forgotten and its program ends.
//!
//! Widgets that redraw at any size (PawShell's `_PAW_WIDGET`) take whole
//! cells of 64 px and are resized; the others keep their own size and are
//! enlarged whole times, their pixels kept sharp, in a frame.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Child;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AppContext as _, Bounds, BoxShadow, Context, Entity, Hsla,
    InteractiveElement as _, IntoElement, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, Pixels, Point, Render, ScrollEvent,
    StatefulInteractiveElement as _, Styled as _, Task, Window, WindowAppearance, canvas, div,
    hsla, point, px, size,
};
use paw_core::MenuItem;
use paw_core::widgets::{self as model, BuiltIn, CELL, Place, Rect, WidgetsFile};
use paw_xserver::ui::{DockAppEvent, Painter};
use paw_xserver::{DockApp, Layer, Pointer, Server};

use crate::menu::{self, Placement};
use crate::state::ShellState;
use crate::theme;

/// The frame around a picture that is not ours to resize, at 1×.
const FRAME: f32 = 6.;
/// How often the shell looks whether its widgets run.
const WATCH: Duration = Duration::from_secs(2);
/// Ending sooner than this after starting counts as a failure.
const QUICK: Duration = Duration::from_secs(30);
/// After this many failures in a row it is no longer started on its own.
const GIVE_UP: u32 = 5;
/// Started, but no dockapp yet: after this it counts as a failure (the
/// program stays, if it runs).
const COMING_UP: Duration = Duration::from_secs(20);

/// The shell's widgets.
pub struct Widgets {
    host: Option<Host>,
    /// The dock's entries: a widget in the dock is one of them.
    state: Entity<ShellState>,
    file: WidgetsFile,
    /// Dockapps up now: the window shown -> the widget's id and what the
    /// server says of it.
    live: HashMap<u32, (String, DockApp)>,
    /// How each kept widget's program does, by widget id.
    runs: HashMap<String, Run>,
    /// Programs started to add a widget, not known yet: known by their pid
    /// when their dockapp comes up.
    adding: Vec<Child>,
    /// The displays there are (platform names).
    monitors: HashSet<String>,
    _watch: Option<Task<()>>,
}

/// A kept widget's program, as the shell sees it.
#[derive(Default)]
struct Run {
    /// Started by us.
    child: Option<Child>,
    started: Option<Instant>,
    /// Its dockapp came up then.
    up: Option<Instant>,
    /// Failures in a row (it ended or never came up soon after starting);
    /// it is started again not before `next`.
    failures: u32,
    next: Option<Instant>,
}

/// How a kept widget is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Up,
    /// Started, its dockapp not up yet.
    Starting,
    /// Ended; started again soon.
    Waiting,
    /// Ended too often: started again only when asked.
    Failed,
    /// Not running, and not to be started on its own.
    Off,
}

fn backoff(failures: u32) -> Duration {
    Duration::from_secs((1u64 << failures.min(9)).min(300))
}

struct WidgetsGlobal(Entity<Widgets>);
impl gpui::Global for WidgetsGlobal {}

/// The shell's widgets, if there is an X server to show them from.
pub fn widgets(cx: &App) -> Option<Entity<Widgets>> {
    cx.try_global::<WidgetsGlobal>().map(|g| g.0.clone())
}

/// PawShell's own widgets' program, next to the shell's.
pub fn widgets_program() -> Option<PathBuf> {
    let name = format!("paw-widgets{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::current_exe().ok()?.parent()?.join(name);
    path.exists().then_some(path)
}

/// How a built-in widget is started.
pub fn built_in_command(name: &str) -> Option<Vec<String>> {
    let program = widgets_program()?;
    Some(vec![
        program.to_string_lossy().into_owned(),
        name.to_string(),
    ])
}

/// Widgets that can be added: PawShell's own (those its X server and its
/// program are there for).
pub fn catalog() -> Vec<(&'static BuiltIn, Vec<String>)> {
    model::BUILT_IN
        .iter()
        .filter_map(|b| Some((b, built_in_command(b.name)?)))
        .collect()
}

/// "Add Widget ▸": the catalog, commands from `first` on; none without
/// widgets (no X server of ours, or no `paw-widgets`).
pub fn add_menu(first: u64) -> Option<MenuItem> {
    let catalog = catalog();
    if catalog.is_empty() || !cfg!(windows) && std::env::var_os("DISPLAY").is_none() {
        return None;
    }
    let (modern, classic): (Vec<_>, Vec<_>) = catalog
        .iter()
        .enumerate()
        .partition(|(_, (b, _))| !b.classic);
    let mut items: Vec<MenuItem> = modern
        .iter()
        .map(|(i, (b, _))| MenuItem::command(b.title, first + *i as u64))
        .collect();
    items.push(MenuItem::separator());
    items.extend(
        classic
            .iter()
            .map(|(i, (b, _))| MenuItem::command(b.title, first + *i as u64)),
    );
    items.push(MenuItem::separator());
    items.push(MenuItem::command("More Dockapps…", first + MORE as u64));
    Some(MenuItem::submenu("Add Widget", items))
}

/// "More Dockapps…" in `add_menu`, after the catalog.
const MORE: usize = 63;
/// The Window Maker team's directory of dockapps (sources to build; on
/// Linux and FreeBSD most are packaged as `wm…`).
pub const DOCKAPPS_DIRECTORY: &str = "https://www.dockapps.net/";

/// Adds the catalog's widget at `index` (as `add_menu` numbers them).
pub fn add_from_menu(index: usize, cx: &mut App) {
    if index == MORE {
        crate::platform::open_path(std::path::Path::new(DOCKAPPS_DIRECTORY));
        return;
    }
    let Some((_, command)) = catalog().into_iter().nth(index) else {
        return;
    };
    match widgets(cx) {
        Some(w) => w.update(cx, |w, cx| w.add(command, cx)),
        None => log::warn!("widgets: no X server of ours to show them"),
    }
}

/// Starts keeping widgets: the host's dockapps from now on, the kept ones
/// started and watched (started again when they end).
pub fn start(host: Host, state: Entity<ShellState>, cx: &mut App) {
    let (mut file, first_run) = WidgetsFile::load();
    if first_run {
        // A first layout: some of ours on the left rail.
        for (index, name) in model::FIRST_RUN.iter().enumerate() {
            let (Some(b), Some(command)) = (BuiltIn::named(name), built_in_command(name)) else {
                continue;
            };
            file.widgets.push(model::Widget {
                id: new_id(),
                instance: b.instance.into(),
                class: b.class.into(),
                command,
                display: None,
                place: Place::Rail {
                    edge: model::Edge::Left,
                    index: index as u32,
                    skip: 0,
                    beside: false,
                },
                cells: None,
                zoom: None,
                seen: None,
                autostart: true,
            });
        }
        if let Err(err) = file.save() {
            log::error!("widgets: {err:#}");
        }
    }
    let entity = cx.new(|cx| Widgets {
        host: Some(host.clone()),
        state: state.clone(),
        file,
        live: HashMap::new(),
        runs: HashMap::new(),
        adding: Vec::new(),
        monitors: HashSet::new(),
        _watch: Some(cx.spawn(async move |this, cx| {
            loop {
                if this.update(cx, |w: &mut Widgets, cx| w.watch(cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(WATCH).await;
            }
        })),
    });
    cx.set_global(WidgetsGlobal(entity.clone()));
    entity.update(cx, |w, cx| w.match_dock(cx));
    let dockapps = move |event, cx: &mut App| {
        entity.update(cx, |w, cx| w.dockapp_event(event, cx));
    };
    match host {
        Host::Ours(server) => {
            crate::xtray::set_server(server.clone());
            let mut actions = paw_xserver::HostAction::ALL.to_vec();
            // Only Windows has a page of its own for it.
            if !cfg!(windows) {
                actions.retain(|a| *a != paw_xserver::HostAction::Touchpad);
            }
            server.set_actions(&actions);
            crate::platform::tell_x_server_appearance();
            let state_tray = state.clone();
            paw_xserver::ui::attach(server, cx, dockapps, move |event, cx| {
                crate::xtray::apply(&state_tray, event, cx);
            });
        }
        #[cfg(unix)]
        Host::Xorg(xorg) => {
            use paw_x11::dockapps::DockEvent;
            let event_of = |event| match event {
                DockEvent::Added(icon) => DockAppEvent::Added(icon),
                DockEvent::Changed(icon) => DockAppEvent::Changed(icon),
                DockEvent::Gone(icon) => DockAppEvent::Gone(icon),
            };
            // The ones running already (the shell started again), known
            // before the first look at what should run: not started twice.
            let events = xorg.events.clone();
            while let Ok(event) = events.try_recv() {
                dockapps(event_of(event), cx);
            }
            cx.spawn(async move |cx| {
                while let Ok(event) = events.recv().await {
                    cx.update(|cx| dockapps(event_of(event), cx));
                }
            })
            .detach();
        }
    }
}

/// Where the dockapps shown as widgets are: X clients of our own server,
/// or (Unix) of the X server the shell runs on, taken from its window
/// manager.
#[derive(Clone)]
pub enum Host {
    Ours(Server),
    #[cfg(unix)]
    Xorg(XorgHost),
}

/// Dockapps' last pictures as bitmaps to paint, by window, with the
/// frame each was made from.
#[cfg(unix)]
type Pictures = std::sync::Arc<
    std::sync::Mutex<HashMap<u32, (u64, std::sync::Arc<paw_xserver::draw::Bitmap>)>>,
>;

#[cfg(unix)]
#[derive(Clone)]
pub struct XorgHost {
    host: paw_x11::dockapps::DockHost,
    events: async_channel::Receiver<paw_x11::dockapps::DockEvent>,
    /// Each one's last picture, as a bitmap to paint.
    pictures: Pictures,
}

impl Host {
    #[cfg(unix)]
    pub fn xorg(
        host: paw_x11::dockapps::DockHost,
        events: async_channel::Receiver<paw_x11::dockapps::DockEvent>,
    ) -> Self {
        Host::Xorg(XorgHost {
            host,
            events,
            pictures: Default::default(),
        })
    }

    fn dockapp(&self, icon: u32) -> Option<DockApp> {
        match self {
            Host::Ours(s) => s.dockapp(icon),
            #[cfg(unix)]
            Host::Xorg(x) => x.host.dockapp(icon),
        }
    }

    /// What `icon` shows, to paint with `paw_xserver::ui::paint`.
    fn scene(&self, icon: u32) -> Vec<Layer> {
        match self {
            Host::Ours(s) => s.scene(icon),
            #[cfg(unix)]
            Host::Xorg(x) => {
                let Some(frame) = x.host.frame(icon) else {
                    return Vec::new();
                };
                let mut pictures = x.pictures.lock().unwrap_or_else(|e| e.into_inner());
                let bitmap = match pictures.get(&icon) {
                    Some((serial, b)) if *serial == frame.serial => b.clone(),
                    _ => {
                        let b = std::sync::Arc::new(paw_xserver::draw::Bitmap {
                            // Apart from our server's ids.
                            id: 1 << 63 | frame.serial,
                            width: frame.width,
                            height: frame.height,
                            bgra: frame.bgra.clone(),
                        });
                        pictures.insert(icon, (frame.serial, b.clone()));
                        b
                    }
                };
                vec![Layer {
                    x: 0,
                    y: 0,
                    width: frame.width,
                    height: frame.height,
                    background: None,
                    ops: vec![paw_xserver::draw::Op::Image { x: 0, y: 0, bitmap }],
                    shape: None,
                }]
            }
        }
    }

    /// Where its picture is on the screen now (our server tells clients
    /// that ask; on Xorg it stays off screen).
    fn moved(&self, icon: u32, x: i32, y: i32) {
        match self {
            Host::Ours(s) => s.moved(icon, x, y),
            #[cfg(unix)]
            Host::Xorg(_) => {}
        }
    }

    fn resized(&self, icon: u32, width: u32, height: u32) {
        match self {
            Host::Ours(s) => s.resized(icon, width, height),
            #[cfg(unix)]
            Host::Xorg(x) => x.host.resize(icon, width, height),
        }
    }

    fn pointer(&self, icon: u32, what: Pointer, x: i32, y: i32, mods: u16) {
        match self {
            Host::Ours(s) => s.pointer(icon, what, x, y, mods),
            #[cfg(unix)]
            Host::Xorg(h) => {
                use paw_x11::dockapps::Pointer as P;
                let what = match what {
                    Pointer::Move => P::Move,
                    Pointer::Press(b) => P::Press(b),
                    Pointer::Release(b) => P::Release(b),
                    Pointer::Leave => P::Leave,
                };
                h.host.pointer(icon, what, x, y, mods)
            }
        }
    }

    fn kill_client(&self, icon: u32) {
        match self {
            Host::Ours(s) => {
                s.kill_client(icon);
            }
            #[cfg(unix)]
            Host::Xorg(x) => {
                x.host.kill_client(icon);
                x.pictures
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&icon);
            }
        }
    }
}

/// Starts a program for a widget.
fn spawn(command: &[String]) -> std::io::Result<Child> {
    let (program, args) = command
        .split_first()
        .ok_or_else(|| std::io::Error::other("no command"))?;
    let mut cmd = std::process::Command::new(program);
    // Our X server's DISPLAY, also where the shell itself is on another.
    paw_core::launch::widget_env(cmd.args(args));
    let child = crate::platform::start_kept(&mut cmd)?;
    // A part of the shell from now on, for the activity monitor.
    paw_core::activity::trust(child.id(), None);
    Ok(child)
}

impl Widgets {
    pub fn host(&self) -> Option<&Host> {
        self.host.as_ref()
    }

    fn save(&self) {
        if let Err(err) = self.file.save() {
            log::error!("widgets: {err:#}");
        }
    }

    fn is_up(&self, id: &str) -> bool {
        self.live.values().any(|(i, _)| i == id)
    }

    pub fn status(&self, id: &str) -> Status {
        if self.is_up(id) {
            return Status::Up;
        }
        let Some(widget) = self.widget(id) else {
            return Status::Off;
        };
        let run = self.runs.get(id);
        if run.is_some_and(|r| r.child.is_some()) {
            Status::Starting
        } else if run.is_some_and(|r| r.failures >= GIVE_UP) {
            Status::Failed
        } else if widget.autostart && !widget.command.is_empty() {
            Status::Waiting
        } else {
            Status::Off
        }
    }

    /// Every kept widget that should run, runs: started when it is not
    /// up, again after it ends (each time waiting longer if it keeps
    /// ending soon, giving up after a few).
    fn watch(&mut self, cx: &mut Context<Self>) {
        if self.host.is_none() {
            return;
        }
        let now = Instant::now();
        // Programs started to add a widget that ended without one.
        self.adding.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        let mut changed = false;
        // A widget in the dock starts as its entry there says.
        let state = self.state.read(cx);
        let wanted: Vec<(String, Vec<String>)> = self
            .file
            .widgets
            .iter()
            .filter(|w| w.autostart)
            .map(|w| {
                let command = match state.widget_pin(&w.id) {
                    Some((_, pin)) if !pin.command.is_empty() => {
                        std::iter::once(pin.command.clone())
                            .chain(pin.args.iter().cloned())
                            .collect()
                    }
                    _ => w.command.clone(),
                };
                (w.id.clone(), command)
            })
            .filter(|(_, command)| !command.is_empty())
            .collect();
        for (id, command) in wanted {
            if self.is_up(&id) {
                continue;
            }
            let run = self.runs.entry(id.clone()).or_default();
            if let Some(child) = &mut run.child {
                let ended = !matches!(child.try_wait(), Ok(None));
                let late = run.started.is_some_and(|t| now - t > COMING_UP);
                if !ended && !late {
                    continue;
                }
                if !ended {
                    // Runs, but shows nothing: leave it be, count it once.
                    log::warn!("widgets: {} runs but shows no dockapp", command.join(" "));
                    run.child = None;
                    run.failures = GIVE_UP;
                    changed = true;
                    continue;
                }
                run.child = None;
                if run.up.is_none_or(|up| now - up < QUICK) {
                    run.failures += 1;
                }
                run.next = Some(now + backoff(run.failures));
                changed = true;
                if run.failures >= GIVE_UP {
                    log::warn!(
                        "widgets: {} keeps ending; not started again",
                        command.join(" ")
                    );
                }
            }
            if run.failures >= GIVE_UP || run.next.is_some_and(|t| now < t) {
                continue;
            }
            run.up = None;
            run.started = Some(now);
            match spawn(&command) {
                Ok(child) => {
                    log::info!("widgets: started {}", command.join(" "));
                    run.child = Some(child);
                }
                Err(err) => {
                    log::warn!("widgets: cannot start {}: {err}", command.join(" "));
                    run.failures += 1;
                    run.next = Some(now + backoff(run.failures));
                }
            }
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    /// Starts a widget again now, after it failed or was off.
    pub fn retry(&mut self, id: &str, cx: &mut Context<Self>) {
        let run = self.runs.entry(id.to_string()).or_default();
        run.failures = 0;
        run.next = None;
        if let Some(w) = self.widget_mut(id) {
            w.autostart = true;
        }
        self.save();
        self.watch(cx);
    }

    /// Adds a widget: starts its program; it is kept once its dockapp
    /// comes up (on the left rail, last).
    pub fn add(&mut self, command: Vec<String>, cx: &mut Context<Self>) {
        match spawn(&command) {
            Ok(child) => {
                log::info!("widgets: adding {}", command.join(" "));
                self.adding.push(child);
            }
            Err(err) => log::warn!("widgets: cannot start {}: {err}", command.join(" ")),
        }
        cx.notify();
    }

    fn dockapp_event(&mut self, event: DockAppEvent, cx: &mut Context<Self>) {
        match event {
            DockAppEvent::Added(icon) => {
                let Some(app) = self.host().and_then(|s| s.dockapp(icon)) else {
                    return;
                };
                let id = self.adopt(&app);
                log::info!(
                    "widgets: {}.{} ({}x{}) is widget {id}",
                    app.instance,
                    app.class,
                    app.width,
                    app.height
                );
                if let Some(pid) = app.pid {
                    paw_core::activity::trust(pid, paw_x11::process::program(pid));
                }
                let run = self.runs.entry(id.clone()).or_default();
                run.up = Some(Instant::now());
                // Started to add it: now it is this widget's program.
                if let Some(pid) = app.pid
                    && let Some(i) = self.adding.iter().position(|c| c.id() == pid)
                {
                    run.child = Some(self.adding.remove(i));
                }
                self.live.insert(icon, (id, app));
            }
            DockAppEvent::Changed(icon) => {
                let app = self.host().and_then(|s| s.dockapp(icon));
                if let (Some((_, live)), Some(app)) = (self.live.get_mut(&icon), app) {
                    *live = app;
                }
            }
            DockAppEvent::Gone(icon) => {
                if let Some((id, _)) = self.live.remove(&icon) {
                    let now = Instant::now();
                    let run = self.runs.entry(id).or_default();
                    // Not ours (no child to see end): judged here.
                    if run.child.is_none() {
                        if run.up.is_none_or(|up| now - up < QUICK) {
                            run.failures += 1;
                        } else {
                            run.failures = 0;
                        }
                        run.next = Some(now + backoff(run.failures));
                    } else if run.up.is_some_and(|up| now - up >= QUICK) {
                        run.failures = 0;
                    }
                }
            }
        }
        cx.notify();
    }

    /// The widget a dockapp is: one kept already (same class and command,
    /// else same class) that is not up yet, else a new one.
    fn adopt(&mut self, app: &DockApp) -> String {
        let up: HashSet<&str> = self.live.values().map(|(id, _)| id.as_str()).collect();
        let same_class = |w: &&model::Widget| {
            w.instance == app.instance && w.class == app.class && !up.contains(w.id.as_str())
        };
        let found = self
            .file
            .widgets
            .iter()
            .filter(same_class)
            .find(|w| w.command == app.command)
            .or_else(|| self.file.widgets.iter().find(same_class))
            .map(|w| w.id.clone());
        let id = match found {
            Some(id) => id,
            None => {
                let id = new_id();
                self.file.widgets.push(model::Widget {
                    id: id.clone(),
                    instance: app.instance.clone(),
                    class: app.class.clone(),
                    command: Vec::new(),
                    display: None,
                    place: Place::default(),
                    cells: None,
                    zoom: None,
                    seen: None,
                    autostart: true,
                });
                self.file.renumber();
                id
            }
        };
        // What is known of it now, kept for the next time.
        if let Some(w) = self.widget_mut(&id) {
            if w.command.is_empty() && !app.command.is_empty() {
                w.command = app.command.clone();
            }
            w.seen = Some([app.width, app.height]);
            if let Some(h) = app.widget.as_ref().filter(|h| h.resizable)
                && w.cells.is_none()
            {
                w.cells = h.sizes.first().map(|&(c, r)| [c, r]);
            }
        }
        self.save();
        id
    }

    fn widget(&self, id: &str) -> Option<&model::Widget> {
        self.file.widgets.iter().find(|w| w.id == id)
    }

    fn widget_mut(&mut self, id: &str) -> Option<&mut model::Widget> {
        self.file.widgets.iter_mut().find(|w| w.id == id)
    }

    fn icon_of(&self, id: &str) -> Option<u32> {
        self.live
            .iter()
            .find(|(_, (i, _))| i == id)
            .map(|(&icon, _)| icon)
    }

    /// Forgets a widget and ends its program: cut off the server (Xlib
    /// programs end on it), and ended if it is ours or says which process
    /// on this machine it is.
    pub fn remove(&mut self, id: &str, cx: &mut Context<Self>) {
        log::info!("widgets: removing {id}");
        if self.is_docked(id) {
            let id = id.to_string();
            self.state.update(cx, |s, cx| s.unpin_widget(&id, cx));
        }
        // The ones after it on its rail stay where they are.
        if let Some(who) = self.file.widgets.iter().position(|w| w.id == id) {
            let size = self.size_of(id);
            self.file.lift(who, size);
        }
        self.file.widgets.retain(|w| w.id != id);
        self.file.renumber();
        self.save();
        let run = self.runs.remove(id);
        if let Some(icon) = self.icon_of(id)
            && let Some((_, app)) = self.live.remove(&icon)
        {
            if let Some(host) = self.host() {
                host.kill_client(icon);
            }
            let ours = run.as_ref().is_some_and(|r| r.child.is_some());
            if !ours
                && let Some(pid) = app.pid
                && app
                    .machine
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case(&hostname()))
            {
                kill_process(pid);
            }
        }
        if let Some(mut child) = run.and_then(|r| r.child) {
            let _ = child.kill();
            let _ = child.wait();
        }
        cx.notify();
    }

    /// A widget's tile on the desktop, as it is drawn now or was last.
    fn size_of(&self, id: &str) -> (f32, f32) {
        let app = self
            .icon_of(id)
            .and_then(|icon| self.live.get(&icon))
            .map(|l| &l.1);
        self.widget(id).map_or((CELL, CELL), |w| look(w, app).tile)
    }

    fn set_place(
        &mut self,
        id: &str,
        place: Place,
        display: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(who) = self.file.widgets.iter().position(|w| w.id == id) else {
            return;
        };
        // Out of the dock: its entry there goes.
        if self.file.widgets[who].place.in_dock() && !place.in_dock() {
            let id = id.to_string();
            self.state.update(cx, |s, cx| s.unpin_widget(&id, cx));
        }
        // Where it was, the others stay.
        let size = self.size_of(id);
        self.file.lift(who, size);
        self.file.widgets[who].display = display;
        match place {
            Place::Rail { .. } => self.file.put_on_rail(who, place, size),
            Place::Dock => {
                self.file.widgets[who].place = place;
                self.file.renumber();
            }
            Place::Free { .. } => {
                self.file.widgets[who].place = place;
                self.file.renumber();
            }
        }
        self.save();
    }

    /// Puts a widget in the dock at `index` among its entries (or moves it
    /// there): an entry like an app's, saying it is a widget and how it
    /// starts.
    pub fn put_in_dock(&mut self, id: &str, index: usize, cx: &mut Context<Self>) {
        let Some(widget) = self.widget(id) else {
            return;
        };
        let (name, command) = (title(widget), widget.command.clone());
        self.set_place(id, Place::Dock, None, cx);
        let id = id.to_string();
        self.state
            .update(cx, |s, cx| s.pin_widget_at(&id, &name, &command, index, cx));
        cx.notify();
    }

    /// The dock's entries and the widgets kept in the dock agree: an entry
    /// for each, none for widgets not kept (edited by hand, an older
    /// version).
    fn match_dock(&mut self, cx: &mut Context<Self>) {
        let pinned = self.state.read(cx).pinned_widgets();
        for id in &pinned {
            if self.widget(id).is_none() {
                let id = id.clone();
                self.state.update(cx, |s, cx| s.unpin_widget(&id, cx));
            }
        }
        let missing: Vec<String> = self
            .file
            .widgets
            .iter()
            .filter(|w| w.place.in_dock() && !pinned.contains(&w.id))
            .map(|w| w.id.clone())
            .collect();
        for id in missing {
            let last = self.state.read(cx).config.dock.pinned.len();
            self.put_in_dock(&id, last, cx);
        }
    }

    /// Takes a widget out of the dock onto the desktop: last on the left
    /// rail of the main display.
    pub fn move_to_desktop(&mut self, id: &str, cx: &mut Context<Self>) {
        self.set_place(id, Place::default(), None, cx);
        cx.notify();
    }

    pub fn is_docked(&self, id: &str) -> bool {
        self.widget(id).is_some_and(|w| w.place.in_dock())
    }

    /// Tells a widget's program where its window is now (screen, logical
    /// px) and, if it redraws at any size, the size it is drawn at.
    pub fn show_at(&self, id: &str, x: f32, y: f32, size: Option<(u32, u32)>) {
        let (Some(server), Some(icon)) = (self.host(), self.icon_of(id)) else {
            return;
        };
        server.moved(icon, x.round() as i32, y.round() as i32);
        if let (Some(size), Some((_, app))) = (size, self.live.get(&icon))
            && (app.width, app.height) != size
        {
            server.resized(icon, size.0, size.1);
        }
    }

    /// A button or the pointer on a widget's picture, in its window's
    /// pixels.
    pub fn pointer(&self, id: &str, what: Pointer, x: i32, y: i32, mods: u16) {
        if let (Some(server), Some(icon)) = (self.host(), self.icon_of(id)) {
            server.pointer(icon, what, x, y, mods);
        }
    }

    /// A widget's menu where it is small (the dock): items and what they do.
    pub fn small_menu(&self, id: &str) -> Vec<MenuItem> {
        let Some(widget) = self.widget(id) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        if !self.is_up(id) && !widget.command.is_empty() {
            items.push(MenuItem::command("Start Now", START));
            items.push(MenuItem::separator());
        }
        items.push(MenuItem::command("Open at Login", OPEN_AT_LOGIN).checked(widget.autostart));
        items.push(MenuItem::separator());
        items.push(MenuItem::command("Move to Desktop", TO_DESKTOP));
        items.push(MenuItem::command("Remove Widget", REMOVE));
        items
    }

    pub fn run_menu(&mut self, id: &str, command: u64, cx: &mut Context<Self>) {
        match command {
            OPEN_AT_LOGIN => self.toggle_autostart(id),
            REMOVE => self.remove(id, cx),
            START => self.retry(id, cx),
            TO_DESKTOP => self.move_to_desktop(id, cx),
            TO_DOCK => {
                let last = self.state.read(cx).config.dock.pinned.len();
                self.put_in_dock(id, last, cx)
            }
            _ => {}
        }
        cx.notify();
    }

    fn set_size(&mut self, id: &str, size: Size) {
        if let Some(w) = self.widget_mut(id) {
            match size {
                Size::Cells(c, r) => w.cells = Some([c, r]),
                Size::Zoom(k) => w.zoom = Some(k),
            }
        }
        self.save();
    }

    fn toggle_autostart(&mut self, id: &str) {
        if let Some(w) = self.widget_mut(id) {
            w.autostart = !w.autostart;
        }
        self.save();
    }

    /// The kept widgets: id, name, status (for Settings).
    pub fn kept(&self) -> Vec<(String, String, Status)> {
        self.file
            .widgets
            .iter()
            .map(|w| (w.id.clone(), title(w), self.status(&w.id)))
            .collect()
    }
}

/// A widget's name for people: ours by the catalog, others by their class.
pub fn title(widget: &model::Widget) -> String {
    model::BUILT_IN
        .iter()
        .find(|b| b.instance == widget.instance && b.class == widget.class)
        .map(|b| b.title.to_string())
        .unwrap_or_else(|| match widget.class.as_str() {
            "" | "DockApp" => widget.instance.clone(),
            class => class.to_string(),
        })
}

/// A widget's size: cells (it redraws at any size) or an enlargement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Size {
    Cells(u8, u8),
    Zoom(u8),
}

/// How a widget is drawn: its tile, and its picture inside.
#[derive(Clone, Copy, Debug)]
struct Look {
    tile: (f32, f32),
    /// Where the picture is in the tile, and how many times enlarged.
    inset: (f32, f32),
    scale: f32,
    /// The X window's own size (a widget that redraws: the tile's).
    window: (u32, u32),
    size: Size,
}

/// How a widget is drawn: by what its dockapp says when it is up, else
/// by what was seen of it last.
fn look(widget: &model::Widget, app: Option<&DockApp>) -> Look {
    let hints = app.and_then(|a| a.widget.as_ref());
    let resizable = match app {
        Some(_) => hints.is_some_and(|h| h.resizable),
        None => widget.cells.is_some(),
    };
    let natural = app
        .map(|a| (a.width, a.height))
        .or(widget.seen.map(|[w, h]| (w, h)))
        .unwrap_or((64, 64));
    if resizable {
        let sizes = hints.map(|h| h.sizes.as_slice()).unwrap_or(&[]);
        let (c, r) = widget
            .cells
            .map(|[c, r]| (c, r))
            .filter(|s| sizes.is_empty() || sizes.contains(s))
            .or_else(|| sizes.first().copied())
            .unwrap_or((
                (natural.0 as f32 / CELL).ceil().max(1.) as u8,
                (natural.1 as f32 / CELL).ceil().max(1.) as u8,
            ));
        let tile = (c as f32 * CELL, r as f32 * CELL);
        return Look {
            tile,
            inset: (0., 0.),
            scale: 1.,
            window: (tile.0 as u32, tile.1 as u32),
            size: Size::Cells(c, r),
        };
    }
    let k = widget.zoom.unwrap_or(1).clamp(1, 4);
    let s = k as f32;
    let frame = FRAME * s;
    Look {
        tile: (
            natural.0 as f32 * s + 2. * frame,
            natural.1 as f32 * s + 2. * frame,
        ),
        inset: (frame, frame),
        scale: s,
        window: natural,
        size: Size::Zoom(k),
    }
}

/// The sizes offered in a widget's menu.
fn sizes(app: &DockApp) -> Vec<Size> {
    match app.widget.as_ref().filter(|h| h.resizable) {
        Some(h) if !h.sizes.is_empty() => h.sizes.iter().map(|&(c, r)| Size::Cells(c, r)).collect(),
        Some(_) => [(1, 1), (2, 1), (2, 2), (4, 2), (4, 4)]
            .into_iter()
            .map(|(c, r)| Size::Cells(c, r))
            .collect(),
        None => (1..=3).map(Size::Zoom).collect(),
    }
}

fn size_label(size: Size) -> String {
    match size {
        Size::Cells(c, r) => format!("{c}×{r}"),
        Size::Zoom(1) => "Actual Size".into(),
        Size::Zoom(k) => format!("{k}×"),
    }
}

fn new_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    format!(
        "{:x}",
        nanos ^ ((N.fetch_add(1, Ordering::Relaxed) as u64) << 48)
    )
}

/// This machine's name, as X clients give it in WM_CLIENT_MACHINE.
fn hostname() -> String {
    #[cfg(windows)]
    return std::env::var("COMPUTERNAME").unwrap_or_default();
    #[cfg(not(windows))]
    return std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
}

fn kill_process(pid: u32) {
    if pid == 0 || pid == std::process::id() {
        return;
    }
    #[cfg(windows)]
    paw_win32::terminate_process(pid);
    #[cfg(not(windows))]
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status();
}

/// What the pointer carries while a widget is dragged.
#[derive(Clone)]
struct DraggedWidget {
    icon: u32,
    look: Look,
    argb: bool,
    plate: Hsla,
    rim: Hsla,
    host: Host,
    /// The desktop it is dragged on: GPUI paints a drag in every window
    /// that draws meanwhile (at that window's pointer), and the dock
    /// draws all the time; only here is it shown.
    source: gpui::WindowId,
}

/// The widget under the pointer while it is dragged: plate and picture,
/// lifted.
struct DragPicture {
    widget: DraggedWidget,
    painter: Painter,
}

impl Render for DragPicture {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let w = &self.widget;
        if window.window_handle().window_id() != w.source {
            return div();
        }
        let look = w.look;
        let layers = w.host.scene(w.icon);
        let factor = (look.scale * window.scale_factor()).round().max(1.) as u32;
        let images = self.painter.prepare(&layers, factor, window);
        let argb = w.argb;
        div()
            .w(px(look.tile.0))
            .h(px(look.tile.1))
            .rounded(px(radius(look.tile)))
            .bg(w.plate)
            .border_1()
            .border_color(w.rim)
            .shadow(vec![BoxShadow {
                color: hsla(0., 0., 0., 0.35),
                offset: point(px(0.), px(10.)),
                blur_radius: px(28.),
                spread_radius: px(0.),
                inset: false,
            }])
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds: Bounds<Pixels>, (), window, cx| {
                        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                            paw_xserver::ui::paint(
                                &layers, &images, argb, bounds, look.scale, window, cx,
                            )
                        });
                    },
                )
                .absolute()
                .left(px(look.inset.0))
                .top(px(look.inset.1))
                .w(px(look.window.0 as f32 * look.scale))
                .h(px(look.window.1 as f32 * look.scale)),
            )
    }
}

/// On a dark desktop, dim a colour: lower its brightness and take almost
/// all the colour out. Pulling it toward grey lifts the dark parts and
/// looks washed out.
fn darken(mut color: Hsla, fade: f32) -> Hsla {
    color.l *= 1. - paw_xserver::ui::FADE_AMOUNT * fade;
    color.s *= paw_xserver::ui::dark_saturation(fade);
    color
}

/// A widget's plate (when it asks for none) and rim, light or dark.
fn plates(dark: bool) -> (Hsla, Hsla) {
    if dark {
        (
            theme::glass(hsla(0., 0., 0.12, 0.72)),
            hsla(0., 0., 1., 0.12),
        )
    } else {
        (theme::glass(hsla(0., 0., 1., 0.72)), hsla(0., 0., 1., 0.55))
    }
}

fn is_dark(window: &Window) -> bool {
    matches!(
        theme::appearance(window),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// A widget drawn small, in a square: in the dock, under the pointer.
pub struct SmallTile {
    pub element: AnyElement,
    /// Where its window's picture is in the square, and how much it is
    /// scaled (none: not up).
    pub picture: Option<((f32, f32), f32)>,
    pub takes_clicks: bool,
    /// The size its window gets there, if it redraws at any size.
    pub window: Option<(u32, u32)>,
}

/// The size a widget that redraws takes when small: 1×1 if it can, else
/// its smallest.
fn small_cells(sizes: &[(u8, u8)]) -> (u8, u8) {
    if sizes.is_empty() || sizes.contains(&(1, 1)) {
        return (1, 1);
    }
    sizes
        .iter()
        .copied()
        .min_by_key(|&(c, r)| (c.max(r), c as u16 * r as u16))
        .unwrap_or((1, 1))
}

/// Widget `id` as a `side`-wide square tile: its live picture on its
/// plate, or (not up) its initial.
pub fn small_tile(
    widgets: &Widgets,
    id: &str,
    side: f32,
    painter: &mut Painter,
    window: &mut Window,
) -> Option<SmallTile> {
    let widget = widgets.widget(id)?;
    let dark = is_dark(window);
    let (default_plate, rim) = plates(dark);
    let base = div()
        .relative()
        .size(px(side))
        .rounded(px(side * 0.225))
        .border_1()
        .border_color(rim);
    let live = widgets
        .icon_of(id)
        .and_then(|icon| Some((icon, &widgets.live.get(&icon)?.1)));
    let (Some(server), Some((icon, app))) = (widgets.host(), live) else {
        let letter = title(widget)
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default();
        let ink = if dark {
            hsla(0., 0., 1., 0.85)
        } else {
            hsla(0., 0., 0., 0.75)
        };
        return Some(SmallTile {
            element: base
                .bg(default_plate)
                .opacity(0.6)
                .flex()
                .items_center()
                .justify_center()
                .text_color(ink)
                .text_size(px(side * 0.45))
                .child(letter)
                .into_any_element(),
            picture: None,
            takes_clicks: false,
            window: None,
        });
    };
    let resizable = app.widget.as_ref().filter(|h| h.resizable);
    let size = match resizable {
        Some(h) => {
            let (c, r) = small_cells(&h.sizes);
            (c as u32 * CELL as u32, r as u32 * CELL as u32)
        }
        None => (app.width, app.height),
    };
    // Old pictures keep a frame of the plate around them.
    let room = if resizable.is_some() {
        side
    } else {
        side * 0.84
    };
    let scale = room / size.0.max(size.1).max(1) as f32;
    let inset = (
        (side - size.0 as f32 * scale) / 2.,
        (side - size.1 as f32 * scale) / 2.,
    );
    let layers = server.scene(icon);
    let factor = (scale * window.scale_factor()).round().max(1.) as u32;
    let images = painter.prepare(&layers, factor, window);
    let argb = app.argb;
    let plate = app
        .widget
        .as_ref()
        .and_then(|h| h.plate)
        .map(|c| gpui::rgba(c.rotate_left(8)).into())
        .unwrap_or(default_plate);
    let picture = canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, (), window, cx| {
            window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                paw_xserver::ui::paint(&layers, &images, argb, bounds, scale, window, cx)
            });
        },
    )
    .absolute()
    .left(px(inset.0 - 1.))
    .top(px(inset.1 - 1.))
    .w(px(size.0 as f32 * scale))
    .h(px(size.1 as f32 * scale));
    Some(SmallTile {
        element: base.bg(plate).child(picture).into_any_element(),
        picture: Some((inset, scale)),
        takes_clicks: app.takes_clicks,
        window: resizable.map(|_| size),
    })
}

fn radius(tile: (f32, f32)) -> f32 {
    (tile.0.min(tile.1) * 0.2).clamp(10., 28.)
}

/// One desktop's widgets: those of its display.
pub struct WidgetsView {
    files: crate::desktop_files::Grid,
    widgets: Entity<Widgets>,
    state: Entity<ShellState>,
    monitor: Option<String>,
    primary: bool,
    painters: HashMap<u32, Painter>,
    /// Where the pointer took hold of a widget (in it), for the drag.
    grip: Option<(u32, Point<Pixels>)>,
    /// A left press on the picture of a widget whose app takes clicks,
    /// held back: a click for the app if let go where it is, nothing for
    /// it if the widget is dragged instead (icon, where, modifiers).
    press: Option<(u32, (i32, i32), u16)>,
    /// A press given to the app as it is (Alt held): its release goes
    /// there too.
    direct: Option<u32>,
    /// A widget being dragged: where it would be now.
    dragged: Option<(u32, Rect)>,
    /// The menu open for a widget.
    menu: Option<menu::MenuHandle>,
    /// Windows on the screen (0 to 1): widgets recede so as not to catch
    /// the eye. A light theme washes them toward grey; a dark theme
    /// darkens them. With every window minimized they show fully.
    windows_shown: bool,
    fade: f32,
    fade_at: Option<Instant>,
    /// The last window just went: whether it stays gone is seen later.
    emptied: Option<gpui::Task<()>>,
}

/// How long widgets take to fade or come back.
const FADE_TIME: f32 = 0.35;
/// How long the screen is without windows before widgets come forward. A
/// stage manager switching scenes minimizes one before it shows the next.
const EMPTY_GRACE: std::time::Duration = std::time::Duration::from_millis(800);

impl WidgetsView {
    pub fn new(
        widgets: Entity<Widgets>,
        state: Entity<ShellState>,
        primary: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&widgets, |_, _, cx| cx.notify()).detach();
        // A widget dragged out of the dock: where it would land here.
        let drags = crate::drag::drags(cx);
        cx.observe(&drags, |_, _, cx| cx.notify()).detach();
        cx.observe(&state, |view, state, cx| {
            let shown = state.read(cx).windows_shown();
            if shown || !view.windows_shown {
                view.emptied = None;
            }
            if shown && !view.windows_shown {
                view.windows_shown = true;
                cx.notify();
            } else if !shown && view.windows_shown && view.emptied.is_none() {
                view.emptied = Some(cx.spawn(async move |view, cx| {
                    cx.background_executor().timer(EMPTY_GRACE).await;
                    let _ = view.update(cx, |view, cx| {
                        if !view.state.read(cx).windows_shown() {
                            view.windows_shown = false;
                            cx.notify();
                        }
                    });
                }));
            }
        })
        .detach();
        let windows_shown = state.read(cx).windows_shown();
        WidgetsView {
            widgets,
            state,
            monitor: None,
            files: Default::default(),
            primary,
            painters: HashMap::new(),
            grip: None,
            press: None,
            direct: None,
            dragged: None,
            menu: None,
            windows_shown,
            fade: if windows_shown { 1. } else { 0. },
            fade_at: None,
            emptied: None,
        }
    }

    /// The desktop is on the display `monitor` now. The main one also keeps
    /// the list of those there are.
    pub fn follow_monitor(&mut self, monitor: Option<String>, cx: &mut Context<Self>) {
        if self.primary {
            let all = crate::platform::monitors().into_iter();
            let all = all.filter_map(|m| crate::platform::monitor_name(m.id));
            let all: HashSet<String> = all.collect();
            if self.widgets.read(cx).monitors != all {
                self.widgets.update(cx, |w, cx| {
                    w.monitors = all;
                    cx.notify();
                });
            }
        }
        if self.monitor != monitor {
            self.monitor = monitor;
            cx.notify();
        }
    }

    /// Whether this desktop shows a widget: on its display, or on the main
    /// one when its display is gone.
    fn shows(&self, widget: &model::Widget, monitors: &HashSet<String>) -> bool {
        match &widget.display {
            Some(d) if monitors.contains(d) => self.monitor.as_ref() == Some(d),
            _ => self.primary,
        }
    }

    fn open_menu(&mut self, id: &str, at: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let widgets = self.widgets.read(cx);
        let Some(widget) = widgets.widget(id) else {
            return;
        };
        let app = widgets
            .icon_of(id)
            .and_then(|icon| widgets.live.get(&icon))
            .map(|l| &l.1);
        let mut items: Vec<MenuItem> = Vec::new();
        let offered = app.map(sizes).unwrap_or_default();
        if let Some(app) = app {
            let now = look(widget, Some(app)).size;
            items.extend(
                offered.iter().enumerate().map(|(i, &s)| {
                    MenuItem::command(size_label(s), i as u64 + 1).checked(s == now)
                }),
            );
            items.push(MenuItem::separator());
        } else if !widget.command.is_empty() {
            items.push(MenuItem::command("Start Now", START));
            items.push(MenuItem::separator());
        }
        items.push(MenuItem::command("Open at Login", OPEN_AT_LOGIN).checked(widget.autostart));
        items.push(MenuItem::separator());
        items.push(MenuItem::command("Move to Dock", TO_DOCK));
        items.push(MenuItem::command("Remove Widget", REMOVE));
        let id = id.to_string();
        let entity = self.widgets.clone();
        let origin = window.bounds().origin;
        if let Some(menu) = self.menu.take() {
            menu.close(cx);
        }
        self.menu = Some(menu::open(
            items,
            Placement::Below(origin + at),
            move |command, cx| {
                entity.update(cx, |w, cx| {
                    match command {
                        OPEN_AT_LOGIN | REMOVE | START | TO_DESKTOP | TO_DOCK => {
                            w.run_menu(&id, command, cx)
                        }
                        n => {
                            if let Some(&s) = offered.get(n as usize - 1) {
                                w.set_size(&id, s);
                            }
                        }
                    }
                    cx.notify();
                });
            },
            |_| {},
            cx,
        ));
    }
}

const OPEN_AT_LOGIN: u64 = 100;
const REMOVE: u64 = 101;
const START: u64 = 102;
const TO_DESKTOP: u64 = 103;
const TO_DOCK: u64 = 104;

/// X modifier state from GPUI's.
fn x_mods(m: &Modifiers) -> u16 {
    (m.shift as u16)
        | ((m.control as u16) << 2)
        | ((m.alt as u16) << 3)
        | ((m.platform as u16) << 6)
}

/// One of this desktop's widgets: up (its dockapp's window shown), or
/// kept in its place while it starts.
struct Item<'a> {
    id: &'a str,
    icon: Option<u32>,
    place: Place,
    look: Look,
    app: Option<&'a DockApp>,
}

/// What the desktop shows of one widget this frame.
struct Shown {
    id: String,
    icon: Option<u32>,
    rect: Rect,
    look: Look,
    argb: bool,
    takes_clicks: bool,
    plate: Hsla,
}

/// The area widgets are laid out in: the window below the menu bar.
fn widget_area(window: &Window, cx: &App) -> Rect {
    let viewport = window.viewport_size();
    let bar = cx
        .try_global::<crate::notify::MenuBarHeight>()
        .map_or(28., |h| h.0);
    Rect {
        x: 0.,
        y: bar,
        w: f32::from(viewport.width),
        h: (f32::from(viewport.height) - bar).max(1.),
    }
}

impl WidgetsView {
    /// A widget of the dock dragged over this desktop (not over the dock,
    /// nor its Trash): its id and the pointer, window coordinates.
    fn dragged_from_dock(&self, window: &Window, cx: &mut App) -> Option<(String, (f32, f32))> {
        let drag = crate::drag::drags(cx).read(cx).current.clone()?;
        self.out_of_dock(&drag, window, cx)
    }

    fn out_of_dock(
        &self,
        drag: &crate::drag::Drag,
        window: &Window,
        cx: &App,
    ) -> Option<(String, (f32, f32))> {
        let crate::drag::Payload::Widget { id } = &drag.payload else {
            return None;
        };
        let bounds = window.bounds();
        let here = !drag.over_target && drag.hint.is_none() && bounds.contains(&drag.at);
        if !here || !self.widgets.read(cx).is_docked(id) {
            return None;
        }
        let at = drag.at - bounds.origin;
        Some((id.clone(), (f32::from(at.x), f32::from(at.y))))
    }

    /// A widget of the dock let go over this desktop: it lands where its
    /// outline showed.
    fn take_from_dock(&mut self, area: Rect, window: &Window, cx: &mut Context<Self>) {
        let drags = crate::drag::drags(cx);
        let Some(drag) = drags.read(cx).dropped.clone() else {
            return;
        };
        let Some((id, (x, y))) = self.out_of_dock(&drag, window, cx) else {
            return;
        };
        drags.update(cx, |d, _| d.dropped = None);
        let place = {
            let widgets = self.widgets.read(cx);
            let Some(widget) = widgets.widget(&id) else {
                return;
            };
            let app = widgets
                .icon_of(&id)
                .and_then(|icon| widgets.live.get(&icon))
                .map(|l| &l.1);
            let tile = look(widget, app).tile;
            let at = Rect {
                x: x - tile.0 / 2.,
                y: y - tile.1 / 2.,
                w: tile.0,
                h: tile.1,
            };
            let mine = self.mine(widgets);
            model::drop_place(area, at, &others(area, &mine, u32::MAX))
        };
        let monitor = self.monitor.clone();
        self.widgets.update(cx, |w, cx| {
            w.set_place(&id, place, monitor, cx);
            cx.notify();
        });
    }

    /// Lights the dock's Trash, or not.
    fn light_trash(&self, lit: bool, cx: &mut Context<Self>) {
        if self.state.read(cx).trash_lit != lit {
            self.state.update(cx, |state, cx| {
                state.trash_lit = lit;
                cx.notify();
            });
        }
    }

    /// This desktop's widgets, in the order they are kept: those up, and
    /// those that should be and are not (a placeholder keeps their place).
    fn mine<'a>(&self, widgets: &'a Widgets) -> Vec<Item<'a>> {
        let up: HashMap<&str, (u32, &DockApp)> = widgets
            .live
            .iter()
            .map(|(&icon, (id, app))| (id.as_str(), (icon, app)))
            .collect();
        widgets
            .file
            .widgets
            .iter()
            .filter(|w| !w.place.in_dock() && self.shows(w, &widgets.monitors))
            .filter_map(|w| {
                let live = up.get(w.id.as_str()).copied();
                if live.is_none() && widgets.status(&w.id) == Status::Off {
                    return None;
                }
                let app = live.map(|l| l.1);
                Some(Item {
                    id: &w.id,
                    icon: live.map(|l| l.0),
                    place: w.place,
                    look: look(w, app),
                    app,
                })
            })
            .collect()
    }
}

/// Where the others are while `except` is not among them (the ones after
/// it on its rail staying where they are).
fn others(area: Rect, mine: &[Item], except: u32) -> Vec<(Place, Rect)> {
    let mut places: Vec<Place> = mine.iter().map(|m| m.place).collect();
    let gone = mine.iter().position(|m| m.icon == Some(except));
    if let Some(who) = gone {
        model::lift_from_rail(&mut places, who, mine[who].look.tile);
    }
    let items: Vec<(Place, (f32, f32))> = mine
        .iter()
        .zip(places)
        .enumerate()
        .filter(|(i, _)| Some(*i) != gone)
        .map(|(_, (m, p))| (p, m.look.tile))
        .collect();
    let rects = model::layout(area, &items);
    items.iter().map(|i| i.0).zip(rects).collect()
}

impl Render for WidgetsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let area = widget_area(window, cx);
        let dark = is_dark(window);
        let (default_plate, rim) = plates(dark);
        // Receded while windows are on the screen, eased.
        let target = if self.windows_shown { 1. } else { 0. };
        let now = Instant::now();
        let step = self
            .fade_at
            .map_or(0., |t| (now - t).as_secs_f32() / FADE_TIME);
        self.fade = if self.fade < target {
            (self.fade + step).min(target)
        } else {
            (self.fade - step).max(target)
        };
        self.fade_at = (self.fade != target).then_some(now);
        if self.fade != target {
            window.request_animation_frame();
        }
        let fade = self.fade * self.fade * (3. - 2. * self.fade);
        self.take_from_dock(area, window, cx);
        // A desktop drag that ended without a drop: the dock forgets it.
        if !cx.has_active_drag() {
            let stale = crate::drag::drags(cx)
                .read(cx)
                .current
                .as_ref()
                .is_some_and(|d| {
                    matches!(&d.payload, crate::drag::Payload::Widget { id }
                    if !self.widgets.read(cx).is_docked(id))
                });
            if stale {
                self.dragged = None;
                crate::drag::cancel(cx);
            }
        }
        let from_dock = self.dragged_from_dock(window, cx);
        let drag_over_dock = crate::drag::drags(cx)
            .read(cx)
            .current
            .as_ref()
            .is_some_and(|d| d.over_target);

        let widgets = self.widgets.read(cx);
        let Some(server) = widgets.host().cloned() else {
            return div().id("widgets");
        };
        let mut mine = self.mine(widgets);
        // Out of the dock and over this desktop: where it would land.
        let mut dragged = self.dragged;
        if let Some((id, at)) = &from_dock
            && let Some(widget) = widgets.widget(id)
            && let Some(icon) = widgets.icon_of(id)
        {
            let app = widgets.live.get(&icon).map(|l| &l.1);
            let look = look(widget, app);
            mine.push(Item {
                id: &widget.id,
                icon: Some(icon),
                place: Place::Free { x: 0.5, y: 0.5 },
                look,
                app,
            });
            dragged = Some((
                icon,
                Rect {
                    x: at.0 - look.tile.0 / 2.,
                    y: at.1 - look.tile.1 / 2.,
                    w: look.tile.0,
                    h: look.tile.1,
                },
            ));
        }
        // Over the dock: it goes there, the others close up.
        if let Some((icon, _)) = self.dragged.filter(|_| drag_over_dock) {
            mine.retain(|m| m.icon != Some(icon));
            dragged = None;
        }
        // While one is dragged, it is shown where it would land, as it
        // would be kept there: the others stay, or make room.
        if let Some((dragged, at)) = dragged
            && let Some(who) = mine.iter().position(|m| m.icon == Some(dragged))
        {
            let place = model::drop_place(area, at, &others(area, &mine, dragged));
            let size = mine[who].look.tile;
            let mut places: Vec<Place> = mine.iter().map(|m| m.place).collect();
            model::lift_from_rail(&mut places, who, size);
            model::insert_on_rail(&mut places, who, place, size);
            for (m, p) in mine.iter_mut().zip(places) {
                m.place = p;
            }
        }
        let rects = model::layout(
            area,
            &mine
                .iter()
                .map(|m| (m.place, m.look.tile))
                .collect::<Vec<_>>(),
        );
        let shown: Vec<Shown> = mine
            .iter()
            .zip(rects)
            .map(|(m, rect)| Shown {
                id: m.id.to_string(),
                icon: m.icon,
                rect,
                look: m.look,
                argb: m.app.is_some_and(|a| a.argb),
                takes_clicks: m.app.is_some_and(|a| a.takes_clicks),
                plate: m
                    .app
                    .and_then(|a| a.widget.as_ref())
                    .and_then(|h| h.plate)
                    .map(|c| gpui::rgba(c.rotate_left(8)).into())
                    .unwrap_or(default_plate),
            })
            .collect();
        // The X clients hear where their windows are, and the ones that
        // redraw at any size their size.
        let origin = window.bounds().origin;
        for (s, m) in shown.iter().zip(&mine) {
            let (Some(icon), Some(app)) = (s.icon, m.app) else {
                continue;
            };
            // Still the dock's until let go.
            if from_dock.is_some() && dragged.is_some_and(|d| d.0 == icon) {
                continue;
            }
            let at = origin + point(px(s.rect.x + s.look.inset.0), px(s.rect.y + s.look.inset.1));
            server.moved(icon, f32::from(at.x) as i32, f32::from(at.y) as i32);
            if app.widget.as_ref().is_some_and(|h| h.resizable)
                && (app.width, app.height) != s.look.window
            {
                server.resized(icon, s.look.window.0, s.look.window.1);
            }
        }
        let titles: HashMap<String, (String, Status)> = shown
            .iter()
            .filter(|s| s.icon.is_none())
            .filter_map(|s| {
                let w = widgets.widget(&s.id)?;
                Some((s.id.clone(), (title(w), widgets.status(&s.id))))
            })
            .collect();

        let device = window.scale_factor();
        let ids: HashSet<u32> = shown.iter().filter_map(|s| s.icon).collect();
        self.painters.retain(|icon, _| ids.contains(icon));
        let ink = if dark {
            hsla(0., 0., 1., 0.85)
        } else {
            hsla(0., 0., 0., 0.75)
        };
        let mut layer = div().id("widgets").absolute().top_0().left_0().size_full();
        if self.primary {
            let occupied = shown.iter().map(|s| s.rect).collect::<Vec<_>>();
            layer = layer.child(self.files.layer(area, &occupied, &self.state, window, cx));
        }
        for s in shown {
            let r = radius(s.look.tile);
            let Some(icon) = s.icon else {
                // Kept, not up: its name and how it is doing, in its place.
                let (name, status) = titles
                    .get(&s.id)
                    .cloned()
                    .unwrap_or((String::new(), Status::Waiting));
                let label = match status {
                    Status::Starting | Status::Up => "Starting…",
                    Status::Waiting => "Not running",
                    Status::Failed | Status::Off => "Not running · click to start",
                };
                let (retry, menu_id) = (s.id.clone(), s.id.clone());
                layer = layer.child(
                    div()
                        .id(gpui::ElementId::Name(format!("widget-{}", s.id).into()))
                        .absolute()
                        .left(px(s.rect.x))
                        .top(px(s.rect.y))
                        .w(px(s.look.tile.0))
                        .h(px(s.look.tile.1))
                        .rounded(px(r))
                        .bg(if dark {
                            darken(default_plate, fade)
                        } else {
                            default_plate
                        })
                        .border_1()
                        .border_color(rim)
                        .opacity(if dark { 0.8 } else { 0.8 * (1. - 0.5 * fade) })
                        .flex()
                        .flex_col()
                        .justify_center()
                        .items_center()
                        .gap_1()
                        .p_2()
                        .text_color(if dark { darken(ink, fade) } else { ink })
                        .text_size(px(11.))
                        .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(name))
                        .child(
                            div()
                                .text_size(px(10.))
                                .opacity(0.7)
                                .text_center()
                                .child(label),
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.widgets.update(cx, |w, cx| w.retry(&retry, cx));
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |view, e: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                view.open_menu(&menu_id, e.position, window, cx);
                            }),
                        ),
                );
                continue;
            };
            let tile = div()
                .id(("widget", icon as u64))
                .absolute()
                .left(px(s.rect.x))
                .top(px(s.rect.y))
                .w(px(s.look.tile.0))
                .h(px(s.look.tile.1))
                .rounded(px(r));
            if dragged.is_some_and(|d| d.0 == icon) {
                // Where it will land: an empty outline.
                layer = layer.child(
                    tile.border_2()
                        .border_color(hsla(0., 0., 1., 0.7))
                        .bg(hsla(0., 0., 1., 0.14)),
                );
                continue;
            }
            let layers = server.scene(icon);
            let factor = (s.look.scale * device).round().max(1.) as u32;
            let keep = if dark {
                paw_xserver::ui::dark_saturation(fade)
            } else {
                1.
            };
            let images = self
                .painters
                .entry(icon)
                .or_default()
                .prepare_kept(&layers, factor, keep, window);
            let (look, argb, rect) = (s.look, s.argb, s.rect);
            let picture_size = size(
                px(look.window.0 as f32 * look.scale),
                px(look.window.1 as f32 * look.scale),
            );
            let picture = canvas(
                |_, _, _| (),
                move |bounds: Bounds<Pixels>, (), window, cx| {
                    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                        paw_xserver::ui::paint_faded(
                            &layers, &images, argb, bounds, look.scale, fade, dark, window, cx,
                        )
                    });
                },
            )
            .absolute()
            .left(px(look.inset.0))
            .top(px(look.inset.1))
            .w(picture_size.width)
            .h(picture_size.height);

            // Pointer positions in the X window.
            let inside = move |p: Point<Pixels>| -> (i32, i32) {
                let x = (f32::from(p.x) - rect.x - look.inset.0) / look.scale;
                let y = (f32::from(p.y) - rect.y - look.inset.1) / look.scale;
                (x.floor() as i32, y.floor() as i32)
            };
            let over = move |p: Point<Pixels>| {
                let (x, y) = inside(p);
                x >= 0 && y >= 0 && (x as u32) < look.window.0 && (y as u32) < look.window.1
            };

            // Left and middle clicks on the picture are the app's when it
            // takes them; a left press dragged moves the widget instead
            // (the app never hears of it), unless Alt is held: then it is
            // the app's, as it is (sliders and the like). The right button
            // is always the shell's: the widget's menu.
            let mut hit = div()
                .id(("widget-app", icon as u64))
                .absolute()
                .left(px(look.inset.0))
                .top(px(look.inset.1))
                .w(picture_size.width)
                .h(picture_size.height);
            if s.takes_clicks {
                let (down, up, up_out) = (server.clone(), server.clone(), server.clone());
                hit = hit
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, e: &MouseDownEvent, _, cx| {
                            let (x, y) = inside(e.position);
                            let mods = x_mods(&e.modifiers);
                            if e.modifiers.alt {
                                down.pointer(icon, Pointer::Press(1), x, y, mods);
                                view.direct = Some(icon);
                                cx.stop_propagation();
                            } else {
                                // On to the tile: held, or dragged.
                                view.press = Some((icon, (x, y), mods));
                            }
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |view, e: &MouseUpEvent, _, cx| {
                            let (x, y) = inside(e.position);
                            let mods = x_mods(&e.modifiers);
                            if view.direct == Some(icon) {
                                view.direct = None;
                                up.pointer(icon, Pointer::Release(1), x, y, mods);
                            } else if let Some((i, at, held)) = view.press.take()
                                && i == icon
                                && !cx.has_active_drag()
                            {
                                up.pointer(icon, Pointer::Press(1), at.0, at.1, held);
                                up.pointer(icon, Pointer::Release(1), x, y, mods);
                            }
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(move |view, e: &MouseUpEvent, _, _| {
                            // Every other tile hears of a release outside it.
                            if view.press.is_some_and(|p| p.0 == icon) {
                                view.press = None;
                            }
                            if view.direct == Some(icon) {
                                view.direct = None;
                                let (x, y) = inside(e.position);
                                up_out.pointer(
                                    icon,
                                    Pointer::Release(1),
                                    x,
                                    y,
                                    x_mods(&e.modifiers),
                                );
                            }
                        }),
                    );
                let down = server.clone();
                let up = server.clone();
                let up_out = server.clone();
                hit = hit
                    .on_mouse_down(MouseButton::Middle, move |e: &MouseDownEvent, _, cx| {
                        let (x, y) = inside(e.position);
                        down.pointer(icon, Pointer::Press(2), x, y, x_mods(&e.modifiers));
                        cx.stop_propagation();
                    })
                    .on_mouse_up(MouseButton::Middle, move |e: &MouseUpEvent, _, _| {
                        let (x, y) = inside(e.position);
                        up.pointer(icon, Pointer::Release(2), x, y, x_mods(&e.modifiers));
                    })
                    .on_mouse_up_out(MouseButton::Middle, move |e: &MouseUpEvent, _, _| {
                        let (x, y) = inside(e.position);
                        up_out.pointer(icon, Pointer::Release(2), x, y, x_mods(&e.modifiers));
                    });
            }
            let menu_id = s.id.clone();
            let moving = server.clone();
            let scrolling = server.clone();
            let leaving = server.clone();
            let dragged = DraggedWidget {
                icon,
                look,
                argb,
                plate: s.plate,
                rim,
                host: server.clone(),
                source: window.window_handle().window_id(),
            };
            let tile = tile
                .bg(if dark { darken(s.plate, fade) } else { s.plate })
                .border_1()
                .border_color(rim)
                .opacity(if dark { 1. } else { 1. - 0.5 * fade })
                .shadow(vec![BoxShadow {
                    color: hsla(0., 0., 0., if dark { 0.4 } else { 0.18 }),
                    offset: point(px(0.), px(3.)),
                    blur_radius: px(12.),
                    spread_radius: px(0.),
                    inset: false,
                }])
                .child(picture)
                .child(hit)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, e: &MouseDownEvent, _, _| {
                        view.grip = Some((icon, e.position - point(px(rect.x), px(rect.y))));
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |view, e: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        view.open_menu(&menu_id, e.position, window, cx);
                    }),
                )
                .on_mouse_move(move |e: &MouseMoveEvent, _, _| {
                    if over(e.position) {
                        let (x, y) = inside(e.position);
                        moving.pointer(icon, Pointer::Move, x, y, x_mods(&e.modifiers));
                    }
                })
                .on_scroll(move |e: &ScrollEvent, _, _| {
                    let dy = f32::from(e.delta.pixel_delta(px(16.)).y);
                    if dy != 0. && over(e.position) {
                        let (x, y) = inside(e.position);
                        let b = if dy > 0. { 4 } else { 5 };
                        scrolling.pointer(icon, Pointer::Press(b), x, y, x_mods(&e.modifiers));
                        scrolling.pointer(icon, Pointer::Release(b), x, y, x_mods(&e.modifiers));
                    }
                })
                .on_hover(move |hovered: &bool, _, _| {
                    if !*hovered {
                        leaving.pointer(icon, Pointer::Leave, 0, 0, 0);
                    }
                })
                .on_drag(dragged, |dragged, _, _, cx| {
                    cx.new(|_| DragPicture {
                        widget: dragged.clone(),
                        painter: Painter::default(),
                    })
                });
            layer = layer.child(tile);
        }

        layer
            .on_drag_move::<DraggedWidget>(cx.listener(
                |view, e: &gpui::DragMoveEvent<DraggedWidget>, window, cx| {
                    let d = e.drag(cx);
                    let (icon, tile) = (d.icon, d.look.tile);
                    // Dragged: the held press is nobody's.
                    view.press = None;
                    let grip = view
                        .grip
                        .filter(|g| g.0 == icon)
                        .map_or(point(px(tile.0 / 2.), px(tile.1 / 2.)), |g| g.1);
                    let at = e.event.position - grip;
                    view.dragged = Some((
                        icon,
                        Rect {
                            x: f32::from(at.x),
                            y: f32::from(at.y),
                            w: tile.0,
                            h: tile.1,
                        },
                    ));
                    let screen = window.bounds().origin + e.event.position;
                    view.light_trash(crate::dock::over_trash(screen), cx);
                    // The dock hears of it: room opens there when over it.
                    if let Some(id) = view.widgets.read(cx).live.get(&icon).map(|l| l.0.clone()) {
                        crate::drag::hover(crate::drag::Payload::Widget { id }, screen, cx);
                    }
                    cx.notify();
                },
            ))
            .on_drop(cx.listener(|view, d: &DraggedWidget, window, cx| {
                view.light_trash(false, cx);
                let icon = d.icon;
                let dropped = view.dragged.take().filter(|x| x.0 == icon);
                view.grip = None;
                view.press = None;
                cx.notify();
                let Some(id) = view.widgets.read(cx).live.get(&icon).map(|l| l.0.clone()) else {
                    return;
                };
                let screen = window.bounds().origin + window.mouse_position();
                if crate::dock::over_trash(screen) {
                    crate::drag::cancel(cx);
                    view.widgets.update(cx, |w, cx| w.remove(&id, cx));
                    return;
                }
                // Over the dock: the dock takes it.
                let over_dock = crate::drag::drags(cx)
                    .read(cx)
                    .current
                    .as_ref()
                    .is_some_and(|d| d.over_target);
                if over_dock {
                    crate::drag::finish(cx);
                    return;
                }
                crate::drag::cancel(cx);
                let Some((_, at)) = dropped else {
                    return;
                };
                let area = widget_area(window, cx);
                let place = {
                    let widgets = view.widgets.read(cx);
                    let mine = view.mine(widgets);
                    model::drop_place(area, at, &others(area, &mine, icon))
                };
                let monitor = view.monitor.clone();
                view.widgets.update(cx, |w, cx| {
                    w.set_place(&id, place, monitor, cx);
                    cx.notify();
                });
            }))
    }
}
