//! What is drawn: the elements of a view of the screen, front to back.

use std::collections::HashMap;
use std::io::Read;
use std::time::Duration;

use paw_wayland::ipc::{self, Rect};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::element::{Element as _, Kind, render_elements};
use smithay::backend::renderer::gles::element::PixelShaderElement;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, Color32F, ExportMem, Offscreen};
use smithay::desktop::utils::send_frames_surface_tree;
use smithay::input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData};
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource as _;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Physical, Point, Rectangle, Scale, Transform};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::wlr_layer::Layer;

use crate::effects::{Corners, RADIUS, Rounded};
use crate::frame;
use crate::glass::{Cut, GlassElement};
use crate::state::Paw;

render_elements! {
    pub Element<=GlesRenderer>;
    Surface = WaylandSurfaceRenderElement<GlesRenderer>,
    Memory = MemoryRenderBufferRenderElement<GlesRenderer>,
    RoundSurface = Rounded<WaylandSurfaceRenderElement<GlesRenderer>>,
    RoundMemory = Rounded<MemoryRenderBufferRenderElement<GlesRenderer>>,
    Shadow = PixelShaderElement,
    Glass = GlassElement,
}

pub const GROUND: Color32F = Color32F::new(0.09, 0.09, 0.11, 1.);

/// The cursor theme's pictures, by cursor and scale.
#[derive(Default)]
pub struct Cursors {
    known: HashMap<(CursorIcon, u32), Option<Picture>>,
}

struct Picture {
    buffer: MemoryRenderBuffer,
    size: (i32, i32),
    hotspot: Point<i32, Physical>,
}

impl Cursors {
    fn get(&mut self, icon: CursorIcon, scale: f64) -> Option<&Picture> {
        let key = (icon, (scale * 120.) as u32);
        let read = || read_cursor(icon, scale).or_else(|| read_cursor(CursorIcon::Default, scale));
        self.known.entry(key).or_insert_with(read).as_ref()
    }
}

fn read_cursor(icon: CursorIcon, scale: f64) -> Option<Picture> {
    let theme = std::env::var("XCURSOR_THEME").unwrap_or_else(|_| "Adwaita".into());
    let size = std::env::var("XCURSOR_SIZE").ok();
    let size: f64 = size.and_then(|s| s.parse().ok()).unwrap_or(24.);
    let wanted = (size * scale).round() as u32;
    let theme = xcursor::CursorTheme::load(&theme);
    let mut names = std::iter::once(icon.name()).chain(icon.alt_names().iter().copied());
    // The old name everything has.
    let old = (icon == CursorIcon::Default).then_some("left_ptr");
    let path = names
        .find_map(|name| theme.load_icon(name))
        .or_else(|| theme.load_icon(old?))?;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .read_to_end(&mut bytes)
        .ok()?;
    let images = xcursor::parser::parse_xcursor(&bytes)?;
    let image = images.iter().min_by_key(|i| i.size.abs_diff(wanted))?;
    let size = (image.width as i32, image.height as i32);
    let normal = Transform::Normal;
    let (pixels, format) = (&image.pixels_rgba, Fourcc::Abgr8888);
    Some(Picture {
        buffer: MemoryRenderBuffer::from_slice(pixels, format, size, 1, normal, None),
        size,
        hotspot: (image.xhot as i32, image.yhot as i32).into(),
    })
}

/// What of the screen is drawn, and with what on it.
pub struct View {
    pub rect: Rect,
    pub scale: f64,
    pub cursor: bool,
    /// Round corners.
    pub effects: bool,
    pub shadows: bool,
    /// A picture taken aside, not a display.
    pub aside: bool,
}

impl View {
    fn at(&self, x: i32, y: i32) -> Point<i32, Physical> {
        let at: Point<i32, Logical> = (x - self.rect.x, y - self.rect.y).into();
        at.to_f64().to_physical(self.scale).to_i32_round()
    }

