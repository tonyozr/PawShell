//! All windows side by side over the desktop, and the virtual desktops in
//! a panel that comes down from the top, each as it looks. A window or a
//! desktop is chosen with a click; the desktop then opens out of the
//! panel. Desktops are added and removed there too, and windows dragged
//! from one to another. Minimized windows are shown as the others, and
//! stay minimized. Drawn here, from the windows' pictures: under PawShell
//! there is no Task View (it is Explorer's), and other platforms have each
//! their own or none.
//!
//! There is one on each monitor, with the windows and the desktops there;
//! they come and go together.
//!
//! Its window covers the screen meanwhile, so what the platform does to
//! change desktops is not seen.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use anyhow::Result;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, EventMask, GrabMode, Pixmap, Rectangle, Window,
};

use crate::album::Album;
use crate::corners::{Area, holder};
use crate::x::{Desks, Shot, Surface, Theme, X, rect, text_on, within};

/// Where the desktop has no picture.
const BARE: u32 = 0xff1e_2126;
/// Over the desktop: windows stand out from it.
const VEIL: u32 = 0x4800_0000;
const PANEL: u32 = 0xb81a_1c21;
const TEXT: u32 = 0xfff2_f3f5;
const PLATE: u32 = 0xff2c_2e34;
const EDGE: u32 = 0xff5a_5e68;
const GAP: i32 = 36;
/// Under each window, for its title.
const TITLE: i32 = 30;
/// In the panel: around the desktops, and their names' line.
const MARGIN: i32 = 14;
const NAME: i32 = 26;
/// The place for a new desktop is this wide.
const ADD: i32 = 56;

/// Windows go to their places and back.
const MOVE: Duration = Duration::from_millis(220);
/// A desktop opens out of the panel.
const GROW: Duration = Duration::from_millis(320);
/// The longest it waits for the platform to change desktops.
const LATE: Duration = Duration::from_millis(1500);
/// The longest a desktop takes to be added or removed.
const CHANGE: Duration = Duration::from_millis(4000);
/// After that the platform may still move windows and the keyboard.
const SETTLE: Duration = Duration::from_millis(450);

/// A press becomes a drag this far from where it was.
const DRAG: i32 = 6;
/// A dragged window gets as small as in the panel on this way to it.
const NEAR: i32 = 160;
/// A button is let go of elsewhere: a drag without it is over by then.
const LOST: Duration = Duration::from_millis(250);

