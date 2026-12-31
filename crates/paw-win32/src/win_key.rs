//! The keyboard, watched for the shell's shortcuts (`paw_core::shortcuts`).
//!
//! A low-level hook sees every key before Windows and the apps do. A
//! combination of ours is taken there; one that an app is to get in
//! another form (Super+C as Ctrl+C) is typed instead, with the keys the
//! user holds let go of for that moment. Everything else goes on: Windows'
//! own Win+X combinations are left alone.
//!
//! The Windows key pressed and released on its own opens Apps, as Explorer
//! opens Start on it. The immersive shell we host would open Start as well:
//! to it the tap is made to look like a combination, by another key pressed
//! before Win goes up. The same after a combination we took, as Windows
//! never saw its other key.
//!
//! Ctrl+Shift+Esc, Task Manager's key, is Explorer's too: here it starts
//! Task Manager.
//!
//! The hook has a thread of its own: all keys wait for it, so it must not
//! wait for the shell's windows. Windows does not call it for keys typed
//! into programs run as administrator.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use paw_core::shortcuts::{Action, AppKind, Chord, Deed, Key, Keymap, Pressed};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Marks the keys we send ourselves ("PAWK").
pub(crate) const OURS: usize = 0x5041_574B;
/// A key no keyboard has and no app knows.
const NO_KEY: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

/// The keys to hold: which of a chord's they are.
const HELD: [(VIRTUAL_KEY, Hold); 8] = [
    (VK_LWIN, Hold::Super),
    (VK_RWIN, Hold::Super),
    (VK_LCONTROL, Hold::Ctrl),
    (VK_RCONTROL, Hold::Ctrl),
    (VK_LMENU, Hold::Alt),
    (VK_RMENU, Hold::Alt),
    (VK_LSHIFT, Hold::Shift),
    (VK_RSHIFT, Hold::Shift),
];

#[derive(Clone, Copy, PartialEq)]
enum Hold {
    Super,
    Ctrl,
    Alt,
    Shift,
}

impl Hold {
    fn of(self, chord: Chord) -> bool {
        match self {
            Hold::Super => chord.sup,
            Hold::Ctrl => chord.ctrl,
            Hold::Alt => chord.alt,
            Hold::Shift => chord.shift,
        }
    }
}

static KEYMAP: RwLock<Option<Arc<Keymap>>> = RwLock::new(None);
static RECORD: AtomicBool = AtomicBool::new(false);
/// Win was held for something done with the mouse (see [`used`]).
static USED: AtomicBool = AtomicBool::new(false);

type Tell = Box<dyn Fn(Pressed)>;

thread_local! {
    static TELL: RefCell<Option<Tell>> = const { RefCell::new(None) };
    /// Win is down and no other key was pressed since.
    static ALONE: Cell<bool> = const { Cell::new(false) };
    /// Alt is held by us for Windows' own window switcher, while the user
    /// holds Win.
    static SWITCHING: Cell<bool> = const { Cell::new(false) };
    /// Keys whose press was taken: their release is, too.
    static TAKEN: Cell<[u64; 4]> = const { Cell::new([0; 4]) };
}

/// Active while alive.
pub struct WinKeyWatch {
    thread: u32,
}

impl Drop for WinKeyWatch {
    fn drop(&mut self) {
        let _ = unsafe { PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

/// Sets which combinations are taken.
pub fn set_keymap(keymap: Keymap) {
    *KEYMAP.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(keymap));
}

/// The next combination pressed is told ([`Pressed::Recorded`]) and does
/// nothing else, whosever it is.
pub fn record(on: bool) {
    RECORD.store(on, Ordering::Relaxed);
}

/// Win, if held now, goes with something done with the mouse: releasing it
/// is not a tap. The hook sees no mouse.
pub fn used() {
    if is_down(VK_LWIN) || is_down(VK_RWIN) {
        USED.store(true, Ordering::Relaxed);
    }
}

/// Calls `tell` for the Windows key tapped alone and for the actions of the
/// keymap. It runs inside the hook: it must only signal.
pub fn watch(tell: impl Fn(Pressed) + Send + 'static) -> Option<WinKeyWatch> {
    let (ready, started) = std::sync::mpsc::channel();
    let run = move || unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        TELL.with(|t| *t.borrow_mut() = Some(Box::new(tell)));
        let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), None, 0) {
            Ok(hook) => hook,
            Err(err) => {
                log::error!("keyboard hook: {err}");
                return;
            }
        };
        let _ = ready.send(GetCurrentThreadId());
        let mut msg = MSG::default();
        if let Err(err) = crate::eject_key::listen() {
            log::warn!("the Eject key: {err}");
        }
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            crate::eject_key::message(&msg);
            DispatchMessageW(&msg);
        }
        let _ = UnhookWindowsHookEx(hook);
    };
    std::thread::Builder::new()
        .name("paw-keyboard".into())
        .spawn(run)
        .ok()?;
    started.recv().ok().map(|thread| WinKeyWatch { thread })
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    if code >= 0 && info.dwExtraInfo != OURS {
        if info.flags.contains(LLKHF_INJECTED) {
            crate::activity::key_injected();
        }
        let vk = VIRTUAL_KEY(info.vkCode as u16);
        let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let taken = match (vk == VK_LWIN || vk == VK_RWIN, down) {
            (true, true) => win_down(vk),
            (true, false) => win_up(vk),
            (false, true) => key_down(vk),
            (false, false) => is_taken(vk, true),
        };
        if taken {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Is it down, as of before the key the hook is called for?
fn is_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(vk.0.into()) < 0 }
}