    fn physical(&self, r: Rect) -> Rectangle<i32, Physical> {
        let (from, to) = (self.at(r.x, r.y), self.at(r.x + r.w, r.y + r.h));
        Rectangle::new(from, (to.x - from.x, to.y - from.y).into())
    }
}

/// A picture of the size it has in pixels, whatever the scale.
fn picture(
    renderer: &mut GlesRenderer,
    at: Point<i32, Physical>,
    buffer: &MemoryRenderBuffer,
    scale: f64,
    kind: Kind,
    pixels: (i32, i32),
) -> Option<Element> {
    let (w, h) = pixels;
    let size = (
        (w as f64 / scale).round() as i32,
        (h as f64 / scale).round() as i32,
    );
    let src = Rectangle::from_size((w as f64, h as f64).into());
    let element = MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        at.to_f64(),
        buffer,
        None,
        Some(src),
        Some(size.into()),
        kind,
    );
    element
        .inspect_err(|err| log::warn!("a picture: {err}"))
        .ok()
        .map(Element::Memory)
}

impl Paw {
    pub fn elements(&mut self, renderer: &mut GlesRenderer, view: &View) -> Vec<Element> {
        let mut out = Vec::new();
        if view.cursor {
            self.cursor_elements(renderer, view, &mut out);
        }
        if self.is_locked() {
            for (output, surface) in self.lock_surfaces() {
                let rect = Self::output_rect(output);
                let at = view.at(rect.x, rect.y);
                surface_elements(renderer, view, surface, at, None, &mut out);
            }
            return out;
        }
        let (x, y) = view.rect.middle();
        let mut above = self.windows.iter().rev().filter(|w| self.is_shown(w));
        let full = above
            .find(|w| w.frame().contains(x, y))
            .is_some_and(|w| w.fullscreen);
        self.panel_elements(renderer, view, Layer::Overlay, &mut out);
        if !full {
            self.panel_elements(renderer, view, Layer::Top, &mut out);
        }
        for index in (0..self.windows.len()).rev() {
            if self.is_shown(&self.windows[index]) {
                self.window_elements(renderer, view, index, &mut out);
            }
        }
        self.panel_elements(renderer, view, Layer::Bottom, &mut out);
        self.panel_elements(renderer, view, Layer::Background, &mut out);
        // From the bottom: what changes one pane changes those above it.
        for (i, element) in out.iter().enumerate().rev() {
            let Element::Glass(pane) = element else {
                continue;
            };
            let scale = Scale::from(view.scale);
            let place = pane.geometry(scale);
            let below = out[i + 1..].iter().filter_map(|e| {
                let at = e.geometry(scale);
                let there = at.overlaps(place);
                there.then(|| (e.id().clone(), e.current_commit(), at))
            });
            pane.lies_on(below.collect());
        }
        out
    }

    pub fn cursor_elements(
        &mut self,
        renderer: &mut GlesRenderer,
        view: &View,
        out: &mut Vec<Element>,
    ) {
        let pointer = self.pointer_at();
        let at = (pointer - Point::from((view.rect.x as f64, view.rect.y as f64)))
            .to_physical(view.scale)
            .to_i32_round::<i32>();
        let scale = Scale::from(view.scale);
        if matches!(&self.cursor, CursorImageStatus::Surface(s) if !s.alive()) {
            self.cursor = CursorImageStatus::default_named();
        }
        match &self.cursor {
            CursorImageStatus::Hidden => {}
            CursorImageStatus::Surface(surface) => {
                let hotspot = with_states(surface, |states| {
                    let data = states.data_map.get::<CursorImageSurfaceData>();
                    data.map(|d| d.lock().unwrap().hotspot).unwrap_or_default()
                });
                let at = at - hotspot.to_f64().to_physical(scale).to_i32_round();
                out.extend(render_elements_from_surface_tree(
                    renderer,
                    surface,
                    at,
                    scale,
                    1.,
                    Kind::Cursor,
                ));
            }
            CursorImageStatus::Named(icon) => {
                if let Some(it) = self.cursors.get(*icon, view.scale) {
                    let (at, kind) = (at - it.hotspot, Kind::Cursor);
                    out.extend(picture(renderer, at, &it.buffer, view.scale, kind, it.size));
                }
            }
        }
        if let Some(icon) = self.dnd_icon.as_ref().filter(|i| i.alive()) {
            let kind = Kind::Unspecified;
            out.extend(render_elements_from_surface_tree(
                renderer, icon, at, scale, 1., kind,
            ));
        }
    }