struct Entry {
    window: Window,
    title: String,
    /// Fitted when first drawn.
    shown: Option<(String, i32)>,
    /// Where it is on the screen.
    at: Area,
    /// Where it is here.
    place: Area,
    /// Its virtual desktop; none for all of them.
    desktop: Option<usize>,
    /// Not on the screen: a stage manager may have put it away.
    minimized: bool,
    shot: Option<Shot>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Choice {
    Window(Window),
    /// By its number among those of all monitors.
    Desktop(usize),
    Nothing,
}

#[derive(Clone, Copy)]
enum Phase {
    Opening(Instant),
    Open,
    Closing(Instant),
    /// To another desktop.
    Growing(Instant, usize),
}

/// A desktop is being added or removed. The platform may go to others for
/// that: until it is done what it tells is not shown.
struct Change {
    since: Instant,
    /// How many there will be, and the one shown if that is known.
    count: usize,
    current: Option<usize>,
    /// It is so, since then.
    done: Option<Instant>,
    /// For the new desktop.
    window: Option<Window>,
}

/// A window under the pointer with the button down.
#[derive(Clone, Copy)]
struct Drag {
    window: Window,
    /// Where it was pressed, and the pointer now.
    from: (i32, i32),
    at: (i32, i32),
    /// Which part of the window is held, of its width and height.
    held: (f32, f32),
    /// Its size away from the panel, and in it.
    large: (i32, i32),
    small: (i32, i32),
    /// Far enough to be one.
    going: bool,
    /// Seen last with the button down.
    down: Instant,
}

/// A window dragged here from the overview of another monitor, drawn here
/// too as far as it is over this one.
struct Guest {
    /// As [`Overview::drag`], seen from here.
    drag: Drag,
    shot: Option<Shot>,
}

/// A window let go of over another monitor than its own.
pub struct Handed {
    entry: Entry,
    drag: Drag,
    /// The monitor it leaves.
    from: Area,
}

/// Windows on the way to other places here, from where they were.
struct Slide {
    since: Instant,
    from: Vec<(Window, Area)>,
}

pub struct Overview {
    pub id: Window,
    area: Area,
    monitors: Vec<Area>,
    theme: Theme,
    buffer: Pixmap,
    /// Windows of all desktops, bottom to top.
    entries: Vec<Entry>,
    /// The desktop itself, and where it is.
    backdrop: Option<(Shot, Area)>,
    /// Those whose pictures are still to be taken.
    waiting: VecDeque<usize>,
    /// Those of this monitor. Desktops are known by their place here.
    desks: Desks,
    current: usize,
    /// They can be added; any can be removed, not only the last.
    adds: bool,
    removes_any: bool,
    change: Option<Change>,
    /// Windows can be moved between them.
    moves_windows: bool,
    drag: Option<Drag>,
    guest: Option<Guest>,
    slide: Option<Slide>,
    /// A window was moved then: whether it went is seen a little later.
    moved: Option<(Instant, Window)>,
    /// It came from another monitor.
    received: bool,
    /// Only windows here are shown, no panel.
    alone: bool,
    /// Below it is the dock.
    bottom: i32,
    hover: Option<Spot>,
    phase: Phase,
    /// Had the keyboard before.
    before: Option<Window>,
    /// The keyboard was seen to be ours.
    ours: bool,
    looked: Instant,
    /// Something is changed in the overview of another monitor: what the
    /// platform does for that is not looked at.
    held: bool,
    /// It goes, for this.
    left: Option<Choice>,
}

#[derive(Clone, Copy, PartialEq)]
enum Spot {
    Entry(usize),
    Desktop(usize),
    /// The cross on a desktop.
    Remove(usize),
    /// The place for a new one.
    Add,
}

/// Fast at first, then slower.
fn eased(since: Instant, length: Duration) -> f32 {
    let t = (since.elapsed().as_secs_f32() / length.as_secs_f32()).min(1.);
    1. - (1. - t).powi(3)
}

fn between(a: Area, b: Area, t: f32) -> Area {
    let mix = |a: i32, b: i32| a + ((b - a) as f32 * t).round() as i32;
    Area {
        x: mix(a.x, b.x),
        y: mix(a.y, b.y),
        w: mix(a.w, b.w),
        h: mix(a.h, b.h),
    }
}

/// Where something at `at` on the monitor `from` is in a picture of that
/// monitor at `to`.
fn mapped(at: Area, from: Area, to: Area) -> Area {
    let (sx, sy) = (to.w as f32 / from.w as f32, to.h as f32 / from.h as f32);
    let x = |v: i32| to.x + ((v - from.x) as f32 * sx).round() as i32;
    let y = |v: i32| to.y + ((v - from.y) as f32 * sy).round() as i32;
    Area {
        x: x(at.x),
        y: y(at.y),
        w: x(at.x + at.w) - x(at.x),
        h: y(at.y + at.h) - y(at.y),
    }
}

/// Where a window at `at` on the monitor `from` goes on the monitor `to`:
/// as it was there, as far as there is room.
fn carried_over(at: Area, from: Area, to: Area) -> Area {
    let (w, h) = (at.w.min(to.w), at.h.min(to.h));
    Area {
        x: to.x + (at.x - from.x).clamp(0, to.w - w),
        y: to.y + (at.y - from.y).clamp(0, to.h - h),
        w,
        h,
    }
}

fn around(r: Area, by: i32) -> Rectangle {
    rect(r.x - by, r.y - by, r.w + 2 * by, r.h + 2 * by)
}

/// `count` pictures of a monitor in a row in its panel, `across` wide.
fn previews(count: usize, monitor: Area, across: i32, gap: i32, high: i32) -> Vec<Area> {
    let n = count as i32;
    // Many of them: smaller.
    let room = ((across - gap * (n + 1)) / n.max(1)).max(1);
    let w = (high * monitor.w / monitor.h.max(1)).min(room);
    let h = w * monitor.h / monitor.w.max(1);
    let left = (across - n * w - (n - 1) * gap) / 2;
    (0..n)
        .map(|i| Area {
            x: left + i * (w + gap),
            y: 0,
            w,
            h,
        })
        .collect()
}

/// Places windows of these sizes in `area`, in as many rows as make them
/// largest, none larger than it is. Each keeps its shape, all one scale.
fn arrange(sizes: &[(i32, i32)], area: Area, gap: i32, below: i32) -> Vec<Area> {
    let mut best: (f32, Vec<Area>) = (0., Vec::new());
    for rows in 1..=sizes.len() {
        let per = sizes.len().div_ceil(rows);
        let lines: Vec<&[(i32, i32)]> = sizes.chunks(per).collect();
        let tall = |l: &[(i32, i32)]| l.iter().map(|s| s.1).max().unwrap_or(1).max(1);
        let wide = |l: &[(i32, i32)]| l.iter().map(|s| s.0.max(1)).sum::<i32>();
        let room = area.h - lines.len() as i32 * below - (lines.len() as i32 - 1) * gap;
        let down = room as f32 / lines.iter().map(|l| tall(l)).sum::<i32>() as f32;
        let across = (lines.iter())
            .map(|l| (area.w - (l.len() as i32 - 1) * gap) as f32 / wide(l) as f32)
            .fold(f32::MAX, f32::min);
        let scale = down.min(across).min(0.9);
        if scale <= best.0 {
            continue;
        }
        let to = |v: i32| ((v as f32 * scale) as i32).max(1);
        let used: i32 =
            lines.iter().map(|l| to(tall(l)) + below).sum::<i32>() + (lines.len() as i32 - 1) * gap;
        let mut y = area.y + (area.h - used) / 2;
        let mut places = Vec::new();
        for line in &lines {
            let width: i32 =
                line.iter().map(|s| to(s.0)).sum::<i32>() + (line.len() as i32 - 1) * gap;
            let mut x = area.x + (area.w - width) / 2;
            let height = to(tall(line));
            for &(w, h) in *line {
                let (w, h) = (to(w), to(h));
                places.push(Area {
                    x,
                    y: y + (height - h) / 2,
                    w,
                    h,
                });
                x += w + gap;
            }
            y += height + below + gap;
        }
        best = (scale, places);
    }
    best.1
}

/// Whether one of these, bottom to top, is hardly seen for those over it.
fn any_hidden(windows: &[Area]) -> bool {
    /// It is looked at in so many places across and down.
    const N: i32 = 8;
    windows.iter().enumerate().any(|(i, w)| {
        let seen = (0..N * N)
            .filter(|n| {
                let at = |start, length, n| start + length * (2 * n + 1) / (2 * N);
                let point = (at(w.x, w.w, n % N), at(w.y, w.h, n / N));
                !windows[i + 1..].iter().any(|over| over.contains(point))
            })
            .count();
        seen < (N * N / 8) as usize
    })
}

/// Windows as the desktop lists them, bottom to top: those here, and those
/// of the other virtual desktops. Minimized ones are under the others.
fn windows(x: &X, app: Option<&str>, desks: &Desks, monitors: &[Area], here: Area) -> Vec<Entry> {
    let a = &x.a;
    let mut all = x.words(x.root, a._NET_CLIENT_LIST_STACKING);
    if all.is_empty() {
        all = x.words(x.root, a._NET_CLIENT_LIST);
    }
    // PawShell's server lists these apart.
    all.extend(x.words(x.root, a._PAW_CLIENT_LIST_ELSEWHERE));
    let mut found = Vec::new();
    for window in all {
        let states = x.words(window, a._NET_WM_STATE);
        let kind = x.first(window, a._NET_WM_WINDOW_TYPE);
        if states.contains(&a._NET_WM_STATE_SKIP_TASKBAR)
            || kind.is_some_and(|k| {
                k != a._NET_WM_WINDOW_TYPE_NORMAL && k != a._NET_WM_WINDOW_TYPE_DIALOG
            })
            || app.is_some_and(|app| class(x, window) != app)
        {
            continue;
        }
        let Some(at) = x.place(window) else {
            continue;
        };
        let desktop = x.first(window, a._NET_WM_DESKTOP);
        let desktop = match desktop.filter(|&d| d != u32::MAX) {
            Some(d) => match desks.find(d as usize) {
                Some(d) => Some(d),
                None => continue,
            },
            None => None,
        };
        // Its desktop tells the monitor, or its place.
        let there = desks.own && desktop.is_some();
        if !there && holder(monitors, at).is_some_and(|m| m != here) {
            continue;
        }
        found.push(Entry {
            window,
            // Some terminals pad theirs with spaces.
            title: x.text(window, a._NET_WM_NAME).trim().to_string(),
            shown: None,
            at,
            place: at,
            desktop,
            minimized: states.contains(&a._NET_WM_STATE_HIDDEN),
            shot: None,
        });
    }
    found.sort_by_key(|e| !e.minimized);
    found
}

fn class(x: &X, window: Window) -> String {
    let class = x.text(window, AtomEnum::WM_CLASS.into());
    class.split('\0').nth(1).unwrap_or_default().to_string()
}

/// The picture of the desktop on a monitor: the window that is it.
fn backdrop(x: &X, monitor: Area) -> Result<Option<(Shot, Area)>> {
    let mut all = x.words(x.root, x.a._PAW_DESKTOP_WINDOWS);
    if all.is_empty() {
        all = x.words(x.root, x.a._NET_CLIENT_LIST);
        let desktop = x.a._NET_WM_WINDOW_TYPE_DESKTOP;
        all.retain(|&w| x.first(w, x.a._NET_WM_WINDOW_TYPE) == Some(desktop));
    }
    let middle = (monitor.x + monitor.w / 2, monitor.y + monitor.h / 2);
    for window in all {
        if let Some(at) = x.place(window).filter(|at| at.contains(middle))
            && let Some(shot) = x.shot(window)?
        {
            return Ok(Some((shot, at)));
        }
    }
    Ok(None)
}

impl Overview {
    /// Opens on a monitor: every window there, or the active app's.
    pub fn open(
        x: &X,
        area: Area,
        monitors: &[Area],
        app: bool,
        album: &mut Album,
    ) -> Result<Overview> {
        let before = (x.first(x.root, x.a._NET_ACTIVE_WINDOW)).filter(|&w| w != 0);
        let class = (before.filter(|_| app))
            .map(|active| class(x, active))
            .filter(|c| !c.is_empty());
        let desks = x.desks(area);
        let entries = windows(x, class.as_deref(), &desks, monitors, area);
        let (adds, removes_any) = x.changes_desktops();
        let docks = x.words(x.root, x.a._PAW_DOCK_WINDOWS);
        let bottom = (docks.into_iter())
            .filter_map(|dock| x.place(dock))
            .filter(|d| area.contains((d.x + d.w / 2, d.y + d.h / 2)))
            .filter(|d| d.y > area.y + area.h / 2)
            .map(|d| d.y - area.y)
            .min();
        let s = x.window(area, true, BARE)?;
        x.name(s.id, "HotCorners", "Hot Corners overview")?;
        // Under the dock, which stays of use.
        let below = [x.a._NET_WM_STATE_BELOW];
        x.set(s.id, x.a._NET_WM_STATE, AtomEnum::ATOM, &below)?;
        let mut view = Overview {
            id: s.id,
            area,
            monitors: monitors.to_vec(),
            theme: x.theme(),
            buffer: x.buffer(area.w, area.h)?.id,
            backdrop: backdrop(x, area)?,
            waiting: VecDeque::new(),
            entries,
            current: desks.current,
            // Else nobody could say on which monitor.
            adds: adds && (!desks.own || x.adds_to_monitors()),
            desks,
            removes_any,
            change: None,
            moves_windows: x.moves_windows(),
            drag: None,
            guest: None,
            slide: None,
            moved: None,
            received: false,
            alone: app,
            bottom: bottom.unwrap_or(area.h),
            hover: None,
            phase: Phase::Opening(Instant::now()),
            before,
            ours: false,
            looked: Instant::now(),
            held: false,
            left: None,
        };
        view.arrange(x);
        // What moves is all there from the start; the other desktops'
        // windows come as they are read. Only PawShell's server can read a
        // covered window, so elsewhere it is now or never.
        for i in 0..view.entries.len() {
            if view.is_here(i) || !x.paw {
                view.entries[i].shot = x.shot(view.entries[i].window)?;
            } else if !view.alone {
                // The last one until it is read.
                view.entries[i].shot = album.lend(view.entries[i].window);
                view.waiting.push_back(i);
            }
        }
        view.phase = Phase::Opening(Instant::now());
        view.paint(x)?;
        s.show()?;
        view.paint(x)?;
        x.c.change_window_attributes(
            s.id,
            &x11rb::protocol::xproto::ChangeWindowAttributesAux::new().event_mask(
                EventMask::EXPOSURE
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::KEY_PRESS,
            ),
        )?;
        Ok(view)
    }

