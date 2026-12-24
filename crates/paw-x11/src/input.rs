//! Global input the shell listens to without taking it from anyone:
//! XInput 2 raw events, which the X server sends to every client that
//! selects them on the root window, grabs or not.
//!
//! - The launcher key: Super pressed and released alone (as the Windows
//!   key opens Start). Watching raw events rather than grabbing Super
//!   leaves Super+key shortcuts to the window manager.
//! - Ctrl+Shift+Esc (Task Manager): a passive key grab, the one thing here
//!   that is taken from the focused app.
//! - Mouse buttons pressed outside the shell's own windows, so open menus
//!   close on a click into another app.

use std::sync::{Arc, Mutex};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, GrabMode, Keycode, ModMask, Window};
use x11rb::rust_connection::RustConnection;

const XK_SUPER_L: u32 = 0xffeb;
const XK_SUPER_R: u32 = 0xffec;
const XK_ESCAPE: u32 = 0xff1b;

type Callback = Box<dyn Fn() + Send + 'static>;

#[derive(Default)]
struct Callbacks {
    launcher: Option<Callback>,
    task_manager: Option<Callback>,
    /// Keyed by a serial, so a watch removes only itself.
    clicks: Vec<(u64, Callback)>,
    next: u64,
}

struct Input {
    callbacks: Mutex<Callbacks>,
}

fn input() -> Option<&'static Arc<Input>> {
    static INPUT: std::sync::OnceLock<Option<Arc<Input>>> = std::sync::OnceLock::new();
    INPUT
        .get_or_init(|| {
            let input = Arc::new(Input {
                callbacks: Mutex::new(Callbacks::default()),
            });
            match start(input.clone()) {
                Ok(()) => Some(input),
                Err(err) => {
                    log::warn!("X11 input watch unavailable: {err:#}");
                    None
                }
            }
        })
        .as_ref()
}

/// Calls `launcher` when Super is tapped alone and `task_manager` on
/// Ctrl+Shift+Esc. Both run on the input thread: they must only signal.
pub fn watch_keys(
    launcher: impl Fn() + Send + 'static,
    task_manager: impl Fn() + Send + 'static,
) -> bool {
    let Some(input) = input() else {
        return false;
    };
    let mut callbacks = input.callbacks.lock().unwrap();
    callbacks.launcher = Some(Box::new(launcher));
    callbacks.task_manager = Some(Box::new(task_manager));
    true
}

/// Calls `callback` (on the input thread) whenever a mouse button goes down
/// outside this process's windows, until the returned watch is dropped.
pub fn watch_foreign_clicks(callback: impl Fn() + Send + 'static) -> Option<ClickWatch> {
    let input = input()?;
    let mut callbacks = input.callbacks.lock().unwrap();
    let id = callbacks.next;
    callbacks.next += 1;
    callbacks.clicks.push((id, Box::new(callback)));
    Some(ClickWatch { id })
}

pub struct ClickWatch {
    id: u64,
}

impl Drop for ClickWatch {
    fn drop(&mut self) {
        if let Some(input) = input() {
            input
                .callbacks
                .lock()
                .unwrap()
                .clicks
                .retain(|(id, _)| *id != self.id);
        }
    }
}

