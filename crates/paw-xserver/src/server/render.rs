//! RENDER 0.11: compositing. Plain colours and pictures, moved, scaled and
//! faded, become primitives of the draw list, which the host's GPU blends
//! and scales; a client moves a picture by naming its new place, and its
//! pixels stay where they are. What a GPU primitive cannot say (gradients,
//! masks, glyphs, trapezoids, operators that read what is there) is
//! computed in `pixels` and laid on as a picture.
//!
//! Alpha maps, dithering and indexed formats are not followed.

use std::collections::HashMap;
use std::sync::Arc;

use x11rb_protocol::protocol::render as wire;
use x11rb_protocol::protocol::xproto::Str;
use x11rb_protocol::x11_utils::Serialize;

use super::{
    BAD_DRAWABLE, BAD_IMPLEMENTATION, BAD_NAME, BAD_VALUE, Ctx, CursorShape, In, RENDER,
    RENDER_ERROR, Rect, State, Target, VISUAL, VISUAL32, pad4, sized,
};
use crate::draw::{self, Area, Bitmap, Op, intersect};
use crate::pixels::{
    self, CLEAR, Filter, Gradient, IDENTITY, Kind, Matrix, Paint, Repeat, Rgba, Shape, load, store,
};

// Formats (the server's own ids).
const ARGB32: u32 = 0x108;
const RGB24: u32 = 0x109;
const A8: u32 = 0x10a;
const A1: u32 = 0x10b;

const BAD_FORMAT: u8 = RENDER_ERROR;
const BAD_PICTURE: u8 = RENDER_ERROR + 1;
const BAD_OP: u8 = RENDER_ERROR + 2;
const BAD_GLYPH_SET: u8 = RENDER_ERROR + 3;

const SRC: u8 = 1;
const OVER: u8 = 3;
const ADD: u8 = 12;

/// Pixmaps freed while a picture shows them live on under ids from here,
/// which no client has.
const KEPT: u32 = 0x8000_0000;

#[derive(Default)]
pub(super) struct Render {
    pictures: HashMap<u32, Picture>,
    /// Glyph sets by id (several may name one): owner, set.
    sets: HashMap<u32, (u32, u32)>,
    glyphs: HashMap<u32, GlyphSet>,
    /// How many pixmaps were kept, and glyph sets made.
    kept: u32,
    made: u32,
}

#[derive(Clone)]
enum What {
    Drawable(u32),
    Solid(Rgba),
    Gradient(Arc<Gradient>),
}

#[derive(Clone)]
struct Picture {
    owner: u32,
    what: What,
    kind: Kind,
    repeat: Repeat,
    matrix: Matrix,
    filter: Filter,
    clip_origin: (i32, i32),
    clip: Option<Vec<Area>>,
    /// A pixmap's bits as the clip.
    clip_mask: Option<Arc<Bitmap>>,
    /// As a mask, each colour has its own alpha.
    component: bool,
    /// Edges of trapezoids are not smoothed.
    sharp: bool,
    /// Read with the windows inside it.
    inferiors: bool,
}

impl Picture {
    fn new(owner: u32, what: What, kind: Kind) -> Picture {
        Picture {
            owner,
            what,
            kind,
            repeat: Repeat::None,
            matrix: IDENTITY,
            filter: Filter::Nearest,
            clip_origin: (0, 0),
            clip: None,
            clip_mask: None,
            component: false,
            sharp: false,
            inferiors: false,
        }
    }
}

struct GlyphSet {
    kind: Kind,
    glyphs: HashMap<u32, Arc<Glyph>>,
}

struct Glyph {
    w: u32,
    h: u32,
    /// Its origin within it.
    x: i32,
    y: i32,
    step: (i32, i32),
    /// Alpha a pixel, or (with component alpha) BGRA.
    data: Vec<u8>,
}

/// What a source is seen through.
enum Mask {
    None,
    /// And whether each colour has its own alpha.
    Paint(Paint, bool),
    /// Coverage of an area.
    Cover(Area, Vec<f32>),
    /// The same for each colour.
    Colors(Area, Vec<Rgba>),
}

impl Mask {
    /// One opacity everywhere.
    fn constant(&self) -> Option<f32> {
        match self {
            Mask::None => Some(1.),
            Mask::Paint(Paint::Solid(c), false) => Some(c[3]),
            _ => None,
        }
    }

    fn at(&self, x: i32, y: i32) -> Rgba {
        let index = |a: &Area| {
            let (x, y) = (x - a.0, y - a.1);
            (x >= 0 && y >= 0 && x < a.2 as i32 && y < a.3 as i32)
                .then(|| y as usize * a.2 as usize + x as usize)
        };
        match self {
            Mask::None => [1.; 4],
            Mask::Paint(paint, component) => {
                let c = paint.at(x as f32 + 0.5, y as f32 + 0.5);
                if *component { c } else { [c[3]; 4] }
            }
            Mask::Cover(area, cover) => index(area).map_or(CLEAR, |i| [cover[i]; 4]),
            Mask::Colors(area, colors) => index(area).map_or(CLEAR, |i| colors[i]),
        }
    }
}

fn fixed(r: &mut In) -> f32 {
    r.u32() as i32 as f32 / 65536.
}

fn point(r: &mut In) -> (f32, f32) {
    (fixed(r), fixed(r))
}

fn color(r: &mut In) -> Rgba {
    std::array::from_fn(|_| r.u16() as f32 / 65535.)
}

fn area(r: &mut In) -> Area {
    let (x, y) = (r.i16() as i32, r.i16() as i32);
    (x, y, r.u16() as u32, r.u16() as u32)
}

fn kind_of(format: u32) -> Option<Kind> {
    match format {
        ARGB32 => Some(Kind::Argb),
        RGB24 => Some(Kind::Rgb),
        A8 => Some(Kind::A8),
        A1 => Some(Kind::A1),
        _ => None,
    }
}

