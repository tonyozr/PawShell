//! Title bars, for windows that do not draw their own: in the colours, font
//! and button order of the home desktop, as the shell tells.

use cosmic_text::{
    Align, Attrs, Buffer, Color, Ellipsize, EllipsizeHeightLimit, Family, FontSystem, Metrics,
    Shaping, SwashCache, Weight, Wrap,
};
use paw_wayland::ipc::Look;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::utils::Transform;
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Stroke};

/// A title bar's height.
pub const HEIGHT: i32 = 32;
/// A button's width, and its distance from the side.
const BUTTON: i32 = 34;
const SIDE: i32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Title,
    Minimize,
    Maximize,
    Close,
}

fn part_of(letter: char) -> Option<Part> {
    match letter {
        'I' => Some(Part::Minimize),
        'M' => Some(Part::Maximize),
        'C' => Some(Part::Close),
        _ => None,
    }
}

/// What a title bar was drawn for.
#[derive(Clone, Debug, PartialEq)]
struct Drawn {
    width: i32,
    scale: f64,
    title: String,
    active: bool,
    maximized: bool,
    hover: Option<Part>,
    look: u32,
}

/// A window's title bar as drawn last.
#[derive(Default)]
pub struct Title {
    drawn: Option<(Drawn, MemoryRenderBuffer)>,
}

#[derive(Default)]
pub struct Frames {
    look: Look,
    /// Counts the looks there were.
    revision: u32,
    /// Read when first needed: it takes a moment.
    fonts: Option<(FontSystem, SwashCache)>,
}

impl Frames {
    pub fn set_look(&mut self, look: Look) {
        if self.look != look {
            self.look = look;
            self.revision += 1;
        }
    }

    /// The buttons and where each begins, in a title bar so wide.
    fn buttons(&self, width: i32) -> Vec<(Part, i32)> {
        let left = self.look.left.chars().filter_map(part_of);
        let mut all: Vec<(Part, i32)> = left
            .enumerate()
            .map(|(i, part)| (part, SIDE + i as i32 * BUTTON))
            .collect();
        let right = self.look.right.chars().rev().filter_map(part_of);
        all.extend(
            right
                .enumerate()
                .map(|(i, part)| (part, width - SIDE - (i as i32 + 1) * BUTTON)),
        );
        all
    }

    /// What is at a point of a title bar.
    pub fn part(&self, width: i32, x: i32, _y: i32) -> Part {
        let buttons = self.buttons(width);
        let there = buttons
            .iter()
            .find(|(_, at)| (*at..at + BUTTON).contains(&x));
        there.map_or(Part::Title, |b| b.0)
    }