fn start(input: Arc<Input>) -> anyhow::Result<()> {
    let (conn, screen) = RustConnection::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let version = conn.xinput_xi_query_version(2, 2)?.reply()?;
    anyhow::ensure!(
        (version.major_version, version.minor_version) >= (2, 1),
        "XInput {}.{}: raw events need 2.1",
        version.major_version,
        version.minor_version
    );
    conn.xinput_xi_select_events(
        root,
        &[xinput::EventMask {
            deviceid: 1, // all master devices
            mask: vec![
                xinput::XIEventMask::RAW_KEY_PRESS
                    | xinput::XIEventMask::RAW_KEY_RELEASE
                    | xinput::XIEventMask::RAW_BUTTON_PRESS
                    | xinput::XIEventMask::RAW_BUTTON_RELEASE,
            ],
        }],
    )?;

    let supers = keycodes_of(&conn, &[XK_SUPER_L, XK_SUPER_R])?;
    let escape = keycodes_of(&conn, &[XK_ESCAPE])?;
    // Ctrl+Shift+Esc, whatever Caps Lock and Num Lock (Mod2) are.
    let wanted = u16::from(ModMask::CONTROL) | u16::from(ModMask::SHIFT);
    for &key in &escape {
        for extra in [0, u16::from(ModMask::LOCK), u16::from(ModMask::M2)] {
            let grab = conn.grab_key(
                false,
                root,
                ModMask::from(wanted | extra),
                key,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )?;
            if let Err(err) = grab.check() {
                log::warn!("cannot grab Ctrl+Shift+Esc (taken by another program?): {err}");
            }
        }
    }
    conn.flush()?;

    std::thread::Builder::new()
        .name("paw-x11-input".into())
        .spawn(move || {
            let pid = std::process::id();
            let net_wm_pid = conn
                .intern_atom(false, b"_NET_WM_PID")
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| r.atom);
            // Super is down and nothing else happened since.
            let mut super_alone = false;
            loop {
                let event = match conn.wait_for_event() {
                    Ok(event) => event,
                    Err(err) => {
                        log::error!("X11 input thread stopped: {err}");
                        return;
                    }
                };
                match event {
                    Event::XinputRawKeyPress(e) => {
                        super_alone = supers.contains(&(e.detail as Keycode));
                    }
                    Event::XinputRawKeyRelease(e) => {
                        if super_alone && supers.contains(&(e.detail as Keycode)) {
                            super_alone = false;
                            if let Some(cb) = &input.callbacks.lock().unwrap().launcher {
                                cb();
                            }
                        }
                    }
                    // Super pressed while something was dragged.
                    Event::XinputRawButtonRelease(_) => super_alone = false,
                    Event::XinputRawButtonPress(_) => {
                        super_alone = false;
                        let callbacks = input.callbacks.lock().unwrap();
                        if callbacks.clicks.is_empty() {
                            continue;
                        }
                        let ours =
                            net_wm_pid.is_some_and(|atom| pointer_on_own(&conn, root, atom, pid));
                        if !ours {
                            for (_, cb) in &callbacks.clicks {
                                cb();
                            }
                        }
                    }
                    Event::KeyPress(e) if escape.contains(&e.detail) => {
                        if let Some(cb) = &input.callbacks.lock().unwrap().task_manager {
                            cb();
                        }
                    }
                    _ => {}
                }
            }
        })?;
    Ok(())
}

/// The keycodes that produce any of `keysyms` (unshifted).
fn keycodes_of(conn: &RustConnection, keysyms: &[u32]) -> anyhow::Result<Vec<Keycode>> {
    let setup = conn.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let map = conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
    let per = map.keysyms_per_keycode.max(1) as usize;
    Ok(map
        .keysyms
        .chunks(per)
        .enumerate()
        .filter(|(_, syms)| syms.first().is_some_and(|s| keysyms.contains(s)))
        .map(|(i, _)| min + i as u8)
        .collect())
}

/// Whether the pointer is over a window of this process: one of its own
/// top-levels (pop-ups are override-redirect), or a window manager frame
/// around one.
fn pointer_on_own(conn: &RustConnection, root: Window, net_wm_pid: u32, pid: u32) -> bool {
    let Some(child) = conn
        .query_pointer(root)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.child)
        .filter(|&w| w != x11rb::NONE)
    else {
        return false;
    };
    let pid_of = |w: Window| {
        conn.get_property(false, w, net_wm_pid, AtomEnum::CARDINAL, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().and_then(|mut v| v.next()))
    };
    if pid_of(child) == Some(pid) {
        return true;
    }
    conn.query_tree(child)
        .ok()
        .and_then(|c| c.reply().ok())
        .is_some_and(|tree| tree.children.iter().any(|&w| pid_of(w) == Some(pid)))
}
