//! X clients' windows on screen, with GPUI: each mapped top-level becomes a
//! GPUI window, and what the client drew into it (and into its
//! subwindows) is painted with GPUI's own primitives: quads for
//! rectangles, paths for lines, arcs and polygons, GPUI's text system for
//! core fonts, textures for PutImage. Pointer and keys go back as X events.
//!
//! One X pixel is one GPUI (logical) pixel: on a high-density display X
//! clients' windows come out at the size they would have at 96 dpi, and
//! their lines and text are drawn sharp at the real density.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Bounds, ContentMask, Context, Corners, CursorStyle, FocusHandle, Font,
    FontStyle, FontWeight, Hsla, InteractiveElement as _, Interactivity, IntoElement, KeyDownEvent,
    KeyUpEvent, LineCap, LineJoin, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, PathBuilder, PathStyle, Pixels, Point, Render, RenderImage,
    ScrollEvent, StatefulInteractiveElement as _, StrokeOptions, Styled as _, TextAlign, TextRun,
    TextSystem, TitlebarOptions, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, canvas, div, point, px, rgba, size,
};

use crate::draw::{Bitmap, Family, FontMetrics, FontSpec, Fonts, Op, Pen, halved};
use crate::{CursorShape, HostAction, HostEvent, Layer, ModState, Pointer, Server, TopLevel};

/// What happens to the dockapps the server shows: the host shows them as
/// widgets (by the window shown; see `Server::dockapp`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockAppEvent {
    Added(u32),
    /// Drawn into or resized: paint it again.
    Changed(u32),
    Gone(u32),
}

/// A tray icon or a desktop window from an X client of our server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XHostEvent {
    Tray(u32),
    TrayGone(u32),
    /// A desktop window (`HostEvent::Desktop`) came up, was drawn into,
    /// moved or restacked: lay the desktop windows out again
    /// (`Server::desktop_windows`).
    Desktop(u32),
    DesktopGone(u32),
    /// A client asks for a place of the host's (`Server::set_actions`).
    Action(HostAction),
}

/// Shows the server's X client windows from now on; dockapps go to
/// `dockapps`, tray icons and desktop windows to `host`.
pub fn attach(
    server: Server,
    cx: &mut App,
    dockapps: impl Fn(DockAppEvent, &mut App) + 'static,
    host: impl Fn(XHostEvent, &mut App) + 'static,
) {
    server.set_fonts(Arc::new(GpuiFonts {
        system: cx.text_system().clone(),
    }));
    let events = server.host_events();
    let windows: Rc<RefCell<HashMap<u32, WindowHandle<XWindow>>>> = Rc::default();
    // Dockapps shown: the window shown -> its leader.
    let mut docked: HashMap<u32, u32> = HashMap::new();
    let mut trays = HashSet::new();
    let mut desktop = HashSet::new();
    cx.spawn(async move |cx| {
        while let Ok(event) = events.recv().await {
            match event {
                HostEvent::Tray(id) => {
                    trays.insert(id);
                    cx.update(|cx| host(XHostEvent::Tray(id), cx));
                    continue;
                }
                HostEvent::Desktop(id) => {
                    desktop.insert(id);
                    cx.update(|cx| host(XHostEvent::Desktop(id), cx));
                    continue;
                }
                HostEvent::Action(action) => {
                    cx.update(|cx| host(XHostEvent::Action(action), cx));
                    continue;
                }
                HostEvent::Damaged(id) if trays.contains(&id) => {
                    cx.update(|cx| host(XHostEvent::Tray(id), cx));
                    continue;
                }
                HostEvent::Damaged(id) | HostEvent::Configured(id) if desktop.contains(&id) => {
                    cx.update(|cx| host(XHostEvent::Desktop(id), cx));
                    continue;
                }
                HostEvent::Unmapped(id) | HostEvent::Destroyed(id) => {
                    if trays.remove(&id) {
                        cx.update(|cx| host(XHostEvent::TrayGone(id), cx));
                    }
                    if desktop.remove(&id) {
                        cx.update(|cx| host(XHostEvent::DesktopGone(id), cx));
                    }
                }
                _ => {}
            }
            if let Some(event) = dockapp_event(&server, &mut docked, event) {
                cx.update(|cx| dockapps(event, cx));
                continue;
            }
            if let HostEvent::Mapped(id) = event {
                // Opened before the next event, so it finds the window.
                if windows.borrow().contains_key(&id) {
                    continue;
                }
                let Some(opening) = cx.update(|cx| open(&server, id, cx)) else {
                    continue;
                };
                match opening.await {
                    Ok(handle) => {
                        windows.borrow_mut().insert(id, handle);
                    }
                    Err(err) => log::warn!("X window 0x{id:x} not shown: {err:#}"),
                }
                continue;
            }
            cx.update(|cx| handle(&server, &windows, event, cx));
        }
    })
    .detach();
}