    /// All of them set off at once, and one gets the keys.
    pub fn start(&mut self, x: &X, now: Instant, keys: bool) -> Result<()> {
        self.phase = Phase::Opening(now);
        if keys { self.take_keys(x) } else { Ok(()) }
    }

    /// What it goes for, if it does.
    pub fn left(&self) -> Option<Choice> {
        self.left
    }

    /// The window that had the keyboard is one of these.
    pub fn had_keys(&self) -> bool {
        self.before.is_some_and(|w| self.index(w).is_some())
    }

    /// Something is being changed here.
    pub fn busy(&self) -> bool {
        self.change.is_some() || self.moved.is_some() || self.drag.is_some()
    }

    /// Whether the overview of another monitor is [`busy`](Self::busy).
    pub fn hold(&mut self, x: &X, held: bool) -> Result<()> {
        if std::mem::replace(&mut self.held, held) && !held {
            self.know_keys(x);
            if matches!(self.phase, Phase::Open) && !self.alone {
                self.reload(x)?;
            }
        }
        Ok(())
    }

    /// On the desktop shown.
    fn is_here(&self, entry: usize) -> bool {
        self.is_on(entry, self.current)
    }

    fn is_on(&self, entry: usize, desktop: usize) -> bool {
        self.entries[entry].desktop.is_none_or(|d| d == desktop)
    }

    /// The desktops are shown: there is one to go to, or to be made.
    fn has_panel(&self) -> bool {
        !self.alone && (self.desks.names.len() > 1 || self.adds)
    }

    /// The desktops' pictures, in the panel come down.
    fn previews(&self, x: &X) -> Vec<Area> {
        if !self.has_panel() {
            return Vec::new();
        }
        let high = (self.area.h / 9).clamp(x.px(70), x.px(190));
        let gap = x.px(MARGIN + 6);
        let across = self.area.w - if self.adds { x.px(ADD) + gap } else { 0 };
        let mut all = previews(self.desks.names.len(), self.area, across, gap, high);
        for r in &mut all {
            r.y = x.px(MARGIN);
        }
        all
    }

    /// The place for a new desktop, after the last.
    fn add_place(&self, x: &X) -> Option<Area> {
        let last = *self.previews(x).last().filter(|_| self.adds)?;
        Some(Area {
            x: last.x + last.w + x.px(MARGIN + 6),
            w: x.px(ADD),
            ..last
        })
    }

    /// The cross of a desktop at `r`, if it can be removed.
    fn cross(&self, x: &X, desktop: usize, r: Area) -> Option<Area> {
        let count = self.desks.names.len();
        let can = self.adds && count > 1 && (self.removes_any || desktop + 1 == count);
        let (size, off) = (x.px(20), x.px(5));
        can.then_some(Area {
            x: r.x + r.w - size - off,
            y: r.y + off,
            w: size,
            h: size,
        })
    }

    fn panel_height(&self, x: &X) -> i32 {
        self.previews(x)
            .first()
            .map_or(0, |r| r.y + r.h + x.px(NAME + MARGIN / 2))
    }

    fn arrange(&mut self, x: &X) {
        let (gap, side) = (x.px(GAP), x.px(2 * GAP));
        let top = self.panel_height(x).max(x.px(GAP / 2)) + gap;
        let within = Area {
            x: side,
            y: top,
            w: self.area.w - 2 * side,
            h: self.bottom - top - gap / 2,
        };
        // Left to right as they are.
        let mut order: Vec<usize> = (0..self.entries.len())
            .filter(|&i| self.is_here(i))
            .collect();
        order.sort_by_key(|&i| self.entries[i].at.x);
        let sizes: Vec<_> = (order.iter())
            .map(|&i| (self.entries[i].at.w, self.entries[i].at.h))
            .collect();
        let places = arrange(&sizes, within, gap, x.px(TITLE));
        for (i, place) in order.into_iter().zip(places) {
            self.entries[i].place = place;
        }
    }

    pub fn moves(&self) -> bool {
        !matches!(self.phase, Phase::Open) || self.slide.is_some() || self.drags()
    }

    fn drags(&self) -> bool {
        self.drag.as_ref().is_some_and(|d| d.going)
    }

    fn index(&self, window: Window) -> Option<usize> {
        self.entries.iter().position(|e| e.window == window)
    }

    /// One more frame, or picture. False when it is all over.
    pub fn tick(&mut self, x: &X) -> Result<bool> {
        match self.phase {
            Phase::Opening(since) => {
                if since.elapsed() >= MOVE {
                    self.phase = Phase::Open;
                }
                self.paint(x)?;
            }
            Phase::Open => {
                if let Some(slide) = &self.slide {
                    if slide.since.elapsed() >= MOVE {
                        self.slide = None;
                    }
                    self.paint(x)?;
                    return Ok(true);
                }
                if let Some(next) = self.waiting.pop_front() {
                    self.read(x, next)?;
                    self.paint(x)?;
                } else if !self.held && self.looked.elapsed() > Duration::from_millis(100) {
                    self.looked = Instant::now();
                    if self.change.is_some() {
                        self.watch_change(x)?;
                        return Ok(true);
                    }
                    // The platform may give the keyboard to another window
                    // when one goes.
                    if let Some((since, window)) = self.moved {
                        if since.elapsed() >= SETTLE {
                            self.moved = None;
                            self.watch_moved(x, window)?;
                        }
                        return Ok(true);
                    }
                    if self.drag.is_some() {
                        return Ok(true);
                    }
                    let told = |d: Desks| (d.names, d.numbers);
                    if !self.alone && told(x.desks(self.area)) != told(self.desks.clone()) {
                        // Changed by somebody else.
                        self.reload(x)?;
                    }
                    // Another window came forward (from the dock): over.
                    let active = x.first(x.root, x.a._NET_ACTIVE_WINDOW).unwrap_or(0);
                    if active == 0 {
                        self.ours = true;
                    } else if self.ours || Some(active) != self.before {
                        self.raise(active);
                        self.left = Some(Choice::Window(active));
                        self.phase = Phase::Closing(Instant::now());
                    }
                }
            }
            Phase::Closing(since) => {
                self.paint(x)?;
                return Ok(since.elapsed() < MOVE);
            }
            Phase::Growing(since, to) => {
                self.paint(x)?;
                let there = x.desks(self.area).current == to;
                let time = since.elapsed();
                return Ok(time < GROW || (!there && time < LATE));
            }
        }
        Ok(true)
    }

