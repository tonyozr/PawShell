//! Windows' virtual desktops: which there are, which is shown, and what is
//! on the others.
//!
//! The documented interface (`IVirtualDesktopManager`) only tells about
//! windows. The list and the current one are in the registry, where the
//! system keeps them up to date as they change; the interfaces its own
//! shell uses get new identifiers with every other build, so only what
//! cannot be done otherwise is asked of them (`desktop_views`: moving
//! windows). Changing desktops goes the user's way: Win+Ctrl+arrows.

use std::sync::mpsc::{Sender, channel};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use windows::Win32::Foundation::{ERROR_SUCCESS, HWND};
use windows::Win32::Graphics::Dwm::{DWM_CLOAKED_SHELL, DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Registry::*;
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetPropW, GetWindowLongPtrW, IsHungAppWindow, SPI_GETCLIENTAREAANIMATION,
    SPI_SETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetWindowLongPtrW,
    SystemParametersInfoW, WS_EX_NOACTIVATE,
};
use windows::core::{BOOL, GUID, HSTRING, w};

use crate::hwnd;

const EXPLORER: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer";

/// The desktops in the user's order. Always at least one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Desktops {
    pub current: usize,
    pub names: Vec<String>,
    ids: Vec<GUID>,
}

impl Desktops {
    /// Which of them a window is on; none for one on every desktop.
    pub fn of_window(&self, window: u64) -> Option<usize> {
        let id = ask(hwnd(window)).1.filter(|id| *id != NOWHERE)?;
        self.ids.iter().position(|d| *d == id)
    }

    pub(crate) fn ids(&self) -> &[GUID] {
        &self.ids
    }
}

fn value(key: &str, name: &str) -> Option<Vec<u8>> {
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    let mut len = 0u32;
    let read = |data: Option<*mut core::ffi::c_void>, len: &mut u32| unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &name,
            RRF_RT_ANY,
            None,
            data,
            Some(len),
        )
    };
    if read(None, &mut len) != ERROR_SUCCESS {
        return None;
    }
    let mut data = vec![0u8; len as usize];
    if read(Some(data.as_mut_ptr().cast()), &mut len) != ERROR_SUCCESS {
        return None;
    }
    data.truncate(len as usize);
    Some(data)
}

fn guids(data: &[u8]) -> Vec<GUID> {
    let guid = |b: &[u8]| GUID {
        data1: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        data2: u16::from_le_bytes([b[4], b[5]]),
        data3: u16::from_le_bytes([b[6], b[7]]),
        data4: [b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]],
    };
    data.as_chunks::<16>().0.iter().map(|b| guid(b)).collect()
}

/// Windows 10 before 21H2 kept the current one by logon session.
fn session_key() -> Option<String> {
    let mut session = 0;
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) }.ok()?;
    Some(format!(r"{EXPLORER}\SessionInfo\{session}\VirtualDesktops"))
}

fn read_current() -> Option<GUID> {
    let root = format!(r"{EXPLORER}\VirtualDesktops");
    value(&root, "CurrentVirtualDesktop")
        .or_else(|| value(&session_key()?, "CurrentVirtualDesktop"))
        .and_then(|d| guids(&d).first().copied())
}

pub fn read() -> Desktops {
    let root = format!(r"{EXPLORER}\VirtualDesktops");
    let ids = value(&root, "VirtualDesktopIDs").map_or_else(Vec::new, |d| guids(&d));
    let current = read_current();
    let names = (ids.iter().enumerate())
        .map(|(i, id)| {
            value(&format!(r"{root}\Desktops\{{{id:?}}}"), "Name")
                .map(|d| {
                    let wide: Vec<u16> = (d.as_chunks::<2>().0.iter())
                        .map(|c| u16::from_le_bytes(*c))
                        .collect();
                    crate::from_wide(&wide)
                })
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| format!("Desktop {}", i + 1))
        })
        .collect::<Vec<_>>();
    if ids.is_empty() {
        // Never used by this user: the one there is has no entry.
        return Desktops {
            current: 0,
            names: vec!["Desktop 1".into()],
            ids: vec![GUID::zeroed()],
        };
    }
    Desktops {
        current: (ids.iter().position(|id| Some(*id) == current)).unwrap_or(0),
        names,
        ids,
    }
}

/// Calls `changed` whenever desktops come, go, are renamed or switched, for
/// as long as it returns true.
pub fn watch(changed: impl Fn() -> bool + Send + 'static) {
    let run = move || {
        let mut last = read();
        loop {
            if !wait_for_change() {
                // No such key before the first desktop is added.
                std::thread::sleep(Duration::from_secs(5));
            }
            let now = read();
            if now != last {
                last = now;
                if !changed() {
                    return;
                }
            }
        }
    };
    let spawned = std::thread::Builder::new()
        .name("paw-desktops".into())
        .spawn(run);
    if let Err(err) = spawned {
        log::warn!("virtual desktops are not watched: {err}");
    }
}