/// The dockapp event a host event is, if it is one.
fn dockapp_event(
    server: &Server,
    docked: &mut HashMap<u32, u32>,
    event: HostEvent,
) -> Option<DockAppEvent> {
    match event {
        HostEvent::DockApp(id) => {
            let leader = server.dockapp(id).map_or(id, |d| d.leader);
            Some(match docked.insert(id, leader) {
                Some(_) => DockAppEvent::Changed(id),
                None => DockAppEvent::Added(id),
            })
        }
        HostEvent::Damaged(id) | HostEvent::Configured(id) => docked
            .contains_key(&id)
            .then_some(DockAppEvent::Changed(id)),
        HostEvent::Unmapped(id) | HostEvent::Destroyed(id) => {
            let icon = if docked.contains_key(&id) {
                id
            } else {
                *docked.iter().find(|(_, l)| **l == id)?.0
            };
            docked.remove(&icon);
            Some(DockAppEvent::Gone(icon))
        }
        HostEvent::Mapped(_) | HostEvent::Title(_) | HostEvent::Focus(_) => None,
        HostEvent::Frame(_) => None,
        HostEvent::Tray(_) | HostEvent::Desktop(_) | HostEvent::Action(_) => None,
    }
}

fn handle(
    server: &Server,
    windows: &Rc<RefCell<HashMap<u32, WindowHandle<XWindow>>>>,
    event: HostEvent,
    cx: &mut App,
) {
    match event {
        HostEvent::Mapped(_) | HostEvent::DockApp(_) => {}
        HostEvent::Tray(_) | HostEvent::Desktop(_) | HostEvent::Action(_) => {}
        HostEvent::Unmapped(id) | HostEvent::Destroyed(id) => {
            if let Some(handle) = windows.borrow_mut().remove(&id) {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        }
        HostEvent::Damaged(id) => {
            if let Some(handle) = windows.borrow().get(&id) {
                let _ = handle.update(cx, |_, window, _| window.refresh());
            }
        }
        HostEvent::Configured(id) => {
            let (Some(handle), Some(top)) =
                (windows.borrow().get(&id).copied(), server.toplevel(id))
            else {
                return;
            };
            let _ = handle.update(cx, |view, window, _| {
                view.size = (top.width, top.height);
                window.resize(size(px(top.width as f32), px(top.height as f32)));
            });
        }
        HostEvent::Frame(id) => {
            let server = server.clone();
            if let Some(handle) = windows.borrow().get(&id) {
                let _ = handle.update(cx, |_, window, _| {
                    window.on_next_frame(move |_, _| server.frame(id));
                });
                return;
            }
            // Shown within another window (a widget): about as often.
            cx.spawn(async move |cx| {
                let wait = std::time::Duration::from_millis(16);
                cx.background_executor().timer(wait).await;
                server.frame(id);
            })
            .detach();
        }
        HostEvent::Focus(id) => {
            if let Some(handle) = windows.borrow().get(&id) {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }
        }
        HostEvent::Title(id) => {
            let (Some(handle), Some(top)) =
                (windows.borrow().get(&id).copied(), server.toplevel(id))
            else {
                return;
            };
            let _ = handle.update(cx, |_, window, _| {
                window.set_window_title(&top.title);
                if let Some(class) = top.class.as_deref().filter(|_| !top.override_redirect) {
                    window.set_app_id(class);
                }
            });
        }
    }
}

fn open(
    server: &Server,
    id: u32,
    cx: &mut App,
) -> Option<gpui::Task<anyhow::Result<WindowHandle<XWindow>>>> {
    let top = server.toplevel(id)?;
    let window_size = size(px(top.width as f32), px(top.height as f32));
    // Window managers place normal windows; we centre the ones that leave
    // it to us (0, 0) and put the rest where they ask.
    let bounds = if top.override_redirect || (top.x, top.y) != (0, 0) {
        Bounds::new(point(px(top.x as f32), px(top.y as f32)), window_size)
    } else {
        Bounds::centered(None, window_size, cx)
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: (!top.override_redirect).then(|| TitlebarOptions {
            title: Some(top.title.clone().into()),
            ..Default::default()
        }),
        kind: if top.override_redirect {
            popup(&top)
        } else {
            WindowKind::Normal
        },
        focus: !top.override_redirect,
        show: true,
        // Its own app for the platform (Wayland's app_id; on Windows the
        // server sets the AppUserModelID, see `native`).
        app_id: top.class.clone().filter(|_| !top.override_redirect),
        is_resizable: top.resizable,
        // 32-bit windows are see-through where they draw nothing.
        window_background: if top.argb {
            WindowBackgroundAppearance::Transparent
        } else {
            WindowBackgroundAppearance::Opaque
        },
        // The client says how often it draws. Popups never are active, and
        // an animation in one would run at 30 frames a second.
        inactive_frame_interval: None,
        ..Default::default()
    };
    let server = server.clone();
    Some(cx.open_window(options, move |window, cx| {
        let closing = server.clone();
        window.on_window_should_close(cx, move |_, _| closing.close_requested(id));
        if let Some(handle) = native_handle(window) {
            server.set_handle(id, handle);
        }
        cx.new(|cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            cx.observe_window_activation(window, |this: &mut XWindow, window, _| {
                this.server.activated(this.id, window.is_window_active());
            })
            .detach();
            XWindow {
                server,
                id,
                argb: top.argb,
                see_through: top.argb,
                override_redirect: top.override_redirect,
                focus,
                painter: Painter::default(),
                size: (top.width, top.height),
                position: (i32::MIN, i32::MIN),
            }
        })
    }))
}