    /// Whether a window's picture is still to be taken: it has none, or the
    /// one from before.
    fn unread(&self, entry: usize) -> bool {
        self.entries[entry].shot.as_ref().is_none_or(|s| s.small)
    }

    /// Takes a window's picture. If there is none, the old one stays.
    fn read(&mut self, x: &X, entry: usize) -> Result<()> {
        if let Some(shot) = x.shot(self.entries[entry].window)?
            && let Some(old) = self.entries[entry].shot.replace(shot)
        {
            x.forget(old)?;
        }
        Ok(())
    }

    /// Adds a desktop (for a window), or removes one.
    fn change(&mut self, x: &X, remove: Option<usize>, window: Option<Window>) -> Result<()> {
        let count = self.desks.names.len();
        let (message, value, change) = match remove {
            Some(gone) => {
                let (message, value) = if self.removes_any {
                    (
                        x.a._PAW_REMOVE_DESKTOP,
                        [self.desks.numbers[gone] as u32, 0],
                    )
                } else {
                    (x.a._NET_NUMBER_OF_DESKTOPS, [count as u32 - 1, 0])
                };
                let stays = gone != self.current;
                let current = stays.then(|| self.current - usize::from(gone < self.current));
                (message, value, (count - 1, current))
            }
            None => {
                let (message, value) = if self.desks.own {
                    let corner = [self.area.x as u32, self.area.y as u32];
                    (x.a._PAW_ADD_DESKTOP, corner)
                } else {
                    (x.a._NET_NUMBER_OF_DESKTOPS, [count as u32 + 1, 0])
                };
                (message, value, (count + 1, Some(self.current)))
            }
        };
        self.change = Some(Change {
            since: Instant::now(),
            count: change.0,
            current: change.1,
            done: None,
            window,
        });
        self.hover = None;
        self.waiting.clear();
        x.ask(x.root, message, [value[0], value[1], 0, 0, 0])
    }

    fn watch_change(&mut self, x: &X) -> Result<()> {
        let Some(change) = &mut self.change else {
            return Ok(());
        };
        if let Some(done) = change.done {
            if done.elapsed() < SETTLE {
                return Ok(());
            }
        } else {
            let Desks {
                names,
                current,
                numbers,
                ..
            } = x.desks(self.area);
            let there = names.len() == change.count
                && current < names.len()
                && change.current.is_none_or(|c| c == current);
            if there {
                change.done = Some(Instant::now());
                if let Some(window) = change.window.take() {
                    send(x, window, numbers[names.len() - 1])?;
                }
            } else if change.since.elapsed() < CHANGE {
                return Ok(());
            }
        }
        // Shown as soon as it is there, and again when all has settled.
        if change.done.is_none_or(|done| done.elapsed() >= SETTLE) {
            self.change = None;
            self.take_keys_again(x)?;
        }
        self.reload(x)
    }

    /// Other windows may have had the keyboard meanwhile.
    fn take_keys_again(&mut self, x: &X) -> Result<()> {
        self.take_keys(x)?;
        self.know_keys(x);
        Ok(())
    }

    fn know_keys(&mut self, x: &X) {
        self.ours = false;
        self.before = (x.first(x.root, x.a._NET_ACTIVE_WINDOW))
            .filter(|&w| w != 0)
            .or(self.before);
    }

    /// Shows a window where it is: it may not have gone.
    fn watch_moved(&mut self, x: &X, window: Window) -> Result<()> {
        self.take_keys_again(x)?;
        if std::mem::take(&mut self.received) {
            // It may not even be on this monitor.
            return self.reload(x);
        }
        let on = x.first(window, x.a._NET_WM_DESKTOP);
        let on = on.and_then(|d| self.desks.find(d as usize));
        if let Some(i) = self.index(window)
            && self.entries[i].desktop != on
        {
            let from = self.places();
            self.entries[i].desktop = on;
            self.settle(x, from);
        }
        Ok(())
    }

    /// Where the windows here are now.
    fn places(&self) -> Vec<(Window, Area)> {
        (0..self.entries.len())
            .filter(|&i| self.is_here(i))
            .map(|i| (self.entries[i].window, self.entries[i].place))
            .collect()
    }

    /// Finds places for the windows here again; they go there from others.
    fn settle(&mut self, x: &X, from: Vec<(Window, Area)>) {
        self.arrange(x);
        let since = Instant::now();
        self.slide = Some(Slide { since, from });
    }

    /// Where a window comes from, and how much of the way is done.
    fn slides(&self, window: Window) -> Option<(Area, f32)> {
        let slide = self.slide.as_ref()?;
        let (_, from) = slide.from.iter().find(|(w, _)| *w == window)?;
        Some((*from, eased(slide.since, MOVE)))
    }

    /// Reads desktops and windows again. Pictures taken are kept.
    fn reload(&mut self, x: &X) -> Result<()> {
        self.desks = x.desks(self.area);
        self.current = self.desks.current;
        let new = windows(x, None, &self.desks, &self.monitors, self.area);
        let mut old = std::mem::replace(&mut self.entries, new);
        self.waiting.clear();
        for i in 0..self.entries.len() {
            let window = self.entries[i].window;
            let known = old.iter_mut().find(|e| e.window == window);
            self.entries[i].shot = known.and_then(|e| e.shot.take());
            if self.unread(i) {
                self.waiting.push_back(i);
            }
        }
        for shot in old.into_iter().filter_map(|e| e.shot) {
            x.forget(shot)?;
        }
        self.hover = None;
        self.drag = None;
        self.slide = None;
        self.arrange(x);
        self.paint(x)
    }

    /// Escape, and the keys are nobody else's meanwhile.
    fn take_keys(&self, x: &X) -> Result<()> {
        let mode = GrabMode::ASYNC;
        (x.c.grab_keyboard(false, self.id, x11rb::CURRENT_TIME, mode, mode)?).reply()?;
        Ok(())
    }

    /// Draws a window over the others from now on.
    fn raise(&mut self, window: Window) {
        if let Some(i) = self.entries.iter().position(|e| e.window == window) {
            let mut entry = self.entries.remove(i);
            entry.minimized = false;
            self.entries.push(entry);
        }
        self.hover = None;
        self.waiting.clear();
    }

