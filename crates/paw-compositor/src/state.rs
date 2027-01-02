//! What the compositor has: windows, panels, outputs, and what is done to
//! them. Windows are kept bottom to top; places are logical, across outputs.

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Instant;

use paw_wayland::ipc::{self, Rect};
use smithay::desktop::{LayerSurface, PopupManager, Window};
use smithay::input::keyboard::XkbConfig;
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatState};
use smithay::output::Output;
use smithay::reexports::calloop::{LoopHandle, LoopSignal};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Size};
use smithay::wayland::compositor::{CompositorClientState, CompositorState, with_states};
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::dmabuf::DmabufState;
use smithay::wayland::foreign_toplevel_list::{ForeignToplevelHandle, ForeignToplevelListState};
use smithay::wayland::fractional_scale::FractionalScaleManagerState;
use smithay::wayland::idle_inhibit::IdleInhibitManagerState;
use smithay::wayland::idle_notify::IdleNotifierState;
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::session_lock::SessionLockManagerState;
use smithay::wayland::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shell::xdg::{SurfaceCachedState, XdgShellState, XdgToplevelSurfaceData};
use smithay::wayland::shm::ShmState;
use smithay::wayland::single_pixel_buffer::SinglePixelBufferState;
use smithay::wayland::viewporter::ViewporterState;
use smithay::wayland::xdg_activation::XdgActivationState;

use crate::backend::Backend;
use crate::capture::Captures;
use crate::clipboard::Clipboard;
use crate::displays::Display;
use crate::effects::Effects;
use crate::frame::{self, Frames};
use crate::grabs::Resizing;
use crate::input::Input;
use crate::ipc::Hub;
use crate::lock::Lock;
use crate::render::Cursors;

/// How far outside of a window with our frame its edges are taken.
pub const EDGE: i32 = 6;

#[derive(Default)]
pub struct ClientState {
    /// Its process; the Wayland library knows it on Linux only.
    pub pid: i32,
    pub compositor: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

pub struct Win {
    pub id: u64,
    pub window: Window,
    /// Where the app's part (its window geometry) begins.
    pub loc: Point<i32, Logical>,
    /// It has shown something.
    pub mapped: bool,
    pub minimized: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    pub desktop: u32,
    /// The frame to go back to from maximized or full screen.
    pub restore: Option<Rect>,
    /// It is to be placed once it has shown its own size: it never had one.
    pub unplaced: bool,
    /// Being resized: what stays in place.
    pub resizing: Option<Resizing>,
    pub title: frame::Title,
    /// In the list of windows apps can take pictures of.
    pub listed: Option<ForeignToplevelHandle>,
}

impl Win {
    pub fn surface(&self) -> WlSurface {
        // Only Wayland windows are made here.
        self.window.toplevel().unwrap().wl_surface().clone()
    }

    /// Whether the title bar is ours to draw.
    pub fn framed(&self) -> bool {
        use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
        let top = self.window.toplevel().unwrap();
        !self.fullscreen && top.with_pending_state(|s| s.decoration_mode) == Some(Mode::ServerSide)
    }

    fn above(&self) -> i32 {
        if self.framed() { frame::HEIGHT } else { 0 }
    }

    pub fn inside(&self) -> Rect {
        let size = self.window.geometry().size;
        Rect::new(self.loc.x, self.loc.y, size.w, size.h)
    }

    /// All of it that shows, our title bar too.
    pub fn frame(&self) -> Rect {
        let (r, above) = (self.inside(), self.above());
        Rect::new(r.x, r.y - above, r.w, r.h + above)
    }

    pub fn names(&self) -> (String, String) {
        with_states(self.window.toplevel().unwrap().wl_surface(), |states| {
            let data = states.data_map.get::<XdgToplevelSurfaceData>();
            let data = data.map(|d| d.lock().unwrap());
            data.map(|d| {
                (
                    d.title.clone().unwrap_or_default(),
                    d.app_id.clone().unwrap_or_default(),
                )
            })
            .unwrap_or_default()
        })
    }