fn tell(pressed: Pressed) {
    TELL.with(|t| {
        if let Some(tell) = t.borrow().as_ref() {
            tell(pressed);
        }
    });
}

fn win_down(vk: VIRTUAL_KEY) -> bool {
    if is_switching() {
        // For Windows it is up.
        return true;
    }
    // Only the first key-down starts a tap; repeats change nothing.
    if !is_down(vk) {
        ALONE.set(true);
        USED.store(false, Ordering::Relaxed);
    }
    false
}

fn win_up(vk: VIRTUAL_KEY) -> bool {
    if is_switching() {
        SWITCHING.set(false);
        type_keys(&[press(VK_LMENU, false)]);
        return true;
    }
    if !ALONE.replace(false) {
        return false;
    }
    if !USED.load(Ordering::Relaxed) {
        tell(Pressed::Super);
    }
    // This key-up is replaced by ours, with a key before it. Otherwise the
    // real one goes on: Win must not stay down.
    type_keys(&[press(NO_KEY, true), press(NO_KEY, false), press(vk, false)])
}

/// Whether the window switcher is held open. Not if Alt went up without us
/// (the lock screen came meanwhile).
fn is_switching() -> bool {
    if SWITCHING.get() && !is_down(VK_LMENU) {
        SWITCHING.set(false);
    }
    SWITCHING.get()
}

/// Whether the press of this key was taken; `clear`: it is not any more.
fn is_taken(vk: VIRTUAL_KEY, clear: bool) -> bool {
    let mut taken = TAKEN.get();
    let (word, bit) = (usize::from(vk.0 >> 6) & 3, 1u64 << (vk.0 & 63));
    let was = taken[word] & bit != 0;
    if clear {
        taken[word] &= !bit;
        TAKEN.set(taken);
    }
    was
}

fn take(vk: VIRTUAL_KEY) {
    let mut taken = TAKEN.get();
    taken[usize::from(vk.0 >> 6) & 3] |= 1 << (vk.0 & 63);
    TAKEN.set(taken);
}