    /// Does what was chosen, and goes the way it came. One does it; the
    /// other monitors' go along (not `lead`).
    pub fn leave(&mut self, x: &X, choice: Choice, lead: bool) -> Result<()> {
        if !matches!(self.phase, Phase::Opening(_) | Phase::Open) {
            return Ok(());
        }
        let now = Instant::now();
        self.phase = Phase::Closing(now);
        self.left = Some(choice);
        self.drag = None;
        self.slide = None;
        match choice {
            Choice::Desktop(number) => {
                let Some(to) = self.desks.find(number) else {
                    // Another monitor's.
                    self.hover = None;
                    self.waiting.clear();
                    return Ok(());
                };
                if lead {
                    let data = [number as u32, x11rb::CURRENT_TIME, 0, 0, 0];
                    x.ask(x.root, x.a._NET_CURRENT_DESKTOP, data)?;
                }
                // Those not read yet come as plates otherwise.
                while let Some(next) = self.waiting.pop_front() {
                    if self.is_on(next, to) {
                        self.read(x, next)?;
                    }
                }
                self.hover = None;
                self.phase = Phase::Growing(Instant::now(), to);
                Ok(())
            }
            Choice::Window(window) => {
                self.raise(window);
                if lead { x.activate(window) } else { Ok(()) }
            }
            // The keyboard goes back.
            Choice::Nothing => {
                self.hover = None;
                self.waiting.clear();
                let keeper = self.keeper().filter(|_| lead);
                keeper.map_or(Ok(()), |w| x.activate(w))
            }
        }
    }

    /// Who gets the keyboard back: not a window moved away from here, which
    /// would take the user along.
    fn keeper(&self) -> Option<Window> {
        let here = |e: &Entry| e.desktop.is_none_or(|d| d == self.current);
        let gone = |w: Window| self.index(w).is_some_and(|i| !here(&self.entries[i]));
        self.before.filter(|&w| !gone(w)).or_else(|| {
            let mut shown = self.entries.iter().rev();
            shown.find(|e| here(e) && !e.minimized).map(|e| e.window)
        })
    }

    /// The desktop itself, as the monitor `r`.
    fn ground(&self, s: &Surface, r: Area) -> Result<()> {
        let to = around(r, 0);
        match &self.backdrop {
            Some((shot, at)) => {
                let at = mapped(*at, self.area, r);
                s.picture(shot, around(at, 0), Some(to))
            }
            None => s.fill(to, 0, BARE),
        }
    }

    fn window(&self, s: &Surface, entry: usize, r: Area, clip: Rectangle) -> Result<()> {
        match &self.entries[entry].shot {
            Some(shot) => s.picture(shot, around(r, 0), Some(clip)),
            None => s.tint(cut(around(r, 0), clip), PLATE),
        }
    }

    /// The windows of a desktop, bottom to top, and where they are in its
    /// picture `r`: as on the screen, or side by side if one would be hidden
    /// (a minimized one often is). `open` leads from that to the screen.
    fn laid(&self, desktop: usize, r: Area, open: f32) -> Vec<(usize, Area)> {
        let there: Vec<usize> = (0..self.entries.len())
            .filter(|&i| self.is_on(i, desktop))
            .collect();
        let mut places: Vec<Area> = there.iter().map(|&i| self.entries[i].at).collect();
        if any_hidden(&places) {
            let gap = self.area.w / 50;
            let room = Area {
                x: self.area.x + gap,
                y: self.area.y + gap,
                w: self.area.w - 2 * gap,
                h: self.area.h - 2 * gap,
            };
            // Left to right as they are.
            let mut order: Vec<usize> = (0..places.len()).collect();
            order.sort_by_key(|&n| places[n].x);
            let sizes: Vec<_> = order.iter().map(|&n| (places[n].w, places[n].h)).collect();
            for (n, apart) in order.into_iter().zip(arrange(&sizes, room, gap, 0)) {
                places[n] = between(apart, places[n], open);
            }
        }
        let places = places.into_iter().map(|at| mapped(at, self.area, r));
        there.into_iter().zip(places).collect()
    }

    /// A desktop as the monitor `r`: its picture, or on the way (`open`) to
    /// what the screen will show.
    fn desktop(&self, s: &Surface, desktop: usize, r: Area, open: f32) -> Result<()> {
        self.ground(s, r)?;
        // One on its way is drawn over all.
        let away = |i: usize| {
            let window = self.entries[i].window;
            let held = self.drag.as_ref().filter(|d| d.going);
            held.is_some_and(|d| d.window == window)
                || (!self.is_here(i) && self.slides(window).is_some())
        };
        for (i, at) in self.laid(desktop, r, open) {
            if !away(i) {
                self.window(s, i, at, around(r, 0))?;
            }
        }
        Ok(())
    }

    /// How far it is open: 0 the desktop as it was.
    fn openness(&self) -> f32 {
        match self.phase {
            Phase::Opening(since) => eased(since, MOVE),
            Phase::Open | Phase::Growing(..) => 1.,
            Phase::Closing(since) => 1. - eased(since, MOVE),
        }
    }

    /// Draws all of it aside, then shows it at once.
    pub fn paint(&mut self, x: &X) -> Result<()> {
        let s = x.surface(self.buffer, true);
        let (w, h) = (self.area.w, self.area.h);
        let all = Area { x: 0, y: 0, w, h };
        let open = self.openness();
        let still = matches!(self.phase, Phase::Open | Phase::Growing(..));
        // This also lets go of the frame before.
        s.fill(around(all, 0), 0, BARE)?;
        self.ground(&s, all)?;
        let veil = ((VEIL >> 24) as f32 * open) as u32;
        s.tint(around(all, 0), veil << 24 | VEIL & 0xff_ffff)?;
        for i in 0..self.entries.len() {
            let entry = &self.entries[i];
            let held = self.drag.as_ref().filter(|d| d.going);
            if !self.is_here(i) || held.is_some_and(|d| d.window == entry.window) {
                continue;
            }
            let from = if entry.minimized {
                // It is nowhere: out of its own middle.
                let r = entry.place;
                let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
                Area { x, y, w: 0, h: 0 }
            } else {
                mapped(entry.at, self.area, all)
            };
            let slides = self.slides(entry.window);
            let place = match slides {
                Some((from, t)) => between(from, entry.place, t),
                None => between(from, entry.place, open),
            };
            if place.w == 0 || place.h == 0 {
                continue;
            }
            if self.hover == Some(Spot::Entry(i)) {
                s.fill(around(place, x.px(5)), x.px(8), self.theme.accent)?;
            }
            self.window(&s, i, place, around(all, 0))?;
            if still && slides.is_none() {
                self.title(&s, i)?;
            }
        }
        if !(0..self.entries.len()).any(|i| self.is_here(i)) && still {
            let middle = (w / 2, (self.panel_height(x) + self.bottom) / 2);
            s.text(middle, "No open windows", (17, false), w, 0.5, TEXT)?;
        }
        self.panel(&s, open)?;
        self.carried(x, &s)?;
        if let Phase::Growing(since, to) = self.phase
            && let Some(&from) = self.previews(x).get(to)
        {
            let t = eased(since, GROW);
            self.desktop(&s, to, between(from, all, t), t)?;
        }
        s.present(self.id, w, h)
    }

    /// The window dragged, or on its way to another desktop's picture.
    fn carried(&self, x: &X, s: &Surface) -> Result<()> {
        let (w, h) = (self.area.w, self.area.h);
        let all = rect(0, 0, w, h);
        if let Some(drag) = self.drag.as_ref().filter(|d| d.going)
            && let Some(i) = self.index(drag.window)
        {
            let r = self.lifted(x, drag);
            s.fill(around(r, x.px(3)), x.px(5), self.theme.accent)?;
            return self.window(s, i, r, all);
        }
        if let Some(guest) = &self.guest {
            let r = self.lifted(x, &guest.drag);
            s.fill(around(r, x.px(3)), x.px(5), self.theme.accent)?;
            return match &guest.shot {
                Some(shot) => s.picture(shot, around(r, 0), Some(all)),
                None => s.tint(cut(around(r, 0), all), PLATE),
            };
        }
        for i in (0..self.entries.len()).filter(|&i| !self.is_here(i)) {
            let entry = &self.entries[i];
            if let Some((from, t)) = self.slides(entry.window)
                && let Some(on) = entry.desktop
                && let Some(&r) = self.previews(x).get(on)
                && let Some((_, to)) = (self.laid(on, r, 0.).into_iter()).find(|(n, _)| *n == i)
            {
                self.window(s, i, between(from, to, t), all)?;
            }
        }
        Ok(())
    }