fn formats() -> wire::QueryPictFormatsReply {
    let format = |id, depth, mask: u16| wire::Pictforminfo {
        id,
        type_: wire::PictType::DIRECT,
        depth,
        direct: wire::Directformat {
            red_shift: if mask > 0 { 16 } else { 0 },
            red_mask: mask,
            green_shift: if mask > 0 { 8 } else { 0 },
            green_mask: mask,
            blue_shift: 0,
            blue_mask: mask,
            alpha_shift: if depth == 32 { 24 } else { 0 },
            alpha_mask: match depth {
                1 => 1,
                24 => 0,
                _ => 0xff,
            },
        },
        colormap: 0,
    };
    let depth = |depth, visuals: &[(u32, u32)]| wire::Pictdepth {
        depth,
        visuals: visuals
            .iter()
            .map(|&(visual, format)| wire::Pictvisual { visual, format })
            .collect(),
    };
    wire::QueryPictFormatsReply {
        sequence: 0,
        length: 0,
        num_depths: 4,
        num_visuals: 2,
        formats: vec![
            format(ARGB32, 32, 0xff),
            format(RGB24, 24, 0xff),
            format(A8, 8, 0),
            format(A1, 1, 0),
        ],
        screens: vec![wire::Pictscreen {
            fallback: RGB24,
            depths: vec![
                depth(24, &[(VISUAL, RGB24)]),
                depth(1, &[]),
                depth(8, &[]),
                depth(32, &[(VISUAL32, ARGB32)]),
            ],
        }],
        // The order of a pixel's colours on the screen is the host's.
        subpixels: vec![wire::SubPixel::UNKNOWN],
    }
}