fn key_down(vk: VIRTUAL_KEY) -> bool {
    // Win+something: a combination, not a tap.
    ALONE.set(false);
    let Some(key) = key_of(vk) else {
        return false;
    };
    let switching = is_switching();
    let held: Vec<(VIRTUAL_KEY, Hold)> =
        (HELD.into_iter()).filter(|(vk, _)| is_down(*vk)).collect();
    let holds = |hold| held.iter().any(|(_, h)| *h == hold);
    let chord = Chord {
        sup: holds(Hold::Super) || switching,
        ctrl: holds(Hold::Ctrl),
        // Ours, while switching.
        alt: holds(Hold::Alt) && !switching,
        shift: holds(Hold::Shift),
        key,
    };
    // Held down: it came before.
    let repeated = is_taken(vk, false);
    if RECORD.load(Ordering::Relaxed) && !repeated {
        RECORD.store(false, Ordering::Relaxed);
        tell(Pressed::Recorded(chord));
        mask();
        take(vk);
        return true;
    }
    if chord.ctrl && chord.shift && !chord.sup && !chord.alt && key == Key::Esc {
        // Not inside the hook: it must return at once.
        let _ = std::thread::Builder::new()
            .name("paw-taskmgr".into())
            .spawn(|| {
                if let Err(err) = crate::system::launch("taskmgr.exe", &[]) {
                    log::error!("Task Manager: {err:#}");
                }
            });
        return false;
    }
    let deed = (KEYMAP.read().unwrap_or_else(|e| e.into_inner()).clone())
        .filter(|keymap| keymap.knows(chord))
        .and_then(|keymap| keymap.find(chord, front(&keymap, chord)));
    let switch = |deed: &Deed| matches!(deed, Deed::Shell { action, .. } if *action == Action::SwitchWindows);
    match deed {
        Some(deed) if switch(&deed) => {
            if switching {
                type_keys(&[press(VK_TAB, true), press(VK_TAB, false)]);
            } else {
                switch_windows(&held);
            }
        }
        // The switcher's own keys: arrows, Enter, Esc.
        _ if switching => return false,
        Some(Deed::Keys(keys)) => type_chords(&keys, &held),
        Some(Deed::Shell { action, back }) => {
            // Once: Super+Q held must not quit one app after another.
            if !repeated {
                tell(Pressed::Action { action, back });
            }
            mask();
        }
        Some(Deed::Nothing) => mask(),
        // The keys held were let go of before this one.
        None => return repeated,
    }
    take(vk);
    true
}

/// The kind of the app in front. A full-screen one (a game) gets what is
/// pressed without Win.
fn front(keymap: &Keymap, chord: Chord) -> AppKind {
    let window = unsafe { GetForegroundWindow() };
    if !chord.sup && crate::system::fullscreen_monitor().is_some() {
        return AppKind::Except;
    }
    let mut class = [0u16; 64];
    let n = unsafe { GetClassNameW(window, &mut class) }.max(0) as usize;
    // Consoles belong to the program run in them.
    if String::from_utf16_lossy(&class[..n]) == "ConsoleWindowClass" {
        return AppKind::Console;
    }
    keymap.kind_of(&program_of(window))
}

/// The file name of a window's program; asked of the system once for each
/// change of windows.
fn program_of(window: HWND) -> String {
    thread_local! {
        static LAST: RefCell<(isize, u32, String)> = const { RefCell::new((0, 0, String::new())) };
    }
    let pid = crate::process::window_pid(window);
    LAST.with_borrow_mut(|last| {
        if (last.0, last.1) != (window.0 as isize, pid) {
            let path = crate::process::image_path(pid);
            let name = path.as_deref().and_then(|p| p.file_name());
            let name = name.map(|n| n.to_string_lossy().into_owned());
            *last = (window.0 as isize, pid, name.unwrap_or_default());
        }
        last.2.clone()
    })
}

/// Opens Windows' own switcher, Alt+Tab's, and holds it: until Win is up.
fn switch_windows(held: &[(VIRTUAL_KEY, Hold)]) {
    let mut keys = vec![press(NO_KEY, true), press(NO_KEY, false)];
    for (vk, hold) in held {
        // Shift goes backwards there as well.
        if *hold != Hold::Shift {
            keys.push(press(*vk, false));
        }
    }
    let tab = [press(VK_TAB, true), press(VK_TAB, false)];
    keys.push(press(VK_LMENU, true));
    keys.extend(tab);
    SWITCHING.set(type_keys(&keys));
}

/// Types `chords` while the user holds `held`.
fn type_chords(chords: &[Chord], held: &[(VIRTUAL_KEY, Hold)]) {
    let none = [press(NO_KEY, true), press(NO_KEY, false)];
    // Win or Alt going up after no other key would open Start or a menu.
    let mut keys = none.to_vec();
    for chord in chords {
        let (keep, off): (Vec<_>, Vec<_>) = held.iter().partition(|(_, h)| h.of(*chord));
        let add: Vec<VIRTUAL_KEY> = [
            (VK_LWIN, Hold::Super),
            (VK_LCONTROL, Hold::Ctrl),
            (VK_LMENU, Hold::Alt),
            (VK_LSHIFT, Hold::Shift),
        ]
        .into_iter()
        .filter(|(_, hold)| hold.of(*chord) && !keep.iter().any(|(_, h)| h == hold))
        .map(|(vk, _)| vk)
        .collect();
        let vk = vk_of(chord.key);
        keys.extend(off.iter().map(|(vk, _)| press(*vk, false)));
        keys.extend(add.iter().map(|vk| press(*vk, true)));
        keys.extend([press(vk, true), press(vk, false)]);
        keys.extend(add.iter().rev().map(|vk| press(*vk, false)));
        keys.extend(off.iter().map(|(vk, _)| press(*vk, true)));
        keys.extend(none);
    }
    type_keys(&keys);
}