/// What a frameless window is opened as: on Wayland only a layer can be
/// placed where the client wants it.
fn popup(top: &TopLevel) -> WindowKind {
    #[cfg(unix)]
    if paw_wayland::client().is_some() {
        use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
        // From the corner of its display; the server then places it on the
        // whole screen (`Native::own_popup`).
        let none = px(0.);
        return WindowKind::LayerShell(LayerShellOptions {
            namespace: "pawx".into(),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::LEFT,
            margin: Some((px(top.y as f32), none, none, px(top.x as f32))),
            keyboard_interactivity: KeyboardInteractivity::None,
            ..Default::default()
        });
    }
    let _ = top;
    WindowKind::PopUp
}

/// The platform's handle of a window (HWND on Windows; on Wayland its
/// surface's number).
fn native_handle(window: &Window) -> Option<u64> {
    #[cfg(unix)]
    if let Some(id) = paw_wayland::surface_id(window) {
        return Some(id.into());
    }
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as u64),
        RawWindowHandle::Xlib(h) => Some(h.window as u64),
        RawWindowHandle::Xcb(h) => Some(h.window.get() as u64),
        RawWindowHandle::AppKit(h) => Some(h.ns_view.as_ptr() as usize as u64),
        _ => None,
    }
}

/// One X top-level on screen.
struct XWindow {
    server: Server,
    id: u32,
    /// See-through (a 32-bit window).
    argb: bool,
    /// The host window is see-through now: the window is 32-bit, or it
    /// has a shape (outside which nothing is drawn).
    see_through: bool,
    /// Frameless: sized by the client alone, as in X.
    override_redirect: bool,
    focus: FocusHandle,
    painter: Painter,
    /// What the X client knows of its size and place.
    size: (u32, u32),
    position: (i32, i32),
}

/// Shift, Control, Mod1 (Alt), Mod4 (the platform key: Windows, Super).
fn mods(m: &Modifiers) -> ModState {
    (m.shift as u16)
        | ((m.control as u16) << 2)
        | ((m.alt as u16) << 3)
        | ((m.platform as u16) << 6)
}

fn x_button(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Left => Some(1),
        MouseButton::Middle => Some(2),
        MouseButton::Right => Some(3),
        _ => None,
    }
}

fn at(position: Point<Pixels>) -> (i32, i32) {
    (
        f32::from(position.x).floor() as i32,
        f32::from(position.y).floor() as i32,
    )
}

/// Textures of the images an X window shows, by bitmap id and how many
/// times the picture was halved.
pub type Images = HashMap<(u64, u32), Arc<RenderImage>>;

/// In a texture's key: a picture halved, not enlarged (0 to 8 times).
const HALVED: u32 = 0x100;

/// The key in `Images` of a texture's.
fn shown_as((id, size): (u64, u32)) -> (u64, u32) {
    (id, size.saturating_sub(HALVED))
}

/// How many times to halve a picture before the GPU scales it to `at`: it
/// reads four of its pixels for each one, so a picture shrunk to less than
/// half would show only some of them.
fn halvings(bitmap: &Bitmap, at: (f32, f32, f32, f32), scale: f32) -> u32 {
    let shrunk = (bitmap.width as f32 / (at.2 * scale)).min(bitmap.height as f32 / (at.3 * scale));
    // A little less than half is not worth a blurred picture.
    if shrunk.is_finite() {
        (shrunk * 1.05).log2().floor().clamp(0., 12.) as u32
    } else {
        0
    }
}

/// Textures no longer shown. `drop_image` walks all of the window's images
/// for each one it drops: thousands at once would hang the shell. So many
/// are only let go of: GPUI frees what nobody holds, all in one pass.
fn let_go(old: HashMap<(u64, u32), Arc<RenderImage>>, window: &mut Window) {
    const ONE_BY_ONE: usize = 64;
    if old.len() > ONE_BY_ONE {
        return;
    }
    for (_, image) in old {
        let _ = window.drop_image(image);
    }
}

