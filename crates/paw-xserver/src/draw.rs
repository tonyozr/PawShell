//! What X clients draw, kept as a list of primitives per window and painted
//! by the host (GPUI) whenever it draws the window: lines, arcs and
//! polygons as paths, text with the host's fonts, images as textures.
//!
//! X windows keep what was drawn into them; a list does the same as long as
//! it is cut whenever the whole window is painted over (a client redrawing
//! its window fills it first), so it stays short.

use std::sync::Arc;

use crate::pixels::{self, Filter, Kind, Paint, Repeat};

/// A colour, 0xAARRGGBB, not premultiplied. Pixels of 24-bit windows are
/// opaque; 32-bit (ARGB) windows carry their alpha, and what is drawn
/// blends over what is under it (we composite, as GPUI does, rather than
/// replace pixels).
pub type Pixel = u32;

/// How lines are drawn: from the GC.
#[derive(Clone, Debug, PartialEq)]
pub struct Pen {
    pub width: f32,
    pub color: Pixel,
    /// 0 butt, 1 round, 2 square.
    pub cap: u8,
    /// 0 miter, 1 round, 2 bevel.
    pub join: u8,
    /// On/off lengths of a dashed line.
    pub dashes: Option<Vec<f32>>,
}

/// Fonts by kind: the host picks the platform's family for each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    Sans,
    Serif,
    Mono,
}

/// A core font, from its XLFD name ("-adobe-helvetica-bold-r-normal--14-*")
/// or an alias ("fixed").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FontSpec {
    pub family: Family,
    pub bold: bool,
    pub italic: bool,
    /// Pixel size.
    pub size: u16,
}

impl Default for FontSpec {
    fn default() -> Self {
        FontSpec {
            family: Family::Mono,
            bold: false,
            italic: false,
            size: 13,
        }
    }
}

impl FontSpec {
    /// Any name opens: what it asks for is read from it, the rest defaults.
    pub fn parse(name: &str) -> FontSpec {
        let lower = name.to_ascii_lowercase();
        let mut spec = FontSpec::default();
        let fields: Vec<&str> = lower.split('-').collect();
        let family_of = |name: &str| {
            if [
                "courier",
                "fixed",
                "mono",
                "terminal",
                "clean",
                "lucidatypewriter",
                "consol",
            ]
            .iter()
            .any(|m| name.contains(m))
            {
                Family::Mono
            } else if [
                "times",
                "serif",
                "roman",
                "georgia",
                "charter",
                "schoolbook",
                "utopia",
            ]
            .iter()
            .any(|m| name.contains(m))
                && !name.contains("sans")
            {
                Family::Serif
            } else {
                Family::Sans
            }
        };
        if fields.len() >= 9 && fields[0].is_empty() {
            // -foundry-family-weight-slant-setwidth-addstyle-pixels-points-...
            spec.family = family_of(fields[2]);
            spec.bold = ["bold", "demibold", "black", "heavy"].contains(&fields[3]);
            spec.italic = matches!(fields[4], "i" | "o");
            if let Ok(pixels) = fields[7].parse::<u16>() {
                spec.size = pixels;
            } else if let Ok(points) = fields[8].parse::<u16>() {
                // Decipoints at 96 dpi.
                spec.size = (points as u32 * 96 / 720) as u16;
            }
        } else {
            spec.family = family_of(&lower);
            // "fixed", "6x13", "9x15bold": the height is the size.
            if let Some((_, h)) = lower.split_once('x') {
                let digits: String = h.chars().take_while(char::is_ascii_digit).collect();
                if let Ok(h) = digits.parse::<u16>() {
                    spec.size = h;
                    spec.family = Family::Mono;
                }
            }
            spec.bold = lower.contains("bold");
        }
        spec.size = spec.size.clamp(4, 200);
        spec
    }
}

/// A font's measures, in pixels: what QueryFont and QueryTextExtents
/// report, and what the host draws with.
#[derive(Clone, Debug)]
pub struct FontMetrics {
    pub ascent: i16,
    pub descent: i16,
    /// Advance of each Latin-1 character.
    pub advances: Vec<i16>,
}

impl FontMetrics {
    pub fn width(&self, text: &[u8]) -> i32 {
        text.iter().map(|&c| self.advances[c as usize] as i32).sum()
    }
}

/// Font measures from the host, so text is laid out as it is drawn.
pub trait Fonts: Send + Sync {
    fn metrics(&self, font: &FontSpec) -> FontMetrics;
    /// Width of any text (16-bit text is Unicode here).
    fn width(&self, font: &FontSpec, text: &str) -> i32;
}

