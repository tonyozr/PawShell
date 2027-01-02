//! The keyboard and the pointer: what is for the compositor, for the shell,
//! and for the app under or in front.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use paw_core::gestures::Swipe;
use paw_wayland::ipc::{Combo, Event as ShellEvent, Inject, Pointer};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, GestureBeginEvent,
    GestureEndEvent, GestureSwipeUpdateEvent, InputBackend, InputEvent, KeyState, KeyboardKeyEvent,
    Keycode, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
};
use smithay::desktop::WindowSurfaceType;
use smithay::desktop::utils::under_from_surface_tree;
use smithay::input::keyboard::{FilterResult, Keysym, Layout, ModifiersState};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, MotionEvent, RelativeMotionEvent,
};
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::pointer_constraints::{PointerConstraint, with_pointer_constraint};
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer};

use crate::frame::{self, Part};
use crate::grabs::{Edges, MoveGrab, ResizeGrab};
use crate::handlers::dismiss_popups;
use crate::state::{EDGE, Paw};

const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;
const MIDDLE: u32 = 0x112;
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

#[derive(Default)]
pub struct Input {
    /// The shell's combinations.
    pub bound: Vec<Combo>,
    /// Keys whose press was ours: so is their release.
    taken: Vec<Keycode>,
    /// The bound combination held down, and its repeats.
    repeating: Option<(Keycode, RegistrationToken)>,
    /// Super is down and nothing else happened since.
    super_alone: bool,
    /// Alt+Tab: the windows as they were, and how far down it is.
    switching: Option<(Vec<u64>, usize)>,
    /// The window and the button of its title under the pointer.
    pub hover: Option<(u64, Part)>,
    armed: Option<(u64, Part)>,
    last_title: Option<(u64, Instant)>,
    buttons: u16,
    /// How many there are.
    pub touchpads: usize,
    /// The fingers of the swipe going on.
    swiping: u32,
    /// The layouts' short names, and the one in use.
    pub layouts: (Vec<String>, u32),
}

impl Input {
    /// Nothing is held or half done any more.
    pub fn let_go(&mut self) {
        self.super_alone = false;
        self.switching = None;
        self.hover = None;
        self.armed = None;
    }
}

/// What lies at a point.
pub enum Hit {
    Surface(WlSurface, Point<f64, Logical>, Owner),
    Title(u64, Part),
    Edge(u64, Edges),
}

pub enum Owner {
    Window(u64),
    Panel(KeyboardInteractivity),
}

/// Our own combinations, as Openbox' configuration has them in the X11
/// session. The shell's come first.
enum Own {
    Next {
        back: bool,
    },
    Close,
    Zoom,
    Minimize,
    Snap {
        right: bool,
    },
    Fullscreen,
    /// The end of all splits of displays.
    Whole,
    Terminal(i32),
}

fn own(combo: Combo) -> Option<Own> {
    let Combo {
        sup,
        ctrl,
        alt,
        shift,
        sym,
    } = combo;
    Some(match (sup, ctrl, alt, shift, Keysym::new(sym)) {
        (false, false, true, back, Keysym::Tab) => Own::Next { back },
        (false, false, true, false, Keysym::F4) => Own::Close,
        (false, true, true, true, Keysym::F12) => Own::Whole,
        (true, false, false, false, Keysym::Up) => Own::Zoom,
        (true, false, false, false, Keysym::Down) => Own::Minimize,
        (true, false, false, false, Keysym::Left) => Own::Snap { right: false },
        (true, false, false, false, Keysym::Right) => Own::Snap { right: true },
        (true, false, false, true, Keysym::f) => Own::Fullscreen,
        _ => return None,
    })
}

enum Taken {
    Shell(Combo),
    Own(Own),
    Nothing,
}

