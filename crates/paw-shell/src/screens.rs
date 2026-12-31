//! The monitors, as the shell places its windows on them. GPUI's displays
//! are not enough: on X11 it has one for all monitors.
//!
//! PawShell is made for a single monitor. With several it is to be usable,
//! no more: a desktop on each, one dock that goes where it is called.

use gpui::{App, Bounds, DisplayId, Pixels, Point, WindowKind, point, px, size};

use crate::platform::{self, Frame, Monitor, ShellRole};

#[derive(Clone, Copy, Debug)]
pub struct Screen {
    /// The platform's name for it ([`Monitor::id`]).
    pub monitor: u64,
    display: DisplayId,
    bounds: Bounds<Pixels>,
}

impl Screen {
    /// The GPUI display it is on.
    pub fn id(&self) -> DisplayId {
        self.display
    }

    pub fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }

    /// What to open a panel of the shell as, for it to come at `origin`: a
    /// pop-up, but on Wayland, where only a layer can be placed (from the
    /// corner of its display, which there is this monitor).
    pub fn panel(&self, role: ShellRole, origin: Point<Pixels>) -> WindowKind {
        platform::panel(role, origin - self.bounds.origin)
    }
}

/// All of them, the primary first.
pub fn all(cx: &App) -> Vec<Screen> {
    let displays = cx.displays();
    let mut monitors = platform::monitors();
    monitors.sort_by_key(|m| !m.primary);
    let placed = |m: &Monitor| {
        let own = displays
            .iter()
            .find(|d| platform::display_number(d.as_ref()) == m.display);
        let display = own.cloned().or_else(|| cx.primary_display())?;
        let whole = display.bounds();
        let scale = platform::screen_scale()
            .unwrap_or_else(|| (m.whole.2 as f32 / f32::from(whole.size.width)).max(0.1));
        let to = |v: i32| px(v as f32 / scale);
        Some(Screen {
            monitor: m.id,
            display: display.id(),
            bounds: Bounds {
                origin: point(to(m.rect.0), to(m.rect.1)),
                size: size(to(m.rect.2), to(m.rect.3)),
            },
        })
    };
    let found: Vec<Screen> = monitors.iter().filter_map(placed).collect();
    if !found.is_empty() {
        return found;
    }
    // The platform does not say: GPUI's then.
    let primary = cx.primary_display().map(|d| d.id());
    let mut found: Vec<Screen> = (displays.iter())
        .map(|d| Screen {
            monitor: d.id().into(),
            display: d.id(),
            bounds: d.bounds(),
        })
        .collect();
    found.sort_by_key(|s| Some(s.display) != primary);
    found
}

pub fn primary(cx: &App) -> Option<Screen> {
    all(cx).first().copied()
}

/// The one with a point of the screen, else the primary.
pub fn at(point: Point<Pixels>, cx: &App) -> Option<Screen> {
    let all = all(cx);
    let there = all.iter().find(|s| s.bounds.contains(&point));
    there.or(all.first()).copied()
}

/// The one with the pointer: what is opened comes there.
pub fn here(cx: &App) -> Option<Screen> {
    let all = all(cx);
    let id = platform::cursor_position().and_then(under);
    let there = all.iter().find(|s| Some(s.monitor) == id);
    there.or(all.first()).copied()
}

/// The monitor with a point (physical px).
pub fn under((x, y): (i32, i32)) -> Option<u64> {
    let holds = |m: &&Monitor| {
        let r = m.rect;
        x >= r.0 && x < r.0 + r.2 && y >= r.1 && y < r.1 + r.3
    };
    platform::monitors().iter().find(holds).map(|m| m.id)
}

/// Where a monitor is (physical px); `None` is the primary one.
pub fn frame(monitor: Option<u64>) -> Option<Frame> {
    let all = platform::monitors();
    let it = |m: &&Monitor| monitor.map_or(m.primary, |id| m.id == id);
    all.iter().find(it).map(|m| m.rect)
}

pub fn primary_id() -> Option<u64> {
    platform::monitors()
        .iter()
        .find(|m| m.primary)
        .map(|m| m.id)
}