    fn panel_elements(
        &mut self,
        renderer: &mut GlesRenderer,
        view: &View,
        layer: Layer,
        out: &mut Vec<Element>,
    ) {
        let panels: Vec<_> = (self.panels_on(layer))
            .map(|p| (p.layer.clone(), Paw::panel_rect(p), p.glass))
            .collect();
        for (panel, rect, glass) in panels {
            let surface = panel.wl_surface();
            self.popup_elements(renderer, view, surface, (rect.x, rect.y).into(), out);
            // The dock and the desktop have shapes of their own.
            let round = matches!(panel.namespace(), "pawshell-menu" | "pawshell-banner");
            let corners = round.then(|| self.corners(renderer, view, rect)).flatten();
            let at = view.at(rect.x, rect.y);
            surface_elements(renderer, view, surface, at, corners.as_ref(), out);
            if round {
                self.shadow(renderer, view, surface, rect, out);
            }
            let glass = glass.or(round.then_some(ipc::Glass {
                x: 0.,
                y: 0.,
                w: rect.w as f32,
                h: rect.h as f32,
                radius: RADIUS as f32,
                opacity: 1.,
            }));
            if let Some(glass) = glass {
                self.glass(renderer, view, surface, rect, glass, out);
            }
        }
    }

    fn glass(
        &mut self,
        renderer: &mut GlesRenderer,
        view: &View,
        surface: &WlSurface,
        rect: Rect,
        glass: ipc::Glass,
        out: &mut Vec<Element>,
    ) {
        if !view.effects {
            return;
        }
        let Some(program) = self.effects.round(renderer) else {
            return;
        };
        let place: Rectangle<f64, Logical> = Rectangle::new(
            (
                f64::from(rect.x - view.rect.x) + f64::from(glass.x),
                f64::from(rect.y - view.rect.y) + f64::from(glass.y),
            )
                .into(),
            (f64::from(glass.w), f64::from(glass.h)).into(),
        );
        let cut = Cut {
            whole: place.to_physical_precise_round(view.scale),
            radius: glass.radius * view.scale as f32,
            opacity: glass.opacity,
            program,
        };
        let size = view.physical(view.rect).size;
        let key = (surface.id(), (view.rect.x, view.rect.y));
        let kept = !view.aside;
        let scale = view.scale;
        let pane = (self.effects.glass).pane(renderer, key, kept, cut, size, scale);
        out.extend(pane.map(Element::Glass));
    }

    fn corners(&mut self, renderer: &mut GlesRenderer, view: &View, rect: Rect) -> Option<Corners> {
        if !view.effects {
            return None;
        }
        let height = (view.rect.h as f64 * view.scale).round() as i32;
        let of = view.physical(rect);
        self.effects.corners(renderer, of, view.scale, height)
    }

    fn shadow(
        &mut self,
        renderer: &mut GlesRenderer,
        view: &View,
        surface: &WlSurface,
        rect: Rect,
        out: &mut Vec<Element>,
    ) {
        if !view.shadows {
            return;
        }
        let from = (view.rect.x, view.rect.y);
        let there = Rectangle::new(
            (rect.x - from.0, rect.y - from.1).into(),
            (rect.w, rect.h).into(),
        );
        let shadow = self.effects.shadow(renderer, surface.id(), from, there);
        out.extend(shadow.map(Element::Shadow));
    }

