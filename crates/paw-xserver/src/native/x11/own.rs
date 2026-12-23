//! Virtual desktops of single monitors, where the window manager has only
//! ones that span all (Openbox and most others). Each of its desktops is
//! given to a monitor here. The windows of the desktops shown are on all of
//! the window manager's desktops ("sticky"), so what one monitor changes to
//! is nothing to the others; the rest are on their own, out of sight. Where
//! a window belongs is kept with it (`_PAW_DESKTOP`), and which desktop is
//! whose on the root: both outlive the shell.
//!
//! With one monitor there is nothing of this: windows are where the window
//! manager has them.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _, EventMask,
    PropMode, Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::{Atoms, PAGER, monitors_of, words};
use crate::native::{OwnDesktops, Rect};

/// On all desktops.
const ALL: u32 = u32::MAX;
/// The window manager has done by then what it was asked, or will not.
const LATE: Duration = Duration::from_millis(1500);

/// Which desktop is whose. Monitors are known by RandR's names (atoms).
#[derive(Clone, Debug, Default, PartialEq)]
struct Share {
    /// The monitor of each desktop.
    of: Vec<u32>,
    /// The desktop each monitor shows, the primary one's first.
    shown: Vec<(u32, u32)>,
}

impl Share {
    fn is_shown(&self, desktop: u32) -> bool {
        self.shown.iter().any(|s| s.1 == desktop)
    }

    fn shown_on(&self, monitor: u32) -> Option<u32> {
        let found = self.shown.iter().find(|s| s.0 == monitor);
        found.map(|s| s.1)
    }

    fn show(&mut self, desktop: u32) {
        let monitor = self.of.get(desktop as usize);
        if let Some(shown) = (self.shown.iter_mut()).find(|s| Some(&s.0) == monitor) {
            shown.1 = desktop;
        }
    }

    /// As these monitors have it (the primary one first), with `count`
    /// desktops: each monitor has one at least, so there may be more after.
    /// Also tells the desktops of monitors that are gone, those shown there
    /// first told apart.
    fn fitted(&self, monitors: &[u32], count: usize) -> (Share, Gone) {
        let known: Vec<u32> = self.shown.iter().map(|s| s.0).collect();
        // Others in place of those gone are the same, changed.
        let gone = known.iter().filter(|m| !monitors.contains(m)).copied();
        let new = monitors.iter().filter(|m| !known.contains(m)).copied();
        let renamed: Vec<(u32, u32)> = gone.zip(new).collect();
        let now = |m: u32| {
            let other = renamed.iter().find(|r| r.0 == m).map_or(m, |r| r.1);
            monitors.contains(&other).then_some(other)
        };
        let mut left = Gone::default();
        let mut of = Vec::new();
        for (desktop, &m) in self.of.iter().enumerate().take(count) {
            if now(m).is_none() {
                left.all.push(desktop as u32);
            }
            of.push(now(m).unwrap_or(monitors[0]));
        }
        let without = |of: &[u32]| monitors.iter().copied().find(|m| !of.contains(m));
        while of.len() < count {
            // Those there were are the primary one's, before others get any.
            let first = self.of.is_empty() || of.is_empty();
            let next = without(&of).filter(|_| !first);
            of.push(next.unwrap_or(monitors[0]));
        }
        while let Some(monitor) = without(&of) {
            of.push(monitor);
        }
        let mut shown = Vec::new();
        for &monitor in monitors {
            let was = (self.shown.iter()).find(|s| now(s.0) == Some(monitor));
            let was = was.map(|s| s.1);
            let first = || of.iter().position(|&m| m == monitor).unwrap_or(0) as u32;
            let still = was.filter(|&d| of.get(d as usize) == Some(&monitor));
            shown.push((monitor, still.unwrap_or_else(first)));
        }
        left.shown = (self.shown.iter())
            .filter(|s| now(s.0).is_none())
            .map(|s| s.1)
            .collect();
        (Share { of, shown }, left)
    }