/// Lets the keys held go up unnoticed after a combination that was taken.
fn mask() {
    type_keys(&[press(NO_KEY, true), press(NO_KEY, false)]);
}

fn press(vk: VIRTUAL_KEY, down: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if matches!(
        vk,
        VK_LWIN
            | VK_RWIN
            | VK_RCONTROL
            | VK_RMENU
            | VK_LEFT
            | VK_RIGHT
            | VK_UP
            | VK_DOWN
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_INSERT
            | VK_DELETE
            | VK_SNAPSHOT
    ) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                // Some programs go by it.
                wScan: unsafe { MapVirtualKeyW(vk.0.into(), MAPVK_VK_TO_VSC) } as u16,
                dwFlags: flags,
                dwExtraInfo: OURS,
                ..Default::default()
            },
        },
    }
}

/// False when Windows did not take them all.
fn type_keys(keys: &[INPUT]) -> bool {
    let sent = unsafe { SendInput(keys, std::mem::size_of::<INPUT>() as i32) };
    sent as usize == keys.len()
}

/// The keys that are not letters or digits.
const KEYS: [(VIRTUAL_KEY, Key); 27] = [
    (VK_OEM_3, Key::Char('`')),
    (VK_OEM_MINUS, Key::Char('-')),
    (VK_OEM_PLUS, Key::Char('=')),
    (VK_OEM_4, Key::Char('[')),
    (VK_OEM_6, Key::Char(']')),
    (VK_OEM_5, Key::Char('\\')),
    (VK_OEM_1, Key::Char(';')),
    (VK_OEM_7, Key::Char('\'')),
    (VK_OEM_COMMA, Key::Char(',')),
    (VK_OEM_PERIOD, Key::Char('.')),
    (VK_OEM_2, Key::Char('/')),
    (VK_TAB, Key::Tab),
    (VK_SPACE, Key::Space),
    (VK_RETURN, Key::Enter),
    (VK_ESCAPE, Key::Esc),
    (VK_BACK, Key::Backspace),
    (VK_DELETE, Key::Delete),
    (VK_INSERT, Key::Insert),
    (VK_HOME, Key::Home),
    (VK_END, Key::End),
    (VK_PRIOR, Key::PageUp),
    (VK_NEXT, Key::PageDown),
    (VK_SNAPSHOT, Key::PrintScreen),
    (VK_LEFT, Key::Left),
    (VK_RIGHT, Key::Right),
    (VK_UP, Key::Up),
    (VK_DOWN, Key::Down),
];

fn key_of(vk: VIRTUAL_KEY) -> Option<Key> {
    match vk.0 {
        n @ (0x30..=0x39 | 0x41..=0x5A) => {
            Some(Key::Char(char::from(n as u8).to_ascii_lowercase()))
        }
        n if (VK_F1.0..=VK_F24.0).contains(&n) => Some(Key::F((n - VK_F1.0 + 1) as u8)),
        _ => KEYS.iter().find(|(k, _)| *k == vk).map(|(_, key)| *key),
    }
}

fn vk_of(key: Key) -> VIRTUAL_KEY {
    match key {
        Key::Char(c) if c.is_ascii_alphanumeric() => VIRTUAL_KEY(c.to_ascii_uppercase() as u16),
        Key::F(n) => VIRTUAL_KEY(VK_F1.0 + u16::from(n) - 1),
        _ => KEYS.iter().find(|(_, k)| *k == key).map_or(NO_KEY, |k| k.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_has_a_code() {
        let signs = ('a'..='z').chain('0'..='9');
        let signs = signs.chain(paw_core::shortcuts::SIGNS.chars());
        let keys = signs.map(Key::Char).chain((1..=24).map(Key::F));
        for key in keys.chain(KEYS.iter().map(|(_, k)| *k)) {
            assert_eq!(key_of(vk_of(key)), Some(key), "{key}");
        }
    }

    #[test]
    fn releases_follow_presses() {
        assert!(!is_taken(VK_TAB, true));
        take(VK_TAB);
        assert!(is_taken(VK_TAB, false) && is_taken(VK_TAB, true));
        assert!(!is_taken(VK_TAB, true));
    }
}
