//! Windows moved and resized with the pointer.

use paw_wayland::ipc::Rect;
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, Focus, GestureHoldBeginEvent, GestureHoldEndEvent,
    GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
    GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData, MotionEvent, PointerGrab,
    PointerInnerHandle, RelativeMotionEvent,
};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Serial};

use crate::state::{Paw, Win};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Edges {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
}

impl Edges {
    /// As xdg_toplevel's `resize_edge` has them.
    pub fn from_bits(bits: u32) -> Self {
        Self {
            top: bits & 1 != 0,
            bottom: bits & 2 != 0,
            left: bits & 4 != 0,
            right: bits & 8 != 0,
        }
    }

    pub fn any(self) -> bool {
        self.top || self.bottom || self.left || self.right
    }
}

/// A window whose size changes from the left or the top: its other side
/// stays where it is, whatever size the app takes.
#[derive(Clone, Copy, Debug)]
pub struct Resizing {
    edges: Edges,
    /// The app's part as it was.
    from: Rect,
    /// The pointer let go: one last size to come.
    last: bool,
}

impl Win {
    pub fn keep_edges(&mut self) {
        let Some(Resizing { edges, from, last }) = self.resizing else {
            return;
        };
        let now = self.inside();
        if edges.left {
            self.loc.x = from.x + from.w - now.w;
        }
        if edges.top {
            self.loc.y = from.y + from.h - now.h;
        }
        if last {
            self.resizing = None;
        }
    }
}

pub struct MoveGrab {
    start: GrabStartData<Paw>,
    window: u64,
    from: Point<i32, Logical>,
}

fn start_data(paw: &Paw) -> GrabStartData<Paw> {
    let pointer = paw.seat.get_pointer().unwrap();
    GrabStartData {
        focus: None,
        button: pointer.grab_start_data().map_or(0x110, |d| d.button),
        location: pointer.current_location(),
    }
}

impl MoveGrab {
    pub fn start(paw: &mut Paw, window: u64, serial: Serial) {
        let Some(index) = paw.index(window) else {
            return;
        };
        if paw.windows[index].fullscreen {
            return;
        }
        let grab = MoveGrab {
            start: start_data(paw),
            window,
            from: paw.windows[index].loc,
        };
        let pointer = paw.seat.get_pointer().unwrap();
        pointer.set_grab(paw, grab, serial, Focus::Clear);
    }

    fn moved(&mut self, paw: &mut Paw, to: Point<f64, Logical>) {
        let Some(index) = paw.index(self.window) else {
            return;
        };
        let by = to - self.start.location;
        if paw.windows[index].maximized {
            // Pulled loose, once it is meant: it hangs at the pointer as
            // it did, by its title.
            if by.x.abs().max(by.y.abs()) < 8. {
                return;
            }
            let was = paw.windows[index].frame();
            let restore = paw.windows[index].restore.unwrap_or(was);
            let along = (to.x - was.x as f64) / was.w.max(1) as f64;
            paw.set_maximized(self.window, false);
            let win = &mut paw.windows[index];
            win.loc.x = (to.x - along * restore.w as f64).round() as i32;
            win.loc.y = self.from.y;
            self.from = win.loc;
            self.start.location = (to.x, self.start.location.y).into();
        }
        let by = to - self.start.location;
        paw.windows[index].loc = self.from + by.to_i32_round();
        paw.dirty = true;
        paw.changed = true;
    }
}

pub struct ResizeGrab {
    start: GrabStartData<Paw>,
    window: u64,
    edges: Edges,
    from: Rect,
}

impl ResizeGrab {
    pub fn start(paw: &mut Paw, window: u64, edges: Edges, serial: Serial) {
        let Some(index) = paw.index(window) else {
            return;
        };
        let start = start_data(paw);
        let win = &mut paw.windows[index];
        if win.fullscreen || win.maximized || !edges.any() {
            return;
        }
        let from = win.inside();
        win.resizing = Some(Resizing {
            edges,
            from,
            last: false,
        });
        let grab = ResizeGrab {
            start,
            window,
            edges,
            from,
        };
        let pointer = paw.seat.get_pointer().unwrap();
        pointer.set_grab(paw, grab, serial, Focus::Clear);
    }

