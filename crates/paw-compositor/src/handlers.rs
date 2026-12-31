//! The Wayland protocols, as apps speak them.

use std::os::fd::OwnedFd;
use std::sync::Arc;

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::renderer::ImportDma;
use smithay::backend::renderer::utils::{on_commit_buffer_handler, with_renderer_surface_state};
use smithay::desktop::{
    LayerSurface as DesktopLayer, PopupKeyboardGrab, PopupKind, PopupManager, PopupPointerGrab,
    PopupUngrabStrategy, Window, find_popup_root_surface, get_popup_toplevel_coords,
};
use smithay::input::keyboard::LedState;
use smithay::input::pointer::{CursorImageStatus, Focus, PointerHandle};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::{self, ResizeEdge};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{Logical, Point, Serial};
use smithay::wayland::selection::{SelectionSource, SelectionTarget};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, get_parent, is_sync_subsurface,
    with_states,
};
use smithay::wayland::foreign_toplevel_list::{
    ForeignToplevelListHandler, ForeignToplevelListState,
};
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier};
use smithay::wayland::fractional_scale::{FractionalScaleHandler, with_fractional_scale};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::pointer_constraints::{PointerConstraintsHandler, with_pointer_constraint};
use smithay::wayland::selection::SelectionHandler;
use smithay::wayland::selection::data_device::{
    ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
    set_data_device_focus,
};
use smithay::wayland::selection::primary_selection::{
    PrimarySelectionHandler, PrimarySelectionState, set_primary_focus,
};
use smithay::wayland::shell::wlr_layer::{
    KeyboardInteractivity, Layer, LayerSurface, WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::wayland::tablet_manager::TabletSeatHandler;
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};

use crate::backend::Backend;
use crate::clipboard::{self, Clipboard};
use crate::grabs::{Edges, MoveGrab, ResizeGrab};
use crate::state::{ClientState, Panel, Paw, rectangle};

fn has_picture(surface: &WlSurface) -> bool {
    with_renderer_surface_state(surface, |s| s.buffer().is_some()).unwrap_or(false)
}

impl CompositorHandler for Paw {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.protocols.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        // Every client is let in with one.
        &client.get_data::<ClientState>().unwrap().compositor
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        if let Some(key) = Self::key(surface) {
            self.surfaces.insert(key, surface.clone());
        }
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        let number = surface.id().protocol_id();
        self.surfaces.retain(|_, s| s != surface);
        let known = &self.surfaces;
        self.told
            .retain(|key, _| key.1 != number || known.contains_key(key));
        if self.dnd_icon.as_ref() == Some(surface) {
            self.dnd_icon = None;
        }
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        self.dirty = true;
        if is_sync_subsurface(surface) {
            return;
        }
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        if let Some(index) = self.index_of(&root) {
            self.window_committed(index, root == *surface);
        } else if let Some(index) = self.panel_of(&root) {
            self.panel_committed(index);
        }
        self.popups.commit(surface);
        if let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface)
            && !popup.is_initial_configure_sent()
        {
            let _ = popup.send_configure();
        }
    }
}

impl Paw {
    fn window_committed(&mut self, index: usize, own: bool) {
        let win = &mut self.windows[index];
        win.window.on_commit();
        if !own {
            return;
        }
        let top = win.window.toplevel().unwrap();
        if !top.is_initial_configure_sent() {
            top.send_configure();
            return;
        }
        let states = top.current_state().states;
        let large = [
            xdg_toplevel::State::Maximized,
            xdg_toplevel::State::Fullscreen,
        ];
        let small = !large.iter().any(|s| states.contains(*s));
        let shows = has_picture(top.wl_surface());
        if win.unplaced && shows && small {
            self.place(index);
            return;
        }
        if shows && !win.mapped {
            self.map_window(index);
        } else if !shows && win.mapped {
            // Hidden; it may come back.
            let id = win.id;
            win.mapped = false;
            if self.active == Some(id) {
                self.activate_next();
            }
            self.touch();
        } else if win.mapped {
            win.keep_edges();
            self.changed = true;
        }
    }

