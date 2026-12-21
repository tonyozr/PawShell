//! Pixels computed here rather than by the GPU: what RENDER asks for that
//! is not a rectangle, a picture or an opacity (gradients, masks, glyphs,
//! operators that read what is there). Colours are RGBA, premultiplied,
//! 0 to 1.

use std::sync::Arc;

use crate::draw::{Bitmap, halved};

pub type Rgba = [f32; 4];

pub const CLEAR: Rgba = [0.; 4];

/// What a drawable's pixels mean to RENDER.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Argb,
    /// No alpha: opaque.
    Rgb,
    /// Alpha alone.
    A8,
    /// One bit of it (kept in the lowest bit of the pixel).
    A1,
}

/// A stored pixel (straight BGRA) as a colour.
pub fn load(px: &[u8], kind: Kind) -> Rgba {
    let f = |v: u8| v as f32 / 255.;
    let a = f(px[3]);
    match kind {
        Kind::Argb => [f(px[2]) * a, f(px[1]) * a, f(px[0]) * a, a],
        Kind::Rgb => [f(px[2]) * a, f(px[1]) * a, f(px[0]) * a, 1.],
        Kind::A8 => [0., 0., 0., a],
        Kind::A1 => [0., 0., 0., (px[0] & 1) as f32],
    }
}

