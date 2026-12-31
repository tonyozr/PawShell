//! What apps tell the taskbar about their windows: progress, badges, buttons, calls
//! for attention.
//!
//! `ITaskbarList3` runs inside the app (explorerframe.dll). It looks for the
//! window `Shell_TrayWnd`, takes the window its property `TaskbandHWND`
//! names, and sends that one plain messages. Without Explorer PawShell has
//! the first (`tray`), and here gives it the second. The messages were read
//! from explorerframe.dll of Windows 11 26300. Apps begin only once told
//! "TaskbarButtonCreated" ([`button_created`]).
//!
//! Many messengers draw the count of unread messages onto their window's
//! icon instead. The dock shows the program's own, sharper icon, so what
//! was drawn is found by comparing ([`drawn_over`]) and laid over that.
//!
//! Calls for attention (`FlashWindow`, also what Windows makes of an app
//! that may not come to the front) arrive as shell hook messages. So do
//! media keys no app took, see [`crate::app_keys`].

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use paw_core::{
    BackendKind, BadgePlace, EventSender, IconData, Progress, ProgressKind, ShellEvent,
    WindowButton, WindowId,
};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const SET_PROGRESS_VALUE: u32 = WM_USER + 0x40;
const SET_PROGRESS_STATE: u32 = WM_USER + 0x41;
/// Buttons under the window's preview (`ThumbBarAddButtons`, `...Update...`):
/// lParam is shared memory, see [`read_buttons`].
const ADD_BUTTONS: u32 = WM_USER + 0x4C;
const UPDATE_BUTTONS: u32 = WM_USER + 0x4D;
/// Pictures for those buttons.
const BUTTON_IMAGES: u32 = WM_USER + 0x4E;
const SET_OVERLAY_ICON: u32 = WM_USER + 0x4F;
const PREVIEW_TIP: u32 = WM_USER + 0x50;
const PREVIEW_CLIP: u32 = WM_USER + 0x51;
const SET_OVERLAY_TEXT: u32 = WM_USER + 0x55;
/// One button in the shared memory, in bytes, and the most there may be.
const BUTTON_SIZE: usize = 0x21C;
const MOST_BUTTONS: usize = 7;
/// What the app hears of a press: `WM_COMMAND` with this and the button's id.
const THBN_CLICKED: usize = 0x1800;
/// The value as it arrives runs from 1 to this; past it is "done".
const PROGRESS_FULL: f32 = 0xFFFC as f32;

/// A new window, and what `ITaskbarList::AddTab` sends: from then on the
/// window has a button.
const HSHELL_CREATED: usize = 1;
const HSHELL_REDRAW: usize = 6;
const HSHELL_APPCOMMAND: usize = 12;
const HSHELL_FLASH: usize = 0x8006;

/// Windows' icons are looked at this long after they may have changed:
/// titles, which change often, are told of in the same way.
const ICON_TIMER: usize = 1;
const ICON_DELAY: u32 = 400;
/// Windows are given their desktop (see `desktops::settle`) this long after
/// they got a button: the system's shell has to know of them first.
const SETTLE_TIMER: usize = 2;
const SETTLE_DELAY: u32 = 200;
/// A pixel is drawn over when it differs by this much (of 255).
const DRAWN: i32 = 40;
/// With more of the icon changed than this it is another icon, not one
/// with something drawn onto it.
const MOST_DRAWN: f32 = 0.6;

static RUNNING: AtomicBool = AtomicBool::new(false);

struct Taskbar {
    events: EventSender,
    shellhook: u32,
    progress: HashMap<isize, Progress>,
    buttons: HashMap<isize, Vec<Button>>,
    /// Windows whose icon may have changed.
    look_at: HashSet<isize>,
    /// Windows that may be on no virtual desktop.
    settle: HashSet<isize>,
    icons: HashMap<isize, WindowIcon>,
}

