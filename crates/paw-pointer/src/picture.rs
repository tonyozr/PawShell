//! The cursor's picture at any size.
//!
//! What is on the screen is a small raster picture. Enlarged it would be a
//! blur, so as it grows it turns into a sharp one: the cursor theme's own
//! (its SVG, or a raster one large enough), else a drawing of ours in the
//! colours of the one on the screen. The two are matched by what is seen
//! of them, so the change does not show.

use std::path::Path;

use resvg::tiny_skia::{
    BlendMode, FilterQuality, Pixmap, PixmapPaint, PremultipliedColorU8, Transform,
};
use resvg::usvg;

/// A raster cursor.
#[derive(Clone, PartialEq, Debug)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub hot: (f32, f32),
    /// Premultiplied BGRA, top down.
    pub bgra: Vec<u8>,
}

/// What a cursor is, when that is known.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shape {
    Arrow,
    Beam,
    Other,
}

/// The theme's picture of a cursor, to be shown large.
pub enum Drawing {
    Svg { data: Vec<u8>, hot: (f32, f32) },
    Raster(Image),
}

/// A raster picture is good enough if it needs no more than this
/// enlarging: where we have a drawing of ours, and where not. There a soft
/// picture is still better than an arrow, which means something else.
const ENLARGED: f32 = 1.7;
const ENLARGED_OTHER: f32 = 8.;
/// The small picture turns into the large one between these scales.
const TURNS: (f32, f32) = (1.1, 1.8);
/// Never less than this many times its size, however big it is already.
const LEAST: f32 = 2.;
/// The large picture's longer side at most (physical px).
const LARGEST: f32 = 1200.;

/// Left, top, right, bottom.
type Bounds = (f32, f32, f32, f32);

impl Image {
    fn alpha(&self, x: i32, y: i32) -> u8 {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return 0;
        }
        self.bgra[(y as usize * self.width as usize + x as usize) * 4 + 3]
    }

    /// Nothing to see: how most programs hide the cursor.
    pub fn is_blank(&self) -> bool {
        self.seen().is_none()
    }

    /// Where there is something to see.
    fn seen(&self) -> Option<Bounds> {
        let mut seen: Option<Bounds> = None;
        for y in 0..self.height as i32 {
            for x in 0..self.width as i32 {
                // Not the shadow.
                if self.alpha(x, y) < 128 {
                    continue;
                }
                let (l, t) = (x as f32, y as f32);
                let s = seen.get_or_insert((l, t, l, t));
                *s = (s.0.min(l), s.1.min(t), s.2.max(l + 1.), s.3.max(t + 1.));
            }
        }
        // One dot is a hidden cursor too, not one to be found.
        seen.filter(|s| (s.2 - s.0) * (s.3 - s.1) > 4.)
    }

    /// What it is, by its looks: a text cursor is a thin upright line.
    pub fn shape(&self) -> Shape {
        match self.seen() {
            Some(s) if (s.3 - s.1) > (s.2 - s.0) * 1.8 => Shape::Beam,
            _ => Shape::Other,
        }
    }

    /// The colours inside and along the edge (`#rrggbb`).
    fn colours(&self) -> (String, String) {
        let (mut inside, mut edge) = (Vec::new(), Vec::new());
        for y in 0..self.height as i32 {
            for x in 0..self.width as i32 {
                if self.alpha(x, y) < 200 {
                    continue;
                }
                let around = (-1..=1).flat_map(|dy| (-1..=1).map(move |dx| (dx, dy)));
                let within = around
                    .map(|(dx, dy)| self.alpha(x + dx, y + dy))
                    .all(|a| a >= 200);
                let part = if within { &mut inside } else { &mut edge };
                let at = (y as usize * self.width as usize + x as usize) * 4;
                part.push([2, 1, 0].map(|i| u32::from(self.bgra[at + i])));
            }
        }
        // So thin that it has no inside.
        if inside.is_empty() {
            return ("#000000".into(), "#ffffff".into());
        }
        // The middle one, not the mean: a thick edge is partly inside, and
        // white would become grey.
        let middle = |part: Vec<[u32; 3]>| {
            [0, 1, 2].map(|i| {
                let mut values: Vec<u32> = part.iter().map(|c| c[i]).collect();
                values.sort_unstable();
                values.get(values.len() / 2).copied().unwrap_or(0)
            })
        };
        let light = |c: [u32; 3]| (c[0] * 3 + c[1] * 6 + c[2]) / 10;
        let (inside, edge) = (middle(inside), middle(edge));
        let hex = |c: [u32; 3]| format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]);
        // The edge must stand out, or it is not seen on its own colour.
        let edge = if light(inside).abs_diff(light(edge)) > 90 {
            hex(edge)
        } else if light(inside) > 127 {
            "#000000".into()
        } else {
            "#ffffff".into()
        };
        (hex(inside), edge)
    }

    fn pixmap(&self) -> Option<Pixmap> {
        let mut pixmap = Pixmap::new(self.width, self.height)?;
        let from = self.bgra.as_chunks::<4>().0;
        for (to, &[b, g, r, a]) in pixmap.pixels_mut().iter_mut().zip(from) {
            let colour = PremultipliedColorU8::from_rgba(r.min(a), g.min(a), b.min(a), a);
            *to = colour.unwrap_or(PremultipliedColorU8::TRANSPARENT);
        }
        Some(pixmap)
    }

    fn of(pixmap: &Pixmap, hot: (f32, f32)) -> Self {
        Self {
            width: pixmap.width(),
            height: pixmap.height(),
            hot,
            bgra: bgra(pixmap),
        }
    }
}

