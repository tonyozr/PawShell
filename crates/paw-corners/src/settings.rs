//! The window where corners are set: a picture of the screen, and at each
//! of its corners what the corner does. Below, where there is a touchpad,
//! what swipes on it do.

use anyhow::Result;
use paw_core::gestures::Direction;
use x11rb::properties::WmSizeHints;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, Rectangle, Window};

use crate::corners::{Action, Area, Corner, Settings};
use crate::swipes::{DIRECTIONS, FINGERS, Swipes};
use crate::x::{Surface, Theme, X, rect, text_on, within};

const SIZE: (i32, i32) = (600, 330);
/// With the swipes.
const TALL: i32 = 600;
const BUTTON: (i32, i32) = (170, 30);
const SCREEN: (i32, i32, i32, i32) = (200, 70, 200, 126);

/// What was clicked.
pub enum Hit {
    Corner(Corner),
    Switch,
    /// The swipes as the user has them here, or as the platform's settings.
    Own(bool),
    Swipe(u32, Direction),
    /// The platform's settings of the touchpad.
    Platform,
}

pub struct Panel {
    pub id: Window,
    theme: Theme,
    /// There is room for the swipes.
    swipes: bool,
}

/// Left, top, width, height.
type Place = (i32, i32, i32, i32);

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

const SWITCH: Place = (534, 268, 46, 26);
/// As in the platform's settings, and own ones.
const WHOSE: [(bool, Place); 2] = [(false, (310, 330, 135, 28)), (true, (445, 330, 135, 28))];
const PLATFORM: Place = (410, 555, 170, 30);
/// What both the platform and we do.
const CLASH: u32 = 0xffe0_7b20;

fn swipe_button(fingers: u32, direction: Direction) -> Place {
    let left = if fingers == FINGERS[0] { 75 } else { 375 };
    let row = DIRECTIONS.iter().position(|d| *d == direction);
    (left, 400 + 36 * row.unwrap_or(0) as i32, 205, BUTTON.1)
}

impl Panel {
    pub fn open(x: &X, swipes: bool) -> Result<Panel> {
        let theme = x.theme();
        let (w, h) = (x.px(SIZE.0), x.px(if swipes { TALL } else { SIZE.1 }));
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
        Ok(Panel {
            id: s.id,
            theme,
            swipes,
        })
    }

    pub fn paint(&self, x: &X, settings: &Settings, swipes: &Swipes) -> Result<()> {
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
            self.action(&s, r, settings.get(corner), t.line)?;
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
        if self.swipes {
            self.paint_swipes(&s, settings, swipes)?;
        }
        Ok(())
    }

    /// A button that shows an action, and opens the menu of them.
    fn action(&self, s: &Surface, r: Place, action: Action, edge: u32) -> Result<()> {
        let (x, t) = (s.x, &self.theme);
        s.framed(place(x, r), x.px(6), edge, t.panel)?;
        let middle = r.1 + r.3 / 2;
        let color = if x.supports(action) { t.text } else { t.dim };
        let at = (x.px(r.0 + 11), x.px(middle));
        s.text(at, action.label(), (13, false), x.px(r.2 - 34), 0., color)?;
        let p = |dx, dy| (x.px(r.0 + r.2 - 17 + dx), x.px(middle + dy));
        s.lines(&[p(-4, -2), p(0, 3), p(4, -2)], x.px(2), t.dim)
    }