/// Until the host is there: rough measures.
pub(crate) fn rough_metrics(font: &FontSpec) -> FontMetrics {
    let size = font.size as f32;
    let advance = if font.family == Family::Mono {
        0.6
    } else {
        0.55
    } * size;
    FontMetrics {
        ascent: (size * 0.8).round() as i16,
        descent: (size * 0.2).round() as i16,
        advances: vec![advance.round() as i16; 256],
    }
}

/// Pixels a client put (BGRA rows, 4 bytes a pixel).
#[derive(Clone, Debug, PartialEq)]
pub struct Bitmap {
    /// Unique while the server runs: the host caches its texture by it.
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// One primitive, in the window's coordinates (pixels).
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Fill {
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        color: Pixel,
    },
    /// A polyline (closed when first and last point agree).
    Stroke {
        points: Vec<(f32, f32)>,
        pen: Pen,
    },
    Polygon {
        points: Vec<(f32, f32)>,
        color: Pixel,
    },
    /// Text on its baseline at (x, y); with a background box for
    /// ImageText.
    Text {
        x: i32,
        y: i32,
        text: String,
        font: FontSpec,
        color: Pixel,
        background: Option<(Pixel, i32, i32, u32, u32)>,
    },
    Image {
        x: i32,
        y: i32,
        bitmap: Arc<Bitmap>,
    },
    /// RENDER: a picture laid over what is there at any size (x, y, width,
    /// height), faded by `opacity`. The host's GPU scales and blends it.
    Picture {
        at: (f32, f32, f32, f32),
        bitmap: Arc<Bitmap>,
        opacity: f32,
    },
    /// Drawn through the GC's clip rectangle.
    Clipped {
        clip: (i32, i32, u32, u32),
        ops: Vec<Op>,
    },
    /// CopyArea: what another drawable (or this one) showed then, moved.
    Copy {
        background: Option<Pixel>,
        ops: Arc<Vec<Op>>,
        from: (i32, i32),
        to: (i32, i32),
        size: (u32, u32),
    },
    /// Drawn with GC function Xor: drawing it again takes it away (as a
    /// rubber band is drawn, then erased).
    Xor(Box<Op>),
}

/// Ids of images made from others (apart from the server's own).
static CROPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 62);