    pub fn panel_of(&self, surface: &WlSurface) -> Option<usize> {
        let it = |p: &Panel| p.layer.wl_surface() == surface;
        self.panels.iter().position(it)
    }

    fn panel_committed(&mut self, index: usize) {
        self.panels[index].committed = true;
        let surface = self.panels[index].layer.wl_surface().clone();
        if let Some(told) = Self::key(&surface).and_then(|key| self.told.remove(&key)) {
            let panel = &mut self.panels[index];
            panel.placed = told.placed.or(panel.placed);
            panel.shape = told.shape;
            panel.under_docks = told.under_docks;
            panel.focus = told.focus;
            panel.glass = told.glass;
        }
        if let Some(glass) = self.panels[index].next_glass.take() {
            self.panels[index].glass = glass;
        }
        self.lay_out(index);
        let shows = has_picture(&surface);
        let panel = &mut self.panels[index];
        if shows != panel.mapped {
            panel.mapped = shows;
            let wants = panel.layer.cached_state().keyboard_interactivity;
            if shows && wants == KeyboardInteractivity::OnDemand {
                self.focus_panel(surface);
            } else {
                self.refocus();
            }
        }
    }

    /// Keeps an app's menu within the output it opens on.
    fn unconstrain(&self, popup: &PopupSurface) {
        let kind = PopupKind::Xdg(popup.clone());
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };
        let origin: Point<i32, Logical> = if let Some(i) = self.index_of(&root) {
            self.windows[i].loc
        } else if let Some(i) = self.panel_of(&root) {
            let rect = Self::panel_rect(&self.panels[i]);
            (rect.x, rect.y).into()
        } else {
            return;
        };
        let at = origin + get_popup_toplevel_coords(&kind);
        let Some(output) = self.output_at(at.x, at.y) else {
            return;
        };
        let mut target = rectangle(Self::output_rect(output));
        target.loc -= at;
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}

impl BufferHandler for Paw {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl ShmHandler for Paw {
    fn shm_state(&self) -> &ShmState {
        &self.protocols.shm
    }
}

impl DmabufHandler for Paw {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.protocols.dmabuf
    }

    fn dmabuf_imported(&mut self, _: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        let renderer = self.backend.as_mut().map(|b| b.renderer());
        if renderer.is_some_and(|r| r.import_dmabuf(&dmabuf, None).is_ok()) {
            let _ = notifier.successful::<Paw>();
        } else {
            notifier.failed();
        }
    }
}

impl XdgShellHandler for Paw {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.protocols.xdg_shell
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.add_window(Window::new_wayland_window(surface));
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if let Some(index) = self.index_of(surface.wl_surface()) {
            self.remove_window(index);
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        surface.with_pending_state(|state| state.geometry = positioner.get_geometry());
        self.unconstrain(&surface);
        if let Err(err) = self.popups.track_popup(PopupKind::Xdg(surface)) {
            log::warn!("a popup: {err}");
        }
    }

    fn popup_destroyed(&mut self, _surface: PopupSurface) {
        self.dirty = true;
        self.pointer_stale = true;
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain(&surface);
        surface.send_repositioned(token);
    }

    fn move_request(&mut self, surface: ToplevelSurface, _seat: WlSeat, serial: Serial) {
        if self.holds(surface.wl_surface(), serial)
            && let Some(index) = self.index_of(surface.wl_surface())
        {
            MoveGrab::start(self, self.windows[index].id, serial);
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: WlSeat,
        serial: Serial,
        edges: ResizeEdge,
    ) {
        if self.holds(surface.wl_surface(), serial)
            && let Some(index) = self.index_of(surface.wl_surface())
        {
            let edges = Edges::from_bits(edges as u32);
            ResizeGrab::start(self, self.windows[index].id, edges, serial);
        }
    }

    fn grab(&mut self, surface: PopupSurface, _seat: WlSeat, serial: Serial) {
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };
        let seat = self.seat.clone();
        let Ok(mut grab) = self.popups.grab_popup(root, kind, &seat, serial) else {
            return;
        };
        let before = grab.previous_serial().unwrap_or(serial);
        let keyboard = seat.get_keyboard().unwrap();
        if keyboard.is_grabbed() && !(keyboard.has_grab(serial) || keyboard.has_grab(before)) {
            grab.ungrab(PopupUngrabStrategy::All);
            return;
        }
        let pointer = seat.get_pointer().unwrap();
        if pointer.is_grabbed() && !(pointer.has_grab(serial) || pointer.has_grab(before)) {
            grab.ungrab(PopupUngrabStrategy::All);
            return;
        }
        keyboard.set_focus(self, grab.current_grab(), serial);
        keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.ask_state(&surface, |paw, id| paw.set_maximized(id, true));
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.ask_state(&surface, |paw, id| paw.set_maximized(id, false));
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, output: Option<WlOutput>) {
        let output = output.as_ref().and_then(Output::from_resource);
        let wish = output.as_ref().map(Self::output_rect);
        self.ask_state(&surface, |paw, id| paw.set_fullscreen_on(id, wish));
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.ask_state(&surface, |paw, id| paw.set_fullscreen(id, false));
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if let Some(index) = self.index_of(surface.wl_surface()) {
            self.minimize(self.windows[index].id);
        }
    }

