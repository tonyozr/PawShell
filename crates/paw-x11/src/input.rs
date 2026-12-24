//! Global input the shell listens to without taking it from anyone:
//! XInput 2 raw events, which the X server sends to every client that
//! selects them on the root window, grabs or not.
//!
//! - The launcher key: Super pressed and released alone (as the Windows
//!   key opens Start). Watching raw events rather than grabbing Super
//!   leaves Super+key shortcuts to the window manager.
//! - Ctrl+Shift+Esc (Task Manager) and the shell's shortcuts
//!   (`paw_core::shortcuts`): passive key grabs, the only things here that
//!   are taken from the focused app. What the window manager has grabbed
//!   already stays its own. Combinations an app is to get in another form
//!   (Super+C as Ctrl+C) are typed with XTEST.
//! - Volume, player and brightness keys (`XF86Audio…`), grabbed as well: no
//!   one else acts on them in our session.
//! - Mouse buttons pressed outside the shell's own windows, so open menus
//!   close on a click into another app.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    Allow, AtomEnum, ConnectionExt as _, GrabMode, KEY_PRESS_EVENT, KEY_RELEASE_EVENT,
    KeyPressEvent, Keycode, ModMask, Window,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

use paw_core::MediaCommand;
use paw_core::media_keys::MediaKey;
use paw_core::shortcuts::{AppKind, Chord, Deed, Key, Keymap, Pressed};

const XK_SUPER_L: u32 = 0xffeb;
const XK_SUPER_R: u32 = 0xffec;
const XK_ESCAPE: u32 = 0xff1b;

/// The keys that do things, by their keysyms (`XF86…`).
const MEDIA_KEYS: [(u32, MediaKey); 15] = [
    (0x1008_ff11, MediaKey::VolumeDown),
    (0x1008_ff12, MediaKey::Mute),
    (0x1008_ff13, MediaKey::VolumeUp),
    (0x1008_ff14, MediaKey::Player(MediaCommand::PlayPause)),
    (0x1008_ff15, MediaKey::Player(MediaCommand::Stop)),
    (0x1008_ff16, MediaKey::Player(MediaCommand::Previous)),
    (0x1008_ff17, MediaKey::Player(MediaCommand::Next)),
    (0x1008_ff31, MediaKey::Player(MediaCommand::Pause)),
    (0x1008_ffb2, MediaKey::MicrophoneMute),
    (0x1008_ff02, MediaKey::BrightnessUp),
    (0x1008_ff03, MediaKey::BrightnessDown),
    (0x1008_ff2c, MediaKey::Eject),
    // LaunchA, LaunchB, Search.
    (0x1008_ff4a, MediaKey::Overview),
    (0x1008_ff4b, MediaKey::Apps),
    (0x1008_ff1b, MediaKey::Apps),
];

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
    conn: RustConnection,
    root: Window,
    keys: Keys,
    shortcuts: Mutex<Shortcuts>,
}

#[derive(Default)]
struct Shortcuts {
    keymap: Keymap,
    tell: Option<Box<dyn Fn(Pressed) + Send>>,
    /// The combinations grabbed now.
    grabbed: Vec<(ModMask, Keycode)>,
}

/// The keyboard's codes, by the keys of its first layout.
struct Keys {
    codes: HashMap<Key, Keycode>,
    /// Super, Ctrl, Alt, Shift: the codes that hold each.
    held: [Vec<Keycode>; 4],
    escape: Vec<Keycode>,
    media: Vec<(Keycode, MediaKey)>,
}

