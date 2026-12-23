//! A menu of the program's own: what a corner does, and the tile's.

use anyhow::Result;
use x11rb::protocol::xproto::{ConnectionExt as _, Window};

use crate::corners::Area;
use crate::x::{Theme, X, rect, text_on};

const ROW: i32 = 26;
const PAD: i32 = 5;

pub struct Item {
    pub label: String,
    pub checked: bool,
    /// A line above it.
    pub apart: bool,
}

impl Item {
    pub fn new(label: impl Into<String>) -> Item {
        Item {
            label: label.into(),
            checked: false,
            apart: false,
        }
    }
}

pub struct Menu {
    pub id: Window,
    items: Vec<Item>,
    area: Area,
    theme: Theme,
    hover: Option<usize>,
    /// The buttons were seen up since it opened: the next press counts.
    armed: bool,
}

impl Menu {
    /// Opens with its upper left corner at `at`, or as near as it fits on
    /// the monitor there.
    pub fn open(x: &X, at: (i32, i32), width: i32, items: Vec<Item>) -> Result<Menu> {
        let gaps = items.iter().filter(|i| i.apart).count() as i32;
        let (w, h) = (
            x.px(width),
            x.px(items.len() as i32 * ROW + (gaps + 2) * PAD),
        );
        let monitors = x.monitors()?;
        let on = (monitors.iter().find(|m| m.contains(at))).unwrap_or(&monitors[0]);
        let area = Area {
            x: at.0.min(on.x + on.w - w - PAD).max(on.x),
            y: at.1.min(on.y + on.h - h - PAD).max(on.y),
            w,
            h,
        };
        let theme = x.theme();
        let surface = x.window(area, true, 0)?;
        x.name(surface.id, "HotCorners", "Hot Corners menu")?;
        surface.show()?;
        let menu = Menu {
            id: surface.id,
            items,
            area,
            theme,
            hover: None,
            armed: false,
        };
        menu.paint(x)?;
        Ok(menu)
    }

    /// The tops of its rows, in it.
    fn rows(&self, x: &X) -> Vec<i32> {
        let mut top = PAD;
        let row = |i: &Item| {
            top += if i.apart { PAD } else { 0 };
            let at = top;
            top += ROW;
            x.px(at)
        };
        self.items.iter().map(row).collect()
    }

    fn at(&self, x: &X, y: i32) -> Option<usize> {
        self.rows(x)
            .iter()
            .position(|&top| y >= top && y < top + x.px(ROW))
    }

    pub fn paint(&self, x: &X) -> Result<()> {
        let s = x.surface(self.id, true);
        let t = &self.theme;
        s.clear()?;
        let (w, h) = (self.area.w, self.area.h);
        s.framed(rect(0, 0, w, h), x.px(8), t.line, t.panel)?;
        for (i, (item, top)) in self.items.iter().zip(self.rows(x)).enumerate() {
            if item.apart {
                let y = top - x.px(PAD) / 2 - 1;
                s.fill(rect(x.px(10), y, w - x.px(20), 1), 0, t.line)?;
            }
            let hovered = self.hover == Some(i);
            if hovered {
                let row = rect(x.px(PAD), top, w - x.px(2 * PAD), x.px(ROW));
                s.fill(row, x.px(5), t.accent)?;
            }
            let color = if hovered { text_on(t.accent) } else { t.text };
            let middle = top + x.px(ROW) / 2;
            if item.checked {
                let p = |dx, dy| (x.px(12 + dx), middle + x.px(dy));
                s.lines(&[p(0, 0), p(3, 3), p(8, -4)], x.px(2), color)?;
            }
            let at = (x.px(28), middle);
            s.text(at, &item.label, (13, false), w - x.px(38), 0., color)?;
        }
        Ok(())
    }

    /// Follows the pointer; false when a button went down elsewhere (over
    /// any program): the menu is to close.
    pub fn follow(&mut self, x: &X, at: (i32, i32), buttons: u16) -> Result<bool> {
        let inside = self.area.contains(at);
        if buttons == 0 {
            self.armed = true;
        } else if self.armed && !inside {
            return Ok(false);
        }
        let hover = inside.then(|| self.at(x, at.1 - self.area.y)).flatten();
        if hover != self.hover {
            self.hover = hover;
            self.paint(x)?;
        }
        Ok(true)
    }

    /// The item a click at `y` in it chose.
    pub fn chosen(&self, x: &X, y: i32) -> Option<usize> {
        self.at(x, y)
    }

    pub fn close(self, x: &X) -> Result<()> {
        x.c.destroy_window(self.id)?;
        Ok(())
    }
}