/// A colour as a stored pixel.
pub fn store(c: Rgba, kind: Kind) -> [u8; 4] {
    let u = |v: f32| (v.clamp(0., 1.) * 255. + 0.5) as u8;
    match kind {
        Kind::Rgb => [u(c[2]), u(c[1]), u(c[0]), 255],
        Kind::A8 => [0, 0, 0, u(c[3])],
        Kind::A1 => [(c[3] >= 0.5) as u8, 0, 0, 255],
        Kind::Argb if c[3] <= 0. => [0; 4],
        Kind::Argb => {
            let a = c[3].min(1.);
            [u(c[2] / a), u(c[1] / a), u(c[0] / a), u(a)]
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repeat {
    None,
    Normal,
    Pad,
    Reflect,
}

impl Repeat {
    /// The pixel of `n` that `i` falls on.
    fn index(self, i: i32, n: i32) -> Option<i32> {
        match self {
            Repeat::None => (0..n).contains(&i).then_some(i),
            Repeat::Normal => Some(i.rem_euclid(n)),
            Repeat::Pad => Some(i.clamp(0, n - 1)),
            Repeat::Reflect => {
                let i = i.rem_euclid(2 * n);
                Some(if i < n { i } else { 2 * n - 1 - i })
            }
        }
    }

    /// The place along a gradient that `t` falls on.
    fn along(self, t: f32) -> Option<f32> {
        match self {
            Repeat::None => (0. ..=1.).contains(&t).then_some(t),
            Repeat::Normal => Some(t.rem_euclid(1.)),
            Repeat::Pad => Some(t.clamp(0., 1.)),
            Repeat::Reflect => {
                let t = t.rem_euclid(2.);
                Some(if t > 1. { 2. - t } else { t })
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Filter {
    Nearest,
    Smooth,
    /// Width, height, weights.
    Convolution(usize, usize, Vec<f32>),
}

/// Rows of a projective transform, from the destination to the source.
pub type Matrix = [f32; 9];

pub const IDENTITY: Matrix = [1., 0., 0., 0., 1., 0., 0., 0., 1.];

#[derive(Clone, Debug)]
pub enum Shape {
    /// From one point to another.
    Linear([f32; 4]),
    /// Between two circles: x, y, radius each.
    Radial([f32; 6]),
    /// Around a point, from an angle (radians).
    Conical([f32; 3]),
}

#[derive(Clone, Debug)]
pub struct Gradient {
    pub shape: Shape,
    /// Places and colours (not premultiplied).
    pub stops: Vec<(f32, Rgba)>,
}

impl Gradient {
    fn place(&self, x: f32, y: f32, repeat: Repeat) -> Option<f32> {
        match self.shape {
            Shape::Linear([x0, y0, x1, y1]) => {
                let (dx, dy) = (x1 - x0, y1 - y0);
                let len = dx * dx + dy * dy;
                let t = if len > 0. {
                    ((x - x0) * dx + (y - y0) * dy) / len
                } else {
                    0.
                };
                repeat.along(t)
            }
            Shape::Conical([cx, cy, angle]) => {
                let turn = ((y - cy).atan2(x - cx) + angle) / std::f32::consts::TAU;
                repeat.along(1. - turn.rem_euclid(1.))
            }
            Shape::Radial([x0, y0, r0, x1, y1, r1]) => {
                // The largest t whose circle passes through the point.
                let (dx, dy, dr) = (x1 - x0, y1 - y0, r1 - r0);
                let (px, py) = (x - x0, y - y0);
                let a = dx * dx + dy * dy - dr * dr;
                let b = px * dx + py * dy + r0 * dr;
                let c = px * px + py * py - r0 * r0;
                let fits = |t: f32| (r0 + t * dr >= 0.).then(|| repeat.along(t)).flatten();
                if a.abs() < 1e-6 {
                    return (b != 0.).then(|| fits(c / (2. * b))).flatten();
                }
                let d = b * b - a * c;
                if d < 0. {
                    return None;
                }
                let (t0, t1) = ((b + d.sqrt()) / a, (b - d.sqrt()) / a);
                fits(t0.max(t1)).or_else(|| fits(t0.min(t1)))
            }
        }
    }

    fn at(&self, x: f32, y: f32, repeat: Repeat) -> Rgba {
        let (Some(t), Some(first)) = (self.place(x, y, repeat), self.stops.first()) else {
            return CLEAR;
        };
        let mut before = first;
        let mut color = first.1;
        for stop in &self.stops {
            if stop.0 >= t {
                let span = stop.0 - before.0;
                let k = if span > 0. { (t - before.0) / span } else { 1. };
                let k = k.clamp(0., 1.);
                color = std::array::from_fn(|i| before.1[i] + (stop.1[i] - before.1[i]) * k);
                break;
            }
            before = stop;
            color = stop.1;
        }
        let a = color[3];
        [color[0] * a, color[1] * a, color[2] * a, a]
    }
}

/// Where a composite's colours, or its mask's alpha, come from.
#[derive(Clone, Debug)]
pub enum Paint {
    Solid(Rgba),
    Gradient {
        gradient: Arc<Gradient>,
        repeat: Repeat,
        matrix: Matrix,
    },
    Picture {
        bitmap: Arc<Bitmap>,
        kind: Kind,
        repeat: Repeat,
        filter: Filter,
        matrix: Matrix,
    },
}

fn transform(m: &Matrix, x: f32, y: f32) -> (f32, f32) {
    let w = m[6] * x + m[7] * y + m[8];
    let k = if w != 0. { 1. / w } else { 0. };
    (
        (m[0] * x + m[1] * y + m[2]) * k,
        (m[3] * x + m[4] * y + m[5]) * k,
    )
}

impl Paint {
    /// Ready to be read at every pixel: a picture shrunk to half or less
    /// is halved first, so no pixel of it is skipped.
    pub fn prepared(self) -> Paint {
        let Paint::Picture {
            mut bitmap,
            kind,
            repeat,
            filter,
            mut matrix,
        } = self
        else {
            return self;
        };
        let affine = matrix[6] == 0. && matrix[7] == 0. && matrix[8] == 1.;
        if filter == Filter::Smooth && affine && kind != Kind::A1 {
            let step = |a: f32, b: f32| (a * a + b * b).sqrt();
            while step(matrix[0], matrix[3]).min(step(matrix[1], matrix[4])) >= 2.
                && bitmap.width.min(bitmap.height) > 1
            {
                let half = halved(&bitmap);
                let sx = half.width as f32 / bitmap.width as f32;
                let sy = half.height as f32 / bitmap.height as f32;
                matrix[..3].iter_mut().for_each(|v| *v *= sx);
                matrix[3..6].iter_mut().for_each(|v| *v *= sy);
                bitmap = Arc::new(half);
            }
        }
        Paint::Picture {
            bitmap,
            kind,
            repeat,
            filter,
            matrix,
        }
    }

    /// The colour at a point (a pixel's centre).
    pub fn at(&self, x: f32, y: f32) -> Rgba {
        match self {
            Paint::Solid(c) => *c,
            Paint::Gradient {
                gradient,
                repeat,
                matrix,
            } => {
                let (x, y) = transform(matrix, x, y);
                gradient.at(x, y, *repeat)
            }
            Paint::Picture {
                bitmap,
                kind,
                repeat,
                filter,
                matrix,
            } => {
                let (x, y) = transform(matrix, x, y);
                let (w, h) = (bitmap.width as i32, bitmap.height as i32);
                let pixel = |x: i32, y: i32| {
                    let (Some(x), Some(y)) = (repeat.index(x, w), repeat.index(y, h)) else {
                        return CLEAR;
                    };
                    let at = (y as usize * w as usize + x as usize) * 4;
                    bitmap
                        .bgra
                        .get(at..at + 4)
                        .map_or(CLEAR, |px| load(px, *kind))
                };
                match filter {
                    Filter::Nearest => pixel(x.floor() as i32, y.floor() as i32),
                    Filter::Smooth => {
                        let (x, y) = (x - 0.5, y - 0.5);
                        let (x0, y0) = (x.floor(), y.floor());
                        let (fx, fy) = (x - x0, y - y0);
                        let (x0, y0) = (x0 as i32, y0 as i32);
                        if fx == 0. && fy == 0. {
                            return pixel(x0, y0);
                        }
                        let (a, b) = (pixel(x0, y0), pixel(x0 + 1, y0));
                        let (c, d) = (pixel(x0, y0 + 1), pixel(x0 + 1, y0 + 1));
                        std::array::from_fn(|i| {
                            let top = a[i] + (b[i] - a[i]) * fx;
                            let low = c[i] + (d[i] - c[i]) * fx;
                            top + (low - top) * fy
                        })
                    }
                    Filter::Convolution(cw, ch, weights) => {
                        let x0 = (x - *cw as f32 / 2.).round() as i32;
                        let y0 = (y - *ch as f32 / 2.).round() as i32;
                        let mut sum = CLEAR;
                        for (i, k) in weights.iter().take(cw * ch).enumerate() {
                            let c = pixel(x0 + (i % cw) as i32, y0 + (i / cw) as i32);
                            for (s, c) in sum.iter_mut().zip(c) {
                                *s += c * k;
                            }
                        }
                        sum.map(|v| v.clamp(0., 1.))
                    }
                }
            }
        }
    }
}

/// How much of each pixel of `area` (x, y, width, height) a polygon covers,
/// exactly, handed out pixel by pixel.
pub fn cover(points: &[(f32, f32)], area: (i32, i32, u32, u32), mut put: impl FnMut(usize, f32)) {
    let (w, h) = (area.2 as usize, area.3 as usize);
    if points.len() < 3 || w == 0 || h == 0 {
        return;
    }
    let local = |p: (f32, f32)| (p.0 - area.0 as f32, p.1 - area.1 as f32);
    let (mut top, mut bottom) = (f32::MAX, f32::MIN);
    for p in points {
        top = top.min(local(*p).1);
        bottom = bottom.max(local(*p).1);
    }
    let first = (top.floor().max(0.) as usize).min(h);
    let last = (bottom.ceil().max(0.) as usize).min(h);
    if last <= first {
        return;
    }
    // Per row, what each edge adds from each pixel on.
    let stride = w + 2;
    let mut sums = vec![0f32; stride * (last - first)];
    for (i, &p) in points.iter().enumerate() {
        let (a, b) = (local(p), local(points[(i + 1) % points.len()]));
        if a.1 == b.1 {
            continue;
        }
        let (dir, a, b) = if a.1 < b.1 { (1., a, b) } else { (-1., b, a) };
        let slope = (b.0 - a.0) / (b.1 - a.1);
        let from = (a.1.floor().max(first as f32) as usize).max(first);
        for y in from..last {
            let (y0, y1) = (a.1.max(y as f32), b.1.min(y as f32 + 1.));
            if y1 <= y0 {
                break;
            }
            let row = &mut sums[(y - first) * stride..][..stride];
            let x = |y: f32| a.0 + (y - a.1) * slope;
            edge(row, w, x(y0), x(y1), (y1 - y0) * dir);
        }
    }
    for (i, row) in sums.chunks_exact(stride).enumerate() {
        let mut sum = 0.;
        for (x, v) in row[..w].iter().enumerate() {
            sum += v;
            let c = sum.abs().min(1.);
            if c > 1e-4 {
                put((first + i) * w + x, c);
            }
        }
    }
}

/// An edge within one row, from `x0` to `x1`, `d` high.
fn edge(row: &mut [f32], w: usize, x0: f32, x1: f32, d: f32) {
    let (x0, x1) = (x0.min(x1), x0.max(x1));
    let end = w as f32;
    if x1 <= 0. {
        row[0] += d;
        return;
    }
    if x0 >= end {
        return;
    }
    // Cut where it leaves the area.
    if x0 < 0. {
        let out = -x0 / (x1 - x0);
        row[0] += d * out;
        return edge(row, w, 0., x1, d * (1. - out));
    }
    if x1 > end {
        return edge(row, w, x0, end, d * (end - x0) / (x1 - x0));
    }
    let i = x0 as usize;
    let last = x1.ceil() as usize;
    if last <= i + 1 {
        let mid = (x0 + x1) / 2. - i as f32;
        row[i] += d * (1. - mid);
        row[i + 1] += d * mid;
        return;
    }
    // Across several pixels: each has the area left of the edge in it.
    let k = d / (x1 - x0);
    let mut before = 0.;
    let mut done = 0.;
    for (x, slot) in row.iter_mut().enumerate().take(last).skip(i) {
        let (a, b) = (x0.max(x as f32), x1.min(x as f32 + 1.));
        let part = (b - a) * k;
        let area = done + part * (x as f32 + 1. - (a + b) / 2.);
        *slot += area - before;
        before = area;
        done += part;
    }
    row[last] += d - before;
}

/// RENDER's operators there are.
pub fn known(op: u8) -> bool {
    matches!(op, 0..=13 | 0x10..=0x1b | 0x20..=0x2b | 0x30..=0x3e)
}

/// `s` put on `d` with an operator. `sa`: the source's alpha for each
/// component (they differ through a mask with component alpha).
pub fn blend(op: u8, s: Rgba, sa: Rgba, d: Rgba) -> Rgba {
    if op >= 0x30 {
        return mix(op, s, sa, d);
    }
    std::array::from_fn(|i| {
        let (a, b) = (sa[i], d[3]);
        // Parts of what one leaves of the other.
        let over = |x: f32, y: f32| if y > 0. { (x / y).min(1.) } else { 1. };
        let (out_a, out_b) = (over(1. - b, a), over(1. - a, b));
        let (fa, fb) = match op {
            0x00 | 0x10 | 0x20 => (0., 0.),
            0x01 | 0x11 | 0x21 => (1., 0.),
            0x02 | 0x12 | 0x22 => (0., 1.),
            0x03 => (1., 1. - a),
            0x04 => (1. - b, 1.),
            0x05 => (b, 0.),
            0x06 => (0., a),
            0x07 => (1. - b, 0.),
            0x08 => (0., 1. - a),
            0x09 => (b, 1. - a),
            0x0a => (1. - b, a),
            0x0b => (1. - b, 1. - a),
            0x0c => (1., 1.),
            0x0d => (out_a, 1.),
            // Disjoint.
            0x13 => (1., out_b),
            0x14 => (out_a, 1.),
            0x15 => (1. - out_a, 0.),
            0x16 => (0., 1. - out_b),
            0x17 => (out_a, 0.),
            0x18 => (0., out_b),
            0x19 => (1. - out_a, out_b),
            0x1a => (out_a, 1. - out_b),
            0x1b => (out_a, out_b),
            // Conjoint: of the two alphas the smaller lies in the larger.
            _ => {
                let in_a = over(b, a);
                let in_b = over(a, b);
                match op {
                    0x23 => (1., 1. - in_b),
                    0x24 => (1. - in_a, 1.),
                    0x25 => (in_a, 0.),
                    0x26 => (0., in_b),
                    0x27 => (1. - in_a, 0.),
                    0x28 => (0., 1. - in_b),
                    0x29 => (in_a, 1. - in_b),
                    0x2a => (1. - in_a, in_b),
                    _ => (1. - in_a, 1. - in_b),
                }
            }
        };
        (s[i] * fa + d[i] * fb).min(1.)
    })
}

/// The blend modes of RENDER 0.11 (PDF's).
fn mix(op: u8, s: Rgba, sa: Rgba, d: Rgba) -> Rgba {
    let da = d[3];
    let alpha = sa[3] + da - sa[3] * da;
    let done = |both: [f32; 3]| {
        let c = |i: usize| ((1. - sa[i]) * d[i] + (1. - da) * s[i] + both[i]).clamp(0., 1.);
        [c(0), c(1), c(2), alpha]
    };
    if op >= 0x3b {
        // Hue, saturation, colour, luminosity.
        let a = sa[3];
        let (s, d) = ([s[0], s[1], s[2]], [d[0], d[1], d[2]]);
        let times = |c: [f32; 3], k: f32| c.map(|v| v * k);
        return done(match op {
            0x3b => set_lum(set_sat(times(s, da), sat(d) * a), a * da, lum(d) * a),
            0x3c => set_lum(set_sat(times(d, a), sat(s) * da), a * da, lum(d) * a),
            0x3d => set_lum(times(s, da), a * da, lum(d) * a),
            _ => set_lum(times(d, a), a * da, lum(s) * da),
        });
    }
    done(std::array::from_fn(|i| {
        let (s, a, d) = (s[i], sa[i], d[i]);
        let hard = |s: f32, a: f32, d: f32, da: f32| {
            if 2. * s <= a {
                2. * s * d
            } else {
                a * da - 2. * (da - d) * (a - s)
            }
        };
        match op {
            0x30 => s * d,
            0x31 => s * da + d * a - s * d,
            0x32 => hard(d, da, s, a),
            0x33 => (s * da).min(d * a),
            0x34 => (s * da).max(d * a),
            0x35 => {
                if d <= 0. {
                    0.
                } else if s >= a {
                    a * da
                } else {
                    a * da * (d * a / (da * (a - s))).min(1.)
                }
            }
            0x36 => {
                if d >= da {
                    a * da
                } else if s <= 0. {
                    0.
                } else {
                    a * da * (1. - ((da - d) * a / (da * s)).min(1.))
                }
            }
            0x37 => hard(s, a, d, da),
            0x38 => {
                if a <= 0. || da <= 0. {
                    return 0.;
                }
                let (cs, cd) = (s / a, d / da);
                let c = if cs <= 0.5 {
                    cd - (1. - 2. * cs) * cd * (1. - cd)
                } else {
                    let g = if cd <= 0.25 {
                        ((16. * cd - 12.) * cd + 4.) * cd
                    } else {
                        cd.sqrt()
                    };
                    cd + (2. * cs - 1.) * (g - cd)
                };
                c * a * da
            }
            0x39 => (s * da - d * a).abs(),
            _ => s * da + d * a - 2. * s * d,
        }
    }))
}

fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let low = c[0].min(c[1]).min(c[2]);
    let span = sat(c);
    c.map(|v| if span > 0. { (v - low) * s / span } else { 0. })
}

/// `c` with luminosity `l`, kept within 0 and `a`.
fn set_lum(c: [f32; 3], a: f32, l: f32) -> [f32; 3] {
    let by = l - lum(c);
    let c = c.map(|v| v + by);
    let (low, high) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    c.map(|v| {
        if low < 0. && l > low {
            l + (v - l) * l / (l - low)
        } else if high > a && high > l {
            l + (v - l) * (a - l) / (high - l)
        } else {
            v
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn covered(points: &[(f32, f32)], w: u32, h: u32) -> Vec<f32> {
        let mut out = vec![0.; (w * h) as usize];
        cover(points, (0, 0, w, h), |i, c| out[i] += c);
        out
    }

    #[test]
    fn coverage_is_exact() {
        let half = covered(&[(0.5, 0.), (2., 0.), (2., 1.), (0.5, 1.)], 3, 1);
        assert_eq!(half, [0.5, 1., 0.]);
        // Two triangles of a square leave no seam.
        let (a, b, c, d) = ((-3., -2.), (11., -2.), (11., 9.), (-3., 9.));
        let one = covered(&[a, b, c], 8, 8);
        let two = covered(&[a, c, d], 8, 8);
        for (x, y) in one.iter().zip(&two) {
            assert!((x + y - 1.).abs() < 1e-3, "{x} + {y}");
        }
        // A slanted edge over several pixels.
        let slope = covered(&[(0., 0.), (4., 1.), (0., 1.)], 4, 1);
        for (got, want) in slope.iter().zip([0.875, 0.625, 0.375, 0.125]) {
            assert!((got - want).abs() < 1e-4, "{slope:?}");
        }
    }

    #[test]
    fn operators() {
        let red = [0.5, 0., 0., 0.5];
        let blue = [0., 0., 1., 1.];
        let put = |op| blend(op, red, [0.5; 4], blue);
        assert_eq!(put(0), CLEAR);
        assert_eq!(put(1), red);
        assert_eq!(put(2), blue);
        assert_eq!(put(3), [0.5, 0., 0.5, 1.]);
        assert_eq!(put(8), [0., 0., 0.5, 0.5]);
        assert_eq!(put(12), [0.5, 0., 1., 1.]);
        // Multiplied by white: as it was. Screened with it: white.
        let white = [1.; 4];
        assert_eq!(blend(0x30, white, white, blue), blue);
        assert_eq!(blend(0x31, white, white, blue), white);
        // The colour of grey is none: only luminosity is left.
        let grey = blend(0x3d, [0.5, 0.5, 0.5, 1.], white, blue);
        assert!((grey[0] - 0.11).abs() < 1e-3 && (grey[2] - 0.11).abs() < 1e-3);
    }

    #[test]
    fn gradients() {
        let g = |shape| Gradient {
            shape,
            stops: vec![(0., [1., 0., 0., 1.]), (1., [0., 0., 1., 1.])],
        };
        let line = g(Shape::Linear([0., 0., 10., 0.]));
        assert_eq!(line.at(5., 3., Repeat::None), [0.5, 0., 0.5, 1.]);
        assert_eq!(line.at(12., 0., Repeat::None), CLEAR);
        assert_eq!(line.at(12., 0., Repeat::Pad), [0., 0., 1., 1.]);
        let round = g(Shape::Radial([0., 0., 0., 0., 0., 10.]));
        assert_eq!(round.at(0., 5., Repeat::None), [0.5, 0., 0.5, 1.]);
    }
}
