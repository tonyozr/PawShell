//! Paints the editor in memory, and sends the server what changed.

use anyhow::{Context, Result, ensure};
use cosmic_text::{Align, Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache};
use x11rb::{
    connection::{Connection, RequestConnection},
    protocol::xproto::{
        AtomEnum, ConnectionExt as _, CreateGCAux, Gcontext, ImageFormat, ImageOrder,
        SubwindowMode, Window,
    },
};

use super::monitors::Display;
use crate::{
    knife::Knife,
    layout::{Area, MOST},
};

/// Red, green and blue in 0xRRGGBB, as all is painted here.
type Colour = u32;

// Greys with a steel tint, from the darkest. The same as on Windows.
const DARK: Colour = 0x0d1114;
const PLATE: Colour = 0x1f242a;
const EDGE: Colour = 0x5c6975;
const STEEL: Colour = 0x9eadbd;
const LIGHT: Colour = 0xe6edf5;

/// `alpha` of 256 of a colour over another.
fn mix(under: Colour, over: Colour, alpha: u32) -> Colour {
    let part = |mask: u32| {
        let (u, o) = (u64::from(under & mask), u64::from(over & mask));
        ((u * u64::from(256 - alpha) + o * u64::from(alpha)) >> 8) as u32 & mask
    };
    part(0xff00ff) | part(0x00ff00)
}

/// How the server's pixels hold a colour: where it begins and its bits.
#[derive(Clone, Copy, PartialEq)]
struct Pixels([(u32, u32); 3]);

impl Pixels {
    /// They are as here.
    const SAME: Pixels = Pixels([(16, 8), (8, 8), (0, 8)]);

    fn read(self, pixel: u32) -> Colour {
        self.0.iter().fold(0, |all, &(at, bits)| {
            all << 8 | (pixel >> at << (32 - bits) >> 24)
        })
    }

    fn write(self, colour: Colour) -> u32 {
        let parts = [colour >> 16 & 255, colour >> 8 & 255, colour & 255];
        // 255 becomes the most there is.
        let one =
            |(part, (at, bits)): (u32, (u32, u32))| ((part * 0x0101_0101) >> (32 - bits)) << at;
        parts.into_iter().zip(self.0).map(one).sum()
    }
}

/// The painting. Rectangles go from a point to another, that one not in it.
struct Paper {
    w: i32,
    h: i32,
    dots: Vec<Colour>,
}

impl Paper {
    fn fill(&mut self, (x0, y0, x1, y1): (i32, i32, i32, i32), of: Colour, alpha: u32) {
        let (x0, x1) = (x0.clamp(0, self.w), x1.clamp(0, self.w));
        if x0 >= x1 {
            return;
        }
        for y in y0.max(0)..y1.min(self.h) {
            let row = (y * self.w) as usize;
            let row = &mut self.dots[row + x0 as usize..row + x1 as usize];
            if alpha >= 256 {
                row.fill(of);
            } else {
                row.iter_mut().for_each(|dot| *dot = mix(*dot, of, alpha));
            }
        }
    }

    /// Lines of this width, the outer side on the rectangle's edge.
    fn frame(&mut self, (x0, y0, x1, y1): (i32, i32, i32, i32), width: i32, of: Colour) {
        self.fill((x0, y0, x1, y0 + width), of, 256);
        self.fill((x0, y1 - width, x1, y1), of, 256);
        self.fill((x0, y0, x0 + width, y1), of, 256);
        self.fill((x1 - width, y0, x1, y1), of, 256);
    }
}

pub struct Canvas<'a> {
    display: &'a Display,
    window: Window,
    gc: Option<Gcontext>,
    depth: u8,
    pixels: Pixels,
    /// The screen as it was, darkened.
    base: Vec<Colour>,
    paper: Paper,
    /// What the window shows, if that is known.
    sent: Vec<Colour>,
    fonts: FontSystem,
    glyphs: SwashCache,
    /// Of texts and what goes with them.
    scale: f32,
}

/// How much larger than at 96 dots an inch things are to be: `Xft.dpi`.
fn scale(display: &Display) -> Result<f32> {
    let (name, string) = (AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING);
    let get = (display.conn).get_property(false, display.root, name, string, 0, 1 << 16)?;
    let text = get.reply()?.value;
    let text = String::from_utf8_lossy(&text);
    let dpi = text.lines().find_map(|l| l.strip_prefix("Xft.dpi:"));
    let dpi = dpi.and_then(|v| v.trim().parse::<f32>().ok());
    Ok(dpi.map_or(1.0, |v| (v / 96.0).clamp(1.0, 4.0)))
}