/// An id for a bitmap made here.
pub fn new_id() -> u64 {
    CROPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// An area: x, y, width, height.
pub type Area = (i32, i32, u32, u32);

/// A picture half as wide and high, each pixel the average of four.
pub fn halved(bitmap: &Bitmap) -> Bitmap {
    let (w, h) = (bitmap.width as usize, bitmap.height as usize);
    let (nw, nh) = (w.div_ceil(2).max(1), h.div_ceil(2).max(1));
    let mut bgra = Vec::with_capacity(nw * nh * 4);
    let row = |y: usize| &bitmap.bgra[y * w * 4..][..w * 4];
    for y in 0..nh {
        let (top, low) = (row(y * 2), row((y * 2 + 1).min(h - 1)));
        for x in 0..nw {
            let (a, b) = (x * 8, (x * 2 + 1).min(w - 1) * 4);
            let four = [
                &top[a..a + 4],
                &top[b..b + 4],
                &low[a..a + 4],
                &low[b..b + 4],
            ];
            let alpha: u32 = four.iter().map(|p| p[3] as u32).sum();
            for i in 0..3 {
                bgra.push(match alpha {
                    0 => 0,
                    1020 => (four.iter().map(|p| p[i] as u32).sum::<u32>().div_ceil(4)) as u8,
                    _ => {
                        let sum: u32 = four.iter().map(|p| p[i] as u32 * p[3] as u32).sum();
                        (sum / alpha) as u8
                    }
                });
            }
            bgra.push((alpha / 4) as u8);
        }
    }
    Bitmap {
        id: new_id(),
        width: nw as u32,
        height: nh as u32,
        bgra,
    }
}

pub(crate) fn intersect(a: Area, b: Area) -> Option<Area> {
    let (x0, y0) = (a.0.max(b.0), a.1.max(b.1));
    let x1 = (a.0 + a.2 as i32).min(b.0 + b.2 as i32);
    let y1 = (a.1 + a.3 as i32).min(b.1 + b.3 as i32);
    (x1 > x0 && y1 > y0).then(|| (x0, y0, (x1 - x0) as u32, (y1 - y0) as u32))
}

/// What a draw list shows inside `area`, flat: copies opened up into what
/// they copied (moved), nested clips into one, and what falls outside left
/// out. A copy of a copy otherwise held the copy before it, and so on: a
/// terminal scrolled a thousand lines drew all thousand every frame.
pub fn flatten(ops: &[Op], area: Area) -> Vec<Op> {
    let mut out = Vec::new();
    for op in ops {
        op.flatten_into((0, 0), area, &mut out);
    }
    hide_covered(&mut out);
    out
}

/// Takes away what `ops` show inside `area`: what lies in it is dropped,
/// what reaches out of it is kept around it.
pub fn erase(ops: &mut Vec<Op>, area: Area) {
    if area.2 == 0 || area.3 == 0 {
        return;
    }
    let (ax1, ay1) = ends(area);
    let mut left = Vec::with_capacity(ops.len());
    for op in ops.drain(..) {
        let Some((x0, y0, x1, y1)) = op.bounds() else {
            left.push(op);
            continue;
        };
        let (top, bottom) = (y0.max(area.1), y1.min(ay1));
        if x0.max(area.0) >= x1.min(ax1) || top >= bottom {
            left.push(op);
            continue;
        }
        // Above, below, and beside it.
        let around = [
            (x0, y0, x1, top),
            (x0, bottom, x1, y1),
            (x0, top, area.0.min(x1), bottom),
            (ax1.max(x0), top, x1, bottom),
        ];
        let inner = match op {
            Op::Clipped { ops, .. } => ops,
            op => vec![op],
        };
        for (x0, y0, x1, y1) in around {
            if x1 > x0 && y1 > y0 {
                left.push(Op::Clipped {
                    clip: (x0, y0, (x1 - x0) as u32, (y1 - y0) as u32),
                    ops: inner.clone(),
                });
            }
        }
    }
    *ops = left;
}

/// Drops what something drawn later hides entirely.
pub fn hide_covered(ops: &mut Vec<Op>) {
    // The opaque areas drawn after each op (none inside another).
    let mut covers: Vec<Area> = Vec::new();
    let mut keep = vec![true; ops.len()];
    for (i, op) in ops.iter().enumerate().rev() {
        if let Some((x0, y0, x1, y1)) = op.bounds()
            && covers
                .iter()
                .any(|c| x0 >= c.0 && y0 >= c.1 && x1 <= c.0 + c.2 as i32 && y1 <= c.1 + c.3 as i32)
        {
            keep[i] = false;
            continue;
        }
        let opaque = op.hiding_area();
        let inside = |a: &Area, b: &Area| {
            a.0 >= b.0
                && a.1 >= b.1
                && a.0 + a.2 as i32 <= b.0 + b.2 as i32
                && a.1 + a.3 as i32 <= b.1 + b.3 as i32
        };
        if let Some(area) = opaque
            && !covers.iter().any(|c| inside(&area, c))
        {
            covers.retain(|c| !inside(c, &area));
            covers.push(area);
            if covers.len() > 256 {
                covers.sort_by_key(|c| std::cmp::Reverse(c.2 as u64 * c.3 as u64));
                covers.truncate(128);
            }
        }
    }
    let mut keep = keep.into_iter();
    ops.retain(|_| keep.next().unwrap_or(true));
}

impl Op {
    fn flatten_into(&self, (dx, dy): (i32, i32), clip: Area, out: &mut Vec<Op>) {
        match self {
            Op::Copy {
                background,
                ops,
                from,
                to,
                size,
            } => {
                let dest = (to.0 + dx, to.1 + dy, size.0, size.1);
                let Some(clip) = intersect(clip, dest) else {
                    return;
                };
                if let Some(bg) = background.filter(|bg| bg >> 24 != 0) {
                    let (x, y, w, h) = clip;
                    out.push(Op::Fill {
                        x,
                        y,
                        w,
                        h,
                        color: bg,
                    });
                }
                let moved = (dx + to.0 - from.0, dy + to.1 - from.1);
                for op in ops.iter() {
                    op.flatten_into(moved, clip, out);
                }
            }
            Op::Clipped { clip: own, ops } => {
                let own = (own.0 + dx, own.1 + dy, own.2, own.3);
                let Some(clip) = intersect(clip, own) else {
                    return;
                };
                for op in ops {
                    op.flatten_into((dx, dy), clip, out);
                }
            }
            Op::Image { x, y, bitmap } => {
                // Only what shows of it, when that is much less: a copy
                // keeps it, and the drawable's picture goes on changing.
                let (x, y) = (x + dx, y + dy);
                let Some(part) = intersect(clip, (x, y, bitmap.width, bitmap.height)) else {
                    return;
                };
                if part.2 as u64 * part.3 as u64 * 2 > bitmap.width as u64 * bitmap.height as u64 {
                    out.push(Op::Clipped {
                        clip: part,
                        ops: vec![Op::Image {
                            x,
                            y,
                            bitmap: bitmap.clone(),
                        }],
                    });
                    return;
                }
                let (stride, row) = (bitmap.width as usize * 4, part.2 as usize * 4);
                let mut bgra = Vec::with_capacity(row * part.3 as usize);
                for i in 0..part.3 as usize {
                    let at =
                        (part.1 - y) as usize * stride + i * stride + (part.0 - x) as usize * 4;
                    bgra.extend_from_slice(&bitmap.bgra[at..at + row]);
                }
                out.push(Op::Image {
                    x: part.0,
                    y: part.1,
                    bitmap: Arc::new(Bitmap {
                        id: new_id(),
                        width: part.2,
                        height: part.3,
                        bgra,
                    }),
                });
            }
            _ => {
                let op = self.shifted(dx, dy);
                if let Some((x0, y0, x1, y1)) = op.bounds() {
                    let (cx1, cy1) = (clip.0 + clip.2 as i32, clip.1 + clip.3 as i32);
                    if x1 <= clip.0 || y1 <= clip.1 || x0 >= cx1 || y0 >= cy1 {
                        return;
                    }
                    if x0 >= clip.0 && y0 >= clip.1 && x1 <= cx1 && y1 <= cy1 {
                        out.push(op);
                        return;
                    }
                }
                out.push(Op::Clipped {
                    clip,
                    ops: vec![op],
                });
            }
        }
    }

    /// The same, moved by (dx, dy).
    pub fn shifted(&self, dx: i32, dy: i32) -> Op {
        let fx = |points: &[(f32, f32)]| {
            points
                .iter()
                .map(|&(x, y)| (x + dx as f32, y + dy as f32))
                .collect()
        };
        match self {
            Op::Fill { x, y, w, h, color } => Op::Fill {
                x: x + dx,
                y: y + dy,
                w: *w,
                h: *h,
                color: *color,
            },
            Op::Stroke { points, pen } => Op::Stroke {
                points: fx(points),
                pen: pen.clone(),
            },
            Op::Polygon { points, color } => Op::Polygon {
                points: fx(points),
                color: *color,
            },
            Op::Text {
                x,
                y,
                text,
                font,
                color,
                background,
            } => Op::Text {
                x: x + dx,
                y: y + dy,
                text: text.clone(),
                font: *font,
                color: *color,
                background: background.map(|(c, bx, by, bw, bh)| (c, bx + dx, by + dy, bw, bh)),
            },
            Op::Image { x, y, bitmap } => Op::Image {
                x: x + dx,
                y: y + dy,
                bitmap: bitmap.clone(),
            },
            Op::Picture {
                at,
                bitmap,
                opacity,
            } => Op::Picture {
                at: (at.0 + dx as f32, at.1 + dy as f32, at.2, at.3),
                bitmap: bitmap.clone(),
                opacity: *opacity,
            },
            Op::Clipped { clip, ops } => Op::Clipped {
                clip: (clip.0 + dx, clip.1 + dy, clip.2, clip.3),
                ops: ops.iter().map(|o| o.shifted(dx, dy)).collect(),
            },
            Op::Copy {
                background,
                ops,
                from,
                to,
                size,
            } => Op::Copy {
                background: *background,
                ops: ops.clone(),
                from: *from,
                to: (to.0 + dx, to.1 + dy),
                size: *size,
            },
            Op::Xor(op) => Op::Xor(Box::new(op.shifted(dx, dy))),
        }
    }

    /// Where it hides what was drawn before: its opaque area, through its
    /// clip.
    pub fn hiding_area(&self) -> Option<Area> {
        match self {
            Op::Clipped { clip, ops } if ops.len() == 1 => {
                ops[0].opaque_area().and_then(|a| intersect(a, *clip))
            }
            op => op.opaque_area(),
        }
    }

    /// Where a copy puts its source's pixels in place of what was there,
    /// see-through ones as well.
    pub fn replaced_area(&self) -> Option<Area> {
        match self {
            Op::Copy { to, size, .. } => Some((to.0, to.1, size.0, size.1)),
            Op::Clipped { clip, ops } if ops.len() == 1 => {
                ops[0].replaced_area().and_then(|a| intersect(a, *clip))
            }
            _ => None,
        }
    }

    /// Where it sets every pixel, opaquely: what was drawn there before
    /// it no longer shows.
    pub fn opaque_area(&self) -> Option<Area> {
        match self {
            Op::Fill { x, y, w, h, color } if color >> 24 == 0xff => Some((*x, *y, *w, *h)),
            Op::Copy {
                background: Some(bg),
                to,
                size,
                ..
            } if bg >> 24 == 0xff => Some((to.0, to.1, size.0, size.1)),
            Op::Text {
                background: Some((bg, x, y, w, h)),
                ..
            } if bg >> 24 == 0xff => Some((*x, *y, *w, *h)),
            _ => None,
        }
    }

    /// The area it may touch (x0, y0, x1, y1); None when not known.
    pub fn bounds(&self) -> Option<(i32, i32, i32, i32)> {
        let of_points = |points: &[(f32, f32)], grow: f32| {
            let mut b = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for &(x, y) in points {
                b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
            }
            (!points.is_empty()).then(|| {
                (
                    (b.0 - grow).floor() as i32,
                    (b.1 - grow).floor() as i32,
                    (b.2 + grow).ceil() as i32,
                    (b.3 + grow).ceil() as i32,
                )
            })
        };
        let rect = |x: i32, y: i32, w: u32, h: u32| Some((x, y, x + w as i32, y + h as i32));
        match self {
            Op::Fill { x, y, w, h, .. } => rect(*x, *y, *w, *h),
            Op::Stroke { points, pen } => of_points(points, pen.width + 1.),
            Op::Polygon { points, .. } => of_points(points, 1.),
            // ImageText: its box (the glyphs are drawn in it).
            Op::Text {
                background: Some((_, bx, by, bw, bh)),
                ..
            } => rect(*bx, *by, *bw, *bh),
            Op::Text {
                x, y, text, font, ..
            } => {
                let size = font.size as i32;
                let len = text.chars().count() as i32;
                Some((*x - size, *y - size * 2, *x + (len + 2) * size, *y + size))
            }
            Op::Image { x, y, bitmap } => rect(*x, *y, bitmap.width, bitmap.height),
            Op::Picture { at, .. } => of_points(&[(at.0, at.1), (at.0 + at.2, at.1 + at.3)], 0.),
            Op::Clipped { clip, .. } => rect(clip.0, clip.1, clip.2, clip.3),
            Op::Copy { to, size, .. } => rect(to.0, to.1, size.0, size.1),
            Op::Xor(op) => op.bounds(),
        }
    }

    /// Whether it sets every pixel of a w x h drawable: what was drawn
    /// before is gone (X replaces pixels, alpha included).
    pub fn covers(&self, w: i32, h: i32) -> bool {
        let rect = |x: i32, y: i32, cw: u32, ch: u32| {
            x <= 0 && y <= 0 && x + cw as i32 >= w && y + ch as i32 >= h
        };
        match self {
            Op::Fill { x, y, w, h, .. } => rect(*x, *y, *w, *h),
            Op::Image { x, y, bitmap } => rect(*x, *y, bitmap.width, bitmap.height),
            Op::Copy {
                background: Some(_),
                to,
                size,
                ..
            } => rect(to.0, to.1, size.0, size.1),
            _ => false,
        }
    }
}

/// A colour by X name ("white", "#rrggbb", "rgb:r/g/b"): 0xRRGGBB.
pub fn parse_color(name: &str) -> Option<u32> {
    let name = name.trim().to_ascii_lowercase().replace(' ', "");
    if let Some(hex) = name.strip_prefix('#') {
        let digits = hex.len() / 3;
        if digits == 0 || hex.len() % 3 != 0 || digits > 4 {
            return None;
        }
        let part = |i: usize| {
            let v = u32::from_str_radix(&hex[i * digits..(i + 1) * digits], 16).ok()?;
            Some(v * 255 / ((1 << (digits * 4)) - 1))
        };
        return Some((part(0)? << 16) | (part(1)? << 8) | part(2)?);
    }
    if let Some(rest) = name.strip_prefix("rgb:") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() != 3 {
            return None;
        }
        let mut out = 0;
        for p in parts {
            let v = u32::from_str_radix(p, 16).ok()?;
            let max = (1u32 << (p.len().clamp(1, 4) * 4)) - 1;
            out = (out << 8) | (v * 255 / max);
        }
        return Some(out);
    }
    let gray = |name: &str| -> Option<u32> {
        let level = name
            .strip_prefix("gray")
            .or_else(|| name.strip_prefix("grey"))?;
        let v = if level.is_empty() {
            0xbe
        } else {
            level.parse::<u32>().ok().filter(|l| *l <= 100)? * 255 / 100
        };
        Some(v * 0x010101)
    };
    let known = match name.as_str() {
        "black" => 0x000000,
        "white" => 0xffffff,
        "red" => 0xff0000,
        "green" => 0x00ff00,
        "blue" => 0x0000ff,
        "yellow" => 0xffff00,
        "cyan" => 0x00ffff,
        "magenta" => 0xff00ff,
        "orange" => 0xffa500,
        "purple" => 0xa020f0,
        "brown" => 0xa52a2a,
        "pink" => 0xffc0cb,
        "navy" | "navyblue" => 0x000080,
        "darkgray" | "darkgrey" => 0xa9a9a9,
        "lightgray" | "lightgrey" => 0xd3d3d3,
        "dimgray" | "dimgrey" => 0x696969,
        "slategray" | "slategrey" => 0x708090,
        "darkblue" => 0x00008b,
        "darkred" => 0x8b0000,
        "darkgreen" => 0x006400,
        "lightblue" => 0xadd8e6,
        "skyblue" => 0x87ceeb,
        "steelblue" => 0x4682b4,
        "royalblue" => 0x4169e1,
        "gold" => 0xffd700,
        "khaki" => 0xf0e68c,
        "beige" => 0xf5f5dc,
        "wheat" => 0xf5deb3,
        "ivory" => 0xfffff0,
        "linen" => 0xfaf0e6,
        "gainsboro" => 0xdcdcdc,
        "whitesmoke" => 0xf5f5f5,
        "lightyellow" => 0xffffe0,
        "forestgreen" => 0x228b22,
        "seagreen" => 0x2e8b57,
        "tomato" => 0xff6347,
        "firebrick" => 0xb22222,
        "maroon" => 0xb03060,
        "violet" => 0xee82ee,
        _ => return gray(&name),
    };
    Some(known)
}

