//! Notices mouse clicks that land in other processes' windows, so open shell
//! menus can close like system menus do even when they never got focus.

use std::cell::RefCell;

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::*;

type Watch = (HHOOK, Box<dyn Fn()>);

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

/// Active while alive. The hook runs on the thread that created the guard,
/// which must pump messages (the GPUI main thread does).
pub struct ClickWatch(());

impl Drop for ClickWatch {
    fn drop(&mut self) {
        if let Some((hook, _)) = WATCH.with(|w| w.borrow_mut().take()) {
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
            }
        }
    }
}

/// Calls `on_foreign_click` (later, from the message loop) whenever a mouse
/// button goes down over a window of another process.
pub fn watch_foreign_clicks(on_foreign_click: impl Fn() + 'static) -> Option<ClickWatch> {
    let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), None, 0) }.ok()?;
    WATCH.with(|w| *w.borrow_mut() = Some((hook, Box::new(on_foreign_click))));
    Some(ClickWatch(()))
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let msg = wparam.0 as u32;
        if matches!(
            msg,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        ) {
            let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            let window = unsafe { WindowFromPoint(info.pt) };
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
            if pid != unsafe { GetCurrentProcessId() } {
                // Low-level hooks must return quickly: only flag it here.
                WATCH.with(|w| {
                    if let Ok(w) = w.try_borrow()
                        && let Some((_, callback)) = w.as_ref()
                    {
                        callback();
                    }
                });
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
