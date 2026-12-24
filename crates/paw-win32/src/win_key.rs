//! The Windows key pressed and released on its own. Explorer opens Start on
//! it; in shell mode PawShell opens its Apps window instead. The immersive
//! shell we host would open Start as well: to it the tap is made to look
//! like a combination, by another key pressed before Win goes up. Win+X
//! combinations are left alone.
//!
//! Ctrl+Shift+Esc, Task Manager's key, is Explorer's too: here it starts
//! Task Manager.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_LWIN,
    VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Marks the keys we send ourselves ("PAWK").
const OURS: usize = 0x5041_574B;
/// A key no keyboard has and no app knows.
const NO_KEY: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

type Watch = (HHOOK, Box<dyn Fn()>);

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
    /// Win is down and no other key was pressed since.
    static ALONE: Cell<bool> = const { Cell::new(false) };
    /// Win was held for something done with the mouse (see [`used`]).
    static USED: Cell<bool> = const { Cell::new(false) };
    /// Win is down (auto-repeat sends more key-downs while held).
    static HELD: Cell<bool> = const { Cell::new(false) };
}

/// Active while alive; the installing thread must pump messages.
pub struct WinKeyWatch(());

impl Drop for WinKeyWatch {
    fn drop(&mut self) {
        if let Some((hook, _)) = WATCH.with(|w| w.borrow_mut().take()) {
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
            }
        }
    }
}

/// Win, held now, goes with something done with the mouse: releasing it is
/// not a tap. Call on the thread that watches; the hook sees no mouse.
pub fn used() {
    if HELD.get() {
        USED.set(true);
    }
}

/// Calls `on_tap` when the Windows key is tapped alone. It runs inside the
/// hook: it must only signal.
pub fn watch(on_tap: impl Fn() + 'static) -> Option<WinKeyWatch> {
    let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), None, 0) }.ok()?;
    WATCH.with(|w| *w.borrow_mut() = Some((hook, Box::new(on_tap))));
    Some(WinKeyWatch(()))
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    if code >= 0 && info.dwExtraInfo != OURS {
        let is_win = info.vkCode == VK_LWIN.0 as u32 || info.vkCode == VK_RWIN.0 as u32;
        let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        if is_win && down {
            // Only the first key-down starts a tap; repeats change nothing.
            if !HELD.replace(true) {
                ALONE.set(true);
                USED.set(false);
            }
        } else if is_win {
            HELD.set(false);
            if ALONE.replace(false) {
                let used = USED.replace(false);
                WATCH.with(|w| {
                    if !used
                        && let Ok(w) = w.try_borrow()
                        && let Some((_, on_tap)) = w.as_ref()
                    {
                        on_tap();
                    }
                });
                // This key-up is replaced by ours, with a key before it.
                if release_unnoticed(VIRTUAL_KEY(info.vkCode as u16)) {
                    return LRESULT(1);
                }
            }
        } else if down {
            // Win+something: a shortcut, not a tap.
            ALONE.set(false);
            let held = |key: u16| unsafe { GetAsyncKeyState(key as i32) } < 0;
            if info.vkCode == VK_ESCAPE.0 as u32 && held(VK_CONTROL.0) && held(VK_SHIFT.0) {
                // Not inside the hook: it must return at once.
                let _ = std::thread::Builder::new()
                    .name("paw-taskmgr".into())
                    .spawn(|| {
                        if let Err(err) = crate::system::launch("taskmgr.exe", &[]) {
                            log::error!("Task Manager: {err:#}");
                        }
                    });
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Lets `win` go up as if it had been part of a combination: Start opens
/// only for the key alone. False when Windows did not take the keys.
fn release_unnoticed(win: VIRTUAL_KEY) -> bool {
    let key = |vk, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
                dwExtraInfo: OURS,
                ..Default::default()
            },
        },
    };
    let keys = [
        key(NO_KEY, KEYBD_EVENT_FLAGS(0)),
        key(NO_KEY, KEYEVENTF_KEYUP),
        key(win, KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY),
    ];
    let sent = unsafe { SendInput(&keys, std::mem::size_of::<INPUT>() as i32) };
    // Otherwise the real key-up goes on: Win must not stay down.
    sent as usize == keys.len()
}