    /// Where a dragged window is drawn: smaller near the panel.
    fn lifted(&self, x: &X, drag: &Drag) -> Area {
        let below = (drag.at.1 - self.panel_height(x)).max(0);
        let t = (below as f32 / x.px(NEAR) as f32).min(1.);
        let mix = |a: i32, b: i32| (a + ((b - a) as f32 * t).round() as i32).max(1);
        let w = mix(drag.small.0, drag.large.0);
        let h = mix(drag.small.1, drag.large.1);
        Area {
            x: drag.at.0 - (w as f32 * drag.held.0) as i32,
            y: drag.at.1 - (h as f32 * drag.held.1) as i32,
            w,
            h,
        }
    }

    /// On a plate: the desktop under it may be of any colour.
    fn title(&mut self, s: &Surface, entry: usize) -> Result<()> {
        const FONT: (i32, bool) = (13, false);
        let x = s.x;
        let entry = &mut self.entries[entry];
        if entry.title.is_empty() {
            return Ok(());
        }
        let r = entry.place;
        if entry.shown.is_none() {
            let width = r.w.max(x.px(110)) - x.px(16);
            entry.shown = Some(s.fit(&entry.title, FONT, width)?);
        }
        let Some(shown) = &entry.shown else {
            return Ok(());
        };
        let middle = (r.x + r.w / 2, r.y + r.h + x.px(TITLE) / 2 + x.px(4));
        let (w, h) = (shown.1 + x.px(16), x.px(20));
        let plate = rect(middle.0 - w / 2, middle.1 - h / 2, w, h);
        s.fill(plate, h / 2, PLATE)?;
        s.fitting(middle, shown, FONT, 0.5, TEXT)
    }

    fn panel(&self, s: &Surface, open: f32) -> Result<()> {
        let x = s.x;
        let high = self.panel_height(x);
        let up = -((high as f32 * (1. - open)).round() as i32);
        if high == 0 || up <= -high {
            return Ok(());
        }
        s.tint(rect(0, up, self.area.w, high), PANEL)?;
        for (i, (mut r, name)) in (self.previews(x).into_iter())
            .zip(&self.desks.names)
            .enumerate()
        {
            r.y += up;
            let current = i == self.current;
            let over = matches!(self.hover, Some(Spot::Desktop(n) | Spot::Remove(n)) if n == i);
            let edge = if over {
                TEXT
            } else if current {
                self.theme.accent
            } else {
                EDGE
            };
            s.fill(around(r, x.px(if current { 3 } else { 2 })), x.px(3), edge)?;
            self.desktop(s, i, r, 0.)?;
            if let Some(at) = self.cross(x, i, r).filter(|_| over && !self.drags()) {
                self.cross_sign(s, at, self.hover == Some(Spot::Remove(i)))?;
            }
            let middle = (r.x + r.w / 2, r.y + r.h + x.px(NAME) / 2 + x.px(2));
            if current {
                let (w, h) = (x.px(8) + s.fit(name, (13, true), r.w)?.1, x.px(20));
                let plate = rect(middle.0 - w / 2 - x.px(4), middle.1 - h / 2, w + x.px(8), h);
                s.fill(plate, h / 2, self.theme.accent)?;
                let color = text_on(self.theme.accent);
                s.text(middle, name, (13, true), r.w, 0.5, color)?;
            } else {
                s.text(middle, name, (13, false), r.w, 0.5, TEXT)?;
            }
        }
        if let Some(mut r) = self.add_place(x) {
            r.y += up;
            let over = self.hover == Some(Spot::Add);
            s.fill(around(r, 0), x.px(6), if over { EDGE } else { PLATE })?;
            let (cx, cy, arm) = (r.x + r.w / 2, r.y + r.h / 2, x.px(9));
            s.lines(&[(cx - arm, cy), (cx + arm, cy)], x.px(2), TEXT)?;
            s.lines(&[(cx, cy - arm), (cx, cy + arm)], x.px(2), TEXT)?;
        }
        Ok(())
    }

    fn cross_sign(&self, s: &Surface, r: Area, over: bool) -> Result<()> {
        let x = s.x;
        let (back, sign) = if over { (TEXT, PLATE) } else { (PLATE, TEXT) };
        s.fill(around(r, x.px(1)), r.w / 2 + x.px(1), EDGE)?;
        s.fill(around(r, 0), r.w / 2, back)?;
        let (cx, cy, arm) = (r.x + r.w / 2, r.y + r.h / 2, x.px(4));
        s.lines(&[(cx - arm, cy - arm), (cx + arm, cy + arm)], x.px(2), sign)?;
        s.lines(&[(cx - arm, cy + arm), (cx + arm, cy - arm)], x.px(2), sign)
    }

    fn spot(&self, x: &X, px: i32, py: i32) -> Option<Spot> {
        let over = |r: &Area| within(&around(*r, x.px(3)), px, py);
        let desktops = self.previews(x);
        if let Some(i) = desktops.iter().position(over) {
            let cross = self.cross(x, i, desktops[i]).is_some_and(|r| over(&r));
            return Some(if cross {
                Spot::Remove(i)
            } else {
                Spot::Desktop(i)
            });
        }
        if self.add_place(x).is_some_and(|r| over(&r)) {
            return Some(Spot::Add);
        }
        (0..self.entries.len())
            .find(|&i| self.is_here(i) && over(&self.entries[i].place))
            .map(Spot::Entry)
    }

    /// The window to drag at a point, and where it is drawn: one of those
    /// here, or in a desktop's picture.
    fn grip(&self, x: &X, px: i32, py: i32) -> Option<(usize, Area)> {
        let found = match self.spot(x, px, py)? {
            Spot::Entry(i) => (i, self.entries[i].place),
            Spot::Desktop(n) => {
                let r = *self.previews(x).get(n)?;
                (self.laid(n, r, 0.).into_iter().rev()).find(|(_, at)| at.contains((px, py)))?
            }
            Spot::Remove(_) | Spot::Add => return None,
        };
        // One on every desktop is there already.
        self.entries[found.0].desktop.map(|_| found)
    }

    /// The button went down: it may become a drag.
    pub fn press(&mut self, x: &X, px: i32, py: i32) {
        let ready = matches!(self.phase, Phase::Open) && self.change.is_none();
        if !ready || !self.moves_windows || !self.has_panel() {
            return;
        }
        let Some((i, r)) = self.grip(x, px, py) else {
            return;
        };
        let entry = &self.entries[i];
        let shape = |scale: f32| {
            let to = |v: i32| ((v as f32 * scale) as i32).max(1);
            (to(entry.at.w), to(entry.at.h))
        };
        let (w, h) = (entry.at.w.max(1) as f32, entry.at.h.max(1) as f32);
        let small = self.previews(x)[0].w as f32 / self.area.w as f32;
        let large = if self.is_here(i) {
            entry.place.w as f32 / w
        } else {
            let fits = (self.area.w as f32 / 4. / w).min(self.area.h as f32 / 3. / h);
            fits.min(0.9)
        };
        self.drag = Some(Drag {
            window: entry.window,
            from: (px, py),
            at: (px, py),
            held: (
                ((px - r.x) as f32 / r.w.max(1) as f32).clamp(0., 1.),
                ((py - r.y) as f32 / r.h.max(1) as f32).clamp(0., 1.),
            ),
            large: shape(large),
            small: shape(small),
            going: false,
            down: Instant::now(),
        });
    }