/// Paints X windows' scenes: keeps the textures of their images from one
/// frame to the next.
#[derive(Default)]
pub struct Painter {
    /// By bitmap id, at a whole enlargement, or `HALVED` some times.
    images: HashMap<(u64, u32), Arc<RenderImage>>,
    /// The same pictures with less saturation, at `muted_keep`.
    muted: HashMap<(u64, u32), Arc<RenderImage>>,
    muted_keep: f32,
}

impl Painter {
    /// The textures for what `layers` show now, the images enlarged
    /// `factor` times without smoothing (pixel art stays sharp); the ones
    /// no longer shown are let go.
    pub fn prepare(&mut self, layers: &[Layer], factor: u32, window: &mut Window) -> Images {
        self.prepare_kept(layers, factor, 1., window)
    }

    /// As `prepare`. `keep` is how much saturation the pictures retain
    /// (1: as drawn). Vector colours are toned separately, in `color`.
    pub fn prepare_kept(
        &mut self,
        layers: &[Layer],
        factor: u32,
        keep: f32,
        window: &mut Window,
    ) -> Images {
        let factor = factor.clamp(1, 8);
        let keep = (keep.clamp(0., 1.) * 20.).round() / 20.;
        let mut now = HashMap::new();
        for op in layers.iter().flat_map(|l| &l.ops) {
            self.textures(op, factor, &mut now);
        }
        let_go(std::mem::replace(&mut self.images, now), window);
        if keep >= 1. {
            let_go(std::mem::take(&mut self.muted), window);
            self.muted_keep = 1.;
            return self
                .images
                .iter()
                .map(|(&key, t)| (shown_as(key), t.clone()))
                .collect();
        }
        let ready = self.muted_keep == keep
            && self.muted.len() == self.images.len()
            && self.images.keys().all(|k| self.muted.contains_key(k));
        if !ready {
            self.rebuild_muted(keep, window);
        }
        self.muted
            .iter()
            .map(|(&key, t)| (shown_as(key), t.clone()))
            .collect()
    }

    /// Pictures at `keep` of their saturation, luminance unchanged, so a
    /// dark pixel stays dark.
    fn rebuild_muted(&mut self, keep: f32, window: &mut Window) {
        let_go(std::mem::take(&mut self.muted), window);
        self.muted_keep = keep;
        let keys: Vec<_> = self.images.keys().copied().collect();
        for key in keys {
            let Some(texture) = self.images.get(&key) else {
                continue;
            };
            let Some(bytes) = texture.as_bytes(0) else {
                continue;
            };
            let size = texture.size(0);
            let (w, h) = (size.width.0.max(0) as u32, size.height.0.max(0) as u32);
            let bgra = less_color(bytes, keep);
            let muted = image::RgbaImage::from_raw(w, h, bgra)
                .map(|b| Arc::new(RenderImage::new(vec![image::Frame::new(b)])));
            self.muted
                .insert(key, muted.unwrap_or_else(|| texture.clone()));
        }
    }

    fn textures(&mut self, op: &Op, factor: u32, now: &mut HashMap<(u64, u32), Arc<RenderImage>>) {
        match op {
            Op::Image { bitmap, .. } if !now.contains_key(&(bitmap.id, factor)) => {
                let key = (bitmap.id, factor);
                let texture = self.images.remove(&key).or_else(|| {
                    let (w, h) = (bitmap.width * factor, bitmap.height * factor);
                    let bgra = if factor == 1 {
                        bitmap.bgra.clone()
                    } else {
                        enlarge(&bitmap.bgra, bitmap.width, bitmap.height, factor)
                    };
                    // GPUI takes BGRA in an RgbaImage.
                    image::RgbaImage::from_raw(w, h, bgra)
                        .map(|b| Arc::new(RenderImage::new(vec![image::Frame::new(b)])))
                });
                if let Some(texture) = texture {
                    now.insert(key, texture);
                }
            }
            Op::Picture { at, bitmap, .. } => {
                let level = halvings(bitmap, *at, factor as f32);
                let key = (bitmap.id, HALVED + level);
                if now.contains_key(&key) {
                    return;
                }
                let texture = self.images.remove(&key).or_else(|| {
                    let mut halves = bitmap.clone();
                    for _ in 0..level {
                        halves = Arc::new(halved(&halves));
                    }
                    let (w, h) = (halves.width, halves.height);
                    image::RgbaImage::from_raw(w, h, halves.bgra.clone())
                        .map(|b| Arc::new(RenderImage::new(vec![image::Frame::new(b)])))
                });
                if let Some(texture) = texture {
                    now.insert(key, texture);
                }
            }
            Op::Clipped { ops, .. } => ops.iter().for_each(|o| self.textures(o, factor, now)),
            Op::Copy { ops, .. } => ops.iter().for_each(|o| self.textures(o, factor, now)),
            Op::Xor(op) => self.textures(op, factor, now),
            _ => {}
        }
    }
}

