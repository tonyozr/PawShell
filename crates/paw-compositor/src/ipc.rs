//! The shell's socket ([`paw_wayland::ipc`]), the compositor's end.

use std::cell::RefCell;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use paw_wayland::ipc::{Action, Event, Reply, Request, State, SurfaceOp};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction};

use crate::state::Paw;

/// The most a request may be long.
const LONGEST: usize = 1 << 20;

pub struct Hub {
    path: PathBuf,
    /// Those told of everything.
    watching: RefCell<Vec<Sender<Vec<u8>>>>,
    last: Option<State>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Hub {
    pub fn listen(path: PathBuf, handle: &LoopHandle<'static, Paw>) -> anyhow::Result<Hub> {
        // Left by one that crashed: the display's name is ours by now.
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let source = Generic::new(listener, Interest::READ, Mode::Level);
        handle
            .insert_source(source, |_, listener, paw| {
                while let Ok((stream, _)) = listener.accept() {
                    if let Err(err) = paw.let_in(stream) {
                        log::warn!("a client of the shell's socket: {err:#}");
                    }
                }
                Ok(PostAction::Continue)
            })
            .map_err(|err| anyhow::anyhow!("the shell's socket: {err}"))?;
        Ok(Hub {
            path,
            watching: RefCell::default(),
            last: None,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn send(&self, event: &Event) {
        let line = line(event);
        let mut watching = self.watching.borrow_mut();
        watching.retain(|to| to.send(line.clone()).is_ok());
    }
}

fn line<T: serde::Serialize>(what: &T) -> Vec<u8> {
    // Plain data: always JSON.
    let mut line = serde_json::to_vec(what).unwrap_or_default();
    line.push(b'\n');
    line
}

/// Writes on a thread: a client slow to read holds nobody up.
fn write_all(mut to: UnixStream, from: Receiver<Vec<u8>>) {
    for bytes in from {
        if to.write_all(&bytes).is_err() {
            break;
        }
    }
    let _ = to.shutdown(std::net::Shutdown::Both);
}

impl Paw {
    fn let_in(&mut self, stream: UnixStream) -> anyhow::Result<()> {
        let pid = paw_x11::process::at_other_end(&stream);
        let pid = pid.ok_or(anyhow::anyhow!("whose connection is it?"))? as i32;
        let (to, from) = channel();
        let writing = stream.try_clone()?;
        // The two share their mode: the thread is told by poll when to go
        // on, not by blocking.
        writing.set_nonblocking(false)?;
        std::thread::Builder::new()
            .name("paw-shell-socket".into())
            .spawn(move || write_all(writing, from))?;
        let mut read: Vec<u8> = Vec::new();
        let source = Generic::new(stream, Interest::READ, Mode::Level);
        self.handle
            .insert_source(source, move |_, stream, paw| {
                let mut some = [0; 16 * 1024];
                // Level-triggered: one read never blocks.
                let len = match (&**stream).read(&mut some) {
                    Ok(0) => return Ok(PostAction::Remove),
                    Ok(len) => len,
                    Err(err) if err.kind() == ErrorKind::Interrupted => 0,
                    Err(_) => return Ok(PostAction::Remove),
                };
                read.extend_from_slice(&some[..len]);
                while let Some(end) = read.iter().position(|b| *b == b'\n') {
                    let request: Vec<u8> = read.drain(..=end).collect();
                    match serde_json::from_slice(&request) {
                        Ok(request) => paw.answer(request, pid, &to),
                        Err(err) => drop(to.send(line(&Reply::Error(err.to_string())))),
                    }
                }
                if read.len() > LONGEST {
                    return Ok(PostAction::Remove);
                }
                Ok(PostAction::Continue)
            })
            .map_err(|err| anyhow::anyhow!("{err}"))?;
        Ok(())
    }

    fn answer(&mut self, request: Request, pid: i32, to: &Sender<Vec<u8>>) {
        let reply = match request {
            Request::Watch => {
                let _ = to.send(line(&Event::State(self.snapshot())));
                self.hub.watching.borrow_mut().push(to.clone());
                return;
            }
            Request::Capture { window, rect } => match self.capture(window, rect) {
                Ok(pixels) => {
                    let _ = to.send(line(&Reply::Pixels(pixels.len())));
                    let _ = to.send(pixels);
                    return;
                }
                Err(err) => Reply::Error(format!("{err:#}")),
            },
            Request::Clipboard => {
                let to = to.clone();
                self.read_clipboard(move |text| drop(to.send(line(&Reply::Text(text)))));
                return;
            }
            Request::State => Reply::State(self.snapshot()),
            Request::Pointer => Reply::Pointer(self.pointer_state()),
            request => match self.carry_out(request, pid) {
                Ok(()) => Reply::Ok,
                Err(err) => Reply::Error(format!("{err:#}")),
            },
        };
        let _ = to.send(line(&reply));
    }

    fn carry_out(&mut self, request: Request, pid: i32) -> anyhow::Result<()> {
        match request {
            Request::Window { id, action } => return self.act(id, action),
            Request::Surface { surface, op } => self.tell_surface((pid, surface), op),
            Request::WarpPointer { x, y } => self.warp(x, y),
            Request::SwitchDesktop(index) => self.switch_desktop(index),
            Request::SetDesktops(count) => self.set_desktops(count),
            Request::ShowDesktop(show) => self.show_desktop(show),
            Request::NextLayout => self.next_layout(),
            Request::Bind(combos) => self.input.bound = combos,
            Request::Type(combos) => self.type_combos(&combos),
            Request::SetLook(look) => {
                self.frames.set_look(look);
                self.dirty = true;
            }
            Request::Split { display, areas } => return self.split(&display, &areas),
            Request::Quit => self.signal.stop(),
            Request::Inject(inject) => {
                let headless = self.backend.as_ref().is_some_and(|b| b.is_headless());
                anyhow::ensure!(headless, "only a headless compositor takes input from here");
                self.inject(inject);
            }
            Request::SetClipboard(text) => self.set_clipboard(text),
            Request::State
            | Request::Watch
            | Request::Pointer
            | Request::Clipboard
            | Request::Capture { .. } => {}
        }
        Ok(())
    }

    fn act(&mut self, id: u64, action: Action) -> anyhow::Result<()> {
        let Some(index) = self.index(id) else {
            anyhow::bail!("no window {id}");
        };
        match action {
            Action::Activate => self.activate(id),
            Action::Raise => self.raise(id),
            Action::Show => {
                self.windows[index].minimized = false;
                self.touch();
            }
            Action::Minimize => self.minimize(id),
            Action::Close => self.windows[index].window.toplevel().unwrap().send_close(),
            Action::Zoom => self.set_maximized(id, !self.windows[index].maximized),
            Action::Kill => {
                let pid = Paw::pid(&self.windows[index].surface());
                let own = std::process::id() as i32;
                let Some(pid) = pid.filter(|p| *p > 1 && *p != own) else {
                    anyhow::bail!("window {id}: no program to end");
                };
                // SAFETY: a plain call; the pid is the socket's peer.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            Action::Configure { x, y, w, h } => {
                if self.windows[index].maximized && (w.is_some() || h.is_some()) {
                    self.set_maximized(id, false);
                }
                let mut frame = self.windows[index].frame();
                frame.x = x.unwrap_or(frame.x);
                frame.y = y.unwrap_or(frame.y);
                if w.is_some() || h.is_some() {
                    frame.w = w.unwrap_or(frame.w);
                    frame.h = h.unwrap_or(frame.h);
                    self.set_frame(index, frame);
                } else {
                    let win = &mut self.windows[index];
                    let above = win.inside().y - win.frame().y;
                    win.loc = (frame.x, frame.y + above).into();
                    self.touch();
                }
            }
            Action::ToDesktop(desktop) => {
                let count = self.desktops.len();
                anyhow::ensure!((desktop as usize) < count, "no desktop {desktop}");
                self.windows[index].desktop = desktop;
                if self.active == Some(id) && desktop != self.desktop {
                    self.activate_next();
                }
                self.touch();
            }
        }
        Ok(())
    }

    fn tell_surface(&mut self, key: (i32, u32), op: SurfaceOp) {
        let surface = self.surfaces.get(&key).cloned();
        let panel = surface.as_ref().and_then(|s| self.panel_of(s));
        let window = surface.as_ref().and_then(|s| self.index_of(s));
        let window = window.filter(|i| self.windows[*i].mapped);
        if let Some(index) = panel {
            let panel = &mut self.panels[index];
            match op {
                SurfaceOp::Place(rect) => panel.placed = Some(rect),
                SurfaceOp::Shape(shape) => panel.shape = shape,
                SurfaceOp::UnderDocks(under) => panel.under_docks = under,
                SurfaceOp::Glass(glass) => {
                    panel.next_glass = Some(glass);
                    return;
                }
                SurfaceOp::Focus(on) => {
                    panel.focus = on;
                    self.refocus();
                }
            }
            // Not before its first commit: the size it asks for is unknown.
            if self.panels[index].committed {
                self.lay_out(index);
            }
        } else if let Some(index) = window {
            if let SurfaceOp::Place(rect) = op {
                self.windows[index].loc = (rect.x, rect.y).into();
                self.touch();
            }
        } else {
            // It comes on another connection, a little later.
            let told = self.told.entry(key).or_default();
            match op {
                SurfaceOp::Place(rect) => told.placed = Some(rect),
                SurfaceOp::Shape(shape) => told.shape = shape,
                SurfaceOp::UnderDocks(under) => told.under_docks = under,
                SurfaceOp::Focus(on) => told.focus = on,
                SurfaceOp::Glass(glass) => told.glass = glass,
            }
        }
    }

    /// Tells those watching what is now, if that is new.
    pub fn tell_state(&mut self) {
        if !std::mem::take(&mut self.changed) {
            return;
        }
        self.list_windows();
        let state = self.snapshot();
        if self.hub.last.as_ref() != Some(&state) {
            self.hub.send(&Event::State(state.clone()));
            self.hub.last = Some(state);
        }
    }
}