/// A `THUMBBUTTON` as it travels. An update tells only what `mask` says.
#[derive(Clone, Debug, Default, PartialEq)]
struct Button {
    mask: u32,
    id: u32,
    tip: String,
    flags: u32,
}

const THB_TOOLTIP: u32 = 4;
const THB_FLAGS: u32 = 8;
const THBF_DISABLED: u32 = 1;
const THBF_HIDDEN: u32 = 8;
const THBF_NONINTERACTIVE: u32 = 0x10;

/// A window's icon as it is with nothing drawn onto it, as far as seen.
struct WindowIcon {
    plain: IconData,
    /// How far that is from the program's own icon.
    distance: f32,
    own: Option<IconData>,
    last: IconData,
}

thread_local! {
    static TASKBAR: std::cell::RefCell<Option<Taskbar>> = const { std::cell::RefCell::new(None) };
}

/// Begins to listen; `tray` is the window `Shell_TrayWnd`.
pub fn start(events: EventSender, tray: isize) {
    std::thread::Builder::new()
        .name("paw-taskbar".into())
        .spawn(move || {
            if let Err(err) = run(events, tray) {
                log::warn!("no progress or badges in the dock: {err}");
            }
        })
        .ok();
}

fn run(events: EventSender, tray: isize) -> windows::core::Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            lpszClassName: w!("PawShellTaskband"),
            ..Default::default()
        };
        RegisterClassW(&class);
        TASKBAR.with(|t| {
            *t.borrow_mut() = Some(Taskbar {
                events,
                shellhook: RegisterWindowMessageW(w!("SHELLHOOK")),
                progress: HashMap::new(),
                buttons: HashMap::new(),
                look_at: HashSet::new(),
                settle: HashSet::new(),
                icons: HashMap::new(),
            })
        });
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("PawShellTaskband"),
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
        )?;
        SetPropW(
            HWND(tray as *mut _),
            w!("TaskbandHWND"),
            Some(HANDLE(window.0)),
        )?;
        if !RegisterShellHookWindow(window).as_bool() {
            log::warn!("apps' calls for attention will not be seen");
        }
        RUNNING.store(true, Ordering::SeqCst);
        // The windows already there.
        for app in crate::tracker::app_windows() {
            button_created(app);
            look_at(window, app);
            settle(window, app);
        }
        log::info!("taskbar messages ready");

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

/// Presses a button of the app's window, as a click on it would.
pub(crate) fn press(app: HWND, button: u32) {
    let wparam = WPARAM(THBN_CLICKED << 16 | (button as usize & 0xFFFF));
    unsafe {
        // The app may come to the front for it.
        let _ = AllowSetForegroundWindow(crate::process::window_pid(app));
        if let Err(err) = PostMessageW(Some(app), WM_COMMAND, wparam, LPARAM(0)) {
            log::warn!("button {button} of a window: {err}");
        }
    }
}

/// The buttons in shared memory given to our process (`SHAllocShared`; the
/// sender frees it): their number, then each in [`BUTTON_SIZE`] bytes.
fn read_buttons(shared: HANDLE) -> Vec<Button> {
    use windows::Win32::UI::Shell::{SHLockShared, SHUnlockShared};
    if shared.is_invalid() {
        return Vec::new();
    }
    unsafe {
        let data = SHLockShared(shared, std::process::id()) as *const u8;
        if data.is_null() {
            return Vec::new();
        }
        let count = data.cast::<u32>().read_unaligned() as usize;
        let buttons = if count <= MOST_BUTTONS {
            let bytes = std::slice::from_raw_parts(data.add(4), count * BUTTON_SIZE);
            bytes
                .as_chunks::<BUTTON_SIZE>()
                .0
                .iter()
                .map(parse_button)
                .collect()
        } else {
            Vec::new()
        };
        let _ = SHUnlockShared(data as *const _);
        buttons
    }
}

