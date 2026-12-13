//! The Windows key pressed and released on its own. Explorer opens Start on
//! it; in shell mode nobody does, so PawShell opens its Apps window. Win+X
//! combinations are left alone, and nothing is swallowed.
//!
//! Ctrl+Shift+Esc, Task Manager's key, is Explorer's too: here it starts
//! Task Manager.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

type Watch = (HHOOK, Box<dyn Fn()>);

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
    /// Win is down and no other key was pressed since.
    static ALONE: Cell<bool> = const { Cell::new(false) };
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

/// Calls `on_tap` when the Windows key is tapped alone. It runs inside the
/// hook: it must only signal.
pub fn watch(on_tap: impl Fn() + 'static) -> Option<WinKeyWatch> {
    let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), None, 0) }.ok()?;
    WATCH.with(|w| *w.borrow_mut() = Some((hook, Box::new(on_tap))));
    Some(WinKeyWatch(()))
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let is_win = info.vkCode == VK_LWIN.0 as u32 || info.vkCode == VK_RWIN.0 as u32;
        let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        if is_win && down {
            // Only the first key-down starts a tap; repeats change nothing.
            if !HELD.replace(true) {
                ALONE.set(true);
            }
        } else if is_win {
            HELD.set(false);
            if ALONE.replace(false) {
                WATCH.with(|w| {
                    if let Ok(w) = w.try_borrow()
                        && let Some((_, on_tap)) = w.as_ref()
                    {
                        on_tap();
                    }
                });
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
