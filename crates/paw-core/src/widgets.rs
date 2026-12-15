//! Widgets: dockapps the shell shows on the desktop (see `docs/WIDGETS.md`).
//! What is kept of each, as `[[widget]]` in `config.toml`: how to
//! start it again, which display it is on and where; and how they are laid
//! out there: stacked on the rails (left, right, top) or anywhere, kept in
//! proportion to the screen.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The grid: sizes are whole numbers of cells.
pub const CELL: f32 = 64.;
/// From the screen's edges and the menu bar.
pub const MARGIN: f32 = 16.;
/// Between widgets on a rail.
pub const GAP: f32 = 12.;
/// How near a rail a widget must be let go to join it.
pub const SNAP: f32 = 56.;
/// One place on a rail: a cell and the gap after it. Places left empty
/// before a widget are this long.
pub const SLOT: f32 = CELL + GAP;

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    Left,
    Right,
    Top,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "on", rename_all = "lowercase")]
pub enum Place {
    /// On a rail, `index`-th from its start (top, or left for the top
    /// rail).
    Rail {
        edge: Edge,
        index: u32,
        /// Places left empty before it (after the one before it, or the
        /// rail's start; beside one, after that one).
        #[serde(default, skip_serializing_if = "is_zero")]
        skip: u32,
        /// In a row with the one before it, further from the edge (on the
        /// top rail: under it), not after it along the rail.
        #[serde(default, skip_serializing_if = "is_false")]
        beside: bool,
    },
    /// Anywhere else: its centre, as fractions of the screen's area (below
    /// the menu bar).
    Free { x: f32, y: f32 },
    /// In the dock: where, its entry among the dock's (`[[dock.pinned]]`
    /// with `widget` = its id) says.
    Dock,
}

impl Place {
    pub fn in_dock(&self) -> bool {
        matches!(self, Place::Dock)
    }
}

/// New widgets go last on the left rail.
impl Default for Place {
    fn default() -> Self {
        Place::Rail {
            edge: Edge::Left,
            index: u32::MAX,
            skip: 0,
            beside: false,
        }
    }
}

/// A widget the shell keeps.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Widget {
    /// Ours, so that two copies of one program stay apart.
    pub id: String,
    /// WM_CLASS: how its window is known again.
    pub instance: String,
    pub class: String,
    /// How to start it (WM_COMMAND); empty: started by someone else.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// The display it is on (platform id); none: the main one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    #[serde(default)]
    pub place: Place,
    /// Widgets that redraw at any size: theirs, in cells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cells: Option<[u8; 2]>,
    /// The others: how many times their picture is enlarged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom: Option<u8>,
    /// Their picture's own size when last seen: room is kept for it while
    /// it starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<[u32; 2]>,
    /// Started with the shell.
    #[serde(default = "yes")]
    pub autostart: bool,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WidgetsFile {
    #[serde(default, rename = "widget")]
    pub widgets: Vec<Widget>,
}

