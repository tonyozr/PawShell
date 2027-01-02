//! Hot corners: the pointer in a corner of the screen shows all windows,
//! the desktop, another virtual desktop; a swipe of several fingers on the
//! touchpad does such things too. A plain X client: PawShell starts
//! it for its tile in Control Center (an XEmbed tray icon; a click turns
//! the corners on and off, a right click has the settings), and what the
//! corners do is asked of whoever has the display, the way pagers ask
//! (EWMH). PawShell's X server hands that to the platform; under a window
//! manager of an X display it works as well.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod album;
mod corners;
mod menu;
mod overview;
mod settings;
mod swipes;
mod x;

use std::time::{Duration, Instant};

use anyhow::Result;
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::*;

use album::Album;
use corners::{Action, Area, Corner, Settings, Watch};
use menu::{Item, Menu};
use overview::{Choice, Overview};
use paw_core::gestures::Direction;
use settings::{Hit, Panel};
use swipes::Swipes;
use x::{Theme, X};

/// How often the pointer is looked at: resting in a corner for two looks
/// is meant.
const LOOK: Duration = Duration::from_millis(40);
/// While something of ours follows it.
const FOLLOW: Duration = Duration::from_millis(15);
/// While something moves: more often than any monitor shows it.
const FRAME: Duration = Duration::from_millis(5);
/// The tray, the monitors and the look are checked this often.
const CHECK: Duration = Duration::from_secs(1);

/// What a menu open now is about.
enum About {
    Tile,
    Corner(Corner, Vec<Action>),
    Swipe(u32, Direction, Vec<Action>),
}

struct App {
    x: X,
    settings: Settings,
    theme: Theme,
    watch: Watch,
    swipes: Swipes,
    monitors: Vec<Area>,
    escape: Keycode,
    tray: Atom,
    /// The tray icon, and the tray it is in.
    icon: Window,
    tray_owner: Window,
    menu: Option<(Menu, About)>,
    panel: Option<Panel>,
    /// One on each monitor, while they are open.
    overviews: Vec<Overview>,
    album: Album,
    /// Started for one action only: no tile, and over with it.
    once: bool,
}

/// The first word of a message to the one running: its settings, or an
/// action, by its place in [`Action::ALL`].
const CONFIGURE: u32 = 1;
const ACT: u32 = 2;

/// `--do overview`: what a corner would do, asked for by the shell's
/// keyboard shortcuts.
fn asked() -> Option<Action> {
    #[derive(serde::Deserialize)]
    struct Asked {
        action: Action,
    }
    let name = std::env::args().skip_while(|a| a != "--do").nth(1)?;
    let asked = toml::from_str::<Asked>(&format!("action = {name:?}"));
    asked.ok().map(|a| a.action)
}

fn main() {
    if let Err(err) = run() {
        // The shell (or the X server) going away ends it: not an error.
        if !err.to_string().contains("closed the connection") {
            eprintln!("paw-corners: {err:#}");
            std::process::exit(1);
        }
    }
}

