//! SHAPE 1.1: windows' bounding, clip and input regions, kept as lists of
//! rectangles. The bounding region is drawn by: GPUI paints a window only
//! inside it (`Layer::shape`). Where a window takes the pointer is its
//! input region within the bounding one (an empty one takes no clicks);
//! for a top-level the platform is told (`Native::shape_own`), as clicks
//! outside it must reach whatever lies under. The clip region is kept and
//! reported.

use super::{BAD_IMPLEMENTATION, BAD_WINDOW, Ctx, In, Out, SHAPE, State, reply};

/// A rectangle of a region, relative to the window: x, y, width, height.
pub type Rect = (i16, i16, u16, u16);

/// Kinds of region.
pub(super) const BOUNDING: u8 = 0;
pub(super) const INPUT: u8 = 2;

/// Region operations.
const SET: u8 = 0;
const UNION: u8 = 1;
const INTERSECT: u8 = 2;
const SUBTRACT: u8 = 3;
const INVERT: u8 = 4;

/// A window's region of a kind: as set, or the whole window.
pub(super) fn region(state: &State, window: u32, kind: u8) -> Option<Vec<Rect>> {
    let w = state.windows.get(&window)?;
    Some(
        state
            .regions
            .get(&(window, kind))
            .cloned()
            .unwrap_or_else(|| vec![(0, 0, w.w, w.h)]),
    )
}

/// Where a window takes the pointer: its input region, within its
/// bounding one.
pub(super) fn input(state: &State, window: u32) -> Option<Vec<Rect>> {
    let input = region(state, window, INPUT)?;
    Some(match state.regions.get(&(window, BOUNDING)) {
        Some(bounding) => intersect(&input, bounding),
        None => input,
    })
}

/// A bounding or input region changed: drawn again, and the host window
/// showing its top-level takes the pointer where it says.
fn reshaped(ctx: &mut Ctx, window: u32, kind: u8) {
    if kind == BOUNDING || kind == INPUT {
        let top = ctx.shared.state().toplevel(window);
        if let Some(top) = top {
            ctx.shared.apply_shape(top);
            if kind == BOUNDING {
                ctx.damaged = Some(top);
            }
        }
    }
}

/// A window's own bounding region moved to top-level coordinates (its
/// corner at `at`), within what its parents leave (`inherited`). None: no
/// shape anywhere above it or on it.
pub(super) fn within(
    state: &State,
    window: u32,
    at: (i32, i32),
    inherited: Option<Vec<Rect>>,
) -> Option<Vec<Rect>> {
    let own = state.regions.get(&(window, BOUNDING)).map(|rects| {
        let (dx, dy) = (
            at.0.clamp(-32768, 32767) as i16,
            at.1.clamp(-32768, 32767) as i16,
        );
        moved(rects, dx, dy)
    });
    match (own, inherited) {
        (Some(own), Some(above)) => Some(intersect(&own, &above)),
        (own, above) => own.or(above),
    }
}

/// Rectangles as (x, y, width, height) in i32 / u32.
pub(super) fn areas(rects: &[Rect]) -> Vec<(i32, i32, u32, u32)> {
    rects
        .iter()
        .map(|&(x, y, w, h)| (x as i32, y as i32, w as u32, h as u32))
        .collect()
}

/// The regions of windows that are gone.
pub(super) fn forget_dead(state: &mut State) {
    let State {
        regions, windows, ..
    } = state;
    regions.retain(|(w, _), _| windows.contains_key(w));
}

