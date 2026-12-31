//! Who types or clicks for the user, looks at the screen, uses the camera
//! or the microphone, as far as Windows tells, for the activity monitor
//! (`paw_core::activity`).
//!
//! Keys and clicks sent by programs (`SendInput`) are seen by our low-level
//! hooks; whose they are, see `injector`. For the rest see `uses`. X clients
//! of our own X server are followed there.

mod handles;
mod injector;
mod uses;

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::mpsc;

use paw_core::activity::{Deed, Party, Report, Throttle, Way, Whom, report};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, LLMHF_INJECTED, MSG,
    MSLLHOOKSTRUCT, SetWindowsHookExW, WH_MOUSE_LL, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEHWHEEL,
    WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_XBUTTONDOWN, WindowFromPoint,
};

use injector::{Sender, sender};

/// Input a hook saw.
struct Injected {
    deed: Deed,
    /// 0: not known.
    by: u32,
    /// The window it goes to; 0: none in particular.
    to: isize,
}

static INJECTED: OnceLock<mpsc::Sender<Injected>> = OnceLock::new();

/// From the keyboard hook, which must be quick: a key came that no keyboard
/// sent.
pub(crate) fn key_injected() {
    injected(Deed::Type, || unsafe { GetForegroundWindow() });
}

/// Inside a low-level hook.
fn injected(deed: Deed, to: impl FnOnce() -> HWND) {
    thread_local! {
        static THROTTLE: RefCell<Throttle<(Deed, u32, isize)>> = RefCell::default();
    }
    let Some(tell) = INJECTED.get() else { return };
    let by = match sender() {
        Sender::Known(pid) => pid,
        Sender::Unknown => 0,
        Sender::Skipped => return,
    };
    let to = to().0 as isize;
    if THROTTLE.with_borrow_mut(|t| t.passes((deed, by, to))) {
        let _ = tell.send(Injected { deed, by, to });
    }
}

/// Looks from now on, on threads of its own.
pub fn start() {
    let (tell, told) = mpsc::channel();
    if INJECTED.set(tell).is_err() {
        return;
    }
    let spawn = |name: &str, run: Box<dyn FnOnce() + Send>| {
        let thread = std::thread::Builder::new().name(name.into());
        if let Err(err) = thread.spawn(run) {
            log::warn!("activity: {err}");
        }
    };
    spawn(
        "paw-activity",
        Box::new(move || told.into_iter().for_each(tell_injected)),
    );
    spawn("paw-activity-mouse", Box::new(watch_mouse));
    spawn("paw-activity-uses", Box::new(uses::watch));
    spawn("paw-activity-screen", Box::new(uses::watch_screen));
}

fn tell_injected(seen: Injected) {
    // At once: the program may end soon.
    let who = crate::process::party(seen.by);
    if is_input_method(&who) {
        return;
    }
    let window = HWND(seen.to as *mut _);
    let pid = crate::process::window_pid(window);
    let pid = match crate::process::image_path(pid) {
        Some(path) => crate::process::effective_pid(window, pid, &path),
        None => pid,
    };
    let whom = match pid {
        0 => Whom::Everything,
        pid => Whom::App {
            pid,
            name: String::new(),
        },
    };
    report(Report {
        who,
        deed: seen.deed,
        whom,
        way: Way::System,
    });
}

/// Windows' own keyboards on the screen, emoji panel and handwriting: there
/// it is the user who types.
fn is_input_method(who: &Party) -> bool {
    const THEIRS: [&str; 4] = ["textinputhost", "osk", "tabtip", "ctfmon"];
    let Some(program) = &who.program else {
        return false;
    };
    let path = program.to_string_lossy().to_lowercase();
    let places = [
        r"c:\windows\",
        r"c:\program files\common files\microsoft shared\",
    ];
    let system = std::env::var("SystemRoot").map(|r| r.to_lowercase() + r"\");
    let at_home = places.iter().any(|p| path.starts_with(p))
        || system.is_ok_and(|root| path.starts_with(&root));
    at_home && THEIRS.contains(&who.name.to_lowercase().as_str())
}

/// The mouse has a hook of its own thread: every move waits for it, so
/// nothing else is done there.
fn watch_mouse() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        if let Err(err) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0) {
            log::warn!("activity: mouse hook: {err}");
            return;
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
    if code >= 0 && info.flags & LLMHF_INJECTED != 0 && info.dwExtraInfo != crate::win_key::OURS {
        let clicks = matches!(
            wparam.0 as u32,
            WM_LBUTTONDOWN
                | WM_RBUTTONDOWN
                | WM_MBUTTONDOWN
                | WM_XBUTTONDOWN
                | WM_MOUSEWHEEL
                | WM_MOUSEHWHEEL
        );
        // Moves alone go to nobody in particular.
        injected(Deed::Click, || match clicks {
            true => unsafe { WindowFromPoint(info.pt) },
            false => HWND::default(),
        });
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn tell(who: Party, deed: Deed) {
    report(Report {
        who,
        deed,
        whom: Whom::Everything,
        way: Way::System,
    });
}