    /// The menus of a window or a panel whose geometry begins at `at`.
    fn popup_elements(
        &self,
        renderer: &mut GlesRenderer,
        view: &View,
        surface: &WlSurface,
        at: Point<i32, Logical>,
        out: &mut Vec<Element>,
    ) {
        for (popup, offset) in popups(surface) {
            let at = at + offset - popup.geometry().loc;
            surface_elements(
                renderer,
                view,
                popup.wl_surface(),
                view.at(at.x, at.y),
                None,
                out,
            );
        }
    }

    pub fn window_elements(
        &mut self,
        renderer: &mut GlesRenderer,
        view: &View,
        index: usize,
        out: &mut Vec<Element>,
    ) {
        let active = self.active == Some(self.windows[index].id);
        let hover = self
            .input
            .hover
            .filter(|(id, _)| *id == self.windows[index].id);
        let win = &self.windows[index];
        let (surface, loc, frame) = (win.surface(), win.loc, win.frame());
        let framed = win.framed();
        let round = framed && !win.maximized && !win.fullscreen;
        let at = loc - win.window.geometry().loc;
        self.popup_elements(renderer, view, &surface, loc, out);
        let corners = round.then(|| self.corners(renderer, view, frame)).flatten();
        let at = view.at(at.x, at.y);
        surface_elements(renderer, view, &surface, at, corners.as_ref(), out);
        if !framed {
            return;
        }
        let win = &mut self.windows[index];
        let (text, _) = win.names();
        let maximized = win.maximized;
        let part = hover.map(|h| h.1);
        let bar = self.frames.draw(
            &mut win.title,
            frame.w,
            view.scale,
            text,
            active,
            maximized,
            part,
        );
        if let Some(bar) = bar {
            let physical = |v: i32| (v as f64 * view.scale).round() as i32;
            let size = (physical(frame.w).max(1), physical(frame::HEIGHT).max(1));
            let at = view.at(frame.x, frame.y);
            let bar = picture(renderer, at, bar, view.scale, Kind::Unspecified, size);
            out.extend(bar.map(|bar| match (bar, corners) {
                (Element::Memory(inner), Some(corners)) => {
                    Element::RoundMemory(Rounded { inner, corners })
                }
                (bar, _) => bar,
            }));
        }
        if round {
            self.shadow(renderer, view, &surface, frame, out);
        }
    }

    /// Tells apps on a display that what they showed was drawn: time for
    /// their next.
    pub fn send_frames(&mut self, output: &Output) {
        self.drawn();
        let time = self.start.elapsed();
        let rect = Self::output_rect(output);
        let to = |surface: &WlSurface| {
            let on = |_: &WlSurface, _: &_| Some(output.clone());
            send_frames_surface_tree(surface, output, time, Some(Duration::ZERO), on);
        };
        self.lock_drawn(output);
        for (on, surface) in self.lock_surfaces() {
            if overlaps(Self::output_rect(on), rect) {
                on.enter(surface);
                to(surface);
            }
        }
        for panel in &self.panels {
            // One waiting to be shown is nowhere yet.
            if panel.mapped && !overlaps(Self::panel_rect(panel), rect) {
                continue;
            }
            to(panel.layer.wl_surface());
            for (popup, _) in popups(panel.layer.wl_surface()) {
                to(popup.wl_surface());
            }
        }
        for win in self.windows.iter() {
            let frame = win.frame();
            let there = overlaps(frame, rect);
            let surface = win.surface();
            // Which outputs an app is on tells it its scale.
            win.window.with_surfaces(|surface, _| {
                for output in &self.outputs {
                    if overlaps(frame, Self::output_rect(output)) && self.is_shown(win) {
                        output.enter(surface);
                    } else {
                        output.leave(surface);
                    }
                }
            });
            if there && self.is_shown(win) {
                to(&surface);
                for (popup, _) in popups(&surface) {
                    to(popup.wl_surface());
                }
            }
        }
        if let CursorImageStatus::Surface(surface) = &self.cursor {
            to(surface);
        }
        if let Some(icon) = &self.dnd_icon {
            to(icon);
        }
    }

