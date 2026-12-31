//! Desktop windows of X clients of our own X server: the ones whose
//! `_NET_WM_WINDOW_TYPE` is `_NET_WM_WINDOW_TYPE_DESKTOP`.
//!
//! The desktop is one surface, the wallpaper at the bottom and the menu
//! bar on top. The server, being the compositor, hands these windows over
//! (`HostEvent::Desktop`) and they are laid in between, in their stacking
//! order, drawn whole as any X window is. Where their SHAPE input region
//! is, they take the pointer; elsewhere it goes on to the desktop. On
//! another X server the same client is a desktop window over the shell's
//! own (the window manager's stacking); nothing here is needed there.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, ScrollEvent,
    StatefulInteractiveElement as _, Styled as _, Window, canvas, div, px,
};
use paw_xserver::Pointer;
use paw_xserver::ui::Painter;

/// What a display's desktop keeps of those windows between frames.
#[derive(Default)]
pub struct XDesktop {
    painters: HashMap<u32, Painter>,
    /// Buttons pressed on each window (bit n: button n): their release
    /// is the window's, wherever it happens.
    held: HashMap<u32, Rc<Cell<u8>>>,
}

impl XDesktop {
    /// The windows `ids` (bottom to top) where they lie on this display,
    /// whose desktop window is at `origin` (global, logical pixels). None
    /// when there are none.
    pub fn layer(
        &mut self,
        ids: &[u32],
        origin: Point<Pixels>,
        window: &mut Window,
        _cx: &mut App,
    ) -> Option<AnyElement> {
        self.painters.retain(|id, _| ids.contains(id));
        self.held.retain(|id, _| ids.contains(id));
        let server = crate::xtray::server()?;
        if ids.is_empty() {
            return None;
        }
        let factor = window.scale_factor().round().max(1.) as u32;
        let mut layer = div().absolute().top_0().left_0().size_full();
        for &id in ids {
            let Some(top) = server.toplevel(id) else {
                continue;
            };
            let layers = server.scene(id);
            let images = self
                .painters
                .entry(id)
                .or_default()
                .prepare(&layers, factor, window);
            let argb = top.argb;
            let left = top.x as f32 - f32::from(origin.x);
            let top_y = top.y as f32 - f32::from(origin.y);
            let picture = canvas(
                |_, _, _| (),
                move |bounds: Bounds<Pixels>, (), window, cx| {
                    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                        paw_xserver::ui::paint(&layers, &images, argb, bounds, 1., window, cx)
                    });
                },
            )
            .absolute()
            .left(px(left))
            .top(px(top_y))
            .w(px(top.width as f32))
            .h(px(top.height as f32));
            layer = layer.child(picture);
            let rects = server.input_region(id).unwrap_or_default();
            let held = self.held.entry(id).or_default();
            for (n, (x, y, w, h)) in rects.into_iter().enumerate() {
                let at = (left + x as f32, top_y + y as f32);
                layer = layer.child(input(id, n, at, (w, h), (left, top_y), held.clone()));
            }
        }
        Some(layer.into_any_element())
    }
}