pub(super) fn request(ctx: &mut Ctx, minor: u8, body: &[u8]) -> Option<Vec<u8>> {
    let mut r = In { b: body, p: 0 };
    let seq = ctx.seq;
    match minor {
        // QueryVersion: 1.1.
        0 => {
            let mut out = Out::default();
            out.u16(1).u16(1);
            Some(reply(seq, 0, out.0))
        }
        // Rectangles
        1 => {
            let (op, kind) = (r.u8(), r.u8());
            r.skip(2);
            let window = r.u32();
            let (dx, dy) = (r.i16(), r.i16());
            let mut rects = Vec::new();
            while r.left() >= 8 {
                let (x, y, w, h) = (r.i16(), r.i16(), r.u16(), r.u16());
                rects.push((x.saturating_add(dx), y.saturating_add(dy), w, h));
            }
            combine(ctx, window, kind, op, rects, minor)
        }
        // Mask: no pixmap puts the region back to the whole window; else
        // the pixmap's set bits (it is a draw list here: rasterized).
        2 => {
            let (op, kind) = (r.u8(), r.u8());
            r.skip(2);
            let window = r.u32();
            let (dx, dy) = (r.i16(), r.i16());
            let pixmap = r.u32();
            if pixmap == 0 {
                if op == SET {
                    ctx.shared.state().regions.remove(&(window, kind));
                    reshaped(ctx, window, kind);
                }
                return None;
            }
            let drawn = ctx
                .shared
                .state()
                .pixmaps
                .get(&pixmap)
                .map(|p| (p.w, p.h, p.ops.clone()));
            let Some((w, h, ops)) = drawn else {
                return ctx.error(BAD_IMPLEMENTATION, pixmap, SHAPE, minor);
            };
            let rects = moved(&mask_rects(w, h, &ops), dx, dy);
            combine(ctx, window, kind, op, rects, minor)
        }
        // Combine: another window's region, moved.
        3 => {
            let (op, kind, source_kind) = (r.u8(), r.u8(), r.u8());
            r.skip(1);
            let window = r.u32();
            let (dx, dy) = (r.i16(), r.i16());
            let source = r.u32();
            let Some(rects) = region(&ctx.shared.state(), source, source_kind) else {
                return ctx.error(BAD_WINDOW, source, SHAPE, minor);
            };
            let rects = moved(&rects, dx, dy);
            combine(ctx, window, kind, op, rects, minor)
        }
        // Offset
        4 => {
            let kind = r.u8();
            r.skip(3);
            let window = r.u32();
            let (dx, dy) = (r.i16(), r.i16());
            let mut state = ctx.shared.state();
            if !state.windows.contains_key(&window) {
                drop(state);
                return ctx.error(BAD_WINDOW, window, SHAPE, minor);
            }
            if let Some(rects) = state.regions.get_mut(&(window, kind)) {
                *rects = moved(rects, dx, dy);
            }
            drop(state);
            reshaped(ctx, window, kind);
            None
        }
        // QueryExtents
        5 => {
            let window = r.u32();
            let state = ctx.shared.state();
            let (Some(bounding), Some(clip)) =
                (region(&state, window, BOUNDING), region(&state, window, 1))
            else {
                drop(state);
                return ctx.error(BAD_WINDOW, window, SHAPE, minor);
            };
            let mut out = Out::default();
            out.u8(state.regions.contains_key(&(window, BOUNDING)) as u8)
                .u8(state.regions.contains_key(&(window, 1)) as u8)
                .zeros(2);
            for rects in [bounding, clip] {
                let (x, y, w, h) = extents(&rects);
                out.i16(x).i16(y).u16(w).u16(h);
            }
            Some(reply(seq, 0, out.0))
        }
        // SelectInput: ShapeNotify is never sent.
        6 => None,
        // InputSelected
        7 => Some(reply(seq, 0, Vec::new())),
        // GetRectangles
        8 => {
            let window = r.u32();
            let kind = r.u8();
            let Some(rects) = region(&ctx.shared.state(), window, kind) else {
                return ctx.error(BAD_WINDOW, window, SHAPE, minor);
            };
            let mut out = Out::default();
            out.u32(rects.len() as u32).zeros(20);
            for (x, y, w, h) in rects {
                out.i16(x).i16(y).u16(w).u16(h);
            }
            // Ordering: unsorted.
            Some(reply(seq, 0, out.0))
        }
        _ => ctx.error(BAD_IMPLEMENTATION, 0, SHAPE, minor),
    }
}

fn combine(
    ctx: &mut Ctx,
    window: u32,
    kind: u8,
    op: u8,
    rects: Vec<Rect>,
    minor: u8,
) -> Option<Vec<u8>> {
    let mut state = ctx.shared.state();
    let Some(current) = region(&state, window, kind) else {
        drop(state);
        return ctx.error(BAD_WINDOW, window, SHAPE, minor);
    };
    let whole = {
        let w = &state.windows[&window];
        (0, 0, w.w, w.h)
    };
    let rects: Vec<Rect> = rects.into_iter().filter(|r| r.2 > 0 && r.3 > 0).collect();
    let new = match op {
        SET => rects,
        UNION => [current, rects].concat(),
        INTERSECT => intersect(&current, &rects),
        SUBTRACT => subtract(&current, &rects),
        INVERT => subtract(&rects_or(&rects, whole), &current),
        _ => {
            drop(state);
            return ctx.error(BAD_IMPLEMENTATION, window, SHAPE, minor);
        }
    };
    state.regions.insert((window, kind), new);
    drop(state);
    reshaped(ctx, window, kind);
    None
}

/// Invert takes the source within the window's bounds.
fn rects_or(rects: &[Rect], whole: Rect) -> Vec<Rect> {
    intersect(rects, &[whole])
}

/// The set bits of a bitmap drawn as `ops` (`w` x `h`) as rectangles: runs
/// along each row, a run joined to the one above when they match. A bit is
/// set where pixel 1 was drawn (the low bit of what is there).
fn mask_rects(w: u16, h: u16, ops: &[crate::draw::Op]) -> Vec<Rect> {
    let bgra = crate::draw::raster(w as u32, h as u32, None, ops);
    let set = |x: usize, y: usize| {
        let at = (y * w as usize + x) * 4;
        bgra[at + 3] != 0 && bgra[at] & 1 != 0
    };
    let mut rects: Vec<Rect> = Vec::new();
    // Rectangles still growing down: index into `rects`, by their run.
    let mut open: Vec<(u16, u16, usize)> = Vec::new();
    for y in 0..h as usize {
        let mut runs = Vec::new();
        let mut x = 0;
        while x < w as usize {
            if !set(x, y) {
                x += 1;
                continue;
            }
            let start = x;
            while x < w as usize && set(x, y) {
                x += 1;
            }
            runs.push((start as u16, (x - start) as u16));
        }
        let mut next = Vec::new();
        for (x0, len) in runs {
            match open.iter().find(|o| (o.0, o.1) == (x0, len)) {
                Some(&(_, _, i)) => {
                    rects[i].3 += 1;
                    next.push((x0, len, i));
                }
                None => {
                    rects.push((x0 as i16, y as i16, len, 1));
                    next.push((x0, len, rects.len() - 1));
                }
            }
        }
        open = next;
    }
    rects
}

