//! Dockapps on an X server that is not ours (Xorg, with a window manager
//! of its own): the shell shows them as widgets, as it does its own
//! server's.
//!
//! The shell is not the window manager, so the dockapp's map reaches the
//! window manager first: Openbox puts the icon window in its dock,
//! Fluxbox in its slit, others leave it alone. Then the shell takes it:
//! the icon window goes into a holder of ours, an override-redirect
//! window off every screen, with nothing else in it. A window manager
//! whose dock loses it lets it go (Openbox and Fluxbox put it back on the
//! root; it is taken again from there, and kept). In the save-set: if
//! the shell ends, it goes back to the root, still out of sight, and is
//! taken again on the next start.
//!
//! What it draws is read through Composite (the holder redirected: drawn
//! into a pixmap of its own, off screen or not) when Damage says it
//! changed; the shell paints the picture in its tile. Pointer input goes
//! to it as sent events (XSendEvent), to the window under the pointer
//! that listens for them, as the server would pick it.
//!
//! See `docs/WIDGETS.md` and `crate::dockapp` for the protocol.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::damage::{ConnectionExt as _, ReportLevel};
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ButtonPressEvent, ChangeWindowAttributesAux, ColormapAlloc, ConfigureWindowAux,
    ConnectionExt as _, CreateWindowAux, EnterNotifyEvent, EventMask, ImageFormat, KeyButMask,
    MotionNotifyEvent, NotifyDetail, NotifyMode, SetMode, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::{CURRENT_TIME, NONE};

use crate::dockapp::{self, DockApp};

/// Where holders are: off every screen.
const AWAY: i16 = -20000;
/// A new dockapp is taken when its leader's properties have not changed
/// for this long: it sets them one by one (WM_HINTS before WM_CLASS, as
/// ours do), and is known by all of them.
const SETTLE: Duration = Duration::from_millis(250);
/// Taken this many times and taken back as often: left to whoever wants
/// it so much (another dock), not fought over.
const MAX_TAKES: u32 = 8;

/// What happens to the dockapps shown, by the window shown (its icon
/// window, or the leader).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockEvent {
    Added(u32),
    /// Drawn into or resized: paint it again.
    Changed(u32),
    Gone(u32),
}

/// What a dockapp shows now.
#[derive(Debug)]
pub struct Frame {
    /// New for each picture: textures are kept by it.
    pub serial: u64,
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA, opaque unless the window is 32-bit.
    pub bgra: Vec<u8>,
}

/// Pointer input, in the coordinates of the window shown.
#[derive(Clone, Copy, Debug)]
pub enum Pointer {
    Move,
    Press(u8),
    Release(u8),
    Leave,
}

/// Dockapps on the X server: commands. Cheap to clone; shares the
/// connection with the event thread.
#[derive(Clone)]
pub struct DockHost {
    shared: Arc<Shared>,
}

pub mod tray;

struct Shared {
    tray: Option<tray::Manager>,
    conn: RustConnection,
    root: Window,
    root_visual: u32,
    net_wm_pid: u32,
    paw_widget: u32,
    /// Bits per pixel of images of each depth.
    bpp: HashMap<u8, u8>,
    apps: Mutex<HashMap<Window, Held>>,
    /// Leaders of dockapps not taken yet: when their properties last
    /// changed.
    pending: Mutex<HashMap<Window, Instant>>,
    events: async_channel::Sender<DockEvent>,
}

/// A dockapp taken.
struct Held {
    app: DockApp,
    holder: Window,
    colormap: Option<u32>,
    depth: u8,
    damage: u32,
    frame: Option<Arc<Frame>>,
    dirty: bool,
    mapped: bool,
    takes: u32,
    /// Pointer input: inside, buttons held (X's state bits), and the
    /// window that has the implicit grab of a press.
    inside: bool,
    buttons: u16,
    grab: Option<Window>,
}

static SERIAL: AtomicU64 = AtomicU64::new(1);

/// Connects to `display` (or `$DISPLAY`), takes the dockapps there and
/// those that come; what happens to them comes through the receiver.
pub fn start(
    display: Option<&str>,
) -> anyhow::Result<(DockHost, async_channel::Receiver<DockEvent>)> {
    connect(display, false)
}