    fn limits(&self) -> (Size<i32, Logical>, Size<i32, Logical>) {
        with_states(self.window.toplevel().unwrap().wl_surface(), |states| {
            let mut cached = states.cached_state.get::<SurfaceCachedState>();
            let now = cached.current();
            (now.min_size, now.max_size)
        })
    }

    pub fn fits(&self, w: i32, h: i32) -> Size<i32, Logical> {
        let (min, max) = self.limits();
        let within = |v: i32, min: i32, max: i32| {
            let max = if max <= 0 { i32::MAX } else { max };
            v.max(min.max(1)).min(max.max(min).max(1))
        };
        (within(w, min.w, max.w), within(h, min.h, max.h)).into()
    }

    /// Asks the app for the size its frame of this size leaves it.
    pub fn ask_size(&self, w: i32, h: i32) {
        let size = self.fits(w, h - self.above());
        let top = self.window.toplevel().unwrap();
        top.with_pending_state(|s| s.size = Some(size));
        top.send_pending_configure();
    }
}

/// A panel (layer-shell): the shell's desktop, dock, menus, others' bars.
pub struct Panel {
    /// Numbered with the windows.
    pub id: u64,
    pub layer: LayerSurface,
    pub output: Output,
    pub mapped: bool,
    /// It has said what it wants: it can be told its size.
    pub committed: bool,
    /// Where our shell put it; else its anchors say.
    pub placed: Option<Rect>,
    /// Where it takes the pointer.
    pub shape: Option<Vec<Rect>>,
    pub under_docks: bool,
    /// It asked for the keyboard.
    pub focus: bool,
    pub glass: Option<ipc::Glass>,
    /// The one from its next commit on.
    pub next_glass: Option<Option<ipc::Glass>>,
}

/// What a surface was told before we knew it.
#[derive(Default)]
pub struct Told {
    pub placed: Option<Rect>,
    pub shape: Option<Vec<Rect>>,
    pub under_docks: bool,
    /// It asked for the keyboard.
    pub focus: bool,
    pub glass: Option<ipc::Glass>,
}

pub struct Protocols {
    pub compositor: CompositorState,
    pub xdg_shell: XdgShellState,
    pub layer_shell: WlrLayerShellState,
    pub shm: ShmState,
    pub dmabuf: DmabufState,
    pub seat: SeatState<Paw>,
    pub window_list: ForeignToplevelListState,
    pub data_device: DataDeviceState,
    pub primary_selection: PrimarySelectionState,
    pub lock: SessionLockManagerState,
    pub idle: IdleNotifierState<Paw>,
    pub activation: XdgActivationState,
    // Their globals live as long as these do.
    _decoration: XdgDecorationState,
    _outputs: OutputManagerState,
    _viewporter: ViewporterState,
    _scale: FractionalScaleManagerState,
    _cursor_shape: CursorShapeManagerState,
    _pixel: SinglePixelBufferState,
    _constraints: PointerConstraintsState,
    _relative: RelativePointerManagerState,
    _inhibit: IdleInhibitManagerState,
}

pub struct Paw {
    pub start: Instant,
    pub dh: DisplayHandle,
    pub handle: LoopHandle<'static, Paw>,
    pub signal: LoopSignal,
    pub protocols: Protocols,
    pub seat: Seat<Paw>,
    pub popups: PopupManager,