/// Points along an X arc: the ellipse in (x, y, w, h), from `start` for
/// `extent` (1/64 degree, counter-clockwise from three o'clock).
pub(crate) fn arc_points(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    start: i16,
    extent: i16,
) -> Vec<(f32, f32)> {
    let (cx, cy, rx, ry) = (x + w / 2., y + h / 2., w / 2., h / 2.);
    let a0 = (start as f32 / 64.).to_radians();
    let sweep = (extent as f32 / 64.).clamp(-360., 360.).to_radians();
    // About a point every two pixels of the curve: smooth at any size.
    let around = std::f32::consts::PI * (rx + ry);
    let steps = ((sweep.abs() / std::f32::consts::TAU) * (around / 2.).clamp(32., 2048.))
        .ceil()
        .max(4.) as usize;
    (0..=steps)
        .map(|i| {
            let a = a0 + sweep * i as f32 / steps as f32;
            (cx + rx * a.cos(), cy - ry * a.sin())
        })
        .collect()
}

/// What `ops` shows, as straight BGRA. Text is left out: only the host
/// draws it.
pub fn raster(width: u32, height: u32, background: Option<Pixel>, ops: &[Op]) -> Vec<u8> {
    let mut buf = vec![0u8; width as usize * height as usize * 4];
    raster_into(
        &mut buf,
        width,
        height,
        (0, 0),
        (width, height),
        background,
        ops,
    );
    buf
}