/// BGRA pixels with `keep` of their saturation. Luminance stays, so
/// black is still black.
fn less_color(pixels: &[u8], keep: f32) -> Vec<u8> {
    let mut out = pixels.to_vec();
    for px in out.as_chunks_mut::<4>().0 {
        let [b, g, r, a] = px.map(f32::from);
        let gray = 0.299 * r + 0.587 * g + 0.114 * b;
        let tone = |c: f32| (gray + (c - gray) * keep).round().clamp(0., 255.) as u8;
        *px = [tone(b), tone(g), tone(r), a as u8];
    }
    out
}

/// 4-byte pixels enlarged `k` times, each pixel a k×k square.
fn enlarge(pixels: &[u8], width: u32, height: u32, k: u32) -> Vec<u8> {
    let (w, k) = (width as usize, k as usize);
    let mut out = Vec::with_capacity(pixels.len() * k * k);
    for row in pixels.chunks_exact(w * 4).take(height as usize) {
        let line: Vec<u8> = row
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| std::iter::repeat_n(p, k).flatten().copied())
            .collect();
        for _ in 0..k {
            out.extend_from_slice(&line);
        }
    }
    out
}

impl XWindow {
    fn pointer(&self, input: Pointer, position: Point<Pixels>, modifiers: &Modifiers) {
        let (x, y) = at(position);
        self.server.pointer(self.id, input, x, y, mods(modifiers));
    }

    /// The X client hears of a new size or place.
    fn sync_geometry(&mut self, window: &Window) {
        let viewport = window.viewport_size();
        let now = (
            f32::from(viewport.width).round().max(1.) as u32,
            f32::from(viewport.height).round().max(1.) as u32,
        );
        if now != self.size && !self.override_redirect {
            self.size = now;
            self.server.resized(self.id, now.0, now.1);
        }
        // Override-redirect windows are where the client put them: their
        // host window follows (a little later), not the other way round
        // (a menu's place was put back to where it had been).
        let origin = window.bounds().origin;
        let place = at(origin);
        if place != self.position && !self.override_redirect {
            self.position = place;
            self.server.moved(self.id, place.0, place.1);
        }
    }
}

impl Render for XWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_geometry(window);
        let layers = self.server.scene(self.id);
        let cursor = cursor_style(self.server.cursor(self.id));
        let argb = self.argb;
        let shaped = layers.first().is_some_and(|l| l.shape.is_some());
        if (argb || shaped) != self.see_through {
            self.see_through = argb || shaped;
            window.set_background_appearance(if self.see_through {
                WindowBackgroundAppearance::Transparent
            } else {
                WindowBackgroundAppearance::Opaque
            });
        }

        let images = self.painter.prepare(&layers, 1, window);

        let press = |button: MouseButton| {
            cx.listener(move |this: &mut Self, e: &MouseDownEvent, window, cx| {
                window.focus(&this.focus, cx);
                if let Some(b) = x_button(button) {
                    this.pointer(Pointer::Press(b), e.position, &e.modifiers);
                }
                cx.stop_propagation();
            })
        };
        let release = |button: MouseButton| {
            cx.listener(move |this: &mut Self, e: &MouseUpEvent, _, _| {
                if let Some(b) = x_button(button) {
                    this.pointer(Pointer::Release(b), e.position, &e.modifiers);
                }
            })
        };
        div()
            .id("x-window")
            .size_full()
            .cursor(cursor)
            .track_focus(&self.focus)
            .on_mouse_down(MouseButton::Left, press(MouseButton::Left))
            .on_mouse_down(MouseButton::Middle, press(MouseButton::Middle))
            .on_mouse_down(MouseButton::Right, press(MouseButton::Right))
            .on_mouse_up(MouseButton::Left, release(MouseButton::Left))
            .on_mouse_up(MouseButton::Middle, release(MouseButton::Middle))
            .on_mouse_up(MouseButton::Right, release(MouseButton::Right))
            .on_mouse_up_out(MouseButton::Left, release(MouseButton::Left))
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, _| {
                this.pointer(Pointer::Move, e.position, &e.modifiers);
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                if !*hovered {
                    this.server.pointer(this.id, Pointer::Leave, 0, 0, 0);
                }
            }))
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, _| {
                let dy = f32::from(e.delta.pixel_delta(px(16.)).y);
                if dy != 0. {
                    let button = if dy > 0. { 4 } else { 5 };
                    this.pointer(Pointer::Press(button), e.position, &e.modifiers);
                    this.pointer(Pointer::Release(button), e.position, &e.modifiers);
                }
            }))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, _| {
                let k = &e.keystroke;
                this.server.key(this.id, &k.key, true, mods(&k.modifiers));
            }))
            .on_key_up(cx.listener(|this, e: &KeyUpEvent, _, _| {
                let k = &e.keystroke;
                this.server.key(this.id, &k.key, false, mods(&k.modifiers));
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        paint(&layers, &images, argb, bounds, 1., window, cx)
                    },
                )
                .size_full(),
            )
    }
}