    /// Taken out while it draws.
    pub backend: Option<Backend>,
    /// The primary one first.
    pub outputs: Vec<Output>,
    /// The real displays, whose areas `outputs` are.
    pub displays: Vec<Display>,
    pub last_area: u32,
    /// Bottom to top.
    pub windows: Vec<Win>,
    /// In the order they came; [`Paw::panels_on`] by layer.
    pub panels: Vec<Panel>,
    /// The app window in front: it stays so while a panel has the keyboard.
    pub active: Option<u64>,
    /// A panel that was clicked, or opened asking for the keyboard.
    pub panel_focus: Vec<WlSurface>,
    pub next_id: u64,
    pub desktops: Vec<String>,
    pub desktop: u32,
    /// The windows put away to show the desktop.
    pub put_away: Option<Vec<u64>>,

    pub cursor: CursorImageStatus,
    pub cursors: Cursors,
    pub clipboard: Option<Clipboard>,
    pub copies: u32,
    pub locked: Option<Lock>,
    /// What asked for the screen to stay on: a film.
    pub awake: Vec<WlSurface>,
    pub effects: Effects,
    pub dnd_icon: Option<WlSurface>,
    pub input: Input,
    pub frames: Frames,
    pub hub: Hub,
    pub captures: Captures,
    /// The render node, and the layouts it draws XRGB pictures in, for
    /// apps' own buffers.
    pub gpu_buffers: Option<(u64, Vec<u64>)>,
    /// Surfaces by their client's pid and number there, for the shell.
    pub surfaces: HashMap<(i32, u32), WlSurface>,
    pub told: HashMap<(i32, u32), Told>,
    /// Something is to be drawn.
    pub dirty: bool,
    /// What the shell is told of may have changed.
    pub changed: bool,
    /// What lies under the pointer may have changed.
    pub pointer_stale: bool,
}

impl Paw {
    pub fn new(
        dh: DisplayHandle,
        handle: LoopHandle<'static, Paw>,
        signal: LoopSignal,
        layouts: &XkbConfig<'_>,
        hub: Hub,
    ) -> anyhow::Result<Paw> {
        let mut seats = SeatState::new();
        let mut seat = seats.new_wl_seat(&dh, "seat0");
        seat.add_keyboard(layouts.clone(), 400, 30)
            .map_err(|err| anyhow::anyhow!("keyboard layouts: {err}"))?;
        seat.add_pointer();
        crate::menus::announce(&dh);
        crate::capture::announce(&dh);
        let protocols = Protocols {
            compositor: CompositorState::new_v6::<Paw>(&dh),
            xdg_shell: XdgShellState::new::<Paw>(&dh),
            layer_shell: WlrLayerShellState::new::<Paw>(&dh),
            shm: ShmState::new::<Paw>(&dh, vec![]),
            dmabuf: DmabufState::new(),
            seat: seats,
            window_list: ForeignToplevelListState::new::<Paw>(&dh),
            data_device: DataDeviceState::new::<Paw>(&dh),
            primary_selection: PrimarySelectionState::new::<Paw>(&dh),
            lock: SessionLockManagerState::new::<Paw, _>(&dh, |_| true),
            idle: IdleNotifierState::new(&dh, handle.clone()),
            activation: XdgActivationState::new::<Paw>(&dh),
            _decoration: XdgDecorationState::new::<Paw>(&dh),
            _outputs: OutputManagerState::new_with_xdg_output::<Paw>(&dh),
            _viewporter: ViewporterState::new::<Paw>(&dh),
            _scale: FractionalScaleManagerState::new::<Paw>(&dh),
            _cursor_shape: CursorShapeManagerState::new::<Paw>(&dh),
            _pixel: SinglePixelBufferState::new::<Paw>(&dh),
            _constraints: PointerConstraintsState::new::<Paw>(&dh),
            _relative: RelativePointerManagerState::new::<Paw>(&dh),
            _inhibit: IdleInhibitManagerState::new::<Paw>(&dh),
        };
        Ok(Paw {
            start: Instant::now(),
            dh,
            handle,
            signal,
            protocols,
            seat,
            popups: PopupManager::default(),
            backend: None,
            outputs: Vec::new(),
            displays: Vec::new(),
            last_area: 0,
            windows: Vec::new(),
            panels: Vec::new(),
            active: None,
            panel_focus: Vec::new(),
            next_id: 1,
            desktops: vec!["Desktop 1".into()],
            desktop: 0,
            put_away: None,
            cursor: CursorImageStatus::default_named(),
            cursors: Cursors::default(),
            clipboard: None,
            copies: 0,
            locked: None,
            awake: Vec::new(),
            effects: Effects::default(),
            dnd_icon: None,
            input: Input::default(),
            frames: Frames::default(),
            hub,
            captures: Captures::default(),
            gpu_buffers: None,
            surfaces: HashMap::new(),
            told: HashMap::new(),
            dirty: true,
            changed: true,
            pointer_stale: false,
        })
    }