impl WidgetsFile {
    /// Where widgets were kept before they went into `config.toml`.
    fn old_path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("PawShell").join("widgets.toml"))
    }

    /// The widgets kept, and whether none ever were (the first run: no
    /// `widget` in `config.toml`).
    pub fn load() -> (WidgetsFile, bool) {
        let config = crate::config::Config::load().unwrap_or_else(|err| {
            log::error!("{err:#}; no widgets");
            crate::config::Config::default()
        });
        if let Some(widgets) = config.widgets {
            return (WidgetsFile { widgets }, false);
        }
        // Kept in a file of their own by earlier versions: taken over.
        let old = Self::old_path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| toml::from_str::<WidgetsFile>(&text).ok());
        match old {
            Some(file) => {
                if let Err(err) = file.save() {
                    log::error!("widgets: {err:#}");
                }
                (file, false)
            }
            None => (WidgetsFile::default(), true),
        }
    }

    /// Into `config.toml` as it is now (it may have been edited).
    pub fn save(&self) -> anyhow::Result<()> {
        let mut config = crate::config::Config::load()?;
        config.widgets = Some(self.widgets.clone());
        config.save()?;
        if let Some(old) = Self::old_path().filter(|p| p.exists()) {
            let _ = std::fs::rename(&old, old.with_extension("toml.old"));
        }
        Ok(())
    }

    /// The places of the widgets on `display`, and where `who` is among
    /// them.
    fn on_display(&self, who: usize) -> (Vec<usize>, Vec<Place>, usize) {
        let display = &self.widgets[who].display;
        let ids: Vec<usize> = (0..self.widgets.len())
            .filter(|&i| &self.widgets[i].display == display)
            .collect();
        let places = ids.iter().map(|&i| self.widgets[i].place).collect();
        let at = ids.iter().position(|&i| i == who).unwrap_or(0);
        (ids, places, at)
    }

    fn set_places(&mut self, ids: &[usize], places: &[Place]) {
        for (&i, &place) in ids.iter().zip(places) {
            self.widgets[i].place = place;
        }
    }

    /// Widget `who` (`size` big) leaves its rail, if it is on one: the
    /// widgets after it stay where they are.
    pub fn lift(&mut self, who: usize, size: (f32, f32)) {
        let (ids, mut places, at) = self.on_display(who);
        lift_from_rail(&mut places, at, size);
        self.set_places(&ids, &places);
    }

    /// Puts widget `who` (`size` big, its display set) on a rail at
    /// `place` (see `insert_on_rail`), and numbers each rail again.
    pub fn put_on_rail(&mut self, who: usize, place: Place, size: (f32, f32)) {
        let (ids, mut places, at) = self.on_display(who);
        insert_on_rail(&mut places, at, place, size);
        self.set_places(&ids, &places);
        self.renumber();
    }

    /// Each rail's widgets numbered 0, 1, 2... in their order, per display.
    pub fn renumber(&mut self) {
        let mut rails: Vec<(Option<String>, Edge)> = Vec::new();
        for w in &self.widgets {
            if let Place::Rail { edge, .. } = w.place
                && !rails.contains(&(w.display.clone(), edge))
            {
                rails.push((w.display.clone(), edge));
            }
        }
        for (display, edge) in rails {
            let mut on: Vec<usize> = (0..self.widgets.len())
                .filter(|&i| {
                    let w = &self.widgets[i];
                    w.display == display
                        && matches!(w.place, Place::Rail { edge: e, .. } if e == edge)
                })
                .collect();
            on.sort_by_key(|&i| match self.widgets[i].place {
                Place::Rail { index, .. } => (index, i),
                _ => (u32::MAX, i),
            });
            for (n, i) in on.into_iter().enumerate() {
                if let Place::Rail { index, .. } = &mut self.widgets[i].place {
                    *index = n as u32;
                }
            }
        }
    }
}

/// A widget that comes with PawShell: `paw-widgets <name>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltIn {
    pub name: &'static str,
    pub title: &'static str,
    pub about: &'static str,
    /// Its WM_CLASS (instance, class), to know it again.
    pub instance: &'static str,
    pub class: &'static str,
    /// Old-school: a picture of its own (64×64), not resized.
    pub classic: bool,
}

pub const BUILT_IN: &[BuiltIn] = &[
    BuiltIn {
        name: "clock",
        title: "Clock",
        about: "The time on a dial",
        instance: "clock",
        class: "PawClock",
        classic: false,
    },
    BuiltIn {
        name: "calendar",
        title: "Calendar",
        about: "This month, today marked",
        instance: "calendar",
        class: "PawCalendar",
        classic: false,
    },
    BuiltIn {
        name: "system",
        title: "System",
        about: "Processor and memory in use",
        instance: "system",
        class: "PawSystem",
        classic: false,
    },
    BuiltIn {
        name: "lcdclock",
        title: "LCD Clock",
        about: "The time and date, old-school",
        instance: "lcdclock",
        class: "DockApp",
        classic: true,
    },
    BuiltIn {
        name: "load",
        title: "Load Monitor",
        about: "Processor history and memory, old-school",
        instance: "load",
        class: "DockApp",
        classic: true,
    },
];

/// Put on the left rail the first time the shell runs.
pub const FIRST_RUN: [&str; 2] = ["clock", "calendar"];

impl BuiltIn {
    pub fn named(name: &str) -> Option<&'static BuiltIn> {
        BUILT_IN.iter().find(|b| b.name == name)
    }
}

/// A rectangle, in the desktop window's logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2., self.y + self.h / 2.)
    }
}