/// Mask, id, image number, icon, tooltip (260 characters), flags.
fn parse_button(bytes: &[u8; BUTTON_SIZE]) -> Button {
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let tip: Vec<u16> = bytes[0x10..0x218]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&c| c != 0)
        .collect();
    Button {
        mask: word(0),
        id: word(4),
        tip: String::from_utf16_lossy(&tip),
        flags: word(0x218),
    }
}

/// Applies what an update tells to the buttons known.
fn update_buttons(known: &mut [Button], news: Vec<Button>) {
    for new in news {
        if let Some(old) = known.iter_mut().find(|b| b.id == new.id) {
            if new.mask & THB_TOOLTIP != 0 {
                old.tip = new.tip;
            }
            if new.mask & THB_FLAGS != 0 {
                old.flags = new.flags;
            }
        }
    }
}

/// What the dock shows of them. The picture is often all a button has;
/// one without a name still gets a row.
fn shown_buttons(buttons: &[Button]) -> Vec<WindowButton> {
    buttons
        .iter()
        .enumerate()
        .filter(|(_, b)| b.flags & THBF_HIDDEN == 0)
        .map(|(i, b)| WindowButton {
            id: b.id,
            label: match b.tip.trim() {
                "" => format!("Button {}", i + 1),
                tip => tip.lines().next().unwrap_or(tip).to_string(),
            },
            enabled: b.flags & (THBF_DISABLED | THBF_NONINTERACTIVE) == 0,
        })
        .collect()
}

/// Tells an app that its window has its place in the dock: it may now set
/// progress and badges.
pub(crate) fn button_created(app: HWND) {
    if RUNNING.load(Ordering::SeqCst) {
        unsafe {
            let message = RegisterWindowMessageW(w!("TaskbarButtonCreated"));
            let _ = PostMessageW(Some(app), message, WPARAM(0), LPARAM(0));
        }
    }
}

fn window_id(app: isize) -> WindowId {
    WindowId {
        backend: BackendKind::Win32,
        raw: app as u64,
    }
}

/// Runs with the state, unless a message came in while it was in use.
fn with<R>(f: impl FnOnce(&mut Taskbar) -> R) -> Option<R> {
    TASKBAR.with(|t| t.try_borrow_mut().ok()?.as_mut().map(f))
}

fn look_at(window: HWND, app: HWND) {
    with(|t| {
        if t.look_at.is_empty() {
            unsafe { SetTimer(Some(window), ICON_TIMER, ICON_DELAY, None) };
        }
        t.look_at.insert(app.0 as isize);
    });
}