pub(super) fn request(ctx: &mut Ctx, minor: u8, body: &[u8]) -> Option<Vec<u8>> {
    let mut r = In { b: body, p: 0 };
    let seq = ctx.seq;
    let shared = ctx.shared;
    macro_rules! bad {
        ($code:expr, $what:expr) => {
            return ctx.error($code, $what, RENDER, minor)
        };
    }
    match minor {
        // QueryVersion
        0 => {
            let reply = wire::QueryVersionReply {
                sequence: 0,
                length: 0,
                major_version: 0,
                minor_version: 11,
            };
            return Some(sized(seq, reply.serialize()));
        }
        // QueryPictFormats
        1 => return Some(sized(seq, formats().serialize())),
        // CreatePicture
        4 => {
            let (id, drawable, format, mask) = (r.u32(), r.u32(), r.u32(), r.u32());
            let Some(kind) = kind_of(format) else {
                bad!(BAD_FORMAT, format);
            };
            let pixmap = shared.state().pixmaps.contains_key(&drawable);
            if !pixmap && ctx.target(drawable).is_none() {
                bad!(BAD_DRAWABLE, drawable);
            }
            let mut picture = Picture::new(ctx.client, What::Drawable(drawable), kind);
            let mut state = shared.state();
            change(&mut state, &mut picture, &mut r, mask);
            state.render.pictures.insert(id, picture);
        }
        // ChangePicture
        5 => {
            let (id, mask) = (r.u32(), r.u32());
            let mut state = shared.state();
            let Some(mut picture) = state.render.pictures.remove(&id) else {
                bad!(BAD_PICTURE, id);
            };
            change(&mut state, &mut picture, &mut r, mask);
            state.render.pictures.insert(id, picture);
        }
        // SetPictureClipRectangles
        6 => {
            let id = r.u32();
            let origin = (r.i16() as i32, r.i16() as i32);
            let mut rects = Vec::new();
            while r.left() >= 8 {
                rects.push(area(&mut r));
            }
            let mut state = shared.state();
            let Some(picture) = state.render.pictures.get_mut(&id) else {
                bad!(BAD_PICTURE, id);
            };
            picture.clip_origin = origin;
            picture.clip = Some(rects);
            picture.clip_mask = None;
        }
        // FreePicture
        7 => {
            let id = r.u32();
            let mut state = shared.state();
            if state.render.pictures.remove(&id).is_none() {
                bad!(BAD_PICTURE, id);
            }
            drop_kept(&mut state);
        }
        // Composite
        8 => {
            let op = r.u8();
            r.skip(3);
            let (src, mask, dst) = (r.u32(), r.u32(), r.u32());
            let (sx, sy) = (r.i16() as i32, r.i16() as i32);
            let (mx, my) = (r.i16() as i32, r.i16() as i32);
            let to = area(&mut r);
            let Some((source, _)) = paint(ctx, src, (sx - to.0, sy - to.1)) else {
                bad!(BAD_PICTURE, src);
            };
            let mask = if mask == 0 {
                Mask::None
            } else {
                match paint(ctx, mask, (mx - to.0, my - to.1)) {
                    Some((paint, component)) => Mask::Paint(paint, component),
                    None => bad!(BAD_PICTURE, mask),
                }
            };
            if op == SRC {
                shared.state().keep_outline(src, dst, to);
            }
            return compose(ctx, minor, op, source, mask, dst, to);
        }
        // Trapezoids, Triangles, TriStrip, TriFan
        10..=13 => {
            let op = r.u8();
            r.skip(3);
            let (src, dst, format) = (r.u32(), r.u32(), r.u32());
            let (sx, sy) = (r.i16() as i32, r.i16() as i32);
            let (first, shapes) = shapes(&mut r, minor);
            // The source's place is given for the first point.
            let at = (sx - first.0.floor() as i32, sy - first.1.floor() as i32);
            let Some((source, _)) = paint(ctx, src, at) else {
                bad!(BAD_PICTURE, src);
            };
            let Some((limit, sharp)) = reach(ctx, dst) else {
                bad!(BAD_PICTURE, dst);
            };
            let sharp = format == A1 || (format == 0 && sharp);
            let (area, cover) = covered(&shapes, limit, sharp)?;
            let mask = Mask::Cover(area, cover);
            return compose(ctx, minor, op, source, mask, dst, area);
        }
        // CreateGlyphSet
        17 => {
            let (id, format) = (r.u32(), r.u32());
            let Some(kind) = kind_of(format) else {
                bad!(BAD_FORMAT, format);
            };
            let render = &mut shared.state().render;
            render.made += 1;
            let glyphs = HashMap::new();
            render.glyphs.insert(render.made, GlyphSet { kind, glyphs });
            render.sets.insert(id, (ctx.client, render.made));
        }
        // ReferenceGlyphSet
        18 => {
            let (id, other) = (r.u32(), r.u32());
            let render = &mut shared.state().render;
            let Some(&(_, set)) = render.sets.get(&other) else {
                bad!(BAD_GLYPH_SET, other);
            };
            render.sets.insert(id, (ctx.client, set));
        }
        // FreeGlyphSet
        19 => {
            let id = r.u32();
            let render = &mut shared.state().render;
            if render.sets.remove(&id).is_none() {
                bad!(BAD_GLYPH_SET, id);
            }
            render.drop_sets();
        }
        // AddGlyphs
        20 => {
            let (id, n) = (r.u32(), r.u32() as usize);
            let render = &mut shared.state().render;
            let Some(set) = render.set(id) else {
                bad!(BAD_GLYPH_SET, id);
            };
            add_glyphs(set, &mut r, n);
        }
        // FreeGlyphs
        22 => {
            let id = r.u32();
            let render = &mut shared.state().render;
            let Some(set) = render.set(id) else {
                bad!(BAD_GLYPH_SET, id);
            };
            while r.left() >= 4 {
                set.glyphs.remove(&r.u32());
            }
        }
        // CompositeGlyphs8, 16, 32
        23..=25 => {
            let op = r.u8();
            r.skip(3);
            let (src, dst, _format, set) = (r.u32(), r.u32(), r.u32(), r.u32());
            let (sx, sy) = (r.i16() as i32, r.i16() as i32);
            let Some((limit, _)) = reach(ctx, dst) else {
                bad!(BAD_PICTURE, dst);
            };
            let text = {
                let render = &mut shared.state().render;
                if render.set(set).is_none() {
                    bad!(BAD_GLYPH_SET, set);
                }
                text(render, &mut r, 1 << (minor - 23), set)
            };
            let at = (sx - text.origin.0, sy - text.origin.1);
            let Some((source, _)) = paint(ctx, src, at) else {
                bad!(BAD_PICTURE, src);
            };
            let (area, mask) = text.mask(limit)?;
            return compose(ctx, minor, op, source, mask, dst, area);
        }
        // FillRectangles
        26 => {
            let op = r.u8();
            r.skip(3);
            let dst = r.u32();
            let paint = Paint::Solid(color(&mut r));
            while r.left() >= 8 {
                let to = area(&mut r);
                let error = compose(ctx, minor, op, paint.clone(), Mask::None, dst, to);
                if error.is_some() {
                    return error;
                }
            }
        }
        // CreateCursor: the host has its own pointers, as for cursors made
        // of pixmaps.
        27 => {
            let id = r.u32();
            shared.state().cursors.insert(id, CursorShape::Arrow);
        }
        // SetPictureTransform
        28 => {
            let id = r.u32();
            let mut m: Matrix = std::array::from_fn(|_| fixed(&mut r));
            let determinant = m[0] * (m[4] * m[8] - m[5] * m[7])
                - m[1] * (m[3] * m[8] - m[5] * m[6])
                + m[2] * (m[3] * m[7] - m[4] * m[6]);
            if determinant == 0. {
                bad!(BAD_VALUE, id);
            }
            if m[6] == 0. && m[7] == 0. {
                let k = m[8];
                m.iter_mut().for_each(|v| *v /= k);
            }
            let mut state = shared.state();
            let Some(picture) = state.render.pictures.get_mut(&id) else {
                bad!(BAD_PICTURE, id);
            };
            picture.matrix = m;
        }
        // QueryFilters
        29 => {
            let names = ["nearest", "bilinear", "convolution", "fast", "good", "best"];
            let reply = wire::QueryFiltersReply {
                sequence: 0,
                length: 0,
                // What the last three stand for.
                aliases: vec![0xffff, 0xffff, 0xffff, 0, 1, 1],
                filters: names
                    .iter()
                    .map(|n| Str {
                        name: n.as_bytes().to_vec(),
                    })
                    .collect(),
            };
            return Some(sized(seq, reply.serialize()));
        }
        // SetPictureFilter
        30 => {
            let id = r.u32();
            let len = r.u16() as usize;
            r.skip(2);
            let name = r.bytes(pad4(len)).get(..len).unwrap_or_default();
            let filter = match name {
                b"nearest" | b"fast" => Filter::Nearest,
                b"bilinear" | b"good" | b"best" => Filter::Smooth,
                b"convolution" => {
                    let (w, h) = point(&mut r);
                    let mut weights = Vec::new();
                    while r.left() >= 4 {
                        weights.push(fixed(&mut r));
                    }
                    if w < 1. || h < 1. || weights.len() != w as usize * h as usize {
                        bad!(BAD_VALUE, id);
                    }
                    Filter::Convolution(w as usize, h as usize, weights)
                }
                _ => bad!(BAD_NAME, id),
            };
            let mut state = shared.state();
            let Some(picture) = state.render.pictures.get_mut(&id) else {
                bad!(BAD_PICTURE, id);
            };
            picture.filter = filter;
        }
        // CreateAnimCursor: its first picture.
        31 => {
            let (id, first) = (r.u32(), r.u32());
            let mut state = shared.state();
            let shape = state.cursors.get(&first).copied().unwrap_or_default();
            state.cursors.insert(id, shape);
        }
        // AddTraps
        32 => {
            let dst = r.u32();
            let (dx, dy) = (r.i16() as f32, r.i16() as f32);
            let mut shapes = Vec::new();
            while r.left() >= 24 {
                let [l0, r0, y0, l1, r1, y1]: [f32; 6] = std::array::from_fn(|_| fixed(&mut r));
                shapes.push(vec![
                    (l0 + dx, y0 + dy),
                    (r0 + dx, y0 + dy),
                    (r1 + dx, y1 + dy),
                    (l1 + dx, y1 + dy),
                ]);
            }
            let Some((limit, sharp)) = reach(ctx, dst) else {
                bad!(BAD_PICTURE, dst);
            };
            let (area, cover) = covered(&shapes, limit, sharp)?;
            let (white, mask) = (Paint::Solid([1.; 4]), Mask::Cover(area, cover));
            return compose(ctx, minor, ADD, white, mask, dst, area);
        }
        // CreateSolidFill
        33 => {
            let id = r.u32();
            let what = What::Solid(color(&mut r));
            add(ctx, id, what);
        }
        // CreateLinearGradient, CreateRadialGradient, CreateConicalGradient
        34..=36 => {
            let id = r.u32();
            let shape = match minor {
                34 => {
                    let ((a, b), (c, d)) = (point(&mut r), point(&mut r));
                    Shape::Linear([a, b, c, d])
                }
                35 => {
                    let ((a, b), (c, d)) = (point(&mut r), point(&mut r));
                    let (r0, r1) = point(&mut r);
                    Shape::Radial([a, b, r0, c, d, r1])
                }
                _ => {
                    let (x, y) = point(&mut r);
                    Shape::Conical([x, y, fixed(&mut r).to_radians()])
                }
            };
            let n = (r.u32() as usize).min(r.left() / 12);
            let places: Vec<f32> = (0..n).map(|_| fixed(&mut r)).collect();
            let stops = places.into_iter().map(|t| (t, color(&mut r))).collect();
            add(ctx, id, What::Gradient(Arc::new(Gradient { shape, stops })));
        }
        _ => bad!(BAD_IMPLEMENTATION, 0),
    }
    None
}