/// One rectangle of a window's input region: the pointer there is the
/// window's (`corner` is the window's top left in the desktop).
fn input(
    id: u32,
    n: usize,
    at: (f32, f32),
    size: (u16, u16),
    corner: (f32, f32),
    held: Rc<Cell<u8>>,
) -> impl IntoElement {
    let local = move |p: Point<Pixels>| -> (i32, i32) {
        (
            (f32::from(p.x) - corner.0).floor() as i32,
            (f32::from(p.y) - corner.1).floor() as i32,
        )
    };
    let send = move |what: Pointer, p: Point<Pixels>, mods: u16| {
        if let Some(server) = crate::xtray::server() {
            let (x, y) = local(p);
            server.pointer(id, what, x, y, mods);
        }
    };
    let mut hit = div()
        .id(gpui::ElementId::Name(format!("x-desktop-{id}-{n}").into()))
        .absolute()
        .left(px(at.0))
        .top(px(at.1))
        .w(px(size.0 as f32))
        .h(px(size.1 as f32))
        .on_mouse_move(move |e: &MouseMoveEvent, _, _| {
            send(Pointer::Move, e.position, x_mods(&e.modifiers))
        })
        .on_hover(move |hovered, _, _| {
            if !hovered {
                send(Pointer::Leave, Point::default(), 0)
            }
        })
        .on_scroll(move |e: &ScrollEvent, window, cx| {
            let dy = f32::from(e.delta.pixel_delta(window.line_height()).y);
            if dy != 0. {
                let button = if dy > 0. { 4 } else { 5 };
                let mods = x_mods(&e.modifiers);
                send(Pointer::Press(button), e.position, mods);
                send(Pointer::Release(button), e.position, mods);
            }
            cx.stop_propagation();
        });
    for (button, x) in [
        (MouseButton::Left, 1u8),
        (MouseButton::Middle, 2),
        (MouseButton::Right, 3),
    ] {
        let (down, up, up_out) = (held.clone(), held.clone(), held.clone());
        // Let go of, if it was pressed here.
        let release = move |held: &Cell<u8>, e: &MouseUpEvent| {
            if held.get() & 1 << x != 0 {
                held.set(held.get() & !(1 << x));
                send(Pointer::Release(x), e.position, x_mods(&e.modifiers));
            }
        };
        hit = hit
            .on_mouse_down(button, move |e: &MouseDownEvent, _, cx| {
                down.set(down.get() | 1 << x);
                send(Pointer::Press(x), e.position, x_mods(&e.modifiers));
                cx.stop_propagation();
            })
            .on_mouse_up(button, move |e: &MouseUpEvent, _, cx| {
                release(&up, e);
                cx.stop_propagation();
            })
            .on_mouse_up_out(button, move |e: &MouseUpEvent, _, _| release(&up_out, e));
    }
    hit
}

fn x_mods(m: &gpui::Modifiers) -> u16 {
    (m.shift as u16)
        | ((m.control as u16) << 2)
        | ((m.alt as u16) << 3)
        | ((m.platform as u16) << 6)
}

/// The mean luminance of `strip` (global logical pixels: where a menu bar
/// lies) once the windows `ids` (bottom to top) are laid over a surface of
/// luminance `below`: what the desktop composites there, measured. Each
/// window counts with what it draws, pixel by pixel, by its alpha.
pub fn luminance_under(ids: &[u32], below: f32, strip: (i32, i32, u32, u32)) -> f32 {
    let Some(server) = crate::xtray::server() else {
        return below;
    };
    let (sx, sy, w, h) = strip;
    let mut under = below;
    for &id in ids {
        let Some(top) = server.toplevel(id) else {
            continue;
        };
        if let Some(bgra) = server.picture(id, (sx - top.x, sy - top.y, w, h)) {
            under = over(under, &bgra);
        }
    }
    under
}

/// The mean luminance of straight BGRA pixels laid over `below`.
fn over(below: f32, bgra: &[u8]) -> f32 {
    let n = bgra.len() / 4;
    if n == 0 {
        return below;
    }
    let sum: f32 = bgra
        .as_chunks()
        .0
        .iter()
        .map(|[b, g, r, a]| {
            let alpha = *a as f32 / 255.;
            let rgb = (*r as u32) << 16 | (*g as u32) << 8 | *b as u32;
            alpha * crate::state::luminance_of_color(rgb) + (1. - alpha) * below
        })
        .sum();
    sum / n as f32
}

#[cfg(test)]
mod tests {
    use super::over;

    #[test]
    fn what_is_laid_over_counts_by_its_alpha() {
        // Nothing drawn: what was under. Opaque black: black.
        assert_eq!(over(0.9, &[0, 0, 0, 0]), 0.9);
        assert_eq!(over(0.9, &[0, 0, 0, 255]), 0.);
        // Half the strip half see-through black: a quarter darker.
        let half = over(1., &[0, 0, 0, 128, 0, 0, 0, 0]);
        assert!((half - 0.749).abs() < 0.01, "{half}");
    }
}