fn run() -> Result<()> {
    let configure = std::env::args().any(|a| a == "--configure");
    let asked = asked();
    let x = X::open()?;
    // One at a time: it holds a selection. The one there opens its
    // settings when asked.
    let only = x.screen_atom("_PAW_CORNERS_S")?;
    let owner = x.owner(only)?;
    if owner != 0 {
        let place = |a: Action| Action::ALL.iter().position(|b| *b == a);
        let words = match asked.and_then(place) {
            Some(n) => Some([ACT, n as u32, 0, 0, 0]),
            None => configure.then_some([CONFIGURE, 0, 0, 0, 0]),
        };
        if let Some(words) = words {
            let event = ClientMessageEvent::new(32, owner, only, words);
            (x.c.send_event(false, owner, EventMask::NO_EVENT, event)?).check()?;
        }
        return Ok(());
    }
    let holder = x.c.generate_id()?;
    x.c.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        holder,
        x.root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new(),
    )?;
    (x.c.set_selection_owner(holder, only, x11rb::CURRENT_TIME)?).check()?;
    if x.owner(only)? != holder {
        return Ok(());
    }
    let mut app = App {
        settings: Settings::load(),
        theme: x.theme(),
        watch: Watch::default(),
        swipes: Swipes::default(),
        monitors: x.monitors()?,
        escape: x.escape().unwrap_or(9),
        tray: x.screen_atom("_NET_SYSTEM_TRAY_S")?,
        icon: 0,
        tray_owner: 0,
        menu: None,
        panel: None,
        overviews: Vec::new(),
        album: Album::new(),
        once: asked.is_some(),
        x,
    };
    app.dock()?;
    app.check_swipes()?;
    if let Some(action) = asked {
        app.act_here(action)?;
    }
    if configure {
        app.configure()?;
    }
    let mut checked = Instant::now();
    loop {
        while let Some(event) = app.x.c.poll_for_event()? {
            if let Event::ClientMessage(m) = &event
                && m.window == holder
                && m.type_ == only
            {
                let [what, n, ..] = m.data.as_data32();
                match Action::ALL.get(n as usize) {
                    Some(&action) if what == ACT => app.act_here(action)?,
                    _ => app.configure()?,
                }
            } else if matches!(&event, Event::SelectionClear(e) if e.selection == only) {
                return Ok(());
            } else {
                app.event(event)?;
            }
        }
        app.look()?;
        if checked.elapsed() >= CHECK {
            app.check()?;
            checked = Instant::now();
        }
        app.x.c.flush()?;
        if app.once && app.overviews.is_empty() && app.panel.is_none() {
            // What was asked has arrived.
            app.x.c.get_input_focus()?.reply()?;
            return Ok(());
        }
        let following = app.menu.is_some() || !app.overviews.is_empty();
        let moving = app.overviews.iter().any(Overview::moves);
        std::thread::sleep(match (moving, following) {
            (true, _) => FRAME,
            (_, true) => FOLLOW,
            _ => LOOK,
        });
    }
}

/// The icon: a screen with its corners marked. ARGB rows, `size` square.
fn icon(size: u32, color: u32) -> Vec<u32> {
    /// Whether a point of a 32 x 32 grid is drawn.
    fn drawn(u: f32, v: f32) -> bool {
        let inside = |l: f32, t: f32, r: f32, b: f32, radius: f32| {
            let dx = (u - (l + r) / 2.).abs() - ((r - l) / 2. - radius);
            let dy = (v - (t + b) / 2.).abs() - ((b - t) / 2. - radius);
            dx.max(0.).hypot(dy.max(0.)) <= radius
        };
        if !inside(1.5, 5., 30.5, 27., 4.5) {
            return false;
        }
        let edge = !inside(3.5, 7., 28.5, 25., 2.5);
        let (cx, cy) = ((u - 16.).abs(), (v - 16.).abs());
        let corner = (14.5 - cx).max(0.).hypot((11. - cy).max(0.)) <= 7.;
        edge || corner
    }
    let step = 32. / (size as f32 * 4.);
    let mut out = Vec::with_capacity((size * size) as usize);
    for y in 0..size {
        for x in 0..size {
            let hits = (0..16)
                .filter(|i| {
                    let u = ((x * 4 + i % 4) as f32 + 0.5) * step;
                    let v = ((y * 4 + i / 4) as f32 + 0.5) * step;
                    drawn(u, v)
                })
                .count() as u32;
            out.push((hits * 255 / 16) << 24 | color & 0xff_ffff);
        }
    }
    out
}