    fn paint_swipes(&self, s: &Surface, settings: &Settings, swipes: &Swipes) -> Result<()> {
        let (x, t) = (s.x, &self.theme);
        let label = |(l, middle): (i32, i32), text: &str, width: i32, color: u32| {
            s.text(
                (x.px(l), x.px(middle)),
                text,
                (13, false),
                x.px(width),
                0.,
                color,
            )
        };
        let centred = |r: Place, text: &str, color: u32| {
            let at = (x.px(r.0 + r.2 / 2), x.px(r.1 + r.3 / 2));
            s.text(at, text, (13, false), x.px(r.2 - 12), 0.5, color)
        };
        s.fill(place(x, (15, 312, SIZE.0 - 30, 1)), 0, t.line)?;
        label((20, 344), "Touchpad swipes", 270, t.text)?;
        let touchpad = &settings.touchpad;
        let own = swipes.is_own(touchpad);
        if swipes.told.is_some() {
            for (its, r) in WHOSE {
                let (back, text) = match its == own {
                    true => (t.accent, text_on(t.accent)),
                    false => (t.panel, t.text),
                };
                s.framed(place(x, r), x.px(6), t.line, back)?;
                centred(r, if its { "My Own" } else { "As in System" }, text)?;
            }
        }
        let mut clash = false;
        for fingers in FINGERS {
            let left = swipe_button(fingers, Direction::Up).0;
            let title = if fingers == 3 {
                "Three fingers"
            } else {
                "Four fingers"
            };
            label((left, 384), title, 205, t.dim)?;
            for direction in DIRECTIONS {
                let r = swipe_button(fingers, direction);
                let middle = r.1 + r.3 / 2;
                let name = match direction {
                    Direction::Left => "Left",
                    Direction::Up => "Up",
                    Direction::Right => "Right",
                    Direction::Down => "Down",
                };
                label((left - 55, middle), name, 50, t.text)?;
                if own {
                    let both = swipes.clash(touchpad, fingers, direction);
                    clash |= both;
                    let edge = if both { CLASH } else { t.line };
                    self.action(s, r, touchpad.get(fingers, direction), edge)?;
                } else {
                    let told = swipes.told(fingers, direction);
                    let told = told.map_or(Action::None.label(), |t| t.label.as_str());
                    label((r.0 + 11, middle), told, r.2 - 22, t.dim)?;
                }
            }
        }
        let middle = PLATFORM.1 + PLATFORM.3 / 2;
        if clash {
            let about = "The system acts on the marked ones, too.";
            label((20, middle), about, 380, CLASH)?;
        }
        if x.has_touchpad_settings() {
            s.framed(place(x, PLATFORM), x.px(6), t.line, t.panel)?;
            centred(PLATFORM, "System Settings…", t.text)?;
        }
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

    pub fn hit(
        &self,
        x: &X,
        settings: &Settings,
        swipes: &Swipes,
        (px, py): (i32, i32),
    ) -> Option<Hit> {
        let on = |r: Place| within(&place(x, r), px, py);
        if on(SWITCH) {
            return Some(Hit::Switch);
        }
        if self.swipes {
            if swipes.told.is_some()
                && let Some((own, _)) = WHOSE.into_iter().find(|(_, r)| on(*r))
            {
                return Some(Hit::Own(own));
            }
            if on(PLATFORM) && x.has_touchpad_settings() {
                return Some(Hit::Platform);
            }
            let mut all = (FINGERS.into_iter()).flat_map(|n| DIRECTIONS.map(|d| (n, d)));
            if swipes.is_own(&settings.touchpad)
                && let Some((n, d)) = all.find(|&(n, d)| on(swipe_button(n, d)))
            {
                return Some(Hit::Swipe(n, d));
            }
        }
        (Corner::ALL.into_iter())
            .find(|&c| on(button(c)))
            .map(Hit::Corner)
    }

    pub fn corner(&self, corner: Corner) -> Place {
        button(corner)
    }

    pub fn swipe(&self, fingers: u32, direction: Direction) -> Place {
        swipe_button(fingers, direction)
    }

    /// Where the menu of a button opens, on the screen.
    pub fn menu_at(&self, x: &X, (l, t, _, h): Place) -> Result<(i32, i32)> {
        let (l, t) = (x.px(l) as i16, x.px(t + h + 3) as i16);
        let p = (x.c.translate_coordinates(self.id, x.root, l, t)?).reply()?;
        Ok((p.dst_x.into(), p.dst_y.into()))
    }

    pub fn menu_width() -> i32 {
        BUTTON.0 + 30
    }
}