    /// The title bar's picture, drawn again only when something about it
    /// changed.
    #[allow(clippy::too_many_arguments)]
    pub fn draw<'a>(
        &mut self,
        title: &'a mut Title,
        width: i32,
        scale: f64,
        text: String,
        active: bool,
        maximized: bool,
        hover: Option<Part>,
    ) -> Option<&'a MemoryRenderBuffer> {
        let wanted = Drawn {
            width,
            scale,
            title: text,
            active,
            maximized,
            hover,
            look: self.revision,
        };
        if title.drawn.as_ref().map(|d| &d.0) != Some(&wanted) {
            let pixels = self.paint(&wanted)?;
            let size = (pixels.width() as i32, pixels.height() as i32);
            let buffer = MemoryRenderBuffer::from_slice(
                pixels.data(),
                Fourcc::Abgr8888,
                size,
                1,
                Transform::Normal,
                None,
            );
            title.drawn = Some((wanted, buffer));
        }
        title.drawn.as_ref().map(|d| &d.1)
    }

    fn paint(&mut self, it: &Drawn) -> Option<Pixmap> {
        let scale = it.scale as f32;
        let physical = |v: i32| (v as f32 * scale).round() as u32;
        let mut map = Pixmap::new(physical(it.width).max(1), physical(HEIGHT).max(1))?;
        let which = usize::from(!it.active);
        let (ground, ink) = (self.look.title[which], self.look.text[which]);
        map.fill(rgb(ground, 255));
        for (part, at) in self.buttons(it.width) {
            let middle = ((at + BUTTON / 2) as f32 * scale, HEIGHT as f32 / 2. * scale);
            let hover = it.hover == Some(part);
            button(&mut map, part, middle, scale, ink, hover, it.maximized);
        }
        self.write(&mut map, it, ink);
        Some(map)
    }

    fn write(&mut self, map: &mut Pixmap, it: &Drawn, ink: u32) {
        let buttons = self.buttons(it.width);
        let half = it.width / 2;
        let left = buttons.iter().filter(|b| b.1 < half).map(|b| b.1 + BUTTON);
        let right = buttons.iter().filter(|b| b.1 >= half).map(|b| b.1);
        // Centred in the bar as long as it fits between the buttons.
        let taken = left
            .max()
            .unwrap_or(0)
            .max(it.width - right.min().unwrap_or(it.width))
            + 8;
        let room = it.width - 2 * taken;
        if room < 24 || it.title.is_empty() {
            return;
        }
        let scale = it.scale as f32;
        let (family, points) = match &self.look.font {
            Some((family, points)) => (Family::Name(family), *points),
            None => (Family::SansSerif, 10.),
        };
        let (fonts, cache) = self
            .fonts
            .get_or_insert_with(|| (FontSystem::new(), SwashCache::new()));
        let size = points * 96. / 72. * scale;
        let mut text = Buffer::new(fonts, Metrics::new(size, size * 1.3));
        text.set_wrap(Wrap::None);
        text.set_ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(1)));
        text.set_size(Some(room as f32 * scale), Some(size * 1.4));
        let attrs = Attrs::new().family(family).weight(Weight::BOLD);
        text.set_text(&it.title, &attrs, Shaping::Advanced, Some(Align::Center));
        text.shape_until_scroll(fonts, false);
        let [_, r, g, b] = ink.to_be_bytes();
        let left = (taken as f32 * scale) as i32;
        let top = ((HEIGHT as f32 * scale - size * 1.3) / 2.).round() as i32;
        let (w, h) = (map.width() as i32, map.height() as i32);
        let data = map.data_mut();
        text.draw(fonts, cache, Color::rgb(r, g, b), |x, y, dw, dh, color| {
            let alpha = u32::from(color.a());
            for y in y + top..y + top + dh as i32 {
                for x in x + left..x + left + dw as i32 {
                    if x < 0 || y < 0 || x >= w || y >= h {
                        continue;
                    }
                    let at = ((y * w + x) * 4) as usize;
                    // The ground is opaque: so is what comes out.
                    for (i, c) in [color.r(), color.g(), color.b()].into_iter().enumerate() {
                        let under = u32::from(data[at + i]);
                        let over = u32::from(c);
                        data[at + i] = ((over * alpha + under * (255 - alpha)) / 255) as u8;
                    }
                }
            }
        });
    }
}

fn rgb(color: u32, alpha: u8) -> tiny_skia::Color {
    let [_, r, g, b] = color.to_be_bytes();
    tiny_skia::Color::from_rgba8(r, g, b, alpha)
}

fn button(
    map: &mut Pixmap,
    part: Part,
    (x, y): (f32, f32),
    scale: f32,
    ink: u32,
    hover: bool,
    maximized: bool,
) {
    let mut paint = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    let unmoved = tiny_skia::Transform::identity();
    let mut ink = ink;
    if hover {
        let close = part == Part::Close;
        paint.set_color(if close {
            rgb(0xe0443e, 255)
        } else {
            rgb(ink, 34)
        });
        if let Some(disc) = PathBuilder::from_circle(x, y, 12. * scale) {
            map.fill_path(&disc, &paint, FillRule::Winding, unmoved, None);
        }
        if close {
            ink = 0xffffff;
        }
    }
    paint.set_color(rgb(ink, 255));
    let r = 4.5 * scale;
    let mut path = PathBuilder::new();
    match part {
        Part::Close => {
            path.move_to(x - r, y - r);
            path.line_to(x + r, y + r);
            path.move_to(x + r, y - r);
            path.line_to(x - r, y + r);
        }
        Part::Minimize => {
            path.move_to(x - r, y + r);
            path.line_to(x + r, y + r);
        }
        Part::Maximize => {
            let r = if maximized { r * 0.7 } else { r };
            if let Some(rect) = tiny_skia::Rect::from_ltrb(x - r, y - r, x + r, y + r) {
                path.push_rect(rect);
            }
        }
        Part::Title => {}
    }
    if let Some(path) = path.finish() {
        let stroke = Stroke {
            width: 1.4 * scale,
            ..Stroke::default()
        };
        map.stroke_path(&path, &paint, &stroke, unmoved, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_are_where_they_are_drawn() {
        let mut frames = Frames::default();
        assert_eq!(frames.part(400, 395, 5), Part::Close);
        assert_eq!(frames.part(400, 400 - SIDE - BUTTON - 1, 5), Part::Maximize);
        assert_eq!(frames.part(400, 20, 5), Part::Title);
        frames.set_look(Look {
            left: "C".into(),
            right: "I".into(),
            ..Look::default()
        });
        assert_eq!(frames.part(400, 20, 5), Part::Close);
        assert_eq!(frames.part(400, 380, 5), Part::Minimize);
    }
}