fn input() -> Option<&'static Arc<Input>> {
    static INPUT: std::sync::OnceLock<Option<Arc<Input>>> = std::sync::OnceLock::new();
    INPUT
        .get_or_init(|| match start() {
            Ok(input) => Some(input),
            Err(err) => {
                log::warn!("X11 input watch unavailable: {err:#}");
                None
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

/// Calls `tell` (on the input thread) for the actions of the keymap.
pub fn watch_shortcuts(tell: impl Fn(Pressed) + Send + 'static) {
    if let Some(input) = input() {
        input.shortcuts.lock().unwrap().tell = Some(Box::new(tell));
    }
}

/// Sets which combinations are taken.
pub fn set_keymap(keymap: Keymap) {
    let Some(input) = input() else {
        return;
    };
    let mut shortcuts = input.shortcuts.lock().unwrap();
    shortcuts.keymap = keymap;
    if let Err(err) = input.grab(&mut shortcuts, true) {
        log::warn!("X11: shortcuts: {err:#}");
    }
}

/// Lets go of the shortcuts while Settings asks for a new one: its window
/// gets the keys then.
pub fn suspend_shortcuts(suspended: bool) {
    let Some(input) = input() else {
        return;
    };
    let mut shortcuts = input.shortcuts.lock().unwrap();
    if let Err(err) = input.grab(&mut shortcuts, !suspended) {
        log::warn!("X11: shortcuts: {err:#}");
    }
}

/// Caps Lock and Num Lock (Mod2), whatever they are.
fn locks() -> [u16; 4] {
    let (caps, num) = (u16::from(ModMask::LOCK), u16::from(ModMask::M2));
    [0, caps, num, caps | num]
}

fn mask_of(chord: Chord) -> u16 {
    let mut mask = 0;
    for (held, bit) in [
        (chord.sup, ModMask::M4),
        (chord.ctrl, ModMask::CONTROL),
        (chord.alt, ModMask::M1),
        (chord.shift, ModMask::SHIFT),
    ] {
        if held {
            mask |= u16::from(bit);
        }
    }
    mask
}

impl Keys {
    fn read(conn: &RustConnection) -> anyhow::Result<Keys> {
        let mut codes = HashMap::new();
        let letters = ('a'..='z').chain('0'..='9');
        for c in letters.chain(paw_core::shortcuts::SIGNS.chars()) {
            // Keysyms of Latin 1 are its codes.
            if let Some(&code) = keycodes_of(conn, &[c as u32])?.first() {
                codes.insert(Key::Char(c), code);
            }
        }
        for (key, keysym) in [
            (Key::Tab, 0xff09),
            (Key::Space, 0x20),
            (Key::Enter, 0xff0d),
            (Key::Esc, XK_ESCAPE),
            (Key::Backspace, 0xff08),
            (Key::Delete, 0xffff),
            (Key::Insert, 0xff63),
            (Key::Home, 0xff50),
            (Key::Left, 0xff51),
            (Key::Up, 0xff52),
            (Key::Right, 0xff53),
            (Key::Down, 0xff54),
            (Key::PageUp, 0xff55),
            (Key::PageDown, 0xff56),
            (Key::PrintScreen, 0xff61),
            (Key::End, 0xff57),
        ]
        .into_iter()
        .chain((1..=24).map(|n| (Key::F(n), 0xffbd + u32::from(n))))
        {
            if let Some(&code) = keycodes_of(conn, &[keysym])?.first() {
                codes.insert(key, code);
            }
        }
        let mut media = Vec::new();
        for (keysym, key) in MEDIA_KEYS {
            let codes = keycodes_of(conn, &[keysym])?;
            media.extend(codes.into_iter().map(|code| (code, key)));
        }
        Ok(Keys {
            codes,
            media,
            held: [
                keycodes_of(conn, &[XK_SUPER_L, XK_SUPER_R])?,
                keycodes_of(conn, &[0xffe3, 0xffe4])?,
                keycodes_of(conn, &[0xffe9, 0xffea])?,
                keycodes_of(conn, &[0xffe1, 0xffe2])?,
            ],
            escape: keycodes_of(conn, &[XK_ESCAPE])?,
        })
    }

    fn chord(&self, event: &KeyPressEvent) -> Option<Chord> {
        let (key, _) = self.codes.iter().find(|(_, c)| **c == event.detail)?;
        let state = u16::from(event.state);
        let held = |bit: ModMask| state & u16::from(bit) != 0;
        Some(Chord {
            sup: held(ModMask::M4),
            ctrl: held(ModMask::CONTROL),
            alt: held(ModMask::M1),
            shift: held(ModMask::SHIFT),
            key: *key,
        })
    }
}

impl Input {
    /// Grabs the combinations of the keymap, or (`on` false) none, in place
    /// of those grabbed now.
    fn grab(&self, shortcuts: &mut Shortcuts, on: bool) -> anyhow::Result<()> {
        for (mask, code) in shortcuts.grabbed.drain(..) {
            self.conn.ungrab_key(code, self.root, mask)?;
        }
        let mut wanted = Vec::new();
        for chord in shortcuts.keymap.chords() {
            if on && let Some(&code) = self.keys.codes.get(&chord.key) {
                for lock in locks() {
                    let mask = ModMask::from(mask_of(chord) | lock);
                    // The keyboard waits until we say whose the key is.
                    let (free, wait) = (GrabMode::ASYNC, GrabMode::SYNC);
                    let grab = self
                        .conn
                        .grab_key(false, self.root, mask, code, free, wait)?;
                    wanted.push((chord, mask, code, grab));
                }
            }
        }
        let mut taken: Vec<String> = Vec::new();
        for (chord, mask, code, grab) in wanted {
            if grab.check().is_ok() {
                shortcuts.grabbed.push((mask, code));
            } else if !taken.contains(&chord.to_string()) {
                taken.push(chord.to_string());
            }
        }
        if !taken.is_empty() {
            log::info!("shortcuts other programs have: {}", taken.join(", "));
        }
        self.conn.flush()?;
        Ok(())
    }

    /// One of the combinations grabbed; `repeated`: it is held down.
    fn pressed(&self, event: &KeyPressEvent, repeated: bool) -> anyhow::Result<()> {
        let shortcuts = self.shortcuts.lock().unwrap();
        let deed = self.keys.chord(event).and_then(|chord| {
            let program = self.front();
            let kind = shortcuts.keymap.kind_of(program.as_deref().unwrap_or(""));
            shortcuts
                .keymap
                .find(chord, kind)
                .filter(|_| kind != AppKind::Except)
        });
        let answer = match deed {
            None => Allow::REPLAY_KEYBOARD,
            Some(_) => Allow::ASYNC_KEYBOARD,
        };
        self.conn.allow_events(answer, event.time)?;
        match deed {
            Some(Deed::Shell { action, back }) if !repeated => {
                if let Some(tell) = &shortcuts.tell {
                    tell(Pressed::Action { action, back });
                }
            }
            Some(Deed::Keys(chords)) => {
                // Or what is typed would come to us.
                self.conn.ungrab_keyboard(event.time)?;
                self.type_chords(&chords, event.detail)?;
            }
            _ => {}
        }
        self.conn.flush()?;
        Ok(())
    }

    /// The class of the active window.
    fn front(&self) -> Option<String> {
        let c = &self.conn;
        let active = c
            .intern_atom(false, b"_NET_ACTIVE_WINDOW")
            .ok()?
            .reply()
            .ok()?
            .atom;
        let property = c.get_property(false, self.root, active, AtomEnum::WINDOW, 0, 1);
        let window = property.ok()?.reply().ok()?.value32()?.next()?;
        let class = c.get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256);
        let class = class.ok()?.reply().ok()?.value;
        let name = class.split(|b| *b == 0).nth(1)?;
        Some(String::from_utf8_lossy(name).into_owned())
    }

    /// Types `chords` instead of the key `pressed`, which is held with
    /// others now: those are let go of for the moment.
    fn type_chords(&self, chords: &[Chord], pressed: Keycode) -> anyhow::Result<()> {
        let down = self.conn.query_keymap()?.reply()?.keys;
        let is_down = |code: &&Keycode| down[usize::from(**code / 8)] & (1 << (**code % 8)) != 0;
        let key = |code: Keycode, down: bool| {
            let kind = if down {
                KEY_PRESS_EVENT
            } else {
                KEY_RELEASE_EVENT
            };
            self.conn
                .xtest_fake_input(kind, code, 0, self.root, 0, 0, 0)
        };
        key(pressed, false)?;
        for chord in chords {
            let Some(&code) = self.keys.codes.get(&chord.key) else {
                continue;
            };
            let wanted = [chord.sup, chord.ctrl, chord.alt, chord.shift];
            let (mut off, mut add) = (Vec::new(), Vec::new());
            for (codes, wanted) in self.keys.held.iter().zip(wanted) {
                let held: Vec<Keycode> = codes.iter().filter(is_down).copied().collect();
                match wanted {
                    false => off.extend(held),
                    true if held.is_empty() => add.extend(codes.first()),
                    true => {}
                }
            }
            for code in &off {
                key(*code, false)?;
            }
            for code in &add {
                key(*code, true)?;
            }
            key(code, true)?;
            key(code, false)?;
            for code in add.iter().rev() {
                key(*code, false)?;
            }
            for code in &off {
                key(*code, true)?;
            }
        }
        Ok(())
    }
}

/// The XTEST device's id: keys that come from it are typed by programs.
fn typing_device(conn: &RustConnection) -> Option<u16> {
    let all = conn.xinput_xi_query_device(0u16).ok()?.reply().ok()?;
    let device = (all.infos.into_iter())
        .find(|d| String::from_utf8_lossy(&d.name).contains("XTEST keyboard"))?;
    Some(device.deviceid)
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

fn start() -> anyhow::Result<Arc<Input>> {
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

    let keys = Keys::read(&conn)?;
    // Ctrl+Shift+Esc, whatever Caps Lock and Num Lock (Mod2) are.
    let wanted = u16::from(ModMask::CONTROL) | u16::from(ModMask::SHIFT);
    for &key in &keys.escape {
        for extra in locks() {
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
    for (code, key) in &keys.media {
        for lock in locks() {
            let (free, mask) = (GrabMode::ASYNC, ModMask::from(lock));
            let grab = conn.grab_key(false, root, mask, *code, free, free)?;
            if grab.check().is_err() {
                log::info!("{key:?} key: another program has it");
                break;
            }
        }
    }
    conn.flush()?;
    let typing = typing_device(&conn);
    let input = Arc::new(Input {
        callbacks: Mutex::new(Callbacks::default()),
        conn,
        root,
        keys,
        shortcuts: Mutex::new(Shortcuts::default()),
    });
    let shared = input.clone();

    std::thread::Builder::new()
        .name("paw-x11-input".into())
        .spawn(move || {
            let conn = &input.conn;
            let supers = &input.keys.held[0];
            // Key and time of the last release: a press at the same time is
            // the key held down.
            let mut released = (0, 0);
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
                    // Typed by us, or by another program.
                    Event::XinputRawKeyPress(e) if Some(e.sourceid) == typing => {}
                    Event::XinputRawKeyRelease(e) if Some(e.sourceid) == typing => {}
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
                            net_wm_pid.is_some_and(|atom| pointer_on_own(conn, root, atom, pid));
                        if !ours {
                            for (_, cb) in &callbacks.clicks {
                                cb();
                            }
                        }
                    }
                    Event::KeyPress(e) if input.keys.media.iter().any(|(c, _)| *c == e.detail) => {
                        let repeated = released == (e.detail, e.time);
                        let shortcuts = input.shortcuts.lock().unwrap();
                        let key = input.keys.media.iter().find(|(c, _)| *c == e.detail);
                        if let (Some((_, key)), Some(tell)) = (key, &shortcuts.tell)
                            && (!repeated || key.repeats())
                        {
                            tell(Pressed::Media(*key));
                        }
                    }
                    Event::KeyRelease(e) => released = (e.detail, e.time),
                    Event::KeyPress(e)
                        if !input.keys.escape.contains(&e.detail)
                            || u16::from(e.state) & u16::from(ModMask::M4) != 0 =>
                    {
                        let repeated = released == (e.detail, e.time);
                        if let Err(err) = input.pressed(&e, repeated) {
                            log::warn!("X11: a shortcut: {err:#}");
                        }
                    }
                    Event::KeyPress(_) => {
                        if let Some(cb) = &input.callbacks.lock().unwrap().task_manager {
                            cb();
                        }
                    }
                    _ => {}
                }
            }
        })?;
    Ok(shared)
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