/// Where widgets go: each at its place, of its size, in `area` (the
/// screen below the menu bar). Rails stack in their order; free widgets
/// keep their proportions and stay inside.
pub fn layout(area: Rect, items: &[(Place, (f32, f32))]) -> Vec<Rect> {
    let mut out = vec![Rect::default(); items.len()];
    for edge in [Edge::Left, Edge::Right, Edge::Top] {
        let mut on: Vec<usize> = (0..items.len())
            .filter(|&i| matches!(items[i].0, Place::Rail { edge: e, .. } if e == edge))
            .collect();
        on.sort_by_key(|&i| match items[i].0 {
            Place::Rail { index, .. } => (index, i),
            _ => (u32::MAX, i),
        });
        let skip = |i: usize| match items[i].0 {
            Place::Rail { skip, .. } => skip as f32 * SLOT,
            _ => 0.,
        };
        // Lines along the rail, each a row of widgets side by side.
        let mut lines: Vec<Vec<usize>> = Vec::new();
        for i in on {
            match lines.last_mut() {
                Some(line) if matches!(items[i].0, Place::Rail { beside: true, .. }) => {
                    line.push(i)
                }
                _ => lines.push(vec![i]),
            }
        }
        // Along the rail, and away from the edge.
        let along_of = |i: usize| {
            let (w, h) = items[i].1;
            if edge == Edge::Top { w } else { h }
        };
        let across_of = |i: usize| {
            let (w, h) = items[i].1;
            if edge == Edge::Top { h } else { w }
        };
        let line_len = |line: &[usize]| line.iter().map(|&i| along_of(i)).fold(0., f32::max);
        let along: f32 = lines
            .iter()
            .map(|line| skip(line[0]) + line_len(line) + GAP)
            .sum::<f32>()
            - GAP;
        let mut at = match edge {
            Edge::Top => area.x + ((area.w - along) / 2.).max(MARGIN),
            _ => area.y + MARGIN,
        };
        for line in &lines {
            at += skip(line[0]);
            let mut across = 0.;
            for (k, &i) in line.iter().enumerate() {
                if k > 0 {
                    across += skip(i);
                }
                let (w, h) = items[i].1;
                out[i] = match edge {
                    Edge::Left => Rect {
                        x: area.x + MARGIN + across,
                        y: at,
                        w,
                        h,
                    },
                    Edge::Right => Rect {
                        x: area.x + area.w - MARGIN - across - w,
                        y: at,
                        w,
                        h,
                    },
                    Edge::Top => Rect {
                        x: at,
                        y: area.y + MARGIN + across,
                        w,
                        h,
                    },
                };
                across += across_of(i) + GAP;
            }
            at += line_len(line) + GAP;
        }
    }
    for (i, (place, (w, h))) in items.iter().enumerate() {
        if let Place::Free { x, y } = *place {
            let cx = area.x + x * area.w;
            let cy = area.y + y * area.h;
            out[i] = Rect {
                x: clamp(cx - w / 2., area.x + MARGIN, area.x + area.w - MARGIN - w),
                y: clamp(cy - h / 2., area.y + MARGIN, area.y + area.h - MARGIN - h),
                w: *w,
                h: *h,
            };
        }
    }
    out
}

/// `v` within `lo..=hi`; `lo` when there is no room.
fn clamp(v: f32, lo: f32, hi: f32) -> f32 {
    v.min(hi).max(lo)
}