fn cursor_style(shape: CursorShape) -> CursorStyle {
    match shape {
        CursorShape::Arrow => CursorStyle::Arrow,
        CursorShape::Crosshair => CursorStyle::Crosshair,
        CursorShape::Hand => CursorStyle::PointingHand,
        CursorShape::IBeam => CursorStyle::IBeam,
        CursorShape::Move => CursorStyle::ClosedHand,
        CursorShape::ResizeLeftRight => CursorStyle::ResizeLeftRight,
        CursorShape::ResizeUpDown => CursorStyle::ResizeUpDown,
        CursorShape::NotAllowed => CursorStyle::OperationNotAllowed,
    }
}

thread_local! {
    /// While painting faded (`paint_faded`): how much, 0 to 1.
    static FADE: std::cell::Cell<f32> = const { std::cell::Cell::new(0.) };
    /// Dark theme: lower the brightness. Otherwise wash toward grey.
    static DARKEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// How far a full fade pulls a colour (0 to 1). The shell dims a widget's
/// plate by the same amount, so the frame and the picture recede together.
pub const FADE_AMOUNT: f32 = 0.5;

/// Saturation left at a full fade on a dark desktop: almost black and
/// white. Dark parts stay dark; they are not lifted into grey.
const DARK_SATURATION: f32 = 0.08;

/// Fraction of a colour's saturation left at `fade` on a dark desktop.
pub fn dark_saturation(fade: f32) -> f32 {
    1. - (1. - DARK_SATURATION) * fade.clamp(0., 1.)
}

/// 0xAARRGGBB as a GPUI colour (faded, while painting faded).
fn color(pixel: u32) -> Hsla {
    let mut c: Hsla = rgba(pixel.rotate_left(8)).into();
    let fade = FADE.get();
    if fade > 0. {
        if DARKEN.get() {
            // Darker, and almost without colour. Washing toward grey
            // lifts the dark parts and reads as bleached.
            c.s *= dark_saturation(fade);
            c.l *= 1. - FADE_AMOUNT * fade;
        } else {
            // Barely coloured, and less contrast: there, not calling.
            c.s *= 1. - 0.8 * fade;
            c.l += (0.5 - c.l) * 0.3 * fade;
        }
    }
    c
}

/// As `paint`, receded by `fade` (0: as they are, 1: fully), so a widget
/// does not catch the eye while windows are open. `darken` lowers the
/// brightness; otherwise the colours wash toward grey.
#[allow(clippy::too_many_arguments)]
pub fn paint_faded(
    layers: &[Layer],
    images: &Images,
    argb: bool,
    bounds: Bounds<Pixels>,
    scale: f32,
    fade: f32,
    darken: bool,
    window: &mut Window,
    cx: &mut App,
) {
    FADE.set(fade.clamp(0., 1.));
    DARKEN.set(darken);
    paint(layers, images, argb, bounds, scale, window, cx);
    FADE.set(0.);
    DARKEN.set(false);
}

/// Paints an X window's layers (from `Server::scene`) at `bounds`, each X
/// pixel `scale` GPUI pixels: lines, shapes and text are drawn at the new
/// size, images enlarged.
pub fn paint(
    layers: &[Layer],
    images: &Images,
    argb: bool,
    bounds: Bounds<Pixels>,
    scale: f32,
    window: &mut Window,
    cx: &mut App,
) {
    // Under everything: white, where a window has no background (unless
    // it is see-through), within its shape.
    if !argb && let Some(first) = layers.first() {
        let all = Bounds::new(
            bounds.origin,
            size(
                px(first.width as f32 * scale),
                px(first.height as f32 * scale),
            ),
        );
        for clip in clips(first, all, bounds.origin, scale) {
            window.paint_quad(gpui::fill(clip, color(0xffff_ffff)));
        }
    }
    for layer in layers {
        let origin = bounds.origin + point(px(layer.x as f32 * scale), px(layer.y as f32 * scale));
        let whole = Bounds::new(
            origin,
            size(
                px(layer.width as f32 * scale),
                px(layer.height as f32 * scale),
            ),
        );
        // A shaped window is painted once inside each rectangle of its
        // shape: GPUI's clip is a rectangle.
        for clip in clips(layer, whole, bounds.origin, scale) {
            window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                if let Some(background) = layer.background
                    && background >> 24 != 0
                {
                    window.paint_quad(gpui::fill(clip, color(background)));
                }
                for op in &layer.ops {
                    paint_op(op, origin, scale, images, window, cx);
                }
            });
        }
    }
}