    /// Where a dragged window would go: a desktop's picture, the place for
    /// a new one, or, below the panel, the desktop shown.
    fn target(&self, x: &X, window: Window, at: (i32, i32)) -> Option<Spot> {
        let on = self.entries[self.index(window)?].desktop;
        let to = self.landing(x, at)?;
        (to == Spot::Add || on.map(Spot::Desktop) != Some(to)).then_some(to)
    }

    /// The same for one that is not here yet.
    fn landing(&self, x: &X, (px, py): (i32, i32)) -> Option<Spot> {
        let (w, h) = (self.area.w, self.area.h);
        if !(0..w).contains(&px) || !(0..h).contains(&py) {
            // Over another monitor.
            return None;
        }
        match self.spot(x, px, py) {
            Some(Spot::Desktop(n) | Spot::Remove(n)) => Some(Spot::Desktop(n)),
            Some(Spot::Add) => Some(Spot::Add),
            _ if py > self.panel_height(x) => Some(Spot::Desktop(self.current)),
            _ => None,
        }
    }

    /// Whether this is a point (of the root) here.
    pub fn is_at(&self, at: (i32, i32)) -> bool {
        self.area.contains(at)
    }

    pub fn is_dragged(&self) -> bool {
        self.drags()
    }

    /// Shows the window dragged in the overview of another monitor, or none.
    pub fn visit(&mut self, x: &X, source: Option<&Overview>) -> Result<()> {
        let ready = matches!(self.phase, Phase::Open) && self.change.is_none();
        let area = self.area;
        let drag = source.filter(|_| ready).and_then(|source| {
            let mut drag = source.drag.filter(|d| d.going)?;
            drag.at.0 += source.area.x - area.x;
            drag.at.1 += source.area.y - area.y;
            let r = self.lifted(x, &drag);
            let seen = r.x < area.w && r.x + r.w > 0 && r.y < area.h && r.y + r.h > 0;
            seen.then_some(drag)
        });
        let shot = match (self.guest.take(), &drag) {
            (None, None) => return Ok(()),
            (Some(old), Some(new)) if old.drag.window == new.window => {
                if old.drag.at == new.at {
                    self.guest = Some(old);
                    return Ok(());
                }
                old.shot
            }
            (old, _) => {
                if let Some(shot) = old.and_then(|g| g.shot) {
                    x.forget(shot)?;
                }
                let shown = drag.and_then(|d| {
                    let source = source?;
                    source.entries[source.index(d.window)?].shot.as_ref()
                });
                shown.map(|shot| x.copy(shot)).transpose()?.flatten()
            }
        };
        self.hover = drag.and_then(|d| self.landing(x, d.at));
        self.guest = drag.map(|drag| Guest { drag, shot });
        self.paint(x)
    }

    /// Whether a window let go of at this point (of the root) finds a place.
    pub fn takes(&self, x: &X, at: (i32, i32)) -> bool {
        let at = (at.0 - self.area.x, at.1 - self.area.y);
        let ready = matches!(self.phase, Phase::Open) && self.change.is_none();
        ready && self.landing(x, at).is_some()
    }

    /// Gives away the window dragged, let go of at `at` here.
    pub fn hand_over(&mut self, x: &X, at: (i32, i32)) -> Result<Option<Handed>> {
        let Some(mut drag) = self.drag.take() else {
            return Ok(None);
        };
        drag.at = at;
        let Some(i) = self.index(drag.window) else {
            return Ok(None);
        };
        let entry = self.entries.remove(i);
        let all = 0..self.entries.len();
        self.waiting = all.filter(|&i| self.unread(i)).collect();
        self.hover = None;
        let from = self.places();
        self.settle(x, from);
        self.paint(x)?;
        let from = self.area;
        Ok(Some(Handed { entry, drag, from }))
    }

    /// Takes a window from another monitor: there it goes.
    pub fn receive(&mut self, x: &X, handed: Handed) -> Result<()> {
        let Handed {
            mut entry,
            mut drag,
            from: old,
        } = handed;
        if let Some(shot) = self.guest.take().and_then(|g| g.shot) {
            x.forget(shot)?;
        }
        drag.at.0 += old.x - self.area.x;
        drag.at.1 += old.y - self.area.y;
        let lifted = self.lifted(x, &drag);
        let window = drag.window;
        let to = self.landing(x, drag.at);
        let at = carried_over(entry.at, old, self.area);
        x.put(window, at, (at.w, at.h) != (entry.at.w, entry.at.h))?;
        entry.at = at;
        entry.place = at;
        entry.shown = None;
        let (count, minimized) = (self.desks.names.len(), entry.minimized);
        // The new one comes last.
        entry.desktop = Some(match to {
            Some(Spot::Desktop(n)) => n,
            Some(Spot::Add) => count,
            _ => self.current,
        });
        let mut from = self.places();
        from.push((window, lifted));
        let desktop = entry.desktop.unwrap_or(self.current);
        self.entries
            .insert(if minimized { 0 } else { self.entries.len() }, entry);
        let all = 0..self.entries.len();
        self.waiting = all.filter(|&i| self.unread(i)).collect();
        self.hover = None;
        // What was held for the other is seen when this is done.
        self.held = false;
        if !minimized {
            x.lift(window)?;
        }
        if to == Some(Spot::Add) {
            return self.change(x, None, Some(window));
        }
        self.moved = Some((Instant::now(), window));
        self.received = true;
        self.settle(x, from);
        send(x, window, self.desks.numbers[desktop])?;
        self.paint(x)
    }

    /// Ends a drag with nothing done. False if there was none.
    pub fn put_back(&mut self, x: &X) -> Result<bool> {
        let Some(drag) = self.drag.take_if(|d| d.going) else {
            return Ok(false);
        };
        self.hover = None;
        self.slide = Some(Slide {
            since: Instant::now(),
            from: vec![(drag.window, self.lifted(x, &drag))],
        });
        self.paint(x)?;
        Ok(true)
    }

    fn drop(&mut self, x: &X, drag: Drag) -> Result<()> {
        let window = drag.window;
        let target = self.target(x, window, drag.at);
        let lifted = self.lifted(x, &drag);
        self.drag = Some(drag);
        match (target, self.index(window)) {
            (Some(Spot::Desktop(to)), Some(i)) => {
                self.drag = None;
                self.hover = None;
                let mut from = self.places();
                from.retain(|(w, _)| *w != window);
                from.push((window, lifted));
                self.entries[i].desktop = Some(to);
                self.moved = Some((Instant::now(), window));
                if !self.entries[i].minimized {
                    // Over those there, or it might not be seen to come.
                    let entry = self.entries.remove(i);
                    self.entries.push(entry);
                    let all = 0..self.entries.len();
                    self.waiting = all.filter(|&i| self.unread(i)).collect();
                    x.lift(window)?;
                }
                self.settle(x, from);
                send(x, window, self.desks.numbers[to])?;
                self.paint(x)
            }
            (Some(Spot::Add), Some(_)) => {
                self.put_back(x)?;
                self.change(x, None, Some(window))
            }
            _ => self.put_back(x).map(|_| ()),
        }
    }

    /// The button is up again.
    pub fn release(&mut self, x: &X, px: i32, py: i32) -> Result<()> {
        match self.drag.take() {
            Some(mut drag) if drag.going || self.far(x, &drag, (px, py)) => {
                drag.at = (px, py);
                drag.going = true;
                self.drop(x, drag)
            }
            _ => self.click(x, px, py),
        }
    }

    fn far(&self, x: &X, drag: &Drag, at: (i32, i32)) -> bool {
        let off = (at.0 - drag.from.0).abs().max((at.1 - drag.from.1).abs());
        off >= x.px(DRAG)
    }