    fn moved(&mut self, paw: &mut Paw, to: Point<f64, Logical>) {
        let Some(index) = paw.index(self.window) else {
            return;
        };
        let by = (to - self.start.location).to_i32_round::<i32>();
        let (mut w, mut h) = (self.from.w, self.from.h);
        w += if self.edges.right { by.x } else { 0 };
        w -= if self.edges.left { by.x } else { 0 };
        h += if self.edges.bottom { by.y } else { 0 };
        h -= if self.edges.top { by.y } else { 0 };
        let win = &paw.windows[index];
        let size = win.fits(w, h);
        let top = win.window.toplevel().unwrap();
        top.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Resizing);
            state.size = Some(size);
        });
        top.send_pending_configure();
    }

    fn done(&self, paw: &mut Paw) {
        let Some(index) = paw.index(self.window) else {
            return;
        };
        let win = &mut paw.windows[index];
        if let Some(resizing) = &mut win.resizing {
            resizing.last = true;
        }
        let top = win.window.toplevel().unwrap();
        top.with_pending_state(|state| {
            state.states.unset(xdg_toplevel::State::Resizing);
        });
        top.send_pending_configure();
        paw.touch();
    }
}

/// What the two have in common: the pointer is theirs until the button is
/// let go, and no app sees it.
macro_rules! grab {
    ($grab:ty, $done:expr) => {
        impl PointerGrab<Paw> for $grab {
            fn motion(
                &mut self,
                paw: &mut Paw,
                handle: &mut PointerInnerHandle<'_, Paw>,
                _focus: Option<(WlSurface, Point<f64, Logical>)>,
                event: &MotionEvent,
            ) {
                handle.motion(paw, None, event);
                self.moved(paw, event.location);
            }

            fn relative_motion(
                &mut self,
                paw: &mut Paw,
                handle: &mut PointerInnerHandle<'_, Paw>,
                focus: Option<(WlSurface, Point<f64, Logical>)>,
                event: &RelativeMotionEvent,
            ) {
                handle.relative_motion(paw, focus, event);
            }

            fn button(
                &mut self,
                paw: &mut Paw,
                handle: &mut PointerInnerHandle<'_, Paw>,
                event: &ButtonEvent,
            ) {
                handle.button(paw, event);
                if handle.current_pressed().is_empty() {
                    handle.unset_grab(self, paw, event.serial, event.time, true);
                }
            }

            fn axis(
                &mut self,
                paw: &mut Paw,
                handle: &mut PointerInnerHandle<'_, Paw>,
                details: AxisFrame,
            ) {
                handle.axis(paw, details);
            }

            fn frame(&mut self, paw: &mut Paw, handle: &mut PointerInnerHandle<'_, Paw>) {
                handle.frame(paw);
            }

            fn start_data(&self) -> &GrabStartData<Paw> {
                &self.start
            }

            fn unset(&mut self, paw: &mut Paw) {
                #[allow(clippy::redundant_closure_call)]
                ($done)(self, paw);
            }

            grab!(@gestures
                gesture_swipe_begin GestureSwipeBeginEvent,
                gesture_swipe_update GestureSwipeUpdateEvent,
                gesture_swipe_end GestureSwipeEndEvent,
                gesture_pinch_begin GesturePinchBeginEvent,
                gesture_pinch_update GesturePinchUpdateEvent,
                gesture_pinch_end GesturePinchEndEvent,
                gesture_hold_begin GestureHoldBeginEvent,
                gesture_hold_end GestureHoldEndEvent
            );
        }
    };
    (@gestures $($name:ident $event:ty),*) => {
        $(fn $name(
            &mut self,
            paw: &mut Paw,
            handle: &mut PointerInnerHandle<'_, Paw>,
            event: &$event,
        ) {
            handle.$name(paw, event);
        })*
    };
}

grab!(MoveGrab, |_: &MoveGrab, paw: &mut Paw| paw.touch());
grab!(ResizeGrab, |grab: &ResizeGrab, paw: &mut Paw| grab
    .done(paw));