impl<'a> Canvas<'a> {
    /// Takes the picture of what is there: the window is not to be shown yet.
    pub fn new(display: &'a Display, window: Window, rect: Area) -> Result<Self> {
        let c = &display.conn;
        let setup = c.setup();
        let screen = &setup.roots[display.screen];
        let depth = screen.root_depth;
        let bits = setup.pixmap_formats.iter().find(|f| f.depth == depth);
        let visual = (screen.allowed_depths.iter())
            .flat_map(|d| &d.visuals)
            .find(|v| v.visual_id == screen.root_visual)
            .context("The X server does not say how it shows colours.")?;
        let masks = [visual.red_mask, visual.green_mask, visual.blue_mask];
        ensure!(
            bits.is_some_and(|f| f.bits_per_pixel == 32)
                && masks.iter().all(|m| m.count_ones() >= 8),
            "The screen has too few colours."
        );
        ensure!(
            (setup.image_byte_order == ImageOrder::LSB_FIRST) == cfg!(target_endian = "little"),
            "The X server is on a machine of another kind."
        );
        let pixels = Pixels(masks.map(|m| (m.trailing_zeros(), m.count_ones())));

        let (w, h) = (rect.w, rect.h);
        let everything = CreateGCAux::new().subwindow_mode(SubwindowMode::INCLUDE_INFERIORS);
        let (copy, shot) = (c.generate_id()?, c.generate_id()?);
        // By a pixmap: windows of another depth come out right.
        c.create_pixmap(depth, shot, display.root, w as u16, h as u16)?;
        c.create_gc(copy, display.root, &everything)?;
        let (x, y) = (rect.x as i16, rect.y as i16);
        c.copy_area(display.root, shot, copy, x, y, 0, 0, w as u16, h as u16)?;
        let (format, all) = (ImageFormat::Z_PIXMAP, u32::MAX);
        let image = c.get_image(format, shot, 0, 0, w as u16, h as u16, all)?;
        let image = image.reply()?.data;
        c.free_pixmap(shot)?;
        c.free_gc(copy)?;
        let base = image.as_chunks::<4>().0.iter();
        let base: Vec<Colour> = base
            .map(|p| mix(pixels.read(u32::from_ne_bytes(*p)), DARK, 154))
            .collect();
        ensure!(
            base.len() == w as usize * h as usize,
            "The X server gave a picture of another size."
        );
        Ok(Canvas {
            display,
            window,
            gc: None,
            depth,
            pixels,
            paper: Paper {
                w,
                h,
                dots: base.clone(),
            },
            base,
            sent: Vec::new(),
            fonts: FontSystem::new(),
            glyphs: SwashCache::new(),
            scale: scale(display)?,
        })
    }