    /// Takes a desktop away; the one its windows go to, by the numbers
    /// there are then. A monitor's only one stays.
    fn remove(&mut self, desktop: u32) -> Option<u32> {
        let at = desktop as usize;
        let monitor = *self.of.get(at)?;
        let mut others: Vec<u32> = (0..self.of.len() as u32)
            .filter(|&d| d != desktop && self.of[d as usize] == monitor)
            .collect();
        // The one shown, else that before it, else the first.
        let shown = self.shown_on(monitor).filter(|&d| d != desktop);
        let before = others.iter().rev().find(|&&d| d < desktop).copied();
        let to = shown.or(before).or_else(|| others.drain(..).next())?;
        self.of.remove(at);
        for shown in &mut self.shown {
            if shown.1 == desktop {
                shown.1 = to;
            }
            shown.1 = without(shown.1, desktop);
        }
        Some(without(to, desktop))
    }

    fn write(&self) -> Vec<u32> {
        let shown = self.shown.iter().flat_map(|s| [s.0, s.1]);
        let count = [self.of.len() as u32];
        count
            .into_iter()
            .chain(self.of.iter().copied())
            .chain(shown)
            .collect()
    }

    fn read(words: &[u32]) -> Option<Share> {
        let (&count, rest) = words.split_first()?;
        let (of, shown) = rest.split_at_checked(count as usize)?;
        let shown = shown.as_chunks::<2>().0.iter().map(|s| (s[0], s[1]));
        Some(Share {
            of: of.to_vec(),
            shown: shown.collect(),
        })
    }
}

/// A desktop's number once `gone` is not there.
fn without(desktop: u32, gone: u32) -> u32 {
    desktop - u32::from(desktop > gone)
}

/// Desktops whose monitors are gone.
#[derive(Debug, Default, PartialEq)]
struct Gone {
    all: Vec<u32>,
    /// Those that were on them.
    shown: Vec<u32>,
}

#[derive(Default)]
struct State {
    /// None with one monitor, or where the window manager has its own.
    share: Option<Share>,
    /// As it was last kept on the root.
    kept: Option<Share>,
    monitors: Vec<(u32, Rect)>,
    /// Where windows belong.
    homes: HashMap<Window, u32>,
    /// The desktop the window manager had each on, when last looked at.
    seen: HashMap<Window, u32>,
    /// What it was asked for and may not have done yet.
    current: Option<(u32, Instant)>,
    count: Option<(u32, Instant)>,
    /// It does not make as many desktops as are needed.
    refused: bool,
}

/// A window as the window manager has it.
struct Placed {
    id: Window,
    on: u32,
    /// As kept with it.
    kept: Option<u32>,
    home: u32,
    middle: (i32, i32),
}

pub(super) struct Keeper {
    conn: RustConnection,
    root: Window,
    atoms: Atoms,
    randr: bool,
    state: Mutex<State>,
}

fn pending(asked: &mut Option<(u32, Instant)>, now: u32) -> u32 {
    match *asked {
        Some((value, since)) if value != now && since.elapsed() < LATE => value,
        _ => {
            *asked = None;
            now
        }
    }
}