/// Waits until something under the desktops' key changes; false when there
/// is no key to watch.
fn wait_for_change() -> bool {
    let root = format!(r"{EXPLORER}\VirtualDesktops");
    // Where the current one is, if it is not with the rest.
    let path = match value(&root, "CurrentVirtualDesktop") {
        Some(_) => Some(root),
        None => session_key(),
    };
    let Some(path) = path else { return false };
    let mut key = HKEY::default();
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(path),
            None,
            KEY_NOTIFY,
            &mut key,
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let what = REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_CHANGE_NAME;
        let waited = RegNotifyChangeKeyValue(key, true, what, None, false);
        let _ = RegCloseKey(key);
        waited == ERROR_SUCCESS
    }
}

/// Keeps Windows from sliding the whole screen sideways in a change of
/// desktops that starts now: that takes more than half a second, and on a
/// wide monitor it is dizzying. It asks the animations setting as the
/// change starts, so that is off for a moment, untold and not saved.
pub(crate) fn without_sliding() {
    /// How many times it was asked for, while the setting is off by us.
    static OFF: Mutex<Option<u32>> = Mutex::new(None);
    fn set(on: bool) {
        let value = usize::from(on) as *mut std::ffi::c_void;
        let quietly = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
        let done =
            unsafe { SystemParametersInfoW(SPI_SETCLIENTAREAANIMATION, 0, Some(value), quietly) };
        if let Err(err) = done {
            log::debug!("animations not set to {on}: {err}");
        }
    }
    let mut off = OFF.lock().unwrap_or_else(|e| e.into_inner());
    let turn = match *off {
        Some(turn) => turn.wrapping_add(1),
        None => {
            let mut on = BOOL(0);
            let told = unsafe {
                SystemParametersInfoW(
                    SPI_GETCLIENTAREAANIMATION,
                    0,
                    Some((&raw mut on).cast()),
                    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                )
            };
            // The user has them off anyway.
            if told.is_err() || !on.as_bool() {
                return;
            }
            set(false);
            0
        }
    };
    *off = Some(turn);
    drop(off);
    let back = move || {
        std::thread::sleep(Duration::from_millis(400));
        let mut off = OFF.lock().unwrap_or_else(|e| e.into_inner());
        // Else a later one puts it back.
        if *off == Some(turn) {
            set(true);
            *off = None;
        }
    };
    let spawned = std::thread::Builder::new()
        .name("paw-animations".into())
        .spawn(back);
    if spawned.is_err() {
        set(true);
        *OFF.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Shows another desktop: as many Win+Ctrl+arrow presses as it is away.
pub fn switch_to(index: usize) {
    let desktops = read();
    if index >= desktops.ids.len() || index == desktops.current {
        return;
    }
    let arrow = if index > desktops.current {
        VK_RIGHT
    } else {
        VK_LEFT
    };
    if !press(arrow, index.abs_diff(desktops.current)) {
        log::warn!("the desktop is not switched: input refused");
    }
}

/// Presses a key with Win and Ctrl held, some times over.
fn press(vk: VIRTUAL_KEY, times: usize) -> bool {
    let extended = if matches!(vk, VK_LEFT | VK_RIGHT) {
        KEYEVENTF_EXTENDEDKEY
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    let key = |vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
                // Not for the shell's shortcuts.
                dwExtraInfo: crate::win_key::OURS,
                ..Default::default()
            },
        },
    };
    let (down, up) = (KEYBD_EVENT_FLAGS(0), KEYEVENTF_KEYUP);
    let mut keys = vec![key(VK_LWIN, down), key(VK_LCONTROL, down)];
    for _ in 0..times {
        keys.push(key(vk, extended));
        keys.push(key(vk, extended | up));
    }
    keys.extend([key(VK_LCONTROL, up), key(VK_LWIN, up)]);
    without_sliding();
    let sent = unsafe { SendInput(&keys, size_of::<INPUT>() as i32) };
    sent as usize == keys.len()
}

/// Whether the system takes a key with Win and Ctrl. One it does not take
/// goes to the program in front, and Ctrl+F4 closes things there.
fn is_taken(vk: VIRTUAL_KEY) -> bool {
    const ID: i32 = 0x7061;
    unsafe {
        if RegisterHotKey(None, ID, MOD_WIN | MOD_CONTROL, vk.0.into()).is_err() {
            return true;
        }
        let _ = UnregisterHotKey(None, ID);
    }
    false
}