    fn title_changed(&mut self, _surface: ToplevelSurface) {
        self.changed = true;
        self.dirty = true;
    }

    fn app_id_changed(&mut self, _surface: ToplevelSurface) {
        self.changed = true;
    }
}

impl Paw {
    /// The protocol wants an answer to each of these, changed or not.
    fn ask_state(&mut self, surface: &ToplevelSurface, change: impl FnOnce(&mut Paw, u64)) {
        if let Some(index) = self.index_of(surface.wl_surface()) {
            change(self, self.windows[index].id);
        }
        if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    /// Whether the button held was pressed in this app.
    fn holds(&self, surface: &WlSurface, serial: Serial) -> bool {
        let pointer = self.seat.get_pointer().unwrap();
        let start = pointer.grab_start_data().and_then(|d| d.focus);
        pointer.has_grab(serial)
            && start.is_some_and(|(focus, _)| focus.id().same_client_as(&surface.id()))
    }
}

impl XdgDecorationHandler for Paw {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        self.decorate(toplevel, Mode::ServerSide);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: Mode) {
        self.decorate(toplevel, mode);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.decorate(toplevel, Mode::ServerSide);
    }
}

impl Paw {
    fn decorate(&mut self, toplevel: ToplevelSurface, mode: Mode) {
        toplevel.with_pending_state(|state| state.decoration_mode = Some(mode));
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
        self.touch();
    }
}

impl WlrLayerShellHandler for Paw {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.protocols.layer_shell
    }

    fn new_layer_surface(
        &mut self,
        surface: LayerSurface,
        output: Option<WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        let output = output.as_ref().and_then(Output::from_resource);
        let Some(output) = output.or_else(|| self.outputs.first().cloned()) else {
            surface.send_close();
            return;
        };
        let id = self.next_id;
        self.next_id += 1;
        self.panels.push(Panel {
            id,
            layer: DesktopLayer::new(surface, namespace),
            output,
            mapped: false,
            committed: false,
            placed: None,
            shape: None,
            under_docks: false,
            focus: false,
            glass: None,
            next_glass: None,
        });
    }

    fn new_popup(&mut self, _parent: LayerSurface, popup: PopupSurface) {
        self.unconstrain(&popup);
    }

    fn layer_destroyed(&mut self, surface: LayerSurface) {
        self.panels.retain(|p| p.layer.layer_surface() != &surface);
        self.panel_focus.retain(|s| s != surface.wl_surface());
        self.refocus();
    }
}

impl SeatHandler for Paw {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Paw> {
        &mut self.protocols.seat
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor = image;
        self.dirty = true;
    }

    fn led_state_changed(&mut self, _seat: &Seat<Self>, leds: LedState) {
        if let Some(Backend::Drm(drm)) = &mut self.backend {
            drm.set_leds(leds);
        }
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let client = focused.and_then(|s| self.dh.get_client(s.id()).ok());
        set_data_device_focus(&self.dh, seat, client.clone());
        set_primary_focus(&self.dh, seat, client);
    }
}

impl TabletSeatHandler for Paw {}