/// A picture that is no drawable's.
fn add(ctx: &Ctx, id: u32, what: What) {
    let picture = Picture::new(ctx.client, what, Kind::Argb);
    ctx.shared.state().render.pictures.insert(id, picture);
}

/// Values from a list (CreatePicture, ChangePicture).
fn change(state: &mut State, picture: &mut Picture, r: &mut In, mask: u32) {
    for bit in (0..13).filter(|bit| mask & (1 << bit) != 0) {
        let v = r.u32();
        match bit {
            0 => {
                picture.repeat = match v {
                    1 => Repeat::Normal,
                    2 => Repeat::Pad,
                    3 => Repeat::Reflect,
                    _ => Repeat::None,
                }
            }
            4 => picture.clip_origin.0 = v as i16 as i32,
            5 => picture.clip_origin.1 = v as i16 as i32,
            6 => {
                picture.clip = None;
                picture.clip_mask = state.pixmaps.get_mut(&v).map(|p| p.flat());
            }
            8 => picture.inferiors = v == 1,
            9 => picture.sharp = v == 1,
            12 => picture.component = v != 0,
            _ => {}
        }
    }
}

impl State {
    /// Whether a picture is of a pixmap with a window's outline.
    fn outlined(&self, picture: &Picture) -> bool {
        matches!(picture.what, What::Drawable(id)
            if self.pixmaps.get(&id).is_some_and(|p| p.outlined))
    }

    /// Before all of a pixmap without alpha is replaced by a picture: a
    /// smaller copy of a window has the outline as well.
    fn keep_outline(&mut self, src: u32, dst: u32, to: Area) {
        let pictures = &self.render.pictures;
        let (Some(from), Some(on)) = (pictures.get(&src), pictures.get(&dst)) else {
            return;
        };
        let outlined = self.outlined(from);
        let clipped = on.clip.is_some() || on.clip_mask.is_some();
        let What::Drawable(id) = on.what else {
            return;
        };
        if let Some(pixmap) = self.pixmaps.get_mut(&id)
            && pixmap.depth == 24
            && !clipped
            && intersect((0, 0, pixmap.w as u32, pixmap.h as u32), to)
                == Some((0, 0, pixmap.w as u32, pixmap.h as u32))
        {
            pixmap.outlined = outlined;
            pixmap.flat = None;
        }
    }
}

impl Render {
    fn set(&mut self, id: u32) -> Option<&mut GlyphSet> {
        let (_, set) = self.sets.get(&id)?;
        self.glyphs.get_mut(set)
    }

    fn drop_sets(&mut self) {
        let sets = &self.sets;
        self.glyphs
            .retain(|id, _| sets.values().any(|(_, set)| set == id));
    }
}

/// FreePixmap: a picture of it keeps it.
pub(super) fn free_pixmap(state: &mut State, id: u32) {
    let Some(pixmap) = state.pixmaps.remove(&id) else {
        return;
    };
    let kept = KEPT + state.render.kept;
    let mut used = false;
    for picture in state.render.pictures.values_mut() {
        if let What::Drawable(d) = &mut picture.what
            && *d == id
        {
            *d = kept;
            used = true;
        }
    }
    if used {
        state.render.kept = (state.render.kept + 1) % KEPT;
        state.pixmaps.insert(kept, pixmap);
    }
}

/// Lets go of freed pixmaps no picture shows any more.
fn drop_kept(state: &mut State) {
    let pictures = &state.render.pictures;
    state.pixmaps.retain(|&id, _| {
        id < KEPT
            || pictures
                .values()
                .any(|p| matches!(p.what, What::Drawable(d) if d == id))
    });
}

/// A client went away.
pub(super) fn forget(state: &mut State, client: u32) {
    state.render.pictures.retain(|_, p| p.owner != client);
    state.render.sets.retain(|_, (owner, _)| *owner != client);
    state.render.drop_sets();
    drop_kept(state);
}

/// Part of a pixmap's picture as GetImage gives it (`depth` 1, 8, 24, 32).
pub(super) fn image_bytes(bitmap: &Bitmap, depth: u8, area: Area) -> Vec<u8> {
    let (x, y, w, h) = area;
    let pixel = |x: i32, y: i32| -> [u8; 4] {
        if x < 0 || y < 0 || x >= bitmap.width as i32 || y >= bitmap.height as i32 {
            return [0; 4];
        }
        let at = (y as usize * bitmap.width as usize + x as usize) * 4;
        std::array::from_fn(|i| bitmap.bgra[at + i])
    };
    let mut out = Vec::new();
    for y in y..y + h as i32 {
        let row = (x..x + w as i32).map(|x| pixel(x, y));
        match depth {
            1 => {
                let start = out.len();
                out.resize(start + (w as usize).div_ceil(32) * 4, 0);
                for (i, px) in row.enumerate() {
                    out[start + i / 8] |= (px[0] & 1) << (i % 8);
                }
            }
            8 => {
                out.extend(row.map(|px| px[3]));
                out.resize(pad4(out.len()), 0);
            }
            32 => out.extend(row.flat_map(|[b, g, r, a]| {
                // Premultiplied in X.
                let by = |c: u8| ((c as u32 * a as u32 + 127) / 255) as u8;
                [by(b), by(g), by(r), a]
            })),
            _ => out.extend(row.flat_map(|[b, g, r, _]| [b, g, r, 255])),
        }
    }
    out
}