fn connect(
    display: Option<&str>,
    tray: bool,
) -> anyhow::Result<(DockHost, async_channel::Receiver<DockEvent>)> {
    let (conn, screen) = RustConnection::connect(display)?;
    let setup = conn.setup();
    let root = setup.roots[screen].root;
    let root_visual = setup.roots[screen].root_visual;
    let bpp = setup
        .pixmap_formats
        .iter()
        .map(|f| (f.depth, f.bits_per_pixel))
        .collect();
    conn.composite_query_version(0, 4)?
        .reply()
        .context("no Composite extension")?;
    conn.xfixes_query_version(5, 0)?
        .reply()
        .context("no XFixes")?;
    conn.damage_query_version(1, 1)?
        .reply()
        .context("no Damage extension")?;
    let net_wm_pid = conn.intern_atom(false, b"_NET_WM_PID")?.reply()?.atom;
    let paw_widget = conn.intern_atom(false, b"_PAW_WIDGET")?.reply()?.atom;
    let manager = if tray {
        Some(tray::Manager::claim(&conn, screen)?)
    } else {
        conn.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY),
        )?;
        None
    };
    let (events, receiver) = async_channel::unbounded();
    let shared = Arc::new(Shared {
        tray: manager,
        conn,
        root,
        root_visual,
        net_wm_pid,
        paw_widget,
        bpp,
        apps: Mutex::default(),
        pending: Mutex::default(),
        events,
    });
    if !tray {
        // The ones there already.
        let tree = shared.conn.query_tree(root)?.reply()?;
        for &w in &tree.children {
            shared.watch(w);
        }
        for &w in &tree.children {
            shared.consider(w, true);
        }
        shared.capture();
    }
    shared.conn.flush()?;
    let thread = shared.clone();
    std::thread::Builder::new()
        .name("paw-x11 dockapps".into())
        .spawn(move || {
            if let Err(err) = thread.run() {
                log::warn!("dockapps: connection lost: {err}");
            }
        })?;

    Ok((DockHost { shared }, receiver))
}

impl DockHost {
    /// What dockapp `icon` is.
    pub fn dockapp(&self, icon: Window) -> Option<DockApp> {
        self.shared.apps().get(&icon).map(|h| h.app.clone())
    }

    /// What it shows now.
    pub fn frame(&self, icon: Window) -> Option<Arc<Frame>> {
        self.shared.apps().get(&icon).and_then(|h| h.frame.clone())
    }

    /// Asks it to take another size (it hears of it through
    /// ConfigureNotify, as from a window manager).
    pub fn resize(&self, icon: Window, width: u32, height: u32) {
        let c = &self.shared.conn;
        let _ = c.configure_window(
            icon,
            &ConfigureWindowAux::new()
                .width(width.max(1))
                .height(height.max(1)),
        );
        let _ = c.flush();
    }

    /// Cuts its client off (Xlib programs end on it).
    pub fn kill_client(&self, icon: Window) {
        let _ = self.shared.conn.kill_client(icon);
        let _ = self.shared.conn.flush();
    }

    /// Pointer input at (`x`, `y`) of the window shown; `mods` X's
    /// modifier bits.
    pub fn pointer(&self, icon: Window, what: Pointer, x: i32, y: i32, mods: u16) {
        if let Err(err) = self.shared.pointer(icon, what, x, y, mods) {
            log::debug!("dockapps: input not sent: {err}");
        }
        let _ = self.shared.conn.flush();
    }
}

impl Shared {
    fn apps(&self) -> MutexGuard<'_, HashMap<Window, Held>> {
        self.apps.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn send(&self, event: DockEvent) {
        let _ = self.events.send_blocking(event);
    }

    /// Hears of a top-level's properties and end.
    fn watch(&self, w: Window) {
        let _ = self.conn.change_window_attributes(
            w,
            &ChangeWindowAttributesAux::new()
                .event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
        );
    }

