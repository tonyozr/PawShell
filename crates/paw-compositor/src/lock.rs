//! The locked screen (ext-session-lock: swaylock, gtklock and the like), and
//! who wants to know that nobody is there (swayidle).
//!
//! While it is locked nothing but the locker's surfaces is drawn, touched or
//! typed into. If the locker dies the screen stays locked, and black, till
//! another one takes over: that is what the protocol is for.

use std::time::Duration;

use smithay::output::Output;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, SERIAL_COUNTER};
use smithay::wayland::idle_inhibit::IdleInhibitHandler;
use smithay::wayland::idle_notify::{IdleNotifierHandler, IdleNotifierState};
use smithay::wayland::session_lock::{
    LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
};

use crate::state::Paw;

#[derive(Default)]
pub struct Lock {
    /// One for each output, once the locker made them.
    surfaces: Vec<(Output, LockSurface)>,
    /// The locker waits to hear that nothing else is seen: these displays
    /// are still to be drawn.
    asked: Option<(SessionLocker, Vec<Output>)>,
}

impl Paw {
    pub fn is_locked(&self) -> bool {
        self.locked.is_some()
    }

    /// The locker's surfaces, and the outputs they fill.
    pub fn lock_surfaces(&self) -> impl Iterator<Item = (&Output, &WlSurface)> {
        let all = self.locked.iter().flat_map(|l| &l.surfaces);
        all.filter(|(o, s)| s.alive() && self.outputs.contains(o))
            .map(|(o, s)| (o, s.wl_surface()))
    }

    /// The one with the keyboard: on the output with the pointer.
    pub fn lock_focus(&self) -> Option<WlSurface> {
        let at = self.pointer_at();
        let here = self.output_at(at.x as i32, at.y as i32);
        let on = |(o, _): &(&Output, &WlSurface)| Some(*o) == here;
        let found = self.lock_surfaces().find(on);
        let found = found.or_else(|| self.lock_surfaces().next());
        found.map(|(_, surface)| surface.clone())
    }

    /// The display has been drawn since.
    pub fn lock_drawn(&mut self, display: &Output) {
        if let Some(lock) = &mut self.locked
            && let Some((_, left)) = &mut lock.asked
        {
            left.retain(|o| o != display);
            if left.is_empty() {
                self.confirm_lock();
            }
        }
    }

    fn confirm_lock(&mut self) {
        if let Some((locker, _)) = self.locked.as_mut().and_then(|l| l.asked.take()) {
            locker.lock();
        }
    }

    /// The outputs are others, or of another size.
    pub fn fit_lock(&self) {
        for (output, surface) in self.locked.iter().flat_map(|l| &l.surfaces) {
            fit(output, surface);
        }
    }

    /// Somebody is there.
    pub fn stirred(&mut self) {
        let seat = self.seat.clone();
        self.protocols.idle.notify_activity(&seat);
    }

    fn see_inhibitors(&mut self) {
        self.awake.retain(IsAlive::alive);
        let awake = !self.awake.is_empty();
        self.protocols.idle.set_is_inhibited(awake);
    }
}

fn fit(output: &Output, surface: &LockSurface) {
    let rect = Paw::output_rect(output);
    surface.with_pending_state(|s| s.size = Some((rect.w as u32, rect.h as u32).into()));
    surface.send_configure();
}

impl SessionLockHandler for Paw {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.protocols.lock
    }

    fn lock(&mut self, locker: SessionLocker) {
        // Another one has it, and lives: this one is told no.
        let waits = self.locked.as_ref().is_some_and(|l| l.asked.is_some());
        if waits || self.lock_surfaces().next().is_some() {
            return;
        }
        let displays = self.displays.iter().map(|d| d.output.clone()).collect();
        self.locked = Some(Lock {
            surfaces: Vec::new(),
            asked: Some((locker, displays)),
        });
        // What holds the pointer or the keyboard lets go: drags, menus.
        let (serial, time) = (SERIAL_COUNTER.next_serial(), self.now());
        let keyboard = self.seat.get_keyboard().unwrap();
        if let Some(focus) = keyboard.current_focus() {
            crate::handlers::dismiss_popups(&focus);
        }
        keyboard.unset_grab(self);
        let pointer = self.seat.get_pointer().unwrap();
        pointer.unset_grab(self, serial, time);
        self.input.let_go();
        self.refocus();
        self.pointer_stale = true;
        // Displays that are off, or another session's, are not drawn.
        let timer = Timer::from_duration(Duration::from_secs(1));
        let _ = self.handle.insert_source(timer, |_, _, paw| {
            paw.confirm_lock();
            TimeoutAction::Drop
        });
    }

    fn unlock(&mut self) {
        self.locked = None;
        self.refocus();
        self.pointer_stale = true;
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        let Some(output) = Output::from_resource(&output) else {
            return;
        };
        fit(&output, &surface);
        if let Some(lock) = &mut self.locked {
            lock.surfaces.retain(|(o, s)| *o != output && s.alive());
            lock.surfaces.push((output, surface));
        }
        self.refocus();
        self.pointer_stale = true;
    }
}

impl IdleNotifierHandler for Paw {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.protocols.idle
    }
}

impl IdleInhibitHandler for Paw {
    fn inhibit(&mut self, surface: WlSurface) {
        self.awake.push(surface);
        self.see_inhibitors();
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.awake.retain(|s| *s != surface);
        self.see_inhibitors();
    }
}

smithay::delegate_session_lock!(Paw);
smithay::delegate_idle_notify!(Paw);
smithay::delegate_idle_inhibit!(Paw);