/// A picture as a source or mask, its (0, 0) moved by `at`; and whether it
/// has an alpha for each colour. None: there is no such picture.
fn paint(ctx: &Ctx, id: u32, at: (i32, i32)) -> Option<(Paint, bool)> {
    let mut picture = ctx.shared.state().render.pictures.get(&id)?.clone();
    if ctx.shared.state().outlined(&picture) {
        picture.kind = Kind::Argb;
    }
    let mut matrix = picture.matrix;
    for row in matrix.as_chunks_mut::<3>().0 {
        row[2] += row[0] * at.0 as f32 + row[1] * at.1 as f32;
    }
    let paint = match picture.what {
        What::Solid(c) => Paint::Solid(c),
        What::Gradient(gradient) => Paint::Gradient {
            gradient,
            repeat: picture.repeat,
            matrix,
        },
        What::Drawable(d) => match bitmap(ctx, d, picture.inferiors) {
            None => Paint::Solid(CLEAR),
            // One pixel everywhere: a plain colour.
            Some(b) if (b.width, b.height) == (1, 1) && picture.repeat != Repeat::None => {
                Paint::Solid(load(&b.bgra, picture.kind))
            }
            Some(bitmap) => Paint::Picture {
                bitmap,
                kind: picture.kind,
                repeat: picture.repeat,
                filter: picture.filter,
                matrix,
            },
        },
    };
    Some((paint, picture.component))
}

/// What a drawable shows now.
fn bitmap(ctx: &Ctx, id: u32, inferiors: bool) -> Option<Arc<Bitmap>> {
    if let Some(pixmap) = ctx.shared.state().pixmaps.get_mut(&id) {
        return Some(pixmap.flat());
    }
    let native = &ctx.shared.native;
    let (w, h, pixels) = match ctx.target(id)? {
        Target::Client(id) => {
            let state = ctx.shared.state();
            let window = state.windows.get(&id)?;
            let (w, h) = (window.w as u32, window.h as u32);
            let mut buf = vec![0; w as usize * h as usize * 4];
            raster(&state, id, (0, 0), inferiors, (w, h), &mut buf);
            (w, h, buf)
        }
        Target::Root => {
            let screen = native.screen();
            let (w, h) = (screen.w, screen.h);
            (w, h, opaque(native.capture(None, screen)?))
        }
        Target::Native(win) => {
            let (w, h) = (win.rect.w, win.rect.h);
            let all = Rect { x: 0, y: 0, w, h };
            (w, h, opaque(native.capture(Some(win.id), all)?))
        }
    };
    (pixels.len() == w as usize * h as usize * 4).then(|| {
        Arc::new(Bitmap {
            id: draw::new_id(),
            width: w,
            height: h,
            bgra: pixels,
        })
    })
}

pub(super) fn opaque(mut bgra: Vec<u8>) -> Vec<u8> {
    for px in bgra.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    bgra
}

/// Lays a client's window (and those inside it) over `buf`.
fn raster(
    state: &State,
    id: u32,
    at: (i32, i32),
    inferiors: bool,
    (w, h): (u32, u32),
    buf: &mut [u8],
) {
    let Some(win) = state.windows.get(&id) else {
        return;
    };
    let size = (win.w as u32, win.h as u32);
    draw::raster_into(buf, w, h, at, size, win.shown_background(), &win.ops);
    if inferiors {
        for child in state.children(id) {
            let c = &state.windows[&child];
            if c.mapped {
                let border = c.border as i32;
                let at = (at.0 + c.x as i32 + border, at.1 + c.y as i32 + border);
                raster(state, child, at, true, (w, h), buf);
            }
        }
    }
}

/// The drawable of a picture and its size.
fn surface(state: &State, picture: &Picture) -> Option<(u32, u32, u32)> {
    let What::Drawable(id) = picture.what else {
        return None;
    };
    let (w, h) = match (state.pixmaps.get(&id), state.windows.get(&id)) {
        (Some(p), _) => (p.w, p.h),
        (_, Some(w)) => (w.w, w.h),
        _ => return None,
    };
    Some((id, w as u32, h as u32))
}

/// The parts of `area` a picture's clip rectangles let through.
fn through_clip(picture: &Picture, area: Area) -> Vec<Area> {
    let Some(clip) = &picture.clip else {
        return vec![area];
    };
    let (ox, oy) = picture.clip_origin;
    clip.iter()
        .filter_map(|r| intersect((r.0 + ox, r.1 + oy, r.2, r.3), area))
        .collect()
}

/// Where compositing into a picture can show at most, and whether its
/// edges are left rough. None: there is no such picture.
fn reach(ctx: &Ctx, id: u32) -> Option<(Area, bool)> {
    let state = ctx.shared.state();
    let picture = state.render.pictures.get(&id)?;
    let (w, h) = surface(&state, picture).map_or((0, 0), |s| (s.1, s.2));
    let limit = bounds(through_clip(picture, (0, 0, w, h)));
    Some((limit.unwrap_or_default(), picture.sharp))
}