/// Lays a window's drawing over `buf` (`width` x `height`, straight
/// BGRA): the window `size` big, its corner at `offset` in the buffer, and
/// only what falls inside the buffer. No text, as [`raster`].
pub fn raster_into(
    buf: &mut [u8],
    width: u32,
    height: u32,
    offset: (i32, i32),
    size: (u32, u32),
    background: Option<Pixel>,
    ops: &[Op],
) {
    let Some(area) = intersect((0, 0, width, height), (offset.0, offset.1, size.0, size.1)) else {
        return;
    };
    if let Some(color) = background {
        fill_rect(buf, width, area, area.0, area.1, area.2, area.3, color);
    }
    let mut flat = Vec::new();
    for op in ops {
        op.flatten_into(offset, area, &mut flat);
    }
    paint_flat(buf, width, area, &flat);
}

fn paint_flat(buf: &mut [u8], width: u32, clip: Area, ops: &[Op]) {
    for op in ops {
        match op {
            Op::Fill { x, y, w, h, color } => fill_rect(buf, width, clip, *x, *y, *w, *h, *color),
            Op::Polygon { points, color } => fill_polygon(buf, width, clip, points, *color),
            Op::Image { x, y, bitmap } => blit(buf, width, clip, *x, *y, bitmap),
            Op::Stroke { points, pen } => stroke(buf, width, clip, points, pen),
            Op::Picture {
                at,
                bitmap,
                opacity,
            } => scaled(buf, width, clip, *at, bitmap, *opacity),
            Op::Clipped { clip: own, ops } => {
                if let Some(inner) = intersect(clip, *own) {
                    paint_flat(buf, width, inner, ops);
                }
            }
            _ => {}
        }
    }
}