/// Where a layer is painted: all of it (`whole`), or the rectangles of its
/// shape within that (top-level coordinates, the top-level at `top`).
fn clips(
    layer: &Layer,
    whole: Bounds<Pixels>,
    top: Point<Pixels>,
    scale: f32,
) -> Vec<Bounds<Pixels>> {
    let Some(shape) = &layer.shape else {
        return vec![whole];
    };
    shape
        .iter()
        .map(|&(x, y, w, h)| {
            Bounds::new(
                top + point(px(x as f32 * scale), px(y as f32 * scale)),
                size(px(w as f32 * scale), px(h as f32 * scale)),
            )
        })
        .map(|r| r.intersect(&whole))
        .filter(|r| r.size.width > px(0.) && r.size.height > px(0.))
        .collect()
}

fn paint_op(
    op: &Op,
    origin: Point<Pixels>,
    s: f32,
    images: &Images,
    window: &mut Window,
    cx: &mut App,
) {
    let p = |x: f32, y: f32| origin + point(px(x * s), px(y * s));
    let rect = |x: i32, y: i32, w: u32, h: u32| {
        Bounds::new(
            p(x as f32, y as f32),
            size(px(w as f32 * s), px(h as f32 * s)),
        )
    };
    match op {
        Op::Fill {
            x,
            y,
            w,
            h,
            color: c,
        } => {
            if c >> 24 != 0 {
                window.paint_quad(gpui::fill(rect(*x, *y, *w, *h), color(*c)));
            }
        }
        Op::Stroke { points, pen } => {
            let Some((&(x0, y0), rest)) = points.split_first() else {
                return;
            };
            let c = &pen.color;
            let mut path = stroke_path(pen, s);
            path.move_to(p(x0, y0));
            if rest.is_empty() {
                // A dot.
                path.line_to(p(x0 + 0.01, y0));
            }
            // PolyRectangle and closed PolyLine repeat the first point.
            // Two butt caps would leave a gap at the first corner.
            let closed = rest.len() >= 2 && rest.last() == points.first();
            let vertices = if closed {
                &rest[..rest.len() - 1]
            } else {
                rest
            };
            for &(x, y) in vertices {
                path.line_to(p(x, y));
            }
            if closed {
                path.close();
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color(*c));
            }
        }
        Op::Polygon { points, color: c } => {
            let Some((&(x0, y0), rest)) = points.split_first() else {
                return;
            };
            if rest.len() < 2 {
                return;
            }
            let mut path = PathBuilder::fill();
            path.move_to(p(x0, y0));
            for &(x, y) in rest {
                path.line_to(p(x, y));
            }
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, color(*c));
            }
        }
        Op::Text {
            x,
            y,
            text,
            font,
            color: c,
            background,
        } => {
            if let Some((bg, bx, by, bw, bh)) = background {
                window.paint_quad(gpui::fill(rect(*bx, *by, *bw, *bh), color(*bg)));
            }
            let gpui_font = gpui_font(font);
            let font_size = px(font.size as f32 * s);
            let system = cx.text_system().clone();
            let id = system.resolve_font(&gpui_font);
            let ascent = system.ascent(id, font_size);
            let descent = system.descent(id, font_size).abs();
            let run = TextRun {
                len: text.len(),
                font: gpui_font,
                color: color(*c),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let line =
                window
                    .text_system()
                    .shape_line(text.clone().into(), font_size, &[run], None);
            let top = p(*x as f32, *y as f32) - point(px(0.), ascent);
            let _ = line.paint(top, ascent + descent, TextAlign::Left, None, window, cx);
        }
        Op::Image { x, y, bitmap } => {
            if let Some(texture) = images.get(&(bitmap.id, 0)) {
                let b = rect(*x, *y, bitmap.width, bitmap.height);
                let _ = window.paint_image(b, b, Corners::default(), texture.clone(), 0, false);
                veil(b, window);
            }
        }
        Op::Picture {
            at,
            bitmap,
            opacity,
        } => {
            // Prepared for a whole enlargement, painted at any scale: the
            // nearest halving there is.
            let wanted = halvings(bitmap, *at, s);
            let texture = (0..=12u32)
                .flat_map(|off| [wanted.checked_sub(off), Some(wanted + off)])
                .flatten()
                .find_map(|level| images.get(&(bitmap.id, level)));
            if let Some(texture) = texture {
                let b = Bounds::new(p(at.0, at.1), size(px(at.2 * s), px(at.3 * s)));
                with_opacity(*opacity, b, window, cx, |window| {
                    let _ = window.paint_image(b, b, Corners::default(), texture.clone(), 0, false);
                });
                veil(b, window);
            }
        }
        Op::Clipped { clip, ops } => {
            let bounds = rect(clip.0, clip.1, clip.2, clip.3);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for op in ops {
                    paint_op(op, origin, s, images, window, cx);
                }
            });
        }
        Op::Copy {
            background,
            ops,
            from,
            to,
            size: (w, h),
        } => {
            let bounds = rect(to.0, to.1, *w, *h);
            let moved = p((to.0 - from.0) as f32, (to.1 - from.1) as f32);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                if let Some(bg) = background
                    && bg >> 24 != 0
                {
                    window.paint_quad(gpui::fill(bounds, color(*bg)));
                }
                for op in ops.iter() {
                    paint_op(op, moved, s, images, window, cx);
                }
            });
        }
        Op::Xor(op) => paint_op(op, origin, s, images, window, cx),
    }
}