impl SelectionHandler for Paw {
    /// Text set by the shell's X server.
    type SelectionUserData = Arc<str>;

    fn new_selection(
        &mut self,
        kind: SelectionTarget,
        source: Option<SelectionSource>,
        _seat: Seat<Self>,
    ) {
        if kind == SelectionTarget::Clipboard {
            self.clipboard = source.map(|s| Clipboard::App(s.mime_types()));
            self.copies += 1;
            self.changed = true;
        }
    }

    fn send_selection(
        &mut self,
        _kind: SelectionTarget,
        _mime: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        text: &Arc<str>,
    ) {
        clipboard::give(fd, text.clone());
    }
}

impl DataDeviceHandler for Paw {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.protocols.data_device
    }
}

impl PrimarySelectionHandler for Paw {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.protocols.primary_selection
    }
}

impl ClientDndGrabHandler for Paw {
    fn started(&mut self, _: Option<WlDataSource>, icon: Option<WlSurface>, _: Seat<Self>) {
        self.dnd_icon = icon;
        self.dirty = true;
    }

    fn dropped(&mut self, _target: Option<WlSurface>, _validated: bool, _seat: Seat<Self>) {
        self.dnd_icon = None;
        self.dirty = true;
    }
}

impl ServerDndGrabHandler for Paw {
    fn send(&mut self, _mime_type: String, _fd: OwnedFd, _seat: Seat<Self>) {}
}

impl OutputHandler for Paw {}

impl FractionalScaleHandler for Paw {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let scale = self.outputs.first();
        let scale = scale.map_or(1., |o| o.current_scale().fractional_scale());
        with_states(&surface, |states| {
            with_fractional_scale(states, |s| s.set_preferred_scale(scale));
        });
    }
}

impl PointerConstraintsHandler for Paw {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        if pointer.current_focus().as_ref() == Some(surface) {
            with_pointer_constraint(surface, pointer, |constraint| {
                if let Some(constraint) = constraint {
                    constraint.activate();
                }
            });
        }
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        let held = with_pointer_constraint(surface, pointer, |c| c.is_some_and(|c| c.is_active()));
        if held && let Some(index) = self.index_of(surface) {
            let win = &self.windows[index];
            let origin = win.loc - win.window.geometry().loc;
            pointer.set_location(origin.to_f64() + location);
        }
    }
}

impl ForeignToplevelListHandler for Paw {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.protocols.window_list
    }
}

impl XdgActivationHandler for Paw {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.protocols.activation
    }

    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        // Only for what the user just did in the app asking.
        let entered = self.seat.get_keyboard().unwrap().last_enter();
        data.serial.is_some_and(|(serial, _)| {
            entered.is_some_and(|entered| serial.is_no_older_than(&entered))
        })
    }

    fn request_activation(
        &mut self,
        _token: XdgActivationToken,
        data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        if data.timestamp.elapsed().as_secs() < 10
            && let Some(index) = self.index_of(&surface)
        {
            self.activate(self.windows[index].id);
        }
    }
}

/// Closes an app's open menus (a click elsewhere).
pub fn dismiss_popups(root: &WlSurface) {
    if let Some((popup, _)) = PopupManager::popups_for_surface(root).next() {
        let _ = PopupManager::dismiss_popup(root, &popup);
    }
}

smithay::delegate_compositor!(Paw);
smithay::delegate_shm!(Paw);
smithay::delegate_dmabuf!(Paw);
smithay::delegate_xdg_shell!(Paw);
smithay::delegate_xdg_decoration!(Paw);
smithay::delegate_layer_shell!(Paw);
smithay::delegate_seat!(Paw);
smithay::delegate_foreign_toplevel_list!(Paw);
smithay::delegate_cursor_shape!(Paw);
smithay::delegate_data_device!(Paw);
smithay::delegate_primary_selection!(Paw);
smithay::delegate_output!(Paw);
smithay::delegate_viewporter!(Paw);
smithay::delegate_fractional_scale!(Paw);
smithay::delegate_single_pixel_buffer!(Paw);
smithay::delegate_pointer_constraints!(Paw);
smithay::delegate_relative_pointer!(Paw);
smithay::delegate_xdg_activation!(Paw);