impl App {
    fn status(&self) -> &'static str {
        if self.settings.enabled {
            "Enabled"
        } else {
            "Disabled"
        }
    }

    /// Into the tray, again when another one took over.
    fn dock(&mut self) -> Result<()> {
        const SIZE: i32 = 32;
        if self.once {
            return Ok(());
        }
        let x = &self.x;
        let owner = x.owner(self.tray)?;
        if owner == self.tray_owner && (self.icon != 0 || owner == 0) {
            return Ok(());
        }
        if self.icon != 0 {
            x.c.destroy_window(self.icon)?;
            self.icon = 0;
        }
        self.tray_owner = owner;
        if owner == 0 {
            return Ok(());
        }
        let area = Area {
            x: 0,
            y: 0,
            w: SIZE,
            h: SIZE,
        };
        let icon = x.window(area, true, 0)?.id;
        self.icon = icon;
        x.name(icon, "HotCorners", self.status())?;
        let mut command = std::env::current_exe()?.to_string_lossy().into_owned();
        command.push('\0');
        x.set_text(
            icon,
            AtomEnum::WM_COMMAND,
            AtomEnum::STRING,
            command.as_bytes(),
        )?;
        x.set(icon, x.a._XEMBED_INFO, x.a._XEMBED_INFO, &[0, 1])?;
        self.paint_icon()?;
        let dock = [x11rb::CURRENT_TIME, 0, icon, 0, 0];
        let event = ClientMessageEvent::new(32, owner, x.a._NET_SYSTEM_TRAY_OPCODE, dock);
        x.c.send_event(false, owner, EventMask::NO_EVENT, event)?;
        Ok(())
    }

    fn paint_icon(&self) -> Result<()> {
        if self.icon == 0 {
            return Ok(());
        }
        let color = if self.settings.enabled {
            self.theme.accent
        } else {
            0xff65_6972
        };
        let size = 32;
        (self.x.surface(self.icon, true)).image(size as u16, &icon(size, color))
    }

    fn check(&mut self) -> Result<()> {
        self.monitors = self.x.monitors()?;
        let theme = self.x.theme();
        if theme != self.theme {
            self.theme = theme;
            self.paint_icon()?;
            if let Some(panel) = &mut self.panel
                && panel.restyle(&self.x, theme)?
            {
                panel.paint(&self.x, &self.settings, &self.swipes)?;
            }
        }
        self.check_swipes()?;
        self.dock()
    }

    fn check_swipes(&mut self) -> Result<()> {
        if self.swipes.check(&self.x)
            && let Some(panel) = &self.panel
        {
            panel.paint(&self.x, &self.settings, &self.swipes)?;
        }
        if !self.once {
            (self.swipes).listen(&self.x, &self.settings.touchpad)?;
        }
        Ok(())
    }

    /// The settings changed: kept, and shown.
    fn changed(&mut self) -> Result<()> {
        if let Err(err) = self.settings.save() {
            eprintln!("hot corners are not saved: {err:#}");
        }
        if self.icon != 0 {
            self.x.name(self.icon, "HotCorners", self.status())?;
            self.paint_icon()?;
        }
        if let Some(panel) = &self.panel {
            panel.paint(&self.x, &self.settings, &self.swipes)?;
        }
        if !self.once {
            (self.swipes).listen(&self.x, &self.settings.touchpad)?;
        }
        Ok(())
    }

    fn toggle(&mut self) -> Result<()> {
        self.settings.enabled = !self.settings.enabled;
        // Not for a pointer that is in a corner already.
        self.watch = Watch::default();
        self.changed()
    }

    fn configure(&mut self) -> Result<()> {
        match &self.panel {
            Some(panel) => self.x.activate(panel.id),
            None => {
                self.panel = Some(Panel::open(&self.x, self.swipes.there)?);
                Ok(())
            }
        }
    }

    fn close_menu(&mut self) -> Result<()> {
        match self.menu.take() {
            Some((menu, _)) => menu.close(&self.x),
            None => Ok(()),
        }
    }

    fn tile_menu(&mut self) -> Result<()> {
        self.close_menu()?;
        let switch = if self.settings.enabled {
            "Turn Hot Corners Off"
        } else {
            "Turn Hot Corners On"
        };
        let mut switch = Item::new(switch);
        switch.apart = true;
        let items = vec![Item::new("Configure Hot Corners…"), switch];
        let (at, _) = self.x.pointer()?;
        let menu = Menu::open(&self.x, at, 220, items)?;
        self.menu = Some((menu, About::Tile));
        Ok(())
    }

    fn corner_menu(&mut self, corner: Corner) -> Result<()> {
        self.close_menu()?;
        let Some(panel) = &self.panel else {
            return Ok(());
        };
        let at = panel.menu_at(&self.x, panel.corner(corner))?;
        let now = self.settings.get(corner);
        self.action_menu(at, now, |_| true, |all| About::Corner(corner, all))
    }

    /// The platform scrolls desktops by swipes, if that is to be: here they
    /// are not for it.
    fn swipe_menu(&mut self, fingers: u32, direction: Direction) -> Result<()> {
        self.close_menu()?;
        let Some(panel) = &self.panel else {
            return Ok(());
        };
        let at = panel.menu_at(&self.x, panel.swipe(fingers, direction))?;
        let now = self.settings.touchpad.get(fingers, direction);
        let may = |a| !matches!(a, Action::PreviousDesktop | Action::NextDesktop);
        self.action_menu(at, now, may, |all| About::Swipe(fingers, direction, all))
    }

    fn action_menu(
        &mut self,
        at: (i32, i32),
        now: Action,
        may: impl Fn(Action) -> bool,
        about: impl FnOnce(Vec<Action>) -> About,
    ) -> Result<()> {
        // Only what the desktop can do, and what is chosen already.
        let actions: Vec<Action> = (Action::ALL.into_iter())
            .filter(|&a| a == now || may(a) && self.x.supports(a))
            .collect();
        let items = (actions.iter())
            .map(|&action| Item {
                label: action.label().into(),
                checked: action == now,
                apart: action == Action::None,
            })
            .collect();
        let menu = Menu::open(&self.x, at, Panel::menu_width(), items)?;
        self.menu = Some((menu, about(actions)));
        Ok(())
    }

    fn choose(&mut self, y: i32) -> Result<()> {
        let Some((menu, about)) = self.menu.take() else {
            return Ok(());
        };
        let chosen = menu.chosen(&self.x, y);
        menu.close(&self.x)?;
        match (about, chosen) {
            (About::Tile, Some(0)) => self.configure(),
            (About::Tile, Some(1)) => self.toggle(),
            (About::Corner(corner, actions), Some(i)) => {
                self.settings.set(corner, actions[i]);
                self.changed()
            }
            (About::Swipe(fingers, direction, actions), Some(i)) => {
                (self.settings.touchpad).set(fingers, direction, actions[i]);
                self.changed()
            }
            _ => Ok(()),
        }
    }

    fn event(&mut self, event: Event) -> Result<()> {
        let x = &self.x;
        match event {
            Event::Expose(e) if e.count == 0 => {
                if let Some((menu, _)) = &self.menu
                    && menu.id == e.window
                {
                    menu.paint(x)?;
                } else if let Some(panel) = &self.panel
                    && panel.id == e.window
                {
                    panel.paint(x, &self.settings, &self.swipes)?;
                } else if let Some(view) = (self.overviews.iter_mut()).find(|v| v.id == e.window) {
                    view.paint(x)?;
                } else if e.window == self.icon {
                    self.paint_icon()?;
                }
            }
            Event::ButtonPress(e) if e.detail == 1 => {
                if let Some(view) = self.overviews.iter_mut().find(|v| v.id == e.event) {
                    view.press(x, e.event_x.into(), e.event_y.into());
                }
            }
            Event::ButtonRelease(e) if e.event == self.icon => match e.detail {
                1 => {
                    self.close_menu()?;
                    self.toggle()?;
                }
                3 => self.tile_menu()?,
                _ => {}
            },
            Event::ButtonRelease(e)
                if e.detail == 1 && self.menu.as_ref().is_some_and(|m| m.0.id == e.event) =>
            {
                self.choose(e.event_y.into())?;
            }
            Event::ButtonRelease(e) if e.detail == 1 => {
                let (px, py) = (e.event_x.into(), e.event_y.into());
                if let Some(i) = self.overviews.iter().position(|v| v.id == e.event) {
                    let at = (e.root_x.into(), e.root_y.into());
                    let views = &mut self.overviews;
                    // A window dragged may be let go of over another monitor.
                    let other = (views.iter()).position(|v| v.is_at(at) && v.takes(x, at));
                    let other = other.filter(|&n| n != i && views[i].is_dragged());
                    let handed = match other {
                        Some(n) => views[i].hand_over(x, (px, py))?.map(|h| (n, h)),
                        None => None,
                    };
                    match handed {
                        Some((n, handed)) => views[n].receive(x, handed)?,
                        None => views[i].release(x, px, py)?,
                    }
                } else if let Some(panel) = &self.panel
                    && panel.id == e.event
                {
                    match panel.hit(x, &self.settings, &self.swipes, (px, py)) {
                        Some(Hit::Corner(corner)) => self.corner_menu(corner)?,
                        Some(Hit::Switch) => self.toggle()?,
                        Some(Hit::Own(own)) => {
                            self.settings.touchpad.own = own;
                            self.close_menu()?;
                            self.changed()?;
                        }
                        Some(Hit::Swipe(fingers, direction)) => {
                            self.swipe_menu(fingers, direction)?;
                        }
                        Some(Hit::Platform) => {
                            let page = [x.a._PAW_ACTION_TOUCHPAD, 0, 0, 0, 0];
                            x.ask(x.root, x.a._PAW_ACTION, page)?;
                        }
                        None => {}
                    }
                }
            }
            Event::XinputGestureSwipeBegin(_) => self.swipes.begin(),
            Event::XinputGestureSwipeUpdate(e) => {
                if let Some(action) = self.swipes.update(&self.settings.touchpad, &e) {
                    self.swiped(action)?;
                }
            }
            Event::XinputGestureSwipeEnd(_) => self.swipes.end(),
            Event::KeyPress(e) if e.detail == self.escape => {
                let mut dragged = false;
                for view in &mut self.overviews {
                    dragged |= view.put_back(x)?;
                }
                if self.overviews.is_empty() {
                    self.close_menu()?;
                } else if !dragged {
                    self.leave_overviews()?;
                }
            }
            Event::ClientMessage(m)
                if m.type_ == x.a.WM_PROTOCOLS && m.data.as_data32()[0] == x.a.WM_DELETE_WINDOW =>
            {
                if let Some(panel) = self.panel.take_if(|p| p.id == m.window) {
                    x.c.destroy_window(panel.id)?;
                    self.close_menu()?;
                }
            }
            Event::DestroyNotify(e) => {
                if e.window == self.icon {
                    self.icon = 0;
                }
                self.panel.take_if(|p| p.id == e.window);
            }
            _ => {}
        }
        Ok(())
    }

    fn switch(&self, desktop: u32) -> Result<()> {
        let x = &self.x;
        let data = [desktop, x11rb::CURRENT_TIME, 0, 0, 0];
        x.ask(x.root, x.a._NET_CURRENT_DESKTOP, data)
    }

    /// Nothing is chosen in them.
    fn leave_overviews(&mut self) -> Result<()> {
        // Who gives the keyboard back.
        let lead = self.overviews.iter().position(Overview::had_keys);
        for (i, view) in self.overviews.iter_mut().enumerate() {
            view.leave(&self.x, Choice::Nothing, i == lead.unwrap_or(0))?;
        }
        Ok(())
    }

    /// The overviews go on, all together.
    fn follow_overviews(&mut self, at: (i32, i32), buttons: u16) -> Result<()> {
        let x = &self.x;
        for i in 0..self.overviews.len() {
            let mut others = self.overviews.iter().enumerate();
            let held = others.any(|(n, v)| n != i && v.busy());
            self.overviews[i].hold(x, held)?;
        }
        for mut view in std::mem::take(&mut self.overviews) {
            view.follow(x, at, buttons)?;
            if view.tick(x)? {
                self.overviews.push(view);
            } else {
                view.close(x, &mut self.album)?;
            }
        }
        // A window dragged is seen on every monitor it is over.
        let source = self.overviews.iter().position(Overview::is_dragged);
        let source = source.map(|i| (i, self.overviews.remove(i)));
        for view in &mut self.overviews {
            view.visit(x, source.as_ref().map(|s| &s.1))?;
        }
        if let Some((i, view)) = source {
            self.overviews.insert(i, view);
        }
        if let Some(choice) = self.overviews.iter().find_map(Overview::left) {
            for view in &mut self.overviews {
                view.leave(x, choice, false)?;
            }
        }
        Ok(())
    }

    /// Where the pointer is now, and what comes of it.
    fn look(&mut self) -> Result<()> {
        if !self.settings.enabled && self.menu.is_none() && self.overviews.is_empty() {
            return Ok(());
        }
        let (at, buttons) = self.x.pointer()?;
        if let Some((menu, _)) = &mut self.menu
            && !menu.follow(&self.x, at, buttons)?
        {
            self.close_menu()?;
        }
        self.follow_overviews(at, buttons)?;
        if !self.settings.enabled {
            return Ok(());
        }
        if self.overviews.is_empty() && buttons == 0 {
            self.album.tend(&self.x)?;
        }
        if let Some((monitor, corner)) = self.watch.look(&self.monitors, at, buttons != 0) {
            self.act(self.settings.get(corner), self.monitors[monitor])?;
        }
        Ok(())
    }

    /// A swipe shows something, and the opposite one takes it away; neither
    /// does both, as a corner does.
    fn swiped(&mut self, action: Action) -> Result<()> {
        let x = &self.x;
        let viewing = !self.overviews.is_empty();
        let bare = || x.first(x.root, x.a._NET_SHOWING_DESKTOP) == Some(1);
        match action {
            Action::Overview if viewing => Ok(()),
            Action::Overview if bare() => x.ask(x.root, x.a._NET_SHOWING_DESKTOP, [0; 5]),
            Action::Desktop if viewing => self.leave_overviews(),
            Action::Desktop if bare() => Ok(()),
            _ => self.act_here(action),
        }
    }

    /// On the monitor with the pointer.
    fn act_here(&mut self, action: Action) -> Result<()> {
        let (at, _) = self.x.pointer()?;
        let under = self.monitors.iter().find(|m| m.contains(at));
        match under.or(self.monitors.first()).copied() {
            Some(monitor) => self.act(action, monitor),
            None => Ok(()),
        }
    }

    fn act(&mut self, action: Action, monitor: Area) -> Result<()> {
        if action == Action::None {
            return Ok(());
        }
        // A corner also takes the overview away.
        if !self.overviews.is_empty() {
            self.leave_overviews()?;
            if matches!(action, Action::Overview | Action::AppWindows) {
                return Ok(());
            }
            for view in self.overviews.drain(..) {
                view.close(&self.x, &mut self.album)?;
            }
        }
        if !self.x.supports(action) {
            return Ok(());
        }
        self.close_menu()?;
        let x = &self.x;
        let host = |atom| x.ask(x.root, x.a._PAW_ACTION, [atom, 0, 0, 0, 0]);
        match action {
            Action::None => Ok(()),
            Action::Overview | Action::AppWindows => {
                let app = action == Action::AppWindows;
                // First where it was asked for.
                let mut all = self.monitors.clone();
                all.sort_by_key(|m| *m != monitor);
                for &area in &all {
                    let view = Overview::open(x, area, &all, app, &mut self.album)?;
                    self.overviews.push(view);
                }
                let now = Instant::now();
                for (i, view) in self.overviews.iter_mut().enumerate() {
                    view.start(x, now, i == 0)?;
                }
                Ok(())
            }
            Action::Desktop => {
                let showing = x.first(x.root, x.a._NET_SHOWING_DESKTOP) == Some(1);
                let data = [u32::from(!showing), 0, 0, 0, 0];
                x.ask(x.root, x.a._NET_SHOWING_DESKTOP, data)
            }
            Action::PreviousDesktop | Action::NextDesktop => {
                let desks = x.desks(monitor);
                let to = if action == Action::NextDesktop {
                    Some(desks.current + 1)
                } else {
                    desks.current.checked_sub(1)
                };
                let to = to.and_then(|n| desks.numbers.get(n));
                to.map_or(Ok(()), |&n| self.switch(n as u32))
            }
            Action::Apps => host(x.a._PAW_ACTION_APPS),
            Action::Notifications => host(x.a._PAW_ACTION_NOTIFICATIONS),
            Action::Lock => host(x.a._PAW_ACTION_LOCK),
        }
    }
}