fn bgra(pixmap: &Pixmap) -> Vec<u8> {
    let pixels = pixmap.pixels().iter();
    pixels
        .flat_map(|p| [p.blue(), p.green(), p.red(), p.alpha()])
        .collect()
}

/// Our own arrow and text cursor, their hotspots.
fn own(shape: Shape, (inside, edge): (String, String)) -> (String, (f32, f32)) {
    let (path, hot) = match shape {
        Shape::Beam => (
            "M12 9.5C12 7.5 13 6 15 6h1.5V4H15c-1.7 0-3 .8-4 2-1-1.2-2.3-2-4-2H5.5v2H7\
             c2 0 3 1.5 3 3.5V11H8.5v2H10v9.5c0 2-1 3.5-3 3.5H5.5v2H7c1.7 0 3-.8 4-2 1 1.2 \
             2.3 2 4 2h1.5v-2H15c-2 0-3-1.5-3-3.5V13h1.5v-2H12z",
            (11., 16.),
        ),
        _ => ("M4 3v21.5l5-4.7 3.3 7.7 3.9-1.7-3.3-7.5h6.9z", (4., 3.)),
    };
    let svg = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='32' height='32'>\
         <path d='{path}' fill='{inside}' stroke='{edge}' stroke-width='1.8' \
         stroke-linejoin='round' paint-order='stroke'/></svg>"
    );
    (svg, hot)
}

/// An SVG `scale` times its size, or less if that is too large.
fn render(data: &[u8], hot: (f32, f32), dir: Option<&Path>, scale: f32) -> Option<Image> {
    let options = usvg::Options {
        resources_dir: dir.map(Path::to_path_buf),
        ..Default::default()
    };
    let tree = usvg::Tree::from_data(data, &options).ok()?;
    let size = tree.size();
    let scale = scale.min(LARGEST / size.width().max(size.height()));
    let side = |length: f32| (length * scale).ceil().max(1.) as u32;
    let mut pixmap = Pixmap::new(side(size.width()), side(size.height()))?;
    let transform = Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(Image::of(&pixmap, (hot.0 * scale, hot.1 * scale)))
}

/// How tall (or wide) what is seen of a picture is.
fn extent(s: Bounds) -> f32 {
    (s.2 - s.0).max(s.3 - s.1)
}

/// An SVG as large as to be `tall` px in what is seen of it.
fn render_tall(data: &[u8], hot: (f32, f32), tall: f32) -> Option<Image> {
    let probe = render(data, hot, None, 2.)?;
    let size = extent(probe.seen()?) / 2.;
    render(data, hot, None, tall / size)
}

/// A picture ready to be drawn, with the space it takes at its largest.
pub struct Picture {
    small: Pixmap,
    small_hot: (f32, f32),
    /// Px on the screen for one of the small picture's.
    small_unit: f32,
    /// The large picture and its halves, quarters...: scaled down by more
    /// than two at once it would be ragged.
    large: Vec<Pixmap>,
    large_hot: (f32, f32),
    /// The large picture's px for one on the screen, at scale 1.
    large_unit: f32,
    max: f32,
    size: (u32, u32),
    hot: (i32, i32),
}