    /// The window has lost what it showed.
    pub fn forget(&mut self) {
        self.sent.clear();
    }

    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    /// Text on a dark plate, with its middle at the point.
    fn plate(&mut self, text: &str, size: f32, (x, y): (i32, i32), of: Colour) {
        let size = size * self.scale;
        let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(size, (size * 1.35).round()));
        let attrs = Attrs::new().family(Family::SansSerif);
        buffer.set_size(None, None);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.fonts, false);
        let wide = buffer.layout_runs().map(|r| r.line_w).fold(0.0, f32::max);
        let lines = buffer.layout_runs().count() as f32;
        let (wide, high) = (wide.ceil(), lines * buffer.metrics().line_height);
        // Lines are centred in a width that is given.
        buffer.set_size(Some(wide + 1.0), None);
        buffer.set_text(text, &attrs, Shaping::Advanced, Some(Align::Center));
        buffer.shape_until_scroll(&mut self.fonts, false);

        let half_w = wide as i32 / 2 + self.px(14.0);
        let half_h = high as i32 / 2 + self.px(7.0);
        // Whole on the screen.
        let edge = self.px(8.0);
        let (least_x, least_y) = (half_w + edge, half_h + edge);
        let x = x.clamp(least_x, (self.paper.w - least_x).max(least_x));
        let y = y.clamp(least_y, (self.paper.h - least_y).max(least_y));
        let plate = (x - half_w, y - half_h, x + half_w, y + half_h);
        self.paper.fill(plate, PLATE, 240);
        self.paper.frame(plate, self.px(1.0), EDGE);
        let (left, top) = (x - wide as i32 / 2, y - high as i32 / 2);
        let colour = cosmic_text::Color(0xff00_0000 | of);
        let paper = &mut self.paper;
        let mut dot = |x: i32, y: i32, w: u32, h: u32, colour: cosmic_text::Color| {
            let alpha = u32::from(colour.a());
            let (x, y) = (left + x, top + y);
            let to = (x, y, x + w as i32, y + h as i32);
            paper.fill(to, colour.0 & 0xff_ffff, alpha + (alpha >> 7));
        };
        buffer.draw(&mut self.fonts, &mut self.glyphs, colour, &mut dot);
    }

    fn size_of(&mut self, a: &Area, of: Colour) {
        let middle = (a.x + a.w / 2, a.y + a.h / 2);
        self.plate(&format!("{} × {}", a.w, a.h), 22.0, middle, of);
    }

    fn paint(&mut self, s: &Knife) {
        self.paper.dots.copy_from_slice(&self.base);
        let areas = s.node.areas();
        let cut = s.place();
        let sides =
            cut.and_then(|(area, at, _)| area.cut(s.vertical, at).filter(|_| areas.len() < MOST));
        let thin = self.px(1.0);
        for a in &areas {
            // The cuts there are: half of each line is on either side.
            let r = (a.x, a.y, a.x + a.w, a.y + a.h);
            if cut.is_some_and(|c| c.0 == *a) {
                self.paper.fill(r, STEEL, 26);
            }
            self.paper.frame(r, thin, STEEL);
        }
        for a in &areas {
            if sides.is_none() || cut.is_some_and(|c| c.0 != *a) {
                self.size_of(a, STEEL);
            }
        }
        if let Some((a, at, share)) = cut {
            let of = if sides.is_some() { LIGHT } else { EDGE };
            // Wider where it sticks.
            let half = if share.is_some() { 2 * thin } else { thin };
            let line = if s.vertical {
                (at - half, a.y, at + half, a.y + a.h)
            } else {
                (a.x, at - half, a.x + a.w, at + half)
            };
            self.paper.fill(line, of, 256);
            for side in sides.iter().flatten() {
                self.size_of(side, LIGHT);
            }
            // By the pointer, off the line.
            let near = if s.vertical {
                (at + self.px(60.0), s.pointer.1)
            } else {
                (s.pointer.0, at - self.px(46.0))
            };
            if let (Some((n, d)), true) = (share, sides.is_some()) {
                self.plate(&format!("{n}/{d}"), 22.0, near, LIGHT);
            } else if areas.len() >= MOST {
                self.plate(&format!("No more than {MOST}"), 15.0, near, STEEL);
            } else if sides.is_none() {
                self.plate("Too small", 15.0, near, STEEL);
            }
        }
        let hint = "Move left and right for a vertical cut, up and down for a horizontal one\n\
                    Click: cut     Right click: remove the cut     Enter: apply     Esc: no split";
        let at = (self.paper.w / 2, self.paper.h - self.px(80.0));
        self.plate(hint, 15.0, at, STEEL);
    }

    pub fn draw(&mut self, s: &Knife) -> Result<()> {
        self.paint(s);
        self.send()
    }

    /// Sends what is not on the window yet.
    fn send(&mut self) -> Result<()> {
        let c = &self.display.conn;
        let gc = match self.gc {
            Some(gc) => gc,
            None => {
                let gc = c.generate_id()?;
                c.create_gc(gc, self.window, &CreateGCAux::new())?;
                *self.gc.insert(gc)
            }
        };
        let w = self.paper.w as usize;
        // In bands: each from the first to the last dot that changed.
        let most = c.maximum_request_bytes().saturating_sub(64) / 4 / w;
        let band = most.clamp(1, 32);
        for (i, new) in self.paper.dots.chunks(w * band).enumerate() {
            let (mut from, mut to) = (0, w);
            let at = i * w * band;
            if let Some(old) = self.sent.get(at..at + new.len()) {
                if old == new {
                    continue;
                }
                (from, to) = (w, 0);
                for (new, old) in new.chunks(w).zip(old.chunks(w)) {
                    let other = |x: &usize| new[*x] != old[*x];
                    if let Some(first) = (0..w).find(other) {
                        from = from.min(first);
                        to = to.max((0..w).rev().find(other).map_or(0, |x| x + 1));
                    }
                }
            }
            let mut data = Vec::with_capacity((to - from) * new.len() / w * 4);
            for row in new.chunks(w) {
                let row = row[from..to].iter();
                if self.pixels == Pixels::SAME {
                    data.extend(row.flat_map(|dot| dot.to_ne_bytes()));
                } else {
                    data.extend(row.flat_map(|dot| self.pixels.write(*dot).to_ne_bytes()));
                }
            }
            c.put_image(
                ImageFormat::Z_PIXMAP,
                self.window,
                gc,
                (to - from) as u16,
                (new.len() / w) as u16,
                from as i16,
                (i * band) as i16,
                0,
                self.depth,
                &data,
            )?;
        }
        c.flush()?;
        self.sent.clone_from(&self.paper.dots);
        // Not faster than the server shows it.
        c.get_input_focus()?.reply()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_go_to_the_server_and_back() {
        let deep = Pixels([(20, 10), (10, 10), (0, 10)]);
        for pixels in [Pixels::SAME, deep, Pixels([(0, 8), (8, 8), (16, 8)])] {
            for colour in [0, 0xffffff, 0x123456, DARK, LIGHT] {
                assert_eq!(pixels.read(pixels.write(colour)), colour);
            }
        }
        assert_eq!(deep.write(0xffffff), 0x3fff_ffff);
        assert_eq!(Pixels::SAME.write(0x123456), 0x123456);
    }

    #[test]
    fn mixes() {
        assert_eq!(mix(0x102030, 0xffffff, 0), 0x102030);
        assert_eq!(mix(0x102030, 0xabcdef, 256), 0xabcdef);
        assert_eq!(mix(0, 0xffffff, 128), 0x7f7f7f);
    }
}