/// Paints faded: GPUI takes an image's opacity from the element painting
/// it, so this paints as a container with that opacity would.
fn with_opacity(
    opacity: f32,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
    paint: impl FnOnce(&mut Window),
) {
    if opacity >= 1. {
        return paint(window);
    }
    let mut container = Interactivity::default();
    container.base_style.opacity = Some(opacity);
    container.paint(None, None, bounds, None, window, cx, |_, window, _| {
        paint(window)
    });
}

/// Pictures are pixels, so while painting faded a veil does what `color`
/// does for the rest: black darkens, grey washes out.
fn veil(bounds: Bounds<Pixels>, window: &mut Window) {
    let fade = FADE.get();
    if fade > 0. {
        let veil = if DARKEN.get() {
            gpui::hsla(0., 0., 0., FADE_AMOUNT * fade)
        } else {
            gpui::hsla(0., 0., 0.5, 0.55 * fade)
        };
        window.paint_quad(gpui::fill(bounds, veil));
    }
}

/// A path drawn with a pen: width, ends, corners, dashes (all `s` times
/// as large).
fn stroke_path(pen: &Pen, s: f32) -> PathBuilder {
    let options = StrokeOptions {
        line_width: pen.width * s,
        line_cap: match pen.cap {
            1 => LineCap::Round,
            2 => LineCap::Square,
            _ => LineCap::Butt,
        },
        line_join: match pen.join {
            1 => LineJoin::Round,
            2 => LineJoin::Bevel,
            _ => LineJoin::Miter,
        },
        ..StrokeOptions::default()
    };
    let path = PathBuilder::stroke(px(pen.width * s)).with_style(PathStyle::Stroke(options));
    match &pen.dashes {
        Some(dashes) => {
            let dashes: Vec<Pixels> = dashes.iter().map(|&d| px(d * s)).collect();
            path.dash_array(&dashes)
        }
        None => path,
    }
}

/// The platform's family for each kind of core font.
fn gpui_font(spec: &FontSpec) -> Font {
    let family = match spec.family {
        Family::Sans => ".SystemUIFont",
        Family::Mono => {
            if cfg!(windows) {
                "Consolas"
            } else if cfg!(target_os = "macos") {
                "Menlo"
            } else {
                "DejaVu Sans Mono"
            }
        }
        Family::Serif => {
            if cfg!(windows) {
                "Georgia"
            } else if cfg!(target_os = "macos") {
                "Times"
            } else {
                "DejaVu Serif"
            }
        }
    };
    let mut font = gpui::font(family);
    if spec.bold {
        font.weight = FontWeight::BOLD;
    }
    if spec.italic {
        font.style = FontStyle::Italic;
    }
    font
}

/// Measures from GPUI's text system: QueryFont and QueryTextExtents agree
/// with what is drawn.
struct GpuiFonts {
    system: Arc<TextSystem>,
}

impl Fonts for GpuiFonts {
    fn metrics(&self, spec: &FontSpec) -> FontMetrics {
        let font = gpui_font(spec);
        let font_size = px(spec.size as f32);
        let id = self.system.resolve_font(&font);
        let em = self
            .system
            .em_advance(id, font_size)
            .map(f32::from)
            .unwrap_or(spec.size as f32 * 0.6);
        let advances = (0u8..=255)
            .map(|byte| {
                let ch = byte as char;
                if ch.is_control() {
                    return 0;
                }
                self.system
                    .advance(id, font_size, ch)
                    .map(|a| f32::from(a.width))
                    .unwrap_or(em * 0.5)
                    .round() as i16
            })
            .collect();
        FontMetrics {
            ascent: f32::from(self.system.ascent(id, font_size)).ceil() as i16,
            descent: f32::from(self.system.descent(id, font_size)).abs().ceil() as i16,
            advances,
        }
    }

    fn width(&self, spec: &FontSpec, text: &str) -> i32 {
        let font = gpui_font(spec);
        let font_size = px(spec.size as f32);
        let id = self.system.resolve_font(&font);
        let width: f32 = text
            .chars()
            .map(|ch| {
                self.system
                    .advance(id, font_size, ch)
                    .map(|a| f32::from(a.width))
                    .unwrap_or(spec.size as f32 * 0.5)
            })
            .sum();
        width.round() as i32
    }
}