    pub fn client_state(stream: &UnixStream) -> Arc<ClientState> {
        Arc::new(ClientState {
            pid: paw_x11::process::at_other_end(stream).unwrap_or(0) as i32,
            ..Default::default()
        })
    }

    // Outputs.

    pub fn output_rect(output: &Output) -> Rect {
        let at = output.current_location();
        let size = output.current_mode().map_or((0, 0).into(), |m| m.size);
        let size = output.current_transform().transform_size(size);
        let size = size
            .to_f64()
            .to_logical(output.current_scale().fractional_scale())
            .to_i32_round::<i32>();
        Rect::new(at.x, at.y, size.w, size.h)
    }

    /// All outputs together.
    pub fn whole(&self) -> Rect {
        let all = self.outputs.iter().map(Self::output_rect);
        all.reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            let (r, d) = ((a.x + a.w).max(b.x + b.w), (a.y + a.h).max(b.y + b.h));
            Rect::new(x, y, r - x, d - y)
        })
        .unwrap_or_default()
    }

    /// Gives a panel the keyboard; those that had it before have it again
    /// when this one goes (a menu, after its submenu).
    pub fn focus_panel(&mut self, surface: WlSurface) {
        self.panel_focus.retain(|s| *s != surface);
        self.panel_focus.push(surface);
        self.refocus();
    }

    /// The output with a point, else the primary.
    pub fn output_at(&self, x: i32, y: i32) -> Option<&Output> {
        let it = |o: &&Output| Self::output_rect(o).contains(x, y);
        self.outputs.iter().find(it).or(self.outputs.first())
    }

    /// The output most of a window is on, by its middle.
    pub fn output_of(&self, frame: Rect) -> Rect {
        let (x, y) = frame.middle();
        self.output_at(x, y)
            .map(Self::output_rect)
            .unwrap_or_default()
    }

    pub fn pointer_at(&self) -> Point<f64, Logical> {
        self.seat.get_pointer().unwrap().current_location()
    }

    /// An output came, went or changed: everything is placed again.
    pub fn outputs_changed(&mut self) {
        for i in 0..self.panels.len() {
            if !self.outputs.contains(&self.panels[i].output) {
                match self.outputs.first() {
                    Some(first) => self.panels[i].output = first.clone(),
                    None => continue,
                }
            }
            if self.panels[i].committed {
                self.lay_out(i);
            }
        }
        self.fit_lock();
        let whole = self.whole();
        for i in 0..self.windows.len() {
            let win = &self.windows[i];
            let frame = win.frame();
            let on = self.output_of(frame);
            if win.maximized || win.fullscreen {
                self.set_frame(i, on);
            } else {
                let (x, y) = frame.middle();
                if !whole.contains(x, y) {
                    let at = Rect::new(on.x + 40, on.y + 60, frame.w, frame.h);
                    self.set_frame(i, at);
                }
            }
        }
        self.touch();
    }

    /// Something changed that shows.
    pub fn touch(&mut self) {
        self.dirty = true;
        self.changed = true;
        self.pointer_stale = true;
    }

    // Windows.

    pub fn index(&self, id: u64) -> Option<usize> {
        self.windows.iter().position(|w| w.id == id)
    }

    pub fn index_of(&self, surface: &WlSurface) -> Option<usize> {
        self.windows.iter().position(|w| w.surface() == *surface)
    }

    pub fn is_shown(&self, win: &Win) -> bool {
        win.mapped && !win.minimized && win.desktop == self.desktop
    }

    pub fn add_window(&mut self, window: Window) {
        let id = self.next_id;
        self.next_id += 1;
        self.windows.push(Win {
            id,
            window,
            loc: (0, 0).into(),
            mapped: false,
            minimized: false,
            maximized: false,
            fullscreen: false,
            desktop: self.desktop,
            restore: None,
            unplaced: false,
            resizing: None,
            title: frame::Title::default(),
            listed: None,
        });
    }

    /// The window's first picture: it comes to the front.
    pub fn map_window(&mut self, index: usize) {
        let win = &self.windows[index];
        let id = win.id;
        let told = Self::key(&win.surface()).and_then(|key| self.told.remove(&key));
        if win.maximized || win.fullscreen {
            // Asked for before it showed: it has that size by now.
            let output = self.output_of(win.frame());
            let win = &mut self.windows[index];
            win.loc = (output.x, output.y + win.above()).into();
        } else {
            self.place(index);
            if let Some(placed) = told.and_then(|t| t.placed) {
                let win = &mut self.windows[index];
                win.loc = (placed.x, placed.y + win.above()).into();
            }
        }
        self.windows[index].mapped = true;
        self.activate(id);
        self.touch();
    }

    /// Puts a new window in the middle of the output with the pointer, or of
    /// its parent.
    pub fn place(&mut self, index: usize) {
        let win = &self.windows[index];
        let (id, frame) = (win.id, win.frame());
        let parent = win.window.toplevel().unwrap().parent();
        let parent = parent.and_then(|p| self.index_of(&p));
        let pointer = self.pointer_at();
        let output = self.output_at(pointer.x as i32, pointer.y as i32);
        let output = output.map(Self::output_rect).unwrap_or_default();
        let around = parent.map_or(output, |p| self.windows[p].frame());
        let mut at = (
            around.x + (around.w - frame.w) / 2,
            around.y + (around.h - frame.h) / 2,
        );
        // Not exactly over another one.
        while parent.is_none()
            && self.windows.iter().any(|w| {
                let f = w.frame();
                w.id != id && self.is_shown(w) && (f.x, f.y) == at
            })
        {
            at = (at.0 + 28, at.1 + 28);
        }
        at.0 = at.0.min(output.x + output.w - frame.w).max(output.x);
        at.1 = at.1.min(output.y + output.h - frame.h).max(output.y);
        let win = &mut self.windows[index];
        win.loc = (at.0, at.1 + win.above()).into();
        win.unplaced = false;
        self.touch();
    }

    pub fn remove_window(&mut self, index: usize) {
        let win = self.windows.remove(index);
        if let Some(listed) = &win.listed {
            self.protocols.window_list.remove_toplevel(listed);
        }
        if self.active == Some(win.id) {
            self.activate_next();
        }
        self.touch();
    }

    /// The topmost window left takes over, one of the same app first if it
    /// was the parent.
    pub fn activate_next(&mut self) {
        let next = self.windows.iter().rev().find(|w| self.is_shown(w));
        match next.map(|w| w.id) {
            Some(id) => self.activate(id),
            None => {
                self.active = None;
                self.refocus();
            }
        }
        self.touch();
    }

    /// To the top, with the windows that belong to it.
    pub fn raise(&mut self, id: u64) {
        let Some(index) = self.index(id) else {
            return;
        };
        let surface = self.windows[index].surface();
        let win = self.windows.remove(index);
        self.windows.push(win);
        let of_it = |w: &Win| w.window.toplevel().unwrap().parent().as_ref() == Some(&surface);
        let children: Vec<u64> = self
            .windows
            .iter()
            .filter(|w| of_it(w))
            .map(|w| w.id)
            .collect();
        for child in children.into_iter().filter(|c| *c != id) {
            self.raise(child);
        }
        self.touch();
    }

    /// To the front with the keyboard, from wherever it is.
    pub fn activate(&mut self, id: u64) {
        let Some(index) = self.index(id) else {
            return;
        };
        self.windows[index].minimized = false;
        if self.windows[index].mapped {
            self.desktop = self.windows[index].desktop;
        }
        self.put_away = None;
        self.raise(id);
        self.active = Some(id);
        self.panel_focus.clear();
        self.refocus();
    }

    pub fn minimize(&mut self, id: u64) {
        if let Some(index) = self.index(id) {
            self.windows[index].minimized = true;
            if self.active == Some(id) {
                self.activate_next();
            }
            self.touch();
        }
    }

    /// Its frame exactly there (what the app makes of the size aside).
    pub fn set_frame(&mut self, index: usize, frame: Rect) {
        let win = &mut self.windows[index];
        win.loc = (frame.x, frame.y + win.above()).into();
        win.ask_size(frame.w, frame.h);
        self.touch();
    }

    pub fn set_maximized(&mut self, id: u64, on: bool) {
        self.set_state(id, on, false, None);
    }

    pub fn set_fullscreen(&mut self, id: u64, on: bool) {
        self.set_state(id, on, true, None);
    }

    /// On this output, by the app's wish.
    pub fn set_fullscreen_on(&mut self, id: u64, output: Option<Rect>) {
        self.set_state(id, true, true, output);
    }

    fn set_state(&mut self, id: u64, on: bool, full: bool, wish: Option<Rect>) {
        let Some(index) = self.index(id) else {
            return;
        };
        let before = self.windows[index].frame();
        let win = &mut self.windows[index];
        if !win.maximized && !win.fullscreen && on && win.mapped {
            win.restore = Some(before);
        }
        if full {
            win.fullscreen = on;
        } else {
            win.maximized = on;
        }
        let (maximized, fullscreen) = (win.maximized, win.fullscreen);
        win.window.toplevel().unwrap().with_pending_state(|s| {
            for (state, on) in [
                (xdg_toplevel::State::Maximized, maximized),
                (xdg_toplevel::State::Fullscreen, fullscreen),
            ] {
                if on {
                    s.states.set(state);
                } else {
                    s.states.unset(state);
                }
            }
        });
        if maximized || fullscreen {
            let output = if let Some(wish) = wish {
                wish
            } else if self.windows[index].mapped {
                self.output_of(before)
            } else {
                let at = self.pointer_at();
                self.output_of(Rect::new(at.x as i32, at.y as i32, 0, 0))
            };
            self.set_frame(index, output);
        } else if let Some(restore) = self.windows[index].restore.take() {
            self.set_frame(index, restore);
        } else {
            // Never had another size: its own, whatever that is.
            self.windows[index].unplaced = self.windows[index].mapped;
            let top = self.windows[index].window.toplevel().unwrap();
            top.with_pending_state(|s| s.size = None);
            top.send_pending_configure();
        }
        self.touch();
    }

    /// Half of its output, as the arrows with Super ask.
    pub fn snap(&mut self, id: u64, right: bool) {
        let Some(index) = self.index(id) else {
            return;
        };
        if self.windows[index].maximized {
            self.set_maximized(id, false);
        }
        let out = self.output_of(self.windows[index].frame());
        let half = out.w / 2;
        let x = if right { out.x + half } else { out.x };
        self.set_frame(index, Rect::new(x, out.y, half, out.h));
    }

    pub fn switch_desktop(&mut self, index: u32) {
        if index >= self.desktops.len() as u32 || index == self.desktop {
            return;
        }
        self.desktop = index;
        self.put_away = None;
        self.activate_next();
    }

    pub fn set_desktops(&mut self, count: u32) {
        let count = count.clamp(1, 32) as usize;
        while self.desktops.len() < count {
            let name = format!("Desktop {}", self.desktops.len() + 1);
            self.desktops.push(name);
        }
        self.desktops.truncate(count);
        let last = count as u32 - 1;
        for win in &mut self.windows {
            win.desktop = win.desktop.min(last);
        }
        if self.desktop > last {
            self.desktop = last;
            self.activate_next();
        }
        self.touch();
    }

    pub fn show_desktop(&mut self, show: bool) {
        if show && self.put_away.is_none() {
            let shown = self.windows.iter().filter(|w| self.is_shown(w));
            let ids: Vec<u64> = shown.map(|w| w.id).collect();
            for id in &ids {
                let index = self.index(*id).unwrap();
                self.windows[index].minimized = true;
            }
            self.activate_next();
            self.put_away = Some(ids);
        } else if !show && let Some(ids) = self.put_away.take() {
            for id in &ids {
                if let Some(index) = self.index(*id) {
                    self.windows[index].minimized = false;
                }
            }
            self.activate_next();
        }
        self.touch();
    }

    // Panels.

    /// Those of a layer, front to back.
    pub fn panels_on(&self, layer: Layer) -> impl Iterator<Item = &Panel> {
        let on = move |p: &&Panel| {
            let own = if p.under_docks && p.layer.layer() == Layer::Overlay {
                Layer::Top
            } else {
                p.layer.layer()
            };
            p.mapped && own == layer
        };
        // Top to bottom: the later over the earlier, but those that go under
        // the docks below them all.
        let (over, under) = (self.panels.iter().rev(), self.panels.iter().rev());
        (over.filter(|p| !p.under_docks))
            .chain(under.filter(|p| p.under_docks))
            .filter(on)
    }

    /// Where a panel is.
    pub fn panel_rect(panel: &Panel) -> Rect {
        let out = Self::output_rect(&panel.output);
        let state = panel.layer.cached_state();
        let (mut w, mut h) = (state.size.w, state.size.h);
        let (a, m) = (state.anchor, state.margin);
        if let Some(placed) = panel.placed {
            if placed.w > 0 && placed.h > 0 {
                return placed;
            }
            return Rect::new(placed.x, placed.y, w, h);
        }
        let place = |size: &mut i32, all: i32, near: bool, far: bool, before: i32, after: i32| {
            if *size == 0 {
                *size = (all - before - after).max(1);
            }
            match (near, far) {
                (true, false) => before,
                (false, true) => all - *size - after,
                _ => before + (all - before - after - *size) / 2,
            }
        };
        let (left, right) = (a.contains(Anchor::LEFT), a.contains(Anchor::RIGHT));
        let (top, bottom) = (a.contains(Anchor::TOP), a.contains(Anchor::BOTTOM));
        let x = place(&mut w, out.w, left, right, m.left, m.right);
        let y = place(&mut h, out.h, top, bottom, m.top, m.bottom);
        Rect::new(out.x + x, out.y + y, w, h)
    }

    /// Tells a panel its size.
    pub fn lay_out(&mut self, index: usize) {
        let panel = &self.panels[index];
        let rect = Self::panel_rect(panel);
        let surface = panel.layer.layer_surface();
        surface.with_pending_state(|s| s.size = Some((rect.w, rect.h).into()));
        surface.send_pending_configure();
        self.dirty = true;
        self.pointer_stale = true;
    }

    // The keyboard.

    /// Gives the keyboard to whom it is due: a panel that wants all of it,
    /// one that was clicked, or the active window.
    pub fn refocus(&mut self) {
        let keyboard = self.seat.get_keyboard().unwrap();
        if self.is_locked() {
            let focus = self.lock_focus();
            keyboard.set_focus(self, focus, SERIAL_COUNTER.next_serial());
            self.touch();
            return;
        }
        let demands = |p: &&Panel| {
            p.layer.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive
        };
        let exclusive = self
            .panels_on(Layer::Overlay)
            .find(demands)
            .or_else(|| self.panels_on(Layer::Top).find(demands))
            .map(|p| p.layer.wl_surface().clone());
        let asked = self.panels.iter().rev().find(|p| p.focus && p.mapped);
        let asked = asked.map(|p| p.layer.wl_surface().clone());
        let clicked = self.panel_focus.iter().rev().find(|s| {
            let it = |p: &Panel| p.mapped && p.layer.wl_surface() == *s;
            self.panels.iter().any(it)
        });
        let clicked = clicked.cloned();
        let active = self.active.and_then(|id| self.index(id));
        let active = active.map(|i| self.windows[i].surface());
        for win in &self.windows {
            win.window.set_activated(Some(win.id) == self.active);
            let top = win.window.toplevel().unwrap();
            if top.is_initial_configure_sent() {
                top.send_pending_configure();
            }
        }
        // An app's own menu has it for now.
        if !keyboard.is_grabbed() {
            let focus = exclusive.or(asked).or(clicked).or(active);
            keyboard.set_focus(self, focus, SERIAL_COUNTER.next_serial());
        }
        self.touch();
    }

    // For the shell.

    pub fn key(surface: &WlSurface) -> Option<(i32, u32)> {
        Some((Self::pid(surface)?, surface.id().protocol_id()))
    }

    pub fn pid(surface: &WlSurface) -> Option<i32> {
        Some(surface.client()?.get_data::<ClientState>()?.pid)
    }

    pub fn snapshot(&self) -> ipc::State {
        let outputs = self.outputs.iter().enumerate().map(|(i, o)| ipc::Output {
            id: o.user_data().get::<OutputId>().map_or(0, |id| id.0),
            name: o.name(),
            rect: Self::output_rect(o),
            scale: o.current_scale().fractional_scale(),
            primary: i == 0,
        });
        let windows = self.windows.iter().filter(|w| w.mapped).map(|w| {
            let (title, app_id) = w.names();
            let (pid, surface) = Self::key(&w.surface()).unwrap_or_default();
            ipc::Window {
                id: w.id,
                title,
                app_id,
                pid,
                surface,
                rect: w.frame(),
                inside: w.inside(),
                minimized: w.minimized,
                maximized: w.maximized,
                fullscreen: w.fullscreen,
                desktop: w.desktop,
                menu: crate::menus::of(&w.surface()),
            }
        });
        let panels = self.panels.iter().filter(|p| p.mapped).filter_map(|p| {
            let kind = match p.layer.namespace() {
                "pawshell-desktop" => ipc::PanelKind::Desktop,
                "pawshell-dock" => ipc::PanelKind::Dock,
                _ => return None,
            };
            Some(ipc::Panel {
                id: p.id,
                kind,
                pid: Self::pid(p.layer.wl_surface()).unwrap_or_default(),
                rect: Self::panel_rect(p),
            })
        });
        let (layouts, layout) = self.input.layouts.clone();
        ipc::State {
            outputs: outputs.collect(),
            copies: self.copies,
            displays: self.displays.iter().map(Display::describe).collect(),
            windows: windows.collect(),
            panels: panels.collect(),
            active: self.active,
            desktop: self.desktop,
            desktops: self.desktops.clone(),
            showing_desktop: self.put_away.is_some(),
            glass: self.effects.glass.works(),
            layouts,
            layout,
            touchpad: self.input.touchpads > 0,
        }
    }
}

/// An output's number, for the shell: the same for a connector all session.
pub struct OutputId(pub u32);

pub fn rectangle(r: Rect) -> Rectangle<i32, Logical> {
    Rectangle::new((r.x, r.y).into(), (r.w, r.h).into())
}