/// Where a widget let go at `at` lands: on the nearest rail it is close
/// to, before the first widget there whose middle is past its own; else
/// free, where it is. `others` are the widgets on the screen besides it,
/// with where they are now.
pub fn drop_place(area: Rect, at: Rect, others: &[(Place, Rect)]) -> Place {
    let (cx, cy) = at.center();
    // Let go next to one on a rail, on its side away from the edge (under
    // one on the top rail): in a row with it, also in a corner, near
    // another edge.
    let beside = others
        .iter()
        .filter_map(|(place, r)| {
            let Place::Rail { edge, index, .. } = *place else {
                return None;
            };
            // How far from its far side, and whether level with it (side
            // by side over half the smaller one).
            let overlap = |a0: f32, a1: f32, b0: f32, b1: f32| {
                a1.min(b1) - a0.max(b0) > (a1 - a0).min(b1 - b0) / 2.
            };
            let (gap, level) = match edge {
                Edge::Left => (
                    at.x - (r.x + r.w),
                    overlap(at.y, at.y + at.h, r.y, r.y + r.h),
                ),
                Edge::Right => (
                    r.x - (at.x + at.w),
                    overlap(at.y, at.y + at.h, r.y, r.y + r.h),
                ),
                Edge::Top => (
                    at.y - (r.y + r.h),
                    overlap(at.x, at.x + at.w, r.x, r.x + r.w),
                ),
            };
            let half = if edge == Edge::Top { at.h } else { at.w } / 2.;
            (level && gap > -half && gap < SNAP).then_some((gap.abs(), edge, index))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0));
    if let Some((_, edge, index)) = beside {
        return Place::Rail {
            edge,
            index: index.saturating_add(1),
            skip: 0,
            beside: true,
        };
    }
    let near = [
        (Edge::Left, at.x - (area.x + MARGIN)),
        (Edge::Right, (area.x + area.w - MARGIN) - (at.x + at.w)),
        (Edge::Top, at.y - (area.y + MARGIN)),
    ]
    .into_iter()
    .filter(|(_, d)| *d < SNAP)
    .min_by(|a, b| a.1.total_cmp(&b.1));
    if let Some((edge, _)) = near {
        // The lines along the rail: the first one's index, their middle
        // and end along it.
        let along = |r: &Rect| {
            if edge == Edge::Top {
                (r.x, r.x + r.w)
            } else {
                (r.y, r.y + r.h)
            }
        };
        let mut on: Vec<(u32, bool, f32, f32)> = others
            .iter()
            .filter_map(|(place, r)| match place {
                Place::Rail {
                    edge: e,
                    index,
                    beside,
                    ..
                } if *e == edge => {
                    let (start, end) = along(r);
                    Some((*index, *beside, start, end))
                }
                _ => None,
            })
            .collect();
        on.sort_by_key(|a| a.0);
        let mut lines: Vec<(u32, f32, f32)> = Vec::new();
        for (index, beside, start, end) in on {
            match lines.last_mut() {
                Some(line) if beside => {
                    line.1 = line.1.min(start);
                    line.2 = line.2.max(end);
                }
                _ => lines.push((index, start, end)),
            }
        }
        let middle = |l: &(u32, f32, f32)| (l.1 + l.2) / 2.;
        let mine = if edge == Edge::Top { cx } else { cy };
        let index = lines
            .iter()
            .find(|l| middle(l) > mine)
            .map_or(u32::MAX, |l| l.0);
        // Let go further along than the line before it ends: the places in
        // between stay empty. (The top rail is centred: no empty places.)
        let skip = if edge == Edge::Top {
            0
        } else {
            let start = lines
                .iter()
                .rfind(|l| middle(l) <= mine)
                .map_or(area.y + MARGIN, |l| l.2 + GAP);
            ((at.y - start) / SLOT).round().max(0.) as u32
        };
        return Place::Rail {
            edge,
            index,
            skip,
            beside: false,
        };
    }

    Place::Free {
        x: ((cx - area.x) / area.w.max(1.)).clamp(0., 1.),
        y: ((cy - area.y) / area.h.max(1.)).clamp(0., 1.),
    }
}

/// How many places a widget `size` big takes on a rail along `edge`.
pub fn taken(edge: Edge, (w, h): (f32, f32)) -> u32 {
    let len = if edge == Edge::Top { w } else { h };
    ((len + GAP) / SLOT).round().max(1.) as u32
}

/// How many places it takes in a row, away from the edge.
fn taken_across(edge: Edge, (w, h): (f32, f32)) -> u32 {
    taken(edge, (h, w))
}

/// The widget after the `from`-th on `edge` among `places`, but `who`.
fn next_on_rail(places: &[Place], who: usize, edge: Edge, from: u32) -> Option<usize> {
    (0..places.len())
        .filter(|&i| i != who)
        .filter_map(|i| match places[i] {
            Place::Rail { edge: e, index, .. } if e == edge && index >= from => Some((index, i)),
            _ => None,
        })
        .min()
        .map(|(_, i)| i)
}

/// `who` (`size` big) leaves its rail: the one after it stays where it
/// is, the places `who` took left empty before it; in a row, the rest of
/// the row closes up.
pub fn lift_from_rail(places: &mut [Place], who: usize, size: (f32, f32)) {
    let Place::Rail {
        edge,
        index,
        skip,
        beside,
    } = places[who]
    else {
        return;
    };
    let Some(next) = next_on_rail(places, who, edge, index) else {
        return;
    };
    if let Place::Rail {
        skip: s, beside: b, ..
    } = &mut places[next]
    {
        match (beside, *b) {
            // The row's first goes: the next in the row starts it.
            (false, true) => {
                *b = false;
                *s = skip;
            }
            (false, false) => *s = s.saturating_add(skip + taken(edge, size)),
            (true, true) => *s = s.saturating_add(skip + taken_across(edge, size)),
            (true, false) => {}
        }
    }
}