fn blend(px: &mut [u8], color: Pixel) {
    let a = color >> 24;
    if a == 0 {
        return;
    }
    let src = [color & 255, color >> 8 & 255, color >> 16 & 255];
    if a == 255 {
        px[..3].copy_from_slice(&src.map(|c| c as u8));
        px[3] = 255;
        return;
    }
    // Straight alpha, `src` over what is there: what shows of the pixel
    // below is its alpha times what the source leaves of it.
    let inv = 255 - a;
    let below = px[3] as u32 * inv / 255;
    let out = a + below;
    for i in 0..3 {
        px[i] = ((src[i] * a + px[i] as u32 * below) / out) as u8;
    }
    px[3] = out as u8;
}

/// Clip's right and bottom edges.
fn ends(clip: Area) -> (i32, i32) {
    (clip.0 + clip.2 as i32, clip.1 + clip.3 as i32)
}

#[allow(clippy::too_many_arguments)]
fn fill_rect(buf: &mut [u8], width: u32, clip: Area, x: i32, y: i32, w: u32, h: u32, color: Pixel) {
    let (cx1, cy1) = ends(clip);
    let x0 = x.max(clip.0);
    let y0 = y.max(clip.1);
    let x1 = (x + w as i32).min(cx1);
    let y1 = (y + h as i32).min(cy1);
    for row in y0..y1 {
        for col in x0..x1 {
            let at = (row as usize * width as usize + col as usize) * 4;
            blend(&mut buf[at..at + 4], color);
        }
    }
}

