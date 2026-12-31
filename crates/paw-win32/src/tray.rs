//! Notification-area host, for shell mode.
//!
//! Applications call `Shell_NotifyIcon`, which finds the window of class
//! `Shell_TrayWnd` and sends it `WM_COPYDATA` (`dwData == 1`) carrying a
//! `TRAYNOTIFYDATA`: a signature, the `NIM_*` command and a
//! `NOTIFYICONDATA` whose handles are stored as 32-bit values, so 32- and
//! 64-bit apps send the same layout. Explorer's taskbar is that window
//! normally; without Explorer, PawShell creates one and shows the icons in
//! the menu bar. Clicks go back as the app's callback message.
//!
//! `Shell_NotifyIconGetRect` asks the same window where an icon is
//! (`dwData == 3`). Some apps ignore clicks on their icon without an answer
//! (Tauri's `tray-icon`), so the UI reports where it draws each one.

/// Size asked for a sharper copy of an icon (twice the 16 px it is shown at).
const LARGE_ICON_SIZE: i32 = 32;
/// Up to this [`crate::icon::difference`], an icon is the app's own icon,
/// not a status variant (a notification dot already makes about 0.03).
const SAME_ICON: f32 = 0.02;

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Mutex;

use paw_core::{EventSender, Notification, NotificationTarget, ShellEvent, TrayClick, TrayIcon};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const SIGNATURE: u32 = 0x3475_3423;
const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIM_SETVERSION: u32 = 4;
const NIF_MESSAGE: u32 = 0x1;
const NIF_ICON: u32 = 0x2;
const NIF_TIP: u32 = 0x4;
const NIF_STATE: u32 = 0x8;
const NIF_INFO: u32 = 0x10;
const NIF_GUID: u32 = 0x20;
/// Balloon icon kinds (`dwInfoFlags & NIIF_ICON_MASK`).
const NIIF_USER: u32 = 0x4;
const NIIF_ICON_MASK: u32 = 0xf;
const NIN_BALLOONSHOW: u32 = WM_USER + 2;
const NIN_BALLOONUSERCLICK: u32 = WM_USER + 5;
const NIS_HIDDEN: u32 = 0x1;
const NIN_SELECT: u32 = WM_USER;
const SWEEP_TIMER: usize = 1;

/// `NOTIFYICONDATAW` as it travels in `WM_COPYDATA` (handles as u32).
#[repr(C)]
#[derive(Clone, Copy)]
struct NotifyIconData32 {
    cb_size: u32,
    hwnd: u32,
    uid: u32,
    flags: u32,
    callback_message: u32,
    hicon: u32,
    tip: [u16; 128],
    state: u32,
    state_mask: u32,
    info: [u16; 256],
    timeout_or_version: u32,
    info_title: [u16; 64],
    info_flags: u32,
    guid: [u8; 16],
    balloon_icon: u32,
}

#[repr(C)]
struct TrayNotifyData {
    signature: u32,
    message: u32,
    data: NotifyIconData32,
}

/// `Shell_NotifyIconGetRect`'s question, as it travels in `WM_COPYDATA`.
#[repr(C)]
#[derive(Clone, Copy)]
struct IconIdentifier32 {
    signature: u32,
    /// What to tell: [`ASKS_ORIGIN`] or [`ASKS_SIZE`].
    message: u32,
    cb_size: u32,
    padding: u32,
    hwnd: u32,
    uid: u32,
    guid: [u8; 16],
}

const ASKS_ORIGIN: u32 = 1;
const ASKS_SIZE: u32 = 2;

/// What we remember about an icon to send clicks back.
#[derive(Clone, Copy)]
struct Owner {
    hwnd: u32,
    uid: u32,
    callback_message: u32,
    version: u32,
}

struct Entry {
    owner: Owner,
    /// Stable identity, see [`TrayIcon::key`].
    key: String,
    /// Display name of the owning app (for notifications).
    app: String,
    /// How to start the owner again, when known.
    command: Option<Vec<String>>,
    guid: Option<[u8; 16]>,
    tooltip: String,
    icon: Option<paw_core::IconData>,
    hidden: bool,
    shown: bool,
}