fn moved(rects: &[Rect], dx: i16, dy: i16) -> Vec<Rect> {
    rects
        .iter()
        .map(|&(x, y, w, h)| (x.saturating_add(dx), y.saturating_add(dy), w, h))
        .collect()
}

fn edges(r: Rect) -> (i32, i32, i32, i32) {
    let (x, y) = (r.0 as i32, r.1 as i32);
    (x, y, x + r.2 as i32, y + r.3 as i32)
}

fn rect(x0: i32, y0: i32, x1: i32, y1: i32) -> Option<Rect> {
    (x1 > x0 && y1 > y0).then(|| {
        (
            x0 as i16,
            y0 as i16,
            (x1 - x0).min(u16::MAX as i32) as u16,
            (y1 - y0).min(u16::MAX as i32) as u16,
        )
    })
}

fn intersect(a: &[Rect], b: &[Rect]) -> Vec<Rect> {
    let mut out = Vec::new();
    for &ra in a {
        let (ax0, ay0, ax1, ay1) = edges(ra);
        for &rb in b {
            let (bx0, by0, bx1, by1) = edges(rb);
            out.extend(rect(ax0.max(bx0), ay0.max(by0), ax1.min(bx1), ay1.min(by1)));
        }
    }
    out
}

/// `a` without `b`: each rectangle of `a` cut into what lies outside each
/// one of `b`.
fn subtract(a: &[Rect], b: &[Rect]) -> Vec<Rect> {
    let mut left = a.to_vec();
    for &cut in b {
        let (cx0, cy0, cx1, cy1) = edges(cut);
        left = left
            .into_iter()
            .flat_map(|piece| {
                let (x0, y0, x1, y1) = edges(piece);
                if cx0 >= x1 || cx1 <= x0 || cy0 >= y1 || cy1 <= y0 {
                    return vec![piece];
                }
                let (my0, my1) = (y0.max(cy0), y1.min(cy1));
                [
                    rect(x0, y0, x1, my0),
                    rect(x0, my1, x1, y1),
                    rect(x0, my0, x0.max(cx0).min(x1), my1),
                    rect(x1.min(cx1).max(x0), my0, x1, my1),
                ]
                .into_iter()
                .flatten()
                .collect()
            })
            .collect();
    }
    left
}

fn extents(rects: &[Rect]) -> Rect {
    let mut it = rects.iter().map(|&r| edges(r));
    let Some(first) = it.next() else {
        return (0, 0, 0, 0);
    };
    let (x0, y0, x1, y1) = it.fold(first, |(a, b, c, d), (e, f, g, h)| {
        (a.min(e), b.min(f), c.max(g), d.max(h))
    });
    rect(x0, y0, x1, y1).unwrap_or((0, 0, 0, 0))
}

/// Whether `(x, y)` (relative to the window) is in `rects`.
#[cfg(test)]
fn contains(rects: &[Rect], x: i32, y: i32) -> bool {
    rects.iter().any(|&r| {
        let (x0, y0, x1, y1) = edges(r);
        x >= x0 && x < x1 && y >= y0 && y < y1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtract_cuts_a_hole() {
        let left = subtract(&[(0, 0, 10, 10)], &[(2, 2, 6, 6)]);
        let area: u32 = left.iter().map(|r| r.2 as u32 * r.3 as u32).sum();
        assert_eq!(area, 100 - 36);
        assert!(!contains(&left, 4, 4));
        assert!(contains(&left, 0, 0));
        assert!(contains(&left, 9, 9));
    }

    #[test]
    fn a_mask_drawn_with_pixel_1_is_its_set_bits() {
        use crate::draw::Op;
        // A 4x3 bitmap cleared (pixel 0), a 2x2 square of pixel 1 in it.
        let ops = [
            Op::Fill {
                x: 0,
                y: 0,
                w: 4,
                h: 3,
                color: 0xff00_0000,
            },
            Op::Fill {
                x: 1,
                y: 1,
                w: 2,
                h: 2,
                color: 0xff00_0001,
            },
        ];
        assert_eq!(mask_rects(4, 3, &ops), vec![(1, 1, 2, 2)]);
    }

    #[test]
    fn intersect_and_extents() {
        let both = intersect(&[(0, 0, 10, 10)], &[(5, 5, 10, 10)]);
        assert_eq!(both, vec![(5, 5, 5, 5)]);
        assert_eq!(extents(&[(0, 0, 2, 2), (5, 5, 1, 1)]), (0, 0, 6, 6));
    }
}
