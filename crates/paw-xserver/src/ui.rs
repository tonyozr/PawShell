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
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Bounds, ContentMask, Context, Corners, CursorStyle, FocusHandle, Font,
    FontStyle, FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent, KeyUpEvent,
    LineCap, LineJoin, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement as _, PathBuilder, PathStyle, Pixels, Point, Render, RenderImage, ScrollEvent,
    StatefulInteractiveElement as _, StrokeOptions, Styled as _, TextAlign, TextRun, TextSystem,
    TitlebarOptions, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind,
    WindowOptions, canvas, div, point, px, rgba, size,
};

use crate::draw::{Family, FontMetrics, FontSpec, Fonts, Op, Pen};
use crate::{CursorShape, HostEvent, Layer, ModState, Pointer, Server};

/// Shows the server's X client windows from now on.
pub fn attach(server: Server, cx: &mut App) {
    server.set_fonts(Arc::new(GpuiFonts {
        system: cx.text_system().clone(),
    }));
    let events = server.host_events();
    let windows: Rc<RefCell<HashMap<u32, WindowHandle<XWindow>>>> = Rc::default();
    cx.spawn(async move |cx| {
        while let Ok(event) = events.recv().await {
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

fn handle(
    server: &Server,
    windows: &Rc<RefCell<HashMap<u32, WindowHandle<XWindow>>>>,
    event: HostEvent,
    cx: &mut App,
) {
    match event {
        HostEvent::Mapped(_) => {}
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
            WindowKind::PopUp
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
                override_redirect: top.override_redirect,
                focus,
                images: HashMap::new(),
                size: (top.width, top.height),
                position: (i32::MIN, i32::MIN),
            }
        })
    }))
}

/// The platform's handle of a window (HWND on Windows).
fn native_handle(window: &Window) -> Option<u64> {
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
    /// Frameless: sized by the client alone, as in X.
    override_redirect: bool,
    focus: FocusHandle,
    /// Textures of the client's images, by bitmap id.
    images: HashMap<u64, Arc<RenderImage>>,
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

impl XWindow {
    /// The textures of the images an op shows (made once, kept by id).
    fn textures(&mut self, op: &Op, images: &mut HashMap<u64, Arc<RenderImage>>) {
        match op {
            Op::Image { bitmap, .. } if !images.contains_key(&bitmap.id) => {
                let texture = self.images.remove(&bitmap.id).or_else(|| {
                    // GPUI takes BGRA in an RgbaImage.
                    image::RgbaImage::from_raw(bitmap.width, bitmap.height, bitmap.bgra.clone())
                        .map(|b| Arc::new(RenderImage::new(vec![image::Frame::new(b)])))
                });
                if let Some(texture) = texture {
                    images.insert(bitmap.id, texture);
                }
            }
            Op::Clipped { ops, .. } => ops.iter().for_each(|o| self.textures(o, images)),
            Op::Copy { ops, .. } => ops.iter().for_each(|o| self.textures(o, images)),
            Op::Xor(op) => self.textures(op, images),
            _ => {}
        }
    }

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

        // Textures for the images drawn now; the others are let go.
        let mut images = HashMap::new();
        for op in layers.iter().flat_map(|l| &l.ops) {
            self.textures(op, &mut images);
        }
        for (_, old) in self.images.drain() {
            let _ = window.drop_image(old);
        }
        self.images = images.clone();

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
                    move |bounds, (), window, cx| paint(&layers, &images, argb, bounds, window, cx),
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

/// 0xAARRGGBB as a GPUI colour.
fn color(pixel: u32) -> Hsla {
    rgba(pixel.rotate_left(8)).into()
}

fn paint(
    layers: &[Layer],
    images: &HashMap<u64, Arc<RenderImage>>,
    argb: bool,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    // Under everything: white, where a window has no background (unless
    // it is see-through).
    if !argb {
        window.paint_quad(gpui::fill(bounds, color(0xffff_ffff)));
    }
    for layer in layers {
        let origin = bounds.origin + point(px(layer.x as f32), px(layer.y as f32));
        let clip = Bounds::new(
            origin,
            size(px(layer.width as f32), px(layer.height as f32)),
        );
        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
            if let Some(background) = layer.background
                && background >> 24 != 0
            {
                window.paint_quad(gpui::fill(clip, color(background)));
            }
            for op in &layer.ops {
                paint_op(op, origin, images, window, cx);
            }
        });
    }
}

fn paint_op(
    op: &Op,
    origin: Point<Pixels>,
    images: &HashMap<u64, Arc<RenderImage>>,
    window: &mut Window,
    cx: &mut App,
) {
    let p = |x: f32, y: f32| origin + point(px(x), px(y));
    let rect = |x: i32, y: i32, w: u32, h: u32| {
        Bounds::new(p(x as f32, y as f32), size(px(w as f32), px(h as f32)))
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
            let mut path = stroke_path(pen);
            path.move_to(p(x0, y0));
            if rest.is_empty() {
                // A dot.
                path.line_to(p(x0 + 0.01, y0));
            }
            for &(x, y) in rest {
                path.line_to(p(x, y));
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
            let font_size = px(font.size as f32);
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
            let top = p(*x as f32, *y as f32 - f32::from(ascent));
            let _ = line.paint(top, ascent + descent, TextAlign::Left, None, window, cx);
        }
        Op::Image { x, y, bitmap } => {
            if let Some(texture) = images.get(&bitmap.id) {
                let b = rect(*x, *y, bitmap.width, bitmap.height);
                let _ = window.paint_image(b, b, Corners::default(), texture.clone(), 0, false);
            }
        }
        Op::Clipped { clip, ops } => {
            let bounds = rect(clip.0, clip.1, clip.2, clip.3);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for op in ops {
                    paint_op(op, origin, images, window, cx);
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
                    paint_op(op, moved, images, window, cx);
                }
            });
        }
        Op::Xor(op) => paint_op(op, origin, images, window, cx),
    }
}

/// A path drawn with a pen: width, ends, corners, dashes.
fn stroke_path(pen: &Pen) -> PathBuilder {
    let options = StrokeOptions {
        line_width: pen.width,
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
    let path = PathBuilder::stroke(px(pen.width)).with_style(PathStyle::Stroke(options));
    match &pen.dashes {
        Some(dashes) => {
            let dashes: Vec<Pixels> = dashes.iter().map(|&d| px(d)).collect();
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