struct Host {
    events: EventSender,
    entries: HashMap<u64, Entry>,
    next_id: u64,
    /// Large icons of the owners' executables, by path.
    exe_icons: HashMap<std::path::PathBuf, Option<paw_core::IconData>>,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

/// Owners by icon id, readable from the UI thread for clicks.
static OWNERS: Mutex<Option<HashMap<u64, Owner>>> = Mutex::new(None);

/// Where the icons are on the screen (pixels), by icon id: as last drawn, or
/// where the click was if that is elsewhere.
static PLACES: Mutex<Option<HashMap<u64, RECT>>> = Mutex::new(None);

/// Creates the `Shell_TrayWnd` window on its own thread. Call only when no
/// other shell provides one.
pub fn start(events: EventSender) {
    std::thread::Builder::new()
        .name("paw-tray".into())
        .spawn(move || run(events))
        .expect("spawning tray thread");
}

fn run(events: EventSender) {
    HOST.with(|h| {
        *h.borrow_mut() = Some(Host {
            events: events.clone(),
            entries: HashMap::new(),
            next_id: 1,
            exe_icons: HashMap::new(),
        })
    });
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            lpszClassName: w!("Shell_TrayWnd"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let window = match CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            w!("Shell_TrayWnd"),
            None,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        ) {
            Ok(window) => window,
            Err(err) => {
                log::error!("tray window: {err}");
                return;
            }
        };
        SetTimer(Some(window), SWEEP_TIMER, 5000, None);
        // Apps that started before us re-add their icons on this message.
        let created = RegisterWindowMessageW(w!("TaskbarCreated"));
        let _ = SendNotifyMessageW(HWND_BROADCAST, created, WPARAM(0), LPARAM(0));
        log::info!("notification area ready");
        crate::taskbar::start(events, window.0 as isize);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COPYDATA => {
            let copy = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
            if copy.dwData == 1 && copy.cbData as usize >= 8 + 24 {
                // Older senders pass shorter structs: copy what arrived.
                let mut data: TrayNotifyData = unsafe { std::mem::zeroed() };
                let len = (copy.cbData as usize).min(std::mem::size_of::<TrayNotifyData>());
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        copy.lpData as *const u8,
                        &mut data as *mut _ as *mut u8,
                        len,
                    )
                };
                if data.signature == SIGNATURE {
                    let ok = HOST.with(|h| {
                        h.borrow_mut()
                            .as_mut()
                            .is_some_and(|host| host.handle(data.message, &data.data))
                    });
                    return LRESULT(ok as isize);
                }
            }
            if copy.dwData == 3 && copy.cbData as usize >= std::mem::size_of::<IconIdentifier32>() {
                let asked =
                    unsafe { std::ptr::read_unaligned(copy.lpData as *const IconIdentifier32) };
                if asked.signature == SIGNATURE {
                    let place =
                        HOST.with(|h| h.borrow().as_ref().and_then(|host| host.place(&asked)));
                    return LRESULT(place.unwrap_or(0));
                }
            }
            // AppBar messages (dwData 0): not supported; answer "no".
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == SWEEP_TIMER => {
            HOST.with(|h| {
                if let Some(host) = h.borrow_mut().as_mut() {
                    host.sweep();
                }
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

impl Host {
    fn find(&self, data: &NotifyIconData32) -> Option<u64> {
        let guid = (data.flags & NIF_GUID != 0).then_some(data.guid);
        self.find_by(data.hwnd, data.uid, guid)
    }

    fn find_by(&self, hwnd: u32, uid: u32, guid: Option<[u8; 16]>) -> Option<u64> {
        self.entries
            .iter()
            .find(|(_, e)| match (guid, e.guid) {
                (Some(g), Some(eg)) => g == eg,
                _ => e.owner.hwnd == hwnd && e.owner.uid == uid,
            })
            .map(|(id, _)| *id)
    }

    /// An icon's origin or size, packed as the shell expects it.
    /// `None` for icons not known or not drawn yet.
    fn place(&self, asked: &IconIdentifier32) -> Option<isize> {
        let guid = (asked.guid != [0; 16]).then_some(asked.guid);
        let id = self.find_by(asked.hwnd, asked.uid, guid)?;
        let place = PLACES.lock().unwrap().as_ref()?.get(&id).copied()?;
        let (x, y) = match asked.message {
            ASKS_ORIGIN => (place.left, place.top),
            ASKS_SIZE => (place.right - place.left, place.bottom - place.top),
            _ => return None,
        };
        Some(((x as u16 as u32) | ((y as u16 as u32) << 16)) as isize)
    }

    fn handle(&mut self, message: u32, data: &NotifyIconData32) -> bool {
        match message {
            NIM_ADD => {
                if let Some(id) = self.find(data) {
                    self.update(id, data);
                    return true;
                }
                let id = self.next_id;
                self.next_id += 1;
                let guid = (data.flags & NIF_GUID != 0).then_some(data.guid);
                let hwnd = HWND(data.hwnd as usize as *mut _);
                let exe = crate::process::image_path(crate::process::window_pid(hwnd));
                let key = icon_key(exe.as_deref(), guid, data.uid);
                let app = exe
                    .as_deref()
                    .map(crate::process::app_display_name)
                    .unwrap_or_default();
                let command = exe.as_ref().map(|exe| {
                    let args = crate::system::relaunch_args(data.hwnd as u64, exe);
                    std::iter::once(exe.to_string_lossy().into_owned())
                        .chain(args)
                        .collect()
                });
                self.entries.insert(
                    id,
                    Entry {
                        owner: Owner {
                            hwnd: data.hwnd,
                            uid: data.uid,
                            callback_message: 0,
                            version: 0,
                        },
                        key,
                        app,
                        command,
                        guid,
                        tooltip: String::new(),
                        icon: None,
                        hidden: false,
                        shown: false,
                    },
                );
                self.update(id, data);
                true
            }
            NIM_MODIFY => match self.find(data) {
                Some(id) => {
                    self.update(id, data);
                    true
                }
                None => false,
            },
            NIM_DELETE => match self.find(data) {
                Some(id) => {
                    self.remove(id);
                    true
                }
                None => false,
            },
            NIM_SETVERSION => match self.find(data) {
                Some(id) => {
                    if let Some(e) = self.entries.get_mut(&id) {
                        e.owner.version = data.timeout_or_version;
                    }
                    self.publish_owner(id);
                    true
                }
                None => false,
            },
            // NIM_SETFOCUS and anything newer: accept quietly.
            _ => true,
        }
    }

    fn update(&mut self, id: u64, data: &NotifyIconData32) {
        let Some(entry) = self.entries.get_mut(&id) else {
            return;
        };
        if data.flags & NIF_MESSAGE != 0 {
            entry.owner.callback_message = data.callback_message;
        }
        if data.flags & NIF_TIP != 0 {
            entry.tooltip = crate::from_wide(&data.tip);
        }
        if data.flags & NIF_ICON != 0 {
            // The handle belongs to the app and may be destroyed soon:
            // copy the pixels now.
            let icon = HICON(data.hicon as usize as *mut _);
            let owner = HWND(entry.owner.hwnd as usize as *mut _);
            let icon = self.sharp_icon(icon, owner);
            let Some(entry) = self.entries.get_mut(&id) else {
                return;
            };
            entry.icon = icon;
        }
        let Some(entry) = self.entries.get_mut(&id) else {
            return;
        };
        if data.flags & NIF_INFO != 0 {
            let body = crate::from_wide(&data.info);
            // An empty text takes a balloon down; there is nothing to show.
            if !body.trim().is_empty() {
                let icon =
                    if data.info_flags & NIIF_ICON_MASK == NIIF_USER && data.balloon_icon != 0 {
                        crate::icon::hicon_pixels(HICON(data.balloon_icon as usize as *mut _))
                    } else {
                        entry.icon.clone()
                    };
                let _ = self
                    .events
                    .send_blocking(ShellEvent::Notification(Notification {
                        buttons: Vec::new(),
                        app: entry.app.clone(),
                        title: crate::from_wide(&data.info_title),
                        body,
                        icon,
                        target: NotificationTarget::Tray(id),
                    }));
                post_to_owner(entry.owner, NIN_BALLOONSHOW);
            }
        }
        if data.flags & NIF_STATE != 0 && data.state_mask & NIS_HIDDEN != 0 {
            entry.hidden = data.state & NIS_HIDDEN != 0;
        }
        self.publish_owner(id);
        self.publish(id);
    }

    /// Apps hand over 16 px icons, pixelated next to the smooth text of
    /// the menu bar. Get a 32 px copy of the same picture where there is
    /// one, so it is drawn scaled down: from the icon's resource, or else
    /// the executable's own icon when the tray icon is just that (status
    /// variants, which differ, keep their pixels).
    fn sharp_icon(&mut self, icon: HICON, owner: HWND) -> Option<paw_core::IconData> {
        if let Some(large) = crate::icon::hicon_resource_pixels(icon, LARGE_ICON_SIZE) {
            return Some(large);
        }
        let small = crate::icon::hicon_pixels(icon)?;
        if small.width >= LARGE_ICON_SIZE as u32 {
            return Some(small);
        }
        let large = crate::process::image_path(crate::process::window_pid(owner)).and_then(|exe| {
            self.exe_icons
                .entry(exe.clone())
                .or_insert_with(|| crate::icon::file_icon(&exe, LARGE_ICON_SIZE as u32))
                .clone()
        });
        match large {
            Some(large) if crate::icon::difference(&small, &large) <= SAME_ICON => Some(large),
            _ => Some(small),
        }
    }

    fn publish_owner(&self, id: u64) {
        if let Some(e) = self.entries.get(&id) {
            OWNERS
                .lock()
                .unwrap()
                .get_or_insert_with(HashMap::new)
                .insert(id, e.owner);
        }
    }

    fn publish(&mut self, id: u64) {
        let Some(entry) = self.entries.get_mut(&id) else {
            return;
        };
        if entry.hidden {
            if entry.shown {
                entry.shown = false;
                let _ = self.events.send_blocking(ShellEvent::TrayRemoved(id));
            }
            return;
        }
        entry.shown = true;
        let _ = self
            .events
            .send_blocking(ShellEvent::TrayUpserted(TrayIcon {
                id,
                key: entry.key.clone(),
                app: entry.app.clone(),
                tooltip: entry.tooltip.clone(),
                icon: entry.icon.clone(),
                command: entry.command.clone(),
            }));
    }

    fn remove(&mut self, id: u64) {
        if let Some(entry) = self.entries.remove(&id) {
            if let Some(owners) = OWNERS.lock().unwrap().as_mut() {
                owners.remove(&id);
            }
            if let Some(places) = PLACES.lock().unwrap().as_mut() {
                places.remove(&id);
            }
            if entry.shown {
                let _ = self.events.send_blocking(ShellEvent::TrayRemoved(id));
            }
        }
    }

    /// Drops icons of apps that exited without removing them.
    fn sweep(&mut self) {
        let dead: Vec<u64> = self
            .entries
            .iter()
            .filter(|(_, e)| unsafe { !IsWindow(Some(crate::hwnd(e.owner.hwnd as u64))).as_bool() })
            .map(|(id, _)| *id)
            .collect();
        for id in dead {
            self.remove(id);
        }
    }
}

/// The process icon `id` belongs to.
pub fn owner_pid(id: u64) -> Option<u32> {
    let owner = OWNERS.lock().unwrap().as_ref()?.get(&id).copied()?;
    Some(crate::process::window_pid(crate::hwnd(owner.hwnd as u64))).filter(|pid| *pid != 0)
}

/// Remembers where icon `id` is drawn: `rect` is left, top, right, bottom in
/// pixels of `window`'s client area.
pub fn set_place(id: u64, window: isize, rect: [i32; 4]) {
    let mut origin = POINT::default();
    if !unsafe { ClientToScreen(HWND(window as *mut _), &mut origin) }.as_bool() {
        return;
    }
    let [left, top, right, bottom] = rect;
    store_place(
        id,
        RECT {
            left: origin.x + left,
            top: origin.y + top,
            right: origin.x + right,
            bottom: origin.y + bottom,
        },
    );
}

fn store_place(id: u64, place: RECT) {
    // Not one of ours (an icon of the X server), or gone already.
    let owners = OWNERS.lock().unwrap();
    if owners.as_ref().is_some_and(|o| o.contains_key(&id)) {
        PLACES
            .lock()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .insert(id, place);
    }
}

/// The icon is where it was clicked, if it was not drawn there last (never
/// drawn, or shown in several places).
fn place_at_click(id: u64, at: POINT) {
    let known = PLACES.lock().unwrap().as_ref().is_some_and(|places| {
        places
            .get(&id)
            .is_some_and(|p| (p.left..p.right).contains(&at.x) && (p.top..p.bottom).contains(&at.y))
    });
    if !known {
        store_place(
            id,
            RECT {
                left: at.x,
                top: at.y,
                right: at.x + 1,
                bottom: at.y + 1,
            },
        );
    }
}

/// Sends a click on icon `id` to its application.
pub fn click(id: u64, kind: TrayClick) {
    let Some(owner) = OWNERS
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|o| o.get(&id).copied())
    else {
        return;
    };
    if owner.callback_message == 0 {
        return;
    }
    let window = crate::hwnd(owner.hwnd as u64);
    unsafe {
        // We just received the click, so we may hand the foreground right
        // to the app: it needs it for its menu or window.
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut pid));
        let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid);

        let mut cursor = POINT::default();
        if GetCursorPos(&mut cursor).is_ok() {
            place_at_click(id, cursor);
            crate::popups::keep_below(pid, cursor);
        }
        let post = |mouse: u32| {
            let (wparam, lparam) = if owner.version >= 4 {
                (
                    ((cursor.x as u16 as u32) | ((cursor.y as u16 as u32) << 16)) as usize,
                    (mouse | (owner.uid << 16)) as isize,
                )
            } else {
                (owner.uid as usize, mouse as isize)
            };
            let _ = PostMessageW(
                Some(window),
                owner.callback_message,
                WPARAM(wparam),
                LPARAM(lparam),
            );
        };
        match kind {
            TrayClick::Primary => {
                post(WM_LBUTTONDOWN);
                post(WM_LBUTTONUP);
                if owner.version >= 3 {
                    post(NIN_SELECT);
                }
            }
            TrayClick::Secondary => {
                post(WM_RBUTTONDOWN);
                post(WM_RBUTTONUP);
                if owner.version >= 3 {
                    post(WM_CONTEXTMENU);
                }
            }
            TrayClick::Double => {
                post(WM_LBUTTONDBLCLK);
                post(WM_LBUTTONUP);
            }
        }
    }
}