impl Picture {
    /// `now`: the cursor on the screen, shown `unit` times its size;
    /// `drawing`: the theme's, if there is one; `tall`: how tall it gets
    /// (physical px). `None`: there is nothing to be seen.
    pub fn new(
        now: &Image,
        unit: f32,
        shape: Shape,
        drawing: Option<Drawing>,
        tall: f32,
    ) -> Option<Self> {
        let size = extent(now.seen()?) * unit;
        let max = (tall / size).max(LEAST);
        let tall = size * max;
        let known = if shape == Shape::Other {
            ENLARGED_OTHER
        } else {
            ENLARGED
        };
        // The larger, the less its edge is mixed with what is beside it.
        let colours = match &drawing {
            Some(Drawing::Raster(image)) if image.seen().is_some() => image.colours(),
            _ => now.colours(),
        };
        let theirs = drawing.and_then(|drawing| match drawing {
            Drawing::Svg { data, hot } => render_tall(&data, hot, tall),
            Drawing::Raster(image) => {
                let enough = extent(image.seen()?) * known >= tall;
                enough.then_some(image)
            }
        });
        let large = theirs.or_else(|| {
            let (svg, hot) = own(shape, colours);
            render_tall(svg.as_bytes(), hot, tall)
        })?;
        let large_unit = extent(large.seen()?) / size;

        // Room for it at its largest around the hotspot, and for the small
        // one until it is gone.
        let k = max / large_unit;
        let small = unit * TURNS.1.min(max);
        let before = |a: f32, b: f32| (a * k).max(b * small).ceil() as i32 + 1;
        let after = |length: u32, hot: f32, small_length: u32, small_hot: f32| {
            let small = (small_length as f32 - small_hot) * small;
            ((length as f32 - hot) * k).max(small).ceil() as i32 + 1
        };
        let hot = (
            before(large.hot.0, now.hot.0),
            before(large.hot.1, now.hot.1),
        );
        let right = after(large.width, large.hot.0, now.width, now.hot.0);
        let bottom = after(large.height, large.hot.1, now.height, now.hot.1);
        let mut levels = vec![large.pixmap()?];
        while let Some(half) = levels.last().and_then(halved) {
            levels.push(half);
        }
        Some(Self {
            small: now.pixmap()?,
            small_hot: now.hot,
            small_unit: unit,
            large: levels,
            large_hot: large.hot,
            large_unit,
            max,
            size: ((hot.0 + right) as u32, (hot.1 + bottom) as u32),
            hot,
        })
    }

    /// The window's size: the same at every scale.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The hotspot in it.
    pub fn hot(&self) -> (i32, i32) {
        self.hot
    }

    /// The window's pixels (premultiplied BGRA) for a cursor grown from 0
    /// to 1.
    pub fn draw(&self, grown: f32) -> Vec<u8> {
        let scale = 1. + (self.max - 1.) * grown.clamp(0., 1.);
        let turned = ((scale - TURNS.0) / (TURNS.1 - TURNS.0)).clamp(0., 1.);
        let Some(mut canvas) = Pixmap::new(self.size.0, self.size.1) else {
            return vec![0; self.size.0 as usize * self.size.1 as usize * 4];
        };
        let mut put = |picture: &Pixmap, hot: (f32, f32), k: f32, opacity: f32| {
            if opacity <= 0. {
                return;
            }
            let at = (self.hot.0 as f32 - hot.0 * k, self.hot.1 as f32 - hot.1 * k);
            let paint = PixmapPaint {
                opacity,
                blend_mode: BlendMode::Plus,
                quality: if k == 1. {
                    FilterQuality::Nearest
                } else {
                    FilterQuality::Bilinear
                },
            };
            let transform = Transform::from_row(k, 0., 0., k, at.0, at.1);
            canvas.draw_pixmap(0, 0, picture.as_ref(), &paint, transform, None);
        };
        let k = self.small_unit * scale;
        put(&self.small, self.small_hot, k, 1. - turned);
        let mut k = scale / self.large_unit;
        let mut hot = self.large_hot;
        let mut level = 0;
        while k <= 0.5 && level + 1 < self.large.len() {
            (k, hot, level) = (k * 2., (hot.0 / 2., hot.1 / 2.), level + 1);
        }
        put(&self.large[level], hot, k, turned);
        bgra(&canvas)
    }
}