    fn run(&self) -> anyhow::Result<()> {
        loop {
            // Waiting for some to settle: looking again soon.
            let waiting = !self.pending().is_empty();
            let event = match waiting {
                true => self.conn.poll_for_event()?,
                false => Some(self.conn.wait_for_event()?),
            };
            if let Some(event) = &event {
                self.handle(event.clone());
                while let Some(event) = self.conn.poll_for_event()? {
                    self.handle(event);
                }
            }
            self.settle();
            self.capture();
            self.conn.flush()?;
            if event.is_none() {
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }

    fn pending(&self) -> MutexGuard<'_, HashMap<Window, Instant>> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes the dockapps whose properties settled.
    fn settle(&self) {
        let now = Instant::now();
        let mut ready = Vec::new();
        self.pending().retain(|&w, since| {
            let settled = now - *since >= SETTLE;
            if settled {
                ready.push(w);
            }
            !settled
        });
        for w in ready {
            self.consider(w, true);
        }
    }

    fn handle(&self, event: Event) {
        match event {
            Event::ClientMessage(e) if self.tray.is_some() => {
                if let Err(err) = self.dock_tray(e) {
                    log::debug!("tray: {err}");
                }
            }
            Event::SelectionClear(e)
                if self
                    .tray
                    .as_ref()
                    .is_some_and(|t| t.selection == e.selection) =>
            {
                for (icon, held) in std::mem::take(&mut *self.apps()) {
                    self.let_go(icon, held, false);
                    self.send(DockEvent::Gone(icon));
                }
            }
            Event::CreateNotify(e) if e.parent == self.root && !e.override_redirect => {
                self.watch(e.window);
                self.consider(e.window, false);
            }
            Event::PropertyNotify(e) if self.tray.as_ref().is_some_and(|t| t.info == e.atom) => {
                self.sync_mapped(e.window);
            }
            Event::PropertyNotify(e) => {
                let leader_of = self
                    .apps()
                    .iter()
                    .find(|(_, h)| h.app.leader == e.window)
                    .map(|(&icon, _)| icon);
                match leader_of {
                    Some(icon) => {
                        if let Some(app) = self.describe(icon, e.window) {
                            if let Some(h) = self.apps().get_mut(&icon) {
                                h.app = app;
                            }
                            self.send(DockEvent::Changed(icon));
                        }
                    }
                    None if self.pending().contains_key(&e.window)
                        || [u32::from(AtomEnum::WM_HINTS), u32::from(AtomEnum::WM_CLASS)]
                            .contains(&e.atom) =>
                    {
                        self.consider(e.window, false)
                    }
                    None => {}
                }
            }
            Event::MapNotify(e) if self.is_leader(e.window) => self.hide_leader(e.window),
            Event::MapNotify(e) if e.event == self.root => self.consider(e.window, false),
            Event::ReparentNotify(e) if e.parent != self.root && self.is_leader(e.window) => {
                self.hide_leader(e.window)
            }
            Event::ReparentNotify(e) => {
                let mut apps = self.apps();
                if let Some(h) = apps.get_mut(&e.window)
                    && e.parent != h.holder
                {
                    // A window manager's dock took it (or gave it back).
                    h.takes += 1;
                    if self.tray.is_some() {
                        let held = apps.remove(&e.window).unwrap();
                        drop(apps);
                        let _ = self.conn.change_save_set(SetMode::DELETE, e.window);
                        self.let_go(e.window, held, true);
                        self.send(DockEvent::Gone(e.window));
                        return;
                    }
                    if h.takes > MAX_TAKES {
                        log::warn!(
                            "dockapps: {}.{} is taken back each time; left to it",
                            h.app.instance,
                            h.app.class
                        );
                        let held = apps.remove(&e.window);
                        drop(apps);
                        if let Some(held) = held {
                            self.let_go(e.window, held, false);
                        }
                        self.send(DockEvent::Gone(e.window));
                        return;
                    }
                    let (holder, leader) = (h.holder, h.app.leader);
                    drop(apps);
                    self.take(e.window, holder);
                    if leader != e.window {
                        self.hide_leader(leader);
                    }
                }
            }
            // Moved back on screen (Openbox, letting it go): away again.
            Event::ConfigureNotify(e)
                if e.event == e.window
                    && (e.x, e.y) != (AWAY, AWAY)
                    && self.is_leader(e.window) =>
            {
                self.hide_leader(e.window)
            }
            Event::ConfigureNotify(e) if e.event == e.window => {
                let mut apps = self.apps();
                if let Some(h) = apps.get_mut(&e.window)
                    && (h.app.width, h.app.height) != (e.width as u32, e.height as u32)
                {
                    h.app.width = e.width as u32;
                    h.app.height = e.height as u32;
                    h.dirty = true;
                    let _ = self.conn.configure_window(
                        h.holder,
                        &ConfigureWindowAux::new()
                            .width(e.width.max(1) as u32)
                            .height(e.height.max(1) as u32),
                    );
                    drop(apps);
                    self.send(DockEvent::Changed(e.window));
                }
            }
            Event::DestroyNotify(e) => {
                self.pending().remove(&e.window);
                self.ended(e.window, true)
            }
            // Withdrawn as ICCCM says (a synthetic UnmapNotify on the
            // leader): it is no longer a dockapp.
            Event::UnmapNotify(e) if e.response_type & 0x80 != 0 => self.ended(e.window, false),
            Event::DamageNotify(e) => {
                let _ = self.conn.damage_subtract(e.damage, NONE, NONE);
                if let Some(h) = self.apps().values_mut().find(|h| h.damage == e.damage) {
                    h.dirty = true;
                }
            }
            _ => {}
        }
    }

    /// `window` (a dockapp's icon or leader) is destroyed or withdrawn.
    fn ended(&self, window: Window, destroyed: bool) {
        let mut apps = self.apps();
        let Some(icon) = apps
            .iter()
            .find(|&(&icon, h)| icon == window || h.app.leader == window)
            .map(|(&icon, _)| icon)
        else {
            return;
        };
        let held = apps.remove(&icon);
        drop(apps);
        if let Some(held) = held {
            self.let_go(icon, held, destroyed && icon == window);
        }
        self.send(DockEvent::Gone(icon));
    }

    /// Gives the icon window back to the root (unless it is gone), and
    /// ends its holder.
    fn let_go(&self, icon: Window, held: Held, icon_gone: bool) {
        let c = &self.conn;
        if !icon_gone {
            let _ = c.unmap_window(icon);
            let _ = c.change_window_attributes(
                icon,
                &ChangeWindowAttributesAux::new().override_redirect(0),
            );
            let _ = c.reparent_window(icon, self.root, 0, 0);
            let _ = c.change_save_set(SetMode::DELETE, icon);
        }
        let _ = c.destroy_window(held.holder);
        if let Some(cmap) = held.colormap {
            let _ = c.free_colormap(cmap);
        }
    }

    /// Takes `w` if it is a dockapp's leader not taken yet: `now`, or once
    /// its properties settle.
    fn consider(&self, w: Window, now: bool) {
        if self
            .apps()
            .iter()
            .any(|(&icon, h)| icon == w || h.app.leader == w || h.holder == w)
        {
            return;
        }
        let Some(icon) = self.shown_window(w) else {
            return;
        };
        if self.apps().contains_key(&icon) {
            return;
        }
        if !now {
            self.pending().insert(w, Instant::now());
            return;
        }
        if let Err(err) = self.adopt(icon, w) {
            log::debug!("dockapps: 0x{w:x} not taken: {err}");
        }
    }

    /// The window to show if `leader` is a dockapp's.
    fn shown_window(&self, leader: Window) -> Option<Window> {
        let hints = self.property(leader, AtomEnum::WM_HINTS.into(), 9)?;
        let class = self
            .property(leader, AtomEnum::WM_CLASS.into(), 256)
            .map(|d| dockapp::strings(&d))
            .and_then(|s| s.get(1).cloned());
        let icon = dockapp::shown_by(&dockapp::words(&hints), class.as_deref())?;
        Some(if icon == 0 { leader } else { icon })
    }

    fn property(&self, w: Window, atom: u32, words: u32) -> Option<Vec<u8>> {
        let reply = self
            .conn
            .get_property(false, w, atom, AtomEnum::ANY, 0, words)
            .ok()?
            .reply()
            .ok()?;
        (reply.type_ != NONE).then_some(reply.value)
    }

    fn adopt(&self, icon: Window, leader: Window) -> anyhow::Result<()> {
        let c = &self.conn;
        let geometry = c.get_geometry(icon)?.reply()?;
        let attributes = c.get_window_attributes(icon)?.reply()?;
        // The holder has its visual (a 32-bit one keeps its alpha).
        let colormap = match attributes.visual != self.root_visual {
            true => {
                let cmap = c.generate_id()?;
                c.create_colormap(ColormapAlloc::NONE, cmap, self.root, attributes.visual)?;
                Some(cmap)
            }
            false => None,
        };
        let holder = c.generate_id()?;
        let mut aux = CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(0)
            .border_pixel(0);
        if let Some(cmap) = colormap {
            aux = aux.colormap(cmap);
        }
        c.create_window(
            geometry.depth,
            holder,
            self.root,
            AWAY,
            AWAY,
            geometry.width.max(1),
            geometry.height.max(1),
            0,
            WindowClass::INPUT_OUTPUT,
            attributes.visual,
            &aux,
        )?;
        c.composite_redirect_window(holder, Redirect::AUTOMATIC)?;
        c.map_window(holder)?;
        let damage = c.generate_id()?;
        c.damage_create(damage, holder, ReportLevel::NON_EMPTY)?;
        // Its end and new sizes.
        c.change_window_attributes(
            icon,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
        )?;
        self.take(icon, holder);
        if icon != leader {
            self.watch(leader);
            self.hide_leader(leader);
        }
        let mut app = self
            .describe_with(icon, leader, &geometry)
            .context("gone")?;
        app.width = geometry.width as u32;
        app.height = geometry.height as u32;
        log::info!(
            "dockapps: {}.{} (0x{icon:x}, {}x{})",
            app.instance,
            app.class,
            app.width,
            app.height
        );
        self.apps().insert(
            icon,
            Held {
                app,
                holder,
                colormap,
                depth: geometry.depth,
                damage,
                frame: None,
                dirty: true,
                mapped: true,
                takes: 0,
                inside: false,
                buttons: 0,
                grab: None,
            },
        );
        self.send(DockEvent::Added(icon));
        Ok(())
    }

    /// Puts the icon window into its holder (again). Override-redirect:
    /// given back to the root when the shell ends (the save-set), it is
    /// mapped there, off screen, with no window manager framing it.
    fn take(&self, icon: Window, holder: Window) {
        let c = &self.conn;
        let _ = c
            .change_window_attributes(icon, &ChangeWindowAttributesAux::new().override_redirect(1));
        let _ = c.change_save_set(SetMode::INSERT, icon);
        let _ = c.configure_window(icon, &ConfigureWindowAux::new().border_width(0));
        let _ = c.reparent_window(icon, holder, 0, 0);
        let _ = c.map_window(icon);
    }

    /// A leader is never seen: a window manager that framed it lets it go
    /// (it is unmapped: withdrawn), one mapped (Openbox, Fluxbox) goes off
    /// every screen.
    fn hide_leader(&self, leader: Window) {
        let c = &self.conn;
        let parent = c
            .query_tree(leader)
            .ok()
            .and_then(|t| t.reply().ok())
            .map(|t| t.parent);
        if parent.is_some_and(|p| p != self.root) {
            let _ = c.unmap_window(leader);
        }
        // Moved by us, not asked of the window manager (which may not
        // answer for a window it does not manage).
        let _ = c.change_window_attributes(
            leader,
            &ChangeWindowAttributesAux::new().override_redirect(1),
        );
        let _ = c.configure_window(
            leader,
            &ConfigureWindowAux::new().x(AWAY as i32).y(AWAY as i32),
        );
    }

    fn is_leader(&self, w: Window) -> bool {
        self.apps()
            .iter()
            .any(|(&icon, h)| h.app.leader == w && icon != w)
    }

    fn describe(&self, icon: Window, leader: Window) -> Option<DockApp> {
        let geometry = self.conn.get_geometry(icon).ok()?.reply().ok()?;
        self.describe_with(icon, leader, &geometry)
    }

    fn describe_with(
        &self,
        icon: Window,
        leader: Window,
        geometry: &x11rb::protocol::xproto::GetGeometryReply,
    ) -> Option<DockApp> {
        let class = self
            .property(leader, AtomEnum::WM_CLASS.into(), 256)
            .map(|d| dockapp::strings(&d))
            .unwrap_or_default();
        Some(DockApp {
            icon,
            leader,
            instance: class.first().cloned().unwrap_or_default(),
            class: class.get(1).cloned().unwrap_or_default(),
            command: self
                .property(leader, AtomEnum::WM_COMMAND.into(), 4096)
                .map(|d| dockapp::strings(&d))
                .unwrap_or_default(),
            pid: self
                .property(leader, self.net_wm_pid, 1)
                .and_then(|d| dockapp::words(&d).first().copied()),
            machine: self
                .property(leader, AtomEnum::WM_CLIENT_MACHINE.into(), 256)
                .and_then(|d| dockapp::strings(&d).into_iter().next()),
            width: geometry.width as u32,
            height: geometry.height as u32,
            argb: geometry.depth == 32,
            takes_clicks: self.listens(icon, EventMask::BUTTON_PRESS, true),
            widget: self
                .property(leader, self.paw_widget, 64)
                .and_then(|d| dockapp::widget_hints(&dockapp::words(&d))),
        })
    }

    /// Whether some client listens for `mask` on `w` (or, `deep`, on a
    /// window inside it).
    fn listens(&self, w: Window, mask: EventMask, deep: bool) -> bool {
        let Some(a) = self
            .conn
            .get_window_attributes(w)
            .ok()
            .and_then(|c| c.reply().ok())
        else {
            return false;
        };
        if a.all_event_masks & mask != EventMask::NO_EVENT {
            return true;
        }
        deep && self
            .conn
            .query_tree(w)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|t| t.children.iter().any(|&c| self.listens(c, mask, true)))
    }

    /// Reads the pictures of the dockapps that changed.
    fn capture(&self) {
        let dirty: Vec<(Window, Window, u8, u32, u32)> = self
            .apps()
            .iter_mut()
            .filter(|(_, h)| h.dirty && h.mapped)
            .map(|(&icon, h)| {
                h.dirty = false;
                (icon, h.holder, h.depth, h.app.width, h.app.height)
            })
            .collect();
        for (icon, holder, depth, width, height) in dirty {
            match self.read(holder, depth, width, height) {
                Ok(frame) => {
                    if let Some(h) = self.apps().get_mut(&icon) {
                        h.frame = Some(Arc::new(frame));
                    }
                    self.send(DockEvent::Changed(icon));
                }
                Err(err) => log::debug!("dockapps: 0x{icon:x} not read: {err}"),
            }
        }
    }

    fn read(&self, holder: Window, depth: u8, width: u32, height: u32) -> anyhow::Result<Frame> {
        let c = &self.conn;
        let (width, height) = (width.max(1), height.max(1));
        let pixmap = c.generate_id()?;
        c.composite_name_window_pixmap(holder, pixmap)?;
        let image = c
            .get_image(
                ImageFormat::Z_PIXMAP,
                pixmap,
                0,
                0,
                width as u16,
                height as u16,
                !0,
            )?
            .reply();
        let _ = c.free_pixmap(pixmap);
        let image = image?;
        if self.bpp.get(&depth) != Some(&32) {
            anyhow::bail!("{depth}-bit pictures are not read");
        }
        let mut bgra = image.data;
        bgra.truncate(width as usize * height as usize * 4);
        if bgra.len() < width as usize * height as usize * 4 {
            anyhow::bail!("short image");
        }
        if depth != 32 {
            bgra.as_chunks_mut::<4>()
                .0
                .iter_mut()
                .for_each(|p| p[3] = 0xff);
        }
        Ok(Frame {
            serial: SERIAL.fetch_add(1, Ordering::Relaxed),
            width,
            height,
            bgra,
        })
    }

    fn pointer(
        &self,
        icon: Window,
        what: Pointer,
        x: i32,
        y: i32,
        mods: u16,
    ) -> anyhow::Result<()> {
        let c = &self.conn;
        let (x, y) = (
            x.clamp(-0x7fff, 0x7fff) as i16,
            y.clamp(-0x7fff, 0x7fff) as i16,
        );
        let mut apps = self.apps();
        let Some(h) = apps.get_mut(&icon) else {
            return Ok(());
        };
        // Bits of the buttons held, as before this event.
        let state = mods & 0xff | h.buttons;
        let (root_x, root_y) = if self.tray.is_some() {
            let pointer = c.query_pointer(self.root)?.reply()?;
            (pointer.root_x, pointer.root_y)
        } else {
            (AWAY.saturating_add(x), AWAY.saturating_add(y))
        };
        match what {
            Pointer::Press(b) | Pointer::Release(b) => {
                let press = matches!(what, Pointer::Press(_));
                let bit = 0x80u16 << b.clamp(1, 5);
                let mask = if press {
                    EventMask::BUTTON_PRESS
                } else {
                    EventMask::BUTTON_RELEASE
                };
                let target = match (press, h.grab) {
                    (false, Some(g)) => Some(g),
                    _ => {
                        drop(apps);
                        let t = self.target(icon, x, y, mask);
                        apps = self.apps();
                        t
                    }
                };
                let Some(h) = apps.get_mut(&icon) else {
                    return Ok(());
                };
                if press {
                    h.buttons |= bit;
                    h.grab = h.grab.or(target);
                } else {
                    h.buttons &= !bit;
                    if h.buttons == 0 {
                        h.grab = None;
                    }
                }
                drop(apps);
                let Some(target) = target else {
                    return Ok(());
                };
                let at = c.translate_coordinates(icon, target, x, y)?.reply()?;
                let event = ButtonPressEvent {
                    response_type: if press { 4 } else { 5 },
                    detail: b,
                    sequence: 0,
                    time: CURRENT_TIME,
                    root: self.root,
                    event: target,
                    child: NONE,
                    root_x,
                    root_y,
                    event_x: at.dst_x,
                    event_y: at.dst_y,
                    state: KeyButMask::from(state),
                    same_screen: true,
                };
                c.send_event(false, target, mask, event)?;
            }
            Pointer::Move => {
                let enter = !h.inside;
                h.inside = true;
                let grab = h.grab;
                let held = h.buttons != 0;
                drop(apps);
                if enter && self.listens(icon, EventMask::ENTER_WINDOW, false) {
                    let event = crossing(7, self.root, icon, x, y, root_x, root_y, state);
                    c.send_event(false, icon, EventMask::ENTER_WINDOW, event)?;
                }
                let mask = if held {
                    EventMask::POINTER_MOTION
                        | EventMask::BUTTON_MOTION
                        | EventMask::BUTTON1_MOTION
                        | EventMask::BUTTON2_MOTION
                        | EventMask::BUTTON3_MOTION
                } else {
                    EventMask::POINTER_MOTION
                };
                let target = match grab {
                    Some(g) => Some(g),
                    None => self.target(icon, x, y, mask),
                };
                let Some(target) = target else {
                    return Ok(());
                };
                let at = c.translate_coordinates(icon, target, x, y)?.reply()?;
                let event = MotionNotifyEvent {
                    response_type: 6,
                    detail: x11rb::protocol::xproto::Motion::NORMAL,
                    sequence: 0,
                    time: CURRENT_TIME,
                    root: self.root,
                    event: target,
                    child: NONE,
                    root_x,
                    root_y,
                    event_x: at.dst_x,
                    event_y: at.dst_y,
                    state: KeyButMask::from(state),
                    same_screen: true,
                };
                c.send_event(false, target, mask, event)?;
            }
            Pointer::Leave => {
                let was = std::mem::replace(&mut h.inside, false);
                drop(apps);
                if was && self.listens(icon, EventMask::LEAVE_WINDOW, false) {
                    let event = crossing(8, self.root, icon, x, y, root_x, root_y, state);
                    c.send_event(false, icon, EventMask::LEAVE_WINDOW, event)?;
                }
            }
        }
        Ok(())
    }

    /// The window an event of `mask` at (`x`, `y`) of `icon` goes to, as
    /// the server would choose it: the deepest window there, else the
    /// nearest one around it that some client listens on for it.
    fn target(&self, icon: Window, x: i16, y: i16, mask: EventMask) -> Option<Window> {
        let mut path = vec![icon];
        let mut at = icon;
        while path.len() < 16 {
            let r = self
                .conn
                .translate_coordinates(icon, at, x, y)
                .ok()?
                .reply()
                .ok()?;
            if r.child == NONE {
                break;
            }
            at = r.child;
            path.push(at);
        }
        path.into_iter()
            .rev()
            .find(|&w| self.listens(w, mask, false))
    }
}

#[allow(clippy::too_many_arguments)]
fn crossing(
    response_type: u8,
    root: Window,
    event: Window,
    x: i16,
    y: i16,
    root_x: i16,
    root_y: i16,
    state: u16,
) -> EnterNotifyEvent {
    EnterNotifyEvent {
        response_type,
        detail: NotifyDetail::ANCESTOR,
        sequence: 0,
        time: CURRENT_TIME,
        root,
        event,
        child: NONE,
        root_x,
        root_y,
        event_x: x,
        event_y: y,
        state: KeyButMask::from(state),
        mode: NotifyMode::NORMAL,
        same_screen_focus: 1,
    }
}