impl Keeper {
    pub(super) fn connect(name: Option<&str>, atoms: Atoms, randr: bool) -> anyhow::Result<Self> {
        let (conn, screen) = x11rb::connect(name)?;
        let root = conn.setup().roots[screen].root;
        Ok(Self {
            conn,
            root,
            atoms,
            randr,
            state: Mutex::default(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The desktops' monitors, by their places in `Native::monitors`, and
    /// the desktop used last.
    pub(super) fn desktops(&self) -> Option<(OwnDesktops, Option<u32>)> {
        let state = self.state();
        let share = state.share.as_ref()?;
        let place = |m: &u32| state.monitors.iter().position(|known| known.0 == *m);
        Some((
            OwnDesktops {
                monitors: share.of.iter().map(place).collect::<Option<_>>()?,
                shown: share.shown.iter().map(|s| s.1).collect(),
            },
            state.current.map(|c| c.0),
        ))
    }

    /// The desktop a window belongs to, if that is decided here.
    pub(super) fn home(&self, window: Window) -> Option<u32> {
        self.state().homes.get(&window).copied()
    }

    /// The methods here tell whether they did it: else it is the window
    /// manager's to do.
    pub(super) fn switch(&self, desktop: u32) -> bool {
        {
            let mut state = self.state();
            let Some(share) = &mut state.share else {
                return false;
            };
            if desktop as usize >= share.of.len() {
                return true;
            }
            share.show(desktop);
            state.current = Some((desktop, Instant::now()));
        }
        self.settle(Some(desktop));
        true
    }

    /// Whatever was asked here has reached the display after this.
    pub(super) fn sync(&self) {
        if let Ok(asked) = self.conn.get_input_focus() {
            let _ = asked.reply();
        }
    }

    pub(super) fn send(&self, window: Window, desktop: u32) -> bool {
        {
            let mut state = self.state();
            let Some(share) = &state.share else {
                return false;
            };
            if desktop as usize >= share.of.len() {
                return true;
            }
            state.homes.insert(window, desktop);
        }
        self.keep(window, desktop);
        self.settle(None);
        true
    }

    /// Adds one to a monitor, by its place in `Native::monitors`.
    pub(super) fn add(&self, monitor: usize) -> bool {
        {
            let mut state = self.state();
            let name = state.monitors.get(monitor).map(|m| m.0);
            let (Some(name), Some(share)) = (name, &mut state.share) else {
                return false;
            };
            share.of.push(name);
            let count = share.of.len() as u32;
            state.count = Some((count, Instant::now()));
            self.ask(self.root, self.atoms._NET_NUMBER_OF_DESKTOPS, count);
        }
        self.settle(None);
        true
    }

    pub(super) fn remove(&self, desktop: u32) -> bool {
        if self.state().share.is_none() {
            return false;
        }
        self.arrange(None, Some(desktop));
        true
    }

    pub(super) fn is_active(&self) -> bool {
        self.state().share.is_some()
    }

    fn ask(&self, window: Window, message: u32, value: u32) {
        let data = [value, PAGER, 0, 0, 0];
        let event = ClientMessageEvent::new(32, window, message, data);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        if let Ok(sent) = self.conn.send_event(false, self.root, mask, event) {
            sent.ignore_error();
        }
    }

    /// Keeps with a window where it belongs.
    fn keep(&self, window: Window, home: u32) {
        let (kept, kind) = (self.atoms._PAW_DESKTOP, AtomEnum::CARDINAL);
        let sent = (self.conn).change_property32(PropMode::REPLACE, window, kept, kind, &[home]);
        if let Ok(sent) = sent {
            sent.ignore_error();
        }
    }

    fn root_words(&self, property: u32) -> Vec<u32> {
        let asked = (self.conn).get_property(false, self.root, property, AtomEnum::ANY, 0, 1 << 16);
        (asked.ok().and_then(|c| c.reply().ok())).map_or(Vec::new(), |r| words(&r))
    }

    /// The windows that are on some desktop, bottom to top, with what is
    /// known of them.
    fn windows(&self) -> Vec<Placed> {
        let a = &self.atoms;
        let mut ids = self.root_words(a._NET_CLIENT_LIST_STACKING);
        if ids.is_empty() {
            ids = self.root_words(a._NET_CLIENT_LIST);
        }
        let asked: Vec<_> = (ids.into_iter())
            .filter_map(|id| {
                let get = |property| {
                    let any = AtomEnum::ANY;
                    self.conn.get_property(false, id, property, any, 0, 32).ok()
                };
                let kind = get(a._NET_WM_WINDOW_TYPE)?;
                let (on, kept) = (get(a._NET_WM_DESKTOP)?, get(a._PAW_DESKTOP)?);
                let size = self.conn.get_geometry(id).ok()?;
                let corner = self.conn.translate_coordinates(id, self.root, 0, 0).ok()?;
                Some((id, kind, on, kept, size, corner))
            })
            .collect();
        let mut found = Vec::new();
        for (id, kind, on, kept, size, corner) in asked {
            let (kind, on, kept) = (kind.reply(), on.reply(), kept.reply());
            let (size, corner) = (size.reply(), corner.reply());
            let (Ok(kind), Ok(on), Ok(kept), Ok(size), Ok(corner)) = (kind, on, kept, size, corner)
            else {
                continue;
            };
            let kind = words(&kind);
            if kind.contains(&a._NET_WM_WINDOW_TYPE_DESKTOP)
                || kind.contains(&a._NET_WM_WINDOW_TYPE_DOCK)
            {
                continue;
            }
            let Some(&on) = words(&on).first() else {
                continue;
            };
            let kept = words(&kept).first().copied();
            found.push(Placed {
                id,
                on,
                kept,
                home: on,
                middle: (
                    i32::from(corner.dst_x) + i32::from(size.width) / 2,
                    i32::from(corner.dst_y) + i32::from(size.height) / 2,
                ),
            });
        }
        found
    }

    /// Whether desktops are to be shared out here: the window manager can do
    /// what is asked of it, and has none of single monitors itself.
    fn wanted(&self) -> bool {
        let a = &self.atoms;
        let supported = self.root_words(a._NET_SUPPORTED);
        let corners = self.root_words(a._NET_DESKTOP_VIEWPORT);
        let corners = corners.as_chunks::<2>().0;
        [
            a._NET_WM_ACTION_CHANGE_DESKTOP,
            a._NET_WM_DESKTOP,
            a._NET_NUMBER_OF_DESKTOPS,
            a._NET_CURRENT_DESKTOP,
        ]
        .iter()
        .all(|needed| supported.contains(needed))
            && corners.iter().all(|c| *c == corners[0])
    }

    /// Looks at what the window manager has now, and puts everything where
    /// it belongs. `to`: the desktop to go to.
    fn settle(&self, to: Option<u32>) {
        self.arrange(to, None);
    }

    fn arrange(&self, to: Option<u32>, remove: Option<u32>) {
        let mut guard = self.state();
        let state = &mut *guard;
        let a = &self.atoms;
        let first = |property| self.root_words(property).first().copied();
        let (Some(count), Some(current)) = (
            first(a._NET_NUMBER_OF_DESKTOPS).filter(|&n| n > 0),
            first(a._NET_CURRENT_DESKTOP),
        ) else {
            return;
        };
        let monitors = monitors_of(&self.conn, self.root, self.randr);
        let names: Vec<u32> = monitors.iter().map(|m| m.0).collect();
        let before = match &state.share {
            Some(share) => Some(share.clone()),
            // Of the shell before this one.
            None => Share::read(&self.root_words(a._PAW_MONITOR_DESKTOPS)),
        };
        let several = names.len() > 1 && !state.refused && self.wanted();
        if names.is_empty() || (!several && before.is_none()) {
            state.monitors = monitors;
            return;
        }
        let asked = state.count.map(|c| c.0);
        let known = pending(&mut state.count, count);
        if asked.is_some_and(|n| n > count) && state.count.is_none() {
            log::warn!("the window manager makes no more desktops: they span all monitors");
            state.refused = true;
        }
        let several = several && !state.refused;
        let mut used = pending(&mut state.current, current);

        // Whose desktops are whose.
        let first_time = before.is_none();
        let keep = if several { &names[..] } else { &names[..1] };
        let (mut share, gone) = before.unwrap_or_default().fitted(keep, known as usize);
        if first_time || !(share.is_shown(used) || gone.all.contains(&used)) {
            // The window manager went there by itself (for a window, or by
            // a key). Not so if its monitor went: those left stay as they
            // are.
            share.show(used);
        }

        // Which windows are of which.
        let mut windows = self.windows();
        let last = share.of.len() as u32 - 1;
        windows.retain_mut(|w| {
            let known = state.homes.get(&w.id).copied().or(w.kept);
            let told = w.on != ALL && state.seen.get(&w.id) != Some(&w.on);
            w.home = match known {
                Some(home) if !told || Some(w.on) == known => home,
                // By its own wish it is everywhere.
                _ if w.on == ALL => return false,
                _ => w.on,
            }
            .min(last);
            true
        });
        for w in &mut windows {
            let left = gone.shown.contains(&w.home);
            if !left && !share.is_shown(w.home) {
                continue;
            }
            // In sight: of the monitor it is on.
            let on = (monitors.iter()).find(|(_, r)| {
                let (x, y) = (w.middle.0 - r.x, w.middle.1 - r.y);
                (0..r.w as i32).contains(&x) && (0..r.h as i32).contains(&y)
            });
            let on = on.map(|m| m.0).filter(|m| keep.contains(m));
            let on = on.or(left.then_some(keep[0]));
            if let Some(on) = on
                && (left || share.of[w.home as usize] != on)
                && let Some(home) = share.shown_on(on)
            {
                w.home = home;
            }
        }

        // One removed, and those of monitors gone that are empty.
        let empty = |d: &&u32| !windows.iter().any(|w| w.home == **d) && !share.is_shown(**d);
        let mut removed: Vec<u32> = gone.all.iter().filter(empty).copied().collect();
        removed.extend(remove);
        removed.sort_unstable();
        let mut shift = |share: &mut Share, desktop: u32| {
            if let Some(to) = share.remove(desktop) {
                let now = |d| match d == desktop {
                    true => to,
                    false => without(d, desktop),
                };
                for w in &mut windows {
                    w.home = now(w.home);
                }
                used = now(used);
            }
        };
        for &desktop in removed.iter().rev() {
            shift(&mut share, desktop);
        }

        // Now the window manager. More desktops first, fewer last.
        let wanted = share.of.len() as u32;
        let number = |more: bool| {
            if (more && wanted > known) || (!more && wanted < known) {
                self.ask(self.root, a._NET_NUMBER_OF_DESKTOPS, wanted);
            }
        };
        number(true);
        let shows = |w: &Placed| several && share.is_shown(w.home);
        for w in &windows {
            if w.kept != Some(w.home) && several {
                self.keep(w.id, w.home);
            }
            if shows(w) && w.on != ALL {
                self.ask(w.id, a._NET_WM_DESKTOP, ALL);
            }
        }
        // One of those shown is the window manager's.
        let next = to.filter(|&d| share.is_shown(d));
        let next = next.or(Some(used).filter(|&d| share.is_shown(d)));
        let next = next.unwrap_or(share.shown[0].1);
        // Asked already, and not done yet: once is enough.
        let going = to.is_none() && state.current.is_some_and(|c| c.0 == next);
        if next != current && !going {
            self.ask(self.root, a._NET_CURRENT_DESKTOP, next);
            state.current = Some((next, Instant::now()));
        }
        for w in &windows {
            if !shows(w) && w.on != w.home {
                self.ask(w.id, a._NET_WM_DESKTOP, w.home);
            }
            if !several && w.kept.is_some() {
                let _ = self.conn.delete_property(w.id, a._PAW_DESKTOP);
            }
        }
        number(false);
        if wanted != known {
            state.count = Some((wanted, Instant::now()));
        }

        state.seen = windows.iter().map(|w| (w.id, w.on)).collect();
        state.monitors = monitors;
        let kept = a._PAW_MONITOR_DESKTOPS;
        if several {
            state.homes = windows.iter().map(|w| (w.id, w.home)).collect();
            if state.kept.as_ref() != Some(&share) {
                let (mode, kind) = (PropMode::REPLACE, AtomEnum::CARDINAL);
                let _ = (self.conn).change_property32(mode, self.root, kept, kind, &share.write());
                state.kept = Some(share.clone());
            }
            state.share = Some(share);
        } else {
            state.homes.clear();
            state.seen.clear();
            (state.share, state.kept) = (None, None);
            let _ = self.conn.delete_property(self.root, kept);
        }
        let _ = self.conn.flush();
    }

    /// Looks after the desktops for as long as the display is there, and
    /// calls `changed` when they did.
    pub(super) fn watch(&self, changed: &dyn Fn()) -> anyhow::Result<()> {
        let (c, a) = (&self.conn, &self.atoms);
        let mask = EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY;
        let select = ChangeWindowAttributesAux::new().event_mask(mask);
        c.change_window_attributes(self.root, &select)?.check()?;
        if self.randr {
            c.randr_select_input(self.root, randr::NotifyMask::SCREEN_CHANGE)?;
        }
        let mut followed: Vec<Window> = Vec::new();
        let mut follow = || {
            let all = self.root_words(a._NET_CLIENT_LIST);
            for window in all.iter().filter(|w| !followed.contains(w)) {
                if let Ok(sent) = c.change_window_attributes(*window, &select) {
                    sent.ignore_error();
                }
            }
            followed = all;
        };
        follow();
        self.settle(None);
        changed();
        loop {
            let mut next = Some(c.wait_for_event()?);
            let (mut told, mut moved, mut listed) = (false, false, false);
            let (mut screens, mut waited) = (false, false);
            while let Some(event) = next {
                match event {
                    Event::PropertyNotify(e) if e.window == self.root => {
                        told |= [
                            a._NET_CURRENT_DESKTOP,
                            a._NET_NUMBER_OF_DESKTOPS,
                            a._NET_DESKTOP_NAMES,
                            a._NET_DESKTOP_VIEWPORT,
                            a._NET_SUPPORTED,
                        ]
                        .contains(&e.atom);
                        listed |= e.atom == a._NET_CLIENT_LIST;
                    }
                    Event::PropertyNotify(e) => told |= e.atom == a._NET_WM_DESKTOP,
                    Event::ConfigureNotify(e) if e.window == self.root => screens = true,
                    Event::RandrScreenChangeNotify(_) => screens = true,
                    Event::ConfigureNotify(_) => moved = true,
                    _ => {}
                }
                next = c.poll_for_event()?;
                if next.is_none() && (screens || (moved && !told)) && !waited {
                    // A window on its way comes as many, and monitors go
                    // one by one before others are there.
                    std::thread::sleep(Duration::from_millis(if screens { 250 } else { 100 }));
                    waited = true;
                    next = c.poll_for_event()?;
                }
            }
            told |= screens;
            if listed {
                follow();
            }
            if told || moved || listed {
                let before = self.state().share.clone();
                self.settle(None);
                if told || before != self.state().share {
                    changed();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: u32 = 10;
    const RIGHT: u32 = 20;
    const THIRD: u32 = 30;

    fn share(of: &[u32], shown: &[(u32, u32)]) -> Share {
        Share {
            of: of.to_vec(),
            shown: shown.to_vec(),
        }
    }

    #[test]
    fn a_second_monitor_gets_a_desktop() {
        // Those there were stay with the primary monitor.
        let (new, gone) = Share::default().fitted(&[LEFT, RIGHT], 2);
        assert_eq!(new, share(&[LEFT, LEFT, RIGHT], &[(LEFT, 0), (RIGHT, 2)]));
        assert_eq!(gone, Gone::default());
        // And it stays so.
        assert_eq!(new.fitted(&[LEFT, RIGHT], 3).0, new);
    }

    #[test]
    fn a_monitor_that_changed_keeps_its_desktops() {
        let old = share(&[LEFT, LEFT, RIGHT], &[(LEFT, 1), (RIGHT, 2)]);
        let (new, gone) = old.fitted(&[LEFT, THIRD], 3);
        assert_eq!(new, share(&[LEFT, LEFT, THIRD], &[(LEFT, 1), (THIRD, 2)]));
        assert_eq!(gone, Gone::default());
    }

    #[test]
    fn desktops_of_a_monitor_gone_are_told() {
        let old = share(&[LEFT, LEFT, RIGHT, RIGHT], &[(LEFT, 1), (RIGHT, 3)]);
        let (new, gone) = old.fitted(&[LEFT], 4);
        assert_eq!(new, share(&[LEFT; 4], &[(LEFT, 1)]));
        assert_eq!((gone.all, gone.shown), (vec![2, 3], vec![3]));
        // Two in one: another name, and the first is meant.
        let (new, gone) = old.fitted(&[THIRD], 4);
        assert_eq!(new, share(&[THIRD; 4], &[(THIRD, 1)]));
        assert_eq!((gone.all, gone.shown), (vec![2, 3], vec![3]));
    }

    #[test]
    fn others_may_add_and_remove_desktops() {
        let old = share(&[LEFT, RIGHT], &[(LEFT, 0), (RIGHT, 1)]);
        let (more, _) = old.fitted(&[LEFT, RIGHT], 3);
        assert_eq!(more.of, [LEFT, RIGHT, LEFT]);
        // Too few: there is one for each again.
        assert_eq!(old.fitted(&[LEFT, RIGHT], 1).0, old);
    }

    #[test]
    fn removes_any_but_a_monitors_only_one() {
        let mut s = share(&[LEFT, LEFT, RIGHT, LEFT], &[(LEFT, 1), (RIGHT, 2)]);
        assert_eq!(s.remove(2), None);
        // The one shown: the one before it takes its windows.
        assert_eq!(s.remove(1), Some(0));
        assert_eq!(s, share(&[LEFT, RIGHT, LEFT], &[(LEFT, 0), (RIGHT, 1)]));
        // The first of them: numbers move on.
        s.show(2);
        assert_eq!(s.remove(0), Some(1));
        assert_eq!(s, share(&[RIGHT, LEFT], &[(LEFT, 1), (RIGHT, 0)]));
        assert_eq!(s.remove(1), None);
        assert_eq!(s.remove(9), None);
    }

    #[test]
    fn is_kept_as_words() {
        let s = share(&[LEFT, LEFT, RIGHT], &[(LEFT, 1), (RIGHT, 2)]);
        assert_eq!(Share::read(&s.write()), Some(s));
        assert_eq!(Share::read(&[]), None);
        assert_eq!(Share::read(&[5, 1, 2]), None);
    }
}