/// Half the size, each px the mean of four.
fn halved(from: &Pixmap) -> Option<Pixmap> {
    if from.width().min(from.height()) < 16 {
        return None;
    }
    let mut half = Pixmap::new(from.width().div_ceil(2), from.height().div_ceil(2))?;
    let width = half.width();
    for (i, to) in half.pixels_mut().iter_mut().enumerate() {
        let (x, y) = (i as u32 % width * 2, i as u32 / width * 2);
        let four = [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(dx, dy)| from.pixel(x + dx, y + dy));
        let mean = |channel: fn(PremultipliedColorU8) -> u8| {
            let sum: u32 = four.iter().flatten().map(|p| u32::from(channel(*p))).sum();
            ((sum + 2) / 4) as u8
        };
        let a = mean(|p| p.alpha());
        let [r, g, b] = [mean(|p| p.red()), mean(|p| p.green()), mean(|p| p.blue())];
        *to = PremultipliedColorU8::from_rgba(r.min(a), g.min(a), b.min(a), a)?;
    }
    Some(half)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Our own arrow as it would be on the screen.
    fn arrow(inside: &str, edge: &str) -> Image {
        let (svg, hot) = own(Shape::Arrow, (inside.into(), edge.into()));
        render_tall(svg.as_bytes(), hot, 20.).unwrap()
    }

    fn seen_of(picture: &Picture, grown: f32) -> Bounds {
        let (width, height) = picture.size();
        let hot = (picture.hot().0 as f32, picture.hot().1 as f32);
        let bgra = picture.draw(grown);
        let image = Image {
            width,
            height,
            hot,
            bgra,
        };
        let s = image.seen().unwrap();
        (s.0 - hot.0, s.1 - hot.1, s.2 - hot.0, s.3 - hot.1)
    }

    #[test]
    fn grows_from_the_hotspot_in_the_cursors_colours() {
        let now = arrow("#ffffff", "#000000");
        let picture = Picture::new(&now, 1., Shape::Arrow, None, 220.).unwrap();
        let mut last = 0.;
        for grown in [0., 0.02, 0.05, 0.1, 0.3, 0.6, 1.] {
            let seen = seen_of(&picture, grown);
            // The tip stays under the pointer.
            let scale = 1. + 10. * grown;
            assert!(
                seen.0.abs() <= 2. * scale && seen.1.abs() <= 2. * scale,
                "{seen:?}"
            );
            let tall = extent(seen);
            assert!(tall >= last, "{grown}: {tall} after {last}");
            last = tall;
        }
        assert!((last - 220.).abs() < 4., "{last}");
        // White inside, as the one on the screen.
        let bgra = picture.draw(1.);
        let (x, y) = (picture.hot().0 + 25, picture.hot().1 + 80);
        let at = (y as usize * picture.size().0 as usize + x as usize) * 4;
        assert!(
            bgra[at..at + 4].iter().all(|c| *c > 240),
            "{:?}",
            &bgra[at..at + 4]
        );
    }

    #[test]
    fn unchanged_at_its_own_size() {
        let now = arrow("#000000", "#ffffff");
        let picture = Picture::new(&now, 1., Shape::Arrow, None, 220.).unwrap();
        let bgra = picture.draw(0.);
        let (left, top) = (
            picture.hot().0 as f32 - now.hot.0,
            picture.hot().1 as f32 - now.hot.1,
        );
        // Whole px only when the hotspot is on one: as cursors have it.
        if left.fract() == 0. && top.fract() == 0. {
            let at = |x: u32, y: u32, w: u32| (y as usize * w as usize + x as usize) * 4;
            for y in 0..now.height {
                let from = at(0, y, now.width);
                let to = at(left as u32, top as u32 + y, picture.size().0);
                let row = now.width as usize * 4;
                assert_eq!(bgra[to..to + row], now.bgra[from..from + row]);
            }
        }
    }

    #[test]
    fn hidden_cursors_have_no_picture() {
        let mut image = Image {
            width: 16,
            height: 16,
            hot: (0., 0.),
            bgra: vec![0; 16 * 16 * 4],
        };
        assert!(image.is_blank());
        assert!(Picture::new(&image, 1., Shape::Arrow, None, 220.).is_none());
        image.bgra[3] = 255;
        assert!(image.is_blank());
    }

    #[test]
    fn only_an_arrow_turns_into_ours() {
        let now = arrow("#ffffff", "#000000");
        // A bar, wide and low: nothing like an arrow.
        let bar = || {
            Drawing::Raster(Image {
                width: 40,
                height: 10,
                hot: (20., 5.),
                bgra: [255; 4].repeat(400),
            })
        };
        let wide = |shape| {
            let picture = Picture::new(&now, 1., shape, Some(bar()), 220.).unwrap();
            let seen = seen_of(&picture, 1.);
            seen.2 - seen.0 > (seen.3 - seen.1) * 3.
        };
        assert!(wide(Shape::Other));
        assert!(!wide(Shape::Arrow));
    }

    #[test]
    fn a_large_theme_picture_is_used() {
        let now = arrow("#ffffff", "#000000");
        let (svg, hot) = own(Shape::Arrow, ("#ff0000".into(), "#000000".into()));
        let red = |tall| Drawing::Raster(render_tall(svg.as_bytes(), hot, tall).unwrap());
        let inside = |drawing| {
            let picture = Picture::new(&now, 1., Shape::Arrow, Some(drawing), 220.).unwrap();
            let (x, y) = (picture.hot().0 + 25, picture.hot().1 + 80);
            picture.draw(1.)[(y as usize * picture.size().0 as usize + x as usize) * 4]
        };
        assert!(inside(red(180.)) < 20);
        // Too small: ours instead, in its colours.
        assert!(inside(red(60.)) < 20);
        let data = svg.clone().into_bytes();
        assert!(inside(Drawing::Svg { data, hot }) < 20);
    }
}