/// `who` (`size` big) goes to `place`; on a rail, before the one at its
/// index there (or last): the one after it stays where it is while there
/// are empty places before it to take, else it moves along.
pub fn insert_on_rail(places: &mut [Place], who: usize, place: Place, size: (f32, f32)) {
    let Place::Rail {
        edge,
        index,
        skip,
        beside,
    } = place
    else {
        places[who] = place;
        return;
    };
    if let Some(next) = next_on_rail(places, who, edge, index)
        && let Place::Rail {
            skip: s, beside: b, ..
        } = &mut places[next]
        && *b == beside
    {
        let took = if beside {
            taken_across(edge, size)
        } else {
            taken(edge, size)
        };
        *s = s.saturating_sub(skip + took);
    }
    for (i, p) in places.iter_mut().enumerate() {
        if let Place::Rail {
            edge: e, index: n, ..
        } = p
            && *e == edge
            && i != who
            && *n >= index
        {
            *n = n.saturating_add(1);
        }
    }
    places[who] = place;
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 0.,
        y: 30.,
        w: 1000.,
        h: 700.,
    };

    fn rail(edge: Edge, index: u32) -> Place {
        Place::Rail {
            edge,
            index,
            skip: 0,
            beside: false,
        }
    }

    /// Places left empty on a rail: kept, taken by a widget put there, and
    /// left again by one taken away, the others staying where they are.
    #[test]
    fn empty_places_on_a_rail() {
        let skip = |index, skip| Place::Rail {
            edge: Edge::Left,
            index,
            skip,
            beside: false,
        };
        let cell = (64., 64.);
        let ys = |places: &[Place]| -> Vec<f32> {
            let items: Vec<_> = places.iter().map(|&p| (p, cell)).collect();
            layout(AREA, &items).iter().map(|r| r.y).collect()
        };
        let top = AREA.y + MARGIN;
        // The second one three places down.
        let mut places = vec![skip(0, 0), skip(1, 2)];
        assert_eq!(ys(&places), [top, top + 3. * SLOT]);
        // Let go in the second empty place: it stays there, the other too.
        let others: Vec<_> = places
            .iter()
            .copied()
            .zip(layout(
                AREA,
                &places.iter().map(|&p| (p, cell)).collect::<Vec<_>>(),
            ))
            .collect();
        let at = Rect {
            x: AREA.x + MARGIN,
            y: top + 2. * SLOT + 10.,
            w: 64.,
            h: 64.,
        };
        let place = drop_place(AREA, at, &others);
        assert_eq!(place, skip(1, 1));
        places.push(Place::Free { x: 0.5, y: 0.5 });
        insert_on_rail(&mut places, 2, place, cell);
        assert_eq!(ys(&places)[..2], [top, top + 3. * SLOT]);
        assert_eq!(ys(&places)[2], top + 2. * SLOT);
        // Taken away again: the last one stays.
        lift_from_rail(&mut places, 2, cell);
        places[2] = Place::Free { x: 0.5, y: 0.5 };
        assert_eq!(ys(&places)[..2], [top, top + 3. * SLOT]);
        // Put right after the first: the rest moves along when there is no
        // room left.
        insert_on_rail(&mut places, 2, skip(1, 0), (64., 200.));
        let items: Vec<_> = places
            .iter()
            .zip([cell, cell, (64., 200.)])
            .map(|(&p, size)| (p, size))
            .collect();
        let rects = layout(AREA, &items);
        assert_eq!(rects[2].y, top + SLOT);
        assert!(rects[1].y >= top + SLOT + 200. + GAP);
    }

    /// Beside one on a rail: a row, away from the edge; the next line
    /// under the row's tallest.
    #[test]
    fn rows_on_a_rail() {
        let on = |edge, index, beside| Place::Rail {
            edge,
            index,
            skip: 0,
            beside,
        };
        let (cell, big) = ((64., 64.), (128., 128.));
        let left = AREA.x + MARGIN;
        let top = AREA.y + MARGIN;
        let mut places = vec![on(Edge::Left, 0, false), on(Edge::Left, 1, false)];
        let sizes = [cell, cell, big];
        let rects = |places: &[Place]| {
            let items: Vec<_> = places.iter().copied().zip(sizes).collect();
            layout(AREA, &items)
        };
        let others: Vec<_> = places.iter().copied().zip(rects(&places)).collect();
        // Let go just right of the first: beside it.
        let at = Rect {
            x: left + 64. + 20.,
            y: top + 10.,
            w: 128.,
            h: 128.,
        };
        let place = drop_place(AREA, at, &others);
        assert_eq!(place, on(Edge::Left, 1, true));
        places.push(Place::Free { x: 0.5, y: 0.5 });
        insert_on_rail(&mut places, 2, place, big);
        let r = rects(&places);
        assert_eq!((r[2].x, r[2].y), (left + 64. + GAP, top));
        // The next line goes under the row's tallest.
        assert_eq!((r[1].x, r[1].y), (left, top + 128. + GAP));
        // The row's first taken away: the one beside it starts the row.
        lift_from_rail(&mut places, 0, cell);
        places[0] = Place::Free { x: 0.5, y: 0.5 };
        let r = rects(&places);
        assert_eq!((r[2].x, r[2].y), (left, top));
        // Beside one on the right rail: further left; on the top rail: under.
        let right = vec![
            (on(Edge::Right, 0, false), cell),
            (on(Edge::Right, 1, true), cell),
        ];
        let r = layout(AREA, &right);
        assert_eq!(r[1].x, r[0].x - GAP - 64.);
        let row = vec![
            (on(Edge::Top, 0, false), cell),
            (on(Edge::Top, 1, true), cell),
        ];
        let r = layout(AREA, &row);
        assert_eq!((r[1].x, r[1].y), (r[0].x, r[0].y + 64. + GAP));
    }

    #[test]
    fn rails_stack_in_order() {
        let items = [
            (rail(Edge::Right, 1), (64., 64.)),
            (rail(Edge::Right, 0), (128., 128.)),
            (rail(Edge::Left, 0), (64., 64.)),
            (rail(Edge::Top, 0), (128., 64.)),
            (rail(Edge::Top, 1), (64., 64.)),
        ];
        let r = layout(AREA, &items);
        assert_eq!(
            r[1],
            Rect {
                x: 1000. - 16. - 128.,
                y: 46.,
                w: 128.,
                h: 128.
            }
        );
        assert_eq!(
            r[0],
            Rect {
                x: 1000. - 16. - 64.,
                y: 46. + 128. + 12.,
                w: 64.,
                h: 64.
            }
        );
        assert_eq!((r[2].x, r[2].y), (16., 46.));
        // The top rail is centred: 128 + 12 + 64 = 204 wide.
        assert_eq!((r[3].x, r[3].y), (398., 46.));
        assert_eq!(r[4].x, 398. + 128. + 12.);
    }

    #[test]
    fn free_keeps_proportions_and_stays_inside() {
        let at = |w: f32, h: f32, place| {
            layout(
                Rect {
                    x: 0.,
                    y: 30.,
                    w,
                    h,
                },
                &[(place, (64., 64.))],
            )[0]
        };
        let middle = Place::Free { x: 0.5, y: 0.5 };
        assert_eq!(at(1000., 700., middle).center(), (500., 380.));
        assert_eq!(at(2000., 1400., middle).center(), (1000., 730.));
        let corner = Place::Free { x: 1., y: 1. };
        assert_eq!(
            at(1000., 700., corner),
            Rect {
                x: 920.,
                y: 650.,
                w: 64.,
                h: 64.
            }
        );
    }

    #[test]
    fn drops_snap_to_the_nearest_rail() {
        let others = [
            (
                rail(Edge::Right, 0),
                Rect {
                    x: 920.,
                    y: 46.,
                    w: 64.,
                    h: 64.,
                },
            ),
            (
                rail(Edge::Right, 1),
                Rect {
                    x: 920.,
                    y: 122.,
                    w: 64.,
                    h: 64.,
                },
            ),
        ];
        let near_right = Rect {
            x: 900.,
            y: 100.,
            w: 64.,
            h: 64.,
        };
        assert_eq!(drop_place(AREA, near_right, &others), rail(Edge::Right, 1));
        let below = Rect {
            x: 900.,
            y: 400.,
            w: 64.,
            h: 64.,
        };
        // Lower down: the places between it and the last one stay empty
        // ((400 - (186 + 12)) / 76 ≈ 3).
        assert_eq!(
            drop_place(AREA, below, &others),
            Place::Rail {
                edge: Edge::Right,
                index: u32::MAX,
                skip: 3,
                beside: false,
            }
        );
        let left = Rect {
            x: 20.,
            y: 300.,
            w: 64.,
            h: 64.,
        };
        // An empty rail: as far down as it was let go ((300 - 46) / 76 ≈ 3).
        assert_eq!(
            drop_place(AREA, left, &others),
            Place::Rail {
                edge: Edge::Left,
                index: u32::MAX,
                skip: 3,
                beside: false,
            }
        );
        let top = Rect {
            x: 400.,
            y: 50.,
            w: 64.,
            h: 64.,
        };
        assert_eq!(drop_place(AREA, top, &others), rail(Edge::Top, u32::MAX));
        let free = Rect {
            x: 468.,
            y: 348.,
            w: 64.,
            h: 64.,
        };
        assert_eq!(
            drop_place(AREA, free, &others),
            Place::Free { x: 0.5, y: 0.5 }
        );
    }

    #[test]
    fn rails_are_renumbered() {
        let widget = |id: &str, place| Widget {
            id: id.into(),
            instance: id.into(),
            class: id.into(),
            command: Vec::new(),
            display: None,
            place,
            cells: None,
            zoom: None,
            seen: None,
            autostart: true,
        };
        let mut file = WidgetsFile {
            widgets: vec![
                widget("a", rail(Edge::Right, 0)),
                widget("b", rail(Edge::Right, 1)),
                widget("c", Place::Free { x: 0.5, y: 0.5 }),
                widget("d", Place::default()),
            ],
        };
        file.renumber();
        assert_eq!(file.widgets[3].place, rail(Edge::Left, 0));
        file.widgets[0].place = Place::Dock;
        file.renumber();
        assert_eq!(file.widgets[0].place, Place::Dock);
        file.widgets[3].place = rail(Edge::Left, 0);
        file.widgets[0].place = rail(Edge::Right, 0);
        file.renumber();
        file.widgets[3].place = rail(Edge::Right, 9);
        file.renumber();
        assert_eq!(file.widgets[3].place, rail(Edge::Right, 2));
        file.put_on_rail(2, rail(Edge::Right, 1), (64., 64.));
        let order: Vec<_> = file.widgets.iter().map(|w| w.place).collect();
        assert_eq!(
            order,
            [
                rail(Edge::Right, 0),
                rail(Edge::Right, 2),
                rail(Edge::Right, 1),
                rail(Edge::Right, 3)
            ]
        );
        let text = toml::to_string_pretty(&file).unwrap();
        assert_eq!(toml::from_str::<WidgetsFile>(&text).unwrap(), file);
    }

    /// In `config.toml`: widgets as `[[widget]]`, one in the dock as an
    /// entry of the dock's that says it is a widget.
    #[test]
    fn kept_in_the_config() {
        let mut config = crate::config::Config {
            widgets: Some(vec![Widget {
                id: "w1".into(),
                instance: "clock".into(),
                class: "PawClock".into(),
                command: vec!["paw-widgets".into(), "clock".into()],
                display: None,
                place: Place::Dock,
                cells: Some([2, 2]),
                zoom: None,
                seen: None,
                autostart: true,
            }]),
            ..Default::default()
        };
        config.dock.pinned.push(crate::config::PinnedApp {
            name: "Clock".into(),
            command: "paw-widgets".into(),
            args: vec!["clock".into()],
            app_id: None,
            icon: None,
            widget: Some("w1".into()),
        });
        let text = toml::to_string_pretty(&config).unwrap();
        assert!(text.contains("[[widget]]"), "{text}");
        let back: crate::config::Config = toml::from_str(&text).unwrap();
        assert_eq!(back.widgets, config.widgets);
        assert_eq!(
            back.dock.pinned.last().unwrap().widget.as_deref(),
            Some("w1")
        );
        // No widgets ever: nothing written, read back as none.
        let none = toml::to_string_pretty(&crate::config::Config::default()).unwrap();
        assert!(
            toml::from_str::<crate::config::Config>(&none)
                .unwrap()
                .widgets
                .is_none()
        );
    }
}