/// The click on a balloon's notification, sent back to its app.
pub fn balloon_clicked(id: u64) {
    let owner = OWNERS
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|o| o.get(&id).copied());
    if let Some(owner) = owner {
        let window = crate::hwnd(owner.hwnd as u64);
        unsafe {
            let mut pid = 0u32;
            GetWindowThreadProcessId(window, Some(&mut pid));
            let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid);
        }
        post_to_owner(owner, NIN_BALLOONUSERCLICK);
    }
}

/// Posts a notification-area event (no mouse position) to an icon's app.
fn post_to_owner(owner: Owner, event: u32) {
    if owner.callback_message == 0 {
        return;
    }
    let (wparam, lparam) = if owner.version >= 4 {
        (0, (event | (owner.uid << 16)) as isize)
    } else {
        (owner.uid as usize, event as isize)
    };
    unsafe {
        let _ = PostMessageW(
            Some(crate::hwnd(owner.hwnd as u64)),
            owner.callback_message,
            WPARAM(wparam),
            LPARAM(lparam),
        );
    }
}

/// See [`TrayIcon::key`]: `everything.exe#1`, `onedrive.exe#{guid}`.
fn icon_key(exe: Option<&std::path::Path>, guid: Option<[u8; 16]>, uid: u32) -> String {
    let exe = exe
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_else(|| "unknown".into());
    match guid {
        Some(g) => format!(
            "{exe}#{{{}}}",
            g.iter().map(|b| format!("{b:02x}")).collect::<String>()
        ),
        None => format!("{exe}#{uid}"),
    }
}