    /// Follows the pointer (root coordinates).
    pub fn follow(&mut self, x: &X, at: (i32, i32), buttons: u16) -> Result<()> {
        const FIRST: u16 = 1 << 8;
        if !matches!(self.phase, Phase::Open) || self.change.is_some() {
            return Ok(());
        }
        let at = (at.0 - self.area.x, at.1 - self.area.y);
        if let Some(mut drag) = self.drag.take() {
            if buttons & FIRST != 0 {
                drag.down = Instant::now();
            } else if drag.down.elapsed() > LOST {
                // Let go of where it is not told, over the dock.
                self.drag = Some(drag);
                self.put_back(x)?;
                self.drag = None;
                return Ok(());
            }
            let going = drag.going || self.far(x, &drag, at);
            let new = going != drag.going || (going && drag.at != at);
            drag.going = going;
            if going {
                drag.at = at;
            }
            let window = drag.window;
            self.drag = Some(drag);
            if new {
                self.hover = self.target(x, window, at);
                self.paint(x)?;
            }
            return Ok(());
        }
        if self.guest.is_some() {
            return Ok(());
        }
        let hover = self.spot(x, at.0, at.1);
        if hover != self.hover {
            self.hover = hover;
            self.paint(x)?;
        }
        Ok(())
    }

    fn click(&mut self, x: &X, px: i32, py: i32) -> Result<()> {
        // What is seen is about to change.
        if self.change.is_some() {
            return Ok(());
        }
        let choice = match self.spot(x, px, py) {
            Some(Spot::Entry(i)) => Choice::Window(self.entries[i].window),
            Some(Spot::Desktop(i)) if i != self.current => Choice::Desktop(self.desks.numbers[i]),
            Some(Spot::Remove(i)) if matches!(self.phase, Phase::Open) => {
                return self.change(x, Some(i), None);
            }
            Some(Spot::Add) if matches!(self.phase, Phase::Open) => {
                return self.change(x, None, None);
            }
            Some(Spot::Remove(_) | Spot::Add) => return Ok(()),
            _ => Choice::Nothing,
        };
        self.leave(x, choice, true)
    }

    pub fn close(self, x: &X, album: &mut Album) -> Result<()> {
        x.c.ungrab_keyboard(x11rb::CURRENT_TIME)?;
        for entry in self.entries {
            if entry.shot.is_some() {
                album.keep(x, entry.window, entry.shot)?;
            }
        }
        let guest = self.guest.and_then(|g| g.shot);
        for shot in self.backdrop.map(|b| b.0).into_iter().chain(guest) {
            x.forget(shot)?;
        }
        album.pause();
        x.c.free_pixmap(self.buffer)?;
        x.c.destroy_window(self.id)?;
        Ok(())
    }
}

/// Asks for a window to go to a desktop, as pagers do.
fn send(x: &X, window: Window, desktop: usize) -> Result<()> {
    const PAGER: u32 = 2;
    let data = [desktop as u32, PAGER, 0, 0, 0];
    x.ask(window, x.a._NET_WM_DESKTOP, data)
}

/// What of `r` is within `clip`.
fn cut(r: Rectangle, clip: Rectangle) -> Rectangle {
    let ends = |r: &Rectangle| {
        let (x, y) = (i32::from(r.x), i32::from(r.y));
        (x, y, x + i32::from(r.width), y + i32::from(r.height))
    };
    let (a, b) = (ends(&r), ends(&clip));
    let (x, y) = (a.0.max(b.0), a.1.max(b.1));
    rect(x, y, a.2.min(b.2) - x, a.3.min(b.3) - y)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: Area = Area {
        x: 100,
        y: 50,
        w: 1600,
        h: 800,
    };

    fn apart(places: &[Area]) -> bool {
        places.iter().enumerate().all(|(i, a)| {
            places[i + 1..].iter().all(|b| {
                a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y
            })
        })
    }

    #[test]
    fn windows_fit_apart_and_keep_their_shape() {
        for count in 1..30 {
            let sizes: Vec<_> = (0..count)
                .map(|i| (400 + 317 * (i % 5), 300 + 211 * (i % 4)))
                .collect();
            let places = arrange(&sizes, ROOM, 30, 20);
            assert_eq!(places.len(), sizes.len());
            assert!(apart(&places), "{places:?}");
            for (p, s) in places.iter().zip(&sizes) {
                assert!(p.x >= ROOM.x && p.x + p.w <= ROOM.x + ROOM.w, "{p:?}");
                assert!(p.y >= ROOM.y && p.y + p.h <= ROOM.y + ROOM.h, "{p:?}");
                let (was, is) = (s.0 as f32 / s.1 as f32, p.w as f32 / p.h as f32);
                assert!((was / is - 1.).abs() < 0.05, "{was} {is}");
            }
        }
    }

    #[test]
    fn a_window_under_another_is_hidden() {
        let at = |x, y, w, h| Area { x, y, w, h };
        let (large, inside) = (at(1697, 191, 1878, 934), at(1810, 198, 1440, 910));
        assert!(any_hidden(&[inside, large]));
        assert!(!any_hidden(&[large, inside]), "on top of it");
        assert!(!any_hidden(&[at(0, 0, 100, 100), at(50, 0, 100, 100)]));
        // By two together.
        let halves = [at(0, 0, 50, 100), at(50, 0, 50, 100)];
        assert!(any_hidden(&[at(0, 0, 100, 100), halves[0], halves[1]]));
        assert!(!any_hidden(&[]));
    }

    #[test]
    fn a_small_window_is_not_enlarged() {
        let places = arrange(&[(200, 100)], ROOM, 30, 20);
        assert_eq!((places[0].w, places[0].h), (180, 90));
        assert!(arrange(&[], ROOM, 30, 20).is_empty());
    }

    #[test]
    fn a_monitors_picture_has_things_where_they_are() {
        let monitor = Area {
            x: 1000,
            y: 0,
            w: 2000,
            h: 1000,
        };
        let to = Area {
            x: 50,
            y: 10,
            w: 200,
            h: 100,
        };
        assert_eq!(mapped(monitor, monitor, to), to);
        let window = Area {
            x: 1500,
            y: 100,
            w: 400,
            h: 300,
        };
        let small = mapped(window, monitor, to);
        assert_eq!((small.x, small.y, small.w, small.h), (100, 20, 40, 30));
        assert_eq!(between(small, window, 0.), small);
        assert_eq!(between(small, window, 1.), window);
    }

    #[test]
    fn a_window_has_its_place_on_another_monitor() {
        let area = |x, y, w, h| Area { x, y, w, h };
        let (from, to) = (area(0, 0, 1000, 800), area(1000, 100, 500, 600));
        let over = |at| {
            let r = carried_over(at, from, to);
            (r.x, r.y, r.w, r.h)
        };
        assert_eq!(over(area(50, 60, 300, 200)), (1050, 160, 300, 200));
        // Not past the edges, and no larger than it.
        assert_eq!(over(area(900, 700, 300, 200)), (1200, 500, 300, 200));
        assert_eq!(over(area(-20, 0, 900, 700)), (1000, 100, 500, 600));
    }

    #[test]
    fn many_desktops_get_smaller_pictures() {
        for count in 1..20 {
            let all = previews(count, ROOM, 1600, 20, 160);
            assert_eq!(all.len(), count);
            assert!(apart(&all), "{all:?}");
            assert!(all[0].x >= 0 && all[count - 1].x + all[count - 1].w <= 1600);
        }
        assert_eq!(previews(2, ROOM, 1600, 20, 160)[0].h, 160);
    }
}