/// Not at once: the app waits for the answer to its message.
fn settle(window: HWND, app: HWND) {
    with(|t| {
        t.settle.insert(app.0 as isize);
        unsafe { SetTimer(Some(window), SETTLE_TIMER, SETTLE_DELAY, None) };
    });
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let app = wparam.0 as isize;
    match msg {
        SET_PROGRESS_VALUE => {
            with(|t| t.progress(app, |p| with_value(p, lparam.0)));
            LRESULT(1)
        }
        SET_PROGRESS_STATE => {
            with(|t| t.progress(app, |p| with_state(p, lparam.0)));
            LRESULT(1)
        }
        SET_OVERLAY_ICON => {
            // Only good until this returns.
            let icon = (lparam.0 != 0)
                .then(|| crate::icon::hicon_pixels(HICON(lparam.0 as *mut _)))
                .flatten();
            with(|t| t.badge(app, BadgePlace::Corner, icon));
            LRESULT(1)
        }
        // Not shown, but nothing went wrong.
        SET_OVERLAY_TEXT | BUTTON_IMAGES | PREVIEW_TIP | PREVIEW_CLIP => LRESULT(1),
        ADD_BUTTONS | UPDATE_BUTTONS => {
            let buttons = read_buttons(HANDLE(lparam.0 as *mut _));
            with(|t| t.buttons(app, buttons, msg == ADD_BUTTONS));
            LRESULT(1)
        }
        WM_TIMER if wparam.0 == ICON_TIMER => {
            unsafe {
                let _ = KillTimer(Some(hwnd), ICON_TIMER);
            }
            let apps = with(|t| std::mem::take(&mut t.look_at)).unwrap_or_default();
            for app in apps {
                // Asks the app: not while the state is in use.
                let window = HWND(app as *mut _);
                if let Some(icon) = crate::tracker::badged_icon(window) {
                    with(|t| t.icon(app, icon));
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == SETTLE_TIMER => {
            unsafe {
                let _ = KillTimer(Some(hwnd), SETTLE_TIMER);
            }
            let apps = with(|t| std::mem::take(&mut t.settle)).unwrap_or_default();
            for app in apps {
                crate::desktops::settle(HWND(app as *mut _));
            }
            LRESULT(0)
        }
        _ if with(|t| t.shellhook == msg).unwrap_or(false) => {
            match wparam.0 {
                HSHELL_FLASH => {
                    let _ = with(|t| t.send(ShellEvent::WindowAttention(window_id(lparam.0))));
                }
                HSHELL_APPCOMMAND => {
                    crate::app_keys::pressed(lparam.0);
                }
                HSHELL_CREATED => settle(hwnd, HWND(lparam.0 as *mut _)),
                HSHELL_REDRAW => look_at(hwnd, HWND(lparam.0 as *mut _)),
                _ => {}
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// `SetProgressValue`: ends "busy", keeps "paused" and "failed".
fn with_value(old: Option<Progress>, value: isize) -> Option<Progress> {
    let kind = match old.map(|p| p.kind) {
        None | Some(ProgressKind::Busy) => ProgressKind::Normal,
        Some(kind) => kind,
    };
    Some(Progress {
        kind,
        value: (value as f32 / PROGRESS_FULL).clamp(0., 1.),
    })
}

/// `SetProgressState`: the flags `TBPF_*`.
fn with_state(old: Option<Progress>, flags: isize) -> Option<Progress> {
    let kind = match flags {
        1 => ProgressKind::Busy,
        2 => ProgressKind::Normal,
        4 => ProgressKind::Failed,
        8 => ProgressKind::Paused,
        _ => return None,
    };
    Some(Progress {
        kind,
        value: old.map_or(0., |p| p.value),
    })
}

impl Taskbar {
    fn send(&self, event: ShellEvent) {
        let _ = self.events.try_send(event);
    }

    fn progress(&mut self, app: isize, change: impl FnOnce(Option<Progress>) -> Option<Progress>) {
        let old = self.progress.get(&app).copied();
        let new = change(old);
        if new == old {
            return;
        }
        match new {
            Some(new) => {
                if old.is_none() {
                    self.progress.retain(|&h, _| alive(h));
                }
                self.progress.insert(app, new);
            }
            None => {
                self.progress.remove(&app);
            }
        }
        self.send(ShellEvent::WindowProgress(window_id(app), new));
    }

    fn buttons(&mut self, app: isize, news: Vec<Button>, add: bool) {
        if add {
            self.buttons.retain(|&h, _| alive(h));
            let mut buttons = news;
            for b in &mut buttons {
                // Fields the app did not set hold anything.
                if b.mask & THB_TOOLTIP == 0 {
                    b.tip.clear();
                }
                if b.mask & THB_FLAGS == 0 {
                    b.flags = 0;
                }
            }
            self.buttons.insert(app, buttons);
        } else if let Some(known) = self.buttons.get_mut(&app) {
            update_buttons(known, news);
        }
        if let Some(buttons) = self.buttons.get(&app) {
            self.send(ShellEvent::WindowButtons(
                window_id(app),
                shown_buttons(buttons),
            ));
        }
    }

    fn badge(&self, app: isize, place: BadgePlace, icon: Option<IconData>) {
        self.send(ShellEvent::WindowBadge {
            window: window_id(app),
            place,
            icon,
        });
    }

    /// A window's icon as it is now.
    fn icon(&mut self, app: isize, icon: IconData) {
        let Some(known) = self.icons.get_mut(&app) else {
            self.icons.retain(|&h, _| alive(h));
            let own = crate::process::image_path(crate::process::window_pid(HWND(app as *mut _)))
                .and_then(|exe| crate::icon::file_icon(&exe, icon.width.max(32)));
            self.icons.insert(
                app,
                WindowIcon {
                    distance: distance(&icon, own.as_ref()),
                    plain: icon.clone(),
                    own,
                    last: icon,
                },
            );
            return;
        };
        if known.last.bgra == icon.bgra {
            return;
        }
        known.last = icon.clone();
        // First seen with a count on it, the plain one comes later: it is
        // the one closest to the program's own.
        let distance = distance(&icon, known.own.as_ref());
        if (icon.width, icon.height) != (known.plain.width, known.plain.height)
            || distance < known.distance
            || is_another(&known.plain, &icon)
        {
            known.plain = icon.clone();
            known.distance = distance;
        }
        let drawn = drawn_over(&known.plain, &icon);
        self.badge(app, BadgePlace::OverIcon, drawn);
    }
}

fn alive(window: isize) -> bool {
    unsafe { IsWindow(Some(HWND(window as *mut _))).as_bool() }
}

fn distance(icon: &IconData, own: Option<&IconData>) -> f32 {
    own.map_or(1., |own| crate::icon::difference(icon, own))
}

/// Whether an icon is another one, not the same with something drawn onto it:
/// it differs from edge to edge. So do logos for a light and a dark theme,
/// though less of them differs than a large count would cover.
fn is_another(plain: &IconData, icon: &IconData) -> bool {
    let width = plain.width.max(1) as usize;
    let differing = (plain.bgra.as_chunks::<4>().0.iter())
        .zip(icon.bgra.as_chunks::<4>().0)
        .enumerate()
        .filter(|(_, (before, now))| differs(before, now))
        .map(|(i, _)| (i % width, i / width));
    let shape = (plain.bgra.as_chunks::<4>().0.iter().enumerate())
        .filter(|(_, p)| p[3] as i32 > DRAWN)
        .map(|(i, _)| (i % width, i / width));
    let (Some(changed), Some(shape)) = (bounds(differing), bounds(shape)) else {
        return false;
    };
    // A pixel or two at the edge may be too faint to tell.
    let slack = width / 16;
    changed[0] <= shape[0] + slack
        && changed[1] <= shape[1] + slack
        && changed[2] + slack >= shape[2]
        && changed[3] + slack >= shape[3]
}

/// Left, top, right and bottom of some pixels.
fn bounds(pixels: impl Iterator<Item = (usize, usize)>) -> Option<[usize; 4]> {
    pixels.fold(None, |all, (x, y)| {
        let [l, t, r, b] = all.unwrap_or([x, y, x, y]);
        Some([l.min(x), t.min(y), r.max(x), b.max(y)])
    })
}

fn differs(before: &[u8; 4], now: &[u8; 4]) -> bool {
    let solid = |p: &[u8; 4], c: usize| p[c] as i32 * p[3] as i32 / 255;
    (0..3).any(|c| (solid(now, c) - solid(before, c)).abs() > DRAWN)
        || (now[3] as i32 - before[3] as i32).abs() > DRAWN
}

/// What was drawn onto an icon: the new one's pixels where it differs, the
/// rest clear. Nothing if they are alike, or altogether different.
fn drawn_over(plain: &IconData, icon: &IconData) -> Option<IconData> {
    if (plain.width, plain.height) != (icon.width, icon.height) {
        return None;
    }
    let mut out = icon.clone();
    let mut count = 0;
    let (now, before) = (
        out.bgra.as_chunks_mut::<4>().0,
        plain.bgra.as_chunks::<4>().0,
    );
    let total = now.len();
    for (now, before) in now.iter_mut().zip(before) {
        if differs(before, now) {
            count += 1;
        } else {
            now[3] = 0;
        }
    }
    (count > 0 && (count as f32) < total as f32 * MOST_DRAWN).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_follows_the_taskbars_rules() {
        let half = with_value(None, 0x7FFE).unwrap();
        assert_eq!(half.kind, ProgressKind::Normal);
        assert!((half.value - 0.5).abs() < 0.001);
        // "Paused" keeps the value, and a new value keeps "paused".
        let paused = with_state(Some(half), 8).unwrap();
        assert_eq!(
            (paused.kind, paused.value),
            (ProgressKind::Paused, half.value)
        );
        assert_eq!(with_value(Some(paused), 0xFFFE).unwrap().value, 1.);
        assert_eq!(
            with_value(Some(paused), 1).unwrap().kind,
            ProgressKind::Paused
        );
        // A value ends "busy".
        let busy = with_state(None, 1);
        assert_eq!(with_value(busy, 1).unwrap().kind, ProgressKind::Normal);
        assert_eq!(with_state(busy, 0), None);
    }

    #[test]
    fn finds_what_was_drawn_onto_an_icon() {
        let icon = |red: std::ops::Range<usize>| IconData {
            width: 4,
            height: 4,
            bgra: (0..16)
                .flat_map(|i| {
                    if red.contains(&i) {
                        [0, 0, 255, 255]
                    } else {
                        [200, 100, 0, 255]
                    }
                })
                .collect(),
        };
        let plain = icon(0..0);
        let drawn = drawn_over(&plain, &icon(12..16)).unwrap();
        assert_eq!(&drawn.bgra[48..52], &[0, 0, 255, 255]);
        assert_eq!(drawn.bgra[3], 0);
        assert!(drawn_over(&plain, &plain).is_none());
        assert!(drawn_over(&plain, &icon(0..16)).is_none());
    }

    #[test]
    fn a_logo_in_another_colour_is_no_count() {
        // A ring, and a count in its corner.
        let icon = |ink: u8, count: bool| IconData {
            width: 32,
            height: 32,
            bgra: (0..32 * 32)
                .flat_map(|i| {
                    let (x, y) = (i % 32, i / 32);
                    let (dx, dy) = (x - 16, y - 16);
                    if count && x >= 14 && y >= 14 {
                        [0, 0, 255, 255]
                    } else if (100..240).contains(&(dx * dx + dy * dy)) {
                        [ink, ink, ink, 255]
                    } else {
                        [0; 4]
                    }
                })
                .collect(),
        };
        let (black, white) = (icon(0, false), icon(255, false));
        assert!(drawn_over(&black, &white).is_some());
        assert!(is_another(&black, &white));
        assert!(!is_another(&black, &icon(0, true)));
        assert!(!is_another(&black, &black));
    }

    #[test]
    fn buttons() {
        let mut bytes = [0u8; BUTTON_SIZE];
        bytes[0] = 12;
        bytes[4] = 7;
        for (i, c) in "Play".encode_utf16().enumerate() {
            bytes[0x10 + 2 * i..][..2].copy_from_slice(&c.to_le_bytes());
        }
        let mut known = vec![parse_button(&bytes), Button::default()];
        let shown = shown_buttons(&known);
        assert_eq!((shown[0].id, shown[0].label.as_str()), (7, "Play"));
        assert_eq!(shown[1].label, "Button 2");
        // Only the flags change.
        let new = Button {
            mask: THB_FLAGS,
            id: 7,
            tip: "?".into(),
            flags: THBF_DISABLED,
        };
        update_buttons(&mut known, vec![new]);
        assert_eq!(known[0].tip, "Play");
        assert!(!shown_buttons(&known)[0].enabled);
        known[0].flags = THBF_HIDDEN;
        assert_eq!(shown_buttons(&known).len(), 1);
    }
}