    /// Pixels, as BGRX rows, of an area of the screen or of a window's
    /// frame (whether it can be seen or not). All of a window comes with
    /// its [`outline`] in the fourth byte.
    pub fn capture(&mut self, window: Option<u64>, rect: Rect) -> anyhow::Result<Vec<u8>> {
        anyhow::ensure!(
            rect.w > 0 && rect.h > 0 && rect.w <= 16384 && rect.h <= 16384,
            "no such area"
        );
        let mut view = View {
            rect,
            scale: 1.,
            cursor: false,
            effects: true,
            shadows: window.is_none(),
            aside: true,
        };
        anyhow::ensure!(
            window.is_none() || !self.is_locked(),
            "the screen is locked"
        );
        let index = window.and_then(|id| self.index(id));
        let panel = (self.panels.iter())
            .find(|p| p.mapped && Some(p.id) == window)
            .map(|p| (p.layer.clone(), Paw::panel_rect(p)));
        if let (Some(id), None, None) = (window, index, &panel) {
            anyhow::bail!("no window {id}");
        }
        let mut backend = self
            .backend
            .take()
            .ok_or(anyhow::anyhow!("nothing draws yet"))?;
        let renderer = backend.renderer();
        let mut elements = Vec::new();
        match (index, panel) {
            (None, Some((layer, place))) => {
                view.rect.x += place.x;
                view.rect.y += place.y;
                let at = view.at(place.x, place.y);
                surface_elements(renderer, &view, layer.wl_surface(), at, None, &mut elements);
            }
            (Some(index), _) => {
                let frame = self.windows[index].frame();
                view.rect.x += frame.x;
                view.rect.y += frame.y;
                self.window_elements(renderer, &view, index, &mut elements);
            }
            (None, None) => elements = self.elements(renderer, &view),
        }
        let ground = match window {
            Some(_) => Color32F::TRANSPARENT,
            None => GROUND,
        };
        let pixels = shoot(renderer, &elements, (rect.w, rect.h), ground);
        self.backend = Some(backend);
        let mut pixels = pixels?;
        if let Some(index) = index {
            let frame = self.windows[index].frame();
            outline(&mut pixels, rect, (frame.w, frame.h));
        }
        Ok(pixels)
    }
}

fn surface_elements(
    renderer: &mut GlesRenderer,
    view: &View,
    surface: &WlSurface,
    at: Point<i32, Physical>,
    corners: Option<&Corners>,
    out: &mut Vec<Element>,
) {
    let (scale, kind) = (Scale::from(view.scale), Kind::Unspecified);
    let elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        render_elements_from_surface_tree(renderer, surface, at, scale, 1., kind);
    out.extend(elements.into_iter().map(|inner| match corners {
        Some(corners) => Element::RoundSurface(Rounded {
            inner,
            corners: corners.clone(),
        }),
        None => Element::Surface(inner),
    }));
}

fn popups(
    surface: &WlSurface,
) -> impl Iterator<Item = (smithay::desktop::PopupKind, Point<i32, Logical>)> {
    smithay::desktop::PopupManager::popups_for_surface(surface)
}

fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

/// How far in from a window's edges its round corners can reach.
const CORNER: i32 = 32;