/// Quits the app behind a tray icon: asked to close its windows (hidden
/// ones too: tray apps keep theirs hidden), ended if it is still there a
/// few seconds later. Blocks: call off the UI thread.
pub fn quit_owner(id: u64) {
    let Some(owner) = OWNERS
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|o| o.get(&id).copied())
    else {
        return;
    };
    let pid = crate::process::window_pid(crate::hwnd(owner.hwnd as u64));
    if pid == 0 || pid == std::process::id() {
        return;
    }
    for left in crate::programs::close(&[pid]) {
        log::info!("tray: {pid} did not close; ending it");
        left.end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(uid: u32, flags: u32, tip: &str) -> NotifyIconData32 {
        let mut d: NotifyIconData32 = unsafe { std::mem::zeroed() };
        d.cb_size = std::mem::size_of::<NotifyIconData32>() as u32;
        d.hwnd = 0x1234;
        d.uid = uid;
        d.flags = flags;
        d.callback_message = WM_USER + 7;
        for (i, c) in tip.encode_utf16().enumerate() {
            d.tip[i] = c;
        }
        d
    }

    #[test]
    fn layout_matches_windows() {
        // NOTIFYICONDATAW with 32-bit handles, as Shell_NotifyIcon sends it.
        assert_eq!(std::mem::size_of::<NotifyIconData32>(), 956);
        assert_eq!(std::mem::size_of::<TrayNotifyData>(), 964);
        assert_eq!(std::mem::size_of::<IconIdentifier32>(), 40);
    }

    #[test]
    fn tells_where_an_icon_is() {
        let (tx, _rx) = async_channel::unbounded();
        let mut host = Host {
            events: tx,
            entries: HashMap::new(),
            // Not an id of the other tests: places are shared.
            next_id: 1000,
            exe_icons: HashMap::new(),
        };
        host.handle(NIM_ADD, &data(5, NIF_MESSAGE, ""));
        let ask = |host: &Host, uid, message| {
            host.place(&IconIdentifier32 {
                signature: SIGNATURE,
                message,
                cb_size: 40,
                padding: 0,
                hwnd: 0x1234,
                uid,
                guid: [0; 16],
            })
        };
        assert_eq!(ask(&host, 5, ASKS_ORIGIN), None);

        let drawn = RECT {
            left: -20,
            top: 4,
            right: 10,
            bottom: 28,
        };
        store_place(1000, drawn);
        // A click on it changes nothing, one elsewhere moves it there.
        place_at_click(1000, POINT { x: 0, y: 10 });
        assert_eq!(ask(&host, 5, ASKS_ORIGIN), Some(0x0004_ffec));
        assert_eq!(ask(&host, 5, ASKS_SIZE), Some(0x0018_001e));
        assert_eq!(ask(&host, 6, ASKS_ORIGIN), None);
        place_at_click(1000, POINT { x: 100, y: 200 });
        assert_eq!(ask(&host, 5, ASKS_ORIGIN), Some(0x00c8_0064));

        host.handle(NIM_DELETE, &data(5, 0, ""));
        store_place(1000, drawn);
        assert!(!PLACES.lock().unwrap().as_ref().unwrap().contains_key(&1000));
    }

    #[test]
    fn add_modify_hide_delete() {
        let (tx, rx) = async_channel::unbounded();
        let mut host = Host {
            events: tx,
            entries: HashMap::new(),
            next_id: 1,
            exe_icons: HashMap::new(),
        };
        assert!(host.handle(NIM_ADD, &data(5, NIF_MESSAGE | NIF_TIP, "Telegram")));
        let Ok(ShellEvent::TrayUpserted(icon)) = rx.try_recv() else {
            panic!("no upsert")
        };
        assert_eq!(icon.tooltip, "Telegram");
        let id = icon.id;

        assert!(host.handle(NIM_MODIFY, &data(5, NIF_TIP, "Telegram (3)")));
        let Ok(ShellEvent::TrayUpserted(icon)) = rx.try_recv() else {
            panic!("no update")
        };
        assert_eq!((icon.id, icon.tooltip.as_str()), (id, "Telegram (3)"));

        let mut hide = data(5, NIF_STATE, "");
        hide.state = NIS_HIDDEN;
        hide.state_mask = NIS_HIDDEN;
        assert!(host.handle(NIM_MODIFY, &hide));
        assert!(matches!(rx.try_recv(), Ok(ShellEvent::TrayRemoved(i)) if i == id));

        assert!(!host.handle(NIM_MODIFY, &data(6, NIF_TIP, "unknown")));
        assert!(host.handle(NIM_DELETE, &data(5, 0, "")));
        // Already hidden: nothing more to tell the UI.
        assert!(rx.try_recv().is_err());
        assert!(host.entries.is_empty());
    }
}
