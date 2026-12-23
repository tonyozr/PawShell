//! The window where corners are set: a picture of the screen, and at each
//! of its corners what the corner does.

use anyhow::Result;
use x11rb::properties::WmSizeHints;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, Rectangle, Window};

use crate::corners::{Area, Corner, Settings};
use crate::x::{Theme, X, rect, within};

const SIZE: (i32, i32) = (600, 330);
const BUTTON: (i32, i32) = (170, 30);
const SCREEN: (i32, i32, i32, i32) = (200, 70, 200, 126);

/// What was clicked.
pub enum Hit {
    Corner(Corner),
    Switch,
}

pub struct Panel {
    pub id: Window,
    theme: Theme,
}

fn place(x: &X, (l, t, w, h): (i32, i32, i32, i32)) -> Rectangle {
    rect(x.px(l), x.px(t), x.px(w), x.px(h))
}

fn button(corner: Corner) -> (i32, i32, i32, i32) {
    let left = if corner.right() {
        SIZE.0 - 15 - BUTTON.0
    } else {
        15
    };
    let (_, top, _, height) = SCREEN;
    let top = if corner.bottom() {
        top + height - BUTTON.1
    } else {
        top
    };
    (left, top, BUTTON.0, BUTTON.1)
}

const SWITCH: (i32, i32, i32, i32) = (534, 268, 46, 26);

impl Panel {
    pub fn open(x: &X) -> Result<Panel> {
        let theme = x.theme();
        let (w, h) = (x.px(SIZE.0), x.px(SIZE.1));
        let (pointer, _) = x.pointer()?;
        let monitors = x.monitors()?;
        let on = (monitors.iter().find(|m| m.contains(pointer))).unwrap_or(&monitors[0]);
        let area = Area {
            x: on.x + (on.w - w) / 2,
            y: on.y + (on.h - h) / 3,
            w,
            h,
        };
        let s = x.window(area, false, theme.back)?;
        x.name(s.id, "Hot Corners", "Hot Corners")?;
        let a = &x.a;
        x.set(s.id, a.WM_PROTOCOLS, AtomEnum::ATOM, &[a.WM_DELETE_WINDOW])?;
        let hints = WmSizeHints {
            min_size: Some((w, h)),
            max_size: Some((w, h)),
            position: Some((
                x11rb::properties::WmSizeHintsSpecification::ProgramSpecified,
                area.x,
                area.y,
            )),
            ..Default::default()
        };
        hints.set_normal_hints(&x.c, s.id)?;
        let size = 64;
        let mut icon = vec![size, size];
        icon.extend(crate::icon(size, theme.accent));
        x.set(s.id, a._NET_WM_ICON, AtomEnum::CARDINAL, &icon)?;
        s.show()?;
        x.activate(s.id)?;
        Ok(Panel { id: s.id, theme })
    }

    pub fn paint(&self, x: &X, settings: &Settings) -> Result<()> {
        let s = x.surface(self.id, false);
        let t = &self.theme;
        s.clear()?;
        let (w, _) = SIZE;
        let about = "Move the pointer into a corner of the screen to…";
        s.text(
            (x.px(w / 2), x.px(32)),
            about,
            (13, false),
            x.px(w - 30),
            0.5,
            t.text,
        )?;

        // The screen: a menu bar, two windows, a dock.
        let (l, top, sw, sh) = SCREEN;
        s.framed(place(x, SCREEN), x.px(8), t.line, t.accent)?;
        let soft = |r, radius| s.fill(place(x, r), x.px(radius), t.panel);
        soft((l + 6, top + 6, sw - 12, 5), 2)?;
        soft((l + 34, top + 28, 74, 50), 4)?;
        soft((l + 118, top + 38, 48, 40), 4)?;
        soft((l + 60, top + sh - 18, sw - 120, 11), 4)?;

        for corner in Corner::ALL {
            let r = button(corner);
            s.framed(place(x, r), x.px(6), t.line, t.panel)?;
            let action = settings.get(corner);
            let middle = r.1 + r.3 / 2;
            let color = if x.supports(action) { t.text } else { t.dim };
            let at = (x.px(r.0 + 11), x.px(middle));
            s.text(at, action.label(), (13, false), x.px(r.2 - 34), 0., color)?;
            let p = |dx, dy| (x.px(r.0 + r.2 - 17 + dx), x.px(middle + dy));
            s.lines(&[p(-4, -2), p(0, 3), p(4, -2)], x.px(2), t.dim)?;
        }

        s.fill(place(x, (15, 236, w - 30, 1)), 0, t.line)?;
        let (sl, st, sw, sh) = SWITCH;
        let middle = x.px(st + sh / 2);
        s.text(
            (x.px(20), middle),
            "Hot corners",
            (13, false),
            x.px(300),
            0.,
            t.text,
        )?;
        let back = if settings.enabled { t.accent } else { t.line };
        s.fill(place(x, SWITCH), x.px(sh / 2), back)?;
        let knob = sl + if settings.enabled { sw - sh + 3 } else { 3 };
        let knob = (knob, st + 3, sh - 6, sh - 6);
        s.fill(place(x, knob), x.px(sh / 2 - 3), 0xffff_ffff)?;
        Ok(())
    }

    /// Takes over a changed look.
    pub fn restyle(&mut self, x: &X, theme: Theme) -> Result<bool> {
        if self.theme == theme {
            return Ok(false);
        }
        self.theme = theme;
        let back = x11rb::protocol::xproto::ChangeWindowAttributesAux::new()
            .background_pixel(theme.back & 0xff_ffff);
        x.c.change_window_attributes(self.id, &back)?;
        Ok(true)
    }

    pub fn hit(&self, x: &X, px: i32, py: i32) -> Option<Hit> {
        if within(&place(x, SWITCH), px, py) {
            return Some(Hit::Switch);
        }
        (Corner::ALL.into_iter())
            .find(|&c| within(&place(x, button(c)), px, py))
            .map(Hit::Corner)
    }

    /// Where a corner's menu opens, on the screen.
    pub fn menu_at(&self, x: &X, corner: Corner) -> Result<(i32, i32)> {
        let (l, t, _, h) = button(corner);
        let (l, t) = (x.px(l) as i16, x.px(t + h + 3) as i16);
        let p = (x.c.translate_coordinates(self.id, x.root, l, t)?).reply()?;
        Ok((p.dst_x.into(), p.dst_y.into()))
    }

    pub fn menu_width() -> i32 {
        BUTTON.0 + 30
    }
}