fn fill_polygon(buf: &mut [u8], width: u32, clip: Area, points: &[(f32, f32)], color: Pixel) {
    if points.len() < 3 || color >> 24 == 0 {
        return;
    }
    let mut min_y = i32::MAX;
    let mut max_y = i32::MIN;
    for p in points {
        let y = p.1.floor() as i32;
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let (_, cy1) = ends(clip);
    min_y = min_y.max(clip.1);
    max_y = max_y.min(cy1 - 1);
    let n = points.len();
    for y in min_y..=max_y {
        let yf = y as f32 + 0.5;
        let mut xs = Vec::new();
        for i in 0..n {
            let (x0, y0) = points[i];
            let (x1, y1) = points[(i + 1) % n];
            if (y0 > yf) == (y1 > yf) {
                continue;
            }
            let t = (yf - y0) / (y1 - y0);
            xs.push(x0 + t * (x1 - x0));
        }
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        for pair in xs.chunks_exact(2) {
            let x0 = pair[0].ceil() as i32;
            let x1 = pair[1].floor() as i32;
            if x1 < x0 {
                continue;
            }
            fill_rect(buf, width, clip, x0, y, (x1 - x0 + 1) as u32, 1, color);
        }
    }
}

/// A picture at any size, smoothly.
fn scaled(
    buf: &mut [u8],
    width: u32,
    clip: Area,
    at: (f32, f32, f32, f32),
    bitmap: &Arc<Bitmap>,
    opacity: f32,
) {
    let (x, y, w, h) = at;
    let (bw, bh) = (bitmap.width as f32, bitmap.height as f32);
    if w <= 0. || h <= 0. {
        return;
    }
    if opacity >= 1. && (w, h) == (bw, bh) && x.fract() == 0. && y.fract() == 0. {
        return blit(buf, width, clip, x as i32, y as i32, bitmap);
    }
    let (kx, ky) = (bw / w, bh / h);
    let paint = Paint::Picture {
        bitmap: bitmap.clone(),
        kind: Kind::Argb,
        repeat: Repeat::Pad,
        filter: Filter::Smooth,
        matrix: [kx, 0., -x * kx, 0., ky, -y * ky, 0., 0., 1.],
    }
    .prepared();
    let (x0, y0) = (x.round() as i32, y.round() as i32);
    let (x1, y1) = ((x + w).round() as i32, (y + h).round() as i32);
    let whole = (x0, y0, (x1 - x0).max(0) as u32, (y1 - y0).max(0) as u32);
    let Some(area) = intersect(clip, whole) else {
        return;
    };
    let (ex, ey) = ends(area);
    for row in area.1..ey {
        for col in area.0..ex {
            let c = paint.at(col as f32 + 0.5, row as f32 + 0.5);
            let px = pixels::store(c.map(|v| v * opacity), Kind::Argb);
            let i = (row as usize * width as usize + col as usize) * 4;
            blend(&mut buf[i..i + 4], u32::from_le_bytes(px));
        }
    }
}

/// A line drawn with a pen (its dashes and mitres left out).
fn stroke(buf: &mut [u8], width: u32, clip: Area, points: &[(f32, f32)], pen: &Pen) {
    let half = pen.width / 2.;
    let line = Op::Stroke {
        points: points.to_vec(),
        pen: pen.clone(),
    };
    let Some(area) = line
        .bounds()
        .and_then(|(x0, y0, x1, y1)| intersect(clip, (x0, y0, (x1 - x0) as u32, (y1 - y0) as u32)))
    else {
        return;
    };
    // Where its parts meet it is no darker.
    let mut mask = vec![0f32; area.2 as usize * area.3 as usize];
    let mut add = |shape: &[(f32, f32)]| {
        pixels::cover(shape, area, |i, c| mask[i] = mask[i].max(c));
    };
    for pair in points.windows(2) {
        let ((x0, y0), (x1, y1)) = (pair[0], pair[1]);
        let len = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt();
        if len == 0. {
            continue;
        }
        let (dx, dy) = ((x1 - x0) / len * half, (y1 - y0) / len * half);
        // Square ends, and square corners unless they are round.
        let grow = if pen.cap == 2 || pen.join != 1 {
            1.
        } else {
            0.
        };
        let (gx, gy) = (dx * grow, dy * grow);
        add(&[
            (x0 - gx - dy, y0 - gy + dx),
            (x1 + gx - dy, y1 + gy + dx),
            (x1 + gx + dy, y1 + gy - dx),
            (x0 - gx + dy, y0 - gy - dx),
        ]);
    }
    if pen.join == 1 && pen.width > 1. {
        for &(x, y) in points {
            add(&arc_points(
                x - half,
                y - half,
                pen.width,
                pen.width,
                0,
                360 * 64,
            ));
        }
    }
    let alpha = (pen.color >> 24) as f32;
    for (i, c) in mask.iter().enumerate().filter(|(_, c)| **c > 0.) {
        let (col, row) = (i % area.2 as usize, i / area.2 as usize);
        let at = ((area.1 as usize + row) * width as usize + area.0 as usize + col) * 4;
        let color = ((alpha * c).round() as u32) << 24 | (pen.color & 0x00ff_ffff);
        blend(&mut buf[at..at + 4], color);
    }
}

fn blit(buf: &mut [u8], width: u32, clip: Area, x: i32, y: i32, bitmap: &Bitmap) {
    let (cx1, cy1) = ends(clip);
    for row in 0..bitmap.height {
        let dy = y + row as i32;
        if dy < clip.1 || dy >= cy1 {
            continue;
        }
        for col in 0..bitmap.width {
            let dx = x + col as i32;
            if dx < clip.0 || dx >= cx1 {
                continue;
            }
            let s = (row as usize * bitmap.width as usize + col as usize) * 4;
            let Some(bytes) = bitmap.bgra.get(s..s + 4) else {
                continue;
            };
            let color = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            let at = (dy as usize * width as usize + dx as usize) * 4;
            blend(&mut buf[at..at + 4], color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_names() {
        let f = FontSpec::parse("-adobe-helvetica-bold-r-normal--14-140-75-75-p-82-iso8859-1");
        assert_eq!(
            f,
            FontSpec {
                family: Family::Sans,
                bold: true,
                italic: false,
                size: 14
            }
        );
        let f = FontSpec::parse("-*-times-medium-i-*-*-*-120-*-*-*-*-*-*");
        assert_eq!((f.family, f.italic, f.size), (Family::Serif, true, 16));
        let f = FontSpec::parse("9x15bold");
        assert_eq!((f.family, f.bold, f.size), (Family::Mono, true, 15));
        assert_eq!(FontSpec::parse("fixed").family, Family::Mono);
    }

    #[test]
    fn colors() {
        assert_eq!(parse_color("White"), Some(0xffffff));
        assert_eq!(parse_color("#2f7bf6"), Some(0x2f7bf6));
        assert_eq!(parse_color("#fff"), Some(0xffffff));
        assert_eq!(parse_color("rgb:ff/80/0"), Some(0xff8000));
        assert_eq!(parse_color("gray50"), Some(0x7f7f7f));
        assert_eq!(parse_color("no such colour"), None);
    }

    #[test]
    fn raster_into_takes_only_its_part() {
        // A 10x10 window filled half see-through, its corner at (-2, -3)
        // of a 4x2 buffer: all of the buffer is covered.
        let mut buf = vec![0u8; 4 * 2 * 4];
        let fill = Op::Fill {
            x: 0,
            y: 0,
            w: 10,
            h: 10,
            color: 0x8000_00ff,
        };
        raster_into(&mut buf, 4, 2, (-2, -3), (10, 10), None, &[fill]);
        assert!(buf.chunks(4).all(|px| px == [255, 0, 0, 128]));
    }

    #[test]
    fn erasing_keeps_what_is_around() {
        let fill = |x, y, w, h| Op::Fill {
            x,
            y,
            w,
            h,
            color: 0xffff_ffff,
        };
        let mut ops = vec![fill(0, 0, 6, 6), fill(3, 3, 1, 1), fill(5, 5, 1, 1)];
        erase(&mut ops, (2, 2, 3, 3));
        let buf = raster(6, 6, None, &ops);
        for (i, px) in buf.chunks(4).enumerate() {
            let inside = (2..5).contains(&(i % 6)) && (2..5).contains(&(i / 6));
            assert_eq!(px[3], if inside { 0 } else { 255 }, "pixel {i}");
        }
        // The one inside is gone, the one outside whole.
        assert_eq!(ops.len(), 5);
        assert_eq!(ops[4], fill(5, 5, 1, 1));
        let before = ops.clone();
        erase(&mut ops, (2, 2, 3, 3));
        assert_eq!(ops, before);
    }

    #[test]
    fn raster_fills_red() {
        let buf = raster(
            2,
            1,
            None,
            &[Op::Fill {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
                color: 0xffff_0000,
            }],
        );
        assert_eq!(&buf[..4], &[0, 0, 255, 255]);
        assert_eq!(&buf[4..], &[0, 0, 0, 0]);
    }
}