/// Makes the fourth byte of a window's picture its outline: 0 outside its
/// round corners, 255 inside. The colours there become those beside them, as
/// if it were square: who takes windows as opaque (most X clients) would
/// show black otherwise. `rect` is what the picture has of a window so
/// large; only all of it has an outline.
fn outline(pixels: &mut [u8], rect: Rect, (w, h): (i32, i32)) {
    let reach = CORNER.min(w / 2).min(h / 2);
    let whole = rect.x <= 0 && rect.y <= 0 && rect.x + rect.w >= w && rect.y + rect.h >= h;
    let at = |x: i32, y: i32| (((y - rect.y) * rect.w + x - rect.x) * 4) as usize;
    let mut edges = Vec::new();
    for (right, bottom) in [(false, false), (true, false), (false, true), (true, true)] {
        if !whole || reach == 0 {
            break;
        }
        let place = |i: i32, j: i32| {
            let x = if right { w - 1 - i } else { i };
            at(x, if bottom { h - 1 - j } else { j })
        };
        let alpha = |pixels: &[u8], i, j| pixels[place(i, j) + 3] as i32;
        // How opaque it is inside (a terminal may be see-through), and at
        // its very corner, where an app's own shadow may be.
        let inside = (reach / 2..reach)
            .map(|k| alpha(pixels, k, reach - 1).min(alpha(pixels, reach - 1, k)))
            .min()
            .unwrap_or(0);
        let outside = alpha(pixels, 0, 0);
        if outside >= inside {
            continue;
        }
        // From the inside out, for a row with nothing solid (a faint edge)
        // to take the one before.
        for j in (0..reach).rev() {
            let edge = (0..reach).find(|i| alpha(pixels, *i, j) >= inside);
            let from = edge.map(|edge| place(edge, j));
            for i in 0..edge.unwrap_or(reach) {
                let to = place(i, j);
                let cover = (alpha(pixels, i, j) - outside).max(0) * 255 / (inside - outside);
                edges.push((to, cover as u8));
                let beside = from.or_else(|| (j + 1 < reach).then(|| place(i, j + 1)));
                if let Some(beside) = beside {
                    pixels.copy_within(beside..beside + 3, to);
                }
            }
        }
    }
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    for (to, cover) in edges {
        pixels[to + 3] = cover;
    }
}

/// Draws elements aside and reads them back.
pub fn shoot(
    renderer: &mut GlesRenderer,
    elements: &[Element],
    size: (i32, i32),
    ground: Color32F,
) -> anyhow::Result<Vec<u8>> {
    let mut texture: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, size.into())?;
    let mut target = renderer.bind(&mut texture)?;
    let mut tracker = OutputDamageTracker::new(size, 1., Transform::Normal);
    tracker
        .render_output(renderer, &mut target, 0, elements, ground)
        .map_err(|err| anyhow::anyhow!("drawing aside: {err}"))?;
    let area = Rectangle::from_size(size.into());
    let mapping = renderer.copy_framebuffer(&target, area, Fourcc::Abgr8888)?;
    let mut pixels = renderer.map_texture(&mapping)?.to_vec();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window's picture: `inside`, and `outside` where its corners are cut.
    fn window((w, h): (i32, i32), inside: [u8; 4], outside: [u8; 4]) -> Vec<u8> {
        let mut pixels = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let (x, y) = (x.min(w - 1 - x), y.min(h - 1 - y));
                pixels.extend(if x + y < 10 { outside } else { inside });
            }
        }
        pixels
    }

    #[test]
    fn round_corners_become_the_outline() {
        let size = (100, 80);
        let rect = Rect::new(0, 0, size.0, size.1);
        // Plain; see-through; with the app's own shadow around it.
        for (inside, outside) in [
            ([9, 8, 7, 255], [0; 4]),
            ([9, 8, 7, 128], [0; 4]),
            ([9, 8, 7, 255], [0, 0, 0, 60]),
        ] {
            let mut pixels = window(size, inside, outside);
            outline(&mut pixels, rect, size);
            assert_eq!(pixels, window(size, [9, 8, 7, 255], [9, 8, 7, 0]));
        }
        // Square, and a part of a round one: opaque.
        let mut square = window(size, [5, 5, 5, 128], [5, 5, 5, 128]);
        outline(&mut square, rect, size);
        assert!(square.chunks(4).all(|p| p == [5, 5, 5, 255]));
        let mut part = [9, 8, 7, 0].repeat(50 * 40);
        outline(&mut part, Rect::new(0, 0, 50, 40), size);
        assert!(part.chunks(4).all(|p| p == [9, 8, 7, 255]));
    }
}