/// The area around several.
fn bounds(areas: impl IntoIterator<Item = Area>) -> Option<Area> {
    let mut all: Option<(i32, i32, i32, i32)> = None;
    for (x, y, w, h) in areas {
        let b = (x, y, x + w as i32, y + h as i32);
        all = Some(all.map_or(b, |a| {
            (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
        }));
    }
    all.map(|(x0, y0, x1, y1)| (x0, y0, (x1 - x0) as u32, (y1 - y0) as u32))
}

type Polygon = Vec<(f32, f32)>;

/// The polygons of a request, and its first point.
fn shapes(r: &mut In, minor: u8) -> ((f32, f32), Vec<Polygon>) {
    if minor == 10 {
        let mut first = None;
        let mut out = Vec::new();
        while r.left() >= 40 {
            let (top, bottom) = point(r);
            let [l0, l1, r0, r1]: [(f32, f32); 4] = std::array::from_fn(|_| point(r));
            first.get_or_insert(l0);
            if bottom <= top || l0.1 == l1.1 || r0.1 == r1.1 {
                continue;
            }
            let on = |a: (f32, f32), b: (f32, f32), y: f32| {
                (a.0 + (y - a.1) * (b.0 - a.0) / (b.1 - a.1), y)
            };
            out.push(vec![
                on(l0, l1, top),
                on(r0, r1, top),
                on(r0, r1, bottom),
                on(l0, l1, bottom),
            ]);
        }
        return (first.unwrap_or_default(), out);
    }
    let mut points = Vec::new();
    while r.left() >= 8 {
        points.push(point(r));
    }
    let first = points.first().copied().unwrap_or_default();
    let out = match minor {
        11 => points
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| t.to_vec())
            .collect(),
        12 => points.windows(3).map(<[_]>::to_vec).collect(),
        _ => (1..points.len().saturating_sub(1))
            .map(|i| vec![points[0], points[i], points[i + 1]])
            .collect(),
    };
    (first, out)
}

/// How much polygons cover of each pixel of the area they take of `limit`:
/// where they share an edge the parts add up.
fn covered(shapes: &[Polygon], limit: Area, sharp: bool) -> Option<(Area, Vec<f32>)> {
    let around = |shape: &Polygon| {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for &(x, y) in shape {
            (x0, y0) = (x0.min(x), y0.min(y));
            (x1, y1) = (x1.max(x), y1.max(y));
        }
        let (x0, y0) = (x0.floor() as i32, y0.floor() as i32);
        let (x1, y1) = (x1.ceil() as i32, y1.ceil() as i32);
        intersect(limit, (x0, y0, (x1 - x0) as u32, (y1 - y0) as u32))
    };
    let areas: Vec<_> = shapes.iter().map(around).collect();
    let area = bounds(areas.iter().flatten().copied())?;
    let mut mask = vec![0f32; area.2 as usize * area.3 as usize];
    for (shape, own) in shapes.iter().zip(areas) {
        let Some(own) = own else { continue };
        let start = (own.1 - area.1) as usize * area.2 as usize + (own.0 - area.0) as usize;
        let (w, stride) = (own.2 as usize, area.2 as usize);
        pixels::cover(shape, own, |i, c| {
            let at = &mut mask[start + i / w * stride + i % w];
            *at = (*at + c).min(1.);
        });
    }
    if sharp {
        mask.iter_mut().for_each(|c| *c = (*c + 0.5).floor());
    }
    Some((area, mask))
}

/// AddGlyphs: ids, measures, then the pictures.
fn add_glyphs(set: &mut GlyphSet, r: &mut In, n: usize) {
    let n = n.min(r.left() / 16);
    let ids: Vec<u32> = (0..n).map(|_| r.u32()).collect();
    let mut measures = Vec::with_capacity(n);
    for _ in 0..n {
        let (w, h) = (r.u16() as u32, r.u16() as u32);
        let (x, y) = (r.i16() as i32, r.i16() as i32);
        let step = (r.i16() as i32, r.i16() as i32);
        measures.push((w, h, x, y, step));
    }
    for (id, (w, h, x, y, step)) in ids.into_iter().zip(measures) {
        let (cols, rows) = (w as usize, h as usize);
        let stride = match set.kind {
            Kind::A1 => cols.div_ceil(32) * 4,
            Kind::A8 => pad4(cols),
            _ => cols * 4,
        };
        let bytes = r.bytes(stride * rows);
        let mut data = Vec::with_capacity(rows * cols);
        for row in bytes.chunks(stride.max(1)) {
            match set.kind {
                Kind::A1 => data.extend((0..cols).map(|x| {
                    let bit = row.get(x / 8).is_some_and(|b| b >> (x % 8) & 1 != 0);
                    if bit { 255 } else { 0 }
                })),
                Kind::A8 => data.extend(row.iter().take(cols)),
                _ => data.extend_from_slice(row),
            }
        }
        let glyph = Glyph {
            w,
            h,
            x,
            y,
            step,
            data,
        };
        set.glyphs.insert(id, Arc::new(glyph));
    }
}

/// Glyphs and where they go.
struct Text {
    /// Where the first one's origin is.
    origin: (i32, i32),
    /// Left, top, the glyph, and whether it has an alpha for each colour.
    glyphs: Vec<(i32, i32, Arc<Glyph>, bool)>,
}

/// CompositeGlyphs' list, glyph ids `size` bytes each.
fn text(render: &mut Render, r: &mut In, size: usize, mut set: u32) -> Text {
    let mut glyphs = Vec::new();
    let mut origin = None;
    let (mut x, mut y) = (0, 0);
    while r.left() >= 8 {
        let n = r.u8();
        r.skip(3);
        if n == 255 {
            // Another set from here on.
            set = r.u32();
            continue;
        }
        x += r.i16() as i32;
        y += r.i16() as i32;
        origin.get_or_insert((x, y));
        let ids = r.bytes(pad4(n as usize * size));
        let Some(set) = render.set(set) else {
            continue;
        };
        let colors = matches!(set.kind, Kind::Argb | Kind::Rgb);
        for id in ids.chunks_exact(size).take(n as usize) {
            let mut bytes = [0; 4];
            bytes[..size].copy_from_slice(id);
            if let Some(glyph) = set.glyphs.get(&u32::from_le_bytes(bytes)) {
                glyphs.push((x - glyph.x, y - glyph.y, glyph.clone(), colors));
                x += glyph.step.0;
                y += glyph.step.1;
            }
        }
    }
    Text {
        origin: origin.unwrap_or_default(),
        glyphs,
    }
}