/// The desktops once `done` says so of them; None if it does not come to
/// that.
fn once(done: impl Fn(&Desktops) -> bool) -> Option<Desktops> {
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_millis(1500) {
        let now = read();
        if done(&now) {
            return Some(now);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

/// Goes to a desktop and waits until it is shown. Keys that come while
/// Windows is still busy with the last change are lost: again then.
fn go_to(id: GUID) -> bool {
    for _ in 0..5 {
        let now = read();
        let Some(index) = now.ids.iter().position(|i| *i == id) else {
            return false;
        };
        if index == now.current {
            return true;
        }
        switch_to(index);
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_millis(350) {
            if read_current() == Some(id) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    false
}

/// Makes a new desktop, the last one. Windows goes to it: back from there.
fn add() -> bool {
    let before = read();
    let count = before.ids.len();
    if !is_taken(VK_D) || !press(VK_D, 1) {
        return false;
    }
    let Some(now) = once(|now| now.ids.len() > count && now.current >= count) else {
        return false;
    };
    // The first one has no id before there is a second.
    let home = before.ids[before.current];
    go_to(if now.ids.contains(&home) {
        home
    } else {
        now.ids[before.current]
    })
}

/// Removes a desktop; Windows moves its windows to the one beside it. It
/// only removes the one shown: there, and back.
fn remove(index: usize) -> bool {
    let before = read();
    let Some(&gone) = before.ids.get(index).filter(|_| before.ids.len() > 1) else {
        return false;
    };
    if !is_taken(VK_F4) {
        return false;
    }
    let shown = |d: &Desktops| d.ids.get(d.current).copied();
    let home = shown(&before);
    if !go_to(gone) {
        return false;
    }
    // Lost while Windows is busy, as in `go_to`. Never pressed on another.
    for _ in 0..5 {
        let now = read();
        if !now.ids.contains(&gone) || shown(&now) != Some(gone) || !press(VK_F4, 1) {
            break;
        }
        let pressed = std::time::Instant::now();
        while pressed.elapsed() < Duration::from_millis(500) && read().ids.contains(&gone) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    // Two values in the registry: the current one may be told later.
    let left = |now: &Desktops| !now.ids.contains(&gone) && read_current() != Some(gone);
    let Some(now) = once(left) else {
        return false;
    };
    match home.filter(|home| now.ids.contains(home)) {
        Some(home) => go_to(home),
        None => true,
    }
}

/// One change at a time, not in the caller's: each takes a while.
fn change(what: &'static str, act: impl FnOnce() -> bool + Send + 'static) {
    static ONE: Mutex<()> = Mutex::new(());
    let run = move || {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        if !act() {
            log::warn!("virtual desktops: {what} did not work");
        }
    };
    let spawned = std::thread::Builder::new()
        .name("paw-desktops-change".into())
        .spawn(run);
    if let Err(err) = spawned {
        log::warn!("virtual desktops: {what}: {err}");
    }
}

/// Makes desktops at the end, or removes the last ones, until there are
/// `count`. The one shown stays, if it is still there.
pub fn set_count(count: usize) {
    // Whoever asks may ask for anything.
    let count = count.clamp(1, 32);
    change("another number of them", move || {
        loop {
            let now = read().ids.len();
            let done = match now.cmp(&count) {
                std::cmp::Ordering::Less => add(),
                std::cmp::Ordering::Equal => return true,
                std::cmp::Ordering::Greater => remove(now - 1),
            };
            if !done {
                return false;
            }
        }
    });
}

/// Removes one; its windows stay, on the desktop beside it.
pub fn remove_desktop(index: usize) {
    change("removing one", move || remove(index));
}

/// Whether windows can be moved to other desktops: not by every Windows.
pub fn moves_windows() -> bool {
    crate::desktop_views::possible()
}

/// Moves a window to a desktop, any program's. The one shown stays.
pub fn move_window(window: u64, to: usize) {
    change("moving a window", move || {
        crate::desktop_views::put(window, to)
    });
}

/// The desktop of a window the system's shell knows, but put on none.
const NOWHERE: GUID = GUID::zeroed();

/// Where a window is, as the system's shell knows it: whether on the
/// current desktop, and on which.
type Answer = (Option<bool>, Option<GUID>);

/// Asked on a thread of its own. A call waiting in the caller's apartment
/// would deliver its window events meanwhile, into the middle of whatever
/// asks (the tracker).
fn ask(window: HWND) -> Answer {
    type Question = (u64, Sender<Answer>);
    static THREAD: LazyLock<Mutex<Option<Sender<Question>>>> = LazyLock::new(|| {
        let (tx, rx) = channel::<Question>();
        let run = move || {
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let mut manager: Option<IVirtualDesktopManager> = None;
            for (window, answer) in rx {
                let window = hwnd(window);
                if manager.is_none() {
                    manager =
                        unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL) }.ok();
                }
                let told = manager.as_ref().map_or((None, None), |m| unsafe {
                    (
                        (m.IsWindowOnCurrentVirtualDesktop(window).ok()).map(|b| b.as_bool()),
                        m.GetWindowDesktopId(window).ok(),
                    )
                });
                let _ = answer.send(told);
            }
        };
        let spawned = std::thread::Builder::new()
            .name("paw-desktop-manager".into())
            .spawn(run);
        Mutex::new(spawned.is_ok().then_some(tx))
    });
    let (tx, rx) = channel();
    let thread = THREAD.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if thread.is_none_or(|t| t.send((window.0 as usize as u64, tx)).is_err()) {
        return (None, None);
    }
    // The system's shell may be busy or starting: nobody waits long for it.
    rx.recv_timeout(Duration::from_millis(500))
        .unwrap_or_default()
}

/// Why the compositor does not show a window that is visible to Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Shown.
    Here,
    /// On another virtual desktop.
    Elsewhere,
    /// Hidden otherwise: a suspended Store app.
    Hidden,
}

pub fn place(window: u64) -> Place {
    let window = hwnd(window);
    let mut cloaked = 0u32;
    let _ = unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    if cloaked == 0 {
        return Place::Here;
    }
    if cloaked != DWM_CLOAKED_SHELL {
        return Place::Hidden;
    }
    match ask(window) {
        (Some(false), Some(id)) if id != NOWHERE => Place::Elsewhere,
        _ => Place::Hidden,
    }
}

/// Puts a shown window that is on no desktop, so seen on all of them, on
/// the current one. Discord's comes out so: a window without a taskbar
/// button (`ITaskbarList::DeleteTab`) as it is shown gets no desktop, and
/// when the button is added after all nobody but Explorer sees to it. The
/// system's shell looks at a window anew when its style changes, so that
/// is changed and at once changed back. Windows pinned to all desktops have
/// an id for that, and those still without a button are left alone.
pub(crate) fn settle(window: HWND) {
    let deleted = !unsafe { GetPropW(window, w!("ITaskList_Deleted")) }.is_invalid();
    if deleted
        || place(window.0 as usize as u64) != Place::Here
        || ask(window).1 != Some(NOWHERE)
        // It is told of the change, and that waits for it.
        || unsafe { IsHungAppWindow(window) }.as_bool()
    {
        return;
    }
    // Not seen, and does nothing to a window that is active already.
    let turn = || unsafe {
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE);
        SetWindowLongPtrW(window, GWL_EXSTYLE, style ^ WS_EX_NOACTIVATE.0 as isize);
    };
    turn();
    turn();
    log::info!("window {:x} was on no desktop", window.0 as usize);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_read_as_the_registry_has_them() {
        let bytes = [
            0x89, 0xf6, 0x3b, 0x22, 0x01, 0x02, 0x03, 0x04, 5, 6, 7, 8, 9, 10, 11, 12, 0xff,
        ];
        let ids = guids(&bytes);
        assert_eq!(ids.len(), 1, "a broken tail is left out");
        assert_eq!(
            format!("{:?}", ids[0]),
            "223BF689-0201-0403-0506-0708090A0B0C"
        );
    }

    /// Does to a window what Electron does to Discord's.
    #[test]
    fn a_window_given_its_button_late_gets_a_desktop() {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
        use windows::Win32::UI::Shell::{ITaskbarList, TaskbarList};
        use windows::Win32::UI::WindowsAndMessaging::*;

        let pump = |ms: u64| {
            let until = std::time::Instant::now() + Duration::from_millis(ms);
            let mut msg = MSG::default();
            while std::time::Instant::now() < until {
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe { DispatchMessageW(&msg) };
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("PawShell test"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                200,
                100,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            pump(600);
            let taskbar =
                CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_INPROC_SERVER);
            let known = ask(window).1.is_some_and(|id| id != NOWHERE);
            if let (true, Ok(taskbar)) = (known, taskbar)
                && taskbar.HrInit().is_ok()
            {
                let _ = ShowWindow(window, SW_HIDE);
                pump(300);
                taskbar.DeleteTab(window).unwrap();
                let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                pump(500);
                let style = GetWindowLongPtrW(window, GWL_EXSTYLE);
                settle(window);
                pump(300);
                assert_eq!(ask(window).1, Some(NOWHERE), "it has no button");
                taskbar.AddTab(window).unwrap();
                settle(window);
                pump(500);
                assert_eq!(read().of_window(window.0 as u64), Some(read().current));
                assert_eq!(GetWindowLongPtrW(window, GWL_EXSTYLE), style);
            } else {
                eprintln!("no system shell with virtual desktops here: not checked");
            }
            let _ = DestroyWindow(window);
        }
    }

    #[test]
    fn there_is_always_a_current_desktop() {
        let d = read();
        assert!(d.current < d.names.len());
        assert_eq!(d.names.len(), d.ids.len());
    }
}