impl Paw {
    pub fn process_input<B: InputBackend>(&mut self, event: InputEvent<B>) {
        self.stirred();
        match event {
            InputEvent::Keyboard { event } => {
                self.on_key(event.key_code(), event.state(), event.time_msec());
            }
            InputEvent::PointerMotion { event } => {
                self.on_relative(event.delta(), event.delta_unaccel(), event.time());
            }
            InputEvent::PointerMotionAbsolute { event } => {
                let whole = self.whole();
                let at = event.position_transformed((whole.w, whole.h).into());
                let at = at + Point::from((whole.x as f64, whole.y as f64));
                self.on_motion(at, event.time_msec());
            }
            InputEvent::PointerButton { event } => {
                self.on_button(event.button_code(), event.state(), event.time_msec());
            }
            InputEvent::PointerAxis { event } => {
                let source = event.source();
                let mut frame = AxisFrame::new(event.time_msec()).source(source);
                for axis in [Axis::Horizontal, Axis::Vertical] {
                    let steps = event.amount_v120(axis);
                    let amount = event
                        .amount(axis)
                        .unwrap_or_else(|| steps.unwrap_or(0.) * 15. / 120.);
                    if amount != 0. {
                        frame = frame.value(axis, amount);
                        if let Some(steps) = steps {
                            frame = frame.v120(axis, steps as i32);
                        }
                    } else if source == AxisSource::Finger && event.amount(axis) == Some(0.) {
                        frame = frame.stop(axis);
                    }
                }
                let pointer = self.seat.get_pointer().unwrap();
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            InputEvent::GestureSwipeBegin { event } => {
                self.input.swiping = event.fingers();
                self.on_swipe(Swipe::Begin {
                    fingers: event.fingers(),
                });
            }
            InputEvent::GestureSwipeUpdate { event } => self.on_swipe(Swipe::Update {
                fingers: self.input.swiping,
                dx: event.delta_x(),
                dy: event.delta_y(),
            }),
            InputEvent::GestureSwipeEnd { event } => self.on_swipe(Swipe::End {
                fingers: self.input.swiping,
                cancelled: event.cancelled(),
            }),
            _ => {}
        }
    }

    /// The shell's, not the apps': its X server gives swipes to clients
    /// that ask for them.
    fn on_swipe(&mut self, swipe: Swipe) {
        if !self.is_locked() {
            self.hub.send(&ShellEvent::Swipe(swipe));
        }
    }

    pub fn now(&self) -> u32 {
        self.start.elapsed().as_millis() as u32
    }

    pub fn inject(&mut self, inject: Inject) {
        self.stirred();
        let time = self.now();
        match inject {
            Inject::Move { x, y } => self.on_motion((x, y).into(), time),
            Inject::Swipe(swipe) => {
                if self.input.touchpads == 0 {
                    self.input.touchpads = 1;
                    self.changed = true;
                }
                self.on_swipe(swipe);
            }
            Inject::Button { button, down } => {
                let state = if down {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                };
                self.on_button(button, state, time);
            }
            Inject::Key { code, down } => {
                let state = if down {
                    KeyState::Pressed
                } else {
                    KeyState::Released
                };
                // XKB's codes are Linux' and 8.
                self.on_key(Keycode::new(code + 8), state, time);
            }
        }
    }

    // Keys.

    fn on_key(&mut self, code: Keycode, state: KeyState, time: u32) {
        let keyboard = self.seat.get_keyboard().unwrap();
        let serial = SERIAL_COUNTER.next_serial();
        let taken = keyboard.input(self, code, state, serial, time, |paw, mods, key| {
            let sym = key.raw_latin_sym_or_raw_current_sym();
            let sym = sym.unwrap_or(Keysym::NoSymbol);
            let is_super = matches!(sym, Keysym::Super_L | Keysym::Super_R);
            if state == KeyState::Released {
                if is_super && std::mem::take(&mut paw.input.super_alone) {
                    // The app saw it go down: it sees it go up.
                    paw.hub.send(&ShellEvent::Launcher);
                }
                if let Some(i) = paw.input.taken.iter().position(|c| *c == code) {
                    paw.input.taken.swap_remove(i);
                    return FilterResult::Intercept(Taken::Nothing);
                }
                return FilterResult::Forward;
            }
            paw.input.super_alone = is_super && !paw.is_locked();
            let combo = combo(mods, sym);
            let terminal = key.modified_sym().raw().wrapping_sub(0x1008_fe01);
            let taken = if terminal < 12 {
                Taken::Own(Own::Terminal(terminal as i32 + 1))
            } else if paw.is_locked() {
                return FilterResult::Forward;
            } else if paw.input.bound.contains(&combo) {
                Taken::Shell(combo)
            } else if let Some(own) =
                own(combo).filter(|own| paw.is_split() || !matches!(own, Own::Whole))
            {
                Taken::Own(own)
            } else {
                return FilterResult::Forward;
            };
            paw.input.taken.push(code);
            FilterResult::Intercept(taken)
        });
        self.stop_repeating(|held| state == KeyState::Pressed || held == code);
        match taken {
            Some(Taken::Shell(combo)) => {
                let repeated = false;
                self.hub.send(&ShellEvent::Combo { combo, repeated });
                self.repeat(code, combo);
            }
            Some(Taken::Own(own)) => self.own_key(own),
            Some(Taken::Nothing) | None => {}
        }
        if state == KeyState::Released
            && self.input.switching.is_some()
            && !keyboard.modifier_state().alt
        {
            self.input.switching = None;
        }
        self.read_layouts();
    }

    fn repeat(&mut self, code: Keycode, combo: Combo) {
        let timer = Timer::from_duration(Duration::from_millis(400));
        let token = self.handle.insert_source(timer, move |_, _, paw| {
            let repeated = true;
            paw.hub.send(&ShellEvent::Combo { combo, repeated });
            TimeoutAction::ToDuration(Duration::from_millis(40))
        });
        if let Ok(token) = token {
            self.input.repeating = Some((code, token));
        }
    }

    fn stop_repeating(&mut self, which: impl Fn(Keycode) -> bool) {
        if let Some((_, token)) = self.input.repeating.take_if(|(code, _)| which(*code)) {
            self.handle.remove(token);
        }
    }

    fn own_key(&mut self, own: Own) {
        if let Own::Terminal(number) = own {
            if let Some(backend) = &mut self.backend {
                backend.change_vt(number);
            }
            return;
        }
        if let Own::Whole = own {
            self.unsplit_all();
            return;
        }
        if let Own::Next { back } = own {
            let (all, at) = self.input.switching.take().unwrap_or_else(|| {
                let here = |w: &&crate::state::Win| w.mapped && w.desktop == self.desktop;
                let all = self.windows.iter().rev().filter(here);
                (all.map(|w| w.id).collect(), 0)
            });
            if all.is_empty() {
                return;
            }
            let step = if back { all.len() - 1 } else { 1 };
            let at = (at + step) % all.len();
            self.activate(all[at]);
            self.input.switching = Some((all, at));
            return;
        }
        let Some(id) = self.active else {
            return;
        };
        let Some(index) = self.index(id) else {
            return;
        };
        match own {
            Own::Close => self.windows[index].window.toplevel().unwrap().send_close(),
            Own::Zoom => self.set_maximized(id, !self.windows[index].maximized),
            Own::Minimize => self.minimize(id),
            Own::Snap { right } => self.snap(id, right),
            Own::Fullscreen => self.set_fullscreen(id, !self.windows[index].fullscreen),
            Own::Next { .. } | Own::Whole | Own::Terminal(_) => {}
        }
    }

    /// Types combinations for the user, who holds other keys now: those are
    /// let go of for the moment.
    pub fn type_combos(&mut self, combos: &[Combo]) {
        let keyboard = self.seat.get_keyboard().unwrap();
        let codes = self.codes();
        let held: Vec<(Keycode, u32)> = {
            let down = keyboard.pressed_keys();
            let of = |sym: &u32| codes.get(sym).map(|code| (*code, *sym));
            let all = MODIFIERS.iter().flatten().filter_map(of);
            all.filter(|(code, _)| down.contains(code)).collect()
        };
        for combo in combos {
            let Some(&code) = codes.get(&combo.sym) else {
                continue;
            };
            let wanted = [combo.sup, combo.ctrl, combo.alt, combo.shift];
            let (mut off, mut add) = (Vec::new(), Vec::new());
            for (syms, wanted) in MODIFIERS.iter().zip(wanted) {
                let down = held.iter().filter(|(_, sym)| syms.contains(sym));
                let down: Vec<Keycode> = down.map(|(code, _)| *code).collect();
                match wanted {
                    false => off.extend(down),
                    true if down.is_empty() => add.extend(codes.get(&syms[0])),
                    true => {}
                }
            }
            let up = KeyState::Released;
            off.iter().for_each(|c| self.forward(*c, up));
            add.iter().for_each(|c| self.forward(*c, KeyState::Pressed));
            self.forward(code, KeyState::Pressed);
            self.forward(code, up);
            add.iter().rev().for_each(|c| self.forward(*c, up));
            off.iter().for_each(|c| self.forward(*c, KeyState::Pressed));
        }
    }

    fn forward(&mut self, code: Keycode, state: KeyState) {
        let keyboard = self.seat.get_keyboard().unwrap();
        let (serial, time) = (SERIAL_COUNTER.next_serial(), self.now());
        keyboard.input::<(), _>(self, code, state, serial, time, |_, _, _| {
            FilterResult::Forward
        });
    }

    /// The key for each keysym, on the first layout with Latin letters.
    fn codes(&mut self) -> HashMap<u32, Keycode> {
        let keyboard = self.seat.get_keyboard().unwrap();
        keyboard.with_xkb_state(self, |context| {
            let xkb = context.xkb().lock().unwrap();
            let mut codes = HashMap::new();
            for layout in xkb.layouts() {
                for code in (9..256).map(Keycode::new) {
                    if let [sym, ..] = xkb.raw_syms_for_key_in_layout(code, layout) {
                        codes.entry(sym.raw()).or_insert(code);
                    }
                }
            }
            codes
        })
    }

    pub fn next_layout(&mut self) {
        let keyboard = self.seat.get_keyboard().unwrap();
        keyboard.with_xkb_state(self, |mut context| context.cycle_next_layout());
        self.read_layouts();
    }

    pub fn read_layouts(&mut self) {
        let keyboard = self.seat.get_keyboard().unwrap();
        let Layout(at) = keyboard.with_xkb_state(self, |context| {
            let xkb = context.xkb().lock().unwrap();
            xkb.active_layout()
        });
        if self.input.layouts.1 != at {
            self.input.layouts.1 = at;
            self.changed = true;
        }
    }

    // The pointer.

    /// What is at a point, front to back.
    pub fn hit(&self, at: Point<f64, Logical>) -> Option<Hit> {
        if self.is_locked() {
            return self.hit_lock(at);
        }
        let full = self.fullscreen_at(at);
        self.hit_panel(Layer::Overlay, at)
            .or_else(|| full.is_none().then(|| self.hit_panel(Layer::Top, at))?)
            .or_else(|| self.hit_window(at))
            .or_else(|| self.hit_panel(Layer::Bottom, at))
            .or_else(|| self.hit_panel(Layer::Background, at))
    }

    fn hit_lock(&self, at: Point<f64, Logical>) -> Option<Hit> {
        self.lock_surfaces().find_map(|(output, surface)| {
            let rect = Paw::output_rect(output);
            let origin = Point::<f64, Logical>::from((rect.x as f64, rect.y as f64));
            let (surface, loc) =
                under_from_surface_tree(surface, at - origin, (0, 0), WindowSurfaceType::ALL)?;
            let owner = Owner::Panel(KeyboardInteractivity::None);
            Some(Hit::Surface(surface, origin + loc.to_f64(), owner))
        })
    }

    /// The window that has all of the output there: over docks too.
    fn fullscreen_at(&self, at: Point<f64, Logical>) -> Option<u64> {
        let (x, y) = (at.x.floor() as i32, at.y.floor() as i32);
        let there = |w: &&crate::state::Win| self.is_shown(w) && w.frame().contains(x, y);
        let top = self.windows.iter().rev().find(there)?;
        top.fullscreen.then_some(top.id)
    }

    fn hit_panel(&self, layer: Layer, at: Point<f64, Logical>) -> Option<Hit> {
        self.panels_on(layer).find_map(|panel| {
            let rect = Paw::panel_rect(panel);
            let origin = Point::<f64, Logical>::from((rect.x as f64, rect.y as f64));
            let within = at - origin;
            if let Some(shape) = &panel.shape {
                let (x, y) = (within.x.floor() as i32, within.y.floor() as i32);
                if !shape.iter().any(|r| r.contains(x, y)) {
                    return None;
                }
            }
            let (surface, loc) = panel.layer.surface_under(within, WindowSurfaceType::ALL)?;
            let keyboard = panel.layer.cached_state().keyboard_interactivity;
            let owner = Owner::Panel(keyboard);
            Some(Hit::Surface(surface, origin + loc.to_f64(), owner))
        })
    }

    fn hit_window(&self, at: Point<f64, Logical>) -> Option<Hit> {
        let (x, y) = (at.x.floor() as i32, at.y.floor() as i32);
        for win in self.windows.iter().rev().filter(|w| self.is_shown(w)) {
            let origin = (win.loc - win.window.geometry().loc).to_f64();
            if let Some((surface, loc)) = win
                .window
                .surface_under(at - origin, WindowSurfaceType::ALL)
            {
                let owner = Owner::Window(win.id);
                return Some(Hit::Surface(surface, origin + loc.to_f64(), owner));
            }
            if !win.framed() {
                continue;
            }
            let f = win.frame();
            let fixed = win.maximized;
            if !fixed {
                let grown = paw_wayland::ipc::Rect::new(
                    f.x - EDGE,
                    f.y - EDGE,
                    f.w + 2 * EDGE,
                    f.h + 2 * EDGE,
                );
                // The title's top few pixels resize too.
                let top = y < f.y + 3;
                if grown.contains(x, y) && (!f.contains(x, y) || top) {
                    let corner = 3 * EDGE;
                    let (above, below) = (y < f.y + 3, y >= f.y + f.h);
                    let (before, after) = (x < f.x, x >= f.x + f.w);
                    let edges = Edges {
                        top: above || ((before || after) && y < f.y + corner),
                        bottom: below || ((before || after) && y >= f.y + f.h - corner),
                        left: before || ((above || below) && x < f.x + corner),
                        right: after || ((above || below) && x >= f.x + f.w - corner),
                    };
                    return Some(Hit::Edge(win.id, edges));
                }
            }
            if f.contains(x, y) && y < f.y + frame::HEIGHT {
                let part = self.frames.part(f.w, x - f.x, y - f.y);
                return Some(Hit::Title(win.id, part));
            }
        }
        None
    }

    fn under(&self, at: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        match self.hit(at)? {
            Hit::Surface(surface, loc, _) => Some((surface, loc)),
            _ => None,
        }
    }

    fn on_motion(&mut self, at: Point<f64, Logical>, time: u32) {
        let at = self.clamp(at);
        let hit = self.hit(at);
        let pointer = self.seat.get_pointer().unwrap();
        let hover = match &hit {
            Some(Hit::Title(id, part)) => Some((*id, *part)),
            _ => None,
        };
        if hover != self.input.hover {
            self.input.hover = hover;
        }
        let focus = match hit {
            Some(Hit::Surface(surface, loc, _)) => Some((surface, loc)),
            other => {
                // No app under it: the picture is ours.
                if !pointer.is_grabbed() {
                    let icon = match other {
                        Some(Hit::Edge(_, edges)) => edge_cursor(edges),
                        _ => CursorIcon::Default,
                    };
                    self.cursor = CursorImageStatus::Named(icon);
                }
                None
            }
        };
        let event = MotionEvent {
            location: at,
            serial: SERIAL_COUNTER.next_serial(),
            time,
        };
        pointer.motion(self, focus, &event);
        pointer.frame(self);
        self.dirty = true;
        // Over a surface that wanted the pointer held.
        if let Some(surface) = pointer.current_focus() {
            with_pointer_constraint(&surface, &pointer, |constraint| {
                if let Some(constraint) = constraint.filter(|c| !c.is_active()) {
                    constraint.activate();
                }
            });
        }
    }

    fn on_relative(&mut self, by: Point<f64, Logical>, raw: Point<f64, Logical>, utime: u64) {
        let pointer = self.seat.get_pointer().unwrap();
        let from = pointer.current_location();
        let under = self.under(from);
        let event = RelativeMotionEvent {
            delta: by,
            delta_unaccel: raw,
            utime,
        };
        pointer.relative_motion(self, under.clone(), &event);
        let (mut locked, mut confined) = (false, None);
        if let Some((surface, loc)) = &under
            && pointer.current_focus().as_ref() == Some(surface)
        {
            with_pointer_constraint(surface, &pointer, |constraint| {
                match constraint.filter(|c| c.is_active()).as_deref() {
                    Some(PointerConstraint::Locked(_)) => locked = true,
                    Some(PointerConstraint::Confined(c)) => {
                        confined = Some((surface.clone(), *loc, c.region().cloned()));
                    }
                    None => {}
                }
            });
        }
        if locked {
            pointer.frame(self);
            return;
        }
        let to = self.clamp(from + by);
        if let Some((surface, loc, region)) = confined {
            let stays = self.under(to).is_some_and(|(s, _)| s == surface)
                && region.is_none_or(|r| r.contains((to - loc).to_i32_floor::<i32>()));
            if !stays {
                pointer.frame(self);
                return;
            }
        }
        self.on_motion(to, (utime / 1000) as u32);
    }

    /// To the nearest point of an output.
    fn clamp(&self, at: Point<f64, Logical>) -> Point<f64, Logical> {
        let near = self.outputs.iter().map(|o| {
            let r = Paw::output_rect(o);
            let x = at.x.clamp(r.x as f64, (r.x + r.w) as f64 - 0.01);
            let y = at.y.clamp(r.y as f64, (r.y + r.h) as f64 - 0.01);
            let far = (at.x - x).powi(2) + (at.y - y).powi(2);
            (far, Point::from((x, y)))
        });
        near.min_by(|a, b| a.0.total_cmp(&b.0)).map_or(at, |n| n.1)
    }

    pub fn warp(&mut self, x: i32, y: i32) {
        self.on_motion((x as f64, y as f64).into(), self.now());
    }

    /// What is under the pointer may be something else now.
    pub fn refresh_pointer(&mut self) {
        if !self.seat.get_pointer().unwrap().is_grabbed() {
            self.on_motion(self.pointer_at(), self.now());
        }
    }

    fn on_button(&mut self, button: u32, state: ButtonState, time: u32) {
        self.input.super_alone = false;
        let bit = match button {
            LEFT => 0x100,
            MIDDLE => 0x200,
            RIGHT => 0x400,
            _ => 0,
        };
        let down = state == ButtonState::Pressed;
        if down {
            self.input.buttons |= bit;
        } else {
            self.input.buttons &= !bit;
        }
        let pointer = self.seat.get_pointer().unwrap();
        let serial = SERIAL_COUNTER.next_serial();
        let event = ButtonEvent {
            button,
            state,
            serial,
            time,
        };
        let hit = self.hit(pointer.current_location());
        if down && !self.is_locked() {
            let over = match &hit {
                Some(Hit::Surface(surface, ..)) => Paw::pid(surface),
                _ => None,
            };
            self.hub.send(&ShellEvent::Pressed { over });
        }
        if down && !pointer.is_grabbed() {
            self.press(hit, event);
            return;
        }
        pointer.button(self, &event);
        pointer.frame(self);
        if !down && let Some((id, part)) = self.input.armed.take() {
            let on = matches!(hit, Some(Hit::Title(i, p)) if (i, p) == (id, part));
            if let (true, Some(index)) = (on, self.index(id)) {
                match part {
                    Part::Close => self.windows[index].window.toplevel().unwrap().send_close(),
                    Part::Minimize => self.minimize(id),
                    Part::Maximize => self.set_maximized(id, !self.windows[index].maximized),
                    Part::Title => {}
                }
            }
        }
        if !down {
            self.pointer_stale = true;
        }
    }

    /// The first button down.
    fn press(&mut self, hit: Option<Hit>, event: ButtonEvent) {
        let pointer = self.seat.get_pointer().unwrap();
        let keyboard = self.seat.get_keyboard().unwrap();
        let (button, serial) = (event.button, event.serial);
        // The menu an app left open without holding the pointer.
        let of = match &hit {
            Some(Hit::Surface(surface, ..)) => Some(surface.clone()),
            _ => None,
        };
        if let Some(focus) = keyboard.current_focus()
            && of.as_ref() != Some(&focus)
        {
            dismiss_popups(&focus);
        }
        let alt = keyboard.modifier_state().alt;
        match hit {
            Some(Hit::Title(id, part)) => {
                self.activate(id);
                pointer.button(self, &event);
                if button != LEFT {
                    pointer.frame(self);
                    return;
                }
                if part != Part::Title {
                    self.input.armed = Some((id, part));
                } else {
                    let now = Instant::now();
                    let last = self.input.last_title.replace((id, now));
                    if last.is_some_and(|(i, at)| i == id && now - at < DOUBLE_CLICK) {
                        self.input.last_title = None;
                        if let Some(index) = self.index(id) {
                            self.set_maximized(id, !self.windows[index].maximized);
                        }
                    } else {
                        MoveGrab::start(self, id, serial);
                    }
                }
            }
            Some(Hit::Edge(id, edges)) => {
                self.activate(id);
                pointer.button(self, &event);
                ResizeGrab::start(self, id, edges, serial);
            }
            Some(Hit::Surface(_, _, Owner::Window(id))) => {
                if self.active != Some(id) || !self.panel_focus.is_empty() {
                    self.activate(id);
                } else {
                    self.raise(id);
                }
                if alt && matches!(button, LEFT | RIGHT) {
                    // The app sees nothing of it.
                    pointer.unset_grab(self, serial, event.time);
                    let at = pointer.current_location();
                    let motion = MotionEvent {
                        location: at,
                        serial,
                        time: event.time,
                    };
                    pointer.motion(self, None, &motion);
                    pointer.button(self, &event);
                    if button == LEFT {
                        MoveGrab::start(self, id, serial);
                    } else if let Some(index) = self.index(id) {
                        let f = self.windows[index].frame();
                        let (x, y) = f.middle();
                        let edges = Edges {
                            left: at.x < x as f64,
                            right: at.x >= x as f64,
                            top: at.y < y as f64,
                            bottom: at.y >= y as f64,
                        };
                        ResizeGrab::start(self, id, edges, serial);
                    }
                } else {
                    pointer.button(self, &event);
                }
            }
            Some(Hit::Surface(surface, _, Owner::Panel(wants))) => {
                if wants != KeyboardInteractivity::None {
                    let root = self.panel_root(&surface);
                    self.focus_panel(root);
                }
                pointer.button(self, &event);
                // After the press, which closes the menu of the title it is
                // on: before it, it would open that menu anew.
                if wants == KeyboardInteractivity::None && self.is_ground(&surface) {
                    self.panel_focus.clear();
                    self.refocus();
                }
            }
            None => pointer.button(self, &event),
        }
        pointer.frame(self);
    }

    /// The desktop, the dock or a widget: a click there is one outside the
    /// open panel. Not so an on-screen keyboard.
    fn is_ground(&self, surface: &WlSurface) -> bool {
        let panel = self.panel_of(&self.panel_root(surface));
        panel.is_some_and(|i| {
            let name = self.panels[i].layer.namespace();
            matches!(name, "pawshell-desktop" | "pawshell-dock" | "pawx")
        })
    }

    fn panel_root(&self, surface: &WlSurface) -> WlSurface {
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        root
    }

    pub fn pointer_state(&self) -> Pointer {
        let pointer = self.seat.get_pointer().unwrap();
        let at = pointer.current_location();
        let held = pointer.current_focus().is_some_and(|surface| {
            with_pointer_constraint(&surface, &pointer, |c| c.is_some_and(|c| c.is_active()))
        });
        Pointer {
            x: at.x.floor() as i32,
            y: at.y.floor() as i32,
            buttons: self.input.buttons,
            held,
        }
    }
}

/// Super, Ctrl, Alt, Shift: the keysyms that hold each.
const MODIFIERS: [[u32; 2]; 4] = [
    [0xffeb, 0xffec],
    [0xffe3, 0xffe4],
    [0xffe9, 0xffea],
    [0xffe1, 0xffe2],
];

fn combo(mods: &ModifiersState, sym: Keysym) -> Combo {
    Combo {
        sup: mods.logo,
        ctrl: mods.ctrl,
        alt: mods.alt,
        shift: mods.shift,
        sym: sym.raw(),
    }
}

fn edge_cursor(edges: Edges) -> CursorIcon {
    match (edges.top, edges.bottom, edges.left, edges.right) {
        (true, _, true, _) => CursorIcon::NwResize,
        (true, _, _, true) => CursorIcon::NeResize,
        (_, true, true, _) => CursorIcon::SwResize,
        (_, true, _, true) => CursorIcon::SeResize,
        (true, ..) => CursorIcon::NResize,
        (_, true, ..) => CursorIcon::SResize,
        (_, _, true, _) => CursorIcon::WResize,
        _ => CursorIcon::EResize,
    }
}