impl Text {
    /// All of it as one mask, within `limit`.
    fn mask(&self, limit: Area) -> Option<(Area, Mask)> {
        let inside = |x: i32, y: i32, g: &Glyph| intersect(limit, (x, y, g.w, g.h));
        let area = bounds(
            self.glyphs
                .iter()
                .filter_map(|(x, y, g, _)| inside(*x, *y, g)),
        )?;
        let in_colors = self.glyphs.iter().any(|g| g.3);
        let size = area.2 as usize * area.3 as usize;
        let mut cover = vec![0f32; if in_colors { 0 } else { size }];
        let mut colors = vec![CLEAR; if in_colors { size } else { 0 }];
        for (x, y, glyph, own_colors) in &self.glyphs {
            let Some(part) = inside(*x, *y, glyph) else {
                continue;
            };
            let byte = |i: usize| glyph.data.get(i).map_or(0., |&v| v as f32 / 255.);
            for row in part.1..part.1 + part.3 as i32 {
                for col in part.0..part.0 + part.2 as i32 {
                    let from = (row - y) as usize * glyph.w as usize + (col - x) as usize;
                    let to = (row - area.1) as usize * area.2 as usize + (col - area.0) as usize;
                    if !in_colors {
                        cover[to] = (cover[to] + byte(from)).min(1.);
                        continue;
                    }
                    let c = if *own_colors {
                        [2, 1, 0, 3].map(|i| byte(from * 4 + i))
                    } else {
                        [byte(from); 4]
                    };
                    for (sum, c) in colors[to].iter_mut().zip(c) {
                        *sum = (*sum + c).min(1.);
                    }
                }
            }
        }
        let mask = if in_colors {
            Mask::Colors(area, colors)
        } else {
            Mask::Cover(area, cover)
        };
        Some((area, mask))
    }
}

/// x, y, width, height on the screen.
type Place = (f32, f32, f32, f32);

/// Where the host's GPU puts a source whole: a
/// picture that is only moved and scaled.
fn placed(paint: &Paint, pieces: &[Area]) -> Option<(Place, Arc<Bitmap>)> {
    let Paint::Picture {
        bitmap,
        kind: Kind::Argb | Kind::Rgb,
        repeat,
        filter,
        matrix: m,
    } = paint
    else {
        return None;
    };
    let straight = [m[1], m[3], m[6], m[7]] == [0.; 4] && m[0] > 0. && m[4] > 0. && m[8] == 1.;
    let whole = m[0] == 1. && m[4] == 1. && m[2].fract() == 0. && m[5].fract() == 0.;
    if !straight || !(whole || *filter == Filter::Smooth) {
        return None;
    }
    let (w, h) = (bitmap.width as f32 / m[0], bitmap.height as f32 / m[4]);
    let at = (-m[2] / m[0], -m[5] / m[4], w, h);
    // It repeats only where it would not show.
    let within = |p: &Area| {
        p.0 as f32 >= at.0 - 0.01
            && p.1 as f32 >= at.1 - 0.01
            && (p.0 + p.2 as i32) as f32 <= at.0 + w + 0.01
            && (p.1 + p.3 as i32) as f32 <= at.1 + h + 0.01
    };
    (*repeat == Repeat::None || pieces.iter().all(within)).then(|| (at, bitmap.clone()))
}

/// Whether a list can become one picture with nothing lost: no text or
/// lines, which the host draws better than we do.
fn plain(ops: &[Op]) -> bool {
    ops.iter().all(|op| match op {
        Op::Fill { .. } | Op::Image { .. } | Op::Picture { .. } => true,
        Op::Clipped { ops, .. } => plain(ops),
        Op::Copy { ops, .. } => plain(ops),
        Op::Stroke { .. } | Op::Polygon { .. } | Op::Text { .. } | Op::Xor(_) => false,
    })
}

/// Puts a source through a mask on a picture, within `area`.
fn compose(
    ctx: &mut Ctx,
    minor: u8,
    op: u8,
    mut source: Paint,
    mut mask: Mask,
    dst: u32,
    area: Area,
) -> Option<Vec<u8>> {
    if !pixels::known(op) {
        return ctx.error(BAD_OP, op as u32, RENDER, minor);
    }
    let picture = ctx.shared.state().render.pictures.get(&dst).cloned();
    let Some(picture) = picture else {
        return ctx.error(BAD_PICTURE, dst, RENDER, minor);
    };
    let kind = if ctx.shared.state().outlined(&picture) {
        Kind::Argb
    } else {
        picture.kind
    };
    let (id, w, h) = surface(&ctx.shared.state(), &picture)?;
    // Clear, Src and Dst are there three times over.
    let mut op = if op < 0x30 && op & 15 < 3 {
        op & 15
    } else {
        op
    };
    match op {
        0 => (op, source, mask) = (SRC, Paint::Solid(CLEAR), Mask::None),
        2 => return None,
        _ => {}
    }
    let pieces = through_clip(&picture, intersect(area, (0, 0, w, h))?);
    let area = bounds(pieces.iter().copied())?;
    let clip = picture.clip_mask.as_deref();
    if let (Some(k), None, Paint::Solid(c)) = (mask.constant(), clip, &mut source) {
        *c = c.map(|v| v * k);
        mask = Mask::None;
        if op == OVER && c[3] >= 1. {
            op = SRC;
        }
    }
    let opacity = mask.constant().filter(|_| clip.is_none());

    // What the GPU draws: a colour, or a picture at some place.
    let alpha_only = matches!(kind, Kind::A8 | Kind::A1);
    let primitive = match opacity {
        Some(opacity) if !alpha_only && matches!(op, SRC | OVER) => match &source {
            Paint::Solid(c) => {
                let to = if op == SRC { kind } else { Kind::Argb };
                let color = u32::from_le_bytes(store(*c, to));
                let fill = |&(x, y, w, h): &Area| Op::Fill { x, y, w, h, color };
                Some(pieces.iter().map(fill).collect::<Vec<_>>())
            }
            _ => placed(&source, &pieces).map(|(at, bitmap)| {
                let whole = Op::Picture {
                    at,
                    bitmap,
                    opacity,
                };
                vec![whole; pieces.len()]
            }),
        },
        _ => None,
    };

    let mut state = ctx.shared.state();
    // A pixmap that is all pixels stays so: one picture, changed in place.
    if let Some(pixmap) = state.pixmaps.get_mut(&id) {
        let all = op == SRC && pieces == [(0, 0, w, h)];
        let one = matches!(pixmap.ops[..], [Op::Image { x: 0, y: 0, .. }]);
        let in_place = match &primitive {
            Some(_) => one && !all,
            None => alpha_only || plain(&pixmap.ops),
        };
        if in_place {
            let flat = pixmap.flat();
            pixmap.list().clear();
            let mut bitmap = Arc::unwrap_or_clone(flat);
            bitmap.id = draw::new_id();
            let through = Through {
                op,
                source: source.prepared(),
                mask,
                clip: clip.map(|c| (c, picture.clip_origin)),
                kind,
            };
            for &piece in &pieces {
                through.put(&mut bitmap, (0, 0), piece);
            }
            pixmap.list().push(Op::Image {
                x: 0,
                y: 0,
                bitmap: Arc::new(bitmap),
            });
            return None;
        }
    }

    let ops: Vec<Op> = match primitive {
        Some(ops) => {
            drop(state);
            // A clip also says that this is laid over what is there, not
            // put in its place.
            let clipped = |(op, &clip): (Op, &Area)| Op::Clipped {
                clip,
                ops: vec![op],
            };
            match (&ops[..], op) {
                ([Op::Fill { color: 0, .. }, ..], _) => Vec::new(),
                ([Op::Fill { color, .. }, ..], SRC) if color >> 24 == 0xff => ops,
                _ => ops.into_iter().zip(&pieces).map(clipped).collect(),
            }
        }
        None => {
            let mut patch = Bitmap {
                id: draw::new_id(),
                width: area.2,
                height: area.3,
                bgra: vec![0; area.2 as usize * area.3 as usize * 4],
            };
            // The host can lay the source, masked, over what is there, or
            // it is what shows afterwards that has to be computed.
            let reads = !matches!(op, SRC | OVER)
                || matches!(mask, Mask::Paint(_, true) | Mask::Colors(..))
                || (op == SRC && clip.is_some());
            if reads {
                under(&state, id, (w, h), area, &mut patch.bgra);
            }
            drop(state);
            let through = Through {
                op: if reads { op } else { SRC },
                source: source.prepared(),
                mask,
                clip: clip.map(|c| (c, picture.clip_origin)),
                kind: if reads { kind } else { Kind::Argb },
            };
            for &piece in &pieces {
                through.put(&mut patch, (area.0, area.1), piece);
            }
            if reads {
                op = SRC;
            } else if op == OVER && patch.bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
                return None;
            }
            let patch = Op::Picture {
                at: (area.0 as f32, area.1 as f32, area.2 as f32, area.3 as f32),
                bitmap: Arc::new(patch),
                opacity: 1.,
            };
            // What is read outside the pieces is left as it is.
            pieces
                .iter()
                .map(|&clip| Op::Clipped {
                    clip,
                    ops: vec![patch.clone()],
                })
                .collect()
        }
    };
    // In the place of what was there: that goes first.
    let mut all = Vec::new();
    let mut erase = &[][..];
    if op == SRC && kind == Kind::Argb {
        erase = &pieces;
    } else if op == SRC && !matches!(ops.first(), Some(Op::Fill { .. })) {
        all.extend(pieces.iter().map(|&(x, y, w, h)| Op::Fill {
            x,
            y,
            w,
            h,
            color: 0xff00_0000,
        }));
    }
    all.extend(ops);
    ctx.draw_over(id, erase, all);
    None
}

/// What a drawable shows in `area`, into `buf` of that size.
fn under(state: &State, id: u32, (w, h): (u32, u32), area: Area, buf: &mut [u8]) {
    let (background, ops) = match (state.pixmaps.get(&id), state.windows.get(&id)) {
        (Some(p), _) => (p.background(), &p.ops[..]),
        (_, Some(win)) => (win.shown_background(), &win.ops[..]),
        _ => return,
    };
    let at = (-area.0, -area.1);
    draw::raster_into(buf, area.2, area.3, at, (w, h), background, ops);
}

/// Compositing pixel by pixel.
struct Through<'a> {
    op: u8,
    source: Paint,
    mask: Mask,
    /// A bitmap whose set bits let through, and its place.
    clip: Option<(&'a Bitmap, (i32, i32))>,
    /// The destination's pixels.
    kind: Kind,
}

impl Through<'_> {
    fn stopped(&self, x: i32, y: i32) -> bool {
        let Some((clip, origin)) = self.clip else {
            return false;
        };
        let (x, y) = (x - origin.0, y - origin.1);
        if x < 0 || y < 0 || x >= clip.width as i32 || y >= clip.height as i32 {
            return true;
        }
        let at = (y as usize * clip.width as usize + x as usize) * 4;
        clip.bgra[at] & 1 == 0
    }

    /// Into `piece` of a bitmap whose corner is at `from`.
    fn put(&self, bitmap: &mut Bitmap, from: (i32, i32), piece: Area) {
        let stride = bitmap.width as usize;
        let solid = match &self.source {
            Paint::Solid(c) => Some(*c),
            _ => None,
        };
        for y in piece.1..piece.1 + piece.3 as i32 {
            for x in piece.0..piece.0 + piece.2 as i32 {
                if self.stopped(x, y) {
                    continue;
                }
                let m = self.mask.at(x, y);
                if m == CLEAR && self.op == OVER {
                    continue;
                }
                let s = solid.unwrap_or_else(|| self.source.at(x as f32 + 0.5, y as f32 + 0.5));
                let alphas = m.map(|v| v * s[3]);
                let s: Rgba = std::array::from_fn(|i| s[i] * m[i]);
                let i = ((y - from.1) as usize * stride + (x - from.0) as usize) * 4;
                let px = &mut bitmap.bgra[i..i + 4];
                let c = if self.op == SRC {
                    s
                } else {
                    pixels::blend(self.op, s, alphas, load(px, self.kind))
                };
                px.copy_from_slice(&store(c, self.kind));
            }
        }
    }
}
